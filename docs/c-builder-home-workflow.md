# C Builder Home workflow

The Home header, output actions and three tab buttons remain fixed outside the scroll viewport; only the selected tab's content scrolls. Timeline Builder is the only project-folder entry point: selecting a project root loads its Narration/ inputs and main JSON, then automatically scans that same root's Clips/ folder for the shared Media Library and Timeline Builder inventory. Media Library has no separate folder picker; Refresh rescans the already selected Clips/ folder. A project package requires both Clips/ and Narration/. If no recognized main project JSON exists, C Builder uses exactly one narration audio from Narration/, prefers a same-stem transcript when available, and otherwise plans coverage from measured narration duration without inventing transcript text. narration_sections.json is a section-order manifest, not a transcript. The selected narration filename supplies the default project name; manual edits are automatically saved to application settings and restored on the next launch. Collision-safe project/ZIP/MP4 naming is retained.

Timeline Planning has three sliders in one row: opening/ending video distribution and video-only intro duration (0 = off; max floor(narration seconds / 3)), four duration fields in one row and four sequence fields in one row. Valid slider changes and committed text-field edits are validated and auto-saved to the application config directory (c-builder-planning.json); the UI shows only a compact Saved label after successful persistence. Invalid values are rejected. Reroll persists the new seed. Named profiles, import/export, advanced JSON and storyboard pinning are removed from C Builder. The internal shared planner remains, using a linear distribution between endpoints. The overall video duration target and keyword shares remain in Media Selection; keyword shares are not global planning preferences.

Independent 100% image/video keyword budgets redistribute on deselection; unchecked rows are zero and disabled. Actual video duration and target constraints are reported.

Generate verifies a native project, then moves only consumed main-library media into Clips/used/ and consumed supporting media into Supporting clips/used/. If the selected main library is itself Clips, its used folder is created directly inside that folder; if supporting media is in a per-story subfolder under a shared Supporting clips root, its story subfolder is preserved beneath Supporting clips/used/. No new project-level used/<project name>/ folder is created. The generated concat.json paths are rewritten to the new locations, while the input main_AXN.json remains unchanged; journaled archived references are skipped when that package is loaded again. Music, Narration and intro media stay in place. Unused sources remain in their original folders. Journal recovery, locks, rollback and per-library retry protect both moves; Cancel, Retry used-media and Open in Editor remain. Existing legacy used/<project name>/ archives are left in place and remain recoverable; they are not migrated. No GPU change is required. Windows layout and interaction require desktop acceptance.

A nonzero video-only intro requires selected eligible video sources, bypasses sequence run caps only within the prefix, preserves cooldown and source usage, and ends at the exact intro boundary. Remaining duration uses the existing distribution/ratio and resets run counters. No silent image substitution in the intro.

The optional legacy Intro Clips Library uses the same folder/probe/cache and keyword tile workflows as normal media, with an independent video-only selection budget. Distinct non-overlapping roots are required. With intro enabled and a configured intro library, only its selected videos can fill the prefix; no silent normal-library fallback. With no intro folder, existing normal-video intro behavior is retained. New generation leaves intro sources in place. The archival transaction moves main and supporting sources in sequence, and retry re-verifies already committed paths before continuing.

Preview Plan, Preview Intro, Preview Video, Reroll share one deterministic plan keyed by profile, narration and media inventory. Preview Intro plays [0, intro), and Preview Video plays [intro, duration) (the full timeline when intro is zero). Intro remains visible but disabled at zero. Playback constructs the native timeline in memory and uses the existing frame compositor and audio clock. A bounded isolated reader pool is released before generation. The existing engine-managed audio PCM cache remains bounded and reusable; no video encoding or source relocation occurs during playback.

## Automatic media selection

The Home planner matches narration segments against scanned media keyword groups and allocates image/video budgets automatically. If no keyword groups match, it selects all available groups as an equal-weight fallback; video selection is enabled when video assets exist unless the user has explicitly disabled it. Saved project selections, learned preferences, and current manual overrides keep precedence over these defaults.

