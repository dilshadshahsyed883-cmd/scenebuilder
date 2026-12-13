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

## Verification

Run the HyperFrames browser check before rendering. Review actual frames and the final exported asset. A motion ledger validates the declared seam plan only; it cannot inspect the real movement or certify visual quality.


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
