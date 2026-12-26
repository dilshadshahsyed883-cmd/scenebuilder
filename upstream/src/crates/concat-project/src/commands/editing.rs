// SPDX-License-Identifier: AGPL-3.0-or-later
//! Explicit timeline edits, staged atomically before touching the open project.
use super::*;
trait ClipEnd {
    fn end(&self) -> f64;
}
impl ClipEnd for Clip {
    fn end(&self) -> f64 {
        self.start + self.duration
    }
}

fn refused(reason: &str) -> CommandError {
    CommandError::UnsafeEdit {
        reason: reason.into(),
    }
}

/// A narration lane can be marked audio-only, or simply contain sound.
/// Never place a visual clip there, even during a gap in the waveform.
pub(super) fn audio_lane(timeline: &Timeline, id: &str) -> bool {
    timeline
        .clips
        .iter()
        .any(|c| c.track_id == id && c.kind == ClipKind::Audio)
        || timeline.track(id).is_some_and(|track| {
            track
                .extra
                .get("audioOnly")
                .and_then(serde_json::Value::as_bool)
                == Some(true)
                || ["kind", "type", "mediaKind", "contentType"]
                    .iter()
                    .any(|key| {
                        track
                            .extra
                            .get(*key)
                            .and_then(serde_json::Value::as_str)
                            .is_some_and(|kind| {
                                matches!(
                                    kind.to_ascii_lowercase().as_str(),
                                    "audio" | "audio-only" | "audio_only" | "sound"
                                )
                            })
                    })
        })
}
fn scope(project: &Project, tracks: &[String], locked: &[String]) -> Result<(), CommandError> {
    if tracks.is_empty() {
        return Err(refused("Select at least one track"));
    }
    for id in tracks {
        let track = project.active().track(id).ok_or(CommandError::TrackGone)?;
        if locked.contains(id)
            || !track.visible
            || track
                .extra
                .get("locked")
                .and_then(serde_json::Value::as_bool)
                == Some(true)
        {
            return Err(refused("Selected scope contains a hidden or locked track"));
        }
    }
    Ok(())
}
fn gap_link_parents(clip: &Clip) -> impl Iterator<Item = &str> {
    [
        clip.detached_from.as_deref(),
        clip.extra
            .get("gpuCaptionSource")
            .and_then(serde_json::Value::as_str),
        clip.extra
            .get("canvasOwner")
            .and_then(serde_json::Value::as_str),
    ]
    .into_iter()
    .flatten()
}

fn links(project: &Project, tracks: &[String], from: f64) -> Result<(), CommandError> {
    let timeline = project.active();
    for clip in &timeline.clips {
        if let Some(parent) = clip.detached_from.as_ref().and_then(|id| timeline.clip(id))
            && (clip.end() > from || parent.end() > from)
            && tracks.contains(&clip.track_id) != tracks.contains(&parent.track_id)
        {
            return Err(refused(
                "Include both linked audio and video tracks to preserve sync",
            ));
        }
        for key in ["gpuCaptionSource", "canvasOwner"] {
            if let Some(parent) = clip
                .extra
                .get(key)
                .and_then(serde_json::Value::as_str)
                .and_then(|id| timeline.clip(id))
                && (clip.end() > from || parent.end() > from)
                && tracks.contains(&clip.track_id) != tracks.contains(&parent.track_id)
            {
                return Err(refused(
                    "Include source and linked caption/canvas tracks in the ripple scope",
                ));
            }
        }
    }
    Ok(())
}

// Repartition only explicitly scoped, uniform generated captions. Keep the lane,
// visual properties and absolute speech clock; never ripple or silently move a cue.
fn regroup_existing(
    project: &mut Project,
    mint: &mut IdMint,
    ids: &[String],
    min: usize,
    max: usize,
) -> Result<(), CommandError> {
    use crate::gpu_captions::{Artifact, ArtifactCue};
    use crate::model::CaptionWord;
    let selected: HashSet<&str> = ids.iter().map(String::as_str).collect();
    if min < 1
        || max > 20
        || min > max
        || ids.is_empty()
        || ids.len() > 100_000
        || selected.len() != ids.len()
    {
        return Err(refused("Invalid caption regroup scope"));
    }
    let mut lanes = std::collections::BTreeMap::<(String, String), Vec<Arc<Clip>>>::new();
    for id in ids {
        let c = project
            .active()
            .clips
            .iter()
            .find(|c| &c.id == id)
            .ok_or_else(|| refused("Caption regroup target no longer exists"))?;
        let source = c
            .extra
            .get("gpuCaptionSource")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| refused("Regroup requires generated speech captions"))?;
        if c.kind != ClipKind::Text
            || !project
                .active()
                .track(&c.track_id)
                .is_some_and(|t| t.visible)
            || crate::drag_edit::group_of(c).is_some()
            || !c.keys.is_empty()
            || c.transition_in.is_some()
            || c.extra
                .keys()
                .any(|k| k != "gpuCaptionSource" && k != "captionWords")
        {
            return Err(refused(
                "Regroup requires visible, ungrouped captions without custom keys or linked metadata",
            ));
        }
        lanes
            .entry((c.track_id.clone(), source.to_owned()))
            .or_default()
            .push(c.clone());
    }
    let mut replacement = Vec::<Arc<Clip>>::new();
    for ((track, source), mut clips) in lanes {
        clips.sort_by(|a, b| a.start.total_cmp(&b.start));
        let normalize = |c: &Clip| -> Clip {
            let mut c = c.clone();
            c.id.clear();
            c.name.clear();
            c.start = 0.0;
            c.duration = 1.0;
            c.extra.remove("captionWords");
            if let Some(s) = c.text.as_mut() {
                s.content.clear();
                s.karaoke_words.clear();
                s.karaoke_word = None;
            }
            c
        };
        let template = normalize(&clips[0]);
        let mut cues = Vec::new();
        let mut prior = 0u64;
        for c in &clips {
            if normalize(c) != template {
                return Err(refused(
                    "Regroup requires one consistent caption look and placement per lane",
                ));
            }
            let style = c
                .text
                .as_ref()
                .ok_or_else(|| refused("Caption style missing"))?;
            let mut style = style.clone();
            if style.karaoke_words.is_empty() {
                style.karaoke_words = serde_json::from_value(
                    c.extra.get("captionWords").cloned().unwrap_or_default(),
                )
                .map_err(|_| refused("Exact caption word timings missing"))?;
            }
            style
                .validate_caption_words(c.duration)
                .map_err(|e| refused(&e))?;
            let start = (c.start * 1000.0).round();
            let end = ((c.start + c.duration) * 1000.0).round();
            if !start.is_finite()
                || !end.is_finite()
                || start < 0.0
                || end > 86_400_000.0
                || (start - c.start * 1000.0).abs() > 0.001
                || (start as u64) < prior
            {
                return Err(refused(
                    "Caption clock is not a non-overlapping millisecond timeline",
                ));
            }
            let start = start as u64;
            let end = end as u64;
            prior = end;
            let words = style
                .karaoke_words
                .iter()
                .map(|w| CaptionWord {
                    text: w.text.clone(),
                    start_ms: start + w.start_ms,
                    end_ms: start + w.end_ms,
                })
                .collect();
            cues.push(ArtifactCue {
                start_ms: start,
                end_ms: end,
                text: style.content.clone(),
                words,
            });
        }
        let mut artifact = Artifact {
            version: 1,
            source_clip_id: source,
            timeline_start_ms: 0,
            preset: "classic".into(),
            cues,
        };
        artifact.regroup(min, max).map_err(|e| refused(&e))?;
        for (i, cue) in artifact.cues.into_iter().enumerate() {
            let start = cue.start_ms as f64 / 1000.0;
            let duration = (cue.end_ms - cue.start_ms) as f64 / 1000.0;
            if duration < MIN_CLIP_DURATION {
                return Err(refused(
                    "A regrouped phrase is shorter than the native minimum duration",
                ));
            }
            if project.active().clips.iter().any(|c| {
                c.track_id == track
                    && !selected.contains(c.id.as_str())
                    && c.start < start + duration - 1e-8
                    && c.end() > start + 1e-8
            }) || replacement.iter().any(|c| {
                c.track_id == track && c.start < start + duration - 1e-8 && c.end() > start + 1e-8
            }) {
                return Err(refused(
                    "Regrouped caption would overlap another timeline clip",
                ));
            }
            let mut clip = template.clone();
            clip.id = clips
                .get(i)
                .map(|c| c.id.clone())
                .unwrap_or_else(|| mint.next("c"));
            clip.name = cue.text.clone();
            clip.start = start;
            clip.duration = duration;
            let style = clip
                .text
                .as_mut()
                .ok_or_else(|| refused("Caption style missing"))?;
            style.content = cue.text;
            style.karaoke_words = cue
                .words
                .into_iter()
                .map(|mut w| {
                    w.start_ms -= cue.start_ms;
                    w.end_ms -= cue.start_ms;
                    w
                })
                .collect();
            style
                .validate_caption_words(duration)
                .map_err(|e| refused(&e))?;
            clip.extra.insert(
                "captionWords".into(),
                serde_json::to_value(&style.karaoke_words).map_err(|e| refused(&e.to_string()))?,
            );
            replacement.push(Arc::new(clip));
        }
    }
    let timeline = project.active_mut();
    timeline.clips.retain(|c| !selected.contains(c.id.as_str()));
    timeline.clips.extend(replacement);
    Ok(())
}

/// S#C# supporting clip name, with or without a file extension.
fn is_supporting_caption_name(name: &str) -> bool {
    let stem = name.trim().rsplit(|c| c == '/' || c == '\\').next().unwrap_or(name);
    let stem = stem.rsplit_once('.').map_or(stem, |(stem, _)| stem);
    let Some(rest) = stem.strip_prefix(|c| c == 'S' || c == 's') else { return false; };
    let Some((scene, clip)) = rest.split_once(|c| c == 'C' || c == 'c') else { return false; };
    !scene.is_empty() && !clip.is_empty()
        && scene.bytes().all(|b| b.is_ascii_digit())
        && clip.bytes().all(|b| b.is_ascii_digit())
}

/// Which dedicated caption lane a generated-captions source belongs to,
/// mirroring HyperFame: narration captions and supporting-clip captions
/// each keep their own track, so generating one never overwrites or
/// shifts the other. Unclassified sources keep the legacy placement.
fn caption_lane_role(project: &Project, source: &Clip) -> Option<&'static str> {
    let mut hint = source.track_id.to_lowercase();
    if let Some(track) = project.active().track(&source.track_id) {
        for key in ["name", "label", "role", "title"] {
            if let Some(value) = track.extra.get(key).and_then(serde_json::Value::as_str) {
                hint.push(' ');
                hint.push_str(&value.to_lowercase());
            }
        }
    }
    if source.kind == ClipKind::Video
        && (is_supporting_caption_name(&source.name) || hint.contains("supporting"))
    {
        return Some("supporting");
    }
    if source.kind == ClipKind::Audio
        || source.extra.get("captionRole").and_then(serde_json::Value::as_str) == Some("narration")
        || hint.contains("narration")
        || hint.contains("voiceover")
        || hint.contains("voice-over")
    {
        return Some("narration");
    }
    None
}

/// Find the role's caption lane by its HyperFame name, or open it at the top.
fn caption_lane(project: &mut Project, mint: &mut IdMint, role: &str) -> String {
    let name = if role == "supporting" {
        "Studio Captions \u{2014} Supporting Clips"
    } else {
        "Studio Captions \u{2014} Narration"
    };
    if let Some(track) = project.active().tracks.iter().find(|track| {
        track.visible
            && track.extra.get("locked").and_then(serde_json::Value::as_bool) != Some(true)
            && ["name", "label"].iter().any(|key| {
                track.extra.get(*key).and_then(serde_json::Value::as_str) == Some(name)
            })
    }) {
        return track.id.clone();
    }
    let id = mint.next("t");
    let mut extra = serde_json::Map::new();
    extra.insert("name".into(), serde_json::Value::String(name.into()));
    extra.insert("kind".into(), serde_json::Value::String("text".into()));
    extra.insert("captionLaneRole".into(), serde_json::Value::String(role.into()));
    project.active_mut().tracks.push(crate::model::Track {
        id: id.clone(),
        visible: true,
        muted: false,
        extra,
    });
    id
}

