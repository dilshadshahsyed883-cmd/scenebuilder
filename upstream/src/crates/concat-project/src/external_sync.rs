//! Atomic, three-way reconciliation of HyperFame's native timeline changes.
use crate::model::{Clip, MediaItem, Project, Track};
use serde::{de::DeserializeOwned, Serialize};
use serde_json::Value;
use std::{collections::{HashMap, HashSet}, path::Path, sync::Arc};

fn canonical<T: DeserializeOwned + Serialize>(value: &Value, normalize: fn(T) -> T) -> Result<Value, String> {
    let row: T = serde_json::from_value(value.clone()).map_err(|e| e.to_string())?;
    serde_json::to_value(normalize(row)).map_err(|e| e.to_string())
}

fn merge<T: DeserializeOwned + Serialize>(
    rows: &mut Vec<T>, change: &Value, normalize: fn(T) -> T, identify: fn(&T) -> &str,
) -> Result<(), String> {
    let id = change["id"].as_str().filter(|s| !s.is_empty() && s.len() <= 256)
        .ok_or("Invalid sync row identity")?;
    let before = &change["before"];
    let after = &change["after"];
    for row in [before, after] {
        if !row.is_null() && row["id"].as_str() != Some(id) {
            return Err("Sync row identity changed".into());
        }
    }
    let before = if before.is_null() { Value::Null } else { canonical::<T>(before, normalize)? };
    let after = if after.is_null() { Value::Null } else { canonical::<T>(after, normalize)? };
    let index = rows.iter().position(|r| identify(r) == id);
    let current = index.map(|i| serde_json::to_value(&rows[i])).transpose()
        .map_err(|e| e.to_string())?.unwrap_or(Value::Null);
    if current == after || before == after { return Ok(()); }
    let conflict = || format!("Scene Builder changed {id}; sync paused without overwriting it");
    if before.is_null() {
        if index.is_some() { return Err(conflict()); }
        rows.push(serde_json::from_value(after).map_err(|e| e.to_string())?);
    } else if after.is_null() {
        if current != before { return Err(conflict()); }
        rows.remove(index.ok_or_else(conflict)?);
    } else {
        let i = index.ok_or_else(conflict)?;
        let mut current = current.as_object().cloned().ok_or("Invalid live row")?;
        let before = before.as_object().ok_or("Invalid before row")?;
        let after = after.as_object().ok_or("Invalid after row")?;
        let keys: HashSet<_> = before.keys().chain(after.keys()).collect();
        for key in keys {
            if before.get(key) == after.get(key) { continue; }
            if current.get(key) != before.get(key) && current.get(key) != after.get(key) {
                return Err(format!("Scene Builder changed {id}.{key}; sync paused without overwriting it"));
            }
            match after.get(key) {
                Some(v) => { current.insert(key.clone(), v.clone()); }
                None => { current.remove(key); }
            }
        }
        rows[i] = serde_json::from_value(Value::Object(current)).map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub fn candidate(project: &Project, spec: &Value, locked: &[String], source_root: &Path)
    -> Result<Project, String> {
    let timeline = project.active();
    if spec["timelineId"].as_str() != Some(timeline.id.as_str()) {
        return Err("Scene Builder active timeline does not match HyperFame".into());
    }
    let changes = spec["changes"].as_array().ok_or("Missing sync changes")?;
    if (changes.is_empty() && spec.get("trackOrder").is_none()) || changes.len() > 10000 { return Err("Invalid sync change count".into()); }
    let mut result = project.clone();
    let mut tracks = timeline.tracks.clone();
    let mut clips: Vec<Clip> = timeline.clips.iter().map(|c| (**c).clone()).collect();
    let mut touched = HashSet::new();
    for change in changes {
        let id = change["id"].as_str().ok_or("Missing sync ID")?;
        let collection = change["collection"].as_str().ok_or("Missing sync collection")?;
        if !touched.insert((collection, id)) { return Err("Duplicate sync change".into()); }
        match collection {
            "tracks" => {
                if locked.iter().any(|x| x == id) { return Err(format!("Track {id} is locked")); }
                merge(&mut tracks, change, |t| t, |t| &t.id)?;
            }
            "clips" => {
                for row in [&change["before"], &change["after"]] {
                    if row["trackId"].as_str().is_some_and(|t| locked.iter().any(|x| x == t)) {
                        return Err(format!("Clip {id} is on a locked track"));
                    }
                }
                if clips.iter().any(|c| c.id == id && locked.contains(&c.track_id)) {
                    return Err(format!("Clip {id} is on a locked track"));
                }
                merge(&mut clips, change, Clip::tidy, |c| &c.id)?;
            }
            "media" => {
                let after = &change["after"];
                if !after.is_null() && change["before"]["path"] != after["path"] {
                    let path = Path::new(after["path"].as_str().ok_or("Missing media path")?);
                    if !path.is_absolute() { return Err("New sync media must have an absolute local path".into()); }
                    let path = path.canonicalize().map_err(|_| "Sync media file is missing")?;
                    if !path.is_file() || !path.starts_with(source_root) {
                        return Err("New sync media must be inside the HyperFame project folder".into());
                    }
                }
                merge::<MediaItem>(&mut result.media, change, MediaItem::tidy, |m| &m.id)?;
            }
            _ => return Err("Unknown sync collection".into()),
        }
    }
    if let Some(order) = spec.get("trackOrder") {
        let before: Vec<String> = serde_json::from_value(order["before"].clone()).map_err(|e| e.to_string())?;
        let after: Vec<String> = serde_json::from_value(order["after"].clone()).map_err(|e| e.to_string())?;
        let live: Vec<_> = timeline.tracks.iter().map(|t| t.id.clone()).collect();
        if live != before && live != after { return Err("Scene Builder track order changed; sync paused".into()); }
        if after.len() != tracks.len() || after.iter().collect::<HashSet<_>>().len() != after.len() {
            return Err("Invalid sync track order".into());
        }
        for id in locked {
            if live.iter().position(|v| v == id) != after.iter().position(|v| v == id) &&
                before.iter().filter(|v| after.contains(v)).position(|v| v == id) !=
                after.iter().filter(|v| before.contains(v)).position(|v| v == id) {
                return Err(format!("Cannot reorder locked track {id}"));
            }
        }
        tracks = after.iter().map(|id| tracks.iter().find(|t| &t.id == id).cloned()
            .ok_or("Sync track order references missing track")).collect::<Result<Vec<Track>,_>>()?;
    }
    let track_ids: HashSet<_> = tracks.iter().map(|t| t.id.as_str()).collect();
    let media_ids: HashSet<_> = result.media.iter().map(|m| m.id.as_str()).collect();
    let mut clip_ids = HashSet::new();
    if tracks.is_empty() || track_ids.len() != tracks.len() || media_ids.len() != result.media.len() {
        return Err("Invalid sync track or media identities".into());
    }
    for c in &clips {
        if !clip_ids.insert(c.id.as_str()) || !track_ids.contains(c.track_id.as_str()) ||
            (!c.media_id.is_empty() && !media_ids.contains(c.media_id.as_str())) ||
            !c.start.is_finite() || c.start < 0.0 || !c.duration.is_finite() || c.duration <= 0.0 {
            return Err(format!("Invalid sync clip {}", c.id));
        }
        if matches!(c.kind, crate::model::ClipKind::Image | crate::model::ClipKind::Video | crate::model::ClipKind::Audio) && c.media_id.is_empty() {
            return Err(format!("Missing sync media for {}", c.id));
        }
    }
    for t in &result.timelines {
        if t.id != timeline.id && t.clips.iter().any(|c| !c.media_id.is_empty() && !media_ids.contains(c.media_id.as_str())) {
            return Err("Sync media is still used on another timeline".into());
        }
    }
    drop(track_ids);
    drop(media_ids);
    drop(clip_ids);
    let originals: HashMap<&str, &Arc<Clip>> = timeline.clips.iter().map(|c| (c.id.as_str(), c)).collect();
    let target = result.active_mut();
    target.tracks = tracks;
    target.clips = clips.into_iter().map(|c| {
        match originals.get(c.id.as_str()) {
            Some(original) if (*original).as_ref() == &c => Arc::clone(*original),
            _ => Arc::new(c.tidy()),
        }
    }).collect();
    crate::compound::validate_parent_contract(target).map_err(|e| e.to_string())?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ClipKind;
    use serde_json::json;

    fn project() -> Project {
        let mut p = Project::new();
        let track = p.active().tracks[0].id.clone();
        p.active_mut().clips.push(Arc::new(Clip::blank("caption", track, ClipKind::Text, "Hello", 0.0, 2.0)));
        p
    }

    #[test]
    fn caption_visibility_is_reversible_and_preserves_unrelated_edit() {
        let mut p = project();
        let before = serde_json::to_value(&p.active().clips[0]).unwrap();
        let mut after = before.clone();
        after["captionPresetHidden"] = json!(true);
        Arc::make_mut(&mut p.active_mut().clips[0]).name = "manual edit".into();
        let spec = json!({"timelineId":p.active().id,"changes":[
            {"collection":"clips","id":"caption","before":before,"after":after}
        ]});
        let hidden = candidate(&p, &spec, &[], Path::new(".")).unwrap();
        assert_eq!(hidden.active().clips[0].extra["captionPresetHidden"], json!(true));
        assert_eq!(hidden.active().clips[0].name, "manual edit");
        assert_eq!(candidate(&hidden, &spec, &[], Path::new(".")).unwrap(), hidden);
        let mut remove = spec.clone();
        remove["changes"][0]["before"] = spec["changes"][0]["after"].clone();
        remove["changes"][0]["after"] = spec["changes"][0]["before"].clone();
        assert_eq!(candidate(&hidden, &remove, &[], Path::new(".")).unwrap(), p);
    }

    #[test]
    fn conflicts_and_locks_are_atomic() {
        let mut p = project();
        let before = serde_json::to_value(&p.active().clips[0]).unwrap();
        let mut after = before.clone();
        after["opacity"] = json!(0.5);
        let spec = json!({"timelineId":p.active().id,"changes":[
            {"collection":"clips","id":"caption","before":before,"after":after}
        ]});
        let track = p.active().clips[0].track_id.clone();
        assert!(candidate(&p, &spec, &[track], Path::new(".")).is_err());
        Arc::make_mut(&mut p.active_mut().clips[0]).opacity = 0.25;
        assert!(candidate(&p, &spec, &[], Path::new(".")).is_err());
        assert_eq!(p.active().clips[0].opacity, 0.25);
    }
}
