# Cinematic animation engine: implementation and source audit

This is a coding-level report, not a render-quality certification. Work began at
`729b4013c511f825fb4f1dabcfdae3d5f6cc17ac` on `main`. No build, test suite,
render, deployment, workflow dispatch or live MCP edit was run for this work.

## Implemented and source-verified

The existing 59 preset IDs and the In / Out / Combo UI remain intact. Native
`ClipKey` tracks remain the execution contract; no second renderer animation
engine, new user control or project migration was introduced.

- `concat-project/src/motion_math.rs`: shared quintic minimum-jerk blend,
  quintic Hermite position/velocity/acceleration bridge, closed-form spring
  accepting displacement and velocity, log-scale interpolation, and a bounded
  spatial arc-length lookup. These helpers are used by the actual generators.
- `concat-project/src/physics_motion.rs`: continuous sampling of the same
  physics equations used by existing native authoring. Recoil's initial velocity
  and spring release state enter the closed-form solver. Angular recoil trails
  translation; tumble's scale and angular responses have different frequencies.
- `concat-project/src/canvas_motion.rs`: an internal primitive mode reuses the
  existing path implementation while deferring coverage to the unified baker.
  Selected curved paths use arc-length inversion; scale uses log interpolation.
  Camera pushes no longer stop at an unnecessary middle scale checkpoint.
  Center Pop has a duration-attenuated anticipation contraction and overshoot;
  Spring Settle now has a spatial displacement to settle from.
- `concat-project/src/unified_motion.rs`: phase anchoring preserves spatial
  direction without reversing time; physics cadence depends on actual seconds.
  Phase-specific preferred durations replace a fixed percentage for every edge.
  In settles to its baseline; Out preserves its initial pose and fades away.
  Combo retains forward choreography and uses quintic recovery to the launch
  pose, including its incoming velocity and acceleration. Already periodic
  primitives retain their original cycle. Directional camera motions retain
  forward/return traversal. No universal neutral-pose envelope is imposed.
- The middle duration is divided into `ceil(middle / 7)` equal cycles. Each cycle
  is at most seven seconds and has the same primitive duration and sample count.
  Allocation reserves native key space for impact and phase-bridge knots.
- Exact ballistic impact instants are inserted as knots. Incoming and outgoing
  vertical tangents can differ at impacts; ordinary shared tangents remain C1.
- Predictive coverage computes one overscan gain for the complete sampled
  sequence. If the scale ceiling would be exceeded, choreography is attenuated
  uniformly. The existing convex control-pose coverage check also constrains
  native cubic handles, covering interpolation between samples. Path primitive
  samples use shared Hermite tangents before their boundary state is measured,
  avoiding false acceleration spikes from linear sample corners.
- `concat-export/src/lib.rs`: ordinary clips and compound parents share the
  velocity-derived shutter resolver. Preview and export pass the actual frame
  duration into compound composition, including offset selection exports.
- WGSL and CUDA animation-blur shaders both conjugate shutter rotation by the
  authored non-uniform stretch. The internal stretch ratio is derived by the
  renderer; the inspector and native API still expose only blur strength.

Paths above are under `upstream/src/crates/`, except the CUDA shader under
`cloud_render/scenebuilder/hybrid/motion_blur.py`.

## Existing defects corrected

| Previous source behavior | Correction |
| --- | --- |
| Distance-based phase reversal could reverse damping or gravity | All phase gestures run forward; their displacement is anchored spatially |
| Push In / Pan Right could change direction when used as In | Phase anchoring retains the primitive's direction |
| Every Combo was weighted back to neutral | Preset launch pose and continuous recovery replace the universal envelope |
| Oscillations were compressed into short edge durations | Cadence and displacement adapt independently to available seconds |
| Physics was baked, linearly interpolated, then baked again | Unified authoring samples the existing physics equations directly |
| Spring/elastic contraction was clipped to the baseline scale | Positive contraction survives until predictive coverage is planned |
| Ballistic impacts could be rounded into zero-velocity extrema | Explicit impact knots carry separate arrival/departure tangents |
| Independent path translation was clipped by instantaneous zoom room | Primitive paths reach the sequence-level coverage planner intact |
| Coverage corrections could follow each pose and pump zoom | A single predictive overscan gain preserves the scale choreography |
| Spring/elastic timing was clamped at its target | Rest-release timing retains overshoot and settles with pinned derivatives |
| Spring Settle had coincident spatial anchors | Its release now has a nonzero spatial displacement |
| Supplemental pop/spring impulses ignored short-clip strength | Primitive impulses follow duration-dependent strength |
| Compound-parent automatic blur kept default zero motion uniforms | Parents use the same shutter resolver as ordinary clips |
| Shutter rotation ignored non-uniform stretch | Matching inverse-stretch rotation in WGSL and CUDA |

