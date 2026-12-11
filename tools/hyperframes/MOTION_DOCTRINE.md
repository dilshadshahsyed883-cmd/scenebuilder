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
