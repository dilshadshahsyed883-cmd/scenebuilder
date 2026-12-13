// SPDX-License-Identifier: AGPL-3.0-or-later

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, RandomState};
use std::path::Path;

use concat_project::model::{ClipKey, ClipKind, KeyProperty, VideoSettings};
use concat_project::physics_motion::{PhysicsControls, PhysicsPreset};
use concat_project::canvas_motion::{CanvasMotionControls, CanvasMotionPreset};
use concat_project::motion_wire::recipe;

use super::{
    AppliedFilter, Catalogue, Clip, ClipPatch, Command, MotionPreset, PackageKind, Studio, Transition,
    gpu_catalogue_has, t, tf,
};

use concat_api::native_production::{MotionKind,animation_from_index,animation_allowed,motion_id};

fn legacy_bulk_transition(
    id: impl Into<String>,
    duration: f64,
    intensity: Option<f64>,
    params: std::collections::BTreeMap<String, f64>,
) -> Transition {
    Transition {
        id: id.into(),
        duration,
        timing: concat_project::model::TransitionTiming::Linear,
        intensity,
        params,
    }
}

/// Build the clip edit used by both explicit bulk apply and random assignment.
/// Keeping the authored/random ownership projection in one place makes the
/// two routes share the same legacy timing contract.
fn bulk_clip_transition_command(
    clip_id: impl Into<String>,
    transition: Transition,
    random_generated: bool,
) -> Command {
    let random_transition_signature = if random_generated {
        Some(Some(transition.clone()))
    } else {
        Some(None)
    };
    Command::UpdateClip {
        clip_id: clip_id.into(),
        patch: ClipPatch {
            transition_in: Some(Some(transition)),
            random_transition_signature,
            ..ClipPatch::default()
        },
    }
}

/// Build a parent-boundary transition edit through the same legacy constructor
/// used by clip-level bulk transitions.
fn bulk_parent_transition_command(
    scope_id: Option<String>,
    outgoing_id: String,
    incoming_id: String,
    transition: Transition,
    locked_tracks: Vec<String>,
) -> Command {
    Command::SetParentTransition {
        scope_id,
        outgoing_id,
        incoming_id,
        transition: Some(transition),
        locked_tracks,
    }
}

pub(super) const COLOR_GRADE_CATALOGUE: &[(&str, &str, &str, &str)] = &[
    ("cinematic", "Cinematic", "Rich contrast, controlled highlights, deep blacks and cinematic tones.", "concat.lut-teal-orange"),
    ("sports-vibrant", "Sports Vibrant", "Stronger colors, clearer details and energetic sports visuals.", "concat.lut-arctic-blue"),
    ("dark-documentary", "Dark Documentary", "Moody atmosphere, deep shadows and dramatic contrast.", "concat.lut-dark-cinema"),
    ("natural-hd", "Natural HD", "Realistic colors, balanced exposure and subtle enhancement.", "concat.lut-soft-cinema"),
];

const COLOR_GRADE_ADJUSTMENT_KEYS: &[&str] = &[
    "exposure", "contrast", "saturation", "highlights", "shadows", "sharpen", "vignette",
];

pub(super) use concat_api::native_production::{animation_favourite_id,canvas_preset_index};
pub(super) fn canvas_controls(settings: &crate::ui::CanvasMotionData)->CanvasMotionControls {
    use concat_project::animation_settings::ui_endpoint;
    CanvasMotionControls {
            start_scale: ui_endpoint(settings.start_scale, 0.05, 1.0),
            middle_scale: ui_endpoint(settings.middle_scale, 0.5, 1.0),
            peak_time: ui_endpoint(settings.peak_time, 0.2, 0.8),
            auto_fit: settings.auto_fit,
            end_scale: ui_endpoint(settings.end_scale, 0.05, 1.0),
            duration_seconds: f64::from(settings.duration), delay_seconds: f64::from(settings.delay),
            entry_seconds: f64::from(settings.entry_seconds), hold_seconds: f64::from(settings.hold_seconds),
            exit_seconds: f64::from(settings.exit_seconds),
            focus_middle: [ui_endpoint(settings.focus_middle_x, -0.45, 0.45), ui_endpoint(settings.focus_middle_y, -0.45, 0.45)],
            focus_hold_seconds: f64::from(settings.focus_hold),
            speed: f64::from(settings.speed), strength: f64::from(settings.strength),
            intensity: ui_endpoint(settings.intensity, 0.2, 2.0), blur: f64::from(settings.blur), reverse: settings.reverse,
            start_anchor: settings.custom_anchors.then_some([ui_endpoint(settings.start_x, -0.45, 0.45),ui_endpoint(settings.start_y, -0.45, 0.45)]),
            end_anchor: settings.custom_anchors.then_some([ui_endpoint(settings.end_x, -0.45, 0.45),ui_endpoint(settings.end_y, -0.45, 0.45)]),
            easing: match settings.easing {
                0 => concat_project::canvas_motion::MotionEasing::Linear,
                2 => concat_project::canvas_motion::MotionEasing::Cinematic,
                _ => concat_project::canvas_motion::MotionEasing::Smooth,
            },
            seed: settings.seed.max(0) as u64,
        }
}

const MOTION_PRESETS: [MotionKind; 24] = [
    MotionKind::Basic(MotionPreset::PushIn),
    MotionKind::Basic(MotionPreset::PanRight),
    MotionKind::Basic(MotionPreset::FadeIn),
    MotionKind::Physics(PhysicsPreset::SpringZoom),
    MotionKind::Physics(PhysicsPreset::Pendulum),
    MotionKind::Physics(PhysicsPreset::GravityBounce),
    MotionKind::Physics(PhysicsPreset::ElasticPop),
    MotionKind::Physics(PhysicsPreset::InertiaGlide),
    MotionKind::Physics(PhysicsPreset::DampedShake),
    MotionKind::Physics(PhysicsPreset::SpringSlide),
    MotionKind::Physics(PhysicsPreset::FloatingBob),
    MotionKind::Physics(PhysicsPreset::RecoilKick),
    MotionKind::Physics(PhysicsPreset::SpiralZoom),
    MotionKind::Physics(PhysicsPreset::OrbitMotion),
    MotionKind::Physics(PhysicsPreset::ZigzagDrift),
    MotionKind::Physics(PhysicsPreset::TumbleSettle),
    MotionKind::Basic(MotionPreset::PushOut),
    MotionKind::Basic(MotionPreset::PanLeft),
    MotionKind::Basic(MotionPreset::PanUp),
    MotionKind::Basic(MotionPreset::PanDown),
    MotionKind::Basic(MotionPreset::FadeOut),
    MotionKind::Basic(MotionPreset::RotateLeft),
    MotionKind::Basic(MotionPreset::RotateRight),
    MotionKind::Basic(MotionPreset::OpacityPulse),
];

#[derive(Clone)]
struct GeneratedMotion {
    preset: MotionKind,
    keys: Vec<ClipKey>,
    recipe: serde_json::Value,
}
impl PartialEq for GeneratedMotion {
    fn eq(&self, other: &Self) -> bool {
        self.preset == other.preset && self.keys == other.keys
    }
}

#[derive(Clone)]
struct GeneratedEffect {
    index: usize,
    entry: AppliedFilter,
}

/// This is only session state, not a project-format change. If an authored
/// edit changes the entry, it stops being owned by the bulk operation.
#[derive(Clone, Default)]
pub(super) struct BulkEffects(HashMap<(String, String), GeneratedEffect>);

impl BulkEffects {
    pub(super) fn clear(&mut self) {
        self.0.clear();
    }
}

#[derive(Clone, Default)]
pub(super) struct BulkTransitions(HashMap<(String, String), Transition>);

impl BulkTransitions {
    pub(super) fn clear(&mut self) {
        self.0.clear();
    }
}

/// Draw independently per target. If the complete assignment would repeat
/// and any target can vary, pick a random one of those targets and vary it.
fn random_assignment(
    options: &[(usize, Option<usize>)],
    mut draw: impl FnMut(usize) -> usize,
) -> Vec<usize> {
    let mut chosen: Vec<_> = options.iter().map(|&(count, _)| draw(count)).collect();
    if chosen
        .iter()
        .zip(options)
        .all(|(&next, &(_, old))| Some(next) == old)
    {
        let alternatives: Vec<_> = options
            .iter()
            .enumerate()
            .filter_map(|(index, &(count, _))| (count > 1).then_some(index))
            .collect();
        if !alternatives.is_empty() {
            let target = alternatives[draw(alternatives.len())];
            let old = chosen[target];
            let alternative = draw(options[target].0 - 1);
            chosen[target] = alternative + usize::from(alternative >= old);
        }
    }
    chosen
}

pub(super) fn fresh_draw() -> impl FnMut(usize) -> usize {
    let seed = RandomState::new();
    let mut index = 0_u64;
    move |count| {
        index += 1;
        (seed.hash_one(index) % count as u64) as usize
    }
}

fn picture(clip: &Clip) -> bool {
    matches!(clip.kind, ClipKind::Image | ClipKind::Video)
}

const FPS: f64 = 30.0;

#[derive(Clone, Copy)]
struct CutSpan {
    start: i64,
    end: i64,
}

impl CutSpan {
    fn overlaps(self, other: Self) -> bool {
        self.start < other.end && other.start < self.end
    }
}

fn frame(seconds: f64) -> i64 {
    (seconds * FPS).round_ties_even() as i64
}

/// The worker centers a native fade when the incoming clip has source
/// frames before the cut. A legacy transition starts on the cut itself.
fn transition_span(previous: &Clip, incoming: &Clip, duration: f64, native: bool) -> CutSpan {
    let cut = frame(incoming.start);
    let room = (frame(previous.start + previous.duration) - frame(previous.start))
        .min(frame(incoming.start + incoming.duration) - cut);
    if !native {
        return CutSpan {
            start: cut,
            end: cut + frame(duration),
        };
    }
    let length = duration.min(room as f64 / FPS);
    let mut head = length / 2.0;
    if incoming.kind == ClipKind::Video {
        head = head.min(incoming.source_start / incoming.speed);
    }
    if head < 0.5 / FPS {
        head = 0.0;
    }
    let start = (cut as f64 - head * FPS).round() as i64;
    CutSpan {
        start,
        end: start + (length * FPS).round() as i64,
    }
}

/// Match the worker's 30fps lane rounding and the native transition's
/// requirement to fit both sides of the seam.
fn transition_length(previous: &Clip, incoming: &Clip) -> Option<(f64, CutSpan)> {
    transition_length_with_default(previous, incoming, 0.9)
}

fn transition_length_with_default(
    previous: &Clip, incoming: &Clip, default_duration: f64,
) -> Option<(f64, CutSpan)> {
    let previous_end = previous.start + previous.duration;
    if (previous_end - incoming.start).abs() >= 0.5 / FPS
        || frame(previous_end) != frame(incoming.start)
    {
        return None;
    }
    let requested = incoming
        .transition_in
        .as_ref()
        .map_or(default_duration, |cut| cut.duration);
    let length = requested
        .max(2.0 / FPS)
        .min(previous.duration)
        .min(incoming.duration);
    let span = transition_span(previous, incoming, length, true);
    (span.end - span.start >= 2).then_some((length, span))
}

/// Stable, clip-specific physics controls: the saved keyframes remain the
/// source of truth, while each media item receives different motion energy.
fn motion_controls(clip_id: &str) -> PhysicsControls {
    let hash = clip_id.bytes().fold(0xcbf29ce484222325_u64, |value, byte| {
        (value ^ u64::from(byte)).wrapping_mul(0x100000001b3)
    });
    let unit = |shift| (hash.rotate_left(shift) % 101) as f64 / 100.0;
    PhysicsControls {
        strength: 0.85 + 0.30 * unit(7),
        duration: 0.75 + 0.25 * unit(19),
        speed: 0.80 + 0.45 * unit(31),
        intensity: 0.70 + 0.60 * unit(43),
    }
}

// Agent 4's Animations tab and Agent 3's transform tools share exactly
// the same type filter. Audio and title clips are never eligible.
fn requested_picture(clip: &Clip, images: bool, videos: bool) -> bool {
    chosen_media_type(clip, images, videos)
}

/// Vary random physics amplitude/timing independently per clip, while
/// retaining shared user control baselines and stable reroll recognition.
fn varied_physics_controls(base: PhysicsControls, clip_id: &str) -> PhysicsControls {
    let per_clip = motion_controls(clip_id);
    PhysicsControls {
        strength: (base.strength * per_clip.strength).clamp(0.1, 2.0),
        duration: (base.duration * per_clip.duration).clamp(0.1, 1.0),
        speed: (base.speed * per_clip.speed).clamp(0.25, 3.0),
        intensity: (base.intensity * per_clip.intensity).clamp(0.2, 2.0),
    }
}