For the AI-authored timeline workflow, the headless inspector exposes the complete project media inventory and exact visual previews. The AI reviews those previews and selects exact asset IDs in one complete native timeline document; C Builder validates the references and writes the timeline without adding extra keyword-selected clips.

## Shared-folder headless generation

Start the desktop executable with `--mcp headless`. No Home window or open project is needed. `c_builder_headless_inspect` resolves the OS Desktop folder, matches `Alexa Media/Narration/<story>.mp3` and `<story>.json`, reads timestamped opening cues and returns paginated video candidates from `Alexa Media/intro`. ChatGPT chooses exact candidate IDs and a contextual integer intro length (at most one third of narration). Use `c_builder_headless_generate` with the revision, IDs, duration and confirmation. Empty selection or zero duration disables intro; invalid or insufficient selected sources return a clear error. The native C Builder planner and document writer generate a verified 1080p/30 project in `Desktop/Concat`; body uses only `Alexa Media/clips`. Consumed main media moves into that media library's used/ folder, and consumed supporting media moves into Supporting clips/used/ (preserving any per-story folder below used/). Intro sources, narration and unused media remain in place. The generated concat.json is rewritten to the archived media paths; source input JSON is not rewritten, and journaled archived supporting references are skipped on later inspections. A failed library move is reported as incomplete and its journal preserves recovery state. No external transcription or inference API, GPU render, or GUI launch is required. The standalone MCP binary does not include the desktop adapter; use the packaged desktop executable. 


## Project-specific intro media

C Builder automatically resolves the selected project name to a lowercase hyphenated folder directly under `Scene builder/intro/`. For example, project name `CYN` uses `Scene builder/intro/cyn/`; `Another Project` uses `Scene builder/intro/another-project/`. There is no intermediate `projects` directory.

The project folder contains the required `intro clips.mp4` and may also contain `intro narration.mp3` and `intro music.mp3`. Only these exact files are used. A missing project folder keeps the existing C Builder timeline unchanged; an existing project folder without its required video is reported as an incomplete intro rather than silently mixing another project's media.

The intro video occupies the opening of the native timeline. Its original audio remains enabled unless `intro narration.mp3` exists; when that narration exists, only the intro video's embedded audio is muted. Intro narration starts at zero on its own audio track. Intro music starts at zero on a separate track and is trimmed to the intro video's duration. Intro narration must fit inside the intro video; it is not allowed to run into the main narration.

Every main visual and the complete original main narration are shifted by the exact probed intro-video duration. The main narration keeps its original duration and its timestamp sidecar remains bound to the same source clip ID. The final timeline length is `intro duration + main narration duration`. Project-specific intro files stay in their project folder and are not moved into the general `used/` archive.

The general media scanner excludes the `Scene builder/intro/` tree. The legacy optional Intro Clips Library can still supply its own video-only planning prefix, but it cannot be pointed at a project-specific intro folder. The headless adapter scans only legacy shared intro videos placed directly in the intro root; project-named subfolders are resolved separately for their own story and never appear in another project's candidate list.

## Live C Builder Home MCP actions

All Live actions require the current builderRevision returned by c_builder_status; stale revisions are refused. The actions operate on the open C Builder Home state and do not require a dummy editor project.

- c_builder_plan validates and saves the supplied complete planning profile and its manual keyword selections without generating a project.
- c_builder_preview uses mode: preview to build/reuse the current plan or mode: reroll to persist a new seed and rebuild it. c_builder_status reports previewReady and previewSummary.
- c_builder_execute generates and saves the native project, then archives consumed main and Supporting clips sources into their respective used/ folders. Intro, Music and Narration sources stay in place.
- c_builder_retry_used retries a pending archive transaction after explicit approval. Already completed libraries are verified and not moved twice.
- c_builder_open_generated opens the last generated project only after used-media archival is complete and explicitly confirmed.
- c_builder_cancel requests cancellation of an active generation or archival retry; it does not delete an already saved project.

The generated project is registered in recent projects whether archival succeeds or remains pending. A pending archive keeps the project path and main/supporting source lists available for retry; already completed library moves are verified and not repeated. The original narration, intro, Music and unused sources are never archived.

## Music controls and preview parity

