// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer and Concat contributors

//! Taking a video's sound out onto its own lane, and putting it back.
//!
//! One arm per command, exactly as [`super::apply`] routes them here;
//! everything these arms share lives in the parent module.

use super::*;

/// Applies one of this module's commands. Any other is a routing error.
pub(super) fn apply(
    project: &mut Project,
    mint: &mut IdMint,
    command: Command,
) -> Result<Outcome, CommandError> {
    apply_with_locks(project, mint, command, &[])
}

pub(super) fn apply_with_locks(
    project: &mut Project, mint: &mut IdMint, command: Command, locked: &[String],
) -> Result<Outcome, CommandError> {
    apply_with_scope(project,mint,command,locked,None)
}

/// Explicit child extraction creates independent audio outside the visual
/// compound, without flattening or changing any parent appearance.
pub(crate) fn apply_with_scope(
    project:&mut Project,mint:&mut IdMint,command:Command,locked:&[String],scope:Option<&str>,
)->Result<Outcome,CommandError>{
    let independent=matches!(&command,Command::ExtractAudio{..});
    match command {
        Command::DetachAudio { clip_id } | Command::ExtractAudio { clip_id } => {
            // What comes off, as `(stream, name)`: one sound clip per audio
            // track when the file lists several - a recording that kept the
            // desktop and the microphone apart stays apart, each on a lane
            // of its own - else the one stream the video clip was playing.
            let sounds: Vec<(Option<u32>, String)> = {
                let timeline = project.active();
                let Some(clip) = timeline.clip(&clip_id) else {
                    if independent {return Err(CommandError::MediaGone);}
                    return Ok(Outcome::default());
                };
                if let Some(group)=scope {
                    if !independent || !crate::compound::nodes(timeline)?.contains_key(group)
                        || !crate::compound::contains(clip,group) {
                        return Err(CommandError::UnsafeEdit{reason:"Choose an explicit video child in the requested compound".into()});
                    }
                }else if independent && crate::drag_edit::visible_compound_group(clip).is_some() {
                    return Err(CommandError::UnsafeEdit{reason:"Use an explicit compound scope or expand the compound before extracting audio".into()});
                }
                let media = project.media_by_id(&clip.media_id);
                if independent && (
                    locked.contains(&clip.track_id)
                    || !timeline.track(&clip.track_id).is_some_and(|track|track.visible
                        &&track.extra.get("locked").and_then(serde_json::Value::as_bool)!=Some(true))
                    || media.is_none_or(|item|item.placeholder||item.audio_tracks.len()>16)
                    || clip.extra.contains_key("canvasOwner")
                    || clip.extra.contains_key("gpuCaptionSource")
                ) {
                    return Err(CommandError::UnsafeEdit{reason:"Extraction requires an editable original video with at most 16 audio streams".into()});
                }
                let has_audio = clip.kind == ClipKind::Video
                    && clip.muted != Some(true)
                    && media.is_some_and(|media| media.has_audio)
                    && !timeline
                        .clips
                        .iter()
                        .any(|other| other.detached_from.as_deref() == Some(clip_id.as_str()));
                if !has_audio {
                    if independent {return Err(CommandError::UnsafeEdit{reason:"Choose an unmuted video with sound that has not already been detached".into()});}
                    return Ok(Outcome::default());
                }
                match media {
                    Some(media) if media.audio_tracks.len() > 1 => media
                        .audio_tracks
                        .iter()
                        .enumerate()
                        .map(|(position, track)| {
                            let label = if track.title.is_empty() {
                                format!("Track {}", position + 1)
                            } else {
                                track.title.clone()
                            };
                            (Some(track.index), format!("{} · {label}", clip.name))
                        })
                        .collect(),
                    _ => vec![(clip.audio_stream, clip.name.clone())],
                }
            };

            let timeline = project.active_mut();
            let clip = timeline.clip(&clip_id).expect("checked above").clone();
            let mut first_sound = None;
            for (stream, name) in sounds {
                // A lane free for the whole span, or a fresh one. Each sound
                // placed takes its lane, so the next looks past it.
                let track_id = {
                    let end = clip.start + clip.duration;
                    let free = timeline.tracks.iter().find(|track| {
                        !locked.contains(&track.id)
                            && (!independent || track.visible && !track.muted
                                && track.extra.get("locked").and_then(serde_json::Value::as_bool)!=Some(true)
                                && timeline.clips.iter().filter(|c|c.track_id==track.id).all(|c|c.kind==ClipKind::Audio))
                            && !timeline.clips.iter().any(|other| {
                            other.track_id == track.id
                                && other.start < end
                                && clip.start < other.start + other.duration
                        })
                    });
                    match free {
                        Some(track) => track.id.clone(),
                        None => {
                            let id = mint.next("t");
                            timeline.tracks.push(Track {
                                id: id.clone(),
                                visible: true,
                                muted: false,
                                extra: Default::default(),
                            });
                            id
                        }
                    }
                };

                let mut sound = if independent {
                    // Native audio-only clip: do not copy Canvas/group/visual keys.
                    let mut audio=Clip::blank("", "", ClipKind::Audio, "", clip.start, clip.duration);
                    audio.media_id=clip.media_id.clone();
                    audio.source_start=clip.source_start;
                    audio.volume=clip.volume;
                    audio.fade_in=clip.fade_in;
                    audio.fade_out=clip.fade_out;
                    audio.speed=clip.speed;
                    audio.speed_curve=clip.speed_curve.clone();
                    audio.preserve_pitch=clip.preserve_pitch;
                    audio.filters=clip.filters.clone();
                    audio.keys=clip.keys.iter().filter(|key|key.property==crate::model::KeyProperty::Volume).cloned().collect();
                    audio
                }else{clip.clone()};
                sound.id = mint.next("c");
                sound.track_id = track_id;
                sound.name = name;
                sound.kind = ClipKind::Audio;
                sound.video_effects = Vec::new();
                sound.transition_in = None;
                sound.detached_from = (!independent).then(||clip_id.clone());
                if independent {
                    // Provenance only; the host materializes this into an independent audio asset.
                    sound.extra.insert("detachedAudioSource".into(), serde_json::Value::String(clip_id.clone()));
                }
                sound.muted = None;
                sound.audio_stream = stream;
                first_sound.get_or_insert_with(|| sound.id.clone());
                timeline.clips.push(Arc::new(sound));
            }

            let video = timeline.clip_mut(&clip_id).expect("still present");
            video.muted = Some(true);
            video.filters = Vec::new();
            Ok(Outcome {
                created_id: first_sound,
                applied: true,
            })
        }

        Command::ApplyMusicDucking { music_clip_ids, narration_clip_ids, duck_gain, attack_seconds, release_seconds } => {
            if scope.is_some() {
                return Err(duck_error("Music ducking requires independent clips on the main timeline"));
            }
            apply_music_ducking(project, locked, &music_clip_ids, &narration_clip_ids, duck_gain, attack_seconds, release_seconds, None)
        }

        Command::ApplySpeechDucking { music_clip_ids, narration_clip_ids, duck_gain, attack_seconds, release_seconds, threshold_db, minimum_speech_seconds, activity } => {
            if scope.is_some() || !(-80.0..=-6.0).contains(&threshold_db) || !(0.02..=2.0).contains(&minimum_speech_seconds) {
                return Err(duck_error("Invalid speech ducking scope or detection settings"));
            }
            let activity = activity.ok_or_else(|| duck_error("Speech ducking requires host-decoded audio activity"))?;
            apply_music_ducking(project, locked, &music_clip_ids, &narration_clip_ids, duck_gain, attack_seconds, release_seconds, Some(activity))
        }

        Command::ClearMusicDucking { music_clip_ids } => {
            if scope.is_some() {
                return Err(duck_error("Clear ducking on the main timeline"));
            }
            clear_music_ducking(project, locked, &music_clip_ids)
        }

        Command::ReattachAudio { clip_id } => {
            let timeline = project.active_mut();
            let Some(clip) = timeline.clip(&clip_id) else {
                return Ok(Outcome::default());
            };
            let video_id = match (&clip.kind, &clip.detached_from) {
                (ClipKind::Audio, Some(source)) => source.clone(),
                _ => clip.id.clone(),
            };
            if timeline.clip(&video_id).is_none() {
                return Ok(Outcome::default());
            }
            let sounds: Vec<Clip> = timeline
                .clips
                .iter()
                .filter(|other| other.detached_from.as_deref() == Some(video_id.as_str()))
                .map(|other| Clip::clone(other))
                .collect();
            if sounds.is_empty() {
                return Ok(Outcome::default());
            }
            // A set, not a Vec: the retain below tests every clip on the
            // timeline against it.
            let doomed: HashSet<String> = sounds.iter().map(|sound| sound.id.clone()).collect();
            timeline.clips.retain(|other| !doomed.contains(&other.id));
            let video = timeline.clip_mut(&video_id).expect("checked above");
            video.muted = None;
            video.filters = sounds[0].filters.clone();
            // Reaching here means at least one sound clip was deleted.
            Ok(Outcome {
                created_id: None,
                applied: true,
            })
        }

        _ => unreachable!("commands::apply routes only this module's commands here"),
    }
}


