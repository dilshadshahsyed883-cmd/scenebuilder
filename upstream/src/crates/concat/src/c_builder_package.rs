// SPDX-License-Identifier: AGPL-3.0-or-later
//! Project-folder discovery and section timing. No UI, audio rendering, or second planner.
use crate::{c_builder as cb, c_builder_intelligence as intelligence};
use concat_project::model::{Clip, ClipKind, Project, TextStyle, Track};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, fs, path::{Component, Path, PathBuf}, sync::Arc};

pub const SCHEMA: &str = "concat.cbuilder.project";
#[derive(Clone, Debug)]
pub struct Section {
    pub id: String,
    pub source: cb::NarrationSource,
    pub transcript: Option<PathBuf>,
    pub analysis: Option<intelligence::NarrationAnalysis>,
}
#[derive(Clone, Debug)]
struct VideoSpeedRule { path:PathBuf, occurrence:Option<usize>, speed:f64 }
#[derive(Clone, Debug)]
struct TextPlacement {
    start_us:u64, end_us:u64, text:String, style:TextStyle,
    offset_x:f64, offset_y:f64, scale:f64,
}
#[derive(Clone, Debug)]
struct SoundEffectPlacement {
    audio:cb::IntroAudio, start_us:u64, duration_us:u64, source_start_us:u64,
    volume:f64, fade_in_us:u64, fade_out_us:u64,
}
#[derive(Clone, Debug)]
struct MappedInterval { source_start_us:u64, timeline_start_us:u64, duration_us:u64 }
#[derive(Clone, Debug)]
pub struct ProjectPackage {
    /// None for a manually selected transcript outside a project package.
    pub root: Option<PathBuf>,
    /// The selected project's own normal-media library; never borrowed from a sibling project.
    pub clips_folder: Option<PathBuf>,
    pub name: String,
    pub manifest: Option<PathBuf>,
    pub sections: Vec<Section>,
    pub analysis: Option<intelligence::NarrationAnalysis>,
    pub supporting_folder: Option<PathBuf>,
    pub placements: Vec<cb::SupportingPlacement>,
    pub planning: Option<String>,
    video_speeds: Vec<VideoSpeedRule>,
    typography: Vec<TextPlacement>,
    captions: Vec<TextPlacement>,
    sound_effects: Vec<SoundEffectPlacement>,
    identities: Vec<(PathBuf,(u64,u64),Option<String>)>,
}
fn stamp(path:&Path)->Result<(u64,u64),String>{
    let meta=fs::symlink_metadata(path).map_err(|e|format!("{}: {e}",path.display()))?;
    if !meta.is_file() || meta.file_type().is_symlink() {return Err(format!("Expected a regular file: {}",path.display()));}
    let modified=meta.modified().map_err(|e|e.to_string())?.duration_since(std::time::UNIX_EPOCH).map_err(|e|e.to_string())?.as_nanos().min(u64::MAX as u128) as u64;
    Ok((meta.len(),modified))
}
fn read_json(path:&Path)->Result<(Value,String),String>{
    if stamp(path)?.0>16*1024*1024 {return Err("Project/transcript JSON exceeds 16 MiB".into());}
    let bytes=fs::read(path).map_err(|e|e.to_string())?;
    if bytes.len()>16*1024*1024{return Err("Project/transcript JSON exceeds 16 MiB".into());}
    Ok((serde_json::from_slice(&bytes).map_err(|e|format!("{}: {e}",path.display()))?,format!("{:x}",Sha256::digest(bytes))))
}
fn files(folder:&Path)->Result<Vec<PathBuf>,String>{
    let mut out=Vec::new();
    for entry in fs::read_dir(folder).map_err(|e|e.to_string())? {
        let entry=entry.map_err(|e|e.to_string())?;
        if entry.file_type().map_err(|e|e.to_string())?.is_file() {out.push(entry.path());}
    }
    out.sort();Ok(out)
}
fn extension(path:&Path)->String{path.extension().unwrap_or_default().to_string_lossy().to_ascii_lowercase()}
fn is_audio(path:&Path)->bool{matches!(extension(path).as_str(),"mp3"|"wav"|"m4a"|"aac"|"flac"|"ogg"|"opus")}
fn unique(mut choices:Vec<PathBuf>,description:&str)->Result<Option<PathBuf>,String>{
    if choices.len()>1 {return Err(format!("Multiple {description} found; specify the intended file in the project JSON"));}
    Ok(choices.pop())
}
/// Optional music-source errors matter only when the user has enabled music.
/// A missing source is valid; an ambiguous or invalid source is not.
pub fn validate_music_source_if_enabled(enabled:bool,source:&Value)->Result<(),String>{
    if !enabled{return Ok(());}
    if let Some(error)=source.get("error").and_then(Value::as_str){return Err(error.to_owned());}
    Ok(())
}
fn reference(folder:&Path,name:&str)->Result<PathBuf,String>{
    // References use forward slashes relative to the relevant package subfolder.
    if name.is_empty()||name.contains(['\\',':'])||!Path::new(name).components().all(|c|matches!(c,Component::Normal(_))) {
        return Err(format!("Invalid relative file reference: {name}"));
    }
    let mut resolved=folder.to_path_buf();
    for component in Path::new(name).components() {
        let Component::Normal(part)=component else {return Err("Invalid relative reference".into());};
        let matches=fs::read_dir(&resolved).map_err(|e|e.to_string())?.filter_map(Result::ok)
            .filter(|entry|entry.file_name().to_string_lossy().eq_ignore_ascii_case(&part.to_string_lossy()))
            .map(|entry|entry.path()).collect::<Vec<_>>();
        resolved=unique(matches,"case-insensitive matches")?.ok_or_else(||format!("Missing file: {name}"))?;
        if fs::symlink_metadata(&resolved).map_err(|e|e.to_string())?.file_type().is_symlink(){return Err("Package references cannot follow symbolic links".into());}
    }
    let resolved=resolved.canonicalize().map_err(|e|e.to_string())?;
    if !resolved.starts_with(folder){return Err("File reference escapes its package folder".into());}
    stamp(&resolved)?;Ok(resolved)
}
fn str_field<'a>(value:&'a Value,key:&str)->Result<&'a str,String>{value.get(key).and_then(Value::as_str).filter(|s|!s.trim().is_empty()).ok_or_else(||format!("Missing {key}"))}
fn number(value:&Value,key:&str)->Result<f64,String>{value.get(key).and_then(Value::as_f64).filter(|v|v.is_finite()).ok_or_else(||format!("Invalid {key}"))}
fn reject_unknown(value:&Value,allowed:&[&str])->Result<(),String>{
    let object=value.as_object().ok_or("Expected a JSON object")?;
    if let Some(key)=object.keys().find(|key|!allowed.contains(&key.as_str())){return Err(format!("Unsupported project instruction: {key}"));}Ok(())
}

