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
documented defaults of 180 degrees and 16 samples. More samples improve smoothness but
increase rendering work.

This is materially different from a single spatial blur or a directional
motion-blur-slide effect. A native implementation must sample the transition's
time-dependent presentation and remain on the CUDA path.

### Transition sound

Remotion can attach audio to a transition presentation. Scene Builder already has a
separate render-only transition-SFX projection. Preserve that boundary: generated
transition sounds must not become authored timeline clips or duplicate narration and
music.

## Existing Scene Builder coverage

The current native feature inventory is documented in
[REMOTION_CUDA_COMPATIBILITY.md](REMOTION_CUDA_COMPATIBILITY.md):

- Native CUDA transition packages: cube, iris, film burn, light-leak transition and
  zoom-blur transition.
- Existing transition equivalents include blur slide, clock wipe, cross zoom,
  dissolve, fade, book flip/page curl, linear blur, push/slide and wipe.
- The native transition engine uses half-open frame spans and explicit SFX mappings.
- Eight native clip effects and the procedural overlay catalogue are dispatched by the
  CUDA worker, with corresponding desktop effect metadata and WGSL package contracts.

Treat these as existing implementations, not proof of complete Remotion API parity.

## Prioritized engineering gaps

| Priority | Gap | Required behavior |
| --- | --- | --- |
| 1 | Shared timing contract | **Implemented:** six bounded curves, deterministic frame-index evaluation, linear default and exact endpoints across desktop preview/export and Python CUDA |
| 2 | Transition motion blur | Pending: optional shutter-angle/sample-based temporal sampling on CUDA, disabled by default and bounded for performance |
| 3 | Cut-relative overlays | Pending: center on a selected cut, support an integer-frame offset and preserve both scene durations |
| 4 | Presentation audit | Pending: compare each Remotion presentation with existing native IDs; add only genuinely unique effects |
| 5 | Visual acceptance | Pending: compare desktop preview with real NVIDIA CUDA exports, including alpha, timing, SFX and render cost |

## Acceptance rules

- Keep the current HyperFrames integration inside Scene Builder's existing MCP. Do not
  introduce a second MCP server or a separate editing application.
- Keep HyperFrames' browser-GPU capture distinct from Scene Builder's final GPU export.
- Do not add Remotion as a runtime renderer or silently switch to CPU rendering.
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
