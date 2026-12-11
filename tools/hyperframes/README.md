# Scene Builder × HyperFrames — integrated MCP workflow

HyperFrames is integrated into the existing Scene Builder MCP. There is **no second MCP server** and no separate editing application to operate. ChatGPT calls the hyperframes_* tools exposed by Scene Builder's current MCP process.

## Final workflow

1. Read the open Scene Builder timeline with hyperframes_context.
2. Analyze the complete documentary narration with hyperframes_scene_plan. It returns ordered visual recommendations, evidence requirements and registry search terms; it does not invent sources or alter the timeline.
3. Run hyperframes_media_audit before selecting supporting footage. It reports usage/repetition, unused sources, duplicate paths, resolution and aspect-ratio warnings; it does not inspect frames or decide what a shot depicts.
4. Copy only the selected source footage into HyperFrames/assets with hyperframes_prepare_sources. The originals are never moved or modified. The returned relativePath values are relative to the HyperFrames workspace and can be used directly in composition HTML.
5. Search or list the official HyperFrames registry with hyperframes_catalog.
6. Install blocks/components with hyperframes_add. Blocks are mounted using HyperFrames' native data-composition-src nested-composition contract; the MCP does not create ordinary iframes. Optional variables are passed to the official CLI and mounted as data-variable-values.
7. Or author an editable HTML/CSS/JavaScript composition with hyperframes_compose. The supplied HTML must wrap its div#root with data-composition-id inside a template element, as required by HyperFrames for external nested compositions.
8. Transcribe narration locally with hyperframes_media (operation=transcribe). Request format=vtt or format=srt when a subtitle file is needed for captions; the model and language remain selectable.
9. Generate a transparent synchronized caption composition with hyperframes_captions. It groups words into readable phrases, preserves word-level timings when present, and explicitly reports when subtitle-cue timing had to be estimated.
10. Declare motion requirements with hyperframes_motion_assert after the compositions are authored. It writes the project-level index.motion.json sidecar with verified selectors and expectations for entrances, stagger order, safe framing and required movement. Supply the complete project assertion set; replacing an existing sidecar requires replaceExisting=true.
11. Validate with hyperframes_check. This runs HyperFrames' browser, layout, motion, contrast and runtime checks. It automatically discovers index.motion.json and evaluates its assertions against the seeked browser timeline. The CLI may write a check report and browser-compatible proxy media into the workspace; the tool is non-read-only and non-idempotent. Its JSON report is returned even when the CLI exits with a findings status.
12. Render and insert with hyperframes_render. It runs the quality gate with browser GPU capture enabled, renders an H.264 MP4 with --browser-gpu (Chrome/WebGL GPU capture) and --gpu (GPU video encoding), imports the file through Scene Builder's normal MediaImport API, verifies the imported resolution/frame rate/duration, and places a muted clip on a free topmost visible editable track. If no free track exists, it creates a new top track. A caller may supply trackId; allowOverlap=true is required to intentionally overlap an existing clip.
13. Use Scene Builder's existing GPU export to render the complete documentary, including narration and music.

## The eleven integrations

| Priority | Integration | Integrated operation |
| --- | --- | --- |
| 1 | Animation Registry | hyperframes_catalog + hyperframes_add |
| 2 | Cinematic Typography | Official text blocks/components + custom HTML/CSS/GSAP compositions |
| 3 | Source Cards | Social post, Reddit, YouTube comment, news and custom source-card blocks |
| 4 | Caption Components | hyperframes_captions + official caption components |
| 5 | Transition Library | Official transition blocks/components |
| 6 | Charts & Maps | Official chart, heatmap and map blocks |
| 7 | Motion Doctrine | hyperframes_motion_assert + hyperframes_check seeked-timeline assertions |
| 8 | Media Tools | hyperframes_media: local audio analysis, transcription and colour-treatment preview/apply |
| 9 | Asset Intelligence | hyperframes_media_audit: usage, repetition, unused media, duplicate paths and technical suitability |
| 10 | Documentary Scene Intelligence | hyperframes_scene_plan: script segmentation, visual recommendations, evidence flags and registry search terms |
| 11 | Narration Synchronization | Word-timed transcription, grouped caption overlays and explicit timing-quality warnings |