fn chosen_media_type(clip: &Clip, images: bool, videos: bool) -> bool {
    match clip.kind {
        ClipKind::Image => images && !clip.extra.contains_key("canvasOwner"),
        ClipKind::Video => videos && !clip.extra.contains_key("canvasOwner"),
        _ => false,
    }
}

/// Clear only the visual chain of eligible picture media.
fn visual_effect_clear_patch(clip: &Clip, images: bool, videos: bool) -> Option<ClipPatch> {
    if !chosen_media_type(clip, images, videos) || clip.video_effects.is_empty() {
        return None;
    }
    Some(ClipPatch { video_effects: Some(Vec::new()), ..ClipPatch::default() })
}

/// Return at most one transform edit per clip. A manually animated property
/// is skipped independently; applying scale never overwrites animated X/Y.
/// Per-edit values. Omitted fields never overwrite the clip.
pub(super) use concat_api::native_production::ScopedAdjustment;

fn bulk_transform_command(
    clip: &Clip, mode: i32, scale: f64, x: f64, y: f64, rotation: f64,
) -> Option<Command> {
    let scale = (matches!(mode, 0 | 3)
        && !clip.is_keyed(KeyProperty::Scale)
        && (clip.scale - scale).abs() > 1e-9).then_some(scale);
    let offset_x = (matches!(mode, 1 | 3)
        && !clip.is_keyed(KeyProperty::OffsetX)
        && (clip.offset_x - x).abs() > 1e-9).then_some(x);
    let offset_y = (matches!(mode, 1 | 3)
        && !clip.is_keyed(KeyProperty::OffsetY)
        && (clip.offset_y - y).abs() > 1e-9).then_some(y);
    let rotation = (matches!(mode, 2 | 3) && !clip.is_keyed(KeyProperty::Rotation)
        && (clip.rotation - rotation).abs() > 1e-9).then_some(rotation);
    if scale.is_none() && offset_x.is_none() && offset_y.is_none() && rotation.is_none() {
        return None;
    }
    Some(Command::SetClipTransform {
        clip_id: clip.id.clone(),
        scale,
        offset_x,
        offset_y,
        rotation,
        stretch_x: None,
        stretch_y: None,
    })
}

fn motion_choices(
    clip: &Clip,
    frame: f64,
    generated: &[GeneratedMotion],
    permitted: &[MotionKind],
) -> Option<(Vec<GeneratedMotion>, Option<usize>)> {
    motion_choices_with_controls(clip, frame, generated, permitted, None, true)
}

fn motion_choices_with_controls(
    clip: &Clip,
    frame: f64,
    generated: &[GeneratedMotion],
    permitted: &[MotionKind],
    controls: Option<PhysicsControls>,
    auto_fit: bool,
) -> Option<(Vec<GeneratedMotion>, Option<usize>)> {
    let previous = generated
        .iter()
        .find(|motion| clip.keys.as_slice() == motion.keys.as_slice());
    let base = concat_project::motion_preset::preset_base(
        clip, generated.iter().map(|motion| motion.keys.as_slice()),
    )?;
    let choices: Vec<_> = MOTION_PRESETS
        .into_iter()
        .filter(|preset| permitted.contains(preset))
        .filter_map(|preset| {
            let (keys, recipe) = match preset {
                MotionKind::Basic(basic) => {
                    let mut c = controls.unwrap_or_default();
                    if auto_fit { c.duration=1.0; c.speed=1.0; }
                    (basic.keys_with(&base, frame, c.strength, c.duration, c.speed).ok()?.0, recipe(frame, c))
                }
                // Persist the actual per-clip controls, not the global settings.
                MotionKind::Physics(physics) => {
                    let mut c = controls.unwrap_or_else(|| motion_controls(&clip.id));
                    if auto_fit {c.duration=1.0;}
                    (physics.keys_with(&base, frame, c).ok()?.0, recipe(frame, c))
                }
                MotionKind::Canvas(preset) => {
                    let c = CanvasMotionControls::default();
                    (preset.keys(&base, frame, c).ok()?, recipe(frame, c))
                }
            };
            Some(GeneratedMotion { preset, keys, recipe })
        })
        .collect();
    let current =
        previous.and_then(|previous| choices.iter().position(|choice| choice == previous));
    (!choices.is_empty()).then_some((choices, current))
}


pub(super) use concat_api::native_production::gpu_effect_preset;
/// Recognize the previous random choice without treating its presence as an
/// application conflict. Updates address one effect type and retain the others.
fn effect_choices(
    clip: &Clip,
    saved: Option<&GeneratedEffect>,
    presets: &[AppliedFilter],
) -> Option<(Vec<AppliedFilter>, Option<usize>, Option<usize>)> {
    let managed = saved.filter(|held| clip.video_effects.get(held.index) == Some(&held.entry));
    let managed_index = managed.map(|held| held.index);
    // Explicit application updates the addressed type; its earlier presence
    // is not a conflict. Other effect types stay in the stack.
    let choices:Vec<_>=presets.to_vec();
    let old = managed.and_then(|held| {
        choices.iter().position(|choice| choice.id == held.entry.id)
    });
    (!choices.is_empty()).then_some((choices, old, managed_index))
}


// Applying and clearing share the same protection for animated grading values.
fn color_grade_is_protected(clip: &Clip) -> bool {
    let adjustments: Vec<_> = clip.video_effects.iter()
        .filter(|entry| entry.id == "concat.adjust")
        .collect();
    if adjustments.len() > 1 {
        return true;
    }
    let adjustment_keyframed = adjustments.first().is_some_and(|entry| {
        COLOR_GRADE_ADJUSTMENT_KEYS.iter().any(|key| {
            let prefix = format!("{key}.");
            entry.keys.iter().any(|(held, keys)|
                !keys.is_empty() && (held.as_str() == *key || held.starts_with(&prefix))
            )
        })
    });
    let lut_keyframed = clip.video_effects.iter()
        .filter(|entry| concat_effects::cinematic_luts::contains(&entry.id))
        .any(|entry| entry.keys.iter().any(|(held, keys)|
            !keys.is_empty() && (held.as_str() == "intensity" || held.starts_with("intensity."))
        ));
    adjustment_keyframed || lut_keyframed
}

fn color_grade_spec(
    id: &str,
) -> Option<(&'static str, &'static str, f64, &'static [(&'static str, f64)])> {
    Some(match id {
        "cinematic" => (
            "Cinematic",
            "concat.lut-teal-orange",
            55.0,
            &[("contrast", 18.0), ("saturation", 8.0), ("highlights", -12.0),
              ("shadows", 8.0), ("sharpen", 8.0), ("vignette", 6.0)],
        ),
        "sports-vibrant" => (
            "Sports Vibrant",
            "concat.lut-arctic-blue",
            20.0,
            &[("contrast", 12.0), ("saturation", 18.0), ("highlights", -8.0),
              ("sharpen", 14.0)],
        ),
        "dark-documentary" => (
            "Dark Documentary",
            "concat.lut-dark-cinema",
            60.0,
            &[("exposure", -0.2), ("contrast", 22.0), ("highlights", -12.0),
              ("shadows", -10.0), ("vignette", 12.0)],
        ),
        "natural-hd" => (
            "Natural HD",
            "concat.lut-soft-cinema",
            15.0,
            &[("contrast", 5.0), ("saturation", 4.0), ("sharpen", 8.0)],
        ),
        _ => return None,
    })
}

#[cfg(test)]
mod color_grade_preset_tests {
    use super::{color_grade_spec, COLOR_GRADE_ADJUSTMENT_KEYS, COLOR_GRADE_CATALOGUE};

    #[test]
    fn curated_presets_reference_supported_luts_and_bounded_adjustments() {
        for &(id, _, _, art_id) in COLOR_GRADE_CATALOGUE {
            let (_, lut, intensity, settings) = color_grade_spec(id).expect("catalogue preset exists");
            assert_eq!(art_id, lut, "{id}: preview LUT and applied LUT must match");
            assert!(concat_effects::cinematic_luts::contains(lut));
            assert!((0.0..=100.0).contains(&intensity));
            assert!(!settings.is_empty());
            for &(key, value) in settings {
                let (minimum, maximum) = match key {
                    "exposure" => (-3.0, 3.0),
                    "sharpen" | "vignette" | "fade" => (0.0, 100.0),
                    _ => (-100.0, 100.0),
                };
                assert!((minimum..=maximum).contains(&value), "{id}: {key}={value}");
                assert!(COLOR_GRADE_ADJUSTMENT_KEYS.contains(&key), "{id}: untracked key {key}");
            }
        }
        assert!(color_grade_spec("unknown").is_none());
    }
}

impl Studio {
    /// All LUT application modes share one atomic native project edit.
    pub fn apply_cinematic_lut(&mut self, id: &str, mode: i32, intensity: f64, images: bool, videos: bool, selected_only: bool) {
        use concat_effects::cinematic_luts::{contains, IDS};
        if !images && !videos { self.notify("Choose Images or Video Clips first.", true); return; }
        if !intensity.is_finite() || !(0.0..=100.0).contains(&intensity) || !(0..=3).contains(&mode) {
            self.notify("Invalid LUT settings.", true); return;
        }
        if mode == 0 && !contains(id) { self.notify("Choose a cinematic LUT first.", true); return; }
        let pool: Vec<&str> = IDS.iter().copied().filter(|preset|
            mode != 2 || self.prefs.favourites.iter().any(|saved| saved.as_str() == *preset)).collect();
        if (mode == 1 || mode == 2) && pool.is_empty() { self.notify("No eligible favorite LUTs.", true); return; }
        self.flush_commit();
        let selected: HashSet<_> = self.selection.iter().cloned().collect();
        if selected_only && selected.is_empty() { self.notify("Select timeline media first.", true); return; }
        let timeline = self.timeline();
        let tracks: HashSet<_> = timeline.tracks.iter().filter(|track| track.visible && !self.locked(&track.id)).map(|track| track.id.as_str()).collect();
        let mut draw = fresh_draw();
        let commands: Vec<_> = timeline.clips.iter().filter(|clip|
            self.bulk_visible_child(clip) && chosen_media_type(clip, images, videos)
                && tracks.contains(clip.track_id.as_str()) && (!selected_only || selected.contains(&clip.id))
        ).filter_map(|clip| {
            let mut chain = clip.video_effects.clone();
            if mode == 3 { chain.retain(|entry| !contains(&entry.id)); }
            else {
                let chosen = if mode == 0 { id } else { pool[draw(pool.len())] };
                let mut entry = AppliedFilter::new(chosen);
                entry.params.insert("intensity".into(), intensity);
                concat_project::model::upsert_effect(&mut chain, entry);
            }
            (chain != clip.video_effects).then(|| Command::UpdateClip {
                clip_id: clip.id.clone(), patch: ClipPatch { video_effects: Some(chain), ..ClipPatch::default() }
            })
        }).collect();
        if commands.is_empty() { self.notify("No eligible LUT changes.", false); return; }
        self.apply(Command::Batch { commands });
    }