fn optional_number(value:&Value,key:&str,default:f64)->Result<f64,String>{
    match value.get(key){
        None=>Ok(default),
        Some(v)=>v.as_f64().filter(|n|n.is_finite()).ok_or_else(||format!("Invalid {key}")),
    }
}
fn seconds_to_us(seconds:f64,field:&str)->Result<u64,String>{
    if !seconds.is_finite()||seconds<0.0||seconds>86_400.0{return Err(format!("Invalid {field} seconds"));}
    Ok((seconds*1_000_000.0).round() as u64)
}
const TEXT_STYLE_FIELDS:&[&str]=&[
    "decoration","backgroundFit","backdrop","content","fontFamily","fontSize","fontWeight","italic",
    "color","karaoke","karaokeColor","karaokeBackground","karaokeWords","align","opacity","strokeWidth",
    "strokeColor","shadow","background","backgroundRadius","backgroundPaddingX","backgroundPaddingY",
    "lineHeight","tracking","wordSpacing","maxLines","maxWidth","maxHeight"
];
fn parse_text_placements(value:&Value,field:&str,total_duration:f64,caption:bool)->Result<Vec<TextPlacement>,String>{
    let Some(rows)=value.get(field) else{return Ok(Vec::new());};
    let rows=rows.as_array().ok_or_else(||format!("{field} must be an array"))?;
    if rows.len()>5000{return Err(format!("At most 5000 {field} entries are allowed"));}
    let allowed:&[&str]=if caption{
        &["text","startSeconds","endSeconds","style","offsetX","offsetY","scale"]
    }else{
        &["text","startSeconds","durationSeconds","style","offsetX","offsetY","scale"]
    };
    let mut out=Vec::with_capacity(rows.len());
    for row in rows{
        reject_unknown(row,allowed)?;
        let text=str_field(row,"text")?.to_owned();
        if text.len()>16_384{return Err(format!("{field} text exceeds 16 KiB"));}
        let mut start=number(row,"startSeconds")?;
        let mut end=if caption{number(row,"endSeconds")?}else{start+number(row,"durationSeconds")?};
        if start>total_duration+0.001||end<=start||end>total_duration+0.001{
            return Err(format!("{field} timing must fit inside the narration duration"));
        }
        start=start.min(total_duration);end=end.min(total_duration);
        let start_us=seconds_to_us(start,"startSeconds")?;
        let end_us=seconds_to_us(end,"endSeconds")?;
        if end_us.saturating_sub(start_us)<16_667{return Err(format!("{field} entries must last at least one frame (1/60s)"));}
        let mut style=TextStyle::default();
        if caption{
            style.font_family="\"Hanken Grotesk\"".into();
            style.font_size=0.04;
            style.font_weight=600.0;
        }
        if let Some(style_value)=row.get("style"){
            reject_unknown(style_value,TEXT_STYLE_FIELDS)?;
            let mut merged=serde_json::to_value(&style).map_err(|e|e.to_string())?;
            let target=merged.as_object_mut().ok_or("Native text style must serialize as an object")?;
            let source=style_value.as_object().ok_or("Text style must be a JSON object")?;
            for (key,value) in source{target.insert(key.clone(),value.clone());}
            style=serde_json::from_value(merged).map_err(|e|format!("Invalid {field} style: {e}"))?;
        }
        style.content=text.clone();
        style=style.tidy();
        if !style.karaoke_words.is_empty(){style.validate_caption_words((end_us-start_us) as f64/1e6)?;}
        let offset_x=optional_number(row,"offsetX",0.0)?;
        let offset_y=optional_number(row,"offsetY",if caption{0.35}else{0.0})?;
        let scale=optional_number(row,"scale",1.0)?;
        if !(-1.0..=1.0).contains(&offset_x)||!(-1.0..=1.0).contains(&offset_y)
            ||!(0.1..=10.0).contains(&scale){
            return Err(format!("Invalid {field} position or scale"));
        }
        out.push(TextPlacement{start_us,end_us,text,style,offset_x,offset_y,scale});
    }
    Ok(out)
}
fn map_narration_time(source_us:u64,is_end:bool,supporting:Option<&cb::SupportingAssembly>)->Result<u64,String>{
    let Some(plan)=supporting else{return Ok(source_us);};
    for part in &plan.narration_parts{
        let source_end=part.source_start_us.saturating_add(part.duration_us);
        let contains=if is_end{source_us>part.source_start_us&&source_us<=source_end}
            else{source_us>=part.source_start_us&&source_us<source_end};
        if contains{
            return part.timeline_start_us.checked_add(source_us-part.source_start_us)
                .ok_or_else(||"Timeline instruction position overflow".into());
        }
    }
    Err("Timeline instruction position is outside assembled narration".into())
}
fn map_narration_interval(start_us:u64,end_us:u64,supporting:Option<&cb::SupportingAssembly>)->Result<Vec<MappedInterval>,String>{
    if end_us<=start_us{return Err("Timeline instruction interval is empty".into());}
    let Some(plan)=supporting else{
        return Ok(vec![MappedInterval{source_start_us:start_us,timeline_start_us:start_us,duration_us:end_us-start_us}]);
    };
    let mut mapped=Vec::new();
    for part in &plan.narration_parts{
        let part_end=part.source_start_us.saturating_add(part.duration_us);
        let start=start_us.max(part.source_start_us);
        let end=end_us.min(part_end);
        if end>start{
            let timeline_start=part.timeline_start_us.checked_add(start-part.source_start_us)
                .ok_or("Timeline instruction position overflow")?;
            mapped.push(MappedInterval{source_start_us:start,timeline_start_us:timeline_start,duration_us:end-start});
        }
    }
    let covered=mapped.iter().map(|part|part.duration_us).sum::<u64>();
    if covered!=end_us-start_us{return Err("Timeline instruction interval could not be mapped through supporting insertions".into());}
    Ok(mapped)
}
fn next_clip_number(project:&Project)->usize{
    project.active().clips.iter().filter_map(|clip|{
        let rest=clip.id.strip_prefix('c')?;
        rest.split('s').next()?.parse::<usize>().ok()
    }).max().unwrap_or(0)+1
}

