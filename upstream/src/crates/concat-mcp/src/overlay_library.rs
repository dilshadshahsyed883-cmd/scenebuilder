// SPDX-License-Identifier: AGPL-3.0-or-later
//! Shared portable overlay-preset storage; native recipes remain the only editing engine.
use concat_api::ApiError;
use serde_json::{Value,json};
use std::{collections::BTreeMap,fs,io::Write,path::Path};
const FILE:&str="overlay-library-v1.json";
const LIMIT:usize=100;
const COLLECTION_LIMIT:usize=50;
const COLLECTION_MEMBER_LIMIT:usize=256;
const MAX:usize=4*1024*1024;
fn invalid(s:&str)->ApiError{ApiError::invalid(s)}
fn fail(e:impl std::fmt::Display)->ApiError{ApiError::failed(e.to_string())}
#[derive(Clone,Debug,Default)]
pub struct Library{
    pub templates:BTreeMap<String,Value>,
    pub favourites:Vec<String>,
    /// User-authored tags keyed by stable library IDs (PNG IDs use the png: prefix).
    pub asset_tags:BTreeMap<String,Vec<String>>,
    /// Reusable named asset collections keyed by their user-facing name.
    pub collections:BTreeMap<String,Vec<String>>,
}
fn name(s:&str)->Result<&str,ApiError>{
    let s=s.trim();if s.is_empty()||s.chars().count()>80||s.chars().any(char::is_control){return Err(invalid("Invalid overlay preset name"));}Ok(s)
}
fn read_json(path:&Path)->Result<Option<Value>,ApiError>{
    match fs::symlink_metadata(path){
        Ok(m) if m.is_file()&&!m.file_type().is_symlink()&&m.len()<=MAX as u64=>{},
        Ok(_)=>return Err(invalid("Unsafe or oversized overlay-preset file")),
        Err(e) if e.kind()==std::io::ErrorKind::NotFound=>return Ok(None),
        Err(e)=>return Err(fail(e)),
    }
    let bytes=fs::read(path).map_err(fail)?;
    if bytes.len()>MAX{return Err(invalid("Editing-template file too large"));}
    serde_json::from_slice(&bytes).map(Some).map_err(fail)
}
// Legacy recipes acquire a deterministic identity on load. Persist it on the
// next library edit, so rename/update do not invalidate existing instances.
fn ensure_template_ids(lib:&mut Library){
    for (name,recipe) in &mut lib.templates{
        if recipe["templateLinkId"].as_str().is_some_and(|id|!id.is_empty()&&id.len()<=128){continue;}
        let mut hash=0xcbf29ce484222325u64;
        for byte in name.bytes().chain(recipe.to_string().bytes()){
            hash^=u64::from(byte);hash=hash.wrapping_mul(0x100000001b3);
        }
        if recipe.is_object(){recipe["templateLinkId"]=json!(format!("typography-{hash:016x}"));}
    }
}
pub fn load(config:&Path)->Result<Library,ApiError>{
    if let Some(raw)=read_json(&config.join(FILE))?{
        if !raw.is_object(){return Err(invalid("Invalid overlay-preset library"));}
        let mut lib=Library{
            templates:serde_json::from_value(raw.get("templates").cloned().unwrap_or_else(||json!({}))).map_err(fail)?,
            favourites:serde_json::from_value(raw.get("favourites").cloned().unwrap_or_else(||json!([]))).map_err(fail)?,
            asset_tags:serde_json::from_value(raw.get("assetTags").cloned().unwrap_or_else(||json!({}))).map_err(fail)?,
            collections:serde_json::from_value(raw.get("assetCollections").cloned().unwrap_or_else(||json!({}))).map_err(fail)?,
        };
        if lib.templates.len()>LIMIT{return Err(invalid("Too many overlay presets"));}
        validate_collections(&mut lib)?;
        ensure_template_ids(&mut lib);return Ok(lib);
    }
    let old=read_json(&config.join("settings.json"))?.unwrap_or_default();
    let templates=if old["overlayPresets"].is_object(){serde_json::from_value(old["overlayPresets"].clone()).map_err(fail)?}else{BTreeMap::new()};
    let favourites=if old["overlayFavourites"].is_array(){serde_json::from_value(old["overlayFavourites"].clone()).map_err(fail)?}else{Vec::new()};
    let mut lib=Library{templates,favourites,asset_tags:BTreeMap::new(),collections:BTreeMap::new()};
    validate_collections(&mut lib)?;ensure_template_ids(&mut lib);Ok(lib)
}
// Hold an OS advisory lock for the whole read/modify/write transaction.
// The lock file is persistent: removing it would race with other processes.
// The operating system releases the lock on process exit, including crashes.
fn persist(config:&Path,lib:&Library)->Result<(),ApiError>{
    let bytes=serde_json::to_vec_pretty(&json!({"templates":&lib.templates,"favourites":&lib.favourites,"assetTags":&lib.asset_tags,"assetCollections":&lib.collections})).map_err(fail)?;
    if bytes.len()>MAX{return Err(invalid("Overlay preset library exceeds size limit"));}
    let tmp=config.join(format!(".overlay-library-{}-{}.tmp",std::process::id(),std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(fail)?.as_nanos()));
    let result=(||->std::io::Result<()>{
        let mut f=fs::OpenOptions::new().create_new(true).write(true).open(&tmp)?;
        f.write_all(&bytes)?;f.sync_all()?;drop(f);fs::rename(&tmp,config.join(FILE))
    })();
    if result.is_err(){let _=fs::remove_file(&tmp);}result.map_err(fail)
}

