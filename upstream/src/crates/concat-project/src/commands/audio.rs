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
