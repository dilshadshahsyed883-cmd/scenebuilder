"""CUDA color, spatial, and .cube LUT filters for normalized RGBA frames."""
from __future__ import annotations

from array import array
from dataclasses import dataclass
from functools import cache
from math import isfinite
from pathlib import Path
from typing import Iterable

from .contract import cuda, rgba


@dataclass(frozen=True)
class FilterSettings:
    """Brightness offset, exposure stops, and a symmetric box radius in pixels."""

    brightness: float = 0.0
    contrast: float = 1.0
    exposure: float = 0.0
    saturation: float = 1.0
    temperature: float = 0.0
    blur_radius: int = 0
    sharpen: float = 0.0
    gaussian_radius: float = 0.0

    def __post_init__(self):
        ranges = {
            "brightness": (-1, 1), "contrast": (0, 4), "exposure": (-8, 8),
            "saturation": (0, 4), "temperature": (-1, 1), "sharpen": (0, 4),
        }
        for name, (minimum, maximum) in ranges.items():
            value = getattr(self, name)
            if type(value) not in (float, int) or not minimum <= value <= maximum:
                raise ValueError(f"{name} must be in [{minimum}, {maximum}]")
        if type(self.gaussian_radius) not in (float, int) or not (self.gaussian_radius == 0 or 1 <= self.gaussian_radius <= 50):
            raise ValueError("gaussian_radius must be zero or in [1, 50]")
        if type(self.blur_radius) is not int or not 0 <= self.blur_radius <= 16:
            raise ValueError("blur_radius must be an integer in [0, 16]")


@dataclass(frozen=True)
class CubeLut:
    size: int
    domain_min: tuple[float, float, float]
    domain_max: tuple[float, float, float]
    entries: bytes

    @classmethod
    def load(cls, path: str | Path) -> CubeLut:
        with Path(path).open(encoding="utf-8-sig") as lines:
            return cls.parse(lines)

    @classmethod
    def parse(cls, lines: Iterable[str]) -> CubeLut:
        """Read a 3D .cube with red as the fastest-changing table axis."""
        size = None
        domains = {}
        values = array("f")
        for number, line in enumerate(lines, 1):
            fields = line.split("#", 1)[0].split()
            if not fields:
                continue
            key, *arguments = fields
            if key == "TITLE" and not values:
                continue
            try:
                if key == "LUT_3D_SIZE" and size is None and len(arguments) == 1:
                    size = int(arguments[0])
                    if not 2 <= size <= 65:
                        raise ValueError("LUT_3D_SIZE must be in [2, 65]")
                elif key in ("DOMAIN_MIN", "DOMAIN_MAX") and key not in domains and not values:
                    domains[key] = _triple(arguments)
                elif size is not None and len(values) < 3 * size ** 3:
                    values.extend(_triple(fields))
                else:
                    raise ValueError("Unexpected or unsupported LUT entry")
            except ValueError as error:
                raise ValueError(f".cube line {number}: {error}") from error
        if size is None or len(values) != 3 * size ** 3:
            raise ValueError(".cube needs exactly LUT_3D_SIZE cubed RGB rows")
        low = domains.get("DOMAIN_MIN", (0.0, 0.0, 0.0))
        high = domains.get("DOMAIN_MAX", (1.0, 1.0, 1.0))
        if any(maximum - minimum < 1e-6 for minimum, maximum in zip(low, high)):
            raise ValueError("Each DOMAIN_MAX must exceed DOMAIN_MIN by at least 1e-6")
        return cls(size, low, high, values.tobytes())

    def upload(self) -> CudaLut:
        """Upload the small static lookup table once per rendering device."""
        import numpy

        cp = cuda()
        table = cp.asarray(numpy.frombuffer(self.entries, dtype=numpy.float32))
        return CudaLut(self.size, self.domain_min, self.domain_max, table)


def _triple(fields):
    if len(fields) != 3:
        raise ValueError("Expected three RGB values")
    values = tuple(map(float, fields))
    if any(not isfinite(value) or abs(value) > 65504 for value in values):
        raise ValueError("RGB values must be finite and within ±65504")
    return values


@dataclass(frozen=True)
class CudaLut:
    size: int
    domain_min: tuple[float, float, float]
    domain_max: tuple[float, float, float]
    table: object

    def __post_init__(self):
        cp = cuda()
        if (type(self.size) is not int or not 2 <= self.size <= 65
                or not isinstance(self.table, cp.ndarray)
                or self.table.shape != (3 * self.size ** 3,)
                or self.table.dtype != cp.float32 or not self.table.flags.c_contiguous):
            raise ValueError("LUT must contain a contiguous device table of RGB triples")
        low = _triple(self.domain_min)
        high = _triple(self.domain_max)
        if any(maximum - minimum < 1e-6 for minimum, maximum in zip(low, high)):
            raise ValueError("Invalid LUT color domain")