/// Build a stable slot permutation from the selected source and the master.
/// Existing linked identities are authoritative; unmatched layers must have
/// a unique compatible role. Never reorder the actual recipe or hierarchy.
pub fn remap_update_slots(config:&Path,project:&concat_project::model::Project,target:&str,grouped:bool,typography:bool,id:&str,recipe:&mut Value)->Result<(),ApiError>{
    let key=id.strip_prefix("custom:").ok_or_else(||invalid("Choose an existing custom preset"))?;
    let lib=load(config)?;
    let master=lib.templates.get(key).ok_or_else(||invalid("Preset no longer exists"))?;
    let master_id=master["templateLinkId"].as_str().ok_or_else(||invalid("Missing template identity"))?;
    let old=master["layers"].as_array().ok_or_else(||invalid("Missing master layers"))?;
    let new=recipe["layers"].as_array().ok_or_else(||invalid("Missing source layers"))?;
    let t=project.active();
    let mut members=t.clips.iter().filter(|c|if grouped{concat_project::drag_edit::group_of(c)==Some(target)}else{c.id==target&&concat_project::drag_edit::group_of(c).is_none()}).collect::<Vec<_>>();
    let track=|c:&concat_project::model::Clip|t.tracks.iter().position(|tr|tr.id==c.track_id).unwrap_or(usize::MAX);
    if typography{members.sort_by(|a,b|track(a).cmp(&track(b)).then_with(||a.start.total_cmp(&b.start)).then_with(||a.id.cmp(&b.id)));}
    else{members.sort_by_key(|c|track(c));}
    if members.len()!=new.len(){return Err(invalid("Source layer count changed"));}
    if !old.iter().any(|l|l["kind"]=="text")&&!new.iter().any(|l|l["kind"]=="text"){
        recipe["expectedTemplateRevision"]=json!(super::revision(master));
        return Ok(());
    }
    if old.len()!=new.len(){return Err(invalid("Master layer count changed; save a new preset"));}
    let old_slots=concat_api::native_production::template_layer_slots(master,old.len())?;
    let role=|a:&Value,b:&Value|a["kind"]==b["kind"]&&(a["kind"]!="shape"||a["shape"]==b["shape"]);
    let mut candidates=Vec::new();
    for (i,c) in members.iter().enumerate(){
        let mut choices=old.iter().enumerate().filter(|(_,l)|role(l,&new[i])).map(|(j,_)|j).collect::<Vec<_>>();
        if let Some(link)=c.extra.get("concatTypographyLink").filter(|v|v["id"].as_str()==Some(master_id)){
            let slot=link["slot"].as_u64().ok_or_else(||invalid("Invalid linked source slot"))?;
            choices.retain(|j|old_slots[*j] as u64==slot);
        }else if choices.len()>1{
            let exact=choices.iter().copied().filter(|j|old[*j]==new[i]).collect::<Vec<_>>();
            if !exact.is_empty(){choices=exact;}
            else{
                let named=choices.iter().copied().filter(|j|match new[i]["kind"].as_str(){
                    Some("text")=>old[*j]["content"]==new[i]["content"],
                    Some("shape")=>old[*j]["name"]==new[i]["name"],
                    Some("image"|"video")=>old[*j]["assetId"]==new[i]["assetId"],
                    _=>false,
                }).collect::<Vec<_>>();
                if !named.is_empty(){choices=named;}
                if choices.len()>1{
                    let spatial=choices.iter().copied().filter(|j|[("offsetX",0.0),("offsetY",0.0),("scale",1.0),("rotation",0.0)].iter()
                        .all(|(k,d)|(old[*j][*k].as_f64().unwrap_or(*d)-new[i][*k].as_f64().unwrap_or(*d)).abs()<1e-5)).collect::<Vec<_>>();
                    if !spatial.is_empty(){choices=spatial;}
                }
            }
        }
        candidates.push(choices);
    }
    let mut assigned=vec![None;new.len()];
    let mut used=std::collections::BTreeSet::new();
    loop{
        let mut progress=false;
        for (i,choices) in candidates.iter_mut().enumerate(){
            if assigned[i].is_some(){continue;}
            choices.retain(|j|!used.contains(j));
            match choices.as_slice(){
                []=>return Err(invalid("Incompatible master layer identity; save a new preset")),
                [j]=>{assigned[i]=Some(old_slots[*j]);used.insert(*j);progress=true;},
                _=>{}
            }
        }
        if !progress{break;}
    }
    let slots=assigned.into_iter().collect::<Option<Vec<_>>>().ok_or_else(||invalid("Ambiguous master layer identity; link the source before reordering"))?;
    recipe["templateLayerSlots"]=json!(slots);
    recipe["expectedTemplateRevision"]=json!(super::revision(master));
    Ok(())
}

