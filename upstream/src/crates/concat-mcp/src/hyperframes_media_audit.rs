// SPDX-License-Identifier: AGPL-3.0-or-later
//! Read-only metadata audit for documentary source-media selection.
use super::{
    active_timeline, invalid, project_color_space, project_dimensions, project_fps,
    project_object, project_view, production, string_arg, ApiError, Backend,
};
use serde_json::{json, Value};
use std::collections::HashMap;

pub(super) fn schema() -> Value {
    json!({
        "type":"object",
        "properties":{
            "path":{"type":"string","minLength":1,"maxLength":4096},
            "includeUnused":{"type":"boolean","default":true},
            "limit":{"type":"integer","minimum":1,"maximum":250,"default":100}
        },
        "required":["path"],
        "additionalProperties":false
    })
}

fn number(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64).filter(|number| number.is_finite())
}

fn normalized_path(value: &str) -> String {
    let normalized = value.trim().replace('\\', "/");
    let bytes = normalized.as_bytes();
    let windows_drive = bytes.get(1) == Some(&b':');
    let windows_unc = normalized.starts_with("//");
    if windows_drive || windows_unc { normalized.to_lowercase() } else { normalized }
}

fn asset_audit(
    media: &[Value],
    clips: &[Value],
    timeline_width: u32,
    timeline_height: u32,
    include_unused: bool,
    limit: usize,
) -> Value {
    let mut path_ids: HashMap<String, Vec<String>> = HashMap::new();
    let mut media_ids = std::collections::HashSet::new();
    for item in media {
        if let Some(id) = item.get("id").and_then(Value::as_str) {
            media_ids.insert(id.to_owned());
        }
        if let (Some(path), Some(id)) = (
            item.get("path").and_then(Value::as_str),
            item.get("id").and_then(Value::as_str),
        ) {
            path_ids.entry(normalized_path(path)).or_default().push(id.to_owned());
        }
    }

    let mut assets = Vec::new();
    let mut warnings = Vec::new();
    let mut used_count = 0usize;
    let mut unused_count = 0usize;
    let mut reused_count = 0usize;
    let mut low_resolution_count = 0usize;
    let mut aspect_mismatch_count = 0usize;
    let mut duplicate_path_asset_count = 0usize;

    for item in media {
        let id = item.get("id").and_then(Value::as_str).unwrap_or("");
        let name = item.get("name").and_then(Value::as_str).unwrap_or("Unnamed media");
        let kind = item.get("kind").and_then(Value::as_str).unwrap_or("unknown");
        let source_path = item.get("path").and_then(Value::as_str);
        let usage: Vec<&Value> = clips.iter().filter(|clip| {
            clip.get("mediaId").and_then(Value::as_str) == Some(id)
        }).collect();
        let usage_count = usage.len();
        if usage_count == 0 { unused_count += 1; } else { used_count += 1; }
        if usage_count > 1 { reused_count += 1; }
        if !include_unused && usage_count == 0 { continue; }

        let width = number(item.get("width"));
        let height = number(item.get("height"));
        let is_visual = kind.eq_ignore_ascii_case("video") || kind.eq_ignore_ascii_case("image");
        let below_resolution = match (width, height) {
            (Some(width), Some(height)) if width > 0.0 && height > 0.0 =>
                width < timeline_width as f64 || height < timeline_height as f64,
            _ => false,
        };
        let aspect_delta = match (width, height) {
            (Some(width), Some(height)) if width > 0.0 && height > 0.0 && timeline_height > 0 =>
                Some((((width / height) / (timeline_width as f64 / timeline_height as f64)) - 1.0).abs() * 100.0),
            _ => None,
        };
        let aspect_mismatch = aspect_delta.is_some_and(|delta| delta > 5.0);
        if below_resolution { low_resolution_count += 1; }
        if aspect_mismatch { aspect_mismatch_count += 1; }

        let duplicate_ids: Vec<String> = source_path
            .map(normalized_path)
            .and_then(|key| path_ids.get(&key).cloned())
            .unwrap_or_default()
            .into_iter()
            .filter(|other_id| other_id != id)
            .collect();
        let duplicate_path = !duplicate_ids.is_empty();
        if duplicate_path { duplicate_path_asset_count += 1; }

        let mut flags: Vec<&str> = Vec::new();
        if usage_count == 0 { flags.push("unused_asset"); }
        if usage_count > 1 { flags.push("reused_source"); }
        if duplicate_path { flags.push("duplicate_source_path"); }
        if is_visual && (width.is_none() || height.is_none()) { flags.push("missing_dimensions"); }
        if below_resolution { flags.push("below_timeline_resolution"); }
        if aspect_mismatch { flags.push("aspect_ratio_mismatch"); }

        let timeline_use_duration: f64 = usage.iter()
            .filter_map(|clip| number(clip.get("duration")))
            .filter(|duration| *duration > 0.0)
            .sum();
        let clip_uses: Vec<Value> = usage.iter().map(|clip| json!({
            "clipId":clip.get("id"),
            "trackId":clip.get("trackId"),
            "timelineStart":clip.get("start"),
            "timelineDuration":clip.get("duration"),
            "sourceStart":clip.get("sourceStart"),
            "playbackRate":clip.get("speed")
        })).collect();

        let needs_review = usage_count > 1 || below_resolution || aspect_mismatch
            || (is_visual && (width.is_none() || height.is_none())) || duplicate_path;
        let selection_status = if needs_review { "review" } else if usage_count == 0 { "unused" } else { "candidate" };
        if usage_count > 1 {
            warnings.push(format!("{name} is already used by {usage_count} timeline clips; check for visual repetition."));
        }
        if below_resolution {
            warnings.push(format!("{name} is below the active timeline resolution ({timeline_width}x{timeline_height})."));
        }
        if aspect_mismatch {
            warnings.push(format!("{name} has an aspect ratio that differs materially from the active timeline."));
        }
        if is_visual && (width.is_none() || height.is_none()) {
            warnings.push(format!("{name} is missing source-dimension metadata."));
        }
        if duplicate_path {
            warnings.push(format!("{name} shares its source path with another media-bin item."));
        }
        if usage_count == 0 {
            warnings.push(format!("{name} is available in the media bin but is not used on the active timeline."));
        }

        assets.push(json!({
            "id":item.get("id"),
            "name":name,
            "kind":kind,
            "path":source_path,
            "duration":item.get("duration"),
            "width":item.get("width"),
            "height":item.get("height"),
            "hasAudio":item.get("hasAudio"),
            "videoCodec":item.get("videoCodec"),
            "usageCount":usage_count,
            "timelineUseDuration":timeline_use_duration,
            "clipUses":clip_uses,
            "duplicateSourceIds":duplicate_ids,
            "belowTimelineResolution":below_resolution,
            "aspectRatioDeltaPercent":aspect_delta.map(|delta| (delta * 100.0).round() / 100.0),
            "qualityFlags":flags,
            "selectionStatus":selection_status
        }));
    }

    let unmatched_clips: Vec<Value> = clips.iter().filter(|clip| {
        clip.get("mediaId").and_then(Value::as_str)
            .is_some_and(|media_id| !media_ids.contains(media_id))
    }).map(|clip| json!({
        "clipId":clip.get("id"),
        "mediaId":clip.get("mediaId"),
        "trackId":clip.get("trackId"),
        "start":clip.get("start"),
        "duration":clip.get("duration")
    })).collect();

    let filtered_count = assets.len();
    let truncated = filtered_count > limit;
    assets.truncate(limit);
    let returned_count = assets.len();
    json!({
        "assets":assets,
        "summary":{
            "totalMedia":media.len(),
            "usedMedia":used_count,
            "unusedMedia":unused_count,
            "reusedMedia":reused_count,
            "belowTimelineResolution":low_resolution_count,
            "aspectRatioMismatch":aspect_mismatch_count,
            "duplicatePathAssets":duplicate_path_asset_count,
            "unmatchedClips":unmatched_clips.len()
        },
        "warnings":warnings,
        "unmatchedClips":unmatched_clips,
        "totalReturnedCandidates":filtered_count,
        "returnedCount":returned_count,
        "truncated":truncated,
        "limit":limit,
        "includeUnused":include_unused,
        "metadataOnly":true,
        "selectionNote":"This audit evaluates project metadata and timeline usage only. It does not inspect video frames or determine what a shot depicts; the AI editor must still judge actual visual relevance before selecting footage."
    })
}

