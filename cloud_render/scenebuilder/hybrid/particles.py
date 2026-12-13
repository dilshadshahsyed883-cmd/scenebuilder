"""Deterministic, bounded atmospheric overlays. Video pixels remain CUDA resident.

A 3x3 neighborhood samples an infinite moving cell lattice, so cost is bounded
independently of clip length and the same seed reproduces every frame. The
numeric reference is for deterministic fixtures, never a video-render fallback.
"""
from __future__ import annotations
from dataclasses import dataclass
from functools import cache
from math import cos, sin, floor, exp, sqrt, pi, isfinite, atan2
from .contract import cuda, rgba

PRESETS = (
    ("stars", "White Twinkling Stars", 0, (1.,1.,1.), .006, 25., .08),
    ("gold-sparkles", "Golden Sparkles", 1, (1.,.70,.20), .005, 40., .12),
    ("embers", "Floating Orange Embers", 2, (1.,.22,.035), .004, 50., .18),
    ("fireflies", "Rising Fireflies", 3, (.72,1.,.25), .004, 30., .12),
    ("bokeh", "Soft Bokeh Lights", 4, (1.,.68,.35), .028, 18., .04),
    ("dust-motes", "Slow Dust Motes", 5, (.86,.83,.76), .002, 45., .035),
    ("snow", "Snow Particles", 6, (1.,1.,1.), .004, 65., .13),
    ("rain", "Rain Streaks", 7, (.65,.78,1.), .003, 70., .7),
    ("ash", "Soft Floating Ash", 8, (.75,.73,.70), .003, 40., .07),
    ("light-leaks", "Soft Light Leaks", 9, (1.,.45,.12), .04, 8., .025),
    ("shooting-stars", "Shooting Stars", 10, (1.,.94,.78), .003, 10., .5),
    ("confetti", "Falling Confetti", 11, (1.,.40,.12), .006, 55., .2),
    ("black-dust", "Black Dust", 12, (0.045,0.04,0.035), 0.0018, 22., 0.025),
    ("dark-ash", "Dark Ash", 13, (0.15,0.14,0.13), 0.0035, 48., 0.055),
    ("black-smoke", "Black Smoke", 14, (0.055,0.05,0.05), 0.04, 48., 0.025),
    ("dark-debris", "Dark Debris", 15, (0.085,0.07,0.06), 0.005, 48., 0.24),
    ("black-confetti", "Black Confetti", 16, (0.07,0.07,0.08), 0.007, 55., 0.24),
    ("dark-grunge", "Dark Grunge", 17, (0.12,0.105,0.09), 0.009, 58., 0.025),
    ("dark-film-grain", "Dark Film Grain", 18, (0.13,0.13,0.13), 0.001, 95., 0.04),
    ("dark-ink", "Dark Ink", 19, (0.045,0.035,0.045), 0.025, 40., 0.035),
    ("film-scratches", "Animated Film Scratches", 20, (0.78,0.75,0.68), 0.002, 20., 0.025),
    ("lens-flare", "Anamorphic Lens Flares", 21, (1.0,0.82,0.52), 0.035, 5., 0.015),
    ("smoke", "Atmospheric Smoke", 22, (0.72,0.74,0.77), 0.035, 28., 0.025),
    ("film-dirt", "Film Dirt & Dust", 23, (0.12,0.11,0.10), 0.002, 32., 0.01),
)
DARK_DEFAULTS = {
    12: {"direction": -90., "opacity": 0.55, "glow": 0., "twinkle": 0., "blend_mode": 3., "fade": .7},
    13: {"direction": -90., "opacity": 0.65, "glow": 0., "twinkle": 0., "blend_mode": 0., "fade": .7},
    14: {"direction": -90., "opacity": 0.42, "glow": 0., "twinkle": 0., "blend_mode": 3., "fade": .7},
    15: {"direction": 35., "opacity": 0.78, "glow": 0., "twinkle": 0., "blend_mode": 0., "fade": .7},
    16: {"direction": 90., "opacity": 0.8, "glow": 0., "twinkle": 0., "blend_mode": 0., "fade": .7},
    17: {"direction": 20., "opacity": 0.6, "glow": 0., "twinkle": 0., "blend_mode": 3., "fade": .7},
    18: {"direction": 0., "opacity": 0.32, "glow": 0., "twinkle": 0., "blend_mode": 3., "fade": 0.},
    19: {"direction": -90., "opacity": 0.58, "glow": 0., "twinkle": 0., "blend_mode": 3., "fade": .7},
    20: {"direction": -90., "opacity": 0.62, "glow": 0.12, "twinkle": 0., "blend_mode": 2., "fade": .7},
    21: {"direction": 0., "opacity": 0.62, "glow": 0.8, "twinkle": 0.25, "blend_mode": 2., "fade": .5},
    22: {"direction": -90., "opacity": 0.52, "glow": 0.25, "twinkle": 0., "blend_mode": 2., "fade": 1.5},
    23: {"direction": 0., "opacity": 0.42, "glow": 0., "twinkle": 0., "blend_mode": 3., "fade": 0.},
}
DARK_GRIDS = {12: 30., 13: 20., 14: 7., 15: 25., 16: 15., 17: 24., 18: 420., 19: 10.,
              20: 18., 21: 4., 22: 6., 23: 38.}
