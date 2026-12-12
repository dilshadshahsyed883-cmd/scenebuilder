// SPDX-License-Identifier: AGPL-3.0-or-later
//! Strict validation for ChatGPT-authored native C Builder timelines.
//! Editorial decisions live in the model response; this module checks source
//! identity, native Concat structure, and complete narration preservation.
#![allow(missing_docs, dead_code)]

use crate::c_builder::{Asset, NarrationSource};
use concat_project::{
    doc::{self, DocumentSettings},
    model::{ClipKind, MediaKind, Project},
};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TimelinePlan {
    schema: String,
    version: u32,
    source: SourceBinding,
    document: Value,
    #[serde(default)]
    editorial_notes: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SourceBinding {
    builder_revision: String,
    asset_ids: Vec<String>,
    #[serde(default)]
    story: Option<String>,
}

#[derive(Debug)]
pub struct ValidatedTimeline {
    pub document: Value,
    pub name: String,
    pub duration_seconds: f64,
    pub track_count: usize,
    pub clip_count: usize,
    pub media_count: usize,
    pub visual_clip_count: usize,
    pub audio_clip_count: usize,
    pub title_clip_count: usize,
    pub used_asset_ids: Vec<String>,
    pub used_visual_paths: Vec<PathBuf>,
    pub narration_clip_ids: Vec<String>,
}

/// Stable ID bound to a canonical path and the inspected file identity.
pub fn asset_id(asset: &Asset) -> String {
    let mut hash = Sha256::new();
    hash.update(path_key(Path::new(&asset.path)).as_bytes());
    hash.update([0]);
    hash.update(asset.kind.as_bytes());
    hash.update(asset.size.to_le_bytes());
    hash.update(asset.modified_ns.to_le_bytes());
    let digest = format!("{:x}", hash.finalize());
    format!("asset-{}",&digest[..24])
}

fn path_key(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('/', "\\");
    #[cfg(windows)]
    {
        raw.strip_prefix(r"\\?\").unwrap_or(&raw)
            .trim_end_matches('\\').to_lowercase()
    }
    #[cfg(not(windows))]
    {
        raw
    }
}

fn canonical_file(path: &str) -> Result<PathBuf, String> {
    let path = PathBuf::from(path);
    if !path.is_absolute() {
        return Err(format!("Timeline media path must be absolute: {}", path.display()));
    }
    let metadata = fs::symlink_metadata(&path)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(format!("Timeline media must be a regular file: {}", path.display()));
    }
    path.canonicalize()
        .map_err(|error| format!("{}: {error}", path.display()))
}

fn stamp(path: &Path) -> Result<(u64, u64), String> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(format!("Expected a regular media file: {}", path.display()));
    }
    let modified = metadata.modified().map_err(|error| error.to_string())?
        .duration_since(UNIX_EPOCH).map_err(|error| error.to_string())?
        .as_nanos().min(u64::MAX as u128) as u64;
    Ok((metadata.len(), modified))
}

fn media_kind(value: &str) -> Result<MediaKind, String> {
    match value {
        "image" => Ok(MediaKind::Image),
        "video" => Ok(MediaKind::Video),
        "audio" => Ok(MediaKind::Audio),
        other => Err(format!("Unsupported inventory media kind: {other}")),
    }
}

