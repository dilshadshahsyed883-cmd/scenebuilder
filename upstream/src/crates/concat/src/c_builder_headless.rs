// SPDX-License-Identifier: AGPL-3.0-or-later
//! Shared-folder C Builder adapter; all shot planning and native writes use the existing engine.
#![allow(missing_docs, dead_code)]
use crate::c_builder::{self, Asset, Shot};
use concat_project::planning::{Profile, MediaSelection, KeywordSelection};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fs, path::{Path, PathBuf}, collections::BTreeSet, io::Read, time::UNIX_EPOCH};

fn err(e: impl std::fmt::Display) -> String { e.to_string() }

#[cfg(windows)]
fn same_path(a: &Path, b: &Path) -> bool {
    fn normalized(path: &Path) -> String {
        let raw = path.to_string_lossy().replace('/', "\\");
        let raw = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
        raw.trim_end_matches('\\').to_lowercase()
    }
    normalized(a) == normalized(b)
}
#[cfg(not(windows))]
fn same_path(a: &Path, b: &Path) -> bool { a == b }

fn direct_dir(parent: &Path, name: &str) -> Result<PathBuf,String> {
    // Windows paths are case-insensitive by default, but Path equality is not.
    // Compare canonical paths with Windows semantics to avoid rejecting a
    // legitimate Desktop library solely because component casing differs.
    let parent = parent.canonicalize().map_err(err)?;
    let path = parent.join(name);
    let metadata = fs::symlink_metadata(&path).map_err(err)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(format!("Shared folder must be a real directory, not a link: {}", path.display()));
    }
    let actual = path.canonicalize().map_err(err)?;
    let direct_child = actual.parent().is_some_and(|actual_parent| same_path(actual_parent, &parent));
    let expected_name = actual.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(name));
    if !actual.is_dir() || !direct_child || !expected_name {
        return Err(format!(
            "Unsafe or redirected shared folder: {name} (resolved to {}; expected a direct child of {})",
            actual.display(), parent.display()
        ));
    }
    Ok(actual)
}
fn direct_file(parent:&Path,name:&str)->Result<PathBuf,String>{
    let actual=parent.join(name).canonicalize().map_err(err)?;
    if actual.parent()!=Some(parent)||!actual.is_file()
        || !actual.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(name)){
        return Err("Narration file escapes its dedicated folder".into());
    }
    Ok(actual)
}
fn story_name(name:&str)->bool {
    !name.trim().is_empty() && name.len()<=240 && !name.contains(['/', '\\', ':'])
        && name!="." && name!=".." && !name.ends_with([' ', '.'])
}

