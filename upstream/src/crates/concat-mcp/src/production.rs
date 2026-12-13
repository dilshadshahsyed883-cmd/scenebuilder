// SPDX-License-Identifier: AGPL-3.0-or-later
use crate::backend::Backend;
use concat_api::{ApiError, ErrorCode, Request};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
#[path = "hyperframes_render_lifecycle.rs"]
mod hyperframes_render_lifecycle;
#[path = "overlay_library.rs"]
pub mod overlay_library;
#[path = "smart_templates.rs"]
pub mod smart_templates;

pub fn revision(project: &Value) -> String {
    use std::hash::{Hash, Hasher};
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    project.to_string().hash(&mut hash);
    format!("{:016x}", hash.finish())
}
fn zip_action(name: &str) -> bool {
    matches!(
        name,
        "gpu_zip_prepare" | "gpu_zip_status" | "gpu_zip_cancel"
    )
}
fn narration_action(name: &str) -> bool {
    matches!(
        name,
        "narration_sections"
            | "narration_transcribe"
            | "narration_status"
            | "narration_read"
            | "narration_cancel"
            | "narration_export"
            | "narration_import"
            | "narration_normalization_preview"
    )
}
fn read_only(name: &str) -> bool {
    crate::capabilities::is_read_only(name)
}
#[path = "narration_page.rs"]
mod narration_page;
pub use narration_page::page as narration_page;
#[path = "narration_sync.rs"]
mod narration_sync;
fn builder_home_action(name: &str) -> bool {
    matches!(
        name,
        "c_builder_status"
            | "c_builder_execute"
            | "c_builder_cancel"
            | "c_builder_plan"
            | "c_builder_preview"
            | "c_builder_retry_used"
            | "c_builder_open_generated"
    )
}
fn project_home_action(name: &str) -> bool {
    matches!(
        name,
        "project_home_list" | "project_home_open" | "project_home_create"
    )
}
pub const MAX_BATCH_OPERATIONS: usize = 1024;
pub const MAX_CANDIDATE_BYTES: usize = 64 * 1024 * 1024;
pub use concat_api::native_production::MAX_BULK_CLIPS;
pub use narration_page::{MAX_NARRATION_OFFSET, MAX_NARRATION_PAGE};
pub const MAX_NATIVE_COMMANDS: usize = 512;
pub const MAX_BATCH_NATIVE_COMMANDS: usize = 8192;

/// Narrow allowlist, rather than arbitrary legacy edit_apply.
fn native_commands_schema() -> Value {
    let property =
        json!({"type":"string","enum":["scale","offsetX","offsetY","rotation","opacity","volume"]});
    let at = json!({"type":"number","minimum":0,"maximum":1});
    let clip = json!({"type":"string","minLength":1,"maxLength":128});
    let moves = json!({"type":"array","minItems":1,"maxItems":512,"items":{"type":"object","properties":{"clipId":clip,"trackId":clip,"start":{"type":"number","minimum":0}},"required":["clipId","trackId","start"],"additionalProperties":false}});
    json!({"type":"array","minItems":1,"maxItems":MAX_NATIVE_COMMANDS,"items":{"oneOf":[
        {"type":"object","properties":{"op":{"const":"setParentTransition"},"scopeId":{"oneOf":[{"type":"null"},clip]},"outgoingId":clip,"incomingId":clip,"transition":{"oneOf":[{"type":"null"},{"type":"object","properties":{"id":clip,"duration":{"type":"number","minimum":0.1,"maximum":86400},"intensity":{"type":"number","minimum":0,"maximum":1},"params":{"type":"object","maxProperties":64,"additionalProperties":{"type":"number"}}},"required":["id","duration"],"additionalProperties":false}]}}, "required":["op","scopeId","outgoingId","incomingId","transition"],"additionalProperties":false},
        {"type":"object","properties":{"op":{"const":"setCompoundGeometry"},"groupId":clip,"geometry":{"oneOf":[{"type":"null"},{"type":"object","properties":{"start":{"type":"number","minimum":0},"duration":{"type":"number","minimum":0.016666666666666666}},"required":["start","duration"],"additionalProperties":false}]}},"required":["op","groupId","geometry"],"additionalProperties":false},
        {"type":"object","properties":{"op":{"const":"retimeCompound"},"groupId":clip,"factor":{"type":"number","minimum":0.0625,"maximum":16}},"required":["op","groupId","factor"],"additionalProperties":false},
        {"type":"object","properties":{"op":{"const":"applyCompoundMotion"},"groupId":clip,"mode":{"enum":["preset","smart_preset","slots","clear","unified"]},"presetId":clip,"presetIndex":{"type":"integer","minimum":0,"maximum":58},"settings":{"type":"object"}},"required":["op","groupId","mode"],"additionalProperties":false},
        {"type":"object","properties":{"op":{"const":"applyCompoundEffect"},"groupId":clip,"mode":{"enum":["apply","remove"]},"presetId":clip,"settings":{"type":"object"}},"required":["op","groupId","mode","presetId"],"additionalProperties":false},
        {"type":"object","properties":{"op":{"const":"setCompoundStyle"},"groupId":clip,"style":{"oneOf":[{"type":"null"},{"type":"object","properties":{"scale":{"type":"number"},"offsetX":{"type":"number"},"offsetY":{"type":"number"},"rotation":{"type":"number"},"stretchX":{"type":"number"},"stretchY":{"type":"number"},"opacity":{"type":"number"},"keys":{"type":"array","maxItems":2048,"items":{"type":"object"}},"effects":{"type":"array","maxItems":128,"items":{"type":"object"}},"mask":{"oneOf":[{"type":"object"},{"type":"null"}]},"motion":{"oneOf":[{"type":"object"},{"type":"null"}]}},"additionalProperties":false}]}},"required":["op","groupId","style"],"additionalProperties":false},
        {"type":"object","properties":{"op":{"const":"setClipKey"},"clipId":clip,"property":property,"at":at,"value":{"type":"number"},"ease":{"type":"array","minItems":4,"maxItems":4,"items":{"type":"number"}}},"required":["op","clipId","property","at","value"],"additionalProperties":false},
        {"type":"object","properties":{"op":{"const":"clearClipKey"},"clipId":clip,"property":property,"at":at},"required":["op","clipId","property","at"],"additionalProperties":false},
        {"type":"object","properties":{"op":{"const":"setEffectKey"},"clipId":clip,"entry":{"type":"integer","minimum":0,"maximum":255},"key":clip,"at":at,"value":{"type":"number"},"ease":{"type":"array","minItems":4,"maxItems":4,"items":{"type":"number"}}},"required":["op","clipId","entry","key","at","value"],"additionalProperties":false},
        {"type":"object","properties":{"op":{"const":"clearEffectKey"},"clipId":clip,"entry":{"type":"integer","minimum":0,"maximum":255},"key":clip,"at":at},"required":["op","clipId","entry","key","at"],"additionalProperties":false},
        {"type":"object","properties":{"op":{"const":"clearEffectKeys"},"clipId":clip,"entry":{"type":"integer","minimum":0,"maximum":255},"key":clip},"required":["op","clipId","entry","key"],"additionalProperties":false},
        {"type":"object","properties":{"op":{"const":"setClipTransform"},"clipId":clip,"scale":{"type":"number","minimum":0.05,"maximum":8},"offsetX":{"type":"number","minimum":-3,"maximum":3},"offsetY":{"type":"number","minimum":-3,"maximum":3},"rotation":{"type":"number","minimum":-180,"maximum":180},"stretchX":{"type":"number","minimum":0.1,"maximum":10},"stretchY":{"type":"number","minimum":0.1,"maximum":10}},"required":["op","clipId"],"minProperties":3,"additionalProperties":false},
        {"type":"object","properties":{"op":{"const":"setClipSpeed"},"clipId":clip,"speed":{"type":"number","minimum":0.0625,"maximum":16}},"required":["op","clipId","speed"],"additionalProperties":false},
        {"type":"object","properties":{"op":{"const":"moveClips"},"moves":{"type":"array","minItems":1,"maxItems":MAX_BULK_CLIPS,"items":{"type":"object","properties":{"clipId":clip,"trackId":clip,"start":{"type":"number","minimum":0}},"required":["clipId","trackId","start"],"additionalProperties":false}}},"required":["op","moves"],"additionalProperties":false},
        {"type":"object","properties":{"op":{"const":"insertMedia"},"mediaId":clip,"trackId":clip,"tracks":{"type":"array","minItems":1,"maxItems":128,"items":clip},"lockedTracks":{"type":"array","maxItems":128,"items":clip},"time":{"type":"number","minimum":0},"overwrite":{"type":"boolean"},"linkedAudio":{"type":"boolean","description":"Opt into synchronized ripple insertion on explicitly included linked audio/video lanes."}},"required":["op","mediaId","trackId","tracks","lockedTracks","time","overwrite"],"additionalProperties":false},
        {"type":"object","properties":{"op":{"const":"dragClips"},"request":{"type":"object","properties":{"moves":moves,"mode":{"enum":["free","ripple"]},"duplicate":{"const":true},"magnetic":{"const":false},"lockedTracks":{"type":"array","maxItems":128,"items":clip}},"required":["moves","mode","duplicate"],"additionalProperties":false}},"required":["op","request"],"additionalProperties":false},
        {"type":"object","properties":{"op":{"const":"splitClips"},"clipIds":{"type":"array","minItems":1,"maxItems":512,"items":clip},"time":{"type":"number","minimum":0}},"required":["op","clipIds","time"],"additionalProperties":false},
        {"type":"object","properties":{"op":{"const":"removeClips"},"clipIds":{"type":"array","minItems":1,"maxItems":512,"items":clip},"ripple":{"type":"boolean"}},"required":["op","clipIds"],"additionalProperties":false},
        {"type":"object","properties":{"op":{"const":"trimClip"},"clipId":clip,"edge":{"type":"string","enum":["start","end"]},"delta":{"type":"number"},"ripple":{"type":"boolean"}},"required":["op","clipId","edge","delta"],"additionalProperties":false}
    ]}})
}
pub fn native_command_targets(commands: &Value) -> Result<Vec<String>, ApiError> {
    let contract = native_commands_schema();
    crate::schema::check(&contract, commands, &contract, "commands")
        .map_err(|_| ApiError::invalid("Invalid or unsupported native command"))?;
    let rows = commands
        .as_array()
        .ok_or_else(|| ApiError::invalid("Expected commands"))?;
    if rows.iter().any(|c| {
        matches!(
            c["op"].as_str(),
            Some(
                "setCompoundStyle"
                    | "applyCompoundMotion"
                    | "applyCompoundEffect"
                    | "retimeCompound"
                    | "setCompoundGeometry"
                    | "setParentTransition"
            )
        )
    }) {
        if rows.len() != 1 {
            return Err(ApiError::invalid(
                "Parent operations must be issued as a separate native command group",
            ));
        }
        if rows[0]["op"] == "setParentTransition" {
            if rows[0]["transition"].as_object().is_some_and(|object| {
                object
                    .keys()
                    .any(|key| !matches!(key.as_str(), "id" | "duration" | "intensity" | "params"))
                    || !object.contains_key("id")
                    || !object.contains_key("duration")
            }) {
                return Err(ApiError::invalid(
                    "Parent transition accepts only id, duration, intensity and params",
                ));
            }
            let transition: Option<concat_project::model::Transition> =
                serde_json::from_value(rows[0]["transition"].clone())
                    .map_err(|e| ApiError::invalid(e.to_string()))?;
            if let Some(value) = transition {
                concat_project::compound::validate_parent_transition(&value)
                    .map_err(|e| ApiError::invalid(e.to_string()))?;
            }
            return Ok(vec![]);
        }
        if rows[0]["op"] == "setCompoundGeometry" {
            let geometry: Option<concat_project::compound::CompoundGeometry> =
                serde_json::from_value(rows[0]["geometry"].clone())
                    .map_err(|e| ApiError::invalid(e.to_string()))?;
            if let Some(geometry) = geometry {
                geometry
                    .validate()
                    .map_err(|e| ApiError::invalid(e.to_string()))?;
            }
            return Ok(vec![]);
        }
        let style: Option<concat_project::compound::CompoundStyle> =
            serde_json::from_value(rows[0]["style"].clone())
                .map_err(|e| ApiError::invalid(e.to_string()))?;
        if let Some(style) = style {
            style
                .validate()
                .map_err(|e| ApiError::invalid(e.to_string()))?;
        }
        return Ok(vec![]);
    }
    let mut ids = std::collections::BTreeSet::new();
    for command in rows {
        if command["op"] == "insertMedia" {
            continue;
        }
        if matches!(command["op"].as_str(), Some("moveClips" | "dragClips")) {
            let mut seen = HashSet::new();
            let moves = if command["op"] == "dragClips" {
                &command["request"]["moves"]
            } else {
                &command["moves"]
            };
            for item in moves
                .as_array()
                .ok_or_else(|| ApiError::invalid("Expected moves"))?
            {
                let id = item["clipId"]
                    .as_str()
                    .ok_or_else(|| ApiError::invalid("Invalid clip ID"))?;
                if !seen.insert(id) {
                    return Err(ApiError::invalid("Duplicate move target"));
                }
                ids.insert(id.to_owned());
            }
        } else if matches!(command["op"].as_str(), Some("splitClips" | "removeClips")) {
            let mut seen = HashSet::new();
            for value in command["clipIds"]
                .as_array()
                .ok_or_else(|| ApiError::invalid("Expected child IDs"))?
            {
                let id = value
                    .as_str()
                    .ok_or_else(|| ApiError::invalid("Invalid child ID"))?;
                if !seen.insert(id) {
                    return Err(ApiError::invalid("Duplicate child ID"));
                }
                ids.insert(id.to_owned());
            }
        } else {
            ids.insert(
                command["clipId"]
                    .as_str()
                    .ok_or_else(|| ApiError::invalid("Invalid clip ID"))?
                    .to_owned(),
            );
        }
    }
    if ids.len() > MAX_BULK_CLIPS {
        return Err(ApiError::invalid(
            "Native command group exceeds 8192 targets",
        ));
    }
    Ok(ids.into_iter().collect())
}

fn pacing_schema() -> Value {
    let id = json!({"type":"string","minLength":1,"maxLength":128});
    json!({"type":"object","properties":{"action":{"const":"visual_pacing"},"sourceClipId":id,"trackId":id,
        "spans":{"type":"array","minItems":1,"maxItems":512,"items":{"type":"object","properties":{
            "clipId":id,"duration":{"type":"number","minimum":0.016666666666666666,"maximum":14400}
        },"required":["clipId","duration"],"additionalProperties":false}}},
        "required":["action","sourceClipId","trackId","spans"],"additionalProperties":false})
}
pub fn validate_pacing(op: &Value) -> Result<(), ApiError> {
    let contract = pacing_schema();
    crate::schema::check(&contract, op, &contract, "visual pacing")
        .map_err(|_| ApiError::invalid("Invalid visual pacing operation"))?;
    let mut seen = HashSet::new();
    for row in op["spans"]
        .as_array()
        .ok_or_else(|| ApiError::invalid("Missing pacing spans"))?
    {
        let id = row["clipId"]
            .as_str()
            .ok_or_else(|| ApiError::invalid("Invalid pacing clip ID"))?;
        if !seen.insert(id) || op["sourceClipId"] == id {
            return Err(ApiError::invalid(
                "Duplicate visual clip or narration source in pacing targets",
            ));
        }
    }
    Ok(())
}

fn text_operation_schema() -> Value {
    let accent = json!({"type":["object","null"],"properties":{
        "kind":{"type":"integer","minimum":0,"maximum":3},"color":{"type":"string"},
        "width":{"type":"number","minimum":0.01,"maximum":1},"height":{"type":"number","minimum":0.002,"maximum":1},
        "spacing":{"type":"number","minimum":0,"maximum":0.2},"offsetX":{"type":"number","minimum":-0.5,"maximum":0.5},
        "offsetY":{"type":"number","minimum":-0.5,"maximum":0.5},"opacity":{"type":"number","minimum":0,"maximum":1},
        "feather":{"type":"number","minimum":0,"maximum":1}},"additionalProperties":false});
    let style = json!({"type":"object","minProperties":1,"properties":{
        "decoration":accent,"backdrop":accent,"backgroundFit":{"type":"boolean"},
        "content":{"type":"string","minLength":1,"maxLength":8192},"fontFamily":{"type":"string","minLength":1,"maxLength":256},
        "fontSize":{"type":"number","minimum":0.01,"maximum":1,"description":"Normalized cap height as a fraction of timeline height."},
        "fontSizePx":{"type":"number","minimum":6,"maximum":16384,"description":"Absolute pixel cap height; mutually exclusive with fontSize, resolved against active timeline height, and must meet the native 0.005 frame-height minimum."},
        "fontWeight":{"type":"number","minimum":100,"maximum":900},
        "italic":{"type":"boolean"},"color":{"type":"string"},"align":{"enum":["left","center","right"]},
        "opacity":{"type":"number","minimum":0,"maximum":1},"strokeWidth":{"type":"number","minimum":0,"maximum":1},
        "strokeColor":{"type":"string"},"shadow":{"type":"boolean"},"background":{"type":"string"},
        "backgroundRadius":{"type":"number","minimum":0,"maximum":1},
        "backgroundPaddingX":{"type":"number","minimum":0,"maximum":1},"backgroundPaddingY":{"type":"number","minimum":0,"maximum":1},
        "lineHeight":{"type":"number","minimum":0.5,"maximum":10},"tracking":{"type":"number","minimum":-1,"maximum":1},
        "maxWidth":{"type":"number","minimum":0,"maximum":1},"maxHeight":{"type":"number","minimum":0,"maximum":1}
    },"additionalProperties":false});
    let ids = json!({"type":"array","minItems":1,"maxItems":MAX_BULK_CLIPS,"items":{"type":"string","minLength":1,"maxLength":128}});
    let transform = json!({"type":"object","minProperties":1,"properties":{
        "scale":{"type":"number","minimum":0.05,"maximum":8},"offsetX":{"type":"number","minimum":-3,"maximum":3},
        "offsetY":{"type":"number","minimum":-3,"maximum":3},"rotation":{"type":"number","minimum":-180,"maximum":180}
    },"additionalProperties":false});
    let keys = json!({"type":"array","minItems":1,"maxItems":128,"items":{"type":"object","properties":{
        "property":{"enum":["scale","offsetX","offsetY","rotation","opacity"]},
        "at":{"type":"number","minimum":0,"maximum":1},"value":{"type":"number"},
        "ease":{"type":"array","minItems":4,"maxItems":4,"items":{"type":"number"}}
    },"required":["property","at","value"],"additionalProperties":false}});
    let target = json!({"type":"object","properties":{
        "kind":{"type":"string","const":"text"},"trackId":{"type":"string","minLength":1,"maxLength":128},
        "start":{"type":"number","minimum":0},"end":{"type":"number","minimum":0},
        "selectedOnly":{"type":"boolean","const":true}
    },"additionalProperties":false,"minProperties":1,
        "description":"Shared target filter: authored text kind, visible/unlocked track, time overlap and optional GUI selection."});
    let compound = json!({"type":"string","minLength":1,"maxLength":128,
        "description":"Required when editing/removing a title inside a compound; scopes the operation to that parent's children. Text grouping inside compounds is refused."});
    json!({"oneOf":[
        {"type":"object","properties":{"action":{"const":"text_add"},"trackId":{"type":"string","minLength":1,"maxLength":128},
            "start":{"type":"number","minimum":0},"duration":{"type":"number","minimum":0.017,"maximum":14400},
            "style":style,"transform":transform,"keys":keys},"required":["action","trackId","start","duration","style"],"additionalProperties":false},
        {"type":"object","properties":{"action":{"const":"text_edit"},"clipIds":ids,"target":target,"compoundGroupId":compound,"style":style,"transform":transform,"keys":keys,"replaceMotion":{"type":"boolean","description":"Explicitly replace existing title transform/opacity keyframes; default false."},"start":{"type":"number","minimum":0,"maximum":14400},"duration":{"type":"number","minimum":0.017,"maximum":14400},"trackId":{"type":"string","minLength":1,"maxLength":128}},
            "required":["action"],"additionalProperties":false},
        {"type":"object","properties":{"action":{"const":"text_remove"},"clipIds":ids,"target":target,"compoundGroupId":compound},"required":["action"],"additionalProperties":false},
        {"type":"object","properties":{"action":{"type":"string","const":"text_group"},"clipIds":{"type":"array","minItems":2,"maxItems":32,"items":{"type":"string","minLength":1,"maxLength":128}},"target":target},"required":["action"],"additionalProperties":false}
    ]})
}
/// Bound the actual native work, including user-provided layer keyframes.
pub fn overlay_operation_cost(op: &Value) -> usize {
    if op["action"] == "overlay_group" {
        if op["mode"] != "parameters" {
            return 512;
        }
        return op["parameters"].as_array().map_or(512, |rows| {
            rows.iter()
                .map(|row| {
                    if row["field"] == "motionStyle" {
                        let keys = row["value"]
                            .as_str()
                            .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
                            .and_then(|value| value["keys"].as_array().map(Vec::len))
                            .unwrap_or(0);
                        3usize.saturating_add(keys)
                    } else if row["field"] == "mediaId" {
                        2
                    } else {
                        1
                    }
                })
                .fold(1usize, usize::saturating_add)
        });
    }
    let parent_cost = std::iter::once(&op["parentStyle"])
        .chain(
            op["compoundHierarchy"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|g| &g["style"]),
        )
        .map(|parent| {
            parent["keys"]
                .as_array()
                .map_or(0, Vec::len)
                .saturating_add(parent["motion"]["keys"].as_array().map_or(0, Vec::len))
                .saturating_add(parent["effects"].as_array().map_or(0, |chain| {
                    chain
                        .iter()
                        .map(|e| {
                            1usize
                                .saturating_add(e["params"].as_object().map_or(0, |p| p.len()))
                                .saturating_add(e["keys"].as_object().map_or(0, |runs| {
                                    runs.values()
                                        .map(|r| r.as_array().map_or(0, Vec::len))
                                        .sum::<usize>()
                                }))
                        })
                        .sum::<usize>()
                }))
        })
        .fold(0usize, usize::saturating_add)
        .saturating_add(
            op["compoundHierarchy"]
                .as_array()
                .map_or(0, |g| g.len().saturating_mul(24)),
        );
    op["layers"]
        .as_array()
        .map_or(512, |layers| {
            layers
                .iter()
                .map(|l| {
                    let effects = l["videoEffects"].as_array().map_or(0, |chain| {
                        chain
                            .iter()
                            .map(|e| {
                                1usize
                                    .saturating_add(e["params"].as_object().map_or(0, |p| p.len()))
                                    .saturating_add(e["keys"].as_object().map_or(0, |runs| {
                                        runs.values()
                                            .map(|r| r.as_array().map_or(0, Vec::len))
                                            .sum::<usize>()
                                    }))
                            })
                            .sum::<usize>()
                    });
                    26usize
                        .saturating_add(l["keys"].as_array().map_or(0, Vec::len))
                        .saturating_add(effects)
                        .saturating_add(if l.get("assetId").is_some() { 1 } else { 0 })
                })
                .sum::<usize>()
                .saturating_add(32)
        })
        .saturating_add(parent_cost)
        .saturating_add(
            if op.get("backgroundGradient").is_some() && op.get("backgroundMediaId").is_none() {
                1
            } else {
                0
            },
        )
}
pub fn validate_overlay_operation(op: &Value) -> Result<(), ApiError> {
    let contract = if op["action"] == "overlay_group" {
        concat_api::native_production::overlay_group_schema()
    } else {
        concat_api::native_production::overlay_operation_schema()
    };
    crate::schema::check(&contract, op, &contract, "overlay operation")
        .map_err(|_| ApiError::invalid("Invalid overlay operation"))?;
    if let Some(style) = op.get("parentStyle") {
        if !op["layers"]
            .as_array()
            .is_some_and(|layers| layers.len() >= 2)
        {
            return Err(ApiError::invalid(
                "Portable compound appearance requires at least two explicit overlay layers",
            ));
        }
        concat_api::native_production::portable_overlay_parent(style)?;
    }
    concat_api::native_production::portable_overlay_hierarchy(op)?;
    Ok(())
}
pub fn validate_text_operation(op: &Value) -> Result<(), ApiError> {
    let contract = text_operation_schema();
    crate::schema::check(&contract, op, &contract, "text operation")
        .map_err(|_| ApiError::invalid("Invalid text operation"))?;
    if !matches!(op["action"].as_str(), Some("text_add"))
        && op.get("clipIds").is_none()
        && op.get("target").is_none()
    {
        return Err(ApiError::invalid(
            "Supply clipIds or a target filter for this text operation",
        ));
    }
    if op.get("target").is_some()
        && op["target"]["kind"]
            .as_str()
            .is_some_and(|kind| kind != "text")
    {
        return Err(ApiError::invalid(
            "Text operations only accept kind=text target filters",
        ));
    }
    Ok(())
}
fn custom_text(c: &Value) -> bool {
    c["kind"] == "text"
        && c.get("canvasOwner").is_none()
        && c.get("gpuCaptionSource").is_none()
        && c.get("captionWords").is_none()
        && c["captionPresetHidden"].as_bool() != Some(true)
        && c["text"]["karaoke"].as_bool() != Some(true)
        && c["text"]["karaokeWords"]
            .as_array()
            .is_none_or(|a| a.is_empty())
}

fn shared_builder_action(name: &str) -> bool {
    matches!(
        name,
        "c_builder_headless_inspect" | "c_builder_headless_generate"
    )
}
fn background_music_settings_schema() -> Value {
    json!({"type":"object","additionalProperties":false,
        "description":"Shared music.mp3 controls. Volumes are linear gains: 0.15 means 15%. Missing music is optional. Omit musicSettings to use current GUI settings (Live) or enabled/15%/5% defaults (Headless).",
        "properties":{"enabled":{"type":"boolean"},
            "normalVolume":{"type":"number","minimum":0,"maximum":1},
            "supportingVolume":{"type":"number","minimum":0,"maximum":1}},
        "required":["enabled","normalVolume","supportingVolume"]})
}
fn animation_settings_schema() -> Value {
    let n = |min: f64, max: f64| json!({"type":"number","minimum":min,"maximum":max});
    let anchor = json!({"type":"array","minItems":2,"maxItems":2,"items":n(-0.45,0.45)});
    let nullable_anchor = json!({"anyOf":[anchor.clone(),{"type":"null"}]});
    let controls = json!({"type":"object","minProperties":1,"additionalProperties":false,"properties":{
        "strength":n(0.0,2.0),"speed":n(0.25,3.0),"intensity":n(0.2,2.0),
        "duration":n(0.1,1.0),"duration_seconds":n(0.000001,3600.0),"auto_fit":{"type":"boolean"},
        "start_scale":n(0.05,2.0),"middle_scale":n(0.5,2.0),"end_scale":n(0.05,2.0),"peak_time":n(0.2,0.8),
        "entry_seconds":n(0.000001,3600.0),"hold_seconds":n(0.0,3600.0),"exit_seconds":n(0.000001,3600.0),
        "focus_middle":anchor,"focus_hold_seconds":n(0.0,3600.0),"delay_seconds":n(0.0,3600.0),
        "blur":n(0.0,1.0),"corners":n(0.0,0.2),"reverse":{"type":"boolean"},
        "start_anchor":nullable_anchor.clone(),"end_anchor":nullable_anchor,"easing":{"type":"string","enum":["Linear","Smooth","Cinematic"]},
        "seed":{"type":"integer","minimum":0,"maximum":9007199254740991u64},
        "smart_extra":{"type":"object","minProperties":1,"additionalProperties":false,"properties":{"rotation_degrees":n(-45.0,45.0),"easing":{"type":"integer","minimum":0,"maximum":7},"bezier":{"type":"array","minItems":4,"maxItems":4,"items":n(0.0,1.0)}}}
    }});
    let mut phase_controls = controls.clone();
    if let Some(p) = phase_controls["properties"].as_object_mut() {
        for key in [
            "duration",
            "duration_seconds",
            "auto_fit",
            "blur",
            "corners",
        ] {
            p.remove(key);
        }
    }
    let slot = json!({"anyOf":[{"type":"null"},{"type":"object","additionalProperties":false,
        "required":["presetIndex"],"properties":{"presetIndex":{"type":"integer","minimum":0,"maximum":58},
        "durationSeconds":n(0.1,3600.0),"smart":{"type":"boolean"},"settings":phase_controls}}]});
    json!({"description":"Automatic unified authoring: supply phase in/out/combo. Former modes accept their settings as adapters; timing and amplitude are determined by the native engine. Omit a slot to retain it; null removes it. Explicit legacy remove clears all generated motion; unified_remove clears only the requested phase.",
        "anyOf":[controls,{"type":"object","minProperties":1,"additionalProperties":false,"properties":{"in":slot.clone(),"out":slot.clone(),"combo":slot}},{"type":"object","required":["phase"],"additionalProperties":false,"properties":{"phase":{"enum":["in","out","combo"]}}}]})
}

