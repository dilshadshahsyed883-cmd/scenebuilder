// SPDX-License-Identifier: AGPL-3.0-or-later
//! Shared portable editing-template storage; native recipes remain the only editing engine.
use concat_api::ApiError;
use serde_json::{Value,json};
use std::{collections::BTreeMap,fs,io::Write,path::Path};
const FILE:&str="smart-templates-v1.json";
const LIMIT:usize=128;
const MAX:usize=4*1024*1024;
fn invalid(s:&str)->ApiError{ApiError::invalid(s)}
fn fail(e:impl std::fmt::Display)->ApiError{ApiError::failed(e.to_string())}
#[derive(Default)]
struct Library{templates:BTreeMap<String,Value>,favourites:Vec<String>}
fn builtins()->Result<Vec<Value>,ApiError>{
    let mut rows:Vec<Value>=serde_json::from_str(include_str!("../../../../../tools/mcp_editing_recipes.json")).map_err(fail)?;
    // Section templates live in the same library: portable section values,
    // no clip IDs. The GUI compiles them to native commands at apply time.
    let nfl=concat_project::section_template::SectionTemplate::nfl_documentary();
    rows.push(serde_json::to_value(nfl).map_err(fail)?);
    Ok(rows)
}
pub fn is_section_template(recipe:&Value)->bool{recipe["sectionTemplate"]==true}
fn name(s:&str)->Result<&str,ApiError>{
    let s=s.trim();if s.is_empty()||s.chars().count()>128||s.chars().any(char::is_control){return Err(invalid("Invalid editing template name"));}Ok(s)
}
fn read_json(path:&Path)->Result<Option<Value>,ApiError>{
    match fs::symlink_metadata(path){
        Ok(m) if m.is_file()&&!m.file_type().is_symlink()&&m.len()<=MAX as u64=>{},
        Ok(_)=>return Err(invalid("Unsafe or oversized editing-template file")),
        Err(e) if e.kind()==std::io::ErrorKind::NotFound=>return Ok(None),
        Err(e)=>return Err(fail(e)),
    }
    let bytes=fs::read(path).map_err(fail)?;
    if bytes.len()>MAX{return Err(invalid("Editing-template file too large"));}
    serde_json::from_slice(&bytes).map(Some).map_err(fail)
}
fn load(config:&Path)->Result<Library,ApiError>{
    if let Some(raw)=read_json(&config.join(FILE))?{
        if !raw.is_object(){return Err(invalid("Invalid editing-template library"));}
        let lib=Library{
            templates:serde_json::from_value(raw["templates"].clone()).map_err(fail)?,
            favourites:serde_json::from_value(raw["favourites"].clone()).map_err(fail)?,
        };
        if lib.templates.len()>LIMIT{return Err(invalid("Too many editing templates"));}return Ok(lib);
    }
    let old=read_json(&config.join("settings.json"))?.unwrap_or_default();
    let templates=if old["smartTemplates"].is_object(){serde_json::from_value(old["smartTemplates"].clone()).map_err(fail)?}else{BTreeMap::new()};
    let favourites=if old["smartTemplateFavourites"].is_array(){serde_json::from_value(old["smartTemplateFavourites"].clone()).map_err(fail)?}else{Vec::new()};
    Ok(Library{templates,favourites})
}
fn validate(recipe:&Value)->Result<(),ApiError>{
    if is_section_template(recipe){
        let template:concat_project::section_template::SectionTemplate=
            serde_json::from_value(recipe.clone()).map_err(|e|invalid(&e.to_string()))?;
        return template.validate().map_err(|e|invalid(&e));
    }
    let args=json!({"path":"template-validation","recipe":recipe});
    let schema=super::schema("recipe_plan");
    crate::schema::check(&schema,&args,&schema,"recipe_plan").map_err(ApiError::invalid)?;
    let batch=json!({"path":"template-validation","operations":recipe["operations"]});
    let schema=super::schema("batch_edit");
    crate::schema::check(&schema,&batch,&schema,"template operations").map_err(ApiError::invalid)
}
fn find(lib:&Library,built:&[Value],id:&str)->Option<Value>{
    built.iter().find(|r|r["name"].as_str()==Some(id)).cloned().or_else(||lib.templates.get(id).cloned())
}
pub fn get(config:&Path,id:&str)->Result<Value,ApiError>{
    find(&load(config)?,&builtins()?,id).ok_or_else(||invalid("Unknown editing template"))
}
pub fn catalogue(config:&Path,settings:bool)->Result<Vec<Value>,ApiError>{
    let lib=load(config)?;let built=builtins()?;let mut rows=Vec::new();
    for (custom,recipe) in built.iter().map(|r|(false,r)).chain(lib.templates.values().map(|r|(true,r))){
        let id=recipe["name"].as_str().ok_or_else(||invalid("Invalid template name"))?;
        let section=is_section_template(recipe);
        let summary=if section{
            serde_json::from_value::<concat_project::section_template::SectionTemplate>(recipe.clone())
                .map(|t|t.summary()).unwrap_or_default()
        }else{String::new()};
        let tool=if section{"section_template"}else{"recipe_plan"};
        let mut row=json!({"id":id,"name":id,"family":"editing-template","custom":custom,"favorite":lib.favourites.iter().any(|n|n==id),"operationCount":recipe["operations"].as_array().map_or(0,Vec::len),"samplePercent":recipe["samplePercent"],"tool":tool,"sectionTemplate":section,"summary":summary});
        if settings{row["recipe"]=recipe.clone();}rows.push(row);
    }Ok(rows)
}
// Hold an OS advisory lock for the whole read/modify/write transaction.
// The lock file is persistent: removing it would race with other processes.
// The operating system releases the lock on process exit, including crashes.
fn persist(config:&Path,lib:&Library)->Result<(),ApiError>{
    let bytes=serde_json::to_vec_pretty(&json!({"templates":&lib.templates,"favourites":&lib.favourites})).map_err(fail)?;
    if bytes.len()>MAX{return Err(invalid("Editing-template library exceeds size limit"));}
    let tmp=config.join(format!(".smart-template-{}-{}.tmp",std::process::id(),std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(fail)?.as_nanos()));
    let result=(||->std::io::Result<()>{
        let mut f=fs::OpenOptions::new().create_new(true).write(true).open(&tmp)?;
        f.write_all(&bytes)?;f.sync_all()?;drop(f);fs::rename(&tmp,config.join(FILE))
    })();
    if result.is_err(){let _=fs::remove_file(&tmp);}result.map_err(fail)
}
pub fn edit(config:&Path,spec:&Value)->Result<Value,ApiError>{
    if spec["confirm"]!=true{return Err(invalid("Confirm editing-template library change"));}
    fs::create_dir_all(config).map_err(fail)?;
    let config=config.canonicalize().map_err(fail)?;
    let lock=config.join(".smart-templates-v1.lock.os");
    if let Ok(meta)=fs::symlink_metadata(&lock){
        if !meta.is_file()||meta.file_type().is_symlink(){return Err(invalid("Unsafe preset library lock"));}
    }
    let _guard=fs::OpenOptions::new().create(true).truncate(false).read(true).write(true).open(&lock).map_err(fail)?;
    _guard.try_lock().map_err(|_|invalid("Preset library is busy; retry after the current write"))?;
    let mut lib=load(&config)?;let built=builtins()?;
    let mode=spec["mode"].as_str().ok_or_else(||invalid("Missing template mode"))?;
    let id=spec["id"].as_str().unwrap_or("");let new=spec["name"].as_str().unwrap_or("");let mut result=id.to_owned();
    match mode{
        "save"|"update"=>{
            let dest=if mode=="save"{let n=name(new)?;if find(&lib,&built,n).is_some(){return Err(invalid("Template name already exists"));}n}
                else{if !lib.templates.contains_key(id){return Err(invalid("Only custom templates may be updated"));}id};
            let mut recipe=spec.get("recipe").cloned().ok_or_else(||invalid("Supply complete versioned recipe"))?;
            if !recipe.is_object(){return Err(invalid("Recipe must be an object"));}
            recipe["name"]=json!(dest);validate(&recipe)?;
            lib.templates.insert(dest.to_owned(),recipe);result=dest.to_owned();
        },
        "rename"=>{
            let dest=name(new)?;if find(&lib,&built,dest).is_some(){return Err(invalid("Template name already exists"));}
            let mut recipe=lib.templates.remove(id).ok_or_else(||invalid("Only custom templates may be renamed"))?;
            recipe["name"]=json!(dest);lib.templates.insert(dest.to_owned(),recipe);
            for n in &mut lib.favourites{if n==id{*n=dest.to_owned();}}result=dest.to_owned();
        },
        "delete"=>{if lib.templates.remove(id).is_none(){return Err(invalid("Only custom templates may be deleted"));}lib.favourites.retain(|n|n!=id);},
        "favorite"=>{if find(&lib,&built,id).is_none(){return Err(invalid("Unknown template"));}
            let old=lib.favourites.iter().any(|n|n==id);let starred=spec["favorite"].as_bool().unwrap_or(!old);
            lib.favourites.retain(|n|n!=id);if starred{lib.favourites.push(id.to_owned());}},
        _=>return Err(invalid("Unknown template library action")),
    }
    if lib.templates.len()>LIMIT{return Err(invalid("Too many editing templates"));}
    persist(&config,&lib)?;Ok(json!({"id":result,"mode":mode,"saved":true,"projectChanged":false}))
}
