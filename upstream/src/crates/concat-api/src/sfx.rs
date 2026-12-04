// SPDX-License-Identifier: AGPL-3.0-or-later
//! Offline CC0 SFX library: original synthesized sounds and embedded PCM WAVs.
//! Uses the existing native media import and playback path, without a new decoder.
use crate::ApiError;
use serde_json::{Value,json};
use std::fs::{self,OpenOptions};
use std::io::Write;
use std::path::{Path,PathBuf};
use concat_export::sfx_catalogue::{Sound,Voice,SOUNDS,wave};
#[cfg(test)]
use concat_export::sfx_catalogue::RATE;
fn fail(e:impl std::fmt::Display)->ApiError{ApiError::failed(e.to_string())}
fn folder(config:&Path)->PathBuf{config.join("sfx-library-v1")}
fn sound(id:&str)->Result<Sound,ApiError>{SOUNDS.into_iter().find(|s|s.id==id).ok_or_else(||ApiError::invalid("Unknown built-in SFX ID"))}
/// Recommended gain for a built-in sound, shared by narration planning.
pub fn default_volume(id:&str)->Option<f64>{sound(id).ok().map(|s|s.gain)}
/// Catalogue duration in seconds, shared by cue planning.
pub fn duration_seconds(id:&str)->Option<f64>{sound(id).ok().map(|s|s.ms as f64/1000.0)}
fn wav_path(root:&Path,s:Sound)->PathBuf{root.join(format!("{}.wav",s.id))}
fn favorite_path(root:&Path,s:Sound)->PathBuf{root.join(format!("{}.favorite",s.id))}
fn regular(path:&Path)->bool{fs::symlink_metadata(path).is_ok_and(|m|m.is_file()&&!m.file_type().is_symlink())}
fn safe_folder(config:&Path,create:bool)->Result<Option<PathBuf>,ApiError>{
    let root=folder(config);
    match fs::symlink_metadata(&root){
        Ok(m) if m.is_dir()&&!m.file_type().is_symlink()=>{},
        Ok(_)=>return Err(ApiError::invalid("Unsafe local SFX folder")),
        Err(e) if e.kind()==std::io::ErrorKind::NotFound && !create=>return Ok(None),
        Err(e) if e.kind()==std::io::ErrorKind::NotFound=>{fs::create_dir(&root).map_err(fail)?;},
        Err(e)=>return Err(fail(e)),
    }
    let canonical=root.canonicalize().map_err(fail)?;
    if canonical.parent()!=Some(config.canonicalize().map_err(fail)?.as_path()){
        return Err(ApiError::invalid("Redirected local SFX folder"));
    }
    Ok(Some(canonical))
}
/// Read-only category, license, preview and persisted favorites catalogue.
pub fn catalogue(config:&Path)->Result<Vec<Value>,ApiError>{
    let root=safe_folder(config,false)?;
    Ok(SOUNDS.into_iter().map(|s|{
        let preview=root.as_ref().map(|r|wav_path(r,s)).filter(|p|regular(p));
        let favorite=root.as_ref().is_some_and(|r|regular(&favorite_path(r,s)));
        json!({"id":s.id,"name":s.name,"category":s.category,"durationSeconds":s.ms as f64/1000.0,
            "defaultVolume":s.gain,"favorite":favorite,"license":"CC0-1.0","source":match s.voice { Voice::Bundled(_,source)=>source, _=>"Original synthesized Concat sound" },
            "previewPath":preview,"prepareTool":"sfx_library","placementAction":"sfx_add"})
    }).collect())
}
/// Explicit local preparation or favorites update. Existing audio is never
/// overwritten; callers import the returned WAV through native media_import.
pub fn edit_library(config:&Path,spec:&Value)->Result<Value,ApiError>{
    let s=sound(spec["id"].as_str().ok_or_else(||ApiError::invalid("Missing SFX ID"))?)?;
    let mode=spec["mode"].as_str().ok_or_else(||ApiError::invalid("Missing SFX library mode"))?;
    if spec["confirm"]!=true{return Err(ApiError::invalid("Confirm local SFX library change"));}
    if !matches!(mode,"prepare"|"favorite"){return Err(ApiError::invalid("Unknown SFX library mode"));}
    if mode=="prepare"&&spec.get("favorite").is_some(){return Err(ApiError::invalid("Favorite flag is only for favorite mode"));}
    let favorite=if mode=="favorite"{Some(spec["favorite"].as_bool().ok_or_else(||ApiError::invalid("Supply favorite true or false"))?)}else{None};
    let root=safe_folder(config,true)?.ok_or_else(||ApiError::failed("SFX directory unavailable"))?;
    if let Some(value)=favorite{
        let marker=favorite_path(&root,s);
        match fs::symlink_metadata(&marker){
            Ok(m) if !m.is_file()||m.file_type().is_symlink()=>return Err(ApiError::invalid("Unsafe SFX favorite record")),
            Ok(_) if !value=>fs::remove_file(&marker).map_err(fail)?,
            Ok(_)=>{},
            Err(e) if e.kind()==std::io::ErrorKind::NotFound=>{if value{OpenOptions::new().write(true).create_new(true).open(&marker).map_err(fail)?;}},
            Err(e)=>return Err(fail(e)),
        }
        return Ok(json!({"id":s.id,"favorite":value,"uploaded":false}));
    }
    let file=wav_path(&root,s);
    let bytes=wave(s);
    match OpenOptions::new().write(true).create_new(true).open(&file){
        Ok(mut output)=>{
            if let Err(e)=output.write_all(&bytes).and_then(|_|output.sync_all()){
                drop(output);let _=fs::remove_file(&file);return Err(fail(e));
            }
        },
        Err(e) if e.kind()==std::io::ErrorKind::AlreadyExists=>{
            if !regular(&file)||fs::metadata(&file).map_err(fail)?.len()!=bytes.len() as u64||fs::read(&file).map_err(fail)?!=bytes{
                return Err(ApiError::invalid("Existing SFX file is different; not overwritten"));
            }
        },
        Err(e)=>return Err(fail(e)),
    }
    Ok(json!({"id":s.id,"file":file,"durationSeconds":s.ms as f64/1000.0,"defaultVolume":s.gain,
        "license":"CC0-1.0","uploaded":false,"next":"Import the WAV with media_import, preview with the existing media player, then use batch_edit sfx_add."}))
}

#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn all_original_sounds_are_bounded_and_deterministic(){
        for s in SOUNDS{
            let a=wave(s);
            assert_eq!(a,wave(s));assert_eq!(&a[0..4],b"RIFF");
            assert_eq!(&a[8..12],b"WAVE");
            match s.voice {
                Voice::Bundled(bytes,_)=>assert_eq!(a.as_slice(),bytes),
                _=>assert_eq!(a.len(),44+2*(RATE*s.ms/1000) as usize),
            }
            assert!(a[44..].chunks_exact(2).any(|b|b!=[0,0]));
        }
    }
}