fn duck_error(reason: &str) -> CommandError {
    CommandError::UnsafeEdit { reason: reason.into() }
}

/// Merge nearby narration spans so the music never pumps between short gaps.
/// Return normalized, linear gain points clipped to the music's exact bounds.
fn duck_envelope(
    speech: &[(f64, f64)], start: f64, duration: f64,
    gain: f64, attack: f64, release: f64,
) -> Vec<(f64, f64)> {
    let end = start + duration;
    let mut spans = speech.to_vec();
    spans.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut merged: Vec<(f64, f64)> = Vec::new();
    for (s, e) in spans {
        if let Some(last) = merged.last_mut() {
            if s <= last.1 + attack + release {
                last.1 = last.1.max(e);
                continue;
            }
        }
        merged.push((s, e));
    }
    let active: Vec<_> = merged.into_iter()
        .filter(|(s, e)| s - attack < end && e + release > start)
        .collect();
    if active.is_empty() { return Vec::new(); }
    let mut times = vec![start, end];
    for &(s, e) in &active {
        for t in [s - attack, s, e, e + release] {
            if t > start && t < end { times.push(t); }
        }
    }
    times.sort_by(f64::total_cmp);
    times.dedup_by(|a, b| *a == *b);
    times.into_iter().map(|t| {
        let mut value = 1.0_f64;
        for &(s, e) in &active {
            let local = if t < s {
                1.0 - (1.0 - gain) * ((t - (s - attack)) / attack).clamp(0.0, 1.0)
            } else if t <= e {
                gain
            } else {
                gain + (1.0 - gain) * ((t - e) / release).clamp(0.0, 1.0)
            };
            value = value.min(local);
        }
        (((t - start) / duration).clamp(0.0, 1.0), value)
    }).collect()
}

