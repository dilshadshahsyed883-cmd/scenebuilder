"""Native shape figures and rectangular source masks, composited entirely on CUDA.

Small numeric reference functions are deterministic geometry fixtures, never
pixel/video fallbacks. Unsupported native shape/mask families fail validation.
"""
from dataclasses import dataclass
from functools import cache
from math import cos, sin, radians, hypot, isfinite
from .contract import cuda, rgba
from .canvas import fitted_rect


def number(value, label, low, high):
    if type(value) not in (int, float) or not isfinite(value) or not low <= value <= high:
        raise ValueError(f"Unsupported GPU canvas {label}")
    return float(value)


def color(value, label, *, empty=False):
    if empty and value == "": return (0., 0., 0., 0.)
    if not isinstance(value, str) or len(value) not in (7,9) or not value.startswith('#'):
        raise ValueError(f"Invalid canvas {label} color")
    try: raw = bytes.fromhex(value[1:])
    except ValueError as exc: raise ValueError(f"Invalid canvas {label} color") from exc
    return tuple(c/255 for c in (*raw, 255)[:4]) if len(raw)==3 else tuple(c/255 for c in raw)


@dataclass(frozen=True)
class Rectangle:
    width: float
    height: float
    radius: float
    fill: tuple
    stroke: tuple
    stroke_width: float
    kind: str = "square"
    size: float = .35
    stroke_present: bool = False


SHAPE_KINDS = ("square", "circle", "triangle", "parallelogram", "trapezoid", "line", "arrow")


def parse_shape(spec):
    if not isinstance(spec, dict) or set(spec)-{'kind','size','width','height','cornerRadius','fill','stroke','strokeWidth'}:
        raise ValueError("Unsupported GPU canvas shape parameters")
    kind = spec.get('kind','square')
    if kind not in SHAPE_KINDS:
        raise ValueError("Unsupported GPU canvas shape kind")
    size = number(spec.get('size',.35),'shape size',.01,2)
    width = number(spec.get('width',0),'shape width',0,2)
    height = number(spec.get('height',0),'shape height',0,2)
    radius = number(spec.get('cornerRadius',0),'shape cornerRadius',0,.5)
    fill = color(spec.get('fill','#ffffff'),'shape fill',empty=True)
    stroke = color(spec.get('stroke',''),'shape stroke',empty=True)
    rule = number(spec.get('strokeWidth',.012),'shape strokeWidth',0,.5)
    # Width=0 is the existing native square's frame-height size.
    return Rectangle(width if width else size*1080/1920, height if height else size,
                     radius,fill,stroke,rule,kind,size,bool(spec.get("stroke","")))


@dataclass(frozen=True)
class RectangleMask:
    x: float = 0
    y: float = 0
    width: float = .75
    height: float = .5
    rotation: float = 0
    roundness: float = 0
    feather: float = 0
    invert: bool = False
    shape: str = "rectangle"
    expansion: float = 0
    opacity: float = 1


MASK_SHAPES = ("linear", "mirror", "circle", "rectangle", "heart", "star")


def parse_mask(spec):
    if spec is None: return None
    if not isinstance(spec,dict) or set(spec)-{'shape','x','y','width','height','rotation','roundness','feather','invert','expansion','opacity'}:
        raise ValueError("Unsupported GPU canvas mask parameters")
    shape = spec.get('shape', 'circle')
    if shape not in MASK_SHAPES: raise ValueError("Unsupported native GPU mask shape")
    width, height = {"linear": (1, 1), "mirror": (1, .33),
                     "rectangle": (.8, .5)}.get(shape, (.66, .66))
    if type(spec.get('invert',False)) is not bool: raise ValueError("Invalid canvas mask invert")
    return RectangleMask(
        number(spec.get('x',0),'mask x',-2,2), number(spec.get('y',0),'mask y',-2,2),
        number(spec.get('width',width),'mask width',.01,4), number(spec.get('height',height),'mask height',.01,4),
        number(spec.get('rotation',0),'mask rotation',-1e6,1e6), number(spec.get('roundness',0),'mask roundness',0,1),
        number(spec.get('feather',0),'mask feather',0,1),spec.get('invert',False),shape,
        number(spec.get('expansion',0),'mask expansion',-1,1), number(spec.get('opacity',1),'mask opacity',0,1))


