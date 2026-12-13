# Remotion-inspired CUDA video features

Scene Builder does not embed Remotion's React/Chromium renderer. Remotion is a
feature reference. Compatible effects are independently implemented in the existing
Rust/Concat + CuPy CUDA pipeline; desktop WGSL packages provide the catalogue metadata
and preview shader contract.

## 1. Transitions

New native CUDA transition packages:

| Package | CUDA kernel mode | Controls | Automatic SFX |
| --- | ---: | --- | --- |
| `concat.cube` | 207 | none | Air Sweep 01 |
| `concat.iris` | 208 | softness (0–100) | Quick Air Sweep |
| `concat.film-burn` | 209 | heat (0–100) | Cinematic Impact |
| `concat.light-leak-transition` | 210 | warmth (0–100) | Air Sweep 02 |
| `concat.zoom-blur-transition` | 211 | strength (0–100) | Quick Whoosh |

Existing equivalents include Blur Slide, Clock Wipe, Cross Zoom, Dissolve, Fade,
Book Flip/Page Curl, Linear Blur, Push/Slide and Wipe. The transition engine retains
the native half-open timing contract and explicit SFX mapping.

## 2. Clip effects

The CUDA worker now admits and dispatches these eight native effect packages:

| Package | Main control | CUDA implementation |
| --- | --- | --- |
| `concat.vignette` | Strength | Per-pixel radial falloff |
| `concat.film-grain` | Amount | Deterministic frame-seeded grain in log light |
| `concat.chromatic-aberration` | Shift (px) | Bilinear channel sampling |
| `concat.fisheye` | Strength | Aspect-correct lens remapping |
| `concat.pixelate` | Block size | 4×4 premultiplied block sampling |
| `concat.halftone` | Dot size | Luma-driven halftone dots |
| `concat.glow` | Amount | Linear-light, premultiplied Gaussian bloom with antialiased 4× downsampling |
| `concat.sharpen` | Amount | Five-by-five Gaussian unsharp mask |

They use the same project effect IDs and bounded parameter ranges as the desktop
catalogue. Existing Adjust, colour, LUT, Gaussian blur, motion blur and timeline-look
paths remain available.

## 3. Overlays

The procedural overlay renderer keeps source frames on CUDA and supports independent
timing, seed, opacity, animation, clip-only/full-canvas scope and blend modes.

Existing presets cover stars, sparkles, embers, fireflies, bokeh, dust, snow, rain,
ash, light leaks, shooting stars, confetti, smoke-like dark plumes, debris, grunge and ink.

Four additional packages are now registered in both the desktop effect catalogue and
CUDA worker:

- `concat.particles-film-scratches`
- `concat.particles-lens-flare`
- `concat.particles-smoke`
- `concat.particles-film-dirt`

Imported transparent PNG/video overlays can also use the normal GPU layer compositor;
supported layer blend modes are Normal, Multiply, Screen, Add, Lighten and Darken.

## Verification and limitations

Python CI validates effect parameter bounds, project preflight, overlay package metadata,
deterministic reference output, transition timing and SFX mappings. The hosted Python
runner has no working CuPy CUDA runtime, so CUDA kernel execution is skipped there.
The Windows CI also validates built-in effect manifests and WGSL shader interfaces.
Hosted CI does not provide a CUDA runtime, so a passing Python job is not a GPU render
acceptance test.

### Local NVIDIA GPU acceptance

Run these on a machine with a supported NVIDIA driver, CUDA runtime and CuPy installed.
The environment flags deliberately turn a missing GPU into a test failure instead of
silently skipping the GPU-only suites.

PowerShell:

```powershell
$env:CONCAT_REQUIRE_CUDA = "1"
python -m unittest cloud_render.scenebuilder.tests.test_hybrid_filters.CudaFilterTests -v
python -m unittest cloud_render.scenebuilder.tests.test_hybrid_particles.CudaProceduralOverlayTests -v
python -m unittest cloud_render.scenebuilder.tests.test_hybrid_transitions.TransitionGpuTests -v
```

Then validate the native WGSL package probes, including the four new overlay probes:

```powershell
$env:CONCAT_REQUIRE_GPU = "1"
cd upstream/src
cargo test --locked -p concat-render every_package_probe_holds -- --nocapture
```

The final acceptance pass should export a representative 1080p timeline containing
each new transition, clip effect and overlay, then compare the desktop preview and
CUDA export for timing, alpha edges, highlight handling, frame-to-frame stability and
render time. Do not mark production-ready until that GPU pass succeeds.