/// Supporting-media discovery for the headless C Builder. This is inventory
/// and JSON-contract work only: it does not alter timeline assembly.
fn supporting_folder(library:&Path,story:&str)->Result<Option<PathBuf>,String>{
    if !story_name(story){return Err("Invalid supporting-clips project name".into());}
    let root_path=library.join("Supporting clips");
    let meta=match fs::symlink_metadata(&root_path){
        Err(e) if e.kind()==std::io::ErrorKind::NotFound=>return Ok(None),
        Err(e)=>return Err(err(e)),Ok(m)=>m
    };
    if meta.file_type().is_symlink()||!meta.is_dir(){
        return Err("Supporting clips must be a real directory beside Narration".into());
    }
    let root=direct_dir(library,"Supporting clips")?;
    let mut found=None;
    for entry in fs::read_dir(&root).map_err(err)?{
        let entry=entry.map_err(err)?;
        if !entry.file_name().to_string_lossy().eq_ignore_ascii_case(story){continue;}
        let kind=entry.file_type().map_err(err)?;
        if kind.is_symlink()||!kind.is_dir(){return Err("Project supporting folder must be a real directory".into());}
        let actual=entry.path().canonicalize().map_err(err)?;
        if actual.parent()!=Some(root.as_path()){return Err("Supporting folder escapes its project root".into());}
        if found.replace(actual).is_some(){return Err("Ambiguous project supporting folder".into());}
    }
    Ok(found)
}
fn narration_rows(value:&Value)->Result<Vec<Value>,String>{
    let rows=crate::c_builder_input::transcript_rows(value)
        .ok_or("Expected timestamped narration segments or cues")?;
    let mut out=Vec::with_capacity(rows.len());
    for row in rows{
        let time=|name:&str|{
            let seconds_name=format!("{name}Seconds");
            let millis_name=format!("{name}Ms");
            row.get(&seconds_name).and_then(Value::as_f64)
                .or_else(||row.get(name).and_then(Value::as_f64))
                .or_else(||row.get(&millis_name).and_then(Value::as_f64).map(|value|value/1000.0))
        };
        let start=time("start").ok_or("Narration segment is missing start time")?;
        let end=time("end").ok_or("Narration segment is missing end time")?;
        let text=row.get("text").and_then(Value::as_str).ok_or("Narration segment is missing text")?;
        out.push(json!({"startSeconds":start,"endSeconds":end,"text":text,"source":row}));
    }
    Ok(out)
}
fn project_intro_revision(intro:Option<&c_builder::ProjectIntro>)->Value{
    intro.map(|intro|json!({
        "clips":intro.clips.iter().map(|clip|json!([
            &clip.asset.path,clip.asset.size,clip.asset.modified_ns,
            clip.source_start,clip.duration,clip.speed
        ])).collect::<Vec<_>>(),
        "duration":intro.duration,
        "automaticDuration":intro.automatic_duration,
        "narration":intro.narration.as_ref().map(|audio|json!([&audio.path,audio.size,audio.modified_ns])),
        "music":intro.music.as_ref().map(|audio|json!([&audio.path,audio.size,audio.modified_ns]))
    })).unwrap_or(Value::Null)
}
fn supporting_inventory(assets:&[Asset],root:&Path)->Vec<Value>{
    assets.iter().map(|a|{
        let relative=Path::new(&a.path).strip_prefix(root).unwrap_or(Path::new(&a.path));
        json!({"mediaFilename":relative.to_string_lossy().replace('\\',"/"),
            "filename":Path::new(&a.path).file_name().unwrap_or_default().to_string_lossy(),
            "kind":a.kind,"durationSeconds":a.duration,"hasAudio":a.has_audio,
            "width":a.width,"height":a.height})
    }).collect()
}
fn is_audio_path(path:&Path)->bool{
    matches!(path.extension().unwrap_or_default().to_string_lossy().to_ascii_lowercase().as_str(),
        "mp3"|"wav"|"m4a"|"aac"|"flac"|"ogg"|"opus"|"wma"|"aiff"|"aif")
}
fn audio_asset(info:&c_builder::IntroAudio,role:&str)->Asset{
    Asset{path:info.path.clone(),keyword:role.to_owned(),kind:"audio".into(),size:info.size,
        modified_ns:info.modified_ns,duration:Some(info.duration),width:None,height:None,
        frame_rate:None,frame_rate_fraction:None,video_codec:None,audio_codec:info.audio_codec.clone(),
        has_audio:true,used_count:0}
}
fn scan_audio_folder(folder:&Path,role:&str)->Result<(Vec<Asset>,usize),String>{
    let mut assets=Vec::new();let mut failures=0usize;
    let mut todo=vec![folder.to_path_buf()];
    while let Some(current)=todo.pop(){
        for entry in fs::read_dir(&current).map_err(err)?{
            let entry=entry.map_err(err)?;
            let kind=entry.file_type().map_err(err)?;
            if kind.is_symlink(){continue;}
            if kind.is_dir(){
                if !entry.file_name().to_string_lossy().eq_ignore_ascii_case("used"){
                    todo.push(entry.path());
                }
                continue;
            }
            if !kind.is_file()||!is_audio_path(&entry.path()){continue;}
            let path=entry.path().canonicalize().map_err(err)?;
            match c_builder::probe_intro_audio(&path){
                Ok(info)=>assets.push(audio_asset(&info,role)),
                Err(_)=>failures+=1,
            }
        }
    }
    assets.sort_by(|a,b|a.path.cmp(&b.path));
    Ok((assets,failures))
}
fn scan_audio_inventory(root:&Path,extra:Option<&Path>)->Result<(Vec<Asset>,usize),String>{
    let mut assets=Vec::new();let mut failures=0usize;
    for (folder,role) in [("Music","music"),("SFX","sfx"),("Audio","audio"),("Sound effects","sfx")]{
        if let Some(path)=c_builder::direct_child_dir_case_insensitive(root,folder)?{
            let (mut found,failed)=scan_audio_folder(&path,role)?;
            assets.append(&mut found);failures+=failed;
        }
    }
    if let Some(path)=extra.filter(|path|path.is_file()&&is_audio_path(path)){
        let canonical=path.canonicalize().map_err(err)?;
        if !assets.iter().any(|asset|same_path(Path::new(&asset.path),&canonical)){
            match c_builder::probe_intro_audio(&canonical){
                Ok(info)=>assets.push(audio_asset(&info,"music")),
                Err(_)=>failures+=1,
            }
        }
    }
    let mut seen=BTreeSet::new();
    assets.retain(|asset|seen.insert(asset.path.clone()));
    assets.sort_by(|a,b|a.path.cmp(&b.path));
    Ok((assets,failures))
}
fn inventory_path_key(path:&str)->String{
    #[cfg(windows)]
    {path.replace('/',"\\").trim_start_matches(r"\\?\").to_lowercase()}
    #[cfg(not(windows))]
    {path.to_owned()}
}
fn supporting_segments(value:&Value)->Result<&[Value],String>{
    value.get("segments").and_then(Value::as_array)
        .or_else(||value.get("cues").and_then(Value::as_array))
        .or_else(||value.get("sourceSegments").and_then(Value::as_array))
        .or_else(||value.as_array()).map(Vec::as_slice)
        .ok_or_else(||"Transcript must contain timestamped segments or cues".to_string())
}
fn timestamp_seconds(row:&Value,seconds:&str,millis:&str)->Option<f64>{
    row.get(seconds).and_then(Value::as_f64)
        .or_else(||row.get(millis).and_then(Value::as_f64).map(|value|value/1000.0))
}
fn supporting_anchor(placement:&Value,row:&Value,segments:&[Value],ends:&[f64],
    words:&[(f64,usize)],duration:f64)->Result<(f64,usize),String>{
    match placement["type"].as_str(){
        Some("after_segment")=>{
            let index=placement["segmentIndex"].as_u64().ok_or("placement.segmentIndex must be a zero-based integer")? as usize;
            let anchor=*ends.get(index).ok_or("Transcript segment index out of range")?;
            Ok((anchor,index))
        },
        Some("at_time")=>{
            let anchor=placement.get("anchorSeconds").or_else(||row.get("anchorSeconds"))
                .and_then(Value::as_f64).ok_or("placement.anchorSeconds is required for at_time placement")?;
            if !anchor.is_finite()||anchor<0.0||anchor>duration+0.001{return Err("Supporting anchorSeconds is outside narration duration".into());}
            let index=ends.iter().position(|end|*end>=anchor).unwrap_or_else(||segments.len().saturating_sub(1));
            Ok((anchor,index))
        },
        Some("after_word")=>{
            let index=placement.get("afterWordIndex").or_else(||placement.get("wordIndex"))
                .and_then(Value::as_u64).ok_or("placement.afterWordIndex must be a zero-based integer")? as usize;
            let (anchor,segment)=*words.get(index).ok_or("placement.afterWordIndex is outside the timestamped word list")?;
            Ok((anchor,segment))
        },
        _=>Err("placement.type must be after_segment, after_word or at_time".into())
    }
}
fn validate_supporting_json(value:&Value,duration:f64,folder:Option<&Path>,assets:&[Asset])->Result<usize,String>{
    if crate::c_builder_input::is_v2(value) {
        return crate::c_builder_input::resolve_v2(value,duration,folder,assets).map(|clips|clips.len());
    }
    let Some(raw)=value.get("supportingClips") else{return Ok(0)};
    let rows=raw.as_array().ok_or("supportingClips must be an array")?;
    if rows.len()>500{return Err("A maximum of 500 supporting clips is allowed".into());}
    if rows.is_empty(){return Ok(0);}
    if value.get("supportingClipsVersion").and_then(Value::as_u64)!=Some(1){
        return Err("supportingClipsVersion must be 1".into());
    }
    let folder=folder.ok_or("Supporting clips folder for this project was not found")?;
    let archive_root=crate::c_builder_used::supporting_archive_root(folder);
    let archived=crate::c_builder_used::archived_sources(&archive_root)?;
    let segments=supporting_segments(value)?;
    if segments.is_empty(){return Err("Transcript contains no timestamped segments".into());}
    let mut ends=Vec::with_capacity(segments.len());
    let mut previous_start=0.0f64;
    let mut words=Vec::<(f64,usize)>::new();
    for (segment_index,seg) in segments.iter().enumerate(){
        let start=timestamp_seconds(seg,"start","startMs").ok_or("Transcript segment is missing start")?;
        let end=timestamp_seconds(seg,"end","endMs").ok_or("Transcript segment is missing end")?;
        if !start.is_finite()||!end.is_finite()||start<previous_start||end<=start||end>duration+0.001{
            return Err("Transcript segment timestamps are invalid or outside narration duration".into());
        }
        previous_start=start;ends.push(end);
        if let Some(word_rows)=seg.get("words").and_then(Value::as_array){
            let mut previous_word_end=start;
            for word in word_rows{
                let word_start=timestamp_seconds(word,"start","startMs").ok_or("Narration word is missing start")?;
                let word_end=timestamp_seconds(word,"end","endMs").ok_or("Narration word is missing end")?;
                if !word_start.is_finite()||!word_end.is_finite()||word_start<start-0.001
                    ||word_end>end+0.001||word_end<=word_start||word_start<previous_word_end{
                    return Err("Narration word timestamps are invalid or outside their segment".into());
                }
                words.push((word_end,segment_index));previous_word_end=word_end;
            }
        }
    }
    let mut used_videos=BTreeSet::<String>::new();
    for (i,row) in rows.iter().enumerate(){
        let name=row.get("mediaFilename").and_then(Value::as_str).ok_or("Supporting clip missing mediaFilename")?;
        let path=Path::new(name);
        if name.trim()!=name||name.is_empty()||name.starts_with('/')||name.contains(['\\',':'])
            ||path.components().any(|c|!matches!(c,std::path::Component::Normal(_))){
            return Err(format!("Supporting clip {i} has an unsafe mediaFilename"));
        }
        if crate::c_builder_used::archived_source_matches(&archived,&folder.join(name)){continue;}
        let matches:Vec<_>=assets.iter().filter(|a|{
            Path::new(&a.path).strip_prefix(folder).ok()
                .is_some_and(|p|p.to_string_lossy().replace('\\',"/").eq_ignore_ascii_case(name))
        }).collect();
        if matches.len()!=1{return Err(format!("Supporting media missing or ambiguous: {name}"));}
        let asset=matches[0];
        if asset.kind=="video"&&!used_videos.insert(asset.path.clone()){
            return Err(format!("Supporting video is assigned more than once: {name}"));
        }
        let start=row.get("sourceStartSeconds").and_then(Value::as_f64).ok_or("Missing sourceStartSeconds")?;
        let end=row.get("sourceEndSeconds").and_then(Value::as_f64).ok_or("Missing sourceEndSeconds")?;
        if !start.is_finite()||!end.is_finite()||start<0.0||end<=start{
            return Err(format!("Invalid source range for {name}"));
        }
        if asset.kind=="video"{
            let source_duration=asset.duration.filter(|d|d.is_finite()&&*d>0.0)
                .ok_or_else(||format!("Source duration unavailable for {name}"))?;
            if end>source_duration+0.001{return Err(format!("Source end exceeds media duration: {name}"));}
        }else if asset.kind=="image"{
            if start!=0.0{return Err("Still image sourceStartSeconds must be zero".into());}
        }else{return Err(format!("Unsupported supporting media type: {name}"));}
        supporting_anchor(&row["placement"],row,segments,&ends,&words,duration)?;
    }
    Ok(rows.len())
}
fn supporting_placements(value:&Value,duration:f64,folder:Option<&Path>,assets:&[Asset])->Result<Vec<c_builder::SupportingPlacement>,String>{
    if crate::c_builder_input::is_v2(value) {
        return crate::c_builder_input::resolve_v2(value,duration,folder,assets)
            .map(|clips|clips.into_iter().map(|clip|c_builder::SupportingPlacement{
                asset:clip.asset,media_filename:clip.media_filename,
                source_start_us:clip.source_start_us,source_end_us:clip.source_end_us,
                segment_index:clip.order,anchor_us:clip.anchor_us,
            }).collect());
    }
    let Some(rows)=value.get("supportingClips").and_then(Value::as_array) else{return Ok(Vec::new())};
    if rows.is_empty(){return Ok(Vec::new());}
    let folder=folder.ok_or("Supporting folder missing")?;
    let archive_root=crate::c_builder_used::supporting_archive_root(folder);
    let archived=crate::c_builder_used::archived_sources(&archive_root)?;
    let segments=supporting_segments(value)?;
    let mut ends=Vec::with_capacity(segments.len());
    let mut words=Vec::<(f64,usize)>::new();
    for (segment_index,seg) in segments.iter().enumerate(){
        let end=timestamp_seconds(seg,"end","endMs").ok_or("Segment end missing")?;
        ends.push(end);
        if let Some(word_rows)=seg.get("words").and_then(Value::as_array){
            for word in word_rows{
                let word_end=timestamp_seconds(word,"end","endMs").ok_or("Word end missing")?;
                words.push((word_end,segment_index));
            }
        }
    }
    let duration=ends.iter().copied().fold(0.0f64,f64::max);
    let mut out=Vec::with_capacity(rows.len());
    for row in rows{
        let name=row["mediaFilename"].as_str().ok_or("mediaFilename missing")?;
        if crate::c_builder_used::archived_source_matches(&archived,&folder.join(name)){continue;}
        let asset=assets.iter().find(|a|Path::new(&a.path).strip_prefix(folder).ok()
            .is_some_and(|p|p.to_string_lossy().replace('\\',"/").eq_ignore_ascii_case(name)))
            .ok_or("Supporting asset missing")?.clone();
        let start=row["sourceStartSeconds"].as_f64().ok_or("sourceStartSeconds missing")?;
        let end=row["sourceEndSeconds"].as_f64().ok_or("sourceEndSeconds missing")?;
        let (anchor,segment_index)=supporting_anchor(&row["placement"],row,segments,&ends,&words,duration)?;
        out.push(c_builder::SupportingPlacement{asset,media_filename:name.into(),
            source_start_us:(start*1e6).round() as u64,source_end_us:(end*1e6).round() as u64,
            segment_index,anchor_us:(anchor*1e6).round() as u64});
    }
    Ok(out)
}

fn stories(dir:&Path)->Result<Vec<String>,String>{
    let mut result=Vec::new();
    for e in fs::read_dir(dir).map_err(err)? {
        let e=e.map_err(err)?; let p=e.path();
        if !e.file_type().map_err(err)?.is_file() || p.extension().and_then(|s|s.to_str())!=Some("mp3"){continue;}
        if let Some(stem)=p.file_stem().and_then(|s|s.to_str()).filter(|s|story_name(s)) {
            if direct_file(dir,&format!("{stem}.json")).is_ok(){result.push(stem.to_owned());}
        }
    }
    result.sort();result.dedup();Ok(result)
}
pub(crate) fn file_stamp(path:&Path)->Result<(u64,u64),String>{
    let m=fs::metadata(path).map_err(err)?;
    let ns=m.modified().map_err(err)?.duration_since(UNIX_EPOCH).map_err(err)?.as_nanos();
    Ok((m.len(),u64::try_from(ns).map_err(err)?))
}

pub(crate) fn verify_narration_selection(audio:&Path,duration:f64,selected_json:Option<&Path>,
    expected_audio_stamp:Option<(u64,u64)>,expected_json_signature:Option<&str>)->Result<(),String>{
    let expected=expected_audio_stamp.ok_or("Narration selection identity is missing; select the audio again")?;
    if file_stamp(audio)?!=expected{return Err("Narration audio changed after selection; reselect it before generating".into());}
    let default_json=audio.with_extension("json");
    let path=selected_json.unwrap_or(&default_json);
    match fs::symlink_metadata(path){
        Ok(meta)=>{
            if !meta.is_file()||meta.file_type().is_symlink(){return Err("Narration JSON must remain a regular file".into());}
            let parsed=crate::c_builder_intelligence::load_from_json_path(path,duration)?
                .ok_or("Narration JSON contains no usable transcript")?;
            if expected_json_signature!=Some(parsed.signature.as_str()){
                return Err("Narration JSON changed after keyword matching; select it again".into());
            }
        },
        Err(e) if e.kind()==std::io::ErrorKind::NotFound=>{
            if selected_json.is_some()||expected_json_signature.is_some(){
                return Err("Selected narration JSON is missing; select it again".into());
            }
        },
        Err(e)=>return Err(err(e)),
    }
    Ok(())
}

fn transcript(path:&Path)->Result<(Value,String),String>{
    let mut bytes=Vec::new();
    fs::File::open(path).map_err(err)?.take(16*1024*1024+1).read_to_end(&mut bytes).map_err(err)?;
    if bytes.len()>16*1024*1024 {return Err("Narration JSON exceeds 16 MiB".into());}
    let value=serde_json::from_slice(&bytes).map_err(err)?;
    Ok((value,format!("{:x}",Sha256::digest(&bytes))))
}
// Share the pure timing parser with speech without linking the speech
// runtime in the standalone C Builder source-check harness.
#[allow(dead_code)]
#[path = "../../concat-speech/src/groq_timing.rs"]
mod narration_timing;

fn opening(v:&Value, duration:f64)->Result<Value,String>{
    let rows=crate::c_builder_input::transcript_rows(v)
        .ok_or("Expected timestamped narration segments or cues")?;
    let max=(duration/3.0).floor().min(120.0);
    let mut out=Vec::new();let mut previous=0.0;let mut chars=0;
    for row in rows {
        let time=|seconds:&str,millis:&str|{let seconds_name=format!("{seconds}Seconds");
            row.get(&seconds_name).and_then(Value::as_f64).or_else(||row.get(seconds).and_then(Value::as_f64))
                .or_else(||row.get(millis).and_then(Value::as_f64).map(|v|v/1000.0))};
        let start=time("start","startMs").ok_or("Missing segment start")?;
        let end=time("end","endMs").ok_or("Missing segment end")?;
        if !start.is_finite()||!end.is_finite()||start<previous||end<=start||end>duration+2.0 {
            return Err("Invalid or unordered narration timestamps".into());
        }
        previous=start;
        if start>=max {break;}
        let text=row["text"].as_str().ok_or("Missing narration segment text")?;
        if chars+text.len()>16000||out.len()>=100{break;}
        chars+=text.len();out.push(json!({"start":start,"end":end,"text":text}));
    }
    if out.is_empty() && max>=1.0 {return Err("No timestamped opening narration available".into());}
    Ok(json!(out))
}
// Older headless projects referenced library files in place. Never move
// a source that an existing project in either the new or legacy folder still references.
pub(crate) fn existing_sources(desktop:&Path,extra_output:Option<&Path>)->Result<BTreeSet<PathBuf>,String>{
    let mut sources=BTreeSet::new();
    let mut outputs=Vec::new();
    for (parent,name) in [(desktop.to_path_buf(),"Concat"),(desktop.join("Scene builder"),"Projects"),(desktop.join("Scene builder"),"Zip and Project Folder")] {
        if name!="Concat" {
            match fs::symlink_metadata(&parent) {
                Err(e) if e.kind()==std::io::ErrorKind::NotFound=>continue,
                Err(e)=>return Err(err(e)),Ok(_)=>{}
            }
        }
        let parent=if name!="Concat"{direct_dir(desktop,"Scene builder")?}else{parent};
        match fs::symlink_metadata(parent.join(name)) {
            Err(e) if e.kind()==std::io::ErrorKind::NotFound=>continue,
            Err(e)=>return Err(err(e)),Ok(_)=>{}
        }
        outputs.push(direct_dir(&parent,name)?);
    }
    if let Some(extra)=extra_output{
        match fs::symlink_metadata(extra){
            Err(e) if e.kind()==std::io::ErrorKind::NotFound=>{},
            Err(e)=>return Err(err(e)),
            Ok(meta)=>{
                if meta.file_type().is_symlink()||!meta.is_dir(){return Err("Configured project output must be a real directory".into());}
                let actual=extra.canonicalize().map_err(err)?;
                if !outputs.contains(&actual){outputs.push(actual);}
            }
        }
    }
    for output in outputs {
        for entry in fs::read_dir(&output).map_err(err)?{
            let entry=entry.map_err(err)?;
            if !entry.file_type().map_err(err)?.is_dir(){continue;}
            let dir=entry.path();
            if dir.canonicalize().map_err(err)?!=dir{return Err("Unsafe existing project folder".into());}
            let mut manifest=dir.join("concat.json");
            if !manifest.exists(){manifest=dir.join("wolfcut.json");}
            if !manifest.exists(){continue;}
            let meta=fs::symlink_metadata(&manifest).map_err(err)?;
            if !meta.is_file()||meta.file_type().is_symlink()||meta.len()>128*1024*1024{
                return Err(format!("Cannot safely inspect existing project: {}",dir.display()));
            }
            let mut bytes=Vec::new();
            fs::File::open(&manifest).map_err(err)?.take(128*1024*1024+1).read_to_end(&mut bytes).map_err(err)?;
            if bytes.len()>128*1024*1024{return Err("Existing project manifest too large".into());}
            let doc:Value=serde_json::from_slice(&bytes).map_err(err)?;
            let media=doc["media"].as_array().ok_or("Existing project missing media table")?;
            for item in media{
                if let Some(raw)=item["path"].as_str().filter(|s|!s.is_empty()){
                    let p=PathBuf::from(raw);
                    let p=if p.is_absolute(){p}else{dir.join(p)};
                    match p.canonicalize(){
                        Ok(p)=>{sources.insert(p);},
                        Err(e) if e.kind()==std::io::ErrorKind::NotFound=>{},
                        Err(e)=>return Err(err(e)),
                    }
                }
            }
        }
    }
    Ok(sources)
}
fn assert_asset(asset:&Asset,root:&Path)->Result<(),String>{
    let path=Path::new(&asset.path);
    if path.canonicalize().map_err(err)?!=path || !path.starts_with(root)
        || file_stamp(path)?!=(asset.size,asset.modified_ns) {
        return Err("Media inventory changed; inspect again".into());
    }
    Ok(())
}
struct Scratch(PathBuf);
impl Scratch {
    fn create()->Result<Self,String>{
        let p=std::env::temp_dir().join(format!("concat-cbuilder-{}-{}",std::process::id(),c_builder::random_seed()));
        fs::create_dir(&p).map_err(err)?;Ok(Self(p))
    }
}
impl Drop for Scratch {fn drop(&mut self){let _=fs::remove_dir_all(&self.0);}}


 // Use the same portable conversion and source-bound sidecar writer in GUI
 // and shared-folder headless C Builder.
 fn portable_narration(value:Value,duration:f64)->Result<Value,String>{
    let duration_ms=(duration*1000.0).round() as u64;
    let normalized=crate::c_builder_input::transcript_payload(&value);
    let mut portable=narration_timing::import_transcript(&normalized,duration_ms)?;
    portable["timeBase"]=json!("source-clip-playback-ms");
    portable["durationMs"]=json!(duration_ms);
    Ok(portable)
 }
 pub(crate) struct PreparedNarration {
    audio_stamp:(u64,u64),
    portable:Value,
    input:PathBuf,
    transcript_hash:String,
    duration:f64,
 }
 impl PreparedNarration {
    pub(crate) fn optional_for_audio(audio:&Path,duration:f64)->Result<Option<Self>,String>{
        Self::optional_for_json(audio,None,duration)
    }
    pub(crate) fn optional_for_json(audio:&Path,selected:Option<&Path>,duration:f64)->Result<Option<Self>,String>{
        let path=selected.map(Path::to_path_buf).unwrap_or_else(||audio.with_extension("json"));
        if path==audio {return Ok(None);}
        let meta=match fs::symlink_metadata(&path){
            Err(e) if e.kind()==std::io::ErrorKind::NotFound && selected.is_none()=>return Ok(None),
            Err(e)=>return Err(if e.kind()==std::io::ErrorKind::NotFound{"Selected narration JSON was not found".into()}else{err(e)}),Ok(m)=>m,
        };
        if !meta.is_file()||meta.file_type().is_symlink(){
            return Err("Narration sidecar must be a regular JSON file".into());
        }
        let audio_stamp=file_stamp(audio)?;
        let (value,transcript_hash)=transcript(&path)?;
        let portable=portable_narration(value,duration)?;
        if file_stamp(audio)?!=audio_stamp{return Err("Narration audio changed during preparation".into());}
        Ok(Some(Self{audio_stamp,portable,input:path,transcript_hash,duration}))
    }
    pub(crate) fn write(self,audio:&Path,project:&Path,source_clip_id:&str,
        supporting:Option<&c_builder::SupportingAssembly>)->Result<(),String>{
        if file_stamp(audio)?!=self.audio_stamp{return Err("Narration audio changed during generation".into());}
        if transcript(&self.input)?.1!=self.transcript_hash{return Err("Narration JSON changed during generation".into());}
        if let Some(plan)=supporting{
            let first=source_clip_id.strip_prefix('c').and_then(|value|value.parse::<usize>().ok())
                .ok_or("Invalid first narration clip ID")?;
            if plan.narration_parts.is_empty(){return Err("Supporting timeline contains no narration parts".into());}
            for (index,part) in plan.narration_parts.iter().enumerate(){
                let clip_id=format!("c{}",first+index);
                let part_duration=part.duration_us as f64/1_000_000.0;
                let source_start=part.source_start_us as f64/1_000_000.0;
                let projected=narration_timing::import_transcript_window(
                    &self.portable,self.duration,source_start,part_duration,1.0)?;
                if projected["cues"].as_array().is_some_and(|cues|!cues.is_empty()){
                    write_bound_sidecar(projected.clone(),self.audio_stamp,project,&clip_id,
                        &format!("narration.{clip_id}.captions.json"))?;
                    if index==0{
                        write_bound_sidecar(projected,self.audio_stamp,project,&clip_id,"narration.captions.json")?;
                    }
                }
            }
            Ok(())
        }else{
            write_bound_sidecar(self.portable,self.audio_stamp,project,source_clip_id,"narration.captions.json")
        }
    }
 }
 fn write_bound_sidecar(mut portable:Value,audio_stamp:(u64,u64),project:&Path,source_clip_id:&str,filename:&str)->Result<(),String>{
            let fields=portable.as_object_mut().ok_or("Expected portable narration object")?;
            fields.remove("sourceBinding");
            fields.insert("sourceClipId".into(),json!(source_clip_id));
            fields.insert("builderAudioStamp".into(),json!({"bytes":audio_stamp.0,"modifiedNs":audio_stamp.1}));
            let bytes=serde_json::to_vec(&portable).map_err(err)?;
            let destination=project.join(filename);
            let mut file=fs::OpenOptions::new().create_new(true).write(true).open(&destination).map_err(err)?;
            use std::io::Write;
            if let Err(e)=file.write_all(&bytes).and_then(|_|file.sync_all()){
                drop(file);let _=fs::remove_file(&destination);return Err(err(e));
            }

    Ok(())
 }

pub struct Snapshot {
    package:Option<crate::c_builder_package::ProjectPackage>,
    desktop:PathBuf, library:PathBuf, media:PathBuf, intro:Option<PathBuf>, project_intro:Option<c_builder::ProjectIntro>,
    supporting:Option<PathBuf>, supporting_assets:Vec<Asset>, supporting_assigned:usize,
    narration:PathBuf, json_path:PathBuf, audio_stamp:(u64,u64), transcript_hash:String, story:String,
    duration:f64, opening:Value, normalization:Value, narration_segments:Vec<Value>,
    project_intro_revision:Value,
    assets:Vec<Asset>, intros:Vec<Asset>, audio_assets:Vec<Asset>,
    intro_settings:c_builder::ProjectIntroSettings, revision:String,
    failures:usize, profile:Profile,
    alignment:Option<crate::c_builder_intelligence::KeywordAlignment>,
    rules_signature:String,
    music_source:Value,
    timeline_ready:bool,
    readiness_issues:Vec<String>,
}
impl Snapshot {
    pub fn inspect(desktop:&Path,story:Option<&str>)->Result<(Option<Self>,Value),String>{
        let desktop=desktop.canonicalize().map_err(err)?;
        let library=direct_dir(&desktop,"Scene builder")?;
        let media=direct_dir(&library,"clips")?;
        let narr=direct_dir(&library,"Narration")?;
        let names=stories(&narr)?;
        let story=match story {
            Some(s) if names.iter().any(|n|n==s)=>s.to_owned(),
            Some(_)=>return Err("Choose an exact listed MP3/JSON story name".into()),
            None if names.len()==1=>names[0].clone(),
            None=>return Ok((None,json!({"stories":names,"selectionRequired":true}))),
        };
        let narration=direct_file(&narr,&format!("{story}.mp3"))?;
        let json_path=direct_file(&narr,&format!("{story}.json"))?;
        let audio_stamp=file_stamp(&narration)?;
        let duration=c_builder::narration_seconds(&narration)?;
        if duration>86400.0 {return Err("Narration exceeds 24 hours".into());}
        let (transcript_value,transcript_hash)=transcript(&json_path)?;
        let narration_segments=narration_rows(&transcript_value)?;
        // Validate every cue and word before announcing timeline readiness.
        let normalized=portable_narration(transcript_value,duration)?;
        let normalization=normalized["normalization"].clone();
        let opening=opening(&normalized,duration)?;
        let intro_settings=c_builder::load_project_intro_settings(&library)?;
        let project_intro=c_builder::load_project_intro(&desktop,&story,intro_settings)?;
        let supporting=supporting_folder(&library,&story)?;
        let intro=match fs::symlink_metadata(library.join("intro")) {
            Ok(_)=>Some(direct_dir(&library,"intro")?),
            Err(e) if e.kind()==std::io::ErrorKind::NotFound=>None,
            Err(e)=>return Err(err(e)),
        };
        let scratch=Scratch::create()?;
        let mut normal=c_builder::scan(&media,&scratch.0.join("normal.json"),|_,_|{})?;
        let (mut intros,failures)=if let Some(root)=&intro {
            let r=c_builder::scan_intro_root(root,&scratch.0.join("intro.json"),|_,_|{})?;
            (r.assets, r.failures.len())
        }else{(Vec::new(),0)};
        let (mut supporting_assets,supporting_failures)=if let Some(root)=&supporting {
            let r=c_builder::scan(root,&scratch.0.join("supporting.json"),|_,_|{})?;
            (r.assets,r.failures.len())
        }else{(Vec::new(),0)};
        let protected=existing_sources(&desktop,None)?;
        normal.assets.retain(|a|!protected.contains(Path::new(&a.path)));
        intros.retain(|a|!protected.contains(Path::new(&a.path)));
        supporting_assets.retain(|a|!protected.contains(Path::new(&a.path)));
        if let Some(project_intro)=project_intro.as_ref(){
            let fixed_intro_paths:BTreeSet<_>=project_intro.clips.iter().map(|clip|clip.asset.path.as_str()).collect();
            intros.retain(|asset|!fixed_intro_paths.contains(asset.path.as_str()));
        }
        let supporting_assigned=validate_supporting_json(&transcript(&json_path)?.0,duration,supporting.as_deref(),&supporting_assets)?;
        for a in &normal.assets{assert_asset(a,&media)?;}
        if let Some(root)=&intro{for a in &intros{assert_asset(a,root)?;}}
        if let Some(root)=&supporting{for a in &supporting_assets{assert_asset(a,root)?;}}
        let project_intro_revision=project_intro_revision(project_intro.as_ref());
        let music_source=c_builder::background_music_source(&desktop);
        let extra_music=music_source["path"].as_str().map(PathBuf::from);
        let (mut audio_assets,audio_failures)=scan_audio_inventory(&library,extra_music.as_deref())?;
        if let Some(intro)=project_intro.as_ref(){
            for (audio,role) in [(intro.narration.as_ref(),"project_intro_narration"),(intro.music.as_ref(),"project_intro_music")]{
                if let Some(audio)=audio{
                    let asset=audio_asset(audio,role);
                    if !audio_assets.iter().any(|existing|same_path(Path::new(&existing.path),Path::new(&asset.path))){
                        audio_assets.push(asset);
                    }
                }
            }
        }
        let learned=crate::c_builder::load_intelligence_rules(&library)?;
        let rules_signature=format!("{:x}",Sha256::digest(serde_json::to_vec(&learned).map_err(err)?));
        let revision=format!("{:x}",Sha256::digest(serde_json::to_vec(&json!([
            story,audio_stamp,transcript_hash,&normal.assets,&intros,&supporting,&supporting_assets,&audio_assets,
            project_intro_revision,&intro_settings,&music_source,&rules_signature,c_builder::BackgroundMusicSettings::default(),c_builder::random_seed()
        ])).map_err(err)?));
        let analysis=crate::c_builder_intelligence::load_for_audio(&narration,duration)?;
        // Match once during inspection and retain the immutable result for the
        // generation request; large narration sidecars should not be rescanned.
        let alignment=analysis.as_ref().map(|parsed|
            crate::c_builder_intelligence::match_assets(parsed,&normal.assets));
        let mut profile=Profile::default();
        if let Some(alignment)=alignment.as_ref() {
            // Headless MCP uses the same learned keyword preferences as the GUI.
            let mut state=crate::c_builder::State {
                assets:normal.assets.clone(),
                learned_image_rules:learned.images,
                learned_video_rules:learned.videos,
                learned_videos_enabled:learned.videos_enabled,
                ..Default::default()
            };
            state.apply_narration_alignment(alignment.clone())?;
            profile=Profile::from_json(&state.profile_json)?;
        } else {
            crate::c_builder_intelligence::prepare_profile_with_alignment(&mut profile,None,30)?;
        }
        let mut readiness_issues=Vec::new();
        let intro_pool=(!intros.is_empty()).then_some(intros.as_slice());
        match crate::c_builder_intelligence::plan_profile(&normal.assets,intro_pool,duration,"","",&profile,alignment.as_ref()){
            Ok((base,_))=>{
                let input_value=crate::c_builder_input::transcript_payload(&transcript(&json_path)?.0);
                let placements=supporting_placements(&input_value,duration,supporting.as_deref(),&supporting_assets)?;
                if !placements.is_empty(){
                    if let Err(error)=c_builder::assemble_supporting_clips(&base,duration,&placements){readiness_issues.push(error);}
                }
            },
            Err(error)=>readiness_issues.push(error),
        }
        let timeline_ready=readiness_issues.is_empty();
        let s=Self{package:None,desktop,library,media,intro,project_intro,supporting,supporting_assets,supporting_assigned,
            narration,json_path,audio_stamp,transcript_hash,story,duration,opening,normalization,narration_segments,project_intro_revision,
            assets:normal.assets,intros,audio_assets,intro_settings,revision,failures:failures+supporting_failures+normal.failures.len()+audio_failures,profile,alignment,rules_signature,music_source,
            timeline_ready,readiness_issues};
        let page=s.page(0,0,0)?;Ok((Some(s),page))
    }
    pub fn inspect_package(desktop:&Path,root:&Path)->Result<(Option<Self>,Value),String>{
        let desktop=desktop.canonicalize().map_err(err)?;
        let library=direct_dir(&desktop,"Scene builder")?;
        let scratch=Scratch::create()?;
        let package=crate::c_builder_package::ProjectPackage::load(root,None,&scratch.0)?;
        let media=package.clips_folder.clone().ok_or("Project folder is missing Clips/")?;
        let duration=package.duration();
        let mut normal=c_builder::scan(&media,&scratch.0.join("normal.json"),|_,_|{})?;
        let protected=existing_sources(&desktop,None)?;
        normal.assets.retain(|asset|!protected.contains(Path::new(&asset.path)));
        let learned=c_builder::load_intelligence_rules(&library)?;
        let rules_signature=format!("{:x}",Sha256::digest(serde_json::to_vec(&learned).map_err(err)?));
        let intro_settings=c_builder::load_project_intro_settings(&library)?;
        let project_intro=package.intro(intro_settings)?;
        let project_intro_revision=project_intro_revision(project_intro.as_ref());
        let audio_root=package.root.as_deref().unwrap_or(root);
        let music_source=package.music_source();
        let extra_music=music_source["path"].as_str().map(PathBuf::from);
        let (mut audio_assets,audio_failures)=scan_audio_inventory(audio_root,extra_music.as_deref())?;
        if let Some(intro)=project_intro.as_ref(){
            for (audio,role) in [(intro.narration.as_ref(),"project_intro_narration"),(intro.music.as_ref(),"project_intro_music")]{
                if let Some(audio)=audio{
                    let asset=audio_asset(audio,role);
                    if !audio_assets.iter().any(|existing|same_path(Path::new(&existing.path),Path::new(&asset.path))){
                        audio_assets.push(asset);
                    }
                }
            }
        }
        // Keep inspection independent of optional music. An ambiguous Music/
        // folder is reported only if music is enabled when generating.
        let alignment=package.analysis.as_ref().map(|analysis|crate::c_builder_intelligence::match_assets(analysis,&normal.assets));
        let mut state=c_builder::State{assets:normal.assets.clone(),profile_json:package.planning.clone().unwrap_or_default(),
            learned_image_rules:learned.images,learned_video_rules:learned.videos,learned_videos_enabled:learned.videos_enabled,..Default::default()};
        if let Some(alignment)=alignment.as_ref(){state.apply_narration_alignment(alignment.clone())?;}
        let mut profile=if state.profile_json.is_empty(){Profile::default()}else{Profile::from_json(&state.profile_json)?};
        profile.video_intro_seconds=0;
        crate::c_builder_intelligence::prepare_profile_with_alignment(&mut profile,alignment.as_ref(),30)?;
        let mut readiness_issues=Vec::new();
        match crate::c_builder_intelligence::plan_profile(&normal.assets,None,duration,"","",&profile,alignment.as_ref()){
            Ok((mut shots,_))=>{
                if let Err(error)=package.apply_video_speeds(&mut shots,&normal.assets){readiness_issues.push(error);}
                else if let Err(error)=package.assemble(&shots){readiness_issues.push(error);}
            },
            Err(error)=>readiness_issues.push(error),
        }
        let opening=package.analysis.as_ref().map(|analysis|Value::Array(analysis.segments.iter().take(100).map(|s|json!({"start":s.start_us as f64/1e6,"end":s.end_us as f64/1e6,"text":s.text})).collect())).unwrap_or_else(||json!([]));
        let narration_segments=package.analysis.as_ref().map(|analysis|analysis.segments.iter().map(|segment|json!({
            "segmentId":segment.id,"startSeconds":segment.start_us as f64/1e6,
            "endSeconds":segment.end_us as f64/1e6,"text":segment.text
        })).collect()).unwrap_or_default();
        let narration=package.sections[0].source.path.clone();
        let json_path=package.manifest.clone().or_else(||package.sections[0].transcript.clone()).unwrap_or_else(||narration.clone());
        let audio_stamp=file_stamp(&narration)?;
        let supporting=package.supporting_folder.clone();
        let mut supporting_assets=if let Some(folder)=supporting.as_deref(){
            c_builder::scan(folder,&scratch.0.join("supporting-inventory.json"),|_,_|{})?.assets
        }else{Vec::new()};
        supporting_assets.retain(|asset|!protected.contains(Path::new(&asset.path)));
        let supporting_assigned=package.placements.len();
        let revision=format!("{:x}",Sha256::digest(format!("{package:?}{:?}{music_source}{rules_signature}{project_intro_revision}{audio_assets:?}{supporting_assets:?}",normal.assets).as_bytes()));
        let snapshot=Self{story:package.name.clone(),package:Some(package),desktop,library,media,intro:None,project_intro,
            supporting,supporting_assets,supporting_assigned,narration,json_path,audio_stamp,transcript_hash:String::new(),duration,
            opening,normalization:json!({}),narration_segments,project_intro_revision,assets:normal.assets,intros:Vec::new(),audio_assets,intro_settings,revision,failures:normal.failures.len()+audio_failures,
            profile,alignment,rules_signature,music_source,timeline_ready:readiness_issues.is_empty(),readiness_issues};
        let page=snapshot.page(0,0,0)?;Ok((Some(snapshot),page))
    }
    pub fn package_root(&self)->Option<&Path>{self.package.as_ref().and_then(|p|p.root.as_deref())}
    pub fn story(&self)->&str{&self.story}
    fn narration_sources(&self)->Vec<c_builder::NarrationSource>{
        self.package.as_ref().map(|package|package.sources()).unwrap_or_else(||vec![c_builder::NarrationSource{
            path:self.narration.clone(),offset_us:0,duration_us:(self.duration*1_000_000.0).round().max(0.0) as u64
        }])
    }
    fn timeline_template(&self)->Value{
        let mut project=concat_project::model::Project::new();
        let sources=self.narration_sources();
        let mut clips=Vec::new();
        for (index,source) in sources.iter().enumerate(){
            let media_id=format!("cb-narration-{}",index+1);
            let name=source.path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let duration=source.duration_us as f64/1_000_000.0;
            project.media.push(concat_project::model::MediaItem{
                id:media_id.clone(),path:source.path.to_string_lossy().into_owned(),name:name.clone(),
                duration:Some(duration),kind:concat_project::model::MediaKind::Audio,has_audio:true,
                ..Default::default()
            });
            let mut clip=concat_project::model::Clip::blank(
                format!("c1s{}",index+1),"T3",concat_project::model::ClipKind::Audio,
                name,source.offset_us as f64/1_000_000.0,duration
            );
            clip.media_id=media_id;
            clip.extra.insert("captionRole".into(),json!("narration"));
            clips.push(std::sync::Arc::new(clip));
        }
        {
            let timeline=project.active_mut();
            timeline.name="Main Timeline".into();
            timeline.video.width=1920;
            timeline.video.height=1080;
            timeline.video.rate_num=30;
            timeline.video.rate_den=1;
            timeline.clips=clips;
        }
        let settings=concat_project::doc::DocumentSettings{
            name:self.story.clone(),width:1920,height:1080,rate_num:30,rate_den:1
        };
        concat_project::doc::to_document(&settings,&project)
    }
    pub fn page(&self,offset:usize,media_offset:usize,narration_offset:usize)->Result<Value,String>{
        if offset>self.intros.len(){return Err("Invalid intro inventory offset".into());}
        let intro_rows:Vec<_>=self.intros.iter().enumerate().skip(offset).take(100).map(|(id,a)|json!({
            "id":id,"filename":Path::new(&a.path).file_name().unwrap_or_default().to_string_lossy(),
            "keyword":a.keyword,"durationSeconds":a.duration
        })).collect();
        let intro_next=offset+intro_rows.len();
        let supporting_rows=self.supporting.as_ref()
            .map(|root|supporting_inventory(&self.supporting_assets,root)).unwrap_or_default();

        let mut inventory=Vec::<Value>::new();
        let mut seen=BTreeSet::<String>::new();
        let mut add_asset=|library:&str,asset:&Asset|{
            let key=inventory_path_key(&asset.path);
            if seen.insert(key){
                inventory.push(json!({
                    "assetId":crate::c_builder_timeline::asset_id(asset),
                    "library":library,
                    "filename":Path::new(&asset.path).file_name().unwrap_or_default().to_string_lossy(),
                    "path":asset.path,"kind":asset.kind,"durationSeconds":asset.duration,
                    "width":asset.width,"height":asset.height,"frameRate":asset.frame_rate,
                    "frameRateFraction":asset.frame_rate_fraction,"videoCodec":asset.video_codec,
                    "audioCodec":asset.audio_codec,"hasAudio":asset.has_audio,
                    "sizeBytes":asset.size,"modifiedNs":asset.modified_ns,"keyword":asset.keyword,
                    "usedCount":asset.used_count
                }));
            }
        };
        for asset in &self.assets{add_asset("main",asset);}
        for asset in &self.supporting_assets{add_asset("supporting",asset);}
        for asset in &self.intros{add_asset("intro",asset);}
        for asset in &self.audio_assets{add_asset(&asset.keyword,asset);}
        if let Some(intro)=&self.project_intro{
            for clip in &intro.clips{add_asset("project_intro",&clip.asset);}
        }
        inventory.sort_by(|a,b|{
            a["library"].as_str().cmp(&b["library"].as_str())
                .then_with(||a["filename"].as_str().cmp(&b["filename"].as_str()))
        });
        let inventory_count=inventory.len();
        if media_offset>inventory_count{return Err("Invalid media inventory offset".into());}
        let media_rows:Vec<_>=inventory.iter().skip(media_offset).take(50).cloned().collect();
        let media_next=media_offset+media_rows.len();

        let narration_count=self.narration_segments.len();
        if narration_offset>narration_count{return Err("Invalid narration inventory offset".into());}
        let narration_rows:Vec<_>=self.narration_segments.iter().skip(narration_offset).take(100).cloned().collect();
        let narration_next=narration_offset+narration_rows.len();
        let narration_sources=self.narration_sources();
        let ai_timeline_ready=!narration_sources.is_empty()
            &&narration_sources.iter().all(|source|source.duration_us>0&&source.path.is_file());

        let mut result=json!({"revision":self.revision,"story":self.story,"durationSeconds":self.duration,
            "projectRoot":self.package_root(),"sectionCount":self.package.as_ref().map_or(1,|p|p.sections.len()),
            "musicSettings":c_builder::BackgroundMusicSettings::default(),"musicSource":self.music_source,
            "introSettings":self.intro_settings,
            "supportingFolder":self.supporting,"supportingClips":supporting_rows,
            "supportingCount":self.supporting_assets.len(),"assignedSupportingClipCount":self.supporting_assigned,
            "supportingImages":self.supporting_assets.iter().filter(|a|a.kind=="image").count(),
            "supportingVideos":self.supporting_assets.iter().filter(|a|a.kind=="video").count(),
            "maxIntroSeconds":(self.duration/3.0).floor(),"opening":self.opening,
            "normalization":self.normalization,"timelineGenerationReady":self.timeline_ready,
            "legacyPlannerReady":self.timeline_ready,"aiTimelineReady":ai_timeline_ready,
            "readinessIssues":self.readiness_issues,
            "projectIntro":self.project_intro.as_ref().map(|intro|json!({
                "durationSeconds":intro.duration(),"automaticDurationSeconds":intro.automatic_duration,
                "videoCount":intro.clips.iter().map(|clip|clip.asset.path.as_str()).collect::<BTreeSet<_>>().len(),
                "clipSegmentCount":intro.clips.len(),
                "hasNarration":intro.narration.is_some(),"hasMusic":intro.music.is_some()
            })),
            "introVideos":intro_rows,"introCount":self.intros.len(),
            "nextOffset":if intro_next<self.intros.len(){Some(intro_next)}else{None},
            "normalImages":self.assets.iter().filter(|a|a.kind=="image").count(),
            "normalVideos":self.assets.iter().filter(|a|a.kind=="video").count(),
            "audioAssetCount":self.audio_assets.len(),"probeFailures":self.failures,
            "mediaInventory":media_rows,"mediaInventoryCount":inventory_count,
            "mediaInventoryOffset":media_offset,
            "mediaInventoryNextOffset":if media_next<inventory_count{Some(media_next)}else{None},
            "narrationSources":narration_sources.iter().map(|source|json!({
                "path":source.path,"offsetSeconds":source.offset_us as f64/1e6,
                "durationSeconds":source.duration_us as f64/1e6
            })).collect::<Vec<_>>(),
            "narrationSegments":narration_rows,"narrationSegmentCount":narration_count,
            "narrationOffset":narration_offset,
            "narrationNextOffset":if narration_next<narration_count{Some(narration_next)}else{None}});
        if offset==0&&media_offset==0&&narration_offset==0{
            result["timelineTemplate"]=self.timeline_template();
            result["timelinePlanSchema"]=json!("concat.cbuilder.timeline-plan");
            result["timelinePlanVersion"]=json!(1);
        }
        Ok(result)
    }
    pub fn generate(&self,revision:&str,seconds:u32,ids:&[usize],profile:Option<Profile>,music_settings:Option<c_builder::BackgroundMusicSettings>,timeline_plan:Option<Value>)->Result<Value,String>{
        if revision!=self.revision{return Err("Stale builder revision; inspect again".into());}
        if let Some(plan)=timeline_plan{return self.generate_timeline_plan(revision,plan);}
        if !self.timeline_ready{return Err(format!("Timeline is not ready: {}",self.readiness_issues.join("; ")));}
        let library=self.library.as_path();
        if crate::c_builder::load_project_intro_settings(library)?!=self.intro_settings {
            return Err("Project intro settings changed; inspect again".into());
        }
        let current_project_intro=match self.package.as_ref(){
            Some(package)=>package.intro(self.intro_settings)?,
            None=>crate::c_builder::load_project_intro(&self.desktop,&self.story,self.intro_settings)?,
        };
        if project_intro_revision(current_project_intro.as_ref())!=self.project_intro_revision {
            return Err("Project intro media or layout changed; inspect again".into());
        }
        let current_rules=crate::c_builder::load_intelligence_rules(library)?;
        let current_rules_signature=format!("{:x}",Sha256::digest(serde_json::to_vec(&current_rules).map_err(err)?));
        if current_rules_signature!=self.rules_signature {
            return Err("C Builder learned keyword preferences changed; inspect again".into());
        }
        let music_settings=music_settings.unwrap_or_default().validate_for_use()?;
        let current_music=self.package.as_ref().map(|p|p.music_source()).unwrap_or_else(||c_builder::background_music_source(&self.desktop));
        crate::c_builder_package::validate_music_source_if_enabled(music_settings.enabled,&current_music)?;
        if music_settings.enabled && current_music!=self.music_source {
            return Err("Music changed; inspect again".into());
        }
        let (value,hash)=if let Some(package)=self.package.as_ref(){
            package.verify()?;(Value::Null,String::new())
        }else{
            if self.narration.canonicalize().map_err(err)?!=self.narration||file_stamp(&self.narration)?!=self.audio_stamp
                ||self.json_path.canonicalize().map_err(err)?!=self.json_path||transcript(&self.json_path)?.1!=self.transcript_hash{return Err("Narration changed; inspect again".into());}
            let (value,hash)=transcript(&self.json_path)?;
            if hash!=self.transcript_hash{return Err("Narration JSON changed; inspect again".into());}
            if validate_supporting_json(&value,self.duration,self.supporting.as_deref(),&self.supporting_assets)?!=self.supporting_assigned{return Err("Supporting JSON changed; inspect again".into());}
            (value,hash)
        };
        for a in &self.assets{assert_asset(a,&self.media)?;} if let Some(root)=&self.intro{for a in &self.intros{assert_asset(a,root)?;}}
        if let Some(root)=&self.supporting{for a in &self.supporting_assets{assert_asset(a,root)?;}}
        let explicit_profile=profile.is_some();
        let explicit_selection=profile.as_ref().is_some_and(|value|value.media_selection.is_some());
        let mut p=profile.unwrap_or_else(||self.profile.clone());
        let alignment=self.alignment.clone();
        crate::c_builder_intelligence::prepare_profile_with_alignment(&mut p,alignment.as_ref(),30)?;
        let (p,selected)=intro_plan(p,self.duration,seconds,ids,&self.intros)?;
        let (mut base,base_summary)=crate::c_builder_intelligence::plan_profile(&self.assets,Some(&selected),self.duration,"","",&p,alignment.as_ref())?;
        if let Some(package)=self.package.as_ref(){package.apply_video_speeds(&mut base,&self.assets)?;}
        verify_pools(&base,p.video_intro_seconds,&selected,&self.assets)?;
        let placements=if let Some(package)=self.package.as_ref(){package.placements.clone()}else{supporting_placements(&value,self.duration,self.supporting.as_deref(),&self.supporting_assets)?};
        let assembly=if placements.is_empty(){None}else{Some(c_builder::assemble_supporting_clips(&base,self.duration,&placements)?)};
        let shots=assembly.as_ref().map(|a|a.shots.as_slice()).unwrap_or(base.as_slice());
        let summary=assembly.as_ref().map_or(base_summary.clone(),|a|format!("{base_summary}\nSupporting clips: {}; added {:.2}s; main section {:.2}s.",a.placements.len(),a.supporting_duration_us() as f64/1e6,a.total_duration_us as f64/1e6));
        let protected=existing_sources(&self.desktop,None)?;if shots.iter().any(|s|protected.contains(Path::new(&s.asset.path))){return Err("Selected media is already used by another project".into());}
        let library=direct_dir(&self.desktop,"Scene builder")?;let output=library.join("Zip and Project Folder");
        match fs::create_dir(&output){Ok(())=>{},Err(e) if e.kind()==std::io::ErrorKind::AlreadyExists=>{},Err(e)=>return Err(err(e))}
        let output=direct_dir(&library,"Zip and Project Folder")?;
        let prepared=if self.package.is_none(){Some(PreparedNarration{audio_stamp:self.audio_stamp,portable:portable_narration(value,self.duration)?,input:self.json_path.clone(),transcript_hash:hash,duration:self.duration})}else{None};
        let narration_sources=self.package.as_ref().map(|p|p.sources()).unwrap_or_default();
        let source_clip_id=c_builder::main_narration_clip_id(shots.len(),self.project_intro.as_ref());
        let total=self.duration+assembly.as_ref().map_or(0.0,|a|a.supporting_duration_us() as f64/1e6);
        let music=if music_settings.enabled{match self.package.as_ref(){Some(package)=>package.music()?,None=>c_builder::load_shared_background_music(&self.desktop)?}}else{None};
        let current_music=self.package.as_ref().map(|p|p.music_source()).unwrap_or_else(||c_builder::background_music_source(&self.desktop));
        if music_settings.enabled && current_music!=self.music_source {
            return Err("Shared music changed while preparing generation; inspect again".into());
        }
        let project=c_builder::write_native_with_package_and_sources_and_sidecars(shots,&self.narration,self.duration,&output,&self.story,Some(&p),self.project_intro.as_ref(),assembly.as_ref(),music.as_ref(),music_settings,&narration_sources,self.package.as_ref(),
            |folder|{
                if let Some(prepared)=prepared{prepared.write(&self.narration,folder,&source_clip_id,assembly.as_ref())?;}
                if let Some(package)=self.package.as_ref(){package.verify()?;write_package_captions(package,folder,&source_clip_id,assembly.as_ref())?;}
                use std::io::Write;
                let mut file=fs::OpenOptions::new().write(true).create_new(true)
                    .open(folder.join("planning-profile.json")).map_err(err)?;
                file.write_all(&serde_json::to_vec_pretty(&p).map_err(err)?)
                    .and_then(|_|file.sync_all()).map_err(err)
            })?;
        let supporting_sources=assembly.as_ref().map(|plan|plan.placements.iter()
            .map(|placement|PathBuf::from(&placement.asset.path)).collect::<BTreeSet<_>>().into_iter().collect::<Vec<_>>())
            .unwrap_or_default();
        let supporting_set=supporting_sources.iter().cloned().collect::<BTreeSet<_>>();
        let normal:Vec<PathBuf>=shots.iter().map(|s|PathBuf::from(&s.asset.path))
            .filter(|p|p.starts_with(&self.media)&&!supporting_set.contains(p))
            .collect::<BTreeSet<_>>().into_iter().collect();
        let supporting_job=if supporting_sources.is_empty(){None}else{
            let folder=self.supporting.as_ref().ok_or("Supporting clips folder is missing after assembly")?;
            Some((crate::c_builder_used::supporting_archive_root(folder),supporting_sources))
        };
        let expected=normal.len()+supporting_job.as_ref().map_or(0,|(_,sources)|sources.len());
        let archive_cache=Scratch::create()?;
        // Explicit MCP profile submissions are user corrections. Learn them
        // only after the native project has been written successfully.
        let learning_rules_error=if explicit_profile && explicit_selection {
            if let Some(selection)=p.media_selection.as_ref() {
                let mut learned_state=crate::c_builder::State {
                    learned_image_rules:current_rules.images,
                    learned_video_rules:current_rules.videos,
                    learned_videos_enabled:current_rules.videos_enabled,
                    ..Default::default()
                };
                learned_state.remember_manual_selection(selection);
                crate::c_builder::save_intelligence_rules(
                    self.library.as_path(),
                    &learned_state
                ).err()
            } else {None}
        } else {None};
        let finish=crate::c_builder_used::finish_all_libraries_with_supporting(
            &self.media,&project,&normal,&archive_cache.0.join("normal-cache.json"),
            supporting_job.as_ref(),None,&std::sync::atomic::AtomicBool::new(false));
        let archive_error=finish.result.as_ref().err().cloned();
        let moved=finish.result.as_ref().map_or(0,|report|report.entries.len()+report.already_archived);
        let archived=archive_error.is_none()&&moved==expected;
        let used_media_error=archive_error.or(finish.cache_warning);
        Ok(json!({"projectPath":project,"story":self.story,"narrationSourceClipId":if self.package.is_some(){format!("{source_clip_id}s1")}else{source_clip_id},"narrationJson":"narration.captions.json",
            "musicSettings":music_settings,"musicSource":self.music_source,"musicAdded":music_settings.enabled&&music.is_some(),
            "narrationJsonError":Value::Null,"projectIntroSeconds":self.project_intro.as_ref().map_or(0.0,c_builder::ProjectIntro::duration),
            "introSeconds":p.video_intro_seconds,"introFallback":seconds>0&&p.video_intro_seconds==0,
            "durationSeconds":total+self.project_intro.as_ref().map_or(0.0,c_builder::ProjectIntro::duration),"narrationDurationSeconds":self.duration,
            "supportingDurationSeconds":assembly.as_ref().map_or(0.0,|a|a.supporting_duration_us() as f64/1e6),
            "supportingClipCount":assembly.as_ref().map_or(0,|a|a.placements.len()),"shotCount":shots.len(),"summary":summary,
            "verified":archived,"sourcesMoved":archived,"usedMediaMovedCount":moved,"usedMediaExpectedCount":expected,"usedMediaError":used_media_error,
            "learningRulesSaved":learning_rules_error.is_none()&&explicit_profile&&explicit_selection,
            "learningRulesError":learning_rules_error}))
    }

    fn generate_timeline_plan(&self,revision:&str,plan:Value)->Result<Value,String>{
        if revision!=self.revision{return Err("Stale builder revision; inspect again".into());}
        let library=self.library.as_path();
        if crate::c_builder::load_project_intro_settings(library)?!=self.intro_settings {
            return Err("Project intro settings changed; inspect again".into());
        }
        let current_project_intro=match self.package.as_ref(){
            Some(package)=>package.intro(self.intro_settings)?,
            None=>crate::c_builder::load_project_intro(&self.desktop,&self.story,self.intro_settings)?,
        };
        if project_intro_revision(current_project_intro.as_ref())!=self.project_intro_revision {
            return Err("Project intro media or layout changed; inspect again".into());
        }
        let current_rules=crate::c_builder::load_intelligence_rules(library)?;
        let current_rules_signature=format!("{:x}",Sha256::digest(serde_json::to_vec(&current_rules).map_err(err)?));
        if current_rules_signature!=self.rules_signature {
            return Err("C Builder learned keyword preferences changed; inspect again".into());
        }
        let current_music=self.package.as_ref().map(|package|package.music_source())
            .unwrap_or_else(||c_builder::background_music_source(&self.desktop));
        if current_music!=self.music_source {
            return Err("Music inventory changed; inspect again".into());
        }
        if let Some(package)=self.package.as_ref(){
            package.verify()?;
        }else{
            if self.narration.canonicalize().map_err(err)?!=self.narration
                ||file_stamp(&self.narration)?!=self.audio_stamp
                ||self.json_path.canonicalize().map_err(err)?!=self.json_path
                ||transcript(&self.json_path)?.1!=self.transcript_hash{
                return Err("Narration changed; inspect again".into());
            }
            let (value,hash)=transcript(&self.json_path)?;
            if hash!=self.transcript_hash{return Err("Narration JSON changed; inspect again".into());}
            if validate_supporting_json(&value,self.duration,self.supporting.as_deref(),&self.supporting_assets)?!=self.supporting_assigned{
                return Err("Supporting JSON changed; inspect again".into());
            }
        }

        let mut inventory=self.assets.clone();
        inventory.extend(self.supporting_assets.iter().cloned());
        inventory.extend(self.intros.iter().cloned());
        inventory.extend(self.audio_assets.iter().cloned());
        if let Some(intro)=self.project_intro.as_ref(){
            inventory.extend(intro.clips.iter().map(|clip|clip.asset.clone()));
        }
        let validated=crate::c_builder_timeline::validate(
            &plan,&self.revision,&self.story,&inventory,&self.narration_sources()
        )?;

        let protected=existing_sources(&self.desktop,None)?;
        if validated.used_visual_paths.iter().any(|path|protected.contains(path)){
            return Err("A selected visual became protected by another project; inspect again".into());
        }

        let output_parent=library.join("Zip and Project Folder");
        match fs::create_dir(&output_parent){
            Ok(())=>{},
            Err(error) if error.kind()==std::io::ErrorKind::AlreadyExists=>{},
            Err(error)=>return Err(err(error)),
        }
        let output_parent=direct_dir(&library,"Zip and Project Folder")?;
        let project=c_builder::write_native_document_with_sidecars(
            &validated.document,&output_parent,&validated.name,|_|Ok(())
        )?;

        let supporting_sources:Vec<PathBuf>=validated.used_visual_paths.iter()
            .filter(|path|self.supporting.as_ref().is_some_and(|folder|path.starts_with(folder)))
            .cloned().collect();
        let supporting_set=supporting_sources.iter().cloned().collect::<BTreeSet<_>>();
        let normal:Vec<PathBuf>=validated.used_visual_paths.iter()
            .filter(|path|path.starts_with(&self.media)&&!supporting_set.contains(*path))
            .cloned().collect();
        let supporting_job=if supporting_sources.is_empty(){None}else{
            let folder=self.supporting.as_ref().ok_or("Supporting clips folder is missing after timeline validation")?;
            Some((crate::c_builder_used::supporting_archive_root(folder),supporting_sources))
        };
        let expected=normal.len()+supporting_job.as_ref().map_or(0,|(_,sources)|sources.len());
        let (moved,archived,used_media_error)=if expected==0{
            (0,true,None)
        }else{
            let archive_cache=Scratch::create()?;
            let finish=crate::c_builder_used::finish_all_libraries_with_supporting(
                &self.media,&project,&normal,&archive_cache.0.join("normal-cache.json"),
                supporting_job.as_ref(),None,&std::sync::atomic::AtomicBool::new(false)
            );
            let archive_error=finish.result.as_ref().err().cloned();
            let moved=finish.result.as_ref().map_or(0,|report|report.entries.len()+report.already_archived);
            let archived=archive_error.is_none()&&moved==expected;
            (moved,archived,archive_error.or(finish.cache_warning))
        };

        let mut record=plan;
        record["document"]=validated.document.clone();
        if let Ok(bytes)=fs::read(project.join("concat.json")){
            if let Ok(document)=serde_json::from_slice::<Value>(&bytes){record["document"]=document;}
        }
        record["archive"]=json!({
            "verified":archived,
            "moved":moved,
            "expected":expected,
            "scope":"main clips and Supporting clips",
            "error":used_media_error.clone()
        });
        let narration_clip_count=validated.narration_clip_ids.len();
        let narration_clip_ids=validated.narration_clip_ids.clone();
        let selected_asset_ids=validated.used_asset_ids.clone();
        let plan_path=project.join("timeline-plan.json");
        let plan_file_error=(||->Result<(),String>{
            let bytes=serde_json::to_vec_pretty(&record).map_err(err)?;
            use std::io::Write;
            let mut file=fs::OpenOptions::new().write(true).create_new(true).open(&plan_path).map_err(err)?;
            file.write_all(&bytes).and_then(|_|file.sync_all()).map_err(err)
        })().err();

        Ok(json!({
            "projectPath":project,
            "story":self.story,
            "narrationClipIds":narration_clip_ids,
            "captionsStoredAsNativeClips":true,
            "captionClipCount":validated.title_clip_count,
            "additionalAudioClipCount":validated.audio_clip_count.saturating_sub(narration_clip_count),
            "durationSeconds":validated.duration_seconds,
            "narrationDurationSeconds":self.duration,
            "trackCount":validated.track_count,
            "clipCount":validated.clip_count,
            "mediaCount":validated.media_count,
            "visualClipCount":validated.visual_clip_count,
            "audioClipCount":validated.audio_clip_count,
            "selectedAssetIds":selected_asset_ids,
            "timelinePlanFile":plan_path,
            "timelinePlanFileError":plan_file_error,
            "summary":"AI-authored full timeline validated and imported as a native Concat project.",
            "verified":archived,
            "sourcesMoved":archived&&moved>0,
            "usedMediaMovedCount":moved,
            "usedMediaExpectedCount":expected,
            "archiveScope":"main clips and Supporting clips",
            "usedMediaError":used_media_error
        }))
    }

}
/// Resolve the narration-specific Supporting clips folder using the same
/// safe case-insensitive library discovery as the native planner.
pub(crate) fn supporting_library_for_audio(media_folder:&Path,narration:&Path)->Result<Option<PathBuf>,String>{
    let media=media_folder.canonicalize().map_err(err)?;
    let library=media.parent().ok_or("Media folder has no library parent")?;
    let story=narration.file_stem().and_then(|s|s.to_str())
        .ok_or("Narration filename has no valid project name")?;
    supporting_folder(library,story)
}

/// Build the same narration-anchored supporting assembly for the interactive C Builder.
 /// The media folder is normally Scene builder/clips; supporting media lives beside it
 /// in Scene builder/Supporting clips/<narration-stem>/.
 pub(crate) fn assemble_gui_supporting(
     media_folder: &Path,
     narration: &Path,
     duration: f64,
     main_shots: &[Shot],
     selected_json: Option<&Path>,
 ) -> Result<Option<c_builder::SupportingAssembly>, String> {
     let default_json = narration.with_extension("json");
     let json_path = selected_json.unwrap_or(&default_json);
     match fs::symlink_metadata(json_path) {
         Err(error) if error.kind()==std::io::ErrorKind::NotFound&&selected_json.is_none()=>return Ok(None),
         Err(error)=>return Err(format!("Could not read narration JSON: {error}")),
         Ok(metadata) if !metadata.is_file()||metadata.file_type().is_symlink()=>return Err("Narration JSON must be a regular file".into()),
         Ok(_)=>{},
     }
     let (value, _) = transcript(json_path)?;
     if !crate::c_builder_input::is_v2(&value) {
         match value.get("supportingClips") {
             None=>return Ok(None),
             Some(rows) if rows.as_array().is_some_and(|rows|rows.is_empty())=>return Ok(None),
             Some(rows) if !rows.is_array()=>return Err("supportingClips must be an array".into()),
             Some(_)=>{},
         }
     }
     let folder=supporting_library_for_audio(media_folder,narration)?
         .ok_or("Supporting clips are declared but their project folder was not found")?;
     let scratch = Scratch::create()?;
     let report = c_builder::scan(&folder, &scratch.0.join("supporting.json"), |_, _| {})?;
     let desktop=dirs::desktop_dir().or_else(||media_folder.parent().and_then(Path::parent).map(Path::to_path_buf))
         .ok_or("Desktop folder unavailable for existing-project media protection")?;
     let protected=existing_sources(&desktop,None)?;
     let mut assets=report.assets;
     assets.retain(|asset|!protected.contains(Path::new(&asset.path)));
     for asset in &assets { assert_asset(asset, &folder)?; }
     validate_supporting_json(&value, duration, Some(&folder), &assets)?;
     let placements = supporting_placements(&value, duration, Some(&folder), &assets)?;
     if placements.is_empty() { return Ok(None); }
     Ok(Some(c_builder::assemble_supporting_clips(main_shots, duration, &placements)?))
 }

fn intro_plan(mut p:Profile,duration:f64,seconds:u32,ids:&[usize],pool:&[Asset])->Result<(Profile,Vec<Asset>),String>{
    if f64::from(seconds)>(duration/3.0).floor(){return Err("Intro exceeds one third of narration".into());}
    if ids.len()>100{return Err("Select at most 100 intro videos".into());}
    if !p.pins.is_empty(){return Err("Headless intro generation does not accept pinned shots".into());}
    let mut selected=Vec::new();let mut seen=BTreeSet::new();
    for &id in ids{
        let a=pool.get(id).ok_or("Unknown intro video ID")?;
        if a.kind!="video"||!a.duration.is_some_and(|d|d.is_finite()&&d>0.0){return Err("Invalid intro video".into());}
        if seen.insert(id){selected.push(a.clone());}
    }
    p.video_intro_seconds=if selected.is_empty(){0}else{seconds};
    p.intro_selection=None;
    if p.video_intro_seconds==0 {selected.clear();}
    else{
        let mut selection=MediaSelection{videos_enabled:true,..Default::default()};
        for a in &selected{selection.videos.insert(a.keyword.clone(),KeywordSelection{selected:true,weight:1});}
        selection.normalize();p.intro_selection=Some(selection);
    }
    p.validate()?;Ok((p,selected))
}
fn verify_pools(shots:&[Shot],seconds:u32,intro:&[Asset],normal:&[Asset])->Result<(),String>{
    let boundary=u64::from(seconds)*1_000_000;
    for s in shots{
        let in_intro=s.start_us<boundary;
        let pool=if in_intro{intro}else{normal};
        if (in_intro&&(s.asset.kind!="video"||s.end_us()>boundary))
            ||!pool.iter().any(|a|a.path==s.asset.path){return Err("Generated timeline violated intro/body isolation".into());}
    }
    Ok(())
}

#[cfg(test)]
mod tests{
    use super::*;
    fn asset(path:&str,kind:&str)->Asset{
        serde_json::from_value(json!({"path":path,"keyword":"tennis","kind":kind,"size":1,"modified_ns":1,
            "duration":if kind=="video"{Some(30.)}else{None},"width":1920,"height":1080,
            "frame_rate":30.,"frame_rate_fraction":"30/1","video_codec":"h264","audio_codec":null,
            "has_audio":false,"used_count":0})).unwrap()
    }
    #[test] fn shared_library_folder_accepts_a_real_direct_child() {
        let scratch=Scratch::create().unwrap();
        let desktop=scratch.0.canonicalize().unwrap();
        let library=desktop.join("Scene builder");
        fs::create_dir(&library).unwrap();
        let resolved=direct_dir(&desktop,"Scene builder").unwrap();
        assert!(same_path(&resolved,&library.canonicalize().unwrap()));
    }
    #[test] fn legacy_project_references_are_detected_without_moving_files(){
        let scratch=Scratch::create().unwrap();
        let desktop=scratch.0.canonicalize().unwrap();
        let old=desktop.join("Concat").join("legacy");
        fs::create_dir_all(&old).unwrap();
        let media=desktop.join("old.jpg");fs::write(&media,b"legacy").unwrap();
        fs::write(old.join("concat.json"),serde_json::to_vec(&json!({"media":[{"path":media}]})).unwrap()).unwrap();
        assert!(existing_sources(&desktop,None).unwrap().contains(&media.canonicalize().unwrap()));
        assert!(media.is_file());
        let current=desktop.join("Scene builder").join("Projects").join("current");
        fs::create_dir_all(&current).unwrap();
        let new_media=desktop.join("new.jpg");fs::write(&new_media,b"new").unwrap();
        fs::write(current.join("concat.json"),serde_json::to_vec(&json!({"media":[{"path":new_media}]})).unwrap()).unwrap();
        let protected=existing_sources(&desktop,None).unwrap();
        assert!(protected.contains(&media.canonicalize().unwrap()));
        assert!(protected.contains(&new_media.canonicalize().unwrap()));
    }
    #[test] fn exact_selected_intro_and_body_use_existing_engine(){
        let body=vec![asset("/body.jpg","image")];
        let pool=vec![asset("/wanted.mp4","video"),asset("/unwanted.mp4","video")];
        let (mut profile,selected)=intro_plan(Profile::default(),30.,5,&[0],&pool).unwrap();
        profile.repeat_limit=20;
        let (shots,_)=c_builder::plan_profile_with_intro(&body,Some(&selected),30.,"","",&profile).unwrap();
        verify_pools(&shots,5,&selected,&body).unwrap();
        assert!(shots.iter().filter(|s|s.start_us<5_000_000).all(|s|s.asset.path=="/wanted.mp4"));
        assert_eq!(shots.iter().find(|s|s.start_us>=5_000_000).unwrap().start_us,5_000_000);
        assert_eq!(shots.last().unwrap().end_us(),30_000_000);
    }
    #[test] fn off_and_missing_intro_fall_back_and_invalid_requests_refuse(){
        let pool=vec![asset("/intro.mp4","video")];
        for (sec,ids) in [(0,vec![0]),(5,vec![])]{
            let (p,s)=intro_plan(Profile::default(),30.,sec,&ids,&pool).unwrap();
            assert_eq!(p.video_intro_seconds,0);assert!(s.is_empty());
        }
        assert!(intro_plan(Profile::default(),30.,11,&[0],&pool).is_err());
        assert!(intro_plan(Profile::default(),30.,5,&[1],&pool).is_err());
        assert!(intro_plan(Profile::default(),30.,5,&[0],&[asset("/still.jpg","image")]).is_err());
    }
    #[test] fn opening_supports_groq_and_native_cues(){
        assert_eq!(opening(&json!({"segments":[{"start":0,"end":3,"text":"hook"},{"start":11,"end":12,"text":"body"}]}),30.).unwrap().as_array().unwrap().len(),1);
        assert_eq!(opening(&json!({"cues":[{"startMs":0,"endMs":3000,"text":"hook"}]}),30.).unwrap()[0]["end"],3.0);
        assert!(opening(&json!({"text":"untimed"}),30.).is_err());
        assert!(!story_name("../other"));
    }
}