PARTICLE_IDS = {"concat.particles-"+slug: mode for slug,_,mode,*_ in PRESETS}
# Bounds are also the native manifest contract; no hidden unbounded particle count.
BOUNDS = {"density":(0.,100.), "size":(.001,.04), "size_variance":(0.,100.),
          "speed":(0.,2.), "direction":(-180.,180.), "seed":(0.,65535.),
          "lifetime":(.2,60.), "fade":(0.,10.), "opacity":(0.,1.),
          "red":(0.,1.), "green":(0.,1.), "blue":(0.,1.), "glow":(0.,2.),
          "twinkle":(0.,10.), "points":(4.,6.), "start":(0.,86400.), "end":(0.,86400.), "scope":(0.,1.), "blend_mode":(0.,3.)}

def defaults(ident):
    for slug,_,mode,color,size,density,speed in PRESETS:
        if ident == "concat.particles-"+slug:
            return {"density":density,"size":size,"size_variance":60.,"speed":speed,
                    "direction":90. if slug in ("snow","rain","confetti") else -90.,
                    "seed":1.,"lifetime":8.,"fade":.7,"opacity":.65,"red":color[0],
                    "green":color[1],"blue":color[2],"glow":.5,"twinkle":2. if slug in ("stars","gold-sparkles","fireflies") else 0.,
                    "points":4.,"start":0.,"end":86400.,"scope":1.,"blend_mode":1.,**DARK_DEFAULTS.get(mode,{})}
    raise ValueError("Unknown particle preset")

def _value(key, value):
    lo,hi = BOUNDS[key]
    if type(value) not in (float,int) or not isfinite(value) or not lo <= value <= hi:
        raise ValueError(f"Particle {key} must be within {lo}–{hi}")
    if key in ("seed","points","scope","blend_mode") and (int(value)!=value or (key=="points" and value not in (4,6))):
        raise ValueError(f"Particle {key} needs an integer supported value")
    return float(value)

@dataclass(frozen=True)
class ParticleEffect:
    id: str
    params: tuple
    keys: tuple
    start: float
    duration: float
    @property
    def full_canvas(self):
        return dict(self.params).get("scope", 1.0) == 1.0

    def settings(self, frame):
        values=dict(self.params)
        if self.keys:
            from .project import ease
            fraction=(frame/30-self.start)/self.duration
            for name,points in self.keys:
                value=points[0][1]
                for i,point in enumerate(points):
                    if fraction < point[0]:
                        if i:
                            a=points[i-1]; w=(fraction-a[0])/(point[0]-a[0]); w=ease(w,point[2]) if point[2] is not None else w
                            value=a[1]+(point[1]-a[1])*w
                        break
                    value=point[1]
                lo,hi=BOUNDS[name];values[name]=min(hi,max(lo,value))
        return values