/// Validate the full native Concat document against the exact inspected inventory and narration.
pub fn validate(
    value: &Value,
    revision: &str,
    story: &str,
    inventory: &[Asset],
    narration: &[NarrationSource],
) -> Result<ValidatedTimeline, String> {
    let plan: TimelinePlan = serde_json::from_value(value.clone())
        .map_err(|error| format!("Invalid timeline-plan.json: {error}"))?;
    if plan.schema != "concat.cbuilder.timeline-plan" || plan.version != 1 {
        return Err("Unsupported timeline plan schema/version; expected concat.cbuilder.timeline-plan v1".into());
    }
    if plan.source.builder_revision != revision {
        return Err("Timeline plan was made from a different media inventory revision; inspect and plan again".into());
    }
    if plan.source.story.as_deref().is_some_and(|name| name != story) {
        return Err("Timeline plan story does not match the inspected C Builder story".into());
    }
    if plan.editorial_notes.as_ref().is_some_and(|notes| notes.len() > 12_000) {
        return Err("Timeline editorialNotes exceeds 12,000 characters".into());
    }
    if plan.source.asset_ids.len() > 1_000 {
        return Err("Timeline plan may select at most 1,000 inventory assets".into());
    }
    let declared_ids: BTreeSet<String> = plan.source.asset_ids.iter().cloned().collect();
    if declared_ids.len() != plan.source.asset_ids.len() {
        return Err("Timeline plan source.assetIds contains duplicates".into());
    }
    if plan.source.asset_ids.iter().any(|id| {
        id.len() != 30 || !id.starts_with("asset-")
            || !id[6..].bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    }) {
        return Err("Timeline plan source.assetIds must use exact asset IDs returned by the inventory".into());
    }

    // Inventory is a revision-pinned snapshot. Verify every listed file before
    // accepting any plan, including assets the model decided not to use.
    let mut allowed_by_path = HashMap::<String, &Asset>::new();
    for asset in inventory {
        let canonical = canonical_file(&asset.path)?;
        let (size, modified_ns) = stamp(&canonical)?;
        if size != asset.size || modified_ns != asset.modified_ns {
            return Err(format!("Media inventory changed since inspection: {}", canonical.display()));
        }
        let key = path_key(&canonical);
        if let Some(previous) = allowed_by_path.insert(key, asset) {
            if previous.kind != asset.kind || previous.size != asset.size
                || previous.modified_ns != asset.modified_ns {
                return Err(format!("Conflicting inventory records for {}", canonical.display()));
            }
        }
    }

    if narration.is_empty() {
        return Err("No narration sources were supplied to the timeline validator".into());
    }
    let mut narration_by_path = HashMap::<String, usize>::new();
    let mut source_cursor = 0u64;
    for (index, source) in narration.iter().enumerate() {
        if source.duration_us == 0 || source.offset_us != source_cursor {
            return Err("Narration sources must cover one continuous source clock without gaps".into());
        }
        source_cursor = source_cursor.checked_add(source.duration_us)
            .ok_or("Narration duration overflow")?;
        let canonical = canonical_file(&source.path.to_string_lossy())?;
        if narration_by_path.insert(path_key(&canonical), index).is_some() {
            return Err("The same file cannot represent multiple narration sources".into());
        }
    }

    let document = plan.document;
    if !document.is_object() {
        return Err("timelinePlan.document must be a native Concat project document object".into());
    }
    let raw_media = document.get("media").and_then(Value::as_array)
        .ok_or("Native document requires a media array")?;
    let raw_timelines = document.get("timelines").and_then(Value::as_array)
        .ok_or("Native document requires a timelines array")?;
    if raw_timelines.len() != 1 {
        return Err("C Builder AI timeline v1 requires exactly one active timeline".into());
    }
    if raw_media.len() > 1_000 || raw_timelines[0].get("tracks").and_then(Value::as_array).is_some_and(|tracks| tracks.len() > 64)
        || raw_timelines[0].get("clips").and_then(Value::as_array).is_some_and(|clips| clips.len() > 20_000)
        || document.to_string().len() > 32 * 1024 * 1024 {
        return Err("Native timeline exceeds C Builder's bounded media, track, clip or document-size limits".into());
    }
    let raw_timeline = &raw_timelines[0];
    let raw_tracks = raw_timeline.get("tracks").and_then(Value::as_array)
        .ok_or("Native timeline requires a tracks array")?;
    let raw_clips = raw_timeline.get("clips").and_then(Value::as_array)
        .ok_or("Native timeline requires a clips array")?;

    let project: Project = doc::from_document(&document)
        .ok_or_else(|| doc::document_read_error(&document))?;
    if project.timelines.len() != 1 || project.media.len() != raw_media.len() {
        return Err("Native document reader discarded media or timeline records; correct the JSON before generation".into());
    }
    if project.active_timeline_id != project.timelines[0].id {
        return Err("Native document activeTimelineId must reference its only timeline".into());
    }
    let timeline = project.active();
    if timeline.tracks.len() != raw_tracks.len() || timeline.clips.len() != raw_clips.len() {
        return Err("Native document reader discarded track or clip records; correct the JSON before generation".into());
    }
    if timeline.video.width == 0 || timeline.video.height == 0
        || timeline.video.rate_num <= 0 || timeline.video.rate_den <= 0 {
        return Err("Timeline frame size and frame rate must be positive".into());
    }

    let mut track_ids = HashSet::new();
    for track in &timeline.tracks {
        if track.id.trim().is_empty() || !track_ids.insert(track.id.clone()) {
            return Err("Timeline track IDs must be nonempty and unique".into());
        }
    }

    let mut media_ids = HashSet::new();
    let mut media_path_keys = HashSet::new();
    let mut used_asset_ids = BTreeSet::new();
    let mut narration_media = HashMap::<usize, String>::new();

    for media in &project.media {
        if media.id.trim().is_empty() || !media_ids.insert(media.id.clone()) {
            return Err("Native media IDs must be nonempty and unique".into());
        }
        let canonical = canonical_file(&media.path)?;
        let key = path_key(&canonical);
        if !media_path_keys.insert(key.clone()) {
            return Err(format!("Native media path is listed more than once: {}", canonical.display()));
        }

        if let Some(index) = narration_by_path.get(&key).copied() {
            if media.kind != MediaKind::Audio || !media.has_audio {
                return Err(format!("Narration source must remain audio: {}", canonical.display()));
            }
            let expected = narration[index].duration_us as f64 / 1_000_000.0;
            if media.duration.is_some_and(|actual| (actual - expected).abs() > 0.05) {
                return Err(format!("Narration duration metadata changed for {}", canonical.display()));
            }
            narration_media.insert(index, media.id.clone());
            continue;
        }

        let asset = *allowed_by_path.get(&key)
            .ok_or_else(|| format!("Media is not in the inspected inventory: {}", canonical.display()))?;
        let id = asset_id(asset);
        if !declared_ids.contains(&id) {
            return Err(format!("Missing asset ID in source.assetIds for {}", canonical.display()));
        }
        if media.kind != media_kind(&asset.kind)? {
            return Err(format!("Native media kind disagrees with inventory for {}", canonical.display()));
        }
        if media.has_audio != asset.has_audio {
            return Err(format!("Native audio-stream metadata disagrees with inventory for {}", canonical.display()));
        }
        if let (Some(expected), Some(actual)) = (asset.duration, media.duration) {
            if (expected - actual).abs() > 0.05 {
                return Err(format!("Native media duration disagrees with inventory for {}", canonical.display()));
            }
        }
        let (size, modified_ns) = stamp(&canonical)?;
        if size != asset.size || modified_ns != asset.modified_ns {
            return Err(format!("Media changed after inventory inspection: {}", canonical.display()));
        }
        used_asset_ids.insert(id);
    }

    if used_asset_ids != declared_ids {
        return Err("source.assetIds must list every selected non-narration asset exactly once, and no unused assets".into());
    }

    let media_by_id: HashMap<String, &concat_project::model::MediaItem> =
        project.media.iter().map(|media| (media.id.clone(), media)).collect();
    let mut used_media_ids = HashSet::new();
    let mut clip_ids = HashSet::new();
    let mut visual_paths = BTreeSet::new();
    let mut visual_clip_count = 0usize;
    let mut audio_clip_count = 0usize;
    let mut title_clip_count = 0usize;
    let mut duration_seconds = 0.0f64;

    for clip in &timeline.clips {
        if clip.id.trim().is_empty() || !clip_ids.insert(clip.id.clone()) {
            return Err("Timeline clip IDs must be nonempty and unique".into());
        }
        if !track_ids.contains(&clip.track_id) {
            return Err(format!("Clip {} references missing track {}", clip.id, clip.track_id));
        }
        if !clip.start.is_finite() || !clip.duration.is_finite()
            || clip.start < 0.0 || clip.duration <= 0.0
            || clip.start + clip.duration > 86_400.0 {
            return Err(format!("Clip {} has invalid timeline timing", clip.id));
        }
        if !clip.speed.is_finite() || clip.speed <= 0.0 || !clip.source_start.is_finite() || clip.source_start < 0.0 {
            return Err(format!("Clip {} has invalid source playback timing", clip.id));
        }
        duration_seconds = duration_seconds.max(clip.start + clip.duration);

        if !clip.media_id.is_empty() {
            if matches!(clip.kind, ClipKind::Text | ClipKind::Layer | ClipKind::Shape) {
                return Err(format!("Non-media clip {} must not reference a media item", clip.id));
            }
            let media = media_by_id.get(&clip.media_id)
                .ok_or_else(|| format!("Clip {} references missing media {}", clip.id, clip.media_id))?;
            used_media_ids.insert(clip.media_id.clone());
            match clip.kind {
                ClipKind::Image if media.kind != MediaKind::Image =>
                    return Err(format!("Image clip {} must reference image media", clip.id)),
                ClipKind::Video if media.kind != MediaKind::Video =>
                    return Err(format!("Video clip {} must reference video media", clip.id)),
                ClipKind::Audio if media.kind == MediaKind::Image || !media.has_audio =>
                    return Err(format!("Audio clip {} references media without an audio stream", clip.id)),
                _ => {}
            }
            if matches!(clip.kind, ClipKind::Image | ClipKind::Video) {
                visual_clip_count += 1;
                visual_paths.insert(PathBuf::from(&media.path));
            }
            if clip.kind == ClipKind::Audio {
                audio_clip_count += 1;
            }
            if media.duration.is_some_and(|source_duration| clip.source_start > source_duration + 0.05) {
                return Err(format!("Clip {} starts beyond its source media", clip.id));
            }
            if let Some(source_duration) = media.duration {
                if clip.speed_curve.is_none() {
                    let source_end = clip.source_start + clip.duration * clip.speed;
                    if source_end > source_duration + 0.05 {
                        return Err(format!("Clip {} exceeds its source media duration", clip.id));
                    }
                }
            }
        } else if matches!(clip.kind, ClipKind::Image | ClipKind::Video | ClipKind::Audio) {
            return Err(format!("Media clip {} has no media reference", clip.id));
        }

        if clip.kind == ClipKind::Text {
            title_clip_count += 1;
        }
    }
    if used_media_ids.len() != project.media.len() {
        return Err("Native document contains media that is not used by any timeline clip".into());
    }

    // Every narration source must appear in full, in source order, without retiming or omission.
    let mut narration_timeline = Vec::<(f64, f64, usize, f64, String)>::new();
    let mut narration_shift: Option<f64> = None;
    for (index, source) in narration.iter().enumerate() {
        let media_id = narration_media.get(&index)
            .ok_or_else(|| format!("Native document is missing narration source {}", source.path.display()))?;
        let mut clips: Vec<_> = timeline.clips.iter()
            .filter(|clip| clip.kind == ClipKind::Audio && clip.media_id == *media_id)
            .collect();
        clips.sort_by(|a,b|a.source_start.total_cmp(&b.source_start));
        if clips.is_empty() {
            return Err(format!("Narration source has no audio clips: {}", source.path.display()));
        }
        let source_duration = source.duration_us as f64 / 1_000_000.0;
        let mut cursor = 0.0f64;
        for clip in clips {
            if (clip.speed - 1.0).abs() > 0.0001 || clip.speed_curve.is_some() {
                return Err(format!("Narration clip {} must preserve original playback speed", clip.id));
            }
            if (clip.source_start - cursor).abs() > 0.002 {
                return Err(format!("Narration source {} has a gap or duplicate range near {:.3}s", source.path.display(), cursor));
            }
            let expected_start = source.offset_us as f64 / 1_000_000.0 + clip.source_start;
            let shift = clip.start - expected_start;
            if shift < -0.002 || narration_shift.is_some_and(|previous| (previous - shift).abs() > 0.002) {
                return Err("Narration must preserve its original timing and section order; only one constant pre-roll offset is allowed".into());
            }
            narration_shift.get_or_insert(shift);
            if clip.duration <= 0.0 || clip.source_start + clip.duration > source_duration + 0.002 {
                return Err(format!("Narration clip {} exceeds its original source", clip.id));
            }
            cursor += clip.duration;
            narration_timeline.push((clip.start, clip.start + clip.duration, index, clip.source_start, clip.id.clone()));
        }
        if (cursor - source_duration).abs() > 0.002 {
            return Err(format!("Timeline omits part of narration source {} ({cursor:.3}s of {source_duration:.3}s)", source.path.display(), source_duration));
        }
    }
    narration_timeline.sort_by(|a,b|a.0.total_cmp(&b.0));
    for pair in narration_timeline.windows(2) {
        if pair[0].1 > pair[1].0 + 0.002 {
            return Err("Narration audio clips overlap on the final timeline".into());
        }
        if pair[0].2 > pair[1].2
            || (pair[0].2 == pair[1].2 && pair[0].3 > pair[1].3 + 0.002) {
            return Err("Narration clips are not in original section/word order".into());
        }
    }

    if duration_seconds <= 0.0 {
        return Err("Timeline plan contains no clips".into());
    }
    let name = document.get("name").and_then(Value::as_str)
        .filter(|name| !name.trim().is_empty()).unwrap_or(story).to_owned();
    let settings = DocumentSettings {
        name: name.clone(),
        width: timeline.video.width,
        height: timeline.video.height,
        rate_num: timeline.video.rate_num,
        rate_den: timeline.video.rate_den,
    };
    let normalized = doc::to_document(&settings, &project);
    if doc::from_document(&normalized).is_none() {
        return Err("AI-authored native timeline failed Concat round-trip validation".into());
    }
    let narration_clip_ids = narration_timeline.iter().map(|row| row.4.clone()).collect();
    Ok(ValidatedTimeline {
        document: normalized,
        name,
        duration_seconds,
        track_count: timeline.tracks.len(),
        clip_count: timeline.clips.len(),
        media_count: project.media.len(),
        visual_clip_count,
        audio_clip_count,
        title_clip_count,
        used_asset_ids: used_asset_ids.into_iter().collect(),
        used_visual_paths: visual_paths.into_iter().collect(),
        narration_clip_ids,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use concat_project::model::{Clip, MediaItem};
    use std::{fs, sync::Arc, time::SystemTime};

    fn modified_ns(path: &Path) -> u64 {
        fs::metadata(path).unwrap().modified().unwrap()
            .duration_since(UNIX_EPOCH).unwrap().as_nanos().min(u64::MAX as u128) as u64
    }

    fn fixture() -> (PathBuf, Value, Vec<Asset>, Vec<NarrationSource>) {
        let root = std::env::temp_dir().join(format!(
            "concat-cbuilder-timeline-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        let audio = root.join("narration.mp3");
        let image = root.join("supporting.jpg");
        fs::write(&audio, b"audio fixture").unwrap();
        fs::write(&image, b"image fixture").unwrap();

        let image_meta = fs::metadata(&image).unwrap();
        let image_asset = Asset {
            path: image.to_string_lossy().into_owned(),
            keyword: "fixture".into(),
            kind: "image".into(),
            size: image_meta.len(),
            modified_ns: modified_ns(&image),
            duration: None,
            width: Some(1280),
            height: Some(720),
            frame_rate: None,
            frame_rate_fraction: None,
            video_codec: None,
            audio_codec: None,
            has_audio: false,
            used_count: 0,
        };

        let mut project = Project::new();
        project.media.push(MediaItem {
            id: "voice-media".into(),
            path: audio.to_string_lossy().into_owned(),
            name: "narration.mp3".into(),
            duration: Some(2.0),
            kind: MediaKind::Audio,
            has_audio: true,
            ..MediaItem::default()
        });
        project.media.push(MediaItem {
            id: "image-media".into(),
            path: image.to_string_lossy().into_owned(),
            name: "supporting.jpg".into(),
            duration: None,
            kind: MediaKind::Image,
            width: Some(1280),
            height: Some(720),
            has_audio: false,
            ..MediaItem::default()
        });
        let mut voice = Clip::blank("voice-clip", "T3", ClipKind::Audio, "Narration", 0.0, 1.0);
        voice.media_id = "voice-media".into();
        let mut voice_second = Clip::blank("voice-clip-2", "T3", ClipKind::Audio, "Narration", 1.0, 1.0);
        voice_second.media_id = "voice-media".into();
        voice_second.source_start = 1.0;
        let mut still = Clip::blank("image-clip", "T1", ClipKind::Image, "Supporting image", 0.0, 3.0);
        still.media_id = "image-media".into();
        project.active_mut().clips.push(Arc::new(voice));
        project.active_mut().clips.push(Arc::new(voice_second));
        project.active_mut().clips.push(Arc::new(still));
        let settings = DocumentSettings {
            name: "Fixture".into(), width: 1920, height: 1080, rate_num: 30, rate_den: 1,
        };
        let document = doc::to_document(&settings, &project);
        let revision = "a".repeat(64);
        let plan = serde_json::json!({
            "schema":"concat.cbuilder.timeline-plan",
            "version":1,
            "source":{"builderRevision":revision,"assetIds":[asset_id(&image_asset)],"story":"Fixture"},
            "document":document
        });
        let narration = vec![NarrationSource { path:audio, offset_us:0, duration_us:2_000_000 }];
        (root, plan, vec![image_asset], narration)
    }

    #[test]
    fn accepts_native_timeline_with_exact_inventory_and_complete_narration() {
        let (root, plan, inventory, narration) = fixture();
        let validated = validate(&plan, &"a".repeat(64), "Fixture", &inventory, &narration).unwrap();
        assert_eq!(validated.clip_count, 3);
        assert_eq!(validated.visual_clip_count, 1);
        assert_eq!(validated.audio_clip_count, 2);
        assert_eq!(validated.duration_seconds, 3.0);
        assert_eq!(validated.used_asset_ids, vec![asset_id(&inventory[0])]);
        assert_eq!(validated.narration_clip_ids, vec!["voice-clip".to_owned(), "voice-clip-2".to_owned()]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejects_stale_revision_and_incomplete_narration() {
        let (root, mut plan, inventory, narration) = fixture();
        plan["source"]["builderRevision"] = Value::String("b".repeat(64));
        assert!(validate(&plan, &"a".repeat(64), "Fixture", &inventory, &narration)
            .unwrap_err().contains("different media inventory revision"));

        plan["source"]["builderRevision"] = Value::String("a".repeat(64));
        plan["document"]["timelines"][0]["clips"][0]["duration"] = serde_json::json!(0.5);
        plan["document"]["clips"][0]["duration"] = serde_json::json!(0.5);
        assert!(validate(&plan, &"a".repeat(64), "Fixture", &inventory, &narration)
            .unwrap_err().contains("gap or duplicate range"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejects_narration_segments_with_different_timeline_offsets() {
        let (root, mut plan, inventory, narration) = fixture();
        plan["document"]["timelines"][0]["clips"][1]["start"] = serde_json::json!(1.25);
        plan["document"]["clips"][1]["start"] = serde_json::json!(1.25);
        assert!(validate(&plan, &"a".repeat(64), "Fixture", &inventory, &narration)
            .unwrap_err().contains("only one constant pre-roll offset"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejects_media_changed_after_inspection() {
        let (root, plan, inventory, narration) = fixture();
        fs::write(&root.join("supporting.jpg"), b"changed image data").unwrap();
        assert!(validate(&plan, &"a".repeat(64), "Fixture", &inventory, &narration)
            .unwrap_err().contains("Media inventory changed since inspection"));
        fs::remove_dir_all(root).unwrap();
    }
}
