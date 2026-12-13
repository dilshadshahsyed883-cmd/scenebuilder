// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer and Concat contributors

//! Placing, moving and cutting clips: the edits that change what is on the timeline and when.
//!
//! One arm per command, exactly as [`super::apply`] routes them here;
//! everything these arms share lives in the parent module.

use super::*;

fn editable_lane(t:&Timeline,id:&str,locked:&[String])->bool {
    !locked.iter().any(|v|v==id) && t.track(id).is_some_and(|track|
        track.visible && track.extra.get("locked").and_then(serde_json::Value::as_bool)!=Some(true))
}
fn valid_span(start:f64,duration:f64)->bool {
    start.is_finite() && duration.is_finite() && start>=0.0 && duration>=MIN_CLIP_DURATION
        && start+duration<=crate::model::ranges::MAX_TIME
}
fn invalid_geometry()->CommandError {
    CommandError::UnsafeEdit{reason:"Edit exceeds native timeline bounds".into()}
}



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
    let authored_text=matches!(&command,Command::AddAuthoredTextClip{..});
    match command {
        Command::CopyClips { copies } => {
            let mut staged = project.clone();
            let mut next = mint.clone();
            let mut ids = std::collections::HashMap::new();
            let selected:HashSet<_>=copies.iter().map(|c|c.id.as_str()).collect();
            for source in &copies {
                if source.id.is_empty() || ids.contains_key(&source.id) {
                    return Err(CommandError::UnsafeEdit { reason: "Copy selection contains duplicate clip IDs".into() });
                }
                let track = staged.active().track(&source.track_id).ok_or(CommandError::TrackGone)?;
                if locked.contains(&source.track_id) || !track.visible
                    || track.extra.get("locked").and_then(serde_json::Value::as_bool)==Some(true) {
                    return Err(CommandError::UnsafeEdit { reason: "Copy destination is hidden or locked".into() });
                }
                if matches!(source.kind, ClipKind::Video | ClipKind::Image | ClipKind::Audio)
                    && staged.media_by_id(&source.media_id).is_none() {
                    return Err(CommandError::MediaGone);
                }
                if matches!(source.kind, ClipKind::Video | ClipKind::Image)
                    && super::editing::audio_lane(staged.active(), &source.track_id) {
                    return Err(CommandError::UnsafeEdit { reason: "Cannot place visual media on a narration track".into() });
                }
                if !source.start.is_finite() || !source.duration.is_finite() || !source.speed.is_finite()
                    || !source.source_start.is_finite() || source.source_start < 0.0
                    || source.duration < MIN_CLIP_DURATION || source.speed <= 0.0
                    || !(source.start+source.duration).is_finite()
                    || source.start < 0.0 || source.start+source.duration>crate::model::ranges::MAX_TIME
                    || source.source_start>crate::model::ranges::MAX_TIME || !(MIN_SPEED..=MAX_SPEED).contains(&source.speed) {
                    return Err(CommandError::UnsafeEdit { reason: "Invalid copied clip timing".into() });
                }
                if source.speed_curve.as_ref().is_some_and(|points|crate::speed::curve_of(points).is_none()){
                    return Err(CommandError::UnsafeEdit{reason:"Invalid copied speed curve".into()});
                }
                for key in ["canvasOwner","gpuCaptionSource"] {
                    if source.extra.get(key).and_then(serde_json::Value::as_str).is_some_and(|id|!selected.contains(id)){
                        return Err(CommandError::UnsafeEdit{reason:"Copy linked visual companions together with their source".into()});
                    }
                }
                ids.insert(source.id.clone(), next.next("c"));
            }
            crate::compound::validate_copy_dependencies(&copies)?;
            let mut snapshot: Option<serde_json::Value> = None;
            let mut last = None;
            let mut groups=std::collections::HashMap::<String,String>::new();
            let mut touched=HashSet::new();
            for mut copy in copies {
                if let Some(raw)=copy.extra.remove(crate::compound::CLIPBOARD_STYLES_KEY){
                    if snapshot.as_ref().is_some_and(|previous|previous!=&raw){return Err(CommandError::UnsafeEdit{reason:"Inconsistent compound clipboard snapshot".into()});}
                    snapshot=Some(raw);
                }
                copy.id = ids[&copy.id].clone();
                if crate::drag_edit::group_of(&copy).is_some() {
                    crate::drag_edit::remap_clip_groups(&mut copy,&mut groups,&mut next);
                    touched.insert(copy.track_id.clone());
                } else {
                    copy.start = staged.active().nearest_free_start(&copy.track_id, copy.start.max(0.0), copy.duration, &[]);
                }
                if !valid_span(copy.start,copy.duration){return Err(invalid_geometry());}
                touched.insert(copy.track_id.clone());
                copy.name = format!("{} copy", copy.name);
                copy.detached_from = copy.detached_from.as_ref().and_then(|id| ids.get(id)).cloned();
                for key in ["canvasOwner", "gpuCaptionSource"] {
                    if let Some(parent) = copy.extra.get(key).and_then(serde_json::Value::as_str).and_then(|id| ids.get(id)).cloned() {
                        copy.extra.insert(key.into(), serde_json::json!(parent));
                    }
                }
                if let Some(original) = copy.extra.get_mut("canvasOriginal").and_then(serde_json::Value::as_object_mut) {
                    original.insert("id".into(), serde_json::json!(copy.id));
                    original.insert("trackId".into(), serde_json::json!(copy.track_id));
                }
                last = Some(copy.id.clone());
                staged.active_mut().clips.push(Arc::new(copy));
            }
            super::audio::reconcile_ducking_copies(staged.active_mut(), &ids, locked)?;
            if !touched.is_empty(){crate::drag_edit::validate_exact_geometry(project,&staged,&touched)?;}
            // Clipboard clips may have originated on another timeline. Group
            // IDs are project-wide; import only complete copied source groups.
            if let Some(raw)=snapshot{
                crate::compound::paste_clipboard_styles(staged.active_mut(),raw,&groups,&ids)?;
            }else{
                for source in &project.timelines {
                    if !source.clips.iter().any(|c| ids.contains_key(&c.id)) { continue; }
                    crate::compound::copy_parent_styles(source,staged.active_mut(),&groups,&ids)?;
                }
            }
            let applied = last.is_some();
            *project = staged;
            *mint = next;
            Ok(Outcome { created_id: last, applied })
        }

        Command::AddClip {
            media_id,
            track_id,
            start,
            ripple,
        } => {
            let media = project
                .media_by_id(&media_id)
                .ok_or(CommandError::MediaGone)?
                .clone();
            if !valid_span(start,clip_length(&media)){return Err(invalid_geometry());}
            let mut staged=project.clone();
            let timeline = staged.active_mut();
            if timeline.track(&track_id).is_none() {
                return Err(CommandError::TrackGone);
            }
            if !editable_lane(timeline,&track_id,locked){return Err(CommandError::UnsafeEdit{reason:"Insert destination is hidden or locked".into()});}
            if media.kind != MediaKind::Audio && super::editing::audio_lane(timeline, &track_id) {
                return Err(CommandError::UnsafeEdit {
                    reason: "Cannot place visual media on a narration track".into(),
                });
            }
            // Magnetic, the lane makes room; otherwise the clip takes the
            // nearest gap it fits, never the top of another clip.
            let start = if ripple {
                ripple_room_for(timeline, &track_id, start, &media)
            } else {
                timeline.nearest_free_start(&track_id, start, clip_length(&media), &[])
            };
            if !valid_span(start,clip_length(&media))||timeline.clips.iter().any(|c|!valid_span(c.start,c.duration)){return Err(invalid_geometry());}
            crate::drag_edit::validate_group_motion(project,&staged)?;
            let timeline=staged.active_mut();
            let id = mint.next("c");
            timeline
                .clips
                .push(Arc::new(default_clip(id.clone(), track_id, &media, start)));
            *project=staged;
            Ok(Outcome {
                created_id: Some(id),
                applied: true,
            })
        }

        Command::AddClipAtFirstFree { media_id, start } => {
            let media = project
                .media_by_id(&media_id)
                .ok_or(CommandError::MediaGone)?
                .clone();
            let duration = clip_length(&media);
            if !valid_span(start,duration){return Err(invalid_geometry());}
            let timeline = project.active_mut();
            let track_id = timeline.tracks.iter()
                .find(|track| editable_lane(timeline,&track.id,locked)
                    && (if media.kind == MediaKind::Audio {
                        // Automatic sound placement must not select a silent lane.
                        track.visible && !track.muted
                    } else {
                        !super::editing::audio_lane(timeline, &track.id)
                    })
                    && timeline.is_free(&track.id, start, duration, &[]))
                .map(|track| track.id.clone())
                .unwrap_or_else(|| fresh_track(timeline, mint));
            let id = mint.next("c");
            timeline
                .clips
                .push(Arc::new(default_clip(id.clone(), track_id, &media, start)));
            Ok(Outcome {
                created_id: Some(id),
                applied: true,
            })
        }

        Command::AddClipsInSequence {
            media_ids,
            track_id,
            start,
            ripple,
        } => {
            let items = media_ids
                .iter()
                .map(|id| {
                    project
                        .media_by_id(id)
                        .cloned()
                        .ok_or(CommandError::MediaGone)
                })
                .collect::<Result<Vec<_>, _>>()?;
            if items.is_empty() {
                return Ok(Outcome {
                    created_id: None,
                    applied: false,
                });
            }
            let total: f64 = items.iter().map(clip_length).sum();
            if !valid_span(start,total){return Err(invalid_geometry());}
            let has_visual = items.iter().any(|item| item.kind != MediaKind::Audio);
            let mut staged=project.clone();
            let mut next=mint.clone();
            let timeline = staged.active_mut();
            let free_range = track_id.is_none();
            let track_id = match track_id {
                Some(id) if timeline.track(&id).is_none() => return Err(CommandError::TrackGone),
                Some(id) if !editable_lane(timeline,&id,locked)=>return Err(CommandError::UnsafeEdit{reason:"Sequence destination is hidden or locked".into()}),
                Some(id) if has_visual && super::editing::audio_lane(timeline, &id) => {
                    return Err(CommandError::UnsafeEdit {
                        reason: "Cannot ripple visual media through narration".into(),
                    });
                }
                Some(id) => id,
                None => timeline.tracks.iter()
                    .find(|track| editable_lane(timeline,&track.id,locked)
                        && (if has_visual {
                            !super::editing::audio_lane(timeline, &track.id)
                        } else {
                            // Match single-sound automatic placement: a
                            // sequence of sounds must not land on a silent lane.
                            track.visible && !track.muted
                        })
                        && timeline.is_free(&track.id, start, total, &[]))
                    .map(|track| track.id.clone())
                    .unwrap_or_else(|| fresh_track(timeline, &mut next)),
            };
            let mut at = start;
            let mut first = None;
            for media in &items {
                let place = if ripple {
                    ripple_room_for(timeline, &track_id, at, media)
                } else if free_range {
                    at
                } else {
                    timeline.nearest_free_start(&track_id, at, clip_length(media), &[])
                };
                if !valid_span(place,clip_length(media)){return Err(invalid_geometry());}
                let id = next.next("c");
                timeline.clips.push(Arc::new(default_clip(
                    id.clone(),
                    track_id.clone(),
                    media,
                    place,
                )));
                first.get_or_insert(id);
                at = place + clip_length(media);
            }
            if timeline.clips.iter().any(|c|!valid_span(c.start,c.duration)){return Err(invalid_geometry());}
            crate::drag_edit::validate_group_motion(project,&staged)?;
            *project=staged;
            *mint=next;
            Ok(Outcome {
                created_id: first,
                applied: true,
            })
        }

        Command::AddTextClip {
            track_id,
            start,
            style,
            duration,
            offset_y,
            above,
        } | Command::AddAuthoredTextClip {
            track_id,
            start,
            style,
            duration,
            offset_y,
            above,
        } => {
            let style = style.unwrap_or_default();
            let duration = duration
                .unwrap_or(DEFAULT_TEXT_DURATION)
                .max(MIN_CLIP_DURATION);
            let timeline = project.active_mut();
            let track_id = match track_id {
                Some(id) if timeline.track(&id).is_some() => id,
                Some(_) => return Err(CommandError::TrackGone),
                // Every lane above the video is taken: a new one at the top
                // for the words to land on.
                None if above => first_free_track_above(timeline, start, duration, locked)
                    .unwrap_or_else(|| fresh_track(timeline, mint)),
                None => first_free_track(timeline, start, duration, locked)
                    .unwrap_or_else(|| fresh_track(timeline, mint)),
            };
            let start = timeline.nearest_free_start(&track_id, start, duration, &[]);
            let id = mint.next("c");
            let mut clip = Clip::blank(
                id.clone(),
                track_id,
                ClipKind::Text,
                first_line(&style.content),
                start,
                duration,
            );
            clip.offset_y = offset_y.unwrap_or(0.0).clamp(-MAX_OFFSET, MAX_OFFSET);
            clip.text = Some(style);
            if authored_text {
                clip.extra.insert("concatAuthoredTitle".into(),serde_json::Value::Bool(true));
            }
            timeline.clips.push(Arc::new(clip));
            Ok(Outcome {
                created_id: Some(id),
                applied: true,
            })
        }

        Command::AddShapeClip {
            track_id,
            above,
            start,
            style,
            duration,
            name,
        } => {
            let style = style.unwrap_or_default().tidy();
            let duration = duration
                .unwrap_or(DEFAULT_TEXT_DURATION)
                .max(MIN_CLIP_DURATION);
            let timeline = project.active_mut();
            let track_id = match track_id {
                Some(id) if timeline.track(&id).is_some() => id,
                Some(_) => return Err(CommandError::TrackGone),
                None if above => first_free_track_above(timeline, start, duration, locked)
                    .unwrap_or_else(|| fresh_track(timeline, mint)),
                None => first_free_track(timeline, start, duration, locked)
                    .unwrap_or_else(|| fresh_track(timeline, mint)),
            };
            let start = timeline.nearest_free_start(&track_id, start, duration, &[]);
            let id = mint.next("c");
            let name = if name.trim().is_empty() {
                style.kind.id().to_owned()
            } else {
                name
            };
            let mut clip =
                Clip::blank(id.clone(), track_id, ClipKind::Shape, name, start, duration);
            clip.shape = Some(style);
            timeline.clips.push(Arc::new(clip));
            Ok(Outcome {
                created_id: Some(id),
                applied: true,
            })
        }

        Command::AddLayerClip {
            track_id,
            start,
            duration,
            effect_id,
            name,
        } => {
            let duration = duration
                .unwrap_or(DEFAULT_LAYER_DURATION)
                .max(MIN_CLIP_DURATION);
            let timeline = project.active_mut();
            let track_id = match track_id {
                Some(id) if timeline.track(&id).is_some() => id,
                Some(_) => return Err(CommandError::TrackGone),
                // Over the picture, as a title is: a layer treats what is
                // beneath it, and the bottom-first walk put one under the
                // footage whenever a lower lane was free, where it treated
                // nothing.
                None => first_free_track_above(timeline, start, duration, locked)
                    .unwrap_or_else(|| fresh_track(timeline, mint)),
            };
            let start = timeline.nearest_free_start(&track_id, start, duration, &[]);
            let id = mint.next("c");
            let name = if name.trim().is_empty() {
                effect_id.clone()
            } else {
                name
            };
            let mut clip =
                Clip::blank(id.clone(), track_id, ClipKind::Layer, name, start, duration);
            clip.video_effects = vec![AppliedFilter::new(effect_id)];
            timeline.clips.push(Arc::new(clip));
            Ok(Outcome {
                created_id: Some(id),
                applied: true,
            })
        }

        Command::AddHyperFramesClip { workspace, start, duration, source_start, speed } => {
            if workspace.trim().is_empty() || !std::path::Path::new(&workspace).is_absolute()
                || start < 0.0 || duration < MIN_CLIP_DURATION || source_start < 0.0
                || !(0.05..=16.0).contains(&speed)
                || !valid_span(start, duration)
            {
                return Err(invalid_geometry());
            }
            let timeline = project.active_mut();
            if let Some(index) = timeline.clips.iter().position(|clip| {
                clip.extra.get("hyperframesWorkspace")
                    .and_then(serde_json::Value::as_str) == Some(workspace.as_str())
            }) {
                let existing_id = timeline.clips[index].id.clone();
                let existing_duration = timeline.clips[index].duration;
                let previous_auto_duration = timeline.clips[index].extra
                    .get("hyperframesAutoDuration")
                    .and_then(serde_json::Value::as_f64)
                    .unwrap_or(existing_duration);
                if (existing_duration - previous_auto_duration).abs() <= 0.001 {
                    let mut updated = (*timeline.clips[index]).clone();
                    updated.duration = duration;
                    updated.extra.insert(
                        "hyperframesAutoDuration".to_owned(),
                        serde_json::json!(duration),
                    );
                    timeline.clips[index] = Arc::new(updated);
                    return Ok(Outcome { created_id: Some(existing_id), applied: true });
                }
                return Ok(Outcome { created_id: Some(existing_id), applied: false });
            }
            let track_id = first_free_track_above(timeline, start, duration, locked)
                .unwrap_or_else(|| fresh_track(timeline, mint));
            let start = timeline.nearest_free_start(&track_id, start, duration, &[]);
            let id = mint.next("c");
            let mut clip = Clip::blank(
                id.clone(), track_id, ClipKind::Layer,
                "HyperFrames Composition".to_owned(), start, duration
            );
            clip.source_start = source_start;
            clip.speed = speed;
            clip.extra.insert(
                "hyperframesWorkspace".to_owned(),
                serde_json::json!(workspace),
            );
            clip.extra.insert(
                "hyperframesAutoDuration".to_owned(),
                serde_json::json!(duration),
            );
            timeline.clips.push(Arc::new(clip));
            Ok(Outcome { created_id: Some(id), applied: true })
        }

        Command::MoveClips { moves } => {
            let mut seen = HashSet::new();
            let mut requested = Vec::with_capacity(moves.len());
            for wanted in &moves {
                let Some(clip) = project.active().clip(&wanted.clip_id) else {
                    continue;
                };
                if !seen.insert(&wanted.clip_id) || !wanted.start.is_finite() {
                    return Err(invalid_geometry());
                }
                let start = wanted.start.max(0.0);
                if !valid_span(start, clip.duration) {
                    return Err(invalid_geometry());
                }
                // A destination track can disappear between pointer-down and
                // commit. Keep the horizontal half of the drag and retain the
                // source lane rather than rejecting the entire edit.
                let destination = if project.active().track(&wanted.track_id).is_some() {
                    wanted.track_id.clone()
                } else {
                    clip.track_id.clone()
                };
                if !editable_lane(project.active(), &clip.track_id, locked)
                    || (destination != clip.track_id
                        && !editable_lane(project.active(), &destination, locked))
                {
                    return Err(CommandError::UnsafeEdit {
                        reason: "Move touches a hidden or locked lane".into(),
                    });
                }
                if clip.kind.is_visual()
                    && super::editing::audio_lane(project.active(), &destination)
                {
                    return Err(CommandError::UnsafeEdit {
                        reason: "Cannot move visual media onto an audio lane".into(),
                    });
                }
                requested.push(ClipMove {
                    clip_id: wanted.clip_id.clone(),
                    start,
                    track_id: destination,
                });
            }
            if requested.is_empty() {
                return Ok(Outcome::default());
            }
            let mut staged = project.clone();
            let timeline = staged.active_mut();
            // Onto another clip is never where a move lands: the group goes
            // to the nearest gap that holds it, and a move whose own clips
            // would cover each other stays where it was.
            let Some(moves) = timeline.resolve_moves(&requested) else {
                return Ok(Outcome::default());
            };
            let mut applied = false;
            for wanted in moves {
                if let Some(clip) = timeline.clip_mut(&wanted.clip_id) {
                    if !valid_span(wanted.start,clip.duration){return Err(invalid_geometry());}
                    applied |= assign(&mut clip.start, wanted.start);
                    applied |= assign(&mut clip.track_id, wanted.track_id);
                }
            }
            crate::drag_edit::validate_group_motion(project,&staged)?;
            *project=staged;
            Ok(Outcome {
                created_id: None,
                applied,
            })
        }

        Command::TrimClip {
            clip_id,
            edge,
            delta,
            ripple,
        } => {
            if !delta.is_finite() { return Err(CommandError::UnsafeEdit{reason:"Invalid trim delta".into()}); }
            let curve=match project.active().clip(&clip_id).and_then(|c|c.speed_curve.as_ref()) {
                Some(points)=>Some(crate::speed::curve_of(points).ok_or_else(||CommandError::UnsafeEdit{reason:"Invalid trim speed curve".into()})?),
                None=>None,
            };
            if let Some(c)=project.active().clip(&clip_id)
                && (locked.contains(&c.track_id)||!project.active().track(&c.track_id).is_some_and(|t|t.visible&&t.extra.get("locked").and_then(serde_json::Value::as_bool)!=Some(true))) {
                    return Err(CommandError::UnsafeEdit{reason:"Trim target is hidden or locked".into()});
                }
            // Ripple may shift stationary compound members on only one lane.
            let before=project.clone();
            let timeline = project.active_mut();
            let Some(clip) = timeline.clip_mut(&clip_id) else {
                return Ok(Outcome::default());
            };
            let track_id = clip.track_id.clone();
            let anchor = clip.start;
            let old_end = clip.start + clip.duration;
            // A plain trim stops at the neighbours; a magnetic one moves
            // them instead, so it has the lane's whole length.
            let (floor, ceiling) = if ripple {
                (0.0, f64::INFINITY)
            } else {
                let (before, after) = timeline
                    .room_around(&clip_id)
                    .unwrap_or((0.0, f64::INFINITY));
                (before, after)
            };
            let Some(clip) = timeline.clip_mut(&clip_id) else {
                return Ok(Outcome::default());
            };
            // What the trim did, and what the lane behind it does about
            // it when it is magnetic: `by` is how far the later clips
            // move, `behind` where "later" begins.
            let (applied, by, behind) = match edge {
                TrimEdge::End => {
                    let duration = (clip.duration + delta)
                        .min(ceiling - clip.start)
                        .min(crate::model::ranges::MAX_TIME-clip.start)
                        .max(MIN_CLIP_DURATION);
                    let old = clip.duration;
                    let applied = assign(&mut clip.duration, duration);
                    if applied {
                        if let Some(curve)=&curve {
                            let points=crate::speed::window_curve(curve,0.0,duration/old);
                            clip.speed=crate::speed::mean_of(&points);
                            clip.speed_curve=Some(points);
                        }
                        clip.rewindow_keys(old, 0.0, duration);
                        clip.rewindow_caption(0.0,duration);
                    }
                    (applied, duration - old, old_end - JOIN_EPSILON)
                }
                TrimEdge::Start => {
                    // Dragging the head moves the in-point too, so the pixels
                    // under the remaining part of the clip do not slide. The
                    // head cannot reach before the source begins.
                    let initial_rate=curve.as_ref().map(|c|c.points()[0].1).unwrap_or(clip.speed);
                    let shift = delta
                        .min(clip.duration - MIN_CLIP_DURATION)
                        .max(-clip.source_start / initial_rate)
                        .max(clip.duration-crate::model::ranges::MAX_TIME);
                    // A magnetic head trim never moves the clip, so the
                    // timeline's own start is no limit to it; a plain one
                    // stops at zero.
                    let start = if ripple {
                        clip.start + shift
                    } else {
                        (clip.start + shift).max(floor)
                    };
                    let moved = start - clip.start;
                    let duration = clip.duration - moved;
                    let consumed=curve.as_ref().map(|c|clip.duration*crate::speed::extended_consumed(c,moved/clip.duration)).unwrap_or(moved*clip.speed);
                    let source_start = (clip.source_start + consumed).max(0.0);
                    let old = clip.duration;
                    // Bitwise so no assignment is short-circuited away.
                    let applied = assign(&mut clip.start, start)
                        | assign(&mut clip.duration, duration)
                        | assign(&mut clip.source_start, source_start);
                    if applied {
                        if let Some(curve)=&curve {
                            let points=crate::speed::window_curve(curve,moved/old,1.0);
                            clip.speed=crate::speed::mean_of(&points);
                            clip.speed_curve=Some(points);
                        }
                        clip.rewindow_keys(old, moved, old);
                        clip.rewindow_caption(moved,old);
                    }
                    if ripple {
                        // The in-point moved; the clip stays put, and the
                        // lane behind it closes by what came off the head.
                        clip.start = anchor;
                    }
                    (applied, -moved, anchor + JOIN_EPSILON)
                }
            };
            if ripple && applied && by != 0.0 {
                for other in timeline.clips_where(|other| {
                    other.id != clip_id && other.track_id == track_id && other.start >= behind
                }) {
                    other.start += by;
                }
            }
            if applied {
                if project.active().clip(&clip_id).is_some_and(|c|!c.source_start.is_finite()||c.source_start<0.0||c.source_start>crate::model::ranges::MAX_TIME){
                    *project=before;return Err(invalid_geometry());
                }
                let touched=HashSet::from([track_id]);
                if let Err(error)=crate::drag_edit::collisions_preserving_existing(&before,project,Some(&touched))
                    .and_then(|_|crate::drag_edit::validate_group_motion(&before,project)){
                    *project=before;
                    return Err(error);
                }
            }
            Ok(Outcome {
                created_id: None,
                applied,
            })
        }

        Command::SplitClips { clip_ids, time } => {
            let roots=crate::compound::split_roots(project.active(),&clip_ids,time)?;
            if project.active().clips.iter().any(|c|roots.iter().any(|g|crate::compound::contains(c,g))
                && !editable_lane(project.active(),&c.track_id,locked)){
                return Err(CommandError::UnsafeEdit{reason:"Compound split touches a locked lane".into()});
            }
            let mut staged=project.clone();
            let mut next=mint.clone();
            let timeline = staged.active_mut();
            let requested: HashSet<_> = clip_ids.iter().cloned().collect();
            let mut seen = HashSet::new();
            let mut expanded: Vec<_> = clip_ids.into_iter().filter(|id|seen.insert(id.clone())).collect();
            expanded.sort_by(|a,b| {
                let start=|id:&str|timeline.clip(id).map(|c|c.start).unwrap_or(f64::INFINITY);
                start(a).total_cmp(&start(b)).then(a.cmp(b))
            });
            for piece in &timeline.clips {
                if piece.extra.get("canvasOwner").and_then(serde_json::Value::as_str)
                    .is_some_and(|owner|requested.contains(owner)) && !expanded.contains(&piece.id) {
                    expanded.push(piece.id.clone());
                }
            }
            for id in &expanded {
                if let Some(clip)=timeline.clip(id) {
                    let offset=time-clip.start;
                    if offset>MIN_CLIP_DURATION && offset<clip.duration-MIN_CLIP_DURATION
                        && (locked.contains(&clip.track_id) || !timeline.track(&clip.track_id).is_some_and(|track|
                            track.visible && track.extra.get("locked").and_then(serde_json::Value::as_bool)!=Some(true))) {
                        return Err(CommandError::UnsafeEdit{reason:"Split affects a hidden or locked lane".into()});
                    }
                }
            }
            let mut remap = std::collections::HashMap::new();
            let mut created = None;
            for clip_id in expanded {
                let Some(index) = timeline.clips.iter().position(|clip| clip.id == clip_id) else {
                    continue;
                };
                let clip: &Clip = &timeline.clips[index];
                let offset = time - clip.start;
                if offset <= MIN_CLIP_DURATION || offset >= clip.duration - MIN_CLIP_DURATION {
                    continue;
                }
                let whole = clip.duration;
                if !valid_span(clip.start,whole){return Err(invalid_geometry());}
                let windows=match &clip.speed_curve {
                    Some(points)=>Some(crate::speed::split_curve(points,offset/whole)
                        .ok_or_else(||CommandError::UnsafeEdit{reason:"Invalid speed curve at split".into()})?),
                    None=>None,
                };
                let (head_source, tail_source) = match &windows {
                    Some((_,_,consumed))=>(clip.source_start,clip.source_start+whole*consumed),
                    None=>split_source(clip.source_start,clip.speed,offset),
                };
                if !tail_source.is_finite()||!(0.0..=crate::model::ranges::MAX_TIME).contains(&tail_source){return Err(invalid_geometry());}
                let untouched = crate::canvas_preset::untouched_companion(clip)
                    && clip.extra.get("canvasOwner").and_then(serde_json::Value::as_str).is_some_and(|owner|requested.contains(owner));
                let mut tail = clip.clone();
                tail.id = next.next("c");
                tail.start = clip.start + offset;
                tail.duration = clip.duration - offset;
                tail.source_start = tail_source;
                if let Some((_,right,_))=&windows {
                    tail.speed=crate::speed::mean_of(right);
                    tail.speed_curve=Some(right.clone());
                }
                // The transition belongs to the cut at the original clip's
                // start, which the head keeps; the way in belongs to the
                // head and the way out to the tail, so neither piece plays
                // an entrance or an exit the whole did not have at the cut.
                tail.transition_in = None;
                tail.extra.remove("concatRandomTransition");
                tail.fade_in = 0.0;
                tail.rewindow_keys(whole, offset, whole);
                tail.rewindow_caption(offset,whole);
                if requested.contains(&clip_id) && !tail.extra.contains_key("canvasOwner") {
                    created = Some(tail.id.clone());
                }
                remap.insert(clip_id.clone(),tail.id.clone());
                if untouched { crate::canvas_preset::stamp_companion(&mut tail); }
                let head = timeline.clip_at_mut(index);
                head.duration = offset;
                head.source_start = head_source;
                if let Some((left,_,_))=windows {
                    head.speed=crate::speed::mean_of(&left);
                    head.speed_curve=Some(left);
                }
                head.fade_out = 0.0;
                head.rewindow_keys(whole, 0.0, offset);
                head.rewindow_caption(0.0,offset);
                if untouched { crate::canvas_preset::stamp_companion(head); }
                if created.is_none() && requested.contains(&clip_id) { created = Some(tail.id.clone()); }
                timeline.clips.insert(index + 1, Arc::new(tail));
            }
            let tails: HashSet<_> = remap.values().cloned().collect();
            for tail in timeline.clips_where(|c|tails.contains(&c.id)) {
                 if let Some(owner) = tail.extra.get("canvasOwner").and_then(serde_json::Value::as_str)
                    .and_then(|id|remap.get(id)).cloned() {
                    tail.extra.insert("canvasOwner".into(),serde_json::json!(owner));
                }
            }
            // Detached audio may be shorter than its video. Preserve the
            // source relationship on both sides, including unsplit right pieces.
            let mut audio_updates=Vec::new();
            for audio in &timeline.clips{
                let Some(source)=audio.detached_from.as_ref().and_then(|id|remap.get(id))else{continue;};
                if audio.start>=time-1e-6{
                    if !editable_lane(timeline,&audio.track_id,locked){
                        return Err(CommandError::UnsafeEdit{reason:"Split would remap detached audio on a hidden or locked lane".into()});
                    }
                    audio_updates.push((audio.id.clone(),source.clone()));
                }else if audio.start+audio.duration>time+1e-6{
                    return Err(CommandError::UnsafeEdit{reason:"Split crossing detached audio together with its source".into()});
                }
            }
            for (id,source) in audio_updates{
                if let Some(index)=timeline.clips.iter().position(|c|c.id==id){
                    timeline.clip_at_mut(index).detached_from=Some(source);
                }
            }
            // Track generated companions before hierarchy remapping changes
            // their snapshot. Preserve the distinction from manually edited layers.
            let generated: HashSet<_>=timeline.clips.iter().filter(|c|
                crate::canvas_preset::untouched_companion(c)).map(|c|c.id.clone()).collect();
            // Captions can occupy a shorter interval than their source.
            // Reassign every right-side caption, not only minted caption tails.
            // A crossing caption must be split in the same atomic transaction.
            let mut caption_updates=Vec::new();
            for caption in &timeline.clips{
                let Some(source)=caption.extra.get("gpuCaptionSource").and_then(serde_json::Value::as_str)
                    .and_then(|id|remap.get(id))else{continue;};
                if caption.start>=time-1e-6{
                    if !editable_lane(timeline,&caption.track_id,locked){
                        return Err(CommandError::UnsafeEdit{reason:"Split would remap a caption on a hidden or locked lane".into()});
                    }
                    caption_updates.push((caption.id.clone(),source.clone()));
                }else if caption.start+caption.duration>time+1e-6{
                    return Err(CommandError::UnsafeEdit{reason:"Split the crossing caption together with its source".into()});
                }
            }
            for (id,source) in caption_updates{
                if let Some(index)=timeline.clips.iter().position(|c|c.id==id){
                    timeline.clip_at_mut(index).extra.insert("gpuCaptionSource".into(),serde_json::json!(source));
                }
            }
            if let Some(right)=crate::compound::finish_split(project.active(),timeline,&mut next,&roots,time)?{
                created=Some(right);
            }
            for piece in timeline.clips_where(|c|generated.contains(&c.id)){
                if !crate::canvas_preset::untouched_companion(piece){
                    crate::canvas_preset::stamp_companion(piece);
                }
            }
            super::audio::reconcile_ducking_split(project.active(),timeline,&remap,locked)?;
            let applied = created.is_some();
            if applied{*project=staged;*mint=next;}
            Ok(Outcome { created_id: created, applied })
        }

        Command::ReplaceClipMedia {
            clip_id,
            item,
            source_start,
            enhanced,
        } => {
            if project.active().clip(&clip_id).is_none() {
                return Ok(Outcome::default());
            }
            // The copy's bin entry, or the one already there for its path:
            // two clips of one file enhanced in turn share one copy.
            let media_id = match project.media.iter().find(|media| media.path == item.path) {
                Some(existing) => existing.id.clone(),
                None => {
                    let id = mint.next("m");
                    project.media.push(MediaItem {
                        id: id.clone(),
                        path: item.path,
                        name: item.name,
                        duration: item.duration,
                        kind: item.kind,
                        width: item.width,
                        height: item.height,
                        frame_rate: item.frame_rate,
                        frame_rate_fraction: item.frame_rate_fraction,
                        video_codec: item.video_codec,
                        audio_codec: item.audio_codec,
                        has_audio: item.has_audio,
                        audio_tracks: item.audio_tracks,
                        origin: item.origin,
                        provenance: None,
                        placeholder: false,
                        color_range: None,
                        color_space: item.color_space,
                        extra: Default::default(),
                    });
                    id
                }
            };
            let timeline = project.active_mut();
            let Some(index) = timeline.clips.iter().position(|clip| clip.id == clip_id) else {
                return Ok(Outcome::default());
            };
            let clip = timeline.clip_at_mut(index);
            let link = if enhanced {
                // The original is the one Enhance started from, kept through
                // a second run on a clip already showing a copy.
                let original = clip
                    .enhanced
                    .as_ref()
                    .map(|link| link.original.clone())
                    .unwrap_or_else(|| clip.media_id.clone());
                Some(Enhanced {
                    original,
                    copy: media_id.clone(),
                    on: true,
                })
            } else {
                None
            };
            // Bitwise so no assignment is short-circuited away.
            let applied = assign(&mut clip.media_id, media_id.clone())
                | source_start.is_some_and(|start| assign(&mut clip.source_start, start.max(0.0)))
                | assign(&mut clip.enhanced, link);
            if !applied {
                return Ok(Outcome::default());
            }
            Ok(Outcome {
                created_id: Some(media_id),
                applied: true,
            })
        }

        Command::SetClipEnhanced { clip_id, on } => {
            let timeline = project.active_mut();
            let Some(index) = timeline.clips.iter().position(|clip| clip.id == clip_id) else {
                return Ok(Outcome::default());
            };
            let Some(link) = timeline.clips[index].enhanced.clone() else {
                return Ok(Outcome::default());
            };
            let clip = timeline.clip_at_mut(index);
            let media = if on {
                link.copy.clone()
            } else {
                link.original.clone()
            };
            let applied = assign(&mut clip.media_id, media)
                | assign(&mut clip.enhanced, Some(Enhanced { on, ..link }));
            Ok(Outcome {
                created_id: None,
                applied,
            })
        }

        Command::FreezeFrame {
            clip_id,
            time,
            duration,
            still,
        } => {
            let hold = duration
                .filter(|value| *value > 0.0)
                .unwrap_or(DEFAULT_FREEZE_DURATION)
                .max(MIN_CLIP_DURATION);

            let (kind, media_id, track_id, start, clip_duration, speed, source_start, picture) = {
                let timeline = project.active();
                let Some(clip) = timeline.clip(&clip_id) else {
                    return Ok(Outcome::default());
                };
                if clip.kind != ClipKind::Video && clip.kind != ClipKind::Image {
                    return Ok(Outcome::default());
                }
                let offset = time - clip.start;
                if offset <= MIN_CLIP_DURATION || offset >= clip.duration - MIN_CLIP_DURATION {
                    return Ok(Outcome::default());
                }
                (
                    clip.kind,
                    clip.media_id.clone(),
                    clip.track_id.clone(),
                    clip.start,
                    clip.duration,
                    clip.speed,
                    clip.source_start,
                    clip.clone(),
                )
            };

            let freeze_media_id = if kind == ClipKind::Image && still.is_none() {
                media_id
            } else {
                let Some(item) = still else {
                    return Ok(Outcome::default());
                };
                if let Some(existing) = project.media.iter().find(|media| media.path == item.path) {
                    existing.id.clone()
                } else {
                    let id = mint.next("m");
                    project.media.push(MediaItem {
                        id: id.clone(),
                        path: item.path,
                        name: item.name,
                        duration: item.duration,
                        kind: MediaKind::Image,
                        width: item.width,
                        height: item.height,
                        frame_rate: item.frame_rate,
                        frame_rate_fraction: item.frame_rate_fraction,
                        video_codec: item.video_codec,
                        audio_codec: None,
                        has_audio: false,
                        audio_tracks: Vec::new(),
                        origin: item.origin,
                        provenance: None,
                        placeholder: false,
                        color_range: None,
                        color_space: item.color_space,
                        extra: Default::default(),
                    });
                    id
                }
            };

            let timeline = project.active_mut();
            let Some(index) = timeline.clips.iter().position(|clip| clip.id == clip_id) else {
                return Ok(Outcome::default());
            };
            // The cut is a split's, so it leaves the pieces as a split does:
            // under a curve the map is not affine, and the in-point below
            // assumes it is, so both pieces go to the constant mean they
            // averaged.
            timeline.clip_at_mut(index).speed_curve = None;
            let offset = time - start;
            let (head_source, tail_source) = split_source(source_start, speed, offset);
            let mut tail = Clip::clone(&timeline.clips[index]);
            tail.id = mint.next("c");
            tail.start = time;
            tail.duration = clip_duration - offset;
            tail.source_start = tail_source;
            tail.transition_in = None;
            tail.fade_in = 0.0;
            tail.rewindow_keys(clip_duration, offset, clip_duration);
            let head = timeline.clip_at_mut(index);
            head.duration = offset;
            head.source_start = head_source;
            head.fade_out = 0.0;
            head.rewindow_keys(clip_duration, 0.0, offset);
            timeline.clips.insert(index + 1, Arc::new(tail));

            // Ripple every later placement on this track (including the new
            // tail) so the freeze does not sit on top of the remainder.
            for clip in timeline.clips_where(|clip| clip.track_id == track_id && clip.start >= time)
            {
                clip.start += hold;
            }

            // The still is the source clip turned into a picture: cloning it
            // first carries every look field - transform, effects, crop,
            // flips, whatever the model grows - and then the hold's own
            // facts overwrite the moving ones.
            let freeze_id = mint.next("c");
            let mut frozen = picture;
            frozen.id = freeze_id.clone();
            frozen.track_id = track_id;
            frozen.kind = ClipKind::Image;
            frozen.media_id = freeze_media_id;
            frozen.start = time;
            frozen.duration = hold;
            frozen.source_start = 0.0;
            frozen.speed = 1.0;
            frozen.speed_curve = None;
            frozen.volume = 1.0;
            frozen.fade_in = 0.0;
            frozen.fade_out = 0.0;
            frozen.filters = Vec::new();
            frozen.muted = None;
            frozen.detached_from = None;
            frozen.transition_in = None;
            frozen.text = None;
            timeline.clips.push(Arc::new(frozen));

            Ok(Outcome {
                created_id: Some(freeze_id),
                applied: true,
            })
        }

        Command::MergeClips { clip_ids } => {
            let mut staged=project.clone();
            let timeline = staged.active_mut();
            if let Some(reason) = why_not_merge(timeline, &clip_ids) {
                return Err(CommandError::CannotMerge { reason });
            }
            let mut ordered: Vec<Clip> = clip_ids
                .iter()
                .filter_map(|id| timeline.clip(id).cloned())
                .collect();
            ordered.sort_by(|left, right| left.start.total_cmp(&right.start));
            let first = ordered.first().expect("validated above").clone();
            let last = ordered.last().expect("validated above");
            let merged_duration = last.start + last.duration - first.start;

            // A set, not a Vec: the retain below tests every clip on the
            // timeline against it.
            let doomed: HashSet<String> =
                ordered.iter().skip(1).map(|clip| clip.id.clone()).collect();
            timeline.clips.retain(|clip| !doomed.contains(&clip.id));
            let survivor = timeline
                .clip_mut(&first.id)
                .expect("the first piece survives the retain");
            survivor.duration = merged_duration;
            // Every piece's keys land where they were on the picture; the
            // way out is the last piece's, as the way in is the first's.
            survivor.rewindow_keys(first.duration, 0.0, merged_duration);
            let unified=crate::unified_motion::saved(&first).is_some();
            for piece in ordered.iter().skip(1) {
                if unified {
                    // The surviving recipe was already rebaked to the new
                    // duration. Import effect keys, not a second motion ride.
                    let mut effects_only=piece.clone();
                    effects_only.keys.clear();
                    survivor.absorb_keys(&effects_only, piece.start - first.start);
                }else{
                    survivor.absorb_keys(piece, piece.start - first.start);
                }
            }
            survivor.fade_out = last.fade_out;
            super::audio::reconcile_ducking_merge(project.active(),timeline,&clip_ids,&first.id,locked)?;
            *project=staged;
            // A validated merge always absorbs at least one piece.
            Ok(Outcome {
                created_id: Some(first.id),
                applied: true,
            })
        }

        Command::ConsolidateClips { clip_ids, item } => {
            let clips = consolidation_clips(project.active(), &clip_ids)?;
            let first = &clips[0];
            let end = clips
                .iter()
                .map(|clip| clip.start + clip.duration)
                .fold(0.0, f64::max);
            let duration = end - first.start;
            if item.kind != MediaKind::Video
                || item.path.is_empty()
                || item.duration.is_none_or(|length| length + 1e-6 < duration)
            {
                return Err(CommandError::CannotMerge {
                    reason: "The merged video does not cover the selected clips.".into(),
                });
            }
            let path = item.path.clone();
            super::media::apply(project, mint, Command::AddMedia { item })?;
            let media = project
                .media
                .iter()
                .find(|media| media.path == path)
                .expect("imported above");
            let mut merged =
                default_clip(first.id.clone(), first.track_id.clone(), media, first.start);
            merged.duration = duration;
            let timeline = project.active_mut();
            let selected: HashSet<_> = clip_ids.iter().collect();
            timeline.clips.retain(|clip| !selected.contains(&clip.id));
            timeline.clips.push(Arc::new(merged));
            Ok(Outcome {
                created_id: Some(first.id.clone()),
                applied: true,
            })
        }

        Command::RemoveClips { clip_ids, ripple } => {
            let selected:HashSet<_>=clip_ids.iter().map(String::as_str).collect();
            if project.active().clips.iter().any(|c|selected.contains(c.id.as_str())&&!editable_lane(project.active(),&c.track_id,locked)){
                return Err(CommandError::UnsafeEdit{reason:"Delete touches a hidden or locked lane".into()});
            }
            let before=project.clone();
            let timeline = project.active_mut();
            let doomed: HashSet<&str> = clip_ids.iter().map(String::as_str).collect();
            // The spans going, per track, taken before they are gone: the
            // ripple closes exactly these.
            let removed: Vec<(String, f64, f64)> = timeline
                .clips
                .iter()
                .filter(|clip| doomed.contains(clip.id.as_str()))
                .map(|clip| {
                    (
                        clip.track_id.clone(),
                        clip.start,
                        clip.start + clip.duration,
                    )
                })
                .collect();
            let clip_count = timeline.clips.len();
            timeline
                .clips
                .retain(|clip| !doomed.contains(clip.id.as_str()));
            let applied = timeline.clips.len() != clip_count;
            if ripple && applied {
                close_gaps(timeline, &removed);
            }
            if ripple && applied {
                let touched=removed.iter().map(|(id,_,_)|id.clone()).collect();
                if let Err(error)=crate::drag_edit::collisions(project,Some(&touched))
                    .and_then(|_|crate::drag_edit::validate_group_motion(&before,project)){
                    *project=before;return Err(error);
                }
            }
            Ok(Outcome {
                created_id: None,
                applied,
            })
        }

        _ => unreachable!("commands::apply routes only this module's commands here"),
    }
}