pub(super) fn apply(
    project: &mut Project,
    mint: &mut IdMint,
    command: Command,
) -> Result<Outcome, CommandError> {
    let mut staged = project.clone();
    let outcome = match command {
        Command::InsertMedia {
            media_id,
            track_id,
            mut tracks,
            locked_tracks,
            time,
            overwrite,
            linked_audio,
        } => {
            let media = staged
                .media_by_id(&media_id)
                .ok_or(CommandError::MediaGone)?
                .clone();
            if media.kind != MediaKind::Audio && !linked_audio {
                if audio_lane(staged.active(), &track_id) {
                    return Err(refused("Cannot insert visual media onto a narration track"));
                }
                // UI selection can contain narration; selection alone never
                // opts that sound into a visual ripple or split.
                tracks.retain(|id| !audio_lane(staged.active(), id));
            }
            scope(&staged, &tracks, &locked_tracks)?;
            if !tracks.contains(&track_id) {
                return Err(refused("Destination must be in the selected scope"));
            }
            let duration = super::clips::clip_length(&media);
            if !duration.is_finite() || duration < MIN_CLIP_DURATION {
                return Err(refused("Invalid source duration"));
            }
            let rate = staged.active().video;
            let fps = rate.rate();
            let time = (time.max(0.0) * fps).round() / fps;
            links(&staged, &tracks, time)?;
            let cut_ids: Vec<_> = staged
                .active()
                .clips
                .iter()
                .filter(|c| tracks.contains(&c.track_id) && c.start < time && c.end() > time)
                .map(|c| c.id.clone())
                .collect();
            // Do not silently flatten a speed curve or round away a very short head/tail.
            for id in &cut_ids {
                let c = staged.active().clip(id).ok_or(CommandError::MediaGone)?;
                if c.speed_curve.is_some()
                    || time - c.start <= MIN_CLIP_DURATION
                    || c.end() - time <= MIN_CLIP_DURATION
                {
                    return Err(refused(
                        "Insert touches a speed curve or a sub-frame fragment; split/adjust the clip first",
                    ));
                }
            }
            // SplitClips already remaps actual newly minted tail identities.
            // Never infer a tail from a lane/time match: an existing clip at
            // the same seam may own a different audio relationship.
            super::apply(
                &mut staged,
                mint,
                Command::SplitClips {
                    clip_ids: cut_ids,
                    time,
                },
            )?;
            if overwrite {
                let end = time + duration;
                let end_ids: Vec<_> = staged
                    .active()
                    .clips
                    .iter()
                    .filter(|c| c.track_id == track_id && c.start < end && c.end() > end)
                    .map(|c| c.id.clone())
                    .collect();
                // SplitClips skips tiny fragments. Refuse before deletion rather
                // than treating an unsplit, mostly uncovered clip as overwritten.
                for id in &end_ids {
                    let clip = staged.active().clip(id).ok_or(CommandError::MediaGone)?;
                    if clip.speed_curve.is_some()
                        || end - clip.start <= MIN_CLIP_DURATION
                        || clip.end() - end <= MIN_CLIP_DURATION
                    {
                        return Err(refused(
                            "Overwrite touches a speed curve or a sub-frame fragment; split/adjust the clip first",
                        ));
                    }
                }
                super::apply(
                    &mut staged,
                    mint,
                    Command::SplitClips {
                        clip_ids: end_ids,
                        time: end,
                    },
                )?;
                // Overwrite is explicit and affects only the destination lane.
                staged
                    .active_mut()
                    .clips
                    .retain(|c| !(c.track_id == track_id && c.start >= time && c.start < end));
            } else {
                for c in staged
                    .active_mut()
                    .clips_where(|c| tracks.contains(&c.track_id) && c.start >= time)
                {
                    c.start += duration;
                }
            }
            let id = mint.next("c");
            staged
                .active_mut()
                .clips
                .push(Arc::new(super::clips::default_clip(
                    id.clone(),
                    track_id,
                    &media,
                    time,
                )));
            Outcome {
                created_id: Some(id),
                applied: true,
            }
        }
        Command::ReplaceMediaFromFile {
            clip_id,
            item,
            use_source_duration,
            keep_edits,
            tracks,
            locked_tracks,
            linked_audio,
            provenance,
        } => {
            let media_path = item.path.clone();
            let add_command = match provenance {
                Some(provenance) => Command::AddMediaWithProvenance { item, provenance },
                None => Command::AddMedia { item },
            };
            super::apply(&mut staged, mint, add_command)?;
            let media_id = staged
                .media
                .iter()
                .find(|media| media.path == media_path)
                .map(|media| media.id.clone())
                .ok_or(CommandError::MediaGone)?;
            apply(
                &mut staged,
                mint,
                Command::ReplaceMediaInSlot {
                    clip_id,
                    media_id,
                    use_source_duration,
                    keep_edits,
                    tracks,
                    locked_tracks,
                    linked_audio,
                },
            )?
        }
        Command::ReplaceMediaInSlot {
            clip_id,
            media_id,
            use_source_duration,
            keep_edits,
            mut tracks,
            locked_tracks,
            linked_audio,
        } => {
            if !linked_audio {
                tracks.retain(|id| !audio_lane(staged.active(), id));
            }
            scope(&staged, &tracks, &locked_tracks)?;
            let before = staged
                .active()
                .clip(&clip_id)
                .ok_or(CommandError::MediaGone)?
                .clone();
            if !tracks.contains(&before.track_id) {
                return Err(refused("Clip is outside selected scope"));
            }
            if !before.kind.is_visual() {
                return Err(refused("Select an image or video clip"));
            }
            let media = staged
                .media_by_id(&media_id)
                .ok_or(CommandError::MediaGone)?
                .clone();
            if media.kind == MediaKind::Audio {
                return Err(refused("Choose an image or video"));
            }
            let new_duration = if use_source_duration {
                super::clips::clip_length(&media)
            } else {
                before.duration
            };
            let source_span = if keep_edits {
                new_duration * before.speed.abs()
            } else {
                new_duration
            };
            if !new_duration.is_finite()
                || new_duration < MIN_CLIP_DURATION
                || (media.kind == MediaKind::Video
                    && media
                        .duration
                        .is_none_or(|d| !d.is_finite() || d + 1e-6 < source_span))
            {
                return Err(refused(
                    "New video is shorter than the slot; choose source-duration ripple or a longer source",
                ));
            }
            if before.speed_curve.is_some() && keep_edits {
                return Err(refused(
                    "Reset edits before replacing a variable-speed clip",
                ));
            }
            let delta = new_duration - before.duration;
            let group_before = (delta != 0.0
                && staged
                    .active()
                    .clips
                    .iter()
                    .any(|c| crate::drag_edit::group_of(c).is_some()))
            .then(|| staged.clone());
            if delta != 0.0 {
                links(&staged, &tracks, before.start)?;
            }
            // Refuse a ripple that would collide with a spanning clip on another scoped lane.
            if delta != 0.0
                && staged.active().clips.iter().any(|c| {
                    tracks.contains(&c.track_id)
                        && c.id != clip_id
                        && c.start < before.end()
                        && c.end() > before.end()
                })
            {
                return Err(refused(
                    "A scoped clip spans the ripple boundary; split it first",
                ));
            }
            let mut after = if keep_edits {
                before.clone()
            } else {
                super::clips::default_clip(
                    before.id.clone(),
                    before.track_id.clone(),
                    &media,
                    before.start,
                )
            };
            // Membership is structural, not an optional visual edit. Resetting
            // child edits must never detach the child from its compound.
            for key in [
                crate::drag_edit::GROUP_KEY,
                crate::drag_edit::GROUP_ANCESTORS_KEY,
                crate::drag_edit::COLLAPSED_GROUP_KEY,
                crate::drag_edit::COLLAPSED_GROUPS_KEY,
            ] {
                if let Some(value) = before.extra.get(key) {
                    after.extra.insert(key.into(), value.clone());
                }
            }
            after.media_id = media_id;
            after.kind = if media.kind == MediaKind::Image {
                ClipKind::Image
            } else {
                ClipKind::Video
            };
            after.duration = new_duration;
            after.source_start = 0.0;
            after.name = media.name;
            // Source-derived cached processing cannot be reused on unrelated media.
            after.enhanced = None;
            after.stabilize = None;
            after.cutout = None;
            if after.kind == ClipKind::Image {
                after.audio_stream = None;
            }
            for c in &mut staged.active_mut().clips {
                if c.id == clip_id {
                    *c = Arc::new(after.clone());
                } else if tracks.contains(&c.track_id) && c.start >= before.end() {
                    Arc::make_mut(c).start += delta;
                }
            }
            if let Some(previous) = group_before {
                crate::drag_edit::validate_group_motion(&previous, &staged)?;
            }
            Outcome {
                created_id: Some(clip_id),
                applied: true,
            }
        }
        command @ (Command::CloseTrackGaps { .. } | Command::CloseAllTrackGaps { .. }) => {
            let (track_id, locked_tracks, at, include_start) = match command {
                Command::CloseTrackGaps {
                    track_id,
                    locked_tracks,
                    at,
                } => (track_id, locked_tracks, at, false),
                Command::CloseAllTrackGaps {
                    track_id,
                    locked_tracks,
                } => (track_id, locked_tracks, None, true),
                _ => unreachable!(),
            };
            scope(&staged, std::slice::from_ref(&track_id), &locked_tracks)?;
            let mut ordered: Vec<_> = staged
                .active()
                .clips
                .iter()
                .filter(|c| c.track_id == track_id)
                .cloned()
                .collect();
            ordered.sort_by(|a, b| a.start.total_cmp(&b.start));
            if ordered.iter().any(|c| !c.kind.is_visual()) {
                return Err(refused("Gap close is restricted to a visual track"));
            }
            let mut commands = Vec::new();
            let mut shift = 0.0;
            if include_start && let Some(first) = ordered.first().filter(|c| c.start > 1e-6) {
                shift = first.start;
                commands.push(ClipMove {
                    clip_id: first.id.clone(),
                    track_id: track_id.clone(),
                    start: 0.0,
                });
            }
            for pair in ordered.windows(2) {
                let gap = pair[1].start - pair[0].end();
                // Preserve the intentional intro; selected gap is the one under the playhead.
                if gap > 1e-6 && at.is_none_or(|t| t >= pair[0].end() && t < pair[1].start) {
                    shift += gap;
                }
                if shift > 0.0 {
                    commands.push(ClipMove {
                        clip_id: pair[1].id.clone(),
                        track_id: track_id.clone(),
                        start: pair[1].start - shift,
                    });
                }
            }
            // Only clips that actually move can affect linked companions.
            // Expand source moves by their exact delta, not by whole track.
            let timeline = staged.active();
            let mut deltas: std::collections::HashMap<String, f64> = commands
                .iter()
                .map(|m| {
                    (
                        m.clip_id.clone(),
                        m.start - timeline.clip(&m.clip_id).unwrap().start,
                    )
                })
                .collect();
            loop {
                let mut added = false;
                for clip in &timeline.clips {
                    for parent_id in gap_link_parents(clip) {
                        if let Some(&delta) = deltas.get(parent_id) {
                            if let Some(&existing) = deltas.get(&clip.id) {
                                if (existing - delta).abs() > 1e-6 {
                                    return Err(refused(
                                        "Linked clips require different gap shifts",
                                    ));
                                }
                            } else {
                                deltas.insert(clip.id.clone(), delta);
                                commands.push(ClipMove {
                                    clip_id: clip.id.clone(),
                                    track_id: clip.track_id.clone(),
                                    start: clip.start + delta,
                                });
                                added = true;
                            }
                        }
                    }
                }
                if !added {
                    break;
                }
            }
            // A companion selected as part of the primary lane must not
            // move independently of a stationary source.
            for clip in &timeline.clips {
                let delta = deltas.get(&clip.id).copied().unwrap_or(0.0);
                for parent_id in gap_link_parents(clip) {
                    if timeline.clip(parent_id).is_some()
                        && (delta - deltas.get(parent_id).copied().unwrap_or(0.0)).abs() > 1e-6
                    {
                        return Err(refused("Gap close would desynchronize linked clips"));
                    }
                }
            }
            for wanted in &commands {
                if locked_tracks.contains(&wanted.track_id) {
                    return Err(refused("A linked gap-close track is locked"));
                }
                if wanted.start < 0.0 || timeline.track(&wanted.track_id).is_none() {
                    return Err(refused("Invalid linked gap-close destination"));
                }
            }
            // The staged exact move is indexed and checked once. Do not
            // invoke generic nearest-gap placement or round source geometry.
            let touched: std::collections::HashSet<String> =
                commands.iter().map(|m| m.track_id.clone()).collect();
            let before = staged.clone();
            let targets: std::collections::HashMap<_, _> = commands
                .iter()
                .map(|m| (m.clip_id.as_str(), m.start))
                .collect();
            for clip in &mut staged.active_mut().clips {
                if let Some(start) = targets.get(clip.id.as_str()) {
                    std::sync::Arc::make_mut(clip).start = *start;
                }
            }
            if !commands.is_empty() {
                crate::drag_edit::validate_exact_geometry(&before, &staged, &touched)?;
            }
            Outcome {
                created_id: None,
                applied: !commands.is_empty(),
            }
        }
        Command::SetClipGroup {
            clip_ids,
            locked_tracks,
            grouped,
        } => {
            let ids = crate::drag_edit::expand_groups(staged.active(), &clip_ids);
            if grouped && ids.len() < 2 {
                return Err(refused("Select at least two clips to group"));
            }
            let ids: std::collections::HashSet<_> = ids.into_iter().collect();
            let tracks: Vec<_> = staged
                .active()
                .clips
                .iter()
                .filter(|c| ids.contains(&c.id))
                .map(|c| c.track_id.clone())
                .collect();
            if tracks.is_empty() {
                return Ok(Outcome::default());
            }
            scope(&staged, &tracks, &locked_tracks)?;
            if grouped {
                let members: Vec<_> = staged
                    .active()
                    .clips
                    .iter()
                    .filter(|c| ids.contains(&c.id))
                    .collect();
                let first = members.first().and_then(|c| crate::drag_edit::group_of(c));
                // Re-grouping exactly one existing group is a no-op.
                if first.is_some()
                    && members
                        .iter()
                        .all(|c| crate::drag_edit::group_of(c) == first)
                {
                    return Ok(Outcome::default());
                }
                if members
                    .iter()
                    .any(|c| crate::drag_edit::group_ancestors(c).len() >= 16)
                {
                    return Err(refused("Clip group nesting limit is 16"));
                }
            }
            if !grouped {
                let styles = crate::compound::parent_styles(staged.active())?;
                let geometries = crate::compound::parent_geometries(staged.active())?;
                if staged
                    .active()
                    .clips
                    .iter()
                    .filter(|c| ids.contains(&c.id))
                    .filter_map(|c| crate::drag_edit::group_of(c))
                    .any(|id| geometries.contains_key(id))
                {
                    return Err(refused(
                        "Reset the compound parent window before breaking apart; child timing will be preserved",
                    ));
                }
                if staged
                    .active()
                    .clips
                    .iter()
                    .filter(|c| ids.contains(&c.id))
                    .filter_map(|c| crate::drag_edit::group_of(c))
                    .any(|id| {
                        styles.get(id).is_some_and(|style| {
                            *style != crate::compound::CompoundStyle::default()
                        })
                    })
                {
                    return Err(refused(
                        "Clear the compound parent appearance before breaking apart; child settings will be preserved",
                    ));
                }
            }
            let group = grouped.then(|| mint.next("g"));
            let mut applied = false;
            for clip in &mut staged.active_mut().clips {
                if ids.contains(&clip.id) {
                    let clip = std::sync::Arc::make_mut(clip);
                    let mut ancestors: Vec<String> = crate::drag_edit::group_ancestors(clip)
                        .into_iter()
                        .map(str::to_owned)
                        .collect();
                    let mut collapsed = crate::drag_edit::collapsed_group_ids(clip);
                    let old = clip.extra.remove(crate::drag_edit::GROUP_KEY);
                    if !grouped {
                        // Ungrouping changes only hierarchy membership. Typography
                        // and linked-template ownership belong to the clip and must
                        // survive removal of an unrelated outer group.
                        if let Some(g) = old.as_ref().and_then(serde_json::Value::as_str) {
                            collapsed.retain(|v| v != g);
                        }
                    }
                    let next = if let Some(group) = &group {
                        if let Some(previous) = old.as_ref().and_then(serde_json::Value::as_str) {
                            ancestors.push(previous.to_owned());
                        }
                        Some(group.clone())
                    } else if old.is_some() {
                        ancestors.pop()
                    } else {
                        None
                    };
                    if let Some(next) = next {
                        clip.extra.insert(
                            crate::drag_edit::GROUP_KEY.into(),
                            serde_json::Value::String(next),
                        );
                    }
                    crate::drag_edit::set_group_ancestors(clip, ancestors);
                    crate::drag_edit::set_collapsed_group_ids(clip, collapsed);
                    applied |= old.as_ref() != clip.extra.get(crate::drag_edit::GROUP_KEY);
                }
            }
            if !grouped {
                crate::compound::prune_orphan_styles(staged.active_mut());
            }
            Outcome {
                created_id: None,
                applied,
            }
        }
        Command::SetClipGroupCollapsed {
            clip_ids,
            locked_tracks,
            collapsed,
        } => {
            use crate::drag_edit::{expand_groups, group_of};
            if clip_ids.iter().any(|id| staged.active().clip(id).is_none()) {
                return Err(refused("Compound member missing"));
            }
            let ids = expand_groups(staged.active(), &clip_ids);
            // Collapse a selection of distinct logical roots directly. Stage
            // hierarchy, collapse and parent appearance together, including IDs.
            let first_group = ids
                .first()
                .and_then(|id| staged.active().clip(id))
                .and_then(group_of);
            if collapsed
                && (first_group.is_none()
                    || ids
                        .iter()
                        .any(|id| staged.active().clip(id).and_then(group_of) != first_group))
            {
                if !(2..=512).contains(&ids.len()) {
                    return Err(refused("Compound requires 2 to 512 members"));
                }
                let mut next = mint.clone();
                apply(
                    &mut staged,
                    &mut next,
                    Command::SetClipGroup {
                        clip_ids: ids.clone(),
                        locked_tracks: locked_tracks.clone(),
                        grouped: true,
                    },
                )?;
                let group_id = staged
                    .active()
                    .clip(&ids[0])
                    .and_then(group_of)
                    .ok_or_else(|| refused("Compound identity missing"))?
                    .to_owned();
                apply(
                    &mut staged,
                    &mut next,
                    Command::SetNestedClipGroupCollapsed {
                        group_id: group_id.clone(),
                        locked_tracks: locked_tracks.clone(),
                        collapsed: true,
                    },
                )?;
                crate::compound::set_parent_style(
                    &mut staged,
                    &group_id,
                    Some(Default::default()),
                    &locked_tracks,
                )?;
                *project = staged;
                *mint = next;
                return Ok(Outcome {
                    created_id: Some(group_id),
                    applied: true,
                });
            }
            let mut groups = std::collections::BTreeSet::new();
            for id in &ids {
                let group = staged
                    .active()
                    .clip(id)
                    .and_then(group_of)
                    .ok_or_else(|| refused("Select a clip group"))?;
                groups.insert(group.to_owned());
            }
            if groups.is_empty() {
                return Err(refused("Select a clip group"));
            }
            let mut next = mint.clone();
            let mut applied = false;
            for group_id in groups {
                applied |= apply(
                    &mut staged,
                    &mut next,
                    Command::SetNestedClipGroupCollapsed {
                        group_id,
                        locked_tracks: locked_tracks.clone(),
                        collapsed,
                    },
                )?
                .applied;
            }
            *mint = next;
            Outcome {
                created_id: None,
                applied,
            }
        }
        Command::SetNestedClipGroupCollapsed {
            group_id,
            locked_tracks,
            collapsed,
        } => {
            use crate::drag_edit::{
                clip_in_group, collapsed_group_ids, compound_anchor, set_collapsed_group_ids,
            };
            let members = staged
                .active()
                .clips
                .iter()
                .filter(|c| clip_in_group(c, &group_id))
                .collect::<Vec<_>>();
            if members.is_empty() || members.len() > 512 {
                return Err(refused("Nested compound requires 1 to 512 members"));
            }
            let tracks = members
                .iter()
                .map(|c| c.track_id.clone())
                .collect::<Vec<_>>();
            scope(&staged, &tracks, &locked_tracks)?;
            if members.iter().any(|c| {
                !staged
                    .active()
                    .track(&c.track_id)
                    .is_some_and(|t| t.visible)
                    || ["canvasOwner", "gpuCaptionSource", "captionWords"]
                        .iter()
                        .any(|k| c.extra.contains_key(*k))
            }) {
                return Err(refused("Compound contains hidden or protected clips"));
            }
            if collapsed && compound_anchor(staged.active(), &group_id).is_none() {
                return Err(refused(
                    "Compound needs an unobstructed member lane across its span",
                ));
            }
            let mut applied = false;
            for c in &mut staged.active_mut().clips {
                if !clip_in_group(c, &group_id) {
                    continue;
                }
                let c = Arc::make_mut(c);
                let old = collapsed_group_ids(c);
                let mut next = old.clone();
                next.retain(|v| v != &group_id);
                if collapsed {
                    next.push(group_id.clone());
                }
                applied |= old.iter().any(|id| id == &group_id) != collapsed;
                set_collapsed_group_ids(c, next);
            }
            if collapsed
                && !crate::compound::parent_styles(staged.active())?.contains_key(&group_id)
            {
                applied |= crate::compound::set_parent_style(
                    &mut staged,
                    &group_id,
                    Some(Default::default()),
                    &locked_tracks,
                )?
                .applied;
            }
            Outcome {
                created_id: None,
                applied,
            }
        }
        Command::SetPlanningProfile { profile } => {
            crate::planning::Profile::from_json(&profile.to_string()).map_err(|e| refused(&e))?;
            let previous = staged
                .extra
                .insert("cBuilderPlanning".into(), profile.clone());
            Outcome {
                created_id: None,
                applied: previous.as_ref() != Some(&profile),
            }
        }
        Command::RegroupCaptions {
            clip_ids,
            min_words,
            max_words,
        } => {
            regroup_existing(&mut staged, mint, &clip_ids, min_words, max_words)?;
            Outcome {
                created_id: None,
                applied: true,
            }
        }
        Command::SetCaptionPresetSettings { settings }
            if settings.get("captionVisibility").is_some() =>
        {
            let hidden = match settings
                .get("captionVisibility")
                .and_then(serde_json::Value::as_str)
            {
                Some("hide") => true,
                Some("show") => false,
                _ => return Err(refused("Invalid caption visibility")),
            };
            if settings.get("version").and_then(serde_json::Value::as_u64) != Some(1) {
                return Err(refused("Invalid caption visibility version"));
            }
            let all = settings
                .get("all")
                .and_then(serde_json::Value::as_bool)
                .ok_or_else(|| refused("Caption visibility scope missing"))?;
            let ids: Vec<String> =
                serde_json::from_value(settings.get("clipIds").cloned().unwrap_or_default())
                    .map_err(|_| refused("Invalid caption visibility scope"))?;
            let mut changed = false;
            for id in ids {
                let index = staged
                    .active()
                    .clips
                    .iter()
                    .position(|c| c.id == id)
                    .ok_or_else(|| refused("Caption no longer exists"))?;
                let clip = staged.active_mut().clip_at_mut(index);
                if !crate::caption_preview::caption_target(clip) {
                    return Err(refused(
                        "Caption visibility cannot edit an overlay or non-text clip",
                    ));
                }
                if hidden {
                    changed |= clip
                        .extra
                        .insert("captionPresetHidden".into(), serde_json::Value::Bool(true))
                        != Some(serde_json::Value::Bool(true));
                } else {
                    changed |= clip.extra.remove("captionPresetHidden").is_some();
                }
            }
            if all {
                if hidden {
                    changed |= staged.extra.remove("captionPreset").is_some();
                    changed |= staged.extra.remove("gpuCaptionRequest").is_some();
                    changed |= staged.extra.insert(
                        "captionPresetDisabled".into(),
                        serde_json::Value::Bool(true),
                    ) != Some(serde_json::Value::Bool(true));
                } else {
                    changed |= staged.extra.remove("captionPresetDisabled").is_some();
                }
            }
            Outcome {
                created_id: None,
                applied: changed,
            }
        }
        Command::SetCaptionPresetSettings { settings } => {
            let obj = settings
                .as_object()
                .ok_or_else(|| refused("Invalid caption preset configuration"))?;
            let id = obj
                .get("presetId")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| refused("Caption preset ID missing"))?;
            let style = obj
                .get("style")
                .and_then(serde_json::Value::as_object)
                .ok_or_else(|| refused("Caption style missing"))?;
            let position = obj
                .get("position")
                .and_then(serde_json::Value::as_object)
                .ok_or_else(|| refused("Caption position missing"))?;
            if obj.get("version").and_then(serde_json::Value::as_u64) != Some(1)
                || !id.starts_with("cuda-caption.")
                || id.len() > 128
                || obj
                    .get("generateOnGpu")
                    .and_then(serde_json::Value::as_bool)
                    != Some(true)
                || style.contains_key("content")
                || style.contains_key("karaokeWords")
                || position.get("anchor").and_then(serde_json::Value::as_str)
                    != Some("bottom-center")
                || !position
                    .get("offsetY")
                    .and_then(serde_json::Value::as_f64)
                    .is_some_and(|y| y.is_finite() && (0.0..=0.45).contains(&y))
            {
                return Err(refused("Unsupported caption preset configuration"));
            }
            let range =
                crate::gpu_captions::group_range(obj.get("wordGroup")).map_err(|e| refused(&e))?;
            let ids: Option<Vec<String>> = obj
                .get("regroupClipIds")
                .map(|v| serde_json::from_value(v.clone()))
                .transpose()
                .map_err(|_| refused("Invalid caption regroup scope"))?;
            let regrouped = ids.as_ref().is_some_and(|v| !v.is_empty());
            if let Some(ids) = ids.filter(|v| !v.is_empty()) {
                let (min, max) = range.ok_or_else(|| refused("Word range missing"))?;
                regroup_existing(&mut staged, mint, &ids, min, max)?;
            }
            let mut saved = settings.clone();
            if let Some(fields) = saved.as_object_mut() {
                fields.remove("regroupClipIds");
            }
            let was_disabled = staged.extra.remove("captionPresetDisabled").is_some();
            let previous = staged.extra.insert("captionPreset".into(), saved.clone());
            Outcome {
                created_id: None,
                applied: was_disabled || regrouped || previous.as_ref() != Some(&saved),
            }
        }
        Command::SetGpuCaptionRequest { request } => {
            if let Some(value) = &request {
                let object = value
                    .as_object()
                    .ok_or_else(|| refused("Invalid GPU caption request"))?;
                if object.get("version").and_then(serde_json::Value::as_u64) != Some(1)
                    || object.get("model").and_then(serde_json::Value::as_str) != Some("small")
                    || object
                        .get("wordTimestamps")
                        .and_then(serde_json::Value::as_bool)
                        != Some(true)
                    || !matches!(
                        object.get("preset").and_then(serde_json::Value::as_str),
                        Some(
                            "purple-word"
                                | "yellow-bar"
                                | "classic"
                                | "cuda-caption.classic-subtitle"
                                | "cuda-caption.bold-highlight"
                                | "cuda-caption.cinematic-title"
                                | "cuda-caption.minimal-clean"
                                | "cuda-caption.news-alert"
                                | "cuda-caption.modern-accent"
                                | "cuda-caption.karaoke-highlight"
                                | "cuda-caption.preset-1-purple-word"
                                | "cuda-caption.preset-2-yellow-bar"
                        )
                    )
                {
                    return Err(refused(
                        "Unsupported GPU caption request version/model/preset",
                    ));
                }
                crate::gpu_captions::group_range(object.get("wordGroup"))
                    .map_err(|e| refused(&e))?;
                let id = object
                    .get("sourceClipId")
                    .and_then(serde_json::Value::as_str)
                    .ok_or_else(|| refused("Select a narration clip"))?;
                let source = staged.active().clip(id).ok_or(CommandError::MediaGone)?;
                if !matches!(source.kind, ClipKind::Audio | ClipKind::Video) {
                    return Err(refused("GPU captions need audio or video"));
                }
                if crate::drag_edit::visible_compound_group(source).is_some() {
                    return Err(refused(
                        "Expand the compound before requesting captions for its narration child",
                    ));
                }
            }
            let previous = match request.clone() {
                Some(value) => staged.extra.insert("gpuCaptionRequest".into(), value),
                None => staged.extra.remove("gpuCaptionRequest"),
            };
            Outcome {
                created_id: None,
                applied: previous != request,
            }
        }
        Command::ImportGpuCaptions { artifact } => {
            let mut artifact: crate::gpu_captions::Artifact =
                serde_json::from_value(artifact).map_err(|e| refused(&e.to_string()))?;
            let source = staged
                .active()
                .clip(&artifact.source_clip_id)
                .ok_or(CommandError::MediaGone)?;
            if crate::drag_edit::visible_compound_group(source).is_some() {
                return Err(refused(
                    "Expand the compound before importing captions for its narration child",
                ));
            }
            if staged.active().clips.iter().any(|c| {
                c.extra
                    .get("gpuCaptionSource")
                    .and_then(serde_json::Value::as_str)
                    == Some(artifact.source_clip_id.as_str())
                    && crate::drag_edit::group_of(c).is_some()
            }) {
                return Err(refused(
                    "Existing generated captions belong to a compound; ungroup before replacing them",
                ));
            }
            if (source.start * 1000. - artifact.timeline_start_ms as f64).abs() > 1.
                || artifact
                    .cues
                    .iter()
                    .any(|c| c.end_ms as f64 > source.duration * 1000. + 1.)
            {
                return Err(refused(
                    "Caption source timing changed since this result was generated",
                ));
            }
            let mut commands = artifact.commands().map_err(|e| refused(&e))?;
            if let Some((min, max)) = crate::gpu_captions::group_range(
                staged
                    .extra
                    .get("captionPreset")
                    .and_then(|v| v.get("wordGroup")),
            )
            .map_err(|e| refused(&e))?
                && artifact.cues.iter().all(|cue| !cue.words.is_empty())
            {
                artifact.regroup(min, max).map_err(|e| refused(&e))?;
                commands = artifact.commands().map_err(|e| refused(&e))?;
            }
            // Import exact speech timing, then restore the user's saved look
            // rather than replacing nine gallery styles with a legacy default.
            let native_id = match artifact.preset.as_str() {
                "yellow-bar" => "cuda-caption.preset-2-yellow-bar",
                "purple-word" => "cuda-caption.preset-1-purple-word",
                "classic" => "cuda-caption.classic-subtitle",
                other => other,
            };
            let saved_preset = staged.extra.get("captionPreset").filter(|settings| {
                settings.get("presetId").and_then(serde_json::Value::as_str) == Some(native_id)
            });
            let saved_style = saved_preset
                .and_then(|settings| settings.get("style"))
                .and_then(|value| serde_json::from_value::<TextStyle>(value.clone()).ok());
            let saved_offset_y = saved_preset
                .and_then(|settings| settings.get("position"))
                .and_then(|position| position.get("offsetY"))
                .and_then(serde_json::Value::as_f64)
                .filter(|y| y.is_finite() && (0.0..=0.45).contains(y));
            let lane_role = caption_lane_role(&staged, source);
            staged.active_mut().clips.retain(|c| {
                c.extra
                    .get("gpuCaptionSource")
                    .and_then(serde_json::Value::as_str)
                    != Some(artifact.source_clip_id.as_str())
            });
            // Narration and supporting captions keep separate lanes, as in
            // HyperFame, so one source's captions never land on, shift, or
            // replace the other's.
            let lane = lane_role.map(|role| caption_lane(&mut staged, mint, role));
            let mut created = None;
            for mut command in commands {
                let intended_start = match &mut command {
                    Command::AddTextClip { track_id, start, .. } => {
                        if let Some(lane) = &lane {
                            *track_id = Some(lane.clone());
                        }
                        Some(*start)
                    }
                    _ => None,
                };
                let outcome = super::apply(&mut staged, mint, command)?;
                if let Some(id) = &outcome.created_id
                    && let Some(index) = staged.active().clips.iter().position(|c| &c.id == id)
                {
                    let clip = staged.active_mut().clip_at_mut(index);
                    clip.extra.insert(
                        "gpuCaptionSource".into(),
                        serde_json::Value::String(artifact.source_clip_id.clone()),
                    );
                    if let (Some(role), Some(lane), Some(start)) =
                        (lane_role, lane.as_ref(), intended_start)
                    {
                        // Exact speech timing on the role's own lane; the
                        // generic placement may have shifted the cue to the
                        // nearest free gap.
                        clip.track_id = lane.clone();
                        clip.start = start;
                        clip.extra.insert(
                            "captionLaneRole".into(),
                            serde_json::Value::String(role.into()),
                        );
                    }
                    if let (Some(saved), Some(generated)) =
                        (saved_style.as_ref(), clip.text.as_ref())
                    {
                        let mut styled = saved.clone();
                        styled.content = generated.content.clone();
                        styled.karaoke_words = generated.karaoke_words.clone();
                        styled.karaoke_word = None;
                        // Never show fake karaoke alignment without true word times.
                        if styled.karaoke_words.is_empty() {
                            styled.karaoke = false;
                            styled.karaoke_background.clear();
                        }
                        clip.text = Some(styled);
                    }
                    if let Some(y) = saved_offset_y {
                        clip.offset_y = y;
                    }
                }
                created = outcome.created_id;
            }
            staged.extra.remove("gpuCaptionRequest");
            Outcome {
                created_id: created,
                applied: true,
            }
        }
        Command::ScopedMoveClips {
            mut moves,
            locked_tracks,
            magnetic,
        } => {
            let originals = staged.active().clips.clone();
            let mut gaps = Vec::new();
            for wanted in moves.clone() {
                let before = staged
                    .active()
                    .clip(&wanted.clip_id)
                    .ok_or(CommandError::MediaGone)?;
                if locked_tracks.contains(&before.track_id)
                    || locked_tracks.contains(&wanted.track_id)
                {
                    return Err(refused("Drag touches a locked track"));
                }
                let delta = wanted.start - before.start;
                if let Some(parent) = before
                    .detached_from
                    .as_deref()
                    .or_else(|| {
                        before
                            .extra
                            .get("gpuCaptionSource")
                            .and_then(serde_json::Value::as_str)
                    })
                    .and_then(|id| staged.active().clip(id))
                    && delta.abs() > 1e-8
                    && !moves.iter().any(|m| {
                        m.clip_id == parent.id && (m.start - parent.start - delta).abs() < 1e-6
                    })
                {
                    return Err(refused(
                        "Select the linked source before moving its sound/captions",
                    ));
                }
                for linked in &originals {
                    if linked
                        .extra
                        .get("canvasOwner")
                        .and_then(serde_json::Value::as_str)
                        == Some(before.id.as_str())
                    {
                        if wanted.track_id != before.track_id {
                            return Err(refused(
                                "Reapply canvas after moving its foreground to another lane",
                            ));
                        }
                        if locked_tracks.contains(&linked.track_id) {
                            return Err(refused("A canvas companion is locked"));
                        }
                        if !moves.iter().any(|m| m.clip_id == linked.id) {
                            moves.push(ClipMove {
                                clip_id: linked.id.clone(),
                                track_id: linked.track_id.clone(),
                                start: linked.start + delta,
                            });
                        }
                    }
                    let parent = linked.detached_from.as_deref().or_else(|| {
                        linked
                            .extra
                            .get("gpuCaptionSource")
                            .and_then(serde_json::Value::as_str)
                    });
                    if parent == Some(before.id.as_str())
                        && delta.abs() > 1e-8
                        && !moves.iter().any(|m| {
                            m.clip_id == linked.id && (m.start - linked.start - delta).abs() < 1e-6
                        })
                    {
                        return Err(refused(
                            "Select linked sound/captions before moving their source",
                        ));
                    }
                }
                if magnetic
                    && before.kind.is_visual()
                    && !before.extra.contains_key("canvasOwner")
                    && originals.iter().any(|c| {
                        c.track_id == before.track_id
                            && (c.start + c.duration - before.start).abs() < 1e-6
                    })
                    && originals.iter().any(|c| {
                        c.track_id == before.track_id && (c.start - before.end()).abs() < 1e-6
                    })
                {
                    gaps.push((before.track_id.clone(), before.start));
                }
            }
            let mut outcome = super::apply(&mut staged, mint, Command::MoveClips { moves })?;
            for (track_id, at) in gaps {
                let closed = apply(
                    &mut staged,
                    mint,
                    Command::CloseTrackGaps {
                        track_id,
                        locked_tracks: locked_tracks.clone(),
                        at: Some(at),
                    },
                )?;
                outcome.applied |= closed.applied;
            }
            outcome
        }
        Command::SetTimelineMagnetic { enabled } => {
            let old = staged
                .active_mut()
                .extra
                .insert("magnetic".into(), serde_json::Value::Bool(enabled));
            Outcome {
                created_id: None,
                applied: old != Some(serde_json::Value::Bool(enabled)),
            }
        }
        _ => unreachable!("editing commands only"),
    };
    *project = staged;
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::Editor;
    fn settings() -> crate::doc::DocumentSettings {
        crate::doc::DocumentSettings {
            name: "Test".into(),
            width: 1920,
            height: 1080,
            rate_num: 30,
            rate_den: 1,
        }
    }
    fn fixture() -> Editor {
        let mut project = Project::new();
        project.media.push(MediaItem {
            id: "m1".into(),
            name: "Video".into(),
            path: "video.mp4".into(),
            duration: Some(10.0),
            kind: MediaKind::Video,
            ..Default::default()
        });
        project.media.push(MediaItem {
            id: "m2".into(),
            name: "Photo".into(),
            path: "photo.png".into(),
            kind: MediaKind::Image,
            ..Default::default()
        });
        for (id, start) in [("c1", 0.0), ("c2", 10.0)] {
            let mut c = Clip::blank(id, "T1", ClipKind::Video, "Original", start, 10.0);
            c.media_id = "m1".into();
            project.active_mut().clips.push(Arc::new(c));
        }
        Editor::from_document(&crate::doc::to_document(&settings(), &project)).unwrap()
    }
    fn insert(time: f64, locked: bool) -> Command {
        Command::InsertMedia {
            media_id: "m2".into(),
            track_id: "T1".into(),
            tracks: vec!["T1".into()],
            locked_tracks: if locked { vec!["T1".into()] } else { vec![] },
            time,
            overwrite: false,
            linked_audio: false,
        }
    }
    #[test]
    fn insert_inside_is_source_continuous_and_one_undo() {
        let mut e = fixture();
        e.apply(insert(4.0, false)).unwrap();
        let t = e.project().active();
        assert_eq!(t.clips.len(), 4);
        let tail = t.clips.iter().find(|c| c.start == 9.0).unwrap();
        assert_eq!(tail.source_start, 4.0);
        assert_eq!(tail.duration, 6.0);
        assert_eq!(t.clip("c2").unwrap().start, 15.0);
        assert!(e.undo());
        assert_eq!(e.project().active().clips.len(), 2);
        assert!(e.redo());
    }
    #[test]
    fn overwrite_rejects_subminimum_end_fragments_atomically() {
        for end in [2.01, 9.99] {
            let mut project = Project::new();
            project.media.push(MediaItem {
                id: "incoming".into(),
                path: "incoming.mp4".into(),
                kind: MediaKind::Video,
                duration: Some(end),
                ..Default::default()
            });
            let mut existing = Clip::blank("existing", "T1", ClipKind::Video, "Existing", 2.0, 8.0);
            existing.media_id = "incoming".into();
            project.active_mut().clips.push(Arc::new(existing));
            let mut editor =
                Editor::from_document(&crate::doc::to_document(&settings(), &project)).unwrap();
            let before = editor.to_document(&settings());
            let result = editor.apply(Command::InsertMedia {
                media_id: "incoming".into(),
                track_id: "T1".into(),
                tracks: vec!["T1".into()],
                locked_tracks: vec![],
                time: 0.0,
                overwrite: true,
                linked_audio: false,
            });
            assert!(result.is_err(), "unsafe end {end} must be refused");
            assert_eq!(before, editor.to_document(&settings()));
            assert!(!editor.undo());
        }
    }

    #[test]
    fn overwrite_preserves_suffix_and_undo_at_valid_end() {
        let mut editor = fixture();
        let before = editor.to_document(&settings());
        editor
            .apply(Command::InsertMedia {
                media_id: "m2".into(),
                track_id: "T1".into(),
                tracks: vec!["T1".into()],
                locked_tracks: vec![],
                time: 0.0,
                overwrite: true,
                linked_audio: false,
            })
            .unwrap();
        let tail = editor
            .project()
            .active()
            .clips
            .iter()
            .find(|c| c.start == 5.0)
            .unwrap();
        assert_eq!(tail.duration, 5.0);
        assert_eq!(tail.source_start, 5.0);
        assert!(editor.undo());
        assert_eq!(before, editor.to_document(&settings()));
        assert!(editor.redo());
    }

    #[test]
    fn full_clip_copy_preserves_state_and_is_one_atomic_undo() {
        let mut editor = fixture();
        let mut source = editor.project().active().clip("c1").unwrap().clone();
        source.start = 30.0;
        source.source_start = 2.0;
        source.duration = 3.0;
        source.audio_stream = Some(3);
        source.mask = Some(ClipMask::default());
        source
            .extra
            .insert("ownership-test".into(), serde_json::json!({"saved": true}));
        let mut text = Clip::blank("title", "T2", ClipKind::Text, "Caption", 30.0, 3.0);
        text.text = Some(TextStyle::default());
        text.extra
            .insert("gpuCaptionSource".into(), serde_json::json!(source.id));
        let before = editor.to_document(&settings());
        let outcome = editor
            .apply(Command::CopyClips {
                copies: vec![source.clone(), text],
            })
            .unwrap();
        let copy = editor
            .project()
            .active()
            .clips
            .iter()
            .find(|c| c.start == 30.0 && c.kind == ClipKind::Video)
            .unwrap();
        let mut expected = source;
        expected.id = copy.id.clone();
        expected.name = format!("{} copy", expected.name);
        assert_eq!(copy.as_ref(), &expected);
        assert_eq!(
            editor
                .project()
                .active()
                .clip(&outcome.created_id.unwrap())
                .unwrap()
                .extra["gpuCaptionSource"],
            serde_json::json!(copy.id)
        );
        let saved = editor.to_document(&settings());
        assert!(editor.undo());
        assert_eq!(editor.to_document(&settings()), before);
        assert!(editor.redo());
        assert_eq!(editor.to_document(&settings()), saved);
        let valid = editor.project().active().clip("c1").unwrap().clone();
        let mut invalid = valid.clone();
        invalid.media_id = "missing".into();
        assert!(
            editor
                .apply(Command::CopyClips {
                    copies: vec![valid, invalid]
                })
                .is_err()
        );
        assert_eq!(editor.to_document(&settings()), saved);
    }

    #[test]
    fn locks_cover_automatic_placement_and_indirect_audio_changes() {
        let mut editor = fixture();
        let timeline_id = editor.project().active().id.clone();
        let wrap = |command| Command::ProtectTrackLocks {
            timeline_id: timeline_id.clone(),
            locked_tracks: vec!["T2".into()],
            command: Box::new(command),
        };
        let id = editor
            .apply(wrap(Command::AddClipAtFirstFree {
                media_id: "m2".into(),
                start: 0.0,
            }))
            .unwrap()
            .created_id
            .unwrap();
        assert_eq!(editor.project().active().clip(&id).unwrap().track_id, "T3");
        let mut source = editor.project().active().clip("c1").unwrap().clone();
        source.start = 25.0;
        let mut sound = Clip::blank("sound", "T2", ClipKind::Text, "Linked", 25.0, 2.0);
        sound
            .extra
            .insert("gpuCaptionSource".into(), serde_json::json!("c1"));
        editor
            .apply(Command::CopyClips {
                copies: vec![source, sound],
            })
            .unwrap();
        let sound_id = editor
            .project()
            .active()
            .clips
            .iter()
            .find(|c| c.track_id == "T2")
            .unwrap()
            .id
            .clone();
        let before = editor.to_document(&settings());
        assert!(
            editor
                .apply(wrap(Command::RemoveClips {
                    clip_ids: vec![sound_id],
                    ripple: false
                }))
                .is_err()
        );
        assert_eq!(editor.to_document(&settings()), before);
        assert!(
            editor
                .apply(wrap(Command::Batch {
                    commands: vec![
                        Command::AddClipAtFirstFree {
                            media_id: "m2".into(),
                            start: 40.0
                        },
                        Command::AddClip {
                            media_id: "m2".into(),
                            track_id: "T2".into(),
                            start: 50.0,
                            ripple: false
                        },
                    ]
                }))
                .is_err()
        );
        assert_eq!(editor.to_document(&settings()), before);
    }

    #[test]
    fn detached_audio_skips_locked_lanes_and_reattach_respects_child_lock() {
        let mut project = Project::new();
        project.media.push(MediaItem {
            id: "m".into(),
            path: "a.mp4".into(),
            kind: MediaKind::Video,
            has_audio: true,
            duration: Some(5.0),
            ..Default::default()
        });
        let mut video = Clip::blank("v", "T1", ClipKind::Video, "Video", 0.0, 5.0);
        video.media_id = "m".into();
        project.active_mut().clips.push(Arc::new(video));
        let mut editor =
            Editor::from_document(&crate::doc::to_document(&settings(), &project)).unwrap();
        let timeline_id = project.active().id.clone();
        let sound = editor
            .apply(Command::ProtectTrackLocks {
                timeline_id: timeline_id.clone(),
                locked_tracks: vec!["T2".into()],
                command: Box::new(Command::DetachAudio {
                    clip_id: "v".into(),
                }),
            })
            .unwrap()
            .created_id
            .unwrap();
        assert_eq!(
            editor.project().active().clip(&sound).unwrap().track_id,
            "T3"
        );
        let before = editor.to_document(&settings());
        assert!(
            editor
                .apply(Command::ProtectTrackLocks {
                    timeline_id,
                    locked_tracks: vec!["T3".into()],
                    command: Box::new(Command::ReattachAudio {
                        clip_id: "v".into()
                    })
                })
                .is_err()
        );
        assert_eq!(editor.to_document(&settings()), before);
    }

    #[test]
    fn deleting_or_trimming_a_neighbor_clears_only_orphan_transitions() {
        for trim in [false, true] {
            let mut editor = fixture();
            editor
                .apply(Command::UpdateClip {
                    clip_id: "c2".into(),
                    patch: ClipPatch {
                        transition_in: Some(Some(Transition {
                            id: "cross-fade".into(),
                            duration: 0.9,
                            intensity: None,
                            params: Default::default(),
                        })),
                        ..Default::default()
                    },
                })
                .unwrap();
            let before = editor.to_document(&settings());
            let command = if trim {
                Command::TrimClip {
                    clip_id: "c1".into(),
                    edge: TrimEdge::End,
                    delta: -1.0,
                    ripple: false,
                }
            } else {
                Command::RemoveClips {
                    clip_ids: vec!["c1".into()],
                    ripple: false,
                }
            };
            editor.apply(command).unwrap();
            assert!(
                editor
                    .project()
                    .active()
                    .clip("c2")
                    .unwrap()
                    .transition_in
                    .is_none()
            );
            assert!(editor.undo());
            assert_eq!(editor.to_document(&settings()), before);
            editor
                .apply(Command::TrimClip {
                    clip_id: "c2".into(),
                    edge: TrimEdge::End,
                    delta: -1.0,
                    ripple: false,
                })
                .unwrap();
            assert!(
                editor
                    .project()
                    .active()
                    .clip("c2")
                    .unwrap()
                    .transition_in
                    .is_some()
            );
        }
    }

    #[test]
    fn full_clip_copy_retains_narration_lane_protection() {
        let mut project = fixture().project().clone();
        project
            .active_mut()
            .tracks
            .iter_mut()
            .find(|t| t.id == "T2")
            .unwrap()
            .extra
            .insert("audioOnly".into(), serde_json::json!(true));
        let mut editor =
            Editor::from_document(&crate::doc::to_document(&settings(), &project)).unwrap();
        let before = editor.to_document(&settings());
        let mut source = project.active().clip("c1").unwrap().clone();
        source.track_id = "T2".into();
        assert!(
            editor
                .apply(Command::CopyClips {
                    copies: vec![source]
                })
                .is_err()
        );
        assert_eq!(editor.to_document(&settings()), before);
    }

    #[test]
    fn rejected_edits_are_atomic() {
        let mut e = fixture();
        let before = e.to_document(&settings());
        assert!(e.apply(insert(4.0, true)).is_err());
        assert!(e.apply(insert(f64::NAN, false)).is_err());
        assert_eq!(before, e.to_document(&settings()));
    }
    #[test]
    fn replace_and_gap_close_keep_slot_and_intro() {
        let mut e = fixture();
        e.apply(Command::ReplaceMediaInSlot {
            clip_id: "c1".into(),
            media_id: "m2".into(),
            use_source_duration: false,
            keep_edits: true,
            tracks: vec!["T1".into()],
            locked_tracks: vec![],
            linked_audio: false,
        })
        .unwrap();
        assert_eq!(e.project().active().clip("c1").unwrap().duration, 10.0);
        assert_eq!(
            e.project().active().clip("c1").unwrap().kind,
            ClipKind::Image
        );
        e.apply(Command::MoveClips {
            moves: vec![
                ClipMove {
                    clip_id: "c1".into(),
                    track_id: "T1".into(),
                    start: 3.0,
                },
                ClipMove {
                    clip_id: "c2".into(),
                    track_id: "T1".into(),
                    start: 20.0,
                },
            ],
        })
        .unwrap();
        e.apply(Command::CloseTrackGaps {
            track_id: "T1".into(),
            locked_tracks: vec![],
            at: None,
        })
        .unwrap();
        assert_eq!(e.project().active().clip("c1").unwrap().start, 3.0);
        assert_eq!(e.project().active().clip("c2").unwrap().start, 13.0);
        e.apply(Command::SetTimelineMagnetic { enabled: true })
            .unwrap();
        let saved = e.to_document(&settings());
        let reopened = Editor::from_document(&saved).unwrap();
        assert_eq!(reopened.project().active().extra["magnetic"], true);
    }
}

