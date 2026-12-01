// SPDX-License-Identifier: AGPL-3.0-or-later
//! Scoped Home navigation. Legacy project_open remains attach-only.
use super::*;
use concat_api::{ApiError, ErrorCode, Reply};
use serde_json::{Value, json};
use std::path::{Component, Path};

fn invalid(message: &str) -> ApiError { ApiError::invalid(message) }
fn refused(message: &str) -> ApiError { ApiError::new(ErrorCode::Refused, message) }
fn fields(value: &Value, allowed: &[&str]) -> Result<(), ApiError> {
    let map = value.as_object().ok_or_else(|| invalid("Expected Home operation object"))?;
    if map.keys().any(|key| !allowed.contains(&key.as_str())) {
        return Err(invalid("Unknown Home operation field"));
    }
    Ok(())
}
fn number(value: &Value, key: &str, default: u64, min: u64, max: u64) -> Result<u64, ApiError> {
    match value.get(key) {
        None => Ok(default),
        Some(v) => v.as_u64().filter(|n| (min..=max).contains(n))
            .ok_or_else(|| invalid("Invalid Home numeric parameter")),
    }
}
fn string<'a>(value: &'a Value, key: &str, max: usize) -> Result<&'a str, ApiError> {
    value.get(key).and_then(Value::as_str).filter(|s| !s.is_empty() && s.chars().count() <= max)
        .ok_or_else(|| invalid("Missing or invalid Home string parameter"))
}
fn local_absolute(path: &str) -> bool {
    let path = Path::new(path);
    if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) {
        return false;
    }
    #[cfg(windows)]
    {
        use std::path::Prefix;
        if !matches!(path.components().next(),
            Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))) {
            return false;
        }
    }
    true
}
fn valid_name(name: &str) -> bool {
    if name.trim() != name || projects::folder_name(name) != name || name.is_empty() {
        return false;
    }
    let stem = name.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    !matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "COM1" | "COM2" | "COM3" | "COM4" | "COM5" | "COM6" | "COM7" | "COM8" | "COM9" | "LPT1" | "LPT2" | "LPT3" | "LPT4" | "LPT5" | "LPT6" | "LPT7" | "LPT8" | "LPT9")
}