pub(super) fn run(args: Value, backend: &mut dyn Backend) -> Result<Value, ApiError> {
    let path = string_arg(&args, "path")?;
    let include_unused = args.get("includeUnused").and_then(Value::as_bool).unwrap_or(true);
    let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(100) as usize;
    if !(1..=250).contains(&limit) {
        return Err(invalid("limit must be between one and 250"));
    }
    let view = project_view(backend, path)?;
    let project = project_object(&view)?;
    let timeline = active_timeline(project)?;
    let media = project.get("media").and_then(Value::as_array).cloned().unwrap_or_default();
    let clips = timeline.get("clips").and_then(Value::as_array).cloned().unwrap_or_default();
    let (width, height) = project_dimensions(&view);
    let mut result = asset_audit(&media, &clips, width, height, include_unused, limit);
    result["ok"] = json!(true);
    result["readOnly"] = json!(true);
    result["revision"] = json!(production::revision(project));
    result["activeTimelineId"] = project.get("activeTimelineId").cloned().unwrap_or(Value::Null);
    result["video"] = json!({
        "width":width,
        "height":height,
        "frameRate":project_fps(&view),
        "colorSpace":project_color_space(&view)
    });
    result["totalClips"] = json!(clips.len());
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_media() -> Vec<Value> {
        vec![
            json!({"id":"m1","name":"Wide footage","path":"C:\\Footage\\wide.mp4","kind":"video","width":1280,"height":720,"duration":60.0,"hasAudio":true}),
            json!({"id":"m2","name":"Unused footage","path":"C:\\Footage\\unused.mp4","kind":"video","width":1920,"height":1080,"duration":20.0}),
            json!({"id":"m3","name":"Duplicate path","path":"c:/footage/WIDE.mp4","kind":"video","width":1920,"height":1080,"duration":20.0}),
            json!({"id":"m4","name":"Portrait shot","path":"C:\\Footage\\portrait.mp4","kind":"video","width":1080,"height":1920,"duration":15.0})
        ]
    }

    fn sample_clips() -> Vec<Value> {
        vec![
            json!({"id":"c1","mediaId":"m1","trackId":"V1","start":0.0,"duration":5.0,"sourceStart":0.0,"speed":1.0}),
            json!({"id":"c2","mediaId":"m1","trackId":"V1","start":10.0,"duration":4.0,"sourceStart":5.0,"speed":1.0}),
            json!({"id":"orphan","mediaId":"missing","trackId":"V1","start":20.0,"duration":3.0}),
            json!({"id":"overlay","trackId":"V2","start":30.0,"duration":2.0})
        ]
    }

    #[test]
    fn audit_flags_reuse_resolution_aspect_ratio_and_duplicate_paths() {
        let result = asset_audit(&sample_media(), &sample_clips(), 1920, 1080, true, 100);
        let assets = result["assets"].as_array().unwrap();
        let wide = assets.iter().find(|asset| asset["id"] == "m1").unwrap();
        let portrait = assets.iter().find(|asset| asset["id"] == "m4").unwrap();
        assert_eq!(wide["usageCount"], 2);
        assert_eq!(wide["belowTimelineResolution"], true);
        assert_eq!(wide["duplicateSourceIds"][0], "m3");
        assert_eq!(wide["selectionStatus"], "review");
        assert!(wide["qualityFlags"].as_array().unwrap().contains(&json!("reused_source")));
        assert!(portrait["qualityFlags"].as_array().unwrap().contains(&json!("aspect_ratio_mismatch")));
        assert_eq!(result["summary"]["unmatchedClips"], 1);
        assert_eq!(result["metadataOnly"], true);
    }

    #[test]
    fn audit_can_exclude_unused_assets_and_reports_truncation() {
        let mut media = sample_media();
        media.push(json!({
            "id":"m5","name":"Second used source","path":"C:\\Footage\\second.mp4",
            "kind":"video","width":1920,"height":1080,"duration":10.0
        }));
        let mut clips = sample_clips();
        clips.push(json!({
            "id":"c3","mediaId":"m5","trackId":"V1","start":40.0,
            "duration":3.0,"sourceStart":0.0,"speed":1.0
        }));
        let result = asset_audit(&media, &clips, 1920, 1080, false, 1);
        assert_eq!(result["assets"].as_array().unwrap().len(), 1);
        assert_eq!(result["truncated"], true);
        assert_eq!(result["includeUnused"], false);
        assert_eq!(result["summary"]["unusedMedia"], 3);
    }

    #[test]
    fn path_normalization_detects_windows_case_and_separator_duplicates() {
        assert_eq!(normalized_path(r"C:\Footage\Clip.MP4"), normalized_path("c:/footage/clip.mp4"));
        assert_ne!(normalized_path("/tmp/Clip.MP4"), normalized_path("/tmp/clip.mp4"));
    }
}
