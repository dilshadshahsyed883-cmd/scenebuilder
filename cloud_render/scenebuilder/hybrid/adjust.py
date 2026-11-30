"""Native format-2 Adjust grading on BT.1886-encoded CUDA surfaces.

Port of concat.adjust/effect.wgsl and the format-2 grading library.
Frame arrays remain on the GPU; only small parameter vectors/matrices are CPU-side.
"""
from dataclasses import dataclass
from bisect import bisect_right
from math import isfinite, hypot, atan2, pi
from .contract import cuda, rgba

ADJUST = "concat.adjust"
BOUNDS = {
    "temperature": (2000, 11000, 6500), "exposure": (-3, 3, 0),
    **{k: (-100, 100, 0) for k in ("tint","saturation","brightness","contrast",
                                  "highlights","shadows","whites","blacks")},
    **{k: (0, 100, 0) for k in ("sharpen","fade","vignette")},
    **{f"{k}.{a}": (-1, 1, 0) for k in ("lift","gamma","gain") for a in ("x","y","m")},
}
CURVES = ("luma","red","green","blue")
LUMA = (0.2126, 0.7152, 0.0722)
CEILING = 65504 ** (1/2.4)


def _number(value, lo, hi):
    if type(value) not in (float, int) or not isfinite(value) or not lo <= value <= hi:
        raise ValueError("Adjust parameter outside native bounds")
    return float(value)


def _curve(points):
    """Native Fritsch-Carlson monotone interpolation coefficients."""
    if not points:
        return ()
    points = sorted(points)
    if len(points) < 2 or any(b[0]-a[0] < 1e-6 for a,b in zip(points, points[1:])):
        raise ValueError("Adjust curves need 2–8 distinct x coordinates")
    if points == [(0.,0.),(1.,1.)]:
        return ()
    d = [(b[1]-a[1])/max(b[0]-a[0],1e-9) for a,b in zip(points,points[1:])]
    m = [d[0]] + [(a+b)/2 if a*b>0 else 0. for a,b in zip(d,d[1:])] + [d[-1]]
    for i, slope in enumerate(d):
        if slope == 0:
            m[i] = m[i+1] = 0.
        else:
            a,b = m[i]/slope,m[i+1]/slope
            length = hypot(a,b)
            if length>3:
                m[i],m[i+1] = 3*a*slope/length,3*b*slope/length
    return tuple((x,y,m[i]) for i,(x,y) in enumerate(points))


@dataclass(frozen=True)
class Adjust:
    params: dict
    keys: dict
    curves: dict
    start: float
    duration: float

    def at_frame(self, index):
        # Import lazily to avoid the project/adjust dependency cycle.
        from .project import FPS, ease
        fraction=(index/FPS-self.start)/self.duration
        p=self.params.copy()
        for name, points in self.keys.items():
            right=bisect_right(points,fraction,key=lambda row:row[0])
            if right in (0,len(points)):
                p[name]=points[0 if right==0 else -1][1]
            else:
                a,b=points[right-1],points[right]
                weight=ease((fraction-a[0])/(b[0]-a[0]),b[2])
                lo,hi,_=BOUNDS[name]
                p[name]=min(hi,max(lo,a[1]+(b[1]-a[1])*weight))
        return p