#[cfg(test)]
mod safety_tests {
    use super::*;
    #[test]
    fn scope_guards_linked_tracks_and_preserves_tail_links() {
        let mut p = Project::new();
        p.media.push(MediaItem {
            id: "m1".into(),
            kind: MediaKind::Video,
            duration: Some(10.0),
            ..Default::default()
        });
        let mut video = Clip::blank("v1", "T1", ClipKind::Video, "V", 0.0, 10.0);
        video.media_id = "m1".into();
        let mut audio = Clip::blank("a1", "T3", ClipKind::Audio, "A", 0.0, 10.0);
        audio.media_id = "m1".into();
        audio.detached_from = Some("v1".into());
        p.active_mut().clips = vec![Arc::new(video), Arc::new(audio)];
        let mut mint = IdMint::default();
        mint.adopt_project(&p);
        let cmd = |tracks, linked_audio| Command::InsertMedia {
            media_id: "m1".into(),
            track_id: "T1".into(),
            tracks,
            locked_tracks: vec![],
            time: 4.0,
            overwrite: false,
            linked_audio,
        };
        assert!(apply(&mut p, &mut mint, cmd(vec!["T1".into()], false)).is_err());
        assert_eq!(p.active().clips.len(), 2);
        assert!(
            apply(
                &mut p,
                &mut mint,
                cmd(vec!["T1".into(), "T3".into()], false)
            )
            .is_err()
        );
        assert_eq!(p.active().clips.len(), 2);
        apply(&mut p, &mut mint, cmd(vec!["T1".into(), "T3".into()], true)).unwrap();
        let vt = p
            .active()
            .clips
            .iter()
            .find(|c| c.track_id == "T1" && c.start == 14.0)
            .unwrap();
        let at = p
            .active()
            .clips
            .iter()
            .find(|c| c.track_id == "T3" && c.start == 14.0)
            .unwrap();
        assert_eq!(at.detached_from.as_deref(), Some(vt.id.as_str()));
        assert_eq!(vt.source_start, 4.0);
        assert_eq!(at.source_start, 4.0);
    }
    fn linked_gap_fixture() -> Project {
        let mut p = Project::new();
        for (id, track, kind, start, duration, link) in [
            ("first", "T1", ClipKind::Video, 0.0, 5.0, None),
            ("second", "T1", ClipKind::Image, 7.0, 3.0, None),
            ("third", "T1", ClipKind::Video, 12.0, 2.0, None),
            (
                "frame1",
                "T2",
                ClipKind::Layer,
                0.0,
                5.0,
                Some(("canvasOwner", "first")),
            ),
            (
                "frame2",
                "T2",
                ClipKind::Layer,
                7.0,
                3.0,
                Some(("canvasOwner", "second")),
            ),
            (
                "caption",
                "T3",
                ClipKind::Text,
                8.0,
                1.0,
                Some(("gpuCaptionSource", "second")),
            ),
            ("narration", "T4", ClipKind::Audio, 0.0, 15.0, None),
        ] {
            let mut clip = Clip::blank(id, track, kind, id, start, duration);
            if let Some((key, owner)) = link {
                clip.extra
                    .insert(key.into(), serde_json::Value::String(owner.into()));
            }
            p.active_mut().clips.push(Arc::new(clip));
        }
        p
    }

