"""Frame-accurate CUDA transitions on equally sized straight-alpha surfaces."""
from __future__ import annotations

from dataclasses import dataclass
from functools import cache
from math import exp, floor, isfinite

from .contract import FrameSpan, cuda, rgba
from .capcut_transitions import CAPCUT_IDS, CAPCUT_KINDS, render_capcut_transition
from .creative_transitions import CREATIVE_IDS, CREATIVE_KINDS, render_creative_transition
from .presentation_transitions import PRESENTATION_IDS, PRESENTATION_KINDS, render_presentation


TRANSITION_TIMINGS = frozenset(("linear", "easeIn", "easeOut", "easeInOut", "smoothstep", "spring"))
DEFAULT_SHUTTER_SAMPLES = 16
MIN_SHUTTER_SAMPLES = 2
MAX_SHUTTER_SAMPLES = 16
MAX_SHUTTER_ANGLE = 360.0


def split_transition_shutter_params(value):
    """Separate generic temporal-shutter controls from effect-specific parameters."""
    if not isinstance(value, dict):
        raise ValueError("Transition parameters must be an object")
    params = dict(value)
    angle = params.pop("shutter_angle", 0.0)
    samples = params.pop("shutter_samples", DEFAULT_SHUTTER_SAMPLES)
    if (type(angle) not in (int, float) or not isfinite(angle)
            or not 0.0 <= angle <= MAX_SHUTTER_ANGLE):
        raise ValueError("Transition shutter_angle must be finite and within 0..360 degrees")
    if (type(samples) not in (int, float) or not isfinite(samples)
            or int(samples) != samples
            or not MIN_SHUTTER_SAMPLES <= samples <= MAX_SHUTTER_SAMPLES):
        raise ValueError("Transition shutter_samples must be an integer within 2..16")
    return params, float(angle), int(samples)


def apply_timing(timing, progress):
    """Apply a deterministic, endpoint-exact transition timing curve."""
    if type(timing) is not str or timing not in TRANSITION_TIMINGS:
        raise ValueError("Unknown transition timing")
    t = min(1.0, max(0.0, float(progress)))
    if timing == "linear":
        return t
    if timing == "easeIn":
        return t * t
    if timing == "easeOut":
        return 1.0 - (1.0 - t) * (1.0 - t)
    if timing == "easeInOut":
        return 2.0 * t * t if t < 0.5 else 1.0 - ((-2.0 * t + 2.0) ** 2) / 2.0
    if timing == "smoothstep":
        return t * t * (3.0 - 2.0 * t)
    # Unit-mass critically damped spring response, normalized at t=1.
    # It stays monotonic and cannot overshoot beyond either source image.
    omega = 5.0
    denominator = 1.0 - (1.0 + omega) * exp(-omega)
    response = 1.0 - (1.0 + omega * t) * exp(-omega * t)
    return min(1.0, max(0.0, response / denominator)) if denominator > 1e-12 else t


_KINDS = {"dissolve": 0, "fade": 1, "wipe": 2, "slide": 3, "zoom": 4,
          "native-fade-black": 5, "native-fade-white": 6,
          "native-push": 205, "native-linear-wipe": 206}
_KINDS.update({slug: index + 7 for slug, index in CAPCUT_KINDS.items()})
_KINDS.update({slug: index + 100 for slug, index in CREATIVE_KINDS.items()})
NATIVE_PRESET_KINDS = {
    "cube": 207,
    "iris": 208,
    "film-burn": 209,
    "light-leak-transition": 210,
    "zoom-blur-transition": 211,
}
NATIVE_PRESET_IDS = {"concat." + slug: slug for slug in NATIVE_PRESET_KINDS}
_KINDS.update(NATIVE_PRESET_KINDS)
_KINDS.update({name: index+220 for name,index in PRESENTATION_KINDS.items()})

PROFESSIONAL_KINDS = {"cross-dissolve": 200, "dip-to-color": 201, "smooth-zoom": 202,
                      "motion-blur-slide": 203, "blur-dissolve": 204}
