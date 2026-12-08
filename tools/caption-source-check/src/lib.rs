//! Exercise production Groq parsing, caches and editable captions without native
//! ASR/FFmpeg libraries, credentials, uploads, or a desktop window.
extern crate self as concat_host;
extern crate self as concat_media;
#[derive(Clone, Copy)]
pub enum JobStage { Reading, Working { done:f32, next:f32 } }
pub enum SampleFormat { F32 }
pub struct AudioOptions { pub start:Option<f64>, pub duration:Option<f64>, pub filters:Vec<String>, pub rate:u32, pub channels:u32, pub format:SampleFormat, pub stream:Option<usize> }
pub struct AudioDecoder;
impl AudioDecoder {
    pub fn open(_: &str,_:&AudioOptions)->Result<Self,String>{Err("Native audio decoding disabled in caption source tests".into())}
    pub fn collect_f32(&mut self)->Result<Vec<f32>,String>{unreachable!("no decoder in source tests")}
}
pub mod models {
    pub fn sha256(path:&std::path::Path)->Result<String,String>{
        use sha2::{Digest,Sha256};
        std::fs::read(path).map(|bytes|format!("{:x}",Sha256::digest(bytes))).map_err(|e|e.to_string())
    }
}
#[path="../../../upstream/src/crates/concat-speech/src/groq_timing.rs"]
pub mod groq_timing;
#[path="../../../upstream/src/crates/concat-speech/src/groq.rs"]
pub mod groq;

#[cfg(test)]
mod tests {
    use super::*;
    use concat_project::{Command, model::{Clip,ClipKind,Project}};
    use serde_json::json;
    #[test]
    fn phrase_fallback_places_trimmed_speed_adjusted_captions_and_replaces_only_its_source(){
        let raw=json!({"segments":[{"start":1.0,"end":2.0,"text":"First phrase"},{"start":3.0,"end":4.0,"text":"Second phrase"}]});
        let transcript=groq_timing::import_transcript_for_clip(&raw,Some(5.0),1.0,2.0,2.0).unwrap();
        assert_eq!(transcript["cues"][0]["startMs"],0);
        assert_eq!(transcript["cues"][0]["endMs"],500);
        assert_eq!(transcript["cues"][1]["startMs"],1000);
        let artifact=groq::local_caption_artifact(&transcript,"voice1",10_000,Some("cuda-caption.preset-1-purple-word")).unwrap();
        let parsed:concat_project::gpu_captions::Artifact=serde_json::from_value(artifact.clone()).unwrap();
        let commands=parsed.commands().unwrap();
        let Command::AddTextClip{start,duration,style:Some(style),..}=&commands[1] else {panic!("native caption")};
        assert_eq!(*start,11.0);assert_eq!(*duration,Some(0.5));
        assert!(!style.karaoke);assert!(style.karaoke_words.is_empty());
        let mut project=Project::new();
        let track=project.active().tracks[0].id.clone();
        let mut source=Clip::blank("voice1",&track,ClipKind::Audio,"voice",10.0,2.0);
        source.source_start=1.0;source.speed=2.0;source.media_id="audio1".into();
        project.media.push(serde_json::from_value(json!({"id":"audio1","path":"voice.mp3","kind":"audio","duration":5.0,"hasAudio":true})).unwrap());
        project.active_mut().clips.push(source.into());
        project.extra.insert("captionPreset".into(),json!({"presetId":"cuda-caption.classic-subtitle","wordGroup":{"min":2,"max":4}}));
        let mut editor=concat_project::Editor::from_document(&concat_project::to_document(&concat_project::DocumentSettings{name:"captions".into(),width:1920,height:1080,rate_num:30,rate_den:1},&project)).unwrap();
        editor.apply(Command::ImportGpuCaptions{artifact:artifact.clone()}).unwrap();
        editor.apply(Command::ImportGpuCaptions{artifact}).unwrap();
        assert_eq!(editor.project().active().clips.iter().filter(|c|c.extra.get("gpuCaptionSource")==Some(&json!("voice1"))).count(),2);
    }
}

#[path="../../../upstream/src/crates/concat/src/panes/caption_batch.rs"]
mod caption_batch;


