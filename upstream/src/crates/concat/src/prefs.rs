// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer and Concat contributors

//! What the window remembers between runs, as one small JSON file in the
//! app's config directory. None of it is project state: the theme, which
//! models are chosen, which languages. A missing or unreadable file is the
//! defaults, never an error.

use std::collections::BTreeMap;

use concat_host::AppDirs;
use serde::{Deserialize, Serialize};

const FILE: &str = "settings.json";

/// The interface scales Settings > Appearance offers, smallest first, as
/// percents of the display's own scale. Nothing on the list - and no value
/// at all - leaves the window at the scale the platform hands it. 110 is
/// for a 1x desk where 100 reads small and 125 is a size too far.
/// https://github.com/jub0t/Concat/issues/320
pub const UI_SCALES: [u32; 6] = [100, 110, 125, 150, 175, 200];

/// Remembered preferences.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Preferences {
    /// The dark theme. `None` is the app's default, which is dark.
    pub dark: Option<bool>,
    /// The parent folder of the last project created successfully.
    pub last_project_location: Option<String>,
    /// Remember the C Builder media library even when the drive is unavailable.
    pub c_builder_media_folder: Option<String>,
    /// Dedicated intro clips library, independent of normal media.
    pub c_builder_intro_folder:Option<String>,
    /// Overall C Builder video duration share; default 30 percent.
    pub c_builder_video_ratio: Option<u32>,
    /// The last C Builder project name, restored when the app opens again.
    pub c_builder_project_name: Option<String>,
    /// Whether the saved C Builder project name was manually overridden.
    pub c_builder_name_overridden: bool,
    /// Last-used C Builder background music settings.
    pub c_builder_music_settings: Option<crate::c_builder::BackgroundMusicSettings>,
    /// The accent, by the lower-cased name the theme lists it under —
    /// "lime", "sky", ... — or as "#rrggbb" for a colour picked by hand.
    /// `None`, or a name no longer on the list, is the first one, which is
    /// Lime.
    pub accent: Option<String>,
    /// The playhead's colour as "#rrggbb", when one was picked by hand in
    /// Settings > Appearance. `None` is the palette's own, which is lime.
    pub playhead: Option<String>,
    /// The interface scale, as a percent from [`UI_SCALES`]: the window and
    /// everything in it are drawn this much larger than the display's own
    /// scale says. `None` - or a value the list no longer has - follows the
    /// display. Settings > Appearance picks it, and it is remembered here
    /// for the window a launch makes; the window that is open is rescaled in
    /// place the moment the choice is made.
    /// https://github.com/jub0t/Concat/issues/320
    pub ui_scale: Option<u32>,
    /// The chosen transcriber model id, e.g. "base.en".
    pub transcriber_model: Option<String>,
    /// Groq defaults to English; opt in to language autodetection.
    pub groq_auto_language: bool,
    /// The chosen speech model id.
    pub tts_model: Option<String>,
    /// The chosen Kokoro speaker id.
    pub tts_voice: Option<i32>,
    /// The interface's locale code ("de", "pt-BR", ...); absent is English.
    pub locale: Option<String>,
    /// Package ids starred in the effect libraries, in no order. One list
    /// across all three shelves: a star is a fact about a package, and which
    /// library it happens to be filed in is not part of it.
    #[serde(default)]
    pub favourites: Vec<String>,
    /// IDs of starred physical motion presets. Kept outside project data,
    /// like library favourites; older settings.json files default to none.
    #[serde(default)]
    pub physics_motion_favourites: Vec<String>,
    /// One-time migration marker for the default image camera-move favourites.
    #[serde(default)]
    pub image_motion_favourites_seeded: bool,
    /// Configured parameters keyed by stable animation preset ID.
    pub animation_preset_settings: BTreeMap<String,serde_json::Value>,
    /// Explicit Save as Default snapshots; unlike last-edited settings,
    /// these are never overwritten by automatic parameter remembering.
    pub animation_preset_defaults: BTreeMap<String,serde_json::Value>,
    /// Explicit, per-preset video-effect defaults. Unsaved library edits are
    /// session drafts, not project data and not persisted preferences.
    pub effect_preset_defaults: BTreeMap<String, BTreeMap<String, f64>>,
    /// Explicitly saved editor Canvas defaults. Unlike project data these only
    /// seed the Canvas editor; they never rewrite an existing project.
    pub canvas_default: Option<String>,
    /// Stable Canvas preset IDs starred for this app (never project data).
    /// Legacy saved string keys use canvas:1 through canvas:8.
    pub canvas_preset_favourites: Vec<String>,
    /// Portable overlay recipes and starred stable library IDs.
    pub overlay_presets: BTreeMap<String,serde_json::Value>,
    pub overlay_favourites: Vec<String>,
    /// Shared overlay-library metadata; persisted by overlay-library-v1.json, not settings.json.
    #[serde(skip)]
    pub overlay_asset_tags: BTreeMap<String,Vec<String>>,
    /// Reusable shared asset collections, loaded from overlay-library-v1.json.
    #[serde(skip)]
    pub overlay_asset_collections: BTreeMap<String,Vec<String>>,
    pub smart_templates: BTreeMap<String,serde_json::Value>,
    pub smart_template_favourites: Vec<String>,
    /// Optional defaults for NEW transition applications only; existing cuts
    /// continue to use their own project-stored duration and intensity.
    pub transition_default_duration: Option<f64>,
    pub transition_default_intensity: Option<f64>,
    /// The playhead stops at the end of the content instead of going where
    /// it is put. Off by default: a click past the last clip lands there, so
    /// a clip can be dropped at the playhead beyond everything else.
    pub playhead_stops_at_end: bool,
    /// Proxies: a file larger than HD gets a smaller copy written in the
    /// background, and playback at Half and Quarter reads that copy. Off
    /// by default, as in CapCut: a proxy is a full re-encode of every large
    /// file, on the CPU of a phone or through a hardware encoder a laptop
    /// may not take (an HDR one opened NVENC first), and the person who
    /// wants one for smoother playback turns it on in Settings.
    pub proxies: bool,
    /// Drawing in software: the window and the compositor on the
    /// platform's software rasteriser (WARP, lavapipe) instead of the GPU.
    /// Set by itself when a launch died while starting (see `safe_start`),
    /// and turned off again in Settings > General. Read at launch.
    pub software_gpu: bool,
    /// The magnetic timeline: a delete and a trim close the gap they would
    /// leave, on the lane they happen on. Off by default, because a gap is
    /// sometimes the point; ⇧⌫ ripples either way.
    /// https://github.com/jub0t/Concat/issues/106
    pub magnetic: bool,
    /// Trim follow: while a clip's edge is dragged, the playhead rides the
    /// edge, so the monitor shows the exact frame the cut lands on. Off by
    /// default; the tray's button beside the hand turns it on.
    pub trim_follow: bool,
    /// The preview axis: the monitor shows the frame under the pointer as
    /// it crosses the lanes, the playhead staying where it is. Off by
    /// default: a monitor that jumps with the pointer startles whoever has
    /// not asked for it, and the tray's button is where they ask.
    pub preview_axis: bool,
    /// The preview axis plays the sound under the pointer too. Off by
    /// default: a burst of sound on every pass of the pointer is a lot to
    /// ask of a room.
    pub preview_axis_audio: bool,
    /// The VU meters at the timeline's right edge. `None` is shown: how
    /// loud the cut plays is worth seeing before anyone thinks to ask, and
    /// the tray's meter button puts them away.
    pub vu_meters: Option<bool>,
    /// Where model downloads look first: a `SourcePreference` by name.
    /// Absent is automatic.
    pub download_source: Option<String>,
    /// The base URL a custom download source appends a model's file to.
    pub download_base: Option<String>,
    /// The Concat API on a socket while the window is open.
    #[serde(default)]
    pub server: ServerPrefs,
    /// Explicitly authorized live access; revoked when endpoint/token changes.
    pub remember_live_access: bool,
    pub remember_live_edit: bool,
    pub reconnect_chatgpt_live: bool,
    /// The look new titles start from and generated captions are set in,
    /// kept from a title by the Text panel's "Use for new titles"; its
    /// words are empty. None starts titles in the bundled face.
    pub title_style: Option<concat_project::model::TextStyle>,
    /// What the log records, by the name concat_host::logs reads: `info`
    /// unless the Settings sheet was asked for more or less. CONCAT_LOG in
    /// the environment overrides it for one run.
    pub log_level: Option<String>,
    /// How the voiceover panel was last set up.
    #[serde(default)]
    pub voiceover: VoiceoverPrefs,
    /// Rebound shortcuts, by action id: the chord each was given, or ""
    /// for an action a rebind left with none. Absent is the shipped
    /// chord — the file holds what moved, not the whole table. Written
    /// by Settings › Shortcuts; resolved in [`crate::keymap`].
    #[serde(default)]
    pub keybinds: BTreeMap<String, String>,
}