PROFESSIONAL_IDS = {"concat." + slug: slug for slug in PROFESSIONAL_KINDS}
_KINDS.update(PROFESSIONAL_KINDS)
_PRO_DEFAULTS = {"speed": 1., "direction": 0., "softness": 1., "dip_red": 0., "dip_green": 0., "dip_blue": 0., "strength": 60.}
_PRO_BOUNDS = {"speed": (.25, 4.), "direction": (0., 3.), "softness": (.1, 4.),
               "dip_red": (0., 1.), "dip_green": (0., 1.), "dip_blue": (0., 1.), "strength": (0., 100.)}
_PRO_ALLOWED = {"cross-dissolve": {"speed"}, "dip-to-color": {"speed", "dip_red", "dip_green", "dip_blue"},
                "smooth-zoom": {"speed"}, "motion-blur-slide": {"speed", "direction", "softness"},
                "blur-dissolve": {"speed", "softness", "strength"}}

_NATIVE_PRESET_DEFAULTS = {**_PRO_DEFAULTS, "softness": 15., "strength": 70.}
_NATIVE_PRESET_PARAMS = {
    "cube": {},
    "iris": {"softness": ("softness", 0., 100.)},
    "film-burn": {"heat": ("strength", 0., 100.)},
    "light-leak-transition": {"warmth": ("strength", 0., 100.)},
    "zoom-blur-transition": {"strength": ("strength", 0., 100.)},
}


def professional_controls(kind, value):
    if not isinstance(value, dict) or set(value) - _PRO_ALLOWED[kind]:
        raise ValueError("Unsupported professional transition controls")
    out = dict(_PRO_DEFAULTS)
    for key, v in value.items():
        lo, hi = _PRO_BOUNDS[key]
        if type(v) not in (int, float) or not isfinite(v) or not lo <= v <= hi or (key == "direction" and int(v) != v):
            raise ValueError("Invalid professional transition " + key)
        out[key] = float(v)
    return out


def native_preset_controls(kind, value):
    """Validate effect-package controls before dispatching the CUDA transition kernel."""
    allowed = _NATIVE_PRESET_PARAMS.get(kind)
    if allowed is None or not isinstance(value, dict) or set(value) - set(allowed):
        raise ValueError("Unsupported native transition controls")
    out = dict(_NATIVE_PRESET_DEFAULTS)
    for key, raw in value.items():
        target, lo, hi = allowed[key]
        if type(raw) not in (int, float) or not isfinite(raw) or not lo <= raw <= hi:
            raise ValueError("Invalid native transition " + key)
        out[target] = float(raw)
    return out


_DIRECTIONS = {"left": 0, "right": 1, "up": 2, "down": 3}
NATIVE_FADES = {"concat.fade-black": "native-fade-black",
                "concat.fade-white": "native-fade-white"}
NATIVE_TRANSITIONS = {**PRESENTATION_IDS, **NATIVE_FADES, **CAPCUT_IDS, **CREATIVE_IDS, **PROFESSIONAL_IDS,
                      **NATIVE_PRESET_IDS, "concat.push": "native-push",
                      "concat.linear-wipe": "native-linear-wipe"}