## MCP tools

- hyperframes_scene_plan: read-only documentary script analysis. Returns full narration text per scene, ranked visual candidates, visual-balance and repetition guidance, composition layout, motion and transition recommendations, heuristic cue strength, evidence-verification flags and registry search terms. The AI editor makes the final semantic choice. It does not modify the timeline, access external sources or install assets; exact timing still comes from the narration transcript.

- hyperframes_doctor: check the local HyperFrames CLI, Node.js, FFmpeg and browser prerequisites. Node.js 22.19.0 or newer is enforced before the CLI starts.
- hyperframes_project: create/open SceneBuilderProject/HyperFrames; synchronize canvas dimensions and exact rational frame rate from the active Scene Builder timeline.
- hyperframes_context: inspect active timeline, tracks, media and clip timing with a revision token.
- hyperframes_media_audit: read-only metadata audit of media usage, repeated sources, unused assets, duplicate paths, source dimensions, aspect ratios and orphaned media references. It does not inspect video frames or determine shot subject matter.
- hyperframes_prepare_sources: copy selected media to workspace-relative assets/ paths. Absolute media paths and paths relative to the Scene Builder project root are supported. Existing files are compared byte-for-byte before reuse; content-fingerprint suffixes make changed source copies repeatable; symlink destinations are refused.
- hyperframes_catalog: list the official registry or search by query/tag/type. Defaults to 50 results and supports a limit up to 100; reports totalItems and whether the result was truncated.
- hyperframes_add: install an exact registry item. Accepts optional per-instance variables and trackIndex. Returns written and preserved workspace-relative files and mounts supported blocks natively.
- hyperframes_compose: write and mount a custom nested composition. Requires a template-wrapped div#root with a matching data-composition-id. trackIndex controls stacking order. Existing files are protected unless replaceExisting=true.
- hyperframes_motion_assert: write the complete project-level index.motion.json assertion set. Supports appearsBy, before, staysInFrame and keepsMoving; selectors must exist in the authored composition. Existing sidecars require replaceExisting=true to replace.
- hyperframes_check: run the HyperFrames quality gate and return its structured report, including motion-sidecar findings and non-zero exit status.
- hyperframes_media: run local audio analysis, speech transcription, or a dry-run/apply colour treatment. Inputs may be absolute project paths or paths relative to the HyperFrames workspace. Transcription supports optional SRT or VTT output.
- hyperframes_captions: create a transparent caption composition from word-timed JSON, SRT or VTT. Defaults to 50 px text, bottom-center placement, 3–6 words per group and yellow word highlighting. Word-level JSON retains supplied timings; multiword subtitle cues are split evenly and marked as estimated. The new composition is mounted on a separate HyperFrames layer without replacing source footage.
- hyperframes_render: quality-check, GPU-render, import, verify, and insert the final scene. It avoids overlapping existing clips by default and verifies that the inserted clip is muted.

## Media selection contract

- Run hyperframes_media_audit before selecting supporting footage when the project has a large media pool. Use its clip IDs, usage counts, resolution flags and duplicate-path warnings to avoid overused or technically unsuitable sources.
- The audit is metadata-only. It cannot recognize the actual subject, action or narrative relevance of a shot. The AI editor must still assess visual content before calling hyperframes_prepare_sources.

## Scene intelligence contract