fn set_schema_unit(schema: &mut Value, pointer: &str, unit: &str) {
    if let Some(parameter) = schema.pointer_mut(pointer) {
        parameter["unit"] = json!(unit);
    }
}

fn annotate_overlay_layer_units(schema: &mut Value) {
    fn walk(node: &mut Value) {
        for (field, unit) in [
            ("offsetX", "normalized_frame_offset"),
            ("offsetY", "normalized_frame_offset"),
            ("scale", "scale_multiplier"),
            ("stretchX", "stretch_multiplier"),
            ("stretchY", "stretch_multiplier"),
            ("rotation", "degrees"),
            ("opacity", "normalized_opacity_0_to_1"),
            ("textOpacity", "normalized_opacity_0_to_1"),
            ("startFraction", "normalized_layer_progress_0_to_1"),
            ("endFraction", "normalized_layer_progress_0_to_1"),
            ("fontSize", "normalized_frame_height_fraction"),
            ("lineHeight", "line_height_multiplier"),
            ("maxWidth", "normalized_frame_fraction_0_to_1"),
            ("maxHeight", "normalized_frame_fraction_0_to_1"),
            ("width", "normalized_frame_fraction_0_to_1"),
            ("height", "normalized_frame_fraction_0_to_1"),
            ("size", "normalized_frame_fraction_0_to_1"),
            ("strokeWidth", "normalized_frame_fraction_0_to_1"),
            ("cornerRadius", "normalized_frame_fraction_0_to_1"),
            ("feather", "normalized_fraction_0_to_1"),
            ("expansion", "normalized_fraction_minus_1_to_1"),
            ("roundness", "normalized_fraction_0_to_1"),
            ("spacing", "normalized_frame_fraction"),
        ] {
            set_schema_unit(node, &format!("/properties/{field}"), unit);
        }
        for field in ["left", "top", "right", "bottom"] {
            set_schema_unit(
                node,
                &format!("/properties/crop/properties/{field}"),
                "normalized_crop_fraction_0_to_1",
            );
        }
        for field in ["x", "y", "width", "height"] {
            set_schema_unit(
                node,
                &format!("/properties/mask/properties/{field}"),
                "mask_relative_picture_fraction",
            );
        }
        set_schema_unit(node, "/properties/mask/properties/rotation", "degrees");
        set_schema_unit(
            node,
            "/properties/mask/properties/opacity",
            "normalized_opacity_0_to_1",
        );
        set_schema_unit(
            node,
            "/properties/mask/properties/feather",
            "normalized_fraction_0_to_1",
        );
        set_schema_unit(
            node,
            "/properties/keys/items/properties/at",
            "normalized_layer_progress_0_to_1",
        );
        set_schema_unit(
            node,
            "/properties/videoEffects/items/properties/params",
            "effect_catalogue_parameter_units",
        );
        if let Some(fields) = node.as_object_mut() {
            for value in fields.values_mut() {
                walk(value);
            }
        } else if let Some(items) = node.as_array_mut() {
            for value in items {
                walk(value);
            }
        }
    }
    walk(schema);
}

fn annotate_native_command_units(schema: &mut Value) {
    fn walk(node: &mut Value) {
        let operation = node
            .pointer("/properties/op/const")
            .and_then(Value::as_str)
            .map(str::to_owned);
        if let Some(operation) = operation {
            match operation.as_str() {
                "setClipKey" | "setEffectKey" | "setParentKey" => {
                    set_schema_unit(node, "/properties/at", "normalized_progress_0_to_1");
                }
                "setClipTransform" => {
                    set_schema_unit(node, "/properties/scale", "scale_multiplier");
                    set_schema_unit(node, "/properties/offsetX", "normalized_frame_offset");
                    set_schema_unit(node, "/properties/offsetY", "normalized_frame_offset");
                    set_schema_unit(node, "/properties/rotation", "degrees");
                    set_schema_unit(node, "/properties/stretchX", "stretch_multiplier");
                    set_schema_unit(node, "/properties/stretchY", "stretch_multiplier");
                }
                "setClipSpeed" => set_schema_unit(node, "/properties/speed", "speed_multiplier"),
                "moveClips" => set_schema_unit(
                    node,
                    "/properties/moves/items/properties/start",
                    "timeline_seconds",
                ),
                "dragClips" => set_schema_unit(
                    node,
                    "/properties/request/properties/moves/items/properties/start",
                    "timeline_seconds",
                ),
                "trimClip" => set_schema_unit(node, "/properties/delta", "seconds"),
                "splitClips" => set_schema_unit(node, "/properties/time", "timeline_seconds"),
                "insertMedia" => set_schema_unit(node, "/properties/time", "timeline_seconds"),
                "setCompoundGeometry" => {
                    set_schema_unit(
                        node,
                        "/properties/geometry/properties/start",
                        "timeline_seconds",
                    );
                    set_schema_unit(node, "/properties/geometry/properties/duration", "seconds");
                }
                "retimeCompound" => set_schema_unit(node, "/properties/factor", "speed_multiplier"),
                "setParentTransition" => {
                    set_schema_unit(
                        node,
                        "/properties/transition/properties/duration",
                        "seconds",
                    );
                    set_schema_unit(
                        node,
                        "/properties/transition/properties/intensity",
                        "normalized_strength_0_to_1",
                    );
                }
                "applyCompoundMotion" => set_schema_unit(
                    node,
                    "/properties/settings",
                    "native_animation_parameter_units",
                ),
                "applyCompoundEffect" => set_schema_unit(
                    node,
                    "/properties/settings",
                    "native_effect_catalogue_parameter_units",
                ),
                "setCompoundStyle" => {
                    set_schema_unit(
                        node,
                        "/properties/style/properties/scale",
                        "scale_multiplier",
                    );
                    set_schema_unit(
                        node,
                        "/properties/style/properties/offsetX",
                        "normalized_frame_offset",
                    );
                    set_schema_unit(
                        node,
                        "/properties/style/properties/offsetY",
                        "normalized_frame_offset",
                    );
                    set_schema_unit(node, "/properties/style/properties/rotation", "degrees");
                    set_schema_unit(
                        node,
                        "/properties/style/properties/stretchX",
                        "stretch_multiplier",
                    );
                    set_schema_unit(
                        node,
                        "/properties/style/properties/stretchY",
                        "stretch_multiplier",
                    );
                }
                _ => {}
            }
        }
        if let Some(fields) = node.as_object_mut() {
            for value in fields.values_mut() {
                walk(value);
            }
        } else if let Some(items) = node.as_array_mut() {
            for value in items {
                walk(value);
            }
        }
    }
    walk(schema);
}

fn annotate_parameter_units(name: &str, schema: &mut Value) {
    match name {
        "compositing_inspect" => {
            for field in ["time", "startTime", "endTime"] {
                set_schema_unit(schema, &format!("/properties/{field}"), "timeline_seconds");
            }
            set_schema_unit(schema, "/properties/maxLayers", "layer_count");
        }
        "framing_plan" => {
            for field in ["sourceWidth", "sourceHeight", "canvasWidth", "canvasHeight"] {
                set_schema_unit(schema, &format!("/properties/{field}"), "pixels");
            }
            for field in ["cropLeft", "cropTop", "cropRight", "cropBottom"] {
                set_schema_unit(
                    schema,
                    &format!("/properties/{field}"),
                    "normalized_source_crop_fraction_0_to_1",
                );
            }
            set_schema_unit(schema, "/properties/rotationDegrees", "degrees");
            set_schema_unit(
                schema,
                "/properties/focalX",
                "normalized_cropped_picture_fraction_0_to_1",
            );
            set_schema_unit(
                schema,
                "/properties/focalY",
                "normalized_cropped_picture_fraction_0_to_1",
            );
        }
        "mask_geometry" => {
            for field in [
                "sourceWidth",
                "sourceHeight",
                "canvasWidth",
                "canvasHeight",
                "canvasOffsetXPx",
                "canvasOffsetYPx",
            ] {
                set_schema_unit(schema, &format!("/properties/{field}"), "pixels");
            }
            for field in ["cropLeft", "cropTop", "cropRight", "cropBottom"] {
                set_schema_unit(
                    schema,
                    &format!("/properties/{field}"),
                    "normalized_source_crop_fraction_0_to_1",
                );
            }
            set_schema_unit(schema, "/properties/effectiveScaleX", "scale_multiplier");
            set_schema_unit(schema, "/properties/effectiveScaleY", "scale_multiplier");
            set_schema_unit(schema, "/properties/clipRotationDegrees", "degrees");
        }
        "text_placement_plan" => {
            for field in ["width", "height", "margin"] {
                set_schema_unit(
                    schema,
                    &format!("/properties/{field}"),
                    "normalized_frame_fraction_0_to_1",
                );
            }
            set_schema_unit(
                schema,
                "/properties/protectedFrames/items/properties/time",
                "timeline_seconds",
            );
            for field in ["x", "y", "width", "height"] {
                set_schema_unit(
                    schema,
                    &format!(
                        "/properties/protectedFrames/items/properties/regions/items/properties/{field}"
                    ),
                    "normalized_frame_fraction_0_to_1",
                );
            }
        }
        "batch_edit" => set_schema_unit(schema, "/properties/minimumFontSizePx", "pixels"),
        "bulk_animation" => {
            set_schema_unit(schema, "/properties/durationSeconds", "seconds");
            set_schema_unit(
                schema,
                "/properties/settings",
                "native_animation_parameter_units",
            );
        }
        "bulk_transition" => {
            set_schema_unit(schema, "/properties/duration", "seconds");
            set_schema_unit(
                schema,
                "/properties/intensity",
                "normalized_strength_0_to_1",
            );
            set_schema_unit(
                schema,
                "/properties/settings",
                "preset_catalogue_parameter_units",
            );
        }
        "bulk_effects" => set_schema_unit(
            schema,
            "/properties/settings",
            "preset_catalogue_parameter_units",
        ),
        "bulk_color" => set_schema_unit(
            schema,
            "/properties/settings",
            "native_adjustment_catalogue_parameter_units",
        ),
        "bulk_adjustment" => {
            set_schema_unit(schema, "/properties/at", "normalized_clip_progress_0_to_1");
            set_schema_unit(
                schema,
                "/properties/focalX",
                "normalized_cropped_picture_fraction_0_to_1",
            );
            set_schema_unit(
                schema,
                "/properties/focalY",
                "normalized_cropped_picture_fraction_0_to_1",
            );
            set_schema_unit(
                schema,
                "/properties/settings",
                "native_adjustment_parameter_units",
            );
            set_schema_unit(
                schema,
                "/properties/settings/properties/scale",
                "scale_multiplier",
            );
            set_schema_unit(
                schema,
                "/properties/settings/properties/x",
                "normalized_frame_offset",
            );
            set_schema_unit(
                schema,
                "/properties/settings/properties/y",
                "normalized_frame_offset",
            );
            set_schema_unit(
                schema,
                "/properties/settings/properties/rotation",
                "degrees",
            );
            set_schema_unit(
                schema,
                "/properties/settings/properties/opacity",
                "normalized_opacity_0_to_1",
            );
        }
        "bulk_canvas" => {
            set_schema_unit(schema, "/properties/presetNumber", "catalogue_index");
            set_schema_unit(
                schema,
                "/properties/settings",
                "native_canvas_parameter_units",
            );
            set_schema_unit(
                schema,
                "/properties/settings/properties/pictureSize",
                "percent",
            );
            for field in ["x", "y", "width", "height"] {
                set_schema_unit(
                    schema,
                    &format!("/properties/settings/properties/foreground/properties/{field}"),
                    "normalized_frame_fraction_0_to_1",
                );
            }
        }
        "text_add" | "text_edit" => {
            set_schema_unit(schema, "/properties/start", "timeline_seconds");
            set_schema_unit(schema, "/properties/duration", "seconds");
            set_schema_unit(schema, "/properties/style/properties/fontSizePx", "pixels");
            set_schema_unit(
                schema,
                "/properties/style/properties/fontSize",
                "normalized_frame_height_fraction",
            );
            set_schema_unit(
                schema,
                "/properties/style/properties/lineHeight",
                "line_height_multiplier",
            );
            set_schema_unit(
                schema,
                "/properties/transform/properties/scale",
                "scale_multiplier",
            );
            set_schema_unit(
                schema,
                "/properties/transform/properties/offsetX",
                "normalized_frame_offset",
            );
            set_schema_unit(
                schema,
                "/properties/transform/properties/offsetY",
                "normalized_frame_offset",
            );
            set_schema_unit(
                schema,
                "/properties/transform/properties/rotation",
                "degrees",
            );
            set_schema_unit(
                schema,
                "/properties/keys/items/properties/at",
                "normalized_clip_progress_0_to_1",
            );
        }
        "caption_configure" => {
            set_schema_unit(schema, "/properties/fontSizePx", "pixels");
            set_schema_unit(schema, "/properties/wordSpacingPx", "pixels");
            set_schema_unit(schema, "/properties/lineSpacing", "line_height_multiplier");
            set_schema_unit(schema, "/properties/maxLines", "line_count");
            set_schema_unit(schema, "/properties/wordGroup/properties/min", "word_count");
            set_schema_unit(schema, "/properties/wordGroup/properties/max", "word_count");
        }
        "caption_preset_library" => {
            set_schema_unit(schema, "/properties/wordGroup/properties/min", "word_count");
            set_schema_unit(schema, "/properties/wordGroup/properties/max", "word_count");
        }
        "sfx_add" => {
            set_schema_unit(schema, "/properties/start", "timeline_seconds");
            set_schema_unit(schema, "/properties/volume", "linear_gain");
        }
        "visual_pacing" => {
            set_schema_unit(
                schema,
                "/properties/spans/items/properties/duration",
                "seconds",
            );
        }
        "overlay_add" => {
            for field in [
                "start",
                "duration",
                "fadeIn",
                "fadeOut",
                "motionInSeconds",
                "motionOutSeconds",
            ] {
                set_schema_unit(schema, &format!("/properties/{field}"), "seconds");
            }
            set_schema_unit(schema, "/properties/backgroundBlurRadius", "pixels");
            set_schema_unit(
                schema,
                "/properties/backgroundOpacity",
                "normalized_opacity_0_to_1",
            );
            set_schema_unit(
                schema,
                "/properties/motionStrength",
                "normalized_strength_0_to_1",
            );
            for pointer in [
                "/properties/layers",
                "/properties/parentStyle",
                "/properties/compoundHierarchy",
            ] {
                if let Some(node) = schema.pointer_mut(pointer) {
                    annotate_overlay_layer_units(node);
                }
            }
        }
        "overlay_group" => {
            set_schema_unit(schema, "/properties/offsetX", "normalized_frame_offset");
            set_schema_unit(schema, "/properties/offsetY", "normalized_frame_offset");
            set_schema_unit(schema, "/properties/scaleFactor", "scale_multiplier");
            set_schema_unit(schema, "/properties/rotation", "degrees");
            set_schema_unit(schema, "/properties/opacityFactor", "opacity_multiplier");
        }
        "overlay_gradient_edit" | "overlay_asset_prepare" => {
            set_schema_unit(schema, "/properties/gradient/properties/angle", "degrees");
        }
        "adjustment_layer_add" => {
            set_schema_unit(schema, "/properties/start", "timeline_seconds");
            set_schema_unit(schema, "/properties/duration", "seconds");
        }
        "native_commands" => {
            if let Some(commands) = schema.pointer_mut("/properties/commands") {
                annotate_native_command_units(commands);
            }
        }
        _ => {}
    }
}

fn schema_with_units(name: &str, mut schema: Value) -> Value {
    annotate_parameter_units(name, &mut schema);
    schema
}