/// A cut's incoming clip needs a contiguous preceding picture on its lane.
/// Only topology is considered here; transition duration policy is unchanged.
fn has_transition_neighbor(timeline: &Timeline, clip: &Clip) -> bool {
    let previous = timeline.clips.iter().filter(|other| other.id != clip.id
        && other.track_id == clip.track_id && other.start <= clip.start)
        .max_by(|a, b| a.start.total_cmp(&b.start).then(a.id.cmp(&b.id)));
    clip.kind.is_visual() && previous.is_some_and(|previous| previous.kind.is_visual()
        && (previous.start + previous.duration - clip.start).abs() < 0.5 / timeline.video.rate())
}

pub(super) fn reconcile_transition_links(before: &Project, after: &mut Project) {
    for timeline in &mut after.timelines {
        let Some(old) = before.timelines.iter().find(|t| t.id == timeline.id) else { continue; };
        let invalid: HashSet<_> = timeline.clips.iter().filter(|c| c.transition_in.is_some()
            && !has_transition_neighbor(timeline, c)
            && old.clip(&c.id).is_none_or(|previous| has_transition_neighbor(old, previous)))
            .map(|c| c.id.clone()).collect();
        for clip in Arc::make_mut(timeline).clips_where(|c| invalid.contains(&c.id)) {
            clip.transition_in = None;
            clip.extra.remove("concatRandomTransition");
        }
        crate::compound::prune_parent_transitions(Arc::make_mut(timeline));
    }
}