pub fn edit(config:&Path,spec:&Value,recipe:Option<Value>)->Result<Value,ApiError>{
    if spec["confirm"]!=true{return Err(invalid("Confirm overlay library change"));}
    fs::create_dir_all(config).map_err(fail)?;
    let config=config.canonicalize().map_err(fail)?;
    let lock=config.join(".overlay-library-v1.lock.os");
    if let Ok(meta)=fs::symlink_metadata(&lock){
        if !meta.is_file()||meta.file_type().is_symlink(){return Err(invalid("Unsafe preset library lock"));}
    }
    let _guard=fs::OpenOptions::new().create(true).truncate(false).read(true).write(true).open(&lock).map_err(fail)?;
    _guard.try_lock().map_err(|_|invalid("Preset library is busy; retry after the current write"))?;
    let mut lib=load(&config)?;
    let mode=spec["mode"].as_str().ok_or_else(||invalid("Missing overlay library mode"))?;
    let id=spec["id"].as_str().unwrap_or("");
    let old=id.strip_prefix("custom:");
    let mut result=id.to_owned();
    match mode{
        "save"|"update"=>{
            let key=if mode=="save"{
                let n=name(spec["name"].as_str().unwrap_or(""))?;
                if lib.templates.contains_key(n)||lib.templates.len()>=LIMIT{return Err(invalid("Preset name exists or library full"));}
                n
            }else{old.filter(|k|lib.templates.contains_key(*k)).ok_or_else(||invalid("Choose an existing custom preset"))?};
            let mut recipe=recipe.ok_or_else(||invalid("Choose an editable source overlay group"))?;
            if !recipe.is_object(){return Err(invalid("Expected editable recipe object"));}
            let stable_id=if mode=="update"{lib.templates.get(key).and_then(|v|v["templateLinkId"].as_str()).ok_or_else(||invalid("Missing template identity"))?.to_owned()}
                else{format!("typography-{}-{}",std::process::id(),std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(fail)?.as_nanos())};
            if mode=="update"{
                let previous=lib.templates.get(key).ok_or_else(||invalid("Preset no longer exists"))?;
                let expected=recipe.as_object_mut().and_then(|m|m.remove("expectedTemplateRevision"));
                if expected.as_ref().and_then(Value::as_str)!=Some(super::revision(previous).as_str()){
                    return Err(invalid("Master changed; select it again before updating"));
                }
            }
            recipe["templateLinkId"]=json!(stable_id);
            let count=recipe["layers"].as_array().map_or(0,Vec::len);
            concat_api::native_production::template_layer_slots(&recipe,count)?;
            if mode=="update"&&lib.templates.get(key).is_some_and(|old|old["typographyOnly"]==true){recipe["typographyOnly"]=json!(true);}
            super::validate_overlay_operation(&recipe)?;
            lib.templates.insert(key.to_owned(),recipe);result=format!("custom:{key}");
        },
        "rename"=>{
            let old=old.ok_or_else(||invalid("Choose a custom preset"))?;
            let n=name(spec["name"].as_str().unwrap_or(""))?;
            if lib.templates.contains_key(n){return Err(invalid("Preset name already exists"));}
            let recipe=lib.templates.remove(old).ok_or_else(||invalid("Preset no longer exists"))?;
            lib.templates.insert(n.to_owned(),recipe);result=format!("custom:{n}");
            if let Some(tags)=lib.asset_tags.remove(id){lib.asset_tags.insert(result.clone(),tags);}
            for v in &mut lib.favourites{if v==id{*v=result.clone();}}
        },
        "delete"=>{
            let old=old.ok_or_else(||invalid("Choose a custom preset"))?;
            lib.templates.remove(old).ok_or_else(||invalid("Preset no longer exists"))?;
            lib.asset_tags.remove(id);
            lib.favourites.retain(|v|v!=id);
        },
        "favorite"=>{
            if !asset_known(&config,&lib,id)?{return Err(invalid("Choose an existing overlay preset or asset"));}
            let starred=spec["favorite"].as_bool().unwrap_or(!lib.favourites.iter().any(|v|v==id));
            lib.favourites.retain(|v|v!=id);if starred{lib.favourites.push(id.to_owned());}
        },
        "tags"=>{
            if !asset_known(&config,&lib,id)?{return Err(invalid("Choose an existing overlay preset or asset"));}
            let tags=validated_tags(&spec["tags"])?;
            if tags.is_empty(){lib.asset_tags.remove(id);}else{lib.asset_tags.insert(id.to_owned(),tags);}
            result=id.to_owned();
        },
        "collection_create"=>{
            let n=collection_name(spec["name"].as_str().unwrap_or(""))?;
            if lib.collections.keys().any(|existing|existing.eq_ignore_ascii_case(n)){return Err(invalid("An asset collection with that name already exists"));}
            if lib.collections.len()>=COLLECTION_LIMIT{return Err(invalid("Asset collection library is full"));}
            lib.collections.insert(n.to_owned(),Vec::new());result=format!("collection:{n}");
        },
        "collection_add"=>{
            let key=collection_key(id)?;
            let asset=spec["assetId"].as_str().filter(|v|!v.trim().is_empty()&&v.len()<=128&&!v.chars().any(char::is_control)).ok_or_else(||invalid("Specify one valid assetId"))?;
            if !asset_known(&config,&lib,asset)?{return Err(invalid("Choose an existing overlay preset or asset"));}
            let members=lib.collections.get_mut(key).ok_or_else(||invalid("Asset collection no longer exists"))?;
            if !members.iter().any(|saved|saved==asset){
                if members.len()>=COLLECTION_MEMBER_LIMIT{return Err(invalid("Asset collection is full"));}
                members.push(asset.to_owned());
            }
            result=format!("collection:{key}");
        },
        "collection_remove"=>{
            let key=collection_key(id)?;
            let asset=spec["assetId"].as_str().filter(|v|!v.trim().is_empty()&&v.len()<=128&&!v.chars().any(char::is_control)).ok_or_else(||invalid("Specify one valid assetId"))?;
            let members=lib.collections.get_mut(key).ok_or_else(||invalid("Asset collection no longer exists"))?;
            members.retain(|saved|saved!=asset);result=format!("collection:{key}");
        },
        "collection_rename"=>{
            let old=collection_key(id)?;let n=collection_name(spec["name"].as_str().unwrap_or(""))?;
            if lib.collections.keys().any(|existing|existing!=old&&existing.eq_ignore_ascii_case(n)){return Err(invalid("An asset collection with that name already exists"));}
            let members=lib.collections.remove(old).ok_or_else(||invalid("Asset collection no longer exists"))?;
            lib.collections.insert(n.to_owned(),members);result=format!("collection:{n}");
        },
        "collection_delete"=>{
            let old=collection_key(id)?;
            lib.collections.remove(old).ok_or_else(||invalid("Asset collection no longer exists"))?;
            result=format!("collection:{old}");
        },
        _=>return Err(invalid("Unknown overlay library action")),
    }
    persist(&config,&lib)?;
    Ok(json!({"id":result,"mode":mode,"saved":true,"projectChanged":false}))
}

