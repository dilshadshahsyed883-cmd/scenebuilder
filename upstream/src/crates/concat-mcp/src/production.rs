// SPDX-License-Identifier: AGPL-3.0-or-later
use concat_api::{ApiError, ErrorCode, Request};
use serde_json::{Value,json};
use std::collections::{BTreeMap,HashSet};
use crate::backend::Backend;

pub fn revision(project: &Value) -> String {
    use std::hash::{Hash, Hasher};
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    project.to_string().hash(&mut hash);
    format!("{:016x}", hash.finish())
}
fn narration_action(name:&str)->bool {matches!(name,"narration_transcribe"|"narration_status"|"narration_read"|"narration_cancel")}
fn read_only(name:&str)->bool{matches!(name,"project_summary"|"clips_select"|"timeline_validate"|"preset_catalogue"|"narration_status"|"narration_read")}
#[path="narration_page.rs"]
mod narration_page;
pub use narration_page::page as narration_page;
fn builder_home_action(name:&str)->bool{matches!(name,"c_builder_status"|"c_builder_execute"|"c_builder_cancel")}
fn project_home_action(name:&str)->bool{matches!(name,"project_home_list"|"project_home_open"|"project_home_create")}
fn shared_builder_action(name:&str)->bool{matches!(name,"c_builder_headless_inspect"|"c_builder_headless_generate")}
pub fn schema(name:&str)->Value{
    if shared_builder_action(name) {
        if name=="c_builder_headless_inspect" {
            return json!({"type":"object","properties":{"story":{"type":"string","description":"Exact MP3/JSON filename stem; omit if only one pair."},"offset":{"type":"integer","minimum":0}},"additionalProperties":false});
        }
        return json!({"type":"object","properties":{"expectedRevision":{"type":"string"},"introSeconds":{"type":"integer","minimum":0},"introVideoIds":{"type":"array","maxItems":100,"items":{"type":"integer","minimum":0}},"confirm":{"type":"boolean","enum":[true]},"profile":{"type":"object","description":"Optional complete native profile; intro fields are replaced by this plan."}},"required":["expectedRevision","introSeconds","introVideoIds","confirm"],"additionalProperties":false});
    }
    if narration_action(name) {
        let mut props=json!({"path":{"type":"string","minLength":1,"maxLength":4096}});
        let mut required=vec!["path"];
        if name=="narration_transcribe" || name=="narration_read" {
            props["sourceClipId"]=json!({"type":"string","minLength":1,"maxLength":128});
            required.push("sourceClipId");
        }
        if name=="narration_transcribe" {
            props["confirmUpload"]=json!({"type":"boolean","enum":[true],"description":"Authorize sending narration audio to Groq if an exact cache is unavailable."});
            props["applyCaptions"]=json!({"type":"boolean","description":"Default false: only prepare narration for analysis; true also inserts editable captions."});
            props["expectedRevision"]=json!({"type":"string"});
            required.push("confirmUpload");
        }
        if name=="narration_read" {
            props["offset"]=json!({"type":"integer","minimum":0,"maximum":20000});
            props["limit"]=json!({"type":"integer","minimum":1,"maximum":100});
            props["includeWords"]=json!({"type":"boolean","description":"Default false: return timed phrases; true includes word intervals."});
        }
        return json!({"type":"object","properties":props,"required":required,"additionalProperties":false});
    }
    if project_home_action(name) {
        let mut props=json!({});
        let mut required=Vec::<&str>::new();
        match name {
            "project_home_list"=>{
                props["offset"]=json!({"type":"integer","minimum":0});
                props["limit"]=json!({"type":"integer","minimum":1,"maximum":100});
            }
            "project_home_open"=>{
                props["path"]=json!({"type":"string","minLength":1,"maxLength":4096});
                props["confirm"]=json!({"type":"boolean","enum":[true]});
                required.extend(["path","confirm"]);
            }
            _=>{
                props["name"]=json!({"type":"string","minLength":1,"maxLength":100});
                props["location"]=json!({"type":"string","minLength":1,"maxLength":4096});
                props["confirm"]=json!({"type":"boolean","enum":[true]});
                props["width"]=json!({"type":"integer","minimum":16,"maximum":8192});
                props["height"]=json!({"type":"integer","minimum":16,"maximum":8192});
                props["fps"]=json!({"type":"integer","minimum":1,"maximum":120});
                required.extend(["name","location","confirm"]);
            }
        }
        return json!({"type":"object","properties":props,"required":required,"additionalProperties":false});
    }
    if builder_home_action(name) {
        let mut props=json!({});
        let mut required=Vec::<&str>::new();
        if name!="c_builder_status" {
            props["expectedRevision"]=json!({"type":"string","description":"builderRevision from c_builder_status."});
            required.push("expectedRevision");
        }
        if name=="c_builder_execute" {
            props["profile"]=json!({"type":"object","description":"Complete native planning profile including keyword selection."});
            props["confirmArchiveUsed"]=json!({"type":"boolean","enum":[true],"description":"Explicitly approve archiving used sources into used/."});
            required.extend(["profile","confirmArchiveUsed"]);
        }
        return json!({"type":"object","properties":props,"required":required,"additionalProperties":false});
    }
    let mut props=json!({"path":{"type":"string"}});
    let mut required=vec!["path"];
    match name{
        "preset_catalogue"=>{props["family"]=json!({"type":"string","enum":["animation","canvas","transition","effect","particle","caption"]});required.push("family");props["query"]=json!({"type":"string","maxLength":128});props["offset"]=json!({"type":"integer","minimum":0});props["limit"]=json!({"type":"integer","minimum":1,"maximum":100});props["includeSettings"]=json!({"type":"boolean"});}
        "clips_select"=>{props["kind"]=json!({"type":"string","enum":["image","video","both"]});props["trackId"]=json!({"type":"string"});props["start"]=json!({"type":"number","minimum":0});props["end"]=json!({"type":"number","minimum":0});props["offset"]=json!({"type":"integer","minimum":0});props["limit"]=json!({"type":"integer","minimum":1,"maximum":1024});props["selectedOnly"]=json!({"type":"boolean"});props["editableOnly"]=json!({"type":"boolean"});}
        "batch_edit"=>{
            let choices:Vec<_>=["bulk_animation","bulk_transition","bulk_effects","bulk_canvas","bulk_adjustment"].into_iter().map(|action|{
                let mut item=schema(action);
                if let Some(fields)=item["properties"].as_object_mut(){fields.remove("path");fields.remove("expectedRevision");fields.insert("action".into(),json!({"type":"string","const":action}));}
                if let Some(required)=item["required"].as_array_mut(){required.retain(|v|v.as_str()!=Some("path"));required.push(json!("action"));}
                item
            }).collect();
            props["operations"]=json!({"type":"array","minItems":1,"maxItems":8,"items":{"oneOf":choices}});
            props["requireAll"]=json!({"type":"boolean","description":"Require every resolved target to change."});
            required.push("operations");
        }
        "caption_configure"=>{props["presetId"]=json!({"type":"string"});required.push("presetId");}
        "c_builder_plan"=>{props["profile"]=json!({"type":"object"});required.push("profile");}
        n if !read_only(n)=>{
            props["clipIds"]=json!({"type":"array","minItems":1,"maxItems":1024,"items":{"type":"string"}});
            props["target"]=json!({"type":"object","properties":{
                "kind":{"type":"string","enum":["image","video","both"]},
                "trackId":{"type":"string"},
                "start":{"type":"number","minimum":0},
                "end":{"type":"number","minimum":0},
                "selectedOnly":{"type":"boolean","enum":[true]}
            },"additionalProperties":false,"minProperties":1,"description":"Scope."});
            let modes=match n{"bulk_adjustment"=>json!(["set","canvas","fit","fill"]),"bulk_canvas"=>json!(["apply","remove"]),"bulk_effects"=>json!(["apply","remove_preset","random","remove","particle","remove_particles"]),"bulk_animation"=>json!(["apply","random","favorites","remove","canvas_random","canvas_favorites"]),_=>json!(["apply","random","favorites","remove"])};
            props["mode"]=json!({"type":"string","enum":modes});required.push("mode");
            match n{"bulk_adjustment"=>props["settings"]=json!({"type":"object","description":"Partial scale,x,y,rotation,opacity,flip_h,flip_v."}),"bulk_effects"=>{props["presetId"]=json!({"type":"string"});props["settings"]=json!({"type":"object","minProperties":1,"additionalProperties":{"type":"number"},"description":"Per-effect scalar parameters from preset_catalogue; apply or particle only."});},"bulk_animation"=>{props["presetIndex"]=json!({"type":"integer","minimum":0,"maximum":58});props["settings"]=json!({"type":"object","description":"Native family control overrides; snake_case keys."});},"bulk_transition"=>{props["presetId"]=json!({"type":"string"});props["duration"]=json!({"type":"number","minimum":0.1,"maximum":10});},"bulk_canvas"=>{props["presetNumber"]=json!({"type":"integer","minimum":1});props["settings"]=json!({"type":"object","minProperties":1,"description":"Partial native Canvas overrides for apply only; camelCase. Adaptive and authored-conflict replacement remain GUI-only.","properties":{"foreground":{"type":"object","minProperties":1,"additionalProperties":false,"properties":{"x":{"type":"number"},"y":{"type":"number"},"width":{"type":"number"},"height":{"type":"number"}}},"pictureSize":{"type":"number","minimum":40,"maximum":130},"radius":{"type":"number"},"borderColor":{"type":"string"},"borderWidth":{"type":"number"},"background":{"type":"string"},"backgroundColor":{"type":"string"},"backgroundTint":{"type":"string"},"tintOpacity":{"type":"number"},"blur":{"type":"number"},"patternIntensity":{"type":"number"},"patternDensity":{"type":"number"},"patternSize":{"type":"number"},"lightingSpread":{"type":"number"},"patternOpacity":{"type":"number"},"shadowOpacity":{"type":"number"},"shadowOffset":{"type":"number"},"shadowColor":{"type":"string"},"matBottom":{"type":"number"},"matColor":{"type":"string"},"rotation":{"type":"number"},"derivativeOpacity":{"type":"number"}},"additionalProperties":false});},_=>{}}
        }
        _=>{}
    }
    if !read_only(name){props["expectedRevision"]=json!({"type":"string","description":"Reject stale revision."});}
    let mut result=json!({"type":"object","properties":props,"required":required,"additionalProperties":false});
    if result["properties"].get("target").is_some(){result["oneOf"]=json!([{"required":["clipIds"]},{"required":["target"]}]);}
    result
}
pub fn build_request(name:&str,mut args:Value)->Result<Request,ApiError>{
    let fields=args.as_object_mut().ok_or_else(||ApiError::invalid("Arguments must be an object"))?;
    if shared_builder_action(name) {
        let path="c-builder-shared".to_owned();
        if name=="c_builder_headless_inspect"{return Ok(Request::LiveInspect{path,action:name.to_owned(),args});}
        fields.insert("action".into(),json!(name));
        return Ok(Request::LiveBulk{path,spec:args});
    }
    if project_home_action(name) {
        let path="project-home".to_owned();
        if name=="project_home_list" {
            return Ok(Request::LiveInspect{path,action:name.to_owned(),args});
        }
        fields.insert("action".into(),json!(name));
        return Ok(Request::LiveBulk{path,spec:args});
    }
    if builder_home_action(name) {
        let path="c-builder-home".to_owned();
        if name=="c_builder_status" {
            return Ok(Request::LiveInspect{path,action:name.to_owned(),args});
        }
        fields.insert("action".into(),json!(name));
        return Ok(Request::LiveBulk{path,spec:args});
    }
    let path=fields.remove("path").and_then(|p|p.as_str().map(str::to_owned)).filter(|p|!p.is_empty()).ok_or_else(||ApiError::invalid("Missing project path"))?;
    if read_only(name){return Ok(Request::ProjectGet{path});}
    fields.insert("action".into(),json!(name));Ok(Request::LiveBulk{path,spec:args})
}
fn active(view:&Value)->Result<&Value,ApiError>{
    let p=&view["project"];
    p["timelines"].as_array().and_then(|a|a.iter().find(|t|t["id"]==p["activeTimelineId"]).or_else(||a.first())).ok_or_else(||ApiError::invalid("No active timeline"))
}
fn original(c:&Value)->bool{matches!(c["kind"].as_str(),Some("image"|"video"))&&c.get("canvasOwner").is_none()}
fn num(v:&Value,k:&str)->f64{v[k].as_f64().unwrap_or(0.0)}
fn clip_end(c:&Value)->f64{num(c,"start")+num(c,"duration")}
fn compact(view:&Value)->Result<Value,ApiError>{
    let t=active(view)?;let p=&view["project"];let empty=Vec::new();let clips=t["clips"].as_array().unwrap_or(&empty);
    let mut kinds=BTreeMap::new();let mut effects=BTreeMap::new();let mut transitions=BTreeMap::new();let mut motion=BTreeMap::new();let mut generated=0;let mut canvas=0;let mut pictures_by_track=std::collections::HashMap::<&str,usize>::new();
    for c in clips{
        if c.get("canvasOwner").is_some(){generated+=1;continue;}
        *kinds.entry(c["kind"].as_str().unwrap_or("unknown")).or_insert(0usize)+=1;
        if original(c){if let Some(id)=c["trackId"].as_str(){*pictures_by_track.entry(id).or_default()+=1;}}
        if c.get("canvasPreset").is_some(){canvas+=1;}
        if let Some(id)=c.pointer("/generatedMotionV1/preset").and_then(Value::as_str){*motion.entry(id).or_insert(0usize)+=1;}
        if let Some(id)=c.pointer("/transitionIn/id").and_then(Value::as_str){*transitions.entry(id).or_insert(0usize)+=1;}
        if let Some(chain)=c["videoEffects"].as_array(){for e in chain{if let Some(id)=e["id"].as_str(){*effects.entry(id).or_insert(0usize)+=1;}}}
    }
    let tracks:Vec<_>=t["tracks"].as_array().into_iter().flatten().map(|track|json!({"id":track["id"],"visible":track["visible"],"muted":track["muted"],"canvasRole":track["canvasRole"],"originalPictures":track["id"].as_str().and_then(|id|pictures_by_track.get(id)).copied().unwrap_or(0)})).collect();
    Ok(json!({"project":view["settings"],"timelineId":t["id"],"duration":clips.iter().map(clip_end).fold(0.0,f64::max),"totalClips":clips.len(),"originalKinds":kinds,"generatedCanvasClips":generated,"mediaCount":p["media"].as_array().map_or(0,Vec::len),"canvasPresetCount":canvas,"effects":effects,"transitions":transitions,"generatedMotion":motion,"tracks":tracks,"canUndo":view["canUndo"],"canRedo":view["canRedo"],"captionPreset":p["captionPreset"],"gpuCaptionRequest":p["gpuCaptionRequest"],"hasCBuilderPlanning":p.get("cBuilderPlanning").is_some()}))
}
fn select(view:&Value,args:&Value)->Result<Value,ApiError>{
    let t=active(view)?;let kind=args["kind"].as_str().unwrap_or("both");
    if !matches!(kind,"image"|"video"|"both"){return Err(ApiError::invalid("Invalid media kind"));}
    let start=args["start"].as_f64().unwrap_or(0.0);let end=args["end"].as_f64().unwrap_or(f64::MAX);
    if start<0.0||end<=start{return Err(ApiError::invalid("Invalid time range"));}
    let offset=args["offset"].as_u64().unwrap_or(0).min(usize::MAX as u64) as usize;let limit=args["limit"].as_u64().unwrap_or(500).clamp(1,1024) as usize;
    let selection = if args["selectedOnly"].as_bool()==Some(true) {
        Some(view["guiSelection"].as_array().ok_or_else(||ApiError::invalid("selectedOnly requires live GUI inspection"))?.iter().filter_map(Value::as_str).collect::<HashSet<_>>())
    } else { None };
    let editable = if args["editableOnly"].as_bool()==Some(true) {
        Some(view["editableTrackIds"].as_array().ok_or_else(||ApiError::invalid("editableOnly requires live GUI inspection"))?.iter().filter_map(Value::as_str).collect::<HashSet<_>>())
    } else { None };
    let mut clips:Vec<_>=t["clips"].as_array().into_iter().flatten().filter(|c|original(c)&&selection.as_ref().is_none_or(|ids|c["id"].as_str().is_some_and(|id|ids.contains(id)))&&editable.as_ref().is_none_or(|ids|c["trackId"].as_str().is_some_and(|id|ids.contains(id)))&&(kind=="both"||c["kind"]==kind)&&args["trackId"].as_str().is_none_or(|id|c["trackId"]==id)&&num(c,"start")<end&&clip_end(c)>start).collect();
    clips.sort_by(|a,b|num(a,"start").total_cmp(&num(b,"start")).then_with(||a["id"].as_str().cmp(&b["id"].as_str())));
    let total=clips.len();let ids:Vec<_>=clips.into_iter().skip(offset).take(limit).map(|c|c["id"].clone()).collect();let next=offset.saturating_add(ids.len());
    Ok(json!({"timelineId":t["id"],"total":total,"offset":offset,"clipIds":ids,"nextOffset":(next<total).then_some(next)}))
}
/// A mutation selector must fail closed: never treat malformed filters as all clips.
pub fn target_args(target: &Value) -> Result<Value, ApiError> {
    let fields=target.as_object().filter(|m|!m.is_empty()).ok_or_else(||ApiError::invalid("Supply an explicit target filter"))?;
    for (key,value) in fields {
        let valid=match key.as_str(){
            "kind"=>matches!(value.as_str(),Some("image"|"video"|"both")),
            "trackId"=>value.as_str().is_some_and(|s|!s.is_empty()),
            "start"|"end"=>value.as_f64().is_some_and(|n|n.is_finite()&&n>=0.0),
            "selectedOnly"=>value.as_bool()==Some(true),
            _=>false,
        };
        if !valid{return Err(ApiError::invalid("Invalid bulk target filter"));}
    }
    let mut args=target.clone();
    args["editableOnly"]=json!(true);
    args["limit"]=json!(1024);
    Ok(args)
}
fn validate(view:&Value)->Result<Value,ApiError>{
    let t=active(view)?;let empty=Vec::new();let clips=t["clips"].as_array().unwrap_or(&empty);
    let media:HashSet<_>=view["project"]["media"].as_array().into_iter().flatten().filter_map(|m|m["id"].as_str()).collect();
    let mut missing_count=0;let mut missing_sample=Vec::new();
    for c in clips.iter().filter(|c|c["mediaId"].as_str().is_some_and(|id|!id.is_empty()&&!media.contains(id))){missing_count+=1;if missing_sample.len()<40{missing_sample.push(c["id"].clone());}}
    let mut seen_ids=HashSet::new();
    let mut duplicate_ids=Vec::new();
    let mut duplicate_count=0;
    let mut invalid_timing=Vec::new();
    let mut invalid_timing_count=0;
    let mut owners=HashSet::new();
    let track_ids:HashSet<_>=t["tracks"].as_array().into_iter().flatten().filter_map(|track|track["id"].as_str()).collect();
    let mut missing_track_count=0;
    for c in clips {
        if let Some(id)=c["id"].as_str(){
            if !seen_ids.insert(id){duplicate_count+=1;if duplicate_ids.len()<40{duplicate_ids.push(id);}}
            if original(c){owners.insert(id);}
        }
        if c["trackId"].as_str().is_none_or(|id|!track_ids.contains(id)){missing_track_count+=1;}
        if c["start"].as_f64().is_none_or(|n|!n.is_finite()||n<0.0)
            || c["duration"].as_f64().is_none_or(|n|!n.is_finite()||n<=0.0){
            invalid_timing_count+=1;if invalid_timing.len()<40{invalid_timing.push(c["id"].clone());}
        }
    }
    let mut orphan_count=0;
    let mut orphan_sample=Vec::new();
    for c in clips.iter().filter(|c|c.get("canvasOwner").is_some()){
        if c["canvasOwner"].as_str().is_none_or(|id|!owners.contains(id)){
            orphan_count+=1;if orphan_sample.len()<40{orphan_sample.push(c["id"].clone());}
        }
    }
    let mut lanes:BTreeMap<&str,Vec<&Value>>=BTreeMap::new();for c in clips.iter().filter(|c|original(c)){lanes.entry(c["trackId"].as_str().unwrap_or("")).or_default().push(c);}
    let(mut gaps,mut overlaps)=(Vec::new(),Vec::new());let(mut gap_count,mut overlap_count)=(0,0);
    let rate=view["settings"]["rateNum"].as_f64().unwrap_or(30.0)/view["settings"]["rateDen"].as_f64().unwrap_or(1.0).max(1.0);let tolerance=0.5/rate.max(1.0);
    for(track,mut lane)in lanes{lane.sort_by(|a,b|num(a,"start").total_cmp(&num(b,"start")));let mut end=0.0_f64;for c in lane{let start=num(c,"start");if start>end+tolerance{gap_count+=1;if gaps.len()<40{gaps.push(json!({"trackId":track,"start":end,"end":start}));}}else if start<end-tolerance{overlap_count+=1;if overlaps.len()<40{overlaps.push(json!({"trackId":track,"clipId":c["id"],"start":start,"previousEnd":end}));}}end=end.max(clip_end(c));}}
    let picture_end=clips.iter().filter(|c|original(c)).map(clip_end).fold(0.0,f64::max);let audio_end=clips.iter().filter(|c|c["kind"]=="audio").map(clip_end).fold(0.0,f64::max);
    Ok(json!({"gapCount":gap_count,"overlapCount":overlap_count,"orphanCanvasCount":orphan_count,"orphanCanvasSample":orphan_sample,"duplicateClipIdCount":duplicate_count,"duplicateClipIdSample":duplicate_ids,"invalidTimingCount":invalid_timing_count,"invalidTimingSample":invalid_timing,"missingTrackReferenceCount":missing_track_count,"gapsSample":gaps,"overlapsSample":overlaps,"missingMediaReferenceCount":missing_count,"missingMediaReferenceSample":missing_sample,"pictureEnd":picture_end,"audioEnd":audio_end,"endpointDifference":picture_end-audio_end,"note":"Lane gaps may be intentional; references only, not filesystem or perceptual sync checks."}))
}
/// Read-only production inspection. Live callers run this on the GUI host,
/// returning only the compact result across the automation socket.
pub fn inspect(name: &str, view: &Value, args: &Value) -> Result<Value, ApiError> {
    let mut out = match name {
        "clips_select" => select(view,args)?,
        "timeline_validate" => validate(view)?,
        "project_summary" => compact(view)?,
        _ => return Err(ApiError::invalid("Unknown production inspection")),
    };
    out["revision"] = json!(revision(&view["project"]));
    Ok(out)
}
/// Compact a native mutation on its host, without sending full project JSON
/// over the live automation socket. Also handles older hosts' full replies.
pub fn compact_edit(view:&Value)->Result<Value,ApiError>{
    let mut out=compact(view)?;
    out["revision"]=json!(revision(&view["project"]));
    if let Some(report)=view.get("batchReport"){out["batchReport"]=report.clone();}
    else if let Some(report)=view.get("productionReport"){out["productionReport"]=report.clone();}
    else{out["note"]=json!("Native operation returned; read relevant clips to verify changes and skips.");}
    Ok(out)
}
pub fn run(name:&str,args:Value,backend:&mut dyn Backend)->Result<Value,ApiError>{
    let request=build_request(name,args.clone())?;
    if shared_builder_action(name) {
        if backend.describe()["mode"]!="headless"{return Err(ApiError::new(ErrorCode::Refused,"Start concat --mcp headless for shared-folder generation"));}
        let schema=schema(name);
        crate::schema::check(&schema,&args,&schema,name).map_err(ApiError::invalid)?;
        return backend.call(request);
    }
    if narration_action(name) {
        if backend.describe()["mode"]!="live" {return Err(ApiError::new(ErrorCode::Refused,"Narration requires the live GUI project"));}
        if let Request::ProjectGet {path}=request {
            return backend.call(Request::LiveInspect{path,action:name.to_owned(),args});
        } else {
            return backend.call(request);
        }
    }
    if project_home_action(name) {
        if backend.describe()["mode"]!="live" {return Err(ApiError::new(ErrorCode::Refused,"Home projects require live GUI mode"));}
        return backend.call(request);
    }
    if builder_home_action(name) {
        if backend.describe()["mode"]!="live" {return Err(ApiError::new(ErrorCode::Refused,"C Builder Home requires live GUI mode"));}
        return backend.call(request);
    }
    if name=="preset_catalogue" && backend.describe()["mode"]!="live"{return Err(ApiError::new(ErrorCode::Refused,"Native preset discovery requires live GUI mode"));}
    if !read_only(name)&&backend.describe()["mode"]!="live"{return Err(ApiError::new(ErrorCode::Refused,"Production editing requires live GUI mode"));}
    if read_only(name) {
        if backend.describe()["mode"]=="live" {
            if let Request::ProjectGet{path}=request {
                return backend.call(Request::LiveInspect{path,action:name.to_owned(),args});
            }
            return Err(ApiError::invalid("Invalid inspection request"));
        }
        let view=backend.call(request)?;
        return inspect(name,&view,&args);
    }
    let view=backend.call(request)?;
    if let Some(out)=view.get("productionCompact"){
        return Ok(out.clone());
    }
    compact_edit(&view)
}
#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn narration_actions_require_explicit_upload_approval_and_bounded_pages() {
        let start=schema("narration_transcribe");
        let check=|v:Value|crate::schema::check(&start,&v,&start,"narration");
        assert!(check(json!({"path":"/p","sourceClipId":"voice","confirmUpload":true})).is_ok());
        assert!(check(json!({"path":"/p","sourceClipId":"voice"})).is_err());
        assert!(check(json!({"path":"/p","sourceClipId":"voice","confirmUpload":false})).is_err());
        assert!(check(json!({"path":"/p","sourceClipId":"voice","confirmUpload":true,"apiKey":"forbidden"})).is_err());
        let read=schema("narration_read");
        assert!(crate::schema::check(&read,&json!({"path":"/p","sourceClipId":"voice","limit":101}),&read,"read").is_err());
        assert!(matches!(build_request("narration_transcribe",json!({"path":"/p","sourceClipId":"voice","confirmUpload":true})).unwrap(),Request::LiveBulk{path,spec} if path=="/p" && spec["action"]=="narration_transcribe"));
        assert!(matches!(build_request("narration_read",json!({"path":"/p","sourceClipId":"voice"})).unwrap(),Request::ProjectGet{path} if path=="/p"));
    }
    #[test]
    fn preset_catalogue_is_read_only_and_bounded(){
        let schema=schema("preset_catalogue");
        let check=|v:Value|crate::schema::check(&schema,&v,&schema,"catalogue");
        assert!(check(json!({"path":"/p","family":"animation","includeSettings":true,"limit":100})).is_ok());
        assert!(check(json!({"path":"/p","family":"unknown"})).is_err());
        assert!(check(json!({"path":"/p","family":"canvas","limit":101})).is_err());
        assert!(check(json!({"path":"/p","family":"canvas","query":"x".repeat(129)})).is_err());
        assert!(matches!(build_request("preset_catalogue",json!({"path":"/p","family":"particle"})).unwrap(),Request::ProjectGet{path} if path=="/p"));
    }
    #[test]
    fn compact_mutation_keeps_reports_and_revision_without_full_project(){
        let view=json!({"project":{"activeTimelineId":"t","timelines":[{"id":"t","clips":[{"id":"a","kind":"image"}]}]},"settings":{"name":"Cut"},"productionReport":{"requested":1,"changed":1}});
        let out=compact_edit(&view).unwrap();
        assert_eq!(out["totalClips"],1);
        assert_eq!(out["revision"],revision(&view["project"]));
        assert_eq!(out["productionReport"]["changed"],1);
        assert!(out["project"].get("timelines").is_none());
    }
    #[test]
    fn project_home_routes_and_requires_explicit_approval() {
        let schema_open=schema("project_home_open");
        assert!(crate::schema::check(&schema_open,&json!({"path":"/p","confirm":true}),&schema_open,"open").is_ok());
        assert!(crate::schema::check(&schema_open,&json!({"path":"/p","confirm":false}),&schema_open,"open").is_err());
        let schema_create=schema("project_home_create");
        assert!(crate::schema::check(&schema_create,&json!({"location":"/p","name":"New"}),&schema_create,"create").is_err());
        assert!(matches!(build_request("project_home_list",json!({})).unwrap(),Request::LiveInspect{path,action,..} if path=="project-home" && action=="project_home_list"));
        assert!(matches!(build_request("project_home_open",json!({"path":"/p","confirm":true})).unwrap(),Request::LiveBulk{path,spec} if path=="project-home" && spec["action"]=="project_home_open"));
    }
    #[test]
    fn builder_home_has_no_remote_path_and_requires_archive_approval() {
        let schema=schema("c_builder_execute");
        let check=|value:Value|crate::schema::check(&schema,&value,&schema,"builder");
        assert!(check(json!({"expectedRevision":"r","profile":{},"confirmArchiveUsed":true})).is_ok());
        assert!(check(json!({"expectedRevision":"r","profile":{},"confirmArchiveUsed":false})).is_err());
        assert!(check(json!({"expectedRevision":"r","profile":{}})).is_err());
        assert!(check(json!({"expectedRevision":"r","profile":{},"confirmArchiveUsed":true,"path":"/tmp"})).is_err());
        assert!(matches!(build_request("c_builder_status",json!({})).unwrap(),Request::LiveInspect{path,action,..} if path=="c-builder-home" && action=="c_builder_status"));
        assert!(matches!(build_request("c_builder_execute",json!({"expectedRevision":"r","profile":{},"confirmArchiveUsed":true})).unwrap(),Request::LiveBulk{path,spec} if path=="c-builder-home" && spec["action"]=="c_builder_execute"));
    }
    #[test]
    fn production_reads_exclude_companions_and_bound_results(){
        let view=json!({"project":{"activeTimelineId":"t","media":[{"id":"m"}],"timelines":[{"id":"t","tracks":[{"id":"v"}],"clips":[{"id":"a","kind":"image","trackId":"v","start":0,"duration":2,"mediaId":"m"},{"id":"b","kind":"video","trackId":"v","start":3,"duration":2,"mediaId":"m"},{"id":"g","kind":"video","canvasOwner":"a","trackId":"v","start":0,"duration":2}]}]},"settings":{"rateNum":30,"rateDen":1}});
        let summary=compact(&view).unwrap();assert_eq!(summary["totalClips"],3);assert_eq!(summary["generatedCanvasClips"],1);
        let page=select(&view,&json!({"limit":1})).unwrap();assert_eq!(page["total"],2);assert_eq!(page["clipIds"],json!(["a"]));assert_eq!(page["nextOffset"],1);
        assert_eq!(validate(&view).unwrap()["gapCount"],1);
        assert_eq!(validate(&view).unwrap()["orphanCanvasCount"],0);
    }
    #[test]
    fn live_selection_and_editable_filters_intersect(){
        let view=json!({"project":{"activeTimelineId":"t","timelines":[{"id":"t","clips":[{"id":"a","kind":"image","trackId":"v","start":0,"duration":2},{"id":"b","kind":"video","trackId":"locked","start":2,"duration":2},{"id":"g","kind":"video","canvasOwner":"a","trackId":"v","start":0,"duration":2}]}]},"guiSelection":["a","b","g"],"editableTrackIds":["v"]});
        let out=inspect("clips_select",&view,&json!({"selectedOnly":true,"editableOnly":true})).unwrap();
        assert_eq!(out["clipIds"],json!(["a"]));
        assert_eq!(out["revision"],json!(revision(&view["project"])));
        let mut changed=view["project"].clone();
        changed["activeTimelineId"]=json!("other");
        assert_ne!(revision(&view["project"]),revision(&changed));
        assert!(select(&json!({"project":view["project"]}),&json!({"selectedOnly":true})).is_err());
    }
    #[test]
    fn large_production_selection_excludes_generated_and_nonvisual_clips(){
        let mut clips=Vec::new();
        for i in 0..306 {
            clips.push(json!({"id":format!("c{i}"),"kind":if i<217 {"image"} else {"video"},"trackId":"v","start":i as f64*3.0,"duration":3}));
        }
        for i in 0..178 {
            clips.push(json!({"id":format!("g{i}"),"kind":"video","canvasOwner":format!("c{i}"),"trackId":"canvas","start":i as f64*3.0,"duration":3}));
        }
        clips.push(json!({"id":"audio","kind":"audio","trackId":"a","start":0,"duration":918}));
        clips.push(json!({"id":"layer","kind":"layer","trackId":"fx","start":0,"duration":918}));
        let view=json!({"project":{"activeTimelineId":"t","timelines":[{"id":"t","tracks":[{"id":"v"},{"id":"canvas"},{"id":"a"},{"id":"fx"}],"clips":clips}]},"editableTrackIds":["v","canvas"]});
        let args=target_args(&json!({"kind":"both"})).unwrap();
        let out=inspect("clips_select",&view,&args).unwrap();
        assert_eq!(out["total"],306);
        assert_eq!(out["clipIds"].as_array().unwrap().len(),306);
        assert_eq!(out["nextOffset"],Value::Null);
        assert_eq!(compact(&view).unwrap()["totalClips"],486);
        assert_eq!(compact(&view).unwrap()["generatedCanvasClips"],178);
        assert_eq!(compact(&view).unwrap()["tracks"][0]["originalPictures"],306);
        assert_eq!(compact(&view).unwrap()["tracks"][1]["originalPictures"],0);
    }
    #[test]
    fn batch_schema_accepts_scoped_visual_ops_and_rejects_nested_or_ambiguous_ops(){
        let schema=schema("batch_edit");
        let check=|value: Value|crate::schema::check(&schema,&value,&schema,"batch");
        assert!(check(json!({"path":"/p","operations":[{"action":"bulk_canvas","target":{"kind":"image"},"mode":"apply","presetNumber":1,"settings":{"background":"color","backgroundColor":"#123456","pictureSize":90}}]})).is_ok());
        assert!(check(json!({"path":"/p","operations":[{"action":"bulk_canvas","target":{"kind":"image"},"mode":"apply","presetNumber":1,"settings":{"adaptivePalette":["#000000","#ffffff"]}}]})).is_err());
        assert!(check(json!({"path":"/p","operations":[{"action":"bulk_adjustment","target":{"kind":"image"},"mode":"set","settings":{"scale":1.2}},{"action":"bulk_adjustment","target":{"kind":"video"},"mode":"fit"}]})).is_ok());
        assert!(check(json!({"path":"/p","operations":[{"action":"bulk_animation","target":{"kind":"image"},"mode":"apply","presetIndex":9,"settings":{"auto_fit":false,"duration_seconds":3.0}}]})).is_ok());
        assert!(check(json!({"path":"/p","operations":[{"action":"bulk_animation","target":{"kind":"image"},"mode":"random"},{"action":"bulk_transition","clipIds":["a"],"mode":"remove"}]})).is_ok());
        assert!(check(json!({"path":"/p","operations":[{"action":"bulk_effects","target":{"kind":"image"},"mode":"apply","presetId":"concat.exposure","settings":{"stops":0.5}},{"action":"bulk_effects","target":{"kind":"video"},"mode":"remove_preset","presetId":"concat.contrast"}]})).is_ok());
        assert!(check(json!({"path":"/p","operations":[{"action":"bulk_effects","target":{"kind":"both"},"mode":"particle","presetId":"concat.particles-snow"},{"action":"bulk_effects","target":{"kind":"image"},"mode":"remove_particles"}]})).is_ok());
        assert!(check(json!({"path":"/p","operations":[]})).is_err());
        assert!(check(json!({"path":"/p","operations":[{"action":"bulk_effects","target":{},"mode":"random"}]})).is_err());
        assert!(check(json!({"path":"/p","operations":[{"action":"bulk_canvas","target":{"kind":"image"},"mode":"apply","presetNumber":1,"settings":{"bleedEdge":"left"}}]})).is_err());
        assert!(check(json!({"path":"/p","operations":[{"action":"batch_edit","operations":[]}]})).is_err());
        assert!(check(json!({"path":"/p","operations":[{"action":"bulk_animation","target":{"kind":"image"},"clipIds":["a"],"mode":"random"}]})).is_err());
        assert!(check(json!({"path":"/p","operations":[{"action":"caption_configure","presetId":"cuda-caption.classic"}]})).is_err());
    }
    #[test]
    fn bulk_target_filters_fail_closed(){
        assert!(target_args(&json!({})).is_err());
        assert!(target_args(&json!({"selectedOnly":false})).is_err());
        assert!(target_args(&json!({"kind":"typo"})).is_err());
        assert!(target_args(&json!({"start":"0"})).is_err());
        assert!(target_args(&json!({"limit":1})).is_err());
        let args=target_args(&json!({"kind":"both"})).unwrap();
        assert_eq!(args["editableOnly"],true);
        assert_eq!(args["limit"],1024);
    }
    #[test]
    fn validation_detects_orphan_canvas_and_broken_structure(){
        let view=json!({"project":{"activeTimelineId":"t","timelines":[{"id":"t","tracks":[{"id":"v"}],"clips":[{"id":"a","kind":"image","trackId":"v","start":0,"duration":2},{"id":"a","kind":"video","trackId":"missing","start":-1,"duration":2},{"id":"g","kind":"video","canvasOwner":"absent","trackId":"v","start":0,"duration":2}]}]},"settings":{"rateNum":30,"rateDen":1}});
        let result=validate(&view).unwrap();
        assert_eq!(result["orphanCanvasCount"],1);
        assert_eq!(result["duplicateClipIdCount"],1);
        assert_eq!(result["invalidTimingCount"],1);
        assert_eq!(result["missingTrackReferenceCount"],1);
    }
}