_CUDA_FILTERS = r"""
extern "C" __global__ void horizontal(
    const float* image, float* scratch, int width, int height, int radius
) {
    const int index = blockIdx.x * blockDim.x + threadIdx.x;
    if (index >= width * height) return;
    const int y = index / width;
    const int x = index % width;
    float sum[4] = {0, 0, 0, 0};
    for (int offset = -radius; offset <= radius; ++offset) {
        const int column = max(0, min(width - 1, x + offset));
        const float* pixel = image + 4 * (y * width + column);
        const float alpha = pixel[3];
        for (int c = 0; c < 3; ++c) sum[c] += pixel[c] * alpha;
        sum[3] += alpha;
    }
    for (int c = 0; c < 4; ++c) scratch[4 * index + c] = sum[c];
}

__device__ float lerp(float a, float b, float t) {
    return a + (b - a) * t;
}

__device__ float lut_value(
    const float* lut, int size, int r, int g, int b, int c
) {
    return lut[3 * (r + size * (g + size * b)) + c];
}

extern "C" __global__ void apply_filters(
    const float* image, const float* scratch, float* out, const float* lut,
    int width, int height, int radius, float sharpen,
    float brightness, float contrast, float gain, float saturation,
    float temperature, int size,
    float low_r, float low_g, float low_b, float scale_r, float scale_g, float scale_b,
    float lut_intensity
) {
    const int index = blockIdx.x * blockDim.x + threadIdx.x;
    if (index >= width * height) return;
    const float* pixel = image + 4 * index;
    float rgb[3] = {pixel[0], pixel[1], pixel[2]};
    if (radius > 0) {
        const int y = index / width;
        const int x = index % width;
        float sum[4] = {0, 0, 0, 0};
        for (int offset = -radius; offset <= radius; ++offset) {
            const int row = max(0, min(height - 1, y + offset));
            const float* sample = scratch + 4 * (row * width + x);
            for (int c = 0; c < 4; ++c) sum[c] += sample[c];
        }
        if (sum[3] > 0.0f) {
            for (int c = 0; c < 3; ++c) {
                const float blurred = sum[c] / sum[3];
                rgb[c] = sharpen > 0.0f ? rgb[c] + sharpen * (rgb[c] - blurred) : blurred;
            }
        }
    }
    for (int c = 0; c < 3; ++c) {
        rgb[c] = (rgb[c] * gain - 0.5f) * contrast + 0.5f + brightness;
    }
    const float luminance = 0.2126f * rgb[0] + 0.7152f * rgb[1] + 0.0722f * rgb[2];
    for (int c = 0; c < 3; ++c) rgb[c] = lerp(luminance, rgb[c], saturation);
    rgb[0] *= 1.0f + 0.25f * temperature;
    rgb[2] *= 1.0f - 0.25f * temperature;

    if (size > 0) {
        const float low[3] = {low_r, low_g, low_b};
        const float scale[3] = {scale_r, scale_g, scale_b};
        int base[3], next[3];
        float fraction[3];
        for (int c = 0; c < 3; ++c) {
            const float entry = fminf(size - 1.0f, fmaxf(0.0f, (rgb[c] - low[c]) * scale[c]));
            base[c] = (int)entry;
            next[c] = min(size - 1, base[c] + 1);
            fraction[c] = entry - base[c];
        }
        for (int c = 0; c < 3; ++c) {
            const float front_top = lerp(lut_value(lut, size, base[0], base[1], base[2], c),
                lut_value(lut, size, next[0], base[1], base[2], c), fraction[0]);
            const float front_bottom = lerp(lut_value(lut, size, base[0], next[1], base[2], c),
                lut_value(lut, size, next[0], next[1], base[2], c), fraction[0]);
            const float back_top = lerp(lut_value(lut, size, base[0], base[1], next[2], c),
                lut_value(lut, size, next[0], base[1], next[2], c), fraction[0]);
            const float back_bottom = lerp(lut_value(lut, size, base[0], next[1], next[2], c),
                lut_value(lut, size, next[0], next[1], next[2], c), fraction[0]);
            const float sampled = lerp(lerp(front_top, front_bottom, fraction[1]),
                          lerp(back_top, back_bottom, fraction[1]), fraction[2]);
            if (lut_intensity >= 0.0f) {
                // Match the native display-space LUT: carry out-of-range RGB
                // through the table, then mix signed BT.1886 light.
                const float base_rgb = pixel[c];
                const float treated = sampled + base_rgb - fminf(1.0f, fmaxf(0.0f, base_rgb));
                const float base_light = copysignf(powf(fabsf(base_rgb), 2.4f), base_rgb);
                const float treated_light = copysignf(powf(fabsf(treated), 2.4f), treated);
                const float mixed = fminf(65504.0f, fmaxf(-65504.0f, lerp(base_light, treated_light, lut_intensity)));
                rgb[c] = copysignf(powf(fabsf(mixed), 1.0f/2.4f), mixed);
            } else {
                rgb[c] = sampled;
            }
        }
    }
    for (int c = 0; c < 3; ++c) out[4 * index + c] = lut_intensity >= 0.0f
        ? rgb[c] : fminf(1.0f, fmaxf(0.0f, rgb[c]));
    out[4 * index + 3] = pixel[3];
}
"""