    /// Apply one curated grade to eligible picture clips in a single undoable
    /// project edit. Existing non-LUT effects stay in their original chains.
    pub fn apply_color_grading_preset(
        &mut self,
        preset_id: &str,
        intensity: f64,
        images: bool,
        videos: bool,
        selected_only: bool,
    ) {
        let Some((name, lut_id, lut_strength, settings)) = color_grade_spec(preset_id) else {
            self.notify("Choose a color grading preset first.", true);
            return;
        };
        if !images && !videos {
            self.notify("Choose Images or Video Clips first.", true);
            return;
        }
        if !intensity.is_finite() || !(0.0..=100.0).contains(&intensity) {
            self.notify("Color grading intensity must be between 0 and 100.", true);
            return;
        }
        if !concat_effects::cinematic_luts::contains(lut_id) {
            self.notify("The selected color grading LUT is unavailable.", true);
            return;
        }

        self.flush_commit();
        let selected: HashSet<_> = self.selection.iter().cloned().collect();
        if selected_only && selected.is_empty() {
            self.notify("Select timeline media first.", true);
            return;
        }
        let factor = intensity / 100.0;
        let (commands, problem) = {
            let timeline = self.timeline();
            let tracks: HashSet<_> = timeline.tracks.iter()
                .filter(|track| track.visible && !self.locked(&track.id))
                .map(|track| track.id.as_str())
                .collect();
            let eligible: Vec<_> = timeline.clips.iter().filter(|clip|
                self.bulk_visible_child(clip)
                    && chosen_media_type(clip, images, videos)
                    && tracks.contains(clip.track_id.as_str())
                    && (!selected_only || selected.contains(&clip.id))
            ).collect();

            if eligible.is_empty() {
                (Vec::new(), Some("No eligible image/video clips in this scope."))
            } else if eligible.iter().any(|clip| color_grade_is_protected(clip)) {
                (Vec::new(), Some("A target clip has keyframed color adjustments or LUT intensity. The preset was not applied to avoid overwriting those keyframes."))
            } else {
                let commands = eligible.into_iter().filter_map(|clip| {
                    let mut chain = clip.video_effects.clone();
                    // A new preset replaces earlier cinematic LUTs, but keeps
                    // unrelated visual effects and the other adjustment knobs.
                    chain.retain(|entry| !concat_effects::cinematic_luts::contains(&entry.id));
                    let mut adjustment = chain.iter()
                        .find(|entry| entry.id == "concat.adjust")
                        .cloned()
                        .unwrap_or_else(|| AppliedFilter::new("concat.adjust"));
                    for key in COLOR_GRADE_ADJUSTMENT_KEYS {
                        adjustment.params.insert((*key).to_owned(), 0.0);
                    }
                    for &(key, value) in settings {
                        adjustment.params.insert(key.to_owned(), value * factor);
                    }
                    adjustment.enabled = true;
                    concat_project::model::upsert_effect(&mut chain, adjustment);

                    let mut lut = AppliedFilter::new(lut_id);
                    lut.params.insert("intensity".into(), lut_strength * factor);
                    concat_project::model::upsert_effect(&mut chain, lut);

                    (chain != clip.video_effects).then(|| Command::UpdateClip {
                        clip_id: clip.id.clone(),
                        patch: ClipPatch { video_effects: Some(chain), ..ClipPatch::default() },
                    })
                }).collect::<Vec<_>>();
                (commands, None)
            }
        };
        if let Some(message) = problem {
            self.notify(message, true);
            return;
        }
        if commands.is_empty() {
            self.notify("This color grading preset is already applied in the selected scope.", false);
            return;
        }
        let changed = commands.len();
        self.apply(Command::Batch { commands });
        self.notify(&format!("Applied {name} color grading to {changed} clips."), false);
    }

    /// None's two explicit scopes share Apply's eligibility and one-step Undo.
    pub fn clear_color_grading(&mut self, images: bool, videos: bool, selected_only: bool) {
        if !images && !videos {
            self.notify("Choose Images or Video Clips first.", true);
            return;
        }
        self.flush_commit();
        let selected: HashSet<_> = self.selection.iter().cloned().collect();
        if selected_only && selected.is_empty() {
            self.notify("Select timeline media first.", true);
            return;
        }
        let (commands, protected) = {
            let timeline = self.timeline();
            let tracks: HashSet<_> = timeline.tracks.iter()
                .filter(|track| track.visible && !self.locked(&track.id))
                .map(|track| track.id.as_str()).collect();
            let eligible: Vec<_> = timeline.clips.iter().filter(|clip|
                self.bulk_visible_child(clip) && chosen_media_type(clip, images, videos)
                    && tracks.contains(clip.track_id.as_str())
                    && (!selected_only || selected.contains(&clip.id))
            ).collect();
            if eligible.iter().any(|clip| color_grade_is_protected(clip)) {
                (Vec::new(), true)
            } else {
                let commands = eligible.into_iter().filter_map(|clip| {
                    let mut chain = clip.video_effects.clone();
                    chain.retain(|entry| !concat_effects::cinematic_luts::contains(&entry.id));
                    for entry in chain.iter_mut().filter(|entry| entry.id == "concat.adjust") {
                        for key in COLOR_GRADE_ADJUSTMENT_KEYS {
                            entry.params.remove(*key);
                        }
                    }
                    (chain != clip.video_effects).then(|| Command::UpdateClip {
                        clip_id: clip.id.clone(),
                        patch: ClipPatch { video_effects: Some(chain), ..ClipPatch::default() },
                    })
                }).collect::<Vec<_>>();
                (commands, false)
            }
        };
        if protected {
            self.notify("A target clip has keyframed color values or multiple adjustment layers. Color grading was not cleared.", true);
            return;
        }
        if commands.is_empty() {
            self.notify("No eligible color grading changes in this scope.", false);
            return;
        }
        let changed = commands.len();
        self.apply(Command::Batch { commands });
        self.notify(&format!("Cleared color grading from {changed} clips."), false);
    }

    fn gpu_picture_media(&self) -> HashSet<&str> {
        self.project()
            .media
            .iter()
            .filter(|item| {
                !item.placeholder
                    && (item.kind != concat_project::model::MediaKind::Image
                        || Path::new(&item.path)
                            .extension()
                            .and_then(|ext| ext.to_str())
                            .is_some_and(|ext| {
                                ext.eq_ignore_ascii_case("jpg") || ext.eq_ignore_ascii_case("jpeg") || ext.eq_ignore_ascii_case("png")
                            }))
            })
            .map(|item| item.id.as_str())
            .collect()
    }

    fn gpu_bulk_ready(&mut self) -> bool {
        self.flush_commit();
        if self.timeline().video != VideoSettings::default() {
            self.notify(&t("studio.randomGpuFormat"), true);
            return false;
        }
        true
    }


    fn has_selected_parent_surface(&self)->bool{
        (self.compound_edit_scope.is_some()&&!self.selection.is_empty())
            ||self.selected_parent_id().is_some()||self.selected_parent_transition().is_some()
            ||self.selection.iter().filter_map(|id|self.clip(id)).any(|clip|
                self.scoped_collapsed(clip).is_some()
                    ||concat_project::drag_edit::group_of(clip).is_some()
                    ||!concat_project::drag_edit::group_ancestors(clip).is_empty())
    }

    fn scoped_parent_transition_boundaries(&self,images:bool,videos:bool)->Vec<concat_project::compound::ParentTransitionBoundary>{
        let Ok(hierarchy)=concat_project::compound::nodes(self.timeline())else{return Vec::new();};
        let locked_tracks=self.timeline().tracks.iter().filter(|track|self.locked(&track.id))
            .map(|track|track.id.clone()).collect::<Vec<_>>();
        concat_project::compound::parent_transition_boundaries(self.timeline()).unwrap_or_default()
            .into_iter().filter_map(|boundary|{
                if boundary.scope_id.is_none()
                    && !hierarchy.contains_key(&boundary.outgoing_id)
                    && !hierarchy.contains_key(&boundary.incoming_id){return None;}
                if !self.parent_surface_visible_in_scope(&boundary.outgoing_id)
                    ||!self.parent_surface_visible_in_scope(&boundary.incoming_id){return None;}
                let incoming=concat_project::compound::parent_surface(self.timeline(),&boundary.incoming_id).ok()?;
                if !incoming.member_ids.iter().filter_map(|member|self.clip(member))
                    .any(|clip|clip.kind.is_visual()&&chosen_media_type(clip,images,videos)){return None;}
                concat_project::compound::parent_transition_boundary(
                    self.timeline(),boundary.scope_id.as_deref(),&boundary.outgoing_id,&boundary.incoming_id,&locked_tracks
                ).ok()
            }).collect()
    }

    /// Resolve a parent-owned boundary from the surfaces visible in the
    /// current view, including clip-to-clip seams inside an edited compound.
    fn selected_parent_transition_boundary(&self)->Option<concat_project::compound::ParentTransitionBoundary>{
        let hierarchy=concat_project::compound::nodes(self.timeline()).ok()?;
        let boundaries=concat_project::compound::parent_transition_boundaries(self.timeline()).ok()?;
        let visible=|boundary:&concat_project::compound::ParentTransitionBoundary|{
            (boundary.scope_id.is_some()||hierarchy.contains_key(&boundary.outgoing_id)||hierarchy.contains_key(&boundary.incoming_id))
                &&self.parent_surface_visible_in_scope(&boundary.outgoing_id)
                &&self.parent_surface_visible_in_scope(&boundary.incoming_id)
        };
        if let Some(record)=self.selected_parent_transition(){
            return boundaries.into_iter().find(|boundary|
                boundary.scope_id==record.scope_id&&boundary.outgoing_id==record.outgoing_id
                    &&boundary.incoming_id==record.incoming_id&&visible(boundary));
        }
        let selected_parent=self.selected_parent_id();
        let surfaces:HashSet<String>=self.selection.iter().filter_map(|id|self.clip(id))
            .map(|clip|self.scoped_collapsed(clip).unwrap_or(clip.id.as_str()).to_owned())
            .collect();
        if surfaces.len()==2{
            return boundaries.into_iter().find(|boundary|
                surfaces.contains(&boundary.outgoing_id)&&surfaces.contains(&boundary.incoming_id)&&visible(boundary));
        }
        let incoming=selected_parent.or_else(||self.sole_selection())?;
        if let Some(record)=self.parent_transition_for_surface(&incoming){
            return boundaries.into_iter().find(|boundary|
                boundary.scope_id==record.scope_id&&boundary.outgoing_id==record.outgoing_id
                    &&boundary.incoming_id==record.incoming_id&&visible(boundary));
        }
        boundaries.into_iter().find(|boundary|boundary.incoming_id==incoming&&visible(boundary))
    }

    /// A seam belongs to its incoming (second) picture, regardless of the
    /// outgoing picture's type. Never expose companion/hidden/locked tracks.
    fn scoped_transition_pairs(&self, images: bool, videos: bool, selected_only: bool) -> Vec<(Clip, Clip)> {
        if !images && !videos { return Vec::new(); }
        let selected: HashSet<&str> = self.selection.iter().map(String::as_str)
            .chain(self.transition_selected.as_deref()).collect();
        let frame = self.frame_seconds();
        let mut result = Vec::new();
        for track in &self.timeline().tracks {
            if !track.visible || self.locked(&track.id) { continue; }
            let mut lane: Vec<&Clip> = self.timeline().clips.iter()
                .filter(|clip|clip.track_id==track.id&&self.scoped_clip(clip)&&self.scoped_collapsed(clip).is_none())
                .map(|clip|clip.as_ref()).collect();
            lane.sort_by(|a, b| a.start.total_cmp(&b.start).then_with(|| a.id.cmp(&b.id)));
            for pair in lane.windows(2) {
                let (previous, incoming) = (pair[0], pair[1]);
                if !picture(previous)
                    || !chosen_media_type(previous, true, true)
                    || !chosen_media_type(incoming, images, videos)
                    || (previous.start + previous.duration - incoming.start).abs() >= frame / 2.0
                    || (selected_only && !selected.contains(incoming.id.as_str()))
                {
                    continue;
                }
                result.push(((*previous).clone(), (*incoming).clone()));
            }
        }
        result
    }

    /// Explicit application replaces only eligible incoming cuts, in one
    /// Undo step. Clicking a catalogue card never calls this method.
    pub fn apply_transition_scoped(&mut self, id: &str, images: bool, videos: bool, selected_only: bool) {
        let intensity = self.transition_draft_intensity;
        self.apply_transition_scoped_with_controls(id, images, videos, selected_only, intensity, &Default::default());
    }