/// How far apart two clips may sit and still count as touching, in seconds.
const JOIN_EPSILON: f64 = 1e-6;

/// The ripple of a delete: pulls every clip that sits after a removed
/// span left by the length of the removed spans before it, on that clip's
/// own track. Spans that overlap count once - a clip behind two doomed
/// clips that shared five seconds moves by their union, not their sum, or
/// it would land in front of what was in front of it. A span reaching past
/// the clip's start counts only up to it, and nothing is pulled before
/// zero.
/// https://github.com/jub0t/Concat/issues/106
fn close_gaps(timeline: &mut Timeline, removed: &[(String, f64, f64)]) {
    let behind_a_span = |clip: &Clip| {
        removed
            .iter()
            .any(|(track, start, _)| *track == clip.track_id && *start < clip.start)
    };
    for clip in timeline.clips_where(behind_a_span) {
        let mut spans: Vec<(f64, f64)> = removed
            .iter()
            .filter(|(track, start, _)| *track == clip.track_id && *start < clip.start)
            .map(|(_, start, end)| (*start, end.min(clip.start)))
            .collect();
        if spans.is_empty() {
            continue;
        }
        spans.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut gap = 0.0;
        let (mut from, mut to) = spans[0];
        for (start, end) in spans.into_iter().skip(1) {
            if start <= to {
                to = to.max(end);
            } else {
                gap += to - from;
                from = start;
                to = end;
            }
        }
        gap += to - from;
        clip.start = (clip.start - gap).max(0.0);
    }
}

