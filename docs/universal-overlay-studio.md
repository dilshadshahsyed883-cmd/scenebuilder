# Universal Overlay Studio — source implementation status

## Coded on the consolidated branch
- Effects sidebar: Filters (Looks/Color), Particles, Overlays; existing rendering engines.
- Searchable cards, PNG previews, native presets, custom recipes and Favorites. GUI reads the shared native catalogue.
- Nine native composition/shape presets and twelve original CC0 transparent PNG assets.
- Overlay inspector: duration, original/darkened/solid/PNG/blurred/gradient backgrounds, opacity, fades.
- Native shape, text, PNG and Gaussian blur-layer compositions, clip ownership, native grouping, relative transform, opacity and removal/ungroup.
- Independent IN and OUT slide/zoom selection, duration and strength using editable shared native keyframes.
- GUI custom preset save, rename, update, delete, reuse, supported typography and normalized keyframes. Portable PNG files use bounded content-addressed local storage and are materialized in the destination project. Built-ins retain their stable IDs.
- Live/Headless MCP catalogue, asset/gradient preparation and revision-bound overlay batch actions. Prepare/import portable PNGs before applying a saved recipe in MCP. No generated file writes occur during timeline batch dry runs.
- Gradients use existing native PNG media, retain two colors and angle on overlay clips and saved recipes, and can be replaced on a selected overlay layer through GUI or revision-bound Live/Headless overlay_gradient_edit. Old PNG assets remain intact for undo and other clips. Blur uses existing Gaussian Blur.

## Remaining limitations and verification
- A collapsed, nested compound clip is not implemented. Native clip grouping preserves separate editable children and their render lanes.
- Native imported video backgrounds are source-coded for GUI and Live/Headless batch_edit; video must cover the requested duration, audio is muted, and native transforms/fades/group editing are reused. No automatic looping. Portable custom recipes still reject video layers rather than storing project-specific IDs. Standalone transparent-composition export is not implemented.
- GUI and Live/Headless MCP source-code share a dedicated bounded overlay library with legacy preference migration, serialized writes and revision-bound MCP save/update/rename/delete/favorite. Existing GUI sessions reload on library edit or restart; MCP catalogue reads the persisted library. Preset, custom and Favorites cards share asynchronous 320×180 native composition thumbnails rendered at a representative midpoint in an isolated scratch session. The cache uses the complete recipe for invalidation; PNG assets retain their original artwork. Failed renders fall back to the existing empty-art card. No active project, timeline, undo history or card layout is modified.
- Actual Windows/Slint compilation, runtime behavior, save/reopen, GPU ZIP inclusion and GPU alpha/blur rendering need verification. Source commits are not a verified release.
- No tests, builds, deployment or main-branch merge authorized in this development phase.