pub fn schema(name: &str) -> Value {
    if crate::hyperframes::is_action(name) { return crate::hyperframes::schema(name); }
    if crate::powershell::is_action(name) { return crate::powershell::schema(name); }
    if name == "compositing_inspect" {
        return schema_with_units(
            name,
            json!({
                "type":"object","additionalProperties":false,
                "properties":{
                    "path":{"type":"string","minLength":1,"maxLength":4096},
                    "clipId":{"type":"string","minLength":1,"maxLength":128},
                    "time":{"type":"number","minimum":0,"description":"One timeline instant; mutually exclusive with startTime/endTime."},
                    "startTime":{"type":"number","minimum":0,"description":"Start of a bounded inspection range within the selected clip."},
                    "endTime":{"type":"number","minimum":0,"description":"End of a bounded inspection range within the selected clip."},
                    "maxLayers":{"type":"integer","minimum":1,"maximum":128,"default":32,"description":"Maximum visible layers returned for a time or range query; only applies when underlyingLayers is requested."},
                    "fields":{"type":"array","minItems":1,"maxItems":8,"uniqueItems":true,
                        "items":{"type":"string","enum":["opacity","blend","alpha","mask","crop","transitions","underlyingLayers","isolationPlan"]},
                        "description":"Optional output sections; omitted returns all compact sections."}
                },
                "required":["path","clipId"]
            }),
        );
    }
    if name == "framing_plan" {
        return schema_with_units(
            name,
            json!({
                "type":"object","additionalProperties":false,
                "properties":{
                    "sourceWidth":{"type":"integer","minimum":1,"maximum":32768},
                    "sourceHeight":{"type":"integer","minimum":1,"maximum":32768},
                    "canvasWidth":{"type":"integer","minimum":16,"maximum":8192},
                    "canvasHeight":{"type":"integer","minimum":16,"maximum":8192},
                    "cropLeft":{"type":"number","minimum":0,"maximum":0.9,"default":0},
                    "cropTop":{"type":"number","minimum":0,"maximum":0.9,"default":0},
                    "cropRight":{"type":"number","minimum":0,"maximum":0.9,"default":0},
                    "cropBottom":{"type":"number","minimum":0,"maximum":0.9,"default":0},
                    "framing":{"type":"string","enum":["fit","fill"]},
                    "rotationDegrees":{"type":"number","minimum":-360,"maximum":360,"default":0},
                    "focalX":{"type":"number","minimum":0,"maximum":1,"default":0.5},
                    "focalY":{"type":"number","minimum":0,"maximum":1,"default":0.5}
                },
                "required":["sourceWidth","sourceHeight","canvasWidth","canvasHeight","framing"]
            }),
        );
    }
    if name == "mask_geometry" {
        return schema_with_units(
            name,
            json!({
                "type":"object","additionalProperties":false,
                "properties":{
                    "sourceWidth":{"type":"integer","minimum":1,"maximum":32768,"description":"Decoded source width in pixels before crop."},
                    "sourceHeight":{"type":"integer","minimum":1,"maximum":32768,"description":"Decoded source height in pixels before crop."},
                    "canvasWidth":{"type":"integer","minimum":16,"maximum":8192,"description":"Timeline output width in pixels."},
                    "canvasHeight":{"type":"integer","minimum":16,"maximum":8192,"description":"Timeline output height in pixels."},
                    "cropLeft":{"type":"number","minimum":0,"maximum":0.9,"default":0},
                    "cropTop":{"type":"number","minimum":0,"maximum":0.9,"default":0},
                    "cropRight":{"type":"number","minimum":0,"maximum":0.9,"default":0},
                    "cropBottom":{"type":"number","minimum":0,"maximum":0.9,"default":0},
                    "effectiveScaleX":{"type":"number","minimum":0.005,"maximum":640,"default":1,"description":"Fully composed placement scale on X, including stretch and parent transform where applicable."},
                    "effectiveScaleY":{"type":"number","minimum":0.005,"maximum":640,"default":1,"description":"Fully composed placement scale on Y, including stretch and parent transform where applicable."},
                    "clipRotationDegrees":{"type":"number","minimum":-360000,"maximum":360000,"default":0,"description":"Fully composed clockwise clip placement rotation, not the mask's own rotation."},
                    "canvasOffsetXPx":{"type":"number","minimum":-1000000,"maximum":1000000,"default":0,"description":"Desired mask-centre offset from the transformed picture centre, in output canvas pixels; positive right."},
                    "canvasOffsetYPx":{"type":"number","minimum":-1000000,"maximum":1000000,"default":0,"description":"Desired mask-centre offset from the transformed picture centre, in output canvas pixels; positive down."}
                },
                "required":["sourceWidth","sourceHeight","canvasWidth","canvasHeight"]
            }),
        );
    }
    if name == "editor_readiness" {
        return json!({"type":"object","properties":{"path":{"type":"string","minLength":1,"maxLength":4096}},
            "required":["path"],"additionalProperties":false});
    }
    if name == "narration_sync_plan" {
        return schema_with_units(name, narration_sync::schema());
    }
    if zip_action(name) {
        let mut props = json!({"path":{"type":"string","minLength":1,"maxLength":4096}});
        let mut required = vec!["path"];
        if name == "gpu_zip_prepare" {
            props["confirm"] = json!({"type":"boolean","enum":[true]});
            props["expectedRevision"] = json!({"type":"string","minLength":1,"maxLength":128});
            required.extend(["confirm", "expectedRevision"]);
        }
        return json!({"type":"object","properties":props,"required":required,"additionalProperties":false});
    }
    if shared_builder_action(name) {
        if name == "c_builder_headless_inspect" {
            return json!({"type":"object","properties":{
                "story":{"type":"string","description":"Exact MP3/JSON filename stem; omit if only one pair."},
                "projectFolder":{"type":"string","minLength":1,"maxLength":4096,"description":"Optional project package root containing Narration, Supporting clips, intro, Music, and the main JSON. Mutually exclusive with story; must be within authorized MCP roots."},
                "offset":{"type":"integer","minimum":0,"description":"Page through the legacy intro-video list in batches of 100."},
                "mediaOffset":{"type":"integer","minimum":0,"description":"Page through the complete image/video/audio inventory in batches of 50."},
                "narrationOffset":{"type":"integer","minimum":0,"description":"Page through timestamped narration segments in batches of 100."}
            },"additionalProperties":false});
        }
        return json!({"type":"object","properties":{
            "expectedRevision":{"type":"string","minLength":64,"maxLength":64,"pattern":"^[0-9a-f]{64}$"},
            "introSeconds":{"type":"integer","minimum":0,"default":0,"description":"Legacy keyword planner only; ignored when timelinePlan is supplied."},
            "introVideoIds":{"type":"array","maxItems":100,"items":{"type":"integer","minimum":0},"default":[],"description":"Legacy keyword planner only; ignored when timelinePlan is supplied."},
            "confirm":{"type":"boolean","enum":[true]},
            "profile":{"type":"object","description":"Optional legacy keyword-planner profile; ignored when timelinePlan is supplied."},
            "musicSettings":background_music_settings_schema(),
            "timelinePlan":{"type":"object","description":"Complete ChatGPT-authored native Concat timeline. Start from timelineTemplate and use exact paths/assetIds from the inspected inventory. When supplied, bypasses keyword scoring and imports every track, clip, caption, transition, effect, animation, SFX and music placement from document.",
                "required":["schema","version","source","document"],
                "properties":{
                    "schema":{"const":"concat.cbuilder.timeline-plan"},
                    "version":{"const":1},
                    "source":{"type":"object","required":["builderRevision","assetIds"],"properties":{
                        "builderRevision":{"type":"string","minLength":64,"maxLength":64,"pattern":"^[0-9a-f]{64}$"},
                        "assetIds":{"type":"array","maxItems":1000,"uniqueItems":true,"items":{"type":"string","pattern":"^asset-[0-9a-f]{24}$"},"description":"Exactly the non-narration inventory assets referenced by document.media; no unused IDs."},
                        "story":{"type":"string"}
                    },"additionalProperties":false},
                    "document":{"type":"object","description":"Complete native Concat document JSON. Preserve every narration source and its full source range."},
                    "editorialNotes":{"type":"string","maxLength":12000}
                },"additionalProperties":false}
        },"required":["expectedRevision","confirm"],"additionalProperties":false});
    }
    if narration_action(name) {
        let mut props = json!({"path":{"type":"string","minLength":1,"maxLength":4096}});
        let mut required = vec!["path"];
        if matches!(
            name,
            "narration_transcribe"
                | "narration_read"
                | "narration_export"
                | "narration_import"
                | "narration_normalization_preview"
        ) {
            props["sourceClipId"] = json!({"type":"string","minLength":1,"maxLength":128});
            required.push("sourceClipId");
        }
        if name == "narration_sections" {
            props["mode"] = json!({"enum":["generate","retry_failed"],"description":"Default generate: caption all identified narration sections; retry_failed reuses persistent failed-source results."});
            props["confirmUpload"] = json!({"type":"boolean","enum":[true],"description":"Approve Groq uploads only for narration sections without matching local transcripts or caches."});
            props["expectedRevision"] = json!({"type":"string"});
            required.push("confirmUpload");
        }
        if name == "narration_transcribe" {
            props["confirmUpload"] = json!({"type":"boolean","enum":[true],"description":"Authorize sending narration audio to Groq if an exact cache is unavailable."});
            props["applyCaptions"] = json!({"type":"boolean","description":"Default false: only prepare narration for analysis; true also inserts editable captions."});
            props["expectedRevision"] = json!({"type":"string"});
            required.push("confirmUpload");
        }
        if name == "narration_normalization_preview" {
            props["filename"] = json!({"type":"string","minLength":1,"maxLength":240,"description":"Optional project-local JSON filename; otherwise detect matching sidecar."});
        }
        if name == "narration_import" {
            props["confirmImport"] = json!({"type":"boolean","enum":[true]});
            props["filename"] = json!({"type":"string","minLength":1,"maxLength":240,"description":"Optional raw or portable JSON filename in the project directory; otherwise detect matching sidecar."});
            props["applyCaptions"] = json!({"type":"boolean","description":"Create editable native captions from local words; default false."});
            props["presetId"] = json!({"type":"string","description":"Native caption preset; default karaoke-highlight."});
            required.push("confirmImport");
        }
        if name == "narration_export" {
            props["confirmExport"] = json!({"type":"boolean","enum":[true]});
            required.push("confirmExport");
        }
        if name == "narration_read" {
            props["offset"] = json!({"type":"integer","minimum":0,"maximum":MAX_NARRATION_OFFSET});
            props["limit"] = json!({"type":"integer","minimum":1,"maximum":MAX_NARRATION_PAGE});
            props["includeWords"] = json!({"type":"boolean","description":"Default false: return timed phrases; true includes word intervals."});
        }
        return json!({"type":"object","properties":props,"required":required,"additionalProperties":false});
    }
    if project_home_action(name) {
        let mut props = json!({});
        let mut required = Vec::<&str>::new();
        match name {
            "project_home_list" => {
                props["offset"] = json!({"type":"integer","minimum":0});
                props["limit"] = json!({"type":"integer","minimum":1,"maximum":100});
            }
            "project_home_open" => {
                props["path"] = json!({"type":"string","minLength":1,"maxLength":4096});
                props["confirm"] = json!({"type":"boolean","enum":[true]});
                required.extend(["path", "confirm"]);
            }
            _ => {
                props["name"] = json!({"type":"string","minLength":1,"maxLength":100});
                props["location"] = json!({"type":"string","minLength":1,"maxLength":4096});
                props["confirm"] = json!({"type":"boolean","enum":[true]});
                props["width"] = json!({"type":"integer","minimum":16,"maximum":8192});
                props["height"] = json!({"type":"integer","minimum":16,"maximum":8192});
                props["fps"] = json!({"type":"integer","minimum":1,"maximum":120});
                required.extend(["name", "location", "confirm"]);
            }
        }
        return json!({"type":"object","properties":props,"required":required,"additionalProperties":false});
    }
    if builder_home_action(name) {
        let mut props = json!({});
        let mut required = Vec::<&str>::new();
        if name != "c_builder_status" {
            props["expectedRevision"] =
                json!({"type":"string","description":"builderRevision from c_builder_status."});
            required.push("expectedRevision");
        }
        match name {
            "c_builder_execute" => {
                props["musicSettings"] = background_music_settings_schema();
                props["profile"] = json!({"type":"object","description":"Complete native planning profile including keyword selection."});
                props["confirmArchiveUsed"] = json!({"type":"boolean","enum":[true],"description":"Explicitly approve archiving used sources into used/."});
                required.extend(["profile", "confirmArchiveUsed"]);
            }
            "c_builder_plan" => {
                props["profile"] = json!({"type":"object","description":"Complete validated native planning profile including keyword selection."});
                required.push("profile");
            }
            "c_builder_preview" => {
                props["profile"] =
                    json!({"type":"object","description":"Complete native planning profile."});
                props["mode"] = json!({"type":"string","enum":["preview","reroll"]});
                props["images"] = json!({"type":"string","maxLength":4096,"description":"Optional image keyword-weight JSON string from the current builder form."});
                props["videos"] = json!({"type":"string","maxLength":4096,"description":"Optional video keyword-weight JSON string from the current builder form."});
                required.extend(["profile", "mode"]);
            }
            "c_builder_retry_used" => {
                props["confirmArchiveUsed"] = json!({"type":"boolean","enum":[true],"description":"Explicitly approve retrying the used-media move transaction."});
                required.push("confirmArchiveUsed");
            }
            "c_builder_open_generated" => {
                props["confirm"] = json!({"type":"boolean","enum":[true],"description":"Explicitly approve opening the last generated project in the editor."});
                required.push("confirm");
            }
            _ => {}
        }
        return json!({"type":"object","properties":props,"required":required,"additionalProperties":false});
    }
    let mut props = json!({"path":{"type":"string"}});
    let mut required = vec!["path"];
    match name {
        "preset_catalogue" => {
            props["family"] =
                json!({"type":"string","enum":crate::capabilities::CATALOGUE_FAMILIES});
            required.push("family");
            props["query"] = json!({"type":"string","maxLength":128});
            props["collection"] = json!({"type":"string","minLength":1,"maxLength":80,"description":"Optional saved collection name or collection:<name>; overlay and overlay-asset families only."});
            props["availability"] = json!({"type":"string","enum":["bundled","shared-library","project-local","missing"],"description":"Filter overlay-asset rows by storage location; one asset may exist in more than one location."});
            props["offset"] = json!({"type":"integer","minimum":0});
            props["limit"] = json!({"type":"integer","minimum":1,"maximum":100});
            props["includeSettings"] = json!({"type":"boolean"});
        }
        "smart_template_library" => {
            props["mode"] = json!({"type":"string","enum":["save","update","rename","delete","favorite","style_save","style_apply","style_update","style_rename","style_delete","style_favorite"]});
            props["id"] = json!({"type":"string","minLength":1,"maxLength":128});
            props["name"] = json!({"type":"string","minLength":1,"maxLength":128});
            props["recipe"] = json!({"type":"object"});
            props["favorite"] = json!({"type":"boolean"});
            props["confirm"] = json!({"const":true});
            props["expectedRevision"] = json!({"type":"string","minLength":1,"maxLength":128});
            required.extend(["mode", "confirm", "expectedRevision"]);
        }
        "caption_preset_library" => {
            props["wordGroup"] = json!({"type":"object","properties":{"min":{"type":"integer","minimum":1,"maximum":20},"max":{"type":"integer","minimum":1,"maximum":20}},"required":["min","max"],"additionalProperties":false});
            props["mode"] =
                json!({"type":"string","enum":["save","rename","update","delete","apply"]});
            props["id"] = json!({"type":"string","minLength":1,"maxLength":128});
            props["name"] = json!({"type":"string","minLength":1,"maxLength":80});
            props["sourceClipId"] = json!({"type":"string","minLength":1,"maxLength":128});
            props["clipIds"] = json!({"type":"array","minItems":1,"maxItems":MAX_BULK_CLIPS,"items":{"type":"string","minLength":1,"maxLength":128}});
            props["confirm"] = json!({"type":"boolean","enum":[true]});
            props["expectedRevision"] = json!({"type":"string","minLength":1,"maxLength":64});
            required.extend(["mode", "confirm", "expectedRevision"]);
        }
        "overlay_preset_library" => {
            props["mode"] = json!({"enum":["save","update","rename","delete","favorite","tags","collection_create","collection_add","collection_remove","collection_rename","collection_delete"]});
            props["id"] = json!({"type":"string","minLength":1,"maxLength":128});
            props["name"] = json!({"type":"string","minLength":1,"maxLength":80});
            props["groupId"] = json!({"type":"string","minLength":1,"maxLength":128,"description":"Native group ID, or an exact standalone authored text clip ID when typography is true."});
            props["typography"] = json!({"type":"boolean","description":"Save or update authored Typography through the shared portable recipe engine."});
            props["favorite"] = json!({"type":"boolean"});
            props["tags"] = json!({"type":"array","maxItems":32,"items":{"type":"string","minLength":1,"maxLength":32}});
            props["assetId"] = json!({"type":"string","minLength":1,"maxLength":128,"description":"Stable asset ID to add to or remove from a collection, e.g. png:torn-paper or video:<video-asset-id>."});
            props["confirm"] = json!({"const":true});
            required.extend(["mode", "confirm", "expectedRevision"]);
        }
        "overlay_gradient_edit" => {
            props["clipId"] = json!({"type":"string","minLength":1,"maxLength":128});
            props["gradient"] = concat_api::native_production::overlay_gradient_schema();
            props["confirm"] = json!({"const":true});
            required.extend(["clipId", "gradient", "confirm", "expectedRevision"]);
        }
        "overlay_asset_prepare" => {
            props["id"] = json!({"type":"string","minLength":1,"maxLength":128});
            props["name"] = json!({"type":"string","minLength":1,"maxLength":80});
            props["gradient"] = json!({"type":"object","properties":{"from":{"type":"string","minLength":7,"maxLength":9},"to":{"type":"string","minLength":7,"maxLength":9},"angle":{"type":"number","minimum":-360,"maximum":360}},"required":["from","to"],"additionalProperties":false});
            props["confirm"] = json!({"const":true});
            required.push("confirm");
        }
        "sfx_library" => {
            props["mode"] = json!({"type":"string","enum":["prepare","favorite"]});
            props["id"] = json!({"type":"string","minLength":1,"maxLength":128});
            props["favorite"] = json!({"type":"boolean"});
            props["confirm"] = json!({"type":"boolean","enum":[true]});
            required.extend(["mode", "id", "confirm"]);
        }
        "project_summary" => {
            props["groupOffset"] = json!({"type":"integer","minimum":0});
            props["groupLimit"] = json!({"type":"integer","minimum":1,"maximum":128});
        }
        "clips_select" => {
            props["kind"] = json!({"type":"string","enum":["image","video","both","text","audio","shape","layer","overlay","any"]});
            props["compoundGroupId"] = json!({"type":"string","minLength":1,"maxLength":128});
            props["trackId"] = json!({"type":"string"});
            props["start"] = json!({"type":"number","minimum":0});
            props["end"] = json!({"type":"number","minimum":0});
            props["offset"] = json!({"type":"integer","minimum":0});
            props["limit"] = json!({"type":"integer","minimum":1,"maximum":MAX_BULK_CLIPS});
            props["selectedOnly"] = json!({"type":"boolean"});
            props["editableOnly"] = json!({"type":"boolean"});
        }
        "editing_capabilities" => {}
        "editing_quality" => {}
        "text_placement_plan" => {
            props["width"] = json!({"type":"number","minimum":0.01,"maximum":0.98});
            props["height"] = props["width"].clone();
            props["margin"] = json!({"type":"number","minimum":0,"maximum":0.2});
            let rect = json!({"type":"object","properties":{"x":{"type":"number","minimum":0,"maximum":1},"y":{"type":"number","minimum":0,"maximum":1},"width":{"type":"number","minimum":0.001,"maximum":1},"height":{"type":"number","minimum":0.001,"maximum":1}},"required":["x","y","width","height"],"additionalProperties":false});
            props["protectedFrames"] = json!({"type":"array","minItems":1,"maxItems":32,"items":{"type":"object","properties":{"time":{"type":"number","minimum":0,"maximum":14400},"regions":{"type":"array","maxItems":32,"items":rect}},"required":["time","regions"],"additionalProperties":false}});
            required.extend(["width", "height", "protectedFrames"]);
        }
        "recipe_plan" => {
            props["expectedRevision"] = json!({"type":"string","description":"Optional revision from narration_read or project_summary; reject stale analysis."});
            props["recipe"] = json!({"type":"object","properties":{"version":{"type":"integer","enum":[1]},"name":{"type":"string","minLength":1,"maxLength":128},"operations":{"type":"array","minItems":1,"maxItems":MAX_BATCH_OPERATIONS,"items":{"type":"object"},"description":"Operations use the batch_edit schema; validated before planning."},"samplePercent":{"type":"integer","minimum":1,"maximum":100},"adaptive":{"type":"boolean","description":"For reusable recipes, skip absent media kinds and ineligible incoming cut targets; retain locked-target protection."},"seed":{"type":"string","minLength":1,"maxLength":128}},"required":["version","name","operations","seed"],"additionalProperties":false});
            required.push("recipe");
        }
        "batch_edit" => {
            let mut choices:Vec<_>=crate::capabilities::BATCH_PRESET_ACTIONS.iter().copied().map(|action|{
                let mut item=schema(action);
                if let Some(fields)=item["properties"].as_object_mut(){fields.remove("path");fields.remove("expectedRevision");fields.insert("action".into(),json!({"type":"string","const":action}));}
                if action!="bulk_canvas" {item["properties"]["compoundGroupId"]=json!({"type":"string","minLength":1,"maxLength":128,"description":"Explicit compound child scope; preserves parent appearance and excludes outside clips."});}
                if let Some(required)=item["required"].as_array_mut(){required.retain(|v|v.as_str()!=Some("path")&&v.as_str()!=Some("expectedRevision"));required.push(json!("action"));}
                item
            }).collect();
            choices.push(json!({"type":"object","properties":{"action":{"type":"string","const":"sfx_add"},"mediaId":{"type":"string","minLength":1,"maxLength":128},"trackId":{"type":"string","minLength":1,"maxLength":128},"start":{"type":"number","minimum":0,"maximum":14400},"volume":{"type":"number","minimum":0,"maximum":2}},"required":["action","mediaId","trackId","start","volume"],"additionalProperties":false}));
            choices.push(pacing_schema());
            choices.push(concat_api::native_production::overlay_operation_schema());
            choices.push(concat_api::native_production::overlay_group_schema());
            choices.push(concat_api::native_production::clip_group_schema());
            choices.push(concat_api::native_production::adjustment_layer_schema());
            choices.extend(
                text_operation_schema()["oneOf"]
                    .as_array()
                    .expect("text schemas")
                    .iter()
                    .cloned(),
            );
            choices.push(json!({"type":"object","properties":{"action":{"const":"native_commands"},"commands":native_commands_schema(),
        "compoundGroupId":{"type":"string","minLength":1,"maxLength":128},
        "target":{"type":"object","properties":{"kind":{"type":"string","enum":["image","video","both","text","audio","shape","layer","any"]},
            "trackId":{"type":"string","minLength":1,"maxLength":128},"start":{"type":"number","minimum":0},"end":{"type":"number","minimum":0},
            "selectedOnly":{"type":"boolean","const":true}},"additionalProperties":false,"minProperties":1,
            "description":"Shared target filter; every explicit clip target in commands must satisfy it. Parent group commands use groupId instead."}},
        "required":["action","commands"],"additionalProperties":false}));
            // Batch correlation metadata belongs to the outer operation envelope,
            // not to the native command handlers. The executor strips it before dispatch.
            for choice in &mut choices {
                if let Some(fields) = choice["properties"].as_object_mut() {
                    fields.insert("operationId".into(),json!({"type":"string","minLength":1,"maxLength":128,
                        "description":"Optional stable per-operation idempotency key. When omitted, a deterministic ID is generated from project path, expectedRevision, operation payload and position for safe retries of the same request. Supply an explicit ID to resume the same operation across batches/revisions; use a new ID for an intentional repeat."}));
                }
            }
            props["batchId"] = json!({"type":"string","minLength":1,"maxLength":128,
                "description":"Optional stable caller-supplied batch idempotency key. When omitted, a deterministic ID is generated from project path, expectedRevision and batch payload. Reuse the same ID and payload to replay the prior commit receipt; use a new ID for an intentional repeat. Receipts remain available while the Live editor process stays open."});
            props["minimumFontSizePx"] = json!({"type":"number","minimum":6,"maximum":16384,"unit":"pixels",
                "description":"Optional batch-wide guard for authored Text clips, resolved using active timeline height; baked footage text is excluded."});
            props["operations"] = json!({"type":"array","minItems":1,"maxItems":MAX_BATCH_OPERATIONS,"items":{"oneOf":choices}});
            props["requireAll"] =
                json!({"type":"boolean","description":"Require every resolved target to change."});
            props["dryRun"] = json!({"type":"boolean","description":"Stage and validate native operations, then restore the project and undo history without committing. Every batch requires expectedRevision; batchId and per-operation operationId are optional and are generated deterministically when omitted. Supply explicit operationId values when resuming operations across batches/revisions. Headless commits require a successful dry-run and its candidate revision; Live parent/scoped and GPU-preflight commits also require candidate binding."});
            props["includeCandidate"] = json!({"type":"boolean","description":"Dry-run only, explicitly return staged project manifest (up to 64 MiB; contains project data) for worker preflight."});
            props["requireGpuPreflight"] = json!({"type":"boolean","description":"Commit only after local pinned worker manifest validation. Requires both revisions."});
            props["expectedCandidateRevision"] = json!({"type":"string","description":"Headless commits require the candidate revision from a successful dry-run. Live compound parent/scoped and GPU-preflight-gated commits also require it."});
            required.push("operations");
            required.push("expectedRevision");
        }
        "caption_configure" => {
            props["presetId"] = json!({"type":"string"});
            required.push("presetId");
            props["fontSizePx"] = json!({"type":"number","minimum":6,"maximum":16384});
            props["lineSpacing"] = json!({"type":"number","minimum":0.5,"maximum":3});
            props["maxLines"] = json!({"type":"integer","minimum":0,"maximum":3});
            props["wordSpacingPx"] = json!({"type":"number","minimum":0,"maximum":1638});
            props["wordGroup"] = json!({"type":"object","properties":{"min":{"type":"integer","minimum":1,"maximum":20},"max":{"type":"integer","minimum":1,"maximum":20}},"required":["min","max"],"additionalProperties":false});
        }
        "c_builder_plan" => {
            props["profile"] = json!({"type":"object"});
            required.push("profile");
        }
        n if !read_only(n) => {
            props["clipIds"] = json!({"type":"array","minItems":1,"maxItems":MAX_BULK_CLIPS,"items":{"type":"string"}});
            props["target"] = json!({"type":"object","properties":{
                "kind":{"type":"string","enum":if n=="bulk_audio" {json!(["audio"])} else {json!(["image","video","both"])}},
                "trackId":{"type":"string"},"start":{"type":"number","minimum":0},"end":{"type":"number","minimum":0},
                "selectedOnly":{"type":"boolean","enum":[true]}
            },"additionalProperties":false,"minProperties":1,
                "description":if n=="bulk_audio" {"Audio clips only; shares the track/time/selection filter with text and native commands."} else {"Scope."}});
            let modes = match n {
                "bulk_audio" => json!(["gain", "keyframes", "fade_in", "fade_out"]),
                "bulk_adjustment" => json!(["set", "canvas", "fit", "fill"]),
                "bulk_color" => json!(["set"]),
                "bulk_canvas" => json!(["apply", "remove"]),
                "bulk_effects" => json!([
                    "apply",
                    "remove_preset",
                    "random",
                    "remove",
                    "particle",
                    "remove_particles"
                ]),
                "bulk_animation" => json!([
                    "apply",
                    "random",
                    "favorites",
                    "remove",
                    "canvas_random",
                    "canvas_favorites",
                    "in_out",
                    "smart_apply",
                    "smart_random",
                    "smart_favorites",
                    "unified",
                    "unified_random",
                    "unified_favorites",
                    "unified_remove"
                ]),
                _ => json!(["apply", "random", "favorites", "remove"]),
            };
            props["mode"] = json!({"type":"string","enum":modes});
            required.push("mode");
            match n {
                "bulk_audio" => {
                    props["volume"] = json!({"type":"number","minimum":0,"maximum":16,"description":"Linear gain; 1.0 is unity."});
                    props["keys"] = json!({"type":"array","minItems":1,"maxItems":128,"items":{"type":"object","properties":{
                        "at":{"type":"number","minimum":0,"maximum":1},"value":{"type":"number","minimum":0,"maximum":16},
                        "ease":{"type":"array","minItems":4,"maxItems":4,"items":{"type":"number"}}
                    },"required":["at","value"],"additionalProperties":false},"description":"Volume keys at normalized clip progress; keys at other positions are preserved."});
                    props["durationSeconds"] = json!({"type":"number","minimum":0,"maximum":14400,"description":"Fade-in/out length in seconds; zero clears the fade and the length cannot exceed the clip duration."});
                }
                "bulk_color" => {
                    props["settings"] = json!({"type":"object","minProperties":1,"maxProperties":20,"description":"Native adjustment keys: scalar, partial wheel {x,y,master}, curve point array, or null reset."});
                    required.push("settings");
                }
                "bulk_adjustment" => {
                    props["settings"] = json!({"type":"object","description":"Partial scale,x,y,rotation,opacity,flip_h,flip_v; fit/fill do not accept settings."});
                    props["at"] = json!({"type":"number","minimum":0,"maximum":1,"default":0,"description":"Normalized clip progress where fit/fill scale and focal offsets are written; existing keys elsewhere remain."});
                    props["focalX"] = json!({"type":"number","minimum":0,"maximum":1,"description":"Fit/fill only: point on the cropped picture to align to frame centre, 0 left and 1 right. Omit for centre; 0.5 resets."});
                    props["focalY"] = json!({"type":"number","minimum":0,"maximum":1,"description":"Fit/fill only: point on the cropped picture to align to frame centre, 0 top and 1 bottom. Omit for centre; 0.5 resets."});
                }
                "bulk_effects" => {
                    props["presetId"] = json!({"type":"string"});
                    props["settings"] = json!({"type":"object","minProperties":1,"additionalProperties":{"type":"number"},"description":"Per-effect scalar parameters from preset_catalogue; apply or particle only."});
                }
                "bulk_animation" => {
                    props["presetIndex"] = json!({"type":"integer","minimum":0,"maximum":58});
                    props["durationSeconds"] = json!({"type":"number","minimum":0.1,"maximum":3600,"description":"Explicit native animation duration in seconds for apply; replaces legacy fraction/auto-fit timing."});
                    props["settings"] = animation_settings_schema();
                }
                "bulk_transition" => {
                    props["presetId"] = json!({"type":"string"});
                    props["duration"] = json!({"type":"number","minimum":0.1,"maximum":10});
                    props["intensity"] = json!({"type":"number","minimum":0,"maximum":1,"description":"Native normalized strength; apply only."});
                    props["settings"] = json!({"type":"object","minProperties":1,"maxProperties":20,"additionalProperties":{"type":"number"},"description":"Native package control keys from preset_catalogue; apply only. Use top-level intensity, not settings.intensity."});
                }
                "bulk_canvas" => {
                    props["presetNumber"] = json!({"type":"integer","minimum":1});
                    props["settings"] = json!({"type":"object","minProperties":1,"description":"Partial native Canvas overrides for apply only; camelCase. Adaptive and authored-conflict replacement remain GUI-only.","properties":{"foreground":{"type":"object","minProperties":1,"additionalProperties":false,"properties":{"x":{"type":"number"},"y":{"type":"number"},"width":{"type":"number"},"height":{"type":"number"}}},"pictureSize":{"type":"number","minimum":40,"maximum":130},"radius":{"type":"number"},"borderColor":{"type":"string"},"borderWidth":{"type":"number"},"background":{"type":"string"},"backgroundColor":{"type":"string"},"backgroundTint":{"type":"string"},"tintOpacity":{"type":"number"},"blur":{"type":"number"},"patternIntensity":{"type":"number"},"patternDensity":{"type":"number"},"patternSize":{"type":"number"},"lightingSpread":{"type":"number"},"patternOpacity":{"type":"number"},"shadowOpacity":{"type":"number"},"shadowOffset":{"type":"number"},"shadowColor":{"type":"string"},"matBottom":{"type":"number"},"matColor":{"type":"string"},"rotation":{"type":"number"},"derivativeOpacity":{"type":"number"}},"additionalProperties":false});
                }
                _ => {}
            }
        }
        _ => {}
    }
    if !read_only(name) {
        let description = match name {
            "batch_edit" => {
                "Required for every Live and Headless dry-run and commit; rejects stale project state. Optional batchId and operationId values are deterministic when omitted, enabling safe retries of the same revision-bound request; explicit operationId values support cross-batch resume."
            }
            "caption_configure" => {
                "Required for every Headless caption configuration mutation; optional in Live, where a supplied value must match the current project revision."
            }
            _ => "Reject stale revision.",
        };
        props["expectedRevision"] =
            json!({"type":"string","minLength":1,"maxLength":128,"description":description});
        if matches!(
            name,
            "bulk_animation"
                | "bulk_transition"
                | "bulk_effects"
                | "bulk_canvas"
                | "bulk_adjustment"
        ) {
            required.push("expectedRevision");
        }
    }
    let mut result = json!({"type":"object","properties":props,"required":required,"additionalProperties":false});
    if result["properties"].get("target").is_some() {
        result["oneOf"] = json!([{"required":["clipIds"]},{"required":["target"]}]);
    }
    if name == "bulk_audio" {
        result["allOf"] = json!([{"oneOf":[
            {"properties":{"mode":{"const":"gain"}},"required":["mode","volume"]},
            {"properties":{"mode":{"const":"keyframes"}},"required":["mode","keys"]},
            {"properties":{"mode":{"const":"fade_in"}},"required":["mode","durationSeconds"]},
            {"properties":{"mode":{"const":"fade_out"}},"required":["mode","durationSeconds"]}
        ]}]);
    }
    if name == "batch_edit" {
        if let Some(choices) = result
            .pointer_mut("/properties/operations/items/oneOf")
            .and_then(Value::as_array_mut)
        {
            for choice in choices {
                if let Some(action) = choice
                    .pointer("/properties/action/const")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                {
                    annotate_parameter_units(&action, choice);
                }
            }
        }
    }
    annotate_parameter_units(name, &mut result);
    if name == "batch_edit" {
        crate::schema::share_repeated_batch_nodes(result)
    } else {
        result
    }
}
pub fn build_request(name: &str, mut args: Value) -> Result<Request, ApiError> {
    let fields = args
        .as_object_mut()
        .ok_or_else(|| ApiError::invalid("Arguments must be an object"))?;
    if shared_builder_action(name) {
        let path = "c-builder-shared".to_owned();
        if name == "c_builder_headless_inspect" {
            return Ok(Request::LiveInspect {
                path,
                action: name.to_owned(),
                args,
            });
        }
        fields.insert("action".into(), json!(name));
        return Ok(Request::LiveBulk { path, spec: args });
    }
    if project_home_action(name) {
        let path = "project-home".to_owned();
        if name == "project_home_list" {
            return Ok(Request::LiveInspect {
                path,
                action: name.to_owned(),
                args,
            });
        }
        fields.insert("action".into(), json!(name));
        return Ok(Request::LiveBulk { path, spec: args });
    }
    if builder_home_action(name) {
        let path = "c-builder-home".to_owned();
        if name == "c_builder_status" {
            return Ok(Request::LiveInspect {
                path,
                action: name.to_owned(),
                args,
            });
        }
        fields.insert("action".into(), json!(name));
        return Ok(Request::LiveBulk { path, spec: args });
    }
    let path = fields
        .remove("path")
        .and_then(|p| p.as_str().map(str::to_owned))
        .filter(|p| !p.is_empty())
        .ok_or_else(|| ApiError::invalid("Missing project path"))?;
    if read_only(name) {
        return Ok(Request::ProjectGet { path });
    }
    fields.insert("action".into(), json!(name));
    Ok(Request::LiveBulk { path, spec: args })
}
pub(crate) fn active(view: &Value) -> Result<&Value, ApiError> {
    let p = &view["project"];
    p["timelines"]
        .as_array()
        .and_then(|a| {
            a.iter()
                .find(|t| t["id"] == p["activeTimelineId"])
                .or_else(|| a.first())
        })
        .ok_or_else(|| ApiError::invalid("No active timeline"))
}
pub(crate) fn original(c: &Value) -> bool {
    matches!(c["kind"].as_str(), Some("image" | "video"))
        && c.get("canvasOwner").is_none()
        && c.get("concatOverlayMember").is_none()
}
fn num(v: &Value, k: &str) -> f64 {
    v[k].as_f64().unwrap_or(0.0)
}
fn clip_end(c: &Value) -> f64 {
    num(c, "start") + num(c, "duration")
}
fn compact(view: &Value) -> Result<Value, ApiError> {
    compact_page(view, 0, 128)
}
fn compact_page(view: &Value, offset: usize, limit: usize) -> Result<Value, ApiError> {
    let t = active(view)?;
    let p = &view["project"];
    let empty = Vec::new();
    let clips = t["clips"].as_array().unwrap_or(&empty);
    let mut kinds = BTreeMap::new();
    let mut effects = BTreeMap::new();
    let mut transitions = BTreeMap::new();
    let mut motion = BTreeMap::new();
    let mut generated = 0;
    let mut canvas = 0;
    let mut pictures_by_track = std::collections::HashMap::<&str, usize>::new();
    for c in clips {
        if c.get("canvasOwner").is_some() {
            generated += 1;
            continue;
        }
        *kinds
            .entry(c["kind"].as_str().unwrap_or("unknown"))
            .or_insert(0usize) += 1;
        if original(c) {
            if let Some(id) = c["trackId"].as_str() {
                *pictures_by_track.entry(id).or_default() += 1;
            }
        }
        if c.get("canvasPreset").is_some() {
            canvas += 1;
        }
        if let Some(id) = c
            .pointer("/generatedMotionV1/preset")
            .and_then(Value::as_str)
        {
            *motion.entry(id).or_insert(0usize) += 1;
        }
        if let Some(id) = c.pointer("/transitionIn/id").and_then(Value::as_str) {
            *transitions.entry(id).or_insert(0usize) += 1;
        }
        if let Some(chain) = c["videoEffects"].as_array() {
            for e in chain {
                if let Some(id) = e["id"].as_str() {
                    *effects.entry(id).or_insert(0usize) += 1;
                }
            }
        }
    }
    let tracks:Vec<_>=t["tracks"].as_array().into_iter().flatten().map(|track|json!({"id":track["id"],"visible":track["visible"],"muted":track["muted"],"canvasRole":track["canvasRole"],"originalPictures":track["id"].as_str().and_then(|id|pictures_by_track.get(id)).copied().unwrap_or(0)})).collect();
    let mut grouped = BTreeMap::<&str, Vec<&Value>>::new();
    for clip in clips {
        if let Some(group) = clip["concatClipGroup"].as_str() {
            grouped.entry(group).or_default().push(clip);
        }
    }
    let overlay_groups:Vec<_>=grouped.iter().filter(|(_,members)| (2..=25).contains(&members.len())
        &&members.iter().all(|c|c["concatOverlayMember"]==true&&(matches!(c["kind"].as_str(),Some("shape"|"image"|"video"))&&c.get("canvasOwner").is_none()||custom_text(c)||c["kind"]=="layer"&&c["videoEffects"].as_array().is_some_and(|a|a.len()==1&&a[0]["id"]=="concat.gaussian-blur"))))
        .map(|(group,members)|json!({"groupId":group,"clipIds":members.iter().map(|c|c["id"].clone()).collect::<Vec<_>>(),
            "start":members.iter().map(|c|num(c,"start")).fold(f64::MAX,f64::min),
            "end":members.iter().map(|c|clip_end(c)).fold(0.0,f64::max)})).collect();
    let mut hierarchy = grouped.clone();
    for clip in clips {
        for g in clip["concatClipGroupAncestors"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            hierarchy.entry(g).or_default().push(clip);
        }
    }
    let clip_groups:Vec<_>=hierarchy.iter().skip(offset).take(limit)
        .map(|(group,members)|json!({"groupId":group,"clipIds":members.iter().map(|c|c["id"].clone()).collect::<Vec<_>>(),
            "parentGroupId":members.first().and_then(|c|{let inner=c["concatClipGroupAncestors"].as_array()?;let at=inner.iter().position(|g|g.as_str()==Some(*group))?;inner.get(at+1).or_else(||c.get("concatClipGroup"))}),
            "parentStyle":t["concatCompoundStylesV1"][*group],
            "parentGeometry":t["concatCompoundGeometryV1"][*group],
            "parentTransitions":t["concatCompoundTransitionsV1"],
            "parentCompositing":!t["concatCompoundStylesV1"][*group].is_null()||!t["concatCompoundGeometryV1"][*group].is_null(),
            "editable":members.iter().all(|c|view["editableTrackIds"].as_array().is_some_and(|ids|ids.contains(&c["trackId"]))),
            "collapsed":members.iter().all(|c|c["concatCollapsedGroups"].as_array().is_some_and(|a|a.iter().any(|g|g.as_str()==Some(*group)))||c["concatClipGroup"].as_str()==Some(*group)&&c["concatGroupCollapsed"]==true),
            "start":t["concatCompoundGeometryV1"][*group]["start"].as_f64().unwrap_or_else(||members.iter().map(|c|num(c,"start")).fold(f64::MAX,f64::min)),
            "end":t["concatCompoundGeometryV1"][*group]["start"].as_f64().zip(t["concatCompoundGeometryV1"][*group]["duration"].as_f64()).map(|(start,duration)|start+duration).unwrap_or_else(||members.iter().map(|c|clip_end(c)).fold(0.0,f64::max)),
            "contentStart":members.iter().map(|c|num(c,"start")).fold(f64::MAX,f64::min),
            "contentEnd":members.iter().map(|c|clip_end(c)).fold(0.0,f64::max)})).collect();
    let overlay_group_count = overlay_groups.len();
    let overlay_groups: Vec<_> = overlay_groups
        .into_iter()
        .skip(offset)
        .take(limit)
        .collect();
    let group_count = hierarchy.len();
    let next = offset.saturating_add(limit);
    Ok(
        json!({"project":view["settings"],"timelineId":t["id"],"duration":clips.iter().map(clip_end).fold(0.0,f64::max),"totalClips":clips.len(),"overlayGroupCount":overlay_group_count,"overlayGroups":overlay_groups,"clipGroups":clip_groups,"clipGroupCount":group_count,"parentTransitions":t["concatCompoundTransitionsV1"],"groupOffset":offset,"nextGroupOffset":(next<group_count.max(overlay_group_count)).then_some(next),"originalKinds":kinds,"generatedCanvasClips":generated,"mediaCount":p["media"].as_array().map_or(0,Vec::len),"canvasPresetCount":canvas,"effects":effects,"transitions":transitions,"generatedMotion":motion,"tracks":tracks,"canUndo":view["canUndo"],"canRedo":view["canRedo"],"captionPreset":p["captionPreset"],"gpuCaptionRequest":p["gpuCaptionRequest"],"hasCBuilderPlanning":p.get("cBuilderPlanning").is_some()}),
    )
}
fn select(view: &Value, args: &Value) -> Result<Value, ApiError> {
    select_with_scope(view, args, false)
}
// Recipe inference must match the native bulk target resolver, while ordinary
// discovery still exposes children for explicit, scoped native operations.
fn select_with_scope(view: &Value, args: &Value, visible_only: bool) -> Result<Value, ApiError> {
    let t = active(view)?;
    let kind = args["kind"].as_str().unwrap_or("both");
    if !matches!(
        kind,
        "image" | "video" | "both" | "text" | "audio" | "shape" | "layer" | "overlay" | "any"
    ) {
        return Err(ApiError::invalid("Invalid media kind"));
    }
    let start = args["start"].as_f64().unwrap_or(0.0);
    let end = args["end"].as_f64().unwrap_or(f64::MAX);
    if start < 0.0 || end <= start {
        return Err(ApiError::invalid("Invalid time range"));
    }
    let offset = args["offset"].as_u64().unwrap_or(0).min(usize::MAX as u64) as usize;
    let limit = args["limit"]
        .as_u64()
        .unwrap_or(500)
        .clamp(1, MAX_BULK_CLIPS as u64) as usize;
    let selection = if args["selectedOnly"].as_bool() == Some(true) {
        Some(
            view["guiSelection"]
                .as_array()
                .ok_or_else(|| ApiError::invalid("selectedOnly requires live GUI inspection"))?
                .iter()
                .filter_map(Value::as_str)
                .collect::<HashSet<_>>(),
        )
    } else {
        None
    };
    let editable = if args["editableOnly"].as_bool() == Some(true) {
        Some(
            view["editableTrackIds"]
                .as_array()
                .ok_or_else(|| ApiError::invalid("editableOnly requires live GUI inspection"))?
                .iter()
                .filter_map(Value::as_str)
                .collect::<HashSet<_>>(),
        )
    } else {
        None
    };
    let group = args["compoundGroupId"].as_str();
    if args.get("compoundGroupId").is_some() && group.is_none_or(|g| g.is_empty() || g.len() > 128)
    {
        return Err(ApiError::invalid("Invalid compound group ID"));
    }
    let collapsed: HashSet<String> = if visible_only && group.is_none() {
        let project: concat_project::model::Project =
            serde_json::from_value(view["project"].clone())
                .map_err(|e| ApiError::invalid(e.to_string()))?;
        project
            .active()
            .clips
            .iter()
            .filter(|c| concat_project::drag_edit::visible_compound_group(c).is_some())
            .map(|c| c.id.clone())
            .collect()
    } else {
        HashSet::new()
    };
    let mut clips: Vec<_> = t["clips"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| {
            !c["id"].as_str().is_some_and(|id| collapsed.contains(id))
                && group.is_none_or(|g| {
                    c["concatClipGroup"].as_str() == Some(g)
                        || c["concatClipGroupAncestors"]
                            .as_array()
                            .is_some_and(|a| a.iter().any(|v| v.as_str() == Some(g)))
                })
                && (match kind {
                    "overlay" => c["concatOverlayMember"] == true,
                    "any" => c.get("canvasOwner").is_none(),
                    "text" => custom_text(c),
                    "audio" | "shape" | "layer" => {
                        c["kind"] == kind && c.get("canvasOwner").is_none()
                    }
                    "image" | "video" | "both" if group.is_some() => {
                        matches!(c["kind"].as_str(), Some("image" | "video"))
                            && c.get("canvasOwner").is_none()
                    }
                    _ => original(c),
                })
                && selection
                    .as_ref()
                    .is_none_or(|ids| c["id"].as_str().is_some_and(|id| ids.contains(id)))
                && editable
                    .as_ref()
                    .is_none_or(|ids| c["trackId"].as_str().is_some_and(|id| ids.contains(id)))
                && (matches!(kind, "both" | "overlay" | "any") || c["kind"] == kind)
                && args["trackId"].as_str().is_none_or(|id| c["trackId"] == id)
                && num(c, "start") < end
                && clip_end(c) > start
        })
        .collect();
    clips.sort_by(|a, b| {
        num(a, "start")
            .total_cmp(&num(b, "start"))
            .then_with(|| a["id"].as_str().cmp(&b["id"].as_str()))
    });
    let total = clips.len();
    let ids: Vec<_> = clips
        .into_iter()
        .skip(offset)
        .take(limit)
        .map(|c| c["id"].clone())
        .collect();
    let next = offset.saturating_add(ids.len());
    Ok(
        json!({"timelineId":t["id"],"total":total,"offset":offset,"clipIds":ids,"nextOffset":(next<total).then_some(next)}),
    )
}
/// A mutation selector must fail closed: never treat malformed filters as all clips.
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
fn validate(view: &Value) -> Result<Value, ApiError> {
    let t = active(view)?;
    let empty = Vec::new();
    let clips = t["clips"].as_array().unwrap_or(&empty);
    let media: HashSet<_> = view["project"]["media"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| m["id"].as_str())
        .collect();
    let mut missing_count = 0;
    let mut missing_sample = Vec::new();
    for c in clips.iter().filter(|c| {
        c["mediaId"]
            .as_str()
            .is_some_and(|id| !id.is_empty() && !media.contains(id))
    }) {
        missing_count += 1;
        if missing_sample.len() < 40 {
            missing_sample.push(c["id"].clone());
        }
    }
    let mut seen_ids = HashSet::new();
    let mut duplicate_ids = Vec::new();
    let mut duplicate_count = 0;
    let mut invalid_timing = Vec::new();
    let mut invalid_timing_count = 0;
    let mut owners = HashSet::new();
    let track_ids: HashSet<_> = t["tracks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|track| track["id"].as_str())
        .collect();
    let mut missing_track_count = 0;
    for c in clips {
        if let Some(id) = c["id"].as_str() {
            if !seen_ids.insert(id) {
                duplicate_count += 1;
                if duplicate_ids.len() < 40 {
                    duplicate_ids.push(id);
                }
            }
            if original(c) {
                owners.insert(id);
            }
        }
        if c["trackId"]
            .as_str()
            .is_none_or(|id| !track_ids.contains(id))
        {
            missing_track_count += 1;
        }
        if c["start"]
            .as_f64()
            .is_none_or(|n| !n.is_finite() || n < 0.0)
            || c["duration"]
                .as_f64()
                .is_none_or(|n| !n.is_finite() || n <= 0.0)
        {
            invalid_timing_count += 1;
            if invalid_timing.len() < 40 {
                invalid_timing.push(c["id"].clone());
            }
        }
    }
    let mut orphan_count = 0;
    let mut orphan_sample = Vec::new();
    for c in clips.iter().filter(|c| c.get("canvasOwner").is_some()) {
        if c["canvasOwner"]
            .as_str()
            .is_none_or(|id| !owners.contains(id))
        {
            orphan_count += 1;
            if orphan_sample.len() < 40 {
                orphan_sample.push(c["id"].clone());
            }
        }
    }
    // Check the canonical hierarchy using the shared native model, not a parallel group engine.
    let compound_validation =
        serde_json::from_value::<concat_project::model::Project>(view["project"].clone())
            .map_err(|e| e.to_string())
            .and_then(|p| {
                let timeline = p.active();
                concat_project::compound::validate_parent_contract(timeline)
                    .map_err(|e| e.to_string())
            });
    let mut lanes: BTreeMap<&str, Vec<&Value>> = BTreeMap::new();
    for c in clips.iter().filter(|c| original(c)) {
        lanes
            .entry(c["trackId"].as_str().unwrap_or(""))
            .or_default()
            .push(c);
    }
    let (mut gaps, mut overlaps) = (Vec::new(), Vec::new());
    let (mut gap_count, mut overlap_count) = (0, 0);
    let rate = view["settings"]["rateNum"].as_f64().unwrap_or(30.0)
        / view["settings"]["rateDen"].as_f64().unwrap_or(1.0).max(1.0);
    let tolerance = 0.5 / rate.max(1.0);
    for (track, mut lane) in lanes {
        lane.sort_by(|a, b| num(a, "start").total_cmp(&num(b, "start")));
        let mut end = 0.0_f64;
        for c in lane {
            let start = num(c, "start");
            if start > end + tolerance {
                gap_count += 1;
                if gaps.len() < 40 {
                    gaps.push(json!({"trackId":track,"start":end,"end":start}));
                }
            } else if start < end - tolerance {
                overlap_count += 1;
                if overlaps.len() < 40 {
                    overlaps.push(
                        json!({"trackId":track,"clipId":c["id"],"start":start,"previousEnd":end}),
                    );
                }
            }
            end = end.max(clip_end(c));
        }
    }
    let picture_end = clips
        .iter()
        .filter(|c| original(c))
        .map(clip_end)
        .fold(0.0, f64::max);
    let audio_end = clips
        .iter()
        .filter(|c| c["kind"] == "audio")
        .map(clip_end)
        .fold(0.0, f64::max);
    Ok(
        json!({"gapCount":gap_count,"overlapCount":overlap_count,"compoundHierarchyValid":compound_validation.is_ok(),"compoundHierarchyError":compound_validation.err(),"orphanCanvasCount":orphan_count,"orphanCanvasSample":orphan_sample,"duplicateClipIdCount":duplicate_count,"duplicateClipIdSample":duplicate_ids,"invalidTimingCount":invalid_timing_count,"invalidTimingSample":invalid_timing,"missingTrackReferenceCount":missing_track_count,"gapsSample":gaps,"overlapsSample":overlaps,"missingMediaReferenceCount":missing_count,"missingMediaReferenceSample":missing_sample,"pictureEnd":picture_end,"audioEnd":audio_end,"endpointDifference":picture_end-audio_end,"note":"Lane gaps may be intentional; references only, not filesystem or perceptual sync checks."}),
    )
}
/// Stable sampling independent of input order, process and Rust's hash implementation.
fn recipe_rank(seed: &str, operation: usize, id: &str) -> u64 {
    let key = format!("{seed}\0{operation}\0{id}");
    key.bytes().fold(0xcbf29ce484222325u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x100000001b3)
    })
}

