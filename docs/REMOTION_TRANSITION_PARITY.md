# Remotion transition parity plan

## Purpose

Use high-quality motion systems as design references while keeping Scene Builder's
native timeline, MCP contracts and GPU renderer authoritative. Remotion's
TransitionSeries is a reference model for sequencing, timing, overlays and motion
blur; HyperFrames remains the editable HTML/CSS/GSAP composition path for full-frame
scenes. Neither reference replaces Scene Builder's final GPU export.

## Reference patterns

### Scene transitions

Remotion separates three concepts:

- **Sequence:** a scene with a known frame duration.
- **Transition:** an overlap between two adjacent scenes. Both scenes are rendered
  during the overlap, so the combined sequence duration is reduced by the transition
  duration.
- **Overlay:** a visual element over the cut. It does not shorten either scene and is
  centered on the seam by default, with an optional integer-frame offset.

The reference API also rejects invalid seam arrangements: transitions cannot exceed
either adjacent scene, and transition/overlay items cannot be adjacent to one another.
These rules are useful for Scene Builder's timeline preflight even though its native
clip model is not a React TransitionSeries.

### Timing

Remotion offers linear timing and spring timing. A spring may be stretched to a fixed
frame duration, and its rest threshold affects how much of the spring curve is fitted
into that duration.

For Scene Builder, timing must be a deterministic function of the integer frame index.
It must preserve exact start/end behavior and must not depend on wall-clock time,
timers, random values or browser playback state.

### Motion blur

Remotion's transition motion blur samples nearby points in time and blends the
resulting images. Its transition API exposes shutterAngle and samples, with
documented defaults of 180 degrees and 16 samples.

The hybrid CUDA worker now implements opt-in temporal accumulation through the
transition's generic `params`: `shutter_angle` (0–360 degrees, default 0/off) and
`shutter_samples` (2–16, default 16). It uses deterministic symmetric subframe samples,
linear reconstruction from neighboring integer-frame renders and alpha-aware CUDA
accumulation. A scope needs at most three unique timeline-frame surfaces per affected
output frame. The hybrid CUDA worker exposes the complete owning render scope; simultaneous
transitions in that scope share the strongest active shutter setting. The WGPU monitor preview and local WGPU export currently accumulate the full output
frame using the strongest active shutter across that frame, so nested-scope equivalence
remains part of visual acceptance. Exact
transition endpoints are left unblurred.

This is distinct from a spatial blur or directional motion-blur-slide. Source and
regression-test changes now cover the hybrid CUDA worker and desktop WGPU monitor
preview, but tests/builds have not been run; real NVIDIA execution, visual preview
acceptance and final local WGPU export parity remain unverified.

### Transition sound

Remotion can attach audio to a transition presentation. Scene Builder already has a
separate render-only transition-SFX projection. Preserve that boundary: generated
transition sounds must not become authored timeline clips or duplicate narration and
music.

## Remotion presentation coverage audit