## Preset identity inventory

Indices are the existing GUI/MCP preset indices. Direction variants are retained
as intentional variants, not counted as new algorithms. Identity is traced from
source; distinct visual quality still requires rendered inspection.

| Indices / existing presets | Motion identity retained or improved |
| --- | --- |
| 0 Spring Zoom | Rest-release spring step and overshoot |
| 1 Pendulum Swing | Displaced damped angular release |
| 2 Gravity Bounce | Ballistic fall, restitution flights and impact corners |
| 3 Elastic Pop | Contracted elastic release, overshoot and settling |
| 4 Inertia Glide | Exponential velocity decay |
| 5 Damped Shake | Two decaying angular modes |
| 6 Push In; 37 Push Out | Opposing continuous scale gestures |
| 7 Pan Right; 38 Pan Left; 39 Pan Up; 40 Pan Down | Four directional camera translations |
| 8 Fade In; 41 Fade Out | Dedicated opacity entrance/exit |
| 9 Top-left; 10 Top-right; 11 Bottom-left; 12 Bottom-right to Center | Four diagonal approaches |
| 13 Center Pop | Anticipation, scale impulse and softer follow-through |
| 14 Zoom at Left; 15 Zoom at Center; 16 Zoom at Right | Continuous zoom with three spatial focal trajectories |
| 17 Reverse to Corner | Outward corner journey |
| 18 Slide from Left; 19 Right; 20 Top; 21 Bottom | Four axial approaches |
| 22 Diagonal Fly-in | Diagonal crossing with its authored offset destination |
| 23 Spring Settle | Spatial spring approach plus scale follow-through |
| 24 Documentary Pan | Small lateral drift with a continuous slow push |
| 25 Fade and Scale | Coordinated opacity and contracting scale |
| 26 Alternating Inset | Seed-selected corner approach with secondary waves |
| 27 Breathing Loop | Low-amplitude scale breathing |
| 28 In / Hold / Out | Multi-stage opacity choreography |
| 29 Focus Journey | Two spatial legs through the central focus |
| 30 Spring Slide | Damped linear spring release |
| 31 Floating Bob | Vertical periodic bob |
| 32 Recoil Kick | Translational impulse and lagged angular follow-through |
| 33 Spiral Zoom | Scale approach and decaying angular response |
| 34 Orbit Motion | Elliptical translational orbit |
| 35 Zigzag Drift | Two spatial oscillation frequencies with decay |
| 36 Tumble Settle | Independently timed angular and scale releases |
| 42 Rotate Left; 43 Rotate Right | Opposing relative angular gestures |
| 44 Opacity Pulse | Opacity down/up cycle |
| 45 Orbit In; 46 Spiral Zoom | Curved inward paths with distinct turn counts and arc-length timing |
| 47 S-Curve Glide | Arc-length-timed S-shaped traverse |
| 48 Boomerang Return | Outward leg and authored return |
| 49 Push-Pull Zoom | Alternating scale impulses |
| 50 Floating Loop | Coordinated elliptical floating with duration-aware cadence |
| 51 Edge Sweep | Broad horizontal traverse |
| 52 Arc Drift | Arc-length-timed bowed traverse |
| 53 Pinball Journey | Three spatial legs |
| 54 Corner Relay | Four spatial legs through successive corners |
| 55 Staircase Motion | Alternating horizontal/vertical steps |
| 56 Wave Surf | Arc-length-timed traveling wave |
| 57 Magnetic Dock | Approach, docking interval and release |
| 58 Rail Switch | Horizontal travel with a separately timed vertical switch |

## Duration policy: source-derived, not executed results

The combined example selects physics presets for both edges, whose preferred
edge duration is 1.6 seconds. Other edges prefer 1.4 seconds for paths and 0.8
seconds for basic gestures. Each edge is limited to one quarter of the clip
when all three slots are present.

| Clip seconds | Combo alone: cycles × seconds | In / Combo / Out example: edge / middle cycles / edge |
| --- | --- | --- |
| 0.5 | 1 × 0.5 | 0.125 / 1 × 0.25 / 0.125 |
| 1 | 1 × 1 | 0.25 / 1 × 0.5 / 0.25 |
| 2 | 1 × 2 | 0.5 / 1 × 1 / 0.5 |
| 3 | 1 × 3 | 0.75 / 1 × 1.5 / 0.75 |
| 4 | 1 × 4 | 1 / 1 × 2 / 1 |
| 5 | 1 × 5 | 1.25 / 1 × 2.5 / 1.25 |
| 7 | 1 × 7 | 1.6 / 1 × 3.8 / 1.6 |
| 10 | 2 × 5 | 1.6 / 1 × 6.8 / 1.6 |
| 15 | 3 × 5 | 1.6 / 2 × 5.9 / 1.6 |
| 30 | 5 × 6 | 1.6 / 4 × 6.7 / 1.6 |

