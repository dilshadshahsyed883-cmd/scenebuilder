# Scene Builder motion doctrine

This is the Scene Builder integration summary of HyperFrames' motion-continuity approach. It is a planning and review contract, not a claim that source inspection alone proves visual quality.

## Seam law

1. Pick one dominant direction for ordinary scene progression.
2. At a seam, keep the same axis and direction. Do not mirror a leftward exit into a rightward entry.
3. Cut while both scenes are moving. Avoid settling to rest before the cut and restarting from rest after it.
4. Match incoming speed to outgoing speed; the bridge ledger warns below 50% continuity.
5. On the Z axis, growing scale means pushing forward and shrinking scale means pulling back. Do not reverse that sign across the cut.
6. Reserve a different axis or direction for a meaningful story beat and document why it changes.

## Scene performance

- One hero move per scene; secondary moves should support it rather than compete.
- Motion should perform a narrative action. Do not fill holds with idle wobble, perpetual breathing or decorative drift.
- Use stillness deliberately before a climax or important reveal.
- Give text enough time to be read. Do not animate a title continuously after it has landed.
- Prefer a small number of transition families with a clear cause over a different effect on every cut.

## Deterministic render contract

- Every timed element must have stable identity and explicit start/duration.
- Use one paused timeline per composition and seek-safe GSAP tweens.
- No render-time network fetches, timers, Date.now(), or unseeded randomness.
- Do not tween display, visibility or autoAlpha on a HyperFrames clip; animate a child element.
- Use local assets and fonts. Keep source material and source attribution intact.

## Transition timing

The native transition model supports `linear`, `easeIn`, `easeOut`, `easeInOut`,
`smoothstep` and `spring`. Linear remains the default for existing projects.
The selected curve is evaluated from the frame index, with exact first/last frame
endpoints and the same timing contract in desktop preview, export and CUDA rendering.

Keep transition overlaps within both adjacent scene durations. A cut-relative overlay
remains a separate layer and must not shorten either scene.

## Automated motion assertions

Use the integrated `hyperframes_motion_assert` MCP operation after authoring the compositions and before `hyperframes_check`. It writes the project-level `index.motion.json` sidecar, which the official HyperFrames check discovers automatically and evaluates against the seeked browser timeline.

Supported assertions:

- `appearsBy`: a critical title or callout must become visible by a stated time.
- `before`: one element must appear before another, for example a headline before its supporting line.
- `staysInFrame`: a card, map label or other important element must remain inside the canvas.
- `keepsMoving`: a scene or selected region must not exceed its allowed static interval.

Example assertion set:

```json
{
  "assertions": [
    { "kind": "appearsBy", "selector": "#headline", "bySec": 0.6 },
    { "kind": "before", "a": "#headline", "b": "#supporting-line" },
    { "kind": "staysInFrame", "selector": ".source-card" },
    { "kind": "keepsMoving", "withinSelector": ".scene-motion", "maxStaticSec": 2 }
  ]
}
```

- Use selectors copied from the actual composition HTML. Never guess IDs or classes; missing selectors are reported as errors.
- Submit the complete project-level assertion set. Replacing an existing `index.motion.json` requires `replaceExisting=true`.
- Apply `keepsMoving` only to scenes that are meant to remain animated. Intentional holds and end cards should not be treated as frozen motion; the HyperFrames audit already exempts the final three seconds and declared hold elements.
- Keep assertions meaningful and sparse. A failed assertion is a review signal, not permission to add unnecessary movement.

## Verification

Run `hyperframes_check` before rendering. It evaluates layout, motion, contrast, runtime behavior and any declared motion assertions. Review the actual sampled frames and final exported asset as well: automated assertions catch seek and motion-contract failures, but they do not certify the creative quality of the edit.


## Transition and overlay timing

- Treat each cut as one seam slot: use one transition or one seam overlay, not both at
  the same seam. Do not place adjacent transition/overlay items.
- A transition uses an explicit positive integer frame span. It must fit inside both
  neighboring visual scenes; do not silently extend, trim or retime source footage to
  make an invalid transition fit.
- A transition overlap may change the combined sequence duration. A visual overlay
  must not shorten the adjacent scenes; place it on its own layer with explicit timing.
- When a cut-relative overlay is authored, center it on the seam by default and express
  any adjustment as an integer-frame offset. Validate that it remains within the
  neighboring scene boundaries.
- Keep the existing half-open frame-span and exact endpoint contract. Any future
  linear, eased or spring timing curve must be deterministic from the frame index,
  preserve the first and last frame endpoints, and keep current defaults unchanged.
- Motion blur is opt-in. Bound shutter angle and sample count, account for its render
  cost, and keep it on the native GPU path. Do not substitute a cheaper CPU effect or
  label a single directional blur preset as general transition motion blur.
- Transition SFX belong to the render-only audio projection. Do not add generated cues
  to the authored timeline, duplicate existing narration/music, or create sound for
  gentle/unknown cuts without an explicit mapping.