/// Compile a portable, versioned recipe into the existing native batch contract.
/// Planning never mutates the project and never claims GPU/render validation.
fn plan_recipe(view: &Value, args: &Value) -> Result<Value, ApiError> {
    let recipe = &args["recipe"];
    let contract = schema("recipe_plan");
    crate::schema::check(&contract, args, &contract, "recipe_plan")
        .map_err(|_| ApiError::invalid("Invalid versioned recipe or native operation schema"))?;
    if let Some(expected) = args.get("expectedRevision") {
        if expected.as_str() != Some(revision(&view["project"]).as_str()) {
            return Err(ApiError::new(
                ErrorCode::Refused,
                "Project changed since analysis; reread narration and timeline",
            ));
        }
    }
    let batch_contract = schema("batch_edit");
    let expected_revision = args.get("expectedRevision").cloned().unwrap_or_else(|| json!(revision(&view["project"])));
    let validation_batch = json!({"path":args["path"],"expectedRevision":expected_revision,"operations":recipe["operations"]});
    crate::schema::check(
        &batch_contract,
        &validation_batch,
        &batch_contract,
        "recipe operations",
    )
    .map_err(|_| ApiError::invalid("Recipe operation does not satisfy batch_edit schema"))?;
    let seed = recipe["seed"]
        .as_str()
        .ok_or_else(|| ApiError::invalid("Missing seed"))?;
    let percent = recipe["samplePercent"].as_u64().unwrap_or(100) as usize;
    let adaptive = recipe["adaptive"] == true;
    let editable: HashSet<_> = view["editableTrackIds"]
        .as_array()
        .ok_or_else(|| {
            ApiError::invalid("Recipe planning requires live editable-track inspection")
        })?
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let clips = active(view)?["clips"]
        .as_array()
        .ok_or_else(|| ApiError::invalid("Missing clips"))?;
    let mut by_id = BTreeMap::new();
    for c in clips.iter().filter(|c| original(c)) {
        if let Some(id) = c["id"].as_str() {
            if by_id.insert(id, c).is_some() {
                return Err(ApiError::invalid("Duplicate original clip ID"));
            }
        }
    }
    let mut operations = Vec::new();
    let mut report = Vec::new();
    for (index, op) in recipe["operations"]
        .as_array()
        .ok_or_else(|| ApiError::invalid("Missing operations"))?
        .iter()
        .enumerate()
    {
        if matches!(
            op["action"].as_str(),
            Some("clip_group" | "adjustment_layer_add")
        ) {
            if percent != 100 {
                return Err(ApiError::invalid(
                    "Explicit timeline operations require samplePercent 100",
                ));
            }
            let count = if op["action"] == "clip_group" {
                let ids = op["clipIds"]
                    .as_array()
                    .ok_or_else(|| ApiError::invalid("Missing group IDs"))?;
                for id in ids {
                    if !clips.iter().any(|c| {
                        c["id"] == *id
                            && c["trackId"].as_str().is_some_and(|t| editable.contains(t))
                            && [
                                "canvasOwner",
                                "concatOverlayMember",
                                "gpuCaptionSource",
                                "captionWords",
                            ]
                            .iter()
                            .all(|k| c.get(*k).is_none())
                    }) {
                        return Err(ApiError::invalid("Group target missing or protected"));
                    }
                }
                ids.len()
            } else {
                1
            };
            report.push(
                json!({"operation":index,"action":op["action"],"requested":count,"selected":count}),
            );
            operations.push(op.clone());
            continue;
        }
        if op["action"] == "overlay_group" {
            if percent != 100 {
                return Err(ApiError::invalid(
                    "Explicit overlay groups require samplePercent 100",
                ));
            }
            let rows = op["parameters"].as_array();
            let style_field = |row: &Value| {
                matches!(
                    row["field"].as_str(),
                    Some("textStyle" | "motionStyle" | "typographyLink" | "typographySync")
                )
            };
            let standalone = op["mode"] == "parameters"
                && rows.is_some_and(|rows| {
                    !rows.is_empty()
                        && rows
                            .iter()
                            .all(|row| row["clipId"] == op["groupId"] && style_field(row))
                })
                && clips.iter().any(|c| {
                    c["id"] == op["groupId"]
                        && c["concatClipGroup"].as_str().is_none()
                        && custom_text(c)
                });
            let members: Vec<_> = clips
                .iter()
                .filter(|c| {
                    if standalone {
                        c["id"] == op["groupId"]
                    } else {
                        c["concatClipGroup"] == op["groupId"]
                    }
                })
                .collect();
            let valid_count = if standalone {
                members.len() == 1
            } else {
                (2..=25).contains(&members.len())
            };
            if !valid_count
                || members.iter().any(|c| {
                    let ordinary_title = op["mode"] == "parameters"
                        && custom_text(c)
                        && rows.is_some_and(|rows| {
                            rows.iter()
                                .filter(|row| row["clipId"] == c["id"])
                                .all(style_field)
                        });
                    (c["concatOverlayMember"] != true && !ordinary_title)
                        || !(matches!(c["kind"].as_str(), Some("shape" | "image" | "video"))
                            && c.get("canvasOwner").is_none()
                            || custom_text(c)
                            || c["kind"] == "layer"
                                && c["videoEffects"].as_array().is_some_and(|a| {
                                    a.len() == 1 && a[0]["id"] == "concat.gaussian-blur"
                                }))
                        || c["trackId"].as_str().is_none_or(|t| !editable.contains(t))
                })
                || rows.is_some_and(|rows| {
                    rows.iter()
                        .any(|row| !members.iter().any(|c| c["id"] == row["clipId"]))
                })
            {
                return Err(ApiError::invalid(
                    "Overlay or Typography target is missing, protected or not fully editable",
                ));
            }
            report.push(json!({"operation":index,"action":"overlay_group","requested":members.len(),"selected":members.len()}));
            operations.push(op.clone());
            continue;
        }
        if op["action"] == "overlay_add" {
            if percent != 100 {
                return Err(ApiError::invalid(
                    "Explicit overlays require samplePercent 100",
                ));
            }
            let count = op["layers"].as_array().map_or(1, Vec::len);
            report.push(json!({"operation":index,"action":"overlay_add","requested":count,"selected":count}));
            operations.push(op.clone());
            continue;
        }
        if op["action"] == "sfx_add" {
            if percent != 100 {
                return Err(ApiError::invalid(
                    "Explicit SFX placement requires samplePercent 100",
                ));
            }
            if op["trackId"]
                .as_str()
                .is_none_or(|track| !editable.contains(track))
            {
                return Err(ApiError::invalid("SFX track is not editable"));
            }
            if !view["project"]["media"].as_array().is_some_and(|items| {
                items
                    .iter()
                    .any(|m| m["id"] == op["mediaId"] && m["kind"] == "audio")
            }) {
                return Err(ApiError::invalid(
                    "Import the local sound before planning SFX placement",
                ));
            }
            report.push(json!({"operation":index,"action":"sfx_add","requested":1,"selected":1}));
            operations.push(op.clone());
            continue;
        }
        if op["action"] == "visual_pacing" {
            if percent != 100 {
                return Err(ApiError::invalid(
                    "Explicit pacing requires samplePercent 100",
                ));
            }
            validate_pacing(op)?;
            let track = op["trackId"]
                .as_str()
                .ok_or_else(|| ApiError::invalid("Missing visual track"))?;
            if !editable.contains(track) {
                return Err(ApiError::invalid("Pacing track is not editable"));
            }
            if !clips.iter().any(|c| {
                c["id"] == op["sourceClipId"]
                    && c["trackId"] != track
                    && matches!(c["kind"].as_str(), Some("audio" | "video"))
            }) {
                return Err(ApiError::invalid(
                    "Choose an existing narration clip on a separate track",
                ));
            }
            let spans = op["spans"].as_array().expect("validated spans");
            for row in spans {
                let c = by_id
                    .get(row["clipId"].as_str().expect("validated ID"))
                    .ok_or_else(|| {
                        ApiError::invalid("Pacing target must be an original picture")
                    })?;
                if c["trackId"] != track {
                    return Err(ApiError::invalid(
                        "All pacing targets must be on the specified visual track",
                    ));
                }
            }
            report.push(json!({"operation":index,"action":op["action"],"requested":spans.len(),"selected":spans.len()}));
            operations.push(op.clone());
            continue;
        }
        if matches!(
            op["action"].as_str(),
            Some("text_add" | "text_edit" | "text_remove" | "text_group")
        ) {
            if percent != 100 {
                return Err(ApiError::invalid(
                    "Explicit text operations require samplePercent 100",
                ));
            }
            validate_text_operation(op)?;
            let count = if op["action"] == "text_add" {
                if op["trackId"]
                    .as_str()
                    .is_none_or(|track| !editable.contains(track))
                {
                    return Err(ApiError::invalid("Text track is not editable"));
                }
                1
            } else {
                let ids = op["clipIds"]
                    .as_array()
                    .ok_or_else(|| ApiError::invalid("Missing text IDs"))?;
                if op.get("start").is_some()
                    || op.get("trackId").is_some()
                    || op.get("duration").is_some()
                {
                    if ids.len() != 1 {
                        return Err(ApiError::invalid(
                            "Title timing edits require one explicit clip",
                        ));
                    }
                    if op["trackId"]
                        .as_str()
                        .is_some_and(|t| !editable.contains(t))
                    {
                        return Err(ApiError::invalid("Title destination not editable"));
                    }
                }
                let mut seen = HashSet::new();
                for value in ids {
                    let id = value
                        .as_str()
                        .ok_or_else(|| ApiError::invalid("Invalid text ID"))?;
                    if !seen.insert(id)
                        || !clips.iter().any(|c| {
                            c["id"] == id
                                && custom_text(c)
                                && c["trackId"].as_str().is_some_and(|t| editable.contains(t))
                        })
                    {
                        return Err(ApiError::invalid(
                            "Text target must be a unique editable non-caption title",
                        ));
                    }
                }
                ids.len()
            };
            report.push(
                json!({"operation":index,"action":op["action"],"requested":count,"selected":count}),
            );
            operations.push(op.clone());
            continue;
        }
        if op["action"] == "native_commands" {
            if percent != 100 {
                return Err(ApiError::invalid(
                    "Explicit native commands require samplePercent 100",
                ));
            }
            let ids = native_command_targets(&op["commands"])?;
            let commands = op["commands"].as_array().expect("validated commands");
            if commands[0]["op"] == "setParentTransition" {
                if op.get("compoundGroupId").is_some() {
                    return Err(ApiError::invalid(
                        "Parent transition cannot use child scope",
                    ));
                }
                let scope = commands[0]["scopeId"].as_str();
                if let Some(scope_id) = scope {
                    if !clips.iter().any(|c| {
                        c["concatClipGroup"].as_str() == Some(scope_id)
                            || c["concatClipGroupAncestors"]
                                .as_array()
                                .is_some_and(|a| a.iter().any(|g| g.as_str() == Some(scope_id)))
                    }) {
                        return Err(ApiError::invalid("Parent transition scope does not exist"));
                    }
                }
                let surface_parent = |id: &str| -> Option<Option<String>> {
                    if let Some(clip) = clips.iter().find(|c| c["id"].as_str() == Some(id)) {
                        let parent = clip["concatClipGroupAncestors"]
                            .as_array()
                            .and_then(|a| a.first())
                            .and_then(Value::as_str)
                            .or_else(|| clip["concatClipGroup"].as_str())
                            .map(str::to_owned);
                        return Some(parent);
                    }
                    let members: Vec<_> = clips
                        .iter()
                        .filter(|c| {
                            c["concatClipGroup"].as_str() == Some(id)
                                || c["concatClipGroupAncestors"]
                                    .as_array()
                                    .is_some_and(|a| a.iter().any(|g| g.as_str() == Some(id)))
                        })
                        .collect();
                    if members.is_empty() {
                        return None;
                    }
                    let parent = members.iter().find_map(|c| {
                        let ancestors = c["concatClipGroupAncestors"].as_array()?;
                        let at = ancestors.iter().position(|g| g.as_str() == Some(id))?;
                        ancestors
                            .get(at + 1)
                            .and_then(Value::as_str)
                            .or_else(|| c["concatClipGroup"].as_str())
                            .map(str::to_owned)
                    });
                    Some(parent)
                };
                for field in ["outgoingId", "incomingId"] {
                    let id = commands[0][field]
                        .as_str()
                        .ok_or_else(|| ApiError::invalid("Missing parent transition surface"))?;
                    let members: Vec<_> = clips
                        .iter()
                        .filter(|c| {
                            c["id"].as_str() == Some(id)
                                || c["concatClipGroup"].as_str() == Some(id)
                                || c["concatClipGroupAncestors"]
                                    .as_array()
                                    .is_some_and(|a| a.iter().any(|g| g.as_str() == Some(id)))
                        })
                        .collect();
                    if members.is_empty()
                        || members
                            .iter()
                            .any(|c| c["trackId"].as_str().is_none_or(|t| !editable.contains(t)))
                    {
                        return Err(ApiError::invalid(
                            "Parent transition surface is missing or contains a locked or hidden track",
                        ));
                    }
                    if surface_parent(id) != Some(scope.map(str::to_owned)) {
                        return Err(ApiError::invalid(
                            "Parent transition surfaces must share the specified parent scope",
                        ));
                    }
                }
                report.push(
                    json!({"operation":index,"action":op["action"],"requested":1,"selected":1}),
                );
                operations.push(op.clone());
                continue;
            }
            if matches!(
                commands[0]["op"].as_str(),
                Some(
                    "setCompoundStyle"
                        | "applyCompoundMotion"
                        | "applyCompoundEffect"
                        | "retimeCompound"
                        | "setCompoundGeometry"
                )
            ) {
                if op.get("compoundGroupId").is_some() {
                    return Err(ApiError::invalid("Parent edit cannot use child scope"));
                }
                let group = commands[0]["groupId"]
                    .as_str()
                    .ok_or_else(|| ApiError::invalid("Missing parent ID"))?;
                let members: Vec<_> = clips
                    .iter()
                    .filter(|c| {
                        c["concatClipGroup"].as_str() == Some(group)
                            || c["concatClipGroupAncestors"]
                                .as_array()
                                .is_some_and(|a| a.iter().any(|g| g.as_str() == Some(group)))
                    })
                    .collect();
                if !(1..=512).contains(&members.len())
                    || members
                        .iter()
                        .any(|c| c["trackId"].as_str().is_none_or(|t| !editable.contains(t)))
                {
                    return Err(ApiError::invalid(
                        "Parent missing or contains a locked or hidden track",
                    ));
                }
                report.push(
                    json!({"operation":index,"action":op["action"],"requested":1,"selected":1}),
                );
                operations.push(op.clone());
                continue;
            }
            let creation = commands
                .iter()
                .any(|c| c["op"] == "insertMedia" || c["op"] == "dragClips");
            if creation && (op["compoundGroupId"].as_str().is_none() || commands.len() != 1) {
                return Err(ApiError::invalid(
                    "Compound insertion or duplication must be a separate scoped native command",
                ));
            }
            for id in &ids {
                let c = if let Some(group) = op["compoundGroupId"].as_str() {
                    clips
                        .iter()
                        .find(|c| {
                            c["id"].as_str() == Some(id.as_str())
                                && (c["concatClipGroup"].as_str() == Some(group)
                                    || c["concatClipGroupAncestors"].as_array().is_some_and(|a| {
                                        a.iter().any(|g| g.as_str() == Some(group))
                                    }))
                        })
                        .ok_or_else(|| {
                            ApiError::invalid("Native command target is outside compound")
                        })?
                } else {
                    *by_id.get(id.as_str()).ok_or_else(|| {
                        ApiError::invalid(
                            "Native command target must be an existing original picture",
                        )
                    })?
                };
                if c["trackId"]
                    .as_str()
                    .is_none_or(|track| !editable.contains(track))
                {
                    return Err(ApiError::invalid(
                        "Native command targets a locked or non-editable track",
                    ));
                }
            }
            for command in op["commands"].as_array().expect("validated commands") {
                if (matches!(
                    command["op"].as_str(),
                    Some(
                        "splitClips"
                            | "removeClips"
                            | "setClipSpeed"
                            | "setClipTransform"
                            | "setEffectKey"
                            | "clearEffectKey"
                            | "clearEffectKeys"
                    )
                ) || (command["op"] == "trimClip" && command["ripple"] == true))
                    && op["compoundGroupId"].as_str().is_none()
                {
                    return Err(ApiError::invalid(
                        "This native command requires an explicit compound scope",
                    ));
                }
                if command["op"] == "moveClips" {
                    for movement in command["moves"].as_array().expect("validated moves") {
                        if movement["trackId"]
                            .as_str()
                            .is_none_or(|track| !editable.contains(track))
                        {
                            return Err(ApiError::invalid(
                                "Move destination is locked or non-editable",
                            ));
                        }
                    }
                }
            }
            let count = if creation { 1 } else { ids.len() };
            report.push(
                json!({"operation":index,"action":op["action"],"requested":count,"selected":count}),
            );
            operations.push(op.clone());
            continue;
        }
        let mode = op["mode"].as_str().unwrap_or("");
        // Both production backends use replay-stable native selection for planned random modes.
        let mut ids: Vec<String> = if let Some(explicit) = op["clipIds"].as_array() {
            explicit
                .iter()
                .map(|v| {
                    v.as_str()
                        .map(str::to_owned)
                        .ok_or_else(|| ApiError::invalid("Invalid clip ID"))
                })
                .collect::<Result<_, _>>()?
        } else {
            let mut filter = target_args(&op["target"])?;
            // Do not silently skip locked tracks: inspect the entire requested scope.
            filter["editableOnly"] = json!(false);
            if let Some(group) = op.get("compoundGroupId") {
                filter["compoundGroupId"] = group.clone();
            }
            let page = select_with_scope(view, &filter, true)?;
            if page["nextOffset"] != Value::Null {
                return Err(ApiError::invalid(
                    "Recipe target exceeds 8192 original clips",
                ));
            }
            page["clipIds"]
                .as_array()
                .ok_or_else(|| ApiError::invalid("Missing target IDs"))?
                .iter()
                .map(|v| {
                    v.as_str()
                        .map(str::to_owned)
                        .ok_or_else(|| ApiError::invalid("Invalid clip ID"))
                })
                .collect::<Result<_, _>>()?
        };
        let mut seen = HashSet::new();
        for id in &ids {
            if !seen.insert(id.as_str()) {
                return Err(ApiError::invalid("Duplicate recipe clip ID"));
            }
            let c = by_id.get(id.as_str()).ok_or_else(|| {
                ApiError::invalid("Recipe target must be an existing original picture")
            })?;
            if c["trackId"]
                .as_str()
                .is_none_or(|track| !editable.contains(track))
            {
                return Err(ApiError::invalid(
                    "Recipe target contains locked or non-editable tracks",
                ));
            }
            if let Some(group) = op["compoundGroupId"].as_str() {
                if c["concatClipGroup"].as_str() != Some(group)
                    && !c["concatClipGroupAncestors"]
                        .as_array()
                        .is_some_and(|a| a.iter().any(|v| v.as_str() == Some(group)))
                {
                    return Err(ApiError::invalid("Recipe target is outside compound"));
                }
                if op["action"] == "bulk_adjustment" && mode == "canvas" {
                    return Err(ApiError::invalid("Canvas layout requires ungrouped media"));
                }
            }
            if op["action"] == "bulk_canvas"
                && c["concatClipGroup"].as_str().is_some_and(|g| !g.is_empty())
            {
                return Err(ApiError::invalid(
                    "Canvas layout requires ungrouped media; use compound parent Canvas Motion instead",
                ));
            }
        }
        // A reusable recipe can omit a missing media family. For cuts, only
        // adjacent original picture seams are eligible, not the first clip.
        // The native editor still validates collisions, frame room and media.
        if adaptive && op["action"] == "bulk_transition" && mode == "apply" {
            ids.retain(|id| {
                let incoming = by_id[id.as_str()];
                let mut lane: Vec<_> = clips
                    .iter()
                    .filter(|c| c["trackId"] == incoming["trackId"])
                    .collect();
                lane.sort_by(|a, b| {
                    num(a, "start")
                        .total_cmp(&num(b, "start"))
                        .then_with(|| a["id"].as_str().cmp(&b["id"].as_str()))
                });
                lane.windows(2).any(|pair| {
                    pair[1]["id"] == incoming["id"]
                        && original(pair[0])
                        && op["compoundGroupId"].as_str().is_none_or(|group| {
                            pair[0]["concatClipGroup"].as_str() == Some(group)
                                || pair[0]["concatClipGroupAncestors"]
                                    .as_array()
                                    .is_some_and(|a| a.iter().any(|v| v.as_str() == Some(group)))
                        })
                        && (clip_end(pair[0]) - num(incoming, "start")).abs() < 0.5 / 30.0
                        && num(pair[0], "duration").min(num(incoming, "duration")) >= 0.1
                })
            });
        }
        if ids.is_empty() {
            if adaptive && op.get("target").is_some() {
                report.push(json!({"operation":index,"action":op["action"],"requested":0,"selected":0,"skipped":"No eligible scoped targets"}));
                continue;
            }
            return Err(ApiError::invalid("Recipe operation has no targets"));
        }
        let requested = ids.len();
        ids.sort_by(|a, b| {
            recipe_rank(seed, index, a)
                .cmp(&recipe_rank(seed, index, b))
                .then_with(|| a.cmp(b))
        });
        ids.truncate((requested * percent).div_ceil(100));
        ids.sort_by(|a, b| {
            num(by_id[a.as_str()], "start")
                .total_cmp(&num(by_id[b.as_str()], "start"))
                .then_with(|| a.cmp(b))
        });
        report.push(json!({"operation":index,"action":op["action"],"requested":requested,"selected":ids.len()}));
        let mut resolved = op.clone();
        let fields = resolved
            .as_object_mut()
            .ok_or_else(|| ApiError::invalid("Invalid operation"))?;
        fields.remove("target");
        fields.insert("clipIds".to_owned(), json!(ids));
        operations.push(resolved);
    }
    if operations.is_empty() {
        return Err(ApiError::invalid("No eligible operations in recipe"));
    }
    let batch = json!({"path":args["path"],"expectedRevision":revision(&view["project"]),"requireAll":!adaptive,"dryRun":true,"operations":operations});
    let batch_schema = schema("batch_edit");
    crate::schema::check(&batch_schema, &batch, &batch_schema, "batch_edit")
        .map_err(|_| ApiError::invalid("Resolved recipe does not satisfy native batch schema"))?;
    Ok(
        json!({"recipeVersion":1,"name":recipe["name"],"seed":seed,"samplePercent":percent,
        "batch":batch,"operations":report,"validation":"schema_scope_revision_only","gpuVerified":false,
        "note":"Read-only plan. Submit batch unchanged for native dry-run; explicitly set dryRun false and pass the reported expectedCandidateRevision only to apply after successful validation. GPU rendering remains unverified."}),
    )
}