pub(super) fn default_clip(id: String, track_id: String, media: &MediaItem, start: f64) -> Clip {
    let kind = match media.kind {
        MediaKind::Video => ClipKind::Video,
        MediaKind::Audio => ClipKind::Audio,
        MediaKind::Image => ClipKind::Image,
    };
    let mut clip = Clip::blank(
        id,
        track_id,
        kind,
        media.name.clone(),
        start,
        clip_length(media),
    );
    clip.media_id = media.id.clone();
    clip
}

/// Makes room on `track_id` for a new clip at `start`: a drop onto the
/// middle of a clip lands at that clip's end instead, and every clip at
/// or after the place it lands moves right by the new clip's length, so
/// the new clip slots in and nothing is covered (#129). Returns where the
/// new clip lands. A drop with room to spare changes nothing.
fn ripple_room_for(timeline: &mut Timeline, track_id: &str, start: f64, media: &MediaItem) -> f64 {
    let duration = clip_length(media);
    // Dropped onto a clip: after it, rather than over it or through it.
    let start = timeline
        .clips
        .iter()
        .filter(|clip| {
            clip.track_id == track_id && clip.start < start && start < clip.start + clip.duration
        })
        .map(|clip| clip.start + clip.duration)
        .fold(start, f64::max);
    let end = start + duration;
    let overlaps = timeline.clips.iter().any(|clip| {
        clip.track_id == track_id && clip.start < end && start < clip.start + clip.duration
    });
    if !overlaps {
        return start;
    }
    for clip in timeline.clips_where(|clip| clip.track_id == track_id && clip.start >= start) {
        clip.start += duration;
    }
    start
}

