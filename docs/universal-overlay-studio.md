# Universal Overlay Studio — source implementation status

## Coded
- Effects sidebar: Filters (Looks/Color), Particles, Overlays. Native rendering engines reused.
- Searchable overlay cards, PNG previews, built-in presets, custom recipes and Favorites.
- Four native editorial layouts and twelve original CC0 transparent PNG assets.
- Overlay inspector: duration, original/darkened/solid/imported-PNG background, opacity, fades.
- Native shape, text and imported PNG compositions, layer ownership, grouping, relative transform, opacity and remove/ungroup.
- GUI custom shape/text preset save, rename, update, delete and reuse. Native keyframes and supported typography are preserved.
- MCP Live/Headless preset discovery, asset preparation and revision-bound overlay batch actions. Prepare/import PNGs before revision-bound placement.
- Imported PNG backgrounds can contain textures, gradients or custom artwork. No new render engine.

## Remaining limitations and verification
- Custom recipe persistence currently refuses project-specific image layers instead of saving broken media IDs.
- Advanced background blur and generated editable gradients, animated/video background media, a collapsed single compound-clip timeline representation, and dedicated group animation controls beyond fade are not implemented.
- Custom preset CRUD is GUI-side; MCP can discover and replay recipes. Cards show schematic or PNG previews, not a rendered composition preview.
- GPU ZIP inclusion, alpha compositing, native shape/text output, Windows and Slint compilation, runtime behavior, and full regression suite must be verified.
- No tests or builds have been run for this work per development workflow. Do not claim release readiness.