fn quality_report(view: &Value) -> Result<Value, ApiError> {
    let mut out = validate(view)?;
    let mut lanes: BTreeMap<&str, Vec<&Value>> = BTreeMap::new();
    let clips = active(view)?["clips"]
        .as_array()
        .ok_or_else(|| ApiError::invalid("Missing clips"))?;
    for c in clips.iter().filter(|c| original(c)) {
        lanes
            .entry(c["trackId"].as_str().unwrap_or(""))
            .or_default()
            .push(c);
    }
    let mut image_count = 0usize;
    let mut images_without_motion = 0usize;
    let mut repeated_transitions = 0usize;
    let mut repeated_motions = 0usize;
    for lane in lanes.values_mut() {
        lane.sort_by(|a, b| {
            num(a, "start")
                .total_cmp(&num(b, "start"))
                .then_with(|| a["id"].as_str().cmp(&b["id"].as_str()))
        });
        let mut prev_transition: Option<&str> = None;
        let mut prev_motion: Option<String> = None;
        for c in lane.iter().copied() {
            let transition = c.pointer("/transitionIn/id").and_then(Value::as_str);
            if transition.is_some() && transition == prev_transition {
                repeated_transitions += 1;
            }
            prev_transition = transition;
            let motion = c
                .get("generatedMotionV1")
                .filter(|v| !v.is_null())
                .map(Value::to_string)
                .or_else(|| {
                    c["keys"]
                        .as_array()
                        .filter(|v| !v.is_empty())
                        .map(|v| json!(v).to_string())
                });
            if c["kind"] == "image" {
                image_count += 1;
                if motion.is_none() {
                    images_without_motion += 1;
                }
                if motion.is_some() && motion == prev_motion {
                    repeated_motions += 1;
                }
                prev_motion = motion;
            } else {
                prev_motion = None;
            }
        }
    }
    out["imageCount"] = json!(image_count);
    out["imagesWithoutRecordedMotion"] = json!(images_without_motion);
    out["adjacentRepeatedTransitionIds"] = json!(repeated_transitions);
    out["adjacentIdenticalImageMotionRecords"] = json!(repeated_motions);
    out["semanticAnalysisAvailable"] = json!(false);
    out["visualQualityVerified"] = json!(false);
    out["gpuVerified"] = json!(false);
    out["qualityNote"] = json!(
        "Structural and recorded-motion observations only; repetitions and static images may be intentional. No face, audio content, framing, preview or GPU render analysis."
    );
    Ok(out)
}

/// Inspect one visual clip and the compositing stack at a bounded instant.
/// Alpha-channel presence is never inferred from a filename or extension:
/// the current MediaItem model does not persist a decoded alpha probe.
pub(crate) fn compositing_inspect(view: &Value, args: &Value) -> Result<Value, ApiError> {
    let invalid = |message: &str| ApiError::invalid(format!("compositing_inspect: {message}"));
    let clip_id = args
        .get("clipId")
        .and_then(Value::as_str)
        .filter(|id| !id.trim().is_empty())
        .ok_or_else(|| invalid("clipId is required"))?;
    let project: concat_project::model::Project = serde_json::from_value(view["project"].clone())
        .map_err(|error| {
        ApiError::failed(format!(
            "could not read project for compositing inspection: {error}"
        ))
    })?;
    let timeline = project.active();
    let target = timeline
        .clip(clip_id)
        .ok_or_else(|| invalid("selected clip does not exist on the active timeline"))?;
    if !target.kind.is_visual() {
        return Err(invalid("compositing inspection requires a visual clip"));
    }
    let target_track_index = timeline
        .tracks
        .iter()
        .position(|track| track.id == target.track_id)
        .ok_or_else(|| invalid("selected clip refers to a missing track"))?;
    let target_end = target.start + target.duration;
    let time_value = args.get("time");
    let start_value = args.get("startTime");
    let end_value = args.get("endTime");
    let (range_start, range_end, sample_time, is_range) = if let Some(value) = time_value {
        if start_value.is_some() || end_value.is_some() {
            return Err(invalid(
                "supply time or the startTime/endTime pair, not both",
            ));
        }
        let time = value
            .as_f64()
            .filter(|time| time.is_finite())
            .ok_or_else(|| invalid("time must be finite timeline seconds"))?;
        if time < target.start || time >= target_end {
            return Err(invalid(
                "time must fall inside the selected clip's [start, end) interval",
            ));
        }
        (time, time, time, false)
    } else if start_value.is_some() || end_value.is_some() {
        let start = start_value
            .and_then(Value::as_f64)
            .filter(|value| value.is_finite())
            .ok_or_else(|| invalid("startTime and endTime must both be finite timeline seconds"))?;
        let end = end_value
            .and_then(Value::as_f64)
            .filter(|value| value.is_finite())
            .ok_or_else(|| invalid("startTime and endTime must both be finite timeline seconds"))?;
        if start < target.start || end > target_end || start >= end {
            return Err(invalid(
                "the requested range must satisfy clip.start <= startTime < endTime <= clip.end",
            ));
        }
        (start, end, (start + end) * 0.5, true)
    } else {
        let time = target.start + target.duration * 0.5;
        (time, time, time, false)
    };
    let requested_fields: Option<Vec<String>> = args
        .get("fields")
        .map(|value| {
            let values = value
                .as_array()
                .filter(|values| (1..=8).contains(&values.len()))
                .ok_or_else(|| invalid("fields must contain one to eight section names"))?;
            let allowed = [
                "opacity",
                "blend",
                "alpha",
                "mask",
                "crop",
                "transitions",
                "underlyingLayers",
                "isolationPlan",
            ];
            let mut output: Vec<String> = Vec::with_capacity(values.len());
            for value in values {
                let field = value
                    .as_str()
                    .filter(|field| allowed.contains(field))
                    .ok_or_else(|| invalid("fields contains an unsupported section name"))?;
                if output.iter().any(|existing| existing.as_str() == field) {
                    return Err(invalid("fields values must be unique"));
                }
                output.push(field.to_owned());
            }
            Ok(output)
        })
        .transpose()?;
    let wants = |field: &str| {
        requested_fields.as_ref().map_or(true, |fields| {
            fields.iter().any(|value| value.as_str() == field)
        })
    };
    let max_layers = match args.get("maxLayers") {
        None => 32,
        Some(value) => value
            .as_u64()
            .filter(|count| (1..=128).contains(count))
            .ok_or_else(|| invalid("maxLayers must be an integer from 1 to 128"))?
            as usize,
    };

    let alpha_status = |clip: &concat_project::model::Clip| -> Value {
        if clip.media_id.is_empty() {
            json!({"status":"not_applicable","reason":"This authored clip has no source media."})
        } else if project.media_by_id(&clip.media_id).is_none() {
            json!({"status":"missing_media_reference","reason":"The clip's mediaId is not present in the project media bin."})
        } else {
            json!({"status":"not_recorded","fileAvailability":"not_checked",
                "reason":"The current media model does not persist decoded alpha-channel availability. No filename or extension inference was used."})
        }
    };
    let layer_of = |clip: &concat_project::model::Clip, track_index: usize, at: f64| -> Value {
        let progress = ((at - clip.start) / clip.duration.max(1.0 / 60.0)).clamp(0.0, 1.0);
        let opacity = clip.value_at(concat_project::model::KeyProperty::Opacity, progress);
        let mask_opacity = clip
            .mask
            .as_ref()
            .map(|_| clip.value_at(concat_project::model::KeyProperty::MaskOpacity, progress));
        let mask = clip
            .mask
            .as_ref()
            .map(|mask| {
                let mut value = serde_json::to_value(mask).unwrap_or(Value::Null);
                if let Some(object) = value.as_object_mut() {
                    object.insert(
                        "opacityAtTime".into(),
                        json!(mask_opacity.unwrap_or(mask.opacity)),
                    );
                }
                value
            })
            .unwrap_or(Value::Null);
        let blend = if clip.blend.is_empty() {
            "normal"
        } else {
            clip.blend.as_str()
        };
        json!({
            "clipId":clip.id,"trackId":clip.track_id,"trackOrderIndex":track_index,
            "kind":clip.kind,"mediaId":if clip.media_id.is_empty(){Value::Null}else{json!(clip.media_id)},
            "name":clip.name,"start":clip.start,"end":clip.start+clip.duration,"evaluatedAt":at,
            "effectiveOpacityAtTime":opacity,
            "opacityScope":"clip-level opacity after keyframes; per-pixel alpha also depends on source alpha, mask coverage and transition shading",
            "blendMode":blend,"mask":mask,"maskOpacityAtTime":mask_opacity,
            "fadeIn":clip.fade_in,"fadeOut":clip.fade_out,
            "transitionIn":serde_json::to_value(&clip.transition_in).unwrap_or(Value::Null),
            "alphaAvailability":alpha_status(clip)
        })
    };
    let mut stack: Vec<(usize, f64, Value)> = Vec::new();
    for clip in &timeline.clips {
        let track_index = match timeline
            .tracks
            .iter()
            .position(|track| track.id == clip.track_id)
        {
            Some(index) => index,
            None => continue,
        };
        if !timeline.tracks[track_index].visible || !clip.kind.is_visual() {
            continue;
        }
        let clip_end = clip.start + clip.duration;
        let overlaps = if is_range {
            clip.start < range_end && clip_end > range_start
        } else {
            clip.start <= sample_time && clip_end > sample_time
        };
        if !overlaps {
            continue;
        }
        if !wants("underlyingLayers") {
            continue;
        }
        let overlap_start = if is_range {
            clip.start.max(range_start)
        } else {
            sample_time
        };
        let overlap_end = if is_range {
            clip_end.min(range_end)
        } else {
            sample_time
        };
        let layer_time = if is_range {
            (overlap_start + overlap_end) * 0.5
        } else {
            sample_time
        };
        let mut layer = layer_of(clip, track_index, layer_time);
        if is_range {
            layer["overlapStart"] = json!(overlap_start);
            layer["overlapEnd"] = json!(overlap_end);
        }
        stack.push((track_index, clip.start, layer));
        if wants("underlyingLayers") && stack.len() > max_layers {
            return Err(invalid(&format!(
                "More than maxLayers={max_layers} visible layers overlap this query; narrow the time range, raise maxLayers up to 128, or omit underlyingLayers"
            )));
        }
    }
    // The render plan's contract is bottom-most first. Track order is the
    // timeline's stored order; clips on one track are ordered by start.
    stack.sort_by(|left, right| {
        left.0
            .cmp(&right.0)
            .then_with(|| left.1.total_cmp(&right.1))
    });
    let layer_count = stack.len();
    let mut stack_values: Vec<Value> = stack.iter().map(|(_, _, value)| value.clone()).collect();
    let target_position = stack
        .iter()
        .position(|(_, _, value)| value["clipId"].as_str() == Some(clip_id));
    let target_visible = if wants("underlyingLayers") {
        target_position.is_some()
    } else {
        timeline.tracks[target_track_index].visible
    };
    let mut target_layer = layer_of(target, target_track_index, sample_time);
    let mut underlying: Vec<Value> = target_position
        .map(|position| stack_values[..position].to_vec())
        .unwrap_or_default();
    let mut above: Vec<Value> = target_position
        .map(|position| stack_values[position + 1..].to_vec())
        .unwrap_or_default();
    let mut same_track_overlaps: Vec<Value> = stack_values
        .iter()
        .filter(|layer| {
            layer["trackId"].as_str() == Some(target.track_id.as_str())
                && layer["clipId"].as_str() != Some(clip_id)
        })
        .cloned()
        .collect();
    let stack_confidence = if same_track_overlaps.is_empty() {
        "unambiguous"
    } else {
        "same_track_overlap_requires_preview"
    };
    let underlying_count = underlying.len();
    let multiple_visible_contributors = stack_values.len() > 1;

    let filter_layer = |layer: &mut Value| {
        if !wants("opacity") {
            if let Some(object) = layer.as_object_mut() {
                object.remove("effectiveOpacityAtTime");
                object.remove("opacityScope");
            }
        }
        if !wants("blend") {
            if let Some(object) = layer.as_object_mut() {
                object.remove("blendMode");
            }
        }
        if !wants("mask") {
            if let Some(object) = layer.as_object_mut() {
                object.remove("mask");
                object.remove("maskOpacityAtTime");
            }
        }
        if !wants("transitions") {
            if let Some(object) = layer.as_object_mut() {
                object.remove("fadeIn");
                object.remove("fadeOut");
                object.remove("transitionIn");
            }
        }
        if !wants("alpha") {
            if let Some(object) = layer.as_object_mut() {
                object.remove("alphaAvailability");
            }
        }
    };
    filter_layer(&mut target_layer);
    for layer in &mut stack_values {
        filter_layer(layer);
    }
    for layer in &mut underlying {
        filter_layer(layer);
    }
    for layer in &mut above {
        filter_layer(layer);
    }
    for layer in &mut same_track_overlaps {
        filter_layer(layer);
    }

    let crop = if wants("crop") {
        target
            .crop
            .map(|crop| serde_json::to_value(crop).unwrap_or(Value::Null))
            .unwrap_or(Value::Null)
    } else {
        Value::Null
    };
    let transition = if wants("transitions") {
        serde_json::to_value(&target.transition_in).unwrap_or(Value::Null)
    } else {
        Value::Null
    };
    let restore_visibility: Vec<Value> = timeline
        .tracks
        .iter()
        .map(|track| json!({"trackId":track.id,"visible":track.visible}))
        .collect();
    let temporary_visibility: Vec<Value> = timeline
        .tracks
        .iter()
        .map(|track| json!({"trackId":track.id,"visible":track.id==target.track_id}))
        .collect();
    let project_revision = view.get("revision").cloned().unwrap_or(Value::Null);

    let mut result = json!({
        "clipId":clip_id,"sampleTime":sample_time,"projectRevision":project_revision.clone(),
        "inspectionRange":if is_range {json!({"start":range_start,"end":range_end})} else {Value::Null},
        "clipProgress":(sample_time-target.start)/target.duration.max(1.0/60.0),
        "target":target_layer,"targetVisible":target_visible,
        "recommendedPreview":{"tool":"preview_frame","time":sample_time,
            "note":"Use this timestamp to inspect actual composited pixels; this report is structural and does not prove perceptual correctness."},
        "fieldsApplied":requested_fields.clone().unwrap_or_else(||vec![
            "opacity".into(),"blend".into(),"alpha".into(),"mask".into(),"crop".into(),
            "transitions".into(),"underlyingLayers".into(),"isolationPlan".into()
        ])
    });
    if wants("crop") {
        result["crop"] = crop;
    }
    if wants("transitions") {
        result["transitionIn"] = transition;
    }
    if wants("alpha") {
        result["alphaEvidence"] = json!(
            "MediaItem has no persisted decoded alpha-channel flag. Alpha availability is reported as unknown and never inferred from filenames."
        );
    }
    if wants("underlyingLayers") {
        if is_range {
            result["layersOverlappingRangeBottomToTop"] = json!(stack_values);
        } else {
            result["visibleLayerStackBottomToTop"] = json!(stack_values);
        }
        result["underlyingVisibleLayers"] = json!(underlying);
        result["upperVisibleLayers"] = json!(above);
        result["sameTrackOverlaps"] = json!(same_track_overlaps);
        result["stackConfidence"] = json!(stack_confidence);
        result["layerCount"] = json!(layer_count);
        result["maxLayers"] = json!(max_layers);
        result["underlyingVisibleLayerCount"] = json!(underlying_count);
        result["multipleVisibleContributors"] = json!(multiple_visible_contributors);
    }
    if wants("isolationPlan") {
        result["isolationPlan"] = json!({
            "expectedRevision":project_revision,
            "temporaryTrackVisibility":temporary_visibility,
            "restoreTrackVisibility":restore_visibility,
            "note":"Plan only; no project changes were made. Use expectedRevision for the temporary visibility edit, then re-read the new revision before restoring these exact booleans. This isolates by track, not by individual clip; same-track overlaps are listed separately."
        });
    }
    Ok(result)
}