`c_builder_execute` and `c_builder_headless_generate` accept an optional `musicSettings` object:

```json
{"enabled": true, "normalVolume": 0.15, "supportingVolume": 0.05}
```

Both volumes are linear gains from 0 to 1 (0.15 means 15%). Supply all three fields when overriding settings. Omission preserves the current Home controls in Live mode; Headless defaults to enabled, 15% normal volume and 5% during supporting clips. GUI changes auto-save to application preferences, restore on restart and show a Saved label after persistence; no Apply button is required. Disabling music skips music probing. A missing shared `Desktop/Scene builder/music/music.mp3` remains non-fatal.

Live `c_builder_status` and Headless inspection return `musicSettings` and `musicSource` (availability and file identity, or a discovery error). Live revisions include the current settings and source identity; Headless revisions include the inspected source identity and default settings. A changed source requires inspection again before generation. Existing required arguments, tool names and archive confirmation rules are unchanged.

GUI playback preview and both generation paths share `build_native_project_with_music`. Music starts after the project-specific intro, spans the expanded narration/supporting timeline and receives the same supporting-clip ducking keyframes. The existing preview audio transport consumes the same native volume curves as export. No music-file picker or manual fade-duration controls are added.

Verification for this change: source/diff review only; regression cases were added for schema bounds, music-source changes and preview versus saved-project timing/gains/keyframes. Compilation, automated tests and desktop listening remain pending the final verification run.

### Per-clip video speed

The optional main-project JSON field `videoSpeeds` is an array of rules relative to the selected project's `Clips/` folder:

```json
"videoSpeeds": [
  { "mediaFilename": "Training/footwork.mp4", "occurrence": 1, "speed": 0.75 },
  { "mediaFilename": "Training/footwork.mp4", "occurrence": 2, "speed": 1.5 }
]
```

Each rule targets a selected occurrence of a video file in timeline order. The optional 1-based `occurrence` makes speed truly per clip; omit it to apply the same speed to every use of that file. The planned timeline duration remains unchanged; source footage consumed is `timeline duration × speed`. For example, 0.75x uses 0.75 seconds of source for each 1 second on the timeline. The supported range is 0.0625x–16x. Repeated uses of the same source share its rule. Rules for missing, archived, or non-video files are rejected before generation.

### Typography, captions and sound effects in the main project JSON

All three are optional top-level arrays in the selected main project JSON. Text and sound-effect times use the concatenated narration clock (seconds); C Builder maps them through Supporting clips insertions and offsets them after the project intro.

- `typography[]`: `text`, `startSeconds`, `durationSeconds`, optional native `style`, `offsetX`, `offsetY`, and `scale`.
- `captions[]`: `text`, `startSeconds`, `endSeconds`, optional native `style`, `offsetX`, `offsetY`, and `scale`. Defaults use Hanken Grotesk caption styling and bottom placement.
- `soundEffects[]`: `mediaFilename` (relative to `SFX/` or `Sound effects/`), `startSeconds`, `durationSeconds`, optional `sourceStartSeconds`, `volume`, `fadeInSeconds`, and `fadeOutSeconds`. The SFX folder is required only when this array is non-empty. Effects pause across Supporting clips insertions and resume at the matching source position; a fade cannot cross an insertion.

Example:

```json
{
  "typography": [
    {
      "text": "FOOTWORK",
      "startSeconds": 4.0,
      "durationSeconds": 2.5,
      "style": { "fontFamily": "\"Cabinet Grotesk\"", "fontSize": 0.09, "fontWeight": 700, "align": "center" },
      "offsetY": -0.1
    }
  ],
  "captions": [
    { "text": "Keep your feet balanced.", "startSeconds": 6.2, "endSeconds": 7.4 }
  ],
  "soundEffects": [
    { "mediaFilename": "whoosh.wav", "startSeconds": 4.0, "durationSeconds": 0.8, "volume": 0.8, "fadeInSeconds": 0.05, "fadeOutSeconds": 0.2 }
  ]
}
```

Text style fields use the native Concat `TextStyle` schema. Caption and typography timings are explicit; C Builder does not invent word-level caption timing from plain text.