/// The voiceover panel's choices, kept from one take to the next and one
/// run to the next: a microphone picked once stays picked.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct VoiceoverPrefs {
    /// The microphone, by the name the system gives it. None, or one that
    /// is no longer plugged in, is the system's default.
    pub device: Option<String>,
    /// Three seconds counted in before a take starts. On by default: the
    /// breath before the first word is what a count-in is for.
    pub countdown: bool,
    /// The timeline is silent while a take records, so the speakers do not
    /// bleed into the microphone. On by default; off is for headphones.
    pub mute: bool,
    /// The input gain, in decibels.
    pub gain_db: f32,
    /// How fast the teleprompter scrolls: 0 slow, 1 steady, 2 fast.
    pub prompt_speed: u8,
}

impl Default for VoiceoverPrefs {
    fn default() -> Self {
        VoiceoverPrefs {
            device: None,
            countdown: true,
            mute: true,
            gain_db: 0.0,
            prompt_speed: 1,
        }
    }
}

const DEFAULT_IMAGE_MOTION_FAVOURITES: [&str; 3] = [
    "canvas-motion.slow-push-in",
    "canvas-motion.gentle-pan",
    "canvas-motion.pull-out",
];

/// Add the new image camera moves once. The marker prevents an explicit
/// user unfavourite from being silently undone on the next launch.
fn seed_default_image_motion_favourites(prefs: &mut Preferences) -> bool {
    if prefs.image_motion_favourites_seeded {
        return false;
    }
    for id in DEFAULT_IMAGE_MOTION_FAVOURITES {
        if !prefs.physics_motion_favourites.iter().any(|saved| saved == id) {
            prefs.physics_motion_favourites.push(id.to_owned());
        }
    }
    prefs.image_motion_favourites_seeded = true;
    true
}