def parse_effect(effect, start, duration):
    ident=effect.get("id"); values=defaults(ident); supplied=effect.get("params",{})
    if not isinstance(supplied,dict) or set(supplied)-set(BOUNDS): raise ValueError("Unknown particle parameters")
    values.update({key:_value(key,value) for key,value in supplied.items()})
    if values["end"] <= values["start"]: raise ValueError("Particle end must follow start")
    raw=effect.get("keys",{})
    if not isinstance(raw,dict) or set(raw)-set(BOUNDS): raise ValueError("Unknown particle keyframe parameter")
    keys=[]
    for name,points in raw.items():
        if name in ("seed","points","start","end","scope","blend_mode"): raise ValueError(f"Particle {name} cannot be keyframed")
        if not isinstance(points,list) or len(points)>2048: raise ValueError("Too many particle keys")
        parsed=[]; seen=set()
        for point in points:
            at=point.get("at") if isinstance(point,dict) else None
            if type(at) not in (int,float) or not isfinite(at) or not 0<=at<=1 or at in seen: raise ValueError("Invalid particle keyframe position")
            curve=point.get("ease")
            if curve is not None and curve not in ("linear","in","out","inOut"):
                if not isinstance(curve,list) or len(curve)!=4 or any(type(c) not in (float,int) or not isfinite(c) for c in curve): raise ValueError("Invalid particle easing")
                curve=tuple(curve)
            if curve=="linear": curve=None
            parsed.append((float(at),_value(name,point.get("value")),curve));seen.add(at)
        if parsed: keys.append((name,tuple(sorted(parsed))))
    return ParticleEffect(ident,tuple(values.items()),tuple(keys),start,duration)

def _hash(x,y,seed,salt):
    h=((x&0xffffffff)*1664525+(y&0xffffffff)*1013904223+int(seed)*374761393+salt*668265263)&0xffffffff
    h=((h^(h>>13))*1274126177)&0xffffffff
    return (h>>8)/16777216.

def _shape(mode,x,y,t,phase,points,phase2=0.,grain=0.):
    r2=x*x+y*y
    if mode in (0,1):
        star=exp(-abs(x*y)*16-sqrt(r2)*1.5)
        if points==6:
            distance=min(abs(y),abs(-.8660254*x+.5*y),abs(.8660254*x+.5*y))
            star=exp(-distance*sqrt(r2)*16-sqrt(r2)*1.5)
        return star
    if mode==4: return exp(-r2*2)*.5+exp(-abs(sqrt(r2)-.8)*12)*.3
    if mode in (7,10): return exp(-x*x*25-y*y*.12)
    if mode==9: return exp(-r2*.25)*.35
    if mode==11:
        a=t+phase*6.2831853;u=x*cos(a)-y*sin(a);v=x*sin(a)+y*cos(a)
        return max(0.,min(1.,(1.-abs(u))*8))*max(0.,min(1.,(.45-abs(v))*8))
    if mode==12: return exp(-r2*5)
    if mode==13: return exp(-r2*1.8)*max(0.,min(1.,.72+.28*sin(x*5+y*3+phase*6.2831853)))
    if mode==14:
        u=x-.55*sin(t*.3+phase*6.2831853);v=y-.45*cos(t*.23+phase2*6.2831853)
        return (exp(-(u*u+v*v)*.5)+.55*exp(-((u+.65)**2+(v-.35)**2)*.9))*.55
    if mode in (15,16):
        a=t*(1.7 if mode==15 else 1)+phase*6.2831853;u=x*cos(a)-y*sin(a);v=x*sin(a)+y*cos(a)
        if mode==15: return max(0.,min(1.,(1-abs(u)-.72*abs(v+.25*u))*10))
        return max(0.,min(1.,(1-abs(u))*8))*max(0.,min(1.,(.18+.32*abs(cos(t*3+phase*6.2831853))-abs(v))*8))
    if mode==17: return exp(-r2*1.5)*max(0.,min(1.,.45+.35*sin(x*7+y*3+phase*6.2831853)+.2*cos(y*11-x*4)))
    if mode==18: return exp(-r2*2)*grain
    if mode==19:
        pulse=.85+.25*sin(t*.6+phase*6.2831853);edge=1+.28*sin(atan2(y,x)*5+phase*6.2831853)
        return exp(-(sqrt(r2)/max(.2,pulse*edge))**4*1.2)
    if mode==20:
        return exp(-x*x*32-abs(y)*.18)*(.35+.65*abs(sin(y*4+phase*6.2831853)))
    if mode==21:
        streak=exp(-y*y*120)*exp(-abs(x)*.65)*.65
        core=exp(-r2*2.5)*.45
        ghost=exp(-((x-.85)**2+y*y)*2)*.35
        return streak+core+ghost
    if mode==22:
        u=x-.5*sin(t*.22+phase*6.2831853)
        v=y-.25*cos(t*.17+phase2*6.2831853)
        return (exp(-(u*u*.55+v*v*.35)*1.2)*.55
                +exp(-((u+.55)**2*.8+(v-.45)**2*.65))*.35
                +exp(-((u-.5)**2*.7+(v+.55)**2*.5))*.25)
    if mode==23:
        speck=exp(-r2*5)*(.25+.75*abs(sin(t*1.7+phase*6.2831853)))
        scratch=exp(-x*x*70-abs(y)*.08)*.12
        return speck+scratch
    return exp(-r2*3)

