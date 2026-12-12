// SPDX-License-Identifier: AGPL-3.0-or-later
//! C Builder's declarative timeline-input contract and resolver.
//!
//! This module validates V2 scene/timeline JSON and resolves its clip
//! placements into the existing SupportingPlacement boundary. It does not
//! change the native timeline generator or silently accept unsupported
//! render-time operations.
use crate::c_builder::Asset;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path};

pub const INPUT_SCHEMA: &str = "concat.cbuilder.timeline-input";
pub const INPUT_VERSION: u64 = 2;
const MAX_CLIPS: usize = 500;
const MAX_SECONDS: f64 = 86_400.0;

#[derive(Clone, Debug)]
pub struct ResolvedSupportingClip {
    pub asset: Asset,
    pub media_filename: String,
    pub source_start_us: u64,
    pub source_end_us: u64,
    pub anchor_us: u64,
    /// Stable ordering key used when multiple clips share one narration anchor.
    pub order: usize,
}

pub fn is_v2(value: &Value) -> bool {
    value.get("schema").and_then(Value::as_str) == Some(INPUT_SCHEMA)
        || value.get("version").and_then(Value::as_u64) == Some(INPUT_VERSION)
}

pub fn transcript_rows(value: &Value) -> Option<&Vec<Value>> {
    value.get("segments").and_then(Value::as_array)
        .or_else(|| value.get("cues").and_then(Value::as_array))
        .or_else(|| value.get("sourceSegments").and_then(Value::as_array))
        .or_else(|| value.get("narration").and_then(|v| v.get("segments")).and_then(Value::as_array))
        .or_else(|| value.get("transcript").and_then(|v| v.get("segments")).and_then(Value::as_array))
        .or_else(|| value.as_array())
}

fn word_rows(value: &Value) -> Option<&Vec<Value>> {
    value.get("words").and_then(Value::as_array)
        .or_else(|| value.get("narration").and_then(|v| v.get("words")).and_then(Value::as_array))
        .or_else(|| value.get("transcript").and_then(|v| v.get("words")).and_then(Value::as_array))
}

/// Flatten a V2 nested narration object for the existing transcript consumers.
/// The original JSON is never modified or rewritten.
pub fn transcript_payload(value: &Value) -> Value {
    if value.get("segments").is_some() || value.get("cues").is_some()
        || value.get("sourceSegments").is_some() || value.as_array().is_some() {
        return value.clone();
    }
    let Some(rows) = transcript_rows(value) else { return value.clone(); };
    let mut normalized = serde_json::Map::new();
    normalized.insert("segments".into(), Value::Array(rows.clone()));
    if let Some(words) = word_rows(value).filter(|words| !words.is_empty()) {
        normalized.insert("words".into(), Value::Array(words.clone()));
    }
    for key in ["title", "topic", "subject", "description", "language"] {
        if let Some(item) = value.get("narration").and_then(|v| v.get(key))
            .or_else(|| value.get(key)) {
            normalized.insert(key.into(), item.clone());
        }
    }
    Value::Object(normalized)
}

fn finite_number(value: &Value, key: &str, context: &str) -> Result<f64, String> {
    value.get(key).and_then(Value::as_f64).filter(|n| n.is_finite())
        .ok_or_else(|| format!("{context}.{key} must be a finite number"))
}

fn optional_number(value: &Value, key: &str, default: f64, context: &str) -> Result<f64, String> {
    match value.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(raw) => raw.as_f64().filter(|n| n.is_finite())
            .ok_or_else(|| format!("{context}.{key} must be a finite number")),
    }
}

fn optional_usize(value: &Value, key: &str, default: usize, context: &str) -> Result<usize, String> {
    match value.get(key) {
        None => Ok(default),
        Some(raw) => raw.as_u64().and_then(|n| usize::try_from(n).ok())
            .ok_or_else(|| format!("{context}.{key} must be a non-negative integer")),
    }
}

fn required_string<'a>(value: &'a Value, key: &str, context: &str) -> Result<&'a str, String> {
    value.get(key).and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| format!("{context}.{key} is required"))
}

fn reject_unknown(value: &Value, allowed: &[&str], context: &str) -> Result<(), String> {
    let object = value.as_object().ok_or_else(|| format!("{context} must be an object"))?;
    if let Some(key) = object.keys().find(|key| !allowed.contains(&key.as_str())) {
        return Err(format!("{context} contains unsupported field {key}"));
    }
    Ok(())
}

fn time_value(value: &Value, edge: &str) -> Option<f64> {
    let seconds_key = format!("{edge}Seconds");
    let millis_key = format!("{edge}Ms");
    value.get(&seconds_key).and_then(Value::as_f64)
        .or_else(|| value.get(edge).and_then(Value::as_f64))
        .or_else(|| value.get(&millis_key).and_then(Value::as_f64).map(|n| n / 1000.0))
        .filter(|n| n.is_finite())
}

fn segment_id(row: &Value) -> Option<&str> {
    row.get("id").or_else(|| row.get("segmentId")).and_then(Value::as_str)
}