impl Preferences {
    /// Whether the timeline shows its VU meters; see `vu_meters`.
    pub fn meters_shown(&self) -> bool {
        self.vu_meters.unwrap_or(true)
    }

    /// Which of `names` — the theme's accents, in its order — the remembered
    /// accent is. The first when nothing is remembered, and the first when
    /// the name is one the list no longer has: it is the default, and a
    /// choice that has gone away should fall back to the default rather
    /// than to whatever happens to sit at its old position.
    pub fn accent_index(&self, names: impl IntoIterator<Item = impl AsRef<str>>) -> usize {
        let Some(wanted) = self.accent.as_deref().map(str::trim) else {
            return 0;
        };
        names
            .into_iter()
            .position(|name| Self::accent_id(name.as_ref()) == wanted.to_lowercase())
            .unwrap_or(0)
    }

    /// The id an accent is remembered under: its name, lower-cased, so the
    /// file reads `"accent": "sky"` and a hand-typed capital still matches.
    pub fn accent_id(name: &str) -> String {
        name.trim().to_lowercase()
    }

    /// The remembered accent when it is a colour rather than a name: the
    /// hex, for the caller to parse. A hash is what tells the two apart,
    /// and no name on the list starts with one.
    pub fn custom_accent(&self) -> Option<&str> {
        self.accent
            .as_deref()
            .map(str::trim)
            .filter(|text| text.starts_with('#'))
    }