@dataclass(frozen=True)
class Transition:
    """A half-open overlap. Direction is the incoming frame's travel direction."""

    kind: str
    span: FrameSpan
    direction: str = "left"
    intensity: float | None = None
    params: tuple = ()
    timing: str = "linear"
    # Zero disables temporal sampling and preserves the original single-frame cost.
    shutter_angle: float = 0.0
    shutter_samples: int = DEFAULT_SHUTTER_SAMPLES

    def __post_init__(self) -> None:
        if type(self.kind) is not str or self.kind not in _KINDS:
            raise ValueError("Unknown transition kind")
        if type(self.timing) is not str or self.timing not in TRANSITION_TIMINGS:
            raise ValueError("Unknown transition timing")
        if (type(self.shutter_angle) not in (int, float) or not isfinite(self.shutter_angle)
                or not 0.0 <= self.shutter_angle <= MAX_SHUTTER_ANGLE):
            raise ValueError("Transition shutter_angle must be finite and within 0..360 degrees")
        if (type(self.shutter_samples) is not int
                or not MIN_SHUTTER_SAMPLES <= self.shutter_samples <= MAX_SHUTTER_SAMPLES):
            raise ValueError("Transition shutter_samples must be an integer within 2..16")
        if self.kind in PROFESSIONAL_KINDS:
            professional_controls(self.kind, dict(self.params))
        elif self.kind in NATIVE_PRESET_KINDS:
            native_preset_controls(self.kind, dict(self.params))
        elif self.kind in ("native-push", "native-linear-wipe"):
            params = dict(self.params)
            allowed = {"direction", "softness"} if self.kind == "native-linear-wipe" else {"direction"}
            softness = params.get("softness", 20)
            if (set(params) - allowed or params.get("direction", 0) not in (0, 1, 2, 3)
                    or type(softness) not in (int, float) or not isfinite(softness)
                    or not 0 <= softness <= 100):
                raise ValueError("Invalid native directional transition controls")
        elif self.params:
            from .creative_transitions import controls
            if self.kind not in CREATIVE_KINDS or self.kind == "clock-wipe":
                raise ValueError("Unsupported transition controls")
            values = dict(self.params)
            ripple_controls = {"amplitude", "frequency", "decay"}
            if self.kind == "ripple":
                if set(values) - ripple_controls:
                    raise ValueError("Unsupported ripple transition controls")
            elif set(values) & ripple_controls:
                raise ValueError("Ripple controls are only valid for the ripple transition")
            controls(values)
        if not isinstance(self.span, FrameSpan):
            raise TypeError("Expected a FrameSpan")
        if type(self.direction) is not str or self.direction not in _DIRECTIONS:
            raise ValueError("Unknown transition direction")
        if self.intensity is not None and (
                type(self.intensity) not in (float, int) or
                not isfinite(self.intensity) or not 0 <= self.intensity <= 1):
            raise ValueError("Transition intensity must be finite and in [0, 1]")

    def progress(self, frame_index: int) -> float:
        """Apply the selected curve to the existing half-open/legacy frame clock."""
        if type(frame_index) is not int or frame_index < 0:
            raise ValueError("Frame index must be a nonnegative integer")
        if frame_index < self.span.start:
            raw = 0.0
        elif (self.kind in NATIVE_FADES.values() or self.kind in ("native-push", "native-linear-wipe")
              or self.kind in PRESENTATION_KINDS
              or self.kind in CREATIVE_KINDS or self.kind in PROFESSIONAL_KINDS
              or self.kind in NATIVE_PRESET_KINDS):
            raw = min((frame_index - self.span.start) / (self.span.end - self.span.start), 1.0)
        else:
            last = self.span.end - 1
            raw = 1.0 if frame_index >= last else (frame_index - self.span.start) / (last - self.span.start)
        return apply_timing(self.timing, raw)


def temporal_sample_weights(frame_index, shutter_angle, shutter_samples, frame_count):
    """Return normalized integer-frame weights for a centered fractional-frame shutter.

    Each subframe sample is linearly reconstructed from its two neighboring
    rendered frames. Aggregating those contributions means at most three
    distinct timeline frames need rendering, regardless of sample count.
    """
    if type(frame_index) is not int or type(frame_count) is not int or frame_count < 1:
        raise ValueError("Temporal sampling requires an integer frame inside a nonempty timeline")
    if not 0 <= frame_index < frame_count:
        raise ValueError("Temporal sampling frame is outside the timeline")
    if (type(shutter_angle) not in (int, float) or not isfinite(shutter_angle)
            or not 0.0 <= shutter_angle <= MAX_SHUTTER_ANGLE):
        raise ValueError("Transition shutter_angle must be finite and within 0..360 degrees")
    if (type(shutter_samples) is not int
            or not MIN_SHUTTER_SAMPLES <= shutter_samples <= MAX_SHUTTER_SAMPLES):
        raise ValueError("Transition shutter_samples must be an integer within 2..16")
    if shutter_angle == 0.0:
        return ((frame_index, 1.0),)

    exposure_frames = shutter_angle / 360.0
    weights = {}
    half = shutter_samples // 2
    positions = []
    for sample in range(half):
        # A fixed, mirrored low-discrepancy jitter keeps samples stratified
        # and symmetric while allowing sample count to improve convergence.
        jitter = (((sample + 1) * 0.6180339887498949) % 1.0 - 0.5) * 0.7
        left = (sample + 0.5 + jitter) / shutter_samples
        positions.extend((left, 1.0 - left))
    if shutter_samples % 2:
        positions.append(0.5)
    for position_u in positions:
        position = frame_index + (position_u - 0.5) * exposure_frames
        lower = floor(position)
        fraction = position - lower
        for sample_frame, weight in ((lower, 1.0 - fraction), (lower + 1, fraction)):
            sample_frame = min(frame_count - 1, max(0, sample_frame))
            if weight > 0.0:
                weights[sample_frame] = weights.get(sample_frame, 0.0) + weight / shutter_samples
    total = sum(weights.values())
    return tuple((sample_frame, weight / total)
                 for sample_frame, weight in sorted(weights.items()))