fn safe_relative_media_path(name: &str) -> bool {
    if name.trim() != name || name.is_empty() || name.starts_with('/')
        || name.contains(['\\', ':']) {
        return false;
    }
    Path::new(name).components().all(|part| matches!(part, Component::Normal(_)))
}

fn media_asset<'a>(
    name: &str,
    folder: &Path,
    assets: &'a [Asset],
) -> Result<&'a Asset, String> {
    let matches = assets.iter().filter(|asset| {
        Path::new(&asset.path).strip_prefix(folder).ok().is_some_and(|relative| {
            relative.to_string_lossy().replace('\\', "/").eq_ignore_ascii_case(name)
        })
    }).collect::<Vec<_>>();
    if matches.len() != 1 {
        return Err(format!("Supporting media missing or ambiguous: {name}"));
    }
    Ok(matches[0])
}

fn word_at<'a>(words: &'a [Value], index: usize) -> Option<&'a Value> {
    words.iter().enumerate().find_map(|(position, word)| {
        let declared = word.get("index").and_then(Value::as_u64)
            .and_then(|n| usize::try_from(n).ok()).unwrap_or(position);
        (declared == index).then_some(word)
    })
}

fn placement_anchor(
    placement: &Value,
    segments: &[Value],
    words: Option<&[Value]>,
    duration: f64,
    clip_id: &str,
) -> Result<f64, String> {
    let kind = required_string(placement, "type", "clip.placement")?;
    let anchor = match kind {
        "at_time" => placement.get("timeSeconds").or_else(|| placement.get("anchorSeconds"))
            .and_then(Value::as_f64).filter(|n| n.is_finite())
            .ok_or_else(|| format!("Clip {clip_id}: at_time requires timeSeconds"))?,
        "after_segment" | "before_segment" => {
            let index = if let Some(id) = placement.get("segmentId").and_then(Value::as_str) {
                segments.iter().position(|row| segment_id(row) == Some(id))
                    .ok_or_else(|| format!("Clip {clip_id}: unknown segmentId {id}"))?
            } else {
                let index = placement.get("segmentIndex").and_then(Value::as_u64)
                    .and_then(|n| usize::try_from(n).ok())
                    .ok_or_else(|| format!("Clip {clip_id}: placement requires segmentId or zero-based segmentIndex"))?;
                if index >= segments.len() {
                    return Err(format!("Clip {clip_id}: segmentIndex is out of range"));
                }
                index
            };
            let edge = if kind == "after_segment" { "end" } else { "start" };
            time_value(&segments[index], edge)
                .ok_or_else(|| format!("Clip {clip_id}: referenced segment has no valid {edge} time"))?
        }
        "after_word" | "before_word" => {
            let index = placement.get("wordIndex").or_else(||placement.get("afterWordIndex")).and_then(Value::as_u64)
                .and_then(|n| usize::try_from(n).ok())
                .ok_or_else(|| format!("Clip {clip_id}: {kind} requires a zero-based wordIndex"))?;
            let words = words.ok_or_else(|| format!("Clip {clip_id}: word-level placement requires narration.words"))?;
            let word = word_at(words, index)
                .ok_or_else(|| format!("Clip {clip_id}: wordIndex {index} is out of range"))?;
            let edge = if kind == "after_word" { "end" } else { "start" };
            time_value(word, edge)
                .ok_or_else(|| format!("Clip {clip_id}: referenced word has no valid {edge} time"))?
        }
        _ => return Err(format!("Clip {clip_id}: unsupported placement type {kind}")),
    };
    if !anchor.is_finite() || anchor < 0.0 || anchor > duration + 0.001 {
        return Err(format!("Clip {clip_id}: placement anchor is outside narration duration"));
    }
    if let Some(explicit) = placement.get("anchorSeconds").and_then(Value::as_f64) {
        if !explicit.is_finite() || (explicit - anchor).abs() > 0.05 {
            return Err(format!("Clip {clip_id}: anchorSeconds conflicts with the referenced timeline position"));
        }
    }
    Ok(anchor.min(duration))
}