def blend_reference(base, color, amount, mode):
    """Straight RGB reference; legacy additive intentionally remains unclamped."""
    if mode == 0: return tuple(c+(s-c)*amount for c,s in zip(base,color))
    if mode == 2: return tuple(c+(1-c)*s*amount for c,s in zip(base,color))
    if mode == 3: return tuple(c+(c*s-c)*amount for c,s in zip(base,color))
    return tuple(c+s*amount for c,s in zip(base,color))

def sample_reference(ident, params, uv, seconds, aspect=16/9, base=(0.,0.,0.)):
    """Small numeric fixture oracle, deliberately not a frame renderer."""
    mode=PARTICLE_IDS[ident];p=defaults(ident);p.update(params)
    if p["density"]<=0 or seconds<p["start"] or seconds>=p["end"]: return base
    t=seconds-p["start"];grid=2+DARK_GRIDS.get(mode,6)*p["density"]/100;angle=p["direction"]*pi/180
    qx=uv[0]*grid*aspect-cos(angle)*t*p["speed"];qy=uv[1]*grid-sin(angle)*t*p["speed"]
    bx,by=floor(qx),floor(qy); glow=0.
    for oy in (-1,0,1):
        for ox in (-1,0,1):
            x,y=bx+ox,by+oy;h=_hash(x,y,p["seed"],0);h2=_hash(x,y,p["seed"],1)
            phase=((t+h*p["lifetime"])/p["lifetime"])%1
            env=1. if p["fade"]==0 else min(1.,phase*p["lifetime"]/p["fade"],(1-phase)*p["lifetime"]/p["fade"])
            radius=p["size"]*grid*(1+p["size_variance"]/100*(h2-.5))
            dx=(qx-x-.2-.6*h)/radius;dy=(qy-y-.2-.6*h2)/radius
            twinkle=1. if p["twinkle"]==0 else .55+.45*sin(t*p["twinkle"]*6.2831853+h*6.2831853)
            glow+=(_shape(mode,dx,dy,t,h,p["points"],h2,_hash(x,y,p["seed"],floor(t*30)+2))+p["glow"]*.15*exp(-(dx*dx+dy*dy)*.5))*env*twinkle
    amount=min(1.,max(0.,glow*p["opacity"]))
    return blend_reference(base, tuple(p[c] for c in ("red","green","blue")), amount, p["blend_mode"])

