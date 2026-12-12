# Universal Overlay Studio — source implementation status

## Coded on the consolidated branch
- Effects sidebar: Filters (Looks/Color), Particles, Overlays; existing rendering engines.
- Searchable cards, original-pixel PNG previews, native presets, custom recipes and Favorites. The GUI, Live MCP and Headless MCP discover the same shared PNG catalogue.
- Nine native composition/shape presets and 56 original procedural CC0 PNG assets. Shared custom PNGs are also discoverable, previewed from their decoded pixels and can be favourited by their content-addressed ID.
- PNG catalogue metadata is decoded from image bytes: dimensions, reduced and numeric aspect ratio, alpha-channel presence, actual transparent pixels, colour type, bit depth and byte size. Bundled assets expose their recorded CC0/source attribution; user-supplied assets are explicitly marked as having no recorded licence/source.
- Live preview support and GPU export verification are separate fields. Native preview support is reported from the image-layer path; GPU export remains marked not verified until an actual deployed render succeeds.
- Overlay inspector: duration, original/darkened/solid/PNG/blurred/gradient backgrounds, opacity, fades.
- Native shape, text, PNG and Gaussian blur-layer compositions, clip ownership, native grouping, relative transform, opacity and removal/ungroup.
- Independent IN and OUT slide/zoom selection, duration and strength using editable shared native keyframes.
- GUI custom preset save, rename, update, delete, reuse, supported typography and normalized keyframes. Shared PNG/video libraries use bounded content-addressed local storage; applying a preset materializes required PNGs and videos into the destination project's `overlay-assets/` or `media/` folder. Built-ins retain their stable IDs.
- Live/Headless MCP catalogue, asset/gradient preparation and revision-bound overlay batch actions. Prepare/import portable PNGs before applying a saved recipe in MCP. No generated file writes occur during timeline batch dry runs.
- Gradients use existing native PNG media, retain two colors and angle on overlay clips and saved recipes, and can be replaced on a selected overlay layer through GUI or revision-bound Live/Headless overlay_gradient_edit. Old PNG assets remain intact for undo and other clips. Blur uses existing Gaussian Blur.

## Asset-library work in this change

- The PNG Assets shelf now includes validated shared custom PNGs as well as bundled artwork. Cards use the original decoded PNG pixels rather than filenames or generated placeholder artwork; missing or hash-mismatched assets are not silently represented as valid.
- `preset_catalogue` with `family: "overlay-asset"` is searchable and paginated through the existing catalogue query. Each row reports source/licence, local availability, dimensions, aspect ratio, alpha and colour metadata, live-preview compatibility and a separate GPU-export status.
- Custom shared PNG favourites now use the same persisted overlay-favourites list as bundled PNGs in the GUI, Live MCP and Headless MCP.
- Desktop media-bin file-picker and drag/drop imports now use the same project-local media copy path by default; the original files remain untouched, and saved media references are project-relative.
- MCP `media_import` supports `copyToProject:true`: external files are copied into the project's `media/` folder using a streamed, bounded, SHA-256-addressed write, or reused when already inside the project. A create-new streaming fallback supports filesystems that do not provide hard links. Only a real project folder is accepted; failed imports remove their staged file and any newly-created empty media folder. The source is untouched. Live MCP accepts still images/screenshots up to 256 MiB; Headless accepts video, audio and images. Project copies are limited to 8 GiB.
- Project-local media references are stored relative to the project in saved documents and resolved to absolute paths only in the in-memory editor. Moving a project folder therefore carries copied screenshots, images, audio and video with it.
- Applied PNG/video overlay assets are resolved from project-local `overlay-assets/` and `media/` copies before consulting the shared AppData library. Once materialized, saved overlay recipes can be reused after moving the project without the original machine's shared asset library.
- Asset tags/collections and GPU render verification remain follow-up work; they are not claimed by this change.

## Remaining limitations and verification
- Persistent nested compound group IDs now retain per-node collapse states on grouping, ungrouping and copy; GUI opens a parent to reveal collapsed child nodes, and Live/Headless clip_group supports explicit groupId for collapse/expand. Native render lanes remain separate; nested-sequence compositing and parent effects are not implemented. Child editing now has an explicit GUI scope (existing context menu) and revision-bound native_commands compoundGroupId, with native free drag/trim/property edits, split/delete, and transactional guards against outside edits. The scoped view retains parent timeline time and original lanes; media insertion, ripple, duplication, and a separate local time ruler are not yet implemented. Group motion remains outer-group atomic.
- Native imported video backgrounds are source-coded for GUI and Live/Headless batch_edit; video must cover the requested duration, audio is muted, and native transforms/fades/group editing are reused. No automatic looping. Portable custom recipes still reject video layers rather than storing project-specific IDs. Standalone transparent-composition export is not implemented.
- GUI and Live/Headless MCP source-code share a dedicated bounded overlay library with legacy preference migration, serialized writes and revision-bound MCP save/update/rename/delete/favorite. Existing GUI sessions reload on library edit or restart; MCP catalogue reads the persisted library. Preset, custom and Favorites cards share asynchronous 320×180 native composition thumbnails rendered at a representative midpoint in an isolated scratch session. The cache uses the complete recipe for invalidation; PNG assets retain their original artwork. Failed renders fall back to the existing empty-art card. No active project, timeline, undo history or card layout is modified.
- Actual Windows/Slint compilation, runtime behavior, save/reopen, GPU ZIP inclusion and GPU alpha/blur rendering need verification. Source commits are not a verified release.
- No tests, builds, deployment or main-branch merge authorized in this development phase.

## Follow-up integration fixes (source only)

- Saved media overlays preserve frame-quantized relative child start/end fractions, native crop, masks and mask keys, flips, stretch, blend, and bounded GPU-catalogue effect chains. Portable video assets require a muted unretimed source starting at zero; prepare/import them before a revision-bound MCP preset application. Unsupported combinations still refuse explicitly. Shared fade/motion overrides are not combined with staggered authored layers.
- Independent audio extraction: in Live or Headless MCP call `edit_apply` with `command: {"op":"extractAudio","clipId":"<video-id>"}` and the open project path; save the project normally. This shares the host's physical audio asset extraction path with GUI detachment. Extraction is intentionally outside revision-bound production batches to avoid filesystem writes during dry runs. The extracted audio retains its own media reference, trim, speed, fades and gain; the original video is muted.
- Full Canvas particles are intentionally composed over the completed frame, including titles, in both desktop and cloud renderers. Clip Only remains confined to the source clip. Do not silently change these scope semantics.
- Compound parent rendering is not yet complete: transparent isolated SDR compositor support is present, but persistent parent effect state and the recursive GUI/desktop/cloud rendering paths must be integrated before claiming complete parity.

These changes were source-reviewed only; no runtime, build, or GPU verification is asserted.
