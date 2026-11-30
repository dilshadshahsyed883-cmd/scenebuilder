# Universal Overlay Studio
Initial foundation: embedded original transparent PNG starter assets, stable IDs,
and a typed engine registry. No third-party assets are included.
## Remaining work
- Consolidate Filters, Particles and Overlays into the existing Effects panel, as exactly three full-name entries in its left vertical sidebar, in that order. Filters contains Looks, Color and Favorites; move the existing Color effects (including Exposure and Contrast) under Filters > Color, without converting their engine types or changing their rendering, parameters or application behavior. Particles contains Particle effects and Favorites. Do not create a separate Color sidebar entry. Remove the redundant top-level Filters entry only after its full functionality is preserved in Effects > Filters. Do not add a separate top-level Overlays tab. Each section has its own search, preview and favorites where applicable. Overlays contains Presets, PNG Assets, Custom and Favorites; keep the existing card grid and right-side inspector conventions. The inspector exposes editable children, background, transform, opacity, and group IN/OUT animation. Preserve existing filter and particle controls, batch application and saved favorites.
- Arbitrary reference-driven ordered shapes, text, media, textures and icons; not fixed quote-only layouts.
- Editable grouped overlays with child access, group transforms, opacity, IN/OUT animation and atomic undo.
- Background modes: unchanged, darkened, blurred, solid, gradient, texture, custom media and transparent.
- Project-owned materialization, save/reopen, GPU ZIP inclusion, and transparent PNG compositing validation.
- Live and Headless MCP catalog/apply/edit/remove and revision-safe group operations.
- Expand asset pack with film grain, scratches, frames, smoke, glows, graphic marks, generic icons and more paper.
- Preserve existing renderer and native engines. Build/test only when explicitly ordered.