def rounded_distance(x, y, half_width, half_height, radius):
    radius=max(0,min(radius,half_width,half_height))
    dx,dy=abs(x)-half_width+radius,abs(y)-half_height+radius
    return hypot(max(dx,0),max(dy,0))+min(max(dx,dy),0)-radius


def mask_coverage(spec, u, v, source_width, source_height, pixel=1/1080):
    """The native core::mask rectangular signed-distance formula, for fixtures."""
    short=min(source_width,source_height)
    dx=(u-.5-spec.x)*source_width/short;dy=(v-.5-spec.y)*source_height/short
    a=radians(spec.rotation);x=dx*cos(a)+dy*sin(a);y=-dx*sin(a)+dy*cos(a)
    radius=spec.roundness*min(spec.width,spec.height)/2
    hw, hh = spec.width/2, spec.height/2
    if spec.shape == "linear":
        d = y
    elif spec.shape == "mirror":
        d = abs(y)-hh
    elif spec.shape == "circle":
        k0, k1 = hypot(x/hw,y/hh), hypot(x/(hw*hw),y/(hh*hh))
        d = k0*(k0-1)/k1 if k1 > 1e-9 else -min(hw,hh)
    elif spec.shape == "heart":
        qx, qy = abs(x/hw*.6035534), .5517767-y/hh*.5517767
        m = max(qx+qy,0)*.5
        d = (hypot(qx-.25,qy-.75)-2**.5/4 if qx+qy>1 else
             min(hypot(qx,qy-1),hypot(qx-m,qy-m))*((qx>qy)-(qx<qy)))
        d *= min(hw/.6035534,hh/.5517767)
    elif spec.shape == "star":
        qx,qy=abs(x/hw),-y/hh
        for kx in (.809017,-.809017):
            f=2*max(0,kx*qx-.58778524*qy)
            qx-=f*kx; qy+=f*.58778524
        qx=abs(qx); qy-=1
        bx,by=.45*.58778524,.45*.809017-1
        t=min(1,max(0,(qx*bx+qy*by)/(bx*bx+by*by)))
        s=qy*bx-qx*by
        d=hypot(qx-bx*t,qy-by*t)*((s>0)-(s<0))*min(hw,hh)
    else:
        d=rounded_distance(x,y,hw,hh,radius)
    d -= spec.expansion
    band=max(spec.feather*.5,pixel,1e-6)
    t=min(max((d+band*.5)/band,0),1)
    kept=1-t*t*(3-2*t)
    coverage = 1-kept if spec.invert else kept
    return 1-spec.opacity*(1-coverage)