    pub(super) fn apply_transition_scoped_with_controls(&mut self, id: &str, images: bool, videos: bool, selected_only: bool,
        intensity: Option<f64>, params: &std::collections::BTreeMap<String,f64>) {
        if !images && !videos { self.notify("Choose Images or Video Clips first.", true); return; }
        if id.is_empty() || id == "__none_transition__" {
            self.notify("Choose a transition preset to apply.", true);
            return;
        }
        if cfg!(windows) && !gpu_catalogue_has("transitions", id) {
            self.notify(&t("studio.unsupportedGpuControl"), true);
            return;
        }
        // Until non-default format parity is verified, decline instead of
        // generating cuts with the worker's hard-coded 30fps assumptions.
        if !self.gpu_bulk_ready() { return; }
        if selected_only && self.selection.is_empty() && self.transition_selected.is_none() {
            self.notify("Select incoming clips or a transition seam first.", true);
            return;
        }
        if selected_only {
            let parent_context=self.has_selected_parent_surface();
            if let Some(boundary)=self.selected_parent_transition_boundary(){
                let hierarchy=concat_project::compound::nodes(self.timeline()).unwrap_or_default();
                let incoming_members=hierarchy.get(&boundary.incoming_id).map(|node|node.member_ids.clone())
                    .unwrap_or_else(||vec![boundary.incoming_id.clone()]);
                if !incoming_members.iter().filter_map(|member|self.clip(member))
                    .any(|clip|clip.kind.is_visual()&&chosen_media_type(clip,images,videos)){
                    self.notify("The incoming parent surface does not match the selected media filter.",true);
                    return;
                }
                let Some(duration)=self.parent_transition_duration(
                    boundary.scope_id.as_deref(),&boundary.outgoing_id,&boundary.incoming_id,self.transition_draft_duration
                ) else {
                    self.notify("The parent transition does not fit its visible parent window.",true);
                    return;
                };
                let transition = legacy_bulk_transition(id, duration, intensity, params.clone());
                let locked_tracks=self.timeline().tracks.iter().filter(|track|!track.visible||self.locked(&track.id))
                    .map(|track|track.id.clone()).collect();
                let command = bulk_parent_transition_command(
                    boundary.scope_id.clone(),
                    boundary.outgoing_id.clone(),
                    boundary.incoming_id.clone(),
                    transition,
                    locked_tracks,
                );
                self.flush_commit();
                let previous_selection=std::mem::take(&mut self.selection);
                let previous_transition=self.transition_selected.clone();
                self.transition_selected=Some(boundary.incoming_id.clone());
                let before=self.revision;
                self.apply(command);
                if self.revision!=before{
                    self.notify("Apply Transition: 1 applied, 0 skipped, 0 unchanged.",false);
                }else{
                    self.selection=previous_selection;
                    self.transition_selected=previous_transition;
                }
                return;
            }else if parent_context{
                self.notify("Select an incoming parent boundary on the same track.",true);
                return;
            }
        }
        let pairs = self.scoped_transition_pairs(images, videos, selected_only);
        let media: HashSet<String> = self.gpu_picture_media().into_iter().map(str::to_owned).collect();
        let occupied: Vec<(String, CutSpan, bool)> = self.timeline().clips.iter().filter_map(|clip| {
            let transition = clip.transition_in.as_ref()?;
            let previous = self.outgoing_of(clip)?;
            let native = transition.id.starts_with("concat.");
            Some((clip.id.clone(), transition_span(previous, clip, transition.duration, native), native))
        }).collect();
        let mut pending: Vec<(String, CutSpan, bool)> = Vec::new();
        let mut commands = Vec::new();
        let mut skipped = 0usize;
        let mut unchanged = 0usize;
        for (previous, incoming) in &pairs {
            if !media.contains(&previous.media_id) || !media.contains(&incoming.media_id) {
                skipped += 1;
                continue;
            }
            let available_frames = (previous.duration.min(incoming.duration) * FPS).floor() as i64;
            if available_frames < 3 { skipped += 1; continue; }
            let wanted_frames = (self.transition_draft_duration * FPS).round().max(3.0) as i64;
            let duration = wanted_frames.min(available_frames) as f64 / FPS;
            let native = id.starts_with("concat.");
            let span = transition_span(previous, incoming, duration, native);
            if span.end - span.start < 3
                || occupied.iter().any(|(other, old, other_native)| {
                    other != &incoming.id && (native || *other_native) && span.overlaps(*old)
                })
                || pending.iter().any(|(_, other, other_native)| {
                    (native || *other_native) && span.overlaps(*other)
                })
            {
                skipped += 1;
                continue;
            }
            let transition = legacy_bulk_transition(id, duration, intensity, params.clone());
            if incoming.transition_in.as_ref() == Some(&transition) {
                unchanged += 1;
                // Even a visually identical explicit Apply transfers authorship
                // from Random to Manual so a later reroll cannot overwrite it.
                if !incoming.extra.contains_key("concatRandomTransition") {
                    continue;
                }
            }
            commands.push(bulk_clip_transition_command(
                incoming.id.clone(),
                transition,
                false,
            ));
            pending.push((incoming.id.clone(), span, native));
        }
        if !selected_only {
            let existing=concat_project::compound::parent_transitions(self.timeline()).unwrap_or_default();
            for boundary in self.scoped_parent_transition_boundaries(images,videos) {
                let Some(duration)=self.parent_transition_duration(
                    boundary.scope_id.as_deref(),&boundary.outgoing_id,&boundary.incoming_id,self.transition_draft_duration
                ) else { skipped+=1; continue; };
                let transition = legacy_bulk_transition(id, duration, intensity, params.clone());
                if existing.get(&boundary.incoming_id).is_some_and(|record|
                    record.scope_id==boundary.scope_id&&record.outgoing_id==boundary.outgoing_id
                        &&record.transition==transition){
                    unchanged+=1;
                    continue;
                }
                let locked_tracks=self.timeline().tracks.iter().filter(|track|!track.visible||self.locked(&track.id))
                    .map(|track|track.id.clone()).collect();
                commands.push(bulk_parent_transition_command(
                    boundary.scope_id,
                    boundary.outgoing_id,
                    boundary.incoming_id,
                    transition,
                    locked_tracks,
                ));
            }
        }
        let count = commands.len();
        if count == 0 {
            self.notify(&format!("Apply Transition: 0 applied, {skipped} skipped, {unchanged} unchanged."), false);
            return;
        }
        let before = self.revision;
        self.apply(Command::Batch { commands });
        if self.revision != before {
            let timeline = self.timeline().id.clone();
            for (clip_id, _, _) in pending {
                self.bulk_transitions.0.remove(&(timeline.clone(), clip_id));
            }
            self.notify(&format!("Apply Transition: {count} applied, {skipped} skipped, {unchanged} unchanged."), false);
        }
    }

    /// None mode's two explicit scopes never consult the Apply scope dropdown.
    /// Both manual and generated transitions are cleared, with one batch Undo.
    pub fn clear_transitions_scoped(&mut self, selected_only: bool, images: bool, videos: bool) {
        if !images && !videos { self.notify("Choose Images or Video Clips first.", true); return; }
        if selected_only && self.selection.is_empty() && self.transition_selected.is_none() {
            self.notify("Select incoming clips or a transition seam first.", true);
            return;
        }
        if selected_only{
            let parent_context=self.has_selected_parent_surface();
            if let Some(boundary)=self.selected_parent_transition_boundary(){
                let record=concat_project::compound::parent_transition(self.timeline(),&boundary.incoming_id)
                    .filter(|record|record.scope_id==boundary.scope_id&&record.outgoing_id==boundary.outgoing_id);
                if let Some(record)=record{
                    let hierarchy=concat_project::compound::nodes(self.timeline()).unwrap_or_default();
                    let incoming_members=hierarchy.get(&boundary.incoming_id).map(|node|node.member_ids.clone())
                        .unwrap_or_else(||vec![boundary.incoming_id.clone()]);
                    if !incoming_members.iter().filter_map(|member|self.clip(member))
                        .any(|clip|clip.kind.is_visual()&&chosen_media_type(clip,images,videos)){
                        self.notify("The incoming parent surface does not match the selected media filter.",false);
                        return;
                    }
                    self.flush_commit();
                    let previous_selection=std::mem::take(&mut self.selection);
                    let previous_transition=self.transition_selected.take();
                    let before=self.revision;
                    self.apply_parent_transition(record,None);
                    if self.revision!=before{
                        self.notify("Clear Transitions: 1 removed, 0 unchanged.",false);
                    }else{
                        self.selection=previous_selection;
                        self.transition_selected=previous_transition;
                    }
                    return;
                }else if parent_context{
                    self.notify("No parent transition exists on the selected boundary.",false);
                    return;
                }
            }else if parent_context{
                self.notify("Select an incoming parent boundary on the same track.",true);
                return;
            }
        }
        self.flush_commit();
        // Clearing metadata must also reach clips whose former neighbor is gone.
        let selected: HashSet<&str> = self.selection.iter().map(String::as_str)
            .chain(self.transition_selected.as_deref()).collect();
        let mut ids = Vec::new();
        let mut unchanged = 0usize;
        let parent_records=if selected_only{Vec::new()}else{
            let records=concat_project::compound::parent_transitions(self.timeline()).unwrap_or_default();
            self.scoped_parent_transition_boundaries(images,videos).into_iter().filter_map(|boundary|
                records.get(&boundary.incoming_id).filter(|record|
                    record.scope_id==boundary.scope_id&&record.outgoing_id==boundary.outgoing_id).cloned()
            ).collect::<Vec<_>>()
        };
        for incoming in &self.timeline().clips {
            if !chosen_media_type(incoming, images, videos)
                || self.locked(&incoming.track_id)
                || self.timeline().track(&incoming.track_id).is_none_or(|t| !t.visible)
                || (selected_only && !selected.contains(incoming.id.as_str())) { continue; }
            if incoming.transition_in.is_some() { ids.push(incoming.id.clone()); }
            else { unchanged += 1; }
        }
        let mut commands:Vec<Command>=ids.iter().map(|id|Command::UpdateClip{
            clip_id:id.clone(),
            patch:ClipPatch{transition_in:Some(None),random_transition_signature:Some(None),..ClipPatch::default()},
        }).collect();
        let locked_tracks=self.timeline().tracks.iter().filter(|track|!track.visible||self.locked(&track.id))
            .map(|track|track.id.clone()).collect::<Vec<_>>();
        for record in &parent_records{
            commands.push(Command::SetParentTransition{
                scope_id:record.scope_id.clone(),
                outgoing_id:record.outgoing_id.clone(),
                incoming_id:record.incoming_id.clone(),
                transition:None,
                locked_tracks:locked_tracks.clone(),
            });
        }
        let removed=ids.len()+parent_records.len();
        if commands.is_empty(){
            self.notify(&format!("Clear Transitions: 0 removed, {unchanged} unchanged."),false);
            return;
        }
        let before=self.revision;
        self.apply(Command::Batch{commands});
        if self.revision!=before{
            let timeline=self.timeline().id.clone();
            for id in &ids{self.bulk_transitions.0.remove(&(timeline.clone(),id.clone()));}
            if self.transition_selected.as_ref().is_some_and(|id|
                ids.contains(id)||parent_records.iter().any(|record|record.incoming_id==*id)){
                self.transition_selected=None;
            }
            self.notify(&format!("Clear Transitions: {removed} removed, {unchanged} unchanged."),false);
        }
    }