/// Expand saved overlay IDs once before workload validation and staging.
/// Keep the native placement path, timing, and revision checks authoritative.
pub fn needs_resolution(ops:&[Value])->bool{
    ops.iter().any(|op|op["action"]=="overlay_add"&&op["presetId"].as_str().is_some_and(|id|id.starts_with("custom:")))
}
pub fn resolve_operations(config:&Path,ops:&[Value])->Result<Vec<Value>,ApiError>{
    if !needs_resolution(ops){return Ok(ops.to_vec());}
    let lib=load(config)?;
    ops.iter().map(|op|{
        if op["action"]!="overlay_add"{return Ok(op.clone());}
        let Some(key)=op["presetId"].as_str().and_then(|id|id.strip_prefix("custom:")) else{return Ok(op.clone());};
        if op.get("layers").is_some(){return Err(invalid("Supply presetId or layers, not both"));}
        let recipe=lib.templates.get(name(key)?).ok_or_else(||invalid("Custom overlay preset not found"))?;
        super::validate_overlay_operation(recipe)?;
        if let Some(expected)=op.get("expectedTemplateRevision"){
            if expected.as_str()!=Some(super::revision(recipe).as_str()){return Err(invalid("Template changed; select its card again before applying"));}
        }
        let mut layers=recipe["layers"].as_array().ok_or_else(||invalid("Custom overlay preset has no native layers"))?.clone();
        if let Some(overrides)=op.get("templateOverrides"){
            let rows=overrides.as_array().filter(|v|(1..=96).contains(&v.len())).ok_or_else(||invalid("Invalid template overrides"))?;
            let mut seen=std::collections::BTreeSet::new();
            for row in rows{
                if !row.as_object().is_some_and(|o|o.len()==3&&o.keys().all(|k|matches!(k.as_str(),"layerIndex"|"field"|"value"))){return Err(invalid("Invalid template parameter fields"));}
                let index=row["layerIndex"].as_u64().filter(|i|*i<layers.len() as u64).ok_or_else(||invalid("Template layer index out of range"))? as usize;
                let field=row["field"].as_str().ok_or_else(||invalid("Missing template parameter field"))?;
                let value=row["value"].as_str().filter(|s|!s.is_empty()&&s.chars().count()<=2048).ok_or_else(||invalid("Invalid template parameter value"))?;
                if !seen.insert((index,field)){return Err(invalid("Duplicate template parameter override"));}
                let layer=&mut layers[index];
                match (layer["kind"].as_str(),field){
                    (Some("text"),"content"|"color"|"background"|"strokeColor")|
                    (Some("shape"),"fill"|"stroke")=>{layer[field]=json!(value);},
                    (Some("image"|"video"),"mediaId")=>{
                        if value.chars().count()>128{return Err(invalid("Invalid replacement media ID"));}
                        let obj=layer.as_object_mut().ok_or_else(||invalid("Invalid template media layer"))?;
                        obj.remove("assetId");obj.remove("gradient");obj.insert("mediaId".into(),json!(value));
                    },
                    _=>return Err(invalid("Parameter is not editable on this template layer")),
                }
            }
        }
        let mut resolved=op.clone();
        resolved.as_object_mut().ok_or_else(||invalid("Invalid overlay operation"))?.remove("presetId");
        resolved.as_object_mut().ok_or_else(||invalid("Invalid overlay operation"))?.remove("templateOverrides");
        resolved.as_object_mut().ok_or_else(||invalid("Invalid overlay operation"))?.remove("expectedTemplateRevision");
        resolved["layers"]=json!(layers);
        if op.get("parentStyle").is_some()||op.get("compoundHierarchy").is_some(){return Err(invalid("Custom overlay hierarchy and appearance come from the saved preset"));}
        if let Some(style)=recipe.get("parentStyle"){resolved["parentStyle"]=style.clone();}
        if let Some(groups)=recipe.get("compoundHierarchy"){resolved["compoundHierarchy"]=groups.clone();}
        let collapse=match op.get("asTemplate"){
            None=>false,
            Some(v)=>v.as_bool().ok_or_else(||invalid("asTemplate must be boolean"))?,
        };
        resolved.as_object_mut().ok_or_else(||invalid("Invalid overlay operation"))?.remove("asTemplate");
        let linked=op.get("linkTemplate").map(|v|v.as_bool().ok_or_else(||invalid("linkTemplate must be boolean"))).transpose()?.unwrap_or(false);
        resolved.as_object_mut().ok_or_else(||invalid("Invalid overlay operation"))?.remove("linkTemplate");
        if linked&&!collapse{return Err(invalid("Linked insertion requires asTemplate"));}
        if linked{
            resolved["templateLinkId"]=recipe["templateLinkId"].clone();
            resolved["templateLayerSlots"]=json!(concat_api::native_production::template_layer_slots(recipe,layers.len())?);
            let baseline=recipe["layers"].as_array().ok_or_else(||invalid("Missing master layers"))?.iter().map(|layer|{
                let mut paint=serde_json::Map::new();
                for key in ["color","strokeColor","background","fill","stroke"]{
                    if let Some(value)=layer.get(key){paint.insert(key.to_owned(),value.clone());}
                }
                Value::Object(paint)
            }).collect::<Vec<_>>();
            resolved["templateLinkBaseline"]=json!(baseline);
        }
        if collapse&&layers.iter().any(|layer|layer["kind"]=="text"){resolved["typographyInstance"]=json!(true);}
        if collapse&&layers.len()==1&&layers[0]["kind"]=="text"{
            // A single title is already one editable timeline clip, including when linked.
        }else if collapse{
            if layers.len()<2{return Err(invalid("A smart template requires at least two layers"));}
            if resolved["background"].as_str().is_some_and(|v|v!="original"){return Err(invalid("Replace a template background through its existing layer parameter"));}
            let indices=(0..layers.len()).collect::<Vec<_>>();
            if let Some(groups)=resolved.get_mut("compoundHierarchy").and_then(Value::as_array_mut){
                let root=groups.iter_mut().find(|g|g["layers"].as_array().is_some_and(|v|v.len()==layers.len())).ok_or_else(||invalid("Template hierarchy has no outer group"))?;
                root["collapsed"]=json!(true);
            }else{
                let mut root=json!({"layers":indices,"collapsed":true});
                if let Some(style)=resolved.as_object_mut().and_then(|o|o.remove("parentStyle")){root["style"]=style;}
                resolved["compoundHierarchy"]=json!([root]);
            }
        }
        super::validate_overlay_operation(&resolved)?;
        Ok(resolved)
    }).collect()
}