_SOURCE = r'''
__device__ float phash(int x,int y,float seed,unsigned int salt) {
 unsigned int h=(unsigned int)x*1664525u+(unsigned int)y*1013904223u+(unsigned int)seed*374761393u+salt*668265263u;
 h=(h^(h>>13))*1274126177u; return (h>>8)/16777216.f;
}
extern "C" __global__ void particle_overlay(const float4* src,float4* out,int width,int height,int mode,
 float t,float density,float size,float variance,float speed,float direction,float seed,float lifetime,float fade,
 float opacity,float red,float green,float blue,float glow,float twinkle,float points,float blend_mode) {
 long long i=(long long)blockIdx.x*blockDim.x+threadIdx.x;if(i>=(long long)width*height)return;
 float grid_scale=6.f; if(mode==12)grid_scale=30.f; if(mode==13)grid_scale=20.f; if(mode==14)grid_scale=7.f; if(mode==15)grid_scale=25.f; if(mode==16)grid_scale=15.f; if(mode==17)grid_scale=24.f; if(mode==18)grid_scale=420.f; if(mode==19)grid_scale=10.f; if(mode==20)grid_scale=18.f; if(mode==21)grid_scale=4.f; if(mode==22)grid_scale=6.f; if(mode==23)grid_scale=38.f;
 float grid=2.f+grid_scale*density/100.f,angle=direction*.01745329252f;
 float qx=((i%width)+.5f)/height*grid-cosf(angle)*t*speed;
 float qy=((i/width)+.5f)/height*grid-sinf(angle)*t*speed;
 int bx=(int)floorf(qx),by=(int)floorf(qy);float amount=0.f;
 for(int oy=-1;oy<=1;oy++)for(int ox=-1;ox<=1;ox++){
  int x=bx+ox,y=by+oy;float h=phash(x,y,seed,0),h2=phash(x,y,seed,1);
  float phase=t/lifetime+h;phase-=floorf(phase);
  float env=fade<=0.f?1.f:fminf(1.f,fminf(phase*lifetime/fade,(1.f-phase)*lifetime/fade));
  float radius=size*grid*(1.f+variance/100.f*(h2-.5f));
  float dx=(qx-x-.2f-.6f*h)/radius,dy=(qy-y-.2f-.6f*h2)/radius,r2=dx*dx+dy*dy;
  float shape=expf(-r2*3.f);
  if(mode==0||mode==1){shape=expf(-fabsf(dx*dy)*16.f-sqrtf(r2)*1.5f);
   if(points>5.f){float distance=fminf(fabsf(dy),fminf(fabsf(-.8660254f*dx+.5f*dy),fabsf(.8660254f*dx+.5f*dy)));
    shape=expf(-distance*sqrtf(r2)*16.f-sqrtf(r2)*1.5f);}}
  else if(mode==4)shape=expf(-r2*2.f)*.5f+expf(-fabsf(sqrtf(r2)-.8f)*12.f)*.3f;
  else if(mode==7||mode==10)shape=expf(-dx*dx*25.f-dy*dy*.12f);
  else if(mode==9)shape=expf(-r2*.25f)*.35f;
  else if(mode==11){float a=t+h*6.2831853f,u=dx*cosf(a)-dy*sinf(a),v=dx*sinf(a)+dy*cosf(a);
   shape=fminf(1.f,fmaxf(0.f,(1.f-fabsf(u))*8.f))*fminf(1.f,fmaxf(0.f,(.45f-fabsf(v))*8.f));}
  else if(mode==12)shape=expf(-r2*5.f);
  else if(mode==13)shape=expf(-r2*1.8f)*fminf(1.f,fmaxf(0.f,.72f+.28f*sinf(dx*5.f+dy*3.f+h*6.2831853f)));
  else if(mode==14){float u=dx-.55f*sinf(t*.3f+h*6.2831853f),v=dy-.45f*cosf(t*.23f+h2*6.2831853f);shape=(expf(-(u*u+v*v)*.5f)+.55f*expf(-((u+.65f)*(u+.65f)+(v-.35f)*(v-.35f))*.9f))*.55f;}
  else if(mode==15||mode==16){float a=t*(mode==15?1.7f:1.f)+h*6.2831853f,u=dx*cosf(a)-dy*sinf(a),v=dx*sinf(a)+dy*cosf(a);
   if(mode==15)shape=fminf(1.f,fmaxf(0.f,(1.f-fabsf(u)-.72f*fabsf(v+.25f*u))*10.f));
   else shape=fminf(1.f,fmaxf(0.f,(1.f-fabsf(u))*8.f))*fminf(1.f,fmaxf(0.f,(.18f+.32f*fabsf(cosf(t*3.f+h*6.2831853f))-fabsf(v))*8.f));}
  else if(mode==17)shape=expf(-r2*1.5f)*fminf(1.f,fmaxf(0.f,.45f+.35f*sinf(dx*7.f+dy*3.f+h*6.2831853f)+.2f*cosf(dy*11.f-dx*4.f)));
  else if(mode==18)shape=expf(-r2*2.f)*phash(x,y,seed,(unsigned int)floorf(t*30.f)+2u);
  else if(mode==19){float pulse=.85f+.25f*sinf(t*.6f+h*6.2831853f),edge=1.f+.28f*sinf(atan2f(dy,dx)*5.f+h*6.2831853f);shape=expf(-powf(sqrtf(r2)/fmaxf(.2f,pulse*edge),4.f)*1.2f);}
  else if(mode==20)shape=expf(-dx*dx*32.f-fabsf(dy)*.18f)*(.35f+.65f*fabsf(sinf(dy*4.f+h*6.2831853f)));
  else if(mode==21){float streak=expf(-dy*dy*120.f)*expf(-fabsf(dx)*.65f)*.65f;float core=expf(-r2*2.5f)*.45f;float ghost=expf(-((dx-.85f)*(dx-.85f)+dy*dy)*2.f)*.35f;shape=streak+core+ghost;}
  else if(mode==22){float u=dx-.5f*sinf(t*.22f+h*6.2831853f),v=dy-.25f*cosf(t*.17f+h2*6.2831853f);shape=expf(-(u*u*.55f+v*v*.35f)*1.2f)*.55f+expf(-((u+.55f)*(u+.55f)*.8f+(v-.45f)*(v-.45f)*.65f))*.35f+expf(-((u-.5f)*(u-.5f)*.7f+(v+.55f)*(v+.55f)*.5f))*.25f;}
  else if(mode==23){float speck=expf(-r2*5.f)*(.25f+.75f*fabsf(sinf(t*1.7f+h*6.2831853f)));float scratch=expf(-dx*dx*70.f-fabsf(dy)*.08f)*.12f;shape=speck+scratch;}
  float blink=twinkle<=0.f?1.f:.55f+.45f*sinf(t*twinkle*6.2831853f+h*6.2831853f);
  amount+=(shape+glow*.15f*expf(-r2*.5f))*env*blink;
 }
 amount=fminf(1.f,fmaxf(0.f,amount*opacity));float4 c=src[i];
 if(blend_mode==0.f)out[i]=make_float4(c.x+(red-c.x)*amount,c.y+(green-c.y)*amount,c.z+(blue-c.z)*amount,c.w);
 else if(blend_mode==2.f)out[i]=make_float4(c.x+(1.f-c.x)*red*amount,c.y+(1.f-c.y)*green*amount,c.z+(1.f-c.z)*blue*amount,c.w);
 else if(blend_mode==3.f)out[i]=make_float4(c.x+(c.x*red-c.x)*amount,c.y+(c.y*green-c.y)*amount,c.z+(c.z*blue-c.z)*amount,c.w);
 else out[i]=make_float4(c.x+red*amount,c.y+green*amount,c.z+blue*amount,c.w);
}
'''
@cache
def _kernel(): return cuda().RawKernel(_SOURCE,"particle_overlay")

def apply(pixels, effect: ParticleEffect, frame):
    cp=cuda();source=rgba(pixels);p=effect.settings(frame);seconds=frame/30
    if p["density"]==0 or p["opacity"]==0 or not p["start"]<=seconds<p["end"]:return source
    # RawKernel uses packed float4 indexing; flips can produce negative strides.
    source=cp.ascontiguousarray(source)
    height,width=source.shape[:2];out=cp.empty_like(source)
    names=("density","size","size_variance","speed","direction","seed","lifetime","fade","opacity","red","green","blue","glow","twinkle","points","blend_mode")
    _kernel()(((width*height+255)//256,), (256,), (source,out,cp.int32(width),cp.int32(height),cp.int32(PARTICLE_IDS[effect.id]),
        cp.float32(seconds-p["start"]),*(cp.float32(p[k]) for k in names)))
    return out