    /// Random choices obey the SAME selected/whole scope and incoming-type
    /// check as explicit Apply/Clear. Manual or edited transitions are kept.
    pub fn apply_random_gpu_transitions(
        &mut self, images: bool, videos: bool, selected_only: bool, favourites_only: bool
    ) {
        if !images && !videos { self.notify("Choose Images or Video Clips first.", true); return; }
        if selected_only && self.selection.is_empty() && self.transition_selected.is_none() {
            self.notify("Select incoming clips or a transition seam first.", true);
            return;
        }
        if !self.gpu_bulk_ready() { return; }
        let presets: Vec<_> = Catalogue::builtin()
            .of_kind(PackageKind::Transition)
            .map(|package| package.id())
            .filter(|id| gpu_catalogue_has("transitions", id))
            .filter(|id| !favourites_only || self.prefs.favourites.iter().any(|star| star == id))
            .collect();
        if presets.is_empty() {
            self.notify(if favourites_only {
                "Star at least one GPU-compatible transition first."
            } else {
                "No compatible GPU transitions are available."
            }, true);
            return;
        }
        if selected_only&&(self.has_selected_parent_surface()||self.selected_parent_transition_boundary().is_some()){
            if self.selected_parent_transition_boundary().is_some(){
                let index=fresh_draw()(presets.len());
                self.apply_transition_scoped(presets[index],images,videos,true);
            }else{
                self.notify("Select an incoming parent boundary on the same track.",true);
            }
            return;
        }
        let media: HashSet<String> = self.gpu_picture_media().into_iter().map(str::to_owned).collect();
        let timeline_id = self.timeline().id.clone();
        let pairs = self.scoped_transition_pairs(images, videos, selected_only);
        let occupied: Vec<(String, CutSpan, bool)> = self.timeline().clips.iter().filter_map(|clip| {
            let transition = clip.transition_in.as_ref()?;
            let previous = self.outgoing_of(clip)?;
            let native = transition.id.starts_with("concat.");
            Some((clip.id.clone(), transition_span(previous, clip, transition.duration, native), native))
        }).collect();
        let mut plans: Vec<(&Clip, f64, Option<usize>, CutSpan)> = Vec::new();
        let mut skipped = 0usize;
        for (previous, incoming) in &pairs {
            if !media.contains(&previous.media_id) || !media.contains(&incoming.media_id) {
                skipped += 1;
                continue;
            }
            let existing = incoming.transition_in.as_ref();
            let target = (timeline_id.clone(), incoming.id.clone());
            let saved_signature: Option<Transition> = incoming.extra
                .get("concatRandomTransition")
                .and_then(|value| serde_json::from_value(value.clone()).ok());
            let old = existing
                .filter(|cut| self.bulk_transitions.0.get(&target) == Some(*cut)
                    || saved_signature.as_ref() == Some(*cut))
                .and_then(|cut| presets.iter().position(|id| *id == cut.id));
            // Never overwrite a manually applied/edited cut (including after reopen).
            if existing.is_some() && old.is_none() { skipped += 1; continue; }
            let available_frames = (previous.duration.min(incoming.duration) * FPS).floor() as i64;
            if available_frames < 3 { skipped += 1; continue; }
            let wanted_frames = (self.transition_draft_duration * FPS).round().max(3.0) as i64;
            let duration = wanted_frames.min(available_frames) as f64 / FPS;
            let span = transition_span(previous, incoming, duration, true);
            if span.end - span.start < 3
                || occupied.iter().any(|(other, old_span, _)| {
                    other != &incoming.id && span.overlaps(*old_span)
                })
                || plans.iter().any(|(_, _, _, other_span)| span.overlaps(*other_span))
            {
                skipped += 1;
                continue;
            }
            plans.push((incoming, duration, old, span));
        }
        if plans.is_empty() {
            self.notify(&format!("Random transitions: 0 applied, {skipped} skipped."), false);
            return;
        }
        let options: Vec<_> = plans.iter().map(|plan| (presets.len(), plan.2)).collect();
        let mut generated = Vec::new();
        let mut unchanged = 0usize;
        let commands: Vec<_> = plans.into_iter()
            .zip(random_assignment(&options, fresh_draw()))
            .filter_map(|((clip, duration, old, _), chosen)| {
                if old == Some(chosen) { unchanged += 1; return None; }
                let transition = legacy_bulk_transition(
                    presets[chosen], duration, self.transition_draft_intensity, Default::default(),
                );
                generated.push(((timeline_id.clone(), clip.id.clone()), transition.clone()));
                Some(bulk_clip_transition_command(
                    clip.id.clone(),
                    transition,
                    true,
                ))
            })
            .collect();
        if commands.is_empty() {
            self.notify(&format!("Random transitions: 0 applied, {skipped} skipped, {unchanged} unchanged."), false);
            return;
        }
        let count = commands.len();
        let revision = self.revision;
        self.apply(Command::Batch { commands });
        if self.revision != revision {
            for (target, transition) in generated { self.bulk_transitions.0.insert(target, transition); }
            self.notify(&format!("Random transitions: {count} applied, {skipped} skipped, {unchanged} unchanged."), false);
        }
    }

    // Native production has explicit clip IDs; interactive bulk editing must
    // never infer hidden children from a collapsed parent selection.
    fn bulk_visible_child(&self, clip: &Clip) -> bool {
        self.production_transaction || (self.scoped_clip(clip) && self.scoped_collapsed(clip).is_none())
    }

    /// Explicit None actions clear manual and generated visual effects in one Undo.
    /// The button selects scope; the shared Apply scope dropdown is not consulted.
    pub fn clear_visual_effects_scoped(&mut self, selected_only: bool, images: bool, videos: bool) {
        if selected_only&&!self.production_transaction&&self.selected_parent_id().is_some(){
            if !images&&!videos{return;}
            self.flush_commit();
            let Some((id,mut clip))=self.parent_inspector_clip()else{return;};
            if !clip.video_effects.is_empty(){clip.video_effects.clear();self.stage_parent_clip(id,clip);self.flush_commit();}
            return;
        }
        if !images && !videos {
            self.notify("Choose Images or Video Clips first.", true);
            return;
        }
        if selected_only && self.selection.is_empty() {
            self.notify("Select timeline media before clearing effects.", true);
            return;
        }
        self.flush_commit();
        let selected: HashSet<_> = self.selection.iter().cloned().collect();
        let timeline = self.timeline();
        let timeline_id = timeline.id.clone();
        let tracks: HashSet<_> = timeline.tracks.iter()
            .filter(|track| track.visible && !self.locked(&track.id))
            .map(|track| track.id.as_str()).collect();
        let changes: Vec<_> = timeline.clips.iter()
            .filter(|clip| self.bulk_visible_child(clip) && tracks.contains(clip.track_id.as_str())
                && (!selected_only || selected.contains(&clip.id)))
            .filter_map(|clip| visual_effect_clear_patch(clip, images, videos)
                .map(|patch| (clip.id.clone(), patch)))
            .collect();
        if changes.is_empty() {
            self.notify("No eligible visual effects to clear.", false);
            return;
        }
        let ids: Vec<_> = changes.iter().map(|(id, _)| id.clone()).collect();
        let commands = changes.into_iter().map(|(clip_id, patch)| Command::UpdateClip { clip_id, patch }).collect();
        let before = self.revision;
        self.apply(Command::Batch { commands });
        if self.revision != before {
            for id in &ids { self.bulk_effects.0.remove(&(timeline_id.clone(), id.clone())); }
            self.notify(&format!("Cleared visual effects from {} clip(s).", ids.len()), false);
        }
    }

    /// Draw one compatible video effect per eligible picture clip. A second
    /// click replaces only the exact entry created by an earlier bulk click;
    /// manually added/edited effects stay where they are. One batch = one Undo.
    pub fn apply_random_gpu_effects(&mut self) {
        self.apply_random_gpu_effects_scoped(true,true,false);
    }
    pub fn apply_random_gpu_effects_scoped(&mut self,images:bool,videos:bool,selected_only:bool) {
        if selected_only&&!self.production_transaction&&self.selected_parent_id().is_some(){
            if !images&&!videos{return;}
            let ids:Vec<_>=Catalogue::builtin().of_kind(PackageKind::Effect).map(|p|p.id()).filter(|id|gpu_catalogue_has("video_effects",id)&&gpu_effect_preset(id).is_some()).collect();
            if !ids.is_empty(){self.apply_catalogue(ids[fresh_draw()(ids.len())],true);}
            return;
        }
        if !images && !videos {self.notify("Choose Images or Video Clips first.",true);return;}
        let selected:HashSet<_>=self.selection.iter().cloned().collect();
        if selected_only && selected.is_empty() {self.notify("Select eligible timeline media first.",true);return;}
        if !self.gpu_bulk_ready() {
            return;
        }
        let presets: Vec<_> = Catalogue::builtin()
            .of_kind(PackageKind::Effect)
            .map(|package| package.id())
            .filter(|id| gpu_catalogue_has("video_effects", id))
            .filter_map(gpu_effect_preset)
            .collect();
        if presets.is_empty() {
            return;
        }
        let timeline = self.timeline();
        let media = self.gpu_picture_media();
        let tracks: HashSet<_> = timeline
            .tracks
            .iter()
            .filter(|track| track.visible && !self.locked(&track.id))
            .map(|track| track.id.as_str())
            .collect();
        let mut plans: Vec<_> = timeline
            .clips
            .iter()
            .filter(|clip| {
                self.bulk_visible_child(clip) && chosen_media_type(clip,images,videos)
                    && (!selected_only || selected.contains(&clip.id))
                    && tracks.contains(clip.track_id.as_str())
                    && media.contains(clip.media_id.as_str())
            })
            .filter_map(|clip| {
                let target = (timeline.id.clone(), clip.id.clone());
                let saved = self.bulk_effects.0.get(&target);
                let (choices, old, managed_index) = effect_choices(clip, saved, &presets)?;
                Some((clip, target, choices, old, managed_index))
            })
            .collect();
        plans.sort_by(|(a, ..), (b, ..)| {
            a.start.total_cmp(&b.start).then_with(|| a.id.cmp(&b.id))
        });
        if plans.is_empty() {
            self.notify(&t("studio.randomNoGpuEffects"), true);
            return;
        }
        // Timeline ordering lets consecutive clips avoid the same favourite.
        plans.sort_by(|a, b| a.0.start.total_cmp(&b.0.start)
            .then_with(|| a.0.id.cmp(&b.0.id)));
        let options: Vec<_> = plans
            .iter()
            .map(|(_, _, choices, old, _)| (choices.len(), *old))
            .collect();
        let mut commands = Vec::new();
        let mut generated = Vec::new();
        for ((clip, target, choices, _old, _managed_index), chosen) in plans
            .into_iter().zip(random_assignment(&options,fresh_draw())) {
            let entry=choices[chosen].clone();
            let mut effects=clip.video_effects.clone();
            concat_project::model::upsert_effect(&mut effects,entry.clone());
            if effects==clip.video_effects {continue;}
            let index=effects.iter().position(|applied|applied.id==entry.id).unwrap_or(0);
            commands.push(Command::UpdateClip {
                clip_id: clip.id.clone(),
                patch: ClipPatch {
                    video_effects: Some(effects),
                    ..ClipPatch::default()
                },
            });
            generated.push((target, GeneratedEffect { index, entry }));
        }
        if commands.is_empty() {
            self.notify(&t("studio.randomGpuEffectsUnchanged"), false);
            return;
        }
        let revision = self.revision;
        self.apply(Command::Batch { commands });
        if self.revision != revision {
            let count = generated.len();
            for (target, effect) in generated {
                self.bulk_effects.0.insert(target, effect);
            }
            self.notify(
                &tf("studio.randomGpuEffectsApplied", &[&count.to_string()]),
                false,
            );
        }
    }

    /// New animation authoring shares the saved native command with MCP.
    pub fn apply_unified_motion(&mut self,phase:i32,index:i32,mode:i32,images:bool,videos:bool,selected_only:bool,speed:f32){
        use concat_project::unified_motion::{self,Phase};
        let phase=match phase{0=>Phase::Combo,1=>Phase::In,2=>Phase::Out,_=>return};
        if !speed.is_finite()||!(0.25..=3.0).contains(&speed){self.notify("Animation speed must be between 0.25x and 3.0x.",true);return;}
        if !images&&!videos{self.notify("Choose Images or Video Clips first.",true);return;}
        if !self.gpu_bulk_ready(){return;}
        let mode=match mode{0 if index<0=>"unified_remove",0=>"unified",2=>"unified_random",3=>"unified_favorites",_=>return};
        if mode=="unified"&&unified_motion::image_only(index)&&!images{
            self.notify("Slow Push-in, Gentle Pan and Pull-out apply to image clips only. Enable Images to use them.",true);return;
        }
        self.flush_commit();
        if selected_only&&!self.production_transaction&&self.selected_parent_id().is_some(){
            if mode=="unified"&&unified_motion::image_only(index){
                self.notify("Image camera moves apply to image clips, not a compound parent. Open the compound and select its image clips.",true);return;
            }
            let choice=if mode=="unified_remove"{None}else if mode=="unified"{Some(index)}else{
                let pool:Vec<_>=(0..=61).filter(|i|unified_motion::compatible(*i,phase))
                    .filter(|i|!unified_motion::image_only(*i))
                    .filter(|i|mode!="unified_favorites"||unified_motion::preset_id(*i).is_some_and(|id|self.prefs.physics_motion_favourites.iter().any(|f|f==id))).collect();
                if pool.is_empty(){self.notify("No compatible favorite animation.",true);return;}
                Some(pool[fresh_draw()(pool.len())])
            };
            let mut raw=serde_json::json!({"mode":"unified","settings":{"phase":phase.name(),"speed":speed}});
            if let Some(choice)=choice{raw["presetIndex"]=serde_json::json!(choice);}
            self.apply_parent_motion(&raw);return;
        }
        let media=self.gpu_picture_media();
        let ids:Vec<_>=self.timeline().clips.iter().filter(|c|self.bulk_visible_child(c)&&requested_picture(c,images,videos)
            && (!unified_motion::image_only(index)||c.kind==ClipKind::Image)
            && !c.extra.contains_key("canvasOwner")&&!c.extra.contains_key("concatOverlayMember")
            && !self.locked(&c.track_id)&&self.timeline().track(&c.track_id).is_some_and(|t|t.visible)
            &&media.contains(c.media_id.as_str())&&(!selected_only||self.selection.contains(&c.id)))
            .map(|c|c.id.clone()).collect();
        if ids.is_empty(){self.notify("No eligible original picture clips.",true);return;}
        let mut op=serde_json::json!({"action":"bulk_animation","mode":mode,"clipIds":ids,"settings":{"phase":phase.name(),"speed":speed}});
        if mode=="unified"{op["presetIndex"]=serde_json::json!(index);}
        let prefs=serde_json::json!({"physicsMotionFavourites":&self.prefs.physics_motion_favourites});
        match concat_api::native_production::NativeEditor::saved_preset_operation(self,&op,&prefs,Path::new(""),&[]){
            Ok(concat_api::Reply::Document(report))=>{
                let changed=report["productionReport"]["changed"].as_u64().unwrap_or(0);
                if changed==0{self.notify("No eligible animation change in this scope.",false);}
                else{self.notify(&format!("Animation updated on {changed} clip(s)."),false);}
            },
            Ok(_)=>self.notify("Animation action completed.",false),
            Err(e)=>self.notify(&e.message,true),
        }
    }