    /// The scale index the Settings row shows: 0 follows the display, then
    /// one per [`UI_SCALES`]. A remembered percent the list no longer has
    /// reads as 0, the way a name the accent list no longer has falls back
    /// to the default rather than to whatever sits at its old position.
    pub fn scale_index(&self) -> usize {
        self.ui_scale
            .and_then(|percent| UI_SCALES.iter().position(|&scale| scale == percent))
            .map_or(0, |row| row + 1)
    }

    /// The percent a remembered row names: `None` at 0, which is the
    /// display's own, and `None` for a row past the list.
    pub fn scale_at(index: usize) -> Option<u32> {
        index
            .checked_sub(1)
            .and_then(|row| UI_SCALES.get(row).copied())
    }

    /// The multiplier the window backend takes for a percent: the percent
    /// over a hundred, which is what `SLINT_SCALE_FACTOR` parses.
    // A phone sets its size the system's way and never scales by this.
    #[cfg_attr(target_os = "android", allow(dead_code))]
    pub fn scale_factor(percent: u32) -> f64 {
        f64::from(percent) / 100.0
    }
}

/// The Settings sheet's Automation page: whether the API is served while the
/// window is open, where, and behind which token.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ServerPrefs {
    /// Serve while the window is open.
    pub enabled: bool,
    /// The TCP address JSON-RPC lines are served on.
    pub listen: String,
    /// What a connection presents first. Empty means none, which the
    /// server only allows on loopback.
    pub token: String,
}

impl Default for ServerPrefs {
    fn default() -> Self {
        ServerPrefs {
            enabled: false,
            listen: DEFAULT_LISTEN.to_owned(),
            token: String::new(),
        }
    }
}

/// Where the window's server listens unless told otherwise: loopback, on
/// the port `concat-cli serve` uses too.
pub const DEFAULT_LISTEN: &str = "127.0.0.1:7420";

impl Preferences {
    /// The remembered parent folder, if it is still a directory.
    pub fn project_location(&self) -> Option<&str> {
        self.last_project_location
            .as_deref()
            .filter(|location| std::path::Path::new(location).is_dir())
    }