const DUCK_OWNER: &str = "musicDuckingV1";

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DuckOwner {
    music_id: String,
    narration_ids: Vec<String>,
    gain: f64,
    attack: f64,
    release: f64,
    base: f64,
    keys: Vec<crate::model::ClipKey>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    activity: Option<Vec<DuckingActivity>>,
}

fn owner(clip: &Clip) -> Option<DuckOwner> {
    let data: DuckOwner = serde_json::from_value(clip.extra.get(DUCK_OWNER)?.clone()).ok()?;
    (data.music_id == clip.id && data.base == clip.volume
        && data.keys.iter().eq(clip.keys_on(KeyProperty::Volume))
        && data.gain.is_finite() && (0.0..1.0).contains(&data.gain)
        && (0.01..=10.0).contains(&data.attack) && (0.01..=10.0).contains(&data.release)
        && !data.narration_ids.is_empty() && data.narration_ids.len() <= 256
        && !data.narration_ids.contains(&clip.id)).then_some(data)
}

fn validate_activity(rows: &[DuckingActivity], ids: &[String]) -> Result<(), CommandError> {
    if rows.len() != ids.len() || rows.iter().map(|row| &row.clip_id).collect::<HashSet<_>>().len() != ids.len()
        || rows.iter().any(|row| !ids.contains(&row.clip_id) || row.media_id.is_empty()
            || !row.source_start.is_finite() || !row.source_end.is_finite()
            || row.source_start < 0.0 || row.source_end <= row.source_start || row.spans.len() > 8192
            || row.spans.iter().any(|&(s,e)| !s.is_finite() || !e.is_finite() || s < row.source_start || e > row.source_end || e <= s)
            || row.spans.windows(2).any(|pair| pair[0].1 > pair[1].0)) {
        return Err(duck_error("Invalid or stale narration activity"));
    }
    Ok(())
}

