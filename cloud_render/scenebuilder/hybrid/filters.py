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
