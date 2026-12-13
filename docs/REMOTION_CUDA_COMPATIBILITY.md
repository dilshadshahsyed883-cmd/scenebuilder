# Remotion-inspired CUDA compatibility

Scene Builder does not embed Remotion's React/Chromium renderer. Remotion is used as a
feature reference; compatible transitions are independently implemented in the existing
Rust/Concat + CuPy CUDA pipeline.

## Newly admitted native transition packages

| Effect package | CUDA kernel mode | Controls | Automatic SFX |
| --- | ---: | --- | --- |
| `concat.cube` | 207 | none | Air Sweep 01 |
| `concat.iris` | 208 | softness (0–100; default 15) | Quick Air Sweep |
| `concat.film-burn` | 209 | heat (0–100; default 70) | Cinematic Impact |
| `concat.light-leak-transition` | 210 | warmth (0–100; default 70) | Air Sweep 02 |
| `concat.zoom-blur-transition` | 211 | strength (0–100; default 70) | Quick Whoosh |

The desktop effect packages already provide their own preview shaders and parameter
metadata. The GPU capability allowlist now admits these same package IDs, and the CUDA
worker executes the corresponding native transition modes without a CPU-render fallback.

## Existing Remotion-style equivalents

Several Remotion presentations already have Scene Builder counterparts, although the
visual implementations are not guaranteed to be pixel-identical:

- Blur Slide → `concat.motion-blur-slide`
- Clock Wipe → `concat.clock-wipe`
- Cross Zoom / Zoom In-Out → `concat.smooth-zoom`
- Dissolve → `concat.cross-dissolve`
- Fade → `concat.fade-black` / `concat.fade-white`
- Book Flip / paper reveal → `concat.page-curl`
- Linear Blur → `concat.blur-dissolve`
- Push Cut / Slide → `concat.push`
- Wipe → `concat.linear-wipe`

## Verification required

The Python suite covers constructor validation, package allowlisting, preflight loading,
CUDA midpoint rendering, finite output, and exact source endpoints. A real NVIDIA GPU
acceptance render is still required before calling the feature production-verified.