/// How long a new clip of `media` is: a still's default hold, or the
/// file's own length.
pub(super) fn clip_length(media: &MediaItem) -> f64 {
    match media.kind {
        MediaKind::Image => DEFAULT_IMAGE_DURATION,
        _ => media.duration.unwrap_or(UNKNOWN_DURATION),
    }
}

/// The lowest track with nothing occupying `[start, start + duration)`.
/// `None` when every lane is taken there: the caller opens a new one
/// rather than covering a clip.
fn first_free_track(timeline: &Timeline, start: f64, duration: f64, locked: &[String]) -> Option<String> {
    timeline
        .tracks
        .iter()
        .find(|track| !locked.contains(&track.id) && timeline.is_free(&track.id, start, duration, &[]))
        .map(|track| track.id.clone())
}

/// A new, empty lane at the top, for a clip with nowhere else to go.
fn fresh_track(timeline: &mut Timeline, mint: &mut IdMint) -> String {
    let id = mint.next("t");
    timeline.tracks.push(Track {
        id: id.clone(),
        visible: true,
        muted: false,
        extra: Default::default(),
    });
    id
}

/// First free lane *above* the highest one occupied over `[start, start +
/// duration)`. `None` when every lane above is taken, which is the caller's
/// cue to mint a new one at the top.
///
/// Captions and titles go through this so they sit over the video, not
/// under it. The plain `first_free_track` still walks from the bottom,
/// which is what a sound or a picture wants.
fn first_free_track_above(timeline: &Timeline, start: f64, duration: f64, locked: &[String]) -> Option<String> {
    let end = start + duration;
    let occupied = |track_id: &str| {
        timeline.clips.iter().any(|clip| {
            clip.track_id == track_id && clip.start < end && start < clip.start + clip.duration
        })
    };
    let floor = timeline
        .tracks
        .iter()
        .enumerate()
        .filter(|(_, track)| occupied(&track.id))
        .map(|(row, _)| row + 1)
        .max()
        .unwrap_or(0);
    timeline
        .tracks
        .iter()
        .skip(floor)
        .find(|track| !locked.contains(&track.id) && !occupied(&track.id))
        .map(|track| track.id.clone())
}