    #[test]
    fn gap_close_moves_only_affected_canvas_and_caption_links() {
        for at in [None, Some(6.0)] {
            let mut p = linked_gap_fixture();
            let mut mint = IdMint::default();
            mint.adopt_project(&p);
            apply(
                &mut p,
                &mut mint,
                Command::CloseTrackGaps {
                    track_id: "T1".into(),
                    locked_tracks: vec!["T4".into()],
                    at,
                },
            )
            .unwrap();
            let timeline = p.active();
            for (id, start) in [
                ("first", 0.0),
                ("frame1", 0.0),
                ("second", 5.0),
                ("frame2", 5.0),
                ("caption", 6.0),
                ("third", if at.is_none() { 8.0 } else { 10.0 }),
                ("narration", 0.0),
            ] {
                assert_eq!(timeline.clip(id).unwrap().start, start, "{id}");
            }
        }
    }

    #[test]
    fn stationary_canvas_on_locked_track_does_not_block_gap_close() {
        let mut p = linked_gap_fixture();
        p.active_mut()
            .clips
            .retain(|c| c.id != "frame2" && c.id != "caption");
        let mut mint = IdMint::default();
        mint.adopt_project(&p);
        apply(
            &mut p,
            &mut mint,
            Command::CloseTrackGaps {
                track_id: "T1".into(),
                locked_tracks: vec!["T2".into()],
                at: None,
            },
        )
        .unwrap();
        assert_eq!(p.active().clip("frame1").unwrap().start, 0.0);
        assert_eq!(p.active().clip("second").unwrap().start, 5.0);
        assert_eq!(p.active().clip("third").unwrap().start, 8.0);
    }