**Reference checked:** the official [Remotion presentation catalogue](https://www.remotion.dev/docs/transitions/presentations/), including its built-in presentation list. The audit below compares that list with the current `hyperframes` branch's native package manifests, `NATIVE_TRANSITIONS` dispatch, and CUDA transition implementations.

Status meanings:

- **Native match:** a corresponding native transition package/implementation is present. This is not a claim of pixel-for-pixel parity.
- **Related, not equivalent:** a nearby native treatment exists, but its motion, geometry or visual behavior differs.
- **No direct mapping:** no corresponding transition ID and CUDA-worker dispatch were found in the inspected branch.

| Remotion presentation | Current Scene Builder mapping | Audit |
| --- | --- | --- |
| `blurSlide()` | `concat.motion-blur-slide` | Related, not equivalent: directional push/seam blur is not shutter-angle temporal sampling. |
| `bookFlip()` | `concat.page-curl` | Related, not equivalent: page-curl reveal is not the shaded 3D book-page turn. |
| `clockWipe()` | `concat.clock-wipe` | Native match: radial clock reveal. |
| `crosswarp()` | `concat.crosswarp` | Native counterpart: opposing horizontal/vertical source warps. Visual parity unverified. |
| `crossZoom()` | `concat.smooth-zoom`, `concat.zoom-blur-transition` | Related, not equivalent: zoom/crossfade treatments exist, but not the same moving-centre dual-scene warp. |
| `cube()` | `concat.cube` | Native match: 3D cube-face rotation. |
| `dissolve()` | `concat.cross-dissolve`, `concat.blur-dissolve` | Related, not equivalent: the Remotion glowing-edge burn-through is not established by these IDs. |
| `dreamyZoom()` | `concat.smooth-zoom`, `concat.zoom-blur-transition` | Related, not equivalent: no matching white-flash plus gentle-rotation presentation. |
| `fade()` | `fade-black`, `fade-white`, `concat.cross-dissolve` | Native fade family; exact presentation details differ by preset. |
| `filmBurn()` | `concat.film-burn` | Native match: over-exposed film-burn transition. |
| `flip()` | `concat.flip` | Native counterpart: shaded vertical-axis face flip. Visual parity unverified. |
| `iris()` | `concat.iris` | Native match: circular reveal from the centre. |
| `linearBlur()` | `concat.linear-blur` | Native counterpart: nine-tap horizontal blur across a scene blend. Visual parity unverified. |
| `none()` | Plain cut | Native baseline: no visual transition. |
| `pushCut()` | `concat.push`, `native-push` | Related, not equivalent: push exists, but the punch/flash treatment is not established. |
| `ripple()` | `concat.ripple` | Native match: travelling radial wave displaces the outgoing scene while the incoming scene is revealed. |
| `slide()` | `concat.push`, legacy `push` / `slide` | Native slide/push family; direction and exact scene motion require parity verification. |
| `swap()` | `concat.swap` | Native counterpart: scaled scene cards pass with a reflected lower edge. Visual parity unverified. |
| `wipe()` | `concat.linear-wipe`, `concat.clock-wipe`, `concat.iris`, legacy `wipe-left/right` | Native wipe family; these are distinct geometries, not one interchangeable effect. |
| `zoomBlur()` | `concat.zoom-blur-transition` | Native match: radial zoom-blur transition. |
| `zoomInOut()` | `concat.smooth-zoom` | Related, not equivalent: no two-stage zoom-in / crossfade / zoom-out sequence. |

**Audit result:** the 21-presentation inventory now includes native counterparts for crosswarp, flip, linearBlur and swap in addition to ripple. Each new counterpart has a desktop effect manifest, WGSL shader/endpoint probes, CUDA worker dispatch, bounded intensity and render-only SFX mapping. They are original native implementations, not a pixel-for-pixel Remotion parity claim. Source and regression coverage have been authored; none of the new tests, builds or GPU/visual acceptance runs has been executed.

The native transition engine uses half-open frame spans and explicit SFX mappings. The procedural overlay catalogue and native clip effects remain separate capabilities; their presence does not count as transition-presentation coverage.

## Prioritized engineering gaps

| Priority | Gap | Required behavior |
| --- | --- | --- |
| 1 | Shared timing contract | **Implemented:** six bounded curves, deterministic frame-index evaluation, linear default and exact endpoints across desktop preview/export and Python CUDA |
| 2 | Transition motion blur | Hybrid CUDA, desktop WGPU monitor-preview and local WGPU export source implementations committed; bounded opt-in controls and regression tests authored. Test execution, real NVIDIA acceptance, nested-scope equivalence and visual parity remain pending. |
| 3 | Cut-relative overlays | Source implemented: hyperframes_render cutClipId + offsetFrames centers a rendered overlay on a validated adjacent cut, preserves both scene durations and refuses out-of-bounds placement. Runtime acceptance pending. |
| 4 | Presentation audit | **Audit complete:** 21 reference presentations classified; `concat.ripple` implemented as the first verified missing effect; four formerly missing native counterparts are implemented; visual acceptance remains pending |
| 5 | Visual acceptance | Pending: compare desktop preview with real NVIDIA CUDA exports, including alpha, timing, SFX and render cost |

## Acceptance rules

- Keep the current HyperFrames integration inside Scene Builder's existing MCP. Do not
  introduce a second MCP server or a separate editing application.
- Keep HyperFrames' browser-GPU capture distinct from Scene Builder's final GPU export.
- Do not add Remotion as a runtime renderer. Browser capture requires GPU; MP4 uses hardware encoding. Transparent ProRes MOV permits CPU encoding only through the explicit encoder=software option; no silent fallback.
- Preserve source footage, narration timing, authored timeline edits and existing
  project contracts.
- Keep desktop catalogue metadata, shared MCP schemas, GPU preflight, CUDA kernels,
  WGSL package probes and SFX mappings in sync.
- A source check or software-rendered fixture is not real NVIDIA GPU acceptance.
  Production readiness requires a representative NVIDIA export and visual comparison.

## References

- [Remotion transitions](https://www.remotion.dev/docs/transitions/)
- [TransitionSeries](https://www.remotion.dev/docs/transitions/transitionseries)
- [Transition timings](https://www.remotion.dev/docs/transitions/timings/)
- [Motion blur](https://www.remotion.dev/docs/motion-blur/)
- [Transition audio](https://www.remotion.dev/docs/transitions/audio-transitions)
- [HyperFrames](https://github.com/heygen-com/hyperframes)
