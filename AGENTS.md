# SceneBuilder — Permanent UI preservation rules

The user's previously approved desktop UI is the authoritative design baseline. Preserve the existing implementation unless the user explicitly authorizes a specific change. The main reference for the current consolidated editor work is commit 7cb531b40ed9a5672dd492d2876ee55af74225d4 plus subsequent explicitly approved UI changes. A feature request alone is not permission to redesign unrelated UI.

## Mandatory rules
- Fresh-project policy: The user has no existing projects to preserve. Do not design around legacy project files, old project formats, migration, or backward compatibility with historical saved projects. Prioritize clean current architecture and correct behavior for newly created projects. This does not authorize unrelated feature removal or breaking existing MCP/API contracts.
- Preserve editor docking, pane proportions, tab/sidebar order, timeline layout, window/header layout, theme tokens, fonts, icons, margins, spacing, sizing, and existing responsive behavior.
- Reuse native Slint components and Theme tokens; no duplicate control families, arbitrary styling, or unrelated rearrangements.
- Library/browsing controls belong in the existing library; contextual settings, parameters and Apply actions belong in the existing right inspector. Preserve existing selection, None/Clear, defaults, bulk scope, Favorites and Undo behavior.
- Preset and Favorites libraries must follow the established card/grid design (including the approved two-column Favorites arrangement where applicable). New PNG and overlay presets must use equivalent previews and readable names; do not expose internal IDs as user-facing labels.
- Preserve existing features, categories and controls unless their removal or relocation is explicitly requested. Approved changes to Effects (Filters/Color, Particles, Overlays), independent IN/OUT controls, captions and missing recent projects are scoped exceptions, not permission to alter other panels.
- Integrate new features into their relevant existing panel. Reuse engines and ensure GUI, Live MCP, Headless MCP and renderer parity where applicable without altering the approved UI for unrelated features.
- Before completing UI work, review the UI diff against the approved baseline and list any intentional layout/interaction exceptions. Flag unauthorized changes rather than silently adopting them. During the current consolidated work, do not start tests/builds without the user's instruction; perform the final visual regression check at the approved verification stage. Do not claim visual parity from source inspection alone.
- Keep all approved current work on the existing consolidated branch; do not create additional branches or merge into main without approval.

These rules govern future changes; they do not certify that the current branch is visually identical or automatically revert intentional approved features.

## Permanent AI intelligence and MCP responsibility rule
- **ChatGPT is the intelligence and editorial decision-maker; MCP is the tool interface.** MCP means Model Context Protocol: it exposes Scene Builder's context and actions to ChatGPT. Do not describe MCP itself as the AI brain, and do not move ChatGPT's reasoning into hard-coded MCP heuristics.
- ChatGPT must make the semantic and creative decisions for documentary work: understand the full narration and story context; identify story beats; decide which visual treatment best serves each moment; select among B-roll, interviews, archival footage, source cards, maps, charts, captions, typography, transitions, overlays and sound design; and determine the intended pacing and visual emphasis.
- Scene Builder MCP tools must provide accurate, relevant, structured project/timeline/media context and expose reliable operations for ChatGPT to inspect, prepare, validate, apply and render its decisions. Tools should return evidence, candidates and constraints—not silently make final editorial choices.
- Keep deterministic code for factual retrieval, transcription/timestamp handling, frame arithmetic, media inspection, schema validation, safety checks, preflight, execution and quality measurements. Do not use keyword matching, fixed scoring, preset rules or other heuristics as a substitute for ChatGPT's semantic understanding or creative judgement.
- Never invent source facts, quotations, dates, footage, transcript wording, clip timings or evidence. ChatGPT must distinguish verified facts from suggestions and request or inspect evidence when needed. Exact timing must come from the actual timeline or transcript, not guessed narration estimates.
- Do not add a second embedded LLM, autonomous editorial agent or competing intelligence service unless the user explicitly approves it. Keep the existing ChatGPT-to-MCP workflow as the reasoning path, with user approval and existing project safeguards respected for consequential edits.
- For every new documentary feature, define the division explicitly: **ChatGPT decides what should happen and why; MCP exposes context and performs validated operations; Scene Builder remains the authoritative project/timeline and final-export system.**

## Permanent MCP scalability and release validation rules
- Use one shared tool registry and schema generation/validation engine across Live and Headless MCP. Preserve tool names, required properties, enums, defaults, constraints, authorization, and complete discovery. Do not introduce parallel engines or remove features to meet a size target.
- Aggregate catalogue size and individual tool size are diagnostic budgets, not arbitrary build gates. Report total UTF-8 bytes, tool count, largest tools, and per-tool sizes on each release smoke run; compare the report with prior releases when available. Review excessive growth, but do not fail a release solely because a valid catalogue grows.
- Keep schemas self-contained. Reuse exact repeated definitions within a schema only when it reduces size and preserves validation and client compatibility. Preserve essential field guidance; never strip it dynamically to satisfy an aggregate budget. Do not share references across independent tool schemas.
- Preserve the full unpaginated tools/list response for existing clients. Support explicit opt-in cursor pagination on the same registry; return every tool exactly once, in stable order, without truncating schemas. Treat cursor and page-size errors as invalid parameters. Document the extension and retain backwards compatibility.
- Release smoke tests must still fail on missing/duplicate tools, invalid schemas or unresolved references, broken required fields, contract or authorization regressions, invalid pagination, or a failed packaged MCP handshake. Keep source contract/sample coverage and safety tests intact.
- Do not trigger a test workflow, EXE build, GPU image rebuild or unrelated UI change without user authorization.

MCP discovery extension: clients that support paging may start tools/list with params._meta["scenebuilder.toolsPageBytes"] set to an integer from 16,384 to 262,144. Follow the returned nextCursor in params.cursor until absent. The byte target is soft for a single indivisible tool. Ordinary tools/list requests return the entire catalogue, with no cursor.

## Permanent manual-only EXE build policy (owner instruction, 2026-12-14)
- Never start an EXE build automatically after source edits, commits, pushes, merges or completed fixes. Build the EXE only when the user explicitly requests it.
- Main-branch EXE workflows must remain manual-only (`workflow_dispatch`); reusable build engines may use `workflow_call` from explicitly requested manual runs. Do not restore automatic EXE build triggers.