def parse_adjust(effect, start, duration):
    params=effect.get("params",{})
    keys=effect.get("keys",{})
    if not isinstance(params,dict) or not isinstance(keys,dict) or len(params)>100:
        raise ValueError("Invalid Adjust parameter map")
    p={k:v[2] for k,v in BOUNDS.items()}
    curves={k:{} for k in CURVES}
    for name,value in params.items():
        if name in BOUNDS:
            p[name]=_number(value,*BOUNDS[name][:2])
            continue
        pieces=name.split(".")
        if len(pieces)!=3 or pieces[0] not in CURVES or pieces[1] not in tuple(map(str,range(8))) or pieces[2] not in ("x","y"):
            raise ValueError("Unknown native Adjust parameter "+name)
        curves[pieces[0]].setdefault(int(pieces[1]),{})[pieces[2]]=_number(value,0,1)
    for k in ("lift","gamma","gain"):
        if hypot(p[k+".x"],p[k+".y"])>1.000001:
            raise ValueError("Adjust wheel outside unit disc")
    parsed_curves={}
    for name,points in curves.items():
        if any(set(v)!={"x","y"} for v in points.values()):
            raise ValueError("Incomplete curve point")
        parsed_curves[name]=_curve([(v["x"],v["y"]) for v in points.values()])
    parsed_keys={}
    count=0
    for name,run in keys.items():
        if name not in BOUNDS or not isinstance(run,list):
            raise ValueError("Unsupported Adjust keyframe parameter")
        count+=len(run)
        if count>2048:
            raise ValueError("Too many Adjust keyframes")
        points={}
        for key in run:
            if not isinstance(key,dict):
                raise ValueError("Invalid Adjust keyframe")
            at=_number(key.get("at"),0,1)
            val=_number(key.get("value"),*BOUNDS[name][:2])
            curve=key.get("ease")
            if isinstance(curve,list):
                if len(curve)!=4:
                    raise ValueError("Invalid Adjust easing")
                curve=tuple(_number(v,0 if i%2==0 else -10,1 if i%2==0 else 10) for i,v in enumerate(curve))
            elif curve not in (None,"linear","in","out","inOut"):
                raise ValueError("Invalid Adjust easing")
            if at in points:
                raise ValueError("Duplicate Adjust keyframe")
            points[at]=(at,val,curve)
        if points:
            parsed_keys[name]=tuple(sorted(points.values()))
    if duration<=0:
        raise ValueError("Invalid Adjust duration")
    return Adjust(p,parsed_keys,parsed_curves,start,duration)


def _planckian(t):
    t=min(25000,max(1667,t))
    k=1000/t
    x=((-.2661239*k-.2343589)*k+.8776956)*k+.179910 if t<=4000 else ((-3.0258469*k+2.1070379)*k+.2226347)*k+.240390
    if t<=2222:
        y=((-1.1063814*x-1.34811020)*x+2.18555832)*x-.20219683
    elif t<=4000:
        y=((- .9549476*x-1.37418593)*x+2.09137015)*x-.16748867
    else:
        y=((3.0817580*x-5.87338670)*x+3.75112997)*x-.37001483
    denominator=-2*x+12*y+3
    return 4*x/denominator,6*y/denominator


def _white_matrix(temperature,tint):
    import numpy as np
    # WGSL matrices are column-major.
    bradford=np.array([[.8951,-.7502,.0389],[.2664,1.7135,-.0685],[-.1614,.0367,1.0296]]).T
    cones=np.array([[.4227252927,.0556997770,.0213826437],[.4913453244,.9615340509,.0876418678],[.0273579445,.0231838105,.9805081326]]).T
    inv=np.array([[2.5380445168,-.1460040576,-.0422985104],[-1.2932769979,1.1166483055,-.0716072203],[-.0402368843,-.0223290262,1.0227526883]]).T
    def white(t,k):
        u,v=_planckian(t); u2,v2=_planckian(t*1.01)
        n=hypot(u2-u,v2-v)
        a,b=(v2-v)/n,-(u2-u)/n
        if b>0:a,b=-a,-b
        u+=a*k*.0007;v+=b*k*.0007
        d=2*u-8*v+4;x,y=3*u/d,2*v/d
        return bradford@np.array([x/y,1,(1-x-y)/y])
    gains=white(temperature,tint)/white(6500,0)
    matrix=inv@np.diag(gains)@cones
    return (matrix/(np.array(LUMA)@matrix@np.ones(3))).astype(np.float32)


def _wheel_hue(x,y):
    reach=min(hypot(x,y),1)
    if reach<1e-5:return (0.,0.,0.)
    turn=(atan2(x,y)/(2*pi)+1)%1
    hue=[min(1,max(0,abs(((turn+a)%1)*6-3)-1)) for a in (1,2/3,1/3)]
    l=sum(a*b for a,b in zip(hue,LUMA))
    chroma=[a-l for a in hue]
    return tuple(a/max(map(abs,chroma))*reach for a in chroma)


def _curve_at(x,points,cp):
    if not points:return x
    inside=cp.clip(x,0,1)
    y=cp.full_like(x,points[0][1])
    for a,b in zip(points,points[1:]):
        h=max(b[0]-a[0],1e-6)
        t=cp.clip((inside-a[0])/h,0,1)
        t2=t*t;t3=t2*t
        segment=(2*t3-3*t2+1)*a[1]+(t3-2*t2+t)*h*a[2]+(3*t2-2*t3)*b[1]+(t3-t2)*h*b[2]
        y=cp.where(inside>=a[0],segment,y)
    return y+(x-inside)