fn validate_neutral_clip_features(clip: &Value, clip_id: &str) -> Result<(), String> {
    let speed = optional_number(clip, "speed", 1.0, &format!("clip {clip_id}"))?;
    if (speed - 1.0).abs() > 0.000_001 {
        return Err(format!("Clip {clip_id}: retiming is declared in the input contract but is not supported by the current C Builder timeline adapter; speed must be 1.0"));
    }
    if let Some(transform) = clip.get("transform") {
        if let Some(fit) = transform.get("fit").and_then(Value::as_str) {
            if fit != "native" && fit != "source" {
                return Err(format!("Clip {clip_id}: non-native fit/crop is not supported by the current C Builder timeline adapter"));
            }
        }
        if let Some(crop) = transform.get("crop").filter(|v| !v.is_null()) {
            let x = optional_number(crop, "x", 0.0, &format!("clip {clip_id}.transform.crop"))?;
            let y = optional_number(crop, "y", 0.0, &format!("clip {clip_id}.transform.crop"))?;
            let width = optional_number(crop, "width", 1.0, &format!("clip {clip_id}.transform.crop"))?;
            let height = optional_number(crop, "height", 1.0, &format!("clip {clip_id}.transform.crop"))?;
            if x.abs() > 0.000_001 || y.abs() > 0.000_001
                || (width - 1.0).abs() > 0.000_001 || (height - 1.0).abs() > 0.000_001 {
                return Err(format!("Clip {clip_id}: custom crop is not supported by the current C Builder timeline adapter"));
            }
        }
    }
    if let Some(animation) = clip.get("animation") {
        if animation.get("preset").and_then(Value::as_str).unwrap_or("none") != "none" {
            return Err(format!("Clip {clip_id}: animation is not supported by the current C Builder timeline adapter"));
        }
    }
    if let Some(transitions) = clip.get("transitions") {
        for edge in ["in", "out"] {
            if let Some(transition) = transitions.get(edge) {
                let kind = transition.get("type").and_then(Value::as_str).unwrap_or("cut");
                let seconds = optional_number(transition, "durationSeconds", 0.0, &format!("clip {clip_id}.transitions.{edge}"))?;
                if kind != "cut" || seconds.abs() > 0.000_001 {
                    return Err(format!("Clip {clip_id}: non-cut transitions are not supported by the current C Builder timeline adapter"));
                }
            }
        }
    }
    if let Some(audio) = clip.get("audio") {
        let mode = audio.get("mode").and_then(Value::as_str).unwrap_or("source");
        let volume = optional_number(audio, "volume", 1.0, &format!("clip {clip_id}.audio"))?;
        let fade_in = optional_number(audio, "fadeInSeconds", 0.0, &format!("clip {clip_id}.audio"))?;
        let fade_out = optional_number(audio, "fadeOutSeconds", 0.0, &format!("clip {clip_id}.audio"))?;
        if mode != "source" || (volume - 1.0).abs() > 0.000_001
            || fade_in.abs() > 0.000_001 || fade_out.abs() > 0.000_001 {
            return Err(format!("Clip {clip_id}: custom source-audio controls are not supported by the current C Builder timeline adapter"));
        }
    }
    Ok(())
}

/// Resolve a V2 document into the existing supporting-clip placement boundary.
/// The native shot planner, assembler and project writer remain unchanged.
pub fn resolve_v2(
    value: &Value,
    narration_duration: f64,
    folder: Option<&Path>,
    assets: &[Asset],
) -> Result<Vec<ResolvedSupportingClip>, String> {
    let (Some(folder),Some(media_rows),Some(clip_rows),Some(scene_rows))=(
        folder,
        value.get("media").and_then(Value::as_array),
        value.get("clips").and_then(Value::as_array),
        value.get("scenes").and_then(Value::as_array),
    ) else {
        return resolve_v2_unfiltered(value,narration_duration,folder,assets);
    };
    if !folder.is_dir() {
        return resolve_v2_unfiltered(value,narration_duration,Some(folder),assets);
    }
    let archive_root=crate::c_builder_used::supporting_archive_root(folder);
    let archived=crate::c_builder_used::archived_sources(&archive_root)?;
    let mut archived_ids=BTreeSet::new();
    for row in media_rows {
        let (Some(id),Some(filename))=(row.get("id").and_then(Value::as_str),row.get("file").and_then(Value::as_str)) else {
            return resolve_v2_unfiltered(value,narration_duration,Some(folder),assets);
        };
        if !safe_relative_media_path(filename) {
            return resolve_v2_unfiltered(value,narration_duration,Some(folder),assets);
        }
        if crate::c_builder_used::archived_source_matches(&archived,&folder.join(filename)) {
            archived_ids.insert(id.to_owned());
        }
    }
    if archived_ids.is_empty() {
        return resolve_v2_unfiltered(value,narration_duration,Some(folder),assets);
    }
    let mut filtered=value.clone();
    filtered["media"]=Value::Array(media_rows.iter().filter(|row|
        row.get("id").and_then(Value::as_str).is_none_or(|id|!archived_ids.contains(id))
    ).cloned().collect());
    let active_clips=clip_rows.iter().filter(|clip|
        clip.get("mediaId").and_then(Value::as_str).is_none_or(|id|!archived_ids.contains(id))
    ).cloned().collect::<Vec<_>>();
    let active_clip_ids=active_clips.iter().filter_map(|clip|clip.get("id").and_then(Value::as_str).map(str::to_owned))
        .collect::<BTreeSet<_>>();
    filtered["clips"]=Value::Array(active_clips);
    filtered["scenes"]=Value::Array(scene_rows.iter().map(|scene|{
        let mut scene=scene.clone();
        if let Some(ids)=scene.get_mut("clipIds").and_then(Value::as_array_mut){
            ids.retain(|id|id.as_str().is_some_and(|id|active_clip_ids.contains(id)));
        }
        scene
    }).collect());
    resolve_v2_unfiltered(&filtered,narration_duration,Some(folder),assets)
}

