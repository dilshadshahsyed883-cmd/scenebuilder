// SPDX-License-Identifier: AGPL-3.0-or-later
//! Shared native editing operations. Callers must validate the MCP operation
//! schema and own an exclusive production checkpoint before calling these
//! methods. The GUI and saved-session adapters use the same command paths.
use crate::{ApiError, ErrorCode, Reply};
use concat_effects::manifest::ParamType;
use concat_host::{Session, session::EditorView};
use concat_project::{
    Command,
    commands::{ClipMove, ClipPatch, TrimEdge},
    model::{
        self, AppliedFilter, Clip, ClipKind, KeyEase, KeyProperty, Project, TextStyle, Timeline,
    },
};
use serde_json::{Value, json};
pub mod grading;
/// Maximum original clip IDs in a scoped bulk edit or selection.
pub const MAX_BULK_CLIPS: usize = 8192;
fn invalid(message: &str) -> ApiError {
    ApiError::invalid(message)
}
fn refused(message: &str) -> ApiError {
    ApiError::new(ErrorCode::Refused, message)
}
pub fn target_args(target: &Value) -> Result<Value, ApiError> {
    let fields = target
        .as_object()
        .filter(|m| !m.is_empty())
        .ok_or_else(|| ApiError::invalid("Supply an explicit target filter"))?;
    for (key, value) in fields {
        let valid = match key.as_str() {
            "kind" => matches!(value.as_str(), Some("image" | "video" | "both")),
            "trackId" => value.as_str().is_some_and(|s| !s.is_empty()),
            "start" | "end" => value.as_f64().is_some_and(|n| n.is_finite() && n >= 0.0),
            "selectedOnly" => value.as_bool() == Some(true),
            _ => false,
        };
        if !valid {
            return Err(ApiError::invalid("Invalid bulk target filter"));
        }
    }
    let mut args = target.clone();
    args["editableOnly"] = json!(true);
    args["limit"] = json!(MAX_BULK_CLIPS);
    Ok(args)
}
fn target_index<'a>(
    project: &'a Value,
    timeline_id: &Value,
    targets: &std::collections::HashSet<&str>,
) -> std::collections::BTreeMap<&'a str, Vec<&'a Value>> {
    let mut index = std::collections::BTreeMap::<&str, Vec<&Value>>::new();
    for clip in project["timelines"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|t| &t["id"] == timeline_id)
        .flat_map(|t| t["clips"].as_array().into_iter().flatten())
    {
        if let Some(owner) = clip["canvasOwner"].as_str().or_else(|| clip["id"].as_str()) {
            if targets.contains(owner) {
                index.entry(owner).or_default().push(clip);
            }
        }
    }
    for records in index.values_mut() {
        records.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
    }
    index
}

pub fn production_report(before: &Value, after: &Value, ids: &[String]) -> Value {
    let timeline_id = &before["activeTimelineId"];
    let targets = ids
        .iter()
        .map(String::as_str)
        .collect::<std::collections::HashSet<_>>();
    let before_index = target_index(before, timeline_id, &targets);
    let after_index = target_index(after, timeline_id, &targets);
    let mut changed = 0;
    let mut unchanged_sample = Vec::new();
    for id in ids {
        if before_index.get(id.as_str()) != after_index.get(id.as_str()) {
            changed += 1;
        } else if unchanged_sample.len() < 40 {
            unchanged_sample.push(id);
        }
    }
    serde_json::json!({
        "requested": ids.len(), "changed": changed, "unchanged": ids.len() - changed,
        "unchangedSample": unchanged_sample,
        "note": "Changed includes owned Canvas companions. Unchanged can mean ineligible or already matching; no failure reason is inferred."
    })
}

pub fn resolve_native_targets(
    timeline: &model::Timeline,
    selection: &[String],
    editable: &std::collections::HashSet<&str>,
    spec: &Value,
) -> Result<Vec<String>, ApiError> {
    use std::collections::{HashMap, HashSet};
    let compound = spec["compoundGroupId"].as_str();
    if spec.get("compoundGroupId").is_some()
        && compound.is_none_or(|id| id.is_empty() || id.len() > 128)
    {
        return Err(invalid("Invalid compound scope"));
    }
    if let Some(group) = compound {
        if !concat_project::compound::nodes(timeline)
            .map_err(|e| refused(&e.to_string()))?
            .contains_key(group)
        {
            return Err(refused("Compound no longer exists"));
        }
    }
    let eligible = |clip: &model::Clip| {
        matches!(clip.kind, model::ClipKind::Image | model::ClipKind::Video)
            && !clip.extra.contains_key("canvasOwner")
            && !clip.extra.contains_key("concatOverlayMember")
            && editable.contains(clip.track_id.as_str())
            && compound.is_none_or(|group| concat_project::compound::contains(clip, group))
    };
    match (spec.get("clipIds"), spec.get("target")) {
        (Some(ids), None) => {
            let ids = ids
                .as_array()
                .filter(|a| !a.is_empty() && a.len() <= MAX_BULK_CLIPS)
                .ok_or_else(|| {
                    invalid("Supply 1 to 8192 eligible original image/video clip IDs")
                })?;
            let mut by_id = HashMap::with_capacity(timeline.clips.len());
            for clip in &timeline.clips {
                if by_id.insert(clip.id.as_str(), clip.as_ref()).is_some() {
                    return Err(refused(
                        "Duplicate timeline clip IDs; validate the timeline before editing",
                    ));
                }
            }
            let mut seen = HashSet::with_capacity(ids.len());
            let mut targets = Vec::with_capacity(ids.len());
            for id in ids {
                let id = id
                    .as_str()
                    .ok_or_else(|| invalid("Clip IDs must be strings"))?;
                if !seen.insert(id) {
                    return Err(invalid("Duplicate clip ID"));
                }
                let clip = by_id
                    .get(id)
                    .ok_or_else(|| refused("A target no longer exists; read clips_select again"))?;
                if !eligible(clip) {
                    return Err(refused(
                        "Targets must be original images/videos on unlocked visible tracks",
                    ));
                }
                targets.push(id.to_owned());
            }
            Ok(targets)
        }
        (None, Some(target)) => {
            let args = target_args(target)?;
            let kind = args["kind"].as_str().unwrap_or("both");
            let start = args["start"].as_f64().unwrap_or(0.0);
            let end = args["end"].as_f64().unwrap_or(f64::MAX);
            if end <= start {
                return Err(invalid("Invalid time range"));
            }
            let selected = (args["selectedOnly"].as_bool() == Some(true))
                .then(|| selection.iter().map(String::as_str).collect::<HashSet<_>>());
            let track = args["trackId"].as_str();
            let mut matches = Vec::new();
            let mut seen = HashSet::with_capacity(timeline.clips.len());
            for clip in &timeline.clips {
                if !seen.insert(clip.id.as_str()) {
                    return Err(refused(
                        "Duplicate timeline clip IDs; validate the timeline before editing",
                    ));
                }
                // An inferred bulk filter is not an explicit child scope.
                if eligible(clip)
                    && (compound.is_some()
                        || concat_project::drag_edit::visible_compound_group(clip).is_none())
                    && (kind == "both"
                        || (kind == "image" && clip.kind == model::ClipKind::Image)
                        || (kind == "video" && clip.kind == model::ClipKind::Video))
                    && track.is_none_or(|id| clip.track_id == id)
                    && selected
                        .as_ref()
                        .is_none_or(|ids| ids.contains(clip.id.as_str()))
                    && clip.start < end
                    && clip.start + clip.duration > start
                {
                    matches.push(clip);
                    if matches.len() > MAX_BULK_CLIPS {
                        return Err(refused(
                            "Target exceeds 8192 eligible clips; narrow the scope",
                        ));
                    }
                }
            }
            if matches.is_empty() {
                return Err(invalid(
                    "Supply 1 to 8192 eligible original image/video clip IDs",
                ));
            }
            matches.sort_by(|a, b| a.start.total_cmp(&b.start).then_with(|| a.id.cmp(&b.id)));
            Ok(matches.into_iter().map(|clip| clip.id.clone()).collect())
        }
        _ => Err(invalid("Supply exactly one of clipIds or target")),
    }
}

/// Resolve explicit IDs or the shared target-filter vocabulary used by text,
/// native command and audio operations. A filter on a locked track is a
/// refusal; a broad filter omits unrelated hidden/locked tracks.
pub fn resolve_scoped_targets<F>(
    timeline: &model::Timeline,
    selection: &[String],
    editable: &std::collections::HashSet<&str>,
    spec: &Value,
    allowed_kinds: &[model::ClipKind],
    eligible_target: F,
    label: &str,
) -> Result<Vec<String>, ApiError>
where
    F: Fn(&model::Clip) -> bool,
{
    use std::collections::{HashMap, HashSet};
    let compound = spec.get("compoundGroupId").and_then(Value::as_str);
    if spec.get("compoundGroupId").is_some()
        && compound.is_none_or(|id| id.trim().is_empty() || id.len() > 128)
    {
        return Err(invalid("Invalid compound scope"));
    }
    let compound_nodes =
        concat_project::compound::nodes(timeline).map_err(|error| refused(&error.to_string()))?;
    if let Some(group) = compound {
        if !compound_nodes.contains_key(group) {
            return Err(refused(&format!("Compound {group} no longer exists")));
        }
    }
    let target = spec.get("target");
    let mut target_kind = None;
    let mut target_track = None;
    let mut start = 0.0;
    let mut end = f64::MAX;
    let mut selected_only = false;
    if let Some(target) = target {
        let fields = target
            .as_object()
            .filter(|fields| !fields.is_empty())
            .ok_or_else(|| invalid("Supply a nonempty target filter"))?;
        for (key, value) in fields {
            match key.as_str() {
                "kind" => {
                    let kind = value
                        .as_str()
                        .ok_or_else(|| invalid("Target kind must be a string"))?;
                    let selector_allowed = match kind {
                        "image" => allowed_kinds.contains(&model::ClipKind::Image),
                        "video" => allowed_kinds.contains(&model::ClipKind::Video),
                        "both" => {
                            allowed_kinds.contains(&model::ClipKind::Image)
                                && allowed_kinds.contains(&model::ClipKind::Video)
                        }
                        "audio" => allowed_kinds.contains(&model::ClipKind::Audio),
                        "text" => allowed_kinds.contains(&model::ClipKind::Text),
                        "shape" => allowed_kinds.contains(&model::ClipKind::Shape),
                        "layer" => allowed_kinds.contains(&model::ClipKind::Layer),
                        "any" => [
                            model::ClipKind::Image,
                            model::ClipKind::Video,
                            model::ClipKind::Audio,
                            model::ClipKind::Text,
                            model::ClipKind::Shape,
                            model::ClipKind::Layer,
                        ]
                        .iter()
                        .all(|kind| allowed_kinds.contains(kind)),
                        _ => false,
                    };
                    if !selector_allowed {
                        return Err(invalid(&format!(
                            "Target kind {kind} is not supported for {label}"
                        )));
                    }
                    target_kind = Some(kind);
                }
                "trackId" => {
                    let id = value
                        .as_str()
                        .filter(|id| !id.trim().is_empty())
                        .ok_or_else(|| invalid("Target trackId must be a nonempty string"))?;
                    if !timeline.tracks.iter().any(|track| track.id == id) {
                        return Err(refused(&format!("Target track {id} no longer exists")));
                    }
                    if !editable.contains(id) {
                        return Err(refused(&format!("Target track {id} is hidden or locked")));
                    }
                    target_track = Some(id);
                }
                "start" => {
                    start = value
                        .as_f64()
                        .filter(|n| n.is_finite() && *n >= 0.0)
                        .ok_or_else(|| invalid("Target start must be finite nonnegative seconds"))?
                }
                "end" => {
                    end = value
                        .as_f64()
                        .filter(|n| n.is_finite() && *n >= 0.0)
                        .ok_or_else(|| invalid("Target end must be finite nonnegative seconds"))?
                }
                "selectedOnly" => {
                    if value.as_bool() != Some(true) {
                        return Err(invalid("selectedOnly must be true when supplied"));
                    }
                    selected_only = true;
                }
                _ => {
                    return Err(invalid(&format!(
                        "Unknown {label} target filter field {key}"
                    )));
                }
            }
        }
        if end <= start {
            return Err(invalid("Target time range must end after it starts"));
        }
    }
    let selected: Option<HashSet<&str>> =
        selected_only.then(|| selection.iter().map(String::as_str).collect());
    let matches_filter = |clip: &model::Clip| {
        allowed_kinds.contains(&clip.kind)
            && target_kind.is_none_or(|kind| match kind {
                "image" => clip.kind == model::ClipKind::Image,
                "video" => clip.kind == model::ClipKind::Video,
                "both" => matches!(clip.kind, model::ClipKind::Image | model::ClipKind::Video),
                "audio" => clip.kind == model::ClipKind::Audio,
                "text" => clip.kind == model::ClipKind::Text,
                "shape" => clip.kind == model::ClipKind::Shape,
                "layer" => clip.kind == model::ClipKind::Layer,
                "any" => true,
                _ => false,
            })
            && target_track.is_none_or(|track| clip.track_id == track)
            && selected
                .as_ref()
                .is_none_or(|ids| ids.contains(clip.id.as_str()))
            && clip.start < end
            && clip.start + clip.duration > start
    };
    let in_compound_scope = |clip: &model::Clip| {
        if let Some(group) = compound {
            concat_project::compound::contains(clip, group)
        } else {
            !compound_nodes
                .keys()
                .any(|group| concat_project::compound::contains(clip, group))
        }
    };
    let mut by_id = HashMap::with_capacity(timeline.clips.len());
    for clip in &timeline.clips {
        if by_id.insert(clip.id.as_str(), clip.as_ref()).is_some() {
            return Err(refused(
                "Duplicate timeline clip IDs; validate the timeline before editing",
            ));
        }
    }
    let explicit = spec.get("clipIds");
    let mut targets = Vec::new();
    if let Some(values) = explicit {
        let values = values
            .as_array()
            .filter(|values| !values.is_empty() && values.len() <= MAX_BULK_CLIPS)
            .ok_or_else(|| {
                invalid(&format!(
                    "Supply 1 to {} eligible {label} clip IDs",
                    MAX_BULK_CLIPS
                ))
            })?;
        let mut seen = HashSet::with_capacity(values.len());
        for value in values {
            let id = value
                .as_str()
                .ok_or_else(|| invalid("Clip IDs must be strings"))?;
            if !seen.insert(id) {
                return Err(invalid("Duplicate clip ID"));
            }
            let clip = by_id.get(id).copied().ok_or_else(|| {
                refused(&format!(
                    "Target clip {id} no longer exists; inspect the timeline again"
                ))
            })?;
            if !allowed_kinds.contains(&clip.kind) {
                return Err(refused(&format!(
                    "Target clip {id} has unsupported kind {:?} for {label}",
                    clip.kind
                )));
            }
            if !editable.contains(clip.track_id.as_str()) {
                return Err(refused(&format!(
                    "Target clip {id} is on hidden or locked track {}",
                    clip.track_id
                )));
            }
            if !in_compound_scope(clip) {
                return Err(refused(&format!(
                    "Target clip {id} is outside the permitted compound boundary; supply its exact compoundGroupId"
                )));
            }
            if !eligible_target(clip) {
                return Err(refused(&format!(
                    "Target clip {id} is generated or otherwise protected for {label}"
                )));
            }
            if target.is_some() && !matches_filter(clip) {
                return Err(refused(&format!(
                    "Target clip {id} does not match the supplied target filter"
                )));
            }
            targets.push(id.to_owned());
        }
    } else if target.is_some() {
        for clip in &timeline.clips {
            if !matches_filter(clip) {
                continue;
            }
            if !editable.contains(clip.track_id.as_str()) {
                if selected_only {
                    return Err(refused(&format!(
                        "Selected target clip {} is on a hidden or locked track",
                        clip.id
                    )));
                }
                continue;
            }
            if !in_compound_scope(clip) {
                return Err(refused(&format!(
                    "Target filter includes clip {} outside the permitted compound boundary; narrow the filter or supply compoundGroupId",
                    clip.id
                )));
            }
            if !eligible_target(clip) {
                return Err(refused(&format!(
                    "Target filter includes generated or protected clip {} for {label}",
                    clip.id
                )));
            }
            targets.push(clip.id.clone());
            if targets.len() > MAX_BULK_CLIPS {
                return Err(refused(
                    "Target filter exceeds 8192 clips; narrow the scope",
                ));
            }
        }
        targets.sort_by(|left, right| {
            let a = by_id.get(left.as_str()).expect("resolved target");
            let b = by_id.get(right.as_str()).expect("resolved target");
            a.start.total_cmp(&b.start).then_with(|| a.id.cmp(&b.id))
        });
    } else {
        return Err(invalid("Supply clipIds or a target filter"));
    }
    if targets.is_empty() {
        return Err(invalid(&format!(
            "Target filter matched no eligible {label} clips"
        )));
    }
    Ok(targets)
}

fn native_command_target_allowed(clip: &model::Clip) -> bool {
    !clip.extra.contains_key("canvasOwner")
        && !clip.extra.contains_key("concatOverlayMember")
        && !clip.extra.contains_key("gpuCaptionSource")
        && !clip.extra.contains_key("captionWords")
        && clip
            .extra
            .get("captionPresetHidden")
            .and_then(Value::as_bool)
            != Some(true)
}

fn reported_view(
    before: &Value,
    result: Value,
    ids: &[String],
    _transaction: bool,
) -> Result<Reply, ApiError> {
    Ok(Reply::Document(
        json!({"productionReport":production_report(before,&result["project"],ids)}),
    ))
}
fn native_ids(commands: &Value) -> Result<Vec<String>, ApiError> {
    let mut ids = std::collections::BTreeSet::new();
    for command in commands
        .as_array()
        .ok_or_else(|| invalid("Missing commands"))?
    {
        if command["op"] == "insertMedia" {
            continue;
        }
        if matches!(command["op"].as_str(), Some("moveClips" | "dragClips")) {
            let moves = if command["op"] == "dragClips" {
                &command["request"]["moves"]
            } else {
                &command["moves"]
            };
            for row in moves.as_array().ok_or_else(|| invalid("Missing moves"))? {
                ids.insert(
                    row["clipId"]
                        .as_str()
                        .ok_or_else(|| invalid("Missing clip ID"))?
                        .to_owned(),
                );
            }
        } else if matches!(command["op"].as_str(), Some("splitClips" | "removeClips")) {
            let list = command["clipIds"]
                .as_array()
                .filter(|a| !a.is_empty() && a.len() <= 512)
                .ok_or_else(|| invalid("Expected 1–512 compound child IDs"))?;
            let mut seen = std::collections::HashSet::new();
            for value in list {
                let id = value.as_str().ok_or_else(|| invalid("Missing clip ID"))?;
                if !seen.insert(id) {
                    return Err(invalid("Duplicate clip ID"));
                }
                ids.insert(id.to_owned());
            }
        } else {
            ids.insert(
                command["clipId"]
                    .as_str()
                    .ok_or_else(|| invalid("Missing clip ID"))?
                    .to_owned(),
            );
        }
    }
    if ids.len() > MAX_BULK_CLIPS {
        return Err(invalid("Invalid native target count"));
    }
    Ok(ids.into_iter().collect())
}
fn number(v: &Value, min: f64, max: f64) -> Result<f64, ApiError> {
    v.as_f64()
        .filter(|n| n.is_finite() && *n >= min && *n <= max)
        .ok_or_else(|| invalid("Numeric value outside native bounds"))
}

fn title_style(base: &TextStyle, patch: &Value) -> Result<TextStyle, ApiError> {
    let mut value = serde_json::to_value(base).map_err(|e| ApiError::failed(e.to_string()))?;
    for (key, entry) in patch
        .as_object()
        .ok_or_else(|| invalid("Text style must be an object"))?
    {
        if matches!(key.as_str(), "color" | "strokeColor" | "background") {
            let color = entry
                .as_str()
                .ok_or_else(|| invalid("Expected hex color"))?;
            if !(key == "background" && color.is_empty())
                && !(matches!(color.len(), 7 | 9)
                    && color.starts_with('#')
                    && color[1..].bytes().all(|b| b.is_ascii_hexdigit()))
            {
                return Err(invalid("Use #RRGGBB or #RRGGBBAA"));
            }
        }
        if matches!(key.as_str(), "decoration" | "backdrop") && !entry.is_null() {
            let existing = if key == "decoration" {
                base.decoration.clone().unwrap_or_default()
            } else {
                base.backdrop
                    .clone()
                    .unwrap_or_else(concat_project::model::TextAccent::backdrop)
            };
            let mut merged =
                serde_json::to_value(existing).map_err(|e| ApiError::failed(e.to_string()))?;
            for (field, setting) in entry
                .as_object()
                .ok_or_else(|| invalid("Expected title accent object"))?
            {
                if merged.get(field).is_none() {
                    return Err(invalid("Unknown title accent control"));
                }
                merged[field] = setting.clone();
            }
            let accent: concat_project::model::TextAccent = serde_json::from_value(merged.clone())
                .map_err(|_| invalid("Invalid title accent"))?;
            let color = &accent.color;
            if !(matches!(color.len(), 7 | 9)
                && color.starts_with('#')
                && color[1..].bytes().all(|b| b.is_ascii_hexdigit()))
            {
                return Err(invalid("Use #RRGGBB or #RRGGBBAA for title accent"));
            }
            value[key] = merged;
            continue;
        }
        if key == "content" && entry.as_str().is_none_or(|s| s.trim().is_empty()) {
            return Err(invalid("Text cannot be blank"));
        }
        value[key] = entry.clone();
    }
    let style: TextStyle =
        serde_json::from_value(value).map_err(|e| invalid(&format!("Invalid text style: {e}")))?;
    Ok(style.tidy())
}

fn title_style_with_px(
    base: &TextStyle,
    patch: &Value,
    frame_height: u32,
) -> Result<TextStyle, ApiError> {
    let mut resolved = patch.clone();
    if let Some(px) = resolved.get("fontSizePx") {
        if resolved.get("fontSize").is_some() {
            return Err(invalid(
                "Supply either fontSizePx or normalized fontSize, not both",
            ));
        }
        let height = f64::from(frame_height).max(6.0);
        let px = number(px, 6.0, height)?;
        let normalized = px / height;
        if normalized < 0.005 {
            return Err(invalid(
                "fontSizePx resolves below the native minimum of 0.005 times frame height",
            ));
        }
        let fields = resolved
            .as_object_mut()
            .ok_or_else(|| invalid("Text style must be an object"))?;
        fields.remove("fontSizePx");
        fields.insert("fontSize".to_owned(), json!(normalized));
    }
    title_style(base, &resolved)
}

fn is_title(c: &model::Clip) -> bool {
    c.kind == model::ClipKind::Text
        && !c.extra.contains_key("canvasOwner")
        && !concat_project::caption_preview::caption_hidden(c)
        && !c.extra.contains_key("gpuCaptionSource")
        && !c.extra.contains_key("captionWords")
        && c.text
            .as_ref()
            .is_some_and(|t| !t.karaoke && t.karaoke_words.is_empty())
}
fn title_commands(id: &str, op: &Value) -> Result<Vec<Command>, ApiError> {
    let mut commands = Vec::new();
    if let Some(t) = op.get("transform") {
        commands.push(Command::SetClipTransform {
            clip_id: id.to_owned(),
            scale: t["scale"].as_f64(),
            offset_x: t["offsetX"].as_f64(),
            offset_y: t["offsetY"].as_f64(),
            rotation: t["rotation"].as_f64(),
            stretch_x: None,
            stretch_y: None,
        });
    }
    if let Some(keys) = op["keys"].as_array() {
        for key in keys {
            let mut raw = key.clone();
            raw["op"] = json!("setClipKey");
            raw["clipId"] = json!(id);
            let property = raw["property"]
                .as_str()
                .ok_or_else(|| invalid("Missing key property"))?;
            let (lo, hi) = match property {
                "scale" => (0.05, 8.0),
                "opacity" => (0.0, 1.0),
                "offsetX" | "offsetY" => (-3.0, 3.0),
                "rotation" => (-180.0, 180.0),
                _ => return Err(invalid("Unsupported title key")),
            };
            number(&raw["value"], lo, hi)?;
            if let Some(ease) = raw["ease"].as_array() {
                number(&ease[0], 0.0, 1.0)?;
                number(&ease[2], 0.0, 1.0)?;
                number(&ease[1], -10.0, 10.0)?;
                number(&ease[3], -10.0, 10.0)?;
            }
            let command = serde_json::from_value(raw)
                .map_err(|e| invalid(&format!("Invalid title key: {e}")))?;
            commands.push(command);
        }
    }
    Ok(commands)
}

pub fn adjustment_catalogue() -> Result<Value, ApiError> {
    let package = concat_effects::Catalogue::builtin()
        .get("concat.adjust")
        .ok_or_else(|| invalid("Native Adjust package unavailable"))?;
    let entries:Vec<_>=package.manifest.params.iter().map(|p|{
        let kind=match p.kind{ParamType::Float=>"scalar",ParamType::Wheel=>"wheel",ParamType::Curve=>"curve",_=>"unsupported"};
        let mut item=json!({"id":p.key,"name":p.label,"family":"adjustment","category":p.group,
            "type":kind,"min":p.min,"max":p.max,"default":p.default,"unit":p.unit,"step":p.step,
            "tool":"batch_edit","action":"bulk_color","reset":null});
        if p.kind==ParamType::Wheel{item["wheel"]=json!({"x":[-1,1],"y":[-1,1],"master":[p.min,p.max],"constraint":"unit disc"});}
        if p.kind==ParamType::Curve{item["curve"]=json!({"maxPoints":concat_effects::manifest::MAX_CURVE_POINTS,"coordinates":[0,1],"encoding":"array of {x,y}, strictly increasing x"});}
        item
    }).collect();
    Ok(json!(entries))
}

fn adjustment_chain(
    chain: &[AppliedFilter],
    settings: &Value,
) -> Result<Vec<AppliedFilter>, ApiError> {
    let package = concat_effects::Catalogue::builtin()
        .get("concat.adjust")
        .ok_or_else(|| invalid("Native Adjust package unavailable"))?;
    let fields = settings
        .as_object()
        .filter(|o| !o.is_empty() && o.len() <= 20)
        .ok_or_else(|| invalid("Supply native adjustment settings"))?;
    let mut next = chain.to_vec();
    if next.iter().filter(|e| e.id == "concat.adjust").count() > 1 {
        return Err(refused("Duplicate Adjust links; resolve in editor first"));
    }
    let index = next.iter().position(|e| e.id == "concat.adjust");
    let mut entry = index
        .map(|i| next[i].clone())
        .unwrap_or_else(|| AppliedFilter::new("concat.adjust"));
    for (key, value) in fields {
        let p = package
            .manifest
            .params
            .iter()
            .find(|p| p.key == *key)
            .ok_or_else(|| invalid("Unknown native adjustment key"))?;
        let prefix = format!("{key}.");
        if entry
            .keys
            .iter()
            .any(|(held, keys)| !keys.is_empty() && (held == key || held.starts_with(&prefix)))
        {
            return Err(refused(
                "Authored adjustment keyframes protected; edit them explicitly",
            ));
        }
        match p.kind {
            ParamType::Float => {
                if value.is_null() {
                    entry.params.remove(key);
                } else {
                    entry
                        .params
                        .insert(key.clone(), number(value, p.min, p.max)?);
                }
            }
            ParamType::Wheel => {
                let [x, y, m] = grading::wheel_keys(key);
                if value.is_null() {
                    for k in [&x, &y, &m] {
                        entry.params.remove(k);
                    }
                    continue;
                }
                let obj = value
                    .as_object()
                    .filter(|o| {
                        !o.is_empty()
                            && o.keys().all(|k| matches!(k.as_str(), "x" | "y" | "master"))
                    })
                    .ok_or_else(|| invalid("Wheel expects x, y, master"))?;
                let nx = if let Some(v) = obj.get("x") {
                    number(v, -1.0, 1.0)?
                } else {
                    entry.params.get(&x).copied().unwrap_or(0.0)
                };
                let ny = if let Some(v) = obj.get("y") {
                    number(v, -1.0, 1.0)?
                } else {
                    entry.params.get(&y).copied().unwrap_or(0.0)
                };
                if nx * nx + ny * ny > 1.00000001 {
                    return Err(invalid("Wheel puck must be inside unit disc"));
                }
                if obj.contains_key("x") {
                    entry.params.insert(x, nx);
                }
                if obj.contains_key("y") {
                    entry.params.insert(y, ny);
                }
                if let Some(v) = obj.get("master") {
                    entry.params.insert(m, number(v, p.min, p.max)?);
                }
            }
            ParamType::Curve => {
                grading::clear_curve(&mut entry.params, key);
                if value.is_null() {
                    continue;
                }
                let points = value
                    .as_array()
                    .filter(|a| (2..=concat_effects::manifest::MAX_CURVE_POINTS).contains(&a.len()))
                    .ok_or_else(|| invalid("Curve needs 2–8 points or null reset"))?;
                let mut prev = -1.0;
                for (i, point) in points.iter().enumerate() {
                    if !point
                        .as_object()
                        .is_some_and(|o| o.len() == 2 && o.contains_key("x") && o.contains_key("y"))
                    {
                        return Err(invalid("Curve point requires x and y"));
                    }
                    let x = number(&point["x"], 0.0, 1.0)?;
                    let y = number(&point["y"], 0.0, 1.0)?;
                    if x <= prev {
                        return Err(invalid("Curve x coordinates must be strictly increasing"));
                    }
                    prev = x;
                    if grading::set_curve_point(&mut entry.params, key, i as i32, x, y).is_none() {
                        return Err(invalid("Native curve rejected point"));
                    }
                }
            }
            _ => return Err(invalid("Unsupported native adjustment parameter type")),
        }
    }
    if let Some(i) = index {
        // Remove an empty active default link; keep bypassed links and keys.
        if entry.params.is_empty() && entry.keys.is_empty() && entry.enabled {
            next.remove(i);
        } else {
            next[i] = entry;
        }
    } else if !entry.params.is_empty() {
        next.insert(0, entry);
    }
    Ok(next)
}

#[derive(Clone, Debug, Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScopedAdjustment {
    pub scale: Option<f64>,
    pub x: Option<f64>,
    pub y: Option<f64>,
    pub rotation: Option<f64>,
    pub opacity: Option<f64>,
    pub flip_h: Option<bool>,
    pub flip_v: Option<bool>,
}
impl ScopedAdjustment {
    pub fn valid(&self, canvas: bool) -> bool {
        let bounded = |v: Option<f64>, lo: f64, hi: f64| {
            v.is_none_or(|x| x.is_finite() && (lo..=hi).contains(&x))
        };
        let transform = self.scale.is_some() || self.x.is_some() || self.y.is_some();
        let other = self.rotation.is_some()
            || self.opacity.is_some()
            || self.flip_h.is_some()
            || self.flip_v.is_some();
        (transform || other)
            && (!canvas || !other)
            && bounded(self.scale, 0.05, 8.0)
            && bounded(self.x, -1.0, 1.0)
            && bounded(self.y, -1.0, 1.0)
            && bounded(self.rotation, -180.0, 180.0)
            && bounded(self.opacity, 0.0, 1.0)
    }
    pub fn commands(&self, clip: &Clip, canvas: bool) -> Vec<Command> {
        if canvas
            && (clip.kind != ClipKind::Video
                || concat_project::canvas_viewport::Viewport::of(clip).is_none())
        {
            return Vec::new();
        }
        let changed = |v: Option<f64>, old: f64, key: KeyProperty| {
            v.filter(|n| !clip.is_keyed(key) && (*n - old).abs() > 1e-9)
        };
        let scale = changed(self.scale, clip.scale, KeyProperty::Scale);
        let offset_x = changed(self.x, clip.offset_x, KeyProperty::OffsetX);
        let offset_y = changed(self.y, clip.offset_y, KeyProperty::OffsetY);
        let rotation = changed(self.rotation, clip.rotation, KeyProperty::Rotation);
        let mut commands = Vec::new();
        if scale.is_some() || offset_x.is_some() || offset_y.is_some() || rotation.is_some() {
            commands.push(Command::SetClipTransform {
                clip_id: clip.id.clone(),
                scale,
                offset_x,
                offset_y,
                rotation,
                stretch_x: None,
                stretch_y: None,
            });
        }
        let opacity = changed(self.opacity, clip.opacity, KeyProperty::Opacity);
        let flip_h = self.flip_h.filter(|v| *v != clip.flip_h);
        let flip_v = self.flip_v.filter(|v| *v != clip.flip_v);
        if opacity.is_some() || flip_h.is_some() || flip_v.is_some() {
            commands.push(Command::UpdateClip {
                clip_id: clip.id.clone(),
                patch: ClipPatch {
                    opacity,
                    flip_h,
                    flip_v,
                    ..Default::default()
                },
            });
        }
        commands
    }
}

pub fn canvas_override(
    number: u32,
    settings: Option<&Value>,
) -> Result<concat_project::canvas_preset::Config, ApiError> {
    let config = canvas_config(number, settings)?;
    if config.background == "adaptive" {
        return Err(refused(
            "Adaptive Canvas requires original-source color extraction",
        ));
    }
    Ok(config)
}
fn canvas_config(
    number: u32,
    settings: Option<&Value>,
) -> Result<concat_project::canvas_preset::Config, ApiError> {
    use concat_project::canvas_preset::{ACTIVE_PRESETS, Config};
    if !ACTIVE_PRESETS.contains(&number) {
        return Err(invalid("Unknown or retired Canvas preset"));
    }
    let mut config =
        Config::editor_default(number).ok_or_else(|| invalid("Unknown Canvas preset"))?;
    if let Some(settings) = settings {
        let fields = settings
            .as_object()
            .filter(|o| !o.is_empty())
            .ok_or_else(|| invalid("Canvas settings must be a nonempty object"))?;
        let mut value =
            serde_json::to_value(&config).map_err(|e| ApiError::failed(e.to_string()))?;
        let mut picture_size = None;
        if fields.contains_key("pictureSize") && fields.contains_key("foreground") {
            return Err(invalid(
                "Use pictureSize or explicit foreground coordinates, not both",
            ));
        }
        for (key, field) in fields {
            match key.as_str() {
                "pictureSize" => {
                    picture_size = Some(
                        field
                            .as_f64()
                            .ok_or_else(|| invalid("pictureSize must be numeric"))?,
                    )
                }
                "foreground" => {
                    let rect = field
                        .as_object()
                        .filter(|o| !o.is_empty())
                        .ok_or_else(|| invalid("foreground must be a nonempty object"))?;
                    for (name, coordinate) in rect {
                        let slot = value["foreground"]
                            .get_mut(name)
                            .ok_or_else(|| invalid("Unknown foreground coordinate"))?;
                        *slot = coordinate.clone();
                    }
                }
                "radius" | "borderColor" | "borderWidth" | "background" | "patternIntensity"
                | "patternDensity" | "patternSize" | "lightingSpread" | "patternOpacity"
                | "blur" | "backgroundColor" | "backgroundTint" | "tintOpacity"
                | "shadowOpacity" | "shadowOffset" | "shadowColor" | "matBottom" | "matColor"
                | "rotation" | "derivativeOpacity" => {
                    let slot = value
                        .get_mut(key)
                        .ok_or_else(|| invalid("Unknown Canvas control"))?;
                    *slot = field.clone();
                }
                _ => return Err(invalid("Unknown or protected Canvas setting")),
            }
        }
        config = Config::from_json(&value.to_string()).map_err(|e| invalid(&e))?;
        if let Some(size) = picture_size {
            config.set_picture_size(size).map_err(|e| invalid(&e))?;
        }
        config.validate().map_err(|e| invalid(&e))?;
    }
    Ok(config)
}

use concat_project::{
    canvas_motion::CanvasMotionPreset, motion_preset::MotionPreset, motion_wire::recipe,
    physics_motion::PhysicsPreset,
};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MotionKind {
    Basic(MotionPreset),
    Physics(PhysicsPreset),
    Canvas(CanvasMotionPreset),
}

/// Favorites retain the original physics/basic indexes, then the Canvas Motion pack
/// and its three animation-only camera moves. IDs, rather than row numbers, are persisted.
pub fn animation_favourite_id(index: i32) -> Option<&'static str> {
    concat_project::unified_motion::preset_id(index)
}
/// Translate the global Animations-tab row to its native Canvas Motion index.
pub fn canvas_preset_index(index: i32) -> Option<i32> {
    match index {
        9..=29 => Some(index - 9),
        45..=61 => Some(index - 24),
        _ => None,
    }
}

pub fn animation_from_index(index: i32) -> Option<MotionKind> {
    match index {
        0..=5 => PhysicsPreset::from_index(index).map(MotionKind::Physics),
        6 => Some(MotionKind::Basic(MotionPreset::PushIn)),
        7 => Some(MotionKind::Basic(MotionPreset::PanRight)),
        8 => Some(MotionKind::Basic(MotionPreset::FadeIn)),
        30..=36 => PhysicsPreset::from_index(index - 24).map(MotionKind::Physics),
        37 => Some(MotionKind::Basic(MotionPreset::PushOut)),
        38 => Some(MotionKind::Basic(MotionPreset::PanLeft)),
        39 => Some(MotionKind::Basic(MotionPreset::PanUp)),
        40 => Some(MotionKind::Basic(MotionPreset::PanDown)),
        41 => Some(MotionKind::Basic(MotionPreset::FadeOut)),
        42 => Some(MotionKind::Basic(MotionPreset::RotateLeft)),
        43 => Some(MotionKind::Basic(MotionPreset::RotateRight)),
        44 => Some(MotionKind::Basic(MotionPreset::OpacityPulse)),
        _ => None,
    }
}
/// All motion families are independent of Canvas layouts. Generated companion
/// and overlay layers are not independent animation targets.
pub fn animation_allowed(clip: &Clip, _preset: MotionKind) -> bool {
    !clip.extra.contains_key("canvasOwner") && !clip.extra.contains_key("concatOverlayMember")
}

pub fn motion_id(preset: MotionKind) -> &'static str {
    match preset {
        MotionKind::Physics(p) => p.id(),
        MotionKind::Basic(p) => p.id(),
        MotionKind::Canvas(p) => p.id(),
    }
}

/// Validate transition parameters against the same package catalogue used by the GUI.
pub fn transition_overrides(
    id: &str,
    settings: Option<&Value>,
    intensity: Option<&Value>,
) -> Result<(Option<f64>, std::collections::BTreeMap<String, f64>), ApiError> {
    let package = concat_effects::Catalogue::builtin()
        .get(id)
        .filter(|p| {
            p.id() == id
                && p.kind() == concat_effects::manifest::Kind::Transition
                && gpu_catalogue_has("transitions", id)
        })
        .ok_or_else(|| invalid("Unknown or unsupported GPU transition preset"))?;
    if id == "concat.cross-dissolve" && intensity.is_some() {
        return Err(invalid("Pure Cross Dissolve has no intensity control"));
    }
    if id == "concat.blur-dissolve" && intensity.is_some() {
        return Err(invalid(
            "Blur Dissolve uses its existing settings.strength control (0..100)",
        ));
    }
    let intensity = intensity
        .map(|v| {
            v.as_f64()
                .filter(|n| n.is_finite() && (0.0..=1.0).contains(n))
                .ok_or_else(|| invalid("Transition intensity must be 0..1"))
        })
        .transpose()?;
    let mut params = std::collections::BTreeMap::new();
    if let Some(settings) = settings {
        let fields = settings
            .as_object()
            .filter(|m| !m.is_empty())
            .ok_or_else(|| invalid("Transition settings must be a nonempty object"))?;
        for (key, value) in fields {
            let param = package
                .manifest
                .params
                .iter()
                .find(|p| p.key == *key && key != "intensity")
                .ok_or_else(|| {
                    invalid("Unknown transition parameter; use top-level intensity for strength")
                })?;
            let v = value
                .as_f64()
                .filter(|n| n.is_finite() && *n >= param.min && *n <= param.max)
                .ok_or_else(|| invalid("Transition parameter outside native bounds"))?;
            let valid = match param.kind {
                ParamType::Float => {
                    !matches!(key.as_str(), "direction" | "reverse" | "easing") || v.fract() == 0.0
                }
                ParamType::Int => v.fract() == 0.0,
                ParamType::Bool => v == 0.0 || v == 1.0,
                ParamType::Enum => param.values.contains(&v),
                _ => false,
            };
            if !valid {
                return Err(invalid(
                    "Invalid discrete or unsupported transition parameter",
                ));
            }
            params.insert(key.clone(), v);
        }
    }
    Ok((intensity, params))
}

pub fn effect_overrides(
    id: &str,
    settings: Option<&Value>,
) -> Result<std::collections::BTreeMap<String, f64>, ApiError> {
    if concat_effects::cinematic_luts::contains(id) && gpu_catalogue_has("video_effects", id) {
        let intensity = match settings {
            None => 75.0,
            Some(value) => value
                .as_object()
                .filter(|o| o.len() == 1)
                .and_then(|o| o.get("intensity"))
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite() && (0.0..=100.0).contains(v))
                .ok_or_else(|| invalid("Cinematic LUT accepts only intensity 0–100"))?,
        };
        return Ok(std::collections::BTreeMap::from([(
            "intensity".into(),
            intensity,
        )]));
    }
    let package = concat_effects::Catalogue::builtin()
        .get(id)
        .filter(|p| {
            p.id() == id
                && p.kind() == concat_effects::manifest::Kind::Effect
                && gpu_catalogue_has("video_effects", id)
        })
        .ok_or_else(|| invalid("Unknown or unsupported GPU effect preset"))?;
    let mut overrides = std::collections::BTreeMap::new();
    if let Some(settings) = settings {
        let fields = settings
            .as_object()
            .filter(|o| !o.is_empty())
            .ok_or_else(|| invalid("Effect settings must be a nonempty object"))?;
        for (key, value) in fields {
            if id == "concat.animation-motion-blur" && key != "strength" {
                return Err(invalid("Animation blur motion is derived automatically"));
            }
            let param = package
                .manifest
                .params
                .iter()
                .find(|p| p.key == *key)
                .ok_or_else(|| invalid("Unknown effect parameter"))?;
            let v = value
                .as_f64()
                .filter(|v| v.is_finite() && *v >= param.min && *v <= param.max)
                .ok_or_else(|| {
                    invalid("Effect parameter must be numeric and within native bounds")
                })?;
            let valid = match param.kind {
                ParamType::Float => true,
                ParamType::Int => v.fract() == 0.0,
                ParamType::Bool => v == 0.0 || v == 1.0,
                ParamType::Enum => param.values.contains(&v),
                _ => false,
            };
            if !valid {
                return Err(invalid(
                    "Unsupported compound/color control or invalid discrete parameter",
                ));
            }
            overrides.insert(key.clone(), v);
        }
    }
    Ok(overrides)
}

pub fn effect_chain_edit(
    chain: &[AppliedFilter],
    base: &AppliedFilter,
    overrides: &std::collections::BTreeMap<String, f64>,
    remove: bool,
    seed: u64,
) -> Option<Vec<AppliedFilter>> {
    let id = base.id.as_str();
    let particle = id.starts_with("concat.particles-");
    let same = |e: &AppliedFilter| e.id == id;
    let mut next = chain.to_vec();
    if remove {
        // Explicit removal is limited to this ID and protects authored effect keys.
        if chain.iter().filter(|e| same(e)).any(|e| !e.keys.is_empty()) {
            return None;
        }
        next.retain(|e| !same(e));
    } else {
        // Never collapse authored duplicate tracks or replace a keyed particle with another preset.
        if chain.iter().filter(|e| same(e)).count() > 1 {
            return None;
        }
        if particle
            && chain
                .iter()
                .any(|e| e.id.starts_with("concat.particles-") && !same(e) && !e.keys.is_empty())
        {
            return None;
        }
        let mut entry = chain
            .iter()
            .find(|e| same(e))
            .cloned()
            .unwrap_or_else(|| base.clone());
        if overrides
            .keys()
            .any(|key| entry.keys.get(key).is_some_and(|keys| !keys.is_empty()))
        {
            return None;
        }
        entry
            .params
            .extend(overrides.iter().map(|(k, v)| (k.clone(), *v)));
        if particle && !entry.params.contains_key("seed") {
            entry.params.insert("seed".into(), (seed % 65536) as f64);
        }
        if !concat_project::particle_validation::valid(&entry) {
            return None;
        }
        model::upsert_effect(&mut next, entry);
    }
    (next != chain).then_some(next)
}

pub fn animation_override(
    mut settings: concat_project::animation_settings::Settings,
    overrides: &Value,
    canvas: bool,
) -> Result<concat_project::animation_settings::Settings, ApiError> {
    let fields = overrides
        .as_object()
        .filter(|o| !o.is_empty())
        .ok_or_else(|| invalid("settings must be a nonempty object"))?;
    let mut controls = if canvas {
        serde_json::to_value(settings.canvas)
    } else {
        serde_json::to_value(settings.physics)
    }
    .map_err(|e| ApiError::failed(e.to_string()))?;
    for (key, value) in fields {
        if canvas && key == "corners" {
            settings.corners = value
                .as_f64()
                .ok_or_else(|| invalid("corners must be numeric"))?;
        } else if !canvas && key == "auto_fit" {
            settings.canvas.auto_fit = value
                .as_bool()
                .ok_or_else(|| invalid("auto_fit must be boolean"))?;
        } else {
            let entry = controls
                .get_mut(key)
                .ok_or_else(|| invalid("Unknown or incompatible animation setting"))?;
            *entry = value.clone();
        }
    }
    if canvas {
        settings.canvas = serde_json::from_value(controls)
            .map_err(|e| invalid(&format!("Invalid Canvas Motion setting: {e}")))?;
    } else {
        settings.physics = serde_json::from_value(controls)
            .map_err(|e| invalid(&format!("Invalid Basic/Physics setting: {e}")))?;
    }
    if !settings.valid() {
        return Err(invalid("Animation settings out of native range"));
    }
    Ok(settings)
}

pub fn gpu_effect_preset(id: &str) -> Option<AppliedFilter> {
    // Never advertise an effect unless both the catalogue and the worker
    // support it. Values are deliberately non-neutral and within the worker's
    // validated parameter bounds (Exposure +/-4 EV; Contrast +/-100).
    let mut entry = AppliedFilter::new(id);
    match id {
        "concat.exposure" => {
            entry.params.insert("stops".to_owned(), 0.5);
        }
        "concat.contrast" => {
            entry.params.insert("amount".to_owned(), 25.0);
        }
        _ => return None,
    }
    Some(entry)
}

const FPS: f64 = 30.0;

#[derive(Clone, Copy)]
struct CutSpan {
    start: i64,
    end: i64,
}

impl CutSpan {
    fn overlaps(self, other: Self) -> bool {
        self.start < other.end && other.start < self.end
    }
}

fn frame(seconds: f64) -> i64 {
    (seconds * FPS).round_ties_even() as i64
}

/// The worker centers a native fade when the incoming clip has source
/// frames before the cut. A legacy transition starts on the cut itself.
fn transition_span(previous: &Clip, incoming: &Clip, duration: f64, native: bool) -> CutSpan {
    let cut = frame(incoming.start);
    let room = (frame(previous.start + previous.duration) - frame(previous.start))
        .min(frame(incoming.start + incoming.duration) - cut);
    if !native {
        return CutSpan {
            start: cut,
            end: cut + frame(duration),
        };
    }
    let length = duration.min(room as f64 / FPS);
    let mut head = length / 2.0;
    if incoming.kind == ClipKind::Video {
        head = head.min(incoming.source_start / incoming.speed);
    }
    if head < 0.5 / FPS {
        head = 0.0;
    }
    let start = (cut as f64 - head * FPS).round() as i64;
    CutSpan {
        start,
        end: start + (length * FPS).round() as i64,
    }
}

fn gpu_catalogue_ids(category: &str) -> &[serde_json::Value] {
    static PROFILE: std::sync::OnceLock<serde_json::Value> = std::sync::OnceLock::new();
    let profile = PROFILE.get_or_init(|| {
        serde_json::from_str(include_str!(
            "../../../../../cloud_render/scenebuilder/hybrid/gpu_ui_capabilities.json"
        ))
        .expect("GPU compatibility catalogue must be valid JSON")
    });
    profile[category].as_array().map_or(&[], Vec::as_slice)
}

pub fn gpu_catalogue_has(category: &str, id: &str) -> bool {
    gpu_catalogue_ids(category)
        .iter()
        .any(|item| item.as_str() == Some(id))
}

pub fn saved_catalogue(family: &str, settings: bool) -> Result<Value, ApiError> {
    let mut rows = Vec::new();
    match family {
        "typography" | "font" | "text-position" | "text-motion" | "text-highlight"
        | "text-hierarchy" | "text-decoration" | "text-backdrop" => {
            return crate::typography::catalogue(family, settings);
        }
        "adjustment" => return adjustment_catalogue(),
        "animation" => {
            for i in 0..=61 {
                use concat_project::unified_motion::{self, Phase};
                if let Some(id) = unified_motion::preset_id(i) {
                    let phases = [Phase::In, Phase::Out, Phase::Combo]
                        .into_iter()
                        .filter(|p| unified_motion::compatible(i, *p))
                        .map(Phase::name)
                        .collect::<Vec<_>>();
                    rows.push(json!({"id":id,"presetIndex":i,"tool":"bulk_animation","mode":"unified","phases":phases,
                    "supportedModes":["unified","unified_random","unified_favorites","unified_remove"],
                    "timing":"automatic","minimumRelativeScale":1.0,"comboMaximumSeconds":7.0,
                    "settings":{"phase":match i{8=>"in",41=>"out",_=>"combo"}},
                    "family":if canvas_preset_index(i).is_some(){"canvas-motion"}else if id.starts_with("physics."){"physics"}else{"basic"}}));
                }
            }
        }
        "canvas" => {
            for n in concat_project::canvas_preset::ACTIVE_PRESETS {
                if let Ok(config) = canvas_config(n, None) {
                    let mut row = json!({"id":format!("canvas:{n}"),"presetNumber":n,"tool":"bulk_canvas","mode":"apply","adaptive":config.background=="adaptive"});
                    if settings {
                        // The catalogue is an executable contract: expose only controls
                        // accepted by both the MCP schema and canvas_override.
                        let mut controls = serde_json::to_value(config)
                            .map_err(|e| ApiError::failed(e.to_string()))?;
                        let fields = controls
                            .as_object_mut()
                            .ok_or_else(|| invalid("Invalid native Canvas settings"))?;
                        fields.retain(|key, _| {
                            matches!(
                                key.as_str(),
                                "foreground"
                                    | "radius"
                                    | "borderColor"
                                    | "borderWidth"
                                    | "background"
                                    | "patternIntensity"
                                    | "patternDensity"
                                    | "patternSize"
                                    | "lightingSpread"
                                    | "patternOpacity"
                                    | "blur"
                                    | "backgroundColor"
                                    | "backgroundTint"
                                    | "tintOpacity"
                                    | "shadowOpacity"
                                    | "shadowOffset"
                                    | "shadowColor"
                                    | "matBottom"
                                    | "matColor"
                                    | "rotation"
                                    | "derivativeOpacity"
                            )
                        });
                        row["settings"] = controls;
                    }
                    rows.push(row);
                }
            }
        }
        "transition" | "effect" | "particle" => {
            let transition = family == "transition";
            let kind = if transition {
                concat_effects::manifest::Kind::Transition
            } else {
                concat_effects::manifest::Kind::Effect
            };
            for p in concat_effects::Catalogue::builtin().packages().filter(|p| {
                p.kind() == kind
                    || (family == "effect" && concat_effects::cinematic_luts::contains(p.id()))
            }) {
                let id = p.id();
                let particle = id.starts_with("concat.particles-");
                if !gpu_catalogue_has(
                    if transition {
                        "transitions"
                    } else {
                        "video_effects"
                    },
                    id,
                ) || (family == "particle" && !particle)
                    || (family == "effect" && particle)
                {
                    continue;
                }
                let mut row = json!({"id":id,"name":p.manifest.effect.name,"tool":if transition{"bulk_transition"}else{"bulk_effects"},"mode":if particle{"particle"}else{"apply"}});
                if transition {
                    row["customSettingsSupported"] = json!(true);
                    if !matches!(id, "concat.cross-dissolve" | "concat.blur-dissolve") {
                        row["intensityRange"] = json!([0.0, 1.0]);
                    }
                }
                if settings {
                    row["parameters"]=json!(p.manifest.params.iter().filter(|param|id!="concat.animation-motion-blur"||param.key=="strength").map(|p|json!({"key":p.key,"min":p.min,"max":p.max,"default":p.default,"label":p.label,"values":p.values,"scalarOverrideSupported":!p.kind.is_compound() && p.kind!=ParamType::Color && (!transition || p.key!="intensity")})).collect::<Vec<_>>());
                }
                if concat_effects::cinematic_luts::contains(id) {
                    row["category"] = json!("Cinematic LUTs");
                    if settings {
                        row["parameters"] = json!([{"key":"intensity","label":"Intensity","min":0,"max":100,"default":75,"unit":"%","scalarOverrideSupported":true}]);
                    }
                }
                rows.push(row);
            }
        }
        _ => {
            return Err(refused(
                "Caption styles require live configuration; use native text operations",
            ));
        }
    }
    Ok(json!(rows))
}
// Stable per-clip selection for repeatable candidate replay. Avoid adjacent
// repeats where another eligible native preset exists.
fn deterministic_pick<T: PartialEq + Copy>(
    pool: &[T],
    salt: &str,
    clip: &str,
    previous: Option<T>,
) -> Option<T> {
    if pool.is_empty() {
        return None;
    }
    let hash = salt
        .bytes()
        .chain([0xff])
        .chain(clip.bytes())
        .fold(0xcbf29ce484222325u64, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x100000001b3)
        });
    let first = (hash % pool.len() as u64) as usize;
    (0..pool.len())
        .map(|n| pool[(first + n) % pool.len()])
        .find(|p| Some(*p) != previous)
        .or(Some(pool[first]))
}
fn stable_project_seed(project: &Value) -> Result<u64, ApiError> {
    let bytes = serde_json::to_vec(project).map_err(|e| ApiError::failed(e.to_string()))?;
    Ok(bytes.into_iter().fold(0xcbf29ce484222325u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x100000001b3)
    }))
}
fn starred(prefs: &Value, key: &str, id: &str) -> bool {
    prefs[key]
        .as_array()
        .is_some_and(|items| items.iter().any(|v| v.as_str() == Some(id)))
}
/// Explicit entrance/exit slots reuse native preset generators and ordinary
/// editable keys. An interior neutral anchor prevents a jump between slots.
#[derive(Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MotionSlot {
    preset_index: i32,
    duration_seconds: f64,
    settings: Option<Value>,
    #[serde(default)]
    smart: bool,
}
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MotionPair {
    #[serde(rename = "in")]
    entrance: Option<MotionSlot>,
    #[serde(rename = "out")]
    exit: Option<MotionSlot>,
}

fn slot_preset(index: i32) -> Option<MotionKind> {
    // The three camera moves are whole-shot Combo gestures, never IN/OUT slots.
    if (59..=61).contains(&index) {
        return None;
    }
    if let Some(n) = canvas_preset_index(index) {
        CanvasMotionPreset::from_index(n).map(MotionKind::Canvas)
    } else {
        animation_from_index(index)
    }
}
fn slot_frames(slot: &MotionSlot, frame: f64) -> Result<f64, ApiError> {
    if !slot.duration_seconds.is_finite() || !(0.1..=3600.0).contains(&slot.duration_seconds) {
        return Err(invalid(
            "IN/OUT duration must be between 0.1 and 3600 seconds",
        ));
    }
    Ok((slot.duration_seconds / frame).round().max(2.0))
}
fn compose_motion_slot(
    base: &Clip,
    slot: &MotionSlot,
    frame: f64,
    frames: f64,
    first: f64,
    entrance: bool,
) -> Result<Vec<model::ClipKey>, ApiError> {
    let preset =
        slot_preset(slot.preset_index).ok_or_else(|| invalid("Unknown IN/OUT animation preset"))?;
    if slot.smart {
        if !matches!(preset, MotionKind::Canvas(_)) {
            return Err(invalid("Smart slots require a Canvas motion preset index"));
        }
        if slot.settings.as_ref().is_some_and(|v| {
            [
                "duration",
                "duration_seconds",
                "auto_fit",
                "blur",
                "corners",
            ]
            .iter()
            .any(|key| v.get(*key).is_some())
        }) {
            return Err(invalid(
                "Smart slot duration is set by durationSeconds; background and mask are independent",
            ));
        }
        let mut controls = smart_motion_override(
            concat_project::canvas_motion::CanvasMotionControls::smart_defaults(),
            slot.settings.as_ref(),
        )?;
        let extra = smart_motion_extra_override(Default::default(), slot.settings.as_ref())?;
        controls.auto_fit = false;
        controls.duration_seconds = frames * frame;
        if controls.delay_seconds >= controls.duration_seconds - 2.0 * frame
            && controls.delay_seconds > 0.0
        {
            return Err(invalid(
                "Smart slot delay leaves fewer than three visible frames",
            ));
        }
        controls.duration_seconds -= controls.delay_seconds;
        // Keep native slot composition and neutral anchor logic below.
        let mut local = base.clone();
        local.duration = (frames + 1.0) * frame;
        local.keys.clear();
        let MotionKind::Canvas(p) = preset else {
            unreachable!()
        };
        let generated = p
            .smart_keys_with(&local, frame, controls, extra)
            .map_err(|_| refused("Smart slot cannot generate keys"))?;
        return compose_generated_slot(
            base,
            preset,
            generated,
            local.duration,
            frame,
            frames,
            first,
            entrance,
        );
    }
    if !animation_allowed(base, preset) {
        return Err(refused(
            "Generated companion and overlay layers are protected",
        ));
    }
    let mut settings = concat_project::animation_settings::Settings::default();
    if let Some(value) = &slot.settings {
        if [
            "duration",
            "duration_seconds",
            "auto_fit",
            "blur",
            "corners",
        ]
        .iter()
        .any(|key| value.get(*key).is_some())
        {
            return Err(invalid(
                "IN/OUT uses slot durationSeconds; blur and corners are single-apply Canvas styling controls",
            ));
        }
        settings = animation_override(settings, value, matches!(preset, MotionKind::Canvas(_)))?;
    }
    let mut local = base.clone();
    local.duration = (frames + 1.0) * frame;
    local.keys.clear();
    // The explicit slot duration is authoritative. Native family strengths,
    // speed and style are still generated by the original preset functions.
    let generated = match preset {
        MotionKind::Basic(p) => p
            .keys_with(
                &local,
                frame,
                settings.physics.strength,
                1.0,
                settings.physics.speed,
            )
            .map(|v| v.0),
        MotionKind::Physics(p) => {
            let mut a = settings.physics;
            a.duration = 1.0;
            p.keys_with(&local, frame, a).map(|v| v.0)
        }
        MotionKind::Canvas(p) => {
            let mut a = settings.canvas;
            a.auto_fit = false;
            a.duration_seconds = frames * frame;
            // Keep explicit inner timing controls within the phase window.
            if a.delay_seconds > 0.0 {
                if a.delay_seconds >= a.duration_seconds - 2.0 * frame {
                    return Err(invalid(
                        "Canvas delay leaves fewer than three motion frames",
                    ));
                }
                a.duration_seconds -= a.delay_seconds;
            }
            if slot
                .settings
                .as_ref()
                .is_none_or(|v| v.get("entry_seconds").is_none())
            {
                a.entry_seconds = (a.duration_seconds * 0.25).max(frame);
            }
            if slot
                .settings
                .as_ref()
                .is_none_or(|v| v.get("exit_seconds").is_none())
            {
                a.exit_seconds = (a.duration_seconds * 0.25).max(frame);
            }
            p.keys(&local, frame, a)
        }
    }
    .map_err(|_| refused("IN/OUT preset cannot generate keys for this clip"))?;
    compose_generated_slot(
        base,
        preset,
        generated,
        local.duration,
        frame,
        frames,
        first,
        entrance,
    )
}
fn compose_generated_slot(
    base: &Clip,
    preset: MotionKind,
    generated: Vec<model::ClipKey>,
    local_duration: f64,
    frame: f64,
    frames: f64,
    first: f64,
    entrance: bool,
) -> Result<Vec<model::ClipKey>, ApiError> {
    let mut result = Vec::new();
    for property in [
        KeyProperty::Scale,
        KeyProperty::OffsetX,
        KeyProperty::OffsetY,
        KeyProperty::Rotation,
        KeyProperty::Opacity,
    ] {
        let mut keys: Vec<_> = generated
            .iter()
            .filter(|k| k.property == property)
            .copied()
            .collect();
        if keys.is_empty() {
            continue;
        }
        keys.sort_by(|a, b| a.at.total_cmp(&b.at));
        let neutral = base.value_at(property, 0.0);
        let start_delta = (keys[0].value - neutral).abs();
        let end_delta = (keys.last().expect("nonempty").value - neutral).abs();
        // If a native preset travels away from neutral, reverse it for IN;
        // likewise reverse toward-neutral presets for OUT.
        let reverse = if entrance {
            start_delta < end_delta
        } else {
            end_delta < start_delta
        };
        let last = keys.last().expect("nonempty").at;
        let initial = keys[0].at;
        let span = last - initial;
        if span <= 0.0 {
            return Err(refused("IN/OUT preset has no active timing span"));
        }
        let original = keys.clone();
        if reverse {
            keys.reverse();
            for (i, k) in keys.iter_mut().enumerate() {
                let source = original.len() - 1 - i;
                k.at = (last - k.at) / span;
                k.ease = if i == 0 {
                    model::KeyEase::LINEAR
                } else {
                    let [x1, y1, x2, y2] = original[source + 1].ease.0;
                    model::KeyEase([1.0 - x2, 1.0 - y2, 1.0 - x1, 1.0 - y1])
                };
            }
        } else {
            for k in &mut keys {
                k.at = (k.at - initial) / span;
            }
        }
        // Leave all authored properties untouched. Only generated channels
        // return to the original transform at the edge toward the middle.
        if entrance {
            keys.last_mut().expect("nonempty").value = neutral;
        } else {
            keys[0].value = neutral;
        }
        // Native Basic speed can shorten the active interval. Do not stretch
        // it back to the entire phase: hold neutral for the remaining time.
        let active = if matches!(preset, MotionKind::Basic(_)) {
            (span * local_duration / frame).round().clamp(1.0, frames)
        } else {
            frames
        };
        let offset = if entrance { 0.0 } else { frames - active };
        if active < frames {
            let mut anchor = if entrance {
                *keys.last().expect("nonempty")
            } else {
                keys[0]
            };
            anchor.value = neutral;
            anchor.ease = model::KeyEase::LINEAR;
            if entrance {
                anchor.at = 1.0;
            } else {
                anchor.at = 0.0;
            }
            for k in &mut keys {
                k.at = (first + offset + k.at * active) * frame / base.duration;
            }
            anchor.at = (first + anchor.at * frames) * frame / base.duration;
            if entrance {
                keys.push(anchor);
            } else {
                keys.insert(0, anchor);
            }
        } else {
            for k in &mut keys {
                k.at = (first + k.at * frames) * frame / base.duration;
            }
        }
        result.extend(keys);
    }
    if result.is_empty() {
        return Err(refused("No supported native IN/OUT keys"));
    }
    Ok(result)
}
// Omitted slots retain the independently configured opposite phase.
// Explicit null removes a slot; an old single-preset animation is not
// treated as a pair. The caller still checks generated key ownership.
fn merged_motion_slots(previous: Option<&Value>, patch: &Value) -> Result<Value, ApiError> {
    let input = patch
        .as_object()
        .filter(|m| !m.is_empty())
        .ok_or_else(|| invalid("Supply an IN or OUT slot"))?;
    let mut merged = previous
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    for (key, value) in input {
        if !matches!(key.as_str(), "in" | "out") {
            return Err(invalid("Unknown animation slot"));
        }
        if value.is_null() {
            merged.remove(key);
        } else {
            merged.insert(key.clone(), value.clone());
        }
    }
    let value = Value::Object(merged);
    let _: MotionPair =
        serde_json::from_value(value.clone()).map_err(|e| invalid(&e.to_string()))?;
    Ok(value)
}
fn motion_pair_keys(
    base: &Clip,
    pair: &MotionPair,
    frame: f64,
) -> Result<Vec<model::ClipKey>, ApiError> {
    if pair.entrance.is_none() && pair.exit.is_none() {
        return Err(invalid("Select an IN or OUT preset"));
    }
    let last = (base.duration / frame - 1e-9).ceil() - 1.0;
    let a = pair
        .entrance
        .as_ref()
        .map(|s| slot_frames(s, frame))
        .transpose()?
        .unwrap_or(0.0);
    let b = pair
        .exit
        .as_ref()
        .map(|s| slot_frames(s, frame))
        .transpose()?
        .unwrap_or(0.0);
    if !last.is_finite() || last < a + b + (if a > 0.0 && b > 0.0 { 1.0 } else { 0.0 }) {
        return Err(refused(
            "IN and OUT durations exceed available visible frames",
        ));
    }
    let mut keys = Vec::new();
    if let Some(slot) = &pair.entrance {
        keys.extend(compose_motion_slot(base, slot, frame, a, 0.0, true)?);
    }
    if let Some(slot) = &pair.exit {
        keys.extend(compose_motion_slot(base, slot, frame, b, last - b, false)?);
    }
    if keys.len() > 2048 {
        return Err(refused("Combined motion exceeds native key budget"));
    }
    Ok(keys)
}

/// Shared project style entrypoint: expand IN/OUT with the same generator
/// used by native GUI/MCP motion. Template inputs contain no source identities.
pub fn project_style_plan(
    style: &concat_project::project_style::ProjectStyle,
    project: &concat_project::Project,
    locked: &[String],
) -> Result<concat_project::project_style::ApplyPlan, String> {
    let mut plan = concat_project::project_style::plan(style, project, locked)?;
    let frame = 1.0 / project.active().video.rate().max(1.0);
    for slot in std::mem::take(&mut plan.slots) {
        let mut slots = concat_project::unified_motion::Slots::default();
        slots.patch(&slot.settings)?;
        if !slots.empty() {
            let geometry = concat_project::unified_motion::Geometry::for_clip(project, &slot.base);
            plan.commands.push(
                concat_project::unified_motion::command_for_slots_with_geometry(
                    &slot.base, frame, &slots, geometry,
                )?,
            );
        }
    }
    Ok(plan)
}

/// Parent animation uses the same native generators, slots and ownership as
/// ordinary clips, but writes only the persisted compound appearance.
/// Use the same per-preset saved defaults as the desktop inspector.
fn smart_motion_saved_controls(
    prefs: &Value,
    index: i32,
) -> concat_project::canvas_motion::CanvasMotionControls {
    use concat_project::{animation_settings::Settings, canvas_motion::CanvasMotionControls};
    let Some(id) = animation_favourite_id(index).filter(|id| id.starts_with("canvas-motion."))
    else {
        return CanvasMotionControls::smart_defaults();
    };
    let settings = Settings::from_value(
        prefs["animationPresetSettings"]
            .get(id)
            .or_else(|| prefs["animationPresetDefaults"].get(id)),
    );
    let key = id.replacen("canvas-motion.", "smart-motion.", 1);
    let scales = prefs["animationPresetSettings"]
        .get(&key)
        .and_then(|v| serde_json::from_value::<[f64; 3]>(v.clone()).ok())
        .filter(|scales| {
            scales
                .iter()
                .all(|v| v.is_finite() && (1.0..=2.0).contains(v))
        })
        .unwrap_or([1.0, 1.12, 1.04]);
    CanvasMotionControls {
        start_scale: scales[0],
        middle_scale: scales[1],
        end_scale: scales[2],
        ..settings.canvas
    }
}

fn smart_motion_saved_extra(
    prefs: &Value,
    index: i32,
) -> concat_project::canvas_motion::SmartMotionExtra {
    let Some(id) = animation_favourite_id(index).filter(|id| id.starts_with("canvas-motion."))
    else {
        return Default::default();
    };
    let key = format!(
        "{}.extra",
        id.replacen("canvas-motion.", "smart-motion.", 1)
    );
    prefs["animationPresetSettings"]
        .get(&key)
        .and_then(|v| {
            serde_json::from_value::<concat_project::canvas_motion::SmartMotionExtra>(v.clone())
                .ok()
        })
        .filter(|v| v.valid())
        .unwrap_or_default()
}
/// Catalogue settings reflect the same saved defaults used at apply time.
pub fn smart_motion_catalogue_settings(prefs: &Value, index: i32) -> Result<Value, ApiError> {
    if canvas_preset_index(index).is_none() {
        return Err(invalid("Unknown Smart Motion preset"));
    }
    let mut raw = serde_json::to_value(smart_motion_saved_controls(prefs, index))
        .map_err(|e| ApiError::failed(e.to_string()))?;
    if let Some(fields) = raw.as_object_mut() {
        fields.remove("blur");
        fields.insert(
            "smart_extra".into(),
            json!(smart_motion_saved_extra(prefs, index)),
        );
    }
    Ok(raw)
}
fn smart_motion_extra_override(
    default: concat_project::canvas_motion::SmartMotionExtra,
    raw: Option<&Value>,
) -> Result<concat_project::canvas_motion::SmartMotionExtra, ApiError> {
    let Some(value) = raw.and_then(|v| v.get("smart_extra")) else {
        return Ok(default);
    };
    let fields = value
        .as_object()
        .filter(|m| !m.is_empty())
        .ok_or_else(|| invalid("Supply smart_extra object"))?;
    let mut merged = serde_json::to_value(default).map_err(|e| ApiError::failed(e.to_string()))?;
    for (key, entry) in fields {
        let slot = merged
            .get_mut(key)
            .ok_or_else(|| invalid("Unknown smart_extra field"))?;
        *slot = entry.clone();
    }
    let extra: concat_project::canvas_motion::SmartMotionExtra =
        serde_json::from_value(merged).map_err(|e| invalid(&e.to_string()))?;
    if !extra.valid() {
        return Err(invalid("Smart Motion rotation or easing out of range"));
    }
    Ok(extra)
}
/// Independent motion overrides use the same native validation for clips and parents.
fn smart_motion_override(
    mut controls: concat_project::canvas_motion::CanvasMotionControls,
    raw: Option<&Value>,
) -> Result<concat_project::canvas_motion::CanvasMotionControls, ApiError> {
    if let Some(raw) = raw {
        let fields = raw
            .as_object()
            .filter(|m| !m.is_empty())
            .ok_or_else(|| invalid("Supply Smart Motion settings object"))?;
        let mut value =
            serde_json::to_value(controls).map_err(|e| ApiError::failed(e.to_string()))?;
        for (key, entry) in fields {
            if key == "smart_extra" {
                continue;
            }
            if key == "blur" || key == "corners" {
                return Err(invalid("Smart Motion does not change background or mask"));
            }
            let dst = value
                .get_mut(key)
                .ok_or_else(|| invalid("Unknown Smart Motion setting"))?;
            *dst = entry.clone();
        }
        controls = serde_json::from_value(value).map_err(|e| invalid(&e.to_string()))?;
    }
    if !controls.valid_smart() {
        return Err(invalid("Smart Motion settings out of native range"));
    }
    Ok(controls)
}

pub fn compound_motion_style(
    style: &concat_project::compound::CompoundStyle,
    duration: f64,
    frame: f64,
    size: (u32, u32),
    raw: &Value,
) -> Result<concat_project::compound::CompoundStyle, ApiError> {
    let mut target = style
        .motion_target(duration)
        .map_err(|e| refused(&e.to_string()))?;
    let expected = target.keys.clone();
    let mode = raw["mode"]
        .as_str()
        .ok_or_else(|| invalid("Missing parent motion mode"))?;
    if !frame.is_finite() || frame <= 0.0 {
        return Err(invalid("Invalid parent frame interval"));
    }
    if !matches!(mode, "preset" | "smart_preset" | "unified")
        && (raw.get("presetId").is_some() || raw.get("presetIndex").is_some())
        || mode == "clear" && raw.get("settings").is_some()
    {
        return Err(invalid("Unexpected settings for parent motion mode"));
    }
    if matches!(mode, "preset" | "smart_preset") {
        let index = match (raw.get("presetId"), raw.get("presetIndex")) {
            (Some(id), None) => (0..62)
                .find(|i| {
                    animation_favourite_id(*i).is_some_and(|legacy| {
                        id.as_str() == Some(legacy)
                            || id.as_str()
                                == Some(
                                    legacy
                                        .replacen("canvas-motion.", "smart-motion.", 1)
                                        .as_str(),
                                )
                    })
                })
                .ok_or_else(|| invalid("Unknown parent animation preset ID"))?,
            (None, Some(index)) => index
                .as_i64()
                .and_then(|i| i32::try_from(i).ok())
                .ok_or_else(|| invalid("Invalid parent animation index"))?,
            _ => return Err(invalid("Specify exactly one presetId or presetIndex")),
        };
        let phase = match index {
            8 => "in",
            41 => "out",
            _ => "combo",
        };
        return compound_motion_style(
            style,
            duration,
            frame,
            size,
            &json!({"mode":"unified","presetIndex":index,"settings":{"phase":phase}}),
        );
    }
    let command = if mode == "unified" {
        use concat_project::unified_motion::{self, Phase};
        let settings = raw["settings"]
            .as_object()
            .filter(|m| {
                m.contains_key("phase")
                    && m.keys()
                        .all(|key| key.as_str() == "phase" || key.as_str() == "speed")
            })
            .ok_or_else(|| invalid("Supply the animation phase and optional speed"))?;
        let phase = settings
            .get("phase")
            .and_then(Value::as_str)
            .and_then(Phase::parse)
            .ok_or_else(|| invalid("Choose in, out or combo"))?;
        let speed = settings.get("speed").and_then(Value::as_f64).unwrap_or(1.0);
        if !speed.is_finite() || !(0.25..=3.0).contains(&speed) {
            return Err(invalid("Animation speed must be between 0.25x and 3.0x"));
        }
        let index = raw
            .get("presetIndex")
            .map(|v| {
                v.as_i64()
                    .and_then(|n| i32::try_from(n).ok())
                    .ok_or_else(|| invalid("Invalid animation index"))
            })
            .transpose()?;
        let geometry = unified_motion::Geometry::for_size(&target, size, size);
        if let Some(index) = index {
            Some(
                unified_motion::command_with_geometry_speed(
                    &target, frame, phase, index, geometry, speed,
                )
                .map_err(|e| refused(&e))?,
            )
        } else {
            unified_motion::command_with_geometry(&target, frame, phase, None, geometry)
                .map_err(|e| refused(&e))?
        }
    } else if mode == "slots" {
        use concat_project::unified_motion;
        let mut slots = unified_motion::saved(&target).unwrap_or_default();
        let before = slots.clone();
        slots.patch(&raw["settings"]).map_err(|e| refused(&e))?;
        if slots == before {
            None
        } else {
            Some(
                unified_motion::command_for_slots_with_geometry(
                    &target,
                    frame,
                    &slots,
                    unified_motion::Geometry::for_size(&target, size, size),
                )
                .map_err(|e| refused(&e))?,
            )
        }
    } else if mode == "clear" {
        if concat_project::motion_preset::generated_ownership(&target).is_none() {
            return Err(refused(
                "No intact generated parent motion; authored keys are protected",
            ));
        }
        Some(Command::ClearGeneratedMotion {
            clip_id: target.id.clone(),
            expected_keys: expected,
        })
    } else {
        return Err(invalid("Unknown parent motion mode"));
    };
    if let Some(command) = command {
        match command {
            Command::ApplyGeneratedMotion {
                expected_keys,
                keys,
                preset,
                canvas_style,
                recipe,
                ..
            } => {
                concat_project::motion_preset::replace_generated_with_recipe(
                    &mut target,
                    &expected_keys,
                    keys,
                    preset,
                    canvas_style,
                    recipe,
                )
                .map_err(|e| refused(&e.to_string()))?;
            }
            Command::ClearGeneratedMotion { expected_keys, .. } => {
                concat_project::motion_preset::clear_generated(&mut target, &expected_keys)
                    .map_err(|e| refused(&e.to_string()))?;
            }
            _ => return Err(refused("Unexpected native animation command")),
        }
    }
    let mut next = style.clone();
    next.update_from_target(target);
    next.validate().map_err(|e| refused(&e.to_string()))?;
    Ok(next)
}

/// Explicit single-preset seconds use the existing native generators on a
/// frame-aligned sub-window. The rest of the clip holds the resulting pose.
fn timed_animation_keys(
    base: &Clip,
    preset: MotionKind,
    frame: f64,
    seconds: f64,
    settings: concat_project::animation_settings::Settings,
) -> Result<Vec<model::ClipKey>, ApiError> {
    let last = (base.duration / frame - 1e-9).ceil() - 1.0;
    let frames = (seconds / frame).round().max(2.0);
    if !last.is_finite() || frames > last {
        return Err(refused(
            "Animation duration exceeds available visible frames",
        ));
    }
    let mut local = base.clone();
    local.duration = (frames + 1.0) * frame;
    local.keys.clear();
    let keys = match preset {
        MotionKind::Basic(p) => p
            .keys_with(
                &local,
                frame,
                settings.physics.strength,
                1.0,
                settings.physics.speed,
            )
            .map(|v| v.0),
        MotionKind::Physics(p) => {
            let mut a = settings.physics;
            a.duration = 1.0;
            p.keys_with(&local, frame, a).map(|v| v.0)
        }
        MotionKind::Canvas(p) => {
            let mut a = settings.canvas;
            a.auto_fit = false;
            a.duration_seconds = frames * frame;
            if a.delay_seconds >= a.duration_seconds - 2.0 * frame && a.delay_seconds > 0.0 {
                return Err(invalid(
                    "Canvas delay leaves fewer than three motion frames",
                ));
            }
            a.duration_seconds -= a.delay_seconds;
            p.keys(&local, frame, a)
        }
    }
    .map_err(|_| refused("Native animation preset cannot generate timed keys"))?;
    Ok(keys
        .into_iter()
        .map(|mut k| {
            k.at *= local.duration / base.duration;
            k
        })
        .collect())
}

// An overlay is ordinary native shape and text clips, not a new renderer.
// All additions run in the caller's existing exclusive production checkpoint.
fn overlay_document_rect(name: &str, width: f64, height: f64, x: f64, y: f64, fill: &str) -> Value {
    json!({"kind":"shape","name":name,"shape":"square","width":width,"height":height,"fill":fill,
        "offsetX":x,"offsetY":y,"cornerRadius":0.018})
}
fn overlay_document_text(
    content: &str,
    size: f64,
    color: &str,
    x: f64,
    y: f64,
    max_width: f64,
) -> Value {
    json!({"kind":"text","content":content,"fontSize":size,"color":color,"offsetX":x,"offsetY":y,
        "fontWeight":700.0,"maxWidth":max_width,"align":"center","shadow":false})
}
fn comparison_overlay_layers(columns: usize, aspect: f64) -> Vec<Value> {
    let portrait = aspect < 0.82;
    let square = (0.82..=1.25).contains(&aspect);
    let (
        centres,
        panel_w,
        panel_h,
        label_size,
        metric_size,
        detail_size,
        inner_w,
        accent_y,
        label_y,
        metric_y,
        detail_y,
    ) = if portrait && columns == 2 {
        (
            vec![(0.0, -0.16), (0.0, 0.22)],
            0.84,
            0.31,
            0.026,
            0.067,
            0.022,
            0.78,
            0.105,
            0.070,
            -0.005,
            0.085,
        )
    } else if portrait {
        (
            vec![(0.0, -0.25), (0.0, 0.0), (0.0, 0.25)],
            0.84,
            0.205,
            0.021,
            0.052,
            0.018,
            0.78,
            0.072,
            0.050,
            0.0,
            0.052,
        )
    } else if square && columns == 2 {
        (
            vec![(-0.23, 0.03), (0.23, 0.03)],
            0.44,
            0.70,
            0.031,
            0.084,
            0.024,
            0.40,
            0.24,
            0.16,
            0.0,
            0.18,
        )
    } else if square {
        (
            vec![(-0.32, 0.03), (0.0, 0.03), (0.32, 0.03)],
            0.29,
            0.72,
            0.025,
            0.068,
            0.020,
            0.26,
            0.25,
            0.17,
            0.0,
            0.18,
        )
    } else if columns == 2 {
        (
            vec![(-0.23, 0.03), (0.23, 0.03)],
            0.44,
            0.62,
            0.032,
            0.088,
            0.025,
            0.40,
            0.22,
            0.15,
            0.0,
            0.17,
        )
    } else {
        (
            vec![(-0.32, 0.03), (0.0, 0.03), (0.32, 0.03)],
            0.29,
            0.60,
            0.026,
            0.070,
            0.021,
            0.26,
            0.21,
            0.14,
            0.0,
            0.16,
        )
    };
    let title = if columns == 2 {
        "HEAD-TO-HEAD"
    } else {
        "THREE-WAY COMPARISON"
    };
    let title_y = if portrait { -0.43 } else { -0.40 };
    let mut layers = vec![overlay_document_text(
        title, 0.036, "#f5f2e9", 0.0, title_y, 0.92,
    )];
    let labels = ["OPTION A", "OPTION B", "OPTION C"];
    let values = ["68%", "42%", "31%"];
    for (index, (x, y)) in centres.iter().enumerate() {
        layers.push(overlay_document_rect(
            &format!("Comparison panel {}", index + 1),
            panel_w,
            panel_h,
            *x,
            *y,
            "#171d27ee",
        ));
        layers.push(overlay_document_rect(
            &format!("Comparison accent {}", index + 1),
            panel_w * 0.78,
            0.008,
            *x,
            *y - accent_y,
            "#d8b56d",
        ));
        layers.push(overlay_document_media_slot(
            &format!("comparison-option-{}", index + 1),
            &format!("{} IMAGE", labels[index]),
            "image",
            if portrait {
                0.075
            } else if columns == 2 {
                0.105
            } else {
                0.075
            },
            *x,
            *y + 0.005,
        ));
        layers.push(overlay_document_text(
            labels[index],
            label_size,
            "#d8b56d",
            *x,
            *y - label_y,
            inner_w,
        ));
        layers.push(overlay_document_text(
            values[index],
            metric_size,
            "#f5f2e9",
            *x,
            *y + metric_y,
            inner_w,
        ));
        layers.push(overlay_document_text(
            "Replace with key result",
            detail_size,
            "#b7c0cd",
            *x,
            *y + detail_y,
            inner_w,
        ));
    }
    layers
}
fn scoreboard_overlay_layers(aspect: f64) -> Vec<Value> {
    let portrait = aspect < 0.82;
    let square = (0.82..=1.25).contains(&aspect);
    let (panel_h, header_y, team_y, score_y, status_y, team_size, score_size) = if portrait {
        (0.62, -0.205, -0.105, 0.015, 0.245, 0.030, 0.105)
    } else if square {
        (0.58, -0.205, -0.055, 0.105, 0.245, 0.032, 0.105)
    } else {
        (0.48, -0.155, -0.025, 0.125, 0.245, 0.034, 0.11)
    };
    let mut layers = vec![
        overlay_document_rect("Scoreboard panel", 0.88, panel_h, 0.0, 0.02, "#111923f2"),
        overlay_document_rect(
            "Scoreboard accent",
            0.80,
            0.008,
            0.0,
            header_y - 0.055,
            "#d8b56d",
        ),
        overlay_document_text("FINAL • MATCHDAY", 0.027, "#d8b56d", 0.0, header_y, 0.78),
    ];
    if portrait {
        layers.push(overlay_document_media_slot(
            "scoreboard-home-badge",
            "HOME TEAM BADGE",
            "image",
            0.065,
            0.31,
            team_y,
        ));
        layers.push(overlay_document_text(
            "HOME TEAM",
            team_size,
            "#c4ccd7",
            0.0,
            team_y,
            0.54,
        ));
        layers.push(overlay_document_text(
            "2", score_size, "#f5f2e9", -0.16, score_y, 0.20,
        ));
        layers.push(overlay_document_text(
            "—",
            score_size * 0.68,
            "#d8b56d",
            0.0,
            score_y,
            0.12,
        ));
        layers.push(overlay_document_text(
            "1", score_size, "#f5f2e9", 0.16, score_y, 0.20,
        ));
        layers.push(overlay_document_media_slot(
            "scoreboard-away-badge",
            "AWAY TEAM BADGE",
            "image",
            0.065,
            0.31,
            0.125,
        ));
        layers.push(overlay_document_text(
            "AWAY TEAM",
            team_size,
            "#c4ccd7",
            0.0,
            0.125,
            0.54,
        ));
    } else {
        layers.push(overlay_document_media_slot(
            "scoreboard-home-badge",
            "HOME TEAM BADGE",
            "image",
            0.075,
            -0.43,
            team_y,
        ));
        layers.push(overlay_document_media_slot(
            "scoreboard-away-badge",
            "AWAY TEAM BADGE",
            "image",
            0.075,
            0.43,
            team_y,
        ));
        layers.push(overlay_document_text(
            "HOME TEAM",
            team_size,
            "#c4ccd7",
            -0.25,
            team_y,
            0.34,
        ));
        layers.push(overlay_document_text(
            "AWAY TEAM",
            team_size,
            "#c4ccd7",
            0.25,
            team_y,
            0.34,
        ));
        layers.push(overlay_document_text(
            "2", score_size, "#f5f2e9", -0.13, score_y, 0.18,
        ));
        layers.push(overlay_document_text(
            "—",
            score_size * 0.68,
            "#d8b56d",
            0.0,
            score_y,
            0.12,
        ));
        layers.push(overlay_document_text(
            "1", score_size, "#f5f2e9", 0.13, score_y, 0.18,
        ));
    }
    layers.push(overlay_document_text(
        "FULL TIME",
        0.024,
        "#aeb8c7",
        0.0,
        status_y,
        0.70,
    ));
    layers
}
fn statistics_overlay_layers(aspect: f64) -> Vec<Value> {
    let portrait = aspect < 0.82;
    let square = (0.82..=1.25).contains(&aspect);
    let (centres, panel_w, panel_h, value_size, label_size, value_y, label_y, accent_y, inner_w) =
        if portrait {
            (
                vec![(0.0, -0.25), (0.0, 0.0), (0.0, 0.25)],
                0.84,
                0.205,
                0.060,
                0.021,
                -0.005,
                0.055,
                0.072,
                0.78,
            )
        } else if square {
            (
                vec![(-0.32, 0.03), (0.0, 0.03), (0.32, 0.03)],
                0.29,
                0.72,
                0.078,
                0.024,
                -0.005,
                0.19,
                0.25,
                0.26,
            )
        } else {
            (
                vec![(-0.32, 0.03), (0.0, 0.03), (0.32, 0.03)],
                0.29,
                0.60,
                0.078,
                0.024,
                -0.005,
                0.16,
                0.21,
                0.26,
            )
        };
    let mut layers = vec![overlay_document_text(
        "MATCH STATISTICS",
        0.036,
        "#f5f2e9",
        0.0,
        if portrait { -0.43 } else { -0.40 },
        0.92,
    )];
    let values = ["62%", "14", "3"];
    let labels = ["POSSESSION", "SHOTS", "POINTS"];
    for (index, (x, y)) in centres.iter().enumerate() {
        layers.push(overlay_document_rect(
            &format!("Statistic panel {}", index + 1),
            panel_w,
            panel_h,
            *x,
            *y,
            "#171d27ee",
        ));
        layers.push(overlay_document_rect(
            &format!("Statistic accent {}", index + 1),
            panel_w * 0.78,
            0.008,
            *x,
            *y - accent_y,
            "#d8b56d",
        ));
        layers.push(overlay_document_media_slot(
            &format!("statistic-icon-{}", index + 1),
            &format!("{} ICON", labels[index]),
            "image",
            0.055,
            *x,
            *y - 0.105,
        ));
        layers.push(overlay_document_text(
            values[index],
            value_size,
            "#f5f2e9",
            *x,
            *y + value_y,
            inner_w,
        ));
        layers.push(overlay_document_text(
            labels[index],
            label_size,
            "#d8b56d",
            *x,
            *y + label_y,
            inner_w,
        ));
    }
    layers
}

fn story_panel_overlay_layers(aspect: f64) -> Vec<Value> {
    let portrait = aspect < 0.82;
    let square = (0.82..=1.25).contains(&aspect);
    let (
        centres,
        panel_w,
        panel_h,
        number_size,
        title_size,
        detail_size,
        number_y,
        title_y,
        detail_y,
        detail_w,
    ) = if portrait {
        (
            vec![(0.0, -0.25), (0.0, 0.0), (0.0, 0.25)],
            0.84,
            0.205,
            0.044,
            0.026,
            0.018,
            -0.055,
            -0.005,
            0.060,
            0.74,
        )
    } else if square {
        (
            vec![(-0.32, 0.03), (0.0, 0.03), (0.32, 0.03)],
            0.29,
            0.72,
            0.072,
            0.028,
            0.020,
            -0.17,
            -0.015,
            0.17,
            0.25,
        )
    } else {
        (
            vec![(-0.32, 0.03), (0.0, 0.03), (0.32, 0.03)],
            0.29,
            0.60,
            0.068,
            0.027,
            0.019,
            -0.15,
            -0.005,
            0.15,
            0.25,
        )
    };
    let mut layers = vec![overlay_document_text(
        "STORY IN THREE ACTS",
        0.036,
        "#f5f2e9",
        0.0,
        if portrait { -0.43 } else { -0.40 },
        0.92,
    )];
    let numbers = ["01", "02", "03"];
    let headings = ["THE SETUP", "TURNING POINT", "THE RESULT"];
    for (index, (x, y)) in centres.iter().enumerate() {
        layers.push(overlay_document_rect(
            &format!("Story panel {}", index + 1),
            panel_w,
            panel_h,
            *x,
            *y,
            "#171d27ee",
        ));
        if portrait {
            layers.push(overlay_document_rect(
                &format!("Story accent {}", index + 1),
                0.008,
                panel_h * 0.74,
                -0.38,
                *y,
                "#d8b56d",
            ));
        } else {
            layers.push(overlay_document_rect(
                &format!("Story accent {}", index + 1),
                0.008,
                panel_h * 0.76,
                *x - panel_w * 0.39,
                *y,
                "#d8b56d",
            ));
        }
        layers.push(overlay_document_media_slot(
            &format!("story-panel-{}-image", index + 1),
            &format!("STORY PANEL {} IMAGE", index + 1),
            "image",
            if portrait { 0.055 } else { 0.075 },
            *x + panel_w * 0.32,
            *y + 0.01,
        ));
        layers.push(overlay_document_text(
            numbers[index],
            number_size,
            "#d8b56d",
            *x,
            *y + number_y,
            detail_w,
        ));
        layers.push(overlay_document_text(
            headings[index],
            title_size,
            "#f5f2e9",
            *x,
            *y + title_y,
            detail_w,
        ));
        layers.push(overlay_document_text(
            "Replace with key event",
            detail_size,
            "#b7c0cd",
            *x,
            *y + detail_y,
            detail_w,
        ));
    }
    layers
}
fn article_card_overlay_layers(aspect: f64) -> Vec<Value> {
    let portrait = aspect < 0.82;
    let square = (0.82..=1.25).contains(&aspect);
    let (width, height, category_y, headline_y, body_y, rule_y, source_y, headline_size, body_size) =
        if portrait {
            (
                0.86, 0.72, -0.255, -0.125, 0.075, 0.235, 0.295, 0.047, 0.026,
            )
        } else if square {
            (
                0.80, 0.72, -0.255, -0.125, 0.075, 0.235, 0.295, 0.048, 0.027,
            )
        } else {
            (
                0.70, 0.68, -0.235, -0.105, 0.075, 0.225, 0.285, 0.046, 0.026,
            )
        };
    vec![
        overlay_document_rect("Article paper", width, height, 0.0, 0.0, "#eee8d9"),
        overlay_document_rect(
            "Article top rule",
            width * 0.86,
            0.009,
            0.0,
            -height * 0.40,
            "#c69c52",
        ),
        overlay_document_media_slot(
            "article-card-image",
            "ARTICLE IMAGE",
            "image",
            0.13,
            width * 0.29,
            0.01,
        ),
        overlay_document_text(
            "ARCHIVE / NEWS",
            0.025,
            "#7d6a4a",
            -width * 0.13,
            category_y,
            width * 0.50,
        ),
        overlay_document_text(
            "THE STORY BEHIND THE MOMENT",
            headline_size,
            "#181818",
            -width * 0.13,
            headline_y,
            width * 0.50,
        ),
        overlay_document_text(
            "Replace with a verified article excerpt.",
            body_size,
            "#393832",
            -width * 0.13,
            body_y,
            width * 0.50,
        ),
        overlay_document_rect(
            "Article divider",
            width * 0.50,
            0.003,
            -width * 0.13,
            rule_y,
            "#c8bda8",
        ),
        overlay_document_text(
            "PUBLICATION • DATE",
            0.023,
            "#7d6a4a",
            -width * 0.13,
            source_y,
            width * 0.50,
        ),
    ]
}
fn quote_card_overlay_layers(aspect: f64) -> Vec<Value> {
    let portrait = aspect < 0.82;
    let square = (0.82..=1.25).contains(&aspect);
    let (width, height, quote_y, quote_size, attribution_y, source_y) = if portrait {
        (0.88, 0.60, -0.015, 0.052, 0.205, 0.285)
    } else if square {
        (0.84, 0.64, -0.015, 0.054, 0.22, 0.30)
    } else {
        (0.80, 0.58, -0.005, 0.052, 0.20, 0.27)
    };
    vec![
        overlay_document_rect("Quote card", width, height, 0.0, 0.02, "#111923f2"),
        overlay_document_media_slot(
            "quote-speaker-portrait",
            "SPEAKER PORTRAIT",
            "image",
            0.12,
            width * 0.30,
            0.0,
        ),
        overlay_document_text("“", 0.15, "#d8b56d", -width * 0.34, -height * 0.29, 0.20),
        overlay_document_text(
            "Replace with a verified quotation.",
            quote_size,
            "#f5f2e9",
            -width * 0.12,
            quote_y,
            width * 0.55,
        ),
        overlay_document_rect(
            "Quote divider",
            width * 0.55,
            0.005,
            -width * 0.12,
            height * 0.23,
            "#d8b56d",
        ),
        overlay_document_text(
            "SPEAKER NAME",
            0.028,
            "#d8b56d",
            -width * 0.12,
            attribution_y,
            width * 0.55,
        ),
        overlay_document_text(
            "SOURCE / DATE",
            0.021,
            "#aeb8c7",
            -width * 0.12,
            source_y,
            width * 0.55,
        ),
    ]
}

fn highlighted_text_overlay_layers(aspect: f64) -> Vec<Value> {
    let portrait = aspect < 0.82;
    let (width, height, text_size, detail_y) = if portrait {
        (0.84, 0.25, 0.052, 0.095)
    } else {
        (0.78, 0.22, 0.055, 0.085)
    };
    vec![
        overlay_document_rect("Highlight panel", width, height, 0.0, 0.0, "#e8c64d"),
        overlay_document_media_slot(
            "highlight-fact-image",
            "KEY FACT IMAGE",
            "image",
            0.11,
            width * 0.31,
            0.0,
        ),
        overlay_document_text(
            "KEY FACT",
            0.024,
            "#302817",
            -width * 0.12,
            -0.075,
            width * 0.56,
        ),
        overlay_document_text(
            "Replace with verified detail",
            text_size,
            "#171717",
            -width * 0.12,
            0.005,
            width * 0.56,
        ),
        overlay_document_text(
            "SOURCE / DATE",
            0.020,
            "#5e4d2d",
            -width * 0.12,
            detail_y,
            width * 0.56,
        ),
    ]
}
fn strike_through_overlay_layers(aspect: f64) -> Vec<Value> {
    let portrait = aspect < 0.82;
    let (width, height, text_size, line_y, detail_y) = if portrait {
        (0.86, 0.28, 0.052, 0.005, 0.105)
    } else {
        (0.78, 0.24, 0.056, 0.0, 0.09)
    };
    vec![
        overlay_document_rect("Disputed claim panel", width, height, 0.0, 0.0, "#171d27ee"),
        overlay_document_media_slot(
            "disputed-claim-source-image",
            "SOURCE IMAGE",
            "image",
            0.11,
            width * 0.31,
            0.0,
        ),
        overlay_document_text(
            "DISPUTED CLAIM",
            text_size,
            "#f5f2e9",
            -width * 0.12,
            -0.035,
            width * 0.56,
        ),
        overlay_document_rect(
            "Strike-through line",
            width * 0.50,
            0.009,
            -width * 0.12,
            line_y,
            "#d64b4b",
        ),
        overlay_document_text(
            "CHECK THE SOURCE",
            0.022,
            "#d8b56d",
            -width * 0.12,
            detail_y,
            width * 0.56,
        ),
    ]
}
fn framed_footage_overlay_layers(aspect: f64) -> Vec<Value> {
    let portrait = aspect < 0.82;
    let square = (0.82..=1.25).contains(&aspect);
    let (width, height, caption_y, caption_w) = if portrait {
        (0.88, 0.78, 0.34, 0.78)
    } else if square {
        (0.88, 0.80, 0.34, 0.78)
    } else {
        (0.92, 0.78, 0.34, 0.82)
    };
    vec![
        overlay_document_media_slot(
            "framed-footage-video",
            "FRAMED FOOTAGE VIDEO",
            "video",
            0.82,
            0.0,
            0.0,
        ),
        json!({"kind":"shape","name":"Footage frame","shape":"square","width":width,"height":height,
            "fill":"","stroke":"#f5f2e9","strokeWidth":0.005,"cornerRadius":0.012}),
        overlay_document_rect(
            "Footage caption strip",
            caption_w,
            0.085,
            0.0,
            caption_y,
            "#111923e8",
        ),
        overlay_document_text(
            "REPLACE WITH CAPTION",
            0.024,
            "#f5f2e9",
            0.0,
            caption_y,
            caption_w * 0.90,
        ),
        overlay_document_text("FRAME / FOOTAGE", 0.020, "#d8b56d", 0.0, -0.455, 0.86),
    ]
}

fn newspaper_overlay_layers(aspect: f64) -> Vec<Value> {
    let portrait = aspect < 0.82;
    let square = (0.82..=1.25).contains(&aspect);
    let (
        width,
        height,
        heading_y,
        rule_one_y,
        speaker_y,
        rule_two_y,
        quote_y,
        highlight_y,
        quote_size,
    ) = if portrait {
        (
            0.88, 0.62, -0.225, -0.155, -0.105, -0.045, 0.105, 0.245, 0.044,
        )
    } else if square {
        (
            0.84, 0.58, -0.195, -0.13, -0.085, -0.035, 0.085, 0.205, 0.047,
        )
    } else {
        (0.80, 0.57, -0.19, -0.125, -0.085, -0.04, 0.06, 0.17, 0.05)
    };
    vec![
        overlay_document_rect("Newspaper paper", width, height, 0.0, 0.0, "#ece5d2"),
        overlay_document_text(
            "NEWS SOURCE",
            0.052,
            "#171717",
            0.0,
            heading_y,
            width * 0.84,
        ),
        overlay_document_rect("Rule", width * 0.90, 0.004, 0.0, rule_one_y, "#222222"),
        overlay_document_text(
            "SPEAKER / DATE",
            0.028,
            "#625d53",
            0.0,
            speaker_y,
            width * 0.84,
        ),
        overlay_document_rect("Rule", width * 0.90, 0.003, 0.0, rule_two_y, "#222222"),
        overlay_document_text(
            "Replace with verified quotation.",
            quote_size,
            "#171717",
            0.0,
            quote_y,
            width * 0.84,
        ),
        overlay_document_rect(
            "Highlight",
            width * 0.40,
            0.008,
            0.0,
            highlight_y,
            "#e8af22",
        ),
    ]
}
fn lower_third_overlay_layers(aspect: f64) -> Vec<Value> {
    let portrait = aspect < 0.82;
    let (width, height, y, font_size) = if portrait {
        (0.88, 0.14, 0.36, 0.040)
    } else if aspect <= 1.25 {
        (0.82, 0.15, 0.35, 0.043)
    } else {
        (0.72, 0.15, 0.34, 0.045)
    };
    vec![
        overlay_document_rect("Lower third background", width, height, 0.0, y, "#171717e8"),
        overlay_document_rect(
            "Lower third accent",
            width * 0.012,
            height * 0.72,
            -width * 0.48,
            y,
            "#d8b56d",
        ),
        overlay_document_text("NAME  |  ROLE", font_size, "#ffffff", 0.0, y, width * 0.86),
    ]
}
fn minimal_quote_overlay_layers(aspect: f64) -> Vec<Value> {
    let portrait = aspect < 0.82;
    let (width, height, quote_y, source_y, quote_size) = if portrait {
        (0.88, 0.48, 0.015, 0.17, 0.050)
    } else if aspect <= 1.25 {
        (0.84, 0.42, 0.0, 0.135, 0.054)
    } else {
        (0.80, 0.38, -0.02, 0.11, 0.060)
    };
    vec![
        overlay_document_rect("Quote panel", width, height, 0.0, 0.0, "#111111e8"),
        overlay_document_text(
            "Replace with verified quotation.",
            quote_size,
            "#ffffff",
            0.0,
            quote_y,
            width * 0.84,
        ),
        overlay_document_text(
            "SOURCE / SPEAKER",
            0.026,
            "#e9bd51",
            0.0,
            source_y,
            width * 0.82,
        ),
    ]
}
fn news_headline_overlay_layers(aspect: f64) -> Vec<Value> {
    let portrait = aspect < 0.82;
    let (width, height, y, font_size, stripe_y) = if portrait {
        (0.88, 0.24, 0.31, 0.043, 0.195)
    } else if aspect <= 1.25 {
        (0.88, 0.22, 0.33, 0.046, 0.22)
    } else {
        (0.90, 0.20, 0.32, 0.050, 0.225)
    };
    vec![
        overlay_document_rect("Headline panel", width, height, 0.0, y, "#171717"),
        overlay_document_rect("Headline stripe", width, 0.012, 0.0, stripe_y, "#c93232"),
        overlay_document_text("NEWS HEADLINE", font_size, "#ffffff", 0.0, y, width * 0.88),
    ]
}

fn overlay_document_media_slot(
    id: &str,
    label: &str,
    kind: &str,
    scale: f64,
    x: f64,
    y: f64,
) -> Value {
    json!({"kind":kind,"slot":{"id":id,"label":label},"scale":scale,"offsetX":x,"offsetY":y,"opacity":1.0})
}
fn overlay_template_parameters(layers: &[Value]) -> Vec<Value> {
    layers
        .iter()
        .enumerate()
        .filter_map(|(index, layer)| {
            let mut fields: Vec<&str> = match layer["kind"].as_str()? {
                "text" => vec!["content", "textStyle", "motionStyle"],
                "shape" => vec!["fill", "stroke", "motionStyle"],
                "image" | "video" => vec!["mediaId"],
                "blur" => vec!["blurRadius"],
                _ => return None,
            };
            fields.extend(["scale", "offsetX", "offsetY", "rotation"]);
            let mut row = json!({"layerIndex":index,"kind":layer["kind"],"fields":fields});
            if let Some(name) = layer
                .get("slot")
                .and_then(|slot| slot.get("label"))
                .or_else(|| layer.get("name"))
                .or_else(|| layer.get("content"))
            {
                row["name"] = name.clone();
            }
            if let Some(slot) = layer.get("slot") {
                row["slot"] = slot.clone();
            }
            Some(row)
        })
        .collect()
}

pub fn overlay_catalogue(settings: bool) -> Value {
    let defs = [
        ("newspaper", "Newspaper Quote"),
        ("lower-third", "Lower Third"),
        ("minimal-quote", "Minimal Quote"),
        ("news-headline", "News Headline"),
        ("shape-highlight", "Marker Highlight"),
        ("shape-circle", "Circle Highlight"),
        ("shape-arrow", "Pointer Arrow"),
        ("shape-line", "Underline"),
        ("shape-callout", "Callout"),
        ("comparison-two", "Two-Column Comparison"),
        ("comparison-three", "Three-Column Comparison"),
        ("scoreboard", "Scoreboard"),
        ("statistics-board", "Statistics Board"),
        ("story-panels", "Numbered Story Panels"),
        ("article-card", "Article Card"),
        ("quote-card", "Editorial Quote Card"),
        ("highlight-text", "Highlighted Key Fact"),
        ("strike-through", "Strike-Through Claim"),
        ("framed-footage", "Framed Footage"),
    ];
    json!(defs.iter().map(|&(id,name)| {
        let tags: &[&str] = match id {
            "newspaper" => &["editorial","quote","news","paper"],
            "lower-third" => &["broadcast","name","title"],
            "minimal-quote" => &["editorial","quote","text"],
            "news-headline" => &["news","headline","title"],
            "shape-highlight" => &["highlight","shape","annotation"],
            "shape-circle" => &["highlight","shape","callout"],
            "shape-arrow" => &["pointer","shape","annotation"],
            "shape-line" => &["underline","shape","annotation"],
            "shape-callout" => &["callout","shape","label"],
            "comparison-two" => &["comparison","two-column","side-by-side","editorial"],
            "comparison-three" => &["comparison","three-column","side-by-side","editorial"],
            "scoreboard" => &["sports","scoreboard","match","result"],
            "statistics-board" => &["statistics","sports","metrics","data"],
            "story-panels" => &["story","numbered","sequence","narrative","three-panel"],
            "article-card" => &["article","editorial","publication","source"],
            "quote-card" => &["quote","editorial","attribution","source"],
            "highlight-text" => &["highlight","key-fact","emphasis","editorial"],
            "strike-through" => &["strike-through","correction","disputed","editorial"],
            "framed-footage" => &["frame","footage","border","blurred-background"],
            _ => &[],
        };
        let category=if id.starts_with("shape-"){"Shapes"}else if id.starts_with("comparison-"){"Comparisons"}else if id=="scoreboard"||id=="statistics-board"{"Sports & Statistics"}else if id=="story-panels"{"Storytelling"}else if id=="highlight-text"||id=="strike-through"||id=="framed-footage"{"Highlights & Frames"}else{"Editorial"};
        let mut row=json!({"id":id,"name":name,"family":"overlay","category":category,
            "tags":tags,"tool":"batch_edit","action":"overlay_add","editable":true});
        row["responsive"]=json!(true);
        row["responsiveLayouts"]=json!(["landscape","square","portrait"]);
        if id=="framed-footage"{
            row["backgroundOptions"]=json!(["original","blurred"]);
            row["backgroundBlurRadiusRange"]=json!([1.0,50.0]);
        }
        let layers=overlay_preset_layers(id).unwrap_or_default();
        let media_slots=layers.iter().enumerate().filter_map(|(index,layer)|{
            let slot=layer.get("slot")?;
            Some(json!({"layerIndex":index,"kind":layer["kind"],"acceptedMediaKind":layer["kind"],
                "slot":slot,"fields":["mediaId"],"replacementPath":"overlay_group.parameters.mediaId"}))
        }).collect::<Vec<_>>();
        row["mediaSlots"]=json!(media_slots);
        row["mediaSlotCount"]=json!(media_slots.len());
        if settings {
            row["templateParameters"]=json!(overlay_template_parameters(&layers));
            row["layers"]=json!(layers);
        }
        row
    }).collect::<Vec<_>>())
}

fn overlay_preset_layers(id: &str) -> Option<Vec<Value>> {
    overlay_preset_layers_for_aspect(id, 16.0 / 9.0)
}
fn overlay_preset_layers_for_aspect(id: &str, aspect: f64) -> Option<Vec<Value>> {
    match id {
        "newspaper" => return Some(newspaper_overlay_layers(aspect)),
        "lower-third" => return Some(lower_third_overlay_layers(aspect)),
        "minimal-quote" => return Some(minimal_quote_overlay_layers(aspect)),
        "news-headline" => return Some(news_headline_overlay_layers(aspect)),
        "comparison-two" => return Some(comparison_overlay_layers(2, aspect)),
        "comparison-three" => return Some(comparison_overlay_layers(3, aspect)),
        "scoreboard" => return Some(scoreboard_overlay_layers(aspect)),
        "statistics-board" => return Some(statistics_overlay_layers(aspect)),
        "story-panels" => return Some(story_panel_overlay_layers(aspect)),
        "article-card" => return Some(article_card_overlay_layers(aspect)),
        "quote-card" => return Some(quote_card_overlay_layers(aspect)),
        "highlight-text" => return Some(highlighted_text_overlay_layers(aspect)),
        "strike-through" => return Some(strike_through_overlay_layers(aspect)),
        "framed-footage" => return Some(framed_footage_overlay_layers(aspect)),
        _ => {}
    }
    let rect = |name: &str, w: f64, h: f64, fill: &str, y: f64| {
        json!({"kind":"shape","name":name,
        "shape":"square","width":w,"height":h,"fill":fill,"offsetY":y})
    };
    let text = |content: &str, size: f64, color: &str, y: f64| {
        json!({"kind":"text","content":content,
        "fontSize":size,"color":color,"offsetY":y,"fontWeight":700.0})
    };
    Some(match id {
        "newspaper" => vec![
            rect("Newspaper paper", 0.80, 0.57, "#ece5d2", 0.0),
            text("NEWS SOURCE", 0.06, "#171717", -0.19),
            rect("Rule", 0.72, 0.004, "#222222", -0.125),
            text("SPEAKER / DATE", 0.03, "#625d53", -0.085),
            rect("Rule", 0.72, 0.003, "#222222", -0.04),
            text("Replace with verified quotation.", 0.05, "#171717", 0.06),
            rect("Highlight", 0.32, 0.008, "#e8af22", 0.17),
        ],
        "lower-third" => vec![
            rect("Lower third background", 0.72, 0.15, "#171717e8", 0.34),
            text("NAME  |  ROLE", 0.045, "#ffffff", 0.34),
        ],
        "minimal-quote" => vec![
            rect("Quote panel", 0.80, 0.38, "#111111e8", 0.0),
            text("Replace with verified quotation.", 0.06, "#ffffff", -0.02),
            text("SOURCE / SPEAKER", 0.028, "#e9bd51", 0.11),
        ],
        "news-headline" => vec![
            rect("Headline panel", 0.90, 0.20, "#171717", 0.32),
            rect("Headline stripe", 0.90, 0.012, "#c93232", 0.225),
            text("NEWS HEADLINE", 0.05, "#ffffff", 0.32),
        ],
        "shape-highlight" => vec![rect("Marker highlight", 0.4, 0.055, "#ffdc0066", 0.0)],
        "shape-circle" => vec![
            json!({"kind":"shape","name":"Circle highlight","shape":"circle",
            "width":0.0,"height":0.0,"fill":"","stroke":"#ffda22","strokeWidth":0.008,"size":0.35}),
        ],
        "shape-arrow" => vec![
            json!({"kind":"shape","name":"Pointer arrow","shape":"arrow",
            "width":0.0,"height":0.0,"fill":"#ffda22","strokeWidth":0.012,"size":0.35}),
        ],
        "shape-line" => vec![json!({"kind":"shape","name":"Underline","shape":"line",
            "width":0.0,"height":0.0,"fill":"#ffda22","strokeWidth":0.006,"size":0.5})],
        "shape-callout" => vec![
            json!({"kind":"shape","name":"Callout panel","shape":"square","width":0.44,"height":0.13,
                "fill":"#171717ee","stroke":"#ffda22","strokeWidth":0.003,"cornerRadius":0.018}),
            text("CALLOUT", 0.045, "#ffffff", 0.0),
        ],
        _ => return None,
    })
}

fn overlay_hex(value: &Value) -> Result<String, ApiError> {
    let s = value
        .as_str()
        .ok_or_else(|| invalid("Overlay color must be hex"))?;
    if !matches!(s.len(), 7 | 9)
        || !s.starts_with('#')
        || !s[1..].bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(invalid("Use #RRGGBB or #RRGGBBAA"));
    }
    Ok(s.to_owned())
}
fn overlay_num(
    layer: &Value,
    key: &str,
    min: f64,
    max: f64,
    default: f64,
) -> Result<f64, ApiError> {
    layer
        .get(key)
        .map(|v| number(v, min, max))
        .transpose()
        .map(|v| v.unwrap_or(default))
}

pub fn overlay_gradient_schema() -> Value {
    json!({"type":"object","properties":{"from":{"type":"string","minLength":7,"maxLength":9},"to":{"type":"string","minLength":7,"maxLength":9},"angle":{"type":"number","minimum":-360,"maximum":360}},"required":["from","to","angle"],"additionalProperties":false})
}
pub fn validate_overlay_gradient(g: &Value) -> Result<Value, ApiError> {
    if !g.as_object().is_some_and(|o| o.len() == 3) {
        return Err(invalid("Specify start color, end color and gradient angle"));
    }
    Ok(
        json!({"from":overlay_hex(&g["from"])?,"to":overlay_hex(&g["to"])?,"angle":number(&g["angle"],-360.0,360.0)?}),
    )
}
/// Visual layer index -> persistent linked slot. The order of the recipe
/// remains the visual stacking order; only its identity map is permuted.
pub fn template_layer_slots(recipe: &Value, count: usize) -> Result<Vec<usize>, ApiError> {
    if count == 0 || count > 24 {
        return Err(invalid("Invalid template layer count"));
    }
    let Some(raw) = recipe.get("templateLayerSlots") else {
        return Ok((0..count).collect());
    };
    let slots = raw
        .as_array()
        .filter(|a| a.len() == count)
        .ok_or_else(|| invalid("Invalid template layer slot map"))?
        .iter()
        .map(|v| {
            v.as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .filter(|n| *n < count)
                .ok_or_else(|| invalid("Invalid template layer slot"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    if slots
        .iter()
        .copied()
        .collect::<std::collections::BTreeSet<_>>()
        .len()
        != count
    {
        return Err(invalid("Duplicate template layer slot"));
    }
    Ok(slots)
}

pub fn overlay_operation_schema() -> Value {
    let num = |lo: f64, hi: f64| json!({"type":"number","minimum":lo,"maximum":hi});
    let color = json!({"type":"string","minLength":7,"maxLength":9});
    let keys = json!({"type":"array","minItems":1,"maxItems":128,"items":{"type":"object","properties":{
        "property":{"enum":["scale","offsetX","offsetY","rotation","opacity"]},"at":num(0.0,1.0),
        "value":{"type":"number"},"ease":{"type":"array","minItems":4,"maxItems":4,"items":num(-10.0,10.0)}},
        "required":["property","at","value"],"additionalProperties":false}});
    let common = json!({"offsetX":num(-3.0,3.0),"offsetY":num(-3.0,3.0),"rotation":num(-180.0,180.0),
        "scale":num(0.05,8.0),"opacity":num(0.0,1.0),"keys":keys,
        "startFraction":num(0.0,1.0),"endFraction":num(0.0,1.0)});
    let mut shape = common.clone();
    shape["kind"] = json!({"const":"shape"});
    shape["name"] = json!({"type":"string","minLength":1,"maxLength":128});
    shape["shape"] =
        json!({"enum":["square","circle","triangle","parallelogram","trapezoid","line","arrow"]});
    shape["size"] = num(0.01, 2.0);
    shape["width"] = num(0.0, 2.0);
    shape["height"] = num(0.0, 2.0);
    let optional_color = json!({"anyOf":[{"const":""},color.clone()]});
    shape["fill"] = optional_color.clone();
    shape["stroke"] = optional_color.clone();
    shape["strokeWidth"] = num(0.0, 0.5);
    shape["cornerRadius"] = num(0.0, 0.5);
    let mut media_common = common.clone();
    media_common["stretchX"] = num(model::ranges::MIN_STRETCH, model::ranges::MAX_STRETCH);
    media_common["stretchY"] = media_common["stretchX"].clone();
    media_common["flipH"] = json!({"type":"boolean"});
    media_common["flipV"] = json!({"type":"boolean"});
    media_common["blend"] = json!({"enum":["normal","multiply","screen","add","lighten","darken"]});
    media_common["crop"] = json!({"type":"object","properties":{"left":num(0.0,0.9),"top":num(0.0,0.9),"right":num(0.0,0.9),"bottom":num(0.0,0.9)},"required":["left","top","right","bottom"],"additionalProperties":false});
    media_common["mask"] = json!({"type":"object","properties":{"shape":{"enum":["linear","mirror","circle","rectangle","heart","star"]},"x":num(-2.0,2.0),"y":num(-2.0,2.0),"width":num(0.01,4.0),"height":num(0.01,4.0),"rotation":{"type":"number"},"roundness":num(0.0,1.0),"feather":num(0.0,1.0),"expansion":num(-1.0,1.0),"opacity":num(0.0,1.0),"invert":{"type":"boolean"}},"required":["shape"],"additionalProperties":false});
    let param_key = json!({"type":"object","properties":{"at":num(0.0,1.0),"value":{"type":"number"},"ease":{"type":"array","minItems":4,"maxItems":4,"items":num(-10.0,10.0)}},"required":["at","value"],"additionalProperties":false});
    media_common["videoEffects"] = json!({"type":"array","maxItems":32,"items":{"type":"object","properties":{
        "id":{"type":"string","minLength":1,"maxLength":128},"enabled":{"type":"boolean"},
        "params":{"type":"object","maxProperties":128,"additionalProperties":{"type":"number"}},
        "keys":{"type":"object","maxProperties":128,"additionalProperties":{"type":"array","maxItems":128,"items":param_key}}},
        "required":["id"],"additionalProperties":false}});
    media_common["keys"]["items"]["properties"]["property"]["enum"] = json!([
        "scale",
        "offsetX",
        "offsetY",
        "rotation",
        "opacity",
        "maskX",
        "maskY",
        "maskWidth",
        "maskHeight",
        "maskRotation",
        "maskRoundness",
        "maskFeather",
        "maskExpansion",
        "maskOpacity"
    ]);
    let slot = json!({"type":"object","properties":{
        "id":{"type":"string","minLength":1,"maxLength":128,"pattern":"^[A-Za-z0-9_-]+$"},
        "label":{"type":"string","minLength":1,"maxLength":128}},
        "required":["id","label"],"additionalProperties":false});
    let mut image = media_common.clone();
    image["kind"] = json!({"const":"image"});
    image["mediaId"] = json!({"type":"string","minLength":1,"maxLength":128});
    image["assetId"] = json!({"type":"string","minLength":1,"maxLength":128});
    image["slot"] = slot.clone();
    image["gradient"] = overlay_gradient_schema();
    let mut video = media_common;
    video["kind"] = json!({"const":"video"});
    video["mediaId"] = json!({"type":"string","minLength":1,"maxLength":128});
    video["assetId"] = json!({"type":"string","minLength":1,"maxLength":128});
    video["slot"] = slot;
    let blur = json!({"kind":{"const":"blur"},"radius":num(1.0,50.0),"opacity":num(0.0,1.0),"keys":common["keys"].clone(),
        "startFraction":num(0.0,1.0),"endFraction":num(0.0,1.0)});
    let mut title = common;
    title["kind"] = json!({"const":"text"});
    // Typography theme part identity, set when a preset is saved from a
    // selected Main+Supporting pair. Ignored by placement.
    title["role"] = json!({"enum":["main","supporting"]});
    title["content"] = json!({"type":"string","minLength":1,"maxLength":2048});
    title["fontFamily"] = json!({"type":"string","minLength":1,"maxLength":128});
    title["fontSize"] = num(0.01, 0.5);
    title["fontWeight"] = num(100.0, 900.0);
    title["color"] = color.clone();
    title["background"] = optional_color;
    title["maxWidth"] = num(0.0, 1.0);
    title["maxHeight"] = num(0.0, 1.0);
    title["fontSize"] = num(0.01, 1.0);
    title["italic"] = json!({"type":"boolean"});
    title["align"] = json!({"enum":["left","center","right"]});
    title["textOpacity"] = num(0.0, 1.0);
    title["strokeWidth"] = num(0.0, 1.0);
    title["strokeColor"] = color.clone();
    title["shadow"] = json!({"type":"boolean"});
    title["backgroundFit"] = json!({"type":"boolean"});
    title["backgroundRadius"] = num(0.0, 1.0);
    title["backgroundPaddingX"] = num(0.0, 1.0);
    title["backgroundPaddingY"] = num(0.0, 1.0);
    title["lineHeight"] = num(0.5, 10.0);
    title["tracking"] = num(-1.0, 1.0);
    title["wordSpacing"] = num(0.0, 0.1);
    title["maxLines"] = json!({"type":"integer","minimum":0,"maximum":3});
    let accent = json!({"type":"object","properties":{"kind":{"type":"integer","minimum":0,"maximum":3},"color":color.clone(),
        "width":num(0.01,1.0),"height":num(0.002,1.0),"spacing":num(0.0,0.2),"offsetX":num(-0.5,0.5),
        "offsetY":num(-0.5,0.5),"opacity":num(0.0,1.0),"feather":num(0.0,1.0)},"additionalProperties":false});
    title["decoration"] = accent.clone();
    title["backdrop"] = accent;
    json!({"type":"object","properties":{
        "action":{"const":"overlay_add"},"start":num(0.0,14400.0),"duration":num(0.034,14400.0),
        "presetId":{"type":"string","minLength":1,"maxLength":128,"description":"Native overlay ID or custom:<name> from the overlay catalogue; prepare/import portable PNG assets before the batch."},
        "asTemplate":{"type":"boolean","description":"Custom saved scene only; collapse its outer native compound group into one timeline clip."},
        "expectedTemplateRevision":{"type":"string","minLength":1,"maxLength":64,"description":"Optional saved-template revision guard; reject stale drafts."},
        "templateLinkId":{"type":"string","minLength":1,"maxLength":128},
        "templateLayerSlots":{"type":"array","minItems":1,"maxItems":24,"items":{"type":"integer","minimum":0,"maximum":23}},
        "typographyOnly":{"type":"boolean","description":"Library classification for authored typography presets."},
        "typographyInstance":{"type":"boolean","description":"Preserve the authored Typography inspector identity."},
        "templateLinkBaseline":{"type":"array","minItems":1,"maxItems":24,"items":{"type":"object","properties":{"color":{"type":"string","maxLength":9},"strokeColor":{"type":"string","maxLength":9},"background":{"type":"string","maxLength":9},"fill":{"type":"string","maxLength":9},"stroke":{"type":"string","maxLength":9}},"additionalProperties":false}},
        "linkTemplate":{"type":"boolean","description":"Opt-in persistent link for a saved editable composition."},
        "templateOverrides":{"type":"array","minItems":1,"maxItems":96,"description":"Custom preset only. Zero-based layer indices from preset_catalogue includeSettings; replace text, same-kind imported media or colors without changing stored layout.","items":{"type":"object","properties":{"layerIndex":{"type":"integer","minimum":0,"maximum":23},"field":{"enum":["content","mediaId","color","background","strokeColor","fill","stroke"]},"value":{"type":"string","minLength":1,"maxLength":2048}},"required":["layerIndex","field","value"],"additionalProperties":false}},
        "layers":{"type":"array","minItems":1,"maxItems":24,"items":{"oneOf":[
            {"type":"object","properties":shape,"required":["kind","name","shape","width","height","fill"],"additionalProperties":false},
            {"type":"object","properties":title,"required":["kind","content"],"additionalProperties":false},
            {"type":"object","properties":image,"required":["kind"],"oneOf":[{"required":["mediaId"]},{"required":["assetId"]},{"required":["slot"]}],"additionalProperties":false},
            {"type":"object","properties":video,"required":["kind"],"oneOf":[{"required":["mediaId"]},{"required":["assetId"]},{"required":["slot"]}],"additionalProperties":false},
            {"type":"object","properties":blur,"required":["kind","radius"],"additionalProperties":false}]}},
        "compoundHierarchy":{"type":"array","minItems":1,"maxItems":24,"items":{"type":"object","properties":{"layers":{"type":"array","minItems":2,"maxItems":24,"items":{"type":"integer","minimum":0,"maximum":23}},"collapsed":{"type":"boolean"},"style":{"type":"object"}},"required":["layers","collapsed"],"additionalProperties":false}},
        "parentStyle":{"type":"object","properties":{"scale":{"type":"number"},"offsetX":{"type":"number"},"offsetY":{"type":"number"},"rotation":{"type":"number"},"stretchX":{"type":"number"},"stretchY":{"type":"number"},"opacity":{"type":"number"},"keys":{"type":"array","maxItems":2048,"items":{"type":"object"}},"effects":{"type":"array","maxItems":128,"items":{"type":"object"}},"mask":{"type":"object"},"motion":{"type":"object"}},"additionalProperties":false},
        "background":{"enum":["original","darkened","solid","image","blurred","video"]},"backgroundColor":color,
        "backgroundBlurRadius":num(1.0,50.0),"backgroundGradient":overlay_gradient_schema(),
        "backgroundMediaId":{"type":"string","minLength":1,"maxLength":128},
        "backgroundOpacity":num(0.0,1.0),"fadeIn":num(0.0,10.0),"fadeOut":num(0.0,10.0),
        "motionIn":{"enum":["none","slide-left","slide-right","slide-up","slide-down","zoom-in","zoom-out"]},
        "motionOut":{"enum":["none","slide-left","slide-right","slide-up","slide-down","zoom-in","zoom-out"]},
        "motionInSeconds":num(0.0,10.0),"motionOutSeconds":num(0.0,10.0),"motionStrength":num(0.05,1.0)},
        "required":["action","start","duration"],"additionalProperties":false,
        "oneOf":[{"required":["presetId"]},{"required":["layers"]}]})
}

/// A portable, editable shape/text snapshot. Refuse project-specific media
/// and unsupported native properties instead of silently losing them.
pub fn overlay_snapshot(
    project: &Project,
    group: &str,
    config: &std::path::Path,
) -> Result<Value, ApiError> {
    snapshot_composition(project, group, true, false, config, &[])
}

pub fn typography_snapshot(
    project: &Project,
    target: &str,
    grouped: bool,
    config: &std::path::Path,
) -> Result<Value, ApiError> {
    snapshot_composition(project, target, grouped, true, config, &[])
}

/// Snapshot an explicit set of ungrouped title clips (a Main+Supporting
/// pair) as one typography preset recipe.
pub fn typography_snapshot_clips(
    project: &Project,
    clip_ids: &[String],
    config: &std::path::Path,
) -> Result<Value, ApiError> {
    snapshot_composition(project, "", false, true, config, clip_ids)
}

fn snapshot_composition(
    project: &Project,
    target: &str,
    grouped: bool,
    typography: bool,
    config: &std::path::Path,
    clip_ids: &[String],
) -> Result<Value, ApiError> {
    let t = project.active();
    let group = if grouped { target } else { "" };
    let mut members = t
        .clips
        .iter()
        .filter(|c| {
            if !clip_ids.is_empty() {
                clip_ids.contains(&c.id) && concat_project::drag_edit::group_of(c).is_none()
            } else if grouped {
                concat_project::drag_edit::group_of(c) == Some(group)
            } else {
                c.id == target && concat_project::drag_edit::group_of(c).is_none()
            }
        })
        .collect::<Vec<_>>();
    if !clip_ids.is_empty() && members.len() != clip_ids.len() {
        return Err(invalid("Selected title clips changed; select the pair again"));
    }
    let minimum = if typography { 1 } else { 2 };
    if !(minimum..=24).contains(&members.len()) {
        return Err(invalid(if typography {
            "Select an editable composition within the native layer limit"
        } else {
            "Select a native overlay group of 2–24 layers"
        }));
    }
    if typography && !members.iter().any(|c| is_title(c)) {
        return Err(invalid("Typography requires an authored text layer"));
    }
    let styles = concat_project::compound::parent_styles(t).map_err(|e| refused(&e.to_string()))?;
    if typography {
        members.sort_by(|a, b| {
            let track = |c: &Clip| {
                t.tracks
                    .iter()
                    .position(|track| track.id == c.track_id)
                    .unwrap_or(usize::MAX)
            };
            track(a)
                .cmp(&track(b))
                .then_with(|| a.start.total_cmp(&b.start))
                .then_with(|| a.id.cmp(&b.id))
        });
    } else {
        members.sort_by_key(|c| {
            t.tracks
                .iter()
                .position(|track| track.id == c.track_id)
                .unwrap_or(usize::MAX)
        });
    }
    let hierarchy = concat_project::compound::nodes(t).map_err(|e| refused(&e.to_string()))?;
    let mut groups = Vec::new();
    for (id, node) in &hierarchy {
        if !node
            .member_ids
            .iter()
            .any(|child| members.iter().any(|c| &c.id == child))
        {
            continue;
        }
        if !node
            .member_ids
            .iter()
            .all(|child| members.iter().any(|c| &c.id == child))
        {
            return Err(refused(
                "Overlay hierarchy extends outside the selected group",
            ));
        }
        let indices = members
            .iter()
            .enumerate()
            .filter(|(_, c)| concat_project::compound::contains(c, id))
            .map(|(i, _)| i)
            .collect::<Vec<_>>();
        let collapsed = members
            .iter()
            .filter(|c| concat_project::compound::contains(c, id))
            .all(|c| concat_project::drag_edit::is_group_collapsed(c, id));
        let mut row = json!({"layers":indices,"collapsed":collapsed});
        if let Some(style) = styles.get(id) {
            row["style"] =
                serde_json::to_value(style).map_err(|e| ApiError::failed(e.to_string()))?;
        }
        groups.push(row);
    }
    groups.sort_by_key(|row| row["layers"].as_array().map_or(0, Vec::len));
    let start = members
        .iter()
        .map(|c| c.start)
        .fold(f64::INFINITY, f64::min);
    let end = members
        .iter()
        .map(|c| c.start + c.duration)
        .fold(f64::NEG_INFINITY, f64::max);
    let duration = end - start;
    if !duration.is_finite() || duration <= 0.0 {
        return Err(invalid("Invalid overlay group span"));
    }
    let mut layers = Vec::new();
    for c in members {
        if (c.extra.get("concatOverlayMember").and_then(Value::as_bool) != Some(true)
            && !(typography && is_title(c)))
            || (!matches!(c.kind, ClipKind::Image | ClipKind::Video)
                && (c.flip_h
                    || c.flip_v
                    || c.stretch_x != 1.0
                    || c.stretch_y != 1.0
                    || !c.blend.is_empty() && c.blend != "normal"
                    || c.crop.is_some()
                    || c.mask.is_some()
                    || (c.kind != ClipKind::Layer && !c.video_effects.is_empty())))
            || c.transition_in.is_some()
        {
            return Err(refused(
                "Overlay has unsupported layer properties; preserve it in the project",
            ));
        }
        let mut layer = match c.kind {
            ClipKind::Shape => {
                let shape = c
                    .shape
                    .as_ref()
                    .ok_or_else(|| invalid("Missing shape style"))?;
                json!({"kind":"shape","name":c.name,"shape":shape.kind.id(),"size":shape.size,"width":shape.width,
                    "height":shape.height,"fill":shape.fill,"stroke":shape.stroke,"strokeWidth":shape.stroke_width,"cornerRadius":shape.corner_radius})
            }
            ClipKind::Text if is_title(c) => {
                let style = serde_json::to_value(c.text.as_ref().expect("title"))
                    .map_err(|e| ApiError::failed(e.to_string()))?;
                let mut out = json!({"kind":"text"});
                for key in [
                    "content",
                    "fontFamily",
                    "fontSize",
                    "fontWeight",
                    "italic",
                    "color",
                    "align",
                    "strokeWidth",
                    "strokeColor",
                    "shadow",
                    "background",
                    "backgroundFit",
                    "backgroundRadius",
                    "backgroundPaddingX",
                    "backgroundPaddingY",
                    "lineHeight",
                    "tracking",
                    "wordSpacing",
                    "maxLines",
                    "maxWidth",
                    "maxHeight",
                    "decoration",
                    "backdrop",
                ] {
                    if let Some(v) = style.get(key) {
                        if !v.is_null() {
                            out[key] = v.clone();
                        }
                    }
                }
                out["textOpacity"] = style["opacity"].clone();
                out
            }
            ClipKind::Layer => {
                let effects = &c.video_effects;
                if effects.len() != 1
                    || effects[0].id != "concat.gaussian-blur"
                    || !effects[0].keys.is_empty()
                    || effects[0].params.keys().any(|k| k != "radius")
                    || c.keys.iter().any(|k| k.property != KeyProperty::Opacity)
                {
                    return Err(refused(
                        "Only native Gaussian blur overlay backgrounds can be saved",
                    ));
                }
                json!({"kind":"blur","radius":effects[0].params.get("radius").copied().unwrap_or(10.0),"opacity":c.opacity})
            }
            ClipKind::Image => {
                let media = project
                    .media_by_id(&c.media_id)
                    .filter(|m| m.kind == model::MediaKind::Image)
                    .ok_or_else(|| refused("Overlay image source is missing"))?;
                if media.placeholder {
                    json!({"kind":"image","slot":{"id":media.id.clone(),"label":media.name.clone()}})
                } else {
                    let asset =
                        save_portable_overlay_asset(config, std::path::Path::new(&media.path))?;
                    json!({"kind":"image","assetId":asset})
                }
            }
            ClipKind::Video => {
                let media = project
                    .media_by_id(&c.media_id)
                    .filter(|m| m.kind == model::MediaKind::Video)
                    .ok_or_else(|| refused("Overlay video source is missing"))?;
                if media.placeholder {
                    json!({"kind":"video","slot":{"id":media.id.clone(),"label":media.name.clone()}})
                } else {
                    if c.source_start.abs() > 1e-6
                        || (c.speed - 1.0).abs() > 1e-6
                        || c.speed_curve.is_some()
                        || c.muted != Some(true)
                        || !c.filters.is_empty()
                    {
                        return Err(refused(
                            "Portable video overlays require a muted, unretimed clip starting at source zero",
                        ));
                    }
                    let asset =
                        save_portable_overlay_video(config, std::path::Path::new(&media.path))?;
                    json!({"kind":"video","assetId":asset})
                }
            }
            _ => return Err(refused("Unsupported overlay layer kind")),
        };
        if (c.start - start).abs() > 1e-6 || (c.duration - duration).abs() > 1e-6 {
            layer["startFraction"] = json!(((c.start - start) / duration).clamp(0.0, 1.0));
            layer["endFraction"] =
                json!(((c.start + c.duration - start) / duration).clamp(0.0, 1.0));
        }
        if let Some(g) = c.extra.get("concatOverlayGradient") {
            if c.kind == ClipKind::Image {
                layer["gradient"] = validate_overlay_gradient(g)?;
            }
        }
        if c.kind != ClipKind::Layer {
            layer["scale"] = json!(c.scale);
            layer["offsetX"] = json!(c.offset_x);
            layer["offsetY"] = json!(c.offset_y);
            layer["rotation"] = json!(c.rotation);
            layer["opacity"] = json!(c.opacity);
        }
        if matches!(c.kind, ClipKind::Image | ClipKind::Video) {
            if c.stretch_x != 1.0 {
                layer["stretchX"] = json!(c.stretch_x);
            }
            if c.stretch_y != 1.0 {
                layer["stretchY"] = json!(c.stretch_y);
            }
            if c.flip_h {
                layer["flipH"] = json!(true);
            }
            if c.flip_v {
                layer["flipV"] = json!(true);
            }
            if !c.blend.is_empty() && c.blend != "normal" {
                layer["blend"] = json!(c.blend);
            }
            if let Some(crop) = &c.crop {
                layer["crop"] = json!(crop);
            }
            if let Some(mask) = &c.mask {
                layer["mask"] = json!(mask);
            }
            if !c.video_effects.is_empty() {
                layer["videoEffects"] = json!(c.video_effects);
                overlay_media_effects(&layer["videoEffects"])?;
            }
        }
        if !c.keys.is_empty() {
            if c.keys.len() > 128
                || c.keys.iter().any(|k| {
                    !(matches!(
                        k.property,
                        KeyProperty::Scale
                            | KeyProperty::OffsetX
                            | KeyProperty::OffsetY
                            | KeyProperty::Rotation
                            | KeyProperty::Opacity
                    ) || matches!(c.kind, ClipKind::Image | ClipKind::Video)
                        && KeyProperty::MASK.contains(&k.property))
                })
            {
                return Err(refused("Unsupported overlay keyframe property"));
            }
            layer["keys"] =
                serde_json::to_value(&c.keys).map_err(|e| ApiError::failed(e.to_string()))?;
        }
        layers.push(layer);
    }
    let mut recipe =
        json!({"action":"overlay_add","start":0.0,"duration":duration,"layers":layers});
    if groups.len() > 1 || groups.first().is_some_and(|row| row["collapsed"] == true) {
        recipe["compoundHierarchy"] = json!(groups);
        portable_overlay_hierarchy(&recipe)?;
    } else if let Some(style) = styles.get(group) {
        recipe["parentStyle"] =
            serde_json::to_value(style).map_err(|e| ApiError::failed(e.to_string()))?;
        portable_overlay_parent(&recipe["parentStyle"])?;
    }
    Ok(recipe)
}

/// Validate the same persisted native style, with a portable-recipe size bound.
pub fn portable_overlay_parent(
    raw: &Value,
) -> Result<concat_project::compound::CompoundStyle, ApiError> {
    if !raw.is_object()
        || serde_json::to_vec(raw)
            .map_err(|e| invalid(&e.to_string()))?
            .len()
            > 64 * 1024
    {
        return Err(invalid(
            "Invalid or oversized portable overlay parent style",
        ));
    }
    let style: concat_project::compound::CompoundStyle =
        serde_json::from_value(raw.clone()).map_err(|e| invalid(&e.to_string()))?;
    style.validate().map_err(|e| refused(&e.to_string()))?;
    Ok(style)
}

/// Preset-local layer indices, not persistent project IDs. Strict laminar
/// sets let the native grouping command reconstruct children before parents.
pub struct PortableOverlayGroup {
    pub layers: Vec<usize>,
    pub collapsed: bool,
    pub style: Option<concat_project::compound::CompoundStyle>,
}
pub fn portable_overlay_hierarchy(op: &Value) -> Result<Vec<PortableOverlayGroup>, ApiError> {
    let Some(raw) = op.get("compoundHierarchy") else {
        return Ok(Vec::new());
    };
    if op.get("parentStyle").is_some()
        || op.get("presetId").is_some()
        || op["background"].as_str().is_some_and(|v| v != "original")
    {
        return Err(invalid(
            "Hierarchy requires explicit layers, original background and no separate parentStyle",
        ));
    }
    let count = op["layers"]
        .as_array()
        .filter(|v| (2..=24).contains(&v.len()))
        .map(Vec::len)
        .ok_or_else(|| invalid("Hierarchy requires 2–24 layers"))?;
    let rows = raw
        .as_array()
        .filter(|v| (1..=24).contains(&v.len()))
        .ok_or_else(|| invalid("Invalid portable compound hierarchy"))?;
    if serde_json::to_vec(raw)
        .map_err(|e| invalid(&e.to_string()))?
        .len()
        > 256 * 1024
    {
        return Err(invalid("Portable hierarchy exceeds size limit"));
    }
    let mut groups = Vec::<PortableOverlayGroup>::new();
    for row in rows {
        if !row.as_object().is_some_and(|o| {
            o.keys()
                .all(|k| matches!(k.as_str(), "layers" | "collapsed" | "style"))
        }) {
            return Err(invalid("Unknown portable group field"));
        }
        let mut indices = Vec::new();
        for v in row["layers"]
            .as_array()
            .filter(|v| (2..=24).contains(&v.len()))
            .ok_or_else(|| invalid("Invalid portable group layers"))?
        {
            let i = v
                .as_u64()
                .filter(|i| *i < count as u64)
                .ok_or_else(|| invalid("Layer index out of range"))? as usize;
            if indices.contains(&i) {
                return Err(invalid("Duplicate layer index"));
            }
            indices.push(i);
        }
        indices.sort_unstable();
        for existing in &groups {
            let common = indices
                .iter()
                .filter(|i| existing.layers.contains(i))
                .count();
            if common > 0
                && (common != indices.len() && common != existing.layers.len()
                    || indices == existing.layers)
            {
                return Err(invalid(
                    "Compound groups must form a strict nested hierarchy",
                ));
            }
        }
        groups.push(PortableOverlayGroup {
            layers: indices,
            collapsed: row["collapsed"]
                .as_bool()
                .ok_or_else(|| invalid("Missing collapse state"))?,
            style: row.get("style").map(portable_overlay_parent).transpose()?,
        });
    }
    groups.sort_by_key(|g| g.layers.len());
    if groups.last().is_none_or(|g| g.layers.len() != count)
        || (0..count).any(|i| groups.iter().filter(|g| g.layers.contains(&i)).count() > 16)
    {
        return Err(invalid(
            "Hierarchy must cover all layers and respect native nesting depth",
        ));
    }
    Ok(groups)
}

/// Preserve authored native effect links without flattening or silently dropping keys.
fn overlay_media_effects(raw: &Value) -> Result<Vec<AppliedFilter>, ApiError> {
    let chain: Vec<AppliedFilter> = serde_json::from_value(raw.clone())
        .map_err(|e| invalid(&format!("Invalid overlay effect chain: {e}")))?;
    if chain.len() > 32 {
        return Err(invalid("Overlay effect chain exceeds 32 links"));
    }
    let mut key_count = 0usize;
    for effect in &chain {
        concat_effects::Catalogue::builtin()
            .get(&effect.id)
            .filter(|p| p.id() == effect.id && p.kind() == concat_effects::manifest::Kind::Effect)
            .ok_or_else(|| invalid("Unknown native overlay effect"))?;
        if !gpu_catalogue_has("video_effects", &effect.id)
            && !matches!(effect.id.as_str(), "concat.adjust" | "concat.box-blur")
        {
            return Err(refused(
                "Overlay effect is not supported by the GPU renderer",
            ));
        }
        if effect.params.len() > 128
            || effect.keys.len() > 128
            || effect.params.values().any(|n| !n.is_finite())
        {
            return Err(invalid(
                "Invalid or oversized native overlay effect parameters",
            ));
        }
        if effect.id != "concat.adjust" && effect.id != "concat.box-blur" {
            let settings = json!(effect.params);
            effect_overrides(&effect.id, (!effect.params.is_empty()).then_some(&settings))?;
        }
        for run in effect.keys.values() {
            key_count = key_count.saturating_add(run.len());
            if key_count > 512 || run.len() > 128 {
                return Err(invalid("Overlay effect keyframe workload exceeds limits"));
            }
            if run.iter().any(|k| {
                !k.at.is_finite()
                    || !(0.0..=1.0).contains(&k.at)
                    || !k.value.is_finite()
                    || k.ease.0.iter().any(|n| !n.is_finite())
            }) {
                return Err(invalid("Invalid overlay effect keyframe"));
            }
        }
        if !concat_project::particle_validation::valid(effect) {
            return Err(invalid("Invalid particle overlay effect"));
        }
    }
    Ok(chain)
}

/// Discover saved recipes without requiring a separate rendering or edit path.
/// Discover built-in PNGs separately from composition recipes.
pub fn overlay_asset_catalogue() -> Result<Value, ApiError> {
    // Built-in artwork is immutable, so decode its metadata once per process.
    // This keeps repeated GUI search keystrokes and paged MCP discovery cheap.
    static CACHE: std::sync::OnceLock<Result<Value, String>> = std::sync::OnceLock::new();
    match CACHE.get_or_init(||{
        let assets=concat_project::overlay_assets::builtin_catalog().map_err(|e|e.to_string())?;
        let mut rows=Vec::with_capacity(assets.len());
        for asset in assets{
            let bytes=concat_project::overlay_assets::builtin_png(&asset.id)
                .ok_or_else(||format!("Missing embedded PNG bytes for {}",asset.id))?;
            let meta=overlay_png_metadata(bytes).map_err(|e|e.to_string())?;
            rows.push(json!({
                "id":asset.id,"name":asset.name,"category":asset.category,"family":"overlay-asset",
                "width":meta["width"],"height":meta["height"],"aspectRatio":meta["aspectRatio"],
                "aspectRatioValue":meta["aspectRatioValue"],"hasAlphaChannel":meta["hasAlphaChannel"],
                "hasTransparency":meta["hasTransparency"],"colorType":meta["colorType"],
                "decodedColorType":meta["decodedColorType"],"bitDepth":meta["bitDepth"],
                "decodedBitDepth":meta["decodedBitDepth"],"colorSpace":meta["colorSpace"],
                "hasSrgbChunk":meta["hasSrgbChunk"],"hasIccProfile":meta["hasIccProfile"],
                "hasGammaChunk":meta["hasGammaChunk"],"hasChromaticitiesChunk":meta["hasChromaticitiesChunk"],
                "byteSize":meta["byteSize"],"mediaKind":"image","integrityStatus":"verified","thumbnailStatus":"generated-on-demand",
                "license":asset.license,"source":asset.origin,"origin":asset.origin,"tags":asset.tags,
                "availability":"bundled","availableLocally":true,"localAvailability":"bundled",
                "livePreviewCompatibility":"supported","gpuExportCompatibility":"not-verified",
                "thumbnailSource":"decoded-source-png","thumbnailCache":"content-addressed-v2",
                "prepareTool":"overlay_asset_prepare","placementAction":"overlay_add","layerKind":"image"
            }));
        }
        Ok(json!(rows))
    }){
        Ok(rows)=>Ok(rows.clone()),
        Err(error)=>Err(ApiError::failed(error.clone())),
    }
}

fn unavailable_shared_overlay_asset_row(
    id: &str,
    path: &std::path::Path,
    media_kind: &str,
    status: &str,
    reason: &str,
    byte_size: Option<u64>,
    local_available: bool,
) -> Value {
    let is_video = media_kind == "video";
    let availability = if local_available {
        "shared-library"
    } else {
        "missing"
    };
    json!({
        "id":id,"name":overlay_display_name(path,id),
        "category":format!("Unavailable — {status}"),"family":"overlay-asset",
        "mediaKind":media_kind,"animated":is_video,"integrityStatus":status,
        "thumbnailStatus":"unavailable","thumbnailError":reason,"thumbnailSource":"unavailable",
        "thumbnailCache":"content-addressed-v2","byteSize":byte_size,
        "license":"Not recorded","source":if local_available{"User-supplied shared asset"}else{"Missing shared asset"},
        "origin":if local_available{"User-supplied shared asset"}else{"Missing shared asset"},
        "tags":["custom","user-supplied","unavailable",status],
        "availability":availability,"availableLocally":local_available,"localAvailability":availability,
        "livePreviewCompatibility":"unsupported","gpuExportCompatibility":"not-verified",
        "prepareTool":"overlay_asset_prepare","placementAction":"overlay_add",
        "layerKind":if is_video{"video"}else{"image"}
    })
}

/// Discover shared custom PNGs as well as the embedded catalogue.
pub fn shared_overlay_asset_catalogue(config: &std::path::Path) -> Result<Value, ApiError> {
    let mut rows = overlay_asset_catalogue()?
        .as_array()
        .cloned()
        .unwrap_or_default();
    if !config.join("overlay-assets").exists() {
        return Ok(json!(rows));
    }
    let folder = video_asset_folder(config, false)?;
    // The catalogue is requested by the UI during refreshes. Reuse probed
    // metadata while every file's name, size and modification time is stable.
    let mut fingerprint_parts = Vec::new();
    for entry in std::fs::read_dir(&folder).map_err(|e| ApiError::failed(e.to_string()))? {
        let path = entry.map_err(|e| ApiError::failed(e.to_string()))?.path();
        let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let meta = std::fs::symlink_metadata(&path).map_err(|e| ApiError::failed(e.to_string()))?;
        let modified = meta
            .modified()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|time| time.as_nanos())
            .unwrap_or_default();
        fingerprint_parts.push(format!(
            "{name}:{}:{modified}:{}",
            meta.len(),
            meta.file_type().is_symlink()
        ));
    }
    fingerprint_parts.sort();
    use sha2::{Digest, Sha256};
    let fingerprint = format!(
        "{:x}",
        Sha256::digest(fingerprint_parts.join("\n").as_bytes())
    );
    static SHARED_CACHE: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<std::path::PathBuf, (String, Value)>>,
    > = std::sync::OnceLock::new();
    if let Ok(cache) = SHARED_CACHE
        .get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
        .lock()
    {
        if let Some((cached_fingerprint, catalogue)) = cache.get(&folder) {
            if cached_fingerprint == &fingerprint {
                return Ok(catalogue.clone());
            }
        }
    }
    let mut custom = std::collections::BTreeMap::<String, std::path::PathBuf>::new();
    for entry in std::fs::read_dir(&folder).map_err(|e| ApiError::failed(e.to_string()))? {
        let path = entry.map_err(|e| ApiError::failed(e.to_string()))?.path();
        let Some(filename) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let filename = filename.rsplit_once("--").map_or(filename, |(_, id)| id);
        let Some(id) = filename.strip_suffix(".png") else {
            continue;
        };
        if !id.starts_with("custom-") || !concat_project::overlay_assets::valid_asset_id(id) {
            continue;
        }
        let meta = std::fs::symlink_metadata(&path).map_err(|e| ApiError::failed(e.to_string()))?;
        if !meta.is_file() || meta.file_type().is_symlink() {
            continue;
        }
        let id = id.to_owned();
        if let Some(existing) = custom.get(&id) {
            if existing.file_name().and_then(|s| s.to_str()) == Some(filename) {
                continue;
            }
        }
        custom.insert(id, path);
    }
    for (id, path) in custom {
        let byte_size = std::fs::metadata(&path).ok().map(|meta| meta.len());
        let bytes = match overlay_png_bytes(&path) {
            Ok(bytes) => bytes,
            Err(error) => {
                rows.push(unavailable_shared_overlay_asset_row(
                    &id,
                    &path,
                    "image",
                    "unreadable",
                    &error.message,
                    byte_size,
                    true,
                ));
                continue;
            }
        };
        if overlay_hash(&bytes) != id {
            rows.push(unavailable_shared_overlay_asset_row(
                &id,
                &path,
                "image",
                "hash-mismatch",
                "Stored bytes do not match the content-addressed asset ID.",
                byte_size,
                true,
            ));
            continue;
        }
        let meta = match overlay_png_metadata(&bytes) {
            Ok(meta) => meta,
            Err(error) => {
                rows.push(unavailable_shared_overlay_asset_row(
                    &id,
                    &path,
                    "image",
                    "decode-failed",
                    &error.message,
                    byte_size,
                    true,
                ));
                continue;
            }
        };
        rows.push(json!({
            "id":id,"name":overlay_display_name(&path,&id),"category":"Custom","family":"overlay-asset",
            "width":meta["width"],"height":meta["height"],"aspectRatio":meta["aspectRatio"],
            "aspectRatioValue":meta["aspectRatioValue"],"hasAlphaChannel":meta["hasAlphaChannel"],
            "hasTransparency":meta["hasTransparency"],"colorType":meta["colorType"],
            "decodedColorType":meta["decodedColorType"],"bitDepth":meta["bitDepth"],
            "decodedBitDepth":meta["decodedBitDepth"],"colorSpace":meta["colorSpace"],
            "hasSrgbChunk":meta["hasSrgbChunk"],"hasIccProfile":meta["hasIccProfile"],
            "hasGammaChunk":meta["hasGammaChunk"],"hasChromaticitiesChunk":meta["hasChromaticitiesChunk"],
            "byteSize":meta["byteSize"],"mediaKind":"image","integrityStatus":"verified","thumbnailStatus":"generated-on-demand",
            "license":"Not recorded","source":"User-supplied shared asset","origin":"User-supplied shared asset",
            "tags":["custom","user-supplied"],
            "availability":"shared-library","availableLocally":true,"localAvailability":"shared-library",
            "livePreviewCompatibility":"supported","gpuExportCompatibility":"not-verified",
            "thumbnailSource":"decoded-source-png","thumbnailCache":"content-addressed-v2",
            "prepareTool":"overlay_asset_prepare","placementAction":"overlay_add","layerKind":"image"
        }));
    }
    // Portable videos and animated GIF/WebP assets use the same immutable
    // content-ID library. Probe their real stream metadata; do not infer frames
    // from filenames or assume every saved file is animated.
    let mut videos = std::collections::BTreeMap::<String, std::path::PathBuf>::new();
    for entry in std::fs::read_dir(&folder).map_err(|e| ApiError::failed(e.to_string()))? {
        let path = entry.map_err(|e| ApiError::failed(e.to_string()))?.path();
        let Some(filename) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let filename = filename.rsplit_once("--").map_or(filename, |(_, id)| id);
        let Some((id, _ext)) = filename.rsplit_once('.') else {
            continue;
        };
        if !id.starts_with("video-") || video_asset_filename(id).ok().as_deref() != Some(filename) {
            continue;
        }
        let meta = std::fs::symlink_metadata(&path).map_err(|e| ApiError::failed(e.to_string()))?;
        if !meta.is_file() || meta.file_type().is_symlink() {
            continue;
        }
        if videos.contains_key(id) {
            continue;
        }
        videos.insert(id.to_owned(), path);
    }
    for (id, path) in videos {
        let ext = id
            .rsplit_once('-')
            .map(|(_, ext)| ext)
            .ok_or_else(|| invalid("Invalid portable video asset ID"))?;
        let byte_size = std::fs::metadata(&path).ok().map(|meta| meta.len());
        let actual = match video_asset_id_from_path(&path, ext) {
            Ok(actual) => actual,
            Err(error) => {
                rows.push(unavailable_shared_overlay_asset_row(
                    &id,
                    &path,
                    "video",
                    "unreadable",
                    &error.message,
                    byte_size,
                    true,
                ));
                continue;
            }
        };
        if actual != id {
            rows.push(unavailable_shared_overlay_asset_row(
                &id,
                &path,
                "video",
                "hash-mismatch",
                "Stored bytes do not match the content-addressed asset ID.",
                byte_size,
                true,
            ));
            continue;
        }
        let Some(path_text) = path.to_str() else {
            rows.push(unavailable_shared_overlay_asset_row(
                &id,
                &path,
                "video",
                "unavailable",
                "Asset path is not valid UTF-8.",
                byte_size,
                true,
            ));
            continue;
        };
        let summary = match concat_host::media::probe(path_text) {
            Ok(summary) => summary,
            Err(error) => {
                rows.push(unavailable_shared_overlay_asset_row(
                    &id,
                    &path,
                    "video",
                    "decode-failed",
                    &error,
                    byte_size,
                    true,
                ));
                continue;
            }
        };
        let Some(video) = summary.video.as_ref() else {
            rows.push(unavailable_shared_overlay_asset_row(
                &id,
                &path,
                "video",
                "unsupported",
                "Asset has no decodable video stream.",
                byte_size,
                true,
            ));
            continue;
        };
        let duration = summary
            .duration
            .filter(|seconds| seconds.is_finite() && *seconds > 0.0);
        let estimated_frame_count = duration.and_then(|seconds| {
            let estimate = seconds * video.frame_rate;
            (estimate.is_finite() && estimate > 0.0 && estimate <= u64::MAX as f64)
                .then(|| estimate.round() as u64)
        });
        let mut a = video.width;
        let mut b = video.height;
        while b != 0 {
            let r = a % b;
            a = b;
            b = r;
        }
        let divisor = a.max(1);
        let frame_count_source = if video.frame_count.is_some() {
            "container"
        } else if estimated_frame_count.is_some() {
            "estimated"
        } else {
            "unavailable"
        };
        rows.push(json!({
            "id":id,"name":overlay_display_name(&path,&id),"category":"Animated Video","family":"overlay-asset",
            "mediaKind":"video","animated":true,"integrityStatus":"verified","thumbnailStatus":"generated-on-demand",
            "width":video.width,"height":video.height,
            "aspectRatio":format!("{}:{}",video.width/divisor,video.height/divisor),
            "aspectRatioValue":video.width as f64/video.height as f64,
            "durationSeconds":duration,"frameRate":video.frame_rate,"frameRateFraction":video.frame_rate_fraction,
            "frameCount":video.frame_count,"estimatedFrameCount":estimated_frame_count,"frameCountSource":frame_count_source,
            "codec":video.codec,"colorSpace":format!("{:?}",video.color_space),"colorRange":video.color_range,
            "hasAudio":summary.audio.is_some(),"byteSize":byte_size.unwrap_or_default(),
            "license":"Not recorded","source":"User-supplied shared asset","origin":"User-supplied shared asset",
            "tags":["custom","user-supplied","animated","video",ext],
            "availability":"shared-library","availableLocally":true,"localAvailability":"shared-library",
            "livePreviewCompatibility":if duration.is_some(){"supported"}else{"unsupported"},
            "gpuExportCompatibility":"not-verified","thumbnailSource":"decoded-video-frame",
            "thumbnailCache":"content-addressed-v2","prepareTool":"overlay_asset_prepare",
            "placementAction":"overlay_add","layerKind":"video"
        }));
    }
    let catalogue = json!(rows);
    if let Ok(mut cache) = SHARED_CACHE
        .get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
        .lock()
    {
        cache.insert(folder, (fingerprint, catalogue.clone()));
    }
    Ok(catalogue)
}

fn project_overlay_directory(
    project: &std::path::Path,
    name: &str,
) -> Result<Option<std::path::PathBuf>, ApiError> {
    let folder = project.join(name);
    match std::fs::symlink_metadata(&folder) {
        Ok(meta) if !meta.is_dir() || meta.file_type().is_symlink() => {
            Err(refused("Unsafe project overlay asset directory"))
        }
        Ok(_) => {
            if folder
                .canonicalize()
                .map_err(|e| ApiError::failed(e.to_string()))?
                != folder
            {
                return Err(refused("Unsafe project overlay asset directory"));
            }
            Ok(Some(folder))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(ApiError::failed(error.to_string())),
    }
}
fn add_available_in(row: &mut Value, availability: &str) {
    if !row["availableIn"].is_array() {
        row["availableIn"] = json!([]);
    }
    if let Some(values) = row["availableIn"].as_array_mut() {
        if !values
            .iter()
            .any(|value| value.as_str() == Some(availability))
        {
            values.push(json!(availability));
        }
    }
}
fn unavailable_project_overlay_asset_row(
    id: &str,
    path: &std::path::Path,
    kind: &str,
    status: &str,
    reason: &str,
    byte_size: Option<u64>,
) -> Value {
    let video = kind == "video";
    json!({"id":id,"name":overlay_display_name(path,id),"category":format!("Unavailable — {status}"),"family":"overlay-asset",
        "mediaKind":kind,"animated":video,"integrityStatus":status,"thumbnailStatus":"unavailable","thumbnailError":reason,
        "thumbnailSource":"unavailable","byteSize":byte_size,"license":"Not recorded","source":"User-supplied project asset",
        "origin":"User-supplied project asset","tags":["custom","user-supplied","project-local","unavailable",status],
        "availability":"project-local","availableIn":["project-local"],"availableLocally":true,"localAvailability":"project-local",
        "projectLocalAvailable":true,"projectLocalStatus":status,"livePreviewCompatibility":"unsupported",
        "gpuExportCompatibility":"not-verified","layerKind":if video{"video"}else{"image"}})
}
fn project_overlay_asset_fingerprint(
    root: &std::path::Path,
    base: &Value,
) -> Result<String, ApiError> {
    use sha2::{Digest, Sha256};
    let mut parts = vec![base.to_string()];
    for name in ["overlay-assets", "media"] {
        if let Some(folder) = project_overlay_directory(root, name)? {
            for entry in std::fs::read_dir(&folder).map_err(|e| ApiError::failed(e.to_string()))? {
                let path = entry.map_err(|e| ApiError::failed(e.to_string()))?.path();
                let Some(filename) = path.file_name().and_then(|value| value.to_str()) else {
                    continue;
                };
                let meta = std::fs::symlink_metadata(&path)
                    .map_err(|e| ApiError::failed(e.to_string()))?;
                let modified = meta
                    .modified()
                    .ok()
                    .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|time| time.as_nanos())
                    .unwrap_or_default();
                parts.push(format!(
                    "{name}:{filename}:{}:{modified}:{}",
                    meta.len(),
                    meta.file_type().is_symlink()
                ));
            }
        }
    }
    parts.sort();
    Ok(format!("{:x}", Sha256::digest(parts.join("\n").as_bytes())))
}
pub fn portable_overlay_png_bytes(
    config: &std::path::Path,
    project: &std::path::Path,
    id: &str,
) -> Result<Vec<u8>, ApiError> {
    use concat_project::overlay_assets::{builtin_png, valid_asset_id};
    if !valid_asset_id(id) {
        return Err(invalid("Unknown overlay asset ID"));
    }
    let root = project
        .canonicalize()
        .map_err(|e| ApiError::failed(e.to_string()))?;
    if let Some(folder) = project_overlay_directory(&root, "overlay-assets")? {
        let path = folder.join(format!("{id}.png"));
        match std::fs::symlink_metadata(&path) {
            Ok(meta) if !meta.is_file() || meta.file_type().is_symlink() => {
                return Err(refused("Unsafe project overlay asset file"));
            }
            Ok(_) => {
                if let Ok(bytes) = overlay_png_bytes(&path) {
                    let matches = builtin_png(id).map_or_else(
                        || overlay_hash(&bytes) == id,
                        |expected| expected == bytes.as_slice(),
                    );
                    if matches {
                        return Ok(bytes);
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(ApiError::failed(error.to_string())),
        }
    }
    if let Some(bytes) = builtin_png(id) {
        return Ok(bytes.to_vec());
    }
    let folder = video_asset_folder(config, false)?;
    let source = shared_asset_path(&folder, &format!("{id}.png"))?.ok_or_else(|| {
        refused("Overlay PNG is missing from the project, bundled assets and shared library")
    })?;
    if source
        .canonicalize()
        .map_err(|e| ApiError::failed(e.to_string()))?
        != source
    {
        return Err(refused("Unsafe shared overlay asset path"));
    }
    let bytes = overlay_png_bytes(&source)?;
    if overlay_hash(&bytes) != id {
        return Err(refused("Shared overlay asset content hash mismatch"));
    }
    Ok(bytes)
}
fn project_local_overlay_video_path(
    project: &std::path::Path,
    id: &str,
) -> Result<Option<std::path::PathBuf>, ApiError> {
    let _ = video_asset_filename(id)?;
    let (hash, ext) = id
        .strip_prefix("video-")
        .and_then(|value| value.rsplit_once('-'))
        .ok_or_else(|| invalid("Invalid portable video asset ID"))?;
    let root = project
        .canonicalize()
        .map_err(|e| ApiError::failed(e.to_string()))?;
    let Some(folder) = project_overlay_directory(&root, "media")? else {
        return Ok(None);
    };
    let suffix = format!("--{hash}.{ext}");
    for entry in std::fs::read_dir(&folder).map_err(|e| ApiError::failed(e.to_string()))? {
        let path = entry.map_err(|e| ApiError::failed(e.to_string()))?.path();
        if !path
            .file_name()
            .and_then(|value| value.to_str())
            .is_some_and(|name| name.ends_with(&suffix))
        {
            continue;
        }
        let meta = std::fs::symlink_metadata(&path).map_err(|e| ApiError::failed(e.to_string()))?;
        if !meta.is_file() || meta.file_type().is_symlink() {
            continue;
        }
        let canonical = path
            .canonicalize()
            .map_err(|e| ApiError::failed(e.to_string()))?;
        if !canonical.starts_with(&folder) {
            return Err(refused("Unsafe project-local overlay video path"));
        }
        if video_asset_id_from_path(&canonical, ext).ok().as_deref() == Some(id) {
            return Ok(Some(canonical));
        }
    }
    Ok(None)
}
pub fn project_portable_overlay_video_path(
    config: &std::path::Path,
    project: &std::path::Path,
    id: &str,
) -> Result<std::path::PathBuf, ApiError> {
    if let Some(path) = project_local_overlay_video_path(project, id)? {
        let text = path
            .to_str()
            .ok_or_else(|| invalid("Invalid project overlay video path"))?;
        let summary = concat_host::media::probe(text).map_err(ApiError::failed)?;
        if summary.video.is_some() {
            return Ok(path);
        }
    }
    shared_portable_overlay_video_path(config, id)
}
pub fn project_overlay_asset_catalogue(
    config: &std::path::Path,
    project: &std::path::Path,
) -> Result<Value, ApiError> {
    let root = project
        .canonicalize()
        .map_err(|e| ApiError::failed(e.to_string()))?;
    if !root.is_dir() {
        return Err(refused("Overlay project directory is unavailable"));
    }
    let base = shared_overlay_asset_catalogue(config)?;
    let fingerprint = project_overlay_asset_fingerprint(&root, &base)?;
    static PROJECT_CACHE: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<std::path::PathBuf, (String, Value)>>,
    > = std::sync::OnceLock::new();
    if let Ok(cache) = PROJECT_CACHE
        .get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
        .lock()
    {
        if let Some((saved, catalogue)) = cache.get(&root) {
            if saved == &fingerprint {
                return Ok(catalogue.clone());
            }
        }
    }
    let mut rows = base.as_array().cloned().unwrap_or_default();
    for row in &mut rows {
        let source = row["availability"].as_str().unwrap_or("missing").to_owned();
        row["availableIn"] = if source == "missing" {
            json!([])
        } else {
            json!([source])
        };
        row["projectLocalAvailable"] = json!(false);
    }
    if let Some(folder) = project_overlay_directory(&root, "overlay-assets")? {
        for entry in std::fs::read_dir(&folder).map_err(|e| ApiError::failed(e.to_string()))? {
            let path = entry.map_err(|e| ApiError::failed(e.to_string()))?.path();
            if !path
                .extension()
                .and_then(|v| v.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
            {
                continue;
            }
            let meta =
                std::fs::symlink_metadata(&path).map_err(|e| ApiError::failed(e.to_string()))?;
            if !meta.is_file() || meta.file_type().is_symlink() {
                continue;
            }
            let Some(id) = path.file_stem().and_then(|v| v.to_str()) else {
                continue;
            };
            if !concat_project::overlay_assets::valid_asset_id(id) {
                continue;
            }
            let size = Some(meta.len());
            let bytes = match overlay_png_bytes(&path) {
                Ok(bytes) => bytes,
                Err(error) => {
                    if let Some(row) = rows
                        .iter_mut()
                        .find(|row| row["id"].as_str() == Some(id) && row["mediaKind"] == "image")
                    {
                        row["projectLocalStatus"] = json!("unreadable");
                    } else {
                        rows.push(unavailable_project_overlay_asset_row(
                            id,
                            &path,
                            "image",
                            "unreadable",
                            &error.message,
                            size,
                        ));
                    }
                    continue;
                }
            };
            let valid = concat_project::overlay_assets::builtin_png(id).map_or_else(
                || overlay_hash(&bytes) == id,
                |expected| expected == bytes.as_slice(),
            );
            if !valid {
                if let Some(row) = rows
                    .iter_mut()
                    .find(|row| row["id"].as_str() == Some(id) && row["mediaKind"] == "image")
                {
                    row["projectLocalStatus"] = json!("hash-mismatch");
                } else {
                    rows.push(unavailable_project_overlay_asset_row(
                        id,
                        &path,
                        "image",
                        "hash-mismatch",
                        "Project PNG bytes do not match the stable asset ID.",
                        size,
                    ));
                }
                continue;
            }
            let metadata = match overlay_png_metadata(&bytes) {
                Ok(metadata) => metadata,
                Err(error) => {
                    if let Some(row) = rows
                        .iter_mut()
                        .find(|row| row["id"].as_str() == Some(id) && row["mediaKind"] == "image")
                    {
                        row["projectLocalStatus"] = json!("decode-failed");
                    } else {
                        rows.push(unavailable_project_overlay_asset_row(
                            id,
                            &path,
                            "image",
                            "decode-failed",
                            &error.message,
                            size,
                        ));
                    }
                    continue;
                }
            };
            if let Some(row) = rows
                .iter_mut()
                .find(|row| row["id"].as_str() == Some(id) && row["mediaKind"] == "image")
            {
                row["projectLocalAvailable"] = json!(true);
                row["projectLocalStatus"] = json!("verified");
                add_available_in(row, "project-local");
            } else {
                rows.push(json!({"id":id,"name":overlay_display_name(&path,id),"category":"Project-local","family":"overlay-asset",
                    "width":metadata["width"],"height":metadata["height"],"aspectRatio":metadata["aspectRatio"],"aspectRatioValue":metadata["aspectRatioValue"],
                    "hasAlphaChannel":metadata["hasAlphaChannel"],"hasTransparency":metadata["hasTransparency"],"colorType":metadata["colorType"],
                    "decodedColorType":metadata["decodedColorType"],"bitDepth":metadata["bitDepth"],"decodedBitDepth":metadata["decodedBitDepth"],
                    "colorSpace":metadata["colorSpace"],"hasSrgbChunk":metadata["hasSrgbChunk"],"hasIccProfile":metadata["hasIccProfile"],
                    "hasGammaChunk":metadata["hasGammaChunk"],"hasChromaticitiesChunk":metadata["hasChromaticitiesChunk"],"byteSize":metadata["byteSize"],
                    "mediaKind":"image","integrityStatus":"verified","thumbnailStatus":"generated-on-demand","license":"Not recorded",
                    "source":"User-supplied project asset","origin":"User-supplied project asset","tags":["custom","user-supplied","project-local"],
                    "availability":"project-local","availableIn":["project-local"],"availableLocally":true,"localAvailability":"project-local",
                    "projectLocalAvailable":true,"projectLocalStatus":"verified","livePreviewCompatibility":"supported","gpuExportCompatibility":"not-verified",
                    "thumbnailSource":"decoded-source-png","thumbnailCache":"content-addressed-v2","prepareTool":"overlay_asset_prepare",
                    "placementAction":"overlay_add","layerKind":"image"}));
            }
        }
    }
    if let Some(folder) = project_overlay_directory(&root, "media")? {
        for entry in std::fs::read_dir(&folder).map_err(|e| ApiError::failed(e.to_string()))? {
            let path = entry.map_err(|e| ApiError::failed(e.to_string()))?.path();
            let Some(filename) = path.file_name().and_then(|v| v.to_str()) else {
                continue;
            };
            let Some((_, suffix)) = filename.rsplit_once("--") else {
                continue;
            };
            let Some((hash, ext)) = suffix.rsplit_once('.') else {
                continue;
            };
            if hash.len() != 64
                || !hash
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                || !matches!(ext, "mp4" | "mov" | "mkv" | "webm" | "gif" | "webp")
            {
                continue;
            }
            let id = format!("video-{hash}-{ext}");
            let meta =
                std::fs::symlink_metadata(&path).map_err(|e| ApiError::failed(e.to_string()))?;
            if !meta.is_file() || meta.file_type().is_symlink() {
                continue;
            }
            if video_asset_id_from_path(&path, ext).ok().as_deref() != Some(id.as_str()) {
                if let Some(row) = rows.iter_mut().find(|row| {
                    row["id"].as_str() == Some(id.as_str()) && row["mediaKind"] == "video"
                }) {
                    row["projectLocalStatus"] = json!("hash-mismatch");
                } else {
                    rows.push(unavailable_project_overlay_asset_row(
                        &id,
                        &path,
                        "video",
                        "hash-mismatch",
                        "Project video bytes do not match the stable asset ID.",
                        Some(meta.len()),
                    ));
                }
                continue;
            }
            let text = path
                .to_str()
                .ok_or_else(|| invalid("Invalid project-local overlay video path"))?;
            let summary = match concat_host::media::probe(text) {
                Ok(summary) => summary,
                Err(error) => {
                    if let Some(row) = rows.iter_mut().find(|row| {
                        row["id"].as_str() == Some(id.as_str()) && row["mediaKind"] == "video"
                    }) {
                        row["projectLocalStatus"] = json!("decode-failed");
                    } else {
                        rows.push(unavailable_project_overlay_asset_row(
                            &id,
                            &path,
                            "video",
                            "decode-failed",
                            &error,
                            Some(meta.len()),
                        ));
                    }
                    continue;
                }
            };
            let Some(video) = summary.video.as_ref() else {
                if let Some(row) = rows.iter_mut().find(|row| {
                    row["id"].as_str() == Some(id.as_str()) && row["mediaKind"] == "video"
                }) {
                    row["projectLocalStatus"] = json!("unsupported");
                } else {
                    rows.push(unavailable_project_overlay_asset_row(
                        &id,
                        &path,
                        "video",
                        "unsupported",
                        "Project asset has no decodable video stream.",
                        Some(meta.len()),
                    ));
                }
                continue;
            };
            if let Some(row) = rows
                .iter_mut()
                .find(|row| row["id"].as_str() == Some(id.as_str()) && row["mediaKind"] == "video")
            {
                row["projectLocalAvailable"] = json!(true);
                row["projectLocalStatus"] = json!("verified");
                add_available_in(row, "project-local");
                continue;
            }
            let duration = summary.duration.filter(|s| s.is_finite() && *s > 0.0);
            let estimated = duration.and_then(|s| {
                let estimate = s * video.frame_rate;
                (estimate.is_finite() && estimate > 0.0 && estimate <= u64::MAX as f64)
                    .then(|| estimate.round() as u64)
            });
            let mut a = video.width;
            let mut b = video.height;
            while b != 0 {
                let remainder = a % b;
                a = b;
                b = remainder;
            }
            let divisor = a.max(1);
            let frame_source = if video.frame_count.is_some() {
                "container"
            } else if estimated.is_some() {
                "estimated"
            } else {
                "unavailable"
            };
            rows.push(json!({"id":id,"name":overlay_display_name(&path,&id),"category":"Project-local animated video","family":"overlay-asset",
                "mediaKind":"video","animated":true,"integrityStatus":"verified","thumbnailStatus":"generated-on-demand",
                "width":video.width,"height":video.height,"aspectRatio":format!("{}:{}",video.width/divisor,video.height/divisor),
                "aspectRatioValue":video.width as f64/video.height as f64,"durationSeconds":duration,"frameRate":video.frame_rate,
                "frameRateFraction":video.frame_rate_fraction,"frameCount":video.frame_count,"estimatedFrameCount":estimated,
                "frameCountSource":frame_source,"codec":video.codec,"colorSpace":format!("{:?}",video.color_space),"colorRange":video.color_range,
                "hasAudio":summary.audio.is_some(),"byteSize":meta.len(),"license":"Not recorded","source":"User-supplied project asset",
                "origin":"User-supplied project asset","tags":["custom","user-supplied","project-local","animated","video",ext],
                "availability":"project-local","availableIn":["project-local"],"availableLocally":true,"localAvailability":"project-local",
                "projectLocalAvailable":true,"projectLocalStatus":"verified","livePreviewCompatibility":if duration.is_some(){"supported"}else{"unsupported"},
                "gpuExportCompatibility":"not-verified","thumbnailSource":"decoded-video-frame","thumbnailCache":"content-addressed-v2",
                "prepareTool":"overlay_asset_prepare","placementAction":"overlay_add","layerKind":"video"}));
        }
    }
    let catalogue = json!(rows);
    if let Ok(mut cache) = PROJECT_CACHE
        .get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
        .lock()
    {
        if cache.len() > 32 {
            cache.clear();
        }
        cache.insert(root, (fingerprint, catalogue.clone()));
    }
    Ok(catalogue)
}

/// Asset preparation does not edit the timeline or import media. It must run
/// outside dry runs so the user can explicitly import a known path afterward.
const OVERLAY_ASSET_LIMIT: usize = 16 * 1024 * 1024;
fn overlay_png_bytes(path: &std::path::Path) -> Result<Vec<u8>, ApiError> {
    use std::io::Read;
    let meta = std::fs::symlink_metadata(path).map_err(|e| ApiError::failed(e.to_string()))?;
    if !meta.is_file() || meta.file_type().is_symlink() || meta.len() > OVERLAY_ASSET_LIMIT as u64 {
        return Err(refused("Overlay source must be a regular PNG up to 16 MiB"));
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .map_err(|e| ApiError::failed(e.to_string()))?
        .take(OVERLAY_ASSET_LIMIT as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| ApiError::failed(e.to_string()))?;
    if bytes.len() > OVERLAY_ASSET_LIMIT {
        return Err(refused("Overlay PNG exceeds size limit"));
    }
    overlay_png_dimensions(&bytes)?;
    Ok(bytes)
}
pub fn overlay_png_metadata(bytes: &[u8]) -> Result<Value, ApiError> {
    if bytes.is_empty() || bytes.len() > OVERLAY_ASSET_LIMIT {
        return Err(invalid("Overlay PNG is empty or exceeds size limit"));
    }
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder
        .read_info()
        .map_err(|e| invalid(&format!("Invalid overlay PNG: {e}")))?;
    let (width, height) = (reader.info().width, reader.info().height);
    let source_color_type = format!("{:?}", reader.info().color_type);
    let source_bit_depth = format!("{:?}", reader.info().bit_depth);
    let has_srgb_chunk = reader.info().srgb.is_some();
    let has_icc_profile = reader.info().icc_profile.is_some();
    let has_gamma_chunk = reader.info().source_gamma.is_some();
    let has_chromaticities_chunk = reader.info().source_chromaticities.is_some();
    let color_space = if has_srgb_chunk {
        "sRGB"
    } else if has_icc_profile {
        "ICC profile"
    } else if has_gamma_chunk || has_chromaticities_chunk {
        "Calibrated"
    } else {
        "Unspecified"
    };
    if width == 0
        || height == 0
        || width > 4096
        || height > 4096
        || reader.info().animation_control.is_some()
    {
        return Err(invalid("Use a still PNG no larger than 4096 × 4096"));
    }
    let size = reader.output_buffer_size();
    if size > 64 * 1024 * 1024 {
        return Err(invalid("Decoded overlay PNG exceeds limit"));
    }
    let mut buf = vec![0; size];
    let frame = reader
        .next_frame(&mut buf)
        .map_err(|e| invalid(&format!("Invalid overlay PNG: {e}")))?;
    let decoded_color_type = format!("{:?}", frame.color_type);
    let (channels, alpha_index) = match decoded_color_type.as_str() {
        "Rgba" => (4, Some(3)),
        "GrayscaleAlpha" => (2, Some(1)),
        "Rgb" => (3, None),
        "Grayscale" => (1, None),
        other => {
            return Err(invalid(&format!(
                "Unsupported decoded PNG color type: {other}"
            )));
        }
    };
    let pixels = &buf[..frame.buffer_size()];
    let has_transparency = alpha_index.is_some_and(|index| {
        pixels
            .chunks_exact(channels)
            .any(|pixel| pixel[index] < u8::MAX)
    });
    let mut divisor_left = width;
    let mut divisor_right = height;
    while divisor_right != 0 {
        let remainder = divisor_left % divisor_right;
        divisor_left = divisor_right;
        divisor_right = remainder;
    }
    let divisor = divisor_left.max(1);
    Ok(json!({
        "width":width,"height":height,
        "aspectRatio":format!("{}:{}",width/divisor,height/divisor),
        "aspectRatioValue":width as f64/height as f64,
        "hasAlphaChannel":alpha_index.is_some(),"hasTransparency":has_transparency,
        "colorType":source_color_type,"decodedColorType":decoded_color_type,
        "bitDepth":source_bit_depth,"decodedBitDepth":format!("{:?}",frame.bit_depth),
        "colorSpace":color_space,"hasSrgbChunk":has_srgb_chunk,"hasIccProfile":has_icc_profile,
        "hasGammaChunk":has_gamma_chunk,"hasChromaticitiesChunk":has_chromaticities_chunk,
        "byteSize":bytes.len()
    }))
}
pub fn overlay_png_dimensions(bytes: &[u8]) -> Result<(u32, u32), ApiError> {
    let metadata = overlay_png_metadata(bytes)?;
    let width = metadata["width"]
        .as_u64()
        .ok_or_else(|| invalid("Missing PNG width"))? as u32;
    let height = metadata["height"]
        .as_u64()
        .ok_or_else(|| invalid("Missing PNG height"))? as u32;
    Ok((width, height))
}
fn overlay_hash(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("custom-{:x}", Sha256::digest(bytes))
}
fn save_portable_overlay_asset(
    config: &std::path::Path,
    path: &std::path::Path,
) -> Result<String, ApiError> {
    let bytes = overlay_png_bytes(path)?;
    if let Ok(catalog) = concat_project::overlay_assets::builtin_catalog() {
        if let Some(asset) = catalog
            .iter()
            .find(|a| concat_project::overlay_assets::builtin_png(&a.id) == Some(bytes.as_slice()))
        {
            return Ok(asset.id.clone());
        }
    }
    let name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Custom overlay");
    store_portable_overlay_bytes(config, &bytes, name)
}
/// Immutable content IDs are independent of readable filenames. Accept the
/// old hash-only filenames so previously saved presets remain usable.
fn named_asset_matches(path: &std::path::Path, filename: &str) -> bool {
    path.parent()
        .and_then(|p| p.file_name())
        .and_then(|v| v.to_str())
        == Some("overlay-assets")
        && path.file_name().and_then(|v| v.to_str()).is_some_and(|v| {
            v == filename
                || v.rsplit_once("--")
                    .is_some_and(|(name, id)| !name.is_empty() && id == filename)
        })
}
fn shared_asset_path(
    folder: &std::path::Path,
    filename: &str,
) -> Result<Option<std::path::PathBuf>, ApiError> {
    let legacy = folder.join(filename);
    if std::fs::symlink_metadata(&legacy).is_ok() {
        return Ok(Some(legacy));
    }
    let mut found = None;
    for entry in std::fs::read_dir(folder).map_err(|e| ApiError::failed(e.to_string()))? {
        let path = entry.map_err(|e| ApiError::failed(e.to_string()))?.path();
        if named_asset_matches(&path, filename) {
            if found.is_some() {
                return Err(refused("Duplicate overlay content IDs in asset library"));
            }
            found = Some(path);
        }
    }
    Ok(found)
}
fn readable_asset_slug(name: &str) -> String {
    let mut slug = String::new();
    for ch in name.chars().take(80) {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let slug = slug.trim_end_matches('-');
    if slug.is_empty() {
        "custom-overlay".into()
    } else {
        slug.to_owned()
    }
}
fn asset_library_lock(folder: &std::path::Path) -> Result<std::fs::File, ApiError> {
    let path = folder.join(".assets.lock");
    if let Ok(meta) = std::fs::symlink_metadata(&path) {
        if !meta.is_file() || meta.file_type().is_symlink() {
            return Err(refused("Unsafe overlay library lock"));
        }
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)
        .map_err(|e| ApiError::failed(e.to_string()))?;
    file.try_lock()
        .map_err(|_| refused("Overlay asset library busy; retry"))?;
    Ok(file)
}
fn write_shared_asset(
    folder: &std::path::Path,
    filename: &str,
    name: &str,
    bytes: &[u8],
) -> Result<std::path::PathBuf, ApiError> {
    use std::io::Write;
    let path = folder.join(format!("{}--{filename}", readable_asset_slug(name)));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|e| ApiError::failed(e.to_string()))?;
    if let Err(e) = file.write_all(bytes).and_then(|_| file.sync_all()) {
        drop(file);
        let _ = std::fs::remove_file(&path);
        return Err(ApiError::failed(e.to_string()));
    }
    Ok(path)
}
pub fn overlay_display_name(path: &std::path::Path, id: &str) -> String {
    if let Ok(catalog) = concat_project::overlay_assets::builtin_catalog() {
        if let Some(asset) = catalog.into_iter().find(|a| a.id == id) {
            return asset.name;
        }
    }
    if let Some((label, _)) = path
        .file_name()
        .and_then(|s| s.to_str())
        .and_then(|s| s.rsplit_once("--"))
    {
        if !label.starts_with("video-")
            && !label.starts_with("custom-")
            && !label.starts_with("png-")
        {
            return label
                .split('-')
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
        }
    }
    "Custom overlay asset".into()
}
fn store_portable_overlay_bytes(
    config: &std::path::Path,
    bytes: &[u8],
    name: &str,
) -> Result<String, ApiError> {
    let id = overlay_hash(bytes);
    let folder = video_asset_folder(config, true)?;
    let _lock = asset_library_lock(&folder)?;
    let filename = format!("{id}.png");
    if let Some(path) = shared_asset_path(&folder, &filename)? {
        if path
            .canonicalize()
            .map_err(|e| ApiError::failed(e.to_string()))?
            != path
            || overlay_png_bytes(&path)? != bytes
        {
            return Err(refused(
                "Existing overlay asset differs; refusing overwrite",
            ));
        }
        return Ok(id);
    }
    let mut total = 0u64;
    let mut count = 0usize;
    for entry in std::fs::read_dir(&folder).map_err(|e| ApiError::failed(e.to_string()))? {
        let entry = entry.map_err(|e| ApiError::failed(e.to_string()))?;
        let file = entry.file_name();
        let file = file.to_string_lossy();
        if file
            .rsplit_once("--")
            .map_or(file.as_ref(), |(_, id)| id)
            .starts_with("custom-")
        {
            let meta = std::fs::symlink_metadata(entry.path())
                .map_err(|e| ApiError::failed(e.to_string()))?;
            if !meta.is_file() || meta.file_type().is_symlink() {
                return Err(refused("Unsafe overlay library entry"));
            }
            count += 1;
            total = total.saturating_add(meta.len());
        }
    }
    if count >= 256 || total.saturating_add(bytes.len() as u64) > 256 * 1024 * 1024 {
        return Err(refused("Portable overlay asset library is full"));
    }
    write_shared_asset(&folder, &filename, name, bytes)?;
    Ok(id)
}
/// Materialize an immutable library asset inside the destination project.
/// Shared AppData is only the source catalogue; the project owns the copy.
pub fn materialize_portable_overlay_asset(
    config: &std::path::Path,
    project: &std::path::Path,
    id: &str,
) -> Result<(std::path::PathBuf, u32, u32), ApiError> {
    use concat_project::overlay_assets::{builtin_png, materialize_bytes, valid_asset_id};
    if !valid_asset_id(id) {
        return Err(invalid("Unknown overlay asset ID"));
    }
    let project = project
        .canonicalize()
        .map_err(|e| ApiError::failed(e.to_string()))?;
    let local_folder = project.join("overlay-assets");
    let local_path = local_folder.join(format!("{id}.png"));
    let local = match std::fs::symlink_metadata(&local_folder) {
        Ok(meta) if !meta.is_dir() || meta.file_type().is_symlink() => {
            return Err(refused("Unsafe project overlay asset directory"));
        }
        Ok(_) => match std::fs::symlink_metadata(&local_path) {
            Ok(meta) if !meta.is_file() || meta.file_type().is_symlink() => {
                return Err(refused("Unsafe project overlay asset file"));
            }
            Ok(_) => Some(local_path),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(ApiError::failed(error.to_string())),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(ApiError::failed(error.to_string())),
    };
    let bytes = if let Some(local) = local {
        let bytes = overlay_png_bytes(&local)?;
        if builtin_png(id).map_or_else(
            || overlay_hash(&bytes) != id,
            |expected| expected != bytes.as_slice(),
        ) {
            return Err(refused("Project-local overlay PNG content hash mismatch"));
        }
        bytes
    } else if let Some(bytes) = builtin_png(id) {
        bytes.to_vec()
    } else {
        let folder = video_asset_folder(config, false)?;
        let source = shared_asset_path(&folder, &format!("{id}.png"))?.ok_or_else(|| {
            refused("Shared overlay asset missing and no project-local copy exists")
        })?;
        if source
            .canonicalize()
            .map_err(|e| ApiError::failed(e.to_string()))?
            != source
        {
            return Err(refused("Unsafe shared overlay asset path"));
        }
        let bytes = overlay_png_bytes(&source)?;
        if overlay_hash(&bytes) != id {
            return Err(refused("Shared overlay asset content hash mismatch"));
        }
        bytes
    };
    let path = materialize_bytes(&project, id, &bytes).map_err(ApiError::failed)?;
    if path
        .canonicalize()
        .map_err(|e| ApiError::failed(e.to_string()))?
        != path
    {
        return Err(refused("Unsafe project overlay asset path"));
    }
    let verified = overlay_png_bytes(&path)?;
    if verified != bytes {
        return Err(refused("Project overlay asset content mismatch"));
    }
    let (w, h) = overlay_png_dimensions(&verified)?;
    Ok((path, w, h))
}

// Portable video overlays follow the existing immutable project-asset workflow.
// The preset stores a content ID, never a machine-specific path or bin ID.
const OVERLAY_VIDEO_LIMIT: u64 = 128 * 1024 * 1024;
pub fn valid_portable_overlay_video_id(id: &str) -> bool {
    video_asset_filename(id).is_ok()
}
fn video_asset_filename(id: &str) -> Result<String, ApiError> {
    let (hash, ext) = id
        .strip_prefix("video-")
        .and_then(|s| s.rsplit_once('-'))
        .ok_or_else(|| invalid("Invalid portable video asset ID"))?;
    if hash.len() != 64
        || !hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        || !matches!(ext, "mp4" | "mov" | "mkv" | "webm" | "gif" | "webp")
    {
        return Err(invalid("Invalid portable video asset ID"));
    }
    Ok(format!("{id}.{ext}"))
}
fn video_asset_bytes(path: &std::path::Path) -> Result<Vec<u8>, ApiError> {
    use std::io::Read;
    let meta = std::fs::symlink_metadata(path).map_err(|e| ApiError::failed(e.to_string()))?;
    if !meta.is_file()
        || meta.file_type().is_symlink()
        || meta.len() == 0
        || meta.len() > OVERLAY_VIDEO_LIMIT
    {
        return Err(refused(
            "Portable overlay media must be a regular file up to 128 MiB",
        ));
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .map_err(|e| ApiError::failed(e.to_string()))?
        .take(OVERLAY_VIDEO_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| ApiError::failed(e.to_string()))?;
    if bytes.is_empty() || bytes.len() as u64 > OVERLAY_VIDEO_LIMIT {
        return Err(refused("Overlay video exceeds size limit"));
    }
    Ok(bytes)
}
fn video_asset_id(bytes: &[u8], ext: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("video-{:x}-{ext}", Sha256::digest(bytes))
}
fn video_asset_id_from_path(path: &std::path::Path, ext: &str) -> Result<String, ApiError> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let meta = std::fs::symlink_metadata(path).map_err(|e| ApiError::failed(e.to_string()))?;
    if !meta.is_file()
        || meta.file_type().is_symlink()
        || meta.len() == 0
        || meta.len() > OVERLAY_VIDEO_LIMIT
    {
        return Err(refused(
            "Portable overlay media must be a regular file up to 128 MiB",
        ));
    }
    let mut file = std::fs::File::open(path).map_err(|e| ApiError::failed(e.to_string()))?;
    let mut hasher = Sha256::new();
    let mut total = 0u64;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let count = file
            .read(&mut buffer)
            .map_err(|e| ApiError::failed(e.to_string()))?;
        if count == 0 {
            break;
        }
        total = total.saturating_add(count as u64);
        if total > OVERLAY_VIDEO_LIMIT {
            return Err(refused("Overlay media exceeds size limit"));
        }
        hasher.update(&buffer[..count]);
    }
    Ok(format!("video-{:x}-{ext}", hasher.finalize()))
}
pub fn shared_portable_overlay_video_path(
    config: &std::path::Path,
    id: &str,
) -> Result<std::path::PathBuf, ApiError> {
    let filename = video_asset_filename(id)?;
    let folder = video_asset_folder(config, false)?;
    let path = shared_asset_path(&folder, &filename)?
        .ok_or_else(|| refused("Shared overlay video asset not found"))?;
    if path
        .canonicalize()
        .map_err(|e| ApiError::failed(e.to_string()))?
        != path
    {
        return Err(refused("Unsafe shared overlay video path"));
    }
    let ext = id
        .rsplit_once('-')
        .map(|(_, ext)| ext)
        .ok_or_else(|| invalid("Invalid portable video asset ID"))?;
    if video_asset_id_from_path(&path, ext)? != id {
        return Err(refused("Shared overlay video content hash mismatch"));
    }
    let path_text = path
        .to_str()
        .ok_or_else(|| invalid("Invalid shared overlay video path"))?;
    let summary = concat_host::media::probe(path_text).map_err(ApiError::failed)?;
    if summary.video.is_none() {
        return Err(refused(
            "Shared overlay asset has no decodable video stream",
        ));
    }
    Ok(path)
}
fn video_asset_folder(
    root: &std::path::Path,
    create: bool,
) -> Result<std::path::PathBuf, ApiError> {
    let root = root
        .canonicalize()
        .map_err(|e| ApiError::failed(e.to_string()))?;
    let folder = root.join("overlay-assets");
    if create {
        std::fs::create_dir_all(&folder).map_err(|e| ApiError::failed(e.to_string()))?;
    }
    if folder
        .canonicalize()
        .map_err(|e| ApiError::failed(e.to_string()))?
        != folder
        || std::fs::symlink_metadata(&folder)
            .map_err(|e| ApiError::failed(e.to_string()))?
            .file_type()
            .is_symlink()
    {
        return Err(refused("Unsafe overlay asset directory"));
    }
    Ok(folder)
}
fn save_portable_overlay_video(
    config: &std::path::Path,
    path: &std::path::Path,
) -> Result<String, ApiError> {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .filter(|s| matches!(s.as_str(), "mp4" | "mov" | "mkv" | "webm" | "gif" | "webp"))
        .ok_or_else(|| {
            invalid("Use MP4, MOV, MKV, WebM, animated GIF or animated WebP for portable overlays")
        })?;
    let bytes = video_asset_bytes(path)?;
    let id = video_asset_id(&bytes, &ext);
    let folder = video_asset_folder(config, true)?;
    let _lock = asset_library_lock(&folder)?;
    let filename = video_asset_filename(&id)?;
    if let Some(existing) = shared_asset_path(&folder, &filename)? {
        if existing
            .canonicalize()
            .map_err(|e| ApiError::failed(e.to_string()))?
            != existing
            || video_asset_bytes(&existing)? != bytes
        {
            return Err(refused(
                "Existing overlay video differs; refusing overwrite",
            ));
        }
        return Ok(id);
    }
    let mut count = 0usize;
    let mut total = 0u64;
    for entry in std::fs::read_dir(&folder).map_err(|e| ApiError::failed(e.to_string()))? {
        let entry = entry.map_err(|e| ApiError::failed(e.to_string()))?;
        let file = entry.file_name();
        let file = file.to_string_lossy();
        if file
            .rsplit_once("--")
            .map_or(file.as_ref(), |(_, id)| id)
            .starts_with("video-")
        {
            let meta = std::fs::symlink_metadata(entry.path())
                .map_err(|e| ApiError::failed(e.to_string()))?;
            if !meta.is_file() || meta.file_type().is_symlink() {
                return Err(refused("Unsafe overlay video entry"));
            }
            count += 1;
            total = total.saturating_add(meta.len());
        }
    }
    if count >= 128 || total.saturating_add(bytes.len() as u64) > 2 * 1024 * 1024 * 1024 {
        return Err(refused("Portable video overlay library is full"));
    }
    let name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Custom overlay video");
    write_shared_asset(&folder, &filename, name, &bytes)?;
    Ok(id)
}
pub fn materialize_portable_overlay_video(
    config: &std::path::Path,
    project: &std::path::Path,
    id: &str,
) -> Result<concat_project::commands::NewMedia, ApiError> {
    let filename = video_asset_filename(id)?;
    let (hash, ext) = id
        .strip_prefix("video-")
        .and_then(|s| s.rsplit_once('-'))
        .ok_or_else(|| invalid("Invalid portable video asset ID"))?;
    let project_root = project
        .canonicalize()
        .map_err(|e| ApiError::failed(e.to_string()))?;
    let media_folder = project_root.join("media");
    let local = match std::fs::symlink_metadata(&media_folder) {
        Ok(meta) if !meta.is_dir() || meta.file_type().is_symlink() => {
            return Err(refused("Unsafe project media directory"));
        }
        Ok(_) => {
            let suffix = format!("--{hash}.{ext}");
            let mut found = None;
            for entry in
                std::fs::read_dir(&media_folder).map_err(|e| ApiError::failed(e.to_string()))?
            {
                let path = entry.map_err(|e| ApiError::failed(e.to_string()))?.path();
                if !path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .is_some_and(|name| name.ends_with(&suffix))
                {
                    continue;
                }
                let meta = std::fs::symlink_metadata(&path)
                    .map_err(|e| ApiError::failed(e.to_string()))?;
                if !meta.is_file() || meta.file_type().is_symlink() {
                    return Err(refused("Unsafe project overlay video file"));
                }
                if video_asset_id_from_path(&path, ext)? != id {
                    return Err(refused("Project-local overlay video content hash mismatch"));
                }
                if found.is_none() {
                    found = Some(path);
                }
            }
            found
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(ApiError::failed(error.to_string())),
    };
    let (destination, display_source, created, project_local) = if let Some(local) = local {
        (local.clone(), local, false, true)
    } else {
        let folder = video_asset_folder(config, false)?;
        let source = shared_asset_path(&folder, &filename)?.ok_or_else(|| {
            refused("Shared overlay video missing and no project-local copy exists")
        })?;
        if source
            .canonicalize()
            .map_err(|e| ApiError::failed(e.to_string()))?
            != source
        {
            return Err(refused("Unsafe portable video path"));
        }
        if video_asset_id_from_path(&source, ext)? != id {
            return Err(refused("Portable video content hash mismatch"));
        }
        let source_text = source
            .to_str()
            .ok_or_else(|| invalid("Invalid overlay video path"))?;
        let copied = concat_host::media::copy_to_project(&project_root, source_text)
            .map_err(ApiError::failed)?;
        (copied.path, source, copied.created_file, false)
    };
    let destination_text = match destination.to_str() {
        Some(path) => path,
        None => {
            if created {
                let _ = std::fs::remove_file(&destination);
            }
            return Err(invalid("Invalid project overlay video path"));
        }
    };
    let summary = match crate::media::probe(destination_text) {
        Ok(summary) => summary,
        Err(error) => {
            if created {
                let _ = std::fs::remove_file(&destination);
            }
            return Err(ApiError::failed(error));
        }
    };
    let mut item = summary.to_new_media();
    if item.kind != model::MediaKind::Video
        || !item.duration.is_some_and(|d| d.is_finite() && d > 0.0)
    {
        if created {
            let _ = std::fs::remove_file(&destination);
        }
        return Err(refused("Portable asset must contain valid video"));
    }
    item.name = if project_local {
        "Overlay video".into()
    } else {
        overlay_display_name(&display_source, id)
    };
    Ok(item)
}

/// Generate a smooth, resolution-independent two-color gradient as native
/// PNG media; its stable content ID can be persisted in custom recipes.
/// Generation is deliberately outside timeline dry runs.
pub fn prepare_overlay_gradient(
    config: &std::path::Path,
    from: &str,
    to: &str,
    angle: f64,
) -> Result<String, ApiError> {
    prepare_named_overlay_gradient(config, from, to, angle, None)
}
fn prepare_named_overlay_gradient(
    config: &std::path::Path,
    from: &str,
    to: &str,
    angle: f64,
    name: Option<&str>,
) -> Result<String, ApiError> {
    let rgba = |color: &str| -> Result<[u8; 4], ApiError> {
        let text = overlay_hex(&json!(color))?;
        let mut value = [0, 0, 0, 255];
        for (i, ch) in value.iter_mut().take((text.len() - 1) / 2).enumerate() {
            *ch = u8::from_str_radix(&text[1 + i * 2..3 + i * 2], 16)
                .map_err(|_| invalid("Invalid gradient color"))?;
        }
        Ok(value)
    };
    if !angle.is_finite() || !(-360.0..=360.0).contains(&angle) {
        return Err(invalid("Gradient angle must be -360 to 360 degrees"));
    }
    let a = rgba(from)?;
    let b = rgba(to)?;
    let (dy, dx) = angle.to_radians().sin_cos();
    let extent = dx.abs() + dy.abs();
    let (w, h) = (1024u32, 576u32);
    let mut pixels = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let x = 2.0 * f64::from(x) / f64::from(w - 1) - 1.0;
            let y = 2.0 * f64::from(y) / f64::from(h - 1) - 1.0;
            let t = ((x * dx + y * dy) / extent * 0.5 + 0.5).clamp(0.0, 1.0);
            for i in 0..4 {
                pixels.push((f64::from(a[i]) * (1.0 - t) + f64::from(b[i]) * t).round() as u8);
            }
        }
    }
    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, w, h);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .map_err(|e| ApiError::failed(e.to_string()))?;
        writer
            .write_image_data(&pixels)
            .map_err(|e| ApiError::failed(e.to_string()))?;
    }
    let default_name = format!(
        "Gradient {} to {} {} deg",
        from.trim_start_matches('#'),
        to.trim_start_matches('#'),
        angle
    );
    store_portable_overlay_bytes(config, &bytes, name.unwrap_or(&default_name))
}

/// Repoint only the selected overlay PNG; immutable assets retain undo and other clips.
pub fn overlay_gradient_edit_command(
    project: &Project,
    config: &std::path::Path,
    project_dir: &std::path::Path,
    clip_id: &str,
    gradient: &Value,
) -> Result<Command, ApiError> {
    let c = project
        .active()
        .clip(clip_id)
        .filter(|c| {
            c.kind == ClipKind::Image
                && c.extra.get("concatOverlayMember").and_then(Value::as_bool) == Some(true)
                && !c.extra.contains_key("canvasOwner")
                && !c.extra.contains_key("gpuCaptionSource")
        })
        .ok_or_else(|| refused("Select an editable overlay PNG layer"))?;
    let _media = project
        .media_by_id(&c.media_id)
        .filter(|m| {
            m.kind == model::MediaKind::Image
                && !m.placeholder
                && std::path::Path::new(&m.path)
                    .extension()
                    .and_then(|v| v.to_str())
                    .is_some_and(|v| v.eq_ignore_ascii_case("png"))
        })
        .ok_or_else(|| refused("Overlay PNG source missing"))?;
    let g = validate_overlay_gradient(gradient)?;
    let asset = prepare_overlay_gradient(
        config,
        g["from"].as_str().unwrap_or(""),
        g["to"].as_str().unwrap_or(""),
        g["angle"].as_f64().unwrap_or(0.0),
    )?;
    let (path, w, h) = materialize_portable_overlay_asset(config, project_dir, &asset)?;
    let item = concat_project::commands::NewMedia {
        path: path.to_string_lossy().into_owned(),
        name: overlay_display_name(&path, &asset),
        duration: None,
        kind: model::MediaKind::Image,
        width: Some(w),
        height: Some(h),
        frame_rate: None,
        frame_rate_fraction: None,
        video_codec: Some("png".into()),
        audio_codec: None,
        has_audio: false,
        audio_tracks: Vec::new(),
        origin: None,
        color_space: Default::default(),
    };
    Ok(Command::Batch {
        commands: vec![
            Command::ReplaceClipMedia {
                clip_id: clip_id.to_owned(),
                item,
                source_start: None,
                enhanced: false,
            },
            Command::UpdateClip {
                clip_id: clip_id.to_owned(),
                patch: ClipPatch {
                    overlay_gradient: Some(g),
                    ..Default::default()
                },
            },
        ],
    })
}
pub fn prepare_overlay_asset(
    config: &std::path::Path,
    project: &std::path::Path,
    spec: &Value,
) -> Result<Value, ApiError> {
    if spec["confirm"] != true {
        return Err(invalid("Confirm local overlay asset preparation"));
    }
    let name = spec
        .get("name")
        .map(|v| {
            v.as_str()
                .filter(|s| {
                    !s.trim().is_empty()
                        && s.chars().count() <= 80
                        && !s.chars().any(char::is_control)
                })
                .ok_or_else(|| invalid("Invalid overlay asset name"))
        })
        .transpose()?;
    let id = match (spec["id"].as_str(), spec["gradient"].as_object()) {
        (Some(id), None) => id.to_owned(),
        (None, Some(g)) => {
            if g.keys()
                .any(|k| !matches!(k.as_str(), "from" | "to" | "angle"))
            {
                return Err(invalid("Unknown gradient field"));
            }
            let from = spec["gradient"]["from"]
                .as_str()
                .ok_or_else(|| invalid("Missing start color"))?;
            let to = spec["gradient"]["to"]
                .as_str()
                .ok_or_else(|| invalid("Missing end color"))?;
            let angle = overlay_num(&spec["gradient"], "angle", -360.0, 360.0, 0.0)?;
            prepare_named_overlay_gradient(config, from, to, angle, name)?
        }
        _ => return Err(invalid("Specify one asset ID or a gradient")),
    };
    if id.starts_with("video-") {
        let item = materialize_portable_overlay_video(config, project, &id)?;
        return Ok(
            json!({"id":id,"name":item.name,"path":item.path,"width":item.width,"height":item.height,"duration":item.duration,"kind":"video","prepared":true,"timelineChanged":false,"next":"Import this video as media, then apply the custom preset or use its mediaId in overlay_add."}),
        );
    }
    let (path, width, height) = materialize_portable_overlay_asset(config, project, &id)?;
    Ok(
        json!({"id":id,"name":overlay_display_name(&path,&id),"path":path,"width":width,"height":height,"prepared":true,"timelineChanged":false,
        "next":"Import this PNG as media, then use its mediaId in an overlay_add image layer."}),
    )
}

pub fn custom_overlay_catalogue(recipes: &Value, settings: bool) -> Vec<Value> {
    recipes.as_object().into_iter().flatten().map(|(name,recipe)|{
        let tags=if recipe["typographyOnly"]==true {json!(["custom","typography","text"])} else {json!(["custom","editable","composition"])};
        let mut row=json!({"id":format!("custom:{name}"),"name":name,"family":"overlay","category":"Custom","tags":tags,
            "tool":"batch_edit","action":"overlay_add","editable":true,"duration":recipe["duration"],"typographyOnly":recipe["typographyOnly"]==true});
        if settings{
            row["layers"]=recipe["layers"].clone();
            let parameters=recipe["layers"].as_array().into_iter().flatten().enumerate().filter_map(|(index,layer)|{
                let fields=match layer["kind"].as_str(){
                    Some("text")=>vec!["content","color","background","strokeColor"],
                    Some("shape")=>vec!["fill","stroke"],
                    Some("image"|"video")=>vec!["mediaId"],
                    _=>return None,
                };
                Some(json!({"layerIndex":index,"kind":layer["kind"],"name":layer.get("name").or_else(||layer.get("content")),"fields":fields}))
            }).collect::<Vec<_>>();
            row["templateParameters"]=json!(parameters);
            if let Some(style)=recipe.get("parentStyle"){row["parentStyle"]=style.clone();}
            if let Some(groups)=recipe.get("compoundHierarchy"){row["compoundHierarchy"]=groups.clone();}
        }
        row
    }).collect()
}

pub fn clip_group_schema() -> Value {
    json!({"type":"object","properties":{"action":{"const":"clip_group"},
        "mode":{"enum":["group","ungroup","collapse","expand"]},"groupId":{"type":"string","minLength":1,"maxLength":128},"clipIds":{"type":"array","minItems":1,"maxItems":512,
            "items":{"type":"string","minLength":1,"maxLength":128}}},
        "required":["action","mode","clipIds"],"additionalProperties":false})
}
pub fn adjustment_layer_schema() -> Value {
    json!({"type":"object","properties":{"action":{"const":"adjustment_layer_add"},
        "start":{"type":"number","minimum":0,"maximum":14400},"duration":{"type":"number","minimum":0.034,"maximum":14400},
        "strength":{"type":"number","minimum":0,"maximum":1},"name":{"type":"string","minLength":1,"maxLength":128},
        "settings":{"type":"object","minProperties":1,"maxProperties":20}},
        "required":["action","start","duration"],"additionalProperties":false})
}
/// Shared transform envelope for native overlay children. Translation is
/// in frame fractions, zoom is around the frame center, not each child.
fn overlay_motion_pose(
    mode: &str,
    strength: f64,
    x: f64,
    y: f64,
    scale: f64,
) -> Result<[f64; 3], ApiError> {
    let (dx, dy, factor) = match mode {
        "none" => (0.0, 0.0, 1.0),
        "slide-left" => (-strength, 0.0, 1.0),
        "slide-right" => (strength, 0.0, 1.0),
        "slide-up" => (0.0, -strength, 1.0),
        "slide-down" => (0.0, strength, 1.0),
        "zoom-in" => (0.0, 0.0, 1.0 - 0.75 * strength),
        "zoom-out" => (0.0, 0.0, 1.0 + strength),
        _ => return Err(invalid("Unknown overlay motion")),
    };
    let pose = [x * factor + dx, y * factor + dy, scale * factor];
    if !(-3.0..=3.0).contains(&pose[0])
        || !(-3.0..=3.0).contains(&pose[1])
        || !(0.05..=8.0).contains(&pose[2])
    {
        return Err(refused("Overlay motion exceeds native transform bounds"));
    }
    Ok(pose)
}
fn overlay_motion_keys(
    op: &Value,
    duration: f64,
    frame: f64,
    x: f64,
    y: f64,
    scale: f64,
) -> Result<Vec<Value>, ApiError> {
    let incoming = op["motionIn"].as_str().unwrap_or("none");
    let outgoing = op["motionOut"].as_str().unwrap_or("none");
    let a = overlay_num(
        op,
        "motionInSeconds",
        0.0,
        10.0,
        if incoming == "none" { 0.0 } else { 0.35 },
    )?;
    let b = overlay_num(
        op,
        "motionOutSeconds",
        0.0,
        10.0,
        if outgoing == "none" { 0.0 } else { 0.35 },
    )?;
    let strength = overlay_num(op, "motionStrength", 0.05, 1.0, 0.25)?;
    if (incoming == "none") != (a == 0.0) || (outgoing == "none") != (b == 0.0) {
        return Err(invalid("Motion duration must match the chosen IN/OUT mode"));
    }
    if a == 0.0 && b == 0.0 {
        return Ok(Vec::new());
    }
    if a + b > duration - frame
        || [a, b]
            .into_iter()
            .any(|d| d > 0.0 && (d < frame || d / duration <= model::KEY_EPSILON))
        || (a > 0.0 && b > 0.0 && (duration - a - b) / duration <= model::KEY_EPSILON)
    {
        return Err(invalid(
            "Overlay motion intervals overlap or exceed keyframe resolution",
        ));
    }
    let rest = [x, y, scale];
    let mut samples = Vec::new();
    if a > 0.0 {
        samples.push((0.0, overlay_motion_pose(incoming, strength, x, y, scale)?));
        samples.push((a / duration, rest));
    }
    if b > 0.0 {
        samples.push((1.0 - b / duration, rest));
        samples.push((1.0, overlay_motion_pose(outgoing, strength, x, y, scale)?));
    }
    let mut keys = Vec::new();
    for (at, pose) in samples {
        for (i, property) in ["offsetX", "offsetY", "scale"].into_iter().enumerate() {
            keys.push(
                json!({"property":property,"at":at,"value":pose[i],"ease":[0.42,0.0,0.58,1.0]}),
            );
        }
    }
    Ok(keys)
}

pub fn overlay_group_schema() -> Value {
    let n = |lo: f64, hi: f64| json!({"type":"number","minimum":lo,"maximum":hi});
    json!({"type":"object","properties":{
        "action":{"const":"overlay_group"},"groupId":{"type":"string","minLength":1,"maxLength":128,"description":"Exact native group ID, or standalone authored text clip ID for textStyle, motionStyle, typographyLink and typographySync."},
        "mode":{"enum":["transform","remove","ungroup","parameters"]},
        "parameters":{"type":"array","minItems":1,"maxItems":96,"items":{"type":"object","properties":{"clipId":{"type":"string","minLength":1,"maxLength":128},"field":{"enum":["content","color","background","strokeColor","fill","stroke","mediaId","blurRadius","textStyle","motionStyle","typographyLink","typographySync","scale","offsetX","offsetY","rotation"]},"value":{"type":"string","minLength":1,"maxLength":2048}},"required":["clipId","field","value"],"additionalProperties":false}},
        "offsetX":n(-1.0,1.0),"offsetY":n(-1.0,1.0),"scaleFactor":n(0.05,8.0),
        "rotation":n(-180.0,180.0),"opacityFactor":n(0.0,1.0)},
        "required":["action","groupId","mode"],"additionalProperties":false})
}

fn live_audio_commands(
    timeline: &Timeline,
    ids: &[String],
    op: &Value,
) -> Result<Vec<Command>, ApiError> {
    let mode = op["mode"]
        .as_str()
        .ok_or_else(|| invalid("Missing audio mode"))?;
    let volume = if mode == "gain" {
        Some(number(&op["volume"], 0.0, 16.0)?)
    } else {
        None
    };
    let duration = if matches!(mode, "fade_in" | "fade_out") {
        Some(number(&op["durationSeconds"], 0.0, 14400.0)?)
    } else {
        None
    };
    let keys = if mode == "keyframes" {
        let rows = op["keys"]
            .as_array()
            .filter(|rows| !rows.is_empty() && rows.len() <= 128)
            .ok_or_else(|| invalid("Volume keyframes require 1 to 128 keys"))?;
        let mut parsed: Vec<(f64, f64, KeyEase)> = Vec::with_capacity(rows.len());
        for row in rows {
            let at = number(&row["at"], 0.0, 1.0)?;
            let value = number(&row["value"], 0.0, 16.0)?;
            if parsed
                .iter()
                .any(|(previous, _, _)| (previous - at).abs() < model::KEY_EPSILON)
            {
                return Err(invalid(
                    "Volume keyframe positions must be unique within the native key tolerance",
                ));
            }
            let ease = row
                .get("ease")
                .map(|ease| {
                    serde_json::from_value::<KeyEase>(ease.clone())
                        .map_err(|error| invalid(&format!("Invalid volume keyframe ease: {error}")))
                })
                .transpose()?
                .unwrap_or_default();
            parsed.push((at, value, ease));
        }
        Some(parsed)
    } else {
        None
    };
    if !matches!(mode, "gain" | "keyframes" | "fade_in" | "fade_out") {
        return Err(invalid("Unsupported bulk_audio mode"));
    }

    let mut commands = Vec::new();
    for id in ids {
        let clip = timeline
            .clip(id)
            .filter(|clip| clip.kind == ClipKind::Audio)
            .ok_or_else(|| {
                refused(&format!(
                    "Audio target {id} no longer exists or is not an audio clip"
                ))
            })?;
        match mode {
            "gain" => {
                let value = volume.expect("gain validated");
                if (clip.volume - value).abs() > 1e-9 {
                    commands.push(Command::UpdateClip {
                        clip_id: id.clone(),
                        patch: ClipPatch {
                            volume: Some(value),
                            ..Default::default()
                        },
                    });
                }
            }
            "keyframes" => {
                for (at, value, ease) in keys.as_ref().expect("keyframes validated") {
                    commands.push(Command::SetClipKey {
                        clip_id: id.clone(),
                        property: KeyProperty::Volume,
                        at: *at,
                        value: *value,
                        ease: *ease,
                    });
                }
            }
            "fade_in" | "fade_out" => {
                let seconds = duration.expect("fade validated");
                if seconds > clip.duration + 1e-9 {
                    return Err(refused(&format!(
                        "Audio fade for {id} exceeds its clip duration"
                    )));
                }
                let current = if mode == "fade_in" {
                    clip.fade_in
                } else {
                    clip.fade_out
                };
                if (current - seconds).abs() > 1e-9 {
                    let patch = if mode == "fade_in" {
                        ClipPatch {
                            fade_in: Some(seconds),
                            ..Default::default()
                        }
                    } else {
                        ClipPatch {
                            fade_out: Some(seconds),
                            ..Default::default()
                        }
                    };
                    commands.push(Command::UpdateClip {
                        clip_id: id.clone(),
                        patch,
                    });
                }
            }
            _ => unreachable!(),
        }
    }
    Ok(commands)
}

pub trait NativeEditor {
    /// Audit authored native text only. Text burned into image/video media is
    /// not represented as a Text clip and is intentionally excluded.
    fn minimum_font_size_report(&self, minimum_px: f64) -> Result<Value, ApiError> {
        let project = self.project();
        let width = project.active().video.width;
        let frame_height = project.active().video.height;
        let height = f64::from(frame_height).max(6.0);
        if !minimum_px.is_finite() || minimum_px < 6.0 || minimum_px > height {
            return Err(invalid(
                "minimumFontSizePx must be between 6 px and the active timeline height",
            ));
        }
        let mut authored = 0usize;
        let mut violations = Vec::new();
        for clip in &project.active().clips {
            if clip.kind != ClipKind::Text {
                continue;
            }
            let Some(style) = clip.text.as_ref() else {
                continue;
            };
            authored += 1;
            let resolved = style.font_size * height;
            if resolved + 0.0001 < minimum_px {
                violations.push(json!({
                    "clipId":clip.id,"trackId":clip.track_id,"start":clip.start,"duration":clip.duration,
                    "fontSizePx":(resolved*100.0).round()/100.0,"normalizedFontSize":style.font_size
                }));
            }
        }
        Ok(json!({
            "minimumFontSizePx":minimum_px,"timelineHeightPx":height,
            "timelineResolution":{"width":width,"height":frame_height},
            "authoredTextClipCount":authored,"violationCount":violations.len(),
            "violations":violations,"bakedTextExcluded":true
        }))
    }
    /// Apply generated commands through the existing isolated compound editor
    /// when an explicit scope was requested. Never flatten a compound.
    fn apply_bulk_commands(
        &mut self,
        op: &Value,
        commands: Vec<Command>,
    ) -> Result<EditorView, ApiError> {
        let batch = Command::Batch { commands };
        let command = if let Some(group) = op["compoundGroupId"].as_str() {
            Command::EditCompoundChildren {
                group_id: group.to_owned(),
                locked_tracks: self
                    .timeline()
                    .tracks
                    .iter()
                    .filter(|t| !t.visible || self.locked(&t.id))
                    .map(|t| t.id.clone())
                    .collect(),
                command: Box::new(batch),
            }
        } else {
            batch
        };
        self.apply_result(command).map_err(ApiError::failed)
    }
    /// Deterministic scoped transform/Canvas commands for saved sessions.
    fn saved_preset_operation(
        &mut self,
        op: &Value,
        prefs: &Value,
        project_dir: &std::path::Path,
        roots: &[std::path::PathBuf],
    ) -> Result<Reply, ApiError> {
        let ids = {
            let timeline = self.timeline();
            let editable = timeline
                .tracks
                .iter()
                .filter(|t| t.visible && !self.locked(&t.id))
                .map(|t| t.id.as_str())
                .collect::<std::collections::HashSet<_>>();
            resolve_native_targets(timeline, self.selection(), &editable, op)?
        };
        let before =
            serde_json::to_value(self.project()).map_err(|e| ApiError::failed(e.to_string()))?;
        let action = op["action"]
            .as_str()
            .ok_or_else(|| invalid("Missing action"))?;
        let mode = op["mode"].as_str().ok_or_else(|| invalid("Missing mode"))?;
        let compound = op["compoundGroupId"].as_str();
        if compound.is_some()
            && (action == "bulk_canvas" || (action == "bulk_adjustment" && mode == "canvas"))
        {
            return Err(refused("Canvas layout requires ungrouped media"));
        }
        let mut commands = Vec::new();
        if action == "bulk_adjustment"
            && !matches!(mode, "fit" | "fill")
            && (op.get("at").is_some() || op.get("focalX").is_some() || op.get("focalY").is_some())
        {
            return Err(invalid(
                "at, focalX and focalY are only valid for bulk fit/fill",
            ));
        }
        if action == "bulk_animation" {
            if let Some(value) = op.get("durationSeconds") {
                if !matches!(mode, "apply" | "smart_apply") {
                    return Err(invalid(
                        "durationSeconds is for apply; IN/OUT duration belongs in each slot",
                    ));
                }
                number(value, 0.1, 3600.0)?;
            }
        }
        match (action, mode) {
            ("bulk_adjustment", "set" | "canvas") => {
                let settings = op
                    .get("settings")
                    .filter(|v| {
                        v.as_object()
                            .is_some_and(|o| !o.is_empty() && o.values().all(|v| !v.is_null()))
                    })
                    .ok_or_else(|| invalid("Supply adjustment settings"))?;
                let adjustment: ScopedAdjustment = serde_json::from_value(settings.clone())
                    .map_err(|e| invalid(&e.to_string()))?;
                if !adjustment.valid(mode == "canvas") {
                    return Err(invalid("Adjustment out of range or incompatible"));
                }
                for id in &ids {
                    commands.extend(adjustment.commands(
                        self.clip(id).ok_or_else(|| refused("Clip disappeared"))?,
                        mode == "canvas",
                    ));
                }
            }
            ("bulk_adjustment", "fit" | "fill") => {
                if op.get("settings").is_some() {
                    return Err(invalid("Fit/Fill do not accept settings"));
                }
                let at = op.get("at").and_then(Value::as_f64).unwrap_or(0.0);
                if !at.is_finite() || !(0.0..=1.0).contains(&at) {
                    return Err(invalid("Fit/Fill at must be between 0 and 1 of each clip"));
                }
                let focal_x = op.get("focalX").and_then(Value::as_f64);
                let focal_y = op.get("focalY").and_then(Value::as_f64);
                for id in &ids {
                    commands.push(Command::FrameClip {
                        clip_id: id.clone(),
                        framing: if mode == "fit" {
                            model::Framing::Fit
                        } else {
                            model::Framing::Fill
                        },
                        at,
                        focal_x,
                        focal_y,
                    });
                }
            }
            ("bulk_canvas", "apply") => {
                let number = op["presetNumber"]
                    .as_u64()
                    .and_then(|n| u32::try_from(n).ok())
                    .ok_or_else(|| invalid("Missing Canvas preset number"))?;
                let config = canvas_config(number, op.get("settings"))?;
                let locked_tracks: Vec<_> = self
                    .timeline()
                    .tracks
                    .iter()
                    .filter(|t| self.locked(&t.id))
                    .map(|t| t.id.clone())
                    .collect();
                if config.background != "adaptive" {
                    commands.push(Command::ApplyCanvasPreset {
                        config,
                        targets: ids.clone(),
                        locked_tracks,
                    });
                } else {
                    let mut palettes = std::collections::HashMap::new();
                    for id in &ids {
                        let clip = self
                            .clip(id)
                            .ok_or_else(|| refused("Missing Canvas target"))?;
                        let source = self
                            .project()
                            .media_by_id(&clip.media_id)
                            .ok_or_else(|| refused("Missing original Canvas media"))?;
                        let given = std::path::Path::new(&source.path);
                        let path = if given.is_absolute() {
                            given.to_path_buf()
                        } else {
                            project_dir.join(given)
                        };
                        let path = path
                            .canonicalize()
                            .map_err(|_| refused("Original Canvas media unavailable"))?;
                        if !path.is_file() || !roots.iter().any(|root| path.starts_with(root)) {
                            return Err(refused(
                                "Original Canvas media outside authorized roots or not a file",
                            ));
                        }
                        let palette = if let Some(palette) = palettes.get(&path) {
                            <[String; 2]>::clone(palette)
                        } else {
                            let at = if source.kind == model::MediaKind::Image {
                                0.0
                            } else {
                                source.duration.map_or(0.0, |d| (d * 0.25).min(2.0))
                            };
                            let path_text = path
                                .to_str()
                                .ok_or_else(|| refused("Invalid original media path"))?;
                            let frame = concat_host::media::still_at(path_text, at, 160)
                                .map_err(ApiError::failed)?;
                            let palette =
                                concat_project::canvas_preset::adaptive_palette(frame.pixels())
                                    .ok_or_else(|| {
                                        refused("No visible source pixels for adaptive Canvas")
                                    })?;
                            palettes.insert(path, palette.clone());
                            palette
                        };
                        let mut resolved = config.clone();
                        resolved.adaptive_palette = Some(palette);
                        commands.push(Command::ApplyCanvasPreset {
                            config: resolved,
                            targets: vec![id.clone()],
                            locked_tracks: locked_tracks.clone(),
                        });
                    }
                }
            }
            ("bulk_canvas", "remove") => {
                let locked_tracks = self
                    .timeline()
                    .tracks
                    .iter()
                    .filter(|t| self.locked(&t.id))
                    .map(|t| t.id.clone())
                    .collect::<Vec<_>>();
                let targets = ids
                    .iter()
                    .filter(|id| {
                        self.clip(id).is_some_and(|c| {
                            concat_project::canvas_preset::can_clear(
                                self.project(),
                                c,
                                &locked_tracks,
                            )
                        })
                    })
                    .cloned()
                    .collect();
                commands.push(Command::ClearCanvasPresets {
                    targets,
                    locked_tracks,
                });
            }
            (
                "bulk_animation",
                "unified" | "unified_random" | "unified_favorites" | "unified_remove" | "apply"
                | "random" | "favorites" | "canvas_random" | "canvas_favorites" | "smart_apply"
                | "smart_random" | "smart_favorites",
            ) => {
                use concat_project::unified_motion::{self, Phase};
                if self.timeline().video != model::VideoSettings::default() {
                    return Err(refused("Native GPU animation requires default format"));
                }
                let current = mode.starts_with("unified");
                let fixed_mode = matches!(mode, "unified" | "apply" | "smart_apply");
                let starred_only = matches!(
                    mode,
                    "unified_favorites" | "favorites" | "canvas_favorites" | "smart_favorites"
                );
                let path_only = matches!(
                    mode,
                    "canvas_random"
                        | "canvas_favorites"
                        | "smart_apply"
                        | "smart_random"
                        | "smart_favorites"
                );
                let basic_only = matches!(mode, "random" | "favorites");
                let index = op["presetIndex"]
                    .as_i64()
                    .and_then(|n| i32::try_from(n).ok());
                let (phase, speed) = if current {
                    let settings = op["settings"]
                        .as_object()
                        .filter(|m| {
                            m.contains_key("phase")
                                && m.keys()
                                    .all(|key| key.as_str() == "phase" || key.as_str() == "speed")
                        })
                        .ok_or_else(|| invalid("Supply the animation phase and optional speed"))?;
                    let phase = settings
                        .get("phase")
                        .and_then(Value::as_str)
                        .and_then(Phase::parse)
                        .ok_or_else(|| invalid("Choose in, out or combo"))?;
                    let speed = settings.get("speed").and_then(Value::as_f64).unwrap_or(1.0);
                    if !speed.is_finite() || !(0.25..=3.0).contains(&speed) {
                        return Err(invalid("Animation speed must be between 0.25x and 3.0x"));
                    }
                    (phase, speed)
                } else {
                    // Former tool modes retain their index and family restrictions.
                    // The automatic composer remains the single execution path.
                    (
                        match index {
                            Some(8) => Phase::In,
                            Some(41) => Phase::Out,
                            _ => Phase::Combo,
                        },
                        1.0,
                    )
                };
                let fixed = if fixed_mode {
                    Some(
                        index
                            .filter(|i| {
                                unified_motion::compatible(*i, phase)
                                    && (!path_only || canvas_preset_index(*i).is_some())
                            })
                            .ok_or_else(|| invalid("Incompatible animation preset"))?,
                    )
                } else {
                    if op.get("presetIndex").is_some() {
                        return Err(invalid("This action does not take a fixed preset"));
                    }
                    None
                };
                if !current {
                    if let Some(settings) = op.get("settings") {
                        if matches!(mode, "canvas_favorites") {
                            return Err(invalid("canvas_favorites does not accept settings"));
                        }
                        let canvas =
                            path_only || fixed.is_some_and(|i| canvas_preset_index(i).is_some());
                        if mode.starts_with("smart_") {
                            let _ = smart_motion_override(
                                concat_project::canvas_motion::CanvasMotionControls::smart_defaults(
                                ),
                                Some(settings),
                            )?;
                            let _ =
                                smart_motion_extra_override(Default::default(), Some(settings))?;
                        } else {
                            let _ = animation_override(Default::default(), settings, canvas)?;
                        }
                    }
                }
                let mut pool: Vec<_> = (0..=61)
                    .filter(|i| unified_motion::compatible(*i, phase))
                    .filter(|i| !path_only || canvas_preset_index(*i).is_some())
                    .filter(|i| !basic_only || canvas_preset_index(*i).is_none())
                    .filter(|i| {
                        !starred_only
                            || unified_motion::preset_id(*i)
                                .is_some_and(|id| starred(prefs, "physicsMotionFavourites", id))
                    })
                    .collect();
                let has_image_target = ids.iter().any(|id| {
                    self.clip(id)
                        .is_some_and(|clip| clip.kind == concat_project::model::ClipKind::Image)
                });
                if fixed.is_some_and(unified_motion::image_only) && !has_image_target {
                    return Err(refused(
                        "Slow Push-in, Gentle Pan and Pull-out require image clip targets.",
                    ));
                }
                if !has_image_target {
                    pool.retain(|index| !unified_motion::image_only(*index));
                }
                if mode != "unified_remove" && pool.is_empty() {
                    return Err(refused("Star a compatible animation first"));
                }
                let frame = 1.0 / self.timeline().video.rate();
                let salt = format!("{mode}:{}", stable_project_seed(&before)?);
                let mut ordered = ids.clone();
                ordered.sort_by(|a, b| {
                    self.clip(a)
                        .map_or(0.0, |c| c.start)
                        .total_cmp(&self.clip(b).map_or(0.0, |c| c.start))
                        .then_with(|| a.cmp(b))
                });
                let mut previous = None;
                for id in &ordered {
                    let clip = self.clip(id).ok_or_else(|| refused("Missing clip"))?;
                    if fixed.is_some_and(unified_motion::image_only)
                        && clip.kind != concat_project::model::ClipKind::Image
                    {
                        continue;
                    }
                    if mode == "unified_remove" {
                        if let Some(command) = unified_motion::command_with_geometry(
                            clip,
                            frame,
                            phase,
                            None,
                            unified_motion::Geometry::for_clip(self.project(), clip),
                        )
                        .map_err(|e| refused(&e))?
                        {
                            commands.push(command);
                        }
                        continue;
                    }
                    // Choose only native-generatable candidates, avoiding
                    // neighboring repeats where another candidate works.
                    if let Some(index) = fixed {
                        commands.push(
                            unified_motion::command_with_geometry_speed(
                                clip,
                                frame,
                                phase,
                                index,
                                unified_motion::Geometry::for_clip(self.project(), clip),
                                speed,
                            )
                            .map_err(|e| refused(&e))?,
                        );
                        continue;
                    }
                    let prior = unified_motion::saved(clip)
                        .and_then(|s| s.get(phase))
                        .map(|s| s.preset_index);
                    let mut candidates = pool.clone();
                    if clip.kind != concat_project::model::ClipKind::Image {
                        candidates.retain(|index| !unified_motion::image_only(*index));
                    }
                    candidates.sort_by_key(|i| {
                        (
                            !unified_motion::preferred(*i, phase, clip.duration),
                            Some(*i) == prior,
                        )
                    });
                    while !candidates.is_empty() {
                        let rank = (
                            !unified_motion::preferred(candidates[0], phase, clip.duration),
                            Some(candidates[0]) == prior,
                        );
                        let preferred: Vec<_> = candidates
                            .iter()
                            .copied()
                            .filter(|i| {
                                (
                                    !unified_motion::preferred(*i, phase, clip.duration),
                                    Some(*i) == prior,
                                ) == rank
                            })
                            .collect();
                        let Some(index) = deterministic_pick(&preferred, &salt, id, previous)
                        else {
                            break;
                        };
                        if let Ok(command) = unified_motion::command_with_geometry_speed(
                            clip,
                            frame,
                            phase,
                            index,
                            unified_motion::Geometry::for_clip(self.project(), clip),
                            speed,
                        ) {
                            commands.push(command);
                            previous = Some(index);
                            break;
                        }
                        candidates.retain(|i| *i != index);
                    }
                }
            }
            ("bulk_animation", "remove") => {
                if op.get("settings").is_some() || op.get("presetIndex").is_some() {
                    return Err(invalid("Remove does not accept animation settings"));
                }
                for id in &ids {
                    let c = self.clip(id).ok_or_else(|| refused("Missing clip"))?;
                    if concat_project::motion_preset::generated_ownership(c).is_some() {
                        commands.push(Command::ClearGeneratedMotion {
                            clip_id: id.clone(),
                            expected_keys: c.keys.clone(),
                        });
                    }
                }
            }
            ("bulk_animation", "in_out") => {
                use concat_project::unified_motion;
                if self.timeline().video != model::VideoSettings::default() {
                    return Err(refused("Native GPU animation requires default format"));
                }
                if op.get("presetIndex").is_some() {
                    return Err(invalid("IN/OUT uses independent slot preset indexes"));
                }
                let frame = 1.0 / self.timeline().video.rate();
                for id in &ids {
                    let c = self.clip(id).ok_or_else(|| refused("Missing clip"))?;
                    let mut slots = unified_motion::saved(c).unwrap_or_default();
                    let before = slots.clone();
                    slots.patch(&op["settings"]).map_err(|e| refused(&e))?;
                    if slots != before {
                        commands.push(
                            unified_motion::command_for_slots_with_geometry(
                                c,
                                frame,
                                &slots,
                                unified_motion::Geometry::for_clip(self.project(), c),
                            )
                            .map_err(|e| refused(&e))?,
                        );
                    }
                }
            }
            ("bulk_transition", "remove") => {
                if ["presetId", "duration", "settings", "intensity"]
                    .iter()
                    .any(|key| op.get(*key).is_some())
                {
                    return Err(invalid("Remove does not accept transition settings"));
                }
                for id in &ids {
                    if self.clip(id).is_some_and(|c| c.transition_in.is_some()) {
                        commands.push(Command::UpdateClip {
                            clip_id: id.clone(),
                            patch: ClipPatch {
                                transition_in: Some(None),
                                random_transition_signature: Some(None),
                                ..Default::default()
                            },
                        });
                    }
                }
            }
            ("bulk_transition", "apply" | "random" | "favorites") => {
                if self.timeline().video != model::VideoSettings::default() {
                    return Err(refused("GPU transition requires default format"));
                }
                let pool: Vec<&str> = if mode == "apply" {
                    vec![
                        op["presetId"]
                            .as_str()
                            .filter(|id| gpu_catalogue_has("transitions", id))
                            .ok_or_else(|| invalid("Unknown native transition"))?,
                    ]
                } else {
                    if op.get("presetId").is_some() {
                        return Err(invalid("Random transition does not accept a fixed preset"));
                    }
                    gpu_catalogue_ids("transitions")
                        .iter()
                        .filter_map(Value::as_str)
                        .filter(|id| mode != "favorites" || starred(prefs, "favourites", id))
                        .collect()
                };
                if pool.is_empty() {
                    return Err(refused("No compatible starred transitions"));
                }
                let (intensity, params) = if mode == "apply" {
                    transition_overrides(pool[0], op.get("settings"), op.get("intensity"))?
                } else {
                    if op.get("settings").is_some() || op.get("intensity").is_some() {
                        return Err(invalid("Custom transition controls require apply mode"));
                    }
                    (None, Default::default())
                };
                let requested = op["duration"].as_f64().unwrap_or(0.9);
                if !(0.1..=10.0).contains(&requested) {
                    return Err(invalid("Invalid transition duration"));
                }
                let mut occupied = Vec::new();
                let mut pairs = Vec::new();
                for track in &self.timeline().tracks {
                    let mut lane = self
                        .timeline()
                        .clips
                        .iter()
                        .filter(|c| c.track_id == track.id)
                        .map(|c| c.as_ref())
                        .collect::<Vec<_>>();
                    lane.sort_by(|a, b| a.start.total_cmp(&b.start).then_with(|| a.id.cmp(&b.id)));
                    for pair in lane.windows(2) {
                        let (a, b) = (pair[0], pair[1]);
                        if let Some(t) = &b.transition_in {
                            occupied.push((
                                b.id.as_str(),
                                transition_span(a, b, t.duration, t.id.starts_with("concat.")),
                            ));
                        }
                        if ids.contains(&b.id)
                            && matches!(a.kind, ClipKind::Image | ClipKind::Video)
                            && !a.extra.contains_key("canvasOwner")
                            && compound.is_none_or(|group| {
                                concat_project::compound::contains(a, group)
                                    && concat_project::compound::child_group(a, group)
                                        == concat_project::compound::child_group(b, group)
                            })
                            && (a.start + a.duration - b.start).abs() < 0.5 / FPS
                        {
                            pairs.push((a, b));
                        }
                    }
                }
                let mut pending = Vec::new();
                let mut previous = None;
                for (a, b) in pairs {
                    if mode != "apply" && b.transition_in.is_some() {
                        continue;
                    }
                    let Some(id) = deterministic_pick(&pool, mode, &b.id, previous) else {
                        continue;
                    };
                    let duration = ((requested * FPS).round().max(3.0))
                        .min((a.duration.min(b.duration) * FPS).floor())
                        / FPS;
                    let span = transition_span(a, b, duration, true);
                    if span.end - span.start < 3
                        || occupied
                            .iter()
                            .any(|(other, s)| *other != b.id.as_str() && span.overlaps(*s))
                        || pending.iter().any(|s| span.overlaps(*s))
                    {
                        continue;
                    }
                    pending.push(span);
                    previous = Some(id);
                    commands.push(Command::UpdateClip {
                        clip_id: b.id.clone(),
                        patch: ClipPatch {
                            transition_in: Some(Some(model::Transition {
                                id: id.into(),
                                duration,
                                intensity,
                                params: params.clone(),
                            })),
                            random_transition_signature: Some(None),
                            ..Default::default()
                        },
                    });
                }
            }
            ("bulk_effects", "apply" | "remove_preset")
                if op["presetId"]
                    .as_str()
                    .is_some_and(concat_effects::cinematic_luts::contains) =>
            {
                let preset = op["presetId"].as_str().expect("validated LUT");
                let remove = mode == "remove_preset";
                let overrides = if remove {
                    if op.get("settings").is_some() {
                        return Err(invalid("Remove LUT does not accept settings"));
                    }
                    Default::default()
                } else {
                    effect_overrides(preset, op.get("settings"))?
                };
                let base = AppliedFilter::new(preset);
                for id in &ids {
                    let c = self
                        .clip(id)
                        .ok_or_else(|| refused("Missing picture target"))?;
                    if !matches!(c.kind, ClipKind::Image | ClipKind::Video)
                        || c.extra.contains_key("canvasOwner")
                    {
                        continue;
                    }
                    if let Some(effects) =
                        effect_chain_edit(&c.video_effects, &base, &overrides, remove, 0)
                    {
                        commands.push(Command::UpdateClip {
                            clip_id: id.clone(),
                            patch: ClipPatch {
                                video_effects: Some(effects),
                                ..Default::default()
                            },
                        });
                    }
                }
            }
            _ => return Err(refused("Unsupported native preset mode")),
        }
        // A valid scoped preset may have no eligible changes (e.g. an
        // opening clip has no incoming cut). Return an honest no-op report;
        // the enclosing batch decides whether every target must change.
        if commands.is_empty() {
            return Ok(Reply::Document(
                json!({"productionReport":production_report(&before,&before,&ids)}),
            ));
        }
        let view = self.apply_bulk_commands(op, commands)?;
        let result = serde_json::to_value(view).map_err(|e| ApiError::failed(e.to_string()))?;
        reported_view(&before, result, &ids, true)
    }
    fn project(&self) -> &Project;
    fn locked(&self, track: &str) -> bool;
    fn selection(&self) -> &[String];
    fn apply_result(&mut self, command: Command) -> Result<EditorView, String>;
    fn timeline(&self) -> &Timeline {
        self.project().active()
    }
    fn clip(&self, id: &str) -> Option<&Clip> {
        self.timeline().clip(id)
    }
    fn clip_has_sound(&self, clip: &Clip) -> bool {
        match clip.kind {
            model::ClipKind::Audio => true,
            model::ClipKind::Video => self
                .project()
                .media_by_id(&clip.media_id)
                .is_some_and(|m| m.has_audio),
            _ => false,
        }
    }
    fn live_visual_pacing(&mut self, spec: &Value) -> Result<Reply, ApiError> {
        const EPS: f64 = 1e-6;
        let source_id = spec["sourceClipId"]
            .as_str()
            .ok_or_else(|| invalid("Missing narration ID"))?;
        let track_id = spec["trackId"]
            .as_str()
            .ok_or_else(|| invalid("Missing visual track"))?;
        let spans = spec["spans"]
            .as_array()
            .ok_or_else(|| invalid("Missing visual spans"))?;
        let source = self
            .clip(source_id)
            .filter(|c| self.clip_has_sound(c))
            .ok_or_else(|| refused("Choose the existing narration audio clip"))?
            .clone();
        if source.track_id == track_id
            || !source.start.is_finite()
            || source.start < 0.0
            || !source.duration.is_finite()
            || source.duration <= 0.0
            || source.start + source.duration > 14400.0
        {
            return Err(refused(
                "Narration must occupy a separate track and valid timeline span",
            ));
        }
        let track = self
            .timeline()
            .tracks
            .iter()
            .find(|t| t.id == track_id && t.visible && !self.locked(&t.id))
            .ok_or_else(|| refused("Pacing requires an unlocked visible picture track"))?;
        let mut lane: Vec<Clip> = self
            .timeline()
            .clips
            .iter()
            .filter(|c| c.track_id == track_id)
            .map(|c| c.as_ref().clone())
            .collect();
        lane.sort_by(|a, b| a.start.total_cmp(&b.start).then_with(|| a.id.cmp(&b.id)));
        if lane.len() != spans.len() {
            return Err(refused(
                "Supply every original picture on the specified track, in current sequence",
            ));
        }
        let targets: std::collections::HashSet<String> =
            lane.iter().map(|c| c.id.clone()).collect();
        let owned_canvas = |c: &Clip| {
            matches!(
                c.kind,
                model::ClipKind::Image
                    | model::ClipKind::Video
                    | model::ClipKind::Shape
                    | model::ClipKind::Layer
            ) && c
                .extra
                .get("canvasOwner")
                .and_then(Value::as_str)
                .is_some_and(|id| targets.contains(id))
                && !self.clip_has_sound(c)
        };
        let protected: Vec<Clip> = self
            .timeline()
            .clips
            .iter()
            .filter(|c| !targets.contains(&c.id) && !owned_canvas(c))
            .map(|c| c.as_ref().clone())
            .collect();
        // Linked audio/captions cannot be silently shifted by picture pacing.
        if protected.iter().any(|c| {
            c.detached_from
                .as_ref()
                .is_some_and(|id| targets.contains(id))
                || c.extra
                    .get("gpuCaptionSource")
                    .and_then(Value::as_str)
                    .is_some_and(|id| targets.contains(id))
        }) {
            return Err(refused(
                "Pacing cannot modify pictures with linked audio or captions",
            ));
        }
        let mut cursor = source.start;
        let mut expected = Vec::with_capacity(lane.len());
        let mut shrink = Vec::new();
        let mut grow = Vec::new();
        let mut moves = Vec::new();
        let mut changed = 0usize;
        for (c, row) in lane.iter().zip(spans) {
            if row["clipId"] != c.id.as_str()
                || !matches!(c.kind, model::ClipKind::Image | model::ClipKind::Video)
                || c.extra.contains_key("canvasOwner")
                || c.detached_from.is_some()
                || c.speed_curve.is_some()
            {
                return Err(refused(
                    "Pacing preserves the original picture sequence; linked, generated and speed-curve targets are excluded",
                ));
            }
            if self.clip_has_sound(c) && !track.muted && c.muted != Some(true) {
                return Err(refused(
                    "Pacing cannot retime audible video; mute or detach audio explicitly first",
                ));
            }
            let duration = row["duration"]
                .as_f64()
                .filter(|d| d.is_finite() && *d >= 1.0 / 60.0 && *d <= 14400.0)
                .ok_or_else(|| invalid("Invalid visual duration"))?;
            if c.kind == model::ClipKind::Video {
                let media = self
                    .project()
                    .media_by_id(&c.media_id)
                    .ok_or_else(|| refused("Video source missing"))?;
                if !c.source_start.is_finite()
                    || c.source_start < 0.0
                    || !c.speed.is_finite()
                    || c.speed <= 0.0
                {
                    return Err(refused("Invalid video source window"));
                }
                if let Some(available) = media.duration {
                    if !available.is_finite()
                        || c.source_start + duration * c.speed > available + EPS
                    {
                        return Err(refused(
                            "Requested visual duration exceeds available video footage",
                        ));
                    }
                } else if duration > c.duration + EPS {
                    return Err(refused("Cannot extend video with unknown source duration"));
                }
            }
            let delta = duration - c.duration;
            if delta.abs() > EPS || (cursor - c.start).abs() > EPS {
                changed += 1;
            }
            if delta < -EPS {
                shrink.push(Command::TrimClip {
                    clip_id: c.id.clone(),
                    edge: TrimEdge::End,
                    delta,
                    ripple: false,
                });
            }
            if delta > EPS {
                grow.push(Command::TrimClip {
                    clip_id: c.id.clone(),
                    edge: TrimEdge::End,
                    delta,
                    ripple: false,
                });
            }
            moves.push(ClipMove {
                clip_id: c.id.clone(),
                track_id: track_id.to_owned(),
                start: cursor,
            });
            expected.push((c.id.clone(), cursor, duration));
            cursor += duration;
        }
        if (cursor - source.start - source.duration).abs() > EPS {
            return Err(refused(
                "Visual durations must sum to the exact narration duration",
            ));
        }
        if changed == 0 {
            return Err(refused("Visual pacing would make no change"));
        }
        // Shrink before moving the complete lane; extend only once the
        // intended slots are free. All steps use the existing native engine.
        let mut commands = shrink;
        if lane
            .iter()
            .zip(&expected)
            .any(|(c, (_, start, _))| (c.start - *start).abs() > EPS)
        {
            commands.push(Command::MoveClips { moves });
        }
        commands.extend(grow);
        self.apply_result(Command::Batch { commands })
            .map_err(ApiError::failed)?;
        // Native moves and trims can snap or clamp. Fail closed on any
        // mismatch; the outer production checkpoint rolls everything back.
        for (old, (id, start, duration)) in lane.iter().zip(&expected) {
            let c = self
                .clip(id)
                .ok_or_else(|| refused("Paced clip disappeared"))?;
            if c.track_id != track_id
                || (c.start - *start).abs() > EPS
                || (c.duration - *duration).abs() > EPS
                || c.media_id != old.media_id
                || c.source_start != old.source_start
                || c.speed != old.speed
            {
                return Err(refused(
                    "Native pacing could not honor exact visual boundaries",
                ));
            }
            if c.transition_in != old.transition_in {
                return Err(refused(
                    "Existing transitions would change; pace before applying transitions",
                ));
            }
        }
        for old in &protected {
            if self.clip(&old.id) != Some(old) {
                return Err(refused(
                    "Pacing would modify a protected clip, including narration",
                ));
            }
        }
        if self.clip(source_id) != Some(&source) {
            return Err(refused("Narration changed during pacing"));
        }
        // Do not allow a newly introduced non-Canvas clip or a foreign
        // picture on the paced track.
        let protected_ids: std::collections::HashSet<&str> =
            protected.iter().map(|c| c.id.as_str()).collect();
        for c in &self.timeline().clips {
            if !targets.contains(&c.id) && !protected_ids.contains(c.id.as_str()) {
                if !matches!(
                    c.kind,
                    model::ClipKind::Image
                        | model::ClipKind::Video
                        | model::ClipKind::Shape
                        | model::ClipKind::Layer
                ) || !c
                    .extra
                    .get("canvasOwner")
                    .and_then(Value::as_str)
                    .is_some_and(|id| targets.contains(id))
                    || self.clip_has_sound(c)
                {
                    return Err(refused("Unexpected clip created during pacing"));
                }
            }
            if c.track_id == track_id && !targets.contains(&c.id) {
                return Err(refused("Unexpected clip on paced picture track"));
            }
        }
        Ok(Reply::Document(serde_json::json!({"productionReport":{
            "requested":changed,"changed":changed,"verifiedClipCount":expected.len(),
            "sourceClipId":source_id,"trackId":track_id,"narrationUnchanged":true,
            "visualStart":source.start,"visualEnd":cursor,"gapCount":0,"overlapCount":0
        }})))
    }

    fn live_native_commands(&mut self, spec: &Value) -> Result<Reply, ApiError> {
        if !spec.as_object().is_some_and(|o| {
            o.keys().all(|k| {
                matches!(
                    k.as_str(),
                    "action" | "commands" | "compoundGroupId" | "target"
                )
            })
        }) {
            return Err(invalid("Unknown native command group field"));
        }
        let raw_commands = spec["commands"]
            .as_array()
            .filter(|a| !a.is_empty())
            .ok_or_else(|| invalid("Expected native commands"))?;
        if raw_commands.iter().any(|command| {
            matches!(
                command["op"].as_str(),
                Some(
                    "setParentTransition"
                        | "setCompoundGeometry"
                        | "retimeCompound"
                        | "setCompoundStyle"
                        | "applyCompoundMotion"
                        | "applyCompoundEffect"
                )
            )
        }) && spec.get("target").is_some()
        {
            return Err(invalid(
                "Parent compound commands use groupId and cannot accept clip target filters",
            ));
        }
        if raw_commands
            .iter()
            .any(|c| c["op"] == "setParentTransition")
        {
            if raw_commands.len() != 1 || spec.get("compoundGroupId").is_some() {
                return Err(invalid(
                    "Use one parent boundary transition command without child scope",
                ));
            }
            let raw = &raw_commands[0];
            if !raw.as_object().is_some_and(|o| {
                o.len() == 5 && o.contains_key("scopeId") && o.contains_key("transition")
            }) {
                return Err(invalid(
                    "Expected scopeId, outgoingId, incomingId and transition",
                ));
            }
            let scope_id = if raw["scopeId"].is_null() {
                None
            } else {
                Some(
                    raw["scopeId"]
                        .as_str()
                        .filter(|id| !id.is_empty() && id.len() <= 128)
                        .ok_or_else(|| invalid("Invalid parent transition scope"))?
                        .to_owned(),
                )
            };
            let outgoing_id = raw["outgoingId"]
                .as_str()
                .filter(|id| !id.is_empty() && id.len() <= 128)
                .ok_or_else(|| invalid("Invalid outgoing parent surface"))?
                .to_owned();
            let incoming_id = raw["incomingId"]
                .as_str()
                .filter(|id| !id.is_empty() && id.len() <= 128)
                .ok_or_else(|| invalid("Invalid incoming parent surface"))?
                .to_owned();
            if raw["transition"].as_object().is_some_and(|object| {
                object
                    .keys()
                    .any(|key| !matches!(key.as_str(), "id" | "duration" | "intensity" | "params"))
                    || !object.contains_key("id")
                    || !object.contains_key("duration")
            }) {
                return Err(invalid(
                    "Parent transition accepts only id, duration, intensity and params",
                ));
            }
            let transition: Option<model::Transition> =
                serde_json::from_value(raw["transition"].clone())
                    .map_err(|e| invalid(&format!("Invalid parent transition: {e}")))?;
            if let Some(value) = &transition {
                concat_project::compound::validate_parent_transition(value)
                    .map_err(|e| invalid(&e.to_string()))?;
            }
            let before = concat_project::compound::parent_transitions(self.timeline())
                .map_err(|e| refused(&e.to_string()))?
                .get(&incoming_id)
                .cloned();
            let locked_tracks = self
                .timeline()
                .tracks
                .iter()
                .filter(|t| !t.visible || self.locked(&t.id))
                .map(|t| t.id.clone())
                .collect();
            self.apply_result(Command::SetParentTransition {
                scope_id: scope_id.clone(),
                outgoing_id: outgoing_id.clone(),
                incoming_id: incoming_id.clone(),
                transition,
                locked_tracks,
            })
            .map_err(ApiError::failed)?;
            let after = concat_project::compound::parent_transitions(self.timeline())
                .map_err(|e| refused(&e.to_string()))?
                .get(&incoming_id)
                .cloned();
            let changed = usize::from(before != after);
            let boundary = concat_project::compound::parent_transition_boundary(
                self.timeline(),
                scope_id.as_deref(),
                &outgoing_id,
                &incoming_id,
                &[],
            )
            .ok();
            return Ok(Reply::Document(
                json!({"productionReport":{"requested":1,"changed":changed,"unchanged":1-changed,"scopeId":scope_id,"outgoingId":outgoing_id,"incomingId":incoming_id,"transition":after.map(|record|record.transition),"boundary":boundary.map(|b|json!({"seam":b.seam,"track":b.track}))}}),
            ));
        }
        if raw_commands
            .iter()
            .any(|c| c["op"] == "setCompoundGeometry")
        {
            if raw_commands.len() != 1 || spec.get("compoundGroupId").is_some() {
                return Err(invalid(
                    "Use one parent geometry command without child scope",
                ));
            }
            let raw = &raw_commands[0];
            if !raw
                .as_object()
                .is_some_and(|o| o.len() == 3 && o.contains_key("geometry"))
            {
                return Err(invalid("Expected groupId and geometry"));
            }
            let group_id = raw["groupId"]
                .as_str()
                .filter(|id| !id.is_empty() && id.len() <= 128)
                .ok_or_else(|| invalid("Invalid compound parent ID"))?
                .to_owned();
            let geometry: Option<concat_project::compound::CompoundGeometry> =
                serde_json::from_value(raw["geometry"].clone())
                    .map_err(|e| invalid(&e.to_string()))?;
            if let Some(value) = geometry {
                value.validate().map_err(|e| invalid(&e.to_string()))?;
            }
            let before = concat_project::compound::parent_geometries(self.timeline())
                .map_err(|e| refused(&e.to_string()))?
                .get(&group_id)
                .copied();
            let locked_tracks = self
                .timeline()
                .tracks
                .iter()
                .filter(|t| !t.visible || self.locked(&t.id))
                .map(|t| t.id.clone())
                .collect();
            self.apply_result(Command::SetCompoundGeometry {
                group_id: group_id.clone(),
                geometry,
                locked_tracks,
            })
            .map_err(ApiError::failed)?;
            let after = concat_project::compound::nodes(self.timeline())
                .map_err(|e| refused(&e.to_string()))?
                .remove(&group_id)
                .ok_or_else(|| refused("Compound parent disappeared"))?;
            let changed = usize::from(before != geometry);
            return Ok(Reply::Document(
                json!({"productionReport":{"requested":1,"changed":changed,"unchanged":1-changed,"groupId":group_id,"start":after.origin,"duration":after.duration,"geometry":geometry}}),
            ));
        }
        if raw_commands.iter().any(|c| c["op"] == "retimeCompound") {
            if raw_commands.len() != 1 || spec.get("compoundGroupId").is_some() {
                return Err(invalid("Use one parent retime command without child scope"));
            }
            let raw = &raw_commands[0];
            if !raw
                .as_object()
                .is_some_and(|o| o.len() == 3 && o.contains_key("factor"))
            {
                return Err(invalid("Expected groupId and relative speed factor"));
            }
            let group_id = raw["groupId"]
                .as_str()
                .filter(|id| !id.is_empty() && id.len() <= 128)
                .ok_or_else(|| invalid("Invalid compound parent ID"))?
                .to_owned();
            let factor = number(&raw["factor"], 0.0625, 16.0)?;
            let before = concat_project::compound::nodes(self.timeline())
                .map_err(|e| refused(&e.to_string()))?
                .remove(&group_id)
                .ok_or_else(|| refused("Compound parent not found"))?;
            let locked_tracks = self
                .timeline()
                .tracks
                .iter()
                .filter(|t| !t.visible || self.locked(&t.id))
                .map(|t| t.id.clone())
                .collect();
            self.apply_result(Command::RetimeCompound {
                group_id: group_id.clone(),
                factor,
                locked_tracks,
            })
            .map_err(ApiError::failed)?;
            let after = concat_project::compound::nodes(self.timeline())
                .map_err(|e| refused(&e.to_string()))?
                .remove(&group_id)
                .ok_or_else(|| refused("Compound parent disappeared"))?;
            if (after.duration - before.duration / factor).abs() > 1e-6 {
                return Err(refused("Compound retime span mismatch"));
            }
            let changed = usize::from(factor != 1.0);
            return Ok(Reply::Document(
                json!({"productionReport":{"requested":1,"changed":changed,"unchanged":1-changed,"groupId":group_id,"factor":factor,"previousDuration":before.duration,"duration":after.duration}}),
            ));
        }
        // Parent appearance is an explicit group target, never a child edit.
        if raw_commands.iter().any(|c| {
            matches!(
                c["op"].as_str(),
                Some("setCompoundStyle" | "applyCompoundMotion" | "applyCompoundEffect")
            )
        }) {
            if raw_commands.len() != 1 || spec.get("compoundGroupId").is_some() {
                return Err(invalid(
                    "Use one parent style command per native group, without child scope",
                ));
            }
            let raw = &raw_commands[0];
            if !raw.is_object() {
                return Err(invalid("Expected compound parent command"));
            }
            let group_id = raw["groupId"]
                .as_str()
                .filter(|id| !id.is_empty() && id.len() <= 128)
                .ok_or_else(|| invalid("Invalid compound parent ID"))?
                .to_owned();
            let current = concat_project::compound::parent_styles(self.timeline())
                .map_err(|e| refused(&e.to_string()))?
                .get(&group_id)
                .cloned();
            let style: Option<concat_project::compound::CompoundStyle> = match raw["op"].as_str() {
                Some("setCompoundStyle") => {
                    if !raw
                        .as_object()
                        .is_some_and(|o| o.len() == 3 && o.contains_key("style"))
                    {
                        return Err(invalid(
                            "Expected groupId and style; null disables parent compositing",
                        ));
                    }
                    serde_json::from_value(raw["style"].clone())
                        .map_err(|e| invalid(&format!("Invalid parent style: {e}")))?
                }
                Some("applyCompoundMotion") => {
                    let node = concat_project::compound::nodes(self.timeline())
                        .map_err(|e| refused(&e.to_string()))?
                        .remove(&group_id)
                        .ok_or_else(|| refused("Compound parent not found"))?;
                    let video = &self.timeline().video;
                    Some(compound_motion_style(
                        &current.clone().unwrap_or_default(),
                        node.duration,
                        1.0 / video.rate(),
                        (video.width, video.height),
                        raw,
                    )?)
                }
                Some("applyCompoundEffect") => {
                    let mut style = current.clone().unwrap_or_default();
                    let id = raw["presetId"]
                        .as_str()
                        .ok_or_else(|| invalid("Missing effect preset ID"))?;
                    if raw["mode"] == "remove" {
                        style.effects.retain(|e| e.id != id);
                    } else if raw["mode"] == "apply" {
                        let settings = if gpu_catalogue_has("filters", id) {
                            // Native look presets carry their packaged settings.
                            if raw.get("settings").is_some() {
                                return Err(invalid(
                                    "Named filter looks use their native preset defaults",
                                ));
                            }
                            if concat_effects::Catalogue::builtin().get(id).is_none() {
                                return Err(invalid("Unknown filter preset"));
                            }
                            Default::default()
                        } else {
                            effect_overrides(id, raw.get("settings"))?
                        };
                        let mut entry = AppliedFilter::new(id);
                        entry.params = settings;
                        model::upsert_effect(&mut style.effects, entry);
                    } else {
                        return Err(invalid("Unknown parent effect mode"));
                    }
                    Some(style)
                }
                _ => return Err(invalid("Unsupported compound parent command")),
            };
            if let Some(style) = &style {
                style
                    .validate()
                    .map_err(|e| ApiError::failed(e.to_string()))?;
            }
            let locked_tracks = self
                .timeline()
                .tracks
                .iter()
                .filter(|t| !t.visible || self.locked(&t.id))
                .map(|t| t.id.clone())
                .collect();
            let before = concat_project::compound::parent_styles(self.timeline())
                .map_err(|e| ApiError::failed(e.to_string()))?
                .get(&group_id)
                .cloned();
            self.apply_result(Command::SetCompoundStyle {
                group_id: group_id.clone(),
                style: style.clone(),
                locked_tracks,
            })
            .map_err(ApiError::failed)?;
            let after = concat_project::compound::parent_styles(self.timeline())
                .map_err(|e| ApiError::failed(e.to_string()))?
                .get(&group_id)
                .cloned();
            if after != style {
                return Err(refused("Parent style was not accepted"));
            }
            let changed = usize::from(before != after);
            return Ok(Reply::Document(
                json!({"productionReport":{"requested":1,"changed":changed,"unchanged":1-changed,"groupId":group_id,"style":after}}),
            ));
        }
        let creation = raw_commands
            .iter()
            .any(|c| c["op"] == "insertMedia" || c["op"] == "dragClips");
        let ids = native_ids(&spec["commands"])?;
        let compound = spec["compoundGroupId"].as_str();
        if creation && (compound.is_none() || raw_commands.len() != 1) {
            return Err(invalid(
                "Compound insertion or duplication must be a separate scoped native command",
            ));
        }
        if creation && spec.get("target").is_some() {
            return Err(invalid(
                "Target filters cannot scope creation; use explicit compoundGroupId and destination lanes",
            ));
        }
        if ids.is_empty() && !creation {
            return Err(invalid("Missing native targets"));
        }
        if spec.get("compoundGroupId").is_some()
            && compound.is_none_or(|id| id.is_empty() || id.len() > 128)
        {
            return Err(invalid("Invalid compound scope"));
        }
        let mut destinations = std::collections::BTreeMap::<String, (String, f64)>::new();
        let mut commands = Vec::new();
        {
            let timeline = self.timeline();
            let editable = timeline
                .tracks
                .iter()
                .filter(|t| t.visible && !self.locked(&t.id))
                .map(|t| t.id.as_str())
                .collect::<std::collections::HashSet<_>>();
            let mut target_spec = spec.clone();
            target_spec["clipIds"] = json!(ids);
            resolve_scoped_targets(
                timeline,
                self.selection(),
                &editable,
                &target_spec,
                &[
                    ClipKind::Video,
                    ClipKind::Image,
                    ClipKind::Audio,
                    ClipKind::Text,
                    ClipKind::Shape,
                    ClipKind::Layer,
                ],
                native_command_target_allowed,
                "native command",
            )?;
            for raw in spec["commands"]
                .as_array()
                .ok_or_else(|| invalid("Expected native commands"))?
            {
                if raw["op"] == "moveClips" {
                    for movement in raw["moves"]
                        .as_array()
                        .ok_or_else(|| invalid("Expected moves"))?
                    {
                        let id = movement["clipId"]
                            .as_str()
                            .ok_or_else(|| invalid("Missing clip ID"))?;
                        let track = movement["trackId"]
                            .as_str()
                            .ok_or_else(|| invalid("Missing destination track"))?;
                        let start = movement["start"]
                            .as_f64()
                            .filter(|n| n.is_finite() && *n >= 0.0)
                            .ok_or_else(|| invalid("Invalid destination time"))?;
                        if !editable.contains(track) {
                            return Err(refused("Destination track is hidden or locked"));
                        }
                        if destinations
                            .insert(id.to_owned(), (track.to_owned(), start))
                            .is_some()
                        {
                            return Err(invalid(
                                "Use one move destination per clip in a command group",
                            ));
                        }
                    }
                }
                let command: Command = serde_json::from_value(raw.clone())
                    .map_err(|e| invalid(&format!("Invalid native command: {e}")))?;
                if matches!(&command, Command::ExtractAudio { .. }) {
                    return Err(refused(
                        "Persistent audio extraction writes a physical asset; use edit_apply with op extractAudio outside revision-bound production batches",
                    ));
                }
                if let Command::DragClips { request } = &command {
                    if !request.duplicate
                        || request.magnetic
                        || request.moves.is_empty()
                        || request
                            .moves
                            .iter()
                            .any(|m| !editable.contains(m.track_id.as_str()))
                    {
                        return Err(refused(
                            "Compound duplication requires editable destination lanes and explicit copy mode",
                        ));
                    }
                }
                if let Command::InsertMedia {
                    track_id,
                    tracks,
                    linked_audio,
                    overwrite,
                    ..
                } = &command
                {
                    if (*linked_audio && *overwrite)
                        || !editable.contains(track_id.as_str())
                        || tracks.iter().any(|t| !editable.contains(t.as_str()))
                    {
                        return Err(refused(
                            "Compound insert requires visible unlocked lanes; linked audio requires ripple mode",
                        ));
                    }
                }
                if let Command::SetEffectKey {
                    clip_id,
                    entry,
                    key,
                    value,
                    ..
                } = &command
                {
                    let link = timeline
                        .clip(clip_id)
                        .and_then(|c| c.video_effects.get(*entry))
                        .ok_or_else(|| invalid("Effect entry not found"))?;
                    let mut settings = json!({});
                    settings[key.as_str()] = json!(*value);
                    effect_overrides(&link.id, Some(&settings))?;
                }
                let scoped_only = matches!(
                    &command,
                    Command::InsertMedia { .. }
                        | Command::DragClips { .. }
                        | Command::SplitClips { .. }
                        | Command::RemoveClips { .. }
                        | Command::TrimClip { ripple: true, .. }
                        | Command::SetClipTransform { .. }
                        | Command::SetClipSpeed { .. }
                        | Command::SetEffectKey { .. }
                        | Command::ClearEffectKey { .. }
                        | Command::ClearEffectKeys { .. }
                );
                if scoped_only && compound.is_none() {
                    return Err(refused(
                        "This native command requires an explicit compound scope",
                    ));
                }
                if !scoped_only
                    && !matches!(
                        &command,
                        Command::SetClipKey { .. }
                            | Command::ClearClipKey { .. }
                            | Command::MoveClips { .. }
                            | Command::TrimClip { ripple: false, .. }
                            | Command::ExtractAudio { .. }
                    )
                {
                    return Err(invalid("Unsupported native command"));
                }
                commands.push(command);
            }
        }
        let before =
            serde_json::to_value(self.project()).map_err(|e| ApiError::failed(e.to_string()))?;
        let batch = Command::Batch { commands };
        let command = if let Some(group) = compound {
            Command::EditCompoundChildren {
                group_id: group.to_owned(),
                locked_tracks: self
                    .timeline()
                    .tracks
                    .iter()
                    .filter(|t| !t.visible || self.locked(&t.id))
                    .map(|t| t.id.clone())
                    .collect(),
                command: Box::new(batch),
            }
        } else {
            batch
        };
        let view = self.apply_result(command).map_err(ApiError::failed)?;
        // The legacy mover can snap to a nearby gap. Refuse a silent
        // relocation; the outer transaction restores every staged edit.
        for (id, (track, start)) in &destinations {
            let clip = self
                .clip(id)
                .ok_or_else(|| refused("Moved clip disappeared"))?;
            if clip.track_id != *track || (clip.start - *start).abs() > 0.000_001 {
                return Err(refused(
                    "Requested exact move was not accepted; split the plan or choose an available gap",
                ));
            }
        }
        if creation {
            let created = view
                .created_id
                .as_ref()
                .ok_or_else(|| refused("Compound creation returned no clip"))?;
            let group = compound.ok_or_else(|| invalid("Missing compound scope"))?;
            if !self
                .clip(created)
                .is_some_and(|c| concat_project::compound::contains(c, group))
            {
                return Err(refused("Created clip is outside compound"));
            }
            return Ok(Reply::Document(
                json!({"productionReport":{"requested":1,"changed":1,"unchanged":0,"createdId":created,"note":"One scoped creation operation completed"}}),
            ));
        }
        let result = serde_json::to_value(view).map_err(|e| ApiError::failed(e.to_string()))?;
        reported_view(&before, result, &ids, true)
    }

    /// Native Live-only audio batch operation. It edits only audio clips and
    /// preserves unrelated fields, existing volume keys and compound parents.
    fn live_audio_operation(&mut self, op: &Value) -> Result<Reply, ApiError> {
        if !op.as_object().is_some_and(|fields| {
            fields.keys().all(|key| {
                matches!(
                    key.as_str(),
                    "action"
                        | "mode"
                        | "clipIds"
                        | "target"
                        | "compoundGroupId"
                        | "volume"
                        | "keys"
                        | "durationSeconds"
                )
            })
        }) {
            return Err(invalid("Unknown bulk_audio field"));
        }
        let ids = {
            let timeline = self.timeline();
            let editable = timeline
                .tracks
                .iter()
                .filter(|track| track.visible && !self.locked(&track.id))
                .map(|track| track.id.as_str())
                .collect::<std::collections::HashSet<_>>();
            resolve_scoped_targets(
                timeline,
                self.selection(),
                &editable,
                op,
                &[ClipKind::Audio],
                |_| true,
                "audio",
            )?
        };
        let before =
            serde_json::to_value(self.project()).map_err(|e| ApiError::failed(e.to_string()))?;
        let commands = live_audio_commands(self.timeline(), &ids, op)?;
        if commands.is_empty() {
            return Ok(Reply::Document(json!({"productionReport":{
                "requested":ids.len(),"changed":0,"unchanged":ids.len(),"unchangedSample":ids,
                "note":"Requested audio values already match; no native edit was needed."
            }})));
        }
        let view = self.apply_bulk_commands(op, commands)?;
        let result = serde_json::to_value(view).map_err(|e| ApiError::failed(e.to_string()))?;
        reported_view(&before, result, &ids, true)
    }

    fn live_color_operation(&mut self, op: &Value) -> Result<Reply, ApiError> {
        if !op.as_object().is_some_and(|o| {
            o.keys().all(|k| {
                matches!(
                    k.as_str(),
                    "action" | "mode" | "clipIds" | "target" | "settings" | "compoundGroupId"
                )
            })
        }) || op["mode"] != "set"
        {
            return Err(invalid("Invalid bulk_color fields"));
        }
        let ids = {
            let timeline = self.timeline();
            let editable = timeline
                .tracks
                .iter()
                .filter(|t| t.visible && !self.locked(&t.id))
                .map(|t| t.id.as_str())
                .collect::<std::collections::HashSet<_>>();
            resolve_native_targets(timeline, self.selection(), &editable, op)?
        };
        let before =
            serde_json::to_value(self.project()).map_err(|e| ApiError::failed(e.to_string()))?;
        let mut commands = Vec::new();
        for id in &ids {
            let c = self
                .clip(id)
                .ok_or_else(|| refused("Color target disappeared"))?;
            let effects = adjustment_chain(&c.video_effects, &op["settings"])?;
            if effects != c.video_effects {
                commands.push(Command::UpdateClip {
                    clip_id: id.clone(),
                    patch: ClipPatch {
                        video_effects: Some(effects),
                        ..Default::default()
                    },
                });
            }
        }
        if commands.is_empty() {
            return Err(refused("No adjustment change"));
        }
        let view = self.apply_bulk_commands(op, commands)?;
        let result = serde_json::to_value(view).map_err(|e| ApiError::failed(e.to_string()))?;
        reported_view(&before, result, &ids, true)
    }

    /// Group arbitrary editable native clips without flattening or changing timing.
    fn native_clip_group(&mut self, op: &Value) -> Result<Reply, ApiError> {
        let mode = op["mode"]
            .as_str()
            .ok_or_else(|| invalid("Invalid group mode"))?;
        if !matches!(mode, "group" | "ungroup" | "collapse" | "expand") {
            return Err(invalid("Invalid group mode"));
        }
        let grouped = mode == "group";
        let raw = op["clipIds"]
            .as_array()
            .filter(|a| (1..=512).contains(&a.len()))
            .ok_or_else(|| invalid("Supply clip IDs"))?;
        let mut ids = Vec::new();
        for row in raw {
            let id = row.as_str().ok_or_else(|| invalid("Invalid clip ID"))?;
            if ids.iter().any(|s: &String| s == id) || self.clip(id).is_none() {
                return Err(invalid("Duplicate or missing clip ID"));
            }
            ids.push(id.to_owned());
        }
        let node = op["groupId"].as_str();
        if node.is_some() && !matches!(mode, "collapse" | "expand") {
            return Err(invalid("groupId is for collapse/expand only"));
        }
        let ids = if let Some(g) = node {
            if ids.iter().any(|id| {
                !self
                    .clip(id)
                    .is_some_and(|c| concat_project::drag_edit::clip_in_group(c, g))
            }) {
                return Err(invalid("Clip does not belong to compound node"));
            }
            self.timeline()
                .clips
                .iter()
                .filter(|c| concat_project::drag_edit::clip_in_group(c, g))
                .map(|c| c.id.clone())
                .collect()
        } else {
            concat_project::drag_edit::expand_groups(self.timeline(), &ids)
        };
        if ids.len() > 512 || grouped && ids.len() < 2 {
            return Err(invalid("Group requires 2 to 512 clips"));
        }
        for id in &ids {
            let c = self
                .clip(id)
                .ok_or_else(|| refused("Group member missing"))?;
            if self.locked(&c.track_id)
                || !self
                    .timeline()
                    .tracks
                    .iter()
                    .any(|t| t.id == c.track_id && t.visible)
                || ["canvasOwner", "gpuCaptionSource", "captionWords"]
                    .iter()
                    .any(|k| c.extra.contains_key(*k))
                || matches!(mode, "group" | "ungroup")
                    && c.extra.contains_key("concatOverlayMember")
            {
                return Err(refused("Group contains protected or noneditable clips"));
            }
            if matches!(mode, "ungroup" | "expand")
                && concat_project::drag_edit::group_of(c).is_none()
            {
                return Err(refused("Select grouped clips"));
            }
        }
        let locked_tracks = self
            .timeline()
            .tracks
            .iter()
            .filter(|t| !t.visible || self.locked(&t.id))
            .map(|t| t.id.clone())
            .collect();
        let before =
            serde_json::to_value(self.project()).map_err(|e| ApiError::failed(e.to_string()))?;
        let command = if let Some(g) = node {
            Command::SetNestedClipGroupCollapsed {
                group_id: g.to_owned(),
                locked_tracks,
                collapsed: mode == "collapse",
            }
        } else if matches!(mode, "collapse" | "expand") {
            Command::SetClipGroupCollapsed {
                clip_ids: ids.clone(),
                locked_tracks,
                collapsed: mode == "collapse",
            }
        } else {
            Command::SetClipGroup {
                clip_ids: ids.clone(),
                locked_tracks,
                grouped,
            }
        };
        let view = self.apply_result(command).map_err(ApiError::failed)?;
        let result = serde_json::to_value(view).map_err(|e| ApiError::failed(e.to_string()))?;
        reported_view(&before, result, &ids, true)
    }

    /// Reuse the native adjustment layer, with an explicitly bounded span and strength.
    fn native_adjustment_layer_add(&mut self, op: &Value) -> Result<Reply, ApiError> {
        let start = number(&op["start"], 0.0, 14400.0)?;
        let duration = number(&op["duration"], 0.034, 14400.0)?;
        let strength = overlay_num(op, "strength", 0.0, 1.0, 1.0)?;
        let end = start + duration;
        let picture_end = self
            .timeline()
            .clips
            .iter()
            .filter(|c| {
                matches!(c.kind, ClipKind::Image | ClipKind::Video)
                    && !c.extra.contains_key("canvasOwner")
            })
            .map(|c| c.start + c.duration)
            .fold(0.0_f64, f64::max);
        if end > picture_end + 1e-6 {
            return Err(refused(
                "Adjustment layer must fit within the visual timeline",
            ));
        }
        let name = op
            .get("name")
            .map(|v| {
                v.as_str()
                    .filter(|s| !s.trim().is_empty() && s.chars().count() <= 128)
                    .ok_or_else(|| invalid("Invalid layer name"))
            })
            .transpose()?
            .unwrap_or("Adjustment Layer");
        let chain = vec![AppliedFilter::new("concat.adjust")];
        let effects = if let Some(settings) = op.get("settings") {
            adjustment_chain(&chain, settings)?
        } else {
            chain
        };
        let view = self
            .apply_result(Command::AddLayerClip {
                track_id: None,
                start,
                duration: Some(duration),
                effect_id: "concat.adjust".into(),
                name: name.into(),
            })
            .map_err(ApiError::failed)?;
        let id = view
            .created_id
            .ok_or_else(|| refused("Adjustment layer was not created"))?;
        let c = self
            .clip(&id)
            .ok_or_else(|| refused("Adjustment layer missing"))?;
        if c.kind != ClipKind::Layer
            || (c.start - start).abs() > 1e-6
            || (c.duration - duration).abs() > 1e-6
            || self.locked(&c.track_id)
        {
            return Err(refused(
                "Native adjustment layer did not preserve requested span",
            ));
        }
        if c.video_effects != effects || (c.opacity - strength).abs() > 1e-6 {
            self.apply_result(Command::UpdateClip {
                clip_id: id.clone(),
                patch: ClipPatch {
                    video_effects: Some(effects),
                    opacity: Some(strength),
                    ..Default::default()
                },
            })
            .map_err(ApiError::failed)?;
        }
        Ok(Reply::Document(
            json!({"productionReport":{"requested":1,"changed":1,"createdClipId":id,
            "start":start,"duration":duration,"strength":strength}}),
        ))
    }

    /// Place an already-imported sound as an ordinary editable audio clip.
    /// Both MCP backends execute this only inside their atomic batch scope.
    fn native_sfx_add(&mut self, op: &Value) -> Result<Reply, ApiError> {
        let media_id = op["mediaId"]
            .as_str()
            .ok_or_else(|| invalid("Missing SFX media ID"))?;
        let track = op["trackId"]
            .as_str()
            .ok_or_else(|| invalid("Missing SFX track"))?;
        let start = number(&op["start"], 0.0, 14400.0)?;
        let gain = number(&op["volume"], 0.0, 2.0)?;
        let source = self
            .project()
            .media_by_id(media_id)
            .filter(|m| m.kind == model::MediaKind::Audio && !m.placeholder)
            .ok_or_else(|| refused("Import a local audio SFX file first"))?;
        let duration = source
            .duration
            .filter(|d| d.is_finite() && *d > 0.0)
            .ok_or_else(|| refused("Sound requires a known positive duration"))?;
        let end = start + duration;
        let picture_end = self
            .timeline()
            .clips
            .iter()
            .filter(|c| {
                matches!(c.kind, ClipKind::Image | ClipKind::Video)
                    && !c.extra.contains_key("canvasOwner")
            })
            .map(|c| c.start + c.duration)
            .fold(0.0_f64, f64::max);
        if end > picture_end + 1e-6 {
            return Err(refused("SFX must end within the original visual timeline"));
        }
        if !self
            .timeline()
            .tracks
            .iter()
            .any(|t| t.id == track && t.visible && !t.muted && !self.locked(track))
        {
            return Err(refused("SFX requires an unlocked, visible, unmuted track"));
        }
        if self.timeline().clips.iter().any(|c| {
            c.track_id == track && c.start < end - 1e-6 && c.start + c.duration > start + 1e-6
        }) {
            return Err(refused("Choose an unoccupied SFX span on a separate track"));
        }
        let view = self
            .apply_result(Command::AddClip {
                media_id: media_id.to_owned(),
                track_id: track.to_owned(),
                start,
                ripple: false,
            })
            .map_err(ApiError::failed)?;
        let id = view
            .created_id
            .ok_or_else(|| refused("Native audio insertion returned no clip ID"))?;
        let clip = self
            .clip(&id)
            .ok_or_else(|| refused("SFX clip was not created"))?;
        if clip.kind != ClipKind::Audio
            || clip.track_id != track
            || (clip.start - start).abs() > 1e-6
            || (clip.duration - duration).abs() > 1e-6
        {
            return Err(refused(
                "Native audio insertion did not preserve the requested sync",
            ));
        }
        self.apply_result(Command::UpdateClip {
            clip_id: id.clone(),
            patch: ClipPatch {
                volume: Some(gain),
                muted: Some(false),
                ..Default::default()
            },
        })
        .map_err(ApiError::failed)?;
        Ok(Reply::Document(
            json!({"productionReport":{"requested":1,"changed":1,"createdClipId":id,"start":start,"duration":duration,"volume":gain}}),
        ))
    }

    /// Prefer an existing compatible lane. Media commands insert at native
    /// duration before trimming, so reserve both the final and insertion span.
    fn native_overlay_track(
        &mut self,
        start: f64,
        duration: f64,
        insertion_duration: f64,
    ) -> Result<String, ApiError> {
        let locked = self
            .timeline()
            .tracks
            .iter()
            .filter(|track| self.locked(&track.id))
            .map(|track| track.id.clone())
            .collect::<Vec<_>>();
        if let Some(id) =
            self.timeline()
                .free_overlay_track(start, duration, insertion_duration, &locked)
        {
            return Ok(id);
        }
        self.apply_result(Command::AddTrack { bottom: false })
            .map_err(ApiError::failed)?
            .created_id
            .ok_or_else(|| refused("Overlay track was not created"))
    }

    /// Create a project-relative, file-free media placeholder. Filling it later
    /// uses the existing FillSlot command, retaining the clip's native timing,
    /// transform and compound membership.
    fn native_overlay_slot_media(
        &mut self,
        layer: &Value,
        kind: model::MediaKind,
        start: f64,
        duration: f64,
        index: usize,
    ) -> Result<String, ApiError> {
        let slot = layer
            .get("slot")
            .filter(|value| value.is_object())
            .ok_or_else(|| invalid("Missing media slot metadata"))?;
        if slot.as_object().is_none_or(|fields| {
            fields.len() != 2
                || fields
                    .keys()
                    .any(|key| !matches!(key.as_str(), "id" | "label"))
        }) {
            return Err(invalid("Media slot accepts only id and label"));
        }
        let slot_id = slot["id"]
            .as_str()
            .filter(|value| {
                !value.is_empty()
                    && value.len() <= 128
                    && value
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
            })
            .ok_or_else(|| {
                invalid("Media slot ID must use letters, numbers, hyphens or underscores")
            })?;
        let label = slot["label"]
            .as_str()
            .map(str::trim)
            .filter(|value| !value.is_empty() && value.chars().count() <= 128)
            .ok_or_else(|| invalid("Media slot label is required"))?;
        let timeline_id = self.timeline().id.clone();
        let media_count = self.project().media.len();
        let path = format!(
            "template-slots/{timeline_id}/{:016x}-{media_count}-{index}-{slot_id}.slot",
            start.to_bits()
        );
        let item = concat_project::commands::NewMedia {
            path,
            name: label.to_owned(),
            duration: (kind == model::MediaKind::Video).then_some(duration),
            kind,
            width: None,
            height: None,
            frame_rate: None,
            frame_rate_fraction: None,
            video_codec: None,
            audio_codec: None,
            has_audio: false,
            audio_tracks: Vec::new(),
            origin: None,
            color_space: Default::default(),
        };
        let media_id = self
            .apply_result(Command::AddMedia { item })
            .map_err(ApiError::failed)?
            .created_id
            .ok_or_else(|| refused("Media slot was not created"))?;
        self.apply_result(Command::SetMediaPlaceholder {
            media_id: media_id.clone(),
            placeholder: true,
        })
        .map_err(ApiError::failed)?;
        Ok(media_id)
    }

    /// Import immutable portable media into the caller's active transaction.
    fn stage_portable_overlay_media(
        &mut self,
        kind: &str,
        asset: &str,
        config: &std::path::Path,
        project_dir: &std::path::Path,
        roots: Option<&[std::path::PathBuf]>,
    ) -> Result<String, ApiError> {
        let item = match kind {
            "video" => materialize_portable_overlay_video(config, project_dir, asset)?,
            "image" => {
                let (file, width, height) =
                    materialize_portable_overlay_asset(config, project_dir, asset)?;
                let name = overlay_display_name(&file, asset);
                concat_project::commands::NewMedia {
                    path: file.to_string_lossy().into_owned(),
                    name,
                    duration: None,
                    kind: model::MediaKind::Image,
                    width: Some(width),
                    height: Some(height),
                    frame_rate: None,
                    frame_rate_fraction: None,
                    video_codec: Some("png".into()),
                    audio_codec: None,
                    has_audio: false,
                    audio_tracks: Vec::new(),
                    origin: None,
                    color_space: Default::default(),
                }
            }
            _ => return Err(invalid("Portable asset requires an image or video layer")),
        };
        let path = std::path::Path::new(&item.path);
        if roots.is_some_and(|roots| !roots.iter().any(|root| path.starts_with(root))) {
            return Err(refused("Overlay asset outside authorized roots"));
        }
        let existing = self
            .project()
            .media
            .iter()
            .find(|m| m.path == item.path)
            .map(|m| m.id.clone());
        let media_id = match existing {
            Some(id) => id,
            None => self
                .apply_result(Command::AddMedia { item })
                .map_err(ApiError::failed)?
                .created_id
                .ok_or_else(|| refused("Overlay asset was not imported"))?,
        };
        Ok(media_id)
    }

    /// Stage portable media and placement in the caller's native transaction.
    /// Asset files are immutable shared cache entries; only media-bin entries
    /// and timeline placement participate in project undo.
    /// Headless callers retain explicit preparation for non-Typography assets.
    fn native_typography_overlay_add(
        &mut self,
        op: &Value,
        config: &std::path::Path,
        project_dir: &std::path::Path,
        roots: Option<&[std::path::PathBuf]>,
    ) -> Result<Reply, ApiError> {
        let stage_gradient = roots.is_none()
            && op["background"] == "image"
            && op.get("backgroundGradient").is_some()
            && op.get("backgroundMediaId").is_none();
        let stage_layers = (roots.is_none() || op["typographyInstance"] == true)
            && op["layers"]
                .as_array()
                .is_some_and(|layers| layers.iter().any(|l| l.get("assetId").is_some()));
        if !stage_gradient && !stage_layers {
            return self.native_overlay_add(op);
        }
        let config = config
            .canonicalize()
            .map_err(|e| ApiError::failed(e.to_string()))?;
        if roots.is_some_and(|roots| !roots.iter().any(|root| config.starts_with(root))) {
            return Err(refused("Typography asset library outside authorized roots"));
        }
        let mut staged = op.clone();
        if stage_gradient {
            let g = validate_overlay_gradient(&op["backgroundGradient"])?;
            let asset = prepare_overlay_gradient(
                &config,
                g["from"].as_str().unwrap_or(""),
                g["to"].as_str().unwrap_or(""),
                g["angle"].as_f64().unwrap_or(0.0),
            )?;
            let id =
                self.stage_portable_overlay_media("image", &asset, &config, project_dir, roots)?;
            staged["backgroundMediaId"] = json!(id);
        }
        if stage_layers {
            for layer in staged["layers"]
                .as_array_mut()
                .ok_or_else(|| invalid("Missing Typography layers"))?
            {
                let Some(asset) = layer["assetId"].as_str().map(str::to_owned) else {
                    continue;
                };
                if layer.get("mediaId").is_some() {
                    return Err(invalid("Supply either mediaId or assetId"));
                }
                let kind = layer["kind"]
                    .as_str()
                    .ok_or_else(|| invalid("Missing portable layer kind"))?;
                let media_id =
                    self.stage_portable_overlay_media(kind, &asset, &config, project_dir, roots)?;
                let fields = layer
                    .as_object_mut()
                    .ok_or_else(|| invalid("Invalid Typography layer"))?;
                fields.remove("assetId");
                fields.insert("mediaId".into(), json!(media_id));
            }
        }
        self.native_overlay_add(&staged)
    }

    /// Create editable native overlay children and group them in one production
    /// transaction. A shared opacity envelope is applied to each child.
    fn native_overlay_add(&mut self, op: &Value) -> Result<Reply, ApiError> {
        if op.get("templateOverrides").is_some()
            || op.get("asTemplate").is_some()
            || op.get("linkTemplate").is_some()
            || op.get("expectedTemplateRevision").is_some()
        {
            return Err(invalid(
                "Resolve custom template parameters before native placement",
            ));
        }
        let hierarchy = portable_overlay_hierarchy(op)?;
        let parent_style = op
            .get("parentStyle")
            .map(portable_overlay_parent)
            .transpose()?;
        if parent_style.is_some()
            && !op["layers"]
                .as_array()
                .is_some_and(|layers| layers.len() >= 2)
        {
            return Err(invalid(
                "Portable compound appearance requires at least two explicit overlay layers",
            ));
        }
        let start = number(&op["start"], 0.0, 14400.0)?;
        let duration = number(&op["duration"], 0.034, 14400.0)?;
        let frame = 1.0 / self.timeline().video.rate();
        if duration < frame || start + duration > 14400.0 {
            return Err(invalid("Overlay exceeds timeline bounds"));
        }
        let fade_in = overlay_num(op, "fadeIn", 0.0, 10.0, 0.0)?;
        let fade_out = overlay_num(op, "fadeOut", 0.0, 10.0, 0.0)?;
        if fade_in + fade_out > duration - frame {
            return Err(invalid("Overlay fade intervals overlap"));
        }
        for fade in [fade_in, fade_out] {
            if fade > 0.0 && (fade < frame || fade / duration <= model::KEY_EPSILON) {
                return Err(invalid(
                    "Overlay fade too short for native frame/key resolution",
                ));
            }
        }
        if fade_in > 0.0
            && fade_out > 0.0
            && (duration - fade_in - fade_out) / duration <= model::KEY_EPSILON
        {
            return Err(invalid("Overlay hold too short for native key resolution"));
        }
        let mut layers = match (op["presetId"].as_str(), op["layers"].as_array()) {
            (Some(id), None) => {
                let video = &self.timeline().video;
                let aspect = if video.width > 0 && video.height > 0 {
                    f64::from(video.width) / f64::from(video.height)
                } else if id.starts_with("comparison-") {
                    return Err(invalid(
                        "Responsive comparison templates require valid project dimensions",
                    ));
                } else {
                    16.0 / 9.0
                };
                overlay_preset_layers_for_aspect(id, aspect)
                    .ok_or_else(|| invalid("Unknown overlay preset"))?
            }
            (None, Some(layers)) if (1..=24).contains(&layers.len()) => layers.clone(),
            _ => return Err(invalid("Supply exactly one preset or a custom layer list")),
        };
        let background = op["background"].as_str().unwrap_or("original");
        let link_slots = if op.get("templateLinkId").is_some() {
            Some(template_layer_slots(op, layers.len())?)
        } else {
            if op.get("templateLayerSlots").is_some() {
                return Err(invalid("Template slots require a master identity"));
            }
            None
        };
        if op.get("templateLinkId").is_some()
            && (background != "original" || layers.len() == 1 && layers[0]["kind"] != "text")
        {
            return Err(invalid(
                "Linked placement requires an intact saved composition or title",
            ));
        }
        if let Some(raw) = op.get("templateLinkBaseline") {
            if op["templateLinkId"].as_str().is_none()
                || !raw.as_array().is_some_and(|a| a.len() == layers.len())
            {
                return Err(invalid("Linked baseline must match saved layer slots"));
            }
        }
        if background != "blurred" && op.get("backgroundBlurRadius").is_some() {
            return Err(invalid("Blur radius requires blurred background"));
        }
        if background != "image" && op.get("backgroundGradient").is_some() {
            return Err(invalid("Gradient metadata requires an image background"));
        }
        match background {
            "blurred" => {
                if op.get("backgroundColor").is_some() || op.get("backgroundMediaId").is_some() {
                    return Err(invalid("Blur background accepts radius and opacity only"));
                }
                let radius = overlay_num(op, "backgroundBlurRadius", 1.0, 50.0, 20.0)?;
                let opacity = overlay_num(op, "backgroundOpacity", 0.0, 1.0, 1.0)?;
                layers.insert(0, json!({"kind":"blur","radius":radius,"opacity":opacity}));
            }
            "original" => {
                if op.get("backgroundColor").is_some()
                    || op.get("backgroundOpacity").is_some()
                    || op.get("backgroundMediaId").is_some()
                {
                    return Err(invalid(
                        "Original background accepts no background override",
                    ));
                }
            }
            "darkened" | "solid" => {
                if op.get("backgroundMediaId").is_some() {
                    return Err(invalid("Solid background does not use an image"));
                }
                let fill = op
                    .get("backgroundColor")
                    .map(overlay_hex)
                    .transpose()?
                    .unwrap_or_else(|| "#000000".into());
                let opacity = overlay_num(
                    op,
                    "backgroundOpacity",
                    0.0,
                    1.0,
                    if background == "darkened" { 0.55 } else { 1.0 },
                )?;
                layers.insert(
                    0,
                    json!({"kind":"shape","name":"Overlay background","shape":"square",
                    "width":1.0,"height":1.0,"fill":fill,"opacity":opacity}),
                );
            }
            "image" | "video" => {
                if op.get("backgroundColor").is_some() {
                    return Err(invalid("Media background does not accept a solid color"));
                }
                let id = op["backgroundMediaId"]
                    .as_str()
                    .ok_or_else(|| invalid("Choose imported background media"))?;
                let kind = if background == "video" {
                    model::MediaKind::Video
                } else {
                    model::MediaKind::Image
                };
                let media = self
                    .project()
                    .media_by_id(id)
                    .filter(|m| m.kind == kind && !m.placeholder)
                    .ok_or_else(|| {
                        refused("Background media is not imported or has the wrong type")
                    })?;
                let w = media
                    .width
                    .filter(|v| *v > 0)
                    .ok_or_else(|| invalid("Background image width unknown"))?;
                let h = media
                    .height
                    .filter(|v| *v > 0)
                    .ok_or_else(|| invalid("Background image height unknown"))?;
                let video = &self.timeline().video;
                if video.width == 0 || video.height == 0 {
                    return Err(invalid("Invalid project dimensions"));
                }
                let aspect = f64::from(w) / f64::from(h);
                let target = f64::from(video.width) / f64::from(video.height);
                let scale = (aspect / target).max(target / aspect);
                if scale > 8.0 {
                    return Err(invalid("Background image aspect is too extreme"));
                }
                let opacity = overlay_num(op, "backgroundOpacity", 0.0, 1.0, 1.0)?;
                let mut layer =
                    json!({"kind":background,"mediaId":id,"scale":scale,"opacity":opacity});
                if let Some(g) = op.get("backgroundGradient") {
                    layer["gradient"] = validate_overlay_gradient(g)?;
                }
                layers.insert(0, layer);
            }
            _ => return Err(invalid("Unknown overlay background")),
        }
        // Reserve an unobstructed compound anchor even when the authored
        // layers are staggered. The physical child spans remain unchanged.
        let mut earliest = f64::INFINITY;
        for layer in &layers {
            let first = overlay_num(layer, "startFraction", 0.0, 1.0, 0.0)?;
            let last = overlay_num(layer, "endFraction", 0.0, 1.0, 1.0)?;
            let at = if first != 0.0 || last != 1.0 {
                ((start + duration * first) / frame).round() * frame
            } else {
                start
            };
            earliest = earliest.min(at);
        }
        let compound_end = (start + duration).max(((start + duration) / frame).round() * frame);
        let mut ids = Vec::with_capacity(layers.len());
        for layer in &layers {
            let first = overlay_num(layer, "startFraction", 0.0, 1.0, 0.0)?;
            let last = overlay_num(layer, "endFraction", 0.0, 1.0, 1.0)?;
            if last <= first {
                return Err(invalid("Overlay layer end must follow its start"));
            }
            let staggered = first != 0.0 || last != 1.0;
            if staggered
                && (fade_in > 0.0
                    || fade_out > 0.0
                    || ["motionIn", "motionOut"]
                        .iter()
                        .any(|key| op[*key].as_str().is_some_and(|m| m != "none")))
            {
                return Err(invalid(
                    "Use authored layer keys for staggered overlays rather than shared fades or motion",
                ));
            }
            let (start, duration) = if staggered {
                let a = ((start + duration * first) / frame).round() * frame;
                let b = ((start + duration * last) / frame).round() * frame;
                if b - a < frame - 1e-6 {
                    return Err(invalid("Staggered overlay layer is shorter than one frame"));
                }
                (a, b - a)
            } else {
                (start, duration)
            };
            let anchor_reservation = if (start - earliest).abs() < 1e-6 {
                (compound_end - start).max(duration)
            } else {
                duration
            };
            let x = overlay_num(layer, "offsetX", -3.0, 3.0, 0.0)?;
            let y = overlay_num(layer, "offsetY", -3.0, 3.0, 0.0)?;
            let rotation = overlay_num(layer, "rotation", -180.0, 180.0, 0.0)?;
            let scale = overlay_num(layer, "scale", 0.05, 8.0, 1.0)?;
            let opacity = overlay_num(layer, "opacity", 0.0, 1.0, 1.0)?;
            let command = match layer["kind"].as_str() {
                Some("blur") => {
                    let _ = number(&layer["radius"], 1.0, 50.0)?;
                    if ids.len() != 0 {
                        return Err(invalid("Blur must be the bottommost overlay layer"));
                    }
                    let track_id =
                        Some(self.native_overlay_track(start, duration, anchor_reservation)?);
                    Command::AddLayerClip {
                        track_id,
                        start,
                        duration: Some(duration),
                        effect_id: "concat.gaussian-blur".into(),
                        name: "Overlay Background Blur".into(),
                    }
                }
                Some("video") => {
                    let resolved;
                    let (media_id, is_slot) = match (
                        layer["mediaId"].as_str(),
                        layer["assetId"].as_str(),
                        layer.get("slot"),
                    ) {
                        (Some(id), None, None) => (id.to_owned(), false),
                        (None, Some(asset), None) => {
                            let filename = video_asset_filename(asset)?;
                            let matches = self
                                .project()
                                .media
                                .iter()
                                .filter(|m| {
                                    let path = std::path::Path::new(&m.path);
                                    named_asset_matches(path, &filename)
                                })
                                .collect::<Vec<_>>();
                            if matches.len() != 1 {
                                return Err(refused(
                                    "Prepare and import the portable video before applying the preset",
                                ));
                            }
                            resolved = matches[0].id.clone();
                            (resolved.clone(), false)
                        }
                        (None, None, Some(_)) => (
                            self.native_overlay_slot_media(
                                layer,
                                model::MediaKind::Video,
                                start,
                                duration,
                                ids.len(),
                            )?,
                            true,
                        ),
                        _ => {
                            return Err(invalid(
                                "Supply exactly one video mediaId, assetId or slot",
                            ));
                        }
                    };
                    let media = self
                        .project()
                        .media_by_id(&media_id)
                        .filter(|m| m.kind == model::MediaKind::Video && m.placeholder == is_slot)
                        .ok_or_else(|| {
                            refused("Import the overlay video or provide a valid video slot")
                        })?;
                    if !media
                        .duration
                        .is_some_and(|d| d.is_finite() && d + 1e-6 >= duration)
                    {
                        return Err(refused(
                            "Overlay video must be at least as long as the overlay; looping is not automatic",
                        ));
                    }
                    let insertion_duration = media.duration.unwrap_or(duration);
                    let track_id = self.native_overlay_track(
                        start,
                        duration,
                        insertion_duration.max(anchor_reservation),
                    )?;
                    Command::AddClip {
                        media_id,
                        track_id,
                        start,
                        ripple: false,
                    }
                }
                Some("image") => {
                    let resolved;
                    let (media_id, is_slot) = match (
                        layer["mediaId"].as_str(),
                        layer["assetId"].as_str(),
                        layer.get("slot"),
                    ) {
                        (Some(id), None, None) => (id.to_owned(), false),
                        (None, Some(asset), None) => {
                            if !concat_project::overlay_assets::valid_asset_id(asset) {
                                return Err(invalid("Unknown overlay asset ID"));
                            }
                            let filename = format!("{asset}.png");
                            let matches = self
                                .project()
                                .media
                                .iter()
                                .filter(|m| {
                                    let path = std::path::Path::new(&m.path);
                                    named_asset_matches(path, &filename)
                                })
                                .collect::<Vec<_>>();
                            if matches.len() != 1 {
                                return Err(refused(
                                    "Prepare and import the portable PNG asset before applying this recipe",
                                ));
                            }
                            resolved = matches[0].id.clone();
                            (resolved.clone(), false)
                        }
                        (None, None, Some(_)) => (
                            self.native_overlay_slot_media(
                                layer,
                                model::MediaKind::Image,
                                start,
                                duration,
                                ids.len(),
                            )?,
                            true,
                        ),
                        _ => {
                            return Err(invalid(
                                "Supply exactly one image mediaId, assetId or slot",
                            ));
                        }
                    };
                    let media = self
                        .project()
                        .media_by_id(&media_id)
                        .filter(|m| {
                            m.kind == model::MediaKind::Image
                                && m.placeholder == is_slot
                                && (is_slot
                                    || std::path::Path::new(&m.path)
                                        .extension()
                                        .and_then(|v| v.to_str())
                                        .is_some_and(|v| v.eq_ignore_ascii_case("png")))
                        })
                        .ok_or_else(|| {
                            refused("Import the transparent PNG or provide a valid image slot")
                        })?;
                    let media_id = media.id.clone();
                    // The shared AddClip command initially places stills for five seconds.
                    let track_id = self.native_overlay_track(
                        start,
                        duration,
                        5.0_f64.max(anchor_reservation),
                    )?;
                    Command::AddClip {
                        media_id,
                        track_id,
                        start,
                        ripple: false,
                    }
                }
                Some("shape") => {
                    let kind = layer["shape"]
                        .as_str()
                        .and_then(model::ShapeKind::parse)
                        .ok_or_else(|| invalid("Unknown overlay shape"))?;
                    let optional_hex = |v: &Value| {
                        if v.as_str() == Some("") {
                            Ok(String::new())
                        } else {
                            overlay_hex(v)
                        }
                    };
                    let style = model::ShapeStyle {
                        kind,
                        size: overlay_num(layer, "size", 0.01, 2.0, 0.35)?,
                        width: number(&layer["width"], 0.0, 2.0)?,
                        height: number(&layer["height"], 0.0, 2.0)?,
                        fill: optional_hex(&layer["fill"])?,
                        stroke: layer
                            .get("stroke")
                            .map(optional_hex)
                            .transpose()?
                            .unwrap_or_default(),
                        stroke_width: overlay_num(layer, "strokeWidth", 0.0, 0.5, 0.0)?,
                        corner_radius: overlay_num(layer, "cornerRadius", 0.0, 0.5, 0.0)?,
                        ..Default::default()
                    };
                    let name = layer["name"]
                        .as_str()
                        .filter(|s| !s.trim().is_empty() && s.chars().count() <= 128)
                        .ok_or_else(|| invalid("Invalid overlay shape name"))?;
                    let track_id =
                        Some(self.native_overlay_track(start, duration, anchor_reservation)?);
                    Command::AddShapeClip {
                        track_id,
                        above: true,
                        start,
                        duration: Some(duration),
                        style: Some(style),
                        name: name.into(),
                    }
                }
                Some("text") => {
                    let content = layer["content"]
                        .as_str()
                        .filter(|s| !s.trim().is_empty() && s.chars().count() <= 2048)
                        .ok_or_else(|| invalid("Invalid overlay text"))?;
                    let mut style = TextStyle::default();
                    style.content = content.into();
                    style.shadow = false;
                    style.font_size = overlay_num(layer, "fontSize", 0.01, 1.0, 0.05)?;
                    let mut patch =
                        json!({"fontSize":style.font_size,"content":content,"shadow":false});
                    for key in [
                        "fontFamily",
                        "fontWeight",
                        "color",
                        "background",
                        "maxWidth",
                        "maxHeight",
                        "italic",
                        "align",
                        "strokeWidth",
                        "strokeColor",
                        "shadow",
                        "backgroundFit",
                        "backgroundRadius",
                        "backgroundPaddingX",
                        "backgroundPaddingY",
                        "lineHeight",
                        "tracking",
                        "wordSpacing",
                        "maxLines",
                        "decoration",
                        "backdrop",
                    ] {
                        if let Some(value) = layer.get(key) {
                            patch[key] = value.clone();
                        }
                    }
                    if let Some(value) = layer.get("textOpacity") {
                        patch["opacity"] = value.clone();
                    }
                    let style = title_style(&style, &patch)?;
                    let track_id =
                        Some(self.native_overlay_track(start, duration, anchor_reservation)?);
                    Command::AddTextClip {
                        track_id,
                        above: true,
                        start,
                        duration: Some(duration),
                        style: Some(style),
                        offset_y: None,
                    }
                }
                _ => return Err(invalid("Unsupported overlay layer")),
            };
            let id = self
                .apply_result(command)
                .map_err(ApiError::failed)?
                .created_id
                .ok_or_else(|| refused("Overlay layer creation returned no clip ID"))?;
            if matches!(layer["kind"].as_str(), Some("image" | "video")) {
                let actual = self
                    .clip(&id)
                    .ok_or_else(|| refused("Overlay media missing"))?
                    .duration;
                if (actual - duration).abs() > 1e-6 {
                    self.apply_result(Command::TrimClip {
                        clip_id: id.clone(),
                        edge: TrimEdge::End,
                        delta: duration - actual,
                        ripple: false,
                    })
                    .map_err(ApiError::failed)?;
                }
            }
            let c = self
                .clip(&id)
                .ok_or_else(|| refused("Overlay child missing"))?;
            if (c.start - start).abs() > 1e-6
                || (c.duration - duration).abs() > 1e-6
                || !self
                    .timeline()
                    .tracks
                    .iter()
                    .any(|t| t.id == c.track_id && t.visible && !self.locked(&t.id))
            {
                return Err(refused(
                    "Overlay child placement was not exact and editable",
                ));
            }
            let is_blur = layer["kind"] == "blur";
            let mut commands = Vec::new();
            let mut patch = ClipPatch {
                opacity: Some(opacity),
                overlay_member: Some(true),
                typography_instance: (op["typographyInstance"] == true).then_some(true),
                ..Default::default()
            };
            if layer["kind"] == "video" {
                patch.muted = Some(true);
            }
            if matches!(layer["kind"].as_str(), Some("image" | "video")) {
                patch.flip_h = layer["flipH"].as_bool();
                patch.flip_v = layer["flipV"].as_bool();
                patch.blend = layer["blend"].as_str().map(str::to_owned);
                if let Some(v) = layer.get("crop") {
                    let crop: model::Crop = serde_json::from_value(v.clone())
                        .map_err(|e| invalid(&format!("Invalid overlay crop: {e}")))?;
                    if crop.tidy() != crop {
                        return Err(invalid("Overlay crop exceeds native bounds"));
                    }
                    patch.crop = Some(Some(crop));
                }
                if let Some(v) = layer.get("mask") {
                    let mask: model::ClipMask = serde_json::from_value(v.clone())
                        .map_err(|e| invalid(&format!("Invalid overlay mask: {e}")))?;
                    if mask.tidy() != mask {
                        return Err(invalid("Overlay mask exceeds native bounds"));
                    }
                    patch.mask = Some(Some(mask));
                }
                if let Some(v) = layer.get("videoEffects") {
                    patch.video_effects = Some(overlay_media_effects(v)?);
                }
            }
            if let Some(g) = layer.get("gradient") {
                if layer["kind"] != "image" {
                    return Err(invalid("Only an image layer can carry gradient metadata"));
                }
                patch.overlay_gradient = Some(validate_overlay_gradient(g)?);
            }
            if is_blur {
                let mut effect = AppliedFilter::new("concat.gaussian-blur");
                effect
                    .params
                    .insert("radius".into(), number(&layer["radius"], 1.0, 50.0)?);
                patch.video_effects = Some(vec![effect]);
            } else {
                commands.push(Command::SetClipTransform {
                    clip_id: id.clone(),
                    scale: Some(scale),
                    offset_x: Some(x),
                    offset_y: Some(y),
                    rotation: Some(rotation),
                    stretch_x: layer
                        .get("stretchX")
                        .map(|v| number(v, model::ranges::MIN_STRETCH, model::ranges::MAX_STRETCH))
                        .transpose()?,
                    stretch_y: layer
                        .get("stretchY")
                        .map(|v| number(v, model::ranges::MIN_STRETCH, model::ranges::MAX_STRETCH))
                        .transpose()?,
                });
            }
            commands.push(Command::UpdateClip {
                clip_id: id.clone(),
                patch,
            });
            let motion = if is_blur {
                Vec::new()
            } else {
                overlay_motion_keys(op, duration, frame, x, y, scale)?
            };
            if let Some(keys) = layer["keys"].as_array() {
                if is_blur && keys.iter().any(|k| k["property"] != "opacity") {
                    return Err(invalid("Blur background supports opacity keys only"));
                }
                if !motion.is_empty()
                    && keys.iter().any(|k| {
                        matches!(
                            k["property"].as_str(),
                            Some("offsetX" | "offsetY" | "scale")
                        )
                    })
                {
                    return Err(invalid(
                        "Shared motion cannot overwrite authored spatial keys",
                    ));
                }
                if keys.iter().any(|k| k["property"] == "opacity")
                    && (fade_in > 0.0 || fade_out > 0.0)
                {
                    return Err(invalid(
                        "Custom opacity keys cannot be combined with a global fade",
                    ));
                }
                let mut regular = Vec::new();
                for key in keys {
                    let property = key["property"]
                        .as_str()
                        .and_then(KeyProperty::from_name)
                        .ok_or_else(|| invalid("Unknown overlay key property"))?;
                    if KeyProperty::MASK.contains(&property) {
                        if !matches!(layer["kind"].as_str(), Some("image" | "video")) {
                            return Err(invalid("Mask keys require a media overlay"));
                        }
                        let value = key["value"]
                            .as_f64()
                            .filter(|v| v.is_finite())
                            .ok_or_else(|| invalid("Invalid overlay mask key"))?;
                        if model::ClipMask::clamp(property, value) != value {
                            return Err(invalid("Overlay mask key exceeds native bounds"));
                        }
                        let mut raw = key.clone();
                        raw["op"] = json!("setClipKey");
                        raw["clipId"] = json!(id);
                        commands.push(
                            serde_json::from_value(raw)
                                .map_err(|e| invalid(&format!("Invalid overlay mask key: {e}")))?,
                        );
                    } else {
                        regular.push(key.clone());
                    }
                }
                commands.extend(title_commands(&id, &json!({"keys":regular}))?);
            }
            if !motion.is_empty() {
                commands.extend(title_commands(&id, &json!({"keys":motion}))?);
            }
            if fade_in > 0.0 || fade_out > 0.0 {
                let mut keys = vec![];
                if fade_in > 0.0 {
                    keys.push(json!({"property":"opacity","at":0.0,"value":0.0}));
                    keys.push(json!({"property":"opacity","at":fade_in/duration,"value":opacity}));
                }
                if fade_out > 0.0 {
                    keys.push(
                        json!({"property":"opacity","at":1.0-fade_out/duration,"value":opacity}),
                    );
                    keys.push(json!({"property":"opacity","at":1.0,"value":0.0}));
                }
                commands.extend(title_commands(&id, &json!({"keys":keys}))?);
            }
            self.apply_result(Command::Batch { commands })
                .map_err(ApiError::failed)?;
            if let Some(master) = op["templateLinkId"].as_str() {
                let c = self
                    .clip(&id)
                    .ok_or_else(|| refused("Linked child missing"))?;
                let baseline = if is_title(c) {
                    let raw = serde_json::to_value(c.text.as_ref().expect("title"))
                        .map_err(|e| ApiError::failed(e.to_string()))?;
                    let mut map = serde_json::Map::new();
                    for key in [
                        "fontFamily",
                        "fontSize",
                        "fontWeight",
                        "italic",
                        "color",
                        "align",
                        "strokeWidth",
                        "strokeColor",
                        "shadow",
                        "background",
                        "backgroundFit",
                        "backgroundRadius",
                        "backgroundPaddingX",
                        "backgroundPaddingY",
                        "lineHeight",
                        "tracking",
                        "wordSpacing",
                        "maxLines",
                        "maxWidth",
                        "maxHeight",
                        "decoration",
                        "backdrop",
                        "opacity",
                    ] {
                        map.insert(key.into(), raw.get(key).cloned().unwrap_or(Value::Null));
                    }
                    Some(Value::Object(map))
                } else {
                    c.shape
                        .as_ref()
                        .map(|shape| json!({"fill":shape.fill,"stroke":shape.stroke}))
                };
                if let Some(mut baseline) = baseline {
                    if let Some(paint) = op["templateLinkBaseline"]
                        .get(ids.len())
                        .and_then(Value::as_object)
                    {
                        for (key, value) in paint {
                            if baseline.get(key).is_some() {
                                baseline[key] = value.clone();
                            }
                        }
                    }
                    self.apply_result(Command::UpdateClip{clip_id:id.clone(),patch:ClipPatch{typography_link:Some(json!({"id":master,"slot":link_slots.as_ref().ok_or_else(||invalid("Missing template slots"))?[ids.len()],"baseline":baseline})),..Default::default()}}).map_err(ApiError::failed)?;
                }
            }
            ids.push(id);
        }
        if !hierarchy.is_empty() {
            let mut restored = Vec::new();
            for node in hierarchy {
                let members = node
                    .layers
                    .iter()
                    .map(|i| ids[*i].clone())
                    .collect::<Vec<_>>();
                let locked_tracks = self
                    .timeline()
                    .tracks
                    .iter()
                    .filter(|t| !t.visible || self.locked(&t.id))
                    .map(|t| t.id.clone())
                    .collect::<Vec<_>>();
                self.apply_result(Command::SetClipGroup {
                    clip_ids: members.clone(),
                    locked_tracks: locked_tracks.clone(),
                    grouped: true,
                })
                .map_err(ApiError::failed)?;
                let group_id = self
                    .clip(&members[0])
                    .and_then(concat_project::drag_edit::group_of)
                    .ok_or_else(|| refused("Portable group was not created"))?
                    .to_owned();
                let nodes = concat_project::compound::nodes(self.timeline())
                    .map_err(|e| refused(&e.to_string()))?;
                if nodes.get(&group_id).is_none_or(|g| {
                    g.member_ids.len() != members.len()
                        || members.iter().any(|id| !g.member_ids.contains(id))
                }) {
                    return Err(refused("Portable compound membership mismatch"));
                }
                if let Some(style) = node.style {
                    self.apply_result(Command::SetCompoundStyle {
                        group_id: group_id.clone(),
                        style: Some(style),
                        locked_tracks,
                    })
                    .map_err(ApiError::failed)?;
                }
                restored.push((group_id, node.collapsed));
            }
            for (group_id, collapsed) in restored {
                if collapsed {
                    let locked_tracks = self
                        .timeline()
                        .tracks
                        .iter()
                        .filter(|t| !t.visible || self.locked(&t.id))
                        .map(|t| t.id.clone())
                        .collect();
                    self.apply_result(Command::SetNestedClipGroupCollapsed {
                        group_id,
                        locked_tracks,
                        collapsed: true,
                    })
                    .map_err(ApiError::failed)?;
                }
            }
        } else if ids.len() > 1 {
            let locked_tracks = self
                .timeline()
                .tracks
                .iter()
                .filter(|t| !t.visible || self.locked(&t.id))
                .map(|t| t.id.clone())
                .collect();
            self.apply_result(Command::SetClipGroup {
                clip_ids: ids.clone(),
                locked_tracks,
                grouped: true,
            })
            .map_err(ApiError::failed)?;
        }
        let group = ids
            .first()
            .and_then(|id| self.clip(id))
            .and_then(concat_project::drag_edit::group_of)
            .map(str::to_owned);
        if ids.len() > 1
            && (group.is_none()
                || ids.iter().any(|id| {
                    self.clip(id).and_then(concat_project::drag_edit::group_of) != group.as_deref()
                }))
        {
            return Err(refused("Overlay group was not formed"));
        }
        if let Some(style) = parent_style {
            let group_id = group
                .clone()
                .ok_or_else(|| refused("Portable compound parent was not formed"))?;
            let locked_tracks = self
                .timeline()
                .tracks
                .iter()
                .filter(|t| !t.visible || self.locked(&t.id))
                .map(|t| t.id.clone())
                .collect();
            self.apply_result(Command::SetCompoundStyle {
                group_id,
                style: Some(style),
                locked_tracks,
            })
            .map_err(ApiError::failed)?;
        }
        // All multi-layer overlay presets enter the timeline as one compact
        // compound. Keep the authored nested groups and their collapse flags;
        // only the newly inserted outer composition is collapsed by default.
        if let Some(group_id) = group.as_ref().filter(|_| ids.len() > 1) {
            if !ids.iter().all(|id| {
                self.clip(id)
                    .is_some_and(|c| concat_project::drag_edit::is_group_collapsed(c, group_id))
            }) {
                let locked_tracks = self
                    .timeline()
                    .tracks
                    .iter()
                    .filter(|t| !t.visible || self.locked(&t.id))
                    .map(|t| t.id.clone())
                    .collect();
                self.apply_result(Command::SetNestedClipGroupCollapsed {
                    group_id: group_id.clone(),
                    locked_tracks,
                    collapsed: true,
                })
                .map_err(ApiError::failed)?;
            }
        }
        // Once placement is complete, compact legacy orphan lanes as well.
        // No occupied lane or protected metadata may be removed; this is
        // inside the same GUI/headless transaction and candidate revision.
        let locked = self
            .timeline()
            .tracks
            .iter()
            .filter(|track| self.locked(&track.id))
            .map(|track| track.id.clone())
            .collect::<Vec<_>>();
        let empty = self.timeline().disposable_empty_tracks(&locked);
        let mut removed = Vec::new();
        for track_id in empty {
            if self.timeline().tracks.len() <= 1 {
                break;
            }
            if !self
                .timeline()
                .disposable_empty_tracks(&locked)
                .contains(&track_id)
            {
                continue;
            }
            self.apply_result(Command::RemoveTrack {
                track_id: track_id.clone(),
            })
            .map_err(ApiError::failed)?;
            if self.timeline().track(&track_id).is_none() {
                removed.push(track_id);
            }
        }
        Ok(Reply::Document(
            json!({"productionReport":{"requested":ids.len(),"changed":ids.len(),
            "createdClipIds":ids,"groupId":group,"start":start,"duration":duration,
            "removedEmptyTrackIds":removed}}),
        ))
    }

    /// Edit the complete explicitly named native overlay group. A group
    /// transform uses the frame center as pivot, with pixel-correct aspect
    /// compensation. Individual layer opacity multiplies existing fade keys.
    fn native_overlay_group(&mut self, op: &Value) -> Result<Reply, ApiError> {
        let group = op["groupId"]
            .as_str()
            .filter(|s| !s.is_empty() && s.chars().count() <= 128)
            .ok_or_else(|| invalid("Supply an exact overlay group ID"))?;
        let mode = op["mode"]
            .as_str()
            .ok_or_else(|| invalid("Missing overlay group mode"))?;
        if mode == "parameters" {
            if [
                "offsetX",
                "offsetY",
                "scaleFactor",
                "rotation",
                "opacityFactor",
            ]
            .iter()
            .any(|k| op.get(*k).is_some())
            {
                return Err(invalid("Parameter edits do not accept group transforms"));
            }
            let rows = op["parameters"]
                .as_array()
                .filter(|v| (1..=96).contains(&v.len()))
                .ok_or_else(|| invalid("Supply template parameters"))?;
            let mut edits =
                std::collections::BTreeMap::<String, serde_json::Map<String, Value>>::new();
            for row in rows {
                let id = row["clipId"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| invalid("Missing template child ID"))?;
                let field = row["field"]
                    .as_str()
                    .ok_or_else(|| invalid("Missing parameter field"))?;
                let value = row["value"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty() && s.chars().count() <= 2048)
                    .ok_or_else(|| invalid("Invalid parameter value"))?;
                if edits
                    .entry(id.to_owned())
                    .or_default()
                    .insert(field.to_owned(), json!(value))
                    .is_some()
                {
                    return Err(invalid("Duplicate parameter edit"));
                }
            }
            let locked_tracks = self
                .timeline()
                .tracks
                .iter()
                .filter(|t| !t.visible || self.locked(&t.id))
                .map(|t| t.id.clone())
                .collect::<Vec<_>>();
            let ids = edits.keys().cloned().collect::<Vec<_>>();
            let sync_only = edits
                .values()
                .all(|fields| fields.len() == 1 && fields.contains_key("typographySync"));
            let standalone = edits.len() == 1
                && edits.contains_key(group)
                && self.clip(group).is_some_and(|c| {
                    (is_title(c)
                        || sync_only
                            && c.kind == ClipKind::Shape
                            && c.extra.contains_key("concatTypographyLink"))
                        && concat_project::drag_edit::group_of(c).is_none()
                });
            let mut commands = Vec::new();
            let mut slot_fills = Vec::new();
            for (id, mut fields) in edits {
                let typography_only = fields.keys().all(|k| {
                    matches!(
                        k.as_str(),
                        "textStyle" | "motionStyle" | "typographyLink" | "typographySync"
                    )
                });
                let c = self
                    .clip(&id)
                    .filter(|c| {
                        ((!standalone && concat_project::compound::contains(c, group))
                            || (standalone && id == group && typography_only))
                            && (c.extra.get("concatOverlayMember").and_then(Value::as_bool)
                                == Some(true)
                                || typography_only && is_title(c))
                            && !locked_tracks.contains(&c.track_id)
                            && !c.extra.contains_key("canvasOwner")
                    })
                    .ok_or_else(|| {
                        refused("Target is outside editable typography or overlay scope")
                    })?;
                if fields.contains_key("typographyLink") || fields.contains_key("typographySync") {
                    if fields.len() != 1 || !(is_title(c) || c.kind == ClipKind::Shape) {
                        return Err(refused(
                            "Typography links require a single text or shape operation",
                        ));
                    }
                    let current = if is_title(c) {
                        let raw = serde_json::to_value(
                            c.text
                                .as_ref()
                                .ok_or_else(|| invalid("Missing title style"))?,
                        )
                        .map_err(|e| ApiError::failed(e.to_string()))?;
                        let mut style = serde_json::Map::new();
                        for key in [
                            "fontFamily",
                            "fontSize",
                            "fontWeight",
                            "italic",
                            "color",
                            "align",
                            "strokeWidth",
                            "strokeColor",
                            "shadow",
                            "background",
                            "backgroundFit",
                            "backgroundRadius",
                            "backgroundPaddingX",
                            "backgroundPaddingY",
                            "lineHeight",
                            "tracking",
                            "wordSpacing",
                            "maxLines",
                            "maxWidth",
                            "maxHeight",
                            "decoration",
                            "backdrop",
                            "opacity",
                        ] {
                            style.insert(key.into(), raw.get(key).cloned().unwrap_or(Value::Null));
                        }
                        style
                    } else {
                        let shape = c
                            .shape
                            .as_ref()
                            .ok_or_else(|| invalid("Missing shape style"))?;
                        json!({"fill":shape.fill,"stroke":shape.stroke})
                            .as_object()
                            .expect("shape paint object")
                            .clone()
                    };
                    let existing = c.extra.get("concatTypographyLink");
                    if let Some(raw) = fields.get("typographyLink") {
                        let v: Value = serde_json::from_str(
                            raw.as_str().ok_or_else(|| invalid("Expected link JSON"))?,
                        )
                        .map_err(|_| invalid("Invalid link JSON"))?;
                        let link = if v.is_null() {
                            Value::Null
                        } else {
                            if !v.as_object().is_some_and(|m| m.len() == 2)
                                || !v["id"]
                                    .as_str()
                                    .is_some_and(|x| !x.is_empty() && x.len() <= 128)
                                || !v["slot"].as_u64().is_some_and(|x| x < 24)
                            {
                                return Err(invalid("Invalid template identity"));
                            }
                            if existing
                                .is_some_and(|old| old["id"] == v["id"] && old["slot"] == v["slot"])
                            {
                                continue;
                            }
                            json!({"id":v["id"],"slot":v["slot"],"baseline":current})
                        };
                        commands.push(Command::UpdateClip {
                            clip_id: id,
                            patch: ClipPatch {
                                typography_link: Some(link),
                                ..Default::default()
                            },
                        });
                    } else {
                        let raw = fields["typographySync"]
                            .as_str()
                            .ok_or_else(|| invalid("Expected sync JSON"))?;
                        let v: Value =
                            serde_json::from_str(raw).map_err(|_| invalid("Invalid sync JSON"))?;
                        let old =
                            existing.ok_or_else(|| refused("Typography instance is not linked"))?;
                        if v["id"] != old["id"] || v["slot"] != old["slot"] {
                            return Err(refused("Typography identity or slot mismatch"));
                        }
                        let mut baseline = old["baseline"]
                            .as_object()
                            .cloned()
                            .ok_or_else(|| invalid("Missing link baseline"))?;
                        let desired = v["style"]
                            .as_object()
                            .filter(|m| !m.is_empty())
                            .ok_or_else(|| invalid("Missing master style"))?;
                        let mut changes = serde_json::Map::new();
                        for (key, value) in desired {
                            if !current.contains_key(key) {
                                return Err(invalid("Unsupported linked style field"));
                            }
                            if current.get(key) == baseline.get(key) {
                                changes.insert(key.clone(), value.clone());
                            }
                        }
                        if changes.is_empty() {
                            continue;
                        }
                        let mut patch = ClipPatch::default();
                        if is_title(c) {
                            let style = title_style(
                                c.text.as_ref().expect("title"),
                                &Value::Object(changes.clone()),
                            )?;
                            let actual = serde_json::to_value(&style)
                                .map_err(|e| ApiError::failed(e.to_string()))?;
                            for key in changes.keys() {
                                baseline.insert(
                                    key.clone(),
                                    actual.get(key).cloned().unwrap_or(Value::Null),
                                );
                            }
                            patch.text = Some(Some(style));
                        } else {
                            for (key, value) in &changes {
                                let paint = value
                                    .as_str()
                                    .ok_or_else(|| invalid("Expected shape color"))?;
                                if !paint.is_empty() {
                                    overlay_hex(value)?;
                                }
                                if key == "fill" {
                                    patch.shape_fill = Some(paint.to_owned());
                                } else {
                                    patch.shape_stroke = Some(paint.to_owned());
                                }
                                baseline.insert(key.clone(), value.clone());
                            }
                        }
                        patch.typography_link =
                            Some(json!({"id":old["id"],"slot":old["slot"],"baseline":baseline}));
                        commands.push(Command::UpdateClip { clip_id: id, patch });
                    }
                    continue;
                }
                let parse_layout = |fields: &mut serde_json::Map<String, Value>,
                                    key: &str,
                                    minimum: f64,
                                    maximum: f64|
                 -> Result<Option<f64>, ApiError> {
                    fields
                        .remove(key)
                        .map(|raw| {
                            let value = raw
                                .as_str()
                                .and_then(|value| value.parse::<f64>().ok())
                                .filter(|value| {
                                    value.is_finite() && (minimum..=maximum).contains(value)
                                })
                                .ok_or_else(|| invalid(&format!("Invalid {key} layout value")));
                            value
                        })
                        .transpose()
                };
                let scale = parse_layout(&mut fields, "scale", 0.05, 8.0)?;
                let offset_x = parse_layout(&mut fields, "offsetX", -3.0, 3.0)?;
                let offset_y = parse_layout(&mut fields, "offsetY", -3.0, 3.0)?;
                let rotation = parse_layout(&mut fields, "rotation", -180.0, 180.0)?;
                if scale.is_some() || offset_x.is_some() || offset_y.is_some() || rotation.is_some()
                {
                    commands.push(Command::SetClipTransform {
                        clip_id: id.clone(),
                        scale,
                        offset_x,
                        offset_y,
                        rotation,
                        stretch_x: None,
                        stretch_y: None,
                    });
                }
                if let Some(raw) = fields.remove("motionStyle") {
                    if !(is_title(c) || c.kind == ClipKind::Shape) {
                        return Err(refused(
                            "Typography motion targets text or shape layers only",
                        ));
                    }
                    if !c.keys.is_empty()
                        || c.extra.keys().any(|k| {
                            let k = k.to_ascii_lowercase();
                            k.contains("keyframe")
                                || k.contains("motion")
                                || k.contains("animation")
                        })
                    {
                        return Err(refused(
                            "Existing authored motion is protected; clear it explicitly before applying template motion",
                        ));
                    }
                    let v: Value = serde_json::from_str(
                        raw.as_str()
                            .ok_or_else(|| invalid("Expected motionStyle JSON"))?,
                    )
                    .map_err(|_| invalid("Invalid motionStyle JSON"))?;
                    let map = v
                        .as_object()
                        .filter(|m| !m.is_empty())
                        .ok_or_else(|| invalid("Expected motion object"))?;
                    if map.keys().any(|k| {
                        !matches!(
                            k.as_str(),
                            "scale" | "offsetX" | "offsetY" | "rotation" | "opacity" | "keys"
                        )
                    }) {
                        return Err(invalid("Unknown typography motion field"));
                    }
                    let scalar =
                        |k: &str, lo: f64, hi: f64| v.get(k).map(|a| number(a, lo, hi)).transpose();
                    let scale = scalar("scale", 0.05, 8.0)?;
                    let x = scalar("offsetX", -3.0, 3.0)?;
                    let y = scalar("offsetY", -3.0, 3.0)?;
                    let rotation = scalar("rotation", -180.0, 180.0)?;
                    let opacity = scalar("opacity", 0.0, 1.0)?;
                    if scale.is_some() || x.is_some() || y.is_some() || rotation.is_some() {
                        commands.push(Command::SetClipTransform {
                            clip_id: id.clone(),
                            scale,
                            offset_x: x,
                            offset_y: y,
                            rotation,
                            stretch_x: None,
                            stretch_y: None,
                        });
                    }
                    if let Some(opacity) = opacity {
                        commands.push(Command::UpdateClip {
                            clip_id: id.clone(),
                            patch: ClipPatch {
                                opacity: Some(opacity),
                                ..Default::default()
                            },
                        });
                    }
                    if let Some(keys) = v.get("keys") {
                        let keys = keys
                            .as_array()
                            .filter(|a| a.len() <= 128)
                            .ok_or_else(|| invalid("Expected up to 128 motion keys"))?;
                        for key in keys {
                            number(&key["at"], 0.0, 1.0)?;
                            if let Some(ease) = key.get("ease") {
                                if ease.as_array().is_none_or(|a| a.len() != 4) {
                                    return Err(invalid("Invalid motion easing"));
                                }
                            }
                        }
                        commands.extend(title_commands(&id, &json!({"keys":keys}))?);
                    }
                }
                if fields.is_empty() {
                    continue;
                }
                if is_title(c) {
                    if fields.keys().any(|k| {
                        !matches!(
                            k.as_str(),
                            "content" | "color" | "background" | "strokeColor" | "textStyle"
                        )
                    }) {
                        return Err(invalid("Invalid text parameter"));
                    }
                    let patch = if let Some(raw) = fields.get("textStyle") {
                        if fields.len() != 1 {
                            return Err(invalid("Use a separate textStyle parameter"));
                        }
                        let value: Value = serde_json::from_str(
                            raw.as_str()
                                .ok_or_else(|| invalid("Expected textStyle JSON"))?,
                        )
                        .map_err(|_| invalid("Invalid textStyle JSON"))?;
                        let map = value
                            .as_object()
                            .filter(|m| !m.is_empty())
                            .ok_or_else(|| invalid("Expected non-empty style object"))?;
                        if map.keys().any(|k| {
                            !matches!(
                                k.as_str(),
                                "fontFamily"
                                    | "fontSize"
                                    | "fontWeight"
                                    | "italic"
                                    | "color"
                                    | "align"
                                    | "strokeWidth"
                                    | "strokeColor"
                                    | "shadow"
                                    | "background"
                                    | "backgroundFit"
                                    | "backgroundRadius"
                                    | "backgroundPaddingX"
                                    | "backgroundPaddingY"
                                    | "lineHeight"
                                    | "tracking"
                                    | "wordSpacing"
                                    | "maxLines"
                                    | "decoration"
                                    | "backdrop"
                                    | "opacity"
                            )
                        }) {
                            return Err(invalid(
                                "Style-only edits cannot replace content or timing",
                            ));
                        }
                        value
                    } else {
                        Value::Object(fields)
                    };
                    let text = title_style(
                        c.text
                            .as_ref()
                            .ok_or_else(|| invalid("Missing title style"))?,
                        &patch,
                    )?;
                    commands.push(Command::UpdateClip {
                        clip_id: id,
                        patch: ClipPatch {
                            text: Some(Some(text)),
                            ..Default::default()
                        },
                    });
                } else if c.kind == ClipKind::Shape {
                    if fields
                        .keys()
                        .any(|k| !matches!(k.as_str(), "fill" | "stroke"))
                    {
                        return Err(invalid("Shape parameters accept fill or stroke"));
                    }
                    let paint = |value: &Value| {
                        if value.as_str() == Some("") {
                            Ok(String::new())
                        } else {
                            overlay_hex(value)
                        }
                    };
                    let fill = fields.get("fill").map(paint).transpose()?;
                    let stroke = fields.get("stroke").map(paint).transpose()?;
                    commands.push(Command::UpdateClip {
                        clip_id: id,
                        patch: ClipPatch {
                            shape_fill: fill,
                            shape_stroke: stroke,
                            ..Default::default()
                        },
                    });
                } else if c.kind == ClipKind::Layer {
                    if fields.len() != 1
                        || !fields.contains_key("blurRadius")
                        || c.video_effects.len() != 1
                        || c.video_effects[0].id != "concat.gaussian-blur"
                        || !c.video_effects[0].keys.is_empty()
                    {
                        return Err(refused("Expected a static native blur background"));
                    }
                    let radius = fields["blurRadius"]
                        .as_str()
                        .and_then(|s| s.parse::<f64>().ok())
                        .filter(|n| n.is_finite() && (1.0..=50.0).contains(n))
                        .ok_or_else(|| invalid("Blur radius must be 1–50 pixels"))?;
                    let mut effects = c.video_effects.clone();
                    effects[0].params.insert("radius".into(), radius);
                    commands.push(Command::UpdateClip {
                        clip_id: id,
                        patch: ClipPatch {
                            video_effects: Some(effects),
                            ..Default::default()
                        },
                    });
                } else if matches!(c.kind, ClipKind::Image | ClipKind::Video) {
                    if fields.len() != 1 || !fields.contains_key("mediaId") {
                        return Err(invalid("Media children accept only mediaId"));
                    }
                    if c.extra.contains_key("concatOverlayGradient") {
                        return Err(refused(
                            "Use overlay_gradient_edit for an authored gradient layer",
                        ));
                    }
                    let media_id = fields["mediaId"]
                        .as_str()
                        .filter(|s| s.len() <= 128)
                        .ok_or_else(|| invalid("Invalid media ID"))?;
                    let media = self
                        .project()
                        .media_by_id(media_id)
                        .filter(|m| {
                            !m.placeholder
                                && matches!(
                                    m.kind,
                                    model::MediaKind::Image | model::MediaKind::Video
                                )
                        })
                        .ok_or_else(|| refused("Choose imported image or video"))?;
                    if !matches!(
                        (c.kind, media.kind),
                        (ClipKind::Image, model::MediaKind::Image)
                            | (ClipKind::Video, model::MediaKind::Video)
                    ) {
                        return Err(refused("Replacement must retain the original media kind"));
                    }
                    if media.kind == model::MediaKind::Image
                        && !std::path::Path::new(&media.path)
                            .extension()
                            .and_then(|v| v.to_str())
                            .is_some_and(|v| v.eq_ignore_ascii_case("png"))
                    {
                        return Err(refused("Use PNG images for portable templates"));
                    }
                    if c.media_id == media_id {
                        continue;
                    }
                    let slot = self
                        .project()
                        .media_by_id(&c.media_id)
                        .filter(|item| item.placeholder)
                        .cloned();
                    if let Some(slot) = slot {
                        if slot.kind != media.kind {
                            return Err(refused("Replacement must retain the media slot kind"));
                        }
                        let references = self
                            .project()
                            .timelines
                            .iter()
                            .flat_map(|timeline| timeline.clips.iter())
                            .filter(|clip| clip.media_id == slot.id)
                            .collect::<Vec<_>>();
                        if references.len() != 1 || references[0].id.as_str() != c.id.as_str() {
                            return Err(refused(
                                "This media slot is shared outside the selected composition",
                            ));
                        }
                        if media.kind == model::MediaKind::Video
                            && media.duration.is_none_or(|seconds| {
                                !seconds.is_finite() || seconds + 1e-6 < c.duration * c.speed.abs()
                            })
                        {
                            return Err(refused(
                                "Replacement video must cover the template slot duration",
                            ));
                        }
                        let item = concat_project::commands::NewMedia {
                            path: media.path.clone(),
                            name: media.name.clone(),
                            duration: media.duration,
                            kind: media.kind.clone(),
                            width: media.width,
                            height: media.height,
                            frame_rate: media.frame_rate,
                            frame_rate_fraction: media.frame_rate_fraction.clone(),
                            video_codec: media.video_codec.clone(),
                            audio_codec: media.audio_codec.clone(),
                            has_audio: media.has_audio,
                            audio_tracks: media.audio_tracks.clone(),
                            origin: media.origin.clone(),
                            color_space: media.color_space.clone(),
                        };
                        // FillSlot changes the media record across all timelines, so
                        // keep it outside EditCompoundChildren. The unique-reference
                        // guard above proves it cannot touch another composition.
                        slot_fills.push(Command::FillSlot {
                            media_id: slot.id,
                            item,
                        });
                    } else {
                        commands.push(Command::ReplaceMediaInSlot {
                            clip_id: id.clone(),
                            media_id: media_id.to_owned(),
                            use_source_duration: false,
                            keep_edits: true,
                            tracks: vec![c.track_id.clone()],
                            locked_tracks: locked_tracks.clone(),
                            linked_audio: false,
                        });
                    }
                    if media.kind == model::MediaKind::Video {
                        commands.push(Command::UpdateClip {
                            clip_id: id,
                            patch: ClipPatch {
                                muted: Some(true),
                                ..Default::default()
                            },
                        });
                    }
                } else {
                    return Err(refused("This layer has no supported instance parameters"));
                }
            }
            if commands.is_empty() && slot_fills.is_empty()
                || commands.len() + slot_fills.len() > 512
            {
                return Err(invalid(
                    "No template parameter changes or overlay workload too large",
                ));
            }
            let before = serde_json::to_value(self.project())
                .map_err(|e| ApiError::failed(e.to_string()))?;
            let mut transaction = slot_fills;
            if !commands.is_empty() {
                let batch = Command::Batch { commands };
                // Master sync is a validated style-only update. Do not detach
                // unrelated children or require a compound to be timing-editable.
                let command = if standalone || sync_only {
                    batch
                } else {
                    Command::EditCompoundChildren {
                        group_id: group.to_owned(),
                        locked_tracks,
                        command: Box::new(batch),
                    }
                };
                transaction.push(command);
            }
            // Slot fills and child edits share one atomic undo step, but the
            // project-wide media command never runs inside a compound scope.
            let view = self
                .apply_result(Command::Batch {
                    commands: transaction,
                })
                .map_err(ApiError::failed)?;
            let result = serde_json::to_value(view).map_err(|e| ApiError::failed(e.to_string()))?;
            return reported_view(&before, result, &ids, true);
        }
        if op.get("parameters").is_some() {
            return Err(invalid("Parameters require parameters mode"));
        }
        let members: Vec<Clip> = self
            .timeline()
            .clips
            .iter()
            .filter(|c| concat_project::drag_edit::group_of(c) == Some(group))
            .map(|c| c.as_ref().clone())
            .collect();
        if !(2..=25).contains(&members.len())
            || !members
                .iter()
                .all(|c| c.extra.get("concatOverlayMember").and_then(Value::as_bool) == Some(true))
        {
            return Err(refused("Expected a native shape/text overlay group"));
        }
        for c in &members {
            if !(matches!(c.kind, ClipKind::Shape | ClipKind::Image | ClipKind::Video)
                && !c.extra.contains_key("canvasOwner")
                || is_title(c)
                || c.kind == ClipKind::Layer
                    && c.video_effects.len() == 1
                    && c.video_effects[0].id == "concat.gaussian-blur")
                || !self
                    .timeline()
                    .tracks
                    .iter()
                    .any(|t| t.id == c.track_id && t.visible && !self.locked(&t.id))
            {
                return Err(refused(
                    "Overlay group contains protected, locked or unrelated clips",
                ));
            }
        }
        if mode == "transform"
            && members
                .iter()
                .any(|c| concat_project::drag_edit::visible_compound_group(c).is_some())
        {
            return Err(refused(
                "Use compound parent transform for a collapsed overlay group, or expand it to edit individual layers",
            ));
        }
        let ids = members.iter().map(|c| c.id.clone()).collect::<Vec<_>>();
        let fields = [
            "offsetX",
            "offsetY",
            "scaleFactor",
            "rotation",
            "opacityFactor",
        ];
        let mut commands = Vec::new();
        match mode {
            "remove" | "ungroup" => {
                if fields.iter().any(|k| op.get(*k).is_some()) {
                    return Err(invalid("Remove and ungroup do not accept transforms"));
                }
                let locked_tracks = self
                    .timeline()
                    .tracks
                    .iter()
                    .filter(|t| !t.visible || self.locked(&t.id))
                    .map(|t| t.id.clone())
                    .collect();
                commands.push(Command::SetClipGroup {
                    clip_ids: ids.clone(),
                    locked_tracks,
                    grouped: false,
                });
                if mode == "remove" {
                    commands.push(Command::RemoveClips {
                        clip_ids: ids.clone(),
                        ripple: false,
                    });
                }
            }
            "transform" => {
                if !fields.iter().any(|k| op.get(*k).is_some()) {
                    return Err(invalid("Supply a group transform"));
                }
                let dx = overlay_num(op, "offsetX", -1.0, 1.0, 0.0)?;
                let dy = overlay_num(op, "offsetY", -1.0, 1.0, 0.0)?;
                let scale = overlay_num(op, "scaleFactor", 0.05, 8.0, 1.0)?;
                let rotation = overlay_num(op, "rotation", -180.0, 180.0, 0.0)?;
                let opacity = overlay_num(op, "opacityFactor", 0.0, 1.0, 1.0)?;
                let spatial = dx != 0.0 || dy != 0.0 || scale != 1.0 || rotation != 0.0;
                let video = &self.timeline().video;
                if video.width == 0 || video.height == 0 {
                    return Err(refused("Invalid frame dimensions"));
                }
                let ratio = f64::from(video.width) / f64::from(video.height);
                let (sin, cos) = rotation.to_radians().sin_cos();
                for c in &members {
                    if spatial && c.kind != ClipKind::Layer {
                        if c.keys.iter().any(|k| {
                            matches!(
                                k.property,
                                KeyProperty::Scale
                                    | KeyProperty::OffsetX
                                    | KeyProperty::OffsetY
                                    | KeyProperty::Rotation
                            )
                        }) {
                            return Err(refused(
                                "Spatial group transform would change authored motion; edit those keys explicitly",
                            ));
                        }
                        let x = (c.offset_x * ratio * cos - c.offset_y * sin) * scale / ratio + dx;
                        let y = (c.offset_x * ratio * sin + c.offset_y * cos) * scale + dy;
                        let s = c.scale * scale;
                        if !(-3.0..=3.0).contains(&x)
                            || !(-3.0..=3.0).contains(&y)
                            || !(0.05..=8.0).contains(&s)
                        {
                            return Err(refused("Group transform exceeds native bounds"));
                        }
                        commands.push(Command::SetClipTransform {
                            clip_id: c.id.clone(),
                            scale: Some(s),
                            offset_x: Some(x),
                            offset_y: Some(y),
                            rotation: Some(
                                (c.rotation + rotation + 180.0).rem_euclid(360.0) - 180.0,
                            ),
                            stretch_x: None,
                            stretch_y: None,
                        });
                    }
                    if opacity != 1.0 {
                        commands.push(Command::UpdateClip {
                            clip_id: c.id.clone(),
                            patch: ClipPatch {
                                opacity: Some(c.opacity * opacity),
                                ..Default::default()
                            },
                        });
                        for k in c.keys.iter().filter(|k| k.property == KeyProperty::Opacity) {
                            commands.push(Command::SetClipKey {
                                clip_id: c.id.clone(),
                                property: KeyProperty::Opacity,
                                at: k.at,
                                value: k.value * opacity,
                                ease: k.ease.clone(),
                            });
                        }
                    }
                }
            }
            _ => return Err(invalid("Unknown overlay group mode")),
        }
        if commands.is_empty() || commands.len() > 512 {
            return Err(invalid("No changes or overlay workload too large"));
        }
        let before =
            serde_json::to_value(self.project()).map_err(|e| ApiError::failed(e.to_string()))?;
        let view = self
            .apply_result(Command::Batch { commands })
            .map_err(ApiError::failed)?;
        let result = serde_json::to_value(view).map_err(|e| ApiError::failed(e.to_string()))?;
        reported_view(&before, result, &ids, true)
    }

    fn live_text_operation(&mut self, op: &Value) -> Result<Reply, ApiError> {
        let action = op["action"]
            .as_str()
            .ok_or_else(|| invalid("Missing text action"))?;
        let before =
            serde_json::to_value(self.project()).map_err(|e| ApiError::failed(e.to_string()))?;
        if action == "text_add" {
            let track = op["trackId"]
                .as_str()
                .ok_or_else(|| invalid("Missing text track"))?;
            if !self
                .timeline()
                .tracks
                .iter()
                .any(|t| t.id == track && t.visible && !self.locked(&t.id))
            {
                return Err(refused("Text destination must be a visible unlocked track"));
            }
            let start = number(&op["start"], 0.0, 14400.0)?;
            let duration = number(&op["duration"], 0.017, 14400.0)?;
            if start + duration > 14400.0 {
                return Err(invalid("Text exceeds supported timeline range"));
            }
            if op["style"]["content"]
                .as_str()
                .is_none_or(|s| s.trim().is_empty())
            {
                return Err(invalid("Supply title content"));
            }
            let frame_width = self.project().active().video.width;
            let frame_height = self.project().active().video.height;
            let style = title_style_with_px(&TextStyle::default(), &op["style"], frame_height)?;
            let normalized_font_size = style.font_size;
            let resolved_font_size_px = normalized_font_size * f64::from(frame_height);
            let view = self
                .apply_result(Command::AddAuthoredTextClip {
                    track_id: Some(track.to_owned()),
                    above: false,
                    start,
                    style: Some(style),
                    duration: Some(duration),
                    offset_y: None,
                })
                .map_err(ApiError::failed)?;
            let id = view
                .created_id
                .ok_or_else(|| refused("Native title creation did not return an ID"))?;
            let clip = self
                .clip(&id)
                .ok_or_else(|| refused("Title was not created"))?;
            if clip.track_id != track
                || (clip.start - start).abs() > 1e-6
                || (clip.duration - duration).abs() > 1e-6
            {
                return Err(refused(
                    "Title span is occupied; choose a free overlay track",
                ));
            }
            let commands = title_commands(&id, op)?;
            if !commands.is_empty() {
                self.apply_result(Command::Batch { commands })
                    .map_err(ApiError::failed)?;
            }
            return Ok(Reply::Document(json!({"productionReport":{
                "requested":1,"changed":1,"createdClipId":id,
                "resolvedFontSizePx":resolved_font_size_px,"normalizedFontSize":normalized_font_size,
                "timelineHeightPx":frame_height,"timelineResolution":{"width":frame_width,"height":frame_height}
            }})));
        }
        if !matches!(action, "text_edit" | "text_remove" | "text_group") {
            return Err(invalid("Unsupported text operation"));
        }
        let compound = op["compoundGroupId"].as_str();
        let timing = op.get("start").is_some()
            || op.get("trackId").is_some()
            || op.get("duration").is_some();
        if action == "text_group" && compound.is_some() {
            return Err(refused(
                "Text grouping inside a compound is unsupported; group top-level authored titles instead",
            ));
        }
        if compound.is_some() && timing {
            return Err(refused(
                "Text timing or track relocation inside a compound is unsupported; edit the compound parent or exit the scope",
            ));
        }
        let ids = {
            let timeline = self.timeline();
            let editable = timeline
                .tracks
                .iter()
                .filter(|t| t.visible && !self.locked(&t.id))
                .map(|t| t.id.as_str())
                .collect::<std::collections::HashSet<_>>();
            resolve_scoped_targets(
                timeline,
                self.selection(),
                &editable,
                op,
                &[ClipKind::Text],
                is_title,
                "authored text",
            )?
        };
        if timing && ids.len() != 1 {
            return Err(invalid(
                "Title timing edits require exactly one resolved target",
            ));
        }
        if action == "text_group" && !(2..=32).contains(&ids.len()) {
            return Err(invalid(
                "Text grouping requires 2 to 32 resolved title clips",
            ));
        }
        let mut commands = Vec::new();
        let mut expected_timing = None;
        let mut resolved_font_sizes = Vec::new();
        let frame_width = self.project().active().video.width;
        let frame_height = self.project().active().video.height;
        for id in &ids {
            let c = self.clip(id).filter(|c| is_title(c)).ok_or_else(|| {
                refused(&format!(
                    "Text target {id} is no longer an independent authored title"
                ))
            })?;
            if !self
                .timeline()
                .tracks
                .iter()
                .any(|t| t.id == c.track_id && t.visible && !self.locked(&t.id))
            {
                return Err(refused(&format!(
                    "Text target {id} is on a hidden or locked track"
                )));
            }
            if action == "text_edit" {
                if timing {
                    let start = op["start"].as_f64().unwrap_or(c.start);
                    let duration = op["duration"].as_f64().unwrap_or(c.duration);
                    let track = op["trackId"].as_str().unwrap_or(&c.track_id);
                    if start + duration > 14400.0
                        || !self
                            .timeline()
                            .tracks
                            .iter()
                            .any(|t| t.id == track && t.visible && !self.locked(&t.id))
                    {
                        return Err(refused(&format!(
                            "Text target {id} has an invalid destination or timing"
                        )));
                    }
                    if duration < c.duration {
                        commands.push(Command::TrimClip {
                            clip_id: id.clone(),
                            edge: TrimEdge::End,
                            delta: duration - c.duration,
                            ripple: false,
                        });
                    }
                    if start != c.start || track != c.track_id.as_str() {
                        commands.push(Command::MoveClips {
                            moves: vec![ClipMove {
                                clip_id: id.clone(),
                                track_id: track.to_owned(),
                                start,
                            }],
                        });
                    }
                    if duration > c.duration {
                        commands.push(Command::TrimClip {
                            clip_id: id.clone(),
                            edge: TrimEdge::End,
                            delta: duration - c.duration,
                            ripple: false,
                        });
                    }
                    expected_timing = Some((id.clone(), track.to_owned(), start, duration));
                }
                if let Some(style) = op.get("style") {
                    let text = title_style_with_px(
                        c.text.as_ref().expect("title style"),
                        style,
                        frame_height,
                    )?;
                    resolved_font_sizes.push(
                        json!({"clipId":id,"fontSizePx":text.font_size*f64::from(frame_height),
                        "normalizedFontSize":text.font_size}),
                    );
                    commands.push(Command::UpdateClip {
                        clip_id: id.clone(),
                        patch: ClipPatch {
                            text: Some(Some(text)),
                            ..Default::default()
                        },
                    });
                }
                if op["replaceMotion"] == true {
                    for property in [
                        KeyProperty::Scale,
                        KeyProperty::OffsetX,
                        KeyProperty::OffsetY,
                        KeyProperty::Rotation,
                        KeyProperty::Opacity,
                    ] {
                        if c.keys.iter().any(|key| key.property == property) {
                            commands.push(Command::ClearClipKeys {
                                clip_id: id.clone(),
                                property,
                            });
                        }
                    }
                }
                commands.extend(title_commands(id, op)?);
            }
        }
        if action == "text_group" {
            if ids.iter().any(|id| {
                self.clip(id)
                    .is_some_and(|c| concat_project::drag_edit::group_of(c).is_some())
            }) {
                return Err(refused("Ungroup the existing titles in the editor first"));
            }
            let locked_tracks = self
                .timeline()
                .tracks
                .iter()
                .filter(|t| !t.visible || self.locked(&t.id))
                .map(|t| t.id.clone())
                .collect();
            commands.push(Command::SetClipGroup {
                clip_ids: ids.clone(),
                locked_tracks,
                grouped: true,
            });
        }
        if action == "text_remove" {
            commands.push(Command::RemoveClips {
                clip_ids: ids.clone(),
                ripple: false,
            });
        }
        if commands.is_empty() {
            return Err(invalid("No title changes requested"));
        }
        let view = self.apply_bulk_commands(op, commands)?;
        if let Some((id, track, start, duration)) = expected_timing {
            let clip = self.clip(&id).ok_or_else(|| refused("Title disappeared"))?;
            if clip.track_id != track
                || (clip.start - start).abs() > 1e-6
                || (clip.duration - duration).abs() > 1e-6
            {
                return Err(refused("Requested exact title timing was not accepted"));
            }
        }
        let result = serde_json::to_value(view).map_err(|e| ApiError::failed(e.to_string()))?;
        let mut reply = reported_view(&before, result, &ids, true)?;
        if !resolved_font_sizes.is_empty() {
            if let Reply::Document(value) = &mut reply {
                value["productionReport"]["resolvedFontSizesPx"] = json!(resolved_font_sizes);
                value["productionReport"]["timelineHeightPx"] = json!(frame_height);
                value["productionReport"]["timelineResolution"] =
                    json!({"width":frame_width,"height":frame_height});
            }
        }
        Ok(reply)
    }
}
/// A session with explicit editable track scope; all other tracks protected.
pub struct SavedEditor<'a> {
    pub session: &'a mut Session,
    pub editable: std::collections::HashSet<String>,
}
impl NativeEditor for SavedEditor<'_> {
    fn project(&self) -> &Project {
        self.session.project()
    }
    fn locked(&self, track: &str) -> bool {
        !self.editable.contains(track)
    }
    fn selection(&self) -> &[String] {
        &[]
    }
    fn apply_result(&mut self, command: Command) -> Result<EditorView, String> {
        let timeline = self.session.project().active();
        let locked_tracks = timeline
            .tracks
            .iter()
            .filter(|t| !self.editable.contains(&t.id))
            .map(|t| t.id.clone())
            .collect::<Vec<_>>();
        let command = if locked_tracks.is_empty() {
            command
        } else {
            Command::ProtectTrackLocks {
                timeline_id: timeline.id.clone(),
                locked_tracks,
                command: Box::new(command),
            }
        };
        let before = timeline
            .tracks
            .iter()
            .map(|t| t.id.clone())
            .collect::<std::collections::HashSet<_>>();
        let result = self.session.apply(command)?;
        // Fresh tracks minted inside this authorized transaction are editable;
        // existing hidden/locked tracks retain the original scope.
        for track in &self.session.project().active().tracks {
            if track.visible && !before.contains(&track.id) {
                self.editable.insert(track.id.clone());
            }
        }
        Ok(result)
    }
}
#[cfg(test)]
mod tests {
    #[test]
    fn comparison_templates_are_native_editable_and_aspect_responsive() {
        use super::*;
        let catalogue = overlay_catalogue(true);
        for (id, expected_panels) in [("comparison-two", 2usize), ("comparison-three", 3usize)] {
            let row = catalogue
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["id"] == id)
                .unwrap();
            assert_eq!(row["editable"], true);
            assert_eq!(row["responsive"], true);
            assert_eq!(
                row["responsiveLayouts"],
                json!(["landscape", "square", "portrait"])
            );
            assert!(
                row["templateParameters"]
                    .as_array()
                    .is_some_and(|rows| !rows.is_empty())
            );
            for aspect in [16.0 / 9.0, 1.0, 9.0 / 16.0] {
                let layers = overlay_preset_layers_for_aspect(id, aspect).unwrap();
                assert!(layers.len() <= 24);
                assert!(layers.iter().any(|layer| layer["kind"] == "text"));
                assert_eq!(
                    layers
                        .iter()
                        .filter(|layer| layer["kind"] == "shape"
                            && layer["name"]
                                .as_str()
                                .is_some_and(|name| name.starts_with("Comparison panel ")))
                        .count(),
                    expected_panels
                );
            }
            let landscape = overlay_preset_layers_for_aspect(id, 16.0 / 9.0).unwrap();
            let portrait = overlay_preset_layers_for_aspect(id, 9.0 / 16.0).unwrap();
            let landscape_panels = landscape
                .iter()
                .filter(|layer| {
                    layer["name"]
                        .as_str()
                        .is_some_and(|name| name.starts_with("Comparison panel "))
                })
                .collect::<Vec<_>>();
            let portrait_panels = portrait
                .iter()
                .filter(|layer| {
                    layer["name"]
                        .as_str()
                        .is_some_and(|name| name.starts_with("Comparison panel "))
                })
                .collect::<Vec<_>>();
            assert!(
                landscape_panels
                    .iter()
                    .all(|panel| panel["width"].as_f64().unwrap() < 0.5
                        && panel["height"].as_f64().unwrap() > 0.5)
            );
            assert!(
                portrait_panels
                    .iter()
                    .all(|panel| panel["width"].as_f64().unwrap() > 0.8
                        && panel["height"].as_f64().unwrap() < 0.4)
            );
        }
    }

    #[test]
    fn scoreboard_and_statistics_templates_are_editable_and_responsive() {
        use super::*;
        let catalogue = overlay_catalogue(true);
        for id in ["scoreboard", "statistics-board"] {
            let row = catalogue
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["id"] == id)
                .unwrap();
            assert_eq!(row["editable"], true);
            assert_eq!(row["responsive"], true);
            assert_eq!(
                row["responsiveLayouts"],
                json!(["landscape", "square", "portrait"])
            );
            let parameters = row["templateParameters"].as_array().unwrap();
            assert!(
                parameters
                    .iter()
                    .any(
                        |parameter| parameter["fields"].as_array().is_some_and(|fields| fields
                            .iter()
                            .any(|field| field == "content"
                                || field == "textStyle"
                                || field == "fill"))
                    )
            );
            for aspect in [16.0 / 9.0, 1.0, 9.0 / 16.0] {
                let layers = overlay_preset_layers_for_aspect(id, aspect).unwrap();
                assert!((1..=24).contains(&layers.len()));
                assert!(layers.iter().any(|layer| layer["kind"] == "shape"));
                assert!(layers.iter().any(|layer| layer["kind"] == "text"));
            }
        }
        let portrait = overlay_preset_layers_for_aspect("scoreboard", 9.0 / 16.0).unwrap();
        let landscape = overlay_preset_layers_for_aspect("scoreboard", 16.0 / 9.0).unwrap();
        assert!(
            portrait
                .iter()
                .any(|layer| layer["content"] == "HOME TEAM" && layer["offsetX"] == 0.0)
        );
        assert!(
            landscape
                .iter()
                .any(|layer| layer["content"] == "HOME TEAM" && layer["offsetX"] == -0.25)
        );
    }

    #[test]
    fn story_and_editorial_templates_are_editable_and_responsive() {
        use super::*;
        let catalogue = overlay_catalogue(true);
        for id in ["story-panels", "article-card", "quote-card"] {
            let row = catalogue
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["id"] == id)
                .unwrap();
            assert_eq!(row["editable"], true);
            assert_eq!(row["responsive"], true);
            assert_eq!(
                row["responsiveLayouts"],
                json!(["landscape", "square", "portrait"])
            );
            for aspect in [16.0 / 9.0, 1.0, 9.0 / 16.0] {
                let layers = overlay_preset_layers_for_aspect(id, aspect).unwrap();
                assert!((1..=24).contains(&layers.len()));
                assert!(layers.iter().any(|layer| layer["kind"] == "shape"));
                assert!(layers.iter().any(|layer| layer["kind"] == "text"));
                assert!(
                    overlay_template_parameters(&layers)
                        .iter()
                        .any(
                            |parameter| parameter["fields"].as_array().is_some_and(|fields| fields
                                .iter()
                                .any(|field| field == "content" || field == "textStyle"))
                        )
                );
            }
        }
        let landscape = overlay_preset_layers_for_aspect("story-panels", 16.0 / 9.0).unwrap();
        let portrait = overlay_preset_layers_for_aspect("story-panels", 9.0 / 16.0).unwrap();
        let landscape_panels = landscape
            .iter()
            .filter(|layer| {
                layer["name"]
                    .as_str()
                    .is_some_and(|name| name.starts_with("Story panel "))
            })
            .collect::<Vec<_>>();
        let portrait_panels = portrait
            .iter()
            .filter(|layer| {
                layer["name"]
                    .as_str()
                    .is_some_and(|name| name.starts_with("Story panel "))
            })
            .collect::<Vec<_>>();
        assert_eq!(landscape_panels.len(), 3);
        assert_eq!(portrait_panels.len(), 3);
        assert!(
            landscape_panels
                .iter()
                .all(|panel| panel["width"].as_f64().unwrap() < 0.5)
        );
        assert!(
            portrait_panels
                .iter()
                .all(|panel| panel["width"].as_f64().unwrap() > 0.8)
        );
    }

    #[test]
    fn highlight_strike_and_framed_footage_templates_keep_native_editability() {
        use super::*;
        let catalogue = overlay_catalogue(true);
        for id in ["highlight-text", "strike-through", "framed-footage"] {
            let row = catalogue
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["id"] == id)
                .unwrap();
            assert_eq!(row["editable"], true);
            assert_eq!(row["responsive"], true);
            for aspect in [16.0 / 9.0, 1.0, 9.0 / 16.0] {
                let layers = overlay_preset_layers_for_aspect(id, aspect).unwrap();
                assert!((1..=24).contains(&layers.len()));
                assert!(layers.iter().any(|layer| layer["kind"] == "shape"));
                assert!(layers.iter().any(|layer| layer["kind"] == "text"));
            }
        }
        let strike = overlay_preset_layers_for_aspect("strike-through", 16.0 / 9.0).unwrap();
        assert!(
            strike
                .iter()
                .any(|layer| layer["name"] == "Strike-through line")
        );
        let frame = catalogue
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == "framed-footage")
            .unwrap();
        assert_eq!(frame["backgroundOptions"], json!(["original", "blurred"]));
        assert!(
            overlay_preset_layers_for_aspect("framed-footage", 16.0 / 9.0)
                .unwrap()
                .iter()
                .any(|layer| layer["name"] == "Footage frame" && layer["stroke"] == "#f5f2e9")
        );
    }

    #[test]
    fn original_editorial_templates_adapt_to_supported_aspect_ratios() {
        use super::*;
        let catalogue = overlay_catalogue(true);
        for id in ["newspaper", "lower-third", "minimal-quote", "news-headline"] {
            let row = catalogue
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["id"] == id)
                .unwrap();
            assert_eq!(row["responsive"], true);
            assert_eq!(
                row["responsiveLayouts"],
                json!(["landscape", "square", "portrait"])
            );
            for aspect in [16.0 / 9.0, 1.0, 9.0 / 16.0] {
                let layers = overlay_preset_layers_for_aspect(id, aspect).unwrap();
                assert!((1..=24).contains(&layers.len()));
                assert!(layers.iter().any(|layer| layer["kind"] == "text"));
                assert!(layers.iter().any(|layer| layer["kind"] == "shape"));
            }
        }
        let portrait = overlay_preset_layers_for_aspect("newspaper", 9.0 / 16.0).unwrap();
        let landscape = overlay_preset_layers_for_aspect("newspaper", 16.0 / 9.0).unwrap();
        assert!(
            portrait
                .iter()
                .any(|layer| layer["name"] == "Newspaper paper" && layer["width"] == 0.88)
        );
        assert!(
            landscape
                .iter()
                .any(|layer| layer["name"] == "Newspaper paper" && layer["width"] == 0.80)
        );
    }

    #[test]
    fn built_in_documentary_templates_publish_their_image_and_video_slots() {
        use super::*;
        let catalogue = overlay_catalogue(true);
        let group_schema = overlay_group_schema();
        let editable_fields =
            group_schema["properties"]["parameters"]["items"]["properties"]["field"]["enum"]
                .as_array()
                .unwrap();
        for field in ["scale", "offsetX", "offsetY", "rotation"] {
            assert!(
                editable_fields.iter().any(|value| value == field),
                "overlay_group schema is missing {field}"
            );
        }
        let expected = [
            ("comparison-two", 2usize, "image"),
            ("comparison-three", 3, "image"),
            ("scoreboard", 2, "image"),
            ("statistics-board", 3, "image"),
            ("story-panels", 3, "image"),
            ("article-card", 1, "image"),
            ("quote-card", 1, "image"),
            ("highlight-text", 1, "image"),
            ("strike-through", 1, "image"),
            ("framed-footage", 1, "video"),
        ];
        for (id, count, kind) in expected {
            let row = catalogue
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["id"] == id)
                .unwrap();
            let slots = row["mediaSlots"].as_array().unwrap();
            assert_eq!(slots.len(), count, "{id} media slot count");
            assert_eq!(row["mediaSlotCount"], count);
            for slot in slots {
                assert_eq!(slot["kind"], kind);
                assert_eq!(slot["fields"], json!(["mediaId"]));
                assert!(
                    slot["slot"]["id"]
                        .as_str()
                        .is_some_and(|value| !value.is_empty())
                );
                assert!(
                    slot["slot"]["label"]
                        .as_str()
                        .is_some_and(|value| !value.is_empty())
                );
            }
            let parameters = row["templateParameters"].as_array().unwrap();
            assert!(parameters.iter().any(|parameter| {
                parameter.get("slot").is_some()
                    && parameter["fields"]
                        .as_array()
                        .is_some_and(|fields| fields.iter().any(|field| field == "mediaId"))
            }));
            for parameter in parameters {
                let fields = parameter["fields"].as_array().unwrap();
                for field in ["scale", "offsetX", "offsetY", "rotation"] {
                    assert!(
                        fields.iter().any(|value| value == field),
                        "{id} layer is missing {field}"
                    );
                }
                if parameter.get("slot").is_some() {
                    assert!(
                        fields.iter().any(|value| value == "mediaId"),
                        "{id} media slot is missing mediaId"
                    );
                }
            }
        }
    }

    #[test]
    fn native_documentary_media_slots_can_be_filled_without_rebuilding_the_composition() {
        use super::*;
        use concat_project::commands::NewMedia;
        use concat_project::model::MediaKind;

        let root = tempfile::tempdir().unwrap();
        let info = concat_host::projects::create(
            root.path().to_str().unwrap(),
            "Overlay media slots",
            1920,
            1080,
            30,
            1,
        )
        .unwrap();
        let mut session = concat_host::Session::open_info(&info).unwrap();
        let editable = session
            .project()
            .active()
            .tracks
            .iter()
            .map(|track| track.id.clone())
            .collect();
        let mut editor = SavedEditor {
            session: &mut session,
            editable,
        };
        let operation = json!({"action":"overlay_add","start":0.0,"duration":5.0,"layers":[
            {"kind":"image","slot":{"id":"story-image","label":"Story Image"},"scale":0.24},
            {"kind":"video","slot":{"id":"story-video","label":"Story Video"},"scale":0.24}
        ]});
        editor
            .native_overlay_add(&operation)
            .expect("inserts native media slots");

        let (image_clip_id, image_slot_id, video_clip_id, video_slot_id, group_id) = {
            let project = editor.project();
            let image = project
                .active()
                .clips
                .iter()
                .find(|clip| {
                    clip.kind == ClipKind::Image
                        && project
                            .media_by_id(&clip.media_id)
                            .is_some_and(|media| media.placeholder)
                })
                .unwrap();
            let video = project
                .active()
                .clips
                .iter()
                .find(|clip| {
                    clip.kind == ClipKind::Video
                        && project
                            .media_by_id(&clip.media_id)
                            .is_some_and(|media| media.placeholder)
                })
                .unwrap();
            let group = concat_project::drag_edit::group_of(image)
                .unwrap()
                .to_owned();
            assert_eq!(
                concat_project::drag_edit::group_of(video),
                Some(group.as_str())
            );
            (
                image.id.clone(),
                image.media_id.clone(),
                video.id.clone(),
                video.media_id.clone(),
                group,
            )
        };
        assert!(
            editor
                .project()
                .media_by_id(&image_slot_id)
                .unwrap()
                .placeholder
        );
        assert!(
            editor
                .project()
                .media_by_id(&video_slot_id)
                .unwrap()
                .placeholder
        );
        assert!(
            concat_export::flatten::flatten_timeline(editor.project(), None).is_empty(),
            "unfilled slots must not be sent to preview/export as missing files"
        );
        let saved = overlay_snapshot(editor.project(), &group_id, root.path()).unwrap();
        assert!(
            saved["layers"]
                .as_array()
                .unwrap()
                .iter()
                .any(|layer| layer["slot"]["label"] == "Story Image")
        );
        assert!(
            saved["layers"]
                .as_array()
                .unwrap()
                .iter()
                .any(|layer| layer["slot"]["label"] == "Story Video")
        );

        editor
            .session
            .save(None)
            .expect("saves unfilled project-relative slots");
        drop(editor);
        let mut reopened = concat_host::Session::open_info(&info).expect("reopens unfilled slots");
        let editable = reopened
            .project()
            .active()
            .tracks
            .iter()
            .map(|track| track.id.clone())
            .collect();
        let mut editor = SavedEditor {
            session: &mut reopened,
            editable,
        };
        assert!(
            editor
                .project()
                .media_by_id(&image_slot_id)
                .unwrap()
                .placeholder
        );
        assert!(
            editor
                .project()
                .media_by_id(&video_slot_id)
                .unwrap()
                .placeholder
        );
        let document = editor.session.document();
        for slot_id in [&image_slot_id, &video_slot_id] {
            let row = document["media"]
                .as_array()
                .unwrap()
                .iter()
                .find(|item| item["id"].as_str() == Some(slot_id.as_str()))
                .unwrap();
            assert!(row["path"].as_str().unwrap().starts_with("template-slots/"));
        }

        let image_path = root.path().join("replacement.png");
        let video_path = root.path().join("replacement.mp4");
        let mut png_bytes = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut png_bytes, 1, 1);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().unwrap();
            writer.write_image_data(&[0, 0, 0, 0]).unwrap();
        }
        std::fs::write(&image_path, png_bytes).unwrap();
        std::fs::write(&video_path, b"video fixture bytes").unwrap();
        let image_id = editor
            .session
            .apply(Command::AddMedia {
                item: NewMedia {
                    path: image_path.to_string_lossy().into_owned(),
                    name: "replacement.png".into(),
                    duration: None,
                    kind: MediaKind::Image,
                    width: Some(1),
                    height: Some(1),
                    frame_rate: None,
                    frame_rate_fraction: None,
                    video_codec: Some("png".into()),
                    audio_codec: None,
                    has_audio: false,
                    audio_tracks: Vec::new(),
                    origin: None,
                    color_space: Default::default(),
                },
            })
            .unwrap()
            .created_id
            .unwrap();
        let video_id = editor
            .session
            .apply(Command::AddMedia {
                item: NewMedia {
                    path: video_path.to_string_lossy().into_owned(),
                    name: "replacement.mp4".into(),
                    duration: Some(10.0),
                    kind: MediaKind::Video,
                    width: Some(1920),
                    height: Some(1080),
                    frame_rate: None,
                    frame_rate_fraction: None,
                    video_codec: Some("h264".into()),
                    audio_codec: None,
                    has_audio: false,
                    audio_tracks: Vec::new(),
                    origin: None,
                    color_space: Default::default(),
                },
            })
            .unwrap()
            .created_id
            .unwrap();
        editor.native_overlay_group(&json!({"action":"overlay_group","groupId":group_id,"mode":"parameters","parameters":[
            {"clipId":image_clip_id,"field":"mediaId","value":image_id},
            {"clipId":video_clip_id,"field":"mediaId","value":video_id}
        ]})).expect("fills both slots through the existing instance parameter path");
        editor.native_overlay_group(&json!({"action":"overlay_group","groupId":group_id,"mode":"parameters","parameters":[
            {"clipId":image_clip_id,"field":"scale","value":"0.32"},
            {"clipId":image_clip_id,"field":"offsetX","value":"0.12"},
            {"clipId":image_clip_id,"field":"offsetY","value":"-0.08"},
            {"clipId":image_clip_id,"field":"rotation","value":"12"}
        ]})).expect("updates per-layer media layout");

        let project = editor.project();
        let image = project.active().clip(&image_clip_id).unwrap();
        assert!((image.scale - 0.32).abs() < 1e-6);
        assert!((image.offset_x - 0.12).abs() < 1e-6);
        assert!((image.offset_y + 0.08).abs() < 1e-6);
        assert!((image.rotation - 12.0).abs() < 1e-6);
        assert!(!project.media_by_id(&image_slot_id).unwrap().placeholder);
        assert!(!project.media_by_id(&video_slot_id).unwrap().placeholder);
        assert_eq!(
            project.media_by_id(&image_slot_id).unwrap().path.as_str(),
            image_path.to_string_lossy().as_ref()
        );
        assert_eq!(
            project.media_by_id(&video_slot_id).unwrap().path.as_str(),
            video_path.to_string_lossy().as_ref()
        );
        let video = project.active().clip(&video_clip_id).unwrap();
        assert_eq!(video.media_id.as_str(), video_slot_id.as_str());
        assert_eq!(video.kind, ClipKind::Video);
        assert_eq!(video.muted, Some(true));
        assert_eq!(
            concat_export::flatten::flatten_timeline(project, None).len(),
            2
        );

        editor
            .session
            .save(None)
            .expect("saves filled media slots and layer layout");
        drop(editor);
        let reopened = concat_host::Session::open_info(&info).expect("reopens filled media slots");
        let project = reopened.project();
        let image = project.active().clip(&image_clip_id).unwrap();
        let video = project.active().clip(&video_clip_id).unwrap();
        assert_eq!(image.media_id.as_str(), image_slot_id.as_str());
        assert_eq!(video.media_id.as_str(), video_slot_id.as_str());
        assert!(!project.media_by_id(&image_slot_id).unwrap().placeholder);
        assert!(!project.media_by_id(&video_slot_id).unwrap().placeholder);
        assert!((image.scale - 0.32).abs() < 1e-6);
        assert!((image.offset_x - 0.12).abs() < 1e-6);
        assert!((image.offset_y + 0.08).abs() < 1e-6);
        assert!((image.rotation - 12.0).abs() < 1e-6);
        assert_eq!(
            concat_export::flatten::flatten_timeline(project, None).len(),
            2
        );
    }

    #[test]
    fn every_registered_png_decodes_and_materializes_through_the_native_asset_path() {
        use super::*;
        let project = tempfile::tempdir().unwrap();
        let assets = concat_project::overlay_assets::builtin_catalog().unwrap();
        let catalogue = overlay_asset_catalogue().unwrap();
        assert_eq!(assets.len(), 56);
        assert_eq!(catalogue.as_array().unwrap().len(), assets.len());
        let mut ids = std::collections::HashSet::new();
        for asset in assets {
            assert!(ids.insert(asset.id.clone()), "duplicate {}", asset.id);
            assert!(!asset.name.trim().is_empty() && !asset.category.trim().is_empty());
            assert!(!asset.license.trim().is_empty());
            let bytes = concat_project::overlay_assets::builtin_png(&asset.id).unwrap();
            assert_eq!(
                overlay_png_dimensions(bytes).unwrap(),
                (asset.width, asset.height)
            );
            let path =
                concat_project::overlay_assets::materialize(project.path(), &asset.id).unwrap();
            assert!(
                path.starts_with(
                    project
                        .path()
                        .canonicalize()
                        .unwrap()
                        .join("overlay-assets")
                )
            );
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
            assert_eq!(
                concat_project::overlay_assets::materialize(project.path(), &asset.id).unwrap(),
                path
            );
            let row = catalogue
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["id"] == asset.id)
                .unwrap();
            assert_eq!(row["prepareTool"], "overlay_asset_prepare");
            assert_eq!(row["placementAction"], "overlay_add");
        }
    }

    #[test]
    fn png_metadata_reports_decoded_alpha_aspect_and_colour_profile_flags() {
        use super::*;
        fn encode(color: png::ColorType, width: u32, height: u32, data: &[u8]) -> Vec<u8> {
            let mut bytes = Vec::new();
            {
                let mut encoder = png::Encoder::new(&mut bytes, width, height);
                encoder.set_color(color);
                encoder.set_depth(png::BitDepth::Eight);
                let mut writer = encoder.write_header().unwrap();
                writer.write_image_data(data).unwrap();
            }
            bytes
        }
        let transparent = encode(png::ColorType::Rgba, 2, 1, &[255, 0, 0, 0, 0, 255, 0, 255]);
        let meta = overlay_png_metadata(&transparent).unwrap();
        assert_eq!(meta["width"], 2);
        assert_eq!(meta["height"], 1);
        assert_eq!(meta["aspectRatio"], "2:1");
        assert_eq!(meta["aspectRatioValue"], 2.0);
        assert_eq!(meta["hasAlphaChannel"], true);
        assert_eq!(meta["hasTransparency"], true);
        assert_eq!(meta["colorType"], "Rgba");
        assert_eq!(meta["bitDepth"], "Eight");
        assert_eq!(meta["hasSrgbChunk"], false);
        let opaque = encode(png::ColorType::Rgba, 1, 1, &[20, 40, 60, 255]);
        let meta = overlay_png_metadata(&opaque).unwrap();
        assert_eq!(meta["hasAlphaChannel"], true);
        assert_eq!(meta["hasTransparency"], false);
        let rgb = encode(png::ColorType::Rgb, 1, 1, &[20, 40, 60]);
        let meta = overlay_png_metadata(&rgb).unwrap();
        assert_eq!(meta["hasAlphaChannel"], false);
        assert_eq!(meta["hasTransparency"], false);
    }

    #[test]
    fn portable_video_asset_ids_support_animated_image_containers_and_streaming_hashes() {
        let hash = "a".repeat(64);
        assert!(video_asset_filename(&format!("video-{hash}-gif")).is_ok());
        assert!(video_asset_filename(&format!("video-{hash}-webp")).is_ok());
        assert!(video_asset_filename(&format!("video-{hash}-avi")).is_err());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.gif");
        let bytes = b"portable animated asset bytes";
        std::fs::write(&path, bytes).unwrap();
        assert_eq!(
            video_asset_id_from_path(&path, "gif").unwrap(),
            video_asset_id(bytes, "gif")
        );
    }

    #[test]
    fn shared_asset_names_keep_legacy_and_content_identity() {
        let old = std::path::Path::new("overlay-assets/custom-hash.png");
        let new = std::path::Path::new("overlay-assets/sports-editorial-gradient--custom-hash.png");
        assert!(named_asset_matches(old, "custom-hash.png"));
        assert!(named_asset_matches(new, "custom-hash.png"));
        assert!(!named_asset_matches(new, "custom-other.png"));
        assert!(!named_asset_matches(
            std::path::Path::new("unrelated/custom-hash.png"),
            "custom-hash.png"
        ));
        assert_eq!(
            readable_asset_slug("Sports Editorial / Navy Gradient"),
            "sports-editorial-navy-gradient"
        );
    }
    #[test]
    fn partial_motion_edit_preserves_other_slot_and_null_removes_only_one() {
        let original = json!({"in":{"presetIndex":8,"durationSeconds":0.4},"out":{"presetIndex":41,"durationSeconds":0.6}});
        let updated = merged_motion_slots(
            Some(&original),
            &json!({"in":{"presetIndex":6,"durationSeconds":0.8}}),
        )
        .unwrap();
        assert_eq!(updated["out"], original["out"]);
        assert_eq!(updated["in"]["presetIndex"], 6);
        let removed = merged_motion_slots(Some(&updated), &json!({"out":null})).unwrap();
        assert!(removed.get("out").is_none());
        assert_eq!(removed["in"], updated["in"]);
        assert!(merged_motion_slots(Some(&original), &json!({"unknown":null})).is_err());
    }
    #[test]
    fn independent_motion_slots_use_native_keys_and_neutral_middle() {
        let clip = Clip::blank("c1", "T1", ClipKind::Image, "picture", 0.0, 4.0);
        let pair:MotionPair=serde_json::from_value(json!({"in":{"presetIndex":8,"durationSeconds":0.8},"out":{"presetIndex":41,"durationSeconds":0.6}})).unwrap();
        let keys = motion_pair_keys(&clip, &pair, 1.0 / 30.0).unwrap();
        let mut rendered = clip.clone();
        rendered.keys = keys;
        assert!(rendered.value_at(KeyProperty::Opacity, 0.0).abs() < 1e-9);
        assert!((rendered.value_at(KeyProperty::Opacity, 0.5) - 1.0).abs() < 1e-9);
        assert!(rendered.value_at(KeyProperty::Opacity, 0.999).abs() < 1e-9);
        let short = Clip::blank("c2", "T1", ClipKind::Image, "picture", 0.0, 1.0);
        assert!(motion_pair_keys(&short, &pair, 1.0 / 30.0).is_err());
    }

    use super::*;
    #[test]
    fn smart_slots_are_native_bounded_and_preserve_the_neutral_transform() {
        let mut clip = Clip::blank("smart", "t", ClipKind::Image, "image", 0.0, 24.0);
        clip.scale = 1.3;
        clip.offset_y = 0.09;
        clip.rotation = 3.0;
        let pair:MotionPair=serde_json::from_value(json!({
            "in":{"presetIndex":46,"durationSeconds":10.0,"smart":true,"settings":{"smart_extra":{"rotation_degrees":8.0,"easing":4}}},
            "out":{"presetIndex":50,"durationSeconds":10.0,"smart":true,"settings":{"smart_extra":{"rotation_degrees":-5.0,"easing":7,"bezier":[0.42,0.0,0.58,1.0]}}}
        })).unwrap();
        let keys = motion_pair_keys(&clip, &pair, 1.0 / 30.0).unwrap();
        assert!(keys.len() <= 2048);
        assert!(
            keys.iter()
                .all(|k| k.value.is_finite() && (0.0..=1.0).contains(&k.at))
        );
        assert!(
            keys.iter()
                .any(|k| k.property == KeyProperty::Rotation && (k.value - 3.0).abs() < 1e-9)
        );
        assert!(
            keys.iter()
                .any(|k| k.property == KeyProperty::Rotation && (k.value - 3.0).abs() > 0.1)
        );
    }
    #[test]
    fn smart_catalogue_reads_saved_scales_and_extra_controls() {
        let prefs = json!({"animationPresetSettings":{
            "smart-motion.top-left":[1.0,1.25,1.05],
            "smart-motion.top-left.extra":{"rotation_degrees":8.0,"easing":7,"bezier":[0.2,0.1,0.8,0.9]}
        }});
        let settings = smart_motion_catalogue_settings(&prefs, 9).unwrap();
        assert_eq!(settings["middle_scale"], 1.25);
        assert_eq!(settings["smart_extra"]["rotation_degrees"], 8.0);
        assert!(settings.get("blur").is_none());
        assert!(
            smart_motion_override(smart_motion_saved_controls(&prefs, 9), Some(&settings)).is_ok()
        );
    }
    #[test]
    fn image_camera_moves_are_not_accepted_as_in_or_out_slots() {
        for index in 59..=61 {
            assert!(slot_preset(index).is_none());
        }
    }

    #[test]
    fn explicit_seconds_and_slot_speed_preserve_native_frame_timing() {
        let frame = 1.0 / 30.0;
        let clip = Clip::blank("c", "t", ClipKind::Image, "image", 0.0, 10.0);
        let preset = slot_preset(6).unwrap();
        let keys = timed_animation_keys(&clip, preset, frame, 1.0, Default::default()).unwrap();
        assert!((keys.last().unwrap().at * clip.duration - 1.0).abs() < 1e-9);
        let pair:MotionPair=serde_json::from_value(json!({"in":{"presetIndex":8,"durationSeconds":1.0,"settings":{"speed":2.0}},"out":{"presetIndex":43,"durationSeconds":0.5}})).unwrap();
        let keys = motion_pair_keys(&clip, &pair, frame).unwrap();
        assert!(keys.iter().any(
            |k| k.property == KeyProperty::Opacity && (k.at * clip.duration - 0.5).abs() < 1e-9
        ));
        assert!(keys.iter().any(
            |k| k.property == KeyProperty::Opacity && (k.at * clip.duration - 1.0).abs() < 1e-9
        ));
        for index in [0, 2, 3, 6, 7, 42] {
            let pair:MotionPair=serde_json::from_value(json!({"in":{"presetIndex":index,"durationSeconds":0.8},"out":{"presetIndex":index,"durationSeconds":0.6}})).unwrap();
            assert!(
                motion_pair_keys(&clip, &pair, frame).is_ok(),
                "native preset {index}"
            );
        }
        assert!(timed_animation_keys(&clip, preset, frame, 20.0, Default::default()).is_err());
    }
    #[test]
    fn transition_overrides_validate_native_controls() {
        let settings = json!({"direction":2,"softness":1.5,"speed":1.2});
        let (strength, params) =
            transition_overrides("concat.diagonal-wipe", Some(&settings), Some(&json!(0.6)))
                .unwrap();
        assert_eq!(strength, Some(0.6));
        assert_eq!(params["direction"], 2.0);
        assert_eq!(params["softness"], 1.5);
        for bad in [
            json!({"direction":1.5}),
            json!({"speed":5}),
            json!({"unknown":1}),
            json!({"intensity":50}),
        ] {
            assert!(transition_overrides("concat.diagonal-wipe", Some(&bad), None).is_err());
        }
        assert!(transition_overrides("concat.image-blend", Some(&settings), None).is_err());
        assert!(transition_overrides("concat.diagonal-wipe", None, Some(&json!(1.1))).is_err());
        assert!(
            transition_overrides("concat.cross-dissolve", Some(&json!({"speed":1.2})), None)
                .is_ok()
        );
        assert!(transition_overrides("concat.cross-dissolve", None, Some(&json!(0.5))).is_err());
        assert!(
            transition_overrides("concat.dip-to-color", Some(&json!({"dip_green":0.8})), None)
                .is_ok()
        );
        assert!(
            transition_overrides(
                "concat.blur-dissolve",
                Some(&json!({"strength":60,"softness":1.2})),
                None
            )
            .is_ok()
        );
    }
    #[test]
    fn headless_adaptive_config_requires_real_palette_before_apply() {
        let number = concat_project::canvas_preset::ACTIVE_PRESETS[0];
        let settings = json!({"background":"adaptive"});
        let config = canvas_config(number, Some(&settings)).unwrap();
        assert_eq!(config.background, "adaptive");
        assert!(config.adaptive_palette.is_none());
        assert!(canvas_override(number, Some(&settings)).is_err());
    }
    #[test]
    fn random_selection_is_repeatable_and_avoids_adjacent_repeats() {
        let pool = [1, 2, 3];
        let first = deterministic_pick(&pool, "fixed", "c1", None).unwrap();
        assert_eq!(deterministic_pick(&pool, "fixed", "c1", None), Some(first));
        assert_ne!(
            deterministic_pick(&pool, "fixed", "c2", Some(first)),
            Some(first)
        );
        assert_eq!(deterministic_pick(&[1], "fixed", "c1", Some(1)), Some(1));
        assert_eq!(deterministic_pick::<u32>(&[], "fixed", "c1", None), None);
        assert!(starred(
            &json!({"physicsMotionFavourites":["motion.push-in"]}),
            "physicsMotionFavourites",
            "motion.push-in"
        ));
        assert!(!starred(
            &json!({}),
            "physicsMotionFavourites",
            "motion.push-in"
        ));
    }
    #[test]
    fn saved_canvas_catalogue_settings_round_trip_without_protected_fields() {
        let rows = saved_catalogue("canvas", true).unwrap();
        assert!(!rows.as_array().unwrap().is_empty());
        for row in rows.as_array().unwrap() {
            let number = row["presetNumber"].as_u64().unwrap() as u32;
            let controls = &row["settings"];
            for key in [
                "version",
                "preset",
                "adaptivePalette",
                "bleedEdge",
                "headline",
                "badge",
            ] {
                assert!(controls.get(key).is_none(), "protected setting {key}");
            }
            let expected = canvas_config(number, None).unwrap();
            let actual = canvas_config(number, Some(controls)).unwrap();
            assert_eq!(
                serde_json::to_value(actual).unwrap(),
                serde_json::to_value(expected).unwrap()
            );
        }
    }
    #[test]
    fn adjust_partial_preserves_other_links_and_parameters() {
        let mut adjust = AppliedFilter::new("concat.adjust");
        adjust.params.insert("contrast".into(), 20.0);
        let other = AppliedFilter::new("concat.exposure");
        let next = adjustment_chain(
            &[adjust, other.clone()],
            &json!({"brightness":10,"gain":{"master":0.2},"red":[{"x":0,"y":0},{"x":1,"y":0.8}]}),
        )
        .unwrap();
        assert_eq!(next[0].params["contrast"], 20.0);
        assert_eq!(next[0].params["brightness"], 10.0);
        assert_eq!(next[0].params["gain.m"], 0.2);
        assert_eq!(next[1], other);
        assert!(adjustment_chain(&next, &json!({"temperature":100})).is_err());
        assert!(adjustment_chain(&next, &json!({"gain":{"x":1,"y":1}})).is_err());
        let reset = adjustment_chain(&next, &json!({"brightness":null,"red":null})).unwrap();
        assert!(!reset[0].params.contains_key("brightness"));
        assert!(!reset[0].params.contains_key("red.0.x"));
    }
    #[test]
    fn partial_title_style_keeps_existing_font_and_rejects_invalid_colors() {
        let mut base = TextStyle::default();
        base.font_family = "Hanken Grotesk".into();
        let edited = title_style(&base, &json!({"content":"Heading","color":"#ffcc00"})).unwrap();
        assert_eq!(edited.font_family, base.font_family);
        assert_eq!(edited.content, "Heading");
        assert!(title_style(&base, &json!({"color":"bad"})).is_err());
    }
}

#[cfg(test)]
mod project_overlay_catalogue_tests {
    use super::*;
    #[test]
    fn catalogue_distinguishes_bundled_and_project_only_png_assets() {
        let config = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let folder = project.path().join("overlay-assets");
        std::fs::create_dir_all(&folder).unwrap();
        let builtin = concat_project::overlay_assets::builtin_png("torn-paper").unwrap();
        std::fs::write(folder.join("torn-paper.png"), builtin).unwrap();
        let mut encoded = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut encoded, 2, 1);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().unwrap();
            writer
                .write_image_data(&[255, 0, 0, 255, 0, 255, 0, 128])
                .unwrap();
        }
        let custom_id = overlay_hash(&encoded);
        std::fs::write(folder.join(format!("{custom_id}.png")), &encoded).unwrap();
        let rows = project_overlay_asset_catalogue(config.path(), project.path()).unwrap();
        let bundled = rows
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == "torn-paper")
            .unwrap();
        assert_eq!(bundled["projectLocalAvailable"], true);
        assert!(
            bundled["availableIn"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v == "bundled")
        );
        assert!(
            bundled["availableIn"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v == "project-local")
        );
        let custom = rows
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == custom_id)
            .unwrap();
        assert_eq!(custom["availability"], "project-local");
        assert_eq!(custom["integrityStatus"], "verified");
        std::fs::write(folder.join("torn-paper.png"), b"corrupt local copy").unwrap();
        let fallback =
            portable_overlay_png_bytes(config.path(), project.path(), "torn-paper").unwrap();
        assert_eq!(fallback, builtin);
    }
}

#[cfg(test)]
mod scoped_target_filter_tests {
    use super::*;

    #[test]
    fn shared_target_filters_resolve_audio_text_selection_and_refusals() {
        let mut project = Project::new();
        let timeline = project.active_mut();
        let track_id = timeline
            .tracks
            .iter()
            .find(|track| track.visible)
            .expect("default visible track")
            .id
            .clone();
        timeline.clips.push(std::sync::Arc::new(Clip::blank(
            "audio-1",
            &track_id,
            ClipKind::Audio,
            "audio-source",
            0.0,
            4.0,
        )));
        timeline.clips.push(std::sync::Arc::new(Clip::blank(
            "text-1",
            &track_id,
            ClipKind::Text,
            "title-source",
            1.0,
            3.0,
        )));
        let editable = timeline
            .tracks
            .iter()
            .filter(|track| track.visible)
            .map(|track| track.id.as_str())
            .collect::<std::collections::HashSet<_>>();
        let selection = vec!["audio-1".to_owned()];
        let audio = resolve_scoped_targets(
            timeline,
            &selection,
            &editable,
            &json!({"target":{"kind":"audio","start":0.5,"end":2.0,"selectedOnly":true}}),
            &[ClipKind::Audio],
            |_| true,
            "audio",
        )
        .unwrap();
        assert_eq!(audio, vec!["audio-1"]);
        let text = resolve_scoped_targets(
            timeline,
            &[],
            &editable,
            &json!({"target":{"kind":"text","start":2.0,"end":3.0}}),
            &[ClipKind::Text],
            |_| true,
            "text",
        )
        .unwrap();
        assert_eq!(text, vec!["text-1"]);
        assert!(
            resolve_scoped_targets(
                timeline,
                &[],
                &editable,
                &json!({"clipIds":["missing"]}),
                &[ClipKind::Audio],
                |_| true,
                "audio"
            )
            .is_err()
        );
        assert!(
            resolve_scoped_targets(
                timeline,
                &[],
                &editable,
                &json!({"clipIds":["audio-1"]}),
                &[ClipKind::Text],
                |_| true,
                "text"
            )
            .is_err()
        );
        let locked = std::collections::HashSet::new();
        assert!(
            resolve_scoped_targets(
                timeline,
                &[],
                &locked,
                &json!({"clipIds":["audio-1"]}),
                &[ClipKind::Audio],
                |_| true,
                "audio"
            )
            .is_err()
        );
    }
}

#[cfg(test)]
mod audio_operation_tests {
    use super::*;

    fn audio_fixture() -> (Project, Vec<String>) {
        let mut project = Project::new();
        let timeline = project.active_mut();
        let track_id = timeline
            .tracks
            .iter()
            .find(|track| track.visible)
            .expect("default visible audio track")
            .id
            .clone();
        let mut clip = Clip::blank(
            "audio-1",
            &track_id,
            ClipKind::Audio,
            "audio-source",
            0.0,
            4.0,
        );
        clip.volume = 0.75;
        clip.fade_in = 0.1;
        clip.fade_out = 0.2;
        timeline.clips.push(std::sync::Arc::new(clip));
        (project, vec!["audio-1".to_owned()])
    }

    #[test]
    fn gain_changes_only_volume_and_matching_gain_is_a_noop() {
        let (project, ids) = audio_fixture();
        let commands = live_audio_commands(
            project.active(),
            &ids,
            &json!({"mode":"gain","volume":1.25}),
        )
        .unwrap();
        assert_eq!(commands.len(), 1);
        match &commands[0] {
            Command::UpdateClip { clip_id, patch } => {
                assert_eq!(clip_id, "audio-1");
                assert_eq!(patch.volume, Some(1.25));
                assert!(patch.fade_in.is_none());
                assert!(patch.fade_out.is_none());
            }
            other => panic!("unexpected audio gain command: {other:?}"),
        }
        assert!(
            live_audio_commands(
                project.active(),
                &ids,
                &json!({"mode":"gain","volume":0.75})
            )
            .unwrap()
            .is_empty()
        );
    }

    #[test]
    fn volume_keyframes_use_native_volume_keys_and_reject_duplicate_positions() {
        let (project, ids) = audio_fixture();
        let commands = live_audio_commands(
            project.active(),
            &ids,
            &json!({
                "mode":"keyframes",
                "keys":[{"at":0.0,"value":0.0},{"at":0.5,"value":1.2},{"at":1.0,"value":0.8}]
            }),
        )
        .unwrap();
        assert_eq!(commands.len(), 3);
        for command in &commands {
            assert!(matches!(command, Command::SetClipKey {
                clip_id, property:KeyProperty::Volume, ..
            } if clip_id == "audio-1"));
        }
        assert!(live_audio_commands(project.active(), &ids, &json!({
            "mode":"keyframes","keys":[{"at":0.5,"value":0.2},{"at":0.5000000001,"value":0.8}]
        })).is_err());
        assert!(
            live_audio_commands(
                project.active(),
                &ids,
                &json!({
                    "mode":"keyframes","keys":[{"at":1.1,"value":0.8}]
                })
            )
            .is_err()
        );
    }

    #[test]
    fn fades_update_only_the_requested_edge_and_reject_clip_overruns() {
        let (project, ids) = audio_fixture();
        let fade_in = live_audio_commands(
            project.active(),
            &ids,
            &json!({"mode":"fade_in","durationSeconds":0.6}),
        )
        .unwrap();
        assert_eq!(fade_in.len(), 1);
        match &fade_in[0] {
            Command::UpdateClip { patch, .. } => {
                assert_eq!(patch.fade_in, Some(0.6));
                assert!(patch.fade_out.is_none());
                assert!(patch.volume.is_none());
            }
            other => panic!("unexpected fade-in command: {other:?}"),
        }
        let fade_out = live_audio_commands(
            project.active(),
            &ids,
            &json!({"mode":"fade_out","durationSeconds":0.8}),
        )
        .unwrap();
        assert_eq!(fade_out.len(), 1);
        assert!(matches!(&fade_out[0], Command::UpdateClip {
            patch:ClipPatch { fade_out:Some(value), fade_in:None, volume:None, .. }, ..
        } if (*value - 0.8).abs() < 1e-9));
        assert!(
            live_audio_commands(
                project.active(),
                &ids,
                &json!({"mode":"fade_out","durationSeconds":4.1})
            )
            .is_err()
        );
    }
}
