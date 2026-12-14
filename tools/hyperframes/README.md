# Scene Builder × HyperFrames — integrated MCP workflow

HyperFrames is integrated into the existing Scene Builder MCP. There is **no second MCP server** and no separate editing application to operate. ChatGPT calls the hyperframes_* tools exposed by Scene Builder's current MCP process.

## Final workflow

1. Read the open Scene Builder timeline with hyperframes_context.
2. Run hyperframes_media_audit before selecting supporting footage. It reports usage/repetition, unused sources, duplicate paths, resolution and aspect-ratio warnings; it does not inspect frames or decide what a shot depicts.
3. Reference selected Scene Builder media in HyperFrames/assets with hyperframes_prepare_sources. It creates a hard link to the existing media when possible and makes an automatic portable copy only when the workspace is on another volume or the filesystem cannot link. The originals are never moved or modified; returned relativePath values are ready for composition HTML.
4. Search or list the official HyperFrames registry with hyperframes_catalog.
5. Install blocks/components with hyperframes_add. Blocks are mounted using HyperFrames' native data-composition-src nested-composition contract; the MCP does not create ordinary iframes. Optional variables are passed to the official CLI and mounted as data-variable-values.
6. Or author an editable HTML/CSS/JavaScript composition with hyperframes_compose. The supplied HTML must wrap its div#root with data-composition-id inside a template element, as required by HyperFrames for external nested compositions.
7. Transcribe narration locally with hyperframes_media (operation=transcribe). Request format=vtt or format=srt when a subtitle file is needed for captions; the model and language remain selectable.
8. Generate a transparent synchronized caption composition with hyperframes_captions. It groups words into readable phrases, preserves word-level timings when present, and explicitly reports when subtitle-cue timing had to be estimated.
9. Declare motion requirements with hyperframes_motion_assert after the compositions are authored. It writes the project-level index.motion.json sidecar with verified selectors and expectations for entrances, stagger order, safe framing and required movement. Supply the complete project assertion set; replacing an existing sidecar requires replaceExisting=true.
10. Validate with hyperframes_check. This runs HyperFrames' browser, layout, motion, contrast and runtime checks. It automatically discovers index.motion.json and evaluates its assertions against the seeked browser timeline. The CLI may write a check report and browser-compatible proxy media into the workspace; the tool is non-read-only and non-idempotent. Its JSON report is returned even when the CLI exits with a findings status.
11. Render and insert with hyperframes_render. It runs the quality gate with browser GPU capture enabled, renders MP4 with --browser-gpu and --gpu by default, or explicit transparent ProRes MOV with encoder=software, imports the file through Scene Builder's normal MediaImport API, verifies the imported resolution/frame rate/duration, and places a muted clip on a free topmost visible editable track. If no free track exists, it creates a new top track. A caller may supply trackId; allowOverlap=true is required to intentionally overlap an existing clip.
12. Use Scene Builder's existing GPU export to render the complete documentary, including narration and music.

## The ten integrations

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
| 10 | Narration Synchronization | Word-timed transcription, grouped caption overlays and explicit timing-quality warnings |

## MCP tools