    #[test]
    fn gap_close_with_locked_or_obstructed_companion_is_atomic() {
        for locked in [true, false] {
            let mut p = linked_gap_fixture();
            if !locked {
                p.active_mut().clips.push(Arc::new(Clip::blank(
                    "obstacle",
                    "T2",
                    ClipKind::Layer,
                    "obstacle",
                    5.0,
                    2.0,
                )));
            }
            let before = p.clone();
            let mut mint = IdMint::default();
            mint.adopt_project(&p);
            assert!(
                apply(
                    &mut p,
                    &mut mint,
                    Command::CloseTrackGaps {
                        track_id: "T1".into(),
                        locked_tracks: if locked { vec!["T2".into()] } else { vec![] },
                        at: None,
                    },
                )
                .is_err()
            );
            assert_eq!(p.active().clips, before.active().clips);
        }
    }

    #[test]
    fn close_all_including_start_and_group_guard() {
        let mut p = Project::new();
        for (i, start) in [3.0, 7.0, 12.0].into_iter().enumerate() {
            p.active_mut().clips.push(Arc::new(Clip::blank(
                format!("c{i}"),
                "T1",
                ClipKind::Image,
                "still",
                start,
                2.0,
            )));
        }
        let mut mint = IdMint::default();
        mint.adopt_project(&p);
        apply(
            &mut p,
            &mut mint,
            Command::SetClipGroup {
                clip_ids: vec!["c0".into(), "c1".into()],
                locked_tracks: vec![],
                grouped: true,
            },
        )
        .unwrap();
        let before = p.clone();
        let close = Command::CloseAllTrackGaps {
            track_id: "T1".into(),
            locked_tracks: vec![],
        };
        assert!(apply(&mut p, &mut mint, close.clone()).is_err());
        assert_eq!(p, before);
        apply(
            &mut p,
            &mut mint,
            Command::SetClipGroup {
                clip_ids: vec!["c0".into()],
                locked_tracks: vec![],
                grouped: false,
            },
        )
        .unwrap();
        apply(&mut p, &mut mint, close).unwrap();
        for (i, c) in p.active().clips.iter().enumerate() {
            assert_eq!(c.start, 2.0 * i as f64);
            assert_eq!(c.duration, 2.0);
        }
    }
    #[test]
    fn nested_groups_restore_inner_group_after_ungroup() {
        let mut p = Project::new();
        for i in 0..3 {
            p.active_mut().clips.push(Arc::new(Clip::blank(
                format!("c{i}"),
                "T1",
                ClipKind::Image,
                "still",
                i as f64 * 2.0,
                2.0,
            )));
        }
        let mut mint = IdMint::default();
        mint.adopt_project(&p);
        let set = |ids: Vec<String>, grouped| Command::SetClipGroup {
            clip_ids: ids,
            locked_tracks: vec![],
            grouped,
        };
        apply(&mut p, &mut mint, set(vec!["c0".into(), "c1".into()], true)).unwrap();
        let inner = crate::drag_edit::group_of(p.active().clip("c0").unwrap())
            .unwrap()
            .to_owned();
        apply(&mut p, &mut mint, set(vec!["c0".into(), "c2".into()], true)).unwrap();
        assert_eq!(
            crate::drag_edit::expand_groups(p.active(), &["c2".into()]).len(),
            3
        );
        assert_ne!(
            crate::drag_edit::group_of(p.active().clip("c0").unwrap()),
            Some(inner.as_str())
        );
        apply(&mut p, &mut mint, set(vec!["c2".into()], false)).unwrap();
        assert_eq!(
            crate::drag_edit::group_of(p.active().clip("c0").unwrap()),
            Some(inner.as_str())
        );
        assert_eq!(
            crate::drag_edit::group_of(p.active().clip("c1").unwrap()),
            Some(inner.as_str())
        );
        assert_eq!(
            crate::drag_edit::group_of(p.active().clip("c2").unwrap()),
            None
        );
    }
    #[test]
    fn direct_compound_creation_is_atomic() {
        let mut p = Project::new();
        for i in 0..2 {
            p.active_mut().clips.push(Arc::new(Clip::blank(
                format!("c{i}"),
                "T1",
                ClipKind::Image,
                "still",
                i as f64 * 2.0,
                2.0,
            )));
        }
        let mut mint = IdMint::default();
        mint.adopt_project(&p);
        let command = |locked_tracks| Command::SetClipGroupCollapsed {
            clip_ids: vec!["c0".into(), "c1".into()],
            locked_tracks,
            collapsed: true,
        };
        let before = p.clone();
        assert!(apply(&mut p, &mut mint, command(vec!["T1".into()])).is_err());
        assert_eq!(p, before);
        let result = apply(&mut p, &mut mint, command(vec![])).unwrap();
        let group = result.created_id.unwrap();
        assert!(
            p.active()
                .clips
                .iter()
                .all(|c| crate::drag_edit::visible_compound_group(c) == Some(group.as_str()))
        );
        assert!(
            crate::compound::parent_styles(p.active())
                .unwrap()
                .contains_key(&group)
        );
    }