def temporal_blend_frames(samples):
    """Alpha-aware CUDA average of rendered temporal samples."""
    if not isinstance(samples, (tuple, list)) or not samples:
        raise ValueError("Temporal blend needs at least one rendered frame")
    cp = cuda()
    first = rgba(samples[0][0])
    premultiplied = cp.zeros((first.shape[0], first.shape[1], 3), dtype=cp.float32)
    accumulated_alpha = cp.zeros((first.shape[0], first.shape[1], 1), dtype=cp.float32)
    total_weight = 0.0
    for pixels, weight in samples:
        surface = rgba(pixels)
        if surface.shape != first.shape:
            raise ValueError("Temporal samples must have identical dimensions")
        if type(weight) not in (int, float) or not isfinite(weight) or weight < 0.0:
            raise ValueError("Temporal sample weights must be finite and nonnegative")
        if weight == 0.0:
            continue
        weighted_alpha = surface[..., 3:4] * cp.float32(weight)
        premultiplied += surface[..., :3] * weighted_alpha
        accumulated_alpha += weighted_alpha
        total_weight += float(weight)
    if total_weight <= 0.0:
        raise ValueError("Temporal sample weights must have a positive sum")
    premultiplied /= cp.float32(total_weight)
    accumulated_alpha /= cp.float32(total_weight)
    output = cp.empty_like(first)
    output[..., :3] = cp.where(
        accumulated_alpha > 1e-8,
        premultiplied / cp.maximum(accumulated_alpha, 1e-8), 0.0)
    output[..., 3:4] = accumulated_alpha
    return output





