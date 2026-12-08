"""High-quality aspect-preserving CUDA scaling for the hybrid renderer."""
from __future__ import annotations

from functools import lru_cache

from .contract import cuda, rgba


# Catmull-Rom bicubic reconstruction. All sampling and writes stay on the
# active CUDA device; clamping prevents ringing from producing invalid RGBA.
_BICUBIC_SOURCE = r\"\"\"
__device__ __forceinline__ float cubic_weight(float x) {
    x = fabsf(x);
    if (x <= 1.0f) return 1.5f*x*x*x - 2.5f*x*x + 1.0f;
    if (x < 2.0f) return -0.5f*x*x*x + 2.5f*x*x - 4.0f*x + 2.0f;
    return 0.0f;
}
extern \"C\" __global__ void resize_bicubic_rgba(
    const float* src, float* dst, const int src_width, const int src_height,
    const int dst_width, const int dst_height) {
    const int x = blockIdx.x * blockDim.x + threadIdx.x;
    const int y = blockIdx.y * blockDim.y + threadIdx.y;
    if (x >= dst_width || y >= dst_height) return;
    const float source_x = (static_cast<float>(x) + 0.5f)
                         * (static_cast<float>(src_width) / dst_width) - 0.5f;
    const float source_y = (static_cast<float>(y) + 0.5f)
                         * (static_cast<float>(src_height) / dst_height) - 0.5f;
    const int base_x = static_cast<int>(floorf(source_x));
    const int base_y = static_cast<int>(floorf(source_y));
    const float fraction_x = source_x - base_x;
    const float fraction_y = source_y - base_y;
    float value[4] = {0.0f, 0.0f, 0.0f, 0.0f};
    for (int ky = -1; ky <= 2; ++ky) {
        const int sy = max(0, min(src_height - 1, base_y + ky));
        const float wy = cubic_weight(static_cast<float>(ky) - fraction_y);
        for (int kx = -1; kx <= 2; ++kx) {
            const int sx = max(0, min(src_width - 1, base_x + kx));
            const float weight = wy * cubic_weight(static_cast<float>(kx) - fraction_x);
            const int offset = (sy * src_width + sx) * 4;
            value[0] += src[offset + 0] * weight;
            value[1] += src[offset + 1] * weight;
            value[2] += src[offset + 2] * weight;
            value[3] += src[offset + 3] * weight;
        }
    }
    const int output = (y * dst_width + x) * 4;
    dst[output + 0] = fminf(1.0f, fmaxf(0.0f, value[0]));
    dst[output + 1] = fminf(1.0f, fmaxf(0.0f, value[1]));
    dst[output + 2] = fminf(1.0f, fmaxf(0.0f, value[2]));
    dst[output + 3] = fminf(1.0f, fmaxf(0.0f, value[3]));
}
\"\"\"


def fit_geometry(source_width: int, source_height: int,
                 target_width: int, target_height: int):
    """Return (width, height, x, y, scale) for a centered aspect-fit canvas."""
    values = (source_width, source_height, target_width, target_height)
    if any(type(value) is not int or value < 1 for value in values):
        raise ValueError("Scaling dimensions must be positive integers")
    scale = min(target_width / source_width, target_height / source_height)
    width = min(target_width, max(1, round(source_width * scale)))
    height = min(target_height, max(1, round(source_height * scale)))
    return width, height, (target_width - width) // 2, (target_height - height) // 2, scale


@lru_cache(maxsize=1)
def _resize_kernel():
    return cuda().RawKernel(_BICUBIC_SOURCE, "resize_bicubic_rgba", options=("--std=c++11",))


def fit_rgba_to_canvas(pixels, target_width: int, target_height: int):
    """Anti-aliased downscale or bicubic upscale of a CUDA RGBA frame.

    No host transfer or software fallback is performed. For transparent stills,
    the caller must premultiply alpha before resize and unpremultiply afterwards.
    """
    pixels = rgba(pixels)
    source_height, source_width = pixels.shape[:2]
    width, height, x, y, scale = fit_geometry(
        source_width, source_height, target_width, target_height)
    if (source_width, source_height) == (target_width, target_height):
        return pixels

    cp = cuda()
    source = cp.ascontiguousarray(pixels)
    if scale < 1.0:
        # Low-pass before reducing spatial frequency to suppress aliasing and
        # moire in fine text, stadium lines and repeated patterns.
        sigma = max(0.0, 0.5 * (1.0 / scale - 1.0))
        if sigma > 0.01:
            from cupyx.scipy.ndimage import gaussian_filter
            source = gaussian_filter(source, sigma=(sigma, sigma, 0.0), mode="nearest")

    resized = cp.empty((height, width, 4), dtype=cp.float32)
    threads = (16, 16, 1)
    blocks = ((width + threads[0] - 1) // threads[0],
              (height + threads[1] - 1) // threads[1], 1)
    _resize_kernel()(blocks, threads, (source, resized, source_width, source_height, width, height))
    canvas = cp.zeros((target_height, target_width, 4), dtype=cp.float32)
    canvas[y:y + height, x:x + width] = resized
    return canvas