    #[test]
    fn identity_compound_can_break_apart_without_orphan_style() {
        let mut p = Project::new();
        for (id, start) in [("c0", 0.0), ("c1", 2.0)] {
            p.active_mut().clips.push(Arc::new(Clip::blank(
                id,
                "T1",
                ClipKind::Image,
                "still",
                start,
                2.0,
            )));
        }
        let mut mint = IdMint::default();
        mint.adopt_project(&p);
        let ids = vec!["c0".into(), "c1".into()];
        apply(
            &mut p,
            &mut mint,
            Command::SetClipGroupCollapsed {
                clip_ids: ids.clone(),
                locked_tracks: vec![],
                collapsed: true,
            },
        )
        .unwrap();
        assert_eq!(crate::compound::parent_styles(p.active()).unwrap().len(), 1);
        apply(
            &mut p,
            &mut mint,
            Command::SetClipGroup {
                clip_ids: ids,
                locked_tracks: vec![],
                grouped: false,
            },
        )
        .unwrap();
        assert!(
            crate::compound::parent_styles(p.active())
                .unwrap()
                .is_empty()
        );
        assert!(
            p.active()
                .clips
                .iter()
                .all(|c| crate::drag_edit::group_of(c).is_none())
        );
    }

    #[test]
    fn ripple_scope_checks_links_when_only_source_crosses_boundary() {
        let mut p = Project::new();
        let source = Clip::blank("source", "T1", ClipKind::Video, "source", 0.0, 8.0);
        let mut caption = Clip::blank("caption", "T2", ClipKind::Image, "caption", 0.0, 2.0);
        caption
            .extra
            .insert("gpuCaptionSource".into(), serde_json::json!("source"));
        p.active_mut().clips.push(Arc::new(source));
        p.active_mut().clips.push(Arc::new(caption));
        assert!(links(&p, &["T1".into()], 4.0).is_err());
        assert!(links(&p, &["T1".into(), "T2".into()], 4.0).is_ok());
        assert!(links(&p, &["T1".into()], 9.0).is_ok());
    }