// Compile the production headless adapter against the real project engine.
// Only unrelated native desktop/build services are stubbed out below.
extern crate self as concat_api;
extern crate self as concat_mcp;
extern crate self as concat_speech;
extern crate self as dirs;
pub fn desktop_dir()->Option<std::path::PathBuf>{None}
#[derive(Clone,Debug,PartialEq)]
pub enum ErrorCode {Refused,Invalid,Failed}
#[derive(Clone,Debug)]
pub struct ApiError {pub code:ErrorCode,pub message:String}
impl ApiError {
    pub fn new(code:ErrorCode,message:impl Into<String>)->Self{Self{code,message:message.into()}}
    pub fn invalid(message:impl Into<String>)->Self{Self::new(ErrorCode::Invalid,message)}
    pub fn failed(message:impl Into<String>)->Self{Self::new(ErrorCode::Failed,message)}
}
impl std::fmt::Display for ApiError {fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result{self.message.fmt(f)}}
pub enum Request {
    ProjectGet{path:String},ProjectSave{path:String,name:Option<String>},ProjectClose{path:String},
    EditApply{path:String,command:Box<concat_project::Command>},
    LiveInspect{path:String,action:String,args:serde_json::Value},LiveBulk{path:String,spec:serde_json::Value},
}
pub trait Backend: Send {fn call(&mut self,request:Request)->Result<serde_json::Value,ApiError>;fn describe(&self)->serde_json::Value;fn finish(&mut self){}}
pub struct AppDirs;
impl AppDirs {pub fn locate()->Result<Self,String>{Err("No app preferences in source checks".into())}}
pub mod prefs {pub struct Preferences{pub groq_auto_language:bool}impl Preferences{pub fn load(_: &crate::AppDirs)->Self{Self{groq_auto_language:false}}}}
pub mod c_builder {#[derive(serde::Deserialize)]pub struct BackgroundMusicSettings{pub enabled:bool,pub normal_volume:f64,pub supporting_volume:f64}}
pub mod c_builder_headless {
    use std::path::Path;use serde_json::Value;
    pub struct Snapshot;
    impl Snapshot {
        pub fn story(&self)->&str{""}pub fn package_root(&self)->Option<&Path>{None}
        pub fn page(&self,_:usize)->Result<Value,String>{Err("No builder in caption checks".into())}
        pub fn inspect_package(_: &Path,_:&Path)->Result<(Option<Self>,Value),String>{Err("No builder".into())}
        pub fn inspect(_: &Path,_:Option<&str>)->Result<(Option<Self>,Value),String>{Err("No builder".into())}
        pub fn generate(&self,_:&str,_:u32,_:&[usize],_:Option<concat_project::planning::Profile>,_:Option<crate::c_builder::BackgroundMusicSettings>)->Result<Value,String>{Err("No builder".into())}
    }
}
pub mod panes {pub mod captions {pub(crate) use crate::caption_batch;}}
pub mod production {
    pub fn revision(project:&serde_json::Value)->String{use std::hash::{Hash,Hasher};let mut h=std::collections::hash_map::DefaultHasher::new();project.to_string().hash(&mut h);format!("{:016x}",h.finish())}
    pub use crate::narration_page_source::page as narration_page;
}
#[path="../../../upstream/src/crates/concat/src/headless_builder_mcp.rs"]
mod headless_builder_mcp;

#[path="../../../upstream/src/crates/concat-mcp/src/narration_page.rs"]
pub mod narration_page_source;

#[cfg(test)]
mod headless_flow_tests {
    use super::*;
    use std::{path::PathBuf,sync::{Arc,Mutex}};
    use concat_project::{Editor,DocumentSettings,model::{Project,Clip,ClipKind,MediaItem,MediaKind}};
    use serde_json::{Value,json};
    struct Engine {dir:PathBuf,editor:Arc<Mutex<Editor>>,saved:Arc<Mutex<Option<Value>>>}
    impl Backend for Engine {
        fn describe(&self)->Value{json!({"mode":"headless","writesUnder":[self.dir]})}
        fn call(&mut self,request:Request)->Result<Value,ApiError>{match request{
            Request::ProjectGet{..}=>Ok(json!({"project":self.editor.lock().unwrap().project(),"settings":{"name":"AXD"}})),
            Request::EditApply{command,..}=>{self.editor.lock().unwrap().apply(*command).map_err(|e|ApiError::failed(e.to_string()))?;Ok(json!({}))},
            Request::ProjectSave{..}=>{*self.saved.lock().unwrap()=Some(self.editor.lock().unwrap().to_document(&settings()));Ok(json!({}))},
            _=>Err(ApiError::failed("Unexpected backend operation in caption integration test")),
        }}
    }
    fn settings()->DocumentSettings{DocumentSettings{name:"AXD".into(),width:1920,height:1080,rate_num:30,rate_den:1}}
    fn sidecar(source:&str)->Value{json!({"version":1,"sourceClipId":source,"timeBase":"source-clip-playback-ms","durationMs":2000,"timing":"segment-timestamps","cues":[{"startMs":100,"endMs":1500,"text":"Actual section dialogue","words":[]}]})}
    #[test]
    fn headless_one_click_uses_per_section_files_and_retry_survives_reopen(){
        let dir=std::env::temp_dir().join(format!("headless-section-flow-{}-{}",std::process::id(),std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));std::fs::create_dir(&dir).unwrap();
        let mut p=Project::new();
        for(id,media,name,role,start) in [("voice1","cb-section-1","section_001.mp3",true,20.0),("voice2","cb-section-2","section_002.mp3",true,30.0),("music","music","Music.mp3",false,20.0)]{
            let path=dir.join(name);std::fs::write(&path,b"fixture audio").unwrap();
            p.media.push(MediaItem{id:media.into(),path:path.to_string_lossy().into_owned(),name:name.into(),duration:Some(2.0),kind:MediaKind::Audio,has_audio:true,..MediaItem::default()});
            let mut c=Clip::blank(id,"T3",ClipKind::Audio,name,start,2.0);c.media_id=media.into();if role{c.extra.insert("captionRole".into(),json!("narration"));}p.active_mut().clips.push(c.into());
        }
        let editor=Arc::new(Mutex::new(Editor::from_document(&concat_project::to_document(&settings(),&p)).unwrap()));let saved=Arc::new(Mutex::new(None));
        std::fs::write(dir.join("narration.voice1.captions.json"),serde_json::to_vec(&sidecar("voice1")).unwrap()).unwrap();
        std::fs::write(dir.join("narration.captions.json"),serde_json::to_vec(&sidecar("voice1")).unwrap()).unwrap();
        std::fs::write(dir.join("narration.voice2.captions.json"),b"invalid json").unwrap();
        let mut builder=headless_builder_mcp::SharedBuilder::new(Box::new(Engine{dir:dir.clone(),editor:editor.clone(),saved:saved.clone()}));
        let path=dir.to_string_lossy().into_owned();
        let first=builder.call(Request::LiveBulk{path:path.clone(),spec:json!({"action":"narration_sections","confirmUpload":true})}).unwrap();
        assert_eq!(first["batch"]["requested"],2);assert_eq!(first["batch"]["completed"],1);assert_eq!(first["batch"]["failed"],1);assert_eq!(first["state"],"failed");
        assert_eq!(editor.lock().unwrap().project().active().clips.iter().filter(|c|c.extra.contains_key("gpuCaptionSource")).count(),1);
        // Reopen the saved document with a fresh adapter; keep only failed work.
        drop(builder);let reopened=Editor::from_document(saved.lock().unwrap().as_ref().unwrap()).unwrap();*editor.lock().unwrap()=reopened;
        let mut builder=headless_builder_mcp::SharedBuilder::new(Box::new(Engine{dir:dir.clone(),editor:editor.clone(),saved:saved.clone()}));
        let status=builder.call(Request::LiveInspect{path:path.clone(),action:"narration_status".into(),args:json!({})}).unwrap();assert_eq!(status["batch"]["failed"],1);
        std::fs::write(dir.join("narration.voice2.captions.json"),serde_json::to_vec(&sidecar("voice2")).unwrap()).unwrap();
        let done=builder.call(Request::LiveBulk{path:path.clone(),spec:json!({"action":"narration_sections","mode":"retry_failed","confirmUpload":true})}).unwrap();
        assert_eq!(done["batch"]["completed"],2);assert_eq!(done["batch"]["failed"],0);
        let guard=editor.lock().unwrap();let captions:Vec<_>=guard.project().active().clips.iter().filter(|c|c.extra.contains_key("gpuCaptionSource")).collect();assert_eq!(captions.len(),2);assert!(captions.iter().all(|c|c.extra["gpuCaptionSource"]!="music"));drop(guard);
        let repeated=builder.call(Request::LiveBulk{path,spec:json!({"action":"narration_sections","mode":"generate","confirmUpload":true})}).unwrap();assert_eq!(repeated["batch"]["completed"],2);
        assert_eq!(editor.lock().unwrap().project().active().clips.iter().filter(|c|c.extra.contains_key("gpuCaptionSource")).count(),2);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

pub mod host {pub fn project_epoch()->u64{0}}
pub fn request_schema()->serde_json::Value{serde_json::json!({})}
#[cfg(test)]mod gui_queue;
#[cfg(test)]mod narration_schema_contract {
    use serde_json::{Value,json};
    use crate::narration_page_source::{MAX_NARRATION_OFFSET,MAX_NARRATION_PAGE};
    include!(concat!(env!("OUT_DIR"),"/narration_schema.rs"));
    mod validation {include!(concat!(env!("OUT_DIR"),"/schema_check.rs"));}
    #[test]fn sections_reuse_shared_schema_and_require_upload_consent(){
        let schema=section_schema("narration_sections");
        let check=|args|validation::check(&schema,&args,&schema,"sections");
        assert!(check(json!({"path":"/project","confirmUpload":true})).is_ok());
        assert!(check(json!({"path":"/project","mode":"retry_failed","confirmUpload":true})).is_ok());
        assert!(check(json!({"path":"/project","confirmUpload":false})).is_err());
        assert!(check(json!({"path":"/project","confirmUpload":true,"mode":"all_media"})).is_err());
        assert!(check(json!({"path":"/project","confirmUpload":true,"apiKey":"forbidden"})).is_err());
    }
}