fn speech_spans(timeline: &Timeline, ids: &[String], activity: Option<&[DuckingActivity]>) -> Result<Vec<(f64,f64)>, CommandError> {
    if let Some(rows) = activity { validate_activity(rows, ids)?; }
    let mut out = Vec::new();
    for id in ids {
        let Some(clip) = timeline.clip(id) else { continue; };
        if clip.muted == Some(true) || !timeline.track(&clip.track_id).is_some_and(|lane| !lane.muted)
            || (clip.volume <= 0.0 && !clip.is_keyed(KeyProperty::Volume))
            || crate::drag_edit::visible_compound_group(clip).is_some() || clip.duration <= 0.0 {
            continue;
        }
        if let Some(rows) = activity {
            let row = rows.iter().find(|row| &row.clip_id == id).ok_or_else(|| duck_error("Narration activity is missing"))?;
            let curve = clip.speed_curve.as_deref().and_then(crate::speed::curve_of);
            let mean = curve.as_ref().map_or(clip.speed, |c| c.mean());
            let end = clip.source_start + clip.duration * mean;
            if clip.media_id != row.media_id || clip.audio_stream != row.audio_stream
                || !(0.0625..=16.0).contains(&mean)
                || !end.is_finite() || clip.source_start < row.source_start - 1e-6 || end > row.source_end + 1e-6 {
                return Err(duck_error("Narration source changed beyond analyzed audio; clear or reanalyze ducking first"));
            }
            // Match the existing desktop/CUDA audio retime piece schedule.
            let pieces = curve.as_ref().map(|curve| curve.pieces(((clip.duration / 0.1).ceil() as usize).clamp(8, 400)));
            let local = |source: f64| {
                let consumed = ((source - clip.source_start) / clip.duration).clamp(0.0, mean);
                if let Some(pieces) = &pieces {
                    if let Some(&(x0, x1, from, speed)) = pieces.iter().find(|&&(x0,x1,from,speed)| consumed <= from + (x1-x0)*speed + 1e-10) {
                        return (x0 + (consumed-from)/speed).clamp(x0,x1)*clip.duration;
                    }
                    clip.duration
                } else { (source-clip.source_start)/mean }
            };
            for &(s,e) in &row.spans {
                let left = s.max(clip.source_start);
                let right = e.min(end);
                if right > left {
                    out.push((clip.start + local(left), clip.start + local(right)));
                }
            }
        } else {
            out.push((clip.start, clip.start + clip.duration));
        }
    }
    Ok(out)
}

/// True only for intact generated ducking; manually changed keys are not owned.
pub fn owns_music_ducking(clip: &Clip) -> bool {
    owner(clip).is_some()
}

fn editable_music(timeline: &Timeline, clip: &Clip, locked: &[String]) -> bool {
    clip.kind == ClipKind::Audio && clip.detached_from.is_none()
        && crate::drag_edit::visible_compound_group(clip).is_none()
        && !locked.contains(&clip.track_id)
        && timeline.track(&clip.track_id).is_some_and(|track| track.visible
            && track.extra.get("locked").and_then(serde_json::Value::as_bool) != Some(true))
}

fn write_owner(clip: &mut Clip, data: DuckOwner) -> Result<(), CommandError> {
    let value = serde_json::to_value(&data).map_err(|_| duck_error("Invalid ducking ownership"))?;
    clip.keys.retain(|key| key.property != KeyProperty::Volume);
    clip.keys.extend(data.keys.iter().copied());
    clip.sort_keys();
    clip.extra.insert(DUCK_OWNER.into(), value);
    Ok(())
}

fn clear_music_ducking(project: &mut Project, locked: &[String], ids: &[String]) -> Result<Outcome, CommandError> {
    if ids.is_empty() || ids.len() > 256 || ids.iter().collect::<HashSet<_>>().len() != ids.len() {
        return Err(duck_error("Select 1–256 distinct music clips"));
    }
    for id in ids {
        let clip = project.active().clip(id).ok_or_else(|| duck_error("Music clip is missing"))?;
        if !editable_music(project.active(), clip, locked) || owner(clip).is_none() {
            return Err(duck_error("Ducking was edited manually, is not owned, or the music track is locked"));
        }
    }
    for id in ids {
        let clip = project.active_mut().clip_mut(id).expect("validated music");
        clip.keys.retain(|key| key.property != KeyProperty::Volume);
        clip.extra.remove(DUCK_OWNER);
    }
    Ok(Outcome { applied: true, created_id: None })
}