pub fn filter_availability(rows:&mut Vec<Value>,selected:&str)->Result<(),ApiError>{
    if !matches!(selected,"bundled"|"shared-library"|"project-local"|"missing"){return Err(invalid("Unknown overlay asset availability filter"));}
    rows.retain(|row|{
        if selected=="missing"{return row["availability"]=="missing"||row["integrityStatus"]=="missing";}
        row["availableIn"].as_array().is_some_and(|values|values.iter().any(|value|value.as_str()==Some(selected)))||row["availability"]==selected
    });Ok(())
}
/// Validate user-authored tags without changing their readable spelling.
fn validated_tags(value:&Value)->Result<Vec<String>,ApiError>{
    let rows=value.as_array().filter(|rows|rows.len()<=32).ok_or_else(||invalid("Tags must be an array of at most 32 strings"))?;
    let mut seen=std::collections::BTreeSet::new();
    let mut tags=Vec::with_capacity(rows.len());
    for row in rows{
        let tag=row.as_str().map(str::trim).filter(|tag|!tag.is_empty()).ok_or_else(||invalid("Tags must be non-empty strings"))?;
        if tag.chars().count()>32||tag.chars().any(char::is_control)||tag.contains(','){
            return Err(invalid("Each tag must be at most 32 characters and cannot contain commas or control characters"));
        }
        if seen.insert(tag.to_lowercase()){tags.push(tag.to_owned());}
    }
    Ok(tags)
}
/// Collection names are user-facing labels, never paths or executable identifiers.
fn collection_name(value:&str)->Result<&str,ApiError>{
    let value=value.trim();
    if value.is_empty()||value.chars().count()>80||value.chars().any(char::is_control){return Err(invalid("Collection names must be 1 to 80 printable characters"));}
    Ok(value)
}
fn collection_key(id:&str)->Result<&str,ApiError>{
    let key=id.strip_prefix("collection:").ok_or_else(||invalid("Choose an existing asset collection"))?;
    collection_name(key)
}
fn validate_collections(lib:&mut Library)->Result<(),ApiError>{
    if lib.collections.len()>COLLECTION_LIMIT{return Err(invalid("Too many asset collections"));}
    let mut normalized=BTreeMap::new();let mut names=std::collections::BTreeSet::new();
    for (raw_name,mut members) in std::mem::take(&mut lib.collections){
        let name=collection_name(&raw_name)?;
        if name!=raw_name.as_str(){return Err(invalid("Stored asset collection name is not normalized"));}
        if !names.insert(name.to_lowercase()){return Err(invalid("Duplicate asset collection names"));}
        if members.len()>COLLECTION_MEMBER_LIMIT{return Err(invalid("Asset collection has too many members"));}
        let mut seen=std::collections::BTreeSet::new();
        for id in &members{if id.trim().is_empty()||id.len()>128||id.chars().any(char::is_control){return Err(invalid("Stored asset collection contains an invalid asset ID"));}}
        members.retain(|id|seen.insert(id.clone()));normalized.insert(name.to_owned(),members);
    }
    lib.collections=normalized;Ok(())
}
pub fn collection_catalogue(lib:&Library)->Vec<Value>{
    lib.collections.iter().map(|(name,asset_ids)|json!({"id":format!("collection:{name}"),"name":name,"assetCount":asset_ids.len(),"assetIds":asset_ids})).collect()
}
pub fn filter_collection(rows:&mut Vec<Value>,lib:&Library,family:&str,selected:&str)->Result<(),ApiError>{
    if !matches!(family,"overlay"|"overlay-asset"){return Err(invalid("Collections apply only to overlay and overlay-asset catalogues"));}
    let key=selected.strip_prefix("collection:").unwrap_or(selected);let key=collection_name(key)?;
    let members=lib.collections.get(key).cloned().ok_or_else(||invalid("Asset collection not found"))?;
    rows.retain(|row|{
        let Some(raw_id)=row["id"].as_str() else{return false;};
        let id=if family=="overlay-asset"{
            if row["mediaKind"]=="video"{format!("video:{raw_id}")}else{format!("png:{raw_id}")}
        }else{raw_id.to_owned()};
        members.iter().any(|member|member==&id)
    });
    if family=="overlay-asset"{
        for member in &members{
            let (raw_id,media_kind)=if let Some(id)=member.strip_prefix("png:"){(id,"image")}
                else if let Some(id)=member.strip_prefix("video:"){(id,"video")}
                else{continue;};
            if rows.iter().any(|row|row["id"].as_str()==Some(raw_id)&&row["mediaKind"]==media_kind){continue;}
            let is_video=media_kind=="video";
            rows.push(json!({
                "id":raw_id,"name":if is_video{"Missing animated asset"}else{"Missing PNG asset"},
                "category":"Unavailable — missing","family":"overlay-asset","mediaKind":media_kind,
                "animated":is_video,"integrityStatus":"missing","thumbnailStatus":"unavailable",
                "thumbnailError":"Asset file is missing from the shared library.","thumbnailSource":"unavailable",
                "license":"Not recorded","source":"Missing shared asset","origin":"Missing shared asset",
                "availability":"missing","availableIn":[],"availableLocally":false,"localAvailability":"missing","projectLocalAvailable":false,
                "livePreviewCompatibility":"unsupported","gpuExportCompatibility":"not-verified",
                "tags":["missing","unavailable"],"layerKind":if is_video{"video"}else{"image"}
            }));
        }
    }
    Ok(())
}
fn asset_known(_config:&Path,lib:&Library,id:&str)->Result<bool,ApiError>{
    if id.len()>128||id.is_empty(){return Ok(false);}
    if let Some(asset)=id.strip_prefix("png:"){return Ok(concat_project::overlay_assets::valid_asset_id(asset));}
    if let Some(asset)=id.strip_prefix("video:"){return Ok(concat_api::native_production::valid_portable_overlay_video_id(asset));}
    if let Some(name)=id.strip_prefix("custom:"){return Ok(lib.templates.contains_key(name));}
    Ok(concat_api::native_production::overlay_catalogue(false).as_array()
        .is_some_and(|rows|rows.iter().any(|row|row["id"].as_str()==Some(id))))
}

