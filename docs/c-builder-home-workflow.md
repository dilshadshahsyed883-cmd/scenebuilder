# C Builder Home workflow

The Home header, output actions and three tab buttons remain fixed outside the scroll viewport; only the selected tab's content scrolls. The media folder is remembered and refreshed on opening. Narration naming, duration, manual overrides, Use Audio Name and collision-safe project/ZIP/MP4 naming are retained.

Timeline Planning has three sliders in one row: opening/ending video distribution and video-only intro duration (0 = off; max floor(narration seconds / 3)), four duration fields in one row and four sequence fields in one row. Apply validates and saves one configuration in the application config directory (c-builder-planning.json); Reroll persists the new seed. Named profiles, import/export, advanced JSON and storyboard pinning are removed from C Builder. The internal shared planner remains, using a linear distribution between endpoints. The overall video duration target and keyword shares remain in Media Selection; keyword shares are not global planning preferences.

Independent 100% image/video keyword budgets redistribute on deselection; unchecked rows are zero and disabled. Actual video duration and target constraints are reported.

Generate verifies a native project, then moves unique consumed visual sources into used/<project name>/, updates media paths and refreshes inventory. Narration and unused sources remain. Journal recovery, locks and rollback protect the move; Cancel, Retry used-media and Open in Editor remain. No GPU change is required. Windows layout and interaction require desktop acceptance.

A nonzero video-only intro requires selected eligible video sources, bypasses sequence run caps only within the prefix, preserves cooldown and source usage, and ends at the exact intro boundary. Remaining duration uses the existing distribution/ratio and resets run counters. No silent image substitution in the intro.

The optional Intro Clips Library uses the same folder/probe/cache and keyword tile workflows as normal media, with an independent video-only selection budget. Distinct non-overlapping roots are required. With intro enabled and a configured intro library, only its selected videos can fill the prefix; no silent normal-library fallback. With no intro folder, existing normal-video intro behavior is retained. Each root archives consumed sources in its own used/Project Name/ journal; the second transaction starts only after the first completes, and retry re-verifies committed paths.

Preview Plan, Preview Intro, Preview Video, Reroll share one deterministic plan keyed by profile, narration and media inventory. Preview Intro plays [0, intro), and Preview Video plays [intro, duration) (the full timeline when intro is zero). Intro remains visible but disabled at zero. Playback constructs the native timeline in memory and uses the existing frame compositor and audio clock. A bounded isolated reader pool is released before generation. The existing engine-managed audio PCM cache remains bounded and reusable; no video encoding or source relocation occurs during playback.

## Shared-folder headless generation

Start the desktop executable with `--mcp headless`. No Home window or open project is needed. `c_builder_headless_inspect` resolves the OS Desktop folder, matches `Alexa Media/Narration/<story>.mp3` and `<story>.json`, reads timestamped opening cues and returns paginated video candidates from `Alexa Media/intro`. ChatGPT chooses exact candidate IDs and a contextual integer intro length (at most one third of narration). Use `c_builder_headless_generate` with the revision, IDs, duration and confirmation. Empty selection or zero duration disables intro; invalid or insufficient selected sources return a clear error. The native C Builder planner and document writer generate a verified 1080p/30 project in `Desktop/Concat`; body uses only `Alexa Media/clips`. This new headless workflow intentionally retains all shared originals; existing GUI archive behavior is unchanged. No external transcription or inference API, GPU render, or GUI launch is required. The standalone MCP binary does not include the desktop adapter; use the packaged desktop executable. 


## Project-specific intro media

C Builder automatically resolves the selected project name to a lowercase hyphenated folder directly under `Scene builder/intro/`. For example, project name `CYN` uses `Scene builder/intro/cyn/`; `Another Project` uses `Scene builder/intro/another-project/`. There is no intermediate `projects` directory.

The project folder contains the required `intro clips.mp4` and may also contain `intro narration.mp3` and `intro music.mp3`. Only these exact files are used. A missing project folder keeps the existing C Builder timeline unchanged; an existing project folder without its required video is reported as an incomplete intro rather than silently mixing another project's media.

The intro video occupies the opening of the native timeline. Its original audio remains enabled unless `intro narration.mp3` exists; when that narration exists, only the intro video's embedded audio is muted. Intro narration starts at zero on its own audio track. Intro music starts at zero on a separate track and is trimmed to the intro video's duration. Intro narration must fit inside the intro video; it is not allowed to run into the main narration.

Every main visual and the complete original main narration are shifted by the exact probed intro-video duration. The main narration keeps its original duration and its timestamp sidecar remains bound to the same source clip ID. The final timeline length is `intro duration + main narration duration`. Project-specific intro files stay in their project folder and are not moved into the general `used/` archive.

The general media scanner excludes the `Scene builder/intro/` tree. The legacy optional Intro Clips Library can still supply its own video-only planning prefix, but it cannot be pointed at a project-specific intro folder. The headless adapter scans only legacy shared intro videos placed directly in the intro root; project-named subfolders are resolved separately for their own story and never appear in another project's candidate list.