/// Resolve section-local placement from the already measured narration source.
/// Boundary placements need no authored timestamps or transcript row indices.
fn placement_anchor(placement:&Value,section:&Section)->Result<f64,String>{
    reject_unknown(placement,&["type","segmentIndex","segmentId","timeSeconds"])?;
    let anchor=match str_field(placement,"type")?{
        kind @ ("before_section"|"after_section")=>{
            reject_unknown(placement,&["type"])?;
            if kind=="before_section"{0.0}else{section.source.duration_us as f64/1e6}
        },
        "at_time"=>number(placement,"timeSeconds")?,
        kind @ ("after_segment"|"before_segment")=>{
            if section.transcript.is_none(){return Err("Segment placement requires a timestamped transcript; use after_section for script-only sections".into());}
            let analysis=section.analysis.as_ref().ok_or("Supporting segment placement requires a transcript")?;
            let segment=if let Some(id)=placement.get("segmentId").and_then(Value::as_str){analysis.segments.iter().find(|s|s.id==id)}else{
                placement.get("segmentIndex").and_then(Value::as_u64).and_then(|i|usize::try_from(i).ok()).and_then(|i|analysis.segments.get(i))
            }.ok_or("Unknown supporting placement segment")?;
            if kind=="after_segment"{segment.end_us as f64/1e6}else{segment.start_us as f64/1e6}
        },
        other=>return Err(format!("Unsupported supporting placement type: {other}")),
    };
    if anchor<0.0||anchor>section.source.duration_us as f64/1e6+0.001{return Err("Supporting placement is outside its section audio".into());}
    Ok(anchor.min(section.source.duration_us as f64/1e6))
}
/// Full videos use their measured length; optional trims keep the existing contract.
/// Stills need an explicit display duration because no duration can be probed.
fn supporting_source_range(row:&Value,asset:&cb::Asset)->Result<(f64,f64),String>{
    if !matches!(asset.kind.as_str(),"video"|"image"){return Err("Unsupported supporting media type".into());}
    let start=if row.get("sourceStartSeconds").is_some(){number(row,"sourceStartSeconds")?}else{0.0};
    let measured=asset.duration.filter(|duration|duration.is_finite()&&*duration>0.0);
    if asset.kind=="video"&&measured.is_none(){return Err(format!("Supporting video has no usable duration: {}",asset.path));}
    let display_duration=row.get("durationSeconds").map(|_|number(row,"durationSeconds")).transpose()?;
    let end=if row.get("sourceEndSeconds").is_some(){number(row,"sourceEndSeconds")?}
        else if let Some(duration)=display_duration{start+duration}
        else if asset.kind=="video"{measured.ok_or("Supporting video has no measured duration")?}
        else{return Err("Supporting still image requires durationSeconds or sourceEndSeconds".into());};
    if display_duration.is_some_and(|duration|duration<=0.0||(duration-(end-start)).abs()>0.000_001){return Err("Supporting durationSeconds conflicts with its source range".into());}
    if start<0.0||end<=start||(end*1e6).round()<=(start*1e6).round()||end>86_400.0
        ||asset.kind=="video"&&measured.is_some_and(|duration|end>duration+0.001)
        ||asset.kind=="image"&&start!=0.0{
        return Err(format!("Invalid local source trim for {}",asset.path));
    }
    Ok((start,end))
}
/// Script-only text supports section-level visual matching, not fabricated word captions.
fn script_section_analysis(id:&str,text:Option<&str>,duration_us:u64)->Result<Option<intelligence::NarrationAnalysis>,String>{
    let Some(text)=text else{return Ok(None);};
    if text.trim().is_empty()||text.len()>65_536{return Err("Section text must be non-empty and no larger than 64 KiB".into());}
    Ok(Some(intelligence::NarrationAnalysis{segments:vec![intelligence::TranscriptSegment{
        id:id.into(),has_source_id:false,start_us:0,end_us:duration_us,text:text.to_owned()}],
        context:String::new(),signature:format!("{:x}",Sha256::digest(format!("{id}:{duration_us}:{text}"))),has_segment_ids:false}))
}
impl ProjectPackage {
    pub fn duration(&self)->f64{self.sections.iter().map(|s|s.source.duration_us).sum::<u64>() as f64/1e6}
    pub fn sources(&self)->Vec<cb::NarrationSource>{self.sections.iter().map(|s|s.source.clone()).collect()}
    fn remember(&mut self,path:&Path,json_file:bool)->Result<(),String>{
        self.identities.push((path.to_path_buf(),stamp(path)?,if json_file{Some(read_json(path)?.1)}else{None}));Ok(())
    }
    pub fn verify(&self)->Result<(),String>{
        for (path,expected,hash) in &self.identities {
            if stamp(path)?!=*expected || hash.as_ref().is_some_and(|hash|read_json(path).map_or(true,|(_,actual)|actual!=*hash)) {
                return Err(format!("Project input changed; select the project folder again: {}",path.display()));
            }
        }
        Ok(())
    }
    /// Cheap UI readiness check; full JSON fingerprints are checked on worker execution.
    pub fn files_unchanged(&self)->bool{self.identities.iter().all(|(path,expected,_)|stamp(path).is_ok_and(|actual|actual==*expected))}
    pub fn folder(&self,name:&str)->Result<Option<PathBuf>,String>{
        self.root.as_ref().map(|root|cb::direct_child_dir_case_insensitive(root,name)).transpose().map(Option::flatten)
    }
    fn music_path(&self)->Result<Option<PathBuf>,String>{
        let Some(folder)=self.folder("Music")? else{return Ok(None);};
        let choices=files(&folder)?.into_iter().filter(|path|is_audio(path)).collect::<Vec<_>>();
        if choices.len()>1 {
            return Err("Multiple background music files found in project Music/. Keep only one audio file there.".into());
        }
        Ok(choices.into_iter().next())
    }
    pub fn music(&self)->Result<Option<cb::IntroAudio>,String>{
        self.music_path()?.map(|path|cb::probe_intro_audio(&path)).transpose()
    }
    pub fn music_source(&self)->Value{
        let inspect=||->Result<Value,String>{
            let Some(path)=self.music_path()? else{return Ok(json!({"available":false}));};
            let (size,modified)=stamp(&path)?;Ok(json!({"available":true,"path":path,"size":size,"modifiedNs":modified}))
        };
        inspect().unwrap_or_else(|error|json!({"available":false,"error":error}))
    }
    pub fn intro(&self,settings:cb::ProjectIntroSettings)->Result<Option<cb::ProjectIntro>,String>{
        if !settings.enabled{return Ok(None);}
        self.folder("intro")?.map(|folder|cb::load_project_intro_in_folder(&folder,&self.name,settings)).transpose().map(Option::flatten)
    }
    pub fn assemble(&self,shots:&[cb::Shot])->Result<Option<cb::SupportingAssembly>,String>{
        self.verify()?;
        if self.placements.is_empty(){Ok(None)}else{cb::assemble_supporting_clips(shots,self.duration(),&self.placements).map(Some)}
    }
    fn empty(root:Option<PathBuf>,name:String)->Self{Self{root,clips_folder:None,name,manifest:None,sections:Vec::new(),analysis:None,
        supporting_folder:None,placements:Vec::new(),planning:None,video_speeds:Vec::new(),
        typography:Vec::new(),captions:Vec::new(),sound_effects:Vec::new(),identities:Vec::new()}}
    fn add_section(&mut self,id:String,audio:PathBuf,transcript:Option<PathBuf>,script_text:Option<&str>)->Result<(),String>{
        if !is_audio(&audio){return Err("Section audio must be a supported audio file".into());}
        let before=stamp(&audio)?;
        let seconds=cb::narration_seconds(&audio)?;
        if seconds>86_400.0{return Err("Narration section exceeds 24 hours".into());}
        let duration_us=(seconds*1e6).round() as u64;
        let offset_us=self.sections.iter().map(|s|s.source.duration_us).sum::<u64>();
        if duration_us==0||offset_us+duration_us>86_400_000_000{return Err("Total narration must be between 0 and 24 hours".into());}
        let analysis=if let Some(path)=transcript.as_ref(){intelligence::load_from_json_path(path,duration_us as f64/1e6)?}
            else{script_section_analysis(&id,script_text,duration_us)?};
        if let Some(path)=transcript.as_ref(){self.remember(path,true)?;}
        self.remember(&audio,false)?;
        if stamp(&audio)?!=before{return Err("Section audio changed while loading".into());}
        self.sections.push(Section{id,source:cb::NarrationSource{path:audio,offset_us,duration_us},transcript,analysis});Ok(())
    }
    fn finish_analysis(&mut self){
        let mut segments=Vec::new();let mut context=Vec::new();
        for section in &self.sections {
            if let Some(analysis)=&section.analysis {
                context.push(analysis.context.clone());
                for segment in &analysis.segments {
                    let mut row=segment.clone();row.id=format!("{}:{}",section.id,row.id);
                    row.start_us+=section.source.offset_us;row.end_us+=section.source.offset_us;segments.push(row);
                }
            }
        }
        if !segments.is_empty(){
            let has_segment_ids=segments.iter().all(|segment|segment.has_source_id);
            self.analysis=Some(intelligence::NarrationAnalysis{segments,context:context.join(" "),
                signature:format!("{:x}",Sha256::digest(format!("{:?}",self.identities).as_bytes())),has_segment_ids});
        }
    }
    pub fn load(root:&Path,selected_manifest:Option<&Path>,cache:&Path)->Result<Self,String>{
        let root=root.canonicalize().map_err(|e|e.to_string())?;
        let narration=cb::direct_child_dir_case_insensitive(&root,"Narration")?.ok_or("Project folder is missing Narration/")?;
        let clips_folder=cb::direct_child_dir_case_insensitive(&root,"Clips")?.ok_or("Project folder is missing Clips/")?;
        let name=root.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let mut package=Self::empty(Some(root.clone()),name.clone());
        package.clips_folder=Some(clips_folder);
        let manifest=match selected_manifest {Some(path)=>Some(path.canonicalize().map_err(|e|e.to_string())?),None=>discover_manifest(&root)?};
        if manifest.as_ref().is_some_and(|path|path.parent()!=Some(root.as_path())){return Err("Main project JSON must be in the project root".into());}
        let value=manifest.as_ref().map(|path|read_json(path).map(|r|r.0)).transpose()?;
        if let Some(path)=manifest.as_ref(){package.remember(path,true)?;package.manifest=Some(path.clone());}
        let narration_files=files(&narration)?;
        if let Some(value)=value.as_ref().filter(|value|value.get("schema").and_then(Value::as_str)==Some(SCHEMA)) {
            reject_unknown(value,&["schema","version","project","sections","supportingClips","planning","videoSpeeds","typography","captions","soundEffects"])?;
            if value["version"].as_u64()!=Some(1){return Err("Unsupported project JSON version".into());}
            if let Some(project)=value.get("project") {
                reject_unknown(project,&["name"])?;
                package.name=str_field(project,"name")?.to_owned();
            }
            let rows=value["sections"].as_array().ok_or("Project JSON requires sections in playback order")?;
            if rows.is_empty()||rows.len()>500{return Err("Project must contain between 1 and 500 sections".into());}
            let mut ids=BTreeSet::new();let mut used_audio=BTreeSet::new();
            for row in rows {
                reject_unknown(row,&["id","audio","transcript","text"])?;
                let id=str_field(row,"id")?.to_owned();
                if !ids.insert(id.clone()){return Err(format!("Duplicate section ID: {id}"));}
                let audio=reference(&narration,str_field(row,"audio")?)?;
                if !used_audio.insert(audio.clone()){return Err("Section audio is referenced more than once".into());}
                let transcript=if row.get("transcript").is_some(){Some(reference(&narration,str_field(row,"transcript")?)?)}
                    else{matching_named_transcript(&audio,&narration_files)?};
                let script_text=row.get("text").map(|_|str_field(row,"text")).transpose()?;
                package.add_section(id,audio,transcript,script_text)?;
            }
            if let Some(planning)=value.get("planning") {
                let profile=concat_project::planning::Profile::from_json(&planning.to_string())?;
                package.planning=Some(serde_json::to_string_pretty(&profile).map_err(|e|e.to_string())?);
            }
        }else{
            if let Some(value)=value.as_ref().filter(|v|!crate::c_builder_input::is_v2(v)){
                reject_unknown(value,&["supportingClipsVersion","supportingClips","segments","cues","sourceSegments","words","title","topic","subject","description","language","videoSpeeds","typography","captions","soundEffects"])?;
            }
            if value.as_ref().is_some_and(|v|v.get("sections").is_some()||v.get("schema").and_then(Value::as_str).is_some_and(|s|s!=crate::c_builder_input::INPUT_SCHEMA)) {
                return Err("Unsupported main project schema; use concat.cbuilder.project version 1".into());
            }
            let audio=unique(narration_files.iter().filter(|p|is_audio(p)).cloned().collect(),"narration audios without section ordering")?.ok_or("Narration folder contains no audio")?;
            let transcript=matching_transcript(&audio,&narration_files)?;
            package.add_section("S1".into(),audio,transcript,None)?;
        }
        package.finish_analysis();
        package.supporting_folder=cb::direct_child_dir_case_insensitive(&root,"Supporting clips")?;
        if let Some(value)=value.as_ref(){
            package.resolve_placements(value,cache)?;
            package.resolve_video_speeds(value)?;
            package.resolve_timeline_instructions(value)?;
        }else if let Some(transcript)=package.sections[0].transcript.as_ref(){
            let transcript_value=read_json(transcript)?.0;package.resolve_placements(&transcript_value,cache)?;
        }
        package.verify()?;Ok(package)
    }
    /// JSON remains usable before audio selection, including outside a package folder.
    pub fn from_transcript(path:&Path,selected_audio:Option<&Path>)->Result<Self,String>{
        let path=path.canonicalize().map_err(|e|e.to_string())?;
        let parent=path.parent().ok_or("Transcript has no parent folder")?;
        let audio=if let Some(audio)=selected_audio{audio.canonicalize().map_err(|e|e.to_string())?}else{
            unique(files(parent)?.into_iter().filter(|p|is_audio(p)&&p.file_stem().is_some_and(|s|s.to_string_lossy().eq_ignore_ascii_case(&path.file_stem().unwrap_or_default().to_string_lossy()))).collect(),"matching narration audios")?
                .ok_or("No matching audio found beside the transcript; select its audio first")?
        };
        let mut package=Self::empty(None,audio.file_stem().unwrap_or_default().to_string_lossy().into_owned());
        package.add_section("S1".into(),audio,Some(path),None)?;package.finish_analysis();Ok(package)
    }
    fn resolve_timeline_instructions(&mut self,value:&Value)->Result<(),String>{
        let total=self.duration();
        self.typography=parse_text_placements(value,"typography",total,false)?;
        self.captions=parse_text_placements(value,"captions",total,true)?;
        self.resolve_sound_effects(value)
    }
    fn resolve_sound_effects(&mut self,value:&Value)->Result<(),String>{
        let Some(rows)=value.get("soundEffects") else{return Ok(());};
        let rows=rows.as_array().ok_or("soundEffects must be an array")?;
        if rows.len()>1000{return Err("At most 1000 sound effects are allowed".into());}
        if rows.is_empty(){return Ok(());}
        let root=self.root.as_deref().ok_or("Sound effects require a project folder")?;
        let short=cb::direct_child_dir_case_insensitive(root,"SFX")?;
        let long=cb::direct_child_dir_case_insensitive(root,"Sound effects")?;
        if short.is_some()&&long.is_some(){return Err("Use either SFX/ or Sound effects/, not both".into());}
        let folder=short.or(long).ok_or("soundEffects requires an SFX/ or Sound effects/ folder")?;
        let total=self.duration();
        for row in rows{
            reject_unknown(row,&["mediaFilename","startSeconds","durationSeconds","sourceStartSeconds","volume","fadeInSeconds","fadeOutSeconds"])?;
            let filename=str_field(row,"mediaFilename")?;
            let path=reference(&folder,filename)?;
            let audio=cb::probe_intro_audio(&path)?;
            let start=number(row,"startSeconds")?;
            let mut duration=number(row,"durationSeconds")?;
            let source_start=optional_number(row,"sourceStartSeconds",0.0)?;
            let volume=optional_number(row,"volume",1.0)?;
            let fade_in=optional_number(row,"fadeInSeconds",0.0)?;
            let fade_out=optional_number(row,"fadeOutSeconds",0.0)?;
            if duration<=0.0||start<0.0||start+duration>total+0.001{
                return Err(format!("Sound effect timing is outside narration: {filename}"));
            }
            if source_start<0.0||source_start+duration>audio.duration+0.001{
                return Err(format!("Sound effect trim exceeds its source: {filename}"));
            }
            if !(0.0..=4.0).contains(&volume)||fade_in<0.0||fade_out<0.0||fade_in+fade_out>duration+0.001{
                return Err(format!("Invalid sound effect volume or fades: {filename}"));
            }
            duration=duration.min((total-start).max(0.0)).min((audio.duration-source_start).max(0.0));
            let start_us=seconds_to_us(start,"soundEffects.startSeconds")?;
            let duration_us=seconds_to_us(duration,"soundEffects.durationSeconds")?;
            let source_start_us=seconds_to_us(source_start,"soundEffects.sourceStartSeconds")?;
            let fade_in_us=seconds_to_us(fade_in.min(duration),"soundEffects.fadeInSeconds")?;
            let fade_out_us=seconds_to_us(fade_out.min(duration),"soundEffects.fadeOutSeconds")?;
            if duration_us<16_667||fade_in_us.saturating_add(fade_out_us)>duration_us{
                return Err(format!("Sound effect duration/fades are too short or overlap: {filename}"));
            }
            self.remember(&path,false)?;
            self.sound_effects.push(SoundEffectPlacement{audio,start_us,duration_us,source_start_us,volume,fade_in_us,fade_out_us});
        }
        Ok(())
    }
    fn resolve_video_speeds(&mut self,value:&Value)->Result<(),String>{
        let Some(rows)=value.get("videoSpeeds") else{return Ok(());};
        let rows=rows.as_array().ok_or("videoSpeeds must be an array")?;
        if rows.len()>1000{return Err("At most 1000 video speed rules are allowed".into());}
        let clips=self.clips_folder.as_ref().ok_or("Video speed rules require a project Clips/ folder")?;
        let mut seen=BTreeSet::new();
        for row in rows{
            reject_unknown(row,&["mediaFilename","occurrence","speed"])?;
            let filename=str_field(row,"mediaFilename")?;
            let path=reference(clips,filename)?;
            let speed=number(row,"speed")?;
            if !(0.0625..=16.0).contains(&speed){return Err(format!("Video speed for {filename} must be between 0.0625x and 16x"));}
            let occurrence=match row.get("occurrence"){
                None=>None,
                Some(value)=>Some(value.as_u64().and_then(|n|usize::try_from(n).ok()).filter(|n|*n>0)
                    .ok_or_else(||format!("Video speed occurrence for {filename} must be a positive 1-based integer"))?),
            };
            if occurrence.is_none()&&seen.iter().any(|(existing,_)|existing==&path)
                ||occurrence.is_some()&&seen.contains(&(path.clone(),None))
                ||!seen.insert((path.clone(),occurrence)){
                return Err(format!("Conflicting or duplicate video speed rule for {filename}"));
            }
            self.video_speeds.push(VideoSpeedRule{path,occurrence,speed});
        }
        Ok(())
    }
    pub fn apply_video_speeds(&self,shots:&mut [cb::Shot],inventory:&[cb::Asset])->Result<(),String>{
        for rule in &self.video_speeds{
            let filename=rule.path.file_name().unwrap_or_default().to_string_lossy();
            let asset=inventory.iter().find(|asset|Path::new(&asset.path)==rule.path)
                .ok_or_else(||format!("videoSpeeds references media not present in the selected Clips/: {filename}"))?;
            if asset.kind!="video"{return Err(format!("videoSpeeds can only target video files: {filename}"));}
        }
        for rule in &self.video_speeds{
            let matches=shots.iter().enumerate().filter(|(_,shot)|Path::new(&shot.asset.path)==rule.path)
                .map(|(index,_)|index).collect::<Vec<_>>();
            if let Some(occurrence)=rule.occurrence{
                let index=*matches.get(occurrence-1).ok_or_else(||format!(
                    "videoSpeeds occurrence {occurrence} does not exist for {}",rule.path.display()))?;
                shots[index].speed=rule.speed;
            }else{
                for index in matches{shots[index].speed=rule.speed;}
            }
        }
        let total=shots.last().map(cb::Shot::end_us).unwrap_or(0);
        cb::validate(shots,total)
    }
    pub fn timeline_signature(&self)->String{
        format!("{:x}",Sha256::digest(format!("{:?}",(&self.video_speeds,&self.typography,&self.captions,&self.sound_effects)).as_bytes()))
    }
    pub fn apply_timeline_instructions(&self,project:&mut Project,intro_duration:f64,
        supporting:Option<&cb::SupportingAssembly>)->Result<(),String>{
        if self.typography.is_empty()&&self.captions.is_empty()&&self.sound_effects.is_empty(){return Ok(());}
        if !intro_duration.is_finite()||intro_duration<0.0{return Err("Invalid project intro duration".into());}
        self.verify()?;
        let intro_offset=seconds_to_us(intro_duration,"project intro")?;
        let mut next=next_clip_number(project);
        let mut clips:Vec<Arc<Clip>>=Vec::new();
        for (placements,track_id) in [(&self.typography,"T6"),(&self.captions,"T7")]{
            for placement in placements{
                let start=map_narration_time(placement.start_us,false,supporting)?.checked_add(intro_offset)
                    .ok_or("Typography/caption timeline overflow")?;
                let end=map_narration_time(placement.end_us,true,supporting)?.checked_add(intro_offset)
                    .ok_or("Typography/caption timeline overflow")?;
                if end<=start||end-start<16_667{return Err("Typography/caption timing collapsed after supporting insertions".into());}
                let label=placement.text.lines().next().unwrap_or(&placement.text).to_owned();
                let mut clip=Clip::blank(format!("c{next}"),track_id,ClipKind::Text,label,start as f64/1e6,(end-start) as f64/1e6);
                clip.text=Some(placement.style.clone());
                clip.offset_x=placement.offset_x;clip.offset_y=placement.offset_y;clip.scale=placement.scale;
                clips.push(Arc::new(clip));next+=1;
            }
        }
        let mut media_ids=std::collections::BTreeMap::<String,String>::new();
        for effect in &self.sound_effects{
            let end=effect.start_us.checked_add(effect.duration_us).ok_or("Sound effect timing overflow")?;
            let intervals=map_narration_interval(effect.start_us,end,supporting)?;
            if intervals.is_empty(){return Err("Sound effect has no timeline interval".into());}
            if effect.fade_in_us>intervals[0].duration_us||effect.fade_out_us>intervals.last().unwrap().duration_us{
                return Err("A sound effect fade cannot cross a Supporting clips insertion; shorten the fade or split the effect".into());
            }
            let path=effect.audio.path.clone();
            let media_id=if let Some(id)=media_ids.get(&path){id.clone()}else{
                let id=format!("m{}",project.media.len()+1);
                project.media.push(cb::intro_audio_item(&effect.audio,id.clone()));
                media_ids.insert(path.clone(),id.clone());id
            };
            let label=Path::new(&path).file_name().unwrap_or_default().to_string_lossy().into_owned();
            for (index,interval) in intervals.iter().enumerate(){
                let timeline_start=interval.timeline_start_us.checked_add(intro_offset).ok_or("Sound effect timeline overflow")?;
                let source_start=effect.source_start_us.checked_add(interval.source_start_us-effect.start_us).ok_or("Sound effect source trim overflow")?;
                let mut clip=Clip::blank(format!("c{next}"),"T8",ClipKind::Audio,label.clone(),
                    timeline_start as f64/1e6,interval.duration_us as f64/1e6);
                clip.media_id=media_id.clone();clip.source_start=source_start as f64/1e6;
                clip.volume=effect.volume;
                clip.fade_in=if index==0{effect.fade_in_us as f64/1e6}else{0.0};
                clip.fade_out=if index+1==intervals.len(){effect.fade_out_us as f64/1e6}else{0.0};
                clips.push(Arc::new(clip));next+=1;
            }
        }
        for (track_id,needed) in [("T6",!self.typography.is_empty()),("T7",!self.captions.is_empty()),("T8",!self.sound_effects.is_empty())]{
            if needed&&!project.active().tracks.iter().any(|track|track.id==track_id){
                project.active_mut().tracks.push(Track{id:track_id.to_owned(),..Track::default()});
            }
        }
        let timeline=project.active_mut();
        timeline.clips.extend(clips);
        timeline.clips.sort_by(|a,b|a.start.total_cmp(&b.start));
        Ok(())
    }
    fn resolve_placements(&mut self,value:&Value,cache:&Path)->Result<(),String>{
        let mut clean=value.clone();
        if let Some(object)=clean.as_object_mut(){for field in ["videoSpeeds","typography","captions","soundEffects"]{object.remove(field);}}
        let value=&clean;
        let wants=crate::c_builder_input::is_v2(value)||value.get("supportingClips").is_some_and(|v|v.as_array().is_none_or(|r|!r.is_empty()));
        if !wants{return Ok(());}
        let folder=self.supporting_folder.as_ref().ok_or("Project requires Supporting clips/")?;
        let report=cb::scan(folder,&cache.join("c-builder-package-supporting.json"),|_,_|{})?;
        if let Some(error)=report.failures.first(){return Err(format!("Supporting media scan failed: {error}"));}
        if crate::c_builder_input::is_v2(value){
            self.placements=crate::c_builder_input::resolve_v2(value,self.duration(),Some(folder),&report.assets)?.into_iter().map(|p|cb::SupportingPlacement{
                asset:p.asset,media_filename:p.media_filename,source_start_us:p.source_start_us,source_end_us:p.source_end_us,segment_index:p.order,anchor_us:p.anchor_us}).collect();
        }else{
            let rows=value["supportingClips"].as_array().ok_or("supportingClips must be an array")?;
            if rows.len()>500{return Err("At most 500 supporting clips are allowed".into());}
            if value.get("schema").and_then(Value::as_str)!=Some(SCHEMA)&&value["supportingClipsVersion"].as_u64()!=Some(1){return Err("supportingClipsVersion must be 1".into());}
            let archive_root=crate::c_builder_used::supporting_archive_root(folder);
            let archived=crate::c_builder_used::archived_sources(&archive_root)?;
            for (order,row) in rows.iter().enumerate(){
                reject_unknown(row,&["sectionId","mediaFilename","sourceStartSeconds","sourceEndSeconds","durationSeconds","placement"])?;
                let section=if let Some(id)=row.get("sectionId").and_then(Value::as_str){self.sections.iter().find(|s|s.id==id).ok_or_else(||format!("Unknown section: {id}"))?}
                    else if self.sections.len()==1{&self.sections[0]}else{return Err("Supporting clip requires sectionId".into());};
                let filename=str_field(row,"mediaFilename")?;
                if filename.contains(['\\',':'])||!Path::new(filename).components().all(|component|matches!(component,Component::Normal(_))){
                    return Err(format!("Invalid relative file reference: {filename}"));
                }
                if crate::c_builder_used::archived_source_matches(&archived,&folder.join(filename)){continue;}
                let path=reference(folder,filename)?;
                let asset=report.assets.iter().find(|asset|Path::new(&asset.path)==path).ok_or_else(||format!("Unsupported supporting media: {filename}"))?.clone();
                let (start,end)=supporting_source_range(row,&asset)?;
                let placement=row.get("placement").ok_or("Missing supporting placement")?;
                let anchor=placement_anchor(placement,section)?;
                self.placements.push(cb::SupportingPlacement{asset,media_filename:filename.into(),source_start_us:(start*1e6).round() as u64,
                    source_end_us:(end*1e6).round() as u64,segment_index:order,anchor_us:section.source.offset_us+(anchor*1e6).round().min(section.source.duration_us as f64) as u64});
            }
        }
        self.placements.sort_by_key(|p|(p.anchor_us,p.segment_index));
        let paths=self.placements.iter().map(|p|PathBuf::from(&p.asset.path)).collect::<BTreeSet<_>>();
        for path in paths{self.remember(&path,false)?;}Ok(())
    }
}
fn matching_named_transcript(audio:&Path,files:&[PathBuf])->Result<Option<PathBuf>,String>{
    unique(files.iter().filter(|p|extension(p)=="json"&&p.file_stem().is_some_and(|s|s.to_string_lossy().eq_ignore_ascii_case(&audio.file_stem().unwrap_or_default().to_string_lossy()))).cloned().collect(),"matching transcripts")
}
fn is_narration_index(path:&Path)->bool {
    path.file_name().unwrap_or_default().to_string_lossy().eq_ignore_ascii_case("narration_sections.json")
        || path.file_name().unwrap_or_default().to_string_lossy().eq_ignore_ascii_case("narration-sections.json")
}
fn matching_transcript(audio:&Path,files:&[PathBuf])->Result<Option<PathBuf>,String>{
    let exact=matching_named_transcript(audio,files)?;
    if exact.is_some(){return Ok(exact);}
    unique(files.iter().filter(|p|extension(p)=="json"&&!is_narration_index(p)).cloned().collect(),"transcripts without an audio filename match")
}
fn reserved_root_json(path:&Path)->bool {
    let name=path.file_name().unwrap_or_default().to_string_lossy().to_ascii_lowercase();
    matches!(name.as_str(),"concat.json"|"planning-profile.json"|"timeline-plan.json")
        || name.starts_with("narration.") || is_narration_index(path)
}
fn is_manifest_value(path:&Path,value:&Value)->Result<bool,String>{
    if value.get("schema").and_then(Value::as_str)==Some(SCHEMA)||value.get("sections").is_some(){return Ok(true);}
    let root_layout=path.parent().map(|parent|cb::direct_child_dir_case_insensitive(parent,"Narration")).transpose()?.flatten().is_some();
    Ok(root_layout&&(crate::c_builder_input::is_v2(value)||value.get("supportingClips").is_some()
        ||value.get("supportingClipsVersion").is_some()||value.get("videoSpeeds").is_some()
        ||value.get("typography").is_some()||value.get("captions").is_some()||value.get("soundEffects").is_some()
        ||value.get("schema").is_some()))
}
fn manifest_priority(path:&Path,project_name:&str)->u8{
    let stem=path.file_stem().unwrap_or_default().to_string_lossy();
    let lower=stem.to_ascii_lowercase();
    if lower=="main"||lower.starts_with("main_")||lower.starts_with("main-"){0}
    else if stem.eq_ignore_ascii_case(project_name){1}
    else{2}
}
fn discover_manifest(root:&Path)->Result<Option<PathBuf>,String>{
    let project_name=root.file_name().unwrap_or_default().to_string_lossy();
    let mut candidates=Vec::new();
    let mut candidate_errors=Vec::new();
    for path in files(root)?.into_iter().filter(|path|extension(path)=="json"&&!reserved_root_json(path)){
        match read_json(&path){
            Ok((value,_)) if is_manifest_value(&path,&value)?=>candidates.push(path),
            Ok(_)=>{},
            Err(error)=>{
                let stem=path.file_stem().unwrap_or_default().to_string_lossy();
                if stem.eq_ignore_ascii_case("main")||stem.to_ascii_lowercase().starts_with("main_")
                    ||stem.eq_ignore_ascii_case(&project_name){
                    candidate_errors.push(format!("{}: {error}",path.display()));
                }
            }
        }
    }
    if candidates.is_empty(){
        if !candidate_errors.is_empty(){return Err(format!("Could not read candidate main project JSON: {}",candidate_errors.join("; ")));}
        return Ok(None);
    }
    let best=candidates.iter().map(|path|manifest_priority(path,&project_name)).min().unwrap_or(2);
    let mut preferred=candidates.into_iter().filter(|path|manifest_priority(path,&project_name)==best).collect::<Vec<_>>();
    preferred.sort();
    if preferred.len()>1{
        let names=preferred.iter().map(|path|path.file_name().unwrap_or_default().to_string_lossy()).collect::<Vec<_>>().join(", ");
        return Err(format!("Multiple valid main project JSON files found: {names}. Keep one preferred main JSON."));
    }
    Ok(preferred.pop())
}
/// Detect root instructions by structure; transcript-only JSON retains its old meaning.
pub fn is_manifest(path:&Path)->Result<bool,String>{
    let (value,_)=read_json(path)?;
    is_manifest_value(path,&value)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn scratch()->PathBuf{
        let root=std::env::temp_dir().join(format!("cb-package-{}-{}",std::process::id(),cb::random_seed()));
        fs::create_dir(&root).unwrap();root
    }
    #[test]
    fn optional_music_source_is_non_blocking_when_disabled_and_explicit_when_ambiguous(){
        let error=json!({"available":false,"error":"Multiple background music files found in project Music/. Keep only one audio file there."});
        assert!(validate_music_source_if_enabled(false,&error).is_ok());
        assert_eq!(validate_music_source_if_enabled(true,&error).unwrap_err(),
            "Multiple background music files found in project Music/. Keep only one audio file there.");
        assert!(validate_music_source_if_enabled(true,&json!({"available":false})).is_ok());
    }
    #[test]
    fn project_music_inventory_is_optional_and_rejects_multiple_audio_files(){
        let root=scratch().canonicalize().unwrap();
        let mut package=ProjectPackage::empty(Some(root.clone()),"story".into());
        assert_eq!(package.music_source()["available"],false);
        let folder=root.join("Music");fs::create_dir(&folder).unwrap();
        let first=folder.join("ambient.wav");fs::write(&first,b"one").unwrap();
        assert_eq!(package.music_source()["available"],true);
        assert_eq!(package.music_source()["path"].as_str(),Some(first.to_str().unwrap()));
        let second=folder.join("song.mp3");fs::write(&second,b"two").unwrap();
        let source=package.music_source();
        assert_eq!(source["available"],false);
        assert_eq!(source["error"].as_str(),Some("Multiple background music files found in project Music/. Keep only one audio file there."));
        assert!(package.music().is_err());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn unmatched_multiple_transcripts_require_explicit_pairing(){
        let audio=PathBuf::from("voice.mp3");
        assert!(matching_transcript(&audio,&["first.json".into(),"second.json".into()]).is_err());
        assert_eq!(matching_transcript(&audio,&["VOICE.JSON".into(),"other.json".into()]).unwrap(),Some("VOICE.JSON".into()));
    }
    #[test]
    fn references_resolve_case_but_cannot_escape_their_folder(){
        let root=scratch().canonicalize().unwrap();fs::write(root.join("S1.MP3"),b"audio").unwrap();
        assert_eq!(reference(&root,"s1.mp3").unwrap(),root.join("S1.MP3"));
        for unsafe_name in ["../S1.MP3","/S1.MP3","C:/S1.MP3","sub\\S1.MP3"]{assert!(reference(&root,unsafe_name).is_err());}
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn selected_package_rejects_rewritten_transcripts_even_with_original_size(){
        let root=scratch();let path=root.join("S1.json");fs::write(&path,b"{\"segments\":[]}").unwrap();
        let mut package=ProjectPackage::empty(None,"story".into());package.remember(&path,true).unwrap();
        fs::write(&path,b"{\"segments\":{}}").unwrap();assert!(package.verify().is_err());
        fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(test)]
mod ordered_section_tests {
    use super::*;
    fn section(id:&str,offset_us:u64,duration_us:u64)->Section{
        Section{id:id.into(),source:cb::NarrationSource{path:format!("{id}.mp3").into(),offset_us,duration_us},transcript:None,analysis:None}
    }
    fn asset(name:&str,kind:&str,duration:Option<f64>)->cb::Asset{
        serde_json::from_value(json!({"path":name,"keyword":"story","kind":kind,"size":1,"modified_ns":1,"duration":duration,
            "width":1920,"height":1080,"frame_rate":30.0,"frame_rate_fraction":"30/1","video_codec":"h264","audio_codec":"aac","has_audio":kind=="video","used_count":0})).unwrap()
    }
    #[test]
    fn boundary_placements_use_measured_section_duration_without_transcript(){
        let first=section("N1",0,4_250_000);let second=section("N2",4_250_000,6_500_000);
        assert_eq!(placement_anchor(&json!({"type":"after_section"}),&first).unwrap(),4.25);
        assert_eq!(placement_anchor(&json!({"type":"before_section"}),&second).unwrap(),0.0);
        assert_eq!(second.source.offset_us+(placement_anchor(&json!({"type":"after_section"}),&second).unwrap()*1e6).round() as u64,10_750_000);
        assert!(placement_anchor(&json!({"type":"after_section","timeSeconds":99}),&first).is_err());
        assert!(placement_anchor(&json!({"type":"after_section","segmentIndex":0}),&first).is_err());
    }
    #[test]
    fn untrimmed_videos_use_actual_duration_and_explicit_trims_still_validate(){
        let video=asset("S1C1.mp4","video",Some(7.125));
        assert_eq!(supporting_source_range(&json!({}),&video).unwrap(),(0.0,7.125));
        assert_eq!(supporting_source_range(&json!({"sourceStartSeconds":2,"sourceEndSeconds":5}),&video).unwrap(),(2.0,5.0));
        assert!(supporting_source_range(&json!({"sourceEndSeconds":8}),&video).is_err());
        assert!(supporting_source_range(&json!({"sourceStartSeconds":7.125}),&video).is_err());
        assert!(supporting_source_range(&json!({"sourceEndSeconds":5,"durationSeconds":4}),&video).is_err());
        assert!(supporting_source_range(&json!({}),&asset("broken.mp4","video",None)).is_err());
    }
    #[test]
    fn stills_require_an_explicit_display_length(){
        let image=asset("photo.jpg","image",None);
        assert!(supporting_source_range(&json!({}),&image).is_err());
        assert_eq!(supporting_source_range(&json!({"durationSeconds":4}),&image).unwrap(),(0.0,4.0));
        assert!(supporting_source_range(&json!({"durationSeconds":0}),&image).is_err());
    }
    #[test]
    fn ordered_boundary_clips_preserve_audio_and_json_order_on_expanded_timeline(){
        let sections=[section("N1",0,4_000_000),section("N2",4_000_000,6_000_000)];
        let body=cb::Shot{asset:asset("body.jpg","image",None),start_us:0,duration_us:10_000_000,speed:1.0,trim_us:0};
        let mut placements=Vec::new();
        for (order,(index,kind,name,length)) in [(0,"after_section","S1C1.mp4",3.0),(1,"before_section","S1C2.mp4",2.0),(1,"after_section","S2C1.mp4",1.5)].iter().enumerate(){
            let section=&sections[*index];let media=asset(name,"video",Some(*length));
            let (start,end)=supporting_source_range(&json!({}),&media).unwrap();
            placements.push(cb::SupportingPlacement{asset:media,media_filename:name.to_string(),source_start_us:(start*1e6).round() as u64,
                source_end_us:(end*1e6).round() as u64,segment_index:order,
                anchor_us:section.source.offset_us+(placement_anchor(&json!({"type":kind}),section).unwrap()*1e6).round() as u64});
        }
        let assembled=cb::assemble_supporting_clips(&[body],10.0,&placements).unwrap();
        assert_eq!(assembled.total_duration_us,16_500_000);
        assert_eq!(assembled.narration_parts.iter().map(|p|p.duration_us).sum::<u64>(),10_000_000);
        assert_eq!(assembled.narration_parts[1].source_start_us,4_000_000);
        assert_eq!(assembled.narration_parts[1].timeline_start_us,9_000_000);
        assert_eq!(assembled.placements.iter().map(|p|p.media_filename.as_str()).collect::<Vec<_>>(),vec!["S1C1.mp4","S1C2.mp4","S2C1.mp4"]);
    }
    #[test]
    fn timestamp_and_segment_placements_remain_available(){
        let mut part=section("N1",0,10_000_000);
        part.transcript=Some("N1.json".into());
        part.analysis=Some(intelligence::NarrationAnalysis{segments:vec![intelligence::TranscriptSegment{
            id:"seg1".into(),has_source_id:true,start_us:1_000_000,end_us:3_000_000,text:"Narration".into()}],
            context:String::new(),signature:String::new(),has_segment_ids:true});
        assert_eq!(placement_anchor(&json!({"type":"at_time","timeSeconds":2.5}),&part).unwrap(),2.5);
        assert_eq!(placement_anchor(&json!({"type":"after_segment","segmentId":"seg1"}),&part).unwrap(),3.0);
        assert_eq!(placement_anchor(&json!({"type":"before_segment","segmentIndex":0}),&part).unwrap(),1.0);
        assert!(placement_anchor(&json!({"type":"at_time","timeSeconds":11}),&part).is_err());
    }
}

#[cfg(test)]
mod script_section_tests {
    use super::*;
    #[test]
    fn script_text_is_preserved_with_only_a_measured_section_span(){
        let text="First paragraph.\n\nSecond paragraph stays unchanged.";
        let parsed=script_section_analysis("section_001",Some(text),50_112_000).unwrap().unwrap();
        assert_eq!(parsed.segments.len(),1);assert_eq!(parsed.segments[0].text,text);
        assert_eq!(parsed.segments[0].end_us,50_112_000);assert!(!parsed.has_segment_ids);
        let section=Section{id:"section_001".into(),source:cb::NarrationSource{path:"section_001.mp3".into(),offset_us:0,duration_us:50_112_000},transcript:None,analysis:Some(parsed)};
        assert_eq!(placement_anchor(&json!({"type":"after_section"}),&section).unwrap(),50.112);
        assert!(placement_anchor(&json!({"type":"after_segment","segmentIndex":0}),&section).is_err());
    }
    #[test]
    fn missing_script_text_leaves_manual_selection_available_without_fake_transcript(){
        assert!(script_section_analysis("N1",None,1_000_000).unwrap().is_none());
        assert!(script_section_analysis("N1",Some("   "),1_000_000).is_err());
    }
}

#[cfg(test)]
mod refreshed_transcript_tests {
    use super::*;
    #[test]
    fn refreshing_inventory_discovers_new_section_transcripts_without_using_the_tts_manifest(){
        let audio=PathBuf::from("Narration/section_001.mp3");
        let mut files=vec![PathBuf::from("Narration/narration_sections.json")];
        assert!(matching_named_transcript(&audio,&files).unwrap().is_none());
        files.push("Narration/SECTION_001.JSON".into());
        assert_eq!(matching_named_transcript(&audio,&files).unwrap(),Some("Narration/SECTION_001.JSON".into()));
        files.pop();assert!(matching_named_transcript(&audio,&files).unwrap().is_none());
    }
    #[test]
    fn ambiguous_case_variants_are_reported_instead_of_picking_an_arbitrary_transcript(){
        let audio=PathBuf::from("section_001.mp3");
        assert!(matching_named_transcript(&audio,&["section_001.json".into(),"SECTION_001.JSON".into()]).is_err());
    }
}

#[cfg(test)]
mod manifest_discovery_tests {
    use super::*;
    fn scratch()->PathBuf{
        let root=std::env::temp_dir().join(format!("cb-manifest-{}-{}",std::process::id(),cb::random_seed()));
        fs::create_dir(&root).unwrap();root
    }
    #[test]
    fn main_named_manifest_wins_over_project_named_and_unrelated_json(){
        let root=scratch();
        fs::create_dir(root.join("Narration")).unwrap();
        let main=root.join("main_story.json");
        let project=root.join("story.json");
        fs::write(&main,json!({"schema":SCHEMA,"version":1,"sections":[{"id":"S1","audio":"voice.mp3"}]}).to_string()).unwrap();
        fs::write(&project,json!({"schema":SCHEMA,"version":1,"sections":[{"id":"S2","audio":"other.mp3"}]}).to_string()).unwrap();
        fs::write(root.join("notes.json"),json!({"segments":[]}).to_string()).unwrap();
        assert_eq!(discover_manifest(&root).unwrap(),Some(main));
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn transcript_only_json_does_not_block_audio_only_fallback(){
        let root=scratch();
        fs::create_dir(root.join("Narration")).unwrap();
        fs::write(root.join("transcript.json"),json!({"segments":[{"start":0,"end":1,"text":"hello"}]}).to_string()).unwrap();
        assert_eq!(discover_manifest(&root).unwrap(),None);
        assert_eq!(matching_transcript(Path::new("voice.mp3"),&[root.join("Narration/narration_sections.json")]).unwrap(),None);
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn equally_preferred_main_manifests_are_reported_as_ambiguous(){
        let root=scratch();
        fs::create_dir(root.join("Narration")).unwrap();
        for name in ["main_story.json","main_story_copy.json"]{
            fs::write(root.join(name),json!({"schema":SCHEMA,"version":1,"sections":[{"id":"S1","audio":"voice.mp3"}]}).to_string()).unwrap();
        }
        assert!(discover_manifest(&root).unwrap_err().contains("Multiple valid main project JSON files"));
        fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(test)]
mod video_speed_tests {
    use super::*;
    fn scratch()->PathBuf{
        let root=std::env::temp_dir().join(format!("cb-speed-{}-{}",std::process::id(),cb::random_seed()));
        fs::create_dir(&root).unwrap();root
    }
    fn video_asset(path:&Path)->cb::Asset{
        serde_json::from_value(json!({"path":path.to_string_lossy().into_owned(),"keyword":"footwork","kind":"video","size":1,"modified_ns":1,
            "duration":10.0,"width":1920,"height":1080,"frame_rate":30.0,"frame_rate_fraction":"30/1",
            "video_codec":"h264","audio_codec":"aac","has_audio":true,"used_count":0})).unwrap()
    }
    #[test]
    fn speed_rules_resolve_inside_clips_and_apply_per_occurrence(){
        let root=scratch().canonicalize().unwrap();
        let clips=root.join("Clips");fs::create_dir(&clips).unwrap();
        let path=clips.join("footwork.mp4");fs::write(&path,b"video").unwrap();
        let path=path.canonicalize().unwrap();
        let mut package=ProjectPackage::empty(Some(root.clone()),"story".into());
        package.clips_folder=Some(clips);
        package.resolve_video_speeds(&json!({"videoSpeeds":[
            {"mediaFilename":"footwork.mp4","occurrence":1,"speed":0.75},
            {"mediaFilename":"footwork.mp4","occurrence":2,"speed":1.5}
        ]})).unwrap();
        let asset=video_asset(&path);
        let mut shots=vec![
            cb::Shot{asset:asset.clone(),start_us:0,duration_us:2_000_000,speed:1.0,trim_us:0},
            cb::Shot{asset:asset.clone(),start_us:2_000_000,duration_us:2_000_000,speed:1.0,trim_us:2_000_000},
        ];
        package.apply_video_speeds(&mut shots,&[asset]).unwrap();
        assert!((shots[0].speed-0.75).abs()<0.0001);
        assert!((shots[1].speed-1.5).abs()<0.0001);
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn speed_rules_reject_invalid_ranges_and_duplicate_sources(){
        let root=scratch().canonicalize().unwrap();
        let clips=root.join("Clips");fs::create_dir(&clips).unwrap();
        fs::write(clips.join("footwork.mp4"),b"video").unwrap();
        let mut package=ProjectPackage::empty(Some(root.clone()),"story".into());
        package.clips_folder=Some(clips);
        assert!(package.resolve_video_speeds(&json!({"videoSpeeds":[{"mediaFilename":"footwork.mp4","speed":0.01}]})).is_err());
        assert!(package.resolve_video_speeds(&json!({"videoSpeeds":[{"mediaFilename":"footwork.mp4","occurrence":0,"speed":1.0}]})).is_err());
        assert!(package.resolve_video_speeds(&json!({"videoSpeeds":[
            {"mediaFilename":"footwork.mp4","speed":1.0},{"mediaFilename":"footwork.mp4","speed":1.5}
        ]})).is_err());
        fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(test)]
mod timeline_instruction_tests {
    use super::*;
    #[test]
    fn typography_and_caption_json_parse_with_native_text_styles(){
        let value=json!({
            "typography":[{"text":"FOOTWORK","startSeconds":1.0,"durationSeconds":2.0,
                "style":{"fontSize":0.08,"fontWeight":700},"offsetY":-0.1}],
            "captions":[{"text":"Stay balanced.","startSeconds":3.0,"endSeconds":4.0}]
        });
        let typography=parse_text_placements(&value,"typography",8.0,false).unwrap();
        let captions=parse_text_placements(&value,"captions",8.0,true).unwrap();
        assert_eq!(typography.len(),1);
        assert_eq!(typography[0].text,"FOOTWORK");
        assert!((typography[0].style.font_size-0.08).abs()<0.0001);
        assert_eq!(captions.len(),1);
        assert_eq!(captions[0].style.font_family,"\"Hanken Grotesk\"");
        assert_eq!(captions[0].style.font_weight,600.0);
        assert!((captions[0].offset_y-0.35).abs()<0.0001);
    }
    #[test]
    fn text_instruction_timing_and_unknown_style_fields_are_rejected(){
        assert!(parse_text_placements(&json!({"captions":[{"text":"late","startSeconds":8.0,"endSeconds":9.0}]}),"captions",8.0,true).is_err());
        assert!(parse_text_placements(&json!({"typography":[{"text":"x","startSeconds":0.0,"durationSeconds":1.0,"style":{"unknownField":1}}]}),"typography",8.0,false).is_err());
    }
    #[test]
    fn narration_time_mapping_respects_supporting_insertions(){
        let plan=cb::SupportingAssembly{
            shots:Vec::new(),
            narration_parts:vec![
                cb::NarrationPart{source_start_us:0,timeline_start_us:0,duration_us:2_000_000},
                cb::NarrationPart{source_start_us:2_000_000,timeline_start_us:4_000_000,duration_us:3_000_000},
            ],
            placements:Vec::new(),narration_duration_us:5_000_000,total_duration_us:7_000_000,
        };
        assert_eq!(map_narration_time(2_000_000,true,Some(&plan)).unwrap(),2_000_000);
        assert_eq!(map_narration_time(2_000_000,false,Some(&plan)).unwrap(),4_000_000);
        let intervals=map_narration_interval(1_000_000,3_000_000,Some(&plan)).unwrap();
        assert_eq!(intervals.len(),2);
        assert_eq!(intervals[0].timeline_start_us,1_000_000);
        assert_eq!(intervals[1].timeline_start_us,4_000_000);
        assert_eq!(intervals.iter().map(|p|p.duration_us).sum::<u64>(),2_000_000);
    }
}

#[cfg(test)]
mod manifest_fallback_tests {
    use super::*;
    #[test]
    fn valid_project_manifest_survives_a_malformed_secondary_candidate(){
        let root=std::env::temp_dir().join(format!("cb-manifest-fallback-{}-{}",std::process::id(),cb::random_seed()));
        fs::create_dir(&root).unwrap();fs::create_dir(root.join("Narration")).unwrap();
        fs::write(root.join("main_story.json"),b"{ malformed").unwrap();
        let project=root.join("story.json");
        fs::write(&project,json!({"schema":SCHEMA,"version":1,"sections":[{"id":"S1","audio":"voice.mp3"}]}).to_string()).unwrap();
        assert_eq!(discover_manifest(&root).unwrap(),Some(project));
        fs::remove_dir_all(root).unwrap();
    }
}