impl Studio {
    fn require_home(&self) -> Result<(), ApiError> {
        if self.session.is_some() || !self.on_start {
            return Err(refused("Return to Home using the GUI; save and close the active project first"));
        }
        if self.cb_home {
            return Err(refused("Return from C Builder to ordinary Home first"));
        }
        Ok(())
    }
    fn require_idle_home(&self) -> Result<(), ApiError> {
        self.require_home()?;
        if self.dirty || self.start.busy || self.start.composing || self.start.renaming
            || !self.start.dropped.is_empty() || self.settings.open || self.confirm.is_some()
            || self.c_builder.scanning || self.c_builder.intro_scanning || self.cb_generation_cancel.is_some()
            || self.cb_pending_used.is_some() || self.cb_playback_preview.is_some()
            || crate::host::native_dialog_active()
        {
            return Err(ApiError::new(ErrorCode::Busy, "Finish the current Home dialog or builder operation first"));
        }
        Ok(())
    }
    pub(super) fn live_recent_list(&mut self) -> Result<Reply, ApiError> {
        self.require_home()?;
        self.recents = projects::recents(&self.host.dirs.config);
        Ok(Reply::Document(projects::recent_history(&self.host.dirs.config)))
    }
    pub(super) fn live_recent_mutate(&mut self, request: &concat_api::Request) -> Result<Reply, ApiError> {
        use concat_api::Request;
        self.require_idle_home()?;
        let (path, result) = match request {
            Request::ProjectDelete { path, expected_name, confirm: true } =>
                (path, concat_host::project_delete::recycle(&self.host.dirs.config, path, expected_name, None)),
            Request::ProjectRemoveFromRecent { path, confirm: true } =>
                (path, projects::forget_missing(&self.host.dirs.config, path)),
            _ => return Err(refused("Explicit user approval is required")),
        };
        self.recents = projects::recents(&self.host.dirs.config);
        result.map_err(ApiError::failed)?;
        self.posters.remove(path);
        self.lengths.remove(path);
        Ok(Reply::Done(concat_api::Done {}))
    }
    pub(super) fn live_home_list(&self, args: &Value) -> Result<Reply, ApiError> {
        self.require_home()?;
        fields(args, &["offset", "limit"])?;
        let offset = number(args, "offset", 0, 0, u32::MAX as u64)? as usize;
        let limit = number(args, "limit", 50, 1, 100)? as usize;
        let cards: Vec<_> = self.recents.iter().skip(offset).take(limit).map(|r| {
            json!({"path":r.info.path,"name":r.info.name,"width":r.info.width,
                "height":r.info.height,"rateNum":r.info.rate_num,"rateDen":r.info.rate_den,
                "present":r.present,"openedAt":r.info.opened_at,"editedAt":r.edited_at})
        }).collect();
        let next = offset.saturating_add(cards.len());
        Ok(Reply::Document(json!({"projects":cards,"total":self.recents.len(),
            "nextOffset":(next<self.recents.len()).then_some(next),
            "creationLocation":self.start.location,"home":true})))
    }
    pub(super) fn live_home_mutate(&mut self, spec: &Value) -> Result<Reply, ApiError> {
        self.require_idle_home()?;
        let action = string(spec, "action", 64)?;
        if spec["confirm"].as_bool() != Some(true) {
            return Err(refused("Explicit user approval is required"));
        }
        let info = match action {
            "project_home_open" => {
                fields(spec, &["action", "path", "confirm"])?;
                let path = string(spec, "path", 4096)?;
                if !local_absolute(path) || !self.recents.iter().any(|r| r.present && r.info.path == path) {
                    return Err(refused("Use an exact present local project path from Home; other folders require the GUI"));
                }
                projects::open(path).map_err(ApiError::failed)?
            }
            "project_home_create" => {
                fields(spec, &["action", "name", "location", "confirm", "width", "height", "fps"])?;
                let name = string(spec, "name", 100)?;
                let location = string(spec, "location", 4096)?;
                if !valid_name(name) {
                    return Err(invalid("Name must be a valid single project folder name"));
                }
                if location != self.start.location || !local_absolute(location) || !Path::new(location).is_dir() {
                    return Err(refused("Use the exact existing local creation folder configured in Home"));
                }
                let width = number(spec, "width", 1920, 16, 8192)? as u32;
                let height = number(spec, "height", 1080, 16, 8192)? as u32;
                let fps = number(spec, "fps", 30, 1, 120)? as i64;
                projects::create_exclusive(location, name, width, height, fps, 1)
                    .map_err(ApiError::failed)?
            }
            _ => return Err(invalid("Unknown Home operation")),
        };
        let path = info.path.clone();
        let name = info.name.clone();
        self.open_project(info).map_err(|error| ApiError::failed(format!(
            "Could not open project at {path}: {error}. If newly created, its folder was retained; inspect Home before retrying."
        )))?;
        if action == "project_home_create" {
            self.prefs.last_project_location = Some(self.start.location.clone());
            self.prefs.save(&self.host.dirs);
        }
        Ok(Reply::Document(json!({"opened":true,"created":action=="project_home_create","path":path,"name":name})))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn home_names_and_parameters_fail_closed() {
        for name in ["", ".", "..", "a/b", "a\\b", " x", "x.", "CON", "LPT1.txt"] {
            assert!(!valid_name(name), "{name}");
        }
        assert!(valid_name("My Project 01"));
        assert!(!local_absolute("relative"));
        assert!(!local_absolute("../outside"));
        assert!(number(&json!({"width":0}),"width",1920,16,8192).is_err());
        assert!(number(&json!({"width":"1920"}),"width",1920,16,8192).is_err());
        assert_eq!(number(&json!({}),"width",1920,16,8192).unwrap(),1920);
        assert!(fields(&json!({"action":"open","extra":1}),&["action"]).is_err());
    }
}