_KERNEL_SOURCE = r"""
__device__ __forceinline__ float4 blend_rgba(float4 a, float4 b, float t) {
    const float wa = a.w * (1 - t), wb = b.w * t;
    const float alpha = wa + wb;
    if (alpha <= 0) return make_float4(0, 0, 0, 0);
    return make_float4((a.x * wa + b.x * wb) / alpha,
                       (a.y * wa + b.y * wb) / alpha,
                       (a.z * wa + b.z * wb) / alpha, alpha);
}

__device__ __forceinline__ float4 sample_zoom(
    const float4* src, int x, int y, int width, int height, float zoom
) {
    const float cx = (width - 1) * 0.5f, cy = (height - 1) * 0.5f;
    const float sx = cx + (x - cx) / zoom;
    const float sy = cy + (y - cy) / zoom;
    const int x0 = (int)floorf(sx), y0 = (int)floorf(sy);
    const int x1 = x0 + (x0 < width - 1), y1 = y0 + (y0 < height - 1);
    const long long row0 = (long long)y0 * width, row1 = (long long)y1 * width;
    const float4 top = blend_rgba(src[row0 + x0], src[row0 + x1], sx - x0);
    const float4 bottom = blend_rgba(src[row1 + x0], src[row1 + x1], sx - x0);
    return blend_rgba(top, bottom, sy - y0);
}

// Professional presets share the same CUDA transition pass and alpha-aware mixer.
__device__ __forceinline__ float pro_sat(float x) {return fminf(1.f,fmaxf(0.f,x));}
__device__ __forceinline__ float pro_smooth(float a,float b,float x) {
    float t=pro_sat((x-a)/(b-a));
    return t*t*(3.f-2.f*t);
}
__device__ __forceinline__ float4 sample_uv(const float4* src,float u,float v,int w,int h) {
    float x=fminf(w-1.f,fmaxf(0.f,u*w-.5f)),y=fminf(h-1.f,fmaxf(0.f,v*h-.5f));
    int x0=(int)floorf(x),y0=(int)floorf(y),x1=min(w-1,x0+1),y1=min(h-1,y0+1);
    return blend_rgba(blend_rgba(src[(long long)y0*w+x0],src[(long long)y0*w+x1],x-x0),
                      blend_rgba(src[(long long)y1*w+x0],src[(long long)y1*w+x1],x-x0),y-y0);
}
// Existing Blur Dissolve is a nine-tap scene-linear filter with radius in pixels.
__device__ __forceinline__ float linear_channel(float x) {
    return x<=.04045f ? x/12.92f : powf((x+.055f)/1.055f,2.4f);
}
__device__ __forceinline__ float display_channel(float x) {
    return x<=.0031308f ? x*12.92f : 1.055f*powf(x,1.f/2.4f)-.055f;
}
__device__ __forceinline__ float4 pro_linear_pixel(float4 a) {
    return make_float4(linear_channel(a.x),linear_channel(a.y),linear_channel(a.z),a.w);
}
__device__ __forceinline__ float4 pro_lerp(float4 a,float4 b,float t) {
    return make_float4(a.x+(b.x-a.x)*t,a.y+(b.y-a.y)*t,a.z+(b.z-a.z)*t,a.w+(b.w-a.w)*t);
}
__device__ __forceinline__ float4 pro_linear_sample(const float4* src,float u,float v,int w,int h) {
    float x=fminf(w-1.f,fmaxf(0.f,u*w-.5f)),y=fminf(h-1.f,fmaxf(0.f,v*h-.5f));
    int x0=(int)floorf(x),y0=(int)floorf(y),x1=min(w-1,x0+1),y1=min(h-1,y0+1);
    return pro_lerp(pro_lerp(pro_linear_pixel(src[(long long)y0*w+x0]),pro_linear_pixel(src[(long long)y0*w+x1]),x-x0),
                    pro_lerp(pro_linear_pixel(src[(long long)y1*w+x0]),pro_linear_pixel(src[(long long)y1*w+x1]),x-x0),y-y0);
}
__device__ __forceinline__ float4 pro_blur(const float4* src,float u,float v,float dx,float dy,int w,int h) {
    float4 sum=make_float4(0.f,0.f,0.f,0.f);
    for(int y=-1;y<=1;y++) for(int x=-1;x<=1;x++) {
        float4 c=pro_linear_sample(src,u+x*dx,v+y*dy,w,h);
        sum.x+=c.x;sum.y+=c.y;sum.z+=c.z;sum.w+=c.w;
    }
    return make_float4(sum.x/9.f,sum.y/9.f,sum.z/9.f,sum.w/9.f);
}
__device__ __forceinline__ float4 pro_slide(const float4* a,const float4* b,float u,float v,float shift,float edge,int direction,int w,int h) {
    float dx=1.f,dy=0.f,axis=u;
    if(direction==1){dx=-1.f;axis=1.f-u;}
    else if(direction==2){dx=0.f;dy=1.f;axis=v;}
    else if(direction==3){dx=0.f;dy=-1.f;axis=1.f-v;}
    return blend_rgba(sample_uv(a,u+dx*shift,v+dy*shift,w,h),
                      sample_uv(b,u+dx*(shift-1.f),v+dy*(shift-1.f),w,h),
                      pro_sat((axis+shift-1.f)/edge+.5f));
}

extern "C" __global__ void transition_rgba(
    const float4* outgoing, const float4* incoming, float4* output,
    int width, int height, int kind, int direction, float progress, float intensity,
    float speed, float softness, float dip_red, float dip_green, float dip_blue, float strength
) {
    const long long i = (long long)blockIdx.x * blockDim.x + threadIdx.x;
    if (i >= (long long)width * height) return;
    const int x = i % width, y = i / width;
    const bool horizontal = direction < 2;
    const bool toward_start = (direction & 1) == 0;
    const int axis = horizontal ? x : y;
    const int extent = horizontal ? width : height;
    if (kind >= 200 && kind <= 204) {
        float p=powf(pro_sat(progress),1.f/speed),k=pro_sat(intensity);
        float t=p*p*(3.f-2.f*p),peak=4.f*p*(1.f-p);
        float u=(x+.5f)/width,v=(y+.5f)/height;
        if(kind==200) output[i]=blend_rgba(outgoing[i],incoming[i],p);
        else if(kind==201) {
            float4 base=blend_rgba(outgoing[i],incoming[i],p);
            float amount=powf(1.f-fabsf(2.f*p-1.f),1.f+3.f*(1.f-k));
            output[i]=make_float4(base.x+(dip_red-base.x)*amount,base.y+(dip_green-base.y)*amount,
                                  base.z+(dip_blue-base.z)*amount,base.w);
        } else if(kind==202) {
            output[i]=blend_rgba(sample_zoom(outgoing,x,y,width,height,1.f+.45f*k*t),
                                 sample_zoom(incoming,x,y,width,height,1.f+.45f*k*(1.f-t)),t);
        } else if(kind==203) {
            float r=.035f*k*softness*peak,edge=fmaxf(.0001f,r*.35f);
            float4 a=pro_slide(outgoing,incoming,u,v,pro_sat(t-r),edge,direction,width,height);
            float4 b=pro_slide(outgoing,incoming,u,v,pro_sat(t+r),edge,direction,width,height);
            output[i]=blend_rgba(pro_slide(outgoing,incoming,u,v,t,edge,direction,width,height),blend_rgba(a,b,.5f),.6f);
        } else {
            float radius=(1.f-fabsf(2.f*p-1.f))*strength*.3f*softness;
            float4 mixed=pro_lerp(pro_blur(outgoing,u,v,radius/width,radius/height,width,height),
                                  pro_blur(incoming,u,v,radius/width,radius/height,width,height),p);
            output[i]=make_float4(display_channel(mixed.x),display_channel(mixed.y),display_channel(mixed.z),mixed.w);
        }
    } else if (kind == 206) {
        // Native linear wipe: the same eased clock, direction and edge
        // softness as the desktop package; blend straight-alpha surfaces.
        float p=progress*progress*(3.f-2.f*progress);
        float u=(x+.5f)/width,v=(y+.5f)/height;
        float coord=direction==0?u:direction==1?1.f-u:direction==2?1.f-v:v;
        float soft=fmaxf(softness*.003f,.001f);
        float q=pro_sat((coord-(p-soft))/(2.f*soft));
        float m=q*q*(3.f-2.f*q);
        output[i]=blend_rgba(outgoing[i],incoming[i],1.f-m);
    } else if (kind == 207) {
        // Cube-face turn: the visible face narrows and darkens as it rotates.
        // Both faces and the opaque gap are evaluated in this CUDA pass.
        float p=pro_smooth(0.f,1.f,progress);
        float u=(x+.5f)/width,v=(y+.5f)/height;
        float t,squeeze,cx,shade;
        const float4 gap=make_float4(linear_channel(.03f),linear_channel(.03f),
                                     linear_channel(.03f),1.f);
        const float4* face;
        if(p<.5f) {
            t=p*2.f;
            squeeze=fmaxf(cosf(t*1.57079632679f),.001f);
            cx=(u-.5f)/squeeze+.5f;
            shade=powf(fmaxf(1.f-.65f*t,0.f),2.4f);
            face=outgoing;
        } else {
            t=(p-.5f)*2.f;
            squeeze=fmaxf(sinf(t*1.57079632679f),.001f);
            cx=(u-.5f)/squeeze+.5f;
            shade=powf(fmaxf(.35f+.65f*t,0.f),2.4f);
            face=incoming;
        }
        if(cx<0.f||cx>1.f) output[i]=gap;
        else {
            float4 c=sample_uv(face,cx,v,width,height);
            output[i]=make_float4(c.x*shade,c.y*shade,c.z*shade,c.w);
        }
    } else if (kind == 208) {
        // Circular iris reveal uses pixel-space distance, preserving a true circle
        // on both landscape and portrait timelines.
        float p=pro_smooth(0.f,1.f,progress);
        float u=(x+.5f)/width,v=(y+.5f)/height;
        float dx=(u-.5f)*width,dy=(v-.5f)*height;
        float diagonal=.5f*sqrtf((float)width*width+(float)height*height);
        float distance=sqrtf(dx*dx+dy*dy)/diagonal;
        float radius=p*1.15f;
        float edge=fmaxf(softness*.01f,.02f);
        float mask=pro_smooth(radius-edge,radius+edge,distance);
        output[i]=blend_rgba(incoming[i],outgoing[i],mask);
    } else if (kind == 209 || kind == 210) {
        // Film burn and light leak add a warm flash in display space.
        float p=pro_sat(progress);
        float4 base=blend_rgba(outgoing[i],incoming[i],
            kind==209 ? p : pro_smooth(0.f,1.f,p));
        float flash_r=0.f,flash_g=0.f,flash_b=0.f;
        float amount=strength*.01f;
        if(kind==209) {
            float burn=pro_smooth(0.f,.5f,p)*(1.f-pro_smooth(.5f,1.f,p))*4.f;
            flash_r=burn*amount;
            flash_g=burn*.85f*amount;
            flash_b=burn*.60f*amount;
        } else {
            float u=(x+.5f)/width,v=(y+.5f)/height;
            float sweep=u+v*.3f-(p*2.2f-.6f);
            float core=expf(-sweep*sweep*22.f)*1.4f;
            float halo=expf(-sweep*sweep*6.f)*.6f;
            flash_r=(core*1.3f+halo)*amount;
            flash_g=(core*1.3f*.95f+halo*.8f)*amount;
            flash_b=(core*1.3f*.85f+halo*.5f)*amount;
        }
        float lr=display_channel(base.x),lg=display_channel(base.y),lb=display_channel(base.z);
        output[i]=make_float4(
            linear_channel(fminf(lr+flash_r,fmaxf(lr,1.f))),
            linear_channel(fminf(lg+flash_g,fmaxf(lg,1.f))),
            linear_channel(fminf(lb+flash_b,fmaxf(lb,1.f))),base.w);
    } else if (kind == 211) {
        // Five-tap radial zoom sampling stays entirely on the CUDA device.
        float p=pro_sat(progress);
        float k=sinf(p*3.14159265359f);
        float zoom=1.f+k*.5f;
        float blur=k*(strength*.0006f);
        float u=(x+.5f)/width,v=(y+.5f)/height;
        float4 sum=make_float4(0.f,0.f,0.f,0.f);
        for(int sample=0;sample<5;sample++) {
            float scale=1.f+(float)sample*blur;
            float su=.5f+((u-.5f)/zoom)*scale;
            float sv=.5f+((v-.5f)/zoom)*scale;
            float4 a=sample_uv(outgoing,su,sv,width,height);
            float4 b=sample_uv(incoming,su,sv,width,height);
            float4 c=blend_rgba(a,b,p);
            sum.x+=c.x;sum.y+=c.y;sum.z+=c.z;sum.w+=c.w;
        }
        output[i]=make_float4(sum.x*.2f,sum.y*.2f,sum.z*.2f,sum.w*.2f);
    } else if (kind == 205) {
        // Existing desktop concat.push: both surfaces move together with
        // a smoothstep clock; retain each selected surface's own alpha.
        float p=progress*progress*(3.f-2.f*progress);
        float u=(x+.5f)/width,v=(y+.5f)/height;
        float dx=horizontal?(toward_start?1.f:-1.f):0.f;
        float dy=horizontal?0.f:(toward_start?1.f:-1.f);
        float tu=u-dx*(1.f-p),tv=v-dy*(1.f-p);
        if(tu>=0.f&&tu<=1.f&&tv>=0.f&&tv<=1.f)
            output[i]=sample_uv(incoming,tu,tv,width,height);
        else
            output[i]=sample_uv(outgoing,u+dx*p,v+dy*p,width,height);
    } else if (kind == 0) {
        output[i] = blend_rgba(outgoing[i], incoming[i], progress);
    } else if (kind == 1) {
        const float4 black = make_float4(0, 0, 0, 1);
        output[i] = progress < 0.5f ? blend_rgba(outgoing[i], black, progress * 2)
                                    : blend_rgba(black, incoming[i], progress * 2 - 1);
    } else if (kind == 2) {
        const int rank = toward_start ? extent - 1 - axis : axis;
        const float mask = fminf(1.f, fmaxf(0.f, progress * extent - rank));
        output[i] = blend_rgba(outgoing[i], incoming[i], mask);
    } else if (kind == 3) {
        const int shift = (int)floorf(progress * extent + 0.5f);
        int source_axis = axis + (toward_start ? shift : -shift);
        const bool enters = source_axis < 0 || source_axis >= extent;
        if (enters) source_axis += toward_start ? -extent : extent;
        const long long source_index = horizontal
            ? (long long)y * width + source_axis : (long long)source_axis * width + x;
        output[i] = enters ? incoming[source_index] : outgoing[source_index];
    } else if (kind == 4) {
        const float4 a = sample_zoom(outgoing, x, y, width, height, 1 + progress);
        const float4 b = sample_zoom(incoming, x, y, width, height, 1.5f - 0.5f * progress);
        output[i] = blend_rgba(a, b, progress);
    } else {
        // The packaged WGSL fades in display encoding, which is also the
        // worker surface encoding. Preserve alpha from the selected stage.
        const float4 base = progress < 0.5f ? outgoing[i] : incoming[i];
        const float amount = (1.0f - fabsf(2.0f * progress - 1.0f)) * intensity;
        const float target = kind == 5 ? 0.0f : 1.0f;
        output[i] = make_float4(base.x + (target - base.x) * amount,
                                base.y + (target - base.y) * amount,
                                base.z + (target - base.z) * amount, base.w);
    }
}
"""


