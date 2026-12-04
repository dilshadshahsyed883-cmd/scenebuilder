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

fn generated_motion_command(clip: &Clip, generated: &GeneratedMotion,
    canvas_style: Option<(f64, Option<concat_project::model::ClipMask>)>) -> Command {
    Command::ApplyGeneratedMotion {
        clip_id: clip.id.clone(), expected_keys: clip.keys.clone(), keys: generated.keys.clone(),
        preset: motion_id(generated.preset).into(), canvas_style,
        recipe: Some(generated.recipe.clone()),
    }
}

/// Legacy session signatures supplement persisted per-clip ownership.
/// Authoritative ownership and undo history now live in the project snapshots.
#[derive(Clone, Default)]
pub(super) struct BulkMotion(HashMap<(String, String), Vec<GeneratedMotion>>);

impl BulkMotion {
    pub(super) fn clear(&mut self) {
        self.0.clear();
    }

    fn remember(&mut self, target: (String, String), motion: GeneratedMotion) {
        let signatures = self.0.entry(target).or_default();
        signatures.retain(|old| old.preset != motion.preset);
        signatures.push(motion);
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

impl Studio {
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
                .filter(|clip| clip.track_id == track.id)
                .map(|clip| clip.as_ref()).collect();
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
            let transition = Transition {
                id: id.to_owned(),
                duration,
                intensity,
                params: params.clone(),
            };
            if incoming.transition_in.as_ref() == Some(&transition) {
                unchanged += 1;
                // Even a visually identical explicit Apply transfers authorship
                // from Random to Manual so a later reroll cannot overwrite it.
                if !incoming.extra.contains_key("concatRandomTransition") {
                    continue;
                }
            }
            commands.push(Command::UpdateClip {
                clip_id: incoming.id.clone(),
                patch: ClipPatch {
                    transition_in: Some(Some(transition)),
                    random_transition_signature: Some(None),
                    ..ClipPatch::default()
                },
            });
            pending.push((incoming.id.clone(), span, native));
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
        self.flush_commit();
        // Clearing metadata must also reach clips whose former neighbor is gone.
        let selected: HashSet<&str> = self.selection.iter().map(String::as_str)
            .chain(self.transition_selected.as_deref()).collect();
        let mut ids = Vec::new();
        let mut unchanged = 0usize;
        for incoming in &self.timeline().clips {
            if !chosen_media_type(incoming, images, videos)
                || self.locked(&incoming.track_id)
                || self.timeline().track(&incoming.track_id).is_none_or(|t| !t.visible)
                || (selected_only && !selected.contains(incoming.id.as_str())) { continue; }
            if incoming.transition_in.is_some() { ids.push(incoming.id.clone()); }
            else { unchanged += 1; }
        }
        if ids.is_empty() {
            self.notify(&format!("Clear Transitions: 0 removed, {unchanged} unchanged."), false);
            return;
        }
        let commands = ids.iter().map(|id| Command::UpdateClip {
            clip_id: id.clone(),
            patch: ClipPatch { transition_in: Some(None), random_transition_signature: Some(None), ..ClipPatch::default() },
        }).collect();
        let before = self.revision;
        self.apply(Command::Batch { commands });
        if self.revision != before {
            let timeline = self.timeline().id.clone();
            for id in &ids { self.bulk_transitions.0.remove(&(timeline.clone(), id.clone())); }
            if self.transition_selected.as_ref().is_some_and(|id| ids.contains(id)) {
                self.transition_selected = None;
            }
            self.notify(&format!("Clear Transitions: {} removed, {unchanged} unchanged.", ids.len()), false);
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
                let transition = Transition {
                    id: presets[chosen].to_owned(),
                    duration,
                    intensity: self.transition_draft_intensity,
                    params: Default::default(),
                };
                generated.push(((timeline_id.clone(), clip.id.clone()), transition.clone()));
                Some(Command::UpdateClip {
                    clip_id: clip.id.clone(),
                    patch: ClipPatch {
                        transition_in: Some(Some(transition.clone())),
                        random_transition_signature: Some(Some(transition)),
                        ..ClipPatch::default()
                    },
                })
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
    pub fn apply_unified_motion(&mut self,phase:i32,index:i32,mode:i32,images:bool,videos:bool,selected_only:bool){
        use concat_project::unified_motion::{self,Phase};
        let phase=match phase{0=>Phase::Combo,1=>Phase::In,2=>Phase::Out,_=>return};
        if !images&&!videos{self.notify("Choose Images or Video Clips first.",true);return;}
        if !self.gpu_bulk_ready(){return;}
        let mode=match mode{0 if index<0=>"unified_remove",0=>"unified",2=>"unified_random",3=>"unified_favorites",_=>return};
        self.flush_commit();
        if selected_only&&!self.production_transaction&&self.selected_parent_id().is_some(){
            let choice=if mode=="unified_remove"{None}else if mode=="unified"{Some(index)}else{
                let pool:Vec<_>=(0..=58).filter(|i|unified_motion::compatible(*i,phase))
                    .filter(|i|mode!="unified_favorites"||unified_motion::preset_id(*i).is_some_and(|id|self.prefs.physics_motion_favourites.iter().any(|f|f==id))).collect();
                if pool.is_empty(){self.notify("No compatible favorite animation.",true);return;}
                Some(pool[fresh_draw()(pool.len())])
            };
            let mut raw=serde_json::json!({"mode":"unified","settings":{"phase":phase.name()}});
            if let Some(choice)=choice{raw["presetIndex"]=serde_json::json!(choice);}
            self.apply_parent_motion(&raw);return;
        }
        let media=self.gpu_picture_media();
        let ids:Vec<_>=self.timeline().clips.iter().filter(|c|self.bulk_visible_child(c)&&requested_picture(c,images,videos)
            && !c.extra.contains_key("canvasOwner")&&!c.extra.contains_key("concatOverlayMember")
            && !self.locked(&c.track_id)&&self.timeline().track(&c.track_id).is_some_and(|t|t.visible)
            &&media.contains(c.media_id.as_str())&&(!selected_only||self.selection.contains(&c.id)))
            .map(|c|c.id.clone()).collect();
        if ids.is_empty(){self.notify("No eligible original picture clips.",true);return;}
        let mut op=serde_json::json!({"action":"bulk_animation","mode":mode,"clipIds":ids,"settings":{"phase":phase.name()}});
        if mode=="unified"{op["presetIndex"]=serde_json::json!(index);}
        let prefs=serde_json::json!({"physicsMotionFavourites":&self.prefs.physics_motion_favourites});
        match concat_api::native_production::NativeEditor::saved_preset_operation(self,&op,&prefs,Path::new(""),&[]){
            Ok(_)=>self.notify("Animation action completed for eligible media.",false),
            Err(e)=>self.notify(&e.message,true),
        }
    }

    /// The GUI's independent slots use precisely the same command composer
    /// as Live and Headless MCP, retaining native keys and undo history.
    pub fn apply_motion_pair(&mut self,in_index:i32,in_seconds:f32,out_index:i32,out_seconds:f32,images:bool,videos:bool,selected_only:bool,play:bool,smart:bool){
        let make_slot=|studio:&Self,index:i32,seconds:f32|{
            if index<0{return serde_json::Value::Null;}
            let mut slot=serde_json::json!({"presetIndex":index,"durationSeconds":f64::from(seconds)});
            if smart&&canvas_preset_index(index).is_some(){
                let saved=studio.animation_settings(index);
                let [start,peak,end]=studio.smart_motion_scales(index);
                let controls=CanvasMotionControls{start_scale:start,middle_scale:peak,end_scale:end,..saved.canvas};
                let mut raw=serde_json::to_value(controls).unwrap_or_default();
                if let Some(fields)=raw.as_object_mut(){for key in ["auto_fit","duration_seconds","blur"]{fields.remove(key);}fields.insert("smart_extra".into(),serde_json::json!(studio.smart_motion_extra(index)));}
                slot["smart"]=serde_json::json!(true);slot["settings"]=raw;
            }
            slot
        };
        if selected_only&&!self.production_transaction&&self.selected_parent_id().is_some(){
            if !images&&!videos{return;}
            let mut settings=serde_json::Map::new();
            if in_index!=-2{settings.insert("in".into(),make_slot(self,in_index,in_seconds));}
            if out_index!=-2{settings.insert("out".into(),make_slot(self,out_index,out_seconds));}
            self.apply_parent_motion(&serde_json::json!({"mode":"slots","settings":settings}));
            return;
        }
        if !self.gpu_bulk_ready(){return;}
        // -2 omits a phase (retain its persisted settings); -1 explicitly clears it.
        let clear_phase = if in_index == -1 && out_index == -2 { Some("in") }
            else if out_index == -1 && in_index == -2 { Some("out") } else { None };
        let ids:Vec<_>=self.timeline().clips.iter()
            .filter(|c| clear_phase.is_none_or(|phase| {
                concat_project::motion_preset::generated_ownership(c)
                    .and_then(|o|o.recipe)
                    .is_some_and(|recipe|recipe.get("slotSettings").and_then(|slots|slots.get(phase)).is_some())
            }))
             .filter(|c|self.bulk_visible_child(c)&&requested_picture(c,images,videos)&&!c.extra.contains_key("canvasOwner")
                && !self.locked(&c.track_id)&&self.timeline().track(&c.track_id).is_some_and(|t|t.visible)
                && (!selected_only||self.selection.contains(&c.id)))
            .map(|c|c.id.clone()).collect();
        if ids.is_empty(){self.notify("Select eligible original picture clips.",true);return;}
        let mut settings=serde_json::Map::new();
        if in_index != -2 { settings.insert("in".into(),make_slot(self,in_index,in_seconds)); }
        if out_index != -2 { settings.insert("out".into(),make_slot(self,out_index,out_seconds)); }
        let op=serde_json::json!({"action":"bulk_animation","mode":"in_out","clipIds":ids,
            "settings":settings});
        let first=self.timeline().clips.iter().filter(|c|ids.contains(&c.id)).map(|c|c.start).min_by(f64::total_cmp);
        let result=concat_api::native_production::NativeEditor::saved_preset_operation(self,&op,&serde_json::json!({}),Path::new(""),&[]);
        match result{
            Ok(_)=>{
                self.notify(if clear_phase.is_some() {"Selected animation phase cleared."} else {"IN / OUT motion applied."},false);
                if play {
                    if let Some(start)=first{
                        self.close_source();
                        if self.playing{self.pause();}
                        self.seek(start as f32);
                        self.play_toggle();
                    }
                }
            },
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
        if (9..30).contains(&index) || (45..59).contains(&index) {saved.canvas=canvas_controls(&canvas);saved.corners=f64::from(canvas.corner_radius).clamp(0.0,0.2);}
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
    pub fn clear_generated_motion_bulk(&mut self, images: bool, videos: bool, selected_only: bool) {
        if selected_only&&!self.production_transaction&&self.selected_parent_id().is_some(){
            if images||videos{self.apply_parent_motion(&serde_json::json!({"mode":"clear"}));}
            return;
        }
        if !images && !videos {
            self.notify("Choose Images or Video Clips first.", true);
            return;
        }
        if !self.gpu_bulk_ready() { return; }
        self.flush_commit();
        let selected: HashSet<_> = self.selection.iter().cloned().collect();
        if selected_only && selected.is_empty() {
            self.notify("Select timeline media before clearing an animation.", true);
            return;
        }
        let media = self.gpu_picture_media();
        let commands: Vec<_> = self.timeline().clips.iter()
            .filter(|clip| self.bulk_visible_child(clip) && requested_picture(clip, images, videos)
                && (!selected_only || selected.contains(&clip.id))
                && !self.locked(&clip.track_id)
                && self.timeline().track(&clip.track_id).is_some_and(|track| track.visible)
                && media.contains(clip.media_id.as_str())
                && concat_project::motion_preset::generated_ownership(clip).is_some_and(|owned|
                    !owned.recipe.as_ref().is_some_and(|recipe|recipe.get("slotSettings").is_some())))
            .map(|clip| Command::ClearGeneratedMotion {
                clip_id: clip.id.clone(),
                expected_keys: clip.keys.clone(),
            }).collect();
        if commands.is_empty() {
            self.notify("No owned generated animations to clear; manual keys and protected tracks are unchanged.", false);
            return;
        }
        let count = commands.len();
        self.apply(Command::Batch { commands });
        self.notify(&format!("Cleared {count} owned animation(s); manual keys and unrelated settings preserved."), false);
    }

    pub fn apply_animation_favourites(&mut self,pool:Vec<i32>,images:bool,videos:bool,selected_only:bool) {
        if selected_only&&!self.production_transaction&&self.selected_parent_id().is_some(){
            if !images&&!videos{return;}
            let indices:Vec<_>=pool.into_iter().filter(|i|animation_favourite_id(*i).is_some_and(|id|self.prefs.physics_motion_favourites.iter().any(|f|f==id))).collect();
            if indices.is_empty(){self.notify("Select at least one starred parent animation.",true);return;}
            let index=indices[fresh_draw()(indices.len())];
            let saved=self.animation_settings(index);
            let canvas=canvas_preset_index(index).is_some();
            let mut settings=if canvas{serde_json::to_value(saved.canvas)}else{serde_json::to_value(saved.physics)}.unwrap_or_default();
            if canvas{
                if saved.canvas.blur>0.0{self.notify("Canvas background blur is omitted on transparent compound parents; use a parent Blur effect.",false);}
                settings["corners"]=serde_json::json!(saved.corners);settings["blur"]=serde_json::json!(0.0);
            }
            else{settings["auto_fit"]=serde_json::json!(saved.canvas.auto_fit);}
            self.apply_parent_motion(&serde_json::json!({"mode":"preset","presetIndex":index,"settings":settings}));
            return;
        }
        if !images && !videos {self.notify("Choose Images or Video Clips first.",true);return;}
        if !self.gpu_bulk_ready() {return;}
        let permitted:Vec<_>=pool.into_iter().filter_map(|index|{
            let id=animation_favourite_id(index)?;
            if !self.prefs.physics_motion_favourites.iter().any(|f|f==id) {return None;}
            let preset=if (9..30).contains(&index) || (45..59).contains(&index) {
                MotionKind::Canvas(CanvasMotionPreset::from_index(if index>=45 {index-24}else{index-9})?)
            } else {animation_from_index(index)?};
            Some((preset,self.animation_settings(index)))
        }).collect();
        if permitted.is_empty() {self.notify("Select at least one starred animation for the Favorites pool.",true);return;}
        self.flush_commit();
        let selected:HashSet<_>=self.selection.iter().cloned().collect();
        if selected_only && selected.is_empty() {self.notify("Select eligible timeline media first.",true);return;}
        let media=self.gpu_picture_media();let frame=self.frame_seconds();
        let mut plans=Vec::new();
        let mut blocked=0usize;
        for clip in &self.timeline().clips {
            if !self.bulk_visible_child(clip) || !chosen_media_type(clip,images,videos) || (selected_only && !selected.contains(&clip.id))
                || self.locked(&clip.track_id) || self.timeline().track(&clip.track_id).is_none_or(|t|!t.visible)
                || !media.contains(clip.media_id.as_str()) {continue;}
            if !permitted.iter().any(|(preset,_)| animation_allowed(clip,*preset)) {
                blocked+=1; continue;
            }
            let Some(base)=concat_project::motion_preset::preset_base(clip,std::iter::empty()) else {continue;};
            let choices:Vec<_>=permitted.iter().filter(|(preset,_)| animation_allowed(clip,*preset)).filter_map(|(preset,settings)|{
                let (keys,style,recipe)=match preset {
                    MotionKind::Basic(p)=>{let mut c=settings.physics;
                        if settings.canvas.auto_fit { c.duration=1.0; c.speed=1.0; }
                        (p.keys_with(&base,frame,c.strength,c.duration,c.speed).ok()?.0.to_vec(),None,recipe(frame,c))}
                    MotionKind::Physics(p)=>{let mut c=settings.physics;
                        if settings.canvas.auto_fit { c.duration=1.0; }
                        (p.keys_with(&base,frame,c).ok()?.0,None,recipe(frame,c))},
                    MotionKind::Canvas(p)=>{
                        let mut controls=settings.canvas;
                        controls.seed=clip.id.bytes().fold(controls.seed,|h,b|h.wrapping_mul(31).wrapping_add(u64::from(b)));
                        let mask=if settings.corners>0.0 {self.project().media_by_id(&clip.media_id).and_then(|m|Some((m.width?,m.height?)))
                            .and_then(|(w,h)|concat_project::canvas_motion::rounded_mask(w,h,settings.corners))}else{None};
                        (p.keys(&base,frame,controls).ok()?,Some((controls.blur,mask)),recipe(frame,controls))
                    }
                };
                Some((GeneratedMotion {preset:*preset,keys,recipe},style))
            }).collect();
            if !choices.is_empty() {plans.push((clip,choices));}
        }
        let mut draw=fresh_draw();let mut commands=Vec::new();
        for (clip,choices) in plans {
            let (generated,style)=&choices[draw(choices.len())];
            commands.push(generated_motion_command(clip,generated,*style));
        }
        if commands.is_empty(){
            self.notify(&format!("No eligible animation targets. {blocked} skipped: Canvas Preset active and no Basic/Physics favorite selected. Manual keys and locked/hidden tracks are protected."),true);
            return;
        }
        let count=commands.len(); let revision=self.revision;
        self.apply(Command::Batch {commands});
        if self.revision!=revision {
            self.notify(&format!("Favorites animations: {count} applied, {blocked} skipped (Canvas Preset active; no compatible favorite)."),false);
        }
    }

    pub(super) fn publish_animation_timing(&self,app:&crate::ui::App) {
        use slint::ComponentHandle;
        let ui=app.global::<crate::ui::Keyframes>();
        let index=ui.get_animation_selected();
        if index < 0 {
            ui.set_animation_timing("No Animation selected. Apply Selected or Apply All clears only owned generated motion.".into());
            return;
        }
        let physics=PhysicsControls {strength:f64::from(ui.get_physics_strength()),duration:f64::from(ui.get_physics_duration()),speed:f64::from(ui.get_physics_speed()),intensity:f64::from(ui.get_physics_intensity())};
        let mut canvas=canvas_controls(&ui.get_canvas_motion());
        let smart=ui.get_smart_motion_mode() && canvas_preset_index(index).is_some();
        if smart{let scales=ui.get_smart_motion_scales();canvas.start_scale=f64::from(scales.start);canvas.middle_scale=f64::from(scales.peak);canvas.end_scale=f64::from(scales.end);}
        let scales=ui.get_smart_motion_scales();
        let extra=concat_project::canvas_motion::SmartMotionExtra{rotation_degrees:f64::from(scales.rotation),easing:u8::try_from(scales.easing).unwrap_or(255),bezier:[scales.x1,scales.y1,scales.x2,scales.y2].map(f64::from)};
        let auto_fit=canvas.auto_fit;
        let mut seconds=Vec::new();
        for clip in &self.timeline().clips {
            if !self.bulk_visible_child(clip) || !chosen_media_type(clip,ui.get_animation_images(),ui.get_animation_videos())
                || (ui.get_animation_scope()==1 && !self.selection.contains(&clip.id)) || self.locked(&clip.track_id)
                || self.timeline().track(&clip.track_id).is_none_or(|t|!t.visible) {continue;}
            if !smart && ((9..30).contains(&index) || (45..59).contains(&index))
                && concat_project::motion_preset::has_canvas_preset(clip) {continue;}
            if smart && concat_project::motion_preset::generated_ownership(clip).is_some_and(|owned|owned.style.is_some()){continue;}
            let Some(base)=concat_project::motion_preset::preset_base(clip,std::iter::empty()) else {continue;};
            let keys=if (9..30).contains(&index) || (45..59).contains(&index) {
                CanvasMotionPreset::from_index(if index>=45 {index-24}else{index-9})
                    .and_then(|p|if smart{p.smart_keys_with(&base,self.frame_seconds(),canvas,extra).ok()}else{p.keys(&base,self.frame_seconds(),canvas).ok()})
            }
                else {animation_from_index(index).and_then(|p|match p {
                    MotionKind::Basic(p)=>p.keys_with(&base,self.frame_seconds(),physics.strength,if auto_fit {1.0}else{physics.duration},if auto_fit {1.0}else{physics.speed}).ok().map(|k|k.0.to_vec()),
                    MotionKind::Physics(p)=>p.keys_with(&base,self.frame_seconds(),PhysicsControls {duration:if auto_fit {1.0}else{physics.duration},..physics}).ok().map(|k|k.0),_=>None})};
            if let Some(mut keys)=keys {
                keys.sort_by(|a,b|(a.property as u8).cmp(&(b.property as u8)).then_with(||a.at.total_cmp(&b.at)));
                let end=keys.windows(2).filter(|pair|pair[0].property==pair[1].property && (pair[0].value-pair[1].value).abs()>1e-10)
                    .map(|pair|pair[1].at*clip.duration).fold(0.0,f64::max);
                seconds.push(end);
            }
        }
        let min=seconds.iter().copied().fold(f64::INFINITY,f64::min);
        let max=seconds.iter().copied().fold(0.0,f64::max);
        let label=if seconds.is_empty() {"Effective timing: no eligible media in this scope.".into()}
            else if max-min>0.005 {format!("Effective motion ends at {min:.2}–{max:.2} s across {} eligible clips (visible-frame timing).",seconds.len())}
            else {format!("Effective motion ends at {max:.2} s (visible-frame timing, including delay/hold where applicable).")};
        ui.set_animation_timing(label.into());
    }

    pub fn apply_physics_bulk(
        &mut self, index: i32, mode: i32, images: bool, videos: bool,
        selected_only: bool, strength: f32, duration: f32, speed: f32, intensity: f32,
        auto_fit: bool,
    ) {
        let controls = PhysicsControls {
            strength: strength as f64, duration: duration as f64,
            speed: speed as f64, intensity: intensity as f64,
        };
        self.apply_physics_controls(index, mode, images, videos, selected_only, controls, auto_fit);
    }

    /// Shared native Basic/Physics execution, accepting validated native controls.
    pub(super) fn apply_physics_controls(
        &mut self, index: i32, mode: i32, images: bool, videos: bool,
        selected_only: bool, controls: PhysicsControls, auto_fit: bool,
    ) {
        if !images && !videos {
            self.notify("Select Images or Video Clips before applying animations.", true);
            return;
        }
        if !self.gpu_bulk_ready() {
            return;
        }
        let permitted: Vec<MotionKind> = match mode {
            0 => animation_from_index(index)
                .map(|preset| vec![preset])
                .unwrap_or_default(),
            2 => MOTION_PRESETS.into_iter().collect(),
            3 => MOTION_PRESETS.into_iter()
                .filter(|preset| self.prefs.physics_motion_favourites
                    .iter().any(|id| id == motion_id(*preset)))
                .collect(),
            _ => return,
        };
        if permitted.is_empty() {
            self.notify("Choose a valid animation or star a preset first.", true);
            return;
        }
        self.flush_commit();
        if selected_only&&!self.production_transaction&&self.selected_parent_id().is_some(){
            let preset=permitted[if mode==0{0}else{fresh_draw()(permitted.len())}];
            let Some(index)=(0..59).find(|i|animation_favourite_id(*i)==Some(motion_id(preset)))else{return;};
            let mut settings=serde_json::to_value(controls).unwrap_or_default();
            settings["auto_fit"]=serde_json::json!(auto_fit);
            self.apply_parent_motion(&serde_json::json!({"mode":"preset","presetIndex":index,"settings":settings}));return;
        }
        let selected: HashSet<String> = self.selection.iter().cloned().collect();
        if selected_only && selected.is_empty() {
            self.notify("Select at least one timeline clip first.", true);
            return;
        }
        let timeline = self.timeline();
        let frame = self.frame_seconds();
        let media = self.gpu_picture_media();
        let tracks: HashSet<_> = timeline.tracks.iter()
            .filter(|track| track.visible && !self.locked(&track.id))
            .map(|track| track.id.as_str())
            .collect();
        let mut plans: Vec<_> = timeline.clips.iter()
            .filter(|clip| self.bulk_visible_child(clip) && requested_picture(clip, images, videos)
                && tracks.contains(clip.track_id.as_str())
                && media.contains(clip.media_id.as_str())
                && (!selected_only || selected.contains(&clip.id)))
            .filter_map(|clip| {
                let target = (timeline.id.clone(), clip.id.clone());
                let held = self.bulk_motion.0.get(&target)
                    .map_or(&[][..], Vec::as_slice);
                let mut per_clip = if mode == 2 || mode == 3 {
                    varied_physics_controls(controls, &clip.id)
                } else { controls };
                if auto_fit { per_clip.duration = 1.0; }
                let (choices, old) =
                    motion_choices_with_controls(clip, frame, held, &permitted,
                        Some(per_clip), auto_fit)?;
                Some((clip, target, choices, old))
            })
            .collect();
        if plans.is_empty() {
            self.notify(&t("studio.randomNoGpuMotion"), true);
            return;
        }
        // Timeline order is canonical for adjacent-favourite avoidance.
        plans.sort_by(|a, b| a.0.start.total_cmp(&b.0.start)
            .then_with(|| a.0.id.cmp(&b.0.id)));
        let indices: Vec<usize> = if mode == 0 {
            vec![0; plans.len()]
        } else {
            let options: Vec<_> = plans.iter()
                .map(|(_, _, choices, old)| (choices.len(), *old))
                .collect();
            random_assignment(&options, fresh_draw())
        };
        let mut updates = Vec::new();
        let mut commands = Vec::new();
        let mut last_preset = None;
        for ((clip, target, choices, old), mut chosen) in plans.into_iter().zip(indices) {
            if mode == 3 && Some(choices[chosen].preset) == last_preset {
                if let Some(alternative) = choices.iter().position(|item|
                    Some(item.preset) != last_preset
                    && Some(item.preset) != old.and_then(|i| choices.get(i).map(|x| x.preset))) {
                    chosen = alternative;
                }
            }
            last_preset = Some(choices[chosen].preset);
            if old == Some(chosen) {
                continue;
            }
            let generated = choices[chosen].clone();
            commands.push(generated_motion_command(clip, &generated, None));
            updates.push((target, generated));
        }
        if commands.is_empty() {
            self.notify(&t("studio.randomGpuMotionUnchanged"), false);
            return;
        }
        let revision = self.revision;
        self.apply(Command::Batch { commands });
        if self.revision != revision {
            let count = updates.len();
            for (target, motion) in updates {
                self.bulk_motion.remember(target, motion);
            }
            self.notify(
                &tf("studio.randomGpuMotionApplied", &[&count.to_string()]),
                false,
            );
        }
    }

    /// Independent Smart Motion uses the same native authoring command as MCP.
    pub fn apply_smart_motion_bulk(&mut self, index: i32, mode:i32, images: bool, videos: bool,
        selected_only: bool, settings: crate::ui::CanvasMotionData,
        scales:crate::ui::SmartMotionScales, pool:&[i32]) {
        if !images && !videos { self.notify("Choose Images or Video Clips first.", true); return; }
        if !self.gpu_bulk_ready() { return; }
        if !matches!(mode,0|2|3|4){return;}
        let choices:Vec<_>=CanvasMotionPreset::ALL.into_iter().enumerate().filter_map(|(n,preset)|{
            let row=if n<21{n as i32+9}else{n as i32+24};
            let eligible=match mode{
                0=>n as i32==index,
                2=>true,
                3=>self.prefs.physics_motion_favourites.iter().any(|id|id==preset.id()),
                4=>pool.contains(&row)&&self.prefs.physics_motion_favourites.iter().any(|id|id==preset.id()),
                _=>false,
            };
            eligible.then_some((preset,row))
        }).collect();
        if choices.is_empty(){self.notify("Choose an eligible Smart Motion favorite.",true);return;}
        let mut controls=canvas_controls(&settings);
        controls.start_scale=f64::from(scales.start);
        controls.middle_scale=f64::from(scales.peak);
        controls.end_scale=f64::from(scales.end);
        let extra=concat_project::canvas_motion::SmartMotionExtra{rotation_degrees:f64::from(scales.rotation),easing:u8::try_from(scales.easing).unwrap_or(255),bezier:[scales.x1,scales.y1,scales.x2,scales.y2].map(f64::from)};
        if !controls.valid_smart()||!extra.valid(){self.notify("Invalid Smart Motion settings.",true);return;}
        if selected_only&&!self.production_transaction&&self.selected_parent_id().is_some(){
            let (_,row)=choices[if mode==0{0}else{fresh_draw()(choices.len())}];
            let parent_controls=if matches!(mode,3|4){
                let saved=self.animation_settings(row);
                let [start,peak,end]=self.smart_motion_scales(row);
                CanvasMotionControls{start_scale:start,middle_scale:peak,end_scale:end,..saved.canvas}
            }else{controls};
            let mut raw=serde_json::to_value(parent_controls).unwrap_or_default();
            let parent_extra=if matches!(mode,3|4){self.smart_motion_extra(row)}else{extra};
            if let Some(fields)=raw.as_object_mut(){fields.remove("blur");fields.insert("smart_extra".into(),serde_json::json!(parent_extra));}
            self.apply_parent_motion(&serde_json::json!({"mode":"smart_preset","presetIndex":row,"settings":raw}));
            return;
        }
        self.flush_commit();
        let selected:HashSet<_>=self.selection.iter().cloned().collect();
        let media=self.gpu_picture_media();
        let frame=self.frame_seconds();
        let mut commands=Vec::new();
        let mut blocked=0usize;
        let mut draw=fresh_draw();
        let mut previous=None;
        for clip in &self.timeline().clips {
            if !self.bulk_visible_child(clip) || !requested_picture(clip,images,videos)
                || self.locked(&clip.track_id) || self.timeline().track(&clip.track_id).is_none_or(|t|!t.visible)
                || !media.contains(clip.media_id.as_str()) || (selected_only&&!selected.contains(&clip.id)){continue;}
            let mut picked=if mode==0{0}else{draw(choices.len())};
            if choices.len()>1 && previous==Some(picked){picked=(picked+1)%choices.len();}
            previous=Some(picked);
            let (preset,row)=choices[picked];
            let mut per_clip=if matches!(mode,3|4){
                let saved=self.animation_settings(row);
                let [start,peak,end]=self.smart_motion_scales(row);
                CanvasMotionControls{start_scale:start,middle_scale:peak,end_scale:end,..saved.canvas}
            }else{controls};
            per_clip.seed=clip.id.bytes().fold(per_clip.seed.wrapping_add(0xcbf29ce484222325),|h,b|(h^u64::from(b)).wrapping_mul(0x100000001b3));
            let per_extra=if matches!(mode,3|4){self.smart_motion_extra(row)}else{extra};
            match preset.smart_command_with(clip,frame,per_clip,per_extra){
                Ok(command)=>commands.push(command),
                Err(_)=>blocked+=1,
            }
        }
        if blocked>0 {
            self.notify(&format!("Smart Motion refused: {blocked} target(s) have protected motion or invalid timing. Resolve them before applying."),true);
            return;
        }
        if commands.is_empty(){self.notify("No eligible Smart Motion targets.",true);return;}
        let count=commands.len();
        let revision=self.revision;
        self.apply(Command::Batch{commands});
        if self.revision!=revision{self.notify(&format!("Smart Motion: {count} applied; background and mask preserved."),false);}
    }

    /// Native multi-channel inset motion, with independent backdrop and one undo step.
    pub fn apply_canvas_motion_bulk(&mut self, index: i32, mode: i32, images: bool,
        videos: bool, selected_only: bool, settings: crate::ui::CanvasMotionData) {
        let controls = canvas_controls(&settings);
        let corners = concat_project::animation_settings::ui_endpoint(settings.corner_radius, 0.0, 0.2);
        self.apply_canvas_motion_controls(index, mode, images, videos, selected_only, controls, corners);
    }

    /// Shared native execution path for GUI and live MCP (no UI round-trip).
    pub(super) fn apply_canvas_motion_controls(&mut self, index: i32, mode: i32,
        images: bool, videos: bool, selected_only: bool, controls: CanvasMotionControls, corners: f64) {
        if !corners.is_finite() || !(0.0..=0.2).contains(&corners) {self.notify("Invalid foreground corner radius.",true);return;}
        if !images && !videos { self.notify("Select Images or Video Clips first.", true); return; }
        if !controls.valid() || !matches!(mode, 0 | 2 | 3) { self.notify("Invalid Canvas Motion settings.", true); return; }
        if !self.gpu_bulk_ready() { return; }
        let permitted: Vec<_> = CanvasMotionPreset::ALL.into_iter().filter(|preset|
            (mode != 0 || Some(*preset) == CanvasMotionPreset::from_index(index))
            && (mode != 3 || self.prefs.physics_motion_favourites.iter().any(|id| id == preset.id()))).collect();
        if permitted.is_empty() { self.notify("Choose a Canvas Motion preset or star one first.", true); return; }
        if selected_only&&!self.production_transaction&&self.selected_parent_id().is_some(){
            let preset=permitted[if mode==0{0}else{fresh_draw()(permitted.len())}];
            let Some(index)=(0..59).find(|i|animation_favourite_id(*i)==Some(preset.id()))else{return;};
            let mut settings=serde_json::to_value(controls).unwrap_or_default();
            settings["corners"]=serde_json::json!(corners);
            if controls.blur>0.0{self.notify("Canvas background blur is omitted on transparent compound parents; use a parent Blur effect.",false);}
            settings["blur"]=serde_json::json!(0.0);
            self.apply_parent_motion(&serde_json::json!({"mode":"preset","presetIndex":index,"settings":settings}));return;
        }
        let selected: HashSet<_> = self.selection.iter().cloned().collect();
        if selected_only && selected.is_empty() { self.notify("Select at least one timeline clip.", true); return; }
        let timeline = self.timeline(); let frame = self.frame_seconds(); let media = self.gpu_picture_media();
        let mut plans = Vec::new();
        let mut blocked=0usize;
        for clip in &timeline.clips {
            if !self.bulk_visible_child(clip) || !requested_picture(clip, images, videos) || self.locked(&clip.track_id)
                || timeline.track(&clip.track_id).is_none_or(|t| !t.visible)
                || !media.contains(clip.media_id.as_str()) || (selected_only && !selected.contains(&clip.id)) { continue; }
            if concat_project::motion_preset::has_canvas_preset(clip) {
                blocked+=1; continue;
            }
            let target = (timeline.id.clone(), clip.id.clone());
            let previous = self.bulk_motion.0.get(&target).and_then(|held|
                held.iter().find(|held| held.keys == clip.keys));
            let held = self.bulk_motion.0.get(&target).map_or(&[][..], Vec::as_slice);
            let Some(base) = concat_project::motion_preset::preset_base(clip, held.iter().map(|motion| motion.keys.as_slice())) else { continue; };
            let mut per_clip = controls;
            per_clip.seed = clip.id.bytes().fold(controls.seed.wrapping_add(0xcbf29ce484222325), |h,b| (h ^ u64::from(b)).wrapping_mul(0x100000001b3));
            let choices: Vec<_> = permitted.iter().filter_map(|preset|
                preset.keys(&base, frame, per_clip).ok().map(|keys|
                    GeneratedMotion { preset: MotionKind::Canvas(*preset), keys, recipe: recipe(frame,per_clip) })).collect();
            if choices.is_empty() { continue; }
            let old = previous.and_then(|old| choices.iter().position(|candidate| candidate == old));
            plans.push((clip, target, choices, old));
        }
        plans.sort_by(|a,b|a.0.start.total_cmp(&b.0.start).then_with(||a.0.id.cmp(&b.0.id)));
        let picks = if mode == 0 { vec![0; plans.len()] } else {
            random_assignment(&plans.iter().map(|p|(p.2.len(),p.3)).collect::<Vec<_>>(), fresh_draw())
        };
        let mut commands = Vec::new(); let mut updates = Vec::new();
        for ((clip, target, choices, _old), chosen) in plans.into_iter().zip(picks) {
            let generated = choices[chosen].clone();
            let mask = if corners > 0.0 {
                self.project().media_by_id(&clip.media_id).and_then(|m| Some((m.width?, m.height?)))
                    .and_then(|(w,h)| concat_project::canvas_motion::rounded_mask(w,h,corners))
            } else { None };
            // Style-only changes are real updates even when movement keys match.
            commands.push(generated_motion_command(clip, &generated, Some((controls.blur, mask))));
            updates.push((target,generated));
        }
        if commands.is_empty() {
            self.notify(&format!("No eligible media. {blocked} skipped: Canvas Preset already applied. Manual or unrecognized keyframes and locked/hidden tracks are protected."),true);
            return;
        }
        let count=commands.len(); let revision=self.revision;
        self.apply(Command::Batch {commands});
        if self.revision!=revision {
            for (target,motion) in updates {self.bulk_motion.remember(target,motion);}
            self.notify(&format!("Canvas Animation: {count} applied, {blocked} skipped (Canvas Preset active)."),false);
        }
    }

    /// Kept as compatibility callbacks for older Animations-tab clients.
    pub fn apply_random_gpu_motion(&mut self) {
        self.apply_bulk_gpu_motion(1, true, true, false);
    }

    pub fn apply_random_favourite_gpu_motion(&mut self) {
        self.apply_bulk_gpu_motion(2, true, true, false);
    }

    /// Modes: 0 = same preset to all, 1 = random compatible animations,
    /// 2 = random starred physics animations. Target types are independent.
    /// The command batch is deliberately one undo/redo unit.
    pub fn apply_bulk_gpu_motion(
        &mut self, mode: i32, images: bool, videos: bool, selected_only: bool,
    ) {
        self.apply_bulk_gpu_motion_with_preset(mode, 0, images, videos, selected_only);
    }

    /// For Apply-to-All the caller selects one catalogue animation (0–8);
    /// random modes ignore the index. Agent 4 can reuse this contract.
    pub fn apply_bulk_gpu_motion_with_preset(
        &mut self, mode: i32, preset: i32,
        images: bool, videos: bool, selected_only: bool,
    ) {
        if selected_only&&!self.production_transaction&&self.selected_parent_id().is_some(){
            if !images&&!videos{return;}
            let indices:Vec<_>=(0..59).filter(|i|animation_from_index(*i).is_some()&&(mode!=0||*i==preset)&&(mode!=2||animation_favourite_id(*i).is_some_and(|id|self.prefs.physics_motion_favourites.iter().any(|f|f==id)))).collect();
            if indices.is_empty()||!(0..=2).contains(&mode){self.notify("No eligible parent motion presets.",true);return;}
            let index=indices[fresh_draw()(indices.len())];
            self.apply_parent_motion(&serde_json::json!({"mode":"preset","presetIndex":index}));
            return;
        }
        if mode == 0 && animation_from_index(preset).is_none() {
            self.notify("Choose a supported animation preset.", true);
            return;
        }
        if !images && !videos {
            self.notify("Choose Images, Video Clips, or both before bulk editing.", true);
            return;
        }
        if !(0..=2).contains(&mode) {
            self.notify("Unknown bulk animation action.", true);
            return;
        }
        let selected: HashSet<String> = self.selection.iter().cloned().collect();
        if selected_only && selected.is_empty() {
            self.notify("Select one or more timeline media clips first.", true);
            return;
        }
        if !self.gpu_bulk_ready() {
            return;
        }
        let favourites_only = mode == 2;
        let permitted: Vec<MotionKind> = MOTION_PRESETS
            .into_iter()
            .filter(|preset| !favourites_only || self.prefs.physics_motion_favourites
                .iter().any(|id| id == motion_id(*preset)))
            .collect();
        if permitted.is_empty() {
            self.notify("Star at least one physics animation first.", true);
            return;
        }
        let timeline = self.timeline();
        let frame = self.frame_seconds();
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
                self.bulk_visible_child(clip) && chosen_media_type(clip, images, videos)
                    && (!selected_only || selected.contains(&clip.id))
                    && tracks.contains(clip.track_id.as_str())
                    && media.contains(clip.media_id.as_str())
            })
            .filter_map(|clip| {
                let target = (timeline.id.clone(), clip.id.clone());
                let held = self.bulk_motion.0.get(&target).map_or(&[][..], Vec::as_slice);
                let (choices, old) = motion_choices(clip, frame, held, &permitted)?;
                Some((clip, target, choices, old))
            })
            .collect();
        // On short clips a preset may have no valid keyframe span.
        // Omit only that target rather than misindexing another animation.
        let chosen_preset = if mode == 0 { animation_from_index(preset) } else { None };
        plans.retain(|(_, _, choices, _)| chosen_preset.is_none_or(|wanted|
            choices.iter().any(|motion| motion.preset == wanted)));
        // Never depend on HashMap/track traversal ordering when applying
        // adjacent favourites: the media sequence must define that order.
        plans.sort_by(|a, b| a.0.start.total_cmp(&b.0.start)
            .then_with(|| a.0.id.cmp(&b.0.id)));
        if plans.is_empty() {
            self.notify(&t("studio.randomNoGpuMotion"), true);
            return;
        }
        let options: Vec<_> = plans.iter()
            .map(|(_, _, choices, old)| (choices.len(), *old))
            .collect();
        let picks = if let Some(wanted) = chosen_preset {
            plans.iter().map(|(_, _, choices, _)|
                choices.iter().position(|entry| entry.preset == wanted).unwrap_or(0))
                .collect()
        } else {
            random_assignment(&options, fresh_draw())
        };
        let mut updates = Vec::new();
        let mut commands = Vec::new();
        let mut last_preset = None;
        for ((clip, target, choices, old), mut chosen) in plans.into_iter().zip(picks) {
            if favourites_only && Some(choices[chosen].preset) == last_preset {
                if let Some(alternative) = choices.iter().position(|entry|
                    Some(entry.preset) != last_preset && Some(entry.preset) !=
                    old.and_then(|index| choices.get(index).map(|item| item.preset))) {
                    chosen = alternative;
                } else if let Some(alternative) = choices.iter().position(|entry|
                    Some(entry.preset) != last_preset) {
                    chosen = alternative;
                }
            }
            last_preset = Some(choices[chosen].preset);
            if old == Some(chosen) {
                continue;
            }
            let generated = choices[chosen].clone();
            commands.push(generated_motion_command(clip, &generated, None));
            updates.push((target, generated));
        }
        if commands.is_empty() {
            self.notify(&t("studio.randomGpuMotionUnchanged"), false);
            return;
        }
        let revision = self.revision;
        self.apply(Command::Batch { commands });
        if self.revision != revision {
            let count = updates.len();
            for (target, motion) in updates {
                self.bulk_motion.remember(target, motion);
            }
            self.notify(&tf("studio.randomGpuMotionApplied", &[&count.to_string()]), false);
        }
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
                    Some(Command::FrameClip {clip_id:clip.id.clone(),framing:if mode==4 {concat_project::model::Framing::Fit}else{concat_project::model::Framing::Fill},at:0.0})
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
        assert_eq!(animation_favourite_id(59), None);
        let ids: HashSet<_> = (0..59).map(|index| animation_favourite_id(index).unwrap()).collect();
        assert_eq!(ids.len(), 59, "all persisted animation IDs must remain unique");
        for canvas_index in 0..35 {
            let card_index = if canvas_index < 21 { canvas_index+9 } else { canvas_index+24 };
            assert_eq!(animation_favourite_id(card_index),
                CanvasMotionPreset::from_index(canvas_index).map(CanvasMotionPreset::id));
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
    fn mixed_animation_favorites_filter_by_clip_not_by_entire_pool() {
        let mut clip = Clip::blank("c1", "t1", ClipKind::Video, "picture", 0.0, 2.0);
        let pool = [MotionKind::Basic(MotionPreset::PushIn),
            MotionKind::Physics(PhysicsPreset::SpringZoom),
            MotionKind::Canvas(CanvasMotionPreset::ALL[0])];
        assert_eq!(pool.iter().filter(|p| animation_allowed(&clip, **p)).count(), 3);
        for marker in ["canvasPreset", concat_project::canvas_viewport::KEY] {
            clip.extra.clear();
            clip.extra.insert(marker.into(), serde_json::json!({}));
            let allowed: Vec<_> = pool.iter().copied().filter(|p| animation_allowed(&clip,*p)).collect();
            assert_eq!(allowed, pool[..2]);
            assert!(!animation_allowed(&clip,pool[2]));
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
        let rows: Vec<i32> = (9..=29).chain(45..=58).collect();
        let mapped: Vec<_> = rows.iter().map(|&row| canvas_preset_index(row).unwrap()).collect();
        assert_eq!(mapped, (0..35).collect::<Vec<_>>());
        for row in rows {
            assert_eq!(animation_favourite_id(row), CanvasMotionPreset::from_index(canvas_preset_index(row).unwrap()).map(CanvasMotionPreset::id));
        }
        for row in [-1, 0, 8, 30, 44, 59] { assert_eq!(canvas_preset_index(row), None); }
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