/// Attach user tags to catalogue rows while preserving curated system tags.
/// id_prefix is png: for image assets and empty for overlays; video rows use video:.
pub fn decorate_catalogue(rows:&mut [Value],lib:&Library,id_prefix:&str){
    for row in rows{
        let Some(raw_id)=row["id"].as_str() else{continue;};
        let prefix=if row["mediaKind"]=="video"{"video:"}else{id_prefix};
        let id=format!("{prefix}{raw_id}");
        let user=lib.asset_tags.get(&id).cloned().unwrap_or_default();
        let mut tags=row["tags"].as_array().into_iter().flatten()
            .filter_map(Value::as_str).map(str::to_owned).collect::<Vec<_>>();
        let mut seen=tags.iter().map(|tag|tag.to_lowercase()).collect::<std::collections::BTreeSet<_>>();
        for tag in &user{if seen.insert(tag.to_lowercase()){tags.push(tag.clone());}}
        row["tags"]=json!(tags);
        row["userTags"]=json!(user);
    }
}


#[cfg(test)]
mod tag_tests{
    use super::*;
    #[test]
    fn user_tags_are_trimmed_deduplicated_and_bounded(){
        assert_eq!(validated_tags(&json!([" Film ","editorial","film"])).unwrap(),vec!["Film","editorial"]);
        assert!(validated_tags(&json!([""])).is_err());
        assert!(validated_tags(&json!(["tag,with,comma"])).is_err());
        assert!(validated_tags(&json!(vec!["x".repeat(33)])).is_err());
        assert!(validated_tags(&json!(vec!["tag";33])).is_err());
    }
    #[test]
    fn png_tags_persist_and_join_curated_tags_for_discovery(){
        let dir=tempfile::tempdir().unwrap();
        let spec=json!({"mode":"tags","id":"png:torn-paper","tags":[" Documentary ","paper","documentary"],"confirm":true});
        edit(dir.path(),&spec,None).unwrap();
        let lib=load(dir.path()).unwrap();
        assert_eq!(lib.asset_tags["png:torn-paper"],vec!["Documentary","paper"]);
        let mut rows=vec![json!({"id":"torn-paper","tags":["paper","editorial"]})];
        decorate_catalogue(&mut rows,&lib,"png:");
        assert_eq!(rows[0]["tags"],json!(["paper","editorial","Documentary"]));
        assert_eq!(rows[0]["userTags"],json!(["Documentary","paper"]));
    }
}