/// Which side of the playhead [`delete_to_playhead`] takes away.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PlayheadSide {
    /// From the clip's start up to the playhead: CapCut's Delete Left (Q).
    Left,
    /// From the playhead to the clip's end: CapCut's Delete Right (W).
    Right,
}

/// Delete Left / Delete Right: each named clip that `at` runs through loses
/// what lies on `side` of it, as trims of the edge on that side brought to
/// `at` - so a head cut keeps the frames after the playhead where they
/// were in the source. More than one clip is one [`Command::Batch`], one
/// undo step. `ripple` closes each lane behind the cut, as a trim on the
/// magnetic timeline does.
///
/// A clip the instant misses, or grazes within [`MIN_CLIP_DURATION`] of an
/// end, is skipped, the way [`Command::SplitClips`] skips it: there is
/// nothing to take. So is a second clip on a lane that already has one:
/// a magnetic cut moves what comes after it, and the second clip's cut
/// was measured before that move. None when nothing is left to cut.
pub fn delete_to_playhead(
    timeline: &Timeline,
    clip_ids: &[String],
    at: f64,
    side: PlayheadSide,
    ripple: bool,
) -> Option<Command> {
    let mut lanes = HashSet::new();
    let mut trims: Vec<Command> = clip_ids
        .iter()
        .filter_map(|id| timeline.clip(id))
        .filter(|clip| {
            clip.start + MIN_CLIP_DURATION < at
                && at < clip.start + clip.duration - MIN_CLIP_DURATION
        })
        .filter(|clip| lanes.insert(clip.track_id.clone()))
        .map(|clip| {
            let (edge, delta) = match side {
                PlayheadSide::Left => (TrimEdge::Start, at - clip.start),
                PlayheadSide::Right => (TrimEdge::End, at - (clip.start + clip.duration)),
            };
            Command::TrimClip {
                clip_id: clip.id.clone(),
                edge,
                delta,
                ripple,
            }
        })
        .collect();
    match trims.len() {
        0 => None,
        1 => trims.pop(),
        _ => Some(Command::Batch { commands: trims }),
    }
}