fn regenerate(timeline: &Timeline, clip: &Clip, mut data: DuckOwner, locked: &[String]) -> Result<DuckOwner, CommandError> {
    if !editable_music(timeline, clip, locked) || clip.volume != data.base {
        return Err(duck_error("Dependent ducking music is locked, modified, or not editable"));
    }
    let speech = speech_spans(timeline, &data.narration_ids, data.activity.as_deref())?;
    let points = duck_envelope(&speech, clip.start, clip.duration, data.gain, data.attack, data.release);
    if clip.keys.iter().filter(|key| key.property != KeyProperty::Volume).count() + points.len() > 2048 {
        return Err(duck_error("Ducking exceeds the GPU keyframe limit"));
    }
    data.music_id = clip.id.clone();
    data.keys = points.into_iter().map(|(at, factor)| crate::model::ClipKey {
        property: KeyProperty::Volume, at, value: data.base*factor, ease: KeyEase::LINEAR,
    }).collect();
    Ok(data)
}

fn publish_owners(timeline: &mut Timeline, edits: Vec<(String,DuckOwner)>) -> Result<(), CommandError> {
    for (id,data) in edits {
        write_owner(timeline.clip_mut(&id).ok_or_else(|| duck_error("Ducking music disappeared"))?,data)?;
    }
    Ok(())
}

/// Preserve both halves of a selected narration and rebuild both halves of
/// music from its original intact ownership, not the rewindowed manual keys.
pub(crate) fn reconcile_ducking_split(before: &Timeline, after: &mut Timeline,
    remap: &std::collections::HashMap<String,String>, locked: &[String]) -> Result<(), CommandError> {
    if remap.is_empty() { return Ok(()); }
    let mut edits = Vec::new();
    for original in &before.clips {
        let Some(mut data) = owner(original) else { continue; };
        let music_tail = remap.get(&original.id);
        let dependencies: Vec<_> = data.narration_ids.iter().filter_map(|id| remap.get(id).map(|tail| (id.clone(),tail.clone()))).collect();
        if music_tail.is_none() && dependencies.is_empty() { continue; }
        for (head,tail) in dependencies {
            data.narration_ids.push(tail.clone());
            if let Some(rows) = &mut data.activity {
                let mut row = rows.iter().find(|row| row.clip_id == head).cloned().ok_or_else(|| duck_error("Split narration analysis is missing"))?;
                row.clip_id = tail;
                rows.push(row);
            }
        }
        if data.narration_ids.len() > 256 { return Err(duck_error("Ducking narration selection exceeds 256 clips")); }
        for id in std::iter::once(&original.id).chain(music_tail) {
            let clip = after.clip(id).ok_or_else(|| duck_error("Ducking split target disappeared"))?;
            edits.push((id.clone(),regenerate(after,clip,data.clone(),locked)?));
        }
    }
    publish_owners(after,edits)
}

/// Merging owned music is safe only when every piece has the same ducking
/// settings. A selected narration merge must not silently absorb a clip
/// outside the selected narration set.
pub(crate) fn reconcile_ducking_merge(before: &Timeline, after: &mut Timeline,
    selected: &[String], survivor: &str, locked: &[String]) -> Result<(), CommandError> {
    let selected_set: HashSet<_> = selected.iter().collect();
    let owned: Vec<_> = selected.iter().filter_map(|id| before.clip(id).and_then(owner)).collect();
    if !owned.is_empty() && (owned.len() != selected.len() || owned.iter().any(|d| {
        let f=&owned[0];
        d.narration_ids != f.narration_ids || d.activity != f.activity || d.gain != f.gain
            || d.attack != f.attack || d.release != f.release || d.base != f.base
    })) { return Err(duck_error("Clear incompatible or manual ducking before merging music clips")); }
    let mut edits=Vec::new();
    for original in &before.clips {
        let Some(mut data)=owner(original) else { continue; };
        if selected_set.contains(&original.id) && original.id != survivor { continue; }
        let hits = data.narration_ids.iter().filter(|id| selected_set.contains(id)).count();
        if hits != 0 {
            if hits != selected.len() { return Err(duck_error("Merge only narration clips belonging to the same ducking selection, or clear ducking first")); }
            data.narration_ids.retain(|id| !selected_set.contains(id));
            data.narration_ids.push(survivor.into());
            if let Some(rows)=&mut data.activity {
                let mut merged: Vec<_>=rows.iter().filter(|r| selected_set.contains(&r.clip_id)).cloned().collect();
                merged.sort_by(|a,b| a.source_start.total_cmp(&b.source_start));
                let mut row=merged.first().cloned().ok_or_else(|| duck_error("Merged narration analysis missing"))?;
                for next in merged.into_iter().skip(1) {
                    if next.media_id!=row.media_id || next.audio_stream!=row.audio_stream || next.source_start>row.source_end+1e-6 {
                        return Err(duck_error("Merged narration has incompatible analysis windows"));
                    }
                    row.source_end=row.source_end.max(next.source_end);
                    row.spans.extend(next.spans);
                }
                row.spans.sort_by(|a,b| a.0.total_cmp(&b.0));
                let mut union: Vec<(f64,f64)>=Vec::new();
                for (s,e) in row.spans {
                    if let Some(last)=union.last_mut() { if s<=last.1 { last.1=last.1.max(e); continue; } }
                    union.push((s,e));
                }
                row.spans=union; row.clip_id=survivor.into();
                rows.retain(|r| !selected_set.contains(&r.clip_id)); rows.push(row);
            }
        }
        if hits==0 && original.id!=survivor { continue; }
        let Some(clip)=after.clip(&original.id) else { continue; };
        edits.push((clip.id.clone(),regenerate(after,clip,data,locked)?));
    }
    publish_owners(after,edits)
}