    #[test]
    fn ungroup_requires_explicit_reset_of_parent_window() {
        let mut p = Project::new();
        for (id, start) in [("a", 0.0), ("b", 2.0)] {
            p.active_mut().clips.push(Arc::new(Clip::blank(
                id,
                "T1",
                ClipKind::Image,
                "still",
                start,
                2.0,
            )));
        }
        let mut mint = IdMint::default();
        mint.adopt_project(&p);
        let set = |grouped| Command::SetClipGroup {
            clip_ids: vec!["a".into(), "b".into()],
            locked_tracks: vec![],
            grouped,
        };
        apply(&mut p, &mut mint, set(true)).unwrap();
        let id = crate::drag_edit::group_of(p.active().clip("a").unwrap())
            .unwrap()
            .to_owned();
        crate::compound::set_parent_geometry(
            &mut p,
            &id,
            Some(crate::compound::CompoundGeometry {
                start: 1.0,
                duration: 2.0,
            }),
            &[],
        )
        .unwrap();
        let before = p.clone();
        assert!(apply(&mut p, &mut mint, set(false)).is_err());
        assert_eq!(p, before);
        crate::compound::set_parent_geometry(&mut p, &id, None, &[]).unwrap();
        apply(&mut p, &mut mint, set(false)).unwrap();
        assert!(
            p.active()
                .clips
                .iter()
                .all(|c| crate::drag_edit::group_of(c).is_none())
        );
    }

    #[test]
    fn ungroup_preserves_linked_typography_metadata() {
        let mut p = Project::new();
        let link = serde_json::json!({
            "templateId": "master-1",
            "instanceId": "instance-1",
            "layerId": "title"
        });
        let mut linked = Clip::blank("c0", "T1", ClipKind::Image, "title", 0.0, 2.0);
        linked
            .extra
            .insert("concatTypographyLink".into(), link.clone());
        p.active_mut().clips.push(Arc::new(linked));
        p.active_mut().clips.push(Arc::new(Clip::blank(
            "c1",
            "T1",
            ClipKind::Image,
            "background",
            2.0,
            2.0,
        )));

        let mut mint = IdMint::default();
        mint.adopt_project(&p);
        let set = |grouped| Command::SetClipGroup {
            clip_ids: vec!["c0".into(), "c1".into()],
            locked_tracks: vec![],
            grouped,
        };

        apply(&mut p, &mut mint, set(true)).unwrap();
        apply(&mut p, &mut mint, set(false)).unwrap();

        let clip = p.active().clip("c0").unwrap();
        assert_eq!(clip.extra.get("concatTypographyLink"), Some(&link));
        assert_eq!(crate::drag_edit::group_of(clip), None);
    }

    #[test]
    fn selected_gap_and_many_clips_are_non_destructive() {
        let mut p = Project::new();
        for i in 0..1000 {
            p.active_mut().clips.push(Arc::new(Clip::blank(
                format!("c{i}"),
                "T1",
                ClipKind::Image,
                "still",
                3.0 + i as f64 * 2.0,
                1.0,
            )));
        }
        let mut mint = IdMint::default();
        mint.adopt_project(&p);
        apply(
            &mut p,
            &mut mint,
            Command::CloseTrackGaps {
                track_id: "T1".into(),
                locked_tracks: vec![],
                at: Some(4.5),
            },
        )
        .unwrap();
        assert_eq!(p.active().clip("c0").unwrap().start, 3.0);
        assert_eq!(p.active().clip("c1").unwrap().start, 4.0);
        assert_eq!(p.active().clip("c999").unwrap().start, 2000.0);
        apply(
            &mut p,
            &mut mint,
            Command::CloseTrackGaps {
                track_id: "T1".into(),
                locked_tracks: vec![],
                at: None,
            },
        )
        .unwrap();
        assert_eq!(p.active().clip("c999").unwrap().start, 1002.0);
    }
}

#[cfg(test)]
mod interaction_tests {
    use super::*;
    use crate::{DocumentSettings, Editor};
    fn settings() -> DocumentSettings {
        DocumentSettings {
            name: "Interactions".into(),
            width: 1920,
            height: 1080,
            rate_num: 30,
            rate_den: 1,
        }
    }
    #[test]
    fn magnetic_drag_closes_only_the_new_internal_gap_and_is_one_undo() {
        for magnetic in [true, false] {
            let mut p = Project::new();
            p.media.push(MediaItem {
                id: "m1".into(),
                path: "still.jpg".into(),
                kind: MediaKind::Image,
                ..Default::default()
            });
            for i in 0..3 {
                let mut shot = Clip::blank(
                    format!("c{i}"),
                    "T1",
                    ClipKind::Image,
                    "shot",
                    3.0 + i as f64 * 5.0,
                    5.0,
                );
                shot.media_id = "m1".into();
                p.active_mut().clips.push(Arc::new(shot));
            }
            let mut e = Editor::from_document(&crate::doc::to_document(&settings(), &p)).unwrap();
            e.apply(Command::ScopedMoveClips {
                moves: vec![ClipMove {
                    clip_id: "c1".into(),
                    track_id: "T1".into(),
                    start: 30.0,
                }],
                locked_tracks: vec![],
                magnetic,
            })
            .unwrap();
            assert_eq!(e.project().active().clip("c0").unwrap().start, 3.0);
            assert_eq!(
                e.project().active().clip("c2").unwrap().start,
                if magnetic { 8.0 } else { 13.0 }
            );
            assert!(e.undo());
            assert_eq!(e.project().active().clip("c2").unwrap().start, 13.0);
            assert_eq!(e.project().active().clip("c1").unwrap().start, 8.0);
        }
    }
    #[test]
    fn caption_import_is_idempotent_and_clears_recognition_request() {
        let mut p = Project::new();
        let mut voice = Clip::blank("voice", "T3", ClipKind::Audio, "voice", 2.0, 3.0);
        voice.media_id = "m1".into();
        p.media.push(MediaItem {
            id: "m1".into(),
            path: "voice.wav".into(),
            kind: MediaKind::Audio,
            duration: Some(3.0),
            ..Default::default()
        });
        p.active_mut().clips.push(Arc::new(voice));
        let mut mint = IdMint::default();
        mint.adopt_project(&p);
        let artifact = serde_json::json!({"version":1,"sourceClipId":"voice","timelineStartMs":2000,"preset":"yellow-bar","cues":[{"text":"Hello","startMs":0,"endMs":1000,"words":[{"text":"Hello","startMs":0,"endMs":1000}]}]});
        for _ in 0..2 {
            apply(
                &mut p,
                &mut mint,
                Command::ImportGpuCaptions {
                    artifact: artifact.clone(),
                },
            )
            .unwrap();
            assert_eq!(p.active().clips.len(), 2);
        }
        assert!(!p.extra.contains_key("gpuCaptionRequest"));
    }
    #[test]
    fn narration_and_supporting_captions_keep_separate_lanes() {
        let mut p = Project::new();
        for (id, track, kind, name, media) in [
            ("voice", "T3", ClipKind::Audio, "section_001.mp3", "m1"),
            ("sup", "T1", ClipKind::Video, "S1C1.mp4", "m2"),
        ] {
            let mut clip = Clip::blank(id, track, kind, name, 2.0, 3.0);
            clip.media_id = media.into();
            p.media.push(MediaItem {
                id: media.into(),
                path: name.into(),
                kind: if kind == ClipKind::Audio { MediaKind::Audio } else { MediaKind::Video },
                duration: Some(3.0),
                ..Default::default()
            });
            p.active_mut().clips.push(Arc::new(clip));
        }
        let mut mint = IdMint::default();
        mint.adopt_project(&p);
        let artifact = |source: &str| serde_json::json!({"version":1,"sourceClipId":source,"timelineStartMs":2000,"preset":"yellow-bar","cues":[{"text":"Hello","startMs":0,"endMs":1000,"words":[]}]});
        for source in ["voice", "sup", "voice"] {
            apply(&mut p, &mut mint, Command::ImportGpuCaptions { artifact: artifact(source) }).unwrap();
        }
        let captions: Vec<_> = p.active().clips.iter()
            .filter(|c| c.extra.contains_key("gpuCaptionSource")).collect();
        assert_eq!(captions.len(), 2, "re-importing narration keeps supporting captions");
        let lane_of = |source: &str| captions.iter()
            .find(|c| c.extra["gpuCaptionSource"] == source).unwrap();
        let (narration, supporting) = (lane_of("voice"), lane_of("sup"));
        assert_ne!(narration.track_id, supporting.track_id);
        assert_eq!(narration.start, 2.0);
        assert_eq!(supporting.start, 2.0);
        let names: Vec<_> = p.active().tracks.iter()
            .filter_map(|t| t.extra.get("name").and_then(serde_json::Value::as_str))
            .collect();
        assert!(names.contains(&"Studio Captions \u{2014} Narration"), "{names:?}");
        assert!(names.contains(&"Studio Captions \u{2014} Supporting Clips"), "{names:?}");
    }
}

#[cfg(test)]
mod visual_audio_protection_tests {
    use super::*;
    use crate::{DocumentSettings, Editor};

    fn settings() -> DocumentSettings {
        DocumentSettings {
            name: "Narration regression".into(),
            width: 1920,
            height: 1080,
            rate_num: 30,
            rate_den: 1,
        }
    }