/// Where each piece of a clip cut at `offset` begins in the source: the
/// head keeps its in-point and the tail starts `offset × speed` later, so
/// the two pieces together show exactly what the whole did.
fn split_source(source_start: f64, speed: f64, offset: f64) -> (f64, f64) {
    (source_start, source_start + offset * speed)
}

/// Why these clips cannot be merged, or None if they can. A sentence, because
/// a disabled button that will not say why is worse than no button.
pub fn why_not_merge(timeline: &Timeline, clip_ids: &[String]) -> Option<String> {
    if clip_ids.len() < 2 {
        return Some("Select two or more clips to merge.".to_owned());
    }
    let clips: Vec<&Clip> = clip_ids.iter().filter_map(|id| timeline.clip(id)).collect();
    if clips.len() < 2 {
        return Some("Select two or more clips to merge.".to_owned());
    }
    if clips.iter().any(|clip| clip.track_id != clips[0].track_id) {
        return Some("Merged clips must be on the same track.".to_owned());
    }
    if clips.iter().any(|clip| clip.media_id != clips[0].media_id) {
        return Some("Merged clips must come from the same file.".to_owned());
    }
    if clips.iter().any(|clip| clip.speed != clips[0].speed) {
        return Some("Merged clips must play at the same speed.".to_owned());
    }
    if clips.iter().any(|clip| clip.kind != clips[0].kind) {
        return Some("Merged clips must be the same kind.".to_owned());
    }
    // Independent slots are one recipe per clip. A merge of matching
    // recipes auto-fits once; incompatible recipes cannot be represented
    // without silently replacing one of the selected animations.
    let motion=crate::unified_motion::saved(clips[0]);
    if clips.iter().any(|clip|crate::unified_motion::saved(clip).is_some())
        && clips.iter().any(|clip|crate::unified_motion::saved(clip)!=motion
            || [crate::model::KeyProperty::Scale,crate::model::KeyProperty::OffsetX,
                crate::model::KeyProperty::OffsetY,crate::model::KeyProperty::Rotation,
                crate::model::KeyProperty::Opacity].into_iter().any(|p|clip.constant(p)!=clips[0].constant(p))) {
        return Some("Merged clips must have matching generated animation slots and base transforms.".into());
    }
    // A merge has only one native mask definition. Never discard a later
    // mask or interpolate a newly keyed channel across an unkeyed piece.
    if clips.iter().any(|clip| clip.mask != clips[0].mask) {
        return Some("Merged clips must have the same mask definition.".to_owned());
    }
    for property in crate::model::KeyProperty::MASK {
        if clips.iter().any(|clip| clip.is_keyed(property) != clips[0].is_keyed(property)) {
            return Some("Merged clips must have matching mask animation channels.".to_owned());
        }
    }
    if clips.iter().any(|clip| clip.speed_curve.is_some()) {
        return Some("A clip with a speed curve cannot be merged.".to_owned());
    }
    if clips
        .iter()
        .any(|clip| clip.audio_stream != clips[0].audio_stream)
    {
        return Some("Merged clips must play the same audio track.".to_owned());
    }

    let mut ordered = clips.clone();
    ordered.sort_by(|left, right| left.start.total_cmp(&right.start));
    for pair in ordered.windows(2) {
        let (previous, current) = (pair[0], pair[1]);
        if (current.start - (previous.start + previous.duration)).abs() > JOIN_EPSILON {
            return Some("Merged clips must touch, with no gap or overlap.".to_owned());
        }
        // A shared seam is one key position, so a discontinuity cannot be
        // represented without losing one side. Refuse instead of changing it.
        for property in crate::model::KeyProperty::MASK {
            if previous.is_keyed(property)
                && (previous.value_at(property, 1.0) - current.value_at(property, 0.0)).abs() > 1e-6 {
                return Some("Merged mask animations must meet at the cut.".to_owned());
            }
        }
        // The next piece starts where the last one's source ended.
        let continuous =
            current.source_start - (previous.source_start + previous.duration * previous.speed);
        if continuous.abs() > JOIN_EPSILON {
            return Some("These pieces are no longer in their original order.".to_owned());
        }
    }
    None
}

