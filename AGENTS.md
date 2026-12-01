# SceneBuilder — Permanent UI preservation rules

The user's previously approved desktop UI is the authoritative design baseline. Preserve the existing implementation unless the user explicitly authorizes a specific change. The main reference for the current consolidated editor work is commit 7cb531b40ed9a5672dd492d2876ee55af74225d4 plus subsequent explicitly approved UI changes. A feature request alone is not permission to redesign unrelated UI.

## Mandatory rules
- Preserve editor docking, pane proportions, tab/sidebar order, timeline layout, window/header layout, theme tokens, fonts, icons, margins, spacing, sizing, and existing responsive behavior.
- Reuse native Slint components and Theme tokens; no duplicate control families, arbitrary styling, or unrelated rearrangements.
- Library/browsing controls belong in the existing library; contextual settings, parameters and Apply actions belong in the existing right inspector. Preserve existing selection, None/Clear, defaults, bulk scope, Favorites and Undo behavior.
- Preset and Favorites libraries must follow the established card/grid design (including the approved two-column Favorites arrangement where applicable). New PNG and overlay presets must use equivalent previews and readable names; do not expose internal IDs as user-facing labels.
- Preserve existing features, categories and controls unless their removal or relocation is explicitly requested. Approved changes to Effects (Filters/Color, Particles, Overlays), independent IN/OUT controls, captions and missing recent projects are scoped exceptions, not permission to alter other panels.
- Integrate new features into their relevant existing panel. Reuse engines and ensure GUI, Live MCP, Headless MCP and renderer parity where applicable without altering the approved UI for unrelated features.
- Before completing UI work, review the UI diff against the approved baseline and list any intentional layout/interaction exceptions. Flag unauthorized changes rather than silently adopting them. During the current consolidated work, do not start tests/builds without the user's instruction; perform the final visual regression check at the approved verification stage. Do not claim visual parity from source inspection alone.
- Keep all approved current work on the existing consolidated branch; do not create additional branches or merge into main without approval.

These rules govern future changes; they do not certify that the current branch is visually identical or automatically revert intentional approved features.