## Integration source evidence

- GUI: `concat/ui/workspace/media-pane.slint` enumerates indices 0–58;
  `concat/src/lib.rs` binds Apply; `studio/bulk_presets.rs::apply_unified_motion`
  delegates to the shared native operation. `studio.rs::apply_quick_unified`
  uses `unified_motion::command_with_geometry` directly.
- Live MCP: `concat/src/studio/live_production.rs` implements `NativeEditor` for
  `Studio`. Headless MCP: `concat-mcp/src/headless_production.rs` constructs
  `SavedEditor`, the other implementation of that same trait. Both reach
  `concat-api/src/native_production.rs` and the same unified commands.
- Persistence: `motion_preset.rs::replace_generated_with_recipe` validates the
  generated recipe and keys. `editor.rs` calls `unified_motion::refresh_project`;
  the unified rebaker refreshes timing and geometry after supported edits.
- Timeline: `model.rs::Clip::value_at` and `concat-core/src/animate.rs::Track`
  use the right endpoint's easing curve. Generated Hermite timing has an
  identity x-axis and is evaluated directly in the common cubic solver.
- Worker: `cloud_render/scenebuilder/hybrid/project.py::ease` implements that same
  identity-x cubic branch and right-key convention. Unified motion remains
  explicit native keys; it is not reimplemented in Python.
- Native preview/export: `concat-export/src/lib.rs::{passes_at,
  resolve_animation_blur,resolve_compound_plan,preview_sources_of}`.
- Worker blur: `hybrid/render.py::apply_picture_filters` and
  `hybrid/motion_blur.py::apply_animation_blur`, including compound surfaces.

## Research basis and reference limitations

The implementation uses published principles, not inferred proprietary equations:

- Apple, [Explore SwiftUI animation, WWDC23](https://developer.apple.com/videos/play/wwdc2023/10156/):
  velocity preservation and spring settling; the talk contains animation demonstrations.
- Adobe, [Speed between keyframes](https://helpx.adobe.com/after-effects/desktop/animate-in-after-effects/speed-between-keyframes/speed.html):
  velocity, influence, continuous tangents and spatial speed.
- Disney Animation, [Animation process](https://www.disneyanimation.com/process/animation/):
  staging, anticipation, follow-through and secondary action.
- CapCut, [Keyframe animation](https://www.capcut.com/tools/keyframe-animation):
  coordinated transform keys and speed-curve editing.

These references informed the source changes. No reference clip was downloaded
or compared against Scene Builder output. No claim is made about CapCut's
internal equations, exact equivalence or achieved visual competitiveness.

## Remaining architectural limits

- Native placement has uniform animated scale, XY translation, rotation and
  opacity. Non-uniform stretch is static. Dynamic pivots, general perspective
  and deformation are not implemented by these animation keys or exposed here.
- Generated rotation remains relative and unwrapped in time; existing manual
  multi-turn keys are preserved by the model and protected from preset overwrite.
  This work does not invent an automatic absolute-orientation or spin feature.
- The native timing format is cubic. Quintic targets and logarithmic scale are
  sampled into that format. Ordinary baked motion is C1; exact C2 is not
  guaranteed at every native knot, especially at extrema and coverage limits.
  Ballistic impacts deliberately allow velocity discontinuities.
- Predictive coverage is conservative and can require additional uniform
  overscan, changing the visible crop while preserving the authored crop fields
  and protected baseline region. At the scale ceiling it reduces motion. Exact
  maximal visible-area optimization is not implemented.
- Missing source dimensions defer spatial motion until geometry refresh. Native
  key count remains capped at 2,048; insufficient sampling budget is refused.
- Automatic blur remains opt-in, with 17 centered source-surface samples derived
  from a one-frame transform difference. It approximates a shutter; it is not
  full temporal scene integration, occlusion-aware blur or a deformation blur.
- Existing default-output-format restrictions in the native bulk operation
  remain. This work does not activate other renderer capabilities.

## Runtime and visual validation still required

Compilation/type checking, existing feature tests, GUI/Live/Headless MCP execution,
save/reload and trim/undo checks, WGSL/CUDA shader execution, and preview/export
frame comparisons remain unperformed by instruction. Render all 59 presets over
the requested duration matrix, alone and combined, with portrait/landscape and
cropped/stretched sources. Inspect velocity/acceleration, impact restitution,
phase joins, cycle joins, framing and stationary/fast blur. Compare actual output
against reference clips before accepting professional visual quality.

The full visual Definition of Done remains pending that authorized validation.