#[cfg(test)]
mod collection_tests{
    use super::*;
    #[test]
    fn named_collections_are_duplicate_safe_persistent_and_renamable(){
        let dir=tempfile::tempdir().unwrap();
        let made=edit(dir.path(),&json!({"mode":"collection_create","name":"Documentary Pack","confirm":true}),None).unwrap();
        assert_eq!(made["id"],"collection:Documentary Pack");
        let add=json!({"mode":"collection_add","id":"collection:Documentary Pack","assetId":"png:torn-paper","confirm":true});
        edit(dir.path(),&add,None).unwrap();edit(dir.path(),&add,None).unwrap();
        let lib=load(dir.path()).unwrap();assert_eq!(lib.collections["Documentary Pack"],vec!["png:torn-paper"]);
        let mut rows=vec![json!({"id":"torn-paper","mediaKind":"image"}),json!({"id":"masking-tape","mediaKind":"image"})];
        filter_collection(&mut rows,&lib,"overlay-asset","Documentary Pack").unwrap();assert_eq!(rows.len(),1);assert_eq!(rows[0]["id"],"torn-paper");
        let rename=json!({"mode":"collection_rename","id":"collection:Documentary Pack","name":"Film Pack","confirm":true});
        assert_eq!(edit(dir.path(),&rename,None).unwrap()["id"],"collection:Film Pack");
        assert_eq!(load(dir.path()).unwrap().collections["Film Pack"],vec!["png:torn-paper"]);
        edit(dir.path(),&json!({"mode":"collection_remove","id":"collection:Film Pack","assetId":"png:torn-paper","confirm":true}),None).unwrap();
        assert!(load(dir.path()).unwrap().collections["Film Pack"].is_empty());
        edit(dir.path(),&json!({"mode":"collection_delete","id":"collection:Film Pack","confirm":true}),None).unwrap();
        assert!(load(dir.path()).unwrap().collections.is_empty());
    }
    #[test]
    fn collection_names_are_bounded_and_case_insensitively_unique(){
        let dir=tempfile::tempdir().unwrap();
        assert!(edit(dir.path(),&json!({"mode":"collection_create","name":" ","confirm":true}),None).is_err());
        edit(dir.path(),&json!({"mode":"collection_create","name":"Editorial","confirm":true}),None).unwrap();
        assert!(edit(dir.path(),&json!({"mode":"collection_create","name":"editorial","confirm":true}),None).is_err());
    }
}

