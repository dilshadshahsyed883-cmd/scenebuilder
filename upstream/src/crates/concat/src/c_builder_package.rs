// SPDX-License-Identifier: AGPL-3.0-or-later
//! Project-folder discovery and section timing. No UI, audio rendering, or second planner.
use crate::{c_builder as cb, c_builder_intelligence as intelligence};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, fs, path::{Component, Path, PathBuf}};

pub const SCHEMA: &str = "concat.cbuilder.project";
#[derive(Clone, Debug)]
pub struct Section {
    pub id: String,
    pub source: cb::NarrationSource,
    pub transcript: Option<PathBuf>,
    pub analysis: Option<intelligence::NarrationAnalysis>,
}
#[derive(Clone, Debug)]
pub struct ProjectPackage {
    /// None for a manually selected transcript outside a project package.
    pub root: Option<PathBuf>,
    pub name: String,
    pub manifest: Option<PathBuf>,
    pub sections: Vec<Section>,
    pub analysis: Option<intelligence::NarrationAnalysis>,
    pub supporting_folder: Option<PathBuf>,
    pub placements: Vec<cb::SupportingPlacement>,
    pub planning: Option<String>,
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
    pub fn music(&self)->Result<Option<cb::IntroAudio>,String>{
        let Some(folder)=self.folder("Music")? else {return Ok(None);};
        let path=unique(files(&folder)?.into_iter().filter(|p|is_audio(p)).collect(),"background music files")?;
        path.map(|path|cb::probe_intro_audio(&path)).transpose()
    }
    pub fn music_source(&self)->Value{
        let inspect=||->Result<Value,String>{
            let Some(folder)=self.folder("Music")? else{return Ok(json!({"available":false}));};
            let Some(path)=unique(files(&folder)?.into_iter().filter(|p|is_audio(p)).collect(),"background music files")? else{return Ok(json!({"available":false}));};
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
    fn empty(root:Option<PathBuf>,name:String)->Self{Self{root,name,manifest:None,sections:Vec::new(),analysis:None,
        supporting_folder:None,placements:Vec::new(),planning:None,identities:Vec::new()}}
    fn add_section(&mut self,id:String,audio:PathBuf,transcript:Option<PathBuf>)->Result<(),String>{
        if !is_audio(&audio){return Err("Section audio must be a supported audio file".into());}
        let before=stamp(&audio)?;
        let seconds=cb::narration_seconds(&audio)?;
        if seconds>86_400.0{return Err("Narration section exceeds 24 hours".into());}
        let duration_us=(seconds*1e6).round() as u64;
        let offset_us=self.sections.iter().map(|s|s.source.duration_us).sum::<u64>();
        if duration_us==0||offset_us+duration_us>86_400_000_000{return Err("Total narration must be between 0 and 24 hours".into());}
        let analysis=transcript.as_ref().map(|path|intelligence::load_from_json_path(path,duration_us as f64/1e6)).transpose()?.flatten();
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
        if !segments.is_empty(){self.analysis=Some(intelligence::NarrationAnalysis{segments,context:context.join(" "),
            signature:format!("{:x}",Sha256::digest(format!("{:?}",self.identities).as_bytes())),has_segment_ids:true});}
    }
    pub fn load(root:&Path,selected_manifest:Option<&Path>,cache:&Path)->Result<Self,String>{
        let root=root.canonicalize().map_err(|e|e.to_string())?;
        let narration=cb::direct_child_dir_case_insensitive(&root,"Narration")?.ok_or("Project folder is missing Narration/")?;
        let name=root.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let mut package=Self::empty(Some(root.clone()),name);
        let manifest=match selected_manifest {Some(path)=>Some(path.canonicalize().map_err(|e|e.to_string())?),None=>unique(files(&root)?.into_iter().filter(|p|extension(p)=="json"&&!matches!(p.file_name().unwrap_or_default().to_str(),Some("concat.json"|"planning-profile.json"))&&!p.file_name().unwrap_or_default().to_string_lossy().starts_with("narration.")).collect(),"root project JSON files")?};
        if manifest.as_ref().is_some_and(|path|path.parent()!=Some(root.as_path())){return Err("Main project JSON must be in the project root".into());}
        let value=manifest.as_ref().map(|path|read_json(path).map(|r|r.0)).transpose()?;
        if let Some(path)=manifest.as_ref(){package.remember(path,true)?;package.manifest=Some(path.clone());}
        let narration_files=files(&narration)?;
        if let Some(value)=value.as_ref().filter(|value|value.get("schema").and_then(Value::as_str)==Some(SCHEMA)) {
            reject_unknown(value,&["schema","version","project","sections","supportingClips","planning"])?;
            if value["version"].as_u64()!=Some(1){return Err("Unsupported project JSON version".into());}
            if let Some(project)=value.get("project") {
                reject_unknown(project,&["name"])?;
                package.name=str_field(project,"name")?.to_owned();
            }
            let rows=value["sections"].as_array().ok_or("Project JSON requires sections in playback order")?;
            if rows.is_empty()||rows.len()>500{return Err("Project must contain between 1 and 500 sections".into());}
            let mut ids=BTreeSet::new();let mut used_audio=BTreeSet::new();
            for row in rows {
                reject_unknown(row,&["id","audio","transcript"])?;
                let id=str_field(row,"id")?.to_owned();
                if !ids.insert(id.clone()){return Err(format!("Duplicate section ID: {id}"));}
                let audio=reference(&narration,str_field(row,"audio")?)?;
                if !used_audio.insert(audio.clone()){return Err("Section audio is referenced more than once".into());}
                let transcript=reference(&narration,str_field(row,"transcript")?)?;
                package.add_section(id,audio,Some(transcript))?;
            }
            if let Some(planning)=value.get("planning") {
                let profile=concat_project::planning::Profile::from_json(&planning.to_string())?;
                package.planning=Some(serde_json::to_string_pretty(&profile).map_err(|e|e.to_string())?);
            }
        }else{
            if let Some(value)=value.as_ref().filter(|v|!crate::c_builder_input::is_v2(v)){
                reject_unknown(value,&["supportingClipsVersion","supportingClips","segments","cues","sourceSegments","words","title","topic","subject","description","language"])?;
            }
            if value.as_ref().is_some_and(|v|v.get("sections").is_some()||v.get("schema").and_then(Value::as_str).is_some_and(|s|s!=crate::c_builder_input::INPUT_SCHEMA)) {
                return Err("Unsupported main project schema; use concat.cbuilder.project version 1".into());
            }
            let audio=unique(narration_files.iter().filter(|p|is_audio(p)).cloned().collect(),"narration audios without section ordering")?.ok_or("Narration folder contains no audio")?;
            let transcript=matching_transcript(&audio,&narration_files)?;
            package.add_section("S1".into(),audio,transcript)?;
        }
        package.finish_analysis();
        package.supporting_folder=cb::direct_child_dir_case_insensitive(&root,"Supporting clips")?;
        if let Some(value)=value.as_ref(){package.resolve_placements(value,cache)?;}
        else if let Some(transcript)=package.sections[0].transcript.as_ref(){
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
        package.add_section("S1".into(),audio,Some(path))?;package.finish_analysis();Ok(package)
    }
    fn resolve_placements(&mut self,value:&Value,cache:&Path)->Result<(),String>{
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
            for (order,row) in rows.iter().enumerate(){
                reject_unknown(row,&["sectionId","mediaFilename","sourceStartSeconds","sourceEndSeconds","placement"])?;
                let section=if let Some(id)=row.get("sectionId").and_then(Value::as_str){self.sections.iter().find(|s|s.id==id).ok_or_else(||format!("Unknown section: {id}"))?}
                    else if self.sections.len()==1{&self.sections[0]}else{return Err("Supporting clip requires sectionId".into());};
                let filename=str_field(row,"mediaFilename")?;
                let path=reference(folder,filename)?;
                let asset=report.assets.iter().find(|asset|Path::new(&asset.path)==path).ok_or_else(||format!("Unsupported supporting media: {filename}"))?.clone();
                let start=number(row,"sourceStartSeconds")?;let end=number(row,"sourceEndSeconds")?;
                if asset.kind=="video"&&!asset.duration.is_some_and(|duration|duration.is_finite()&&duration>0.0){return Err(format!("Supporting video has no usable duration: {filename}"));}
                if start<0.0||end<=start||(end*1e6).round()<=(start*1e6).round()||end>86_400.0||asset.duration.is_some_and(|d|end>d+0.001)||asset.kind=="image"&&start!=0.0{return Err(format!("Invalid local source trim for {filename}"));}
                let placement=row.get("placement").ok_or("Missing supporting placement")?;
                reject_unknown(placement,&["type","segmentIndex","segmentId","timeSeconds"])?;
                let anchor=match str_field(placement,"type")?{
                    "at_time"=>number(placement,"timeSeconds")?,
                    kind @ ("after_segment"|"before_segment")=>{
                        let analysis=section.analysis.as_ref().ok_or("Supporting segment placement requires a transcript")?;
                        let segment=if let Some(id)=placement.get("segmentId").and_then(Value::as_str){analysis.segments.iter().find(|s|s.id==id)}else{
                            placement.get("segmentIndex").and_then(Value::as_u64).and_then(|i|usize::try_from(i).ok()).and_then(|i|analysis.segments.get(i))
                        }.ok_or("Unknown supporting placement segment")?;
                        if kind=="after_segment"{segment.end_us as f64/1e6}else{segment.start_us as f64/1e6}
                    },
                    other=>return Err(format!("Unsupported supporting placement type: {other}")),
                };
                if anchor<0.0||anchor>section.source.duration_us as f64/1e6+0.001{return Err("Supporting placement is outside its section audio".into());}
                self.placements.push(cb::SupportingPlacement{asset,media_filename:filename.into(),source_start_us:(start*1e6).round() as u64,
                    source_end_us:(end*1e6).round() as u64,segment_index:order,anchor_us:section.source.offset_us+(anchor*1e6).round().min(section.source.duration_us as f64) as u64});
            }
        }
        self.placements.sort_by_key(|p|(p.anchor_us,p.segment_index));
        let paths=self.placements.iter().map(|p|PathBuf::from(&p.asset.path)).collect::<BTreeSet<_>>();
        for path in paths{self.remember(&path,false)?;}Ok(())
    }
}
fn matching_transcript(audio:&Path,files:&[PathBuf])->Result<Option<PathBuf>,String>{
    let exact=unique(files.iter().filter(|p|extension(p)=="json"&&p.file_stem().is_some_and(|s|s.to_string_lossy().eq_ignore_ascii_case(&audio.file_stem().unwrap_or_default().to_string_lossy()))).cloned().collect(),"matching transcripts")?;
    if exact.is_some(){return Ok(exact);}
    unique(files.iter().filter(|p|extension(p)=="json").cloned().collect(),"transcripts without an audio filename match")
}
/// Detect root instructions by structure; transcript-only JSON retains its old meaning.
pub fn is_manifest(path:&Path)->Result<bool,String>{
    let (value,_)=read_json(path)?;
    if value.get("schema").and_then(Value::as_str)==Some(SCHEMA)||value.get("sections").is_some(){return Ok(true);}
    let root_layout=path.parent().map(|parent|cb::direct_child_dir_case_insensitive(parent,"Narration")).transpose()?.flatten().is_some();
    Ok(root_layout&&(crate::c_builder_input::is_v2(&value)||value.get("supportingClips").is_some()||value.get("schema").is_some()))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn scratch()->PathBuf{
        let root=std::env::temp_dir().join(format!("cb-package-{}-{}",std::process::id(),cb::random_seed()));
        fs::create_dir(&root).unwrap();root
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