/// A copied music clip owns a fresh envelope only if all of its narration
/// was copied in the same operation. Otherwise retain its audible baked
/// keys as independent manual automation, with no cross-project dependency.
pub(crate) fn reconcile_ducking_copies(timeline: &mut Timeline,
    remap: &std::collections::HashMap<String,String>, locked: &[String]) -> Result<(), CommandError> {
    let mut edits=Vec::new();
    let mut independent=Vec::new();
    for (source,id) in remap {
        let Some(clip)=timeline.clip(id) else { continue; };
        if !clip.extra.contains_key(DUCK_OWNER) { continue; }
        let mut original=clip.clone();
        original.id=source.clone();
        let Some(mut data)=owner(&original) else { independent.push(id.clone()); continue; };
        if data.narration_ids.iter().any(|dep| !remap.contains_key(dep)) {
            independent.push(id.clone()); continue;
        }
        for dep in &mut data.narration_ids { *dep=remap[dep].clone(); }
        if let Some(rows)=&mut data.activity {
            for row in rows { row.clip_id=remap[&row.clip_id].clone(); }
        }
        edits.push((id.clone(),regenerate(timeline,clip,data,locked)?));
    }
    for id in independent { if let Some(clip)=timeline.clip_mut(&id) { clip.extra.remove(DUCK_OWNER); } }
    publish_owners(timeline,edits)
}

/// Refresh intact owned envelopes after an edit moves the music or its
/// explicitly chosen narration clips. Do not infer new speech or overwrite
/// a manual edit. A locked music target makes the dependent edit fail closed.
pub(crate) fn refresh_music_ducking(before: &Project, project: &mut Project, locked: &[String]) -> Result<(), CommandError> {
    let mut pending = Vec::new();
    for timeline in &project.timelines {
        let Some(old) = before.timelines.iter().find(|t| t.id == timeline.id) else { continue; };
        if Arc::ptr_eq(old, timeline) { continue; }
        for clip in &timeline.clips {
            let Some(previous) = old.clip(&clip.id) else { continue; };
            // Native trim rewindows the original volume keys. Recognize only
            // an exact match to that operation; never adopt manual edits.
            let mut trimmed = false;
            let mut data = if let Some(data) = owner(clip) { data } else {
                let Some(data) = owner(previous) else { continue; };
                if clip.extra.get(DUCK_OWNER) != previous.extra.get(DUCK_OWNER) || clip.volume != previous.volume
                    || clip.media_id != previous.media_id || clip.speed != previous.speed
                    || clip.duration == previous.duration || clip.speed <= 0.0 { continue; }
                let mut expected = previous.clone();
                let from = (clip.source_start-previous.source_start)/previous.speed;
                expected.rewindow_keys(previous.duration,from,from+clip.duration);
                if !expected.keys_on(KeyProperty::Volume).eq(clip.keys_on(KeyProperty::Volume)) { continue; }
                trimmed = true;
                data
            };
            // A direct apply/clear has its own freshly generated envelope.
            if owner(previous).as_ref() != Some(&data) { continue; }
            let now = speech_spans(timeline, &data.narration_ids, data.activity.as_deref())?;
            let then = speech_spans(old, &data.narration_ids, data.activity.as_deref())?;
            if !trimmed && previous.start == clip.start && previous.duration == clip.duration && then == now { continue; }
            if !editable_music(timeline, clip, if timeline.id == before.active().id { locked } else { &[] }) {
                return Err(duck_error("A dependent music ducking track is locked or not editable"));
            }
            let points = duck_envelope(&now, clip.start, clip.duration, data.gain, data.attack, data.release);
            if clip.keys.iter().filter(|key| key.property != KeyProperty::Volume).count() + points.len() > 2048 {
                return Err(duck_error("Ducking refresh exceeds the GPU keyframe limit"));
            }
            data.keys = points.into_iter().map(|(at, factor)| crate::model::ClipKey {
                property: KeyProperty::Volume, at, value: data.base * factor, ease: KeyEase::LINEAR,
            }).collect();
            pending.push((timeline.id.clone(), clip.id.clone(), data));
        }
    }
    for (tid, id, data) in pending {
        if let Some(timeline) = project.timelines.iter_mut().find(|t| t.id == tid) {
            let clip = Arc::make_mut(timeline).clip_mut(&id).expect("validated ducking target");
            write_owner(clip, data)?;
        }
    }
    Ok(())
}

