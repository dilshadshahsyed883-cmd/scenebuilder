// SPDX-License-Identifier: AGPL-3.0-or-later
//! Derived, transition-owned audio. No authored audio clips or tracks.
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::{ClipKind, ExportClip, FrameRate, resolve_transitions_with_audio};
use concat_project::model::Timeline;
use crate::sfx_catalogue::{Sound, SOUNDS, wave};
use concat_media::samples::{AudioDecoder, AudioOptions, SampleFormat};

#[derive(Clone, Copy)]
enum Motion { Sweep, Impact, Glitch, Soft }

/// A timing record emitted by the visual resolver, never a shader input.
pub(crate) struct ResolvedCue {
    pub start: crate::Rational,
    pub end: crate::Rational,
    pub id: String,
    pub params: BTreeMap<String, f64>,
    pub muted: bool,
}

/// An ephemeral render cue. Parent-owned cues carry a stable ID derived from
/// the persisted incoming surface; ordinary clip-transition cues retain their
/// existing chronological IDs in the preview transport.
pub struct GeneratedCue {
    /// Stable transport ID for parent-owned cues; absent for legacy clip cues.
    pub generated_id: Option<String>,
    /// The audio-only clip consumed by the existing render and audio pipelines.
    pub clip: ExportClip,
}

struct OwnedCue {
    span: ResolvedCue,
    generated_id: Option<String>,
}

// Match actual visual families, including native non-shader fallbacks.
// Unknown/custom effects and the gentlest visual blends may remain silent.
fn choice(id: &str, duration: f64) -> Option<(Sound, Motion)> {
    use Motion::*;
    let (name, motion) = match id {
        "zoom" | "concat.smooth-zoom" =>
            (if duration > 0.9 {"sfx.pack-whoosh-05"} else {"sfx.pack-whoosh-01"}, Sweep),
        "concat.twinkle-zoom" => ("sfx.pack-transition-07", Sweep),
        "concat.warp-portal" => ("sfx.pack-transition-04", Sweep),
        "push" | "wipe-left" | "wipe-right" | "concat.push" | "concat.linear-wipe" |
        "concat.motion-blur-slide" | "concat.pulse-wipe" | "concat.diagonal-wipe" |
        "concat.door-reveal" =>
            (if duration < 0.35 {"sfx.pack-whoosh-04"} else {"sfx.pack-transition-01"}, Sweep),
        "concat.clock-wipe" => ("sfx.pack-whoosh-06", Soft),
        "concat.crosswarp" | "concat.linear-blur" => ("sfx.pack-whoosh-01", Sweep),
        "concat.flip" | "concat.swap" => ("sfx.pack-whoosh-02", Sweep),
        "concat.ripple" => ("sfx.pack-whoosh-06", Soft),
        "concat.cube" => ("sfx.pack-whoosh-02", Sweep),
        "concat.iris" => ("sfx.pack-whoosh-08", Soft),
        "concat.film-burn" => ("sfx.pack-impact-04", Impact),
        "concat.light-leak-transition" => ("sfx.pack-whoosh-03", Sweep),
        "concat.zoom-blur-transition" => ("sfx.pack-whoosh-01", Sweep),
        "concat.wispy-wipe" | "concat.brush-stroke" | "concat.page-curl" |
        "concat.paper-unfold" | "concat.blur-dissolve" =>
            ("sfx.whoosh", Soft),
        "concat.shake-flash" => ("sfx.impact", Impact),
        "concat.heat-flash" => ("sfx.pack-impact-04", Impact),
        "concat.comic-cut" => ("sfx.pack-pop-01", Impact),
        "concat.shards-scatter" => ("sfx.pack-impact-01", Impact),
        "concat.matrix-scan" | "concat.cyber-beehive" | "concat.starlink-fence" =>
            ("sfx.pack-transition-03", Glitch),
        "concat.ghost-radio" | "concat.violet-fuzz" => ("sfx.pack-riser-08", Glitch),
        "concat.explosion-glitch" | "concat.red-chaos" => ("sfx.pack-impact-03", Impact),
        "concat.torn-paper" | "concat.paper-rip-vertical" |
        "concat.paper-rip-diagonal" | "concat.double-paper-tear" =>
            ("sfx.pack-whoosh-07", Soft),
        "fade-black" | "fade-white" | "concat.fade-black" | "concat.fade-white" |
        "concat.dip-to-color" => ("sfx.whoosh", Soft),
        "cross-fade" | "concat.cross-dissolve" | "concat.image-blend" |
        "concat.ink-drying" | "concat.liquid-melt" | "concat.burning-flame" => return None,
        _ => return None,
    };
    SOUNDS.iter().copied().find(|s| s.id == name).map(|s| (s, motion))
}

// Cache verified file identities for this process, with a bounded entry count.
// Recheck metadata on every access; changed/missing files are verified again.
type Stamp = (u64, SystemTime);
static VERIFIED: OnceLock<Mutex<HashMap<PathBuf, Stamp>>> = OnceLock::new();

fn stamp(path: &Path) -> Option<Stamp> {
    let m = fs::symlink_metadata(path).ok()?;
    if !m.is_file() || m.file_type().is_symlink() { return None; }
    Some((m.len(), m.modified().ok()?))
}