_SOURCE=r'''
__device__ float rounded_distance(float x,float y,float hw,float hh,float radius) {
    radius=fminf(fmaxf(radius,0.f),fminf(hw,hh));
    float dx=fabsf(x)-hw+radius,dy=fabsf(y)-hh+radius;
    return hypotf(fmaxf(dx,0.f),fmaxf(dy,0.f))+fminf(fmaxf(dx,dy),0.f)-radius;
}
__device__ float smooth(float low,float high,float value) {
    float t=fminf(fmaxf((value-low)/(high-low),0.f),1.f);return t*t*(3.f-2.f*t);
}
__device__ float segment_distance(float x,float y,float ax,float ay,float bx,float by) {
    float dx=bx-ax,dy=by-ay;
    float t=fminf(1.f,fmaxf(0.f,((x-ax)*dx+(y-ay)*dy)/fmaxf(dx*dx+dy*dy,1e-12f)));
    return hypotf(x-ax-t*dx,y-ay-t*dy);
}
__device__ float polygon_distance(float x,float y,const float* vx,const float* vy,int n) {
    float d=1e20f; bool inside=false;
    for(int i=0,j=n-1;i<n;j=i++) {
        d=fminf(d,segment_distance(x,y,vx[j],vy[j],vx[i],vy[i]));
        if((vy[i]>y)!=(vy[j]>y) && x<(vx[j]-vx[i])*(y-vy[i])/(vy[j]-vy[i])+vx[i]) inside=!inside;
    }
    return inside?-d:d;
}
extern "C" __global__ void canvas_rectangle(float4* out,int w,int h,float fw,float fh,float radius,
    float fr,float fg,float fb,float fa,float sr,float sg,float sb,float sa,float stroke,
    int kind,float size,int stroke_present) {
    long long i=(long long)blockIdx.x*blockDim.x+threadIdx.x;if(i>=(long long)w*h)return;
    float x=(int)(i%w)+.5f-w*.5f,y=(int)(i/w)+.5f-h*.5f;
    float side=size*h,half=side*.5f,pxstroke=stroke>0.f?fmaxf(stroke*h,1.f):0.f;
    float d=rounded_distance(x,y,fw*w*.5f,fh*h*.5f,radius*h);
    if(kind==1) d=hypotf(x,y)-half;
    else if(kind>=2&&kind<=4) {
        float hh=side*(kind==2?.866f:.6f)*.5f,lean=side*.2f;
        float vx[4],vy[4];int n=4;
        if(kind==2){vx[0]=0;vy[0]=-hh;vx[1]=half;vy[1]=hh;vx[2]=-half;vy[2]=hh;n=3;}
        else {vx[0]=-half+lean;vy[0]=-hh;vx[1]=kind==3?half:half-lean;vy[1]=-hh;
              vx[2]=kind==3?half-lean:half;vy[2]=hh;vx[3]=-half;vy[3]=hh;}
        d=polygon_distance(x,y,vx,vy,n);
    }
    if(kind>=5) {
        if(pxstroke<=0.f){out[i]=make_float4(0,0,0,0);return;}
        float tip=half-pxstroke*.5f;
        float dist=segment_distance(x,y,-tip,0,tip,0);
        if(kind==6){
            float arm=fmaxf(pxstroke*4.f,side*.18f)*.5f;
            dist=fminf(dist,segment_distance(x,y,tip-arm,-arm,tip,0));
            dist=fminf(dist,segment_distance(x,y,tip,0,tip-arm,arm));
        }
        float a=(1.f-smooth(-.5f,.5f,dist-pxstroke*.5f))*(stroke_present?sa:fa);
        out[i]=a>0.f?make_float4(stroke_present?sr:fr,stroke_present?sg:fg,stroke_present?sb:fb,a):make_float4(0,0,0,0);
        return;
    }
    float fill=(1.f-smooth(-.5f,.5f,d))*fa;
    float rule=stroke>0.f&&sa>0.f?(1.f-smooth(-.5f,.5f,fabsf(d)-pxstroke*.5f))*sa:0.f;
    float alpha=rule+fill*(1-rule);
    out[i]=alpha>0.f?make_float4((sr*rule+fr*fill*(1-rule))/alpha,(sg*rule+fg*fill*(1-rule))/alpha,
        (sb*rule+fb*fill*(1-rule))/alpha,alpha):make_float4(0,0,0,0);
}
// Same signed-distance formulas and shape order as concat-core::mask.
__device__ float mask_distance(int kind,float x,float y,float hw,float hh,float radius) {
    if(kind==0)return y;
    if(kind==1)return fabsf(y)-hh;
    if(kind==2){
        float k0=hypotf(x/hw,y/hh),k1=hypotf(x/(hw*hw),y/(hh*hh));
        return k1>1e-9f?k0*(k0-1.f)/k1:-fminf(hw,hh);
    }
    if(kind==4){
        float qx=fabsf(x/hw*.6035534f),qy=.5517767f-y/hh*.5517767f;
        float m=fmaxf(qx+qy,0.f)*.5f;
        float d=qx+qy>1.f?hypotf(qx-.25f,qy-.75f)-.35355339f:
            fminf(hypotf(qx,qy-1.f),hypotf(qx-m,qy-m))*((qx>qy)-(qx<qy));
        return d*fminf(hw/.6035534f,hh/.5517767f);
    }
    if(kind==5){
        float qx=fabsf(x/hw),qy=-y/hh;
        for(int i=0;i<2;i++){
            float kx=i==0?.809017f:-.809017f;
            float d=2.f*fmaxf(0.f,kx*qx-.58778524f*qy);
            qx-=d*kx;qy+=d*.58778524f;
        }
        qx=fabsf(qx);qy-=1.f;
        float bx=.45f*.58778524f,by=.45f*.809017f-1.f;
        float t=fminf(1.f,fmaxf(0.f,(qx*bx+qy*by)/(bx*bx+by*by)));
        float s=qy*bx-qx*by;
        return hypotf(qx-bx*t,qy-by*t)*((s>0.f)-(s<0.f))*fminf(hw,hh);
    }
    return rounded_distance(x,y,hw,hh,radius);
}
extern "C" __global__ void canvas_mask(const float4* src,float4* out,int w,int h,
    float fw,float fh,float mx,float my,float hw,float hh,float co,float si,float radius,float band,float expansion,float opacity,int invert,int kind) {
    long long i=(long long)blockIdx.x*blockDim.x+threadIdx.x;if(i>=(long long)w*h)return;
    float shortside=fminf(fw,fh);
    float dx=((int)(i%w)+.5f-w*.5f-mx*fw)/shortside;
    float dy=((int)(i/w)+.5f-h*.5f-my*fh)/shortside;
    float d=mask_distance(kind,dx*co+dy*si,-dx*si+dy*co,hw,hh,radius)-expansion;
    float kept=1.f-smooth(-band*.5f,band*.5f,d);if(invert)kept=1.f-kept;
    float4 value=src[i];value.w*=1.f-opacity*(1.f-kept);out[i]=value;
}
'''
@cache
def _shape_kernel(): return cuda().RawKernel(_SOURCE,'canvas_rectangle')
@cache
def _mask_kernel(): return cuda().RawKernel(_SOURCE,'canvas_mask')