fn apply_music_ducking(
    project: &mut Project, locked: &[String], music: &[String], narration: &[String],
    gain: f64, attack: f64, release: f64, activity: Option<Vec<DuckingActivity>>,
) -> Result<Outcome, CommandError> {
    if music.is_empty() || narration.is_empty() || music.len() > 256 || narration.len() > 256
        || !gain.is_finite() || !(0.0..1.0).contains(&gain)
        || !attack.is_finite() || !(0.01..=10.0).contains(&attack)
        || !release.is_finite() || !(0.01..=10.0).contains(&release) {
        return Err(duck_error("Select 1–256 music and narration clips; duck gain must be 0–1 (exclusive of 1), ramps 0.01–10 seconds"));
    }
    let unique: HashSet<_> = music.iter().chain(narration).collect();
    if unique.len() != music.len() + narration.len() {
        return Err(duck_error("Music and narration must be distinct, unique clip IDs"));
    }
    let timeline = project.active();
    let audible = |clip: &Clip| {
        clip.muted != Some(true) && clip.duration.is_finite() && clip.duration > 0.0
            && clip.start.is_finite() && (clip.start + clip.duration).is_finite()
            && timeline.track(&clip.track_id).is_some_and(|track| !track.muted)
            && project.media_by_id(&clip.media_id).is_some_and(|media| !media.placeholder
                && (clip.kind == ClipKind::Audio || (clip.kind == ClipKind::Video && media.has_audio)))
            && crate::drag_edit::visible_compound_group(clip).is_none()
    };
    for id in narration {
        let clip = timeline.clip(id).ok_or_else(|| duck_error("Narration clip is missing"))?;
        if !audible(clip) || (!clip.is_keyed(KeyProperty::Volume) && clip.volume <= 0.0) {
            return Err(duck_error("Narration must be an audible independent audio or video clip"));
        }
    }
    let speech = speech_spans(timeline, narration, activity.as_deref())?;
    let mut edits = Vec::new();
    for id in music {
        let clip = timeline.clip(id).ok_or_else(|| duck_error("Music clip is missing"))?;
        if clip.kind != ClipKind::Audio || !audible(clip)
            || locked.contains(&clip.track_id) || clip.detached_from.is_some()
            || !timeline.track(&clip.track_id).is_some_and(|track| track.visible
                && track.extra.get("locked").and_then(serde_json::Value::as_bool) != Some(true))
            || (clip.is_keyed(KeyProperty::Volume) && owner(clip).is_none()) || !clip.volume.is_finite() || clip.volume <= 0.0 {
            return Err(duck_error("Music must be editable with positive volume and no manual volume keys"));
        }
        let points = duck_envelope(&speech, clip.start, clip.duration, gain, attack, release);
        if !points.is_empty() || owner(clip).is_some() || activity.is_some() {
            // Existing owned keys are replaced rather than counted twice.
            if clip.keys.len() - owner(clip).map_or(0, |data| data.keys.len()) + points.len() > 2048 {
                return Err(duck_error("Ducking exceeds the GPU keyframe limit; split the music clip first"));
            }
            let keys: Vec<_> = points.into_iter().map(|(at, factor)| crate::model::ClipKey {
                property: KeyProperty::Volume, at, value: clip.volume * factor, ease: KeyEase::LINEAR,
            }).collect();
            let data = DuckOwner { music_id: id.clone(), narration_ids: narration.to_vec(), gain, attack, release, base: clip.volume, keys, activity: activity.clone() };
            if owner(clip).as_ref() != Some(&data) { edits.push((id.clone(), data)); }
        }
    }
    // All targets are validated before any mutation. Preserve existing non-volume keys.
    let applied = !edits.is_empty();
    for (id, data) in edits {
        let clip = project.active_mut().clip_mut(&id).expect("validated music clip");
        write_owner(clip, data)?;
    }
    Ok(Outcome { applied, created_id: None })
}