- Paragraphs are preferred scene boundaries; very long paragraphs are split into readable narration segments.
- Classification uses word-boundary phrase matching to avoid substring false positives (for example, "documentary" is not treated as "document", and "separate" is not treated as "rate"). Paragraph breaks are preferred scene boundaries; long narration blocks are split while preserving the full scene text.
- The planner returns ranked visual alternatives, an overall visual-balance summary, sequence-level repetition warnings, composition layout, visual layer order, restrained motion guidance and transition search terms.
- After authoring, use hyperframes_motion_assert to record only selectors and timing expectations that are present in the actual HTML. hyperframes_check then validates those assertions against the seeked timeline; do not invent selectors or mark intentional still holds as frozen-motion failures.
- The AI editor must read the full narration, make the final semantic choice from the ranked candidates, and override the heuristic primary recommendation whenever story meaning or available assets justify it.
- Confidence is heuristic cue strength only, not factual confidence. Review low-confidence scenes and all evidence flags before authoring.
- Source cards, quotations, statistics and geographic scenes carry explicit verification flags. The planner never fabricates a source URL, author, quotation, location or data value.
- Registry suggestions are search terms, not claimed exact component IDs. Resolve them through hyperframes_catalog before installing anything.
- Caption timing is only as accurate as its transcript. Prefer word-level JSON timestamps for exact karaoke highlighting; SRT/VTT files normally time whole cues, so individual words are distributed evenly and the tool flags the estimate. Review synchronization before final export.
- The planner is read-only: it does not create files, copy media, change the active timeline or render.

## Requirements

- Node.js 22.19.0 or newer.
- HyperFrames CLI: npm install -g hyperframes.
- FFmpeg/FFprobe and a working Chrome/HyperFrames browser installation.
- A supported browser GPU and hardware video encoder for the forced GPU path. --browser-gpu forces host GPU acceleration for Chrome/WebGL capture; --gpu requests GPU video encoding. The integration does not silently switch to software rendering.
- If the CLI is installed in a custom location, set SCENEBUILDER_HYPERFRAMES to the HyperFrames .mjs entrypoint and SCENEBUILDER_NODE to the Node executable.

## Timeline and render boundary

The HyperFrames render is a full-frame, opaque scene flattened to one H.264 MP4 clip. It visually covers lower picture layers for its duration. Include every desired shot, title, source card, map, chart and other visual element in the HyperFrames composition (use the relative paths returned by hyperframes_prepare_sources). Original Scene Builder timeline clips remain in place underneath; they are not deleted or replaced. The imported render is muted and its mute state is verified, so it does not duplicate narration/music.

The render is checked against the active Scene Builder timeline's dimensions and frame rate before insertion. If the imported MP4 does not match, it is removed from the media bin and not placed on the timeline. HDR/HLG/PQ timelines are currently refused rather than silently tone-mapped.

HyperFrames uses the local GPU for browser capture and hardware encoding. Scene Builder imports the resulting standard H.264 MP4 and uses its existing GPU rendering pipeline for the final timeline export. The HyperFrames source remains editable in the project's HyperFrames folder; the imported MP4 is not a collection of individually editable Scene Builder text/shape layers.

## Preservation and safety

- No new MCP server, separate editor, main-branch merge, EXE build, GPU worker rebuild or deployment is performed by the source integration.
- Registry items are fetched from the official HyperFrames registry by the local CLI.
- Existing footage is copied, never moved or overwritten. Existing files are compared byte-for-byte before reuse.
- Workspace, assets, compositions, render and index paths are canonicalized; symlinks that resolve outside the HyperFrames workspace are refused.
- New render and temporary filenames are unique; existing outputs are not overwritten.
- hyperframes_render checks the Scene Builder project revision before rendering, after rendering, and immediately before timeline insertion. If the project changes during rendering, it leaves the rendered file in the workspace but does not insert it into a stale timeline.
- Imported media is checked for exact frame dimensions and near-exact frame rate before timeline insertion. Failed insertion attempts remove the newly imported media item where possible.
- hyperframes_media uses local CLI operations only; it does not invoke hosted/paid media generation or account sign-in.
- HDR timelines are not tone-mapped or changed; they are refused by the current SDR-only import path.

The earlier bridge.py remains available as an optional developer CLI helper. The production editing path is the integrated hyperframes_* tool family in the existing Scene Builder MCP.
