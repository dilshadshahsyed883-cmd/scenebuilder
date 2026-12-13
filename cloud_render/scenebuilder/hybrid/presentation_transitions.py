"""Native crosswarp, flip, linear-blur and reflected card-swap CUDA transitions.

Independent implementations with matching desktop WGSL formulas. These are
native counterparts, not a claim of pixel-identical Remotion output.
"""
from functools import cache
from math import isfinite
from .contract import cuda, rgba

PRESENTATION_KINDS = {"crosswarp": 0, "flip": 1, "linear-blur": 2, "swap": 3}
PRESENTATION_IDS = {"concat." + name: name for name in PRESENTATION_KINDS}

_SOURCE = r'''
__device__ float4 pb(float4 a,float4 b,float p) {
    float aw=a.w*(1.f-p),bw=b.w*p,alpha=aw+bw;
    if(alpha<=1e-6f)return make_float4(0,0,0,0);
    return make_float4((a.x*aw+b.x*bw)/alpha,(a.y*aw+b.y*bw)/alpha,(a.z*aw+b.z*bw)/alpha,alpha);
}
__device__ float4 ps(const float4* src,float u,float v,int w,int h) {
    float x=fminf(1.f,fmaxf(0.f,u))*(w-1),y=fminf(1.f,fmaxf(0.f,v))*(h-1);
    int x0=(int)floorf(x),y0=(int)floorf(y),x1=min(x0+1,w-1),y1=min(y0+1,h-1);
    return pb(pb(src[y0*w+x0],src[y0*w+x1],x-x0),pb(src[y1*w+x0],src[y1*w+x1],x-x0),y-y0);
}
extern "C" __global__ void presentation(const float4* a,const float4* b,float4* out,int w,int h,int kind,float p,float k) {
    long long i=(long long)blockIdx.x*blockDim.x+threadIdx.x;
    if(i>=(long long)w*h)return;
    float u=((i%w)+.5f)/w,v=((i/w)+.5f)/h,e=sinf(p*3.14159265359f);
    float4 base=pb(a[i],b[i],p),value=base;
    if(kind==0) {
        float z=e*k*.55f;
        value=pb(ps(a,.5f+(u-.5f)*(1.f+z),.5f+(v-.5f)*(1.f-z),w,h),
                 ps(b,.5f+(u-.5f)*(1.f-z),.5f+(v-.5f)*(1.f+z),w,h),p);
    } else if(kind==1) {
        float face=fabsf(cosf(p*3.14159265359f)),x=.5f+(u-.5f)/fmaxf(face,.00001f);
        float4 turned=make_float4(0,0,0,0);
        if(x>=0.f&&x<=1.f&&face>.00001f) {
            turned=ps(p<.5f?a:b,x,v,w,h);float shade=.55f+.45f*face;
            turned.x*=shade;turned.y*=shade;turned.z*=shade;
        }
        value=pb(base,turned,k);
    } else if(kind==2) {
        float4 sum=make_float4(0,0,0,0);float radius=e*k*.08f;
        for(int tap=0;tap<9;tap++) {
            float x=u+((float)tap/8.f-.5f)*radius;
            float4 c=pb(ps(a,x,v,w,h),ps(b,x,v,w,h),p);
            sum.x+=c.x*c.w/9.f;sum.y+=c.y*c.w/9.f;sum.z+=c.z*c.w/9.f;sum.w+=c.w/9.f;
        }
        value=sum.w>1e-6f?make_float4(sum.x/sum.w,sum.y/sum.w,sum.z/sum.w,sum.w):make_float4(0,0,0,0);
    } else {
        float scale=1.f-.38f*e,ax=.5f+(u-(.5f-.65f*e))/scale,bx=.5f+(u-(.5f+.65f*e))/scale;
        float y=.5f+(v-.45f)/scale;
        if(v>.82f)y=1.f-(v-.82f)/scale;
        float4 aa=make_float4(0,0,0,0),bb=aa;
        if(ax>=0.f&&ax<=1.f&&y>=0.f&&y<=1.f)aa=ps(a,ax,y,w,h);
        if(bx>=0.f&&bx<=1.f&&y>=0.f&&y<=1.f)bb=ps(b,bx,y,w,h);
        if(v>.82f){float r=fmaxf(0.f,1.f-(v-.82f)/.18f)*.25f;aa.w*=r;bb.w*=r;}
        value=pb(base,pb(aa,bb,p),k*e);
    }
    out[i]=value;
}
'''

@cache
def _kernel():
    return cuda().RawKernel(_SOURCE, "presentation")

def render_presentation(outgoing, incoming, kind, progress, intensity=.7):
    if kind not in PRESENTATION_KINDS:
        raise ValueError("Unknown presentation transition")
    if any(type(x) not in (int,float) or not isfinite(x) or not 0<=x<=1 for x in (progress,intensity)):
        raise ValueError("Presentation progress/intensity must be finite fractions")
    a,b=rgba(outgoing),rgba(incoming)
    if a.shape!=b.shape:
        raise ValueError("Presentation surfaces must have equal dimensions")
    if progress==0:return a
    if progress==1:return b
    cp=cuda();h,w,_=a.shape;out=cp.empty_like(a)
    _kernel()(((w*h+255)//256,),(256,),
        (cp.ascontiguousarray(a),cp.ascontiguousarray(b),out,cp.int32(w),cp.int32(h),
         cp.int32(PRESENTATION_KINDS[kind]),cp.float32(progress),cp.float32(intensity)))
    return out