/// Validates a selection for rendering into one clip, in timeline order.
/// Gaps remain in the render. Unselected clips in its span are refused so
/// the replacement cannot cover them. Source order and file need not match.
pub fn consolidation_clips(
    timeline: &Timeline,
    clip_ids: &[String],
) -> Result<Vec<Clip>, CommandError> {
    let refuse = |reason: &str| CommandError::CannotMerge {
        reason: reason.into(),
    };
    let selected: HashSet<_> = clip_ids.iter().collect();
    if selected.len() < 2 || selected.len() != clip_ids.len() {
        return Err(refuse("Select two or more distinct video clips to merge."));
    }
    let mut clips: Vec<Clip> = clip_ids
        .iter()
        .map(|id| {
            timeline
                .clip(id)
                .cloned()
                .ok_or_else(|| refuse("A selected clip no longer exists."))
        })
        .collect::<Result<_, _>>()?;
    clips.sort_by(|a, b| a.start.total_cmp(&b.start));
    let first = &clips[0];
    if clips
        .iter()
        .any(|clip| clip.kind != ClipKind::Video || clip.track_id != first.track_id)
    {
        return Err(refuse("Select video clips on the same track to merge."));
    }
    if timeline.track(&first.track_id).is_none() {
        return Err(CommandError::TrackGone);
    }
    if clips
        .windows(2)
        .any(|pair| pair[1].start < pair[0].start + pair[0].duration - 1e-6)
    {
        return Err(refuse("Overlapping clips cannot be merged."));
    }
    if timeline.clips.iter().any(|clip| {
        clip.detached_from
            .as_ref()
            .is_some_and(|id| selected.contains(id))
    }) {
        return Err(refuse(
            "Reattach detached audio before merging its video clips.",
        ));
    }
    let end = clips
        .iter()
        .map(|clip| clip.start + clip.duration)
        .fold(0.0, f64::max);
    if timeline.clips.iter().any(|clip| {
        clip.track_id == first.track_id
            && !selected.contains(&clip.id)
            && clip.start < end - 1e-6
            && clip.start + clip.duration > first.start + 1e-6
    }) {
        return Err(refuse("Select every clip inside the span to merge."));
    }
    // The native planner and GPU worker round absolute clip boundaries,
    // including when the selection is rebased. Reject only pieces that
    // actually disappear or overlap on that shared frame grid.
    let fps = timeline.video.rate();
    let frame = |seconds: f64| (seconds * fps).round();
    if clips.iter().any(|clip|frame(clip.start+clip.duration)<=frame(clip.start))
        || clips.windows(2).any(|pair|
            frame(pair[1].start)<frame(pair[0].start+pair[0].duration))
    {
        return Err(refuse(
            "Align clip boundaries to the timeline frame grid before merging.",
        ));
    }
    // MP4 bakes against black and cannot carry the selection's alpha.
    // Refuse a bake that would cover an existing lower-track composite.
    let lane = timeline
        .tracks
        .iter()
        .position(|track| track.id == first.track_id)
        .expect("checked above");
    if timeline.clips.iter().any(|clip| {
        clip.kind != ClipKind::Audio
            && clip.start < end
            && clip.start + clip.duration > first.start
            && timeline
                .tracks
                .iter()
                .take(lane)
                .any(|track| track.id == clip.track_id && track.visible)
    }) {
        return Err(refuse(
            "Clips above other visible content cannot be merged into an opaque video.",
        ));
    }
    // An edge transition needs footage outside the selected span. Internal
    // transitions are rendered normally; never silently bake only half one.
    if first.transition_in.is_some()
        || timeline.clips.iter().any(|clip| {
            clip.track_id == first.track_id
                && !selected.contains(&clip.id)
                && (clip.start - end).abs() < 1e-6
                && clip.transition_in.is_some()
        })
    {
        return Err(refuse("Include both sides of a transition in the merge."));
    }
    Ok(clips)
}

#[cfg(test)]
mod timeline_guard_tests {
    use super::*;
    #[test]
    fn native_span_rejects_invalid_or_overflowing_positions() {
        assert!(valid_span(0.0,MIN_CLIP_DURATION));
        assert!(!valid_span(f64::NAN,1.0));
        assert!(!valid_span(-1.0,1.0));
        assert!(!valid_span(crate::model::ranges::MAX_TIME,1.0));
        assert!(!valid_span(0.0,0.0));
    }
    #[test]
    fn hidden_lane_is_not_editable() {
        let mut p=Project::new();
        assert!(editable_lane(p.active(),"T1",&[]));
        p.active_mut().tracks.iter_mut().find(|t|t.id=="T1").unwrap().visible=false;
        assert!(!editable_lane(p.active(),"T1",&[]));
    }
    #[test]
    fn copying_detached_audio_requires_its_video_source() {
        let video=Clip::blank("video","T1",ClipKind::Video,"video-media",0.0,4.0);
        let mut audio=Clip::blank("audio","T2",ClipKind::Audio,"audio-media",0.5,1.5);
        audio.detached_from=Some("video".into());
        assert!(crate::compound::validate_copy_dependencies(&[audio.clone()]).is_err());
        assert!(crate::compound::validate_copy_dependencies(&[video.clone(),audio.clone()]).is_ok());
        let mut outside=audio.clone();outside.start=3.5;outside.duration=1.0;
        assert!(crate::compound::validate_copy_dependencies(&[video.clone(),outside]).is_err());
        let mut wrong_path=audio.clone();
        wrong_path.extra.insert(crate::drag_edit::GROUP_KEY.into(),serde_json::json!("other"));
        assert!(crate::compound::validate_copy_dependencies(&[video,wrong_path]).is_err());
    }
}
