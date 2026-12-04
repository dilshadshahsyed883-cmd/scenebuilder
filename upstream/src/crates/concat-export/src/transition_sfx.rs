// SPDX-License-Identifier: AGPL-3.0-or-later
//! Derived, transition-owned audio. No authored audio clips or tracks.
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::{ClipKind, ExportClip, FrameRate, resolve_transitions};
use crate::sfx_catalogue::{Sound, SOUNDS, wave};

#[derive(Clone, Copy)]
enum Motion { Sweep, Impact, Glitch, Soft }

// Explicit matches for built-in packaged transitions. Subtle fades, blends,
// ink, melting and custom/unknown packages intentionally use silence.
fn choice(id: &str, duration: f64) -> Option<(Sound, Motion)> {
    use Motion::*;
    let (name, motion) = match id {
        "concat.smooth-zoom" | "concat.twinkle-zoom" | "concat.warp-portal" =>
            (if duration > 1.2 {"sfx.pack-whoosh-06"} else {"sfx.pack-whoosh-01"}, Sweep),
        "concat.motion-blur-slide" | "concat.pulse-wipe" | "concat.diagonal-wipe" |
        "concat.door-reveal" | "concat.clock-wipe" =>
            (if duration < 0.35 {"sfx.pack-whoosh-04"} else {"sfx.pack-transition-01"}, Sweep),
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
        "concat.fade-black" | "concat.fade-white" | "concat.cross-dissolve" |
        "concat.dip-to-color" | "concat.image-blend" | "concat.ink-drying" |
        "concat.liquid-melt" | "concat.burning-flame" => return None,
        _ => return None,
    };
    SOUNDS.iter().copied().find(|s| s.id == name).map(|s| (s, motion))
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
    Some(path)
}

/// Derive a fresh audio-only render list from the real resolved visual spans.
/// Reapplying, moving, replacing, undoing or clearing a transition cannot
/// leave an orphan: the resolved transition list is the sole owner.
pub fn cues(clips: &[ExportClip], rate_num: i64, rate_den: i64, project: &Path) -> Vec<ExportClip> {
    if !clips.iter().any(|c| c.transition.is_some()) { return Vec::new(); }
    let Some(rate) = FrameRate::checked(rate_num, rate_den) else { return Vec::new(); };
    let end = clips.iter().map(|c| c.start + c.duration).fold(0.0_f64, f64::max);
    let mut resolved = clips.to_vec();
    let spans = resolve_transitions(&mut resolved, rate);
    let mut paths: HashMap<&'static str, Option<PathBuf>> = HashMap::new();
    let mut result = Vec::new();
    for span in spans {
        let start = span.start.as_f64().max(0.0);
        let stop = span.end.as_f64().min(end);
        let length = stop - start;
        if !length.is_finite() || length < 0.02 { continue; }
        // A muted incoming track remains silent. Unchecking the project
        // switch does not change any authored media or music gain.
        if resolved.iter().any(|c| c.kind.is_visual() && c.track == span.to_track &&
            c.muted && c.start < stop && c.start + c.duration > start) { continue; }
        let Some((sound, motion)) = choice(&span.id, length) else { continue; };
        let natural = sound.ms as f64 / 1000.0;
        let duration = natural.min(match motion {
            Motion::Impact => length * 0.60,
            _ => length,
        });
        if duration < 0.02 { continue; }
        let path = paths.entry(sound.id).or_insert_with(|| materialize(project, sound));
        let Some(path) = path else { continue; };
        let Some(path) = path.to_str() else { continue; };
        let offset = match motion {
            Motion::Impact => (length * 0.5 - duration * 0.05).min(length - duration),
            _ => (length - duration) * 0.5,
        }.max(0.0);
        let mut cue = ExportClip::blank(ClipKind::Audio, start + offset, duration, 0);
        cue.path = path.to_owned();
        cue.has_audio = Some(true);
        cue.media_duration = Some(natural);
        cue.source_start = match motion {
            Motion::Impact => 0.0,
            _ => (natural - duration) * 0.5,
        };
        cue.volume = sound.gain * match motion {
            Motion::Soft => 0.32,
            Motion::Impact => 0.55,
            _ => 0.45,
        };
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
