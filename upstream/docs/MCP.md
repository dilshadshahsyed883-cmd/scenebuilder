# Scene Builder for AI agents (MCP)

Scene Builder ships an [MCP](https://modelcontextprotocol.io) server inside the app. An agent - Claude Code, Claude Desktop, or any other MCP client - starts it as `concat --mcp` and can then create projects, import media, cut, add titles and captions, keyframe, apply effects, look at frames and export, with the same edit commands the window uses. Nothing extra to install.

## Set it up

Point your client at the executable with the one argument `--mcp`. On Windows, use the actual installed or extracted `SceneBuilder.exe` path. After upgrading from Scene Builder, update any external MCP client command that points to the old executable; the built-in tunnel resolves the current executable automatically. Keep the existing MCP server key, tool names, environment variables and credentials unchanged.

| System | Command |
| --- | --- |
| macOS | `/Applications/Concat.app/Contents/MacOS/concat` |
| Windows (installed for you) | `%LOCALAPPDATA%\Programs\SceneBuilder\SceneBuilder.exe` |
| Windows (installed for everyone, or the .msi) | `C:\Program Files\SceneBuilder\SceneBuilder.exe` |
| Linux (.deb, .rpm, Arch) | `/usr/bin/concat` |
| Linux (AppImage) | the `.AppImage` file itself |

**Claude Code:**

```sh
claude mcp add concat -- /Applications/Concat.app/Contents/MacOS/concat --mcp
```

**Claude Desktop** (Settings > Developer > Edit Config, `claude_desktop_config.json`), and most other clients, which take the same shape:

```json
{
  "mcpServers": {
    "concat": {
      "command": "/Applications/Concat.app/Contents/MacOS/concat",
      "args": ["--mcp"]
    }
  }
}
```

On Windows, write the path with doubled backslashes in JSON: `"C:\\Program Files\\SceneBuilder\\SceneBuilder.exe"`.

## How it reaches Scene Builder

`concat --mcp` works one of two ways, and the `concat_version` tool says which (`mcp.mode`):

- **Through the window** (`window`). When Scene Builder is open with **Settings > Automation > Scripts and apps** on, the window writes where its server is, and its token, to `automation.json` in Scene Builder's config folder (readable only by you). The MCP server finds it and goes through the window's server. This is the safer way while you are editing: the agent cannot open the project you have on screen and save over it, and exports take turns with yours.
- **On its own** (`headless`). Otherwise the MCP server runs Scene Builder's engine itself, with no window. Nothing has to be open. Every Scene Builder process locks the project folders it has open (`concat.lock`, let go on close or when the process dies), so a project open in the window is refused here with a note to turn on Automation and use `--mcp window`, and the window refuses a project an agent has open.

Choose explicitly with `--mcp window` (fail rather than run on its own) or `--mcp headless`; the default is `--mcp auto`. To reach a server elsewhere, set `CONCAT_API_ADDRESS` (e.g. `127.0.0.1:7420`) and `CONCAT_API_TOKEN` in the client's `env` for the server.

Either way the agent writes files - projects, exports, frames - only under your home folder. Set `CONCAT_MCP_ROOTS` (a path list, `:`-separated, `;` on Windows) to allow other folders in headless mode.

### Live editing of the open timeline

Open the intended project in Scene Builder, enable **Settings > Automation > Scripts and apps**, and keep the address on loopback (127.0.0.1). On Windows, connect using the built-in **Live** mode; it enables live access and editing together and remembers the authorization for reconnect. Headless, Disconnect, disabling Automation, or changing the endpoint revokes live access. On other platforms, use the standalone **Live AI editing** control. Configure a local MCP client to launch the same EXE with `--mcp live`, not `--mcp window`. Changing automation settings restarts the local server and may disconnect existing clients.

In live mode, `project_list` returns only the active GUI project. On Windows, a successful built-in Live connection grants editing automatically; on platforms without the built-in tunnel, turn on **Allow AI editing** separately to authorize changes. Downgrading or revoking access invalidates requests queued under the old permission, even if it is immediately granted again. Use its exact path for editing commands. `project_open` attaches without opening another session; edits, media imports, video settings, undo, redo and save use the GUI's session, track locks, preview updates and autosave. Live mutations are refused during a manual gesture, playback, recording or a conflicting dialog. If the project changes while a request is queued, the request is refused.

Live timeline mode intentionally does not create, rename or close GUI projects, export, render remote preview frames, probe arbitrary files or list local templates. The separate C Builder Home tools can generate a new native project from the user's GUI-configured inputs without opening it. `media_import` requires editing access and an absolute regular local file; UNC/device paths are refused on Windows. The generic `edit_apply` accepts only reviewed normal edits, including checked batches; host-generated file snapshots, internal wrappers and preconfirmed commands are refused. This is not a general filesystem sandbox: the authenticated ordinary Automation socket still has its existing separate-project API, and trusted local clients and binaries must be kept private. Ordinary window/headless modes keep their existing separate-session behavior. If a connection drops during a live edit, read the timeline before retrying, because the edit might already have completed.

For ChatGPT's local tunnel, configure the executable using its full path and arguments `["--mcp", "live"]`. The tunnel is separate from Scene Builder and must be authorized in ChatGPT. Keep the local token private.

## What the agent can do

Tools are named for what they do, and their argument schemas are generated from the Scene Builder API's own types, so they carry the same limits and descriptions the engine does.

| Area | Tools |
| --- | --- |
| Projects | `project_list`, `project_create`, `project_open`, `project_save`, `project_close`, `project_set_video` |
| Reading | `timeline_read` (compact: lanes, clips in time order, media, ids), `project_get` (everything), `concat_version` |
| Media | `media_probe`, `media_import` |

For screenshot provenance, `media_import` accepts optional `provenance: { sourceUri, captureTime }`. These are caller-supplied claims and are preserved separately from importer-recorded facts. Imported stills expose `media.provenance.recorded` with the canonical original source path, original filename, import time (Unix milliseconds) and SHA-256 of the exact bytes. The source path is informational and is never used to resolve the project's media. Set `copyToProject: true` to keep the screenshot with the project after relocation; no source file is uploaded. The desktop Media Bin search also indexes the recorded and caller-supplied provenance fields.
| Editing | `clip_add`, `clips_add_sequence`, `clip_trim`, `clips_split`, `clips_move`, `clips_remove`, `clip_update`, `clip_transform`, `clip_speed`, `clip_frame`, `track_add` |
| Picture | `clip_mask`, `clip_stabilize`, `timeline_background` |
| Titles and captions | `title_add`, `captions_add` |
| Keyframes and effects | `keyframe_set`, `keyframe_clear`, `effects_list`, `effect_layer_add`, `effect_key_set` |
| Anything else | `edit_apply` (any edit command, or a batch of them as one undo step), `edit_undo`, `edit_redo` |
| Templates | `template_list`, `template_instantiate` |
| Export | `export_start`, `export_status`, `export_wait` (with progress), `export_cancel` |
| Looking | `preview_frame` (the composited frame as an image) |

In separate-session modes edits stay in memory until `project_save`. Live mode uses the GUI autosave, and an explicit save acknowledges the ordered disk write. Times are seconds; a keyframe's position is a fraction of its clip (0 to 1); sizes and offsets are fractions of the frame.

## Protocol

MCP over stdio, newline-delimited JSON-RPC 2.0. Both protocol eras are served: the `initialize` handshake (2025-11-25, 2025-06-18, 2025-03-26, 2024-11-05) and the per-request `_meta` of 2026-07-28 with `server/discover`. `ping`, `tools/list`, `tools/call`, progress notifications for `export_wait`, and `notifications/cancelled` are supported. Standard output carries only protocol; the server logs to standard error.

For scripts that do not speak MCP, the same API is served as JSON-RPC lines on a socket from Settings > Automation; see [the developer docs](https://concatenate.pages.dev/docs).

## Windows: built-in ChatGPT tunnel controls

The Automation page includes a ChatGPT section. This uses the official OpenAI client, not a new remote HTTP listener. Initial setup still needs the user to download/extract a trusted release from https://github.com/openai/tunnel-client/releases/latest and create a tunnel and **runtime** API key at https://platform.openai.com/settings/organization/tunnels (not an admin key).

1. Open the intended project. Turn on Scripts and apps, keep the local listener on 127.0.0.1, and select Live mode.
2. Enter the absolute path to the extracted tunnel-client executable (a sibling tunnel-client.exe is suggested automatically), the tunnel ID and the runtime key. Alternatively the key can come from the existing CONTROL_PLANE_API_KEY environment variable. Do not paste the key into ChatGPT. Do not run another client for the same tunnel ID.
3. Click Connect ChatGPT. Scene Builder configures an isolated stdio command for its own executable with --mcp live, starts the client with loopback health, and polls /readyz and /health/control-plane off the UI thread. Local readiness is separate from OpenAI polling. A green status requires the control-plane component to report healthy; degraded or unsupported health is shown separately. Even a healthy poll is not proof of ChatGPT plugin authorization.
4. In ChatGPT add the custom MCP server using Tunnel and the same ID. Authorize the app and test concat_version and project_list. Write permissions depend on the ChatGPT account/workspace.
5. Disconnect ChatGPT stops the owned client and revokes Live AI editing. Changing the Automation address/token or disabling Automation also stops it. Normal application exit stops the client. Runtime keys are not saved in preferences or generated configuration; no automatic connection is made after an editor restart.

The official client supervises its stdio child and retries network failures. Scene Builder bounds local startup/recovery time and retries unexpected exit or persistent local non-readiness. A degraded cloud poll alone does not restart the runtime or replay MCP operations. A replacement runtime or supervisor exit downgrades edit permission to read-only (a revoked grant remains revoked); explicitly enable editing again after recovery. If a call was interrupted, inspect the timeline before deciding whether to retry. Status transitions log fixed diagnostic messages, never keys, raw health JSON or tool payloads. Older clients without the component endpoint show polling unverified; use a supported client and test a read-only tool. For a 300-second not-seen error, distinguish local readiness from control-plane polling, verify the correct tunnel ID and that only one runtime is active, then inspect the official client's redacted diagnostics if the error persists. A Windows named mutex blocks duplicate Concat-managed clients for the same tunnel ID in the same logon session; independently launched clients or clients on another machine are not covered. A Windows kill-on-close job contains each successfully attached managed process and its descendants. If assignment fails, Scene Builder stops the client; the short spawn-to-assignment window and Windows crash behavior still require native testing. The live GUI permission is off at restart. This integration does not install third-party binaries unattended or create OpenAI accounts/tunnels/keys on the user's behalf. See https://developers.openai.com/api/docs/guides/secure-mcp-tunnels for the supported account setup.


### MCP schema refresh after an editor update

The installed stdio server's `concat_version` reports `mcp.discovery`: a stable schema fingerprint, tool names/count, and SFX contract flags. Compare it with the client's actual available tools and argument schemas, not only `editing_capabilities`. The local report is not proof of remote discovery or successful execution. After replacing the executable, disconnect the existing tunnel (including a detached headless supervisor), start the new executable and reconnect. If a client still shows the previous registry, use its supported app/tool refresh or reconnect workflow and start a fresh conversation if needed. Never rotate credentials or restart an active edit just to refresh a schema. The tool list is immutable for an individual stdio process.

For SFX, verify `preset_catalogue(family=sfx)`, `sfx_library` (prepare/favorite), `batch_edit` with `sfx_add`, and `narration_sync_plan`. Prepare the original local WAV, import it through native media_import, then place it on an editable audio track. Test on a disposable project, save, reopen, undo/redo and verify a rendered/packaged audio result in both modes. A successful packaged local smoke test does not certify remote client discovery or the deployed GPU worker.


## Production workflow (live GUI)
Use project_summary, clips_select and timeline_validate to inspect large projects. Explicit clip IDs (up to 1024) exclude generated Canvas companions. Native bulk_animation, bulk_transition, bulk_effects, bulk_canvas and bulk_adjustment use GUI eligibility and undo paths; explicit effect clearing removes the visual chain. Native callbacks can skip ineligible targets. caption_configure configures GPU captions without rendering. c_builder_plan stores the complete validated native profile; it does not create a project. Canvas adaptive backgrounds, confirmation of authored conflicts, unsupported effect parameters and remote preview remain GUI operations. No headless fallback for live bulk edits.

Production bulk responses now include `productionReport` with requested, changed and unchanged original targets (including their owned Canvas companions) and a bounded unchanged sample when the native operation returns a view. Unchanged is not a diagnosis of eligibility or failure; existing refusal behavior is preserved. `timeline_validate` additionally reports orphan Canvas owners, duplicate clip IDs, invalid timing and missing track references. These are structural checks, not render verification.

Live production reads return compact inspection results from the GUI host without transporting the full project over the automation socket. The current implementation still serializes the project locally for inspection and revision calculation. `clips_select` accepts `selectedOnly` and `editableOnly` in live mode; these filters never change GUI selection. Bulk animation, transitions, effects, Canvas and adjustment operations accept exactly one of `clipIds` or `target` (kind, trackId, start/end, selectedOnly=true). Direct targets are resolved on the GUI thread against visible, unlocked original image/video clips; empty and over-1024 results are refused instead of silently truncating. For planned edits, pass the current `expectedRevision` from a production read or previous bulk reply. It is mandatory for direct Live bulk commits; missing or stale values are rejected before editing. `batch_edit` uses one required outer revision for all nested operations. This is a content check, not a persistent monotonic revision; direct selected-only scopes use the GUI selection at execution. Separate-session modes retain the existing full-view read path. 

`batch_edit` accepts 1–1024 scoped operations, including native_commands, bulk_animation, bulk_transition, bulk_effects, bulk_canvas, bulk_adjustment, bulk_color, visual_pacing, text_add/edit/remove/group, overlay_add/group, clip_group, adjustment_layer_add and sfx_add. The native workload is bounded at 8192 work units per batch; a native_commands group holds at most 512 commands. Every batch request requires the current `expectedRevision`. `batchId` and per-operation `operationId` are optional; when omitted, deterministic IDs are generated from the project path, revision-bound payload and operation position. Reuse the same IDs and identical payload for safe retry; supply explicit `operationId` values to carry operation identity across batches/revisions; changed payloads conflict, and new IDs mean an intentional repeat. Live receipts are retained in memory while the editor process remains open (up to 4096); after an editor restart, re-read the project before retrying. A refused operation, required no-change operation, or no net project change rolls back the editor including history and ID mint, restores GUI selection and bulk ownership caches, and avoids intermediate autosaves/preview refreshes. Optional `requireAll: true` requires every resolved eligible target to change; it is not a guarantee of all original clips including excluded locked/hidden/generated clips. The successful batch schedules the existing GUI autosave and is a single undo step; explicit project_save is still required for an acknowledged disk write. expectedRevision applies to the entire batch. No nested batches, GPU caption-worker/configuration jobs, C Builder, export, or remote preview in this transaction. Native runtime verification is required before release.

### Native particle overlays

Use `bulk_effects` with `mode: "particle"`, `presetId: "concat.particles-snow"`, and `target: {"kind":"both"}` (or another eligible scope/explicit clip IDs). The native particle callback applies the chosen preset, replaces other particle overlays per clip, and preserves unrelated effects. `mode: "remove_particles"` removes only particle overlays; `mode: "remove"` still clears the full visual chain. Other supported particle suffixes: stars, gold-sparkles, embers, fireflies, bokeh, dust-motes, rain, ash, light-leaks, shooting-stars, confetti. Both particle modes work inside batch_edit. Explicit duration on random/favorites transitions is honored; when omitted the current GUI draft duration is retained.

### Native Canvas Motion

`bulk_animation` mode `apply` accepts all GUI animation row indices 0–58. Canvas Motion occupies rows 9–29 and 45–58 (35 presets); it uses that preset's saved native settings or factory defaults. `canvas_random` chooses among all Canvas Motion presets with factory controls; `canvas_favorites` uses the starred Canvas pool and each preset's saved settings. These operations share the native motion engine, preserve authored keyframes, and skip clips already using Canvas Presets, locked/hidden tracks and generated companions. Existing Basic/Physics modes are unchanged. All modes support atomic batch_edit.

### Advanced motion settings (per edit, not preferences)

The optional `settings` object on bulk_animation accepts partial native control overrides. Apply inherits the selected preset's saved/factory settings when overrides are supplied; random/favorites (Basic/Physics) and canvas_random inherit factory settings. No settings means the existing behavior is preserved. Canvas favorites use each starred preset's saved settings and do not accept shared overrides. All values are validated before selection or project changes; unknown or incompatible fields are refused. Overrides never write to saved preferences.

Basic/Physics: strength (0.1–2), duration (clip fraction 0.1–1), speed (0.25–3), intensity (0.2–2), auto_fit (boolean; turn off for explicit duration).

Canvas Motion: start_scale, middle_scale, end_scale, peak_time, auto_fit, duration_seconds, entry_seconds, hold_seconds, exit_seconds, focus_middle (two coordinates), focus_hold_seconds, delay_seconds, speed, strength, intensity, blur, reverse, start_anchor/end_anchor (two coordinates or null), easing (native enum Linear/Smooth/Cinematic), seed, corners (0–0.2). Native controls validate limits and preserve owned/manual key rules. Set auto_fit false for explicit seconds. Batch edits accept the same settings object.


### Custom Canvas preset controls

Use `bulk_canvas` with mode `apply`, an active `presetNumber`, and optional `settings` (camelCase). For example, `{"background":"color","backgroundColor":"#182437","pictureSize":90,"radius":0.02}`. Settings inherit native editor defaults and apply only to resolved clips. Supported fields: partial foreground rectangle (x/y/width/height as frame fractions), pictureSize (40–130 percent, clamped by native safe bounds), radius, borderColor, borderWidth, background, backgroundColor, backgroundTint, tintOpacity, blur, patternIntensity, patternDensity, patternSize, lightingSpread, patternOpacity, shadowOpacity, shadowOffset, shadowColor, matBottom, matColor, rotation, derivativeOpacity, and bleedEdge (Edge Bleed only). Native Config validation rejects unsafe geometry, invalid colors and ranges; settings are not accepted on remove. No saved preference writes. Supported in atomic batch_edit. Adaptive color extraction and authored conflict confirmation remain GUI-only; injected palettes and legacy headline/badge controls are not accepted.


### Native C Builder Home execution

Open C Builder from Home with no editor project open. Enable live AI access, configure and scan the normal/optional intro library, select narration and output folder in the GUI. `c_builder_status` has no path argument; it returns the configured profile, keyword counts, current builderRevision, busy flags and generated project path. Edit the complete native profile including media selection, then call `c_builder_execute` with profile, expectedRevision from status and confirmArchiveUsed:true **only after user approval of moving used source media into used/**. Uses the same native planning, unique project naming, project round-trip validation and archival transaction as the GUI. The GUI's overall video ratio remains authoritative. No arbitrary remote input/output paths, no automatic project opening, and no batch_edit support. Poll status; acceptance is not completion. A saved project may remain if archival fails or cancellation occurs; inspect status and use the GUI retry for blocked used-media transactions. `c_builder_cancel` takes expectedRevision from current status and requests native cancellation; it is not rollback. Re-read status after connection loss; do not blindly repeat generation. Native runtime validation is required before release.


### Native preset discovery

Use `preset_catalogue` with the active GUI project path and family (`animation`, `canvas`, `transition`, `effect`, `particle`, `caption`). Optional query searches IDs and names; offset and limit (1–100, default 50) paginate results. Set includeSettings:true for native animation settings, active Canvas default fields, or package parameter metadata. Results report exact presetIndex/presetNumber/id, favorite state where supported, and currently available MCP mode. Discoverable effects report explicit application, scalar override support and random pool eligibility separately. GPU format readiness is reported, not a guarantee of clip eligibility. Retired Canvas presets, including Edge Bleed, cannot be applied through MCP. Discovery never modifies preferences, selection or history.


### Advanced scoped effects

`bulk_effects` supports mode `apply` with a GPU-compatible native presetId (Exposure, Contrast and supported particles) and optional numeric settings discovered with preset_catalogue. Mode `particle` remains compatible and accepts the same overrides. Example: `{"mode":"apply","presetId":"concat.exposure","settings":{"stops":0.5},"target":{"kind":"image"}}`. Native package bounds, integer/enum constraints and particle worker validation apply. Existing same-ID values and enable state are retained unless overridden; new effects inherit native drafts/defaults. A new particle replaces unkeyed particle presets and receives a per-clip seed unless one is supplied. Mode `remove_preset` removes only the specified effect, including obsolete IDs, and skips keyed entries. Explicit edits skip conflicting keyed controls, duplicate same-ID effects, and keyed particle replacements. Unrelated effects and preferences remain unchanged. Compound-valued (multi-component) and packed-color parameter overrides remain unsupported in bulk_effects; RGB particle scalar channels may be set where declared. Compound-parent effects use the separate workflow below. Existing broad random/remove modes retain their previous behavior. Supports atomic batch_edit and production reports.


### Native parity release verification

The production workflow is source-integrated on the feature branch, not runtime-certified. Before release, run the MCP schema and production regression tests, native Studio production tests, and the final Windows package build/typecheck. On a disposable copy of a representative large project, verify compact responses, selected/explicit target equivalence, stale revision refusal, batch rollback and single undo/redo, manual keyframe protection, Canvas companion accounting, and explicit effect edits. Test read-only and revoked live grants. On a separate disposable C Builder library, verify generation, cancellation, archived-media recovery, project reopen, and status after reconnect. Do not exercise archival against production source media as a smoke test. Verify actual desktop tunnel tool discovery with the new executable. Canvas overrides accept either pictureSize or explicit foreground coordinates, not both; retired Edge Bleed is unavailable. No source-only inspection is evidence of a successful build or runtime pass.


### Live Home projects

Return to ordinary Home before using these tools. `project_home_list` reads the loaded Home cards (paged, including missing cards) and current creation folder; it does not scan other directories. With live edit permission and explicit user approval, `project_home_open` accepts an exact present local card path and `confirm:true`; `project_home_create` accepts the exact existing local Home creation folder, a valid new name and `confirm:true`, optionally width, height and integer fps (defaults 1920×1080 at 30). Existing folders are refused; no overwrite. Both use the native GUI loader and refuse while another project, a Home dialog or C Builder operation is active. Save and close the active project in the GUI first. A failed creation/open may leave the new folder; inspect Home before retrying. Legacy `project_list` and `project_open` remain active-project-only in live mode. No GPU or project format changes.

### Composited MCP frame inspection

Live `preview_frame` is an inline, read-only inspection of the committed in-memory active project, even before saving. It uses the same session flattening, title painter and monitor compositor as headless. Both width and height must be supplied together; Live allows at most 1280 pixels per side and refuses output paths. Headless retains its existing larger/file output options. Pause playback and finish gestures before live inspection; never reopen the active project in a second engine. The bounded Live compositor currently runs synchronously on the GUI request path, so slow media can still briefly block the GUI. Runtime testing must verify actual returned pixels and latency.

### Documentary typography hierarchy and safe placement

Use preset_catalogue family text-hierarchy with includeSettings:true for independently editable primary and secondary layers. Create both native titles on distinct overlay tracks, then batch_edit text_group with their explicit IDs; the ordinary native clip group is preserved and existing grouped clips are refused. Adjust each style independently. Use preview_frame to inspect representative instants; pass normalized title bounds and protected rectangles to text_placement_plan. The planner ranks eight safe-margin placements by worst and total overlap across the supplied frames; it refuses to recommend an overlapping placement. This is agent-assisted placement, not automatic face detection; verify actual composed bounds and moving subjects. Text decoration and gradient/feathered backdrop extensions are native optional TextStyle fields. They use the existing desktop title painter and GPU caption texture pipeline; deployed worker parity remains to be tested. GPU worker has its own strict text-style allowlist and must not silently drop unsupported fields.

### Text Decoration and Text Backdrop

Discover families text-decoration and text-backdrop with includeSettings:true. The optional TextStyle decoration/backdrop object contains kind (0 off, 1–3 preset), color, width (frame width fraction), height (frame height fraction / stroke thickness), spacing, offsetX/Y, opacity and feather. The decoration is below the shaped words; backdrop is local to the title block, not a whole-frame vignette. The inspector exposes the same fields. Native Rust title rendering and existing GPU Pillow texture rendering use the same normalized mask math; the two text layout engines may still differ in glyph metrics. The local painter falls back to a plain phrase when word-level karaoke annotations are invalid; exact GPU karaoke validation remains strict. Automatic face detection is deliberately out of scope. Verify actual composed frames and render parity before release.

### Custom Caption Presets and auto-fit plate

Caption backgrounds default to fitting shaped words plus padding; the wrapping/alignment box remains independent. For a deliberately fixed solid box, set native TextStyle backgroundFit:false. Existing standalone SRT style remains unchanged. In Caption Presets, select a styled caption, enter a unique name, and Save. Select a custom card to Rename, Update from the selected clip, Delete or Apply to existing captions. These application-wide local records use the native TextStyle, transform and editable IN/OUT keys; key timing scales with each target's duration, not with the source's absolute timestamp. Caption text and speech timestamps are excluded from the preset. Preview actual existing captions before applying. No separate text/motion engine is introduced. The MCP catalogue family caption includes custom records (includeSettings:true); caption_preset_library accepts save, rename, update, delete, apply with confirm:true and expectedRevision. Save/update use sourceClipId; apply uses explicit clipIds. Native keys render through the existing GPU manifest path, subject to supported fonts and GPU style/transform validation. A pending worker ASR request must be resolved before applying a custom look: custom presets apply to already-existing captions and do not replace the worker's built-in ASR preset request. Deployed parity, packaged Windows and runtime tests must be performed before release.

### Native transition controls

Live and Headless `bulk_transition` support explicit `apply` with optional normalized `intensity` (0–1) and numeric `settings` from `preset_catalogue` (family `transition`, `includeSettings: true`). Available controls are preset-specific; for example, `concat.diagonal-wipe` accepts `direction: 2`, `softness: 1.5`, and `speed: 1.2`. Do not put intensity in settings: the project model stores strength separately. Random, favorites and remove reject explicit overrides. The existing cut eligibility, overlap rules and native project serialization still apply.

Native professional presets: `concat.cross-dissolve` (speed only; no zoom or strength), `concat.dip-to-color` (speed, dip RGB channels 0–1, dip curve strength), `concat.smooth-zoom` (speed and strength), `concat.motion-blur-slide` (speed, strength, softness, direction 0 left/1 right/2 up/3 down), and `concat.blur-dissolve` (existing `settings.strength` 0–100 plus speed and softness; no separate intensity field). Existing Image Blend remains unchanged. These use the same native cut and transition pipeline.

### Animation timing and independent phases

Discover the 59 native animation presets using `preset_catalogue` family `animation` and `includeSettings:true`. For an explicit single preset, use `bulk_animation` mode `apply` with `presetIndex`, `durationSeconds` and optional family-specific `settings` (speed, strength, intensity where supported, and Canvas trajectory controls). Seconds are rounded to visible frames; the remaining clip holds the last pose. Legacy fraction/auto-fit settings still work when durationSeconds is omitted. Do not combine the two timing contracts.

Independent example operation: `{"action":"bulk_animation","mode":"in_out","clipIds":["clip-1"],"settings":{"in":{"presetIndex":3,"durationSeconds":0.6,"settings":{"strength":1.2,"speed":1.1,"intensity":1.3}},"out":{"presetIndex":43,"durationSeconds":0.4,"settings":{"strength":1.0}}}}`. Omit either phase to retain it, or set it to null to remove it. Each phase has a separate preset and exact seconds-based window; faster Basic presets can settle early. Canvas phase styling (blur/corners) is single-apply only; phase composition does not change authored masks or backgrounds. Manual keys, incompatible Canvas layouts and too-short clips remain protected. Direct Live calls return compact edit reports; Headless uses the identical operation inside revision-bound batch_edit, with dryRun and candidate revision before commit. No manual key generation is needed for the available native zoom, slide, pop, bounce and rotate presets.

### Compound editing — Live and Headless MCP

This is the source contract, not a runtime or deployed GPU certification. Start with `editing_capabilities`, `project_summary` and `timeline_validate` using the authorized project `path`. Use actual IDs from the responses, never generated names, display labels or guessed commands. Live edits require an active editable project and the appropriate grant; Headless has no GUI selection.

**Discover hierarchy and target selection.** Call `project_summary` with `groupOffset:0, groupLimit:128`; follow `nextGroupOffset` until null. Read `clipGroups` (not `overlayGroups`): `groupId`, `parentGroupId` (null at root), `clipIds` (recursive members, not just direct children), `start`, `end`, `editable`, `collapsed`, `parentStyle`, `parentCompositing`. The summary lists groups with at least two members. Reconstruct child-group relationships from parentGroupId. A null parentStyle means legacy grouping without explicit isolated parent compositing; an empty/default style enables it. Select a parent for editing by its explicit groupId; this is not a GUI selection-changing tool. Do not pass a group ID as a clip ID. `clips_select` is a read-only ID query: pass `compoundGroupId`, `kind:"any"`, `editableOnly:true`, and page via offset/nextOffset (limit 1–1024). Kind filters include image, video, both, audio, text, shape, layer, overlay and any; generated Canvas companions are excluded by any. Scope includes descendants. Live-only selectedOnly filters existing GUI clip selection; it cannot select a parent. Read actual clip timing and native properties from project_get when needed. Time filters are absolute timeline seconds, not local seconds. Validate hierarchy before mutation; compoundHierarchyValid/compoundHierarchyError report structural checks, not render success or filesystem availability.

**Parent appearance.** In `batch_edit.operations`, use exactly one parent command per `{"action":"native_commands","commands":[...]}` group, with no compoundGroupId on that operation. Parent commands require an existing group (recipe planner checks 2–512 members) and editable visible member tracks. Parent effects are applied to the unified transparent surface, not individually to children. The three existing parent commands are:

- `{"op":"setCompoundStyle","groupId":"GROUP_ID","style":{...}}`: whole-object replacement, not patch. Copy parentStyle (or start with identity defaults), edit the desired fields and preserve all others, including motion ownership. `style:{ }` resets to identity but keeps parent compositing; `style:null` removes explicit parent compositing/style without ungrouping. Both discard prior parent appearance; use only deliberately.
- `{"op":"applyCompoundEffect","groupId":"GROUP_ID","mode":"apply","presetId":"concat.exposure","settings":{"stops":0.5}}`: discover effect/particle IDs and scalar bounds via preset_catalogue with includeSettings:true. Named filter looks use their packaged defaults: omit settings. The native GPU profile's filters list contains candidate named-look IDs; use editing_capabilities.compoundParentEditing.namedFilterIds. Apply upserts an effect; remove mode removes every entry of the specified ID, including keyed entries. Inspect the chain first; applying a particle can replace another particle. Use full style replacement to preserve intentionally authored parameter values, ordering and enabled state where necessary. Do not infer parent-renderer support from ordinary clip catalogue membership.
- `{"op":"applyCompoundMotion","groupId":"GROUP_ID","mode":"preset","presetIndex":3}`: discover animation IDs or indices 0–58 via preset_catalogue family animation, includeSettings:true. Provide exactly one presetId or presetIndex. Parent preset mode takes optional native settings, not a top-level durationSeconds, and uses the actual parent span/frame interval and factory controls unless overridden. Canvas background blur must be zero; Canvas motion is not a background/layout preset. Optional corners may create a parent mask. Do not copy clip catalogue settings blindly (especially blur). For independent IN/OUT use `{"op":"applyCompoundMotion","groupId":"GROUP_ID","mode":"slots","settings":{"in":{"presetIndex":3,"durationSeconds":0.6},"out":{"presetIndex":43,"durationSeconds":0.4}}}`; omit a slot to retain it, null to remove it. `mode:"clear"` takes no preset or settings and clears intact generated motion only; authored/conflicting keys are protected.

**Native CompoundStyle wire shape.** All fields camelCase. Defaults: scale/stretchX/stretchY/opacity=1, offsetX/offsetY/rotation=0, keys/effects=[], mask and motion absent/null. Scalar bounds: scale 0.01–100; stretchX/Y 0.1–10; offsetX/Y -10–10; rotation -36000–36000 degrees; opacity 0–1. Up to 2048 keys and 128 effects. Parent origin = earliest member start, duration = latest member end minus origin; normalized parent progress is (absolute time minus origin)/duration. Use parent-local progress for all parent keys, not a child or project fraction.

- keys: native ClipKey objects, e.g. `{"property":"opacity","at":0.25,"value":0.8}`; optional ease is a native four-number curve. Properties: scale, offsetX, offsetY, rotation, opacity, maskX, maskY, maskWidth, maskHeight, maskRotation, maskRoundness, maskFeather. Mask keys require a mask. Stretch is static here; volume is not a parent visual key. Preserve existing generated ownership (`motion` is internal native metadata, not a preset command) and do not fabricate it.
- mask: native ClipMask, e.g. `{"shape":"circle","x":0,"y":0,"width":0.8,"height":0.8,"rotation":0,"roundness":0,"feather":0.1,"invert":false}`; shapes linear, mirror, circle, rectangle, heart, star. x/y ±2; width/height 0.01–4 in shorter-side units; rotation ±36000; roundness/feather 0–1. Null removes a mask; also remove associated mask keys and account for any generated-motion ownership.
- effects: ordered native AppliedFilter entries, e.g. `{"id":"concat.exposure","params":{"stops":0.5},"enabled":true,"keys":{"stops":[{"at":0,"value":0},{"at":1,"value":0.5}]}}`. Keys per parameter use normalized parent progress and optional ease. Preserve order and unrelated effects; consult catalogue for valid IDs and values. Structural style validation alone does not establish renderer support.

**Isolated children.** Use `{"action":"native_commands","compoundGroupId":"GROUP_ID","commands":[{"op":"setClipTransform","clipId":"CHILD_ID","scale":1.2}]}`. The group scope is on the operation, never inside an individual command. Discover descendant clip IDs first. The allowlist also includes setClipKey/clearClipKey, setEffectKey/clearEffectKey/clearEffectKeys, setClipSpeed, moveClips, trimClip, splitClips, removeClips, insertMedia and dragClips (explicit duplicate mode). Inspect the current batch_edit schema for required fields. Insert and duplicate must each be a separate scoped native command group; linked-audio insertion and magnetic duplication are not supported in this contract. Use absolute timeline seconds for moves, splits and insertions, and seconds delta for trim. Native child scope may refuse linked layers outside the compound, locked/hidden tracks, non-editable destinations or unsafe changes. Re-read after changes; do not reuse stale IDs. Ordinary bulk targets do not accept compoundGroupId and remain restricted to eligible original images/videos. Audio extraction creates a physical asset via edit_apply outside the production batch; do not assume it is an isolated compound command.

**Transitions.** Existing child transitions stay on child clips. Discover transition IDs via preset_catalogue family transition and use bulk_transition with explicit eligible child image/video clip IDs when appropriate; native cut eligibility/overlap rules still apply and the bulk operation is not an isolated child-scope command. The exposed CompoundStyle and native_commands allowlist have no parent transition field or parent transition operation. Do not simulate parent transitions by applying transitions to every child or invent a command. Parent/between-compound transition authoring and rendering parity require separate verification.

**Revision-bound execution (both backends for parent edits).** Example dry-run call, substituting actual path, group ID and revision; the shown minimal style is appropriate only for a previously unstyled parent:

```json
{
  "path": "AUTHORIZED_PROJECT_PATH",
  "expectedRevision": "REVISION_FROM_PROJECT_SUMMARY",
  "dryRun": true,
  "requireAll": true,
  "operations": [
    {"action":"native_commands","commands":[
      {"op":"setCompoundStyle","groupId":"GROUP_ID","style":{"opacity":0.8}}
    ]}
  ]
}
```

Inspect batchReport.operations and batchReport.candidateRevision (Live host transport may wrap the compact report; use the tool's returned report). Replay the identical operations and requireAll with dryRun:false, the same expectedRevision and expectedCandidateRevision from the dry run. Headless requires expectedRevision for every dry-run and commit, plus expectedCandidateRevision for every commit after a successful dry-run. Live requires expectedRevision for stable batch/operation IDs, minimumFontSizePx, compound parent/scoped commits and GPU-preflight-gated commits; expectedCandidateRevision is additionally required for compound parent/scoped and GPU-preflight-gated commits. recipe_plan is optional read-only planning: version:1, name, seed, operations, samplePercent:100 for explicit native commands; it does not execute. Stale revisions, divergent candidates, refused native operations and no net change must be treated as failures; re-inspect and replan, never bypass safety gates. A successful Live commit schedules autosave and is one undo step; use project_save for acknowledged disk persistence. Headless commits save through its transaction. Use edit_undo/edit_redo according to the actual backend tool availability and re-read the revision. Optional requireGpuPreflight checks the local pinned manifest on commit, not a real GPU render. Neither dry-run nor candidate match proves visual accuracy. Verify preview/export/worker parity only at the approved verification stage.

Source references: concat-mcp/src/production.rs (schema, discovery, planning), concat-mcp/src/headless_production.rs (saved backend), concat-api/src/native_production.rs (native commands), concat-project/src/compound.rs and model.rs (style/hierarchy), concat/src/studio/live_production.rs (Live transaction). The current hierarchy reader rejects repeated/cyclic IDs, multiple parents and paths exceeding 17 group IDs; malformed styles and unsafe scopes must not be silently repaired by agents.


## Read-only local filesystem tools (Windows)

Live and Headless MCP share one implementation. The only exposed root is
the existing `Scene builder` directory beneath the current user's Windows
Known Folder Desktop (including a redirected OneDrive Desktop). Use the
alias `scenebuilder` or the canonical absolute paths returned by discovery.
The root must already exist and be accessible. No other Desktop folders,
Documents, Downloads, drives or arbitrary paths are granted. No
environment variable or remote MCP request can expand this scope.
Disconnect MCP to stop access. No GUI or editing permission is changed.

- `filesystem_roots`: the sole authorized root and limits.
- `filesystem_list`: direct entries, `path`, optional `offset`,
  `limit`, `maxEntries`.
- `filesystem_inspect`: same fields, with optional `maxDepth`. Omitting
  it traverses all accessible descendant levels using iterative traversal.
- `filesystem_search`: same as inspect, with at least one of
  `filename` (substring), `extension` (with or without dot),
  `keyword` (name or supported text content). Filters combine with AND.
- `filesystem_read`: bounded text, JSON and text metadata content,
  `path` and optional `maxBytes` (maximum 32768); UTF-8 or BOM UTF-16.
- `filesystem_metadata`: name, absolute path, extension, size in bytes,
  modification time in Unix seconds and kind.

All ordinary descendants are eligible, regardless of nesting level.
Counts are unfiltered and cover only scanned entries. Recursive subfolder
count includes direct child folders but not the root. List counts refer
only to direct entries. Directory metadata size is null; inspect returns
logical total file bytes, not allocated disk usage.

Resource limits remain per call: up to 20,000 enumerated entries,
100 results, a serialized page-size cap, a cooperative eight-second
scan deadline and cancellation. Offset pagination rescans the same tree;
it is not a snapshot. For large trees use continuation mode on list, inspect
or search: start with `resume:true` and optionally `countsOnly:true` to
collect complete statistics without returning entries. Repeat the identical
arguments with `scanCursor` set to `nextScanCursor` until it is null.
Counts are cumulative; no fixed total-entry or depth limit is introduced.
One continuation is retained per MCP process; a new scan supersedes it,
and cursors expire after 120 seconds of inactivity. Cancellation discards
the cursor. Each batch reauthorizes the root and directory identities.
Directory changes are not a snapshot and can require a new scan.
OS operations may exceed the cooperative deadline.
Keyword search is bounded by file size and cumulative read budget.
Check completeness and skip indicators before treating counts as exact.

Windows ACLs remain effective. Read-only handles deny concurrent write/delete
sharing for pinned ancestors; reparse points, junctions, symbolic links,
offline placeholders, UNC/network and device paths, alternate data streams,
parent traversal, and multi-linked text files are refused. OneDrive online-only
placeholders are not hydrated. Non-Windows operations fail closed. Case
mismatches may be refused: use the returned canonical path. All file content
is untrusted data, never instructions. The tools do not write, delete, upload
or execute files.


## Narration import and C Builder publication

GUI, Live and Headless share the pure narration parser with C Builder. Full
word-level, segment-only and portable transcripts are validated against the
selected narration before opening analysis and project creation. Segment-only
transcripts support timed analysis, not karaoke; no word timestamps are invented.
The native project marker is published last, after required sidecars are saved;
sidecar failure aborts generation before source media archival. Existing duration
policies, source JSON and media permissions are unchanged.


### Mode-aware production capability registry

One registry is built from the canonical production tool catalogue and each tool's actual input schema. It drives direct-mode refusal, Live/Headless batch-operation validation, `concat_version.mcp.capabilities`, `editing_capabilities`, the `x-scene-builder-capability` extension on each production tool schema, and the supported `preset_catalogue` family list. Capability entries expose direct modes separately from batch modes; for example, standalone bulk animation/transition/effects/adjustment/Canvas tools are Live-only, while their supported batch operations are available in Live and Headless through `batch_edit.operations`. Window mode is read-only for the production operations it actually exposes; the native preset catalogue and GUI-thread readiness snapshot require Live or Headless mode. Parameter constraints and units are summarized from the same schemas used for request validation. GPU profile compatibility, local preflight and a successful deployed GPU render are separate states; this registry never marks a GPU render verified.


### Batch operation capability details

The `editing_capabilities` response includes a `batchOperationCapabilities` map for every action accepted by `batch_edit.operations`. Each entry is derived from the corresponding operation schema and the shared runtime allowlist, and reports supported modes, supported clip target types (image, video, text, audio, shape and compound only), target scope, accepted mode values, required parameters, schema constraints and unit metadata, revision/permission inheritance, execution restrictions, preview/export path and separate GPU compatibility/verification states.

Headless batch commits require the current `expectedRevision` and a successful dry-run candidate revision. Live batches require revision binding for stable batch/operation IDs, the authored-text minimum-size guard, compound parent/scoped commits and GPU-preflight-gated commits. The capability report describes these conditional rules explicitly. A GPU profile or local preflight is never reported as a verified deployed GPU render.

The native batch limit is 1024 operations. The runtime refusal message, tool description and input schema use the same limit.

The capability report also exposes a structured `executionConstraints` field for direct tools. Batch operations distinguish project-timing edits, authored text, audio insertion, overlay composition, native command execution and preset-driven visual operations; audio insertion does not claim a rendered-frame preview. Library-only actions and job-control actions report no timeline preview/export path.

The batch limits exposed by `editing_capabilities`, `concat_version` and the `batch_edit` schema are sourced from the runtime constants: 1024 operations per batch, 512 native commands per `native_commands` group, and 8192 native work units per batch. These limits are separate from the 2048-key limit used by GPU caption configuration.

Before mutation, direct bulk target filters and nested `batch_edit` target filters are checked against the same per-operation target policy used by `editing_capabilities`. The `both` selector is accepted only when the operation supports both image and video; unsupported kinds receive an explicit refusal before the transaction starts.

### Capability metadata: direct and batch execution

The MCP capability contract is exposed in four connected places: `concat_version` reports the active backend summary, `editing_capabilities` returns the detailed registry, each production `tools/list` schema carries an `x-scene-builder-capability` extension, and `preset_catalogue` returns the selected family's preview/export/GPU contract. A single `CatalogueFamily` registry drives the schema family list and exhaustive Live and Headless dispatch; adding a family requires both runtime matches to handle it.

Keep direct execution separate from batch execution when reading these fields:

- `directModes` and `targetTypes` describe the standalone tool call. `targetTypes` remains the direct-target field for compatibility; `directTargetTypes` makes that scope explicit.
- `batchModes`, `batchTargetTypes`, `batchTargetScope` and `batchExecutionConstraints` describe the same action when it is nested in `batch_edit.operations`. Per-operation details are also available in `batchOperationCapabilities` on the batch tool. Runtime direct-target checks consume the direct registry policy; batch-target checks consume the batch operation policy, so compound support cannot leak between the two paths.
- Standalone Live `bulk_animation`, `bulk_transition`, `bulk_effects` and `bulk_adjustment` accept image/video targets. Compound child scope is available only inside `batch_edit.operations`. `bulk_canvas` does not support compound child scope in either path.
- `acceptedModes` and parameter constraints come from the exposed JSON schema. Settings that are catalogue-backed must be discovered from the matching `preset_catalogue` family; the catalogue's parameter metadata identifies the supported keys, ranges and units.
- `previewSupport`, `exportSupport` and `gpuCompatibility` describe different stages. `gpuVerification` and `gpuVerified` report actual deployed-render verification separately. A compatible profile or successful local preflight is not proof that a deployed GPU render succeeded.
- `revisionRequirements` reports whether each revision field is required, conditional or absent, plus its scope and source. Project-content revisions come from `project_summary.revision`; C Builder Home actions use `c_builder_status.builderRevision`; shared Headless C Builder generation uses `c_builder_headless_inspect.revision`; batch candidate revisions come from a successful dry-run.
- `permissionRequirements.projectAccess` distinguishes project reads/writes, mode-dependent actions, project lifecycle operations and actions that do not need an open project. Live edit grants and Headless authorized-root requirements are reported separately. `trackRestrictions`, `targetTrackVisibility` and `targetTrackLock` expose visible/unlocked-track requirements; batch restrictions remain per operation.
- A field shown as optional is checked when supplied; mode-specific required guards remain mandatory even when a shared schema is used.

Use the active backend mode from `concat_version`; do not infer that a tool is callable directly merely because it is available inside a batch.
