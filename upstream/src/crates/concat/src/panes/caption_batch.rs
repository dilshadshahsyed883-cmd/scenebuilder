// SPDX-License-Identifier: AGPL-3.0-or-later
//! Shared GUI/headless narration targeting, durable outcomes and retry planning.
use std::{collections::{BTreeMap,BTreeSet,VecDeque},path::{Path,PathBuf},io::Write};
use concat_project::{model::{ClipKind,Project},drag_edit};
use serde::{Deserialize,Serialize};
use serde_json::{Value,json};
const STATE_FILE:&str="narration-caption-state.json";
#[derive(Default,Serialize,Deserialize)]
#[serde(default,rename_all="camelCase",deny_unknown_fields)]
pub(crate) struct GroqBatch {
    pub project:String,
    pub sources:Vec<String>,
    pub pending:VecDeque<String>,
    pub current:Option<String>,
    pub completed:BTreeSet<String>,
    pub failed:BTreeMap<String,String>,
    pub bindings:BTreeMap<String,Value>,
    pub timeline:String,
    pub sections:bool,
    pub run_token:String,
}
/// Explicit C Builder ownership identifies narration independently of lane or selection.
/// Section media IDs also identify already generated current-format projects.
pub(crate) fn narration_sources(project:&Project)->Vec<String>{
    let mut clips:Vec<_>=project.active().clips.iter().filter(|c|{
        c.kind==ClipKind::Audio && !c.extra.contains_key("canvasOwner") &&
        (c.extra.get("captionRole").and_then(Value::as_str)==Some("narration") ||
         c.media_id.strip_prefix("cb-section-").is_some_and(|n|!n.is_empty()&&n.bytes().all(|b|b.is_ascii_digit())))
    }).collect();
    clips.sort_by(|a,b|a.start.total_cmp(&b.start).then(a.id.cmp(&b.id)));
    clips.into_iter().map(|c|c.id.clone()).collect()
}
fn track_hint(project:&Project,track_id:&str)->String{
    let mut hint=track_id.to_lowercase();
    if let Some(track)=project.active().tracks.iter().find(|t|t.id==track_id){
        for key in ["name","label","role","title"]{
            if let Some(value)=track.extra.get(key).and_then(Value::as_str){
                hint.push(' ');hint.push_str(&value.to_lowercase());
            }
        }
    }
    hint
}
/// S#C# supporting clip name, with or without a file extension.
pub(crate) fn is_supporting_name(name:&str)->bool{
    let stem=name.trim().rsplit(|c|c=='/'||c=='\\').next().unwrap_or(name);
    let stem=stem.rsplit_once('.').map_or(stem,|(stem,_)|stem);
    let Some(rest)=stem.strip_prefix(|c|c=='S'||c=='s') else{return false;};
    let Some((scene,clip))=rest.split_once(|c|c=='C'||c=='c') else{return false;};
    !scene.is_empty()&&!clip.is_empty()
        &&scene.bytes().all(|b|b.is_ascii_digit())
        &&clip.bytes().all(|b|b.is_ascii_digit())
}
/// Inspector Sources control: narration audio and/or supporting video clips.
/// Returns (clip ids in timeline order, narration found, supporting found).
/// B-Roll descriptive names never classify as supporting; music/SFX audio
/// never classifies as narration.
pub(crate) fn caption_sources(project:&Project,narration:bool,supporting:bool)->(Vec<String>,usize,usize){
    let mut picked:Vec<(f64,String,bool)>=Vec::new();
    for clip in &project.active().clips{
        if clip.extra.contains_key("canvasOwner"){continue;}
        let hint=track_hint(project,&clip.track_id);
        let is_narration=clip.kind==ClipKind::Audio
            &&!hint.contains("music")&&!hint.contains("sfx")&&!hint.contains("sound effect")
            &&(clip.extra.get("captionRole").and_then(Value::as_str)==Some("narration")
                ||clip.media_id.strip_prefix("cb-section-").is_some_and(|n|!n.is_empty()&&n.bytes().all(|b|b.is_ascii_digit()))
                ||hint.contains("narration")||hint.contains("voiceover")||hint.contains("voice-over"));
        let is_supporting=clip.kind==ClipKind::Video
            &&(is_supporting_name(&clip.name)||hint.contains("supporting"));
        if narration&&is_narration{picked.push((clip.start,clip.id.clone(),false));}
        else if supporting&&is_supporting{picked.push((clip.start,clip.id.clone(),true));}
    }
    picked.sort_by(|a,b|a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    picked.dedup_by(|a,b|a.1==b.1);
    let narration_found=picked.iter().filter(|p|!p.2).count();
    let supporting_found=picked.iter().filter(|p|p.2).count();
    (picked.into_iter().map(|p|p.1).collect(),narration_found,supporting_found)
}
fn source_binding(project:&Project,dir:&Path,id:&str)->Value{
    let Some(c)=project.active().clip(id) else{return Value::Null;};
    let media=project.media_by_id(&c.media_id);
    let path=media.map(|m|PathBuf::from(&m.path)).map(|p|if p.is_absolute(){p}else{dir.join(p)});
    let stamp=path.as_ref().and_then(|p|std::fs::metadata(p).ok()).map(|m|json!({
        "bytes":m.len(),"modified":m.modified().ok().and_then(|t|t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d|d.as_nanos().to_string())}));
    json!({"timeline":project.active().id,"media":c.media_id,"path":path,"stamp":stamp,
        "sourceStart":c.source_start,"duration":c.duration,"speed":c.speed,"speedCurve":c.speed_curve,"audioStream":c.audio_stream,
        "start":c.start,"compound":drag_edit::group_of(c),"kind":c.kind})
}
impl GroqBatch {
    pub fn select(previous:Option<Self>,project:String,sources:Vec<String>)->Self{
        if let Some(mut batch)=previous.filter(|b|b.project==project&&b.sources==sources&&!b.failed.is_empty()){
            batch.pending=batch.failed.keys().cloned().collect();batch.failed.clear();batch.current=None;batch
        }else{Self{project,pending:sources.clone().into(),sources,..Self::default()}}
    }
    pub fn next(&mut self)->Option<String>{let source=self.pending.pop_front();self.current=source.clone();source}
    pub fn finish(&mut self,source:String,result:Result<(),String>){
        if self.current.as_deref()!=Some(source.as_str()){return;}self.current=None;
        match result {Ok(())=>{self.failed.remove(&source);self.completed.insert(source);},Err(error)=>{self.completed.remove(&source);self.failed.insert(source,error);}}
    }
    pub fn cancel(&mut self){
        for source in self.pending.drain(..){self.failed.insert(source,"Caption generation cancelled before this section".into());}
    }
    pub fn status(&self)->Value{
        json!({"requested":self.sources.len(),"completed":self.completed.len(),"failed":self.failed.len(),
            "pending":self.pending.len(),"currentClipId":self.current,"failedClips":self.failed,
            "retryFailedAvailable":!self.failed.is_empty(),"state":if self.current.is_some()||!self.pending.is_empty(){"running"}else if !self.failed.is_empty(){"failed"}else{"ready"}})
    }
    pub fn progress(&self)->String{
        format!("{} of {} clips completed — {} failed{}",self.completed.len(),self.sources.len(),self.failed.len(),
            self.current.as_ref().map(|_|" — processing next section").unwrap_or(""))
    }
    pub fn project_matches(&self,dir:&Path)->bool{
        dir.canonicalize().ok().zip(Path::new(&self.project).canonicalize().ok()).is_some_and(|(a,b)|a==b)
    }
    pub fn plan(dir:&Path,project:&Project,retry:bool)->Result<Self,String>{
        let canonical=dir.canonicalize().map_err(|e|e.to_string())?;let dir=canonical.as_path();
        let ids=narration_sources(project);
        if ids.is_empty(){return Err("No narration sections were found in this timeline".into());}
        if ids.len()>2000{return Err("Too many narration sections (maximum 2000)".into());}
        let path=dir.to_string_lossy().into_owned();
        let mut batch=if retry {Self::load(dir,project)?.ok_or("No saved section-caption results to retry")?}
            else{Self{project:path.clone(),sources:ids.clone(),..Self::default()}};
        if retry {
            batch.pending=ids.iter().filter(|id|batch.failed.contains_key(*id)).cloned().collect();
            if batch.pending.is_empty(){return Err("No failed narration sections to retry".into());}
            for id in &batch.pending {batch.failed.remove(id);}
        }else{batch.pending=ids.iter().cloned().collect();}
        batch.run_token=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos().to_string();
        batch.current=None;batch.timeline=project.active().id.clone();batch.sections=true;batch.sources=ids;
        batch.bindings=batch.sources.iter().map(|id|(id.clone(),source_binding(project,dir,id))).collect();
        batch.save()?;Ok(batch)
    }
    pub fn load(dir:&Path,project:&Project)->Result<Option<Self>,String>{
        let canonical=dir.canonicalize().map_err(|e|e.to_string())?;let dir=canonical.as_path();
        let path=dir.join(STATE_FILE);
        let meta=match std::fs::symlink_metadata(&path){Ok(m)=>m,Err(e) if e.kind()==std::io::ErrorKind::NotFound=>return Ok(None),Err(e)=>return Err(e.to_string())};
        if !meta.is_file()||meta.file_type().is_symlink()||meta.len()>4*1024*1024{return Err("Invalid caption progress file".into());}
        let mut batch:Self=serde_json::from_slice(&std::fs::read(&path).map_err(|e|e.to_string())?).map_err(|e|format!("Invalid caption progress: {e}"))?;
        if batch.project!=dir.to_string_lossy() || batch.timeline!=project.active().id || batch.sources.len()>2000{return Ok(None);}
        let ids=narration_sources(project);
        if !batch.sections{return Ok(None);}
        for id in &ids{
            let unchanged=batch.bindings.get(id)==Some(&source_binding(project,dir,id));
            let captions=project.active().clips.iter().any(|c|c.extra.get("gpuCaptionSource").and_then(Value::as_str)==Some(id.as_str()));
            if !unchanged || (batch.completed.contains(id)&&!captions){
                batch.completed.remove(id);batch.failed.insert(id.clone(),"Narration or captions changed; regenerate this section".into());
            }else if !batch.completed.contains(id) && !batch.failed.contains_key(id){
                batch.failed.insert(id.clone(),"Caption pass interrupted; retry this section".into());
            }
        }
        batch.sources=ids.clone();batch.completed.retain(|id|ids.contains(id));batch.failed.retain(|id,_|ids.contains(id));
        batch.pending.clear();batch.current=None;Ok(Some(batch))
    }
    pub fn save(&self)->Result<(),String>{
        if !self.sections{return Ok(());}
        let dir=Path::new(&self.project);
        let pending=dir.join(format!("caption-state-{}-{}.pending",std::process::id(),std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos()));
        let bytes=serde_json::to_vec(self).map_err(|e|e.to_string())?;
        if bytes.len()>4*1024*1024{return Err("Caption progress exceeds 4 MiB".into());}
        let result=(||{let mut file=std::fs::OpenOptions::new().write(true).create_new(true).open(&pending).map_err(|e|e.to_string())?;
            file.write_all(&bytes).and_then(|_|file.sync_all()).map_err(|e|e.to_string())?;drop(file);
            std::fs::rename(&pending,dir.join(STATE_FILE)).map_err(|e|e.to_string())})();
        if result.is_err(){let _=std::fs::remove_file(pending);}result
    }
}

/// Reject stale C Builder transcripts before interpreting their playback clock.
pub(crate) fn validate_builder_binding(value:&Value,source:&str,bytes:u64,modified_ns:Option<u128>,source_start:f64,duration:f64,speed:f64)->Result<(),String>{
    let Some(stamp)=value.get("builderAudioStamp") else{return Ok(());};
    let window=if let Some(window)=value.get("builderSourceWindow"){
        [("sourceStart",source_start),("duration",duration),("speed",speed)].iter().all(|(key,actual)|
            window[*key].as_f64().is_some_and(|expected|expected.is_finite()&&actual.is_finite()&&(expected-actual).abs()<0.000_001))
    }else{source_start==0.0&&speed==1.0};
    if value["sourceClipId"].as_str()!=Some(source)||stamp["bytes"].as_u64()!=Some(bytes)||
        stamp["modifiedNs"].as_u64().map(u128::from)!=modified_ns||!window{
        return Err("Generated narration sidecar does not match the audio source and trim".into());
    }Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use concat_project::model::{Clip,MediaItem,MediaKind};
    fn fixture()->(PathBuf,Project){
        let dir=std::env::temp_dir().join(format!("narration-sections-{}-{}",std::process::id(),std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir(&dir).unwrap();
        let mut p=Project::new();
        for (id,name,role,start) in [("voice1","section_001.mp3",Some("narration"),20.0),("voice2","section_002.mp3",Some("narration"),30.0),("music","Music.mp3",None,20.0),("intro","intro narration.mp3",None,0.0)]{
            std::fs::write(dir.join(name),b"audio fixture").unwrap();
            p.media.push(MediaItem{id:id.into(),path:dir.join(name).to_string_lossy().into_owned(),name:name.into(),kind:MediaKind::Audio,duration:Some(2.0),has_audio:true,..MediaItem::default()});
            let mut c=Clip::blank(id,"T3",ClipKind::Audio,name,start,2.0);c.media_id=id.into();
            if let Some(role)=role{c.extra.insert("captionRole".into(),json!(role));}p.active_mut().clips.push(c.into());
        }(dir,p)
    }
    fn mark_captions(p:&mut Project,id:&str){let mut c=Clip::blank(format!("caption-{id}"),"T4",ClipKind::Text,"caption",20.0,1.0);c.extra.insert("gpuCaptionSource".into(),json!(id));p.active_mut().clips.push(c.into());}
    #[test]
    fn identifies_narration_and_excludes_music_intro_supporting_and_canvas(){
        let (dir,mut p)=fixture();
        let mut video=Clip::blank("support","T1",ClipKind::Video,"S1C1.mp4",22.0,2.0);video.extra.insert("captionRole".into(),json!("narration"));p.active_mut().clips.push(video.into());
        let mut canvas=Clip::blank("canvas","T1",ClipKind::Audio,"background",0.0,2.0);canvas.extra.insert("captionRole".into(),json!("narration"));canvas.extra.insert("canvasOwner".into(),json!("voice1"));p.active_mut().clips.push(canvas.into());
        assert_eq!(narration_sources(&p),vec!["voice1","voice2"]);
        let mut section=Clip::blank("existing-section","T3",ClipKind::Audio,"section_003.mp3",40.0,2.0);section.media_id="cb-section-3".into();p.active_mut().clips.push(section.into());
        assert_eq!(narration_sources(&p),vec!["voice1","voice2","existing-section"]);std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn reopening_preserves_success_and_retries_failed_sources_only(){
        let(dir,mut p)=fixture();let mut batch=GroqBatch::plan(&dir,&p,false).unwrap();
        let one=batch.next().unwrap();batch.finish(one.clone(),Ok(()));mark_captions(&mut p,&one);
        let two=batch.next().unwrap();batch.finish(two.clone(),Err("invalid transcript".into()));batch.save().unwrap();drop(batch);
        let mut retry=GroqBatch::plan(&dir,&p,true).unwrap();assert_eq!(retry.completed.len(),1);assert_eq!(retry.next(),Some(two.clone()));
        retry.finish(two.clone(),Ok(()));mark_captions(&mut p,&two);retry.save().unwrap();
        let restored=GroqBatch::load(&dir,&p).unwrap().unwrap();assert_eq!(restored.completed.len(),2);assert!(restored.failed.is_empty());
        assert!(GroqBatch::plan(&dir,&p,true).is_err());std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn interruption_and_discarded_captions_become_retryable(){
        let(dir,p)=fixture();let mut batch=GroqBatch::plan(&dir,&p,false).unwrap();let one=batch.next().unwrap();batch.finish(one,Ok(()));batch.next();batch.save().unwrap();
        let retry=GroqBatch::plan(&dir,&p,true).unwrap();assert_eq!(retry.pending.len(),2);assert!(retry.completed.is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn changed_trim_invalidates_completed_source_and_cancel_retains_pending_failures(){
        let(dir,mut p)=fixture();let mut batch=GroqBatch::plan(&dir,&p,false).unwrap();let one=batch.next().unwrap();batch.finish(one.clone(),Ok(()));mark_captions(&mut p,&one);batch.cancel();batch.save().unwrap();
        assert_eq!(batch.failed.len(),1);
        let index=p.active().clips.iter().position(|c|c.id==one).unwrap();p.active_mut().clip_at_mut(index).source_start=0.5;
        let retry=GroqBatch::plan(&dir,&p,true).unwrap();assert_eq!(retry.pending.len(),2);std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn caption_sources_classify_supporting_narration_and_exclude_broll_music(){
        let(dir,mut p)=fixture();
        for (id,name,track,kind,start) in [
            ("sup1","S1C1.mp4","T1",ClipKind::Video,22.0),
            ("sup2","S12C3","T1",ClipKind::Video,40.0),
            ("broll","cook-touchdown-celebration.mp4","T1",ClipKind::Video,24.0),
            ("scene","Scene1Clip2.mp4","T1",ClipKind::Video,26.0),
        ]{
            let mut c=Clip::blank(id,track,kind,name,start,2.0);c.media_id=id.into();
            p.active_mut().clips.push(c.into());
        }
        // Music/intro sit on another lane in a real project.
        for index in 0..p.active().clips.len(){
            if matches!(p.active().clips[index].id.as_str(),"music"|"intro"){
                p.active_mut().clip_at_mut(index).track_id="T4".into();
            }
        }
        // Narration by track label, no captionRole tag.
        let track=p.active_mut().tracks.iter_mut().find(|t|t.id=="T3").unwrap();
        track.extra.insert("name".into(),json!("Narration"));
        let mut voice=Clip::blank("voice3","T3",ClipKind::Audio,"take3.mp3",50.0,2.0);
        voice.media_id="voice3".into();p.active_mut().clips.push(voice.into());
        let (both,n,s)=caption_sources(&p,true,true);
        assert_eq!((n,s),(3,2));
        assert!(both.contains(&"sup1".to_string())&&both.contains(&"sup2".to_string()));
        assert!(!both.contains(&"broll".to_string())&&!both.contains(&"scene".to_string()));
        assert!(!both.contains(&"music".to_string()));
        let (only_sup,n,s)=caption_sources(&p,false,true);
        assert_eq!((n,s),(0,2));assert_eq!(only_sup.len(),2);
        let (only_nar,n,s)=caption_sources(&p,true,false);
        assert_eq!((n,s),(3,0));assert_eq!(only_nar.len(),3);
        assert!(is_supporting_name("S1C1.mp4")&&is_supporting_name("s2c10"));
        assert!(!is_supporting_name("cook-celebration.mp4")&&!is_supporting_name("S1.mp4"));
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn stale_builder_audio_or_playback_window_is_rejected(){
        let value=json!({"sourceClipId":"voice","builderAudioStamp":{"bytes":42,"modifiedNs":123},"builderSourceWindow":{"sourceStart":2.0,"duration":3.0,"speed":2.0}});
        assert!(validate_builder_binding(&value,"voice",42,Some(123),2.0,3.0,2.0).is_ok());
        assert!(validate_builder_binding(&value,"voice",43,Some(123),2.0,3.0,2.0).is_err());
        assert!(validate_builder_binding(&value,"voice",42,Some(124),2.0,3.0,2.0).is_err());
        assert!(validate_builder_binding(&value,"voice",42,Some(123),3.0,3.0,2.0).is_err());
    }
}
