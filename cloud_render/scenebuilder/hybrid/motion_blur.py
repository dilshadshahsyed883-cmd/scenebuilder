"""CUDA directional Gaussian blur matching the native Motion Blur control range.

The effect operates on the source surface before placement, with alpha-correct
sampling. Length and angle are the existing native package parameters.
"""
from functools import cache
from math import cos, sin, radians
from .contract import cuda, rgba

_SOURCE = r'''
__device__ float4 mix4(float4 a,float4 b,float t) {
    return make_float4(a.x+(b.x-a.x)*t,a.y+(b.y-a.y)*t,a.z+(b.z-a.z)*t,a.w+(b.w-a.w)*t);
}
__device__ float4 premul(float4 a) {
    return make_float4(a.x*a.w,a.y*a.w,a.z*a.w,a.w);
}
__device__ float4 sample(const float4* src,int w,int h,float x,float y) {
    x=fminf(fmaxf(x,0.f),w-1.f); y=fminf(fmaxf(y,0.f),h-1.f);
    int ix=(int)floorf(x),iy=(int)floorf(y);
    int jx=min(ix+1,w-1),jy=min(iy+1,h-1);
    return mix4(mix4(premul(src[(long long)iy*w+ix]),premul(src[(long long)iy*w+jx]),x-ix),
                mix4(premul(src[(long long)jy*w+ix]),premul(src[(long long)jy*w+jx]),x-ix),y-iy);
}
extern "C" __global__ void motion_blur(const float4* src,float4* dst,int w,int h,
                                       float length,float dx,float dy) {
    long long i=(long long)blockIdx.x*blockDim.x+threadIdx.x;
    if(i>=(long long)w*h)return;
    float x=i%w,y=i/w;
    float4 acc=make_float4(0,0,0,0);
    float total=0;
    // Symmetric Gaussian samples over six sigma. Centered sampling means
    // reversing the direction leaves the same result as the native effect.
    for(int k=-16;k<=16;k++){
        float z=3.f*k/16.f, weight=expf(-.5f*z*z);
        float4 a=sample(src,w,h,x+dx*z*length,y+dy*z*length);
        acc.x+=a.x*weight; acc.y+=a.y*weight;
        acc.z+=a.z*weight; acc.w+=a.w*weight; total+=weight;
    }
    dst[i]=acc.w>1e-6f?make_float4(acc.x/acc.w,acc.y/acc.w,acc.z/acc.w,acc.w/total)
                        :make_float4(0,0,0,0);
}
extern "C" __global__ void animation_blur(const float4* src,float4* dst,int w,int h,
                                           float dx,float dy,float zoom,float angle,float aspect,float stretch_ratio) {
    long long i=(long long)blockIdx.x*blockDim.x+threadIdx.x;
    if(i>=(long long)w*h)return;
    float ar=(float)w/h, fx=fmaxf(1.f,aspect/ar), fy=fmaxf(1.f,ar/aspect);
    float x=((float)(i%w)+.5f)/w-.5f, y=((float)(i/w)+.5f)/h-.5f;
    float4 acc=make_float4(0,0,0,0);
    for(int k=0;k<17;k++){
        float t=(k-8)/16.f, a=-angle*t, z=expf(-zoom*t);
        float px=(x-dx*fx*t)*ar, py=y-dy*fy*t;
        float u=((px*cosf(a)-py*sinf(a)/stretch_ratio)*z/ar+.5f)*w-.5f;
        float v=((px*sinf(a)*stretch_ratio+py*cosf(a))*z+.5f)*h-.5f;
        float4 c=sample(src,w,h,u,v);
        // Composite Simpson integration; match the native WGSL tap weights.
        float weight=(k==0||k==16)?1.f:((k%2)?4.f:2.f);
        acc.x+=weight*c.x;acc.y+=weight*c.y;acc.z+=weight*c.z;acc.w+=weight*c.w;
    }
    float denominator=fmaxf(acc.w,48e-6f);
    dst[i]=make_float4(acc.x/denominator,acc.y/denominator,acc.z/denominator,acc.w/48.f);
}
'''

@cache
def _kernel():
    return cuda().RawKernel(_SOURCE, "motion_blur")


def apply_motion_blur(pixels, length, angle):
    if not 2 <= length <= 60 or not -90 <= angle <= 90:
        raise ValueError("Motion Blur parameters outside native bounds")
    cp=cuda()
    src=cp.ascontiguousarray(rgba(pixels))
    h,w=src.shape[:2]
    dst=cp.empty_like(src)
    a=radians(angle)
    _kernel()(((w*h+255)//256,),(256,),
              (src,dst,cp.int32(w),cp.int32(h),cp.float32(length),
               cp.float32(cos(a)),cp.float32(-sin(a))))
    return dst


@cache
def _animation_kernel():
    return cuda().RawKernel(_SOURCE, "animation_blur")


def apply_animation_blur(pixels, before, after, center, strength, aspect):
    """Approximate a centered shutter from the actual placement motion."""
    from math import log
    strength=max(0.,min(1.,strength))
    scale=max(center.scale,.0001)
    a=radians(center.rotation_degrees)
    x=(after.pan_x-before.pan_x)*aspect
    y=after.pan_y-before.pan_y
    clamp=lambda value, limit: max(-limit,min(limit,value))
    dx=clamp((x*cos(a)+y*sin(a))/aspect/scale/max(center.stretch_x,.1)*strength,2.)
    dy=clamp((-x*sin(a)+y*cos(a))/scale/max(center.stretch_y,.1)*strength,2.)
    zoom=clamp(log(max(after.scale,.0001)/max(before.scale,.0001))*strength,2.)
    angle=radians(clamp((after.rotation_degrees-before.rotation_degrees)*strength,180.))
    if max(abs(dx),abs(dy),abs(zoom),abs(angle))<1e-7:
        return pixels
    cp=cuda()
    src=cp.ascontiguousarray(rgba(pixels))
    h,w=src.shape[:2]
    dst=cp.empty_like(src)
    _animation_kernel()(((w*h+255)//256,),(256,),
        (src,dst,cp.int32(w),cp.int32(h),*(cp.float32(v) for v in (dx,dy,zoom,angle,aspect,
            clamp(center.stretch_x/center.stretch_y,100.)))))
    return dst