_CUDA_VIGNETTE = r"""
extern "C" __global__ void apply_vignette(
    const float* image, float* out, int width, int height, float strength
) {
    const long long index = (long long)blockIdx.x * blockDim.x + threadIdx.x;
    const long long count = (long long)width * height;
    if (index >= count) return;
    const int x = (int)(index % width);
    const int y = (int)(index / width);
    const float u = ((float)x + 0.5f) / (float)width;
    const float v = ((float)y + 0.5f) / (float)height;
    const float dx = (u - 0.5f) * 2.0f;
    const float dy = (v - 0.5f) * 2.0f;
    const float distance = sqrtf(dx * dx + dy * dy);
    const float amount = strength / 100.0f;
    const float edge0 = 1.4f - amount * 0.9f;
    const float edge1 = 1.6f - amount * 0.3f;
    const float t = fminf(1.0f, fmaxf(0.0f, (distance - edge0) / (edge1 - edge0)));
    const float falloff = t * t * (3.0f - 2.0f * t);
    const float gain = powf(1.0f - falloff * (0.4f + 0.6f * amount), 2.4f);
    for (int channel = 0; channel < 3; ++channel)
        out[4 * index + channel] = image[4 * index + channel] * gain;
    out[4 * index + 3] = image[4 * index + 3];
}
"""


@cache
def _vignette_kernel():
    return cuda().RawKernel(_CUDA_VIGNETTE, "apply_vignette")


@cache
def _kernels():
    module = cuda().RawModule(code=_CUDA_FILTERS)
    return module.get_function("horizontal"), module.get_function("apply_filters")