/// Bind each section's original transcript to its actual split native audio clips.
/// No merged temporary narration or synthetic source binding is introduced.
pub(crate) fn write_package_captions(package:&crate::c_builder_package::ProjectPackage,project:&Path,
    first_clip_id:&str,supporting:Option<&c_builder::SupportingAssembly>)->Result<(),String>{
    let first=first_clip_id.strip_prefix('c').and_then(|s|s.parse::<usize>().ok()).ok_or("Invalid narration clip ID")?;
    let default_part=[c_builder::NarrationPart{source_start_us:0,timeline_start_us:0,duration_us:(package.duration()*1e6).round() as u64}];
    let parts=supporting.map(|p|p.narration_parts.as_slice()).unwrap_or(&default_part);
    let sources=package.sources();
    let mut primary=true;
    for (section_index,section) in package.sections.iter().enumerate(){
        let Some(prepared)=PreparedNarration::optional_for_json(&section.source.path,section.transcript.as_deref(),section.source.duration_us as f64/1e6)? else{continue;};
        for (part_index,part) in parts.iter().enumerate(){
            for (index,local,_,length) in c_builder::section_windows(&sources,part.source_start_us,part.duration_us){
                if index!=section_index{continue;}
                let clip_id=format!("c{}s{}",first+part_index,index+1);
                let mut projected=narration_timing::import_transcript_window(&prepared.portable,prepared.duration,local as f64/1e6,length as f64/1e6,1.0)?;
                projected["builderSourceWindow"]=json!({"sourceStart":local as f64/1e6,"duration":length as f64/1e6,"speed":1.0});
                if file_stamp(&section.source.path)?!=prepared.audio_stamp || transcript(&prepared.input)?.1!=prepared.transcript_hash{
                    return Err("Section narration changed while writing captions".into());
                }
                if projected["cues"].as_array().is_some_and(|cues|!cues.is_empty()){
                    write_bound_sidecar(projected.clone(),prepared.audio_stamp,project,&clip_id,&format!("narration.{clip_id}.captions.json"))?;
                    if primary{write_bound_sidecar(projected,prepared.audio_stamp,project,&clip_id,"narration.captions.json")?;primary=false;}
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod audio_only_supporting_tests {
    use super::*;
    #[test]
    fn no_json_skips_even_an_existing_supporting_library_without_probing_it(){
        let scratch=Scratch::create().unwrap();let library=scratch.0.join("Scene builder");
        let media=library.join("clips");let supporting=library.join("Supporting clips/voice");
        fs::create_dir_all(&media).unwrap();fs::create_dir_all(&supporting).unwrap();
        fs::write(supporting.join("broken.mp4"),b"not a real video").unwrap();
        let audio=library.join("voice.mp3");fs::write(&audio,b"audio fixture").unwrap();
        assert!(assemble_gui_supporting(&media,&audio,10.0,&[],None).unwrap().is_none());
        assert!(verify_narration_selection(&audio,10.0,None,Some(file_stamp(&audio).unwrap()),None).is_ok());
        assert!(PreparedNarration::optional_for_json(&audio,None,10.0).unwrap().is_none());
        let image=media.join("main.jpg");fs::write(&image,b"image fixture").unwrap();
        let identity=file_stamp(&image).unwrap();
        let asset:Asset=serde_json::from_value(json!({"path":image.canonicalize().unwrap(),"keyword":"manual","kind":"image",
            "size":identity.0,"modified_ns":identity.1,"has_audio":false})).unwrap();
        let shots=[Shot{asset,start_us:0,duration_us:10_000_000,speed:1.0,trim_us:0}];
        let output=library.join("output");fs::create_dir(&output).unwrap();
        let generated=c_builder::write_native_with_music_and_sidecars(&shots,&audio,10.0,&output,"Audio only",None,None,None,None,
            c_builder::BackgroundMusicSettings{enabled:false,..Default::default()},|_|Ok(())).unwrap();
        assert!(generated.join("concat.json").is_file());assert!(audio.is_file());assert!(image.is_file());
        assert!(assemble_gui_supporting(&media,&audio,10.0,&[],Some(&audio.with_extension("json"))).is_err());
    }
    #[test]
    fn transcript_without_supporting_placements_does_not_scan_unused_supporting_media(){
        let scratch=Scratch::create().unwrap();let audio=scratch.0.join("voice.mp3");
        fs::write(audio.with_extension("json"),br#"{"segments":[{"start":0,"end":3,"text":"Narration"}]}"#).unwrap();
        // This nonexistent library would error if optional supporting discovery ran.
        let media=scratch.0.join("no-library");
        assert!(assemble_gui_supporting(&media,&audio,10.0,&[],None).unwrap().is_none());
        fs::write(audio.with_extension("json"),br#"{"supportingClips":{}}"#).unwrap();
        assert!(assemble_gui_supporting(&media,&audio,10.0,&[],None).is_err());
    }
}