fn resolve_v2_unfiltered(
    value: &Value,
    narration_duration: f64,
    folder: Option<&Path>,
    assets: &[Asset],
) -> Result<Vec<ResolvedSupportingClip>, String> {
    if !narration_duration.is_finite() || narration_duration <= 0.0 || narration_duration > MAX_SECONDS {
        return Err("Narration duration is outside the supported range".into());
    }
    if value.get("schema").and_then(Value::as_str) != Some(INPUT_SCHEMA)
        || value.get("version").and_then(Value::as_u64) != Some(INPUT_VERSION) {
        return Err("Unsupported C Builder input schema or version".into());
    }
    let validation = value.get("validation").cloned().ok_or("V2 input is missing validation settings")?;
    let strict = validation.get("strict").and_then(Value::as_bool).unwrap_or(true);
    if strict {
        reject_unknown(value, &["schema","version","project","narration","media","scenes","timeline","clips","constraints","validation"], "root")?;
        reject_unknown(&validation, &["strict","checkMediaFiles"], "validation")?;
    }
    let project = value.get("project").ok_or("V2 input is missing project metadata")?;
    if strict { reject_unknown(project, &["id","name"], "project")?; }
    required_string(project, "id", "project")?;
    required_string(project, "name", "project")?;

    let narration = value.get("narration").ok_or("V2 input is missing narration")?;
    if strict { reject_unknown(narration, &["durationSeconds","segments","words","title","topic","subject","description","language"], "narration")?; }
    let declared = finite_number(narration, "durationSeconds", "narration")?;
    if (declared - narration_duration).abs() > 0.05 {
        return Err("Input narration.durationSeconds does not match the selected audio duration".into());
    }
    let segments = transcript_rows(value).ok_or("V2 narration requires timestamped narration.segments")?;
    if segments.is_empty() || segments.len() > 100_000 {
        return Err("V2 narration has an invalid segment count".into());
    }
    let mut segment_ids = BTreeSet::new();
    let mut previous_start = 0.0_f64;
    for (index, segment) in segments.iter().enumerate() {
        let id = segment_id(segment).ok_or_else(|| format!("Narration segment {index} requires a stable id"))?;
        if !segment_ids.insert(id.to_owned()) {
            return Err(format!("Duplicate narration segment id: {id}"));
        }
        let start = time_value(segment, "start").ok_or_else(|| format!("Narration segment {id} has no start time"))?;
        let end = time_value(segment, "end").ok_or_else(|| format!("Narration segment {id} has no end time"))?;
        let text = segment.get("text").or_else(|| segment.get("caption")).or_else(|| segment.get("content"))
            .and_then(Value::as_str).filter(|text| !text.trim().is_empty());
        if start < previous_start || end <= start || end > narration_duration + 0.001 || text.is_none() {
            return Err(format!("Narration segment {id} has invalid timestamps or missing text"));
        }
        previous_start = start;
    }

    let timeline = value.get("timeline").ok_or("V2 input is missing timeline")?;
    if strict { reject_unknown(timeline, &["timebase","durationSeconds","frameRate","width","height","tracks"], "timeline")?; }
    if let Some(rate) = timeline.get("frameRate").and_then(Value::as_f64) {
        if !rate.is_finite() || !(1.0..=240.0).contains(&rate) {
            return Err("timeline.frameRate must be between 1 and 240".into());
        }
    }
    for key in ["width","height"] {
        if let Some(size) = timeline.get(key) {
            match size.as_u64() {
                Some(n) if n > 0 && n <= 32_768 => {},
                _ => return Err(format!("timeline.{key} must be a positive integer no greater than 32768")),
            }
        }
    }
    if required_string(timeline, "timebase", "timeline")? != "seconds" {
        return Err("timeline.timebase must be seconds".into());
    }
    let declared_timeline_duration = finite_number(timeline, "durationSeconds", "timeline")?;
    if (declared_timeline_duration - narration_duration).abs() > 0.05 {
        return Err("timeline.durationSeconds must match the selected narration duration".into());
    }
    let tracks = timeline.get("tracks").and_then(Value::as_array)
        .ok_or("timeline.tracks must be an array")?;
    if tracks.len() != 1 {
        return Err("The current C Builder timeline adapter supports exactly one video track for supporting clips".into());
    }
    let track = &tracks[0];
    if strict { reject_unknown(track, &["id","kind","order"], "timeline.tracks[0]")?; }
    let track_id = required_string(track, "id", "timeline.tracks[0]")?.to_owned();
    if required_string(track, "kind", "timeline.tracks[0]")? != "video" {
        return Err("The supporting-clip track must have kind video".into());
    }

    let constraints = value.get("constraints").cloned().ok_or("V2 input is missing constraints")?;
    if strict { reject_unknown(&constraints, &["maxClips","clipDuration","mediaReuse","allowOverlaps"], "constraints")?; }
    let max_clips = optional_usize(&constraints, "maxClips", MAX_CLIPS, "constraints")?;
    if max_clips == 0 || max_clips > MAX_CLIPS {
        return Err("constraints.maxClips must be between 1 and 500".into());
    }
    let clip_duration = constraints.get("clipDuration").cloned().unwrap_or_else(|| serde_json::json!({}));
    if strict { reject_unknown(&clip_duration, &["minSeconds","maxSeconds"], "constraints.clipDuration")?; }
    let min_clip = optional_number(&clip_duration, "minSeconds", 0.1, "constraints.clipDuration")?;
    let max_clip = optional_number(&clip_duration, "maxSeconds", 120.0, "constraints.clipDuration")?;
    if min_clip <= 0.0 || max_clip < min_clip || max_clip > MAX_SECONDS {
        return Err("constraints.clipDuration has invalid minimum or maximum".into());
    }
    if constraints.get("allowOverlaps").and_then(Value::as_bool).unwrap_or(false) {
        return Err("The current C Builder timeline adapter does not support overlapping supporting clips".into());
    }
    let reuse = constraints.get("mediaReuse").cloned().unwrap_or_else(|| serde_json::json!({}));
    if strict { reject_unknown(&reuse, &["defaultMaxUses"], "constraints.mediaReuse")?; }
    let default_max_uses = optional_usize(&reuse, "defaultMaxUses", 1, "constraints.mediaReuse")?;
    if default_max_uses == 0 || default_max_uses > MAX_CLIPS {
        return Err("constraints.mediaReuse.defaultMaxUses must be between 1 and 500".into());
    }
    if validation.get("checkMediaFiles").and_then(Value::as_bool) == Some(false) {
        return Err("C Builder requires validation.checkMediaFiles=true so media references can be verified".into());
    }

    let media_rows = value.get("media").and_then(Value::as_array)
        .ok_or("V2 input requires a media array")?;
    let folder = if value.get("clips").and_then(Value::as_array).is_some_and(|rows| !rows.is_empty()) {
        Some(folder.ok_or("Supporting clips folder for this project was not found")?)
    } else { folder };
    let mut media = BTreeMap::<String, (String, Asset, usize)>::new();
    let mut media_files = BTreeSet::new();
    for (index, row) in media_rows.iter().enumerate() {
        if strict { reject_unknown(row, &["id","file","kind","durationSeconds","maxUses","hasAudio"], &format!("media[{index}]"))?; }
        let id = required_string(row, "id", &format!("media[{index}]"))?.to_owned();
        let filename = required_string(row, "file", &format!("media[{index}]"))?.to_owned();
        if !safe_relative_media_path(&filename) {
            return Err(format!("Media {id} has an unsafe relative file path"));
        }
        let root = folder.ok_or("Supporting clips folder for this project was not found")?;
        if !media_files.insert(filename.to_lowercase()) {
            return Err(format!("Media file {filename} is declared more than once under different IDs"));
        }
        let asset = media_asset(&filename, root, assets)?.clone();
        let kind = required_string(row, "kind", &format!("media {id}"))?;
        if kind != asset.kind {
            return Err(format!("Media {id} kind does not match scanned file {filename}"));
        }
        if let Some(has_audio) = row.get("hasAudio").and_then(Value::as_bool) {
            if has_audio != asset.has_audio {
                return Err(format!("Media {id} hasAudio does not match scanned media {filename}"));
            }
        }
        if let Some(declared) = row.get("durationSeconds").and_then(Value::as_f64) {
            if !declared.is_finite() || declared <= 0.0
                || asset.duration.is_some_and(|actual| (actual - declared).abs() > 0.05) {
                return Err(format!("Media {id} durationSeconds does not match scanned media {filename}"));
            }
        }
        let max_uses = optional_usize(row, "maxUses", default_max_uses, &format!("media {id}"))?;
        if max_uses == 0 || max_uses > MAX_CLIPS {
            return Err(format!("Media {id} maxUses must be between 1 and 500"));
        }
        if media.insert(id.clone(), (filename, asset, max_uses)).is_some() {
            return Err(format!("Duplicate media id: {id}"));
        }
    }

    let scene_rows = value.get("scenes").and_then(Value::as_array)
        .ok_or("V2 input requires a scenes array")?;
    if scene_rows.is_empty() || scene_rows.len() > MAX_CLIPS {
        return Err("V2 input has an invalid scene count".into());
    }
    let mut scenes = BTreeMap::<String, (f64, f64, Vec<String>, usize)>::new();
    let mut scene_orders = BTreeSet::new();
    let mut scene_membership = BTreeMap::<String, String>::new();
    let mut ordered_scenes = Vec::new();
    for (index, scene) in scene_rows.iter().enumerate() {
        if strict { reject_unknown(scene, &["id","name","order","startSeconds","endSeconds","clipIds"], &format!("scenes[{index}]"))?; }
        let id = required_string(scene, "id", &format!("scenes[{index}]"))?.to_owned();
        let order = optional_usize(scene, "order", index + 1, &format!("scene {id}"))?;
        if order == 0 || !scene_orders.insert(order) {
            return Err(format!("Scene {id} has a duplicate or invalid order"));
        }
        let start = finite_number(scene, "startSeconds", &format!("scene {id}"))?;
        let end = finite_number(scene, "endSeconds", &format!("scene {id}"))?;
        if start < 0.0 || end <= start || end > narration_duration + 0.001 {
            return Err(format!("Scene {id} has an invalid narration range"));
        }
        let clip_ids = scene.get("clipIds").and_then(Value::as_array)
            .ok_or_else(|| format!("Scene {id} requires clipIds"))?
            .iter().map(|item| item.as_str().filter(|s| !s.trim().is_empty())
                .map(str::to_owned).ok_or_else(|| format!("Scene {id} contains an invalid clip id")))
            .collect::<Result<Vec<_>, _>>()?;
        for clip_id in &clip_ids {
            if scene_membership.insert(clip_id.clone(), id.clone()).is_some() {
                return Err(format!("Clip {clip_id} is assigned to more than one scene"));
            }
        }
        if scenes.insert(id.clone(), (start, end, clip_ids, order)).is_some() {
            return Err(format!("Duplicate scene id: {id}"));
        }
        ordered_scenes.push((order, start, end, id));
    }
    ordered_scenes.sort_by_key(|row| row.0);
    let mut previous_scene_end = 0.0;
    for (_, start, end, id) in &ordered_scenes {
        if *start < previous_scene_end - 0.001 {
            return Err(format!("Scene {id} overlaps an earlier scene"));
        }
        previous_scene_end = *end;
    }

    let clip_rows = value.get("clips").and_then(Value::as_array)
        .ok_or("V2 input requires a clips array")?;
    if clip_rows.len() > max_clips {
        return Err(format!("Input contains {} clips; constraints.maxClips allows {max_clips}", clip_rows.len()));
    }
    let words = word_rows(value).map(Vec::as_slice);
    let mut clip_ids = BTreeSet::new();
    let mut clip_orders = BTreeMap::<String, BTreeSet<usize>>::new();
    let mut clip_order_by_id = BTreeMap::<String, BTreeMap<String, usize>>::new();
    let mut media_uses = BTreeMap::<String, usize>::new();
    let mut resolved = Vec::with_capacity(clip_rows.len());

    for (index, clip) in clip_rows.iter().enumerate() {
        if strict { reject_unknown(clip, &["id","sceneId","trackId","mediaId","order","role","placement","source","durationSeconds","speed","transform","animation","transitions","audio","provenance","reason","originalDialogue"], &format!("clips[{index}]"))?; }
        let clip_id = required_string(clip, "id", &format!("clips[{index}]"))?.to_owned();
        if !clip_ids.insert(clip_id.clone()) {
            return Err(format!("Duplicate clip id: {clip_id}"));
        }
        if clip.get("role").and_then(Value::as_str).is_some_and(|role| role != "supporting") {
            return Err(format!("Clip {clip_id}: only role=supporting is accepted by the current C Builder input adapter"));
        }
        let scene_id = required_string(clip, "sceneId", &format!("clip {clip_id}"))?;
        let (scene_start, scene_end, declared_clip_ids, scene_order) = scenes.get(scene_id)
            .ok_or_else(|| format!("Clip {clip_id} references unknown scene {scene_id}"))?;
        if scene_membership.get(&clip_id).map(String::as_str) != Some(scene_id)
            || !declared_clip_ids.iter().any(|id| id == &clip_id) {
            return Err(format!("Clip {clip_id} sceneId does not match scenes[].clipIds"));
        }
        let order = optional_usize(clip, "order", index + 1, &format!("clip {clip_id}"))?;
        if order == 0 || order > MAX_CLIPS
            || !clip_orders.entry(scene_id.to_owned()).or_default().insert(order) {
            return Err(format!("Clip {clip_id} has a duplicate or invalid order within scene {scene_id}"));
        }
        clip_order_by_id.entry(scene_id.to_owned()).or_default().insert(clip_id.clone(), order);
        let declared_track = required_string(clip, "trackId", &format!("clip {clip_id}"))?;
        if declared_track != track_id {
            return Err(format!("Clip {clip_id} references unsupported or unknown track {declared_track}"));
        }
        let media_id = required_string(clip, "mediaId", &format!("clip {clip_id}"))?;
        let (filename, asset, max_uses) = media.get(media_id)
            .ok_or_else(|| format!("Clip {clip_id} references unknown media id {media_id}"))?;
        let uses = media_uses.entry(media_id.to_owned()).or_default();
        *uses += 1;
        if *uses > *max_uses {
            return Err(format!("Media {media_id} is reused {uses} times; its maxUses is {max_uses}"));
        }

        let source = clip.get("source").ok_or_else(|| format!("Clip {clip_id} requires source in/out points"))?;
        if strict { reject_unknown(source, &["inSeconds","outSeconds","basis"], &format!("clip {clip_id}.source"))?; }
        let source_start = finite_number(source, "inSeconds", &format!("clip {clip_id}.source"))?;
        let source_end = finite_number(source, "outSeconds", &format!("clip {clip_id}.source"))?;
        let basis = source.get("basis").and_then(Value::as_str).unwrap_or("local_media_file");
        if basis != "local_media_file" && basis != "local_extracted_media_file" {
            return Err(format!("Clip {clip_id}: source range must refer to the local media file, not the original source video"));
        }
        if source_start < 0.0 || source_end <= source_start {
            return Err(format!("Clip {clip_id} has an invalid source range"));
        }
        if asset.kind == "video" {
            let source_duration = asset.duration.filter(|n| n.is_finite() && *n > 0.0)
                .ok_or_else(|| format!("Source duration unavailable for {filename}"))?;
            if source_end > source_duration + 0.001 {
                return Err(format!("Source end exceeds media duration: {filename}"));
            }
        } else if asset.kind == "image" {
            if source_start.abs() > 0.000_001 {
                return Err(format!("Still image source in-point must be zero: {filename}"));
            }
        } else {
            return Err(format!("Unsupported supporting media type: {filename}"));
        }
        let clip_duration = finite_number(clip, "durationSeconds", &format!("clip {clip_id}"))?;
        if clip_duration < min_clip || clip_duration > max_clip
            || (clip_duration - (source_end - source_start)).abs() > 0.001 {
            return Err(format!("Clip {clip_id} durationSeconds must match its local source range and the configured duration limits"));
        }
        validate_neutral_clip_features(clip, &clip_id)?;

        let placement = clip.get("placement").ok_or_else(|| format!("Clip {clip_id} requires a placement"))?;
        if strict { reject_unknown(placement, &["type","timeSeconds","anchorSeconds","segmentId","segmentIndex","wordIndex"], &format!("clip {clip_id}.placement"))?; }
        if strict {
            if let Some(transform) = clip.get("transform") {
                reject_unknown(transform, &["fit","crop"], &format!("clip {clip_id}.transform"))?;
                if let Some(crop) = transform.get("crop").filter(|v| !v.is_null()) {
                    reject_unknown(crop, &["x","y","width","height"], &format!("clip {clip_id}.transform.crop"))?;
                }
            }
            if let Some(animation) = clip.get("animation") {
                reject_unknown(animation, &["preset"], &format!("clip {clip_id}.animation"))?;
            }
            if let Some(transitions) = clip.get("transitions") {
                reject_unknown(transitions, &["in","out"], &format!("clip {clip_id}.transitions"))?;
                for edge in ["in","out"] {
                    if let Some(transition) = transitions.get(edge) {
                        reject_unknown(transition, &["type","durationSeconds"], &format!("clip {clip_id}.transitions.{edge}"))?;
                    }
                }
            }
            if let Some(audio) = clip.get("audio") {
                reject_unknown(audio, &["mode","volume","fadeInSeconds","fadeOutSeconds"], &format!("clip {clip_id}.audio"))?;
            }
            if let Some(provenance) = clip.get("provenance") {
                reject_unknown(provenance, &["sourceId","sourceTimestamp","originalSourceStartSeconds","originalSourceEndSeconds"], &format!("clip {clip_id}.provenance"))?;
                if provenance.get("originalSourceStartSeconds").is_some() || provenance.get("originalSourceEndSeconds").is_some() {
                    let start = finite_number(provenance, "originalSourceStartSeconds", &format!("clip {clip_id}.provenance"))?;
                    let end = finite_number(provenance, "originalSourceEndSeconds", &format!("clip {clip_id}.provenance"))?;
                    if start < 0.0 || end <= start { return Err(format!("Clip {clip_id} has an invalid original-source provenance range")); }
                }
            }
        }
        let anchor = placement_anchor(placement, segments, words, narration_duration, &clip_id)?;
        if anchor < *scene_start - 0.001 || anchor > *scene_end + 0.001 {
            return Err(format!("Clip {clip_id} placement falls outside scene {scene_id}"));
        }
        let global_order = scene_order.checked_mul(1000).and_then(|n| n.checked_add(order))
            .ok_or_else(|| format!("Clip {clip_id} ordering value overflow"))?;
        resolved.push(ResolvedSupportingClip {
            asset: asset.clone(),
            media_filename: filename.clone(),
            source_start_us: (source_start * 1_000_000.0).round() as u64,
            source_end_us: (source_end * 1_000_000.0).round() as u64,
            anchor_us: (anchor * 1_000_000.0).round() as u64,
            order: global_order,
        });
    }

    if scene_membership.len() != clip_ids.len()
        || scene_membership.keys().any(|id| !clip_ids.contains(id)) {
        return Err("Every scene clipIds entry must reference exactly one declared clip".into());
    }
    for (scene_id, (_, _, declared_ids, _)) in &scenes {
        let order_map = clip_order_by_id.get(scene_id);
        let mut ordered_ids = declared_ids.clone();
        ordered_ids.sort_by_key(|id| order_map.and_then(|map| map.get(id)).copied().unwrap_or(usize::MAX));
        if ordered_ids.as_slice() != declared_ids.as_slice() {
            return Err(format!("Scene {scene_id} clipIds order must match each clip's order field"));
        }
    }
    resolved.sort_by_key(|clip| (clip.anchor_us, clip.order));
    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn asset(folder: &Path, name: &str, duration: f64) -> Asset {
        Asset {
            path: folder.join(name).to_string_lossy().into_owned(),
            keyword: "supporting".into(),
            kind: "video".into(),
            size: 10,
            modified_ns: 1,
            duration: Some(duration),
            width: Some(1920),
            height: Some(1080),
            frame_rate: Some(30.0),
            frame_rate_fraction: Some("30/1".into()),
            video_codec: Some("h264".into()),
            audio_codec: Some("aac".into()),
            has_audio: true,
            used_count: 0,
        }
    }

    fn fixture() -> (Value, std::path::PathBuf, Vec<Asset>) {
        let folder = Path::new("/library/Supporting clips/story").to_path_buf();
        let assets = vec![asset(&folder, "S1C1.mp4", 8.0), asset(&folder, "S1C2.mp4", 5.0)];
        let value = json!({
            "schema": INPUT_SCHEMA,
            "version": 2,
            "project": {"id":"story-01","name":"Story"},
            "narration": {
                "durationSeconds": 12.0,
                "segments": [
                    {"id":"seg-01","start":0.0,"end":3.0,"text":"Opening words"},
                    {"id":"seg-02","start":3.0,"end":12.0,"text":"Closing words"}
                ],
                "words": [
                    {"index":0,"start":0.0,"end":0.5,"text":"Opening","segmentId":"seg-01"},
                    {"index":1,"start":0.5,"end":1.0,"text":"words","segmentId":"seg-01"}
                ]
            },
            "media": [
                {"id":"media-01","file":"S1C1.mp4","kind":"video","durationSeconds":8.0,"maxUses":1},
                {"id":"media-02","file":"S1C2.mp4","kind":"video","durationSeconds":5.0,"maxUses":1}
            ],
            "scenes": [
                {"id":"scene-01","name":"Opening","order":1,"startSeconds":0.0,"endSeconds":3.0,"clipIds":["clip-01"]},
                {"id":"scene-02","name":"Closing","order":2,"startSeconds":3.0,"endSeconds":12.0,"clipIds":["clip-02"]}
            ],
            "timeline": {
                "timebase":"seconds","durationSeconds":12.0,"frameRate":30,
                "tracks":[{"id":"video-support","kind":"video","order":1}]
            },
            "clips": [
                {"id":"clip-01","sceneId":"scene-01","trackId":"video-support","mediaId":"media-01","order":1,
                 "placement":{"type":"after_word","wordIndex":1},
                 "source":{"inSeconds":0.0,"outSeconds":6.0,"basis":"local_media_file"},
                 "durationSeconds":6.0,"speed":1.0},
                {"id":"clip-02","sceneId":"scene-02","trackId":"video-support","mediaId":"media-02","order":1,
                 "placement":{"type":"after_segment","segmentId":"seg-02"},
                 "source":{"inSeconds":0.0,"outSeconds":5.0,"basis":"local_media_file"},
                 "durationSeconds":5.0,"speed":1.0}
            ],
            "constraints":{"maxClips":500,"clipDuration":{"minSeconds":1.0,"maxSeconds":30.0},
                "mediaReuse":{"defaultMaxUses":1},"allowOverlaps":false},
            "validation":{"strict":true,"checkMediaFiles":true}
        });
        (value, folder, assets)
    }

    #[test]
    fn resolves_scene_order_and_word_level_anchors() {
        let (value, folder, assets) = fixture();
        let resolved = resolve_v2(&value, 12.0, Some(&folder), &assets).unwrap();
        assert_eq!(resolved.len(), 2);
        assert_eq!(resolved[0].anchor_us, 1_000_000);
        assert_eq!(resolved[1].anchor_us, 12_000_000);
    }

    #[test]
    fn rejects_source_ranges_that_exceed_extracted_media() {
        let (mut value, folder, assets) = fixture();
        value["clips"][0]["source"]["outSeconds"] = json!(9.0);
        value["clips"][0]["durationSeconds"] = json!(9.0);
        assert!(resolve_v2(&value, 12.0, Some(&folder), &assets)
            .unwrap_err().contains("Source end exceeds media duration"));
    }

    #[test]
    fn rejects_duplicate_scene_clip_membership_and_reuse_over_limit() {
        let (mut value, folder, assets) = fixture();
        value["scenes"][1]["clipIds"] = json!(["clip-02","clip-01"]);
        assert!(resolve_v2(&value, 12.0, Some(&folder), &assets).is_err());

        let (mut value, folder, assets) = fixture();
        value["clips"][1]["mediaId"] = json!("media-01");
        value["clips"][1]["source"]["outSeconds"] = json!(5.0);
        value["clips"][1]["durationSeconds"] = json!(5.0);
        assert!(resolve_v2(&value, 12.0, Some(&folder), &assets)
            .unwrap_err().contains("reused"));
    }

    #[test]
    fn rejects_non_neutral_render_controls_instead_of_ignoring_them() {
        let (mut value, folder, assets) = fixture();
        value["clips"][0]["speed"] = json!(1.5);
        assert!(resolve_v2(&value, 12.0, Some(&folder), &assets)
            .unwrap_err().contains("speed must be 1.0"));
    }

    #[test]
    fn normalizes_nested_v2_narration_for_existing_transcript_readers() {
        let (value, _, _) = fixture();
        let normalized = transcript_payload(&value);
        assert!(normalized.get("segments").and_then(Value::as_array).is_some());
        assert!(normalized.get("words").and_then(Value::as_array).is_some());
    }

    #[test]
    fn empty_word_array_falls_back_to_segment_timing() {
        let (mut value, _, _) = fixture();
        value["narration"]["words"] = json!([]);
        let normalized = transcript_payload(&value);
        assert!(normalized.get("words").is_none());
        assert!(normalized.get("segments").and_then(Value::as_array).is_some());
    }
}
