// SPDX-License-Identifier: AGPL-3.0-or-later
//! Derived, transition-owned audio. No authored audio clips or tracks.
use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::{ClipKind, ExportClip, FrameRate, resolve_transitions_with_audio};
use crate::sfx_catalogue::{Sound, SOUNDS, wave};

#[derive(Clone, Copy)]
enum Motion { Sweep, Impact, Glitch, Soft }

/// A timing record emitted by the visual resolver, never a shader input.
pub(crate) struct ResolvedCue {
    pub start: f64,
    pub end: f64,
    pub id: String,
    pub params: BTreeMap<String, f64>,
    pub muted: bool,
}

// Match actual visual families, including native non-shader fallbacks.
// Unknown/custom effects and the gentlest visual blends may remain silent.
fn choice(id: &str, duration: f64) -> Option<(Sound, Motion)> {
    use Motion::*;
    let (name, motion) = match id {
        "zoom" | "concat.smooth-zoom" | "concat.twinkle-zoom" | "concat.warp-portal" =>
            (if duration > 0.9 {"sfx.pack-whoosh-05"} else {"sfx.pack-whoosh-01"}, Sweep),
        "push" | "wipe-left" | "wipe-right" | "concat.push" | "concat.linear-wipe" |
        "concat.motion-blur-slide" | "concat.pulse-wipe" | "concat.diagonal-wipe" |
        "concat.door-reveal" =>
            (if duration < 0.35 {"sfx.pack-whoosh-04"} else {"sfx.pack-transition-01"}, Sweep),
        "concat.clock-wipe" => ("sfx.pack-whoosh-06", Soft),
        "concat.wispy-wipe" | "concat.brush-stroke" | "concat.page-curl" |
        "concat.paper-unfold" | "concat.blur-dissolve" =>
            ("sfx.whoosh", Soft),
        "concat.shake-flash" => ("sfx.impact", Impact),
        "concat.heat-flash" | "concat.comic-cut" | "concat.shards-scatter" =>
            ("sfx.pack-impact-01", Impact),
        "concat.matrix-scan" | "concat.ghost-radio" | "concat.explosion-glitch" |
        "concat.red-chaos" | "concat.cyber-beehive" | "concat.violet-fuzz" |
        "concat.starlink-fence" =>
            ("sfx.pack-transition-03", Glitch),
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

// Professional transition shaders remap progress by pow(p,1/speed).
// Their midpoint in shader time is therefore 0.5^speed in timeline time.
fn accent(span: &ResolvedCue) -> f64 {
    if matches!(span.id.as_str(), "concat.smooth-zoom" | "concat.motion-blur-slide" |
        "concat.blur-dissolve" | "concat.dip-to-color") {
        let speed = span.params.get("speed").copied().unwrap_or(1.0).clamp(0.25,4.0);
        return 0.5_f64.powf(speed);
    }
    0.5
}

// Bound the existing mix by authored gain (including volume keys). This
// estimates headroom, not decoded loudness: do not alter authored audio.
fn authored_gain(clip: &ExportClip) -> f64 {
    let keys = clip.animation.iter().filter(|k| k.property == "volume");
    let gain = keys.map(|k| k.value).fold(clip.volume.max(0.0), f64::max);
    if clip.filter_chain.is_empty() { gain } else { gain.max(1.0) }
}

/// Derive a fresh audio-only render list from the real resolved visual spans.
/// Reapplying, moving, replacing, undoing or clearing a transition cannot
/// leave an orphan: the resolved transition list is the sole owner.
pub fn cues(clips: &[ExportClip], rate_num: i64, rate_den: i64, project: &Path) -> Vec<ExportClip> {
    if !clips.iter().any(|c| c.transition.is_some()) { return Vec::new(); }
    let Some(rate) = FrameRate::checked(rate_num, rate_den) else { return Vec::new(); };
    let end = clips.iter().map(|c| c.start + c.duration).fold(0.0_f64, f64::max);
    let mut resolved = clips.to_vec();
    let mut spans = Vec::new();
    let _ = resolve_transitions_with_audio(&mut resolved, rate, 0.0, &mut spans);
    let mut paths: HashMap<&'static str, Option<PathBuf>> = HashMap::new();
    let mut result = Vec::new();
    for span in spans {
        let start = span.start.max(0.0);
        let stop = span.end.min(end);
        let length = stop - start;
        if !length.is_finite() || length < 0.02 { continue; }
        // A muted incoming track remains silent. Unchecking the project
        // switch does not change any authored media or music gain.
        if span.muted { continue; }
        let Some((sound, motion)) = choice(&span.id, length) else { continue; };
        let natural = sound.ms as f64 / 1000.0;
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
        let path = paths.entry(sound.id).or_insert_with(|| materialize(project, sound));
        let Some(path) = path else { continue; };
        let Some(path) = path.to_str() else { continue; };
        let focus = length * accent(&span);
        let sound_focus = match motion { Motion::Impact => 0.05, _ => 0.5 };
        let offset = (focus - duration * sound_focus).clamp(0.0, length - duration);
        let mut cue = ExportClip::blank(ClipKind::Audio, start + offset, duration, 0);
        cue.path = path.to_owned();
        cue.has_audio = Some(true);
        cue.media_duration = Some(natural);
        cue.speed = speed;
        cue.preserve_pitch = true;
        cue.source_start = match motion {
            Motion::Impact => 0.0,
            _ => ((natural - duration * speed) * 0.5).max(0.0),
        };
        cue.volume = sound.gain * match motion {
            Motion::Soft => 0.32,
            Motion::Impact => 0.55,
            _ => 0.45,
        };
        let strength = span.params.get("intensity").copied().unwrap_or(70.0).clamp(0.0,100.0) / 100.0;
        if strength == 0.0 && !matches!(motion, Motion::Soft) { continue; }
        cue.volume *= 0.45 + 0.55 * strength;
        // Soft effects stay behind narration; estimated occupied headroom
        // limits this generated cue, never the authored mix. A final mix
        // limiter remains necessary for unknown/boosted decoded peaks.
        let occupied: f64 = resolved.iter().filter(|c| !c.muted &&
            (c.kind == ClipKind::Audio || c.kind == ClipKind::Video && c.has_audio == Some(true)) &&
            c.start < cue.start + cue.duration && c.start + c.duration > cue.start)
            .map(authored_gain).sum();
        cue.volume *= (1.0 / (1.0 + occupied)).clamp(0.15, 1.0);
        cue.fade_in = (duration * 0.12).min(if matches!(motion, Motion::Impact) {0.008} else {0.035});
        cue.fade_out = (duration * 0.24).min(0.10);
        result.push(cue);
    }
    // Bound the peak sum of automatic gains independently of authored audio.
    // Scale only this SFX bus, never alter music or voiceover controls.
    let mut events = Vec::with_capacity(result.len()*2);
    for cue in &result {
        events.push((cue.start, cue.volume));
        events.push((cue.start + cue.duration, -cue.volume));
    }
    events.sort_by(|a,b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
    let mut active = 0.0_f64;
    let mut peak = 0.0_f64;
    for (_, delta) in events {
        active += delta;
        peak = peak.max(active);
    }
    let scale = if peak > 0.20 {0.20 / peak} else {1.0};
    for cue in &mut result { cue.volume *= scale; }
    result
}