    pub fn animation_settings(&self,index:i32)->concat_project::animation_settings::Settings {
        let value=animation_favourite_id(index).and_then(|id|
            self.prefs.animation_preset_settings.get(id)
                .or_else(||self.prefs.animation_preset_defaults.get(id)));
        concat_project::animation_settings::Settings::from_value(value)
    }
    pub fn remember_animation_settings(&mut self,index:i32,strength:f32,duration:f32,speed:f32,intensity:f32,canvas:crate::ui::CanvasMotionData) {
        let Some(id)=animation_favourite_id(index) else {return;};
        let mut saved=self.animation_settings(index);
        if (9..30).contains(&index) || (45..62).contains(&index) {saved.canvas=canvas_controls(&canvas);saved.corners=f64::from(canvas.corner_radius).clamp(0.0,0.2);}
        else {
            saved.physics=PhysicsControls {strength:f64::from(strength),duration:f64::from(duration),speed:f64::from(speed),intensity:f64::from(intensity)};
            saved.canvas.auto_fit=canvas.auto_fit;
        }
        if !saved.valid() {return;}
        if let Ok(value)=serde_json::to_value(saved) {
            if self.prefs.animation_preset_settings.get(id)!=Some(&value) {
                self.prefs.animation_preset_settings.insert(id.into(),value);
                self.prefs.save(&self.host.dirs);
            }
        }
    }
    /// Smart scale overrides use separate stable preference keys.
    /// Save a portable single-operation Smart Motion preset using the existing
    /// versioned editing-template library (shared with Live and Headless MCP).
    pub fn save_named_smart_motion(&mut self,name:&str,index:i32,settings:crate::ui::CanvasMotionData,data:crate::ui::SmartMotionScales,images:bool,videos:bool,update:bool){
        let result=(||->Result<(),String>{
            let name=name.trim();
            if name.is_empty()||name.chars().count()>128||name.chars().any(char::is_control){return Err("Enter a valid custom preset name".into());}
            if canvas_preset_index(index).is_none(){return Err("Choose a Smart Motion preset".into());}
            let kind=match (images,videos){(true,true)=>"both",(true,false)=>"image",(false,true)=>"video",_=>return Err("Choose Images or Video Clips first".into())};
            let mut controls=canvas_controls(&settings);
            controls.start_scale=f64::from(data.start);controls.middle_scale=f64::from(data.peak);controls.end_scale=f64::from(data.end);
            let extra=concat_project::canvas_motion::SmartMotionExtra{rotation_degrees:f64::from(data.rotation),
                easing:u8::try_from(data.easing).unwrap_or(255),bezier:[data.x1,data.y1,data.x2,data.y2].map(f64::from)};
            if !controls.valid_smart()||!extra.valid(){return Err("Invalid Smart Motion settings".into());}
            let mut raw=serde_json::to_value(controls).map_err(|e|e.to_string())?;
            if let Some(fields)=raw.as_object_mut(){fields.remove("blur");fields.insert("smart_extra".into(),serde_json::json!(extra));}
            if update{
                let existing=concat_mcp::production::smart_templates::get(&self.host.dirs.config,name).map_err(|e|e.message)?;
                if !existing["operations"].as_array().is_some_and(|ops|ops.len()==1&&ops[0]["action"]=="bulk_animation"&&ops[0]["mode"]=="smart_apply"){
                    return Err("Only named Smart Motion presets may be updated here".into());
                }
            }
            let recipe=serde_json::json!({"version":1,"name":name,"seed":"smart-motion-preset-v1","samplePercent":100,"adaptive":false,
                "operations":[{"action":"bulk_animation","mode":"smart_apply","presetIndex":index,"target":{"kind":kind},"settings":raw}]});
            let spec=serde_json::json!({"mode":if update{"update"}else{"save"},"id":name,"name":name,"confirm":true,"recipe":recipe});
            concat_mcp::production::smart_templates::edit(&self.host.dirs.config,&spec).map_err(|e|e.message)?;
            Ok(())
        })();
        match result{Ok(())=>self.notify("Smart Motion preset saved in Templates; use Custom Templates to apply, rename or delete.",false),Err(error)=>self.notify(&error,true)}
    }
    pub fn smart_motion_scales(&self,index:i32)->[f64;3] {
        let factory=[1.0,1.12,1.04];
        let Some(id)=animation_favourite_id(index).filter(|id|id.starts_with("canvas-motion.")) else{return factory;};
        let key=id.replacen("canvas-motion.","smart-motion.",1);
        self.prefs.animation_preset_settings.get(&key)
            .and_then(|v|serde_json::from_value::<[f64;3]>(v.clone()).ok())
            .filter(|scales|scales.iter().all(|v|v.is_finite()&&(1.0..=2.0).contains(v)))
            .unwrap_or(factory)
    }
    pub fn smart_motion_extra(&self,index:i32)->concat_project::canvas_motion::SmartMotionExtra{
        let Some(id)=animation_favourite_id(index).filter(|id|id.starts_with("canvas-motion.")) else{return Default::default();};
        let key=format!("{}.extra",id.replacen("canvas-motion.","smart-motion.",1));
        self.prefs.animation_preset_settings.get(&key)
            .and_then(|v|serde_json::from_value::<concat_project::canvas_motion::SmartMotionExtra>(v.clone()).ok())
            .filter(|v|v.valid()).unwrap_or_default()
    }
    pub fn remember_smart_motion_scales(&mut self,index:i32,data:crate::ui::SmartMotionScales) {
        let (start,peak,end,rotation,easing)=(data.start,data.peak,data.end,data.rotation,data.easing);
        let Some(id)=animation_favourite_id(index).filter(|id|id.starts_with("canvas-motion.")) else{return;};
        let scales=[f64::from(start),f64::from(peak),f64::from(end)];
        if !scales.iter().all(|v|v.is_finite()&&(1.0..=2.0).contains(v)){return;}
        let key=id.replacen("canvas-motion.","smart-motion.",1);
        let Ok(easing)=u8::try_from(easing) else{return;};
        let extra=concat_project::canvas_motion::SmartMotionExtra{rotation_degrees:f64::from(rotation),easing,bezier:[data.x1,data.y1,data.x2,data.y2].map(f64::from)};
        if !extra.valid(){return;}
        let value=serde_json::json!(scales);
        let extra_key=format!("{key}.extra");
        let extra_value=serde_json::json!(extra);
        if self.prefs.animation_preset_settings.get(&key)!=Some(&value)||self.prefs.animation_preset_settings.get(&extra_key)!=Some(&extra_value){
            self.prefs.animation_preset_settings.insert(key,value);
            self.prefs.animation_preset_settings.insert(extra_key,extra_value);
            self.prefs.save(&self.host.dirs);
        }
    }
    pub fn reset_smart_motion_scales(&mut self,index:i32) {
        let Some(id)=animation_favourite_id(index).filter(|id|id.starts_with("canvas-motion.")) else{return;};
        let key=id.replacen("canvas-motion.","smart-motion.",1);
        let a=self.prefs.animation_preset_settings.remove(&key).is_some();
        let b=self.prefs.animation_preset_settings.remove(&format!("{key}.extra")).is_some();
        if a||b{
            self.prefs.save(&self.host.dirs);
        }
    }
    /// Report whether a preset has a stored override, distinct from draft edits.
    pub fn has_animation_default(&self,index:i32)->bool {
        animation_favourite_id(index).is_some_and(|id|self.prefs.animation_preset_settings.contains_key(id)
            || (id.starts_with("canvas-motion.") && self.prefs.animation_preset_settings.contains_key(&id.replacen("canvas-motion.","smart-motion.",1))))
    }
    /// Reset factory values by removing this preset's saved override only.
    /// Applied clip animation keys are not part of preferences.
    pub fn reset_animation_settings(&mut self,index:i32) {
        let Some(id)=animation_favourite_id(index) else {return;};
        if self.prefs.animation_preset_settings.remove(id).is_some() {
            self.prefs.save(&self.host.dirs);
        }
    }
    /// Each chosen starred preset uses its own configured parameters. Timeline
    /// selection and preset pool selection are independent, with no empty fallback.
    /// The explicit No Animation choice is a scoped, undoable clear.
    /// Only exact persisted generated ownership is eligible.  Unowned/manual
    /// keys, hidden/locked lanes and non-GPU picture targets are never touched.
    pub(super) fn publish_animation_timing(&self,app:&crate::ui::App) {
        use slint::ComponentHandle;
        app.global::<crate::ui::Keyframes>().set_animation_timing("Automatic clip-relative timing".into());
    }

    /// Bulk transform uses exactly the same native command and GPU units as
    /// the single-clip inspector: scale=1 is 100%, X/Y=1 is 100% of canvas.
    /// Explicit transform/orientation replacement with the shared target semantics.
    /// Native partial adjustment, preserving unspecified and authored keyed channels.
    pub(super) fn apply_scoped_adjustment(&mut self, settings: &ScopedAdjustment, canvas: bool) {
        if !self.production_transaction&&self.selected_parent_id().is_some(){
            if !settings.valid(canvas)||canvas||settings.flip_h.is_some()||settings.flip_v.is_some(){self.notify("Use parent transform or open the compound for child-only controls.",true);return;}
            self.flush_commit();
            let Some((id,mut clip))=self.parent_inspector_clip()else{return;};
            if let Some(v)=settings.scale.filter(|_|!clip.is_keyed(KeyProperty::Scale)){clip.scale=v;}
            if let Some(v)=settings.x.filter(|_|!clip.is_keyed(KeyProperty::OffsetX)){clip.offset_x=v;}
            if let Some(v)=settings.y.filter(|_|!clip.is_keyed(KeyProperty::OffsetY)){clip.offset_y=v;}
            if let Some(v)=settings.rotation.filter(|_|!clip.is_keyed(KeyProperty::Rotation)){clip.rotation=v;}
            if let Some(v)=settings.opacity.filter(|_|!clip.is_keyed(KeyProperty::Opacity)){clip.opacity=v;}
            self.stage_parent_clip(id,clip);self.flush_commit();return;
        }
        if !settings.valid(canvas) { self.notify("Invalid adjustment settings.", true); return; }
        self.flush_commit();
        let selected: HashSet<_> = self.selection.iter().cloned().collect();
        let commands: Vec<_> = self.timeline().clips.iter()
            .filter(|clip| self.bulk_visible_child(clip) && selected.contains(&clip.id) && chosen_media_type(clip,true,true)
                && !clip.extra.contains_key("canvasOwner") && !self.locked(&clip.track_id)
                && self.timeline().track(&clip.track_id).is_some_and(|t|t.visible)
                && self.project().media_by_id(&clip.media_id).is_some_and(|m|!m.placeholder))
            .flat_map(|clip| settings.commands(clip,canvas)).collect();
        if commands.is_empty() { self.notify("No eligible changes; check targets and authored keyframes.", false); return; }
        self.apply(Command::Batch {commands});
    }