def render_shape(shape, width, height):
    cp=cuda();out=cp.empty((height,width,4),dtype=cp.float32)
    _shape_kernel()(((width*height+255)//256,),(256,),
        (out,cp.int32(width),cp.int32(height),*(cp.float32(x) for x in
         (shape.width,shape.height,shape.radius,*shape.fill,*shape.stroke,shape.stroke_width)),
         cp.int32(SHAPE_KINDS.index(shape.kind)),cp.float32(shape.size),cp.int32(shape.stroke_present)))
    return out


def shape_mask_box(shape, width, height):
    """Logical vector bounds in the existing CUDA shape painter's coordinates."""
    side = shape.size * height
    if shape.kind == "square":
        return max(1., shape.width*width), max(1., shape.height*height)
    if shape.kind == "circle":
        return max(1., side), max(1., side)
    if shape.kind in ("triangle", "parallelogram", "trapezoid"):
        return max(1., side), max(1., side*(.866 if shape.kind == "triangle" else .6))
    stroke = max(shape.stroke_width*height,1.) if shape.stroke_width>0 else 0.
    return max(1.,side), max(1.,stroke if shape.kind == "line" else max(stroke*4,side*.18))


def apply_mask(pixels, spec, source_size, scale=1, *, box_size=None):
    cp=cuda();source=rgba(pixels);h,w=source.shape[:2]
    if box_size is None:
        _,_,fw,fh=fitted_rect(*source_size,w,h)
    else:
        fw,fh=box_size
    a=radians(spec.rotation)
    band=max(spec.feather*.5,1/(min(fw,fh)*max(scale,.0001)),1e-6)
    out=cp.empty(source.shape,dtype=cp.float32)
    _mask_kernel()(((w*h+255)//256,),(256,),
        (cp.ascontiguousarray(source),out,cp.int32(w),cp.int32(h),
         *(cp.float32(x) for x in (fw,fh,spec.x,spec.y,spec.width/2,spec.height/2,cos(a),sin(a),
             spec.roundness*min(spec.width,spec.height)/2,band,spec.expansion,spec.opacity)),cp.int32(spec.invert),cp.int32(MASK_SHAPES.index(spec.shape))))
    return out
