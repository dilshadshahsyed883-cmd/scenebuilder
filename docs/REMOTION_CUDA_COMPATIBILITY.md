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

### Transition timing

The shared transition model now supports six deterministic timing curves:

| Timing | Behavior |
| --- | --- |
| `linear` | Historical constant-speed progress; remains the default |
| `easeIn` | Quadratic acceleration |
| `easeOut` | Quadratic deceleration |
| `easeInOut` | Symmetric quadratic ease |
| `smoothstep` | Cubic smoothstep with zero endpoint velocity |
| `spring` | Normalized critically damped response; bounded and monotonic |

Timing is stored on the project transition, omitted from serialization when it is
`linear`, and carried through normal and parent-owned transition records. The Rust
frame planner applies the same curve for desktop preview and export; the Python CUDA
worker uses the matching formula for clip and compound transitions. All curves preserve
the existing frame-span convention and land exactly on both endpoints.
For legacy transition aliases, the historical linear setting keeps the
original desktop path. Selecting a non-linear curve routes that cut through its
equivalent native package, so the desktop frame planner and CUDA worker apply the
same curve without changing existing linear projects. The Scene Builder MCP
`clip_update` tool exposes this as `patch.transitionIn.timing`, with the same
six values listed above.

Temporal shutter-angle motion blur and cut-relative overlay placement remain separate
parity gaps; timing curves do not imply those features are implemented.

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


## 4. Remotion transition semantics and parity boundary

Remotion is a behavior reference, not a runtime dependency. The native renderer must
continue to implement supported behavior through the existing Concat/CUDA path.

The relevant Remotion model is:

- A transition overlaps its outgoing and incoming scenes. Its frame duration is
  subtracted from the combined sequence duration.
- An overlay is composited over a cut without shortening either adjacent scene. It is
  centered on the cut by default and may be shifted by an integer-frame offset.
- A seam accepts one transition or one overlay, not adjacent transition/overlay items.
  A transition must not exceed either neighboring scene's duration.
- Timing can be linear or spring-based. Spring timing can be fitted to a fixed integer
  frame duration; the curve must still reach its declared endpoint.
- Transition motion blur samples nearby times. Remotion exposes shutter angle and sample
  count; its documented defaults are 180 degrees and 16 samples. This is a quality/cost
  trade-off, not a free visual toggle.
- Transition sound can be attached to the presentation. Scene Builder's existing
  render-only SFX projection remains the preferred native implementation because it
  keeps generated cues out of the authored project.

The current CUDA catalogue already contains native transition packages and several
Remotion-inspired equivalents. That does **not** mean the complete Remotion presentation,
timing, overlay or motion-blur APIs are implemented.

### Explicit gaps to close before claiming parity

1. **General timing curves:** the native transition model has deterministic half-open
   frame spans, but does not yet expose a general per-transition linear/spring timing
   contract across all native presentations.
2. **Transition-wide temporal blur:** the existing motion-blur-slide transition and
   clip-level animation blur are not equivalent to shutter-angle/sample-based temporal
   blur on every transition presentation.
3. **Cut-relative overlays:** procedural overlays support explicit timing and scope, but
   a first-class “center this overlay on this cut, then apply a frame offset” authoring
   operation is not yet documented as a native timeline contract.
4. **Presentation coverage audit:** compare each Remotion presentation against the
   existing native transition IDs before adding anything. Similar names or visual
   resemblance are not proof of equivalent behavior. Prioritize genuinely missing
   presentations such as ripple-style distortion only after confirming there is no
   existing native equivalent.

### Implementation order

1. Add a versioned, bounded timing field to the shared project contract. Preserve current
   defaults and exact start/end frame behavior.
2. Add optional transition motion blur with bounded shutter angle and sample count.
   Keep it disabled by default, cap the render cost, and implement it on CUDA rather
   than falling back to CPU or rendering through Remotion.
3. Add a cut-relative overlay placement helper that preserves the underlying clip
   durations and validates the overlay against the adjacent scene boundaries.
4. Audit the remaining Remotion presentations against the native catalogue and add
   only unique effects, with desktop metadata, WGSL probes, CUDA kernels, preflight
   validation and SFX mappings where appropriate.
5. Compare desktop preview and a real NVIDIA CUDA export for frame timing, endpoints,
   alpha edges, motion continuity, SFX placement and render cost.

### Reference material

- [Remotion transition overview](https://www.remotion.dev/docs/transitioning)
- [TransitionSeries API](https://www.remotion.dev/docs/transitions/transitionseries)
- [Remotion transition timings](https://www.remotion.dev/docs/transitions/timings/)
- [Remotion motion blur](https://www.remotion.dev/docs/motion-blur/)
- [Remotion transition audio](https://www.remotion.dev/docs/transitions/audio-transitions)
- [HyperFrames upstream project](https://github.com/heygen-com/hyperframes)

Do not vendor or copy implementation code from reference projects. Reimplement the
required behavior against Scene Builder's existing contracts and retain each
dependency's applicable licence and attribution requirements.
