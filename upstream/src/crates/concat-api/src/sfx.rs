// SPDX-License-Identifier: AGPL-3.0-or-later
//! Offline CC0 SFX library: original synthesized sounds and embedded PCM WAVs.
//! Uses the existing native media import and playback path, without a new decoder.
use crate::ApiError;
use serde_json::{Value,json};
use std::fs::{self,OpenOptions};
use std::io::Write;
use std::path::{Path,PathBuf};
const RATE:u32=48000;

#[derive(Clone,Copy)]
enum Voice{Whoosh,Impact,Click,Pop,Chime,Riser,Bundled(&'static [u8],&'static str)}
#[derive(Clone,Copy)]
struct Sound{id:&'static str,name:&'static str,category:&'static str,ms:u32,gain:f64,voice:Voice}
const SOUNDS:[Sound;56]=[
    Sound{id:"sfx.whoosh",name:"Soft Whoosh",category:"Transitions",ms:520,gain:0.26,voice:Voice::Whoosh},
    Sound{id:"sfx.impact",name:"Deep Impact",category:"Impact",ms:780,gain:0.20,voice:Voice::Impact},
    Sound{id:"sfx.click",name:"Subtle Click",category:"UI",ms:95,gain:0.22,voice:Voice::Click},
    Sound{id:"sfx.pop",name:"Soft Pop",category:"Accent",ms:220,gain:0.25,voice:Voice::Pop},
    Sound{id:"sfx.chime",name:"Bright Chime",category:"Accent",ms:920,gain:0.18,voice:Voice::Chime},
    Sound{id:"sfx.riser",name:"Short Riser",category:"Transitions",ms:1500,gain:0.19,voice:Voice::Riser},
    Sound{id:"sfx.pack-whoosh-01",name:"Quick Whoosh",category:"Transitions",ms:424,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/whoosh-01.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/kit/whoosh.ogg")},
    Sound{id:"sfx.pack-whoosh-02",name:"Air Sweep 01",category:"Transitions",ms:397,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/whoosh-02.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/whoosh/fs830856.ogg")},
    Sound{id:"sfx.pack-whoosh-03",name:"Air Sweep 02",category:"Transitions",ms:588,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/whoosh-03.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/whoosh/fs810485.ogg")},
    Sound{id:"sfx.pack-whoosh-04",name:"Fast Whoosh",category:"Transitions",ms:170,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/whoosh-04.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/whoosh/fs393811.ogg")},
    Sound{id:"sfx.pack-whoosh-05",name:"Long Swoosh",category:"Transitions",ms:3999,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/whoosh-05.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/whoosh/fs-264777-swoosh.ogg")},
    Sound{id:"sfx.pack-whoosh-06",name:"Wide Swoosh",category:"Transitions",ms:2136,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/whoosh-06.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/whoosh/fs-169867-swoosh.ogg")},
    Sound{id:"sfx.pack-whoosh-07",name:"Fast Chop",category:"Transitions",ms:477,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/whoosh-07.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/whoosh/fs-127197-fast-simple-chop-5-aif.ogg")},
    Sound{id:"sfx.pack-whoosh-08",name:"Quick Air Sweep",category:"Transitions",ms:279,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/whoosh-08.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/whoosh/fs-683101-quick-woosh.ogg")},
    Sound{id:"sfx.pack-transition-01",name:"Swipe",category:"Transitions",ms:836,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/transition-01.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/transition/fs-702773-swipe-wav.ogg")},
    Sound{id:"sfx.pack-transition-02",name:"Short Swoosh",category:"Transitions",ms:301,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/transition-02.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/transition/fs-786514-swoosh-v2.ogg")},
    Sound{id:"sfx.pack-transition-03",name:"Cyberpunk Hologram",category:"Transitions",ms:1798,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/transition-03.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/transition/fs-856168-cyberpunk-glitch-hologram-tran.ogg")},
    Sound{id:"sfx.pack-transition-04",name:"Broomstick Sweep",category:"Transitions",ms:359,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/transition-04.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/transition/fs-816262-broomstick-whoosh-3-quiet-okm1.ogg")},
    Sound{id:"sfx.pack-transition-05",name:"Swipe Sequence",category:"Transitions",ms:3668,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/transition-05.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/transition/fs-850347-swipe-various.ogg")},
    Sound{id:"sfx.pack-transition-06",name:"Medium Woosh",category:"Transitions",ms:1497,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/transition-06.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/transition/fs-683096-woosh.ogg")},
    Sound{id:"sfx.pack-transition-07",name:"Digital Maximize",category:"Transitions",ms:500,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/transition-07.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/transition/kenney-interface-maximize-005.ogg")},
    Sound{id:"sfx.pack-transition-08",name:"Digital Minimize",category:"Transitions",ms:252,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/transition-08.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/transition/kenney-interface-minimize-001.ogg")},
    Sound{id:"sfx.pack-riser-01",name:"Short Build",category:"Transitions",ms:2014,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/riser-01.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/kit/riser.ogg")},
    Sound{id:"sfx.pack-riser-02",name:"Riser 02",category:"Transitions",ms:2018,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/riser-02.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/riser/fs867126.ogg")},
    Sound{id:"sfx.pack-riser-03",name:"Short Tension Riser",category:"Transitions",ms:2459,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/riser-03.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/riser/fs-685256-riser-sound-effect-short-wav.ogg")},
    Sound{id:"sfx.pack-riser-04",name:"Scary Riser 01",category:"Transitions",ms:5968,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/riser-04.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/riser/fs-396161-scary-hits-risers-001.ogg")},
    Sound{id:"sfx.pack-riser-05",name:"Scary Riser 02",category:"Transitions",ms:5978,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/riser-05.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/riser/fs-396160-scary-hits-risers-002.ogg")},
    Sound{id:"sfx.pack-riser-06",name:"Rewind",category:"Transitions",ms:5998,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/riser-06.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/riser/fs-174363-rewind.ogg")},
    Sound{id:"sfx.pack-riser-07",name:"Echo Chromatic Riser",category:"Transitions",ms:5965,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/riser-07.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/riser/fs-464250-echo-chromatic-riser-wav.ogg")},
    Sound{id:"sfx.pack-riser-08",name:"Digital Phaser Up",category:"Transitions",ms:407,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/riser-08.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/riser/kenney-digital-phaserup1.ogg")},
    Sound{id:"sfx.pack-impact-01",name:"Compact Impact",category:"Impact",ms:271,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/impact-01.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/kit/impact.ogg")},
    Sound{id:"sfx.pack-impact-02",name:"Impact 02",category:"Impact",ms:747,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/impact-02.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/impact/fs524817.ogg")},
    Sound{id:"sfx.pack-impact-03",name:"Impact 03",category:"Impact",ms:260,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/impact-03.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/impact/fs745291.ogg")},
    Sound{id:"sfx.pack-impact-04",name:"Cinematic Impact",category:"Impact",ms:3997,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/impact-04.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/impact/fs-177242-cinematic-impact.ogg")},
    Sound{id:"sfx.pack-impact-05",name:"Dramatic Hit",category:"Impact",ms:3978,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/impact-05.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/impact/fs-222517-dramatic-hit.ogg")},
    Sound{id:"sfx.pack-impact-06",name:"Soft Heavy Impact",category:"Impact",ms:527,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/impact-06.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/impact/kenney-impact-impactsoft-heavy-000.ogg")},
    Sound{id:"sfx.pack-typing-01",name:"Typing",category:"Typography",ms:3994,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/typing-01.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/typing/fs-323432-typing.ogg")},
    Sound{id:"sfx.pack-typing-02",name:"Keyboard Typing 01",category:"Typography",ms:3994,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/typing-02.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/typing/fs-79388-keyboard-typing-wav.ogg")},
    Sound{id:"sfx.pack-typing-03",name:"Digital Typing",category:"Typography",ms:1000,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/typing-03.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/typing/fs-416777-digital-typing-wav.ogg")},
    Sound{id:"sfx.pack-typing-04",name:"Data Reveal",category:"Typography",ms:2030,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/typing-04.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/typing/fs-511418-data-reveal-sound.ogg")},
    Sound{id:"sfx.pack-typing-05",name:"Keyboard Typing 02",category:"Typography",ms:3799,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/typing-05.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/typing/fs-447909-keyboard-typing.ogg")},
    Sound{id:"sfx.pack-pop-01",name:"Compact Pop",category:"Accent",ms:113,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/pop-01.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/kit/pop.ogg")},
    Sound{id:"sfx.pack-pop-02",name:"Pop 02",category:"Accent",ms:92,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/pop-02.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/pop/fs527522.ogg")},
    Sound{id:"sfx.pack-pop-03",name:"Pop 03",category:"Accent",ms:78,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/pop-03.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/pop/fs323738.ogg")},
    Sound{id:"sfx.pack-pop-04",name:"Pop 04",category:"Accent",ms:194,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/pop-04.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/pop/fs202230.ogg")},
    Sound{id:"sfx.pack-pop-05",name:"Pop In",category:"Accent",ms:208,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/pop-05.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/pop/fs-824189-pop-in-sfx.ogg")},
    Sound{id:"sfx.pack-pop-06",name:"Interface Pluck",category:"Accent",ms:97,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/pop-06.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/pop/kenney-interface-pluck-001.ogg")},
    Sound{id:"sfx.pack-click-01",name:"Compact Click",category:"UI",ms:90,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/click-01.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/kit/click.ogg")},
    Sound{id:"sfx.pack-click-02",name:"Short Tick",category:"UI",ms:21,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/click-02.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/kit/tick.ogg")},
    Sound{id:"sfx.pack-click-03",name:"Click 03",category:"UI",ms:123,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/click-03.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/click/fs788933.ogg")},
    Sound{id:"sfx.pack-click-04",name:"Click 04",category:"UI",ms:73,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/click-04.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/tick/fs528561.ogg")},
    Sound{id:"sfx.pack-click-05",name:"Click 05",category:"UI",ms:20,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/click-05.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/tick/fs721514.ogg")},
    Sound{id:"sfx.pack-chime-01",name:"Soft Bell",category:"Accent",ms:692,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/chime-01.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/ding/fs-571513-soft-notifications-bell-ding-d.ogg")},
    Sound{id:"sfx.pack-chime-02",name:"Lil Pip",category:"Accent",ms:79,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/chime-02.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/ding/fs-634690-lil-pip.ogg")},
    Sound{id:"sfx.pack-chime-03",name:"Confirmation Chime",category:"Accent",ms:537,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/chime-03.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/ding/kenney-interface-confirmation-002.ogg")},
    Sound{id:"sfx.pack-chime-04",name:"Glass Chime",category:"Accent",ms:273,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/chime-04.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/ding/kenney-interface-glass-001.ogg")},
];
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
fn wave(s:Sound)->Vec<u8>{
    if let Voice::Bundled(bytes,_)=s.voice{return bytes.to_vec();}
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
            Voice::Bundled(..)=>unreachable!(),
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
            match s.voice {
                Voice::Bundled(bytes,_)=>assert_eq!(a.as_slice(),bytes),
                _=>assert_eq!(a.len(),44+2*(RATE*s.ms/1000) as usize),
            }
            assert!(a[44..].chunks_exact(2).any(|b|b!=[0,0]));
        }
    }
}