    pub fn apply_adjustment_bulk(&mut self, page:i32, images:bool, videos:bool, selected_only:bool,
        scale:f32,x:f32,y:f32,rotation:f32,opacity:f32,flip_h:bool,flip_v:bool) {
        if !images && !videos {self.notify("Choose Images or Video Clips first.",true);return;}
        if !matches!(page,0|1|3) || ![scale,x,y,rotation,opacity].iter().all(|v|v.is_finite())
            || !(0.05..=8.0).contains(&scale) || !(-1.0..=1.0).contains(&x)
            || !(-1.0..=1.0).contains(&y) || !(-180.0..=180.0).contains(&rotation)
            || !(0.0..=1.0).contains(&opacity) {self.notify("Invalid adjustment settings.",true);return;}
        if selected_only&&!self.production_transaction&&self.selected_parent_id().is_some(){
            if page!=0 {self.notify("This adjustment is child-only; open the compound first.",true);return;}
            self.apply_scoped_adjustment(&ScopedAdjustment{scale:Some(scale.into()),x:Some(x.into()),y:Some(y.into()),rotation:Some(rotation.into()),opacity:Some(opacity.into()),..Default::default()},false);
            return;
        }
        self.flush_commit();
        let selected:HashSet<_>=self.selection.iter().cloned().collect();
        if selected_only && selected.is_empty() {self.notify("Select eligible timeline media first.",true);return;}
        let mut commands=Vec::new();
        for clip in &self.timeline().clips {
            if !self.bulk_visible_child(clip) || !chosen_media_type(clip,images,videos) || (selected_only && !selected.contains(&clip.id))
                || self.locked(&clip.track_id) || self.timeline().track(&clip.track_id).is_none_or(|t|!t.visible)
                || self.project().media_by_id(&clip.media_id).is_none_or(|m|m.placeholder) {continue;}
            if page==3 {
                if clip.kind!=ClipKind::Video || concat_project::canvas_viewport::Viewport::of(clip).is_none() {continue;}
                if let Some(command)=bulk_transform_command(clip,3,f64::from(scale),f64::from(x),f64::from(y),clip.rotation) {commands.push(command);}
            } else if page==0 {
                if let Some(command)=bulk_transform_command(clip,3,f64::from(scale),f64::from(x),f64::from(y),f64::from(rotation)) {commands.push(command);}
                if !clip.is_keyed(KeyProperty::Opacity) && clip.opacity!=f64::from(opacity) {
                    commands.push(Command::UpdateClip {clip_id:clip.id.clone(),patch:ClipPatch {opacity:Some(f64::from(opacity)),..Default::default()}});
                }
            } else if clip.flip_h!=flip_h || clip.flip_v!=flip_v {
                commands.push(Command::UpdateClip {clip_id:clip.id.clone(),patch:ClipPatch {flip_h:Some(flip_h),flip_v:Some(flip_v),..Default::default()}});
            }
        }
        if commands.is_empty() {self.notify("No eligible changes; check targets and authored keyframes.",false);return;}
        self.apply(Command::Batch {commands});
    }