- hyperframes_doctor: check the local HyperFrames CLI, Node.js, FFmpeg and browser prerequisites. Node.js 22.19.0 or newer is enforced before the CLI starts.
- hyperframes_project: create/open SceneBuilderProject/HyperFrames; synchronize canvas dimensions and exact rational frame rate from the active Scene Builder timeline.
- hyperframes_context: inspect active timeline, tracks, media and clip timing with a revision token.
- hyperframes_media_audit: read-only metadata audit of media usage, repeated sources, unused assets, duplicate paths, source dimensions, aspect ratios and orphaned media references. It does not inspect video frames or determine shot subject matter.
- hyperframes_prepare_sources: expose selected media under workspace-relative assets/ paths. Same-volume sources are hard-linked so the native project and HyperFrames share the same bytes; cross-volume or unsupported links use an automatic portable copy. Existing files are compared byte-for-byte before reuse; content-fingerprint suffixes make changed source references repeatable; symlink destinations are refused.
- hyperframes_catalog: list the official registry or search by query/tag/type. Defaults to 50 results and supports a limit up to 100; reports totalItems and whether the result was truncated.
- hyperframes_add: install an exact registry item. Accepts optional per-instance variables and trackIndex. Returns written and preserved workspace-relative files and mounts supported blocks natively.
- hyperframes_compose: write and mount a custom nested composition. Requires a template-wrapped div#root with a matching data-composition-id. trackIndex controls stacking order. Existing files are protected unless replaceExisting=true.
- hyperframes_motion_assert: write the complete project-level index.motion.json assertion set. Supports appearsBy, before, staysInFrame and keepsMoving; selectors must exist in the authored composition. Existing sidecars require replaceExisting=true to replace.
- hyperframes_check: run the HyperFrames quality gate and return its structured report, including motion-sidecar findings and non-zero exit status.
- hyperframes_media: run local audio analysis, speech transcription, or a dry-run/apply colour treatment. Inputs may be absolute project paths or paths relative to the HyperFrames workspace. Transcription supports optional SRT or VTT output.
- hyperframes_captions: create a transparent caption composition from word-timed JSON, SRT or VTT. Defaults to 50 px text, bottom-center placement, 3–6 words per group and yellow word highlighting. Word-level JSON retains supplied timings; multiword subtitle cues are split evenly and marked as estimated. The new composition is mounted on a separate HyperFrames layer without replacing source footage.
- hyperframes_render: quality-check, render, verify and insert a muted scene. mode=sync retains immediate render/import; mode=start returns an asynchronous job; mode=import imports a ready job without encoding again. MP4 requires GPU encoding. Transparent ProRes MOV requires explicit encoder=software; browser capture still requires GPU. cutClipId identifies an incoming adjacent picture clip and centers the overlay on its cut; offsetFrames shifts placement by integer timeline frames without trimming either source scene.
- hyperframes_render_status: read a session-owned job's phase, elapsed time and bounded stdout/stderr tail. No fabricated progress percentage is returned.
- hyperframes_render_cancel: request cancellation and kill the capture/encoder process tree. An unimported ready file is removed; an imported clip is never undone by render cancellation.
- hyperframes_media_probe and hyperframes_media_filmstrip: inspect metadata and sampled frames for a completed asynchronous render owned by this MCP session. Live host path validation remains authoritative; arbitrary project media is not exposed through this route.
- hyperframes_preview_start: start or reuse a local HyperFrames Studio background preview with hot reload. Returns the exact Studio and server URLs plus a sessionId. Set open:true only when the browser should be opened.
- hyperframes_preview_status: read the current state and URLs for that MCP-scoped preview session.
- hyperframes_preview_stop: stop the exact preview session started or attached through this MCP process. MCP shutdown automatically stops only sessions this process started; previews that were already running remain user-owned.

## Media selection contract

- Run hyperframes_media_audit before selecting supporting footage when the project has a large media pool. Use its clip IDs, usage counts, resolution flags and duplicate-path warnings to avoid overused or technically unsuitable sources.
- The audit is metadata-only. It cannot recognize the actual subject, action or narrative relevance of a shot. The AI editor must still assess visual content before calling hyperframes_prepare_sources.

## Editorial decisions and validation

ChatGPT reads the narration and decides the visual treatment, layout, motion and transitions using verified assets and transcript timings. MCP tools expose project context and execute validated operations.

- After authoring, use hyperframes_motion_assert to record only selectors and timing expectations that are present in the actual HTML. hyperframes_check then validates those assertions against the seeked timeline; do not invent selectors or mark intentional still holds as frozen-motion failures.
- Caption timing is only as accurate as its transcript. Prefer word-level JSON timestamps for exact karaoke highlighting; SRT/VTT files normally time whole cues, so individual words are distributed evenly and the tool flags the estimate. Review synchronization before final export.

## Requirements

- Native desktop monitor preview requires verified hardware GPU compositing and
  WebGL. Intel, AMD and NVIDIA adapters are accepted; software renderers such as
  SwiftShader, llvmpipe and WARP are refused. Desktop preview does not require a
  single active adapter or NVIDIA PCI identity, and its PNG capture does not
  certify CUDA interoperability. The remote GPU worker uses a separate capture
  helper and retains its NVIDIA/device-identity, CUDA and NVENC requirements.
