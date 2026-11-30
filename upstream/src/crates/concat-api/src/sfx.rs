// SPDX-License-Identifier: AGPL-3.0-or-later
//! Small original synthesized SFX library. No third-party audio, network
//! dependency, decoder or alternate audio playback engine.
//! Generated WAV assets are offered royalty-free under CC0-1.0.
use crate::ApiError;
use serde_json::{Value,json};
use std::fs::{self,OpenOptions};
use std::io::Write;
use std::path::{Path,PathBuf};
const RATE:u32=48000;

#[derive(Clone,Copy)]
enum Voice{Whoosh,Impact,Click,Pop,Chime,Riser}
#[derive(Clone,Copy)]
struct Sound{id:&'static str,name:&'static str,category:&'static str,ms:u32,gain:f64,voice:Voice}
const SOUNDS:[Sound;6]=[
    Sound{id:"sfx.whoosh",name:"Soft Whoosh",category:"Transitions",ms:520,gain:0.26,voice:Voice::Whoosh},
    Sound{id:"sfx.impact",name:"Deep Impact",category:"Impact",ms:780,gain:0.20,voice:Voice::Impact},
    Sound{id:"sfx.click",name:"Subtle Click",category:"UI",ms:95,gain:0.22,voice:Voice::Click},
    Sound{id:"sfx.pop",name:"Soft Pop",category:"Accent",ms:220,gain:0.25,voice:Voice::Pop},
    Sound{id:"sfx.chime",name:"Bright Chime",category:"Accent",ms:920,gain:0.18,voice:Voice::Chime},
    Sound{id:"sfx.riser",name:"Short Riser",category:"Transitions",ms:1500,gain:0.19,voice:Voice::Riser},
];
fn fail(e:impl std::fmt::Display)->ApiError{ApiError::failed(e.to_string())}
fn folder(config:&Path)->PathBuf{config.join("sfx-library-v1")}
fn sound(id:&str)->Result<Sound,ApiError>{SOUNDS.into_iter().find(|s|s.id==id).ok_or_else(||ApiError::invalid("Unknown built-in SFX ID"))}
/// Recommended gain for a built-in sound, shared by narration planning.
pub fn default_volume(id:&str)->Option<f64>{sound(id).ok().map(|s|s.gain)}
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
            "defaultVolume":s.gain,"favorite":favorite,"license":"CC0-1.0","source":"Original synthesized Concat sound",
            "previewPath":preview,"prepareTool":"sfx_library","placementAction":"sfx_add"})
    }).collect())
}
fn wave(s:Sound)->Vec<u8>{
    let samples=RATE*s.ms/1000;
    let data_len=samples*2;
    let mut out=Vec::with_capacity((44+data_len) as usize);
    out.extend_from_slice(b"RIFF");out.extend_from_slice(&(36+data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&RATE.to_le_bytes());out.extend_from_slice(&(RATE*2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");out.extend_from_slice(&data_len.to_le_bytes());
    let mut rng=0x6d2b79f5u32;let mut low=0.0;
    let tau=std::f64::consts::TAU;
    for i in 0..samples{
        let t=i as f64/RATE as f64;
        let x=i as f64/samples.max(1) as f64;
        rng^=rng<<13;rng^=rng>>17;rng^=rng<<5;
        let noise=(rng as f64/u32::MAX as f64)*2.0-1.0;
        low=0.94*low+0.06*noise;
        let band=noise-low;
        let v=match s.voice{
            Voice::Whoosh=>(0.58*band+0.42*low)*(std::f64::consts::PI*x).sin().powi(2),
            Voice::Impact=>0.78*(tau*(48.0*t+7.0*(1.0-(-9.0*t).exp()))).sin()*(-7.0*t).exp()+0.22*noise*(-40.0*t).exp(),
            Voice::Click=>(0.5*noise+0.5*(tau*1800.0*t).sin())*(-65.0*t).exp(),
            Voice::Pop=>(tau*(190.0*t+3.0*(1.0-(-30.0*t).exp()))).sin()*(-20.0*t).exp(),
            Voice::Chime=>((tau*660.0*t).sin()+0.42*(tau*990.0*t).sin()+0.18*(tau*1320.0*t).sin())*0.55*(-4.2*t).exp(),
            Voice::Riser=>(0.44*band+0.38*low+0.18*(tau*(180.0*t+340.0*t*t)).sin())*x.powi(2),
        };
        // Short fades ensure there is no discontinuity at the file edges.
        let envelope=(t/0.004).clamp(0.0,1.0)*((1.0-x)/0.08).clamp(0.0,1.0);
        let pcm=(v*envelope*0.76*i16::MAX as f64).clamp(i16::MIN as f64,i16::MAX as f64).round() as i16;
        out.extend_from_slice(&pcm.to_le_bytes());
    }
    out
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
            assert_eq!(a.len(),44+2*(RATE*s.ms/1000) as usize);
            assert!(a[44..].chunks_exact(2).any(|b|b!=[0,0]));
        }
    }
}
