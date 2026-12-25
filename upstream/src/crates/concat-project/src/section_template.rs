// SPDX-License-Identifier: AGPL-3.0-or-later
//! Section-based one-click templates ("export ready" recipes).
//!
//! A section template stores only portable section values — typography,
//! captions style, transitions, canvas, color and audio volumes. It never
//! stores project clip IDs, media IDs, text content or timing. At apply
//! time the sections compile to native [`Command`]s resolved against the
//! destination timeline, so the whole apply is one undo step.
//!
//! Track roles are identified by track name/metadata first (extra
//! name/label/role/title, or a descriptive track id). When a project has
//! no track names, roles are inferred from clip kind and style signature:
//! caption-like text is Captions, the largest-median-font text track is
//! Main Text and the next is Supporting Text, `S#C#`-named video is
//! Supporting clips, other picture is Visuals, and audio is split into
//! Music / Narration / SFX by clip names and segment shape. Unknown
//! tracks are never touched. This deliberately avoids the old
//! Project Style role-by-kind pooling, which could swap Main and
//! Supporting styles between projects.

use crate::commands::ClipPatch;
use crate::model::{AppliedFilter, Clip, ClipKind, KeyEase, KeyProperty, TextAlign, Transition};
use crate::{Command, Project};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

pub const SECTION_NAMES: [&str; 6] = [
    "Typography",
    "Captions Style",
    "Transitions",
    "Canvas / Backdrop",
    "Color",
    "Audio Volumes",
];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TextRoleStyle {
    pub font_family: String,
    /// Cap height in pixels at a 1080-line reference frame.
    pub size_px: f64,
    pub color: String,
    pub x: f64,
    pub y: f64,
    pub shadow: bool,
    /// Fade in/out seconds; zero leaves motion alone.
    pub fade_seconds: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CaptionStyle {
    pub font_family: String,
    pub size_px: f64,
    pub color: String,
    pub background: String,
    pub shadow: bool,
    pub offset_y: f64,
    /// Optional native caption preset settings captured from a project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TransitionStyle {
    pub id: String,
    pub duration: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AudioVolumes {
    pub music: f64,
    pub narration: f64,
    pub supporting: f64,
    pub sfx: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Sections {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub typography: Option<TypographySection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub captions: Option<CaptionStyle>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transitions: Option<TransitionStyle>,
    /// Portable canvas preset config (no headline/badge copy).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canvas: Option<Value>,
    /// `concat.adjust` parameters, e.g. contrast/saturation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<BTreeMap<String, f64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio: Option<AudioVolumes>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TypographySection {
    pub main: TextRoleStyle,
    pub supporting: TextRoleStyle,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SectionTemplate {
    pub version: u32,
    pub name: String,
    /// Marker so template libraries can tell this apart from a recipe.
    #[serde(default = "yes")]
    pub section_template: bool,
    pub sections: Sections,
}

fn yes() -> bool {
    true
}

impl SectionTemplate {
    pub fn nfl_documentary() -> Self {
        let canvas = crate::canvas_preset::Config::preset(1).and_then(|mut config| {
            config.headline.text.clear();
            config.badge.text.clear();
            config.headline.enabled = false;
            config.badge.enabled = false;
            config.adaptive_palette = None;
            serde_json::to_value(config).ok()
        });
        Self {
            version: 1,
            name: "NFL Documentary".into(),
            section_template: true,
            sections: Sections {
                typography: Some(TypographySection {
                    main: TextRoleStyle {
                        font_family: "Anton".into(),
                        size_px: 100.0,
                        color: "#06F41A".into(),
                        x: -0.24,
                        y: -0.06,
                        shadow: true,
                        fade_seconds: 0.25,
                    },
                    supporting: TextRoleStyle {
                        font_family: "Anton".into(),
                        size_px: 60.0,
                        color: "#FFFFFF".into(),
                        x: -0.24,
                        y: 0.09,
                        shadow: true,
                        fade_seconds: 0.25,
                    },
                }),
                captions: Some(CaptionStyle {
                    font_family: "Anton".into(),
                    size_px: 44.0,
                    color: "#FFFFFF".into(),
                    background: "#00000099".into(),
                    shadow: true,
                    offset_y: 0.35,
                    preset: None,
                }),
                transitions: Some(TransitionStyle {
                    id: "cross-fade".into(),
                    duration: 0.35,
                }),
                canvas,
                color: Some(BTreeMap::from([
                    ("contrast".to_owned(), 10.0),
                    ("saturation".to_owned(), -8.0),
                ])),
                audio: Some(AudioVolumes {
                    music: 0.15,
                    narration: 1.0,
                    supporting: 1.0,
                    sfx: 0.25,
                }),
            },
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.version != 1 || !self.section_template {
            return Err("Unsupported section template schema".into());
        }
        if self.name.trim().is_empty() || self.name.chars().count() > 128 {
            return Err("Invalid section template name".into());
        }
        let finite = |v: f64| v.is_finite();
        if let Some(t) = &self.sections.typography {
            for role in [&t.main, &t.supporting] {
                if role.font_family.trim().is_empty()
                    || !(6.0..=400.0).contains(&role.size_px)
                    || ![role.x, role.y, role.fade_seconds].iter().all(|v| finite(*v))
                    || !(-0.45..=0.45).contains(&role.x)
                    || !(-0.45..=0.45).contains(&role.y)
                    || !(0.0..=2.0).contains(&role.fade_seconds)
                {
                    return Err("Invalid typography section".into());
                }
            }
        }
        if let Some(a) = &self.sections.audio {
            if ![a.music, a.narration, a.supporting, a.sfx]
                .iter()
                .all(|v| finite(*v) && (0.0..=2.0).contains(v))
            {
                return Err("Invalid audio volumes section".into());
            }
        }
        if let Some(color) = &self.sections.color {
            if color.is_empty()
                || color.len() > 16
                || color
                    .iter()
                    .any(|(k, v)| k.is_empty() || k.len() > 64 || !finite(*v))
            {
                return Err("Invalid color section".into());
            }
        }
        Ok(())
    }

    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        if self.sections.typography.is_some() {
            parts.push("Typography");
        }
        if self.sections.captions.is_some() {
            parts.push("Captions");
        }
        if self.sections.transitions.is_some() {
            parts.push("Transitions");
        }
        if self.sections.canvas.is_some() {
            parts.push("Canvas");
        }
        if self.sections.color.is_some() {
            parts.push("Color");
        }
        if self.sections.audio.is_some() {
            parts.push("Audio");
        }
        if parts.is_empty() {
            "No sections".into()
        } else {
            parts.join(" · ")
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    MainText,
    SupportingText,
    Captions,
    Narration,
    Music,
    Sfx,
    Visuals,
    SupportingClips,
    Unknown,
}

fn track_hint(track: &crate::model::Track) -> String {
    let mut hint = track.id.to_lowercase();
    for key in ["name", "label", "role", "title"] {
        if let Some(value) = track.extra.get(key).and_then(Value::as_str) {
            hint.push(' ');
            hint.push_str(&value.to_lowercase());
        }
    }
    hint
}

fn caption_like(clip: &Clip) -> bool {
    clip.extra.contains_key("gpuCaptionSource")
        || clip.extra.contains_key("captionWords")
        || clip
            .text
            .as_ref()
            .is_some_and(|s| s.karaoke || !s.karaoke_words.is_empty())
}

fn supporting_clip_name(name: &str) -> bool {
    // HyperFame supporting clips are named S<section>C<clip>, e.g. S13C1.
    let name = name.trim();
    let Some(rest) = name.strip_prefix(['S', 's']) else {
        return false;
    };
    let Some((section, clip)) = rest.split_once(['C', 'c']) else {
        return false;
    };
    !section.is_empty()
        && section.bytes().all(|b| b.is_ascii_digit())
        && !clip.is_empty()
        && clip.bytes().take_while(|b| b.is_ascii_digit()).count() == clip.len().min(3)
        && clip.bytes().next().is_some_and(|b| b.is_ascii_digit())
}

fn median(mut values: Vec<f64>) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    values.sort_by(|a, b| a.total_cmp(b));
    values[values.len() / 2]
}

/// Classify every track of the active timeline into a template role.
pub fn track_roles(project: &Project) -> BTreeMap<String, Role> {
    let timeline = project.active();
    let mut roles: BTreeMap<String, Role> = BTreeMap::new();
    let mut text_candidates: Vec<(String, f64)> = Vec::new();
    for track in &timeline.tracks {
        let clips: Vec<&Clip> = timeline
            .clips
            .iter()
            .map(|c| &**c)
            .filter(|c| c.track_id == track.id)
            .collect();
        if clips.is_empty() {
            roles.insert(track.id.clone(), Role::Unknown);
            continue;
        }
        let hint = track_hint(track);
        let has = |needle: &str| hint.contains(needle);
        let text = clips.iter().filter(|c| c.kind == ClipKind::Text).count();
        let audio = clips.iter().filter(|c| c.kind == ClipKind::Audio).count();
        let picture = clips.iter().filter(|c| c.kind.is_visual()).count();
        let role = if has("caption") {
            Role::Captions
        } else if has("main") && text > 0 {
            Role::MainText
        } else if (has("supporting text") || has("supporting-text")) && text > 0 {
            Role::SupportingText
        } else if has("narration") || has("voiceover") {
            Role::Narration
        } else if has("music") {
            Role::Music
        } else if has("sfx") || has("sound effect") {
            Role::Sfx
        } else if has("supporting") && picture > 0 {
            Role::SupportingClips
        } else if (has("visual") || has("b-roll") || has("broll")) && picture > 0 {
            Role::Visuals
        } else if text > 0 && text >= audio && text >= picture {
            let captions = clips.iter().filter(|c| caption_like(c)).count();
            if captions * 2 >= text {
                Role::Captions
            } else {
                let size = median(
                    clips
                        .iter()
                        .filter_map(|c| c.text.as_ref().map(|s| s.font_size))
                        .collect(),
                );
                text_candidates.push((track.id.clone(), size));
                Role::Unknown
            }
        } else if picture > 0 && picture >= audio {
            let named = clips
                .iter()
                .filter(|c| supporting_clip_name(&c.name))
                .count();
            if named * 2 >= picture {
                Role::SupportingClips
            } else {
                Role::Visuals
            }
        } else if audio > 0 {
            let named = |needle: &str| {
                clips
                    .iter()
                    .filter(|c| c.name.to_lowercase().contains(needle))
                    .count()
            };
            if named("music") * 2 >= audio {
                Role::Music
            } else if named("sfx") * 2 >= audio || named("whoosh") + named("impact") >= audio {
                Role::Sfx
            } else if named("narration") + named("section") >= 1 && audio >= 3 {
                Role::Narration
            } else if audio == 1 && clips[0].duration >= 60.0 {
                Role::Music
            } else if audio >= 5 && median(clips.iter().map(|c| c.duration).collect()) < 2.0 {
                Role::Sfx
            } else if audio >= 3 {
                Role::Narration
            } else {
                Role::Unknown
            }
        } else {
            Role::Unknown
        };
        roles.insert(track.id.clone(), role);
    }
    // Unnamed text tracks: largest median font is Main, next is Supporting.
    // A track already named Main/Supporting keeps its role and fills the slot.
    let mut have_main = roles.values().any(|r| *r == Role::MainText);
    let mut have_supporting = roles.values().any(|r| *r == Role::SupportingText);
    text_candidates.sort_by(|a, b| b.1.total_cmp(&a.1));
    for (track_id, _) in text_candidates {
        if !have_main {
            roles.insert(track_id, Role::MainText);
            have_main = true;
        } else if !have_supporting {
            roles.insert(track_id, Role::SupportingText);
            have_supporting = true;
        }
    }
    roles
}

#[derive(Clone, Debug)]
pub struct SectionReport {
    pub section: &'static str,
    pub applied: usize,
    pub skipped: usize,
    /// Empty when applied; otherwise the skip/fail reason.
    pub reason: String,
}

impl SectionReport {
    pub fn line(&self) -> String {
        if !self.reason.is_empty() && self.applied == 0 {
            format!("{} — skip: {}", self.section, self.reason)
        } else if self.skipped > 0 {
            format!(
                "{} — ho gayi ✓ {} clips, {} skip ({})",
                self.section, self.applied, self.skipped, self.reason
            )
        } else {
            format!("{} — ho gayi ✓ {} clips", self.section, self.applied)
        }
    }
}

#[derive(Clone, Debug)]
pub struct TemplatePlan {
    pub commands: Vec<Command>,
    pub reports: Vec<SectionReport>,
    /// Clips the enabled sections will touch.
    pub affected: usize,
}

#[derive(Clone, Debug)]
pub struct ExportCheck {
    pub captions: usize,
    pub main_same: usize,
    pub main_total: usize,
    pub supporting_same: usize,
    pub supporting_total: usize,
    pub music_level: Option<f64>,
    pub narration_level: Option<f64>,
    pub ready: bool,
    pub line: String,
}

fn eligible<'a>(
    project: &'a Project,
    roles: &BTreeMap<String, Role>,
    locked: &[String],
    wanted: &[Role],
) -> (Vec<&'a Clip>, usize) {
    let timeline = project.active();
    let mut clips = Vec::new();
    let mut skipped = 0;
    for clip in &timeline.clips {
        let role = roles.get(&clip.track_id).copied().unwrap_or(Role::Unknown);
        if !wanted.contains(&role) {
            continue;
        }
        let hidden = timeline
            .track(&clip.track_id)
            .is_none_or(|track| !track.visible);
        if locked.contains(&clip.track_id)
            || hidden
            || clip.extra.contains_key("canvasOwner")
            || clip.extra.get("concatOverlayMember").and_then(Value::as_bool) == Some(true)
        {
            skipped += 1;
            continue;
        }
        clips.push(&**clip);
    }
    (clips, skipped)
}

fn text_patch(clip: &Clip, role: &TextRoleStyle) -> Option<Command> {
    let mut style = clip.text.clone()?;
    style.font_family = role.font_family.clone();
    style.font_size = (role.size_px / 1080.0).clamp(0.01, 1.0);
    style.color = role.color.clone();
    style.shadow = role.shadow;
    style.align = TextAlign::Left;
    Some(Command::UpdateClip {
        clip_id: clip.id.clone(),
        patch: ClipPatch {
            text: Some(Some(style.tidy())),
            name: Some(clip.name.clone()),
            ..Default::default()
        },
    })
}

fn fade_keys(clip: &Clip, fade: f64) -> Vec<Command> {
    if fade <= 0.0
        || clip.duration <= fade * 2.5
        || clip.keys.iter().any(|k| k.property == KeyProperty::Opacity)
    {
        return Vec::new();
    }
    let edge = (fade / clip.duration).clamp(0.01, 0.45);
    [(0.0, 0.0), (edge, 1.0), (1.0 - edge, 1.0), (1.0, 0.0)]
        .into_iter()
        .map(|(at, value)| Command::SetClipKey {
            clip_id: clip.id.clone(),
            property: KeyProperty::Opacity,
            at,
            value,
            ease: KeyEase::LINEAR,
        })
        .collect()
}

/// Compile enabled sections to native commands. `enabled` follows
/// [`SECTION_NAMES`] order. Missing tracks/elements skip with a reason;
/// nothing here fails the whole apply except an invalid template.
pub fn plan(
    template: &SectionTemplate,
    project: &Project,
    locked: &[String],
    enabled: [bool; 6],
) -> Result<TemplatePlan, String> {
    template.validate()?;
    let roles = track_roles(project);
    let timeline = project.active();
    let mut commands: Vec<Command> = Vec::new();
    let mut reports = Vec::new();
    let mut affected = 0usize;
    let mut report = |section: &'static str, applied: usize, skipped: usize, reason: &str| {
        reports.push(SectionReport {
            section,
            applied,
            skipped,
            reason: reason.to_owned(),
        });
    };

    // Typography
    if enabled[0] {
        match &template.sections.typography {
            None => report(SECTION_NAMES[0], 0, 0, "template mein section nahi"),
            Some(section) => {
                let mut applied = 0;
                let mut skipped = 0;
                for (role, style) in [
                    (Role::MainText, &section.main),
                    (Role::SupportingText, &section.supporting),
                ] {
                    let (clips, protected) = eligible(project, &roles, locked, &[role]);
                    skipped += protected;
                    for clip in clips {
                        let Some(command) = text_patch(clip, style) else {
                            skipped += 1;
                            continue;
                        };
                        commands.push(command);
                        commands.push(Command::SetClipTransform {
                            clip_id: clip.id.clone(),
                            scale: None,
                            offset_x: Some(style.x),
                            offset_y: Some(style.y),
                            rotation: None,
                            stretch_x: None,
                            stretch_y: None,
                        });
                        commands.extend(fade_keys(clip, style.fade_seconds));
                        applied += 1;
                    }
                }
                affected += applied;
                let reason = if applied == 0 {
                    "Main/Supporting Text track nahi mila"
                } else if skipped > 0 {
                    "locked/hidden clips"
                } else {
                    ""
                };
                report(SECTION_NAMES[0], applied, skipped, reason);
            }
        }
    }

    // Captions style
    if enabled[1] {
        match &template.sections.captions {
            None => report(SECTION_NAMES[1], 0, 0, "template mein section nahi"),
            Some(section) => {
                let (clips, mut skipped) = eligible(project, &roles, locked, &[Role::Captions]);
                let mut applied = 0;
                for clip in clips {
                    let Some(mut style) = clip.text.clone() else {
                        skipped += 1;
                        continue;
                    };
                    style.font_family = section.font_family.clone();
                    style.font_size = (section.size_px / 1080.0).clamp(0.01, 1.0);
                    style.color = section.color.clone();
                    style.background = section.background.clone();
                    style.shadow = section.shadow;
                    commands.push(Command::UpdateClip {
                        clip_id: clip.id.clone(),
                        patch: ClipPatch {
                            text: Some(Some(style.tidy())),
                            name: Some(clip.name.clone()),
                            ..Default::default()
                        },
                    });
                    commands.push(Command::SetClipTransform {
                        clip_id: clip.id.clone(),
                        scale: None,
                        offset_x: Some(0.0),
                        offset_y: Some(section.offset_y),
                        rotation: None,
                        stretch_x: None,
                        stretch_y: None,
                    });
                    applied += 1;
                }
                if let Some(preset) = &section.preset {
                    commands.push(Command::SetCaptionPresetSettings {
                        settings: preset.clone(),
                    });
                }
                affected += applied;
                let reason = if applied == 0 {
                    "Captions track nahi mila"
                } else if skipped > 0 {
                    "locked/hidden clips"
                } else {
                    ""
                };
                report(SECTION_NAMES[1], applied, skipped, reason);
            }
        }
    }

    // Transitions on picture cuts (Visuals + Supporting clips).
    if enabled[2] {
        match &template.sections.transitions {
            None => report(SECTION_NAMES[2], 0, 0, "template mein section nahi"),
            Some(section) => {
                let (clips, mut skipped) = eligible(
                    project,
                    &roles,
                    locked,
                    &[Role::Visuals, Role::SupportingClips],
                );
                let frame = 1.0 / timeline.video.rate().max(1.0);
                let mut applied = 0;
                for clip in clips.iter().filter(|c| c.kind.is_visual()) {
                    let adjacent = timeline.clips.iter().any(|prev| {
                        prev.id != clip.id
                            && prev.track_id == clip.track_id
                            && prev.kind.is_visual()
                            && (prev.start + prev.duration - clip.start).abs() < frame / 2.0
                    });
                    if !adjacent {
                        skipped += 1;
                        continue;
                    }
                    let duration = section.duration.min(clip.duration).max(frame);
                    commands.push(Command::UpdateClip {
                        clip_id: clip.id.clone(),
                        patch: ClipPatch {
                            transition_in: Some(Some(Transition {
                                id: section.id.clone(),
                                duration,
                                intensity: None,
                                params: Default::default(),
                            })),
                            random_transition_signature: Some(None),
                            ..Default::default()
                        },
                    });
                    applied += 1;
                }
                affected += applied;
                let reason = if applied == 0 {
                    "adjacent picture cuts nahi mile"
                } else if skipped > 0 {
                    "pehla clip / locked / gap"
                } else {
                    ""
                };
                report(SECTION_NAMES[2], applied, skipped, reason);
            }
        }
    }

    // Canvas / backdrop on Supporting clips only.
    if enabled[3] {
        match &template.sections.canvas {
            None => report(SECTION_NAMES[3], 0, 0, "template mein section nahi"),
            Some(value) => {
                let config: Result<crate::canvas_preset::Config, String> =
                    serde_json::from_value(value.clone()).map_err(|e| e.to_string());
                match config {
                    Err(error) => report(SECTION_NAMES[3], 0, 0, &error),
                    Ok(mut config) => {
                        config.headline.text.clear();
                        config.badge.text.clear();
                        if config.headline.text.is_empty() {
                            config.headline.enabled = false;
                        }
                        if config.badge.text.is_empty() {
                            config.badge.enabled = false;
                        }
                        let (clips, mut skipped) =
                            eligible(project, &roles, locked, &[Role::SupportingClips]);
                        let mut targets = Vec::new();
                        for clip in clips.iter().filter(|c| c.kind.is_visual()) {
                            if crate::canvas_preset::conflicts(
                                project,
                                std::slice::from_ref(&clip.id),
                            )
                            .is_empty()
                            {
                                targets.push(clip.id.clone());
                            } else {
                                skipped += 1;
                            }
                        }
                        let applied = targets.len();
                        if !targets.is_empty() {
                            commands.push(Command::ApplyCanvasPreset {
                                config,
                                targets,
                                locked_tracks: locked.to_vec(),
                            });
                        }
                        affected += applied;
                        let reason = if applied == 0 {
                            "Supporting clips nahi mile / canvas conflict"
                        } else if skipped > 0 {
                            "canvas conflict / locked"
                        } else {
                            ""
                        };
                        report(SECTION_NAMES[3], applied, skipped, reason);
                    }
                }
            }
        }
    }

    // Color via the native concat.adjust filter on picture clips.
    if enabled[4] {
        match &template.sections.color {
            None => report(SECTION_NAMES[4], 0, 0, "template mein section nahi"),
            Some(params) => {
                let (clips, mut skipped) = eligible(
                    project,
                    &roles,
                    locked,
                    &[Role::Visuals, Role::SupportingClips],
                );
                let mut applied = 0;
                for clip in clips.iter().filter(|c| c.kind.is_visual()) {
                    let keyframed = clip.video_effects.iter().any(|entry| {
                        entry.id == "concat.adjust"
                            && params.keys().any(|key| {
                                entry
                                    .keys
                                    .get(key)
                                    .is_some_and(|keys| !keys.is_empty())
                            })
                    });
                    if keyframed {
                        skipped += 1;
                        continue;
                    }
                    let mut chain: Vec<AppliedFilter> = clip.video_effects.clone();
                    if let Some(entry) = chain.iter_mut().find(|e| e.id == "concat.adjust") {
                        for (key, value) in params {
                            entry.params.insert(key.clone(), *value);
                        }
                        entry.enabled = true;
                    } else {
                        let mut entry = AppliedFilter::new("concat.adjust");
                        entry.params = params.clone();
                        chain.push(entry);
                    }
                    commands.push(Command::UpdateClip {
                        clip_id: clip.id.clone(),
                        patch: ClipPatch {
                            video_effects: Some(chain),
                            ..Default::default()
                        },
                    });
                    applied += 1;
                }
                affected += applied;
                let reason = if applied == 0 {
                    "Visuals/Supporting clips nahi mile"
                } else if skipped > 0 {
                    "keyframed color / locked"
                } else {
                    ""
                };
                report(SECTION_NAMES[4], applied, skipped, reason);
            }
        }
    }

    // Audio volumes by role. Ducking keys are not touched here: music
    // ducking lives outside the native batch, so the caller reports it
    // as a separate step instead of pretending it was applied.
    if enabled[5] {
        match &template.sections.audio {
            None => report(SECTION_NAMES[5], 0, 0, "template mein section nahi"),
            Some(volumes) => {
                let mut applied = 0;
                let mut skipped = 0;
                for (role, volume) in [
                    (Role::Music, volumes.music),
                    (Role::Narration, volumes.narration),
                    (Role::SupportingClips, volumes.supporting),
                    (Role::Sfx, volumes.sfx),
                ] {
                    let (clips, protected) = eligible(project, &roles, locked, &[role]);
                    skipped += protected;
                    for clip in clips {
                        // Supporting picture keeps its own sound at the
                        // supporting level; muted clips stay muted.
                        if clip.muted == Some(true) {
                            skipped += 1;
                            continue;
                        }
                        commands.push(Command::UpdateClip {
                            clip_id: clip.id.clone(),
                            patch: ClipPatch {
                                volume: Some(volume),
                                ..Default::default()
                            },
                        });
                        applied += 1;
                    }
                }
                affected += applied;
                let reason = if applied == 0 {
                    "Music/Narration/SFX track nahi mila"
                } else if skipped > 0 {
                    "muted/locked clips"
                } else {
                    ""
                };
                report(SECTION_NAMES[5], applied, skipped, reason);
            }
        }
    }

    Ok(TemplatePlan {
        commands,
        reports,
        affected,
    })
}

fn style_matches(clip: &Clip, role: &TextRoleStyle) -> bool {
    let Some(style) = &clip.text else {
        return false;
    };
    style.font_family.trim_matches('"') == role.font_family.trim_matches('"')
        && (style.font_size - role.size_px / 1080.0).abs() < 0.002
        && style.color.eq_ignore_ascii_case(&role.color)
        && (clip.offset_x - role.x).abs() < 0.01
        && (clip.offset_y - role.y).abs() < 0.01
}

/// Export-ready check against the template's typography/audio targets.
pub fn export_check(template: &SectionTemplate, project: &Project) -> ExportCheck {
    let roles = track_roles(project);
    let timeline = project.active();
    let by_role = |wanted: Role| -> Vec<&Clip> {
        timeline
            .clips
            .iter()
            .map(|c| &**c)
            .filter(|c| roles.get(&c.track_id).copied() == Some(wanted))
            .collect()
    };
    let captions = by_role(Role::Captions).len();
    let (main_same, main_total, supporting_same, supporting_total) =
        match &template.sections.typography {
            Some(section) => {
                let main = by_role(Role::MainText);
                let supporting = by_role(Role::SupportingText);
                (
                    main.iter().filter(|c| style_matches(c, &section.main)).count(),
                    main.len(),
                    supporting
                        .iter()
                        .filter(|c| style_matches(c, &section.supporting))
                        .count(),
                    supporting.len(),
                )
            }
            None => (0, 0, 0, 0),
        };
    let level = |role: Role| -> Option<f64> {
        let clips = by_role(role);
        if clips.is_empty() {
            None
        } else {
            Some(median(clips.iter().map(|c| c.volume).collect()))
        }
    };
    let music_level = level(Role::Music);
    let narration_level = level(Role::Narration);
    let audio_ok = match &template.sections.audio {
        Some(volumes) => {
            music_level.is_none_or(|v| (v - volumes.music).abs() < 0.02)
                && narration_level.is_none_or(|v| (v - volumes.narration).abs() < 0.02)
        }
        None => true,
    };
    let ready = captions > 0
        && main_total > 0
        && main_same == main_total
        && supporting_same == supporting_total
        && audio_ok;
    let pct = |v: Option<f64>| match v {
        Some(v) => format!("{}%", (v * 100.0).round() as i64),
        None => "—".into(),
    };
    let line = format!(
        "{} Export check: captions {}, Main {}/{} same, Supporting {}/{} same, music {}, narration {}{}",
        if ready { "✓" } else { "⚠" },
        captions,
        main_same,
        main_total,
        supporting_same,
        supporting_total,
        pct(music_level),
        pct(narration_level),
        if ready {
            " — export ready"
        } else {
            " — kuch baaki hai"
        }
    );
    ExportCheck {
        captions,
        main_same,
        main_total,
        supporting_same,
        supporting_total,
        music_level,
        narration_level,
        ready,
        line,
    }
}

/// Capture section values from the current project. Only settings are
/// stored: no clip IDs, media, words or timing.
pub fn capture(project: &Project, name: &str) -> Result<SectionTemplate, String> {
    let roles = track_roles(project);
    let timeline = project.active();
    let by_role = |wanted: Role| -> Vec<&Clip> {
        timeline
            .clips
            .iter()
            .map(|c| &**c)
            .filter(|c| roles.get(&c.track_id).copied() == Some(wanted))
            .collect()
    };
    let sample_text = |wanted: Role| -> Option<TextRoleStyle> {
        let clips = by_role(wanted);
        let clip = clips.iter().find(|c| c.text.is_some())?;
        let style = clip.text.as_ref()?;
        Some(TextRoleStyle {
            font_family: style.font_family.trim_matches('"').to_owned(),
            size_px: (style.font_size * 1080.0).round(),
            color: style.color.clone(),
            x: clip.offset_x,
            y: clip.offset_y,
            shadow: style.shadow,
            fade_seconds: if clip
                .keys
                .iter()
                .any(|k| k.property == KeyProperty::Opacity)
            {
                0.25
            } else {
                0.0
            },
        })
    };
    let typography = match (sample_text(Role::MainText), sample_text(Role::SupportingText)) {
        (Some(main), Some(supporting)) => Some(TypographySection { main, supporting }),
        (Some(main), None) => Some(TypographySection {
            supporting: TextRoleStyle {
                size_px: (main.size_px * 0.6).round(),
                color: "#FFFFFF".into(),
                y: 0.09,
                ..main.clone()
            },
            main,
        }),
        _ => None,
    };
    let captions = by_role(Role::Captions)
        .iter()
        .find(|c| c.text.is_some())
        .map(|clip| {
            let style = clip.text.as_ref().expect("checked");
            CaptionStyle {
                font_family: style.font_family.trim_matches('"').to_owned(),
                size_px: (style.font_size * 1080.0).round(),
                color: style.color.clone(),
                background: style.background.clone(),
                shadow: style.shadow,
                offset_y: clip.offset_y,
                preset: project.extra.get("captionPreset").cloned(),
            }
        });
    let transitions = timeline
        .clips
        .iter()
        .filter_map(|c| c.transition_in.clone())
        .next()
        .map(|t| TransitionStyle {
            id: t.id,
            duration: t.duration,
        });
    let canvas = by_role(Role::SupportingClips)
        .iter()
        .find_map(|c| c.extra.get("canvasPreset").cloned())
        .and_then(|value| {
            let mut config: crate::canvas_preset::Config =
                serde_json::from_value(value).ok()?;
            config.headline.text.clear();
            config.badge.text.clear();
            config.adaptive_palette = None;
            serde_json::to_value(config).ok()
        });
    let color = by_role(Role::Visuals)
        .iter()
        .chain(by_role(Role::SupportingClips).iter())
        .find_map(|clip| {
            clip.video_effects
                .iter()
                .find(|e| e.id == "concat.adjust" && !e.params.is_empty())
                .map(|e| e.params.clone())
        });
    let level = |role: Role, fallback: f64| -> f64 {
        let clips = by_role(role);
        if clips.is_empty() {
            fallback
        } else {
            median(clips.iter().map(|c| c.volume).collect())
        }
    };
    let template = SectionTemplate {
        version: 1,
        name: name.trim().to_owned(),
        section_template: true,
        sections: Sections {
            typography,
            captions,
            transitions,
            canvas,
            color,
            audio: Some(AudioVolumes {
                music: level(Role::Music, 0.15),
                narration: level(Role::Narration, 1.0),
                supporting: level(Role::SupportingClips, 1.0),
                sfx: level(Role::Sfx, 0.25),
            }),
        },
    };
    template.validate()?;
    if template.sections.typography.is_none()
        && template.sections.captions.is_none()
        && template.sections.transitions.is_none()
    {
        return Err("Project mein capture karne layak Main/Captions/Transition nahi mila".into());
    }
    Ok(template)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{TextStyle, Track};

    fn project() -> Project {
        let mut project = Project::default();
        let timeline = project.active_mut();
        timeline.tracks = ["t-main", "t-sup", "t-cap", "t-vis", "t-supp", "t-music", "t-narr"]
            .iter()
            .map(|id| Track {
                id: id.to_string(),
                visible: true,
                muted: false,
                extra: Default::default(),
            })
            .collect();
        let text = |id: &str, track: &str, size: f64, start: f64| {
            let mut clip = Clip::blank(id, track, ClipKind::Text, id, start, 2.5);
            clip.text = Some(TextStyle {
                content: id.into(),
                font_family: "Anton".into(),
                font_size: size,
                ..Default::default()
            });
            clip
        };
        let mut clips = vec![
            text("m1", "t-main", 0.111, 0.0),
            text("m2", "t-main", 0.111, 10.0),
            text("s1", "t-sup", 0.033, 0.0),
            text("c1", "t-cap", 0.04, 0.0),
        ];
        clips[3].extra.insert(
            "captionWords".into(),
            serde_json::json!([{"text":"hi"}]),
        );
        let mut visual = Clip::blank("v1", "t-vis", ClipKind::Video, "broll one", 0.0, 3.0);
        visual.volume = 1.0;
        let visual2 = Clip::blank("v2", "t-vis", ClipKind::Video, "broll two", 3.0, 3.0);
        let supporting = Clip::blank("sp1", "t-supp", ClipKind::Video, "S1C1", 0.0, 6.0);
        let mut music = Clip::blank("mu1", "t-music", ClipKind::Audio, "music.mp3", 0.0, 300.0);
        music.volume = 1.0;
        let narration = Clip::blank("n1", "t-narr", ClipKind::Audio, "Narration 1", 0.0, 30.0);
        let narration2 = Clip::blank("n2", "t-narr", ClipKind::Audio, "Narration 2", 30.0, 30.0);
        let narration3 = Clip::blank("n3", "t-narr", ClipKind::Audio, "Narration 3", 60.0, 30.0);
        clips.extend([
            visual, visual2, supporting, music, narration, narration2, narration3,
        ]);
        timeline.clips = clips.into_iter().map(std::sync::Arc::new).collect();
        project
    }

    #[test]
    fn roles_do_not_swap_main_and_supporting() {
        let roles = track_roles(&project());
        assert_eq!(roles["t-main"], Role::MainText);
        assert_eq!(roles["t-sup"], Role::SupportingText);
        assert_eq!(roles["t-cap"], Role::Captions);
        assert_eq!(roles["t-supp"], Role::SupportingClips);
        assert_eq!(roles["t-music"], Role::Music);
        assert_eq!(roles["t-narr"], Role::Narration);
    }

    #[test]
    fn nfl_plan_applies_sections_and_skips_missing() {
        let project = project();
        let template = SectionTemplate::nfl_documentary();
        assert_eq!(template.sections.typography.as_ref().unwrap().main.size_px, 100.0);
        let plan = plan(&template, &project, &[], [true; 6]).unwrap();
        assert!(!plan.commands.is_empty());
        assert_eq!(plan.reports.len(), 6);
        assert_eq!(plan.reports[0].applied, 3, "2 main + 1 supporting");
        assert_eq!(plan.reports[1].applied, 1, "captions");
        assert!(plan.reports[2].applied >= 1, "transition on v2");
        assert!(plan.reports[5].applied >= 4, "music+narration+supporting");
        let check = export_check(&template, &project);
        assert_eq!(check.captions, 1);
        assert_eq!(check.main_total, 2);
        assert!(!check.ready);
    }

    #[test]
    fn locked_track_skips_with_reason() {
        let project = project();
        let template = SectionTemplate::nfl_documentary();
        let plan = plan(
            &template,
            &project,
            &["t-main".to_owned()],
            [true, false, false, false, false, false],
        )
        .unwrap();
        assert_eq!(plan.reports[0].applied, 1);
        assert_eq!(plan.reports[0].skipped, 2);
    }

    #[test]
    fn capture_stores_no_clip_ids_or_words() {
        let captured = capture(&project(), "My NFL").unwrap();
        let json = serde_json::to_string(&captured).unwrap();
        assert!(!json.contains("m1"));
        assert!(!json.contains("S1C1"));
        assert_eq!(captured.name, "My NFL");
    }
}