- Node.js 22.19.0 or newer.
- HyperFrames CLI: npm install -g hyperframes.
- FFmpeg/FFprobe and a working Chrome/HyperFrames browser installation.
- A supported browser GPU and hardware video encoder for the default MP4 path. Transparent MOV uses ProRes 4444 and requires the explicit encoder=software option; browser capture remains GPU accelerated. Encoder selection never silently falls back.
- If the CLI is installed in a custom location, set SCENEBUILDER_HYPERFRAMES to the HyperFrames .mjs entrypoint and SCENEBUILDER_NODE to the Node executable.

## Timeline and render boundary

MP4 is a flattened opaque full-frame scene. Include the desired footage in the composition. Transparent overlays use `format=mov, encoder=software`: ProRes 4444 preserves alpha and existing lower Scene Builder picture layers remain visible. Neither imported format becomes independently editable native text/shape layers; keep the editable source in the HyperFrames workspace.

**Remote GPU worker constraint:** HyperFrames-bound GPU jobs currently fail closed before native rendering until the direct browser-GPU → RGBA frame transfer → CUDA composition → single NVENC final encode path is implemented and verified. The worker does not use software ProRes intermediates or a second FFmpeg composite/encode as a fallback. The explicit local transparent-MOV workflow above is separate from remote GPU export.

Output is checked with FFprobe before import. MOV must carry an alpha-capable pixel format. HDR MP4 must be BT.2020 10-bit HEVC with a transfer matching the active timeline (HLG/arib-std-b67 or PQ/smpte2084). The CLI uses --hdr on HDR timelines and --sdr on SDR timelines. Correctly tagged matching HDR sources are required for PQ; forced HDR with only SDR sources may produce HLG and is rejected on PQ timelines. No retagging or silent tone mapping is used. Alpha plus HDR is not supported by upstream HyperFrames and is rejected before rendering.

### Background rendering and cut overlays

```json
{"path":"PROJECT","expectedRevision":"REV","mode":"start","format":"mov","encoder":"software","cutClipId":"INCOMING_CLIP","offsetFrames":0}
```

Poll `hyperframes_render_status` with `path` and the returned `jobId`. When the phase is `ready`, read current timeline context and call:

```json
{"path":"PROJECT","expectedRevision":"CURRENT_REV","mode":"import","jobId":"JOB"}
```

Import uses the original render settings and placement; options cannot be changed on this call. A failed import retains the completed render for a deliberate retry, subject to fresh revision, colour, timing and media validation. Status and cancellation are session-scoped: they do not resume an interrupted encoder or survive an MCP restart. Render files remain local; jobs are bounded to 32 entries and concurrent capture of one workspace is excluded by a filesystem lock. Normal MCP shutdown cancels and reaps background children. A lock left after an abnormal crash requires inspection before manual removal.

For cut placement, the incoming and outgoing picture clips must be ungrouped and adjacent on the same track. Compound-authored coordinates are rejected instead of guessing an absolute seam. Placement is frame aligned, must span the selected seam and must fit the two scenes' combined window. Neither scene is shortened. Existing overlay collisions are refused by default. Import is performed only by the explicit caller; background jobs never edit the timeline.


## Preservation and safety

- No new MCP server, separate editor, main-branch merge, EXE build, GPU worker rebuild or deployment is performed by the source integration.
- Registry items are fetched from the official HyperFrames registry by the local CLI.
- Existing footage is hard-linked when possible and copied only when a link cannot be created; originals are never moved or overwritten. Existing files are compared byte-for-byte before reuse.
- Workspace, assets, compositions, render and index paths are canonicalized; symlinks that resolve outside the HyperFrames workspace are refused.
- New render and temporary filenames are unique; existing outputs are not overwritten.
- hyperframes_render checks the Scene Builder project revision before rendering, after rendering, and immediately before timeline insertion. If the project changes during rendering, it leaves the rendered file in the workspace but does not insert it into a stale timeline.
- Imported media is checked for exact dimensions, frame rate, duration, colour/alpha and mute state. Failed insertion rolls back owned media and its created empty track. Empty-track deletion rechecks emptiness atomically in the native command, preserving concurrent user content. Cleanup failures are surfaced in the error.
- hyperframes_media uses local CLI operations only; it does not invoke hosted/paid media generation or account sign-in.
- HDR MP4 is verified against the timeline transfer. HDR+alpha remains unsupported by upstream and is explicitly refused.

The earlier bridge.py remains available as an optional developer CLI helper. The production editing path is the integrated hyperframes_* tool family in the existing Scene Builder MCP.
