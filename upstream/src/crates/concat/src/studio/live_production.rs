// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use concat_api::{ApiError, ErrorCode, Reply};
use serde_json::Value;
#[path="gpu_preflight.rs"]
mod gpu_preflight;
#[path="live_text_color.rs"]
mod live_text_color;

fn invalid(message: &str) -> ApiError { ApiError::invalid(message) }

/// Explicit candidate-bound operations must be reproducible on the same
/// project. Existing unbound GUI and MCP random modes retain their behavior.
fn candidate_replay_mode(spec: &Value) -> bool {
    !matches!(spec["mode"].as_str(), Some("random" | "favorites" | "canvas_random" | "canvas_favorites"))
}

fn candidate_effect_seed(before: &Value, spec: &Value) -> u64 {
    let revision = concat_mcp::production::revision(before);
    let key = spec.to_string();
    revision.bytes().chain(std::iter::once(0)).chain(key.bytes())
        .fold(0xcbf29ce484222325u64, |h,b| (h ^ u64::from(b)).wrapping_mul(0x100000001b3))
}
fn refused(message: &str) -> ApiError { ApiError::new(ErrorCode::Refused, message) }

// Do not silently ignore a supplied preset or duration in an incompatible mode.
fn validate_mode_fields(action: &str, mode: &str, spec: &Value) -> Result<(), ApiError> {
    let incompatible = match action {
        "bulk_animation" => (mode != "apply" && spec.get("presetIndex").is_some())
            || (!matches!(mode, "apply" | "random" | "favorites" | "canvas_random") && spec.get("settings").is_some()),
        "bulk_transition" => (mode != "apply" && spec.get("presetId").is_some())
            || (mode == "remove" && spec.get("duration").is_some()),
        "bulk_effects" => (!matches!(mode, "particle" | "apply" | "remove_preset") && spec.get("presetId").is_some())
            || (!matches!(mode, "particle" | "apply") && spec.get("settings").is_some()),
        "bulk_canvas" => mode != "apply" && (spec.get("presetNumber").is_some() || spec.get("settings").is_some()),
        "bulk_adjustment" => !matches!(mode, "set" | "canvas") && spec.get("settings").is_some(),
        _ => false,
    };
    if incompatible { return Err(invalid("Supplied fields are incompatible with the requested mode")); }
    Ok(())
}

// Use manifest bounds and discrete values, rather than accepting arbitrary renderer parameters.
fn effect_overrides(id: &str, settings: Option<&Value>) -> Result<std::collections::BTreeMap<String,f64>, ApiError> {
    let package = Studio::effect_package(id).filter(|p| p.id()==id && gpu_catalogue_has("video_effects",id))
        .ok_or_else(|| invalid("Unknown or unsupported GPU effect preset"))?;
    let mut overrides = std::collections::BTreeMap::new();
    if let Some(settings) = settings {
        let fields = settings.as_object().filter(|o| !o.is_empty()).ok_or_else(|| invalid("Effect settings must be a nonempty object"))?;
        for (key, value) in fields {
            let param = package.manifest.params.iter().find(|p| p.key==*key)
                .ok_or_else(|| invalid("Unknown effect parameter"))?;
            let v = value.as_f64().filter(|v| v.is_finite() && *v>=param.min && *v<=param.max)
                .ok_or_else(|| invalid("Effect parameter must be numeric and within native bounds"))?;
            let valid = match param.kind {
                ParamType::Float => true,
                ParamType::Int => v.fract()==0.0,
                ParamType::Bool => v==0.0 || v==1.0,
                ParamType::Enum => param.values.contains(&v),
                _ => false,
            };
            if !valid { return Err(invalid("Unsupported compound/color control or invalid discrete parameter")); }
            overrides.insert(key.clone(),v);
        }
    }
    Ok(overrides)
}

fn effect_chain_edit(chain: &[AppliedFilter], base: &AppliedFilter, overrides: &std::collections::BTreeMap<String,f64>,
    remove: bool, seed: u64) -> Option<Vec<AppliedFilter>> {
    let id = base.id.as_str();
    let particle = id.starts_with("concat.particles-");
    let same = |e: &AppliedFilter| e.id==id;
    let mut next = chain.to_vec();
    if remove {
        // Explicit removal is limited to this ID and protects authored effect keys.
        if chain.iter().filter(|e| same(e)).any(|e| !e.keys.is_empty()) {return None;}
        next.retain(|e| !same(e));
    } else {
        // Never collapse authored duplicate tracks or replace a keyed particle with another preset.
        if chain.iter().filter(|e| same(e)).count()>1 {return None;}
        if particle && chain.iter().any(|e| e.id.starts_with("concat.particles-") && !same(e) && !e.keys.is_empty()) {return None;}
        let mut entry = chain.iter().find(|e| same(e)).cloned().unwrap_or_else(|| base.clone());
        if overrides.keys().any(|key| entry.keys.get(key).is_some_and(|keys| !keys.is_empty())) {return None;}
        entry.params.extend(overrides.iter().map(|(k,v)|(k.clone(),*v)));
        if particle && !entry.params.contains_key("seed") {entry.params.insert("seed".into(),(seed%65536) as f64);}
        if !concat_project::particle_validation::valid(&entry) {return None;}
        model::upsert_effect(&mut next,entry);
    }
    (next!=chain).then_some(next)
}

// Merge only recognized native control fields, without changing preferences.
fn animation_override(
    mut settings: concat_project::animation_settings::Settings,
    overrides: &Value,
    canvas: bool,
) -> Result<concat_project::animation_settings::Settings, ApiError> {
    let fields = overrides.as_object().filter(|o| !o.is_empty()).ok_or_else(|| invalid("settings must be a nonempty object"))?;
    let mut controls = if canvas { serde_json::to_value(settings.canvas) } else { serde_json::to_value(settings.physics) }
        .map_err(|e| ApiError::failed(e.to_string()))?;
    for (key, value) in fields {
        if canvas && key == "corners" {
            settings.corners = value.as_f64().ok_or_else(|| invalid("corners must be numeric"))?;
        } else if !canvas && key == "auto_fit" {
            settings.canvas.auto_fit = value.as_bool().ok_or_else(|| invalid("auto_fit must be boolean"))?;
        } else {
            let entry = controls.get_mut(key).ok_or_else(|| invalid("Unknown or incompatible animation setting"))?;
            *entry = value.clone();
        }
    }
    if canvas {
        settings.canvas = serde_json::from_value(controls).map_err(|e| invalid(&format!("Invalid Canvas Motion setting: {e}")))?;
    } else {
        settings.physics = serde_json::from_value(controls).map_err(|e| invalid(&format!("Invalid Basic/Physics setting: {e}")))?;
    }
    if !settings.valid() { return Err(invalid("Animation settings out of native range")); }
    Ok(settings)
}

// Partial per-edit Canvas overrides reuse the native config and its validation.
fn canvas_override(number: u32, settings: Option<&Value>) -> Result<concat_project::canvas_preset::Config, ApiError> {
    use concat_project::canvas_preset::{Config, ACTIVE_PRESETS};
    if !ACTIVE_PRESETS.contains(&number) { return Err(invalid("Unknown or retired Canvas preset")); }
    let mut config = Config::editor_default(number).ok_or_else(|| invalid("Unknown Canvas preset"))?;
    if let Some(settings) = settings {
        let fields = settings.as_object().filter(|o| !o.is_empty()).ok_or_else(|| invalid("Canvas settings must be a nonempty object"))?;
        let mut value = serde_json::to_value(&config).map_err(|e| ApiError::failed(e.to_string()))?;
        let mut picture_size = None;
        if fields.contains_key("pictureSize") && fields.contains_key("foreground") {
            return Err(invalid("Use pictureSize or explicit foreground coordinates, not both"));
        }
        for (key, field) in fields {
            match key.as_str() {
                "pictureSize" => picture_size = Some(field.as_f64().ok_or_else(|| invalid("pictureSize must be numeric"))?),
                "foreground" => {
                    let rect = field.as_object().filter(|o| !o.is_empty()).ok_or_else(|| invalid("foreground must be a nonempty object"))?;
                    for (name, coordinate) in rect {
                        let slot = value["foreground"].get_mut(name).ok_or_else(|| invalid("Unknown foreground coordinate"))?;
                        *slot = coordinate.clone();
                    }
                },
                "radius" | "borderColor" | "borderWidth" | "background" | "patternIntensity"
                | "patternDensity" | "patternSize" | "lightingSpread" | "patternOpacity"
                | "blur" | "backgroundColor" | "backgroundTint" | "tintOpacity" | "shadowOpacity"
                | "shadowOffset" | "shadowColor" | "matBottom" | "matColor" | "rotation"
                | "derivativeOpacity" => {
                    let slot = value.get_mut(key).ok_or_else(|| invalid("Unknown Canvas control"))?;
                    *slot = field.clone();
                },
                _ => return Err(invalid("Unknown or protected Canvas setting")),
            }
        }
        config = Config::from_json(&value.to_string()).map_err(|e| invalid(&e))?;
        if let Some(size) = picture_size {
            config.set_picture_size(size).map_err(|e| invalid(&e))?;
        }
        config.validate().map_err(|e| invalid(&e))?;
    }
    if config.background == "adaptive" { return Err(refused("Adaptive Canvas requires source color extraction in the GUI")); }
    Ok(config)
}