/// Resolve source crop bounds and the source-space quadrilateral visible
/// through a fit/fill frame. This is a calculation only; editor commands
/// remain the authority for mutations and preview_frame verifies the render.
pub(crate) fn framing_plan(args: &Value) -> Result<Value, ApiError> {
    let invalid = |message: &str| ApiError::invalid(format!("framing_plan: {message}"));
    let dimension = |key: &str, minimum: u64, maximum: u64| -> Result<u32, ApiError> {
        args.get(key)
            .and_then(Value::as_u64)
            .filter(|value| (*value >= minimum) && (*value <= maximum))
            .map(|value| value as u32)
            .ok_or_else(|| {
                invalid(&format!(
                    "{key} must be an integer from {minimum} to {maximum}"
                ))
            })
    };
    let number = |key: &str, default: f64, minimum: f64, maximum: f64| -> Result<f64, ApiError> {
        let value = match args.get(key) {
            None => default,
            Some(value) => value
                .as_f64()
                .ok_or_else(|| invalid(&format!("{key} must be a number")))?,
        };
        if !value.is_finite() || value < minimum || value > maximum {
            return Err(invalid(&format!(
                "{key} must be finite and between {minimum} and {maximum}"
            )));
        }
        Ok(value)
    };
    let source_width = dimension("sourceWidth", 1, 32768)?;
    let source_height = dimension("sourceHeight", 1, 32768)?;
    let canvas_width = dimension("canvasWidth", 16, 8192)?;
    let canvas_height = dimension("canvasHeight", 16, 8192)?;
    let crop = concat_project::model::Crop {
        left: number("cropLeft", 0.0, 0.0, 0.9)?,
        top: number("cropTop", 0.0, 0.0, 0.9)?,
        right: number("cropRight", 0.0, 0.0, 0.9)?,
        bottom: number("cropBottom", 0.0, 0.0, 0.9)?,
    }
    .tidy();
    let rotation = number("rotationDegrees", 0.0, -360.0, 360.0)?;
    let focal = (
        number("focalX", 0.5, 0.0, 1.0)?,
        number("focalY", 0.5, 0.0, 1.0)?,
    );
    let framing = match args["framing"].as_str() {
        Some("fit") => concat_project::model::Framing::Fit,
        Some("fill") => concat_project::model::Framing::Fill,
        _ => return Err(invalid("framing must be fit or fill")),
    };
    let sw = source_width as f32;
    let sh = source_height as f32;
    let left = (crop.left as f32 * sw).min(sw - 1.0).max(0.0);
    let top = (crop.top as f32 * sh).min(sh - 1.0).max(0.0);
    let cropped_width =
        (((1.0 - crop.left as f32 - crop.right as f32).max(0.1) * sw).max(1.0)).min(sw - left);
    let cropped_height =
        (((1.0 - crop.top as f32 - crop.bottom as f32).max(0.1) * sh).max(1.0)).min(sh - top);
    let picture = (
        f64::from(source_width) * (1.0 - crop.left - crop.right),
        f64::from(source_height) * (1.0 - crop.top - crop.bottom),
    );
    let frame = (canvas_width, canvas_height);
    let scale = concat_project::model::framing_scale(
        framing,
        picture,
        (f64::from(canvas_width), f64::from(canvas_height)),
        rotation,
    )
    .ok_or_else(|| invalid("source or output dimensions cannot be framed"))?;
    let fit = (canvas_width as f32 / cropped_width).min(canvas_height as f32 / cropped_height);
    let fitted_width = (cropped_width * fit).round().max(1.0);
    let fitted_height = (cropped_height * fit).round().max(1.0);
    let (offset_x, offset_y) =
        concat_project::model::framing_focal_offset(picture, frame, scale, rotation, focal)
            .ok_or_else(|| invalid("focal offset cannot be resolved"))?;
    let scale32 = scale as f32;
    let rotation32 = (rotation as f32).to_radians();
    let (sin, cos) = rotation32.sin_cos();
    let fw = canvas_width as f32;
    let fh = canvas_height as f32;
    let centre_x = fw * 0.5 + (offset_x as f32) * fw;
    let centre_y = fh * 0.5 + (offset_y as f32) * fh;
    let frame_corners = [(0.0, 0.0), (fw, 0.0), (fw, fh), (0.0, fh)];
    let mut quad = Vec::with_capacity(4);
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for (x, y) in frame_corners {
        let dx = x - centre_x;
        let dy = y - centre_y;
        let local_x = (dx * cos + dy * sin) / scale32;
        let local_y = (-dx * sin + dy * cos) / scale32;
        let u = local_x / fitted_width + 0.5;
        let v = local_y / fitted_height + 0.5;
        let source_x = left + u * cropped_width;
        let source_y = top + v * cropped_height;
        min_x = min_x.min(source_x);
        min_y = min_y.min(source_y);
        max_x = max_x.max(source_x);
        max_y = max_y.max(source_y);
        quad.push(json!({"x":source_x,"y":source_y,"u":u,"v":v}));
    }
    let crop_right = left + cropped_width;
    let crop_bottom = top + cropped_height;
    let visible_left = min_x.max(left).min(crop_right);
    let visible_top = min_y.max(top).min(crop_bottom);
    let visible_right = max_x.max(left).min(crop_right);
    let visible_bottom = max_y.max(top).min(crop_bottom);
    let focal_offset_supported = offset_x.abs() <= concat_project::model::ranges::MAX_OFFSET
        && offset_y.abs() <= concat_project::model::ranges::MAX_OFFSET;
    let covers_canvas = concat_project::model::framing_covers_canvas(
        picture,
        frame,
        scale,
        rotation,
        (offset_x, offset_y),
    );
    Ok(json!({
        "framing":if framing==concat_project::model::Framing::Fit {"fit"} else {"fill"},
        "source":{"width":source_width,"height":source_height},
        "canvas":{"width":canvas_width,"height":canvas_height},
        "resolvedCropBoundsPx":{"left":left,"top":top,"right":crop_right,"bottom":crop_bottom,
            "width":cropped_width,"height":cropped_height},
        "containFit":{"width":fitted_width,"height":fitted_height},
        "resolvedScale":scale,
        "focalPoint":{"x":focal.0,"y":focal.1,"unit":"fraction of cropped picture"},
        "resolvedOffset":{"x":offset_x,"y":offset_y,"unit":"fraction of canvas width/height",
            "withinNativeRange":focal_offset_supported,"nativeRange":[-3.0,3.0],
            "status":if focal_offset_supported {"supported"} else {"out_of_range"},
            "recovery":if focal_offset_supported {Value::Null} else {json!("Choose a nearer focal point; the editor refuses offsets beyond ±3 frame widths/heights.")}},
        "visibleSourceQuadPx":quad,
        "visibleSourceBoundsPx":{"left":visible_left,"top":visible_top,"right":visible_right,"bottom":visible_bottom,
            "width":(visible_right-visible_left).max(0.0),"height":(visible_bottom-visible_top).max(0.0),
            "isAxisAlignedEnvelope":true},
        "coversCanvas":covers_canvas,
        "fillCoverage":{"supported":framing!=concat_project::model::Framing::Fill||covers_canvas,
            "recovery":if framing==concat_project::model::Framing::Fill&&!covers_canvas {
                json!("The scale limit or selected focal point would expose blank canvas; choose a nearer focal point or revise the crop/rotation.")
            } else {Value::Null}},
        "note":"The visible bounds are the axis-aligned envelope of the exact four-corner source quadrilateral. Fit intentionally leaves uncovered canvas where aspect ratios differ. This plan does not inspect media files, mutate a clip, or render a preview."
    }))
}

/// Convert a desired canvas-pixel mask centre into the picture-relative
/// coordinates consumed by ClipMask. This mirrors Geometry::of and the
/// compositor's inverse clip transform; it does not render or mutate clips.
pub(crate) fn mask_geometry(args: &Value) -> Result<Value, ApiError> {
    let invalid = |message: &str| ApiError::invalid(format!("mask_geometry: {message}"));
    let dimension = |key: &str, minimum: u64, maximum: u64| -> Result<u32, ApiError> {
        args.get(key)
            .and_then(Value::as_u64)
            .filter(|value| (*value >= minimum) && (*value <= maximum))
            .map(|value| value as u32)
            .ok_or_else(|| {
                invalid(&format!(
                    "{key} must be an integer from {minimum} to {maximum}"
                ))
            })
    };
    let number = |key: &str, default: f64, minimum: f64, maximum: f64| -> Result<f64, ApiError> {
        let value = match args.get(key) {
            None => default,
            Some(value) => value
                .as_f64()
                .ok_or_else(|| invalid(&format!("{key} must be a number")))?,
        };
        if !value.is_finite() || value < minimum || value > maximum {
            return Err(invalid(&format!(
                "{key} must be finite and between {minimum} and {maximum}"
            )));
        }
        Ok(value)
    };
    // The render geometry uses f32 throughout. Mirror its conversion and
    // rounding so offsets at pixel boundaries agree with the compositor.
    let source_width = dimension("sourceWidth", 1, 32768)? as f32;
    let source_height = dimension("sourceHeight", 1, 32768)? as f32;
    let canvas_width = dimension("canvasWidth", 16, 8192)? as f32;
    let canvas_height = dimension("canvasHeight", 16, 8192)? as f32;
    let crop_left = number("cropLeft", 0.0, 0.0, 0.9)? as f32;
    let crop_top = number("cropTop", 0.0, 0.0, 0.9)? as f32;
    let crop_right = number("cropRight", 0.0, 0.0, 0.9)? as f32;
    let crop_bottom = number("cropBottom", 0.0, 0.0, 0.9)? as f32;
    let scale_x = number("effectiveScaleX", 1.0, 0.005, 640.0)? as f32;
    let scale_y = number("effectiveScaleY", 1.0, 0.005, 640.0)? as f32;
    let rotation = number("clipRotationDegrees", 0.0, -360000.0, 360000.0)? as f32;
    let canvas_offset_x = number("canvasOffsetXPx", 0.0, -1000000.0, 1000000.0)? as f32;
    let canvas_offset_y = number("canvasOffsetYPx", 0.0, -1000000.0, 1000000.0)? as f32;

    // Keep this in step with concat_render::plan::Crop::rect: each edge is
    // clamped independently, while the remaining rectangle is at least 10%.
    let crop_x = (crop_left * source_width).min(source_width - 1.0).max(0.0);
    let crop_y = (crop_top * source_height).min(source_height - 1.0).max(0.0);
    let cropped_width = ((1.0 - crop_left - crop_right).max(0.1) * source_width)
        .max(1.0)
        .min(source_width - crop_x);
    let cropped_height = ((1.0 - crop_top - crop_bottom).max(0.1) * source_height)
        .max(1.0)
        .min(source_height - crop_y);

    // Geometry::of contains the cropped picture in the output canvas, then
    // rounds the fitted dimensions to whole pixels before applying scale.
    let fit = (canvas_width / cropped_width).min(canvas_height / cropped_height);
    let fitted_width = (cropped_width * fit).round().max(1.0);
    let fitted_height = (cropped_height * fit).round().max(1.0);
    let radians = rotation.to_radians();
    let (sin, cos) = radians.sin_cos();

    // The renderer rotates in y-down canvas coordinates. Invert that turn
    // and the per-axis scale to recover the mask's pre-placement offset.
    let picture_offset_x = (canvas_offset_x * cos + canvas_offset_y * sin) / scale_x;
    let picture_offset_y = (-canvas_offset_x * sin + canvas_offset_y * cos) / scale_y;
    let mask_x = picture_offset_x / fitted_width;
    let mask_y = picture_offset_y / fitted_height;
    let within_range = mask_x.abs() <= 2.0 && mask_y.abs() <= 2.0;

    Ok(json!({
        "coordinateSpace":"effective picture after crop and flips, before clip placement",
        "source":{"width":source_width,"height":source_height,"aspectRatio":source_width/source_height},
        "crop":{"left":crop_left,"top":crop_top,"right":crop_right,"bottom":crop_bottom,
            "effectiveWidth":cropped_width,"effectiveHeight":cropped_height,
            "originX":crop_x,"originY":crop_y},
        "canvas":{"width":canvas_width,"height":canvas_height},
        "fittedPicture":{"width":fitted_width,"height":fitted_height},
        "clipTransform":{"effectiveScaleX":scale_x,"effectiveScaleY":scale_y,"rotationDegrees":rotation},
        "requestedCanvasOffsetPx":{"x":canvas_offset_x,"y":canvas_offset_y},
        "maskCentre":{"x":mask_x,"y":mask_y,"withinNativeRange":within_range,
            "nativeRange":{"x":[-2.0,2.0],"y":[-2.0,2.0]},
            "status":if within_range {"supported"} else {"out_of_range"},
            "recovery":if within_range {Value::Null} else {json!("Reduce the requested canvas offset or revise the effective clip scale/rotation. Values are not silently clamped.")}},
        "units":{
            "x":"fraction of effective picture width; positive right",
            "y":"fraction of effective picture height; positive down",
            "width":"fraction of effective picture shorter side",
            "height":"fraction of effective picture shorter side",
            "rotation":"clockwise degrees in picture space",
            "feather":"0..1; one fades across half the picture shorter side",
            "expansion":"-1..1 in picture shorter-side units",
            "opacity":"0 bypasses the shape mask; 1 applies it at full strength"
        },
        "fullReveal":{
            "maskOpacity":0.0,
            "keyframe":{"tool":"keyframe_set","property":"maskOpacity","at":1.0,"value":0.0},
            "preservesExistingMask":true,
            "preservesClipOpacity":true,
            "preservesSourceAlpha":true,
            "reason":"The compositor's mask coverage is 1 - maskOpacity * (1 - shapeCoverage); zero therefore reveals every picture pixel regardless of portrait, landscape, panoramic or transparent-source aspect ratio. This changes neither clip opacity nor PNG alpha."
        },
        "rendering":"Calculation only; no composited preview or export verification is performed."
    }))
}

/// Read-only production inspection. Live callers run this on the GUI host,
/// returning only the compact result across the automation socket.
pub fn inspect(name: &str, view: &Value, args: &Value) -> Result<Value, ApiError> {
    let mut out = match name {
        "clips_select" => select(view, args)?,
        "timeline_validate" => validate(view)?,
        "project_summary" => {
            let offset = args["groupOffset"]
                .as_u64()
                .unwrap_or(0)
                .min(usize::MAX as u64) as usize;
            let limit = args["groupLimit"].as_u64().unwrap_or(128).clamp(1, 128) as usize;
            compact_page(view, offset, limit)?
        }
        "editing_quality" => quality_report(view)?,
        "editor_readiness" => json!({
            "mode":"headless",
            "guiState":"unsupported",
            "readyForMutation":null,
            "playback":"unsupported",
            "activeDrag":"unsupported",
            "activeGesture":"unsupported",
            "recording":"unsupported",
            "modalDialog":"unsupported",
            "pendingCommit":"unsupported",
            "busyReasons":[],
            "note":"Headless mode has no GUI playback, drag, recording or modal state. This result cannot establish live-editor readiness."
        }),
        "text_placement_plan" => {
            let contract = schema(name);
            crate::schema::check(&contract, args, &contract, name).map_err(ApiError::invalid)?;
            concat_api::typography::placement(args)?
        }
        "recipe_plan" => plan_recipe(view, args)?,
        "editing_capabilities" => {
            json!({"contractVersion":1,"discover":"preset_catalogue","inspect":"project_summary","select":"clips_select","validate":"timeline_validate","plan":"recipe_plan","quality":"editing_quality","execute":"batch_edit","readiness":"editor_readiness","undo":"edit_undo","redo":"edit_redo","customMotion":"native_commands","groupDiscovery":{"tool":"project_summary","offset":"groupOffset","limit":"groupLimit","next":"nextGroupOffset"},"compoundParentEditing":{"tool":"batch_edit","action":"native_commands","op":"setCompoundStyle","presetOps":["applyCompoundMotion","applyCompoundEffect"],"geometryOp":"setCompoundGeometry","geometry":"{start,duration} in seconds; null resets to child bounds","transitionOp":"setParentTransition","transitionFields":["scopeId","outgoingId","incomingId","transition"],"target":"groupId or parent boundary surfaces","style":"Complete CompoundStyle object; null disables, empty object resets to identity","keyframeTime":"normalized parent progress 0..1"},"clipDiscovery":{"tool":"clips_select","compoundScope":"compoundGroupId","kinds":["image","video","both","text","audio","shape","layer","overlay","any"]},"timelineCommands":["moveClips","trimClip","clip_group","adjustment_layer_add"],"musicDucking":{"tool":"edit_apply","command":{"op":"applyMusicDucking","musicClipIds":["MUSIC_CLIP_ID"],"narrationClipIds":["NARRATION_CLIP_ID"],"duckGain":0.25,"attackSeconds":0.25,"releaseSeconds":0.5},"speechCommand":{"op":"applySpeechDucking","musicClipIds":["MUSIC_CLIP_ID"],"narrationClipIds":["NARRATION_CLIP_ID"],"duckGain":0.25,"attackSeconds":0.25,"releaseSeconds":0.5,"thresholdDb":-38,"minimumSpeechSeconds":0.12},"mode":"clip timing or decoded RMS narration activity","speechBatchSupported":false,"speechAnalysis":"host worker in GUI/live, snapshot-checked commit; headless analyzes on its request thread","output":"editable volume keys","existingVolumeKeys":"manual keys refused; intact owned keys replaceable","clearCommand":{"op":"clearMusicDucking","musicClipIds":["MUSIC_CLIP_ID"]},"dynamic":"refreshes intact owned keys on movement and supported trim/split/merge/retime; fully copied selections remap ownership; music-only copies retain independent baked keys"},"audioExtraction":{"tool":"edit_apply","command":{"op":"extractAudio","clipId":"<video clip id>"},"compoundCommand":{"op":"editCompoundChildren","groupId":"GROUP_ID","lockedTracks":[],"command":{"op":"extractAudio","clipId":"CHILD_ID"}},"independent":true,"physicalAsset":true,"batchSupported":false},"visualPacing":"visual_pacing","maxBatchOperations":MAX_BATCH_OPERATIONS,"maxNativeCommandsPerGroup":MAX_NATIVE_COMMANDS,"textOperations":["text_add","text_edit","text_remove","text_group"],"textFontSize":{"normalizedUnit":"cap height as a fraction of active frame height","absoluteInput":"style.fontSizePx accepted by text_add and text_edit; mutually exclusive with style.fontSize","resolvedPixelFields":["resolvedFontSizePx","resolvedFontSizesPx"],"minimumGuard":"batch_edit.minimumFontSizePx; checks authored Text clips and excludes text baked into footage"},"maskGeometry":{"tool":"mask_geometry","coordinateSpace":"effective picture after crop and flips, before clip placement","conversion":"canvas-pixel offset relative to the transformed picture centre to mask x/y","fullReveal":"keyframe_set maskOpacity=0; preserves existing mask geometry and source alpha","rendering":"calculation only; preview_frames or preview_frame is required for composited inspection"},"maskTransitionBehavior":{"tool":"clip_mask","options":["preserve","replace","combine"],"requiresExplicitChoice":"when a clip already has an incoming transition","preserve":"keeps incoming transition and applies a static mask","replace":"removes only the incoming visual transition and applies a static mask","combine":"keeps incoming transition and adds maskOpacity reveal keys; defaults to the transition duration or 25% of the clip when no transition exists","keyframeSafety":"combine refuses existing maskOpacity keys and zero-opacity masks; it does not alter other keyframes"},"compositingInspection":{"tool":"compositing_inspect","scope":"one selected visual clip at one timeline instant or bounded range, with optional field selection","layerLimit":"32 by default; caller may raise maxLayers to 128","reports":["keyframed clip opacity","blend mode","crop and mask","incoming transition","visible layer stack bottom-to-top","underlying and upper layers","reversible track-isolation plan"],"alphaAvailability":"not persisted in MediaItem; reported as unknown and never inferred from filenames","renderVerification":"preview_frame is required for actual composited pixels"},"framing":{"singleTool":"clip_frame","bulkTool":"bulk_adjustment","planTool":"framing_plan","resolvedCropBounds":"framing_plan returns source-pixel crop rectangle, visible four-corner quadrilateral and its axis-aligned envelope","modes":["fit","fill"],"aspectRatio":"preserved; no stretch is introduced","focalPoint":{"fields":["focalX","focalY"],"unit":"0..1 of the cropped visible picture","default":[0.5,0.5],"reset":"0.5/0.5 centres the picture; at writes only the requested key time"},"missingMedia":"missing media references are refused","invalidDimensions":"missing or zero source dimensions are refused","fileAvailability":"the framing command validates project references and dimension metadata; preview checks actual file availability","fillCoverage":"refuses a fill whose scale limit or focal offset would expose blank canvas","canvasViewportFocal":"unsupported; explicit refusal rather than an inaccurate offset","preview":"preview_frame or preview_frames is still required for actual composited inspection"},"overlayOperations":["overlay_add","overlay_group"],"overlayCatalogueFamily":"overlay","overlayAssetCatalogueFamily":"overlay-asset","overlayAssetPrepare":"overlay_asset_prepare","overlayPresetLibrary":"overlay_preset_library","editableSceneTemplates":{"discover":{"tool":"preset_catalogue","family":"overlay","includeSettings":true,"parameters":"templateParameters"},"save":{"tool":"overlay_preset_library","mode":"save","source":"groupId","typography":"true for authored text or text composition; groupId may name a standalone text clip"},"apply":{"tool":"batch_edit","action":"overlay_add","presetId":"custom:<name>","overrides":"templateOverrides","asTemplate":true,"linkTemplate":"Optional true; persistent master identity and override-safe initial paint baseline","overrideFields":["layerIndex","field","value"],"media":"same-kind imported mediaId","background":"replace existing background image/video or shape fill by layer index"},"updateInstance":{"tool":"batch_edit","action":"overlay_group","mode":"parameters","groupId":"exact compound group ID or standalone authored text ID for style/link fields","parameters":[{"clipId":"CHILD_ID","field":"content","value":"New text"}],"fields":["content","color","background","strokeColor","fill","stroke","mediaId","blurRadius","textStyle","motionStyle","typographyLink","typographySync"],"typographyLink":"JSON id and slot; null detaches. Native snapshot records last style.","typographySync":"JSON id, slot and style; preserves individually changed fields.","textStyle":"JSON string containing style-only fields; preserves text content and timing","motionStyle":"JSON string with scale, offsetX, offsetY, rotation, opacity and optional normalized keys; text and shapes only, refuses existing motion","media":"imported PNG or video; slot duration retained; gradient layers require overlay_gradient_edit","background":"existing shape paint, text background, media layer or static blur radius; no flattening","scope":"explicit member IDs; native isolated compound editing"},"preserves":"saved recipe, native keys and hierarchy","verification":"source contract only; deployed GPU compatibility separate"},"overlayGradientEdit":"overlay_gradient_edit","textPlacementPlan":"text_placement_plan","compositedPreview":"preview_frame","captionPresetLibrary":"caption_preset_library","typographyFamilies":["typography","font","text-position","text-motion","text-highlight","text-hierarchy","text-decoration","text-backdrop"],"typographyUsage":"Discover with includeSettings:true; copy native style, transform and keys into text_add/text_edit; keep content and timing unless intentionally changing them.","colorOperation":"bulk_color","sfxOperation":"sfx_add","sfxLibrary":"sfx_library","narrationSyncPlan":"narration_sync_plan","animationSlots":{"action":"bulk_animation","modes":["unified","unified_random","unified_favorites","unified_remove"],"settings":{"phase":"in|out|combo"},"timing":"automatic","minimumRelativeScale":1.0,"comboMaximumSeconds":7.0},"smartMotion":{"action":"bulk_animation","modes":["smart_apply","smart_random","smart_favorites"],"catalogue":"animation rows with family canvas-motion","relativeScale":"At least 1.0, automatically bounded by native geometry and transform limits","backgroundAndMask":"preserved","legacyStyledMotion":"refused until explicitly cleared","gpuVerified":false},"gpuPreflightMode":"requireGpuPreflight","gpuVerified":false,"note":"Native tool contracts; call catalogue for IDs and confirm deployed GPU worker separately."})
        }
        _ => return Err(ApiError::invalid("Unknown production inspection")),
    };
    // Discovery metadata only: the existing native schemas and execution paths remain authoritative.
    if name == "editing_capabilities" {
        let parent = &mut out["compoundParentEditing"];
        parent["selection"] = json!({"tool":"project_summary","collection":"clipGroups","id":"groupId","changesGuiSelection":false,"parentField":"parentGroupId","membersField":"clipIds","styleField":"parentStyle","geometryField":"parentGeometry","compositingField":"parentCompositing","editableField":"editable","timeFields":["start","end"]});
        parent["operationEnvelope"] = json!({"action":"native_commands","commands":[{"op":"setCompoundStyle","groupId":"GROUP_ID","style":{"opacity":0.8}}]});
        parent["scopeRule"] = json!(
            "One parent command per native_commands operation; groupId inside command; omit compoundGroupId on operation. Locked or hidden member tracks refuse parent edits."
        );
        parent["timing"] = json!({
            "geometryCommand":{"op":"setCompoundGeometry","fields":{"start":"Absolute timeline seconds","duration":"Visible parent duration"},"semantics":"Independent parent window; trims or shifts the visible parent without rewriting child clip timing. geometry:null restores content-derived bounds."},
            "retimeCommand":{"op":"retimeCompound","factorRange":[0.0625,16],"semantics":"Relative parent speed. Child starts and durations, media rates, speed curves, fades, caption word timings, nested parent windows and animation clocks follow one affine mapping. Internal parent transitions scale with the retimed subtree; external parent seams must still meet."},
            "timeFields":["start","end","contentStart","contentEnd"],
            "dependencyRules":["Detached audio may be shorter but remains inside its linked video and shares its compound path","Caption sources and canonical word timings remain valid","Canvas owners and generated companions stay aligned","Linked typography metadata is preserved and generic child edits cannot detach it"]
        });
        parent["maxActiveRenderDepth"] = json!(16);
        parent["styleFields"] = json!([
            "scale", "offsetX", "offsetY", "rotation", "stretchX", "stretchY", "opacity", "keys",
            "effects", "mask", "motion"
        ]);
        parent["reset"] = json!({"identityStyle":{},"disableStyle":null,"ungroups":false,"note":"Both replace the entire parent style; copy existing fields for a partial appearance change."});
        parent["keyframes"] = json!({"fields":["property","at","value","ease"],"properties":["scale","offsetX","offsetY","rotation","opacity","maskX","maskY","maskWidth","maskHeight","maskRotation","maskRoundness","maskFeather","maskExpansion","maskOpacity"],"atRange":[0,1],"maskKeysRequireMask":true,"maxKeys":2048});
        parent["mask"] = json!({"field":"mask","shapes":["linear","mirror","circle","rectangle","heart","star"],"fields":["shape","x","y","width","height","rotation","roundness","feather","expansion","opacity","invert"],"remove":null});
        parent["effects"] = json!({"op":"applyCompoundEffect","modes":["apply","remove"],"catalogueFamilies":["effect","particle"],"presetField":"presetId","settings":"Optional nonempty scalar overrides for supported effects; omit for named filter looks.","styleEntryFields":["id","params","enabled","keys"],"maxEffects":128,"note":"Removal deletes matching entries including keys. Particle application may replace another particle. Catalogue eligibility is not parent renderer verification."});
        // Read named looks from the same bundled profile used by the native command.
        let profile: Value = serde_json::from_str(include_str!(
            "../../../../../cloud_render/scenebuilder/hybrid/gpu_ui_capabilities.json"
        ))
        .map_err(|e| ApiError::failed(e.to_string()))?;
        parent["namedFilterIds"] = profile["filters"].clone();
        parent["motion"] = json!({"op":"applyCompoundMotion","modes":["preset","smart_preset","slots","clear","unified"],"catalogueFamily":"animation","presetIndexRange":[0,58],"presetSelector":"Exactly one of presetId or presetIndex in preset or smart_preset mode; unified accepts presetIndex and settings.phase. Omit presetIndex in unified to remove that phase.","slotsExample":{"in":{"presetIndex":8},"combo":{"presetIndex":6},"out":{"presetIndex":41}},"note":"Timing is automatic. Omitted slots remain unchanged; null clears a slot. Clear removes all intact generated motion only. Canvas layout and authored masks are independent."});
        parent["transitions"] = json!({"parentAuthoringExposed":true,"operation":{"tool":"batch_edit","action":"native_commands","op":"setParentTransition","fields":{"scopeId":"Parent timeline group ID, or null for root timeline","outgoingId":"Outgoing clip or compound parent surface ID","incomingId":"Incoming clip or compound parent surface ID","transition":"Native Transition object; null removes the parent-owned transition"}},"boundaryRule":"Both visual surfaces must share the specified parent scope and track, meet at one visible parent boundary, and the complete transition window must fit within every ancestor parent window. Parent transitions replace conflicting leaf-owned boundary transitions atomically.","timelineHandles":false,"previewExportComposition":false,"rendering":"Parent transition records are persisted and editable, but atomic parent-surface preview/export composition remains pending.","sfx":"Automatic parent-transition SFX is pending export integration; no separate SFX clip is authored."});
        parent["execution"] = json!({"tool":"batch_edit","dryRun":true,"expectedRevision":"project_summary.revision","candidateRevision":"batchReport.candidateRevision","commitCandidateField":"expectedCandidateRevision","note":"Replay identical operations with dryRun:false and both revisions; required for Live parent edits and all Headless commits. Dry run and local GPU preflight are not render verification."});
        out["compoundChildEditing"] = json!({
            "discover":{"tool":"clips_select","compoundScope":"compoundGroupId","kind":"any","recursive":true,"next":"nextOffset","changesGuiSelection":false},
            "operationEnvelope":{"action":"native_commands","compoundGroupId":"GROUP_ID","commands":[{"op":"setClipTransform","clipId":"CHILD_ID","scale":1.2}]},
            "commands":["setClipKey","clearClipKey","setEffectKey","clearEffectKey","clearEffectKeys","setClipTransform","setClipSpeed","moveClips","trimClip","splitClips","removeClips","insertMedia","dragClips"],
            "time":"Absolute timeline seconds for move/split/insert; trim delta in seconds; clip keys use normalized clip progress.",
            "limitations":"Insert and explicit nonmagnetic duplication are separate scoped operations; Linked-audio ripple insertion is supported for explicitly included, aligned audio/video children in the same compound; overwrite, independent narration retiming, out-of-scope targets, locked/hidden tracks and unsafe linked-layer edits are refused. Scoped bulk animation, effects, color, adjustment and transitions accept compoundGroupId on the batch operation; Canvas layout remains unsupported."
        });
        out["compoundFeatureCompatibility"] = json!({
            "implicitBulkTargets":"Collapsed compound children are excluded from unscoped inferred native bulk filters and smart templates. Explicit compoundGroupId enables scoped batch selection.",
            "explicitChildTargets":"Discover exact child IDs or use a target filter with compoundGroupId in batch_edit for supported bulk actions; native_commands remains available.",
            "canvasLayout":"Ungrouped media only; parent Canvas Motion remains available.",
            "overlayPresets":"Portable overlay presets preserve supported nested hierarchy, collapse state and native parent appearances using preset-local layer indices; no flattening.",
            "captions":"Create or import on main timeline; collapsed narration source is not an implicit target.",
            "audioExtraction":"Use edit_apply with an explicit editCompoundChildren wrapper and extractAudio child ID. Independent physical audio is placed on the main timeline; no dry-run batch or parent appearance change.",
            "speedReverse":"Parent uniform relative speed is supported with batch_edit native_commands retimeCompound (groupId, factor). Existing child rates and normalized keys are retained proportionally; protected links, collisions and invalid seams are refused. Parent reverse remains unsupported.","parentTransitions":"Use batch_edit native_commands setParentTransition with scopeId (null for root), outgoingId, incomingId and a Transition object; transition:null removes it. Parent boundaries are independent of child cuts."
        });
        out["nativeMasks"] = json!({
            "tool":"clip_mask","shapes":["linear","mirror","circle","rectangle","heart","star"],
            "clipKinds":["image","video","text","shape"],"overlayMembers":true,
            "fields":["shape","x","y","width","height","rotation","roundness","feather","expansion","opacity","invert"],
            "expansionRange":[-1,1],"opacityRange":[0,1],"opacityMeaning":"0 bypass; 1 full mask strength",
            "keyframeProperties":["maskX","maskY","maskWidth","maskHeight","maskRotation","maskRoundness","maskFeather","maskExpansion","maskOpacity"],
            "compoundChild":{"scopeField":"compoundGroupId","tool":"clip_mask"},
            "compoundParent":{"tool":"batch_edit","command":"setCompoundStyle"},
            "remove":null,"gpuMaskBundleContractVersion":4,
            "verification":"Source capability only; deployed CUDA worker and actual rendering require independent verification."
        });
        out["projectStyleTemplates"] = json!({
            "discover":{"tool":"preset_catalogue","family":"project-style","includeSettings":true},
            "save":{"tool":"smart_template_library","mode":"style_save","name":"Editorial","confirm":true,"expectedRevision":"project_summary.revision"},
            "apply":{"tool":"smart_template_library","mode":"style_apply","name":"Editorial","confirm":true,"expectedRevision":"project_summary.revision"},
            "manage":{"tool":"smart_template_library","modes":["style_update","style_rename","style_delete","style_favorite"],"id":"existing name","name":"new name (rename only)","favorite":"optional boolean","confirm":true,"expectedRevision":"project_summary.revision"},
            "storage":"Settings-only; no source media, narration, text, clip IDs or source placement",
            "supported":"Native transform, text/caption appearance, effects, filters, particles, transitions, geometric masks and normalized mask keys, Smart Motion and IN/OUT, adaptive and ordinary Canvas, existing overlay layers and compound parent appearance",
            "protected":"Locked tracks, existing manual motion, non-overlay compound children, authored Canvas conflicts and relational mattes are not silently overwritten",
            "authoring":"Live and GUI capture and restore transition/effect/animation/Canvas inspector drafts without global default writes. Headless preserves portable draft settings in the template and returns them in the apply response.",
            "verification":"Source contract; installed editor and deployed CUDA require separate verification"
        });
        out["compoundValidation"] = json!({"tool":"timeline_validate","valid":"compoundHierarchyValid","error":"compoundHierarchyError","note":"Structural hierarchy and active parent render-descriptor validation, not filesystem or visual verification."});
    }
    out["revision"] = json!(revision(&view["project"]));
    Ok(out)
}
/// Compact a native mutation on its host, without sending full project JSON
/// over the live automation socket. Also handles older hosts' full replies.
pub fn compact_edit(view: &Value) -> Result<Value, ApiError> {
    let mut out = compact(view)?;
    out["revision"] = json!(revision(&view["project"]));
    if let Some(report) = view.get("batchReport") {
        out["batchReport"] = report.clone();
    } else if let Some(report) = view.get("productionReport") {
        out["productionReport"] = report.clone();
    } else {
        out["note"] =
            json!("Native operation returned; read relevant clips to verify changes and skips.");
    }
    Ok(out)
}