    /// Reads the file, or the defaults when there is none.
    pub fn load(dirs: &AppDirs) -> Self {
        let mut prefs:Self=std::fs::read(dirs.config.join(FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        if let Ok(lib)=concat_mcp::production::overlay_library::load(&dirs.config){
            prefs.overlay_presets=lib.templates;
            prefs.overlay_favourites=lib.favourites;
            prefs.overlay_asset_tags=lib.asset_tags;
            prefs.overlay_asset_collections=lib.collections;
        }
        if seed_default_image_motion_favourites(&mut prefs) {
            prefs.save(dirs);
        }
        prefs
    }

    /// Writes the file. Best effort: a preference that did not stick is
    /// not worth interrupting anyone over.
    pub fn save(&self, dirs: &AppDirs) {
        let _ = self.save_checked(dirs);
    }

    /// Writes preferences and reports a failure to callers that show save status.
    pub fn save_checked(&self, dirs: &AppDirs) -> Result<(), String> {
        std::fs::create_dir_all(&dirs.config)
            .map_err(|error| format!("Could not create settings folder: {error}"))?;
        let encoded = serde_json::to_vec_pretty(self)
            .map_err(|error| format!("Could not serialize settings: {error}"))?;
        std::fs::write(dirs.config.join(FILE), encoded)
            .map_err(|error| format!("Could not write settings: {error}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remembered_live_access_is_opt_in_and_round_trips() {
        let old: Preferences = serde_json::from_str("{}").unwrap();
        assert!(!old.remember_live_access && !old.remember_live_edit && !old.reconnect_chatgpt_live);
        let selected = Preferences { remember_live_access: true, remember_live_edit: true,
            reconnect_chatgpt_live: true, ..old };
        let decoded: Preferences = serde_json::from_slice(&serde_json::to_vec(&selected).unwrap()).unwrap();
        assert!(decoded.remember_live_access && decoded.remember_live_edit && decoded.reconnect_chatgpt_live);
    }

    #[test]
    fn the_last_project_location_survives_loading_and_saving() {
        let root =
            std::env::temp_dir().join(format!("concat-project-location-{}", std::process::id()));
        let location = root.join("my projects");
        std::fs::create_dir_all(&location).unwrap();
        let dirs = AppDirs::under(&root);
        let location = location.to_string_lossy().into_owned();
        std::fs::write(
            dirs.config.join(FILE),
            serde_json::to_vec(&serde_json::json!({
                "dark": false,
                "lastProjectLocation": location,
            }))
            .unwrap(),
        )
        .unwrap();
        let prefs = Preferences::load(&dirs);
        assert_eq!(prefs.dark, Some(false));
        assert_eq!(prefs.project_location(), Some(location.as_str()));
        prefs.save(&dirs);
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dirs.config.join(FILE)).unwrap()).unwrap();
        assert_eq!(saved["lastProjectLocation"], location);
        assert_eq!(
            Preferences::load(&dirs).project_location(),
            Some(location.as_str())
        );
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn a_missing_or_non_directory_project_location_uses_the_default() {
        let root = std::env::temp_dir().join(format!(
            "concat-project-location-fallback-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let location = root.join("projects");
        let prefs = Preferences {
            last_project_location: Some(location.to_string_lossy().into_owned()),
            ..Preferences::default()
        };
        assert_eq!(prefs.project_location(), None);
        std::fs::create_dir(&location).unwrap();
        assert_eq!(prefs.project_location(), location.to_str());
        std::fs::remove_dir(&location).unwrap();
        assert_eq!(prefs.project_location(), None);
        std::fs::write(&location, "a file, not a folder").unwrap();
        assert_eq!(prefs.project_location(), None);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn older_settings_have_no_remembered_project_location() {
        let prefs: Preferences = serde_json::from_str(r#"{"dark": false}"#).unwrap();
        assert_eq!(prefs.dark, Some(false));
        assert_eq!(prefs.last_project_location, None);
        assert_eq!(prefs.project_location(), None);
    }
    #[test]
    fn builder_folder_roundtrip_keeps_unavailable_path() {
        let mut prefs=Preferences::default();
        prefs.c_builder_media_folder=Some("unavailable/media".into());
        let decoded:Preferences=serde_json::from_str(&serde_json::to_string(&prefs).unwrap()).unwrap();
        assert_eq!(decoded.c_builder_media_folder,prefs.c_builder_media_folder);
        assert!(serde_json::from_str::<Preferences>("{}").unwrap().c_builder_media_folder.is_none());
    }
    const NAMES: [&str; 3] = ["Lime", "Sky", "Violet"];

    /// Nothing remembered is the first accent, which is the default.
    #[test]
    fn no_accent_is_the_first() {
        assert_eq!(Preferences::default().accent_index(NAMES), 0);
    }

    /// A remembered name finds its row whatever its case or spacing, since
    /// the file is plain JSON somebody may have edited.
    #[test]
    fn accent_matches_by_name_not_by_case() {
        for spelled in ["violet", "Violet", "VIOLET", "  violet\n"] {
            let prefs = Preferences {
                accent: Some(spelled.to_owned()),
                ..Preferences::default()
            };
            assert_eq!(prefs.accent_index(NAMES), 2, "{spelled:?}");
        }
    }

    /// A name the list no longer has falls back to the default rather than
    /// to a position, and an empty list cannot be indexed into at all.
    #[test]
    fn unknown_or_empty_accent_falls_back() {
        let prefs = Preferences {
            accent: Some("chartreuse".to_owned()),
            ..Preferences::default()
        };
        assert_eq!(prefs.accent_index(NAMES), 0);
        assert_eq!(prefs.accent_index(Vec::<String>::new()), 0);
        let blank = Preferences {
            accent: Some(String::new()),
            ..Preferences::default()
        };
        assert_eq!(blank.accent_index(NAMES), 0);
    }

    /// The id is what gets written and what gets matched, so the two have
    /// to agree on one spelling.
    #[test]
    fn accent_id_round_trips_through_the_file() {
        let prefs = Preferences {
            accent: Some(Preferences::accent_id("Sky")),
            ..Preferences::default()
        };
        let text = serde_json::to_string(&prefs).unwrap();
        assert!(text.contains("\"accent\":\"sky\""), "{text}");
        let back: Preferences = serde_json::from_str(&text).unwrap();
        assert_eq!(back.accent_index(NAMES), 1);
    }

    /// A hex is a picked colour and a word is not, whatever else is around
    /// it; and a picked colour is no name, so the index falls back to the
    /// default until the caller has parsed it.
    #[test]
    fn a_hash_means_a_picked_colour() {
        let picked = Preferences {
            accent: Some("  #FF00AA ".to_owned()),
            ..Preferences::default()
        };
        assert_eq!(picked.custom_accent(), Some("#FF00AA"));
        assert_eq!(picked.accent_index(NAMES), 0);
        let named = Preferences {
            accent: Some("sky".to_owned()),
            ..Preferences::default()
        };
        assert_eq!(named.custom_accent(), None);
        assert_eq!(Preferences::default().custom_accent(), None);
        let blank = Preferences {
            accent: Some(String::new()),
            ..Preferences::default()
        };
        assert_eq!(blank.custom_accent(), None);
    }

    /// A file from before the accent existed still loads, and reads as the
    /// default.
    #[test]
    fn older_file_without_an_accent_is_the_default() {
        let back: Preferences = serde_json::from_str(r#"{"dark": false}"#).unwrap();
        assert_eq!(back.dark, Some(false));
        assert_eq!(back.accent, None);
        assert_eq!(back.accent_index(NAMES), 0);
    }

    /// A picked playhead colour is written as its hex and read back as
    /// one, and a file from before it existed reads as the palette's own.
    #[test]
    fn a_picked_playhead_round_trips_and_an_older_file_has_none() {
        let prefs = Preferences {
            playhead: Some("#ff453a".to_owned()),
            ..Preferences::default()
        };
        let text = serde_json::to_string(&prefs).unwrap();
        assert!(text.contains("\"playhead\":\"#ff453a\""), "{text}");
        let back: Preferences = serde_json::from_str(&text).unwrap();
        assert_eq!(back.playhead.as_deref(), Some("#ff453a"));
        let older: Preferences = serde_json::from_str(r#"{"dark": true}"#).unwrap();
        assert_eq!(older.playhead, None);
    }

    /// The scale reaches its row by the percent the file holds, and a
    /// percent nobody offers falls back to the display's own - row 0 - as
    /// an unknown accent falls back to the default.
    #[test]
    fn a_remembered_scale_finds_its_row() {
        let at = |percent: Option<u32>| {
            Preferences {
                ui_scale: percent,
                ..Preferences::default()
            }
            .scale_index()
        };
        assert_eq!(at(None), 0);
        assert_eq!(at(Some(100)), 1);
        assert_eq!(at(Some(110)), 2);
        assert_eq!(at(Some(200)), 6);
        assert_eq!(at(Some(133)), 0);
    }

    /// The row finds the percent back, row 0 is the display's own, and a
    /// row past the list is none of the app's.
    #[test]
    fn a_row_finds_its_scale() {
        assert_eq!(Preferences::scale_at(0), None);
        assert_eq!(Preferences::scale_at(1), Some(100));
        assert_eq!(Preferences::scale_at(2), Some(110));
        assert_eq!(Preferences::scale_at(6), Some(200));
        assert_eq!(Preferences::scale_at(7), None);
    }

    /// A scale reads as the multiplier the backend's `SLINT_SCALE_FACTOR`
    /// wants: the percent over a hundred.
    #[test]
    fn a_scale_reads_as_a_multiplier() {
        assert_eq!(Preferences::scale_factor(100), 1.0);
        assert_eq!(Preferences::scale_factor(110), 1.1);
        assert_eq!(Preferences::scale_factor(150), 1.5);
        assert_eq!(Preferences::scale_factor(200), 2.0);
    }

    /// A scale is written as its percent and read back, and a file from
    /// before the scale existed follows the display.
    #[test]
    fn a_scale_round_trips_and_an_older_file_follows_the_display() {
        let prefs = Preferences {
            ui_scale: Some(150),
            ..Preferences::default()
        };
        let text = serde_json::to_string(&prefs).unwrap();
        assert!(text.contains("\"uiScale\":150"), "{text}");
        let back: Preferences = serde_json::from_str(&text).unwrap();
        assert_eq!(back.scale_index(), 4);
        let older: Preferences = serde_json::from_str(r#"{"dark": true}"#).unwrap();
        assert_eq!(older.ui_scale, None);
        assert_eq!(older.scale_index(), 0);
    }

    /// The shortcuts a person rebound ride along, one chord per action,
    /// and a file from before the shortcuts page existed loads with the
    /// table as it ships.
    #[test]
    fn rebound_shortcuts_round_trip_and_an_older_file_has_none() {
        let mut prefs = Preferences {
            dark: Some(true),
            ..Preferences::default()
        };
        prefs.keybinds.insert("delete-left".into(), "j".into());
        prefs.keybinds.insert("mute".into(), String::new());
        let text = serde_json::to_string(&prefs).unwrap();
        assert!(text.contains("\"keybinds\""), "{text}");
        let back: Preferences = serde_json::from_str(&text).unwrap();
        assert_eq!(
            back.keybinds.get("delete-left").map(String::as_str),
            Some("j")
        );
        assert_eq!(back.keybinds.get("mute").map(String::as_str), Some(""));
        let older: Preferences = serde_json::from_str(r#"{"dark": false}"#).unwrap();
        assert!(older.keybinds.is_empty());
    }

    #[test]
    fn transition_defaults_round_trip_and_legacy_file_uses_bundled_settings() {
        let prefs = Preferences {
            transition_default_duration: Some(0.7),
            transition_default_intensity: Some(0.65),
            ..Preferences::default()
        };
        let text = serde_json::to_string(&prefs).unwrap();
        let back: Preferences = serde_json::from_str(&text).unwrap();
        assert_eq!(back.transition_default_duration, Some(0.7));
        assert_eq!(back.transition_default_intensity, Some(0.65));
        let legacy: Preferences = serde_json::from_str(r#"{"dark":true}"#).unwrap();
        assert_eq!(legacy.transition_default_duration, None);
        assert_eq!(legacy.transition_default_intensity, None);
    }

    #[test]
    fn canvas_favorites_are_independent_of_projects_and_survive_settings_round_trip() {
        let prefs = Preferences {
            canvas_preset_favourites: vec!["canvas:1".into(), "canvas:3".into()],
            ..Preferences::default()
        };
        let restored: Preferences = serde_json::from_str(
            &serde_json::to_string(&prefs).unwrap()).unwrap();
        assert_eq!(restored.canvas_preset_favourites, vec!["canvas:1", "canvas:3"]);
        let old: Preferences = serde_json::from_str(r#"{"dark":false}"#).unwrap();
        assert!(old.canvas_preset_favourites.is_empty());
    }

    #[test]
    fn canvas_editor_default_round_trips_and_legacy_file_has_none() {
        let config = concat_project::canvas_preset::Config::preset(2).unwrap();
        let prefs = Preferences {
            canvas_default: Some(serde_json::to_string(&config).unwrap()),
            ..Preferences::default()
        };
        let json = serde_json::to_string(&prefs).unwrap();
        let restored: Preferences = serde_json::from_str(&json).unwrap();
        assert_eq!(
            restored.canvas_default.as_deref()
                .and_then(|json| concat_project::canvas_preset::Config::from_json(json).ok()),
            Some(config)
        );
        let legacy: Preferences = serde_json::from_str(r#"{"dark":true}"#).unwrap();
        assert!(legacy.canvas_default.is_none());
        // A malformed Canvas profile must not discard unrelated preferences.
        let malformed: Preferences = serde_json::from_str(
            r#"{"dark":true,"canvasDefault":"{not valid JSON"}"#).unwrap();
        assert_eq!(malformed.dark, Some(true));
        assert!(malformed.canvas_default.as_deref()
            .and_then(|json| concat_project::canvas_preset::Config::from_json(json).ok())
            .is_none());
    }

    #[test]
    fn explicit_animation_defaults_are_independent_of_last_edits() {
        let mut prefs = Preferences::default();
        prefs.animation_preset_settings.insert("canvas-motion.top-left".into(),
            serde_json::json!({"strength":1.5}));
        prefs.animation_preset_defaults.insert("canvas-motion.top-left".into(),
            serde_json::json!({"strength":1.0}));
        let back: Preferences = serde_json::from_str(
            &serde_json::to_string(&prefs).unwrap()).unwrap();
        assert_ne!(back.animation_preset_settings, back.animation_preset_defaults);
        let legacy: Preferences = serde_json::from_str(r#"{"dark":true}"#).unwrap();
        assert!(legacy.animation_preset_defaults.is_empty());
    }

    #[test]
    fn image_motion_favourites_seed_once_and_preserve_explicit_unfavourites() {
        let mut prefs=Preferences {
            physics_motion_favourites:vec!["physics.spring-zoom".into()],
            ..Preferences::default()
        };
        assert!(seed_default_image_motion_favourites(&mut prefs));
        for id in DEFAULT_IMAGE_MOTION_FAVOURITES {
            assert!(prefs.physics_motion_favourites.iter().any(|saved|saved==id));
        }
        assert!(prefs.physics_motion_favourites.iter().any(|saved|saved=="physics.spring-zoom"));
        prefs.physics_motion_favourites.retain(|saved|saved!="canvas-motion.gentle-pan");
        assert!(!seed_default_image_motion_favourites(&mut prefs));
        assert!(!prefs.physics_motion_favourites.iter().any(|saved|saved=="canvas-motion.gentle-pan"));
    }

    #[test]
    fn image_motion_favourite_seed_does_not_duplicate_an_existing_star() {
        let mut prefs=Preferences {
            physics_motion_favourites:vec!["canvas-motion.slow-push-in".into()],
            ..Preferences::default()
        };
        assert!(seed_default_image_motion_favourites(&mut prefs));
        assert_eq!(prefs.physics_motion_favourites.iter().filter(|id|id.as_str()=="canvas-motion.slow-push-in").count(),1);
    }

    #[test]
    fn effect_defaults_round_trip_per_preset_and_are_absent_in_legacy_settings() {
        let mut prefs = Preferences::default();
        prefs.effect_preset_defaults.insert(
            "concat.particles-gold-sparkles".into(),
            BTreeMap::from([("density".into(), 72.0), ("opacity".into(), 0.5)]),
        );
        prefs.effect_preset_defaults.insert(
            "concat.exposure".into(),
            BTreeMap::from([("stops".into(), 1.25)]),
        );
        let restored: Preferences =
            serde_json::from_str(&serde_json::to_string(&prefs).unwrap()).unwrap();
        assert_eq!(restored.effect_preset_defaults, prefs.effect_preset_defaults);
        let legacy: Preferences = serde_json::from_str(r#"{"dark":true}"#).unwrap();
        assert!(legacy.effect_preset_defaults.is_empty());
    }

}