def apply(pixels, settings: FilterSettings = FilterSettings(), lut: CudaLut | None = None,
          *, lut_intensity: float | None = None):
    """Apply spatial filtering, then color adjustments and optional LUT.

    Sharpen uses unsharp masking with the blur radius (defaults to 1 pixel
    when sharpening). Premultiplied neighborhood samples prevent transparent
    texels from bleeding color, while output coverage remains unchanged.
    """
    pixels = rgba(pixels)
    cp = cuda()
    if lut is not None and lut.table.device.id != pixels.device.id:
        raise ValueError("LUT is on a different CUDA device than the surface")
    if lut_intensity is not None:
        if lut is None or settings != FilterSettings() or not isfinite(lut_intensity) or not 0 <= lut_intensity <= 1:
            raise ValueError("Cinematic LUT requires a table and intensity in [0, 1]")
        if lut_intensity == 0:
            return pixels
    if settings == FilterSettings() and lut is None:
        return pixels
    if settings.gaussian_radius:
        # Match the native scene-linear, alpha-premultiplied Gaussian.
        # CuPy performs both separable spatial passes on the CUDA device.
        from cupyx.scipy.ndimage import gaussian_filter
        from dataclasses import replace
        image = cp.ascontiguousarray(pixels)
        alpha = image[..., 3:4]
        premul = cp.concatenate((cp.power(cp.maximum(image[..., :3], 0), 2.4) * alpha, alpha), axis=2)
        blurred = gaussian_filter(premul, sigma=(settings.gaussian_radius, settings.gaussian_radius, 0),
                                  mode="nearest", truncate=3.0)
        coverage = cp.clip(blurred[..., 3:4], 0, 1)
        rgb = cp.power(cp.maximum(blurred[..., :3] / cp.maximum(coverage, 1e-6), 0), 1 / 2.4)
        pixels = cp.ascontiguousarray(cp.concatenate((rgb, coverage), axis=2))
        return apply(pixels, replace(settings, gaussian_radius=0.0), lut)

    height, width = pixels.shape[:2]
    if height * width > 2 ** 29 - 1:
        raise ValueError("Filter surface exceeds CUDA kernel indexing limit")
    image = cp.ascontiguousarray(pixels)
    out = cp.empty_like(image)
    blocks = ((height * width + 255) // 256,)
    threads = (256,)
    horizontal, apply_filters = _kernels()

    radius = settings.blur_radius or int(settings.sharpen > 0)
    dimensions = tuple(map(cp.int32, (width, height, radius)))
    scratch = image
    if radius:
        scratch = cp.empty_like(image)
        horizontal(blocks, threads, (image, scratch, *dimensions))

    size = lut.size if lut is not None else 0
    low = lut.domain_min if lut is not None else (0.0, 0.0, 0.0)
    scale = ((size - 1) / (maximum - minimum)
             for minimum, maximum in zip(low, lut.domain_max)) if lut is not None else (0.0,) * 3
    parameters = (settings.sharpen, settings.brightness, settings.contrast,
                  2 ** settings.exposure, settings.saturation, settings.temperature)
    table = lut.table if lut is not None else image
    apply_filters(blocks, threads, (image, scratch, out, table, *dimensions,
                                    *map(cp.float32, parameters), cp.int32(size),
                                    *map(cp.float32, (*low, *scale)),
                                    cp.float32(-1 if lut_intensity is None else lut_intensity)))
    return out


def apply_vignette(pixels, strength: float):
    """Apply the native Concat vignette shader to a straight-alpha CUDA surface."""
    if (type(strength) not in (int, float) or not isfinite(strength)
            or not 10 <= strength <= 100):
        raise ValueError("Vignette strength must be within 10 to 100")
    pixels = rgba(pixels)
    height, width = pixels.shape[:2]
    if height * width > 2 ** 29 - 1:
        raise ValueError("Vignette surface exceeds CUDA kernel indexing limit")
    cp = cuda()
    image = cp.ascontiguousarray(pixels)
    out = cp.empty_like(image)
    _vignette_kernel()(
        ((height * width + 255) // 256,), (256,),
        (image, out, cp.int32(width), cp.int32(height), cp.float32(strength)),
    )
    return out


# The desktop stores SDR RGB with BT.1886's 2.4 gamma and holds the native
# shader's linear-light output to the finite range of an f16 texture.
_SDR_GAMMA = 2.4
_MAX_ENCODED = 65504 ** (1 / _SDR_GAMMA)


@cache
def _native_color_kernels():
    cp = cuda()
    exposure = cp.ElementwiseKernel(
        "float32 level, float32 gain, float32 ceiling", "float32 out",
        "out = fminf(ceiling, fmaxf(-ceiling, level * gain));",
        "concat_native_exposure",
    )
    contrast = cp.ElementwiseKernel(
        "float32 level, float32 gray, float32 floor, float32 ceiling, float32 factor",
        "float32 out",
        """
        out = level > 0.0f
            ? fminf(ceiling, gray * powf(fmaxf(level, floor) / gray, factor))
            : level;
        """,
        "concat_native_contrast",
    )
    return exposure, contrast


def apply_exposure(pixels, stops: float):
    """Apply the native linear-light exposure gain on an encoded CUDA surface."""
    pixels = rgba(pixels)
    if type(stops) not in (int, float) or not -4 <= stops <= 4:
        raise ValueError("Exposure stops must be within -4 to +4")
    if stops == 0:
        return pixels
    cp = cuda()
    result = cp.empty_like(pixels)
    exposure, _ = _native_color_kernels()
    # The shader's 2**stops gain in linear light can be applied directly
    # to encoded levels as 2**(stops / gamma).
    gain = 2 ** (stops / _SDR_GAMMA)
    exposure(pixels[..., :3], cp.float32(gain), cp.float32(_MAX_ENCODED), result[..., :3])
    result[..., 3] = pixels[..., 3]
    return result


def apply_contrast(pixels, amount: float):
    """Apply native Contrast in stops about 18% gray on a CUDA surface."""
    pixels = rgba(pixels)
    if type(amount) not in (int, float) or not -100 <= amount <= 100:
        raise ValueError("Contrast amount must be within -100 to +100")
    cp = cuda()
    result = cp.empty_like(pixels)
    _, contrast = _native_color_kernels()
    # Encoding both the gray pivot and toe floor keeps the desktop's
    # linear-light power curve equivalent without two extra conversions.
    parameters = (.18 ** (1 / _SDR_GAMMA), 1e-10 ** (1 / _SDR_GAMMA),
                  _MAX_ENCODED, 1 + amount / 100)
    contrast(pixels[..., :3], *map(cp.float32, parameters), result[..., :3])
    result[..., 3] = pixels[..., 3]
    return result


def apply_saturation(pixels, amount: float):
    """Native display-space saturation; preserve alpha and out-of-gamut color."""
    pixels = rgba(pixels)
    if type(amount) not in (int, float) or not -100 <= amount <= 100:
        raise ValueError("Saturation amount must be within -100 to +100")
    if amount == 0:
        return pixels
    cp = cuda()
    rgb = pixels[..., :3]
    luma = (rgb[..., 0] * .2126 + rgb[..., 1] * .7152 + rgb[..., 2] * .0722)[..., None]
    s = amount / 100
    factor = 1 + 2 * s if s > 0 else (1 + s) ** 2
    result = cp.empty_like(pixels)
    result[..., :3] = cp.clip(luma + (rgb - luma) * factor, -_MAX_ENCODED, _MAX_ENCODED)
    result[..., 3] = pixels[..., 3]
    return result


# Remotion-inspired native effects. These are executed by CUDA kernels; the
# desktop WGSL packages remain the preview/metadata contract.
CINEMATIC_EFFECT_PARAMS = {
    "concat.vignette": ("strength", 10.0, 100.0, 50.0),
    "concat.film-grain": ("amount", 2.0, 40.0, 12.0),
    "concat.chromatic-aberration": ("shift", 1.0, 24.0, 4.0),
    "concat.fisheye": ("strength", 5.0, 100.0, 50.0),
    "concat.pixelate": ("size", 2.0, 64.0, 16.0),
    "concat.halftone": ("size", 4.0, 40.0, 6.0),
    "concat.glow": ("amount", 10.0, 100.0, 45.0),
    "concat.sharpen": ("amount", 0.2, 3.0, 1.0),
}
_CINEMATIC_MODES = {
    "concat.vignette": 1,
    "concat.film-grain": 2,
    "concat.chromatic-aberration": 3,
    "concat.fisheye": 4,
    "concat.pixelate": 5,
    "concat.halftone": 6,
}
_CINEMATIC_EFFECT_SOURCE = r"""
__device__ float ce_clamp(float x,float lo,float hi) {
    return fminf(hi,fmaxf(lo,x));
}
__device__ float ce_smooth(float a,float b,float x) {
    float t=ce_clamp((x-a)/(b-a),0.f,1.f);
    return t*t*(3.f-2.f*t);
}
__device__ float ce_to_linear(float value) {
    return copysignf(powf(fabsf(value),2.4f),value);
}
__device__ float ce_to_display(float value) {
    return copysignf(powf(fabsf(value),1.f/2.4f),value);
}
__device__ float4 ce_sample(const float* src,float px,float py,int width,int height,int linear) {
    float fx=ce_clamp(px-.5f,0.f,(float)(width-1));
    float fy=ce_clamp(py-.5f,0.f,(float)(height-1));
    int x0=(int)floorf(fx),y0=(int)floorf(fy);
    int x1=min(width-1,x0+1),y1=min(height-1,y0+1);
    float tx=fx-x0,ty=fy-y0;
    float4 a=make_float4(src[4*(y0*width+x0)],src[4*(y0*width+x0)+1],
                         src[4*(y0*width+x0)+2],src[4*(y0*width+x0)+3]);
    float4 b=make_float4(src[4*(y0*width+x1)],src[4*(y0*width+x1)+1],
                         src[4*(y0*width+x1)+2],src[4*(y0*width+x1)+3]);
    float4 c=make_float4(src[4*(y1*width+x0)],src[4*(y1*width+x0)+1],
                         src[4*(y1*width+x0)+2],src[4*(y1*width+x0)+3]);
    float4 d=make_float4(src[4*(y1*width+x1)],src[4*(y1*width+x1)+1],
                         src[4*(y1*width+x1)+2],src[4*(y1*width+x1)+3]);
    if(linear) {
        a.x=ce_to_linear(a.x);a.y=ce_to_linear(a.y);a.z=ce_to_linear(a.z);
        b.x=ce_to_linear(b.x);b.y=ce_to_linear(b.y);b.z=ce_to_linear(b.z);
        c.x=ce_to_linear(c.x);c.y=ce_to_linear(c.y);c.z=ce_to_linear(c.z);
        d.x=ce_to_linear(d.x);d.y=ce_to_linear(d.y);d.z=ce_to_linear(d.z);
    }
    float4 top=make_float4(a.x+(b.x-a.x)*tx,a.y+(b.y-a.y)*tx,
                           a.z+(b.z-a.z)*tx,a.w+(b.w-a.w)*tx);
    float4 bottom=make_float4(c.x+(d.x-c.x)*tx,c.y+(d.y-c.y)*tx,
                              c.z+(d.z-c.z)*tx,c.w+(d.w-c.w)*tx);
    return make_float4(top.x+(bottom.x-top.x)*ty,top.y+(bottom.y-top.y)*ty,
                       top.z+(bottom.z-top.z)*ty,top.w+(bottom.w-top.w)*ty);
}
__device__ float ce_hash(int x,int y,int frame) {
    float seconds=(float)frame/30.f;
    float seed=seconds*7.31f-floorf(seconds*7.31f);
    unsigned int h=__float_as_uint((float)x) ^
        (__float_as_uint((float)y)*0x9e3779b9u) ^
        (__float_as_uint(seed)*0x85ebca6bu);
    h=(h^(h>>16u))*0x7feb352du;
    h=(h^(h>>15u))*0x846ca68bu;
    h=h^(h>>16u);
    return (float)(h>>8u)/16777216.f;
}
extern "C" __global__ void cinematic_effect(
    const float* src,float* out,int width,int height,int mode,float amount,int frame
) {
    int i=blockIdx.x*blockDim.x+threadIdx.x;
    if(i>=width*height)return;
    int x=i%width,y=i/width;
    float u=((float)x+.5f)/(float)width,v=((float)y+.5f)/(float)height;
    float4 c=make_float4(src[4*i],src[4*i+1],src[4*i+2],src[4*i+3]);
    if(mode==1) {
        float dx=2.f*u-1.f,dy=2.f*v-1.f;
        float distance=sqrtf(dx*dx+dy*dy),s=amount*.01f;
        float fall=ce_smooth(1.4f-s*.9f,1.6f-s*.3f,distance);
        float factor=1.f-fall*(.4f+.6f*s);
        out[4*i]=c.x*factor;out[4*i+1]=c.y*factor;
        out[4*i+2]=c.z*factor;out[4*i+3]=c.w;
    } else if(mode==2) {
        float noise=ce_hash(x,y,frame)-.5f;
        float values[3]={c.x,c.y,c.z};
        for(int k=0;k<3;k++) {
            float linear=copysignf(powf(fabsf(values[k]),2.4f),values[k]);
            float log_value=linear<=.0078125f
                ? linear*10.5402377416545f+.0729055341958355f
                : (log2f(fmaxf(linear,.0078125f))+9.72f)/17.52f;
            log_value+=noise*amount*.008f;
            float toe=(log_value-.0729055341958355f)/10.5402377416545f;
            float curve=fminf(exp2f(log_value*17.52f-9.72f),65504.f);
            float treated=log_value<=.155251141552511f?toe:curve;
            out[4*i+k]=copysignf(powf(fabsf(treated),1.f/2.4f),treated);
        }
        out[4*i+3]=c.w;
    } else if(mode==3) {
        float scale=amount/(.5f*(float)width);
        float red_u=.5f+(u-.5f)/(1.f+scale);
        float blue_u=.5f+(u-.5f)/fmaxf(1.f-scale,.01f);
        float4 red=ce_sample(src,red_u*width,v*height,width,height,1);
        float4 blue=ce_sample(src,blue_u*width,v*height,width,height,1);
        out[4*i]=ce_to_display(red.x);out[4*i+1]=c.y;
        out[4*i+2]=ce_to_display(blue.z);out[4*i+3]=c.w;
    } else if(mode==4) {
        float strength=amount*.006f,aspect=(float)width/(float)height;
        float px=(u-.5f)*aspect,py=v-.5f;
        float corner=.5f*sqrtf(aspect*aspect+1.f);
        float radius=sqrtf(px*px+py*py)/corner;
        float pulled=(1.f-strength)+strength*radius*radius;
        float su=.5f+px*pulled/aspect,sv=.5f+py*pulled;
        float4 sample=ce_sample(src,su*width,sv*height,width,height,1);
        out[4*i]=ce_to_display(sample.x);out[4*i+1]=ce_to_display(sample.y);
        out[4*i+2]=ce_to_display(sample.z);out[4*i+3]=sample.w;
    } else if(mode==5) {
        float block=fmaxf(roundf(amount),1.f);
        float corner_x=floorf(((float)x+.5f)/block)*block;
        float corner_y=floorf(((float)y+.5f)/block)*block;
        float sum_r=0.f,sum_g=0.f,sum_b=0.f,sum_a=0.f;
        for(int sy=0;sy<4;sy++)for(int sx=0;sx<4;sx++) {
            float px=corner_x+((float)sx+.5f)*block*.25f;
            float py=corner_y+((float)sy+.5f)*block*.25f;
            float4 sample=ce_sample(src,px,py,width,height,1);
            sum_r+=sample.x*sample.w;sum_g+=sample.y*sample.w;
            sum_b+=sample.z*sample.w;sum_a+=sample.w;
        }
        float alpha=sum_a/16.f;
        float denominator=fmaxf(alpha,1e-6f);
        out[4*i]=ce_to_display((sum_r/16.f)/denominator);
        out[4*i+1]=ce_to_display((sum_g/16.f)/denominator);
        out[4*i+2]=ce_to_display((sum_b/16.f)/denominator);
        out[4*i+3]=alpha;
    } else if(mode==6) {
        float cell=fmaxf(amount,2.f);
        float middle_x=(floorf(((float)x+.5f)/cell)+.5f)*cell;
        float middle_y=(floorf(((float)y+.5f)/cell)+.5f)*cell;
        float4 sample=ce_sample(src,middle_x,middle_y,width,height,0);
        float seen=.2126f*sample.x+.7152f*sample.y+.0722f*sample.z;
        float level=ce_clamp(seen,0.f,1.f);
        float radius=sqrtf(1.f-level)*cell*.7071f;
        float distance=sqrtf(((float)x+.5f-middle_x)*((float)x+.5f-middle_x)+
                             ((float)y+.5f-middle_y)*((float)y+.5f-middle_y));
        float ink=1.f-ce_smooth(radius-.75f,radius+.75f,distance);
        float value=(1.f-ink)*fmaxf(seen,1.f);
        out[4*i]=value;out[4*i+1]=value;out[4*i+2]=value;out[4*i+3]=c.w;
    } else {
        out[4*i]=c.x;out[4*i+1]=c.y;out[4*i+2]=c.z;out[4*i+3]=c.w;
    }
}
"""

@cache
def _cinematic_effect_kernel():
    return cuda().RawKernel(_CINEMATIC_EFFECT_SOURCE, "cinematic_effect")


def _apply_glow(pixels, amount):
    """Quarter-resolution, linear-light Gaussian bloom with premultiplied alpha."""
    import cupy as cp
    from cupyx.scipy.ndimage import gaussian_filter

    source = cp.ascontiguousarray(rgba(pixels))
    height, width = source.shape[:2]
    # Native glow blurs scene-linear light, then screens that bloom in the
    # display encoding. The worker surfaces are BT.1886-encoded RGB.
    rgb = source[..., :3]
    linear = cp.sign(rgb) * cp.power(cp.abs(rgb), 2.4)
    alpha = source[..., 3:4]
    premultiplied = cp.concatenate((linear * alpha, alpha), axis=2)

    # The native pass evaluates a 4x-shrunk Gaussian at the centre of each
    # 4x4 source region. Area averaging avoids dropping bright pixels that
    # happen not to land on a [::4, ::4] sampling coordinate.
    padded_height = (height + 3) // 4 * 4
    padded_width = (width + 3) // 4 * 4
    if padded_height != height or padded_width != width:
        premultiplied = cp.pad(
            premultiplied,
            ((0, padded_height - height), (0, padded_width - width), (0, 0)),
            mode="edge",
        )
    low = premultiplied.reshape(
        padded_height // 4, 4, padded_width // 4, 4, 4
    ).mean(axis=(1, 3))
    blurred = gaussian_filter(low, sigma=(4.0, 4.0, 0.0),
                              mode="nearest", truncate=3.0)

    # Sample the quarter-size result with the same clamp-to-edge, bilinear
    # coordinates as the native down_at(uv) texture read.
    low_height, low_width = blurred.shape[:2]
    x = cp.clip(cp.arange(width, dtype=cp.float32) / 4.0 - 0.375,
                0.0, low_width - 1.0)
    y = cp.clip(cp.arange(height, dtype=cp.float32) / 4.0 - 0.375,
                0.0, low_height - 1.0)
    x0 = cp.floor(x).astype(cp.int32)
    y0 = cp.floor(y).astype(cp.int32)
    x1 = cp.minimum(x0 + 1, low_width - 1)
    y1 = cp.minimum(y0 + 1, low_height - 1)
    tx = (x - x0)[None, :, None]
    ty = (y - y0)[:, None, None]
    top = blurred[y0[:, None], x0[None, :]] * (1.0 - tx) + blurred[y0[:, None], x1[None, :]] * tx
    bottom = blurred[y1[:, None], x0[None, :]] * (1.0 - tx) + blurred[y1[:, None], x1[None, :]] * tx
    enlarged = top * (1.0 - ty) + bottom * ty

    # The blurred RGB is still premultiplied. Do not divide by its alpha:
    # transparent pixels must contribute no bloom.
    bloom_linear = enlarged[..., :3]
    bloom = cp.sign(bloom_linear) * cp.power(cp.abs(bloom_linear), 1.0 / 2.4)
    base = rgb
    bounded = cp.minimum(base, 1.0)
    screen = 1.0 - (1.0 - bounded) * (1.0 - bloom) + (base - bounded)
    result = cp.empty_like(source)
    result[..., :3] = base + (screen - base) * (amount / 100.0)
    result[..., 3] = source[..., 3]
    return result


def _apply_sharpen(pixels, amount):
    """Five-by-five Gaussian unsharp mask, matching the native package on CUDA."""
    import cupy as cp
    from cupyx.scipy.ndimage import gaussian_filter

    source = cp.ascontiguousarray(rgba(pixels))
    blurred = gaussian_filter(source[..., :3], sigma=(1.0, 1.0, 0.0),
                              mode="nearest", truncate=2.0)
    result = cp.empty_like(source)
    result[..., :3] = source[..., :3] + (source[..., :3] - blurred) * amount
    result[..., 3] = source[..., 3]
    return result


def apply_cinematic_effect(pixels, ident: str, amount: float, frame: int = 0):
    """Apply one bounded Remotion-inspired effect using only CUDA operations."""
    if ident not in CINEMATIC_EFFECT_PARAMS:
        raise ValueError(f"Unsupported cinematic effect: {ident}")
    _, minimum, maximum, _ = CINEMATIC_EFFECT_PARAMS[ident]
    if type(amount) not in (int, float) or not isfinite(amount) or not minimum <= amount <= maximum:
        raise ValueError(f"{ident} intensity must be within {minimum} to {maximum}")
    if type(frame) is not int or frame < 0:
        raise ValueError("Cinematic effect frame must be a non-negative integer")
    if ident == "concat.sharpen":
        return _apply_sharpen(pixels, float(amount))
    if ident == "concat.glow":
        return _apply_glow(pixels, float(amount))
    import cupy as cp
    source = cp.ascontiguousarray(rgba(pixels))
    height, width = source.shape[:2]
    if height * width > 2 ** 29 - 1:
        raise ValueError("Cinematic effect surface exceeds CUDA kernel indexing limit")
    out = cp.empty_like(source)
    mode = _CINEMATIC_MODES[ident]
    _cinematic_effect_kernel()(((height * width + 255) // 256,), (256,),
        (source, out, cp.int32(width), cp.int32(height), cp.int32(mode),
         cp.float32(amount), cp.int32(frame)))
    return out

# The exact same original tables are embedded by the Rust catalogue and
# copied into the worker image. A whitelist prevents path-based imports.
CINEMATIC_LUT_IDS = frozenset((
    "concat.lut-teal-orange",
    "concat.lut-dark-cinema",
    "concat.lut-black-gold",
    "concat.lut-kodak-2383-style",
    "concat.lut-arctic-blue",
    "concat.lut-golden-hour",
    "concat.lut-bleach-bypass",
    "concat.lut-vintage-film",
    "concat.lut-soft-cinema",
    "concat.lut-cyberpunk",
))


@cache
def _cinematic_table(ident: str, device: int):
    if ident not in CINEMATIC_LUT_IDS:
        raise ValueError(f"Unknown built-in LUT: {ident}")
    folder = Path(__file__).with_name("cinematic_luts")
    if not folder.is_dir():
        folder = Path(__file__).resolve().parents[3] / "upstream/src/crates/concat-effects/cinematic-luts"
    table = CubeLut.load(folder / (ident.removeprefix("concat.lut-") + ".cube"))
    with cuda().cuda.Device(device):
        return table.upload()


def apply_cinematic_lut(pixels, ident: str, intensity: float):
    pixels = rgba(pixels)
    if ident not in CINEMATIC_LUT_IDS or not isfinite(intensity) or not 0 <= intensity <= 100:
        raise ValueError("Invalid built-in LUT or intensity")
    if intensity == 0:
        return pixels
    return apply(pixels, lut=_cinematic_table(ident, pixels.device.id), lut_intensity=intensity / 100)