pub fn run(name: &str, args: Value, backend: &mut dyn Backend) -> Result<Value, ApiError> {
    let mode = backend.describe()["mode"]
        .as_str()
        .unwrap_or("unknown")
        .to_owned();
    if let Some(reason) = crate::capabilities::mode_refusal(name, &mode) {
        return Err(ApiError::new(ErrorCode::Refused, reason));
    }
    if let Some(kind) = args.pointer("/target/kind").and_then(Value::as_str) {
        if let Some(reason) = crate::capabilities::direct_target_refusal(name, kind) {
            return Err(ApiError::new(ErrorCode::Refused, reason));
        }
    }
    if name == "compositing_inspect" {
        let contract = schema(name);
        crate::schema::check(&contract, &args, &contract, name).map_err(ApiError::invalid)?;
        let path = args
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| ApiError::invalid("path is required"))?;
        let view = backend.call(Request::ProjectGet {
            path: path.to_owned(),
        })?;
        return compositing_inspect(&view, &args);
    }
    if name == "framing_plan" {
        let contract = schema(name);
        crate::schema::check(&contract, &args, &contract, name).map_err(ApiError::invalid)?;
        return framing_plan(&args);
    }
    if name == "mask_geometry" {
        let contract = schema(name);
        crate::schema::check(&contract, &args, &contract, name).map_err(ApiError::invalid)?;
        return mask_geometry(&args);
    }
    if mode == "live" && hyperframes_render_lifecycle::handles(name) {
        let contract = crate::hyperframes::schema(name);
        crate::schema::check(&contract, &args, &contract, name).map_err(ApiError::invalid)?;
        return hyperframes_render_lifecycle::run(name, args, backend);
    }
    if crate::hyperframes::is_action(name) {
        let contract = crate::hyperframes::schema(name);
        crate::schema::check(&contract, &args, &contract, name).map_err(ApiError::invalid)?;
        return crate::hyperframes::run(name, args, backend);
    }
    if crate::powershell::is_action(name) {
        let contract = crate::powershell::schema(name);
        crate::schema::check(&contract, &args, &contract, name).map_err(ApiError::invalid)?;
        return crate::powershell::run(name, args);
    }
    let request = build_request(name, args.clone())?;
    if name == "editor_readiness" && mode == "live" {
        if let Request::ProjectGet { path } = request {
            return backend.call(Request::LiveInspect {
                path,
                action: name.to_owned(),
                args,
            });
        }
        return Err(ApiError::invalid(
            "Editor readiness requires a project inspection request",
        ));
    }
    if shared_builder_action(name) {
        if backend.describe()["mode"] != "headless" {
            return Err(ApiError::new(
                ErrorCode::Refused,
                "Start concat --mcp headless for shared-folder generation",
            ));
        }
        let schema = schema(name);
        crate::schema::check(&schema, &args, &schema, name).map_err(ApiError::invalid)?;
        return backend.call(request);
    }
    if zip_action(name) {
        if backend.describe()["mode"] != "headless" {
            return Err(ApiError::new(
                ErrorCode::Refused,
                "Offline ZIP MCP requires desktop headless mode",
            ));
        }
        let contract = schema(name);
        crate::schema::check(&contract, &args, &contract, name).map_err(ApiError::invalid)?;
        if let Request::ProjectGet { path } = request {
            return backend.call(Request::LiveInspect {
                path,
                action: name.to_owned(),
                args,
            });
        }
        return backend.call(request);
    }
    if name == "narration_sync_plan" {
        let mode = backend.describe()["mode"].as_str().unwrap_or("").to_owned();
        if !matches!(mode.as_str(), "live" | "headless") {
            return Err(ApiError::new(
                ErrorCode::Refused,
                "Narration synchronization requires live or headless mode",
            ));
        }
        return narration_sync::plan(&args, backend);
    }
    if name == "smart_template_library" {
        if !matches!(
            backend.describe()["mode"].as_str(),
            Some("live" | "headless")
        ) {
            return Err(ApiError::new(
                ErrorCode::Refused,
                "Editing templates require live or headless mode",
            ));
        }
        let contract = schema(name);
        crate::schema::check(&contract, &args, &contract, name).map_err(ApiError::invalid)?;
        return backend.call(request);
    }
    if name == "caption_preset_library" {
        if !matches!(
            backend.describe()["mode"].as_str(),
            Some("live" | "headless")
        ) {
            return Err(ApiError::new(
                ErrorCode::Refused,
                "Custom caption presets require live or headless mode",
            ));
        }
        let contract = schema(name);
        crate::schema::check(&contract, &args, &contract, name).map_err(ApiError::invalid)?;
        return backend.call(request);
    }
    if name == "overlay_preset_library" {
        if !matches!(
            backend.describe()["mode"].as_str(),
            Some("live" | "headless")
        ) {
            return Err(ApiError::new(
                ErrorCode::Refused,
                "Overlay preset library requires live or headless mode",
            ));
        }
        let contract = schema(name);
        crate::schema::check(&contract, &args, &contract, name).map_err(ApiError::invalid)?;
        return backend.call(request);
    }
    if name == "overlay_gradient_edit" {
        if !matches!(
            backend.describe()["mode"].as_str(),
            Some("live" | "headless")
        ) {
            return Err(ApiError::new(
                ErrorCode::Refused,
                "Gradient editing requires live or headless mode",
            ));
        }
        let contract = schema(name);
        crate::schema::check(&contract, &args, &contract, name).map_err(ApiError::invalid)?;
        return backend.call(request);
    }
    if name == "overlay_asset_prepare" {
        if !matches!(
            backend.describe()["mode"].as_str(),
            Some("live" | "headless")
        ) {
            return Err(ApiError::new(
                ErrorCode::Refused,
                "Overlay assets require live or headless mode",
            ));
        }
        let contract = schema(name);
        crate::schema::check(&contract, &args, &contract, name).map_err(ApiError::invalid)?;
        return backend.call(request);
    }
    if name == "sfx_library" {
        let mode = backend.describe()["mode"].as_str().unwrap_or("").to_owned();
        if !matches!(mode.as_str(), "live" | "headless") {
            return Err(ApiError::new(
                ErrorCode::Refused,
                "Local SFX library requires live or headless mode",
            ));
        }
        let contract = schema(name);
        crate::schema::check(&contract, &args, &contract, name).map_err(ApiError::invalid)?;
        return backend.call(request);
    }
    if narration_action(name) {
        let mode = backend.describe()["mode"].as_str().unwrap_or("").to_owned();
        if mode != "live" && mode != "headless" {
            return Err(ApiError::new(
                ErrorCode::Refused,
                "Narration requires live or desktop headless mode",
            ));
        }
        let contract = schema(name);
        crate::schema::check(&contract, &args, &contract, name).map_err(ApiError::invalid)?;
        if let Request::ProjectGet { path } = request {
            return backend.call(Request::LiveInspect {
                path,
                action: name.to_owned(),
                args,
            });
        } else {
            return backend.call(request);
        }
    }
    if project_home_action(name) {
        if backend.describe()["mode"] != "live" {
            return Err(ApiError::new(
                ErrorCode::Refused,
                "Home projects require live GUI mode",
            ));
        }
        return backend.call(request);
    }
    if builder_home_action(name) {
        if backend.describe()["mode"] != "live" {
            return Err(ApiError::new(
                ErrorCode::Refused,
                "C Builder Home requires live GUI mode",
            ));
        }
        return backend.call(request);
    }
    if backend.describe()["mode"] == "headless" {
        if name == "bulk_animation" {
            return Err(ApiError::new(
                ErrorCode::Refused,
                "Headless animation uses batch_edit with expectedRevision and a dryRun; put bulk_animation in operations.",
            ));
        }
        let contract = schema(name);
        crate::schema::check(&contract, &args, &contract, name).map_err(ApiError::invalid)?;
        if let Request::ProjectGet { path } = request {
            return backend.call(Request::LiveInspect {
                path,
                action: name.to_owned(),
                args,
            });
        }
        return backend.call(request);
    }
    if name == "recipe_plan" && backend.describe()["mode"] != "live" {
        return Err(ApiError::new(
            ErrorCode::Refused,
            "Recipe planning requires live or headless mode",
        ));
    }
    if !read_only(name) && backend.describe()["mode"] != "live" {
        return Err(ApiError::new(
            ErrorCode::Refused,
            "Production editing requires live GUI mode",
        ));
    }
    if read_only(name) {
        if backend.describe()["mode"] == "live" {
            if let Request::ProjectGet { path } = request {
                return backend.call(Request::LiveInspect {
                    path,
                    action: name.to_owned(),
                    args,
                });
            }
            return Err(ApiError::invalid("Invalid inspection request"));
        }
        let view = backend.call(request)?;
        let mut result = inspect(name, &view, &args)?;
        if name == "editing_capabilities" {
            crate::capabilities::decorate_editing_capabilities(&mut result, &mode);
        }
        return Ok(result);
    }
    let view = backend.call(request)?;
    if let Some(out) = view.get("productionCompact") {
        return Ok(out.clone());
    }
    compact_edit(&view)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn offline_zip_contract_requires_revision_and_approval() {
        let schema = schema("gpu_zip_prepare");
        let good = json!({"path":"/p","confirm":true,"expectedRevision":"r"});
        assert!(crate::schema::check(&schema, &good, &schema, "gpu_zip_prepare").is_ok());
        assert!(
            crate::schema::check(
                &schema,
                &json!({"path":"/p","confirm":true}),
                &schema,
                "gpu_zip_prepare"
            )
            .is_err()
        );
        assert!(matches!(
            build_request("gpu_zip_status", json!({"path":"/p"})).unwrap(),
            Request::ProjectGet { .. }
        ));
        assert!(matches!(
            build_request("gpu_zip_prepare", good).unwrap(),
            Request::LiveBulk { .. }
        ));
    }
    #[test]
    fn typography_catalogue_recipes_pass_native_text_schema() {
        let rows = concat_api::typography::catalogue("typography", true).unwrap();
        for row in rows.as_array().unwrap() {
            let edit = json!({"action":"text_edit","clipIds":["title"],"style":row["style"],"transform":row["transform"],"keys":row["keys"],"replaceMotion":true});
            assert!(
                validate_text_operation(&edit).is_ok(),
                "Invalid recipe {}",
                row["id"]
            );
        }
    }
    #[test]
    fn text_schema_blocks_arbitrary_caption_metadata() {
        let good = json!({"action":"text_add","trackId":"v","start":1,"duration":2,"style":{"content":"Heading","fontSize":0.08},"keys":[{"property":"opacity","at":0,"value":0}]});
        assert!(validate_text_operation(&good).is_ok());
        let mut bad = good;
        bad["style"]["karaokeWords"] = json!([]);
        assert!(validate_text_operation(&bad).is_err());
    }
    #[test]
    fn pacing_schema_protects_source_and_unique_targets() {
        let valid = json!({"action":"visual_pacing","trackId":"v","sourceClipId":"voice","spans":[{"clipId":"a","duration":3},{"clipId":"b","duration":2}]});
        assert!(validate_pacing(&valid).is_ok());
        let mut bad = valid.clone();
        bad["spans"][1]["clipId"] = json!("a");
        assert!(validate_pacing(&bad).is_err());
        bad = valid.clone();
        bad["spans"][0]["clipId"] = json!("voice");
        assert!(validate_pacing(&bad).is_err());
        bad = valid;
        bad["spans"][0]["duration"] = json!(0);
        assert!(validate_pacing(&bad).is_err());
    }
    #[test]
    fn native_commands_allowlist_and_bounds() {
        assert_eq!(native_command_targets(&json!([{"op":"setClipKey","clipId":"a","property":"scale","at":0,"value":1.1},{"op":"moveClips","moves":[{"clipId":"a","trackId":"v","start":2}]}])).unwrap(),vec!["a".to_owned()]);
        for bad in [
            json!([{"op":"deleteClip","clipId":"a"}]),
            json!([{"op":"trimClip","clipId":"a","edge":"end","delta":1,"ripple":"true"}]),
            json!([{"op":"setClipKey","clipId":"a","property":"scale","at":2,"value":1}]),
            json!([{"op":"moveClips","moves":[{"clipId":"a","trackId":"v","start":0},{"clipId":"a","trackId":"v","start":1}]}]),
        ] {
            assert!(native_command_targets(&bad).is_err());
        }
        // Ripple is structurally valid; execution requires explicit compound scope.
        assert_eq!(
            native_command_targets(
                &json!([{"op":"trimClip","clipId":"a","edge":"end","delta":1,"ripple":true}])
            )
            .unwrap(),
            vec!["a".to_owned()]
        );
        assert!(native_command_targets(&json!([{"op":"setParentTransition","scopeId":null,"outgoingId":"a","incomingId":"b","transition":{"id":"cross-fade","duration":0.5}}])).is_ok());
        assert!(native_command_targets(&json!([{"op":"setParentTransition","scopeId":null,"outgoingId":"a","incomingId":"b","transition":{"id":"cross-fade","duration":0.5}},{"op":"setParentTransition","scopeId":null,"outgoingId":"b","incomingId":"c","transition":null}])).is_err());
        assert!(native_command_targets(&json!([{"op":"setParentTransition","scopeId":null,"outgoingId":"a","incomingId":"b","transition":{"id":"cross-fade","duration":0.5,"unknown":1}}])).is_err());
        assert!(native_command_targets(&json!([{"op":"setParentTransition","scopeId":null,"outgoingId":"a","incomingId":"b","transition":{"id":"cross-fade","duration":0.01}}])).is_err());
    }
    #[test]
    fn compound_parent_timing_commands_are_native_and_bounded() {
        assert!(native_command_targets(&json!([{"op":"setCompoundGeometry","groupId":"g","geometry":{"start":1.0,"duration":2.0}}])).is_ok());
        assert!(native_command_targets(&json!([{"op":"setCompoundGeometry","groupId":"g","geometry":{"start":1.0,"duration":0.0}}])).is_err());
        assert!(
            native_command_targets(
                &json!([{"op":"setCompoundGeometry","groupId":"g","geometry":null}])
            )
            .is_ok()
        );
        assert!(
            native_command_targets(&json!([{"op":"retimeCompound","groupId":"g","factor":2.0}]))
                .is_ok()
        );
        assert!(
            native_command_targets(&json!([{"op":"retimeCompound","groupId":"g","factor":32.0}]))
                .is_err()
        );
    }
    #[test]
    fn parent_transition_recipe_requires_two_editable_surfaces_in_one_scope() {
        let view = json!({"project":{"activeTimelineId":"t","timelines":[{"id":"t","clips":[
            {"id":"a","kind":"video","trackId":"v","start":0,"duration":2},
            {"id":"b","kind":"video","trackId":"v","start":2,"duration":2}]}]},
            "editableTrackIds":["v"]});
        let args = json!({"path":"test-project","expectedRevision":revision(&view["project"]),"recipe":{"version":1,"name":"Parent transition","seed":"p","samplePercent":100,"operations":[
            {"action":"native_commands","commands":[{"op":"setParentTransition","scopeId":null,"outgoingId":"a","incomingId":"b","transition":{"id":"cross-fade","duration":0.5}}]}]}});
        assert!(plan_recipe(&view, &args).is_ok());
        let mut invalid = args.clone();
        invalid["recipe"]["operations"][0]["commands"][0]["incomingId"] = json!("missing");
        assert!(plan_recipe(&view, &invalid).is_err());
        invalid = args.clone();
        invalid["recipe"]["operations"][0]["commands"][0]["scopeId"] = json!("missing-parent");
        assert!(plan_recipe(&view, &invalid).is_err());

        let nested = json!({"project":{"activeTimelineId":"t","timelines":[{"id":"t","clips":[
            {"id":"a","kind":"video","trackId":"v","start":0,"duration":2,"concatClipGroup":"outer","concatClipGroupAncestors":["inner","middle"]},
            {"id":"b","kind":"video","trackId":"v","start":2,"duration":2,"concatClipGroup":"outer","concatClipGroupAncestors":["inner","middle"]}]}]},
            "editableTrackIds":["v"]});
        let mut nested_args = args.clone();
        nested_args["expectedRevision"] = json!(revision(&nested["project"]));
        nested_args["recipe"]["operations"][0]["commands"][0]["scopeId"] = json!("inner");
        assert!(plan_recipe(&nested, &nested_args).is_ok());
    }
    #[test]
    fn recipe_plan_is_seeded_scoped_revision_bound_and_read_only() {
        let view = json!({"project":{"activeTimelineId":"t","timelines":[{"id":"t","clips":[
            {"id":"a","kind":"image","trackId":"v","start":0,"duration":2},
            {"id":"b","kind":"image","trackId":"v","start":2,"duration":2},
            {"id":"c","kind":"video","trackId":"v","start":4,"duration":2},
            {"id":"locked","kind":"image","trackId":"l","start":6,"duration":2},
            {"id":"g","kind":"image","canvasOwner":"a","trackId":"v","start":0,"duration":2}]}]},
            "editableTrackIds":["v"]});
        let args = json!({"path":"/p","recipe":{"version":1,"name":"Test","seed":"s","samplePercent":50,"operations":[
            {"action":"bulk_adjustment","mode":"set","target":{"kind":"image","trackId":"v"},"settings":{"scale":1.2}}]}});
        let before = view.clone();
        let mut stale = args.clone();
        stale["expectedRevision"] = json!("stale");
        assert!(plan_recipe(&view, &stale).is_err());
        stale["expectedRevision"] = json!(revision(&view["project"]));
        assert!(plan_recipe(&view, &stale).is_ok());
        let a = plan_recipe(&view, &args).unwrap();
        assert_eq!(a, plan_recipe(&view, &args).unwrap());
        assert_eq!(a["batch"]["expectedRevision"], revision(&view["project"]));
        assert_eq!(
            a["batch"]["operations"][0]["clipIds"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(a["batch"]["requireAll"], true);
        assert_eq!(a["batch"]["dryRun"], true);
        assert_eq!(a["gpuVerified"], false);
        assert_eq!(view, before);
        let mut invalid = args.clone();
        invalid["recipe"]["operations"][0]["target"] = json!({"kind":"image"});
        assert!(plan_recipe(&view, &invalid).is_err());
        invalid["recipe"]["operations"][0] = json!({"action":"bulk_adjustment","mode":"set","clipIds":["g"],"settings":{"scale":1.2}});
        assert!(plan_recipe(&view, &invalid).is_err());
        invalid["recipe"]["operations"][0] =
            json!({"action":"bulk_animation","mode":"random","clipIds":["a"]});
        let random_plan = plan_recipe(&view, &invalid).unwrap();
        assert_eq!(random_plan, plan_recipe(&view, &invalid).unwrap());
        assert_eq!(
            random_plan["batch"]["operations"][0]["clipIds"],
            json!(["a"])
        );
        invalid["recipe"]["operations"][0]["mode"] = json!("unsupported");
        assert!(plan_recipe(&view, &invalid).is_err());
        invalid["recipe"]["samplePercent"] = json!(100);
        invalid["recipe"]["operations"][0] = json!({"action":"native_commands","commands":[{"op":"trimClip","clipId":"a","edge":"end","delta":1,"ripple":true}]});
        assert!(
            plan_recipe(&view, &invalid).is_err(),
            "unscoped ripple must be refused"
        );
        invalid["recipe"]["operations"][0] =
            json!({"action":"bulk_animation","mode":"random","clipIds":["a"]});
        invalid["recipe"]["version"] = json!(2);
        assert!(plan_recipe(&view, &invalid).is_err());
    }
    #[test]
    fn quality_reports_repetition_without_claiming_visual_validation() {
        let view = json!({"project":{"activeTimelineId":"t","timelines":[{"id":"t","tracks":[{"id":"v"}],"clips":[
            {"id":"a","kind":"image","trackId":"v","start":0,"duration":2,"keys":[{"property":"scale","at":0,"value":1.2}],"transitionIn":{"id":"concat.dissolve"}},
            {"id":"b","kind":"image","trackId":"v","start":2,"duration":2,"keys":[{"property":"scale","at":0,"value":1.2}],"transitionIn":{"id":"concat.dissolve"}},
            {"id":"c","kind":"image","trackId":"v","start":4,"duration":2}]}]}});
        let out = quality_report(&view).unwrap();
        assert_eq!(out["adjacentRepeatedTransitionIds"], 1);
        assert_eq!(out["adjacentIdenticalImageMotionRecords"], 1);
        assert_eq!(out["imagesWithoutRecordedMotion"], 1);
        assert_eq!(out["visualQualityVerified"], false);
    }
    #[test]
    fn narration_actions_require_explicit_upload_approval_and_bounded_pages() {
        let start = schema("narration_transcribe");
        let check = |v: Value| crate::schema::check(&start, &v, &start, "narration");
        assert!(check(json!({"path":"/p","sourceClipId":"voice","confirmUpload":true})).is_ok());
        assert!(check(json!({"path":"/p","sourceClipId":"voice"})).is_err());
        assert!(check(json!({"path":"/p","sourceClipId":"voice","confirmUpload":false})).is_err());
        assert!(check(json!({"path":"/p","sourceClipId":"voice","confirmUpload":true,"apiKey":"forbidden"})).is_err());
        let import = schema("narration_import");
        assert!(
            crate::schema::check(
                &import,
                &json!({"path":"/p","sourceClipId":"voice","confirmImport":true}),
                &import,
                "import"
            )
            .is_ok()
        );
        assert!(
            crate::schema::check(
                &import,
                &json!({"path":"/p","sourceClipId":"voice"}),
                &import,
                "import"
            )
            .is_err()
        );
        assert!(crate::schema::check(&import,&json!({"path":"/p","sourceClipId":"voice","confirmImport":true,"apiKey":"forbidden"}),&import,"import").is_err());
        let export = schema("narration_export");
        assert!(
            crate::schema::check(
                &export,
                &json!({"path":"/p","sourceClipId":"voice","confirmExport":true}),
                &export,
                "export"
            )
            .is_ok()
        );
        assert!(
            crate::schema::check(
                &export,
                &json!({"path":"/p","sourceClipId":"voice","confirmExport":false}),
                &export,
                "export"
            )
            .is_err()
        );
        let read = schema("narration_read");
        assert!(
            crate::schema::check(
                &read,
                &json!({"path":"/p","sourceClipId":"voice","limit":501}),
                &read,
                "read"
            )
            .is_err()
        );
        assert!(
            matches!(build_request("narration_transcribe",json!({"path":"/p","sourceClipId":"voice","confirmUpload":true})).unwrap(),Request::LiveBulk{path,spec} if path=="/p" && spec["action"]=="narration_transcribe")
        );
        assert!(
            matches!(build_request("narration_read",json!({"path":"/p","sourceClipId":"voice"})).unwrap(),Request::ProjectGet{path} if path=="/p")
        );
    }
    #[test]
    fn preset_catalogue_is_read_only_and_bounded() {
        let schema = schema("preset_catalogue");
        let check = |v: Value| crate::schema::check(&schema, &v, &schema, "catalogue");
        assert!(
            check(json!({"path":"/p","family":"animation","includeSettings":true,"limit":100}))
                .is_ok()
        );
        assert!(check(json!({"path":"/p","family":"unknown"})).is_err());
        assert!(check(json!({"path":"/p","family":"canvas","limit":101})).is_err());
        assert!(check(json!({"path":"/p","family":"canvas","query":"x".repeat(129)})).is_err());
        assert!(
            matches!(build_request("preset_catalogue",json!({"path":"/p","family":"particle"})).unwrap(),Request::ProjectGet{path} if path=="/p")
        );
    }
    #[test]
    fn compact_mutation_keeps_reports_and_revision_without_full_project() {
        let view = json!({"project":{"activeTimelineId":"t","timelines":[{"id":"t","clips":[{"id":"a","kind":"image"}]}]},"settings":{"name":"Cut"},"productionReport":{"requested":1,"changed":1}});
        let out = compact_edit(&view).unwrap();
        assert_eq!(out["totalClips"], 1);
        assert_eq!(out["revision"], revision(&view["project"]));
        assert_eq!(out["productionReport"]["changed"], 1);
        assert!(out["project"].get("timelines").is_none());
    }
    #[test]
    fn project_home_routes_and_requires_explicit_approval() {
        let schema_open = schema("project_home_open");
        assert!(
            crate::schema::check(
                &schema_open,
                &json!({"path":"/p","confirm":true}),
                &schema_open,
                "open"
            )
            .is_ok()
        );
        assert!(
            crate::schema::check(
                &schema_open,
                &json!({"path":"/p","confirm":false}),
                &schema_open,
                "open"
            )
            .is_err()
        );
        let schema_create = schema("project_home_create");
        assert!(
            crate::schema::check(
                &schema_create,
                &json!({"location":"/p","name":"New"}),
                &schema_create,
                "create"
            )
            .is_err()
        );
        assert!(
            matches!(build_request("project_home_list",json!({})).unwrap(),Request::LiveInspect{path,action,..} if path=="project-home" && action=="project_home_list")
        );
        assert!(
            matches!(build_request("project_home_open",json!({"path":"/p","confirm":true})).unwrap(),Request::LiveBulk{path,spec} if path=="project-home" && spec["action"]=="project_home_open")
        );
    }
    #[test]
    fn builder_music_controls_share_one_bounded_optional_contract() {
        let valid_revision = "0".repeat(64);
        for name in ["c_builder_execute", "c_builder_headless_generate"] {
            let contract = schema(name);
            let mut args = if name == "c_builder_execute" {
                json!({"expectedRevision":valid_revision.clone(),"profile":{},"confirmArchiveUsed":true})
            } else {
                json!({"expectedRevision":valid_revision.clone(),"introSeconds":0,"introVideoIds":[],"confirm":true})
            };
            assert!(crate::schema::check(&contract, &args, &contract, "builder").is_ok());
            args["musicSettings"] =
                json!({"enabled":false,"normalVolume":0.2,"supportingVolume":0.03});
            assert!(crate::schema::check(&contract, &args, &contract, "builder").is_ok());
            args["musicSettings"]["normalVolume"] = json!(20);
            assert!(crate::schema::check(&contract, &args, &contract, "builder").is_err());
            args["musicSettings"]["normalVolume"] = json!(0.2);
            args["musicSettings"]["extra"] = json!(true);
            assert!(crate::schema::check(&contract, &args, &contract, "builder").is_err());
            args["musicSettings"] = json!({"enabled":true});
            assert!(crate::schema::check(&contract, &args, &contract, "builder").is_err());
        }
        let first =
            json!({"musicSettings":{"enabled":true,"normalVolume":0.2,"supportingVolume":0.03}});
        let mut changed = first.clone();
        changed["musicSettings"]["enabled"] = json!(false);
        assert_ne!(revision(&first), revision(&changed));
    }
    #[test]
    fn builder_home_actions_are_revision_bound_and_have_no_remote_path() {
        let execute = schema("c_builder_execute");
        let check = |contract: &Value, value: Value| {
            crate::schema::check(contract, &value, contract, "builder")
        };
        assert!(
            check(
                &execute,
                json!({"expectedRevision":"r","profile":{},"confirmArchiveUsed":true})
            )
            .is_ok()
        );
        assert!(
            check(
                &execute,
                json!({"expectedRevision":"r","profile":{},"confirmArchiveUsed":false})
            )
            .is_err()
        );
        assert!(check(&execute, json!({"expectedRevision":"r","profile":{}})).is_err());
        assert!(
            check(
                &execute,
                json!({"expectedRevision":"r","profile":{},"confirmArchiveUsed":true,"path":"/tmp"})
            )
            .is_err()
        );
        let plan = schema("c_builder_plan");
        assert!(check(&plan, json!({"expectedRevision":"r","profile":{}})).is_ok());
        let preview = schema("c_builder_preview");
        assert!(
            check(
                &preview,
                json!({"expectedRevision":"r","profile":{},"mode":"reroll"})
            )
            .is_ok()
        );
        assert!(
            check(
                &preview,
                json!({"expectedRevision":"r","profile":{},"mode":"export"})
            )
            .is_err()
        );
        let retry = schema("c_builder_retry_used");
        assert!(
            check(
                &retry,
                json!({"expectedRevision":"r","confirmArchiveUsed":true})
            )
            .is_ok()
        );
        assert!(
            check(
                &retry,
                json!({"expectedRevision":"r","confirmArchiveUsed":false})
            )
            .is_err()
        );
        let open = schema("c_builder_open_generated");
        assert!(check(&open, json!({"expectedRevision":"r","confirm":true})).is_ok());
        assert!(check(&open, json!({"expectedRevision":"r","confirm":false})).is_err());
        assert!(
            matches!(build_request("c_builder_status",json!({})).unwrap(),Request::LiveInspect{path,action,..} if path=="c-builder-home" && action=="c_builder_status")
        );
        assert!(
            matches!(build_request("c_builder_execute",json!({"expectedRevision":"r","profile":{},"confirmArchiveUsed":true})).unwrap(),Request::LiveBulk{path,spec} if path=="c-builder-home" && spec["action"]=="c_builder_execute")
        );
        assert!(
            matches!(build_request("c_builder_plan",json!({"expectedRevision":"r","profile":{}})).unwrap(),Request::LiveBulk{path,spec} if path=="c-builder-home" && spec["action"]=="c_builder_plan")
        );
        assert!(
            matches!(build_request("c_builder_preview",json!({"expectedRevision":"r","profile":{},"mode":"preview"})).unwrap(),Request::LiveBulk{path,spec} if path=="c-builder-home" && spec["action"]=="c_builder_preview")
        );
    }
    #[test]
    fn production_reads_exclude_companions_and_bound_results() {
        let view = json!({"project":{"activeTimelineId":"t","media":[{"id":"m"}],"timelines":[{"id":"t","tracks":[{"id":"v"}],"clips":[{"id":"a","kind":"image","trackId":"v","start":0,"duration":2,"mediaId":"m"},{"id":"b","kind":"video","trackId":"v","start":3,"duration":2,"mediaId":"m"},{"id":"g","kind":"video","canvasOwner":"a","trackId":"v","start":0,"duration":2}]}]},"settings":{"rateNum":30,"rateDen":1}});
        let summary = compact(&view).unwrap();
        assert_eq!(summary["totalClips"], 3);
        assert_eq!(summary["generatedCanvasClips"], 1);
        let page = select(&view, &json!({"limit":1})).unwrap();
        assert_eq!(page["total"], 2);
        assert_eq!(page["clipIds"], json!(["a"]));
        assert_eq!(page["nextOffset"], 1);
        assert_eq!(validate(&view).unwrap()["gapCount"], 1);
        assert_eq!(validate(&view).unwrap()["orphanCanvasCount"], 0);
    }
    #[test]
    fn live_selection_and_editable_filters_intersect() {
        let view = json!({"project":{"activeTimelineId":"t","timelines":[{"id":"t","clips":[{"id":"a","kind":"image","trackId":"v","start":0,"duration":2},{"id":"b","kind":"video","trackId":"locked","start":2,"duration":2},{"id":"g","kind":"video","canvasOwner":"a","trackId":"v","start":0,"duration":2}]}]},"guiSelection":["a","b","g"],"editableTrackIds":["v"]});
        let out = inspect(
            "clips_select",
            &view,
            &json!({"selectedOnly":true,"editableOnly":true}),
        )
        .unwrap();
        assert_eq!(out["clipIds"], json!(["a"]));
        assert_eq!(out["revision"], json!(revision(&view["project"])));
        let mut changed = view["project"].clone();
        changed["activeTimelineId"] = json!("other");
        assert_ne!(revision(&view["project"]), revision(&changed));
        assert!(
            select(
                &json!({"project":view["project"]}),
                &json!({"selectedOnly":true})
            )
            .is_err()
        );
    }
    #[test]
    fn large_production_selection_excludes_generated_and_nonvisual_clips() {
        let mut clips = Vec::new();
        for i in 0..306 {
            clips.push(json!({"id":format!("c{i}"),"kind":if i<217 {"image"} else {"video"},"trackId":"v","start":i as f64*3.0,"duration":3}));
        }
        for i in 0..178 {
            clips.push(json!({"id":format!("g{i}"),"kind":"video","canvasOwner":format!("c{i}"),"trackId":"canvas","start":i as f64*3.0,"duration":3}));
        }
        clips.push(json!({"id":"audio","kind":"audio","trackId":"a","start":0,"duration":918}));
        clips.push(json!({"id":"layer","kind":"layer","trackId":"fx","start":0,"duration":918}));
        let view = json!({"project":{"activeTimelineId":"t","timelines":[{"id":"t","tracks":[{"id":"v"},{"id":"canvas"},{"id":"a"},{"id":"fx"}],"clips":clips}]},"editableTrackIds":["v","canvas"]});
        let args = target_args(&json!({"kind":"both"})).unwrap();
        let out = inspect("clips_select", &view, &args).unwrap();
        assert_eq!(out["total"], 306);
        assert_eq!(out["clipIds"].as_array().unwrap().len(), 306);
        assert_eq!(out["nextOffset"], Value::Null);
        assert_eq!(compact(&view).unwrap()["totalClips"], 486);
        assert_eq!(compact(&view).unwrap()["generatedCanvasClips"], 178);
        assert_eq!(
            compact(&view).unwrap()["tracks"][0]["originalPictures"],
            306
        );
        assert_eq!(compact(&view).unwrap()["tracks"][1]["originalPictures"], 0);
    }
    #[test]
    fn direct_live_bulk_schemas_require_revision_and_batches_use_one_outer_revision() {
        for name in [
            "bulk_animation",
            "bulk_transition",
            "bulk_effects",
            "bulk_canvas",
            "bulk_adjustment",
        ] {
            let direct = schema(name);
            assert!(
                direct["properties"].get("expectedRevision").is_some(),
                "{name}"
            );
            assert!(
                direct["required"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|field| field.as_str() == Some("expectedRevision")),
                "{name}"
            );
        }
        let batch = schema("batch_edit");
        assert!(
            batch["required"]
                .as_array()
                .unwrap()
                .iter()
                .any(|field| field.as_str() == Some("expectedRevision"))
        );
        for operation in batch["properties"]["operations"]["items"]["oneOf"]
            .as_array()
            .unwrap()
        {
            assert!(operation["properties"].get("expectedRevision").is_none());
            assert!(
                !operation["required"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|field| field.as_str() == Some("expectedRevision"))
            );
        }
    }

    #[test]
    fn batch_schema_accepts_scoped_visual_ops_and_rejects_nested_or_ambiguous_ops() {
        let schema = schema("batch_edit");
        let check_raw = |value: Value| crate::schema::check(&schema, &value, &schema, "batch");
        let check = |mut value: Value| {
            if let Some(fields) = value.as_object_mut() {
                fields
                    .entry("expectedRevision")
                    .or_insert(json!("fixture-revision"));
            }
            check_raw(value)
        };
        let base_operation = json!({"action":"bulk_canvas","target":{"kind":"image"},"mode":"apply","presetNumber":1});
        assert!(
            check_raw(
                json!({"path":"/p","expectedRevision":"r","operations":[base_operation.clone()]})
            )
            .is_ok()
        );
        assert!(check_raw(json!({"path":"/p","expectedRevision":"r","batchId":"","operations":[base_operation.clone()]})).is_err());
        let mut operation_with_empty_id = base_operation.clone();
        operation_with_empty_id["operationId"] = json!("");
        assert!(
            check_raw(
                json!({"path":"/p","expectedRevision":"r","operations":[operation_with_empty_id]})
            )
            .is_err()
        );
        let mut operation_with_wrong_type = base_operation.clone();
        operation_with_wrong_type["operationId"] = json!(7);
        assert!(
            check_raw(
                json!({"path":"/p","expectedRevision":"r","operations":[operation_with_wrong_type]})
            )
            .is_err()
        );
        assert!(check(json!({"path":"/p","operations":[{"action":"bulk_canvas","target":{"kind":"image"},"mode":"apply","presetNumber":1,"settings":{"background":"color","backgroundColor":"#123456","pictureSize":90}}]})).is_ok());
        assert!(check(json!({"path":"/p","operations":[{"action":"bulk_canvas","target":{"kind":"image"},"mode":"apply","presetNumber":1,"settings":{"adaptivePalette":["#000000","#ffffff"]}}]})).is_err());
        assert!(check(json!({"path":"/p","operations":[{"action":"bulk_adjustment","target":{"kind":"image"},"mode":"set","settings":{"scale":1.2}},{"action":"bulk_adjustment","target":{"kind":"video"},"mode":"fit"}]})).is_ok());
        assert!(check(json!({"path":"/p","operations":[{"action":"bulk_animation","target":{"kind":"image"},"mode":"smart_apply","presetIndex":9,"settings":{"start_scale":1.0,"middle_scale":1.12,"end_scale":1.04,"smart_extra":{"rotation_degrees":8,"easing":3}}}]})).is_ok());
        assert!(check(json!({"path":"/p","operations":[{"action":"bulk_animation","target":{"kind":"image"},"mode":"apply","presetIndex":9,"settings":{"auto_fit":false,"duration_seconds":3.0}}]})).is_ok());
        assert!(check(json!({"path":"/p","operations":[{"action":"bulk_animation","clipIds":["a"],"mode":"in_out","settings":{"in":{"presetIndex":3,"durationSeconds":0.6,"settings":{"strength":1.4,"speed":1.2,"intensity":1.3}},"out":{"presetIndex":43,"durationSeconds":0.4}}}]})).is_ok());
        assert!(check(json!({"path":"/p","operations":[{"action":"bulk_animation","clipIds":["a"],"mode":"apply","presetIndex":6,"durationSeconds":1.2,"settings":{"speed":1.4,"strength":1.2}}]})).is_ok());
        assert!(check(json!({"path":"/p","operations":[{"action":"bulk_animation","clipIds":["a"],"mode":"in_out","settings":{"in":{"presetIndex":3}}}]})).is_ok());
        assert!(check(json!({"path":"/p","operations":[{"action":"bulk_animation","clipIds":["a"],"mode":"in_out","settings":{"out":null}}]})).is_ok());
        assert!(check(json!({"path":"/p","operations":[{"action":"bulk_animation","target":{"kind":"image"},"mode":"random"},{"action":"bulk_transition","clipIds":["a"],"mode":"remove"}]})).is_ok());
        assert!(check(json!({"path":"/p","operations":[{"action":"bulk_transition","clipIds":["a"],"mode":"apply","presetId":"concat.diagonal-wipe","intensity":0.6,"settings":{"direction":2,"speed":1.2,"softness":1.5}}]})).is_ok());
        assert!(check(json!({"path":"/p","operations":[{"action":"bulk_effects","target":{"kind":"image"},"mode":"apply","presetId":"concat.exposure","settings":{"stops":0.5}},{"action":"bulk_effects","target":{"kind":"video"},"mode":"remove_preset","presetId":"concat.contrast"}]})).is_ok());
        assert!(check(json!({"path":"/p","operations":[{"action":"bulk_effects","target":{"kind":"both"},"mode":"particle","presetId":"concat.particles-snow"},{"action":"bulk_effects","target":{"kind":"image"},"mode":"remove_particles"}]})).is_ok());
        assert!(check(json!({"path":"/p","operations":[]})).is_err());
        assert!(check(json!({"path":"/p","dryRun":true,"includeCandidate":true,"expectedCandidateRevision":"abc","operations":[{"action":"bulk_adjustment","clipIds":["a"],"mode":"set","settings":{"scale":1.2}}]})).is_ok());
        assert!(check(json!({"path":"/p","dryRun":"true","operations":[{"action":"bulk_adjustment","clipIds":["a"],"mode":"set","settings":{"scale":1.2}}]})).is_err());
        assert!(check(json!({"path":"/p","operations":[{"action":"bulk_effects","target":{},"mode":"random"}]})).is_err());
        assert!(check(json!({"path":"/p","operations":[{"action":"bulk_canvas","target":{"kind":"image"},"mode":"apply","presetNumber":1,"settings":{"bleedEdge":"left"}}]})).is_err());
        assert!(
            check(json!({"path":"/p","operations":[{"action":"batch_edit","operations":[]}]}))
                .is_err()
        );
        assert!(check(json!({"path":"/p","operations":[{"action":"bulk_animation","target":{"kind":"image"},"clipIds":["a"],"mode":"random"}]})).is_err());
        assert!(check(json!({"path":"/p","operations":[{"action":"caption_configure","presetId":"cuda-caption.classic"}]})).is_err());
    }
    #[test]
    fn bulk_target_filters_fail_closed() {
        assert!(target_args(&json!({})).is_err());
        assert!(target_args(&json!({"selectedOnly":false})).is_err());
        assert!(target_args(&json!({"kind":"typo"})).is_err());
        assert!(target_args(&json!({"start":"0"})).is_err());
        assert!(target_args(&json!({"limit":1})).is_err());
        let args = target_args(&json!({"kind":"both"})).unwrap();
        assert_eq!(args["editableOnly"], true);
        assert_eq!(args["limit"], MAX_BULK_CLIPS);
    }
    #[test]
    fn validation_detects_orphan_canvas_and_broken_structure() {
        let view = json!({"project":{"activeTimelineId":"t","timelines":[{"id":"t","tracks":[{"id":"v"}],"clips":[{"id":"a","kind":"image","trackId":"v","start":0,"duration":2},{"id":"a","kind":"video","trackId":"missing","start":-1,"duration":2},{"id":"g","kind":"video","canvasOwner":"absent","trackId":"v","start":0,"duration":2}]}]},"settings":{"rateNum":30,"rateDen":1}});
        let result = validate(&view).unwrap();
        assert_eq!(result["orphanCanvasCount"], 1);
        assert_eq!(result["duplicateClipIdCount"], 1);
        assert_eq!(result["invalidTimingCount"], 1);
        assert_eq!(result["missingTrackReferenceCount"], 1);
    }
}

#[cfg(test)]
mod mask_geometry_tests {
    use super::*;

    #[test]
    fn full_reveal_is_aspect_independent_for_portrait_landscape_and_wide_sources() {
        for (source_width, source_height) in [(1080, 1920), (1920, 1080), (4096, 1024), (8192, 512)]
        {
            let result = mask_geometry(&json!({
                "sourceWidth":source_width,"sourceHeight":source_height,
                "canvasWidth":1920,"canvasHeight":1080
            }))
            .expect("valid mask geometry");
            assert_eq!(result["fullReveal"]["maskOpacity"], 0.0);
            assert_eq!(result["fullReveal"]["preservesExistingMask"], true);
            assert_eq!(result["fullReveal"]["preservesSourceAlpha"], true);
            assert_eq!(result["maskCentre"]["withinNativeRange"], true);
        }
    }

    #[test]
    fn canvas_offsets_are_inverse_rotated_and_scaled_into_picture_space() {
        let result = mask_geometry(&json!({
            "sourceWidth":1920,"sourceHeight":1080,
            "canvasWidth":1920,"canvasHeight":1080,
            "effectiveScaleX":2.0,"effectiveScaleY":1.0,
            "clipRotationDegrees":90.0,
            "canvasOffsetXPx":100.0,"canvasOffsetYPx":0.0
        }))
        .expect("valid rotated geometry");
        assert!(result["maskCentre"]["x"].as_f64().unwrap().abs() < 0.000001);
        assert!(result["maskCentre"]["y"].as_f64().unwrap() < 0.0);
    }

    #[test]
    fn crop_geometry_matches_the_renderer_minimum_crop_and_reports_unrepresentable_offsets() {
        let result = mask_geometry(&json!({
            "sourceWidth":4000,"sourceHeight":1000,
            "canvasWidth":1920,"canvasHeight":1080,
            "cropLeft":0.2,"cropRight":0.2,
            "canvasOffsetXPx":1000000.0
        }))
        .expect("valid geometry with out-of-range result");
        assert_eq!(result["crop"]["effectiveWidth"], 2400.0);
        assert_eq!(result["maskCentre"]["status"], "out_of_range");
        assert_eq!(result["maskCentre"]["withinNativeRange"], false);
    }

    #[test]
    fn rejects_invalid_dimensions_and_transform_scales() {
        assert!(
            mask_geometry(
                &json!({"sourceWidth":0,"sourceHeight":1080,"canvasWidth":1920,"canvasHeight":1080})
            )
            .is_err()
        );
        assert!(mask_geometry(&json!({"sourceWidth":1920,"sourceHeight":1080,"canvasWidth":1920,"canvasHeight":1080,"effectiveScaleX":0.0})).is_err());
    }
}

#[cfg(test)]
mod framing_plan_tests {
    use super::*;

    #[test]
    fn fill_reports_source_crop_while_fit_reports_letterboxed_canvas() {
        let input = json!({"sourceWidth":1920,"sourceHeight":1080,
            "canvasWidth":1080,"canvasHeight":1920});
        let mut fill = input.clone();
        fill["framing"] = json!("fill");
        let fill = framing_plan(&fill).unwrap();
        assert_eq!(fill["coversCanvas"], true);
        assert!(fill["visibleSourceBoundsPx"]["width"].as_f64().unwrap() < 1920.0);
        assert_eq!(fill["resolvedCropBoundsPx"]["width"], 1920.0);

        let mut fit = input;
        fit["framing"] = json!("fit");
        let fit = framing_plan(&fit).unwrap();
        assert_eq!(fit["coversCanvas"], false);
        assert_eq!(fit["visibleSourceBoundsPx"]["width"], 1920.0);
        assert_eq!(fit["visibleSourceBoundsPx"]["height"], 1080.0);
    }

    #[test]
    fn focal_point_changes_the_resolved_source_window_without_stretching() {
        let base = json!({"sourceWidth":1920,"sourceHeight":1080,
            "canvasWidth":1080,"canvasHeight":1920,"framing":"fill"});
        let mut left = base.clone();
        left["focalX"] = json!(0.2);
        let mut right = base;
        right["focalX"] = json!(0.8);
        let left = framing_plan(&left).unwrap();
        let right = framing_plan(&right).unwrap();
        assert!(
            right["visibleSourceBoundsPx"]["left"].as_f64().unwrap()
                > left["visibleSourceBoundsPx"]["left"].as_f64().unwrap()
        );
        let ratio = left["containFit"]["width"].as_f64().unwrap()
            / left["containFit"]["height"].as_f64().unwrap();
        assert!((ratio - 1920.0 / 1080.0).abs() < 0.01);
    }

    #[test]
    fn fill_plan_flags_extreme_focal_points_that_would_expose_blank_edges() {
        let result = framing_plan(&json!({"sourceWidth":1920,"sourceHeight":1080,
            "canvasWidth":1080,"canvasHeight":1920,"framing":"fill","focalX":1.0}))
        .unwrap();
        assert_eq!(result["coversCanvas"], false);
        assert_eq!(result["fillCoverage"]["supported"], false);
        assert!(result["fillCoverage"]["recovery"].as_str().is_some());
    }

    #[test]
    fn framing_plan_rejects_unknown_modes_and_invalid_dimensions() {
        assert!(
            framing_plan(&json!({"sourceWidth":1920,"sourceHeight":1080,
            "canvasWidth":1080,"canvasHeight":1920,"framing":"stretch"}))
            .is_err()
        );
        assert!(
            framing_plan(&json!({"sourceWidth":0,"sourceHeight":1080,
            "canvasWidth":1080,"canvasHeight":1920,"framing":"fill"}))
            .is_err()
        );
    }
}

#[cfg(test)]
mod compositing_inspect_tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn inspection_reports_keyed_opacity_blend_and_underlying_visible_layers() {
        let mut project = concat_project::model::Project::new();
        let mut base = concat_project::model::Clip::blank(
            "base",
            "T1",
            concat_project::model::ClipKind::Video,
            "base layer",
            0.0,
            5.0,
        );
        base.media_id = "missing-base-media".into();
        base.opacity = 0.4;
        let mut overlay = concat_project::model::Clip::blank(
            "overlay",
            "T2",
            concat_project::model::ClipKind::Video,
            "overlay",
            0.0,
            5.0,
        );
        overlay.media_id = "missing-overlay-media".into();
        overlay.opacity = 0.6;
        overlay.blend = "screen".into();
        overlay.mask = Some(concat_project::model::ClipMask::of(
            concat_project::model::MaskShape::Circle,
        ));
        overlay.transition_in = Some(concat_project::model::Transition {
            timing: Default::default(),
            id: "cross-fade".into(),
            duration: 1.0,
            intensity: None,
            params: Default::default(),
        });
        project.active_mut().clips.push(Arc::new(base));
        project.active_mut().clips.push(Arc::new(overlay));
        let view = json!({"project":serde_json::to_value(&project).unwrap(),"revision":"rev-1"});
        let result = compositing_inspect(&view, &json!({"clipId":"overlay","time":2.5})).unwrap();

        assert_eq!(result["targetVisible"], true);
        assert_eq!(result["target"]["effectiveOpacityAtTime"], 0.6);
        assert_eq!(result["target"]["blendMode"], "screen");
        assert_eq!(
            result["target"]["alphaAvailability"]["status"],
            "missing_media_reference"
        );
        assert_eq!(result["target"]["mask"]["shape"], "circle");
        assert_eq!(result["transitionIn"]["id"], "cross-fade");
        assert_eq!(result["underlyingVisibleLayers"][0]["clipId"], "base");
        assert_eq!(
            result["underlyingVisibleLayers"][0]["effectiveOpacityAtTime"],
            0.4
        );
        assert_eq!(result["multipleVisibleContributors"], true);
        assert_eq!(result["stackConfidence"], "unambiguous");
        assert_eq!(result["projectRevision"], "rev-1");
        assert_eq!(result["isolationPlan"]["expectedRevision"], "rev-1");
        assert_eq!(
            result["isolationPlan"]["temporaryTrackVisibility"][1]["visible"],
            true
        );
        assert_eq!(
            result["isolationPlan"]["restoreTrackVisibility"][0]["visible"],
            true
        );
    }

    #[test]
    fn inspection_supports_bounded_ranges_and_requested_fields() {
        let mut project = concat_project::model::Project::new();
        let base = concat_project::model::Clip::blank(
            "base",
            "T1",
            concat_project::model::ClipKind::Video,
            "base",
            0.0,
            5.0,
        );
        let overlay = concat_project::model::Clip::blank(
            "overlay",
            "T2",
            concat_project::model::ClipKind::Video,
            "overlay",
            0.0,
            5.0,
        );
        project.active_mut().clips.push(Arc::new(base));
        project.active_mut().clips.push(Arc::new(overlay));
        let view = json!({"project":serde_json::to_value(&project).unwrap()});
        let result = compositing_inspect(
            &view,
            &json!({
                "clipId":"overlay","startTime":1.0,"endTime":3.0,
                "fields":["opacity","underlyingLayers"]
            }),
        )
        .unwrap();
        assert_eq!(result["inspectionRange"]["start"], 1.0);
        assert_eq!(result["inspectionRange"]["end"], 3.0);
        assert_eq!(result["sampleTime"], 2.0);
        assert!(result["target"]["effectiveOpacityAtTime"].is_number());
        assert!(result["target"].get("blendMode").is_none());
        assert!(result.get("crop").is_none());
        assert!(result.get("isolationPlan").is_none());
        assert!(result["layersOverlappingRangeBottomToTop"].is_array());
        assert!(result.get("visibleLayerStackBottomToTop").is_none());
    }

    #[test]
    fn inspection_rejects_times_outside_the_selected_clip() {
        let mut project = concat_project::model::Project::new();
        let clip = concat_project::model::Clip::blank(
            "c1",
            "T1",
            concat_project::model::ClipKind::Video,
            "clip",
            0.0,
            2.0,
        );
        project.active_mut().clips.push(Arc::new(clip));
        let view = json!({"project":serde_json::to_value(&project).unwrap()});
        assert!(compositing_inspect(&view, &json!({"clipId":"c1","time":2.0})).is_err());
    }
}