    fn fixture() -> Editor {
        let mut project = Project::new();
        project.media.push(MediaItem {
            id: "video".into(),
            kind: MediaKind::Video,
            path: "visual.mp4".into(),
            duration: Some(10.0),
            ..Default::default()
        });
        project.media.push(MediaItem {
            id: "image".into(),
            kind: MediaKind::Image,
            path: "still.png".into(),
            ..Default::default()
        });
        project.media.push(MediaItem {
            id: "voice-media".into(),
            kind: MediaKind::Audio,
            path: "voice.wav".into(),
            duration: Some(70.0),
            ..Default::default()
        });
        let mut v1 = Clip::blank("v1", "T1", ClipKind::Video, "visual1", 0.0, 10.0);
        v1.media_id = "video".into();
        let mut v2 = Clip::blank("v2", "T1", ClipKind::Video, "visual2", 10.0, 10.0);
        v2.media_id = "video".into();
        let mut narration = Clip::blank("voice", "T3", ClipKind::Audio, "Narration", 0.0, 60.0);
        narration.media_id = "voice-media".into();
        narration.source_start = 0.5;
        project
            .active_mut()
            .clips
            .extend([Arc::new(v1), Arc::new(v2), Arc::new(narration)]);
        Editor::from_document(&crate::doc::to_document(&settings(), &project)).unwrap()
    }

    fn voice(editor: &Editor) -> Clip {
        editor.project().active().clip("voice").unwrap().clone()
    }

    #[test]
    fn insert_at_playhead_preserves_narration_in_ripple_overwrite_and_locked_modes() {
        for media in ["image", "video"] {
            for overwrite in [false, true] {
                let mut editor = fixture();
                let narration = voice(&editor);
                let before = editor.to_document(&settings());
                editor
                    .apply(Command::InsertMedia {
                        media_id: media.into(),
                        track_id: "T1".into(),
                        // A stale UI selection may include narration and even its locked lane.
                        tracks: vec!["T1".into(), "T3".into()],
                        locked_tracks: vec!["T3".into()],
                        time: 4.0,
                        overwrite,
                        linked_audio: false,
                    })
                    .unwrap();
                assert_eq!(voice(&editor), narration);
                assert_eq!(
                    editor
                        .project()
                        .active()
                        .clips
                        .iter()
                        .filter(|c| c.kind == ClipKind::Audio)
                        .count(),
                    1
                );
                assert!(
                    editor
                        .project()
                        .active()
                        .clips
                        .iter()
                        .any(|c| c.track_id == "T1" && c.start == 4.0 && c.media_id == media)
                );
                let saved = editor.to_document(&settings());
                let reopened = Editor::from_document(&saved).unwrap();
                assert_eq!(voice(&reopened), narration);
                assert!(editor.undo());
                assert_eq!(editor.to_document(&settings()), before);
                assert!(editor.redo());
                assert_eq!(voice(&editor), narration);
                assert_eq!(editor.to_document(&settings()), saved);
            }
        }
    }

    #[test]
    fn visual_replace_and_magnet_moves_leave_waveform_and_id_untouched() {
        for magnetic in [false, true] {
            let mut editor = fixture();
            let narration = voice(&editor);
            editor
                .apply(Command::SetTimelineMagnetic { enabled: magnetic })
                .unwrap();
            editor
                .apply(Command::ReplaceMediaInSlot {
                    clip_id: "v1".into(),
                    media_id: "image".into(),
                    use_source_duration: true,
                    keep_edits: false,
                    tracks: vec!["T1".into(), "T3".into()],
                    locked_tracks: vec!["T3".into()],
                    linked_audio: false,
                })
                .unwrap();
            assert_eq!(voice(&editor), narration);
            editor
                .apply(Command::ScopedMoveClips {
                    moves: vec![ClipMove {
                        clip_id: "v2".into(),
                        track_id: "T2".into(),
                        start: 22.0,
                    }],
                    locked_tracks: vec!["T3".into()],
                    magnetic,
                })
                .unwrap();
            assert_eq!(voice(&editor), narration);
            assert!(editor.undo());
            assert_eq!(voice(&editor), narration);
            assert!(editor.redo());
            assert_eq!(voice(&editor), narration);
        }
    }

    #[test]
    fn visual_drop_cannot_use_audio_lane_but_first_free_avoids_it() {
        let mut editor = fixture();
        let narration = voice(&editor);
        let before = editor.to_document(&settings());
        for command in [
            Command::AddClip {
                media_id: "image".into(),
                track_id: "T3".into(),
                start: 3.0,
                ripple: true,
            },
            Command::AddClipsInSequence {
                media_ids: vec!["image".into(), "video".into()],
                track_id: Some("T3".into()),
                start: 3.0,
                ripple: true,
            },
            Command::InsertMedia {
                media_id: "image".into(),
                track_id: "T3".into(),
                tracks: vec!["T3".into()],
                locked_tracks: vec![],
                time: 3.0,
                overwrite: false,
                linked_audio: false,
            },
        ] {
            assert!(editor.apply(command).is_err());
            assert_eq!(editor.to_document(&settings()), before);
        }
        let inserted = editor
            .apply(Command::AddClipAtFirstFree {
                media_id: "image".into(),
                start: 30.0,
            })
            .unwrap()
            .created_id
            .unwrap();
        assert_ne!(
            editor.project().active().clip(&inserted).unwrap().track_id,
            "T3"
        );
        assert_eq!(voice(&editor), narration);
    }

    #[test]
    fn visual_batch_ripple_only_retimes_its_own_track() {
        let mut editor = fixture();
        let narration = voice(&editor);
        editor
            .apply(Command::AddClipsInSequence {
                media_ids: vec!["image".into(), "video".into()],
                track_id: Some("T1".into()),
                start: 10.0,
                ripple: true,
            })
            .unwrap();
        assert_eq!(voice(&editor), narration);
        assert_eq!(
            editor
                .project()
                .active()
                .clips
                .iter()
                .filter(|c| c.kind == ClipKind::Audio)
                .count(),
            1
        );
        let saved = editor.to_document(&settings());
        assert_eq!(voice(&Editor::from_document(&saved).unwrap()), narration);
        assert!(editor.undo());
        assert_eq!(voice(&editor), narration);
        assert!(editor.redo());
        assert_eq!(voice(&editor), narration);
    }
}

#[cfg(test)]
mod caption_preset_settings_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn can_apply_before_captions_and_roundtrip_through_undo_redo() {
        let mut editor = crate::Editor::new();
        let settings = json!({
            "version": 1, "presetId": "cuda-caption.preset-2-yellow-bar",
            "generateOnGpu": true, "sourceClipId": null,
            "style": {"fontFamily": "Inter", "fontWeight": 900,
                      "color": "#000000", "background": "#ffff00"},
            "position": {"anchor": "bottom-center", "offsetX": 0.0,
                         "offsetY": 0.35, "safeMargin": 0.08}
        });
        editor
            .apply(Command::SetCaptionPresetSettings {
                settings: settings.clone(),
            })
            .unwrap();
        assert!(editor.project().active().clips.is_empty());
        assert_eq!(editor.project().extra.get("captionPreset"), Some(&settings));
        assert!(editor.undo());
        assert!(!editor.project().extra.contains_key("captionPreset"));
        assert!(editor.redo());
        let doc = crate::to_document(
            &crate::DocumentSettings {
                name: "Caption metadata".into(),
                width: 1920,
                height: 1080,
                rate_num: 30,
                rate_den: 1,
            },
            editor.project(),
        );
        let reopened = crate::Editor::from_document(&doc).unwrap();
        assert_eq!(
            reopened.project().extra.get("captionPreset"),
            Some(&settings)
        );
        assert!(reopened.project().active().clips.is_empty());
    }

    #[test]
    fn native_gpu_caption_requests_preserve_worker_style_and_reopen() {
        let mut project = crate::model::Project::new();
        project.active_mut().clips.push(Arc::new(Clip::blank(
            "voice1",
            "T1",
            ClipKind::Audio,
            "Narration",
            0.0,
            4.0,
        )));
        let mut mint = IdMint::default();
        mint.adopt_project(&project);
        let request = json!({
            "version": 1, "sourceClipId": "voice1",
            "model": "small", "wordTimestamps": true,
            "renderAfter": true, "preset": "cuda-caption.preset-2-yellow-bar",
            "style": {"fontFamily": "Inter", "fontWeight": 900,
                      "color": "#000000", "background": "#ffff00",
                      "backgroundRadius": 0.012, "maxWidth": 0.88},
            "position": {"x": 0.5, "y": 0.85}
        });
        super::apply(
            &mut project,
            &mut mint,
            Command::SetGpuCaptionRequest {
                request: Some(request.clone()),
            },
        )
        .unwrap();
        assert_eq!(project.extra.get("gpuCaptionRequest"), Some(&request));
        assert_eq!(
            project
                .active()
                .clips
                .iter()
                .filter(|clip| clip.kind == ClipKind::Text)
                .count(),
            0
        );
        let document = crate::to_document(
            &crate::DocumentSettings {
                name: "Native caption request".into(),
                width: 1920,
                height: 1080,
                rate_num: 30,
                rate_den: 1,
            },
            &project,
        );
        let reopened = crate::Editor::from_document(&document).unwrap();
        assert_eq!(
            reopened.project().extra.get("gpuCaptionRequest"),
            Some(&request)
        );
        let bad = json!({ "version": 1, "sourceClipId": "voice1",
            "model": "small", "wordTimestamps": true, "preset": "cuda-caption.fake" });
        assert!(
            super::apply(
                &mut project,
                &mut mint,
                Command::SetGpuCaptionRequest { request: Some(bad) }
            )
            .is_err()
        );
        assert_eq!(project.extra.get("gpuCaptionRequest"), Some(&request));
    }

    #[test]
    fn write_native_caption_requests_for_worker_zip_integration() {
        let Ok(directory) = std::env::var("CONCAT_CAPTION_FIXTURE_DIR") else {
            return;
        };
        let path = std::path::Path::new(&directory);
        std::fs::create_dir_all(path).unwrap();
        for name in [
            "classic-subtitle",
            "bold-highlight",
            "cinematic-title",
            "minimal-clean",
            "news-alert",
            "modern-accent",
            "karaoke-highlight",
            "preset-1-purple-word",
            "preset-2-yellow-bar",
        ] {
            let mut project = crate::model::Project::new();
            project.active_mut().clips.push(Arc::new(Clip::blank(
                "voice1",
                "T1",
                ClipKind::Audio,
                "Narration",
                0.0,
                2.0,
            )));
            let mut mint = IdMint::default();
            mint.adopt_project(&project);
            let preset = format!("cuda-caption.{name}");
            let settings = json!({"version": 1, "presetId": preset,
                "generateOnGpu": true, "sourceClipId": "voice1",
                "style": {"fontFamily": "Inter", "color": "#123456"},
                "position": {"anchor": "bottom-center", "offsetX": 0.0,
                    "offsetY": 0.35, "safeMargin": 0.08}});
            super::apply(
                &mut project,
                &mut mint,
                Command::SetCaptionPresetSettings { settings },
            )
            .unwrap();
            let request = json!({"version": 1, "sourceClipId": "voice1",
                "model": "small", "wordTimestamps": true, "renderAfter": true,
                "preset": preset, "style": {"fontFamily": "Inter", "color": "#123456"},
                "position": {"x": 0.5, "y": 0.85}});
            super::apply(
                &mut project,
                &mut mint,
                Command::SetGpuCaptionRequest {
                    request: Some(request.clone()),
                },
            )
            .unwrap();
            let document = crate::to_document(
                &crate::DocumentSettings {
                    name: name.into(),
                    width: 1920,
                    height: 1080,
                    rate_num: 30,
                    rate_den: 1,
                },
                &project,
            );
            let reopened = crate::Editor::from_document(&document).unwrap();
            assert_eq!(
                reopened.project().extra.get("gpuCaptionRequest"),
                Some(&request)
            );
            std::fs::write(
                path.join(format!("{name}.json")),
                serde_json::to_vec_pretty(&document).unwrap(),
            )
            .unwrap();
        }
    }

    #[test]
    fn sample_words_are_refused_in_project_settings() {
        let mut project = crate::model::Project::new();
        let settings = json!({
            "version": 1, "presetId": "cuda-caption.preset-2-yellow-bar",
            "generateOnGpu": true, "style": {"content": "Sample caption preview"},
            "position": {"anchor": "bottom-center", "offsetY": 0.35}
        });
        assert!(
            super::apply(
                &mut project,
                &mut IdMint::default(),
                Command::SetCaptionPresetSettings { settings }
            )
            .is_err()
        );
        assert!(!project.extra.contains_key("captionPreset"));
    }
}