// A private per-project cache of immutable built-ins; never overwrites a
// user file or follows a pre-existing symlink. Failure is intentional silence.
fn materialize(project: &Path, sound: Sound) -> Option<PathBuf> {
    let project = project.canonicalize().ok()?;
    let root = project.join(".transition-sfx-v1");
    match fs::create_dir(&root) {
        Ok(()) => {},
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {},
        Err(_) => return None,
    }
    let info = fs::symlink_metadata(&root).ok()?;
    if !info.is_dir() || info.file_type().is_symlink() || root.canonicalize().ok()?.parent()? != project {
        return None;
    }
    let path = root.join(format!("{}.wav", sound.id));
    let verified = VERIFIED.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(current) = stamp(&path) {
        if verified.lock().ok()?.get(&path) == Some(&current) {
            return Some(path);
        }
    }
    let bytes = wave(sound);
    match OpenOptions::new().write(true).create_new(true).open(&path) {
        Ok(mut file) => {
            if file.write_all(&bytes).is_err() || file.sync_all().is_err() {
                drop(file);
                let _ = fs::remove_file(&path);
                return None;
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let meta = fs::symlink_metadata(&path).ok()?;
            if !meta.is_file() || meta.file_type().is_symlink() ||
                meta.len() != bytes.len() as u64 || fs::read(&path).ok()? != bytes {
                return None;
            }
        },
        Err(_) => return None,
    }
    if let Some(current) = stamp(&path) {
        if let Ok(mut cache) = verified.lock() {
            if cache.len() >= 512 { cache.clear(); }
            cache.insert(path.clone(), current);
        }
    }
    Some(path)
}

// Use the same resolved package defaults as the visual shader. Creative
// masks use the same pow progress remap (and optional symmetric smoothstep).
// The selected anchor is the midpoint of the visual sweep, not an arbitrary
// fixed time in the authored transition.
fn accent(span: &ResolvedCue, params: &BTreeMap<String, f64>) -> f64 {
    if matches!(span.id.as_str(), "concat.smooth-zoom" | "concat.motion-blur-slide" |
        "concat.blur-dissolve" | "concat.dip-to-color" | "concat.diagonal-wipe" |
        "concat.door-reveal" | "concat.torn-paper" | "concat.paper-rip-vertical" |
        "concat.paper-rip-diagonal" | "concat.double-paper-tear" | "concat.page-curl" |
        "concat.paper-unfold" | "concat.wispy-wipe" | "concat.brush-stroke") {
        let speed = params.get("speed").copied().filter(|x| x.is_finite())
            .unwrap_or(1.0).clamp(0.25, 4.0);
        return 0.5_f64.powf(speed);
    }
    0.5
}

#[derive(Clone, Copy)]
struct Profile { seconds: f64, accent: f64, rms: f64 }

// Decode the short, immutable library sounds using the existing media
// decoder. Never decode entire user recordings on the GUI edit path.
// A 10 ms energy window identifies the perceptual accent more reliably
// than a single potentially spurious sample peak. Cache by sound identity.
static PROFILES: OnceLock<Mutex<HashMap<&'static str, Profile>>> = OnceLock::new();

fn profile(path: &Path, sound: Sound) -> Option<Profile> {
    let cache = PROFILES.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(p) = cache.lock().ok()?.get(sound.id).copied() { return Some(p); }
    let mut decoder = AudioDecoder::open(path, &AudioOptions {
        rate: 48_000, channels: 2, format: SampleFormat::F32,
        ..AudioOptions::default()
    }).ok()?;
    let mut total = 0usize;
    let mut filled = 0usize;
    let mut energy = 0.0_f64;
    let mut sum = 0.0_f64;
    let mut best = 0.0_f64;
    let mut peak_at = 0.0_f64;
    const WINDOW: usize = 960; // 10 ms, interleaved stereo
    while let Some(chunk) = decoder.next_f32().ok()? {
        for sample in chunk {
            if total >= 48_000 * 2 * 30 { return None; }
            let v = f64::from(sample);
            if !v.is_finite() { return None; }
            energy += v * v;
            sum += v * v;
            total += 1;
            filled += 1;
            if filled == WINDOW {
                if energy / filled as f64 > best {
                    best = energy / filled as f64;
                    peak_at = (total - filled / 2) as f64 / 96_000.0;
                }
                filled = 0;
                energy = 0.0;
            }
        }
    }
    if filled > 0 && energy / filled as f64 > best {
        peak_at = (total - filled / 2) as f64 / 96_000.0;
    }
    if total == 0 || sum <= 0.0 { return None; }
    let p = Profile {
        seconds: total as f64 / 96_000.0,
        accent: peak_at,
        rms: (sum / total as f64).sqrt(),
    };
    if let Ok(mut cached) = cache.lock() { cached.insert(sound.id, p); }
    Some(p)
}

// Bounded, cached short-window analysis of the authored sound near a cue.
// Reuse the renderer's speed-curve pieces and volume envelopes, and the
// existing FFmpeg decoder. No whole-recording scan on a GUI edit.
#[derive(Clone, Hash, PartialEq, Eq)]
struct AnalysisKey {
    path: String,
    stream: Option<u32>,
    stamp: Stamp,
    first: u64,
    frames: u64,
    chain: String,
}

static AUTHORED_LEVELS: OnceLock<Mutex<HashMap<AnalysisKey, f64>>> = OnceLock::new();
const ANALYSIS_RATE: u32 = 16_000;
const MAX_ANALYSIS_WINDOWS: usize = 16;
const ANALYSIS_FRAMES: u64 = 12_000; // 750 ms of source audio

fn decoded_rms(key: &AnalysisKey) -> Option<f64> {
    let cache = AUTHORED_LEVELS.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(level) = cache.lock().ok()?.get(key).copied() { return Some(level); }
    let rate = f64::from(ANALYSIS_RATE);
    let mut decoder = AudioDecoder::open(Path::new(&key.path), &AudioOptions {
        start: Some(key.first as f64 / rate),
        duration: Some(key.frames as f64 / rate),
        rate: ANALYSIS_RATE, channels: 2, format: SampleFormat::F32,
        stream: key.stream.map(|s| s as usize),
        filters: if key.chain.is_empty() { Vec::new() } else { vec![key.chain.clone()] },
    }).ok()?;
    let limit = (key.frames * 2) as usize;
    let mut count = 0usize;
    let mut energy = 0.0_f64;
    while count < limit {
        let Some(chunk) = decoder.next_f32().ok()? else { break; };
        for sample in chunk.into_iter().take(limit - count) {
            let sample = f64::from(sample);
            if !sample.is_finite() { return None; }
            energy += sample * sample;
            count += 1;
        }
    }
    if count == 0 { return None; }
    let rms = (energy / count as f64).sqrt();
    // Cache only if the file did not change during the read.
    if fs::metadata(&key.path).ok().and_then(|m| Some((m.len(), m.modified().ok()?))) == Some(key.stamp) {
        if let Ok(mut values) = cache.lock() {
            if values.len() >= 1024 { values.clear(); }
            values.insert(key.clone(), rms);
        }
    }
    Some(rms)
}

fn occupied_level(clip: &ExportClip, start: f64, stop: f64,
                  used: &mut HashSet<AnalysisKey>) -> f64 {
    let left = start.max(clip.start);
    let right = stop.min(clip.start + clip.duration);
    if right <= left || clip.duration <= 0.0 { return 0.0; }
    let mid = (left + right) * 0.5;
    let local = mid - clip.start;
    let track = crate::volume_track(clip);
    let mut gain = track.value_at((local / clip.duration).clamp(0.0, 1.0), clip.volume).max(0.0);
    if clip.fade_in > 0.0 { gain *= (local / clip.fade_in).clamp(0.0, 1.0); }
    if clip.fade_out > 0.0 { gain *= ((clip.duration - local) / clip.fade_out).clamp(0.0, 1.0); }
    if !gain.is_finite() || gain <= 0.0 { return 0.0; }

    let level = (|| -> Option<f64> {
        let metadata = fs::metadata(&clip.path).ok()?;
        if !metadata.is_file() { return None; }
        let stamp = (metadata.len(), metadata.modified().ok()?);
        let pieces = crate::audio_pieces(clip);
        let piece = pieces.iter().find(|p| mid >= p.start && mid < p.start + p.duration)?;
        let rate = f64::from(ANALYSIS_RATE);
        let source_mid = piece.source_start + (mid - piece.start) * piece.speed;
        let source_lo = piece.source_start.max(0.0);
        let source_hi = piece.source_start + piece.duration * piece.speed;
        if !source_mid.is_finite() || !source_hi.is_finite() || source_hi <= source_lo { return None; }
        // Snap windows to 250 ms source buckets where possible, staying
        // within the actual speed piece (including a short trimmed clip).
        let width = (source_hi - source_lo).min(ANALYSIS_FRAMES as f64 / rate);
        let first = ((source_mid - width * 0.5) * 4.0).floor() / 4.0;
        let first = first.clamp(source_lo, (source_hi - width).max(source_lo));
        let frames = ((width * rate).floor() as u64).min(ANALYSIS_FRAMES);
        if frames < 80 { return None; }
        let key = AnalysisKey {
            path: clip.path.clone(), stream: clip.audio_stream, stamp,
            first: (first * rate).round() as u64, frames,
            chain: clip.filter_chain.clone(),
        };
        // Limit distinct windows per derivation, whether cached or not,
        // so the fallback policy does not depend on cache warmth.
        if !used.contains(&key) && used.len() >= MAX_ANALYSIS_WINDOWS { return None; }
        used.insert(key.clone());
        decoded_rms(&key)
    })();
    // RMS is not a calibrated LUFS measurement. Translate local source
    // energy to an occupancy factor, with a conservative gain-only fallback.
    level.map(|rms| (rms / 0.15).clamp(0.0, 4.0) * gain)
        .unwrap_or_else(|| if clip.filter_chain.is_empty() { gain } else { gain.max(1.0) })
}

// Subtract on the exact frame grid before converting to seconds. Only a
// project-end trim can be fractional, and it must not extend the cue.
fn cue_bounds(span: &ResolvedCue, project_end: f64) -> (f64, f64) {
    let start = span.start.max(crate::Rational::ZERO);
    let trim = (span.end.as_f64() - project_end).max(0.0);
    (start.as_f64(), (span.end - start).as_f64() - trim)
}

/// Derive a fresh audio-only render list from the real resolved visual spans.
/// Reapplying, moving, replacing, undoing or clearing a transition cannot
/// leave an orphan: the resolved transition list is the sole owner.
pub fn cues(clips: &[ExportClip], rate_num: i64, rate_den: i64, project: &Path) -> Vec<ExportClip> {
    cues_impl(clips, None, rate_num, rate_den, project)
        .into_iter().map(|generated| generated.clip).collect()
}

/// Derive ordinary and parent-owned cues in one pass so both render paths
/// receive the same timing, ducking and gain decisions. Parent cue IDs are
/// stable across persistence and edits because they follow the incoming
/// surface identity stored by the compound engine.
pub fn cues_with_parent_transitions(
    clips: &[ExportClip],
    timeline: &Timeline,
    rate_num: i64,
    rate_den: i64,
    project: &Path,
) -> Vec<GeneratedCue> {
    cues_impl(clips, Some(timeline), rate_num, rate_den, project)
}

/// Compatibility wrapper for callers that need only parent-generated clips.
/// Use `cues_with_parent_transitions` when the stable transport identity is needed.
pub fn parent_cues(
    clips: &[ExportClip],
    timeline: &Timeline,
    rate_num: i64,
    rate_den: i64,
    project: &Path,
) -> Vec<ExportClip> {
    cues_with_parent_transitions(clips, timeline, rate_num, rate_den, project)
        .into_iter()
        .filter(|cue| cue.generated_id.is_some())
        .map(|cue| cue.clip)
        .collect()
}

/// The stable transport identity follows the incoming surface ID. Retiming,
/// resizing, undo/redo and replacing the transition preserve its owner; a
/// duplicated surface receives a new ID from the compound copy contract.
fn stable_parent_cue_id(incoming_id: &str) -> String {
    // FNV-1a is deliberately specified here rather than using DefaultHasher,
    // whose output is not a persistence contract.
    let mut hash = 0xcbf29ce484222325_u64;
    for byte in incoming_id.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("__transition_sfx_cue_{hash:016x}")
}

/// Resolve canonical parent records to their exact frame-grid transition
/// spans. The compound contract validates endpoint identity, surface timing
/// and every visible ancestor window before an audio cue is admitted.
fn parent_transition_spans(timeline: &Timeline, rate: FrameRate) -> Vec<OwnedCue> {
    let records = match concat_project::compound::parent_transitions(timeline) {
        Ok(records) if !records.is_empty() => records,
        _ => return Vec::new(),
    };
    if concat_project::compound::validate_parent_contract(timeline).is_err() {
        return Vec::new();
    }

    let mut result = Vec::with_capacity(records.len());
    for record in records.values() {
        let Ok(boundary) = concat_project::compound::parent_transition_boundary(
            timeline,
            record.scope_id.as_deref(),
            &record.outgoing_id,
            &record.incoming_id,
            &[],
        ) else {
            // Stale endpoints are inert until the next successful editor
            // mutation prunes the record. They never leave persistent audio.
            continue;
        };
        let (Ok(outgoing), Ok(incoming)) = (
            concat_project::compound::parent_surface(timeline, &record.outgoing_id),
            concat_project::compound::parent_surface(timeline, &record.incoming_id),
        ) else {
            continue;
        };
        let duration = record.transition.duration;
        if !duration.is_finite()
            || duration <= 0.0
            || duration > outgoing.duration.min(incoming.duration) + 1e-6
        {
            continue;
        }

        // Parent transitions are centred on their seam. Quantise both ends
        // on the same frame grid used by native transition resolution.
        let start = crate::quantise_at(boundary.seam - duration * 0.5, rate, 0.0);
        let end = crate::quantise_at(boundary.seam + duration * 0.5, rate, 0.0);
        if end <= start {
            continue;
        }

        // Match the existing clip-transition mute rule: the incoming visual
        // surface is silent only when all its picture members are muted.
        let incoming_members: Vec<_> = incoming.member_ids.iter()
            .filter_map(|id| timeline.clip(id))
            .filter(|clip| matches!(clip.kind,
                concat_project::model::ClipKind::Image | concat_project::model::ClipKind::Video))
            .collect();
        let muted = incoming_members.is_empty() || incoming_members.iter().all(|clip| {
            clip.muted == Some(true)
                || timeline.track(&clip.track_id).is_some_and(|track| track.muted)
        });

        let mut params = record.transition.params.clone();
        if let Some(intensity) = record.transition.intensity {
            params.insert("intensity".into(), intensity * 100.0);
        }
        result.push(OwnedCue {
            span: ResolvedCue {
                start,
                end,
                id: record.transition.id.clone(),
                params,
                muted,
            },
            generated_id: Some(stable_parent_cue_id(&record.incoming_id)),
        });
    }
    result
}

fn cues_impl(
    clips: &[ExportClip],
    timeline: Option<&Timeline>,
    rate_num: i64,
    rate_den: i64,
    project: &Path,
) -> Vec<GeneratedCue> {
    if clips.is_empty() || (timeline.is_none() && !clips.iter().any(|c| c.transition.is_some())) {
        return Vec::new();
    }
    let Some(rate) = FrameRate::checked(rate_num, rate_den) else { return Vec::new(); };
    let mut resolved = clips.to_vec();
    let mut spans = Vec::new();
    let _ = resolve_transitions_with_audio(&mut resolved, rate, 0.0, &mut spans);
    let mut owned: Vec<OwnedCue> = spans.into_iter().map(|span| OwnedCue {
        span,
        generated_id: None,
    }).collect();
    if let Some(timeline) = timeline {
        owned.extend(parent_transition_spans(timeline, rate));
    }
    if owned.is_empty() { return Vec::new(); }

    let base_end = clips.iter().flat_map(|clip| {
        std::iter::once(clip.start + clip.duration)
            .chain(clip.compound_path.iter().map(|parent| parent.origin + parent.duration))
    }).fold(0.0_f64, f64::max);
    // A parent geometry window may extend beyond its last child. Include the
    // resolved transition span so a valid parent cue is not clipped at the
    // final leaf's earlier content-derived end.
    let end = owned.iter().fold(base_end, |end, cue| end.max(cue.span.end.as_f64()));

    let mut paths: HashMap<&'static str, Option<PathBuf>> = HashMap::new();
    owned.sort_by(|a,b| a.span.start.cmp(&b.span.start)
        .then(a.span.end.cmp(&b.span.end))
        .then(a.span.id.cmp(&b.span.id))
        .then(a.generated_id.cmp(&b.generated_id)));
    let mut used = HashSet::new();
    let mut result = Vec::new();
    for owned_cue in owned {
        let OwnedCue { span, generated_id } = owned_cue;
        let (start, length) = cue_bounds(&span, end);
        if !length.is_finite() || length < 0.02 { continue; }
        // A muted incoming track remains silent. Unchecking the project
        // switch does not change any authored media or music gain.
        if span.muted { continue; }
        let Some((sound, motion)) = choice(&span.id, length) else { continue; };
        let params = crate::Catalogue::builtin().get(&span.id)
            .map(|p| p.resolve(&span.params)).unwrap_or_else(|| span.params.clone());
        let path = paths.entry(sound.id).or_insert_with(|| materialize(project, sound));
        let Some(path) = path else { continue; };
        let Some(path) = path.to_str() else { continue; };
        let Some(profile) = profile(Path::new(path), sound) else { continue; };
        let natural = profile.seconds;
        // Use moderate pitch-preserved tempo changes for sweeps; leave
        // impact attacks at their natural rate. Crop only the residual.
        let target = match motion {
            Motion::Impact => length * 0.60,
            Motion::Glitch => length * 0.75,
            _ => length,
        };
        // Very short cues must not be swallowed by the atempo analysis
        // window. Keep their original rate and trim/fade at sample time.
        let speed = if matches!(motion, Motion::Impact) || target < 0.15 || natural < 0.15 {1.0}
            else { (natural / target).clamp(0.80, 1.35) };
        let duration = (natural / speed).min(target);
        if duration < 0.02 { continue; }
        let focus = length * accent(&span, &params);
        let consumed = (duration * speed).min(natural);
        let max_in = (natural - consumed).max(0.0);
        // Preserve the measured transient when trimming; impact tails can
        // be shortened but their strongest attack must remain in the cut.
        let source_start = match motion {
            Motion::Impact => (profile.accent - consumed * 0.18).clamp(0.0, max_in),
            _ => (profile.accent - consumed * 0.5).clamp(0.0, max_in),
        };
        let sound_focus = ((profile.accent - source_start) / speed).clamp(0.0, duration);
        let offset = (focus - sound_focus).clamp(0.0, length - duration);
        let mut cue = ExportClip::blank(ClipKind::Audio, start + offset, duration, 0);
        cue.path = path.to_owned();
        cue.has_audio = Some(true);
        cue.media_duration = Some(natural);
        cue.speed = speed;
        cue.preserve_pitch = true;
        cue.source_start = source_start;
        cue.volume = sound.gain * match motion {
            Motion::Soft => 0.32,
            Motion::Impact => 0.55,
            _ => 0.45,
        };
        // Attenuate disproportionately loud library recordings without
        // amplifying very quiet recordings or changing their authored gain.
        cue.volume *= (0.22 / profile.rms.max(0.001)).min(1.0);
        let strength = params.get("intensity").copied().filter(|x| x.is_finite())
            .unwrap_or(70.0).clamp(0.0,100.0) / 100.0;
        if strength == 0.0 && !matches!(motion, Motion::Soft) { continue; }
        cue.volume *= 0.45 + 0.55 * strength;
        // Measure short authored audio windows where available, including
        // the clip's selected stream, source offset, volume and fades.
        // Do not modify the music/voiceover itself.
        let occupied: f64 = resolved.iter().filter(|c| !c.muted && c.has_audio != Some(false) &&
            (c.kind == ClipKind::Audio || c.kind == ClipKind::Video) &&
            c.start < cue.start + cue.duration && c.start + c.duration > cue.start)
            .map(|c| occupied_level(c, cue.start, cue.start + cue.duration, &mut used)).sum();
        cue.volume *= (1.0 / (1.0 + occupied)).clamp(0.15, 1.0);
        cue.fade_in = (duration * 0.12).min(if matches!(motion, Motion::Impact) {0.008} else {0.035});
        cue.fade_out = (duration * 0.24).min(0.10);
        result.push(GeneratedCue { generated_id, clip: cue });
    }
    // Bound each connected group of overlapping automatic cues. A dense
    // montage must not turn down unrelated cues elsewhere in the timeline.
    result.sort_by(|a, b| a.clip.start.total_cmp(&b.clip.start)
        .then(a.generated_id.cmp(&b.generated_id)));
    let mut first = 0;
    while first < result.len() {
        let mut last = first + 1;
        let mut end = result[first].clip.start + result[first].clip.duration;
        while last < result.len() && result[last].clip.start < end {
            end = end.max(result[last].clip.start + result[last].clip.duration);
            last += 1;
        }
        let mut events = Vec::with_capacity((last - first) * 2);
        for generated in &result[first..last] {
            events.push((generated.clip.start, generated.clip.volume));
            events.push((generated.clip.start + generated.clip.duration, -generated.clip.volume));
        }
        events.sort_by(|a,b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
        let mut active = 0.0_f64;
        let mut peak = 0.0_f64;
        for (_, delta) in events {
            active += delta;
            peak = peak.max(active);
        }
        let scale = if peak > 0.20 {0.20 / peak} else {1.0};
        for generated in &mut result[first..last] {
            generated.clip.volume *= scale;
        }
        first = last;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    struct ProjectDir(PathBuf);
    impl ProjectDir {
        fn new() -> Self {
            let unique = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_nanos();
            let path = std::env::temp_dir().join(format!("concat-sfx-{}-{unique}", std::process::id()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for ProjectDir {
        fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
    }

    #[test]
    fn mappings_use_real_sounds_and_leave_gentle_or_unknown_cuts_silent() {
        for id in ["zoom", "push", "wipe-left", "wipe-right", "concat.smooth-zoom",
                   "concat.shake-flash", "concat.matrix-scan", "concat.torn-paper",
                   "concat.page-curl", "concat.fade-black", "concat.clock-wipe",
                   "concat.ripple", "concat.cube", "concat.iris", "concat.film-burn",
                   "concat.light-leak-transition", "concat.zoom-blur-transition"] {
            for duration in [0.1, 0.3, 0.8, 1.2] {
                let (sound, _) = choice(id, duration).expect("mapped transition");
                let bytes = wave(sound);
                assert_eq!(&bytes[..4], b"RIFF");
                assert!(bytes.len() > 44);
            }
        }
        for id in ["cross-fade", "concat.cross-dissolve", "concat.image-blend",
                   "concat.ink-drying", "concat.liquid-melt", "custom.unknown"] {
            assert!(choice(id, 0.5).is_none());
        }
        assert_ne!(choice("zoom", 0.3).unwrap().0.id, choice("zoom", 1.2).unwrap().0.id);
    }

    #[test]
    fn immutable_sound_cache_refuses_corruption_without_overwriting_it() {
        let project = ProjectDir::new();
        let sound = choice("zoom", 0.4).unwrap().0;
        let path = materialize(&project.0, sound).unwrap();
        assert_eq!(materialize(&project.0, sound), Some(path.clone()));
        fs::write(&path, b"authored replacement").unwrap();
        assert!(materialize(&project.0, sound).is_none());
        assert_eq!(fs::read(&path).unwrap(), b"authored replacement");
    }

    #[test]
    fn derived_cues_follow_cut_timing_mute_clear_and_authored_audio_occupancy() {
        let project = ProjectDir::new();
        let outgoing = ExportClip::blank(ClipKind::Image, 0.0, 2.0, 0);
        let mut incoming = ExportClip::blank(ClipKind::Image, 2.0, 2.0, 0);
        incoming.transition = Some(crate::TransitionSpec {
            kind: "zoom".into(), duration: 0.4, timing: Default::default(),
            params: BTreeMap::new(),
        });
        let originals = [outgoing, incoming];
        let first = cues(&originals, 30, 1, &project.0);
        assert_eq!(first.len(), 1);
        let cue = &first[0];
        assert!(cue.start >= 0.0 && cue.start + cue.duration <= 4.0);
        const TIME_TOLERANCE: f64 = 1e-9;
        assert!(cue.duration > 0.0 && cue.duration <= 0.4 + TIME_TOLERANCE,
            "cue duration {} exceeds the resolved transition", cue.duration);
        // Verify exact frame-span subtraction, including NTSC and a
        // fractional project boundary, rather than just relaxing the assertion.
        for (rate, expected) in [(FrameRate::THIRTY, 0.4), (FrameRate::NTSC_30, 0.4004)] {
            let mut resolved = originals.to_vec();
            let mut spans = Vec::new();
            let _ = resolve_transitions_with_audio(&mut resolved, rate, 0.0, &mut spans);
            assert_eq!(spans.len(), 1);
            let (start, length) = cue_bounds(&spans[0], 4.0);
            assert_eq!(length, expected);
            let (_, trimmed) = cue_bounds(&spans[0], start + length / 2.0);
            assert!((trimmed - length / 2.0).abs() <= TIME_TOLERANCE);
        }
        assert!(cue.volume.is_finite() && cue.volume > 0.0 && cue.volume <= 1.0);
        assert!(cue.preserve_pitch && cue.fade_in > 0.0 && cue.fade_out > 0.0);
        let repeat = cues(&originals, 30, 1, &project.0);
        assert_eq!((cue.start, cue.duration, cue.volume),
                   (repeat[0].start, repeat[0].duration, repeat[0].volume));
        assert_eq!(originals[1].start, 2.0);
        let mut with_audio = originals.to_vec();
        let mut music = ExportClip::blank(ClipKind::Audio, 0.0, 4.0, 1);
        music.path = cue.path.clone(); music.has_audio = Some(true); music.volume = 1.0;
        with_audio.push(music);
        let ducked = cues(&with_audio, 30, 1, &project.0);
        assert_eq!(ducked.len(), 1);
        assert!(ducked[0].volume < cue.volume);
        assert_eq!(with_audio[2].volume, 1.0);
        let mut muted = originals.to_vec(); muted[1].muted = true;
        assert!(cues(&muted, 30, 1, &project.0).is_empty());
        let mut cleared = originals.to_vec(); cleared[1].transition = None;
        assert!(cues(&cleared, 30, 1, &project.0).is_empty());
        assert!(cues(&originals, 0, 0, &project.0).is_empty());
    }
    #[test]
    fn parent_owned_transition_cues_are_derived_and_disappear_with_the_boundary() {
        use concat_project::model::{Clip, ClipKind as ModelClipKind, Project, Transition};

        let project_dir = ProjectDir::new();
        let mut project = Project::new();
        project.active_mut().clips.extend([
            std::sync::Arc::new(Clip::blank("out", "T1", ModelClipKind::Image, "still", 0.0, 2.0)),
            std::sync::Arc::new(Clip::blank("in", "T1", ModelClipKind::Image, "still", 2.0, 2.0)),
        ]);
        let transition = Transition {
            timing: Default::default(),
            id: "zoom".into(),
            duration: 0.4,
            intensity: None,
            params: BTreeMap::new(),
        };
        concat_project::compound::set_parent_transition(
            &mut project, None, "out".into(), "in".into(), Some(transition), &[],
        ).unwrap();

        let flattened = [
            ExportClip::blank(ClipKind::Image, 0.0, 2.0, 0),
            ExportClip::blank(ClipKind::Image, 2.0, 2.0, 0),
        ];
        let first = parent_cues(&flattened, project.active(), 30, 1, &project_dir.0);
        assert_eq!(first.len(), 1);
        assert!(first[0].start >= 0.0);
        assert!(first[0].start + first[0].duration <= 4.0);
        assert!(first[0].duration > 0.0 && first[0].duration <= 0.4 + 1e-9);
        let again = parent_cues(&flattened, project.active(), 30, 1, &project_dir.0);
        assert_eq!((first[0].start, first[0].duration, first[0].volume),
                   (again[0].start, again[0].duration, again[0].volume));

        concat_project::compound::set_parent_transition(
            &mut project, None, "out".into(), "in".into(), None, &[],
        ).unwrap();
        assert!(parent_cues(&flattened, project.active(), 30, 1, &project_dir.0).is_empty());
    }

    #[test]
    fn parent_owned_transition_cues_cover_compound_to_compound_boundaries() {
        use concat_project::model::{Clip, ClipKind as ModelClipKind, Project, Transition};

        let project_dir = ProjectDir::new();
        let mut project = Project::new();
        let mut left = Clip::blank("left-child", "T1", ModelClipKind::Image, "still", 0.0, 2.0);
        let mut right = Clip::blank("right-child", "T1", ModelClipKind::Image, "still", 2.0, 2.0);
        left.extra.insert(concat_project::drag_edit::GROUP_KEY.into(), serde_json::json!("left"));
        right.extra.insert(concat_project::drag_edit::GROUP_KEY.into(), serde_json::json!("right"));
        project.active_mut().clips.extend([
            std::sync::Arc::new(left),
            std::sync::Arc::new(right),
        ]);
        let transition = Transition {
            timing: Default::default(),
            id: "zoom".into(),
            duration: 0.4,
            intensity: Some(0.7),
            params: BTreeMap::new(),
        };
        concat_project::compound::set_parent_transition(
            &mut project, None, "left".into(), "right".into(), Some(transition), &[],
        ).unwrap();

        let flattened = [
            ExportClip::blank(ClipKind::Image, 0.0, 2.0, 0),
            ExportClip::blank(ClipKind::Image, 2.0, 2.0, 0),
        ];
        let cues = parent_cues(&flattened, project.active(), 30, 1, &project_dir.0);
        assert_eq!(cues.len(), 1);
        assert!(cues[0].duration <= 0.4 + 1e-9);

        // Deleting one surface makes the persisted boundary inert even before
        // the next editor mutation has had a chance to prune its metadata.
        project.active_mut().clips.retain(|clip| clip.id != "right-child");
        assert!(parent_cues(&flattened, project.active(), 30, 1, &project_dir.0).is_empty());
    }

    #[derive(Clone, Copy)]
    enum ParentBoundaryKind { ClipToCompound, CompoundToClip, CompoundToCompound }

    fn set_test_group_path(clip: &mut concat_project::model::Clip, path: &[&str]) {
        let mut ids: Vec<String> = path.iter().map(|id| (*id).to_owned()).collect();
        if let Some(outer) = ids.pop() {
            clip.extra.insert(concat_project::drag_edit::GROUP_KEY.into(), serde_json::json!(outer));
        }
        concat_project::drag_edit::set_group_ancestors(clip, ids);
    }

    fn parent_transition_project(kind: ParentBoundaryKind) -> concat_project::model::Project {
        use concat_project::model::{Clip as ModelClip, ClipKind as ModelClipKind, Project, Transition};
        use std::sync::Arc;
        let mut project = Project::new();
        let mut outgoing = ModelClip::blank("outgoing", "T1", ModelClipKind::Image, "still", 0.0, 2.0);
        let mut incoming = ModelClip::blank("incoming", "T1", ModelClipKind::Image, "still", 2.0, 2.0);
        let (outgoing_surface, incoming_surface) = match kind {
            ParentBoundaryKind::ClipToCompound => {
                set_test_group_path(&mut outgoing, &["outer"]);
                set_test_group_path(&mut incoming, &["inner", "outer"]);
                ("outgoing", "inner")
            }
            ParentBoundaryKind::CompoundToClip => {
                set_test_group_path(&mut outgoing, &["left", "outer"]);
                set_test_group_path(&mut incoming, &["outer"]);
                ("left", "incoming")
            }
            ParentBoundaryKind::CompoundToCompound => {
                set_test_group_path(&mut outgoing, &["left", "outer"]);
                set_test_group_path(&mut incoming, &["right", "outer"]);
                ("left", "right")
            }
        };
        project.active_mut().clips.extend([Arc::new(outgoing), Arc::new(incoming)]);
        let transition = Transition {
            timing: Default::default(),
            id: "zoom".into(),
            duration: 0.5,
            intensity: Some(0.7),
            params: BTreeMap::new(),
        };
        concat_project::compound::set_parent_transition(
            &mut project,
            Some("outer".into()),
            outgoing_surface.into(),
            incoming_surface.into(),
            Some(transition),
            &[],
        ).unwrap();
        project
    }

    fn parent_test_export_clips(seam: f64, end: f64) -> Vec<ExportClip> {
        vec![
            ExportClip::blank(ClipKind::Image, 0.0, seam, 0),
            ExportClip::blank(ClipKind::Image, seam, end - seam, 0),
        ]
    }

    #[test]
    fn parent_boundary_kinds_each_derive_exactly_one_stable_cue() {
        let project_dir = ProjectDir::new();
        for kind in [
            ParentBoundaryKind::ClipToCompound,
            ParentBoundaryKind::CompoundToClip,
            ParentBoundaryKind::CompoundToCompound,
        ] {
            let project = parent_transition_project(kind);
            let cues = cues_with_parent_transitions(
                &parent_test_export_clips(2.0, 4.0), project.active(), 30, 1, &project_dir.0,
            );
            assert_eq!(cues.len(), 1, "each parent boundary must own one cue");
            assert!(cues[0].generated_id.as_deref().is_some_and(|id| id.starts_with("__transition_sfx_cue_")));
            // Native visual spans round both endpoints to the 30 fps grid.
            assert!(cues[0].clip.start >= 53.0 / 30.0 - 1e-9);
            assert!(cues[0].clip.start + cues[0].clip.duration <= 68.0 / 30.0 + 1e-9);
        }
    }

    #[test]
    fn parent_cue_identity_survives_persistence_and_parent_retime() {
        let project_dir = ProjectDir::new();
        let mut project = parent_transition_project(ParentBoundaryKind::CompoundToCompound);
        let before = cues_with_parent_transitions(
            &parent_test_export_clips(2.0, 4.0), project.active(), 30, 1, &project_dir.0,
        );
        let stable_id = before[0].generated_id.clone();

        let saved = serde_json::to_value(project.active()).unwrap();
        let restored: concat_project::model::Timeline = serde_json::from_value(saved).unwrap();
        let reopened = cues_with_parent_transitions(
            &parent_test_export_clips(2.0, 4.0), &restored, 30, 1, &project_dir.0,
        );
        assert_eq!(reopened[0].generated_id, stable_id);

        concat_project::compound::retime_parent(&mut project, "outer", 2.0, &[]).unwrap();
        let after = cues_with_parent_transitions(
            &parent_test_export_clips(1.0, 2.0), project.active(), 30, 1, &project_dir.0,
        );
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].generated_id, stable_id);
        assert!(after[0].clip.start >= 26.0 / 30.0 - 1e-9);
        assert!(after[0].clip.start + after[0].clip.duration <= 34.0 / 30.0 + 1e-9);
    }

    #[test]
    fn muted_parent_surface_produces_no_automatic_cue() {
        let project_dir = ProjectDir::new();
        let mut project = parent_transition_project(ParentBoundaryKind::CompoundToCompound);
        project.active_mut().tracks.iter_mut().find(|track| track.id == "T1").unwrap().muted = true;
        let cues = cues_with_parent_transitions(
            &parent_test_export_clips(2.0, 4.0), project.active(), 30, 1, &project_dir.0,
        );
        assert!(cues.is_empty());
    }

    #[test]
    fn removing_parent_transition_removes_only_derived_cue_not_authored_audio() {
        use concat_project::model::{Clip as ModelClip, ClipKind as ModelClipKind};
        use std::sync::Arc;
        let project_dir = ProjectDir::new();
        let mut project = parent_transition_project(ParentBoundaryKind::CompoundToCompound);
        let authored = ModelClip::blank("manual-audio", "T2", ModelClipKind::Audio, "audio", 0.0, 4.0);
        project.active_mut().clips.push(Arc::new(authored.clone()));
        concat_project::compound::set_parent_transition(
            &mut project, Some("outer".into()), "left".into(), "right".into(), None, &[],
        ).unwrap();
        let cues = cues_with_parent_transitions(
            &parent_test_export_clips(2.0, 4.0), project.active(), 30, 1, &project_dir.0,
        );
        assert!(cues.is_empty());
        assert_eq!(project.active().clip("manual-audio"), Some(&authored));
    }

}