def apply_adjust(pixels,settings,index):
    """The exact native operation ordering; bounded finite output, alpha unchanged."""
    pixels=rgba(pixels)
    p=settings.at_frame(index)
    if all(p[k]==bounds[2] for k,bounds in BOUNDS.items()) and not any(settings.curves.values()):
        return pixels
    cp=cuda()
    src=pixels[...,:3]
    def signed_pow(x,n):return cp.sign(x)*cp.power(cp.abs(x),n)
    def luma(x):return (x[...,0]*LUMA[0]+x[...,1]*LUMA[1]+x[...,2]*LUMA[2])[...,None]
    def lifted(x,by):
        moved=x+by
        return cp.where(x>=0,cp.maximum(moved,0),moved)
    def smooth(a,b,x):
        t=cp.clip((x-a)/(b-a),0,1);return t*t*(3-2*t)
    d=src*(2**(p["exposure"]/2.4))
    d=lifted(d,p["brightness"]*.005)
    if p["temperature"]!=6500 or p["tint"]:
        matrix=cp.asarray(_white_matrix(p["temperature"],p["tint"]))
        d=signed_pow(signed_pow(d,2.4)@matrix.T,1/2.4)
    if p["contrast"]:
        pivot=.18**(1/2.4)
        d=cp.where(d>0,cp.minimum(CEILING,pivot*cp.power(cp.maximum(d,1e-10**(1/2.4))/pivot,1+p["contrast"]/100)),d)
    if p["saturation"]:
        s=p["saturation"]/100; l=luma(d)
        d=l+(d-l)*(1+2*s if s>0 else (1+s)**2)
    l=luma(cp.clip(d,0,1))
    d=lifted(d,(1-smooth(0,.5,l))*p["shadows"]*.0018+smooth(.5,1,l)*p["highlights"]*.0018
             +(1-smooth(0,.25,l))*p["blacks"]*.001+smooth(.75,1,l)*p["whites"]*.001)
    matte=p["fade"]*.0025; below=cp.minimum(d,1);d=below*(1-matte)+matte+(d-below)
    if any(p[k+"."+a] for k in ("lift","gamma","gain") for a in ("x","y","m")):
        def wheel(k,amount,master):
            return cp.asarray(_wheel_hue(p[k+".x"],p[k+".y"]),dtype=cp.float32)*amount+p[k+".m"]*master
        below=cp.minimum(d,1)
        graded=below+wheel("lift",.25,.5)*(1-below)
        graded=signed_pow(graded,cp.exp2(-wheel("gamma",.5,1)))
        d=(graded+d-below)*cp.exp2(wheel("gain",.5,1))
    if any(settings.curves.values()):
        l=luma(d); moved=_curve_at(l,settings.curves["luma"],cp)
        d=cp.where(cp.abs(l)>1e-4,d*(moved/cp.where(cp.abs(l)>1e-4,l,1)),d+moved-l)
        d=cp.stack([_curve_at(d[...,i],settings.curves[k],cp) for i,k in enumerate(("red","green","blue"))],axis=-1)
    if p["sharpen"]:
        padded=cp.pad(src,((1,1),(1,1),(0,0)),mode="edge")
        h,w=src.shape[:2]
        blur=sum(padded[y:y+h,x:x+w] for y in range(3) for x in range(3))/9
        d=d+(src-blur)*p["sharpen"]*.02
    if p["vignette"]:
        h,w=src.shape[:2]
        yy=(cp.arange(h,dtype=cp.float32)+.5)/h*2-1
        xx=(cp.arange(w,dtype=cp.float32)+.5)/w*2-1
        radius=cp.sqrt(yy[:,None]**2+xx[None,:]**2)
        v=p["vignette"]/100
        d=d*(1-smooth(1.4-v*.9,1.6-v*.3,radius)*(0.4+.6*v))[...,None]
    out=cp.empty_like(pixels)
    out[...,:3]=cp.clip(d,-CEILING,CEILING)
    out[...,3]=pixels[...,3]
    return out