    pub fn apply_bulk_gpu_transform(
        &mut self, mode: i32, images: bool, videos: bool,
        selected_only: bool, scale: f32, x: f32, y: f32, rotation: f32,
    ) {
        if !images && !videos {
            self.notify("Choose Images, Video Clips, or both before bulk editing.", true);
            return;
        }
        if !matches!(mode, 0..=5) {
            self.notify("Unknown bulk transform action.", true);
            return;
        }
        let (scale, x, y, rotation) = (f64::from(scale), f64::from(x), f64::from(y), f64::from(rotation));
        if !scale.is_finite() || !x.is_finite() || !y.is_finite() || !rotation.is_finite()
            || !(-180.0..=180.0).contains(&rotation)
            || !(0.05..=8.0).contains(&scale)
            || !(-1.0..=1.0).contains(&x) || !(-1.0..=1.0).contains(&y) {
            self.notify("Bulk scale/position values are out of range.", true);
            return;
        }
        if selected_only&&!self.production_transaction&&self.selected_parent_id().is_some(){
            if mode>=4{self.notify("Fit/Fill is child-only; open the compound first.",true);return;}
            let settings=ScopedAdjustment{scale:matches!(mode,0|3).then_some(scale),x:matches!(mode,1|3).then_some(x),y:matches!(mode,1|3).then_some(y),rotation:matches!(mode,2|3).then_some(rotation),..Default::default()};
            self.apply_scoped_adjustment(&settings,false);return;
        }
        let selected: HashSet<String> = self.selection.iter().cloned().collect();
        if selected_only && selected.is_empty() {
            self.notify("Select one or more timeline media clips first.", true);
            return;
        }
        self.flush_commit();
        let timeline = self.timeline();
        let media: HashSet<_> = self.project().media.iter().filter(|m| !m.placeholder).map(|m| m.id.as_str()).collect();
        let tracks: HashSet<_> = timeline.tracks.iter()
            .filter(|track| track.visible && !self.locked(&track.id))
            .map(|track| track.id.as_str())
            .collect();
        let commands: Vec<_> = timeline.clips.iter()
            .filter(|clip| self.bulk_visible_child(clip) && chosen_media_type(clip, images, videos)
                && (!selected_only || selected.contains(&clip.id))
                && tracks.contains(clip.track_id.as_str())
                && media.contains(clip.media_id.as_str()))
            .filter_map(|clip| {
                if mode >= 4 {
                    let item=self.project().media_by_id(&clip.media_id)?;
                    if [KeyProperty::Scale,KeyProperty::OffsetX,KeyProperty::OffsetY].into_iter().any(|k|clip.is_keyed(k))
                        || item.width.unwrap_or(0)==0 || item.height.unwrap_or(0)==0 { return None; }
                    Some(Command::FrameClip {clip_id:clip.id.clone(),framing:if mode==4 {concat_project::model::Framing::Fit}else{concat_project::model::Framing::Fill},at:0.0,focal_x:None,focal_y:None})
                } else {bulk_transform_command(clip, mode, scale, x, y, rotation)}
            })
            .collect();
        if commands.is_empty() {
            self.notify("No eligible media to transform (manual keyframes are protected).", true);
            return;
        }
        let count = commands.len();
        let revision = self.revision;
        self.apply(Command::Batch { commands });
        if self.revision != revision {
            self.notify(&format!("Updated {count} media clips as one undo step."), false);
        }
    }

}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bulk_transition_factory_preserves_legacy_linear_timing() {
        let transition = legacy_bulk_transition(
            "concat.cube",
            0.5,
            Some(0.7),
            Default::default(),
        );
        assert_eq!(transition.id, "concat.cube");
        assert_eq!(transition.duration, 0.5);
        assert_eq!(transition.intensity, Some(0.7));
        assert_eq!(
            transition.timing,
            concat_project::model::TransitionTiming::Linear,
        );
        assert!(transition.params.is_empty());
    }

    #[test]
    fn explicit_bulk_transition_path_uses_linear_timing_and_clears_random_ownership() {
        let expected = legacy_bulk_transition(
            "concat.cube", 0.6, Some(0.8), Default::default(),
        );
        let command = bulk_clip_transition_command("incoming", expected.clone(), false);
        match command {
            Command::UpdateClip { clip_id, patch } => {
                assert_eq!(clip_id, "incoming");
                let applied = patch.transition_in.expect("explicit apply sets transition")
                    .expect("explicit apply sets a concrete transition");
                assert_eq!(applied, expected);
                assert_eq!(applied.timing, concat_project::model::TransitionTiming::Linear);
                assert_eq!(patch.random_transition_signature, Some(None));
            }
            other => panic!("expected clip transition update, got {other:?}"),
        }
    }

    #[test]
    fn random_bulk_transition_path_keeps_linear_timing_in_saved_signature() {
        let expected = legacy_bulk_transition(
            "concat.ripple", 0.7, Some(0.65), Default::default(),
        );
        let command = bulk_clip_transition_command("incoming", expected.clone(), true);
        match command {
            Command::UpdateClip { clip_id, patch } => {
                assert_eq!(clip_id, "incoming");
                let applied = patch.transition_in.expect("random apply sets transition")
                    .expect("random apply sets a concrete transition");
                let signature = patch.random_transition_signature
                    .expect("random apply stores ownership signature")
                    .expect("random apply stores a concrete signature");
                assert_eq!(applied, expected);
                assert_eq!(signature, expected);
                assert_eq!(applied.timing, concat_project::model::TransitionTiming::Linear);
                assert_eq!(signature.timing, concat_project::model::TransitionTiming::Linear);
            }
            other => panic!("expected random clip transition update, got {other:?}"),
        }
    }

    #[test]
    fn parent_bulk_transition_path_keeps_linear_timing_and_boundary_metadata() {
        let expected = legacy_bulk_transition(
            "concat.cross-dissolve", 0.5, Some(0.7), Default::default(),
        );
        let command = bulk_parent_transition_command(
            Some("parent-scope".into()),
            "outgoing".into(),
            "incoming".into(),
            expected.clone(),
            vec!["locked-track".into()],
        );
        match command {
            Command::SetParentTransition {
                scope_id,
                outgoing_id,
                incoming_id,
                transition: Some(applied),
                locked_tracks,
            } => {
                assert_eq!(scope_id.as_deref(), Some("parent-scope"));
                assert_eq!(outgoing_id, "outgoing");
                assert_eq!(incoming_id, "incoming");
                assert_eq!(applied, expected);
                assert_eq!(applied.timing, concat_project::model::TransitionTiming::Linear);
                assert_eq!(locked_tracks, vec!["locked-track"]);
            }
            other => panic!("expected parent transition command, got {other:?}"),
        }
    }

    #[test]
    fn expanded_catalogue_preserves_existing_canvas_and_all_stable_ids() {
        assert_eq!(MOTION_PRESETS.len(), 24);
        assert_eq!(animation_favourite_id(0), Some("physics.spring-zoom"));
        assert_eq!(animation_favourite_id(8), Some("motion.fade-in"));
        assert_eq!(animation_favourite_id(9), Some(CanvasMotionPreset::ALL[0].id()));
        assert_eq!(animation_favourite_id(30), Some("physics.spring-slide"));
        assert_eq!(animation_favourite_id(36), Some("physics.tumble-settle"));
        assert_eq!(animation_favourite_id(37), Some("motion.push-out"));
        assert_eq!(animation_favourite_id(44), Some("motion.opacity-pulse"));
        assert!(animation_from_index(29).is_none());
        assert!(animation_from_index(30).is_some());
        assert!(animation_from_index(44).is_some());
        assert_eq!(animation_favourite_id(45), Some(CanvasMotionPreset::ALL[21].id()));
        assert_eq!(animation_favourite_id(58), Some(CanvasMotionPreset::ALL[34].id()));
        assert_eq!(animation_favourite_id(59), Some("canvas-motion.slow-push-in"));
        assert_eq!(animation_favourite_id(60), Some("canvas-motion.gentle-pan"));
        assert_eq!(animation_favourite_id(61), Some("canvas-motion.pull-out"));
        let ids: HashSet<_> = (0..62).map(|index| animation_favourite_id(index).unwrap()).collect();
        assert_eq!(ids.len(), 62, "all persisted animation IDs must remain unique");
        for canvas_index in 0..35 {
            let card_index = if canvas_index < 21 { canvas_index+9 } else { canvas_index+24 };
            assert_eq!(animation_favourite_id(card_index),
                CanvasMotionPreset::from_index(canvas_index).map(CanvasMotionPreset::id));
        }
        for (offset,preset) in CanvasMotionPreset::ANIMATION_ONLY.iter().enumerate(){
            assert_eq!(animation_favourite_id(59+offset as i32),Some(preset.id()));
        }
        for index in (0..9).chain(30..45) {
            let kind = animation_from_index(index).expect("all Basic/Physics cards must route");
            assert_eq!(animation_favourite_id(index), Some(motion_id(kind)));
        }
    }

    #[test]
    fn a_full_repeat_is_changed_where_another_choice_exists() {
        assert_eq!(
            random_assignment(&[(1, Some(0)), (3, Some(0))], |_| 0),
            vec![0, 1]
        );
        assert_eq!(random_assignment(&[(1, Some(0))], |_| 0), vec![0]);
        assert_eq!(
            random_assignment(&[(3, Some(2)), (3, Some(0))], |_| 0),
            vec![0, 0]
        );
    }


    #[test]
    fn clear_visual_effect_patch_respects_media_type_and_only_clears_visual_chain() {
        let mut clip = Clip::blank("c1", "t1", ClipKind::Video, "picture", 0.0, 2.0);
        assert!(visual_effect_clear_patch(&clip, true, true).is_none());
        clip.video_effects.push(gpu_effect_preset("concat.exposure").unwrap());
        clip.video_effects.push(gpu_effect_preset("concat.contrast").unwrap());
        assert!(visual_effect_clear_patch(&clip, true, false).is_none());
        let patch = visual_effect_clear_patch(&clip, false, true).unwrap();
        assert_eq!(patch.video_effects, Some(Vec::new()));
        assert!(patch.filters.is_none());
        assert!(patch.transition_in.is_none());
        clip.kind = ClipKind::Image;
        assert!(visual_effect_clear_patch(&clip, false, true).is_none());
        assert!(visual_effect_clear_patch(&clip, true, false).is_some());
        clip.kind = ClipKind::Audio;
        assert!(visual_effect_clear_patch(&clip, true, true).is_none());
    }

    #[test]
    fn video_effect_rerolls_preserve_authored_chain_and_do_not_stack() {
        let presets = vec![
            gpu_effect_preset("concat.exposure").unwrap(),
            gpu_effect_preset("concat.contrast").unwrap(),
        ];
        assert!(gpu_effect_preset("concat.saturation").is_none());
        let mut clip = Clip::blank("c1", "t1", ClipKind::Video, "picture", 0.0, 2.0);
        let (choices, old, index) = effect_choices(&clip, None, &presets).unwrap();
        assert_eq!((choices.len(), old, index), (2, None, None));
        let generated = GeneratedEffect { index: 0, entry: presets[0].clone() };
        clip.video_effects.push(generated.entry.clone());
        let (choices, old, index) =
            effect_choices(&clip, Some(&generated), &presets).unwrap();
        assert_eq!((choices.len(), old, index), (2, Some(0), Some(0)));
        assert_eq!(random_assignment(&[(2, old)], |_| 0), vec![1]);
        // A second effect authored by the user cannot be duplicated.
        clip.video_effects.push(presets[1].clone());
        let (choices, old, index) =
            effect_choices(&clip, Some(&generated), &presets).unwrap();
        assert_eq!((choices.len(), old, index), (2, Some(0), Some(0)));
        // If an author changes the generated parameters, it is theirs.
        clip.video_effects[0].params.insert("stops".into(), 1.0);
        let (choices,old,index)=effect_choices(&clip,Some(&generated),&presets).unwrap();
        assert_eq!((choices.len(),old,index),(2,None,None));
    }

    #[test]
    fn physics_bulk_target_checks_both_media_types_independently() {
        let mut clip = Clip::blank("v1", "t1", ClipKind::Video, "video", 0.0, 2.0);
        assert!(requested_picture(&clip, false, true));
        assert!(!requested_picture(&clip, true, false));
        assert!(!requested_picture(&clip, false, false));
        clip.kind = ClipKind::Image;
        assert!(requested_picture(&clip, true, false));
        assert!(!requested_picture(&clip, false, true));
        clip.kind = ClipKind::Audio;
        assert!(!requested_picture(&clip, true, true));
    }


    #[test]
    fn randomized_physics_respects_user_settings_with_per_clip_variation() {
        let base = PhysicsControls {
            strength: 1.2, duration: 0.8, speed: 1.3, intensity: 1.1,
        };
        let a = varied_physics_controls(base, "clip-001");
        let b = varied_physics_controls(base, "clip-002");
        assert!(a.strength != b.strength || a.speed != b.speed || a.intensity != b.intensity);
        assert_eq!(a.strength, varied_physics_controls(base, "clip-001").strength);
        assert!((0.1..=2.0).contains(&a.strength));
        assert!((0.1..=1.0).contains(&a.duration));
        assert!((0.25..=3.0).contains(&a.speed));
        assert!((0.2..=2.0).contains(&a.intensity));
    }

    #[test]
    fn media_type_scope_is_independent_and_never_includes_audio() {
        let image = Clip::blank("i", "t1", ClipKind::Image, "still", 0.0, 2.0);
        let video = Clip::blank("v", "t1", ClipKind::Video, "clip", 2.0, 2.0);
        let audio = Clip::blank("a", "t3", ClipKind::Audio, "narration", 0.0, 4.0);
        assert!(chosen_media_type(&image, true, false));
        assert!(!chosen_media_type(&video, true, false));
        assert!(!chosen_media_type(&image, false, true));
        assert!(chosen_media_type(&video, false, true));
        assert!(!chosen_media_type(&image, false, false));
        assert!(!chosen_media_type(&audio, true, true));
    }

    #[test]
    fn transition_pair_media_checkbox_is_always_incoming_type() {
        for (outgoing, incoming, image_enabled, video_enabled) in [
            (ClipKind::Video, ClipKind::Video, false, true),
            (ClipKind::Image, ClipKind::Video, false, true),
            (ClipKind::Image, ClipKind::Image, true, false),
            (ClipKind::Video, ClipKind::Image, true, false),
        ] {
            let _before = Clip::blank("before", "t1", outgoing, "before", 0.0, 2.0);
            let mut second = Clip::blank("after", "t1", incoming, "after", 2.0, 2.0);
            assert!(chosen_media_type(&second, image_enabled, video_enabled));
            assert!(!chosen_media_type(&second, !image_enabled, !video_enabled));
            assert!(!chosen_media_type(&second, false, false));
            second.extra.insert("canvasOwner".into(), serde_json::json!("owner"));
            assert!(!chosen_media_type(&second, true, true));
        }
    }

    #[test]
    fn transform_bulk_protects_authored_keys_per_property() {
        let mut clip = Clip::blank("c1", "t1", ClipKind::Image, "still", 0.0, 2.0);
        assert!(matches!(bulk_transform_command(&clip, 0, 1.3, 0.0, 0.0, 0.0),
            Some(Command::SetClipTransform { scale: Some(_), .. })));
        let keyed = ClipKey {
            property: KeyProperty::Scale, at: 0.0, value: 1.0,
            ease: concat_project::model::KeyEase::LINEAR,
        };
        clip.keys.push(keyed);
        assert!(bulk_transform_command(&clip, 0, 1.3, 0.0, 0.0, 0.0).is_none());
        assert!(matches!(bulk_transform_command(&clip, 1, 1.0, 0.2, -0.2, 0.0),
            Some(Command::SetClipTransform {
                offset_x: Some(_), offset_y: Some(_), scale: None, ..
            })));
        clip.keys.push(ClipKey { property: KeyProperty::OffsetX, ..keyed });
        assert!(matches!(bulk_transform_command(&clip, 1, 1.0, 0.2, -0.2, 0.0),
            Some(Command::SetClipTransform {
                offset_x: None, offset_y: Some(_), ..
            })));
    }

    #[test]
    fn combined_transform_preserves_animated_rotation_and_typed_targeting() {
        let mut clip=Clip::blank("i","T1",ClipKind::Image,"still",0.0,2.0);
        clip.keys.push(ClipKey {property:KeyProperty::Rotation,at:0.0,value:15.0,ease:concat_project::model::KeyEase::LINEAR});
        let command=bulk_transform_command(&clip,3,1.5,0.1,-0.2,90.0).unwrap();
        assert!(matches!(command,Command::SetClipTransform {scale:Some(1.5),offset_x:Some(0.1),offset_y:Some(-0.2),rotation:None,..}));
        assert!(bulk_transform_command(&clip,2,1.0,0.0,0.0,90.0).is_none());
        clip.keys.clear();
        assert!(matches!(bulk_transform_command(&clip,2,1.0,0.0,0.0,90.0),Some(Command::SetClipTransform {scale:None,rotation:Some(90.0),..})));
        clip.extra.insert("canvasOwner".into(),serde_json::json!("original"));
        assert!(!chosen_media_type(&clip,true,true));
    }

    #[test]
    fn random_physics_controls_are_stable_and_media_specific() {
        let a = motion_controls("first-image");
        let b = motion_controls("second-image");
        let again = motion_controls("first-image");
        assert!((a.strength - again.strength).abs() < 1e-12);
        assert!((a.duration - again.duration).abs() < 1e-12);
        assert!((a.strength - b.strength).abs() > 1e-12
            || (a.speed - b.speed).abs() > 1e-12
            || (a.intensity - b.intensity).abs() > 1e-12);
        assert!((0.1..=2.0).contains(&a.strength));
        assert!((0.1..=1.0).contains(&a.duration));
        assert!((0.25..=3.0).contains(&a.speed));
        assert!((0.2..=2.0).contains(&a.intensity));
    }

    #[test]
    fn all_animation_families_remain_eligible_with_canvas_layout() {
        let mut clip = Clip::blank("c1", "t1", ClipKind::Video, "picture", 0.0, 2.0);
        let pool = [MotionKind::Basic(MotionPreset::PushIn),
            MotionKind::Physics(PhysicsPreset::SpringZoom),
            MotionKind::Canvas(CanvasMotionPreset::ALL[0])];
        assert_eq!(pool.iter().filter(|p| animation_allowed(&clip, **p)).count(), 3);
        for marker in ["canvasPreset", concat_project::canvas_viewport::KEY] {
            clip.extra.clear();
            clip.extra.insert(marker.into(), serde_json::json!({}));
            let allowed: Vec<_> = pool.iter().copied().filter(|p| animation_allowed(&clip,*p)).collect();
            assert_eq!(allowed, pool);
            assert!(animation_allowed(&clip,pool[2]));
        }
    }

    #[test]
    fn only_untouched_bulk_motion_can_be_rerolled() {
        let mut clip = Clip::blank("c1", "t1", ClipKind::Video, "picture", 0.0, 2.0);
        let (choices, old) = motion_choices(&clip, 1.0 / 30.0, &[], &MOTION_PRESETS).unwrap();
        assert_eq!(choices.len(), MOTION_PRESETS.len());
        assert_eq!(old, None);
        let generated = choices[0].clone();
        clip.keys = generated.keys.clone();
        assert!(motion_choices(&clip, 1.0 / 30.0, &[], &MOTION_PRESETS).is_none());
        assert_eq!(
            motion_choices(&clip, 1.0 / 30.0, &[generated.clone()], &MOTION_PRESETS).unwrap().1,
            Some(0)
        );
        clip.keys[1].value += 0.02;
        assert!(motion_choices(&clip, 1.0 / 30.0, &[generated], &MOTION_PRESETS).is_none());
    }

    #[test]
    fn only_frame_aligned_cuts_with_room_on_both_sides_are_eligible() {
        let previous = Clip::blank("c1", "t1", ClipKind::Video, "previous", 0.0, 1.0);
        let mut incoming = Clip::blank("c2", "t1", ClipKind::Image, "incoming", 1.0, 1.0);
        let (length, span) = transition_length(&previous, &incoming).unwrap();
        assert_eq!(length, 0.9);
        assert_eq!((span.start, span.end), (17, 44));
        let (remembered, _) = transition_length_with_default(&previous, &incoming, 0.7).unwrap();
        assert!((remembered - 0.7).abs() < 1e-12);
        let (clamped, _) = transition_length_with_default(&previous, &incoming, 2.0).unwrap();
        assert_eq!(clamped, 1.0);
        incoming.kind = ClipKind::Video;
        let (_, span) = transition_length(&previous, &incoming).unwrap();
        assert_eq!((span.start, span.end), (30, 57));
        incoming.start = 1.1;
        assert!(transition_length(&previous, &incoming).is_none());
        incoming.start = 1.0;
        incoming.duration = 1.0 / 30.0;
        assert!(transition_length(&previous, &incoming).is_none());
    }
}

#[cfg(test)]
mod mcp_canvas_index_tests {
    use super::*;
    #[test]
    fn maps_every_canvas_gui_row_to_one_native_preset() {
        let rows: Vec<i32> = (9..=29).chain(45..=58).chain(59..=61).collect();
        let mapped: Vec<_> = rows.iter().map(|&row| canvas_preset_index(row).unwrap()).collect();
        assert_eq!(mapped, (0..38).collect::<Vec<_>>());
        for row in rows {
            assert_eq!(animation_favourite_id(row), CanvasMotionPreset::from_index(canvas_preset_index(row).unwrap()).map(CanvasMotionPreset::id));
        }
        for row in [-1, 0, 8, 30, 44, 62] { assert_eq!(canvas_preset_index(row), None); }
    }
}

#[cfg(test)]
mod mcp_adjustment_tests {
    use super::*;
    #[test]
    fn partial_adjustments_do_not_reset_other_channels() {
        let clip = Clip::blank("a","T1",ClipKind::Image,"m",0.0,3.0);
        let settings: ScopedAdjustment = serde_json::from_value(serde_json::json!({"scale":1.5,"flip_h":true})).unwrap();
        assert!(settings.valid(false));
        assert!(!settings.valid(true));
        let commands = settings.commands(&clip,false);
        assert!(matches!(&commands[0], Command::SetClipTransform { scale:Some(v),offset_x:None,offset_y:None,rotation:None,.. } if *v==1.5));
        assert!(matches!(&commands[1], Command::UpdateClip { patch,.. } if patch.flip_h==Some(true) && patch.flip_v.is_none() && patch.opacity.is_none()));
        assert!(settings.commands(&clip,true).is_empty());
        assert!(!ScopedAdjustment {scale:Some(9.0),..Default::default()}.valid(false));
        assert!(!ScopedAdjustment::default().valid(false));
        assert!(serde_json::from_value::<ScopedAdjustment>(serde_json::json!({"unknown":1})).is_err());
    }
}