#[cfg(test)]
mod missing_collection_asset_tests {
    use super::*;

    #[test]
    fn collection_filter_keeps_missing_asset_members_visible() {
        let dir=tempfile::tempdir().unwrap();
        let mut lib=load(dir.path()).unwrap();
        lib.collections.insert("Recovery Pack".into(),vec![
            "png:custom-missing-png".into(),
            "video:video-missing-video-webm".into(),
        ]);
        let mut rows=Vec::new();
        filter_collection(&mut rows,&lib,"overlay-asset","Recovery Pack").unwrap();
        assert_eq!(rows.len(),2);
        assert_eq!(rows[0]["integrityStatus"],"missing");
        assert_eq!(rows[0]["mediaKind"],"image");
        assert_eq!(rows[1]["integrityStatus"],"missing");
        assert_eq!(rows[1]["mediaKind"],"video");
        assert_eq!(rows[0]["availableLocally"],false);
    }
}


#[cfg(test)]
mod availability_tests{
    use super::*;
    #[test]
    fn availability_filter_supports_multi_location_and_missing_rows(){
        let mut rows=vec![json!({"id":"a","availability":"bundled","availableIn":["bundled","project-local"]}),
            json!({"id":"b","availability":"shared-library","availableIn":["shared-library"]}),
            json!({"id":"c","availability":"project-local","availableIn":["project-local"]}),
            json!({"id":"d","availability":"missing","availableIn":[],"integrityStatus":"missing"})];
        filter_availability(&mut rows,"project-local").unwrap();
        assert_eq!(rows.iter().map(|row|row["id"].as_str().unwrap()).collect::<Vec<_>>(),vec!["a","c"]);
        let mut rows=vec![json!({"id":"a","availability":"bundled","availableIn":["bundled"]}),
            json!({"id":"d","availability":"missing","availableIn":[],"integrityStatus":"missing"})];
        filter_availability(&mut rows,"missing").unwrap();assert_eq!(rows.len(),1);assert_eq!(rows[0]["id"],"d");
        assert!(filter_availability(&mut rows,"invalid").is_err());
    }
    #[test]
    fn project_local_stable_asset_ids_can_be_saved_in_collections(){
        let dir=tempfile::tempdir().unwrap();
        edit(dir.path(),&json!({"mode":"collection_create","name":"Project Assets","confirm":true}),None).unwrap();
        edit(dir.path(),&json!({"mode":"collection_add","id":"collection:Project Assets","assetId":"png:torn-paper","confirm":true}),None).unwrap();
        assert_eq!(load(dir.path()).unwrap().collections["Project Assets"],vec!["png:torn-paper"]);
    }
}