#[cfg(test)]
mod ducking_tests {
    use super::*;

    fn duck_fixture() -> Project {
        let mut project=Project::new();
        project.media.push(crate::model::MediaItem {
            id:"m1".into(),path:"narration.wav".into(),name:"Narration".into(),
            kind:crate::model::MediaKind::Audio,duration:Some(20.0),has_audio:true,..Default::default()
        });
        let track=project.active().tracks[0].id.clone();
        project.active_mut().tracks.push(Track { id:"duckMusic".into(), visible:true,muted:false,extra:Default::default() });
        let mut voice=Clip::blank("voice",&track,ClipKind::Audio,"Narration",2.0,4.0);
        voice.media_id="m1".into();
        let mut music=Clip::blank("music","duckMusic",ClipKind::Audio,"Music",0.0,10.0);
        music.media_id="m1".into();
        project.active_mut().clips.extend([Arc::new(voice),Arc::new(music)]);
        apply_music_ducking(&mut project,&[], &["music".into()], &["voice".into()],0.25,0.25,0.5,None).unwrap();
        project
    }

    #[test]
    fn movement_refreshes_intact_keys_and_locked_music_rolls_back() {
        let before=duck_fixture();
        let mut after=before.clone();
        after.active_mut().clip_mut("voice").unwrap().start=4.0;
        assert!(refresh_music_ducking(&before,&mut after,&["duckMusic".into()]).is_err());
        refresh_music_ducking(&before,&mut after,&[]).unwrap();
        let music=after.active().clip("music").unwrap();
        assert!(owns_music_ducking(music));
        assert!(music.keys_on(KeyProperty::Volume).any(|k| (k.at-0.4).abs()<1e-9 && k.value==0.25));
    }

    #[test]
    fn manual_key_change_cannot_be_cleared_by_ducking_reset() {
        let mut project=duck_fixture();
        let music=project.active_mut().clip_mut("music").unwrap();
        music.keys.iter_mut().find(|k| k.property==KeyProperty::Volume).unwrap().value=0.91;
        let before=project.clone();
        assert!(clear_music_ducking(&mut project,&[],&["music".into()]).is_err());
        assert_eq!(before,project);
    }

    #[test]
    fn narration_split_then_merge_retains_both_dependencies() {
        let mut project=duck_fixture();
        let mut mint=IdMint::default();
        mint.adopt_project(&project);
        let result=super::super::apply(&mut project,&mut mint,Command::SplitClips { clip_ids:vec!["voice".into()],time:4.0 }).unwrap();
        let tail=result.created_id.unwrap();
        let data=owner(project.active().clip("music").unwrap()).unwrap();
        assert!(data.narration_ids.contains(&tail));
        super::super::apply(&mut project,&mut mint,Command::MergeClips { clip_ids:vec!["voice".into(),tail] }).unwrap();
        let data=owner(project.active().clip("music").unwrap()).unwrap();
        assert_eq!(data.narration_ids,vec![String::from("voice")]);
    }

    #[test]
    fn narration_generates_attack_hold_and_release() {
        let points = duck_envelope(&[(2.0, 4.0)], 0.0, 10.0, 0.25, 1.0, 1.0);
        assert_eq!(points, vec![(0.0,1.0),(0.1,1.0),(0.2,0.25),(0.4,0.25),(0.5,1.0),(1.0,1.0)]);
    }

    #[test]
    fn nearby_narration_spans_hold_and_clipped_music_stays_ducked() {
        let points = duck_envelope(&[(2.0, 4.0),(4.5, 6.0)], 3.0, 2.0, 0.2, 0.5, 0.5);
        assert_eq!(points, vec![(0.0,0.2),(1.0,0.2)]);
        assert!(duck_envelope(&[(2.0,4.0)], 8.0, 2.0, 0.2, 0.5, 0.5).is_empty());
    }
}