// Compare the actual native edit on the GUI thread, not two remote reads.
fn target_index<'a>(project: &'a Value, timeline_id: &Value, targets: &std::collections::HashSet<&str>) -> std::collections::BTreeMap<&'a str, Vec<&'a Value>> {
    let mut index = std::collections::BTreeMap::<&str, Vec<&Value>>::new();
    for clip in project["timelines"].as_array().into_iter().flatten()
        .filter(|t| &t["id"] == timeline_id)
        .flat_map(|t| t["clips"].as_array().into_iter().flatten()) {
        if let Some(owner) = clip["canvasOwner"].as_str().or_else(|| clip["id"].as_str()) {
            if targets.contains(owner) { index.entry(owner).or_default().push(clip); }
        }
    }
    for records in index.values_mut() {
        records.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
    }
    index
}

fn production_report(before: &Value, after: &Value, ids: &[String]) -> Value {
    let timeline_id = &before["activeTimelineId"];
    let targets = ids.iter().map(String::as_str).collect::<std::collections::HashSet<_>>();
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

fn compact_reply(view: &Value) -> Result<Reply, ApiError> {
    Ok(Reply::Document(serde_json::json!({"productionCompact":concat_mcp::production::compact_edit(view)?})))
}

fn reported_view(before: &Value, mut result: Value, ids: &[String], transaction: bool) -> Result<Reply, ApiError> {
    let report = production_report(before, &result["project"], ids);
    if transaction {
        return Ok(Reply::Document(serde_json::json!({"productionReport":report})));
    }
    result["productionReport"] = report;
    compact_reply(&result)
}

// Resolve the mutation scope directly against native clips. No second
// full-project serialization or per-target linear search is needed.
fn resolve_native_targets(timeline: &model::Timeline, selection: &[String], editable: &std::collections::HashSet<&str>, spec: &Value) -> Result<Vec<String>, ApiError> {
    use std::collections::{HashMap, HashSet};
    let eligible = |clip: &model::Clip| {
        matches!(clip.kind, model::ClipKind::Image | model::ClipKind::Video)
            && !clip.extra.contains_key("canvasOwner") && editable.contains(clip.track_id.as_str())
    };
    match (spec.get("clipIds"), spec.get("target")) {
        (Some(ids), None) => {
            let ids = ids.as_array().filter(|a| !a.is_empty() && a.len() <= 1024)
                .ok_or_else(|| invalid("Supply 1 to 1024 eligible original image/video clip IDs"))?;
            let mut by_id = HashMap::with_capacity(timeline.clips.len());
            for clip in &timeline.clips {
                if by_id.insert(clip.id.as_str(), clip.as_ref()).is_some() {
                    return Err(refused("Duplicate timeline clip IDs; validate the timeline before editing"));
                }
            }
            let mut seen = HashSet::with_capacity(ids.len());
            let mut targets = Vec::with_capacity(ids.len());
            for id in ids {
                let id = id.as_str().ok_or_else(|| invalid("Clip IDs must be strings"))?;
                if !seen.insert(id) { return Err(invalid("Duplicate clip ID")); }
                let clip = by_id.get(id).ok_or_else(|| refused("A target no longer exists; read clips_select again"))?;
                if !eligible(clip) { return Err(refused("Targets must be original images/videos on unlocked visible tracks")); }
                targets.push(id.to_owned());
            }
            Ok(targets)
        }
        (None, Some(target)) => {
            let args = concat_mcp::production::target_args(target)?;
            let kind = args["kind"].as_str().unwrap_or("both");
            let start = args["start"].as_f64().unwrap_or(0.0);
            let end = args["end"].as_f64().unwrap_or(f64::MAX);
            if end <= start { return Err(invalid("Invalid time range")); }
            let selected = (args["selectedOnly"].as_bool() == Some(true))
                .then(|| selection.iter().map(String::as_str).collect::<HashSet<_>>());
            let track = args["trackId"].as_str();
            let mut matches = Vec::new();
            let mut seen = HashSet::with_capacity(timeline.clips.len());
            for clip in &timeline.clips {
                if !seen.insert(clip.id.as_str()) { return Err(refused("Duplicate timeline clip IDs; validate the timeline before editing")); }
                if eligible(clip)
                    && (kind == "both" || (kind == "image" && clip.kind == model::ClipKind::Image)
                        || (kind == "video" && clip.kind == model::ClipKind::Video))
                    && track.is_none_or(|id| clip.track_id == id)
                    && selected.as_ref().is_none_or(|ids| ids.contains(clip.id.as_str()))
                    && clip.start < end && clip.start + clip.duration > start {
                    matches.push(clip);
                    if matches.len() > 1024 { return Err(refused("Target exceeds 1024 eligible clips; narrow the scope")); }
                }
            }
            if matches.is_empty() { return Err(invalid("Supply 1 to 1024 eligible original image/video clip IDs")); }
            matches.sort_by(|a,b| a.start.total_cmp(&b.start).then_with(|| a.id.cmp(&b.id)));
            Ok(matches.into_iter().map(|clip| clip.id.clone()).collect())
        }
        _ => Err(invalid("Supply exactly one of clipIds or target")),
    }
}

fn readable_preset_name(id: &str) -> String {
    id.rsplit('.').next().unwrap_or(id).split('-').map(|word| {
        let mut chars = word.chars();
        chars.next().map(|c| c.to_uppercase().to_string() + chars.as_str()).unwrap_or_default()
    }).collect::<Vec<_>>().join(" ")
}

fn catalogue_page(mut entries: Vec<Value>, args: &Value) -> Result<Value, ApiError> {
    use serde_json::json;
    let query = match args.get("query") {
        None => String::new(),
        Some(q) => q.as_str().filter(|s| s.chars().count() <= 128).ok_or_else(|| invalid("Invalid catalogue query"))?.to_lowercase(),
    };
    let offset = match args.get("offset") {
        None => 0,
        Some(v) => v.as_u64().and_then(|n| usize::try_from(n).ok()).ok_or_else(|| invalid("Invalid catalogue offset"))?,
    };
    let limit = match args.get("limit") {
        None => 50,
        Some(v) => v.as_u64().filter(|n| (1..=100).contains(n)).ok_or_else(|| invalid("Invalid catalogue limit"))? as usize,
    };
    if !query.is_empty() {
        entries.retain(|entry| ["id","name","family","category"].iter().any(|key|
            entry[*key].as_str().is_some_and(|v| v.to_lowercase().contains(&query))));
    }
    let total = entries.len();
    let entries: Vec<_> = entries.into_iter().skip(offset).take(limit).collect();
    let next = offset.saturating_add(entries.len());
    Ok(json!({"family":args["family"],"total":total,"offset":offset,"entries":entries,
        "nextOffset":(next<total).then_some(next)}))
}

impl Studio {
    fn live_preset_catalogue(&self, args: &Value) -> Result<Reply, ApiError> {
        use serde_json::json;
        let fields = args.as_object().ok_or_else(|| invalid("Catalogue arguments must be an object"))?;
        if fields.keys().any(|k| !matches!(k.as_str(), "path"|"family"|"query"|"offset"|"limit"|"includeSettings")) {
            return Err(invalid("Unknown catalogue argument"));
        }
        let settings = match args.get("includeSettings") {
            None => false,
            Some(v) => v.as_bool().ok_or_else(|| invalid("includeSettings must be boolean"))?,
        };
        let family = args["family"].as_str().ok_or_else(|| invalid("Missing preset family"))?;
        let mut entries = Vec::new();
        match family {
            "adjustment" => {
                entries=live_text_color::adjustment_catalogue()?.as_array().cloned().ok_or_else(||invalid("Missing adjustment catalogue"))?;
            },
            "animation" => {
                for index in 0..=58 {
                    let Some(id) = super::bulk_presets::animation_favourite_id(index) else { continue };
                    let canvas = super::bulk_presets::canvas_preset_index(index).is_some();
                    let group = if canvas {"canvas-motion"} else if id.starts_with("motion.") {"basic"} else {"physics"};
                    let mut entry = json!({"id":id,"name":readable_preset_name(id),"family":group,
                        "presetIndex":index,"tool":"bulk_animation","mode":"apply",
                        "favorite":self.prefs.physics_motion_favourites.iter().any(|f| f==id),
                        "durationUnit":if canvas {"seconds"} else {"clip fraction"}});
                    if settings {
                        let native = self.animation_settings(index);
                        let mut controls = if canvas {serde_json::to_value(native.canvas)} else {serde_json::to_value(native.physics)}
                            .map_err(|e| ApiError::failed(e.to_string()))?;
                        if canvas { controls["corners"] = json!(native.corners); }
                        else { controls["auto_fit"] = json!(native.canvas.auto_fit); }
                        entry["settings"] = controls;
                    }
                    entries.push(entry);
                }
            },
            "canvas" => {
                use concat_project::canvas_preset::{Config, ACTIVE_PRESETS};
                for number in ACTIVE_PRESETS {
                    let Some(config) = Config::editor_default(number) else { continue };
                    let name = match number {1=>"Canvas 1",3=>"Adaptive Blur",4=>"Gallery Mat",5=>"Floating Card",
                        6=>"Photo Print",13=>"Diagonal Cut",15=>"Browser Window",16=>"Taped Memory",
                        18=>"Broken Grid",10=>"Arch Window",17=>"Orbital Frame",_=>"Canvas preset"};
                    let id = format!("canvas:{number}");
                    let mut entry = json!({"id":id,"name":name,"presetNumber":number,"tool":"bulk_canvas","mode":"apply",
                        "favorite":self.prefs.canvas_preset_favourites.contains(&id),
                        "adaptiveRequiresGui":config.background=="adaptive",
                        "defaultApplySupported":config.background!="adaptive"});
                    if settings {
                        let value = serde_json::to_value(config).map_err(|e| ApiError::failed(e.to_string()))?;
                        let schema = concat_mcp::production::schema("bulk_canvas");
                        let mut controls = serde_json::Map::new();
                        if let Some(keys) = schema.pointer("/properties/settings/properties").and_then(Value::as_object) {
                            for key in keys.keys() {
                                if let Some(v) = value.get(key) { controls.insert(key.clone(),v.clone()); }
                            }
                        }
                        entry["settings"] = Value::Object(controls);
                    }
                    entries.push(entry);
                }
            },
            "transition" | "effect" | "particle" => {
                let transition = family=="transition";
                let kind = if transition {PackageKind::Transition} else {PackageKind::Effect};
                for package in Catalogue::builtin().of_kind(kind) {
                    let id = package.id();
                    let particle = super::particle_bulk::particle_preset_index(id).is_some();
                    if family=="particle" && !particle {continue;}
                    if family=="effect" && particle {continue;}
                    if !gpu_catalogue_has(if transition {"transitions"} else {"video_effects"},id) {continue;}
                    let random = !transition && !particle && super::bulk_presets::gpu_effect_preset(id).is_some();
                    let explicit = transition || Studio::effect_package(id).is_some();
                    let meta = &package.manifest.effect;
                    let mut entry = json!({"id":id,"name":&meta.name,"category":&meta.category,
                        "favorite":self.prefs.favourites.iter().any(|f| f==id),
                        "tool":if transition {"bulk_transition"} else {"bulk_effects"},
                        "mode":if transition {"apply"} else if particle {"particle"} else if explicit {"apply"} else if random {"random"} else {"gui_only"},
                        "explicitPresetSupported":explicit,"customSettingsSupported":!transition && explicit,"randomPool":transition || random});
                    if settings {
                        entry["parameters"] = json!(package.manifest.params.iter().map(|p|json!({"key":&p.key,"label":&p.label,
                            "min":p.min,"max":p.max,"default":p.default,"step":p.step,"unit":&p.unit,
                            "compound":p.kind.is_compound(),"scalarOverrideSupported":!transition && explicit && !p.kind.is_compound() && p.kind!=ParamType::Color,"values":&p.values})).collect::<Vec<_>>());
                    }
                    entries.push(entry);
                }
            },
            "caption" => {
                for preset in self.text_presets.iter().filter(|p|p.id.starts_with("cuda-caption.")) {
                    entries.push(json!({"id":&preset.id,"name":&preset.name,"tool":"caption_configure",
                        "mode":"apply","customSettingsSupported":false}));
                }
            },
            _ => return Err(invalid("Unknown preset family")),
        }
        let mut page = catalogue_page(entries,args)?;
        page["gpuBulkFormatReady"] = json!(self.timeline().video == model::VideoSettings::default());
        page["note"] = json!("Native catalogue discovery only. Individual target eligibility and authored protections still apply. Parameter metadata does not imply MCP override support.");
        Ok(Reply::Document(page))
    }

    pub(super) fn live_inspect(&self, action: &str, args: &Value) -> Result<Reply, ApiError> {
        if action == "narration_status" {
            if !args.as_object().is_some_and(|o|o.keys().all(|k|k=="path")) {return Err(invalid("Unexpected narration status field"));}
            return Ok(Reply::Document(self.captions.narration_status(self)));
        }
        if action == "narration_read" {
            if !args.as_object().is_some_and(|o|o.keys().all(|k|matches!(k.as_str(),"path"|"sourceClipId"|"offset"|"limit"|"includeWords"))) {return Err(invalid("Unexpected narration read field"));}
            let source=args["sourceClipId"].as_str().ok_or_else(||invalid("Specify sourceClipId"))?;
            let offset=match args.get("offset"){Some(v)=>v.as_u64().filter(|n|*n<=20_000).ok_or_else(||invalid("Invalid offset"))? as usize,None=>0};
            let limit=match args.get("limit"){Some(v)=>v.as_u64().filter(|n|(1..=100).contains(n)).ok_or_else(||invalid("Invalid limit"))? as usize,None=>50};
            let words=match args.get("includeWords"){Some(v)=>v.as_bool().ok_or_else(||invalid("Invalid includeWords"))?,None=>false};
            let mut page=self.captions.narration_read(self,source,offset,limit,words).map_err(ApiError::failed)?;
            let project=serde_json::to_value(self.project()).map_err(|e|ApiError::failed(e.to_string()))?;
            page["revision"]=serde_json::json!(concat_mcp::production::revision(&project));
            return Ok(Reply::Document(page));
        }
        if action == "preset_catalogue" { return self.live_preset_catalogue(args); }
        let session = self.session.as_ref().ok_or_else(|| refused("Project closed"))?;
        let mut view = serde_json::to_value(session.view()).map_err(|e| ApiError::failed(e.to_string()))?;
        view["guiSelection"] = serde_json::json!(&self.selection);
        let editable: Vec<_> = self.timeline().tracks.iter().filter(|t| t.visible && !self.locked(&t.id)).map(|t| &t.id).collect();
        view["editableTrackIds"] = serde_json::json!(editable);
        concat_mcp::production::inspect(action, &view, args).map(Reply::Document)
    }

    /// Execute only explicitly allowlisted legacy native commands inside the
    /// existing production checkpoint. No new command engine or nested transaction.
    fn live_visual_pacing(&mut self, spec:&Value)->Result<Reply,ApiError>{
        if !self.production_transaction{return Err(refused("Pacing requires the production transaction"));}
        concat_mcp::production::validate_pacing(spec)?;
        const EPS:f64=1e-6;
        let source_id=spec["sourceClipId"].as_str().ok_or_else(||invalid("Missing narration ID"))?;
        let track_id=spec["trackId"].as_str().ok_or_else(||invalid("Missing visual track"))?;
        let spans=spec["spans"].as_array().ok_or_else(||invalid("Missing visual spans"))?;
        let source=self.clip(source_id).filter(|c|self.clip_has_sound(c))
            .ok_or_else(||refused("Choose the existing narration audio clip"))?.clone();
        if source.track_id==track_id||!source.start.is_finite()||source.start<0.0
            ||!source.duration.is_finite()||source.duration<=0.0||source.start+source.duration>14400.0{
            return Err(refused("Narration must occupy a separate track and valid timeline span"));
        }
        let track=self.timeline().tracks.iter().find(|t|t.id==track_id&&t.visible&&!self.locked(&t.id))
            .ok_or_else(||refused("Pacing requires an unlocked visible picture track"))?;
        let mut lane:Vec<Clip>=self.timeline().clips.iter().filter(|c|c.track_id==track_id)
            .map(|c|c.as_ref().clone()).collect();
        lane.sort_by(|a,b|a.start.total_cmp(&b.start).then_with(||a.id.cmp(&b.id)));
        if lane.len()!=spans.len(){
            return Err(refused("Supply every original picture on the specified track, in current sequence"));
        }
        let targets:std::collections::HashSet<String>=lane.iter().map(|c|c.id.clone()).collect();
        let owned_canvas=|c:&Clip|matches!(c.kind,model::ClipKind::Image|model::ClipKind::Video|model::ClipKind::Shape|model::ClipKind::Layer)
            &&c.extra.get("canvasOwner").and_then(Value::as_str).is_some_and(|id|targets.contains(id))
            &&!self.clip_has_sound(c);
        let protected:Vec<Clip>=self.timeline().clips.iter()
            .filter(|c|!targets.contains(&c.id)&&!owned_canvas(c)).map(|c|c.as_ref().clone()).collect();
        // Linked audio/captions cannot be silently shifted by picture pacing.
        if protected.iter().any(|c|c.detached_from.as_ref().is_some_and(|id|targets.contains(id))
            ||c.extra.get("gpuCaptionSource").and_then(Value::as_str).is_some_and(|id|targets.contains(id))){
            return Err(refused("Pacing cannot modify pictures with linked audio or captions"));
        }
        let mut cursor=source.start;
        let mut expected=Vec::with_capacity(lane.len());
        let mut shrink=Vec::new();let mut grow=Vec::new();let mut moves=Vec::new();
        let mut changed=0usize;
        for (c,row) in lane.iter().zip(spans){
            if row["clipId"]!=c.id.as_str()||!matches!(c.kind,model::ClipKind::Image|model::ClipKind::Video)
                ||c.extra.contains_key("canvasOwner")||c.detached_from.is_some()||c.speed_curve.is_some(){
                return Err(refused("Pacing preserves the original picture sequence; linked, generated and speed-curve targets are excluded"));
            }
            if self.clip_has_sound(c)&&!track.muted&&c.muted!=Some(true){
                return Err(refused("Pacing cannot retime audible video; mute or detach audio explicitly first"));
            }
            let duration=row["duration"].as_f64().filter(|d|d.is_finite()&&*d>=1.0/60.0&&*d<=14400.0)
                .ok_or_else(||invalid("Invalid visual duration"))?;
            if c.kind==model::ClipKind::Video{
                let media=self.project().media_by_id(&c.media_id).ok_or_else(||refused("Video source missing"))?;
                if !c.source_start.is_finite()||c.source_start<0.0||!c.speed.is_finite()||c.speed<=0.0{
                    return Err(refused("Invalid video source window"));
                }
                if let Some(available)=media.duration{
                    if !available.is_finite()||c.source_start+duration*c.speed>available+EPS{
                        return Err(refused("Requested visual duration exceeds available video footage"));
                    }
                }else if duration>c.duration+EPS{
                    return Err(refused("Cannot extend video with unknown source duration"));
                }
            }
            let delta=duration-c.duration;
            if delta.abs()>EPS|| (cursor-c.start).abs()>EPS {changed+=1;}
            if delta < -EPS {shrink.push(Command::TrimClip{clip_id:c.id.clone(),edge:TrimEdge::End,delta,ripple:false});}
            if delta > EPS {grow.push(Command::TrimClip{clip_id:c.id.clone(),edge:TrimEdge::End,delta,ripple:false});}
            moves.push(ClipMove{clip_id:c.id.clone(),track_id:track_id.to_owned(),start:cursor});
            expected.push((c.id.clone(),cursor,duration));
            cursor+=duration;
        }
        if (cursor-source.start-source.duration).abs()>EPS{
            return Err(refused("Visual durations must sum to the exact narration duration"));
        }
        if changed==0{return Err(refused("Visual pacing would make no change"));}
        // Shrink before moving the complete lane; extend only once the
        // intended slots are free. All steps use the existing native engine.
        let mut commands=shrink;
        if lane.iter().zip(&expected).any(|(c,(_,start,_))|(c.start-*start).abs()>EPS){
            commands.push(Command::MoveClips{moves});
        }
        commands.extend(grow);
        self.apply_result(Command::Batch{commands}).map_err(ApiError::failed)?;
        // Native moves and trims can snap or clamp. Fail closed on any
        // mismatch; the outer production checkpoint rolls everything back.
        for (old,(id,start,duration)) in lane.iter().zip(&expected){
            let c=self.clip(id).ok_or_else(||refused("Paced clip disappeared"))?;
            if c.track_id!=track_id|| (c.start-*start).abs()>EPS|| (c.duration-*duration).abs()>EPS
                ||c.media_id!=old.media_id||c.source_start!=old.source_start||c.speed!=old.speed{
                return Err(refused("Native pacing could not honor exact visual boundaries"));
            }
            if c.transition_in!=old.transition_in{
                return Err(refused("Existing transitions would change; pace before applying transitions"));
            }
        }
        for old in &protected {
            if self.clip(&old.id)!=Some(old){
                return Err(refused("Pacing would modify a protected clip, including narration"));
            }
        }
        if self.clip(source_id)!=Some(&source){
            return Err(refused("Narration changed during pacing"));
        }
        // Do not allow a newly introduced non-Canvas clip or a foreign
        // picture on the paced track.
        let protected_ids:std::collections::HashSet<&str>=protected.iter().map(|c|c.id.as_str()).collect();
        for c in &self.timeline().clips{
            if !targets.contains(&c.id)&&!protected_ids.contains(c.id.as_str()) {
                if !matches!(c.kind,model::ClipKind::Image|model::ClipKind::Video|model::ClipKind::Shape|model::ClipKind::Layer)
                    ||!c.extra.get("canvasOwner").and_then(Value::as_str).is_some_and(|id|targets.contains(id))
                    ||self.clip_has_sound(c){
                    return Err(refused("Unexpected clip created during pacing"));
                }
            }
            if c.track_id==track_id&&!targets.contains(&c.id){
                return Err(refused("Unexpected clip on paced picture track"));
            }
        }
        Ok(Reply::Document(serde_json::json!({"productionReport":{
            "requested":changed,"changed":changed,"verifiedClipCount":expected.len(),
            "sourceClipId":source_id,"trackId":track_id,"narrationUnchanged":true,
            "visualStart":source.start,"visualEnd":cursor,"gapCount":0,"overlapCount":0
        }})))
    }

    fn live_native_commands(&mut self, spec:&Value) -> Result<Reply,ApiError> {
        if !self.production_transaction {return Err(refused("Native command groups require a production batch"));}
        if !spec.as_object().is_some_and(|o|o.keys().all(|k|matches!(k.as_str(),"action"|"commands"))) {
            return Err(invalid("Unknown native command group field"));
        }
        let ids=concat_mcp::production::native_command_targets(&spec["commands"])?;
        let mut destinations=std::collections::BTreeMap::<String,(String,f64)>::new();
        let mut commands=Vec::new();
        {
            let timeline=self.timeline();
            let editable=timeline.tracks.iter().filter(|t|t.visible&&!self.locked(&t.id)).map(|t|t.id.as_str()).collect::<std::collections::HashSet<_>>();
            resolve_native_targets(timeline,&self.selection,&editable,&json!({"clipIds":ids}))?;
            for raw in spec["commands"].as_array().ok_or_else(||invalid("Expected native commands"))? {
                if raw["op"]=="moveClips" {
                    for movement in raw["moves"].as_array().ok_or_else(||invalid("Expected moves"))? {
                        let id=movement["clipId"].as_str().ok_or_else(||invalid("Missing clip ID"))?;
                        let track=movement["trackId"].as_str().ok_or_else(||invalid("Missing destination track"))?;
                        let start=movement["start"].as_f64().filter(|n|n.is_finite()&&*n>=0.0).ok_or_else(||invalid("Invalid destination time"))?;
                        if !editable.contains(track) {return Err(refused("Destination track is hidden or locked"));}
                        if destinations.insert(id.to_owned(),(track.to_owned(),start)).is_some() {
                            return Err(invalid("Use one move destination per clip in a command group"));
                        }
                    }
                }
                let command:Command=serde_json::from_value(raw.clone()).map_err(|e|invalid(&format!("Invalid native command: {e}")))?;
                if !matches!(&command,Command::SetClipKey{..}|Command::ClearClipKey{..}|Command::MoveClips{..}|Command::TrimClip{ripple:false,..}) {
                    return Err(invalid("Unsupported native command"));
                }
                commands.push(command);
            }
        }
        let before=serde_json::to_value(self.project()).map_err(|e|ApiError::failed(e.to_string()))?;
        let view=self.apply_result(Command::Batch{commands}).map_err(ApiError::failed)?;
        // The legacy mover can snap to a nearby gap. Refuse a silent
        // relocation; the outer transaction restores every staged edit.
        for (id,(track,start)) in &destinations {
            let clip=self.clip(id).ok_or_else(||refused("Moved clip disappeared"))?;
            if clip.track_id!=*track || (clip.start-*start).abs()>0.000_001 {
                return Err(refused("Requested exact move was not accepted; split the plan or choose an available gap"));
            }
        }
        let result=serde_json::to_value(view).map_err(|e|ApiError::failed(e.to_string()))?;
        reported_view(&before,result,&ids,true)
    }

    /// A bounded transaction of the native scoped visual tools. The GUI
    /// event loop owns the session for the entire call; no intermediate
    /// save, preview, or history step is published.
    fn live_batch(&mut self, spec: &Value) -> Result<Reply, ApiError> {
        let fields = spec.as_object().ok_or_else(|| invalid("Expected batch object"))?;
        if fields.keys().any(|k| !matches!(k.as_str(), "action" | "operations" | "expectedRevision" | "requireAll" | "dryRun" | "includeCandidate" | "expectedCandidateRevision" | "requireGpuPreflight")) {
            return Err(invalid("Unknown batch field"));
        }
        let operations = spec["operations"].as_array().filter(|ops| (1..=concat_mcp::production::MAX_BATCH_OPERATIONS).contains(&ops.len()))
            .ok_or_else(|| invalid("Supply 1 to 128 scoped operations"))?;
        let require_all = match spec.get("requireAll") {
            None => false,
            Some(v) => v.as_bool().ok_or_else(|| invalid("requireAll must be boolean"))?,
        };
        let dry_run = match spec.get("dryRun") {
            None => false,
            Some(v) => v.as_bool().ok_or_else(|| invalid("dryRun must be boolean"))?,
        };
        let include_candidate = match spec.get("includeCandidate") {
            None => false,
            Some(v) => v.as_bool().ok_or_else(|| invalid("includeCandidate must be boolean"))?,
        };
        if include_candidate && !dry_run { return Err(invalid("Candidate manifests require dryRun")); }
        let expected_candidate = match spec.get("expectedCandidateRevision") {
            None => None,
            Some(v) => Some(v.as_str().ok_or_else(|| invalid("expectedCandidateRevision must be a string"))?),
        };
        let require_gpu=match spec.get("requireGpuPreflight") {
            None=>false,
            Some(v)=>v.as_bool().ok_or_else(||invalid("requireGpuPreflight must be boolean"))?,
        };
        if require_gpu && !dry_run && (expected_candidate.is_none() || spec["expectedRevision"].as_str().is_none()) {
            return Err(refused("GPU-gated commit requires the original and dry-run candidate revisions"));
        }
        let candidate_bound = dry_run || expected_candidate.is_some() || require_gpu;
        let mut native_work=0usize;
        for op in operations {
            if op["action"]=="visual_pacing" {
                concat_mcp::production::validate_pacing(op)?;
                native_work=native_work.saturating_add(op["spans"].as_array().map_or(0,Vec::len).saturating_mul(3));
            }
            if matches!(op["action"].as_str(),Some("text_add"|"text_edit"|"text_remove")) {
                concat_mcp::production::validate_text_operation(op)?;
                let targets=op["clipIds"].as_array().map_or(1,Vec::len);
                let keys=op["keys"].as_array().map_or(0,Vec::len);
                native_work=native_work.saturating_add(targets.saturating_mul(keys+2));
            }
            if op["action"]=="native_commands" {
                concat_mcp::production::native_command_targets(&op["commands"])?;
                for command in op["commands"].as_array().ok_or_else(||invalid("Expected native commands"))? {
                    native_work=native_work.saturating_add(command["moves"].as_array().map_or(1,Vec::len));
                }
            }
            if native_work>concat_mcp::production::MAX_BATCH_NATIVE_COMMANDS {
                return Err(invalid("Native command workload exceeds 2048; split the plan"));
            }
            if candidate_bound && !candidate_replay_mode(op) {
                return Err(invalid("Candidate-bound batches require explicit deterministic preset modes"));
            }
            if !matches!(op["action"].as_str(), Some("bulk_animation" | "bulk_transition" | "bulk_effects" | "bulk_canvas" | "bulk_adjustment" | "native_commands" | "bulk_color" | "text_add" | "text_edit" | "text_remove" | "visual_pacing"))
                || op.get("expectedRevision").is_some() {
                return Err(invalid("Only supported scoped operations are allowed; put expectedRevision on the batch"));
            }
        }
        if self.production_transaction { return Err(refused("Nested production transaction")); }
        let before = serde_json::to_value(self.project()).map_err(|e| ApiError::failed(e.to_string()))?;
        if let Some(expected) = spec.get("expectedRevision") {
            if expected.as_str().ok_or_else(|| invalid("expectedRevision must be a string"))? != concat_mcp::production::revision(&before) {
                return Err(refused("Project revision changed; inspect and plan again"));
            }
        }
        let checkpoint = self.session.as_ref().ok_or_else(|| refused("Project closed"))?.transaction_checkpoint();
        let revision = self.revision;
        let selection = self.selection.clone();
        let transition_selection = self.transition_selected.clone();
        let duration = self.transition_draft_duration;
        let last_commit = self.last_commit.clone();
        let toast = (self.toast.token, self.toast.message.clone(), self.toast.failed);
        let motion = self.bulk_motion.clone();
        let effects = self.bulk_effects.clone();
        let transitions = self.bulk_transitions.clone();
        self.production_transaction = true;
        let staged = (|| -> Result<(Vec<Value>, String, Option<Value>, Option<Value>), ApiError> {
            let mut reports = Vec::with_capacity(operations.len());
            for (index, operation) in operations.iter().enumerate() {
                let reply = if operation["action"]=="native_commands" {
                    self.live_native_commands(operation)
                } else if operation["action"]=="visual_pacing" {
                    self.live_visual_pacing(operation)
                } else if operation["action"]=="bulk_color" {
                    self.live_color_operation(operation)
                } else if matches!(operation["action"].as_str(),Some("text_add"|"text_edit"|"text_remove")) {
                    self.live_text_operation(operation)
                } else {
                    self.live_production_operation(operation.clone(), candidate_bound)
                }.map_err(|e| refused(&format!("Batch operation {} refused: {}", index + 1, e.message)))?;
                let Reply::Document(view) = reply else { return Err(invalid("Missing bulk operation report")); };
                let report = &view["productionReport"];
                let changed = report["changed"].as_u64().unwrap_or(0);
                let requested = report["requested"].as_u64().unwrap_or(0);
                if changed == 0 || (require_all && changed != requested) {
                    return Err(refused(&format!("Batch operation {} did not change the required targets", index + 1)));
                }
                reports.push(serde_json::json!({"action":operation["action"],"report":report}));
            }
            let candidate = serde_json::to_value(self.project()).map_err(|e| ApiError::failed(e.to_string()))?;
            if candidate == before { return Err(refused("Batch made no net change")); }
            let candidate_revision = concat_mcp::production::revision(&candidate);
            if expected_candidate.is_some_and(|expected| expected != candidate_revision.as_str()) {
                return Err(refused("Staged candidate changed; dry-run and validate again"));
            }
            if include_candidate && serde_json::to_vec(&candidate).map_err(|e| ApiError::failed(e.to_string()))?.len() > 8 * 1024 * 1024 {
                return Err(refused("Candidate manifest exceeds the 8 MiB response limit"));
            }
            // Validate once on commit, before publishing the checkpoint.
            // Dry-run is fast and returns the candidate revision for replay.
            let gpu_receipt=if require_gpu && !dry_run {
                Some(gpu_preflight::validate(&candidate).map_err(|error|refused(&error))?)
            }else{None};
            Ok((reports,candidate_revision,include_candidate.then_some(candidate),gpu_receipt))
        })();
        self.production_transaction = false;
        // No asynchronous callbacks run between staging and this point.
        let committed = self.session.as_mut().expect("live bulk retains the session")
            .finish_transaction(checkpoint, staged.is_ok() && !dry_run);
        self.revision = revision;
        self.transition_draft_duration = duration;
        if !committed {
            self.selection = selection;
            self.transition_selected = transition_selection;
            self.last_commit = last_commit;
            self.toast.token = toast.0;
            self.toast.message = toast.1;
            self.toast.failed = toast.2;
            self.bulk_motion = motion;
            self.bulk_effects = effects;
            self.bulk_transitions = transitions;
            if dry_run {
                return match staged {
                    Ok((reports,candidate_revision,candidate,_)) => {
                        let view = self.session.as_ref().expect("live bulk retains the session").view();
                        let mut result = serde_json::to_value(view).map_err(|e| ApiError::failed(e.to_string()))?;
                        result["batchReport"] = json!({"operationCount":reports.len(),"operations":reports,
                            "dryRun":true,"committed":false,"singleUndo":false,"autosaveScheduled":false,
                            "gpuVerified":false,"gpuPreflightRequired":require_gpu,"candidateRevision":candidate_revision,"note":"Native staged changes rolled back. GPU gate runs on commit; no rendering was performed."});
                        if let Some(candidate) = candidate { result["batchReport"]["candidateManifest"] = candidate; }
                        compact_reply(&result)
                    }
                    Err(e) => Err(refused(&format!("Dry run rolled back: {}", e.message))),
                };
            }
            return Err(match staged {
                Err(e) => refused(&format!("Batch rolled back: {}", e.message)),
                Ok(_) => refused("Batch made no net change; rolled back"),
            });
        }
        self.after_change();
        self.notify("Production batch committed as one undo step.", false);
        let (reports,candidate_revision,_,gpu_receipt) = staged.expect("committed only on success");
        let view = self.session.as_ref().expect("live bulk retains the session").view();
        let mut result = serde_json::to_value(view).map_err(|e| ApiError::failed(e.to_string()))?;
        result["batchReport"] = serde_json::json!({"operationCount":reports.len(),"operations":reports,"singleUndo":true,"autosaveScheduled":true,"candidateRevision":candidate_revision,"gpuVerified":false,"gpuPreflightRequired":require_gpu});
        if let Some(receipt)=gpu_receipt {result["batchReport"]["gpuPreflight"]=receipt;}
        compact_reply(&result)
    }

    pub(super) fn live_production(&mut self, spec: Value) -> Result<Reply, ApiError> {
        if spec["action"].as_str() == Some("batch_edit") {
            return self.live_batch(&spec);
        }
        self.live_production_operation(spec, false)
    }

    fn live_production_operation(&mut self, spec: Value, candidate_bound: bool) -> Result<Reply, ApiError> {
        let fields = spec.as_object().ok_or_else(|| invalid("Expected an operation object"))?;
        let action = spec["action"].as_str().ok_or_else(|| invalid("Missing action"))?;
        if action=="narration_import" {
            if fields.keys().any(|k|!matches!(k.as_str(),"action"|"sourceClipId"|"confirmImport"|"filename")) {
                return Err(invalid("Unknown narration import field"));
            }
            if spec["confirmImport"].as_bool()!=Some(true){return Err(refused("Explicit local transcript import approval required"));}
            let source=spec["sourceClipId"].as_str().filter(|id|!id.is_empty()&&id.len()<=128).ok_or_else(||invalid("Specify sourceClipId"))?;
            let filename=match spec.get("filename"){Some(v)=>Some(v.as_str().ok_or_else(||invalid("Invalid filename"))?),None=>None};
            let mut pane=std::mem::take(&mut self.captions);
            let result=pane.narration_import(self,source,filename);
            self.captions=pane;
            return result.map(Reply::Document).map_err(ApiError::failed);
        }
        if action=="narration_export" {
            if fields.keys().any(|k|!matches!(k.as_str(),"action"|"sourceClipId"|"confirmExport")) {
                return Err(invalid("Unknown narration export field"));
            }
            if spec["confirmExport"].as_bool()!=Some(true){return Err(refused("Explicit local transcript export approval required"));}
            let source=spec["sourceClipId"].as_str().filter(|id|!id.is_empty()&&id.len()<=128).ok_or_else(||invalid("Specify sourceClipId"))?;
            return self.captions.narration_export(self,source).map(Reply::Document).map_err(ApiError::failed);
        }
        if matches!(action,"narration_transcribe"|"narration_cancel") {
            let allowed:&[&str]=if action=="narration_transcribe" {&["action","sourceClipId","confirmUpload","applyCaptions","expectedRevision"]} else {&["action"]};
            if fields.keys().any(|k|!allowed.contains(&k.as_str())){return Err(invalid("Unknown narration operation field"));}
            if action=="narration_cancel" {
                if !self.captions.groq_running {return Err(refused("No active Groq narration job"));}
                self.captions.cancel_groq(&self.host.transcriber);
                return Ok(Reply::Document(self.captions.narration_status(self)));
            }
            if spec["confirmUpload"].as_bool()!=Some(true){return Err(refused("Explicit Groq audio upload approval is required"));}
            if let Some(expected)=spec.get("expectedRevision"){
                let before=serde_json::to_value(self.project()).map_err(|e|ApiError::failed(e.to_string()))?;
                if expected.as_str()!=Some(concat_mcp::production::revision(&before).as_str()){return Err(refused("Project revision changed; inspect again"));}
            }
            let source=spec["sourceClipId"].as_str().filter(|id|!id.is_empty()&&id.len()<=128).ok_or_else(||invalid("Specify the exact narration sourceClipId"))?;
            let apply=match spec.get("applyCaptions"){Some(v)=>v.as_bool().ok_or_else(||invalid("Invalid applyCaptions"))?,None=>false};
            let mut pane=std::mem::take(&mut self.captions);
            let result=pane.start_groq(self,Some(source.to_owned()),apply);
            self.captions=pane;
            result.map_err(ApiError::failed)?;
            return Ok(Reply::Document(self.captions.narration_status(self)));
        }
        let allowed: &[&str] = match action {
            "bulk_animation" => &["action", "clipIds", "target", "mode", "presetIndex", "settings"],
            "bulk_transition" => &["action", "clipIds", "target", "mode", "presetId", "duration"],
            "bulk_effects" => &["action", "clipIds", "target", "mode", "presetId", "settings"],
            "bulk_canvas" => &["action", "clipIds", "target", "mode", "presetNumber", "settings"],
            "bulk_adjustment" => &["action", "clipIds", "target", "mode", "settings"],
            "caption_configure" => &["action", "presetId"],
            "c_builder_plan" => &["action", "profile"],
            _ => return Err(invalid("Unknown production action")),
        };
        if fields.keys().any(|key| key != "expectedRevision" && !allowed.contains(&key.as_str())) { return Err(invalid("Unknown operation field")); }
        let before = serde_json::to_value(self.project()).map_err(|e| ApiError::failed(e.to_string()))?;
        if let Some(expected) = spec.get("expectedRevision") {
            let expected = expected.as_str().ok_or_else(|| invalid("expectedRevision must be a string"))?;
            if expected != concat_mcp::production::revision(&before) { return Err(refused("Project revision changed; inspect and plan again")); }
        }
        let mut report_targets = Vec::new();
        if action == "c_builder_plan" {
            let profile = spec.get("profile").filter(|v| v.is_object()).ok_or_else(|| invalid("Supply the complete native planning profile"))?.clone();
            let view = self.apply_result(Command::SetPlanningProfile { profile }).map_err(ApiError::failed)?;
            let result = serde_json::to_value(view).map_err(|e| ApiError::failed(e.to_string()))?;
            return compact_reply(&result);
        }
        if action == "caption_configure" {
            let preset = spec["presetId"].as_str().filter(|p| p.starts_with("cuda-caption.")).ok_or_else(|| invalid("Supply a CUDA caption preset ID"))?;
            let selection = std::mem::take(&mut self.selection);
            self.apply_caption_preset(preset, true);
            let surviving = self.timeline().clips.iter().map(|clip| clip.id.as_str()).collect::<std::collections::HashSet<_>>();
            let restored = selection.into_iter().filter(|id| surviving.contains(id.as_str())).collect();
            self.selection = restored;
        } else {
            let targets = {
                let timeline = self.timeline();
                let editable = timeline.tracks.iter().filter(|t| t.visible && !self.locked(&t.id))
                    .map(|t| t.id.as_str()).collect::<std::collections::HashSet<_>>();
                resolve_native_targets(timeline, &self.selection, &editable, &spec)?
            };
            report_targets = targets.clone();
            let mode = spec["mode"].as_str().ok_or_else(|| invalid("Missing mode"))?;
            validate_mode_fields(action, mode, &spec)?;
            let index = spec["presetIndex"].as_i64().and_then(|n| i32::try_from(n).ok());
            let number = spec["presetNumber"].as_u64().and_then(|n| u32::try_from(n).ok());
            let preset = spec["presetId"].as_str();
            let duration = match spec.get("duration") {
                None => 0.9,
                Some(v) => v.as_f64().ok_or_else(|| invalid("Duration must be a number"))?,
            };
            match action {
                "bulk_animation" if matches!(mode, "random" | "favorites" | "remove") => {},
                "bulk_animation" if mode == "apply" && index.is_some_and(|i| matches!(i, 0..=58)) => {},
                "bulk_animation" if matches!(mode, "canvas_random" | "canvas_favorites") && index.is_none() => {},
                "bulk_transition" if mode == "remove" => {},
                "bulk_transition" if matches!(mode, "random" | "favorites") && (0.1..=10.0).contains(&duration) => {},
                "bulk_transition" if mode == "apply" && preset.is_some_and(|id| !id.is_empty()) && (0.1..=10.0).contains(&duration) => {},
                "bulk_effects" if matches!(mode, "random" | "remove" | "remove_particles") && preset.is_none() => {},
                "bulk_effects" if mode == "particle" && preset.and_then(super::particle_bulk::particle_preset_index).is_some() => {},
                "bulk_effects" if matches!(mode, "apply" | "remove_preset") && preset.is_some_and(|id| !id.is_empty()) => {},
                "bulk_canvas" if mode == "remove" && spec.get("settings").is_none() => {},
                "bulk_adjustment" if matches!(mode, "set" | "canvas" | "fit" | "fill") => {},
                "bulk_canvas" if mode == "apply" && number.is_some_and(|n| concat_project::canvas_preset::ACTIVE_PRESETS.contains(&n)) => {},
                _ => return Err(invalid("Unsupported mode or preset")),
            }
            // Validate all overrides before changing GUI selection or project state.
            let configured_animation = if let Some(overrides) = spec.get("settings").filter(|_| action == "bulk_animation") {
                if action != "bulk_animation" || !matches!(mode, "apply" | "random" | "favorites" | "canvas_random") {
                    return Err(invalid("settings supported for apply, random, favorites or canvas_random"));
                }
                let canvas = mode == "canvas_random" || (mode == "apply" && index.and_then(super::bulk_presets::canvas_preset_index).is_some());
                let defaults = if mode == "apply" { self.animation_settings(index.expect("validated animation index")) }
                    else { concat_project::animation_settings::Settings::default() };
                Some(animation_override(defaults, overrides, canvas)?)
            } else { None };
            let adjustment = if action == "bulk_adjustment" {
                match mode {
                    "set" | "canvas" => {
                        let settings = spec.get("settings").and_then(Value::as_object).filter(|o| !o.is_empty() && o.values().all(|v| !v.is_null()))
                            .ok_or_else(|| invalid("Supply nonempty adjustment settings without null values"))?;
                        let parsed: super::bulk_presets::ScopedAdjustment = serde_json::from_value(Value::Object(settings.clone()))
                            .map_err(|e| invalid(&format!("Invalid adjustment: {e}")))?;
                        if !parsed.valid(mode == "canvas") { return Err(invalid("Adjustment fields incompatible or out of range")); }
                        Some(parsed)
                    },
                    _ if spec.get("settings").is_none() => None,
                    _ => return Err(invalid("Fit/Fill do not accept settings")),
                }
            } else { None };
            if action == "bulk_effects" && matches!(mode, "apply" | "particle" | "remove_preset") {
                let id = preset.expect("validated effect ID");
                let remove = mode == "remove_preset";
                // Removing an existing obsolete effect is safe; applying requires a supported package.
                let overrides = if remove {std::collections::BTreeMap::new()} else {effect_overrides(id,spec.get("settings"))?};
                let base = if remove {AppliedFilter::new(id)} else {self.effect_application(id)};
                if !remove {
                    let mut candidate = base.clone();
                    candidate.params.extend(overrides.clone());
                    if !concat_project::particle_validation::valid(&candidate) {return Err(invalid("Particle parameters violate native worker constraints"));}
                }
                let targets: std::collections::HashSet<_> = targets.iter().map(String::as_str).collect();
                let seed = if candidate_bound { candidate_effect_seed(&before, &spec) }
                    else { crate::c_builder::random_seed() };
                let commands: Vec<_> = self.timeline().clips.iter()
                    .filter(|c| targets.contains(c.id.as_str()))
                    .filter_map(|c| {
                        let draw = c.id.bytes().fold(seed, |s,b| s.wrapping_mul(0x100000001b3)^u64::from(b));
                        effect_chain_edit(&c.video_effects,&base,&overrides,remove,draw)
                            .map(|effects|Command::UpdateClip {clip_id:c.id.clone(),patch:ClipPatch {video_effects:Some(effects),..Default::default()}})
                    }).collect();
                if commands.is_empty() {return Err(refused("No eligible effect changes; existing values or authored parameter keys protected"));}
                let view = self.apply_result(Command::Batch {commands}).map_err(ApiError::failed)?;
                let result = serde_json::to_value(view).map_err(|e| ApiError::failed(e.to_string()))?;
                if before == result["project"] {return Err(refused("No effect project change"));}
                return reported_view(&before,result,&report_targets,self.production_transaction);
            }
            if action == "bulk_canvas" && mode == "apply" {
                let config = canvas_override(number.unwrap_or_default(), spec.get("settings"))?;
                let locked_tracks = self.timeline().tracks.iter().filter(|t| self.locked(&t.id)).map(|t| t.id.clone()).collect();
                let view = self.apply_result(Command::ApplyCanvasPreset { config, targets, locked_tracks }).map_err(ApiError::failed)?;
                let result = serde_json::to_value(view).map_err(|e| ApiError::failed(e.to_string()))?;
                if before == result["project"] {
                    return Err(refused("No Canvas project change; inspect eligibility and existing settings"));
                }
                return reported_view(&before, result, &report_targets, self.production_transaction);
            }
            let selection = std::mem::replace(&mut self.selection, targets);
            let transition_selection = self.transition_selected.take();
            let old_duration = self.transition_draft_duration;
            match (action, mode) {
                ("bulk_animation", "remove") => self.clear_generated_motion_bulk(true, true, true),
                ("bulk_animation", "apply") => {
                    let index = index.expect("validated animation index");
                    if let Some(canvas_index) = super::bulk_presets::canvas_preset_index(index) {
                        let settings = configured_animation.clone().unwrap_or_else(|| self.animation_settings(index));
                        self.apply_canvas_motion_controls(canvas_index, 0, true, true, true, settings.canvas, settings.corners);
                    } else if let Some(settings) = configured_animation.as_ref() {
                        self.apply_physics_controls(index, 0, true, true, true, settings.physics, settings.canvas.auto_fit);
                    } else {
                        self.apply_bulk_gpu_motion_with_preset(0, index, true, true, true);
                    }
                },
                ("bulk_animation", "canvas_random") => {
                    let settings = configured_animation.clone().unwrap_or_default();
                    self.apply_canvas_motion_controls(0, 2, true, true, true, settings.canvas, settings.corners);
                },
                ("bulk_animation", "canvas_favorites") => {
                    let pool = (9..=29).chain(45..=58).collect();
                    self.apply_animation_favourites(pool, true, true, true);
                },
                ("bulk_animation", "random") | ("bulk_animation", "favorites") => {
                    let favorites = mode == "favorites";
                    if let Some(settings) = configured_animation.as_ref() {
                        self.apply_physics_controls(0, if favorites { 3 } else { 2 }, true, true, true, settings.physics, settings.canvas.auto_fit);
                    } else {
                        self.apply_bulk_gpu_motion_with_preset(if favorites { 2 } else { 1 }, 0, true, true, true);
                    }
                },
                ("bulk_transition", "remove") => self.clear_transitions_scoped(true, true, true),
                ("bulk_transition", "apply") => { self.transition_draft_duration = duration; self.apply_transition_scoped(preset.unwrap_or_default(), true, true, true); },
                ("bulk_transition", "random") => { if spec.get("duration").is_some() { self.transition_draft_duration = duration; } self.apply_random_gpu_transitions(true, true, true, false); },
                ("bulk_transition", "favorites") => { if spec.get("duration").is_some() { self.transition_draft_duration = duration; } self.apply_random_gpu_transitions(true, true, true, true); },
                ("bulk_effects", "random") => self.apply_random_gpu_effects_scoped(true, true, true),
                ("bulk_effects", "remove") => self.clear_visual_effects_scoped(true, true, true),
                ("bulk_effects", "remove_particles") => self.clear_particles_selected(),
                ("bulk_canvas", "remove") => self.clear_canvas_presets(true, true, true),
                ("bulk_adjustment", "set" | "canvas") => self.apply_scoped_adjustment(adjustment.as_ref().expect("validated adjustment"), mode == "canvas"),
                ("bulk_adjustment", "fit" | "fill") => self.apply_bulk_gpu_transform(if mode == "fit" {4} else {5}, true, true, true, 1.0, 0.0, 0.0, 0.0),
                _ => unreachable!("validated operation"),
            }
            self.transition_draft_duration = old_duration;
            let surviving = self.timeline().clips.iter().map(|clip| clip.id.as_str()).collect::<std::collections::HashSet<_>>();
            let restored = selection.into_iter().filter(|id| surviving.contains(id.as_str())).collect();
            self.selection = restored;
            self.transition_selected = transition_selection.filter(|id| self.clip(id).is_some_and(|c| c.transition_in.is_some()));
        }
        let session = self.session.as_ref().ok_or_else(|| refused("Project closed"))?;
        let result = serde_json::to_value(session.view()).map_err(|e| ApiError::failed(e.to_string()))?;
        if before == result["project"] {
            return Err(refused("No project change; check native eligibility, existing settings or Concat notification"));
        }
        if report_targets.is_empty() {
            compact_reply(&result)
        } else {
            reported_view(&before, result, &report_targets, self.production_transaction)
        }
    }
}

#[cfg(test)]
mod production_report_tests {
    use super::*;
    #[test]
    fn candidate_bound_particle_seed_is_repeatable_and_random_modes_are_refused() {
        let before = serde_json::json!({"timelines":[]});
        let op = serde_json::json!({"action":"bulk_effects","mode":"particle","presetId":"concat.particles-rain","clipIds":["a"]});
        let seed = candidate_effect_seed(&before,&op);
        assert_eq!(seed,candidate_effect_seed(&before,&op));
        assert!(candidate_replay_mode(&op));
        let rain=AppliedFilter::new("concat.particles-rain");
        let one=effect_chain_edit(&[],&rain,&Default::default(),false,seed).unwrap();
        let two=effect_chain_edit(&[],&rain,&Default::default(),false,candidate_effect_seed(&before,&op)).unwrap();
        assert_eq!(one,two);
        for mode in ["random","favorites","canvas_random","canvas_favorites"] {
            assert!(!candidate_replay_mode(&serde_json::json!({"mode":mode})));
        }
    }

    #[test]
    fn effect_chain_edits_preserve_other_effects_and_authored_keys() {
        let contrast=AppliedFilter::new("concat.contrast");
        let mut exposure=AppliedFilter::new("concat.exposure");
        exposure.params.insert("stops".into(),0.5);
        let chain=vec![contrast.clone(),exposure.clone()];
        let overrides=std::collections::BTreeMap::from([("stops".into(),1.0)]);
        let changed=effect_chain_edit(&chain,&exposure,&overrides,false,0).unwrap();
        assert_eq!(changed[0],contrast);
        assert_eq!(changed[1].params["stops"],1.0);
        assert_eq!(effect_chain_edit(&changed,&exposure,&Default::default(),true,0).unwrap(),vec![contrast.clone()]);
        exposure.keys.insert("stops".into(),vec![model::ParamKey{at:0.0,value:0.5,ease:model::KeyEase::LINEAR}]);
        let keyed=vec![contrast,exposure.clone()];
        assert!(effect_chain_edit(&keyed,&exposure,&overrides,false,0).is_none());
        assert!(effect_chain_edit(&keyed,&exposure,&Default::default(),true,0).is_none());
        let snow=AppliedFilter::new("concat.particles-snow");
        let rain=AppliedFilter::new("concat.particles-rain");
        let updated=effect_chain_edit(&[snow],&rain,&Default::default(),false,42).unwrap();
        assert_eq!(updated.len(),1);
        assert_eq!(updated[0].id,"concat.particles-rain");
        assert_eq!(updated[0].params["seed"],42.0);
    }
    #[test]
    fn catalogue_search_and_pagination_are_bounded() {
        let entries = vec![serde_json::json!({"id":"motion.push-in","name":"Push In"}),
            serde_json::json!({"id":"motion.push-out","name":"Push Out"}),serde_json::json!({"id":"motion.fade","name":"Fade"})];
        let page = catalogue_page(entries.clone(),&serde_json::json!({"family":"animation","query":"PUSH","limit":1})).unwrap();
        assert_eq!(page["total"],2);
        assert_eq!(page["entries"][0]["id"],"motion.push-in");
        assert_eq!(page["nextOffset"],1);
        let page = catalogue_page(entries.clone(),&serde_json::json!({"family":"animation","query":"push","offset":1,"limit":1})).unwrap();
        assert_eq!(page["entries"][0]["id"],"motion.push-out");
        assert!(page["nextOffset"].is_null());
        assert!(catalogue_page(entries,&serde_json::json!({"limit":101})).is_err());
    }
    #[test]
    fn native_scope_matches_timeline_order_and_protects_nonoriginals() {
        let mut timeline = model::Project::new().active().clone();
        for (id, track, kind, start) in [
            ("b", "T1", model::ClipKind::Video, 4.0),
            ("a", "T1", model::ClipKind::Image, 0.0),
            ("g", "T1", model::ClipKind::Image, 1.0),
            ("hidden", "T2", model::ClipKind::Image, 0.0),
            ("audio", "T1", model::ClipKind::Audio, 0.0),
        ] {
            let mut clip = model::Clip::blank(id.to_owned(), track, kind, id, start, 2.0);
            if id == "g" { clip.extra.insert("canvasOwner".into(), serde_json::json!("a")); }
            timeline.clips.push(std::sync::Arc::new(clip));
        }
        let editable = ["T1"].into_iter().collect();
        let selection = vec!["b".to_owned(), "g".to_owned()];
        let get = |spec| resolve_native_targets(&timeline, &selection, &editable, &spec);
        assert_eq!(get(serde_json::json!({"target":{"kind":"both"}})).unwrap(), vec!["a","b"]);
        assert_eq!(get(serde_json::json!({"target":{"selectedOnly":true}})).unwrap(), vec!["b"]);
        assert_eq!(get(serde_json::json!({"target":{"kind":"both","start":2,"end":5}})).unwrap(), vec!["b"]);
        assert_eq!(get(serde_json::json!({"clipIds":["b","a"]})).unwrap(), vec!["b","a"]);
        for spec in [serde_json::json!({"clipIds":["g"]}),serde_json::json!({"clipIds":["hidden"]}),
            serde_json::json!({"clipIds":["a","a"]}),serde_json::json!({"target":{"selectedOnly":false}})] {
            assert!(get(spec).is_err());
        }
    }

    #[test]
    fn incompatible_mode_fields_fail_closed() {
        for (action, mode, spec) in [
            ("bulk_animation", "random", serde_json::json!({"presetIndex":9})),
            ("bulk_animation", "remove", serde_json::json!({"settings":{"strength":1.0}})),
            ("bulk_transition", "favorites", serde_json::json!({"presetId":"cross-fade"})),
            ("bulk_transition", "remove", serde_json::json!({"duration":0.9})),
            ("bulk_effects", "random", serde_json::json!({"presetId":null})),
            ("bulk_canvas", "remove", serde_json::json!({"presetNumber":1})),
            ("bulk_adjustment", "fit", serde_json::json!({"settings":{"scale":2}})),
        ] {
            assert!(validate_mode_fields(action, mode, &spec).is_err());
        }
        assert!(validate_mode_fields("bulk_transition","random",&serde_json::json!({"duration":1.2})).is_ok());
        assert!(validate_mode_fields("bulk_canvas","apply",&serde_json::json!({"presetNumber":1,"settings":{"radius":0.02}})).is_ok());
    }

    #[test]
    fn advanced_settings_preserve_unset_values_and_reject_wrong_family() {
        let defaults = concat_project::animation_settings::Settings::default();
        let basic = animation_override(defaults.clone(), &serde_json::json!({"strength":1.5,"duration":0.4,"auto_fit":false}), false).unwrap();
        assert_eq!(basic.physics.duration, 0.4);
        assert_eq!(basic.physics.speed, defaults.physics.speed);
        assert!(!basic.canvas.auto_fit);
        let canvas = animation_override(defaults.clone(), &serde_json::json!({"duration_seconds":4.0,"auto_fit":false,"corners":0.1,"start_anchor":[-0.3,0.3]}), true).unwrap();
        assert_eq!(canvas.canvas.duration_seconds, 4.0);
        assert_eq!(canvas.corners, 0.1);
        assert_eq!(canvas.canvas.start_anchor, Some([-0.3,0.3]));
        for (overrides, family) in [
            (serde_json::json!({"duration":4.0}), false),
            (serde_json::json!({"duration":0.5}), true),
            (serde_json::json!({"corners":0.5}), true),
            (serde_json::json!({"auto_fit":"false"}), false),
            (serde_json::json!({"unknown":1}), true),
        ] { assert!(animation_override(defaults.clone(), &overrides, family).is_err()); }
    }

    #[test]
    fn custom_canvas_settings_are_scoped_and_validated() {
        use concat_project::canvas_preset::{Config, ACTIVE_PRESETS};
        let number = ACTIVE_PRESETS[0];
        let base = Config::editor_default(number).unwrap();
        let custom = canvas_override(number, Some(&serde_json::json!({"background":"color","backgroundColor":"#123456","radius":0.02,"borderWidth":0.01}))).unwrap();
        assert_eq!(custom.background_color, "#123456");
        assert_eq!(custom.radius, 0.02);
        assert_eq!(custom.foreground, base.foreground);
        assert_eq!(Config::editor_default(number).unwrap(), base);
        for settings in [
            serde_json::json!({"radius":0.9}),
            serde_json::json!({"foreground":{"width":2.0}}),
            serde_json::json!({"backgroundColor":"bad"}),
            serde_json::json!({"preset":20}),
            serde_json::json!({"adaptivePalette":["#000000","#ffffff"]}),
            serde_json::json!({"pictureSize":200}),
            serde_json::json!({"pictureSize":90,"foreground":{"x":0.1}}),
            serde_json::json!({"bleedEdge":"left"}),
            serde_json::json!({"background":"adaptive"}),
        ] { assert!(canvas_override(number, Some(&settings)).is_err()); }
    }

    #[test]
    fn counts_companion_changes_without_counting_reordering() {
        let before = serde_json::json!({"activeTimelineId":"t","timelines":[{"id":"t","clips":[{"id":"a"},{"id":"b"},{"id":"g","canvasOwner":"a","duration":2}]}]});
        let after = serde_json::json!({"activeTimelineId":"t","timelines":[{"id":"t","clips":[{"id":"b"},{"id":"g","canvasOwner":"a","duration":3},{"id":"a"}]}]});
        let report = production_report(&before, &after, &["a".into(), "b".into()]);
        assert_eq!(report["requested"], 2);
        assert_eq!(report["changed"], 1);
        assert_eq!(report["unchanged"], 1);
        assert_eq!(report["unchangedSample"], serde_json::json!(["b"]));
    }
}