@cache
def _kernel():
    return cuda().RawKernel(_KERNEL_SOURCE, "transition_rgba")


def render_transition(outgoing, incoming, transition: Transition, frame_index: int):
    """Render an overlap frame without staging either surface on the host.

    Endpoint frames may return one of the inputs. Both source surfaces remain
    unchanged. Dissolve, wipes and zoom mix colors weighted by alpha.
    """
    source = rgba(outgoing)
    destination = rgba(incoming)
    if source.shape != destination.shape:
        raise ValueError("Transition inputs must have identical dimensions")
    if not isinstance(transition, Transition):
        raise TypeError("Expected Transition")
    progress = transition.progress(frame_index)
    if progress == 0:
        return source
    if progress == 1:
        return destination

    if transition.kind in PRESENTATION_KINDS:
        return render_presentation(source, destination, transition.kind, progress,
            .7 if transition.intensity is None else transition.intensity)
    if transition.kind in CREATIVE_KINDS:
        return render_creative_transition(source, destination, transition.kind, progress,
            .7 if transition.intensity is None else transition.intensity, dict(transition.params) or None)

    if transition.kind in CAPCUT_KINDS:
        if transition.intensity is None:
            return render_capcut_transition(source, destination, transition.kind, progress)
        return render_capcut_transition(source, destination, transition.kind, progress,
                                        transition.intensity)

    professional = transition.kind in PROFESSIONAL_KINDS
    native_preset = transition.kind in NATIVE_PRESET_KINDS
    cfg = (professional_controls(transition.kind, dict(transition.params)) if professional else
           native_preset_controls(transition.kind, dict(transition.params)) if native_preset else
           _PRO_DEFAULTS)
    if transition.kind == "native-linear-wipe":
        cfg = {**cfg, "softness": dict(transition.params).get("softness", 20)}
    direction = (int(dict(transition.params).get("direction", 0))
                 if transition.kind in ("native-push", "native-linear-wipe") else
                 int(cfg["direction"]) if professional else _DIRECTIONS[transition.direction])
    strength = transition.intensity if transition.intensity is not None else (.7 if professional else 1.)
    cp = cuda()
    height, width, _ = source.shape
    output = cp.empty(source.shape, dtype=cp.float32)
    block_size = 256
    _kernel()(
        ((height * width + block_size - 1) // block_size,), (block_size,),
        (
            cp.ascontiguousarray(source), cp.ascontiguousarray(destination),
            output, cp.int32(width), cp.int32(height), cp.int32(_KINDS[transition.kind]),
            cp.int32(direction), cp.float32(progress), cp.float32(strength),
            cp.float32(cfg["speed"]), cp.float32(cfg["softness"]),
            cp.float32(cfg["dip_red"]), cp.float32(cfg["dip_green"]), cp.float32(cfg["dip_blue"]), cp.float32(cfg["strength"]),
        ),
    )
    return output
