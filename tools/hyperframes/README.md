# Scene Builder × HyperFrames — integrated MCP workflow

HyperFrames is integrated into the existing Scene Builder MCP. There is **no second MCP server** and no separate editing application to operate. ChatGPT calls the hyperframes_* tools exposed by Scene Builder's current MCP process.

## Final workflow

1. Read the open Scene Builder timeline with hyperframes_context.
2. Copy only the selected source footage into HyperFrames/assets with hyperframes_prepare_sources. The originals are never moved or modified.
3. Search the official HyperFrames registry with hyperframes_catalog.
4. Install blocks/components with hyperframes_add, or author an editable HTML/CSS/JavaScript composition with hyperframes_compose.
5. Validate with hyperframes_check. This runs HyperFrames' real browser, layout, motion, contrast and runtime checks.
6. Render and insert with hyperframes_render. It runs HyperFrames with --browser-gpu --gpu, imports the MP4 through Scene Builder's normal MediaImport API, and places a muted video clip on the active timeline.
7. Use Scene Builder's existing GPU export to render the complete documentary, including narration and music.

The imported HyperFrames MP4 is a full-frame, opaque scene. It visually covers lower picture layers for its duration. Include every desired shot, title, source card and other visual element in the HyperFrames composition (use the relative paths returned by hyperframes_prepare_sources). Scene Builder's original timeline clips remain in place underneath; they are not deleted or replaced. The imported render is muted, so it does not duplicate audio; the original timeline audio remains unchanged. Timeline resolution and frame rate are matched automatically. The current integrated GPU import path is SDR-only and refuses HLG/PQ timelines rather than silently changing their colour.

## The eight integrations

| Priority | Integration | Integrated operation |
| --- | --- | --- |
| 1 | Animation Registry | hyperframes_catalog + hyperframes_add |
| 2 | Cinematic Typography | Official text blocks/components + custom HTML/CSS/GSAP compositions |
| 3 | Source Cards | Social post, Reddit, YouTube comment, news and custom source-card blocks |
| 4 | Caption Components | Official caption components and custom timed caption compositions |
| 5 | Transition Library | Official transition blocks/components |
| 6 | Charts & Maps | Official chart, heatmap and map blocks |
| 7 | Motion Doctrine | hyperframes_check browser motion audit and timeline checks |
| 8 | Media Tools | hyperframes_media: local audio analysis, transcription and colour-treatment preview/apply |

## MCP tools

- hyperframes_doctor: check local prerequisites.
- hyperframes_project: create/open SceneBuilderProject/HyperFrames.
- hyperframes_context: inspect active timeline and media.
- hyperframes_prepare_sources: copy selected media to relative assets/ paths.
- hyperframes_catalog: search the official registry by query or tag.
- hyperframes_add: install a registry item; blocks are automatically mounted.
- hyperframes_compose: write and mount a custom composition.
- hyperframes_check: run the HyperFrames quality gate.
- hyperframes_media: run local audio/transcription/grade operations.
- hyperframes_render: GPU-render, import and insert the result automatically.

## Requirements

- Node.js 22.19 or newer.
- HyperFrames CLI: npm install -g hyperframes.
- FFmpeg/FFprobe and a working Chrome/HyperFrames browser installation.
- For the requested GPU path, a supported browser GPU and hardware video encoder. hyperframes_render explicitly requests both --browser-gpu and --gpu; it does not silently fall back to software encoding.

The MCP resolves the installed CLI from PATH. If it is installed in a custom location, set SCENEBUILDER_HYPERFRAMES to the HyperFrames .mjs entrypoint and SCENEBUILDER_NODE to the Node executable.

## GPU boundary

HyperFrames uses the local GPU for browser capture and hardware encoding. Scene Builder imports the resulting standard H.264 MP4 at the active timeline's resolution and frame rate, then uses its existing GPU rendering pipeline for the final timeline export. This keeps the final composition in Scene Builder's established GPU renderer and avoids transparent VP9/ProRes alpha-decoding incompatibilities in the current CUDA worker.

The imported HyperFrames result is one rendered video clip, not a collection of independently editable Scene Builder text/shape layers. The editable source remains in the project's HyperFrames folder. Original media and existing timeline clips are preserved.

## Preservation

- No new MCP server, separate editor, main-branch merge, EXE build, GPU worker rebuild or deployment is performed by the source integration.
- Registry items are fetched from the official HyperFrames registry by the local CLI.
- Existing footage is copied, never moved or overwritten.
- New render names are unique; existing outputs are not overwritten.
- hyperframes_render checks the project revision before rendering and again before timeline insertion. If the edit changes while rendering, it leaves the rendered file in the workspace but does not insert it into a stale timeline.
- hyperframes_media uses local CLI operations only; it does not invoke hosted/paid media generation or account sign-in.

The earlier bridge.py remains available as an optional developer CLI helper. The production editing path is the integrated hyperframes_* tool family in the existing Scene Builder MCP.
