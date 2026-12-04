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
use concat_media::samples::{AudioDecoder, AudioOptions, SampleFormat};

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
        "zoom" | "concat.smooth-zoom" =>
            (if duration > 0.9 {"sfx.pack-whoosh-05"} else {"sfx.pack-whoosh-01"}, Sweep),
        "concat.twinkle-zoom" => ("sfx.pack-transition-07", Sweep),
        "concat.warp-portal" => ("sfx.pack-transition-04", Sweep),
        "push" | "wipe-left" | "wipe-right" | "concat.push" | "concat.linear-wipe" |
        "concat.motion-blur-slide" | "concat.pulse-wipe" | "concat.diagonal-wipe" |
        "concat.door-reveal" =>
            (if duration < 0.35 {"sfx.pack-whoosh-04"} else {"sfx.pack-transition-01"}, Sweep),
        "concat.clock-wipe" => ("sfx.pack-whoosh-06", Soft),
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
    // Bound each connected group of overlapping automatic cues. A dense
    // montage must not turn down unrelated cues elsewhere in the timeline.
    result.sort_by(|a, b| a.start.total_cmp(&b.start));
    let mut first = 0;
    while first < result.len() {
        let mut last = first + 1;
        let mut end = result[first].start + result[first].duration;
        while last < result.len() && result[last].start < end {
            end = end.max(result[last].start + result[last].duration);
            last += 1;
        }
        let mut events = Vec::with_capacity((last - first) * 2);
        for cue in &result[first..last] {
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
        for cue in &mut result[first..last] { cue.volume *= scale; }
        first = last;
    }
    result
}
