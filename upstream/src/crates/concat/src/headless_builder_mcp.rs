// SPDX-License-Identifier-Identifier: AGPL-3.0-or-later
//! Connects desktop-only shared-folder generation to the headless MCP session.
use crate::c_builder_headless::Snapshot;
use concat_api::{ApiError, ErrorCode, Request};
use concat_mcp::Backend;
use serde::Deserialize;
use serde_json::{Value,json};
use std::path::PathBuf;
use std::sync::{Arc,atomic::{AtomicBool,Ordering}};
use std::thread::JoinHandle;

#[derive(Deserialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
struct Inspect {story:Option<String>,#[serde(default)] offset:usize}
#[derive(Deserialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
struct Generate {
    expected_revision:String, intro_seconds:u32, intro_video_ids:Vec<usize>,
    confirm:bool, profile:Option<concat_project::planning::Profile>,
}
pub(crate) struct SharedBuilder {inner:Box<dyn Backend>, snapshot:Option<Snapshot>, narration:Option<LocalNarration>, groq:Option<GroqJob>, groq_terminal:Option<GroqTerminal>, #[cfg(windows)] zip:Option<ZipJob>}
impl SharedBuilder {
    pub(crate) fn new(inner:Box<dyn Backend>)->Self{Self{inner,snapshot:None,narration:None,groq:None,groq_terminal:None,#[cfg(windows)] zip:None}}
    fn desktop(&self)->Result<PathBuf,ApiError>{
        let desktop=dirs::desktop_dir().ok_or_else(||ApiError::invalid("Desktop folder not found"))?
            .canonicalize().map_err(|e|ApiError::failed(e.to_string()))?;
        let info=self.inner.describe();
        let allowed=info["writesUnder"].as_array().is_some_and(|roots|roots.iter().filter_map(Value::as_str)
            .filter_map(|p|PathBuf::from(p).canonicalize().ok()).any(|root|desktop.starts_with(root)));
        if !allowed{return Err(ApiError::new(ErrorCode::Refused,"Desktop is outside the authorized MCP roots"));}
        Ok(desktop)
    }
    fn inspect(&mut self,args:Value)->Result<Value,ApiError>{
        let request:Inspect=serde_json::from_value(args).map_err(|e|ApiError::invalid(e.to_string()))?;
        let desktop=self.desktop()?;
        if request.offset>0{
            let s=self.snapshot.as_ref().ok_or_else(||ApiError::invalid("Inspect the first inventory page first"))?;
            if request.story.as_deref().is_some_and(|name|name!=s.story()){
                return Err(ApiError::invalid("Inventory page story changed"));
            }
            return s.page(request.offset).map_err(ApiError::invalid);
        }
        self.snapshot=None;
        let (snapshot,value)=Snapshot::inspect(&desktop,request.story.as_deref()).map_err(ApiError::failed)?;
        self.snapshot=snapshot;Ok(value)
    }
    fn generate(&mut self,mut spec:Value)->Result<Value,ApiError>{
        spec.as_object_mut().ok_or_else(||ApiError::invalid("Invalid generation request"))?.remove("action");
        let args:Generate=serde_json::from_value(spec).map_err(|e|ApiError::invalid(e.to_string()))?;
        if !args.confirm{return Err(ApiError::new(ErrorCode::Refused,"Confirm native project creation first"));}
        self.desktop()?;
        let s=self.snapshot.as_ref().ok_or_else(||ApiError::invalid("Inspect narration and intro inventory first"))?;
        let result=s.generate(&args.expected_revision,args.intro_seconds,&args.intro_video_ids,args.profile).map_err(ApiError::failed)?;
        self.snapshot=None;Ok(result)
    }
}
impl Backend for SharedBuilder{
    fn call(&mut self,request:Request)->Result<Value,ApiError>{
        self.reap_groq();
        // Hold the saved session stable until the local packer completes.
        #[cfg(windows)]
        if self.zip.as_ref().and_then(|j|j.worker.as_ref()).is_some_and(|w|!w.is_finished()) {
            let polling=matches!(&request,Request::LiveInspect{action,..} if action=="gpu_zip_status")
                ||matches!(&request,Request::LiveBulk{spec,..} if spec["action"]=="gpu_zip_cancel");
            if !polling{return Err(denied("Offline ZIP preparation is active; poll or cancel it first"));}
        }
        match request{
            Request::LiveInspect{path,action,..} if action=="gpu_zip_status"=>self.zip_action(&path,&action,json!({})),
            Request::LiveBulk{path,spec} if matches!(spec["action"].as_str(),Some("gpu_zip_prepare"|"gpu_zip_cancel"))=>{
                let action=spec["action"].as_str().expect("matched ZIP action").to_owned();
                self.zip_action(&path,&action,spec)
            },
            Request::LiveInspect{path,action,args} if path=="c-builder-shared"&&action=="c_builder_headless_inspect"=>self.inspect(args),
            Request::LiveBulk{path,spec} if path=="c-builder-shared"&&spec["action"]=="c_builder_headless_generate"=>self.generate(spec),
            Request::LiveInspect{path,action,args} if matches!(action.as_str(),"narration_status"|"narration_read"|"narration_normalization_preview")=>self.local_narration(&path,&action,args),
            Request::LiveBulk{path,spec} if matches!(spec["action"].as_str(),Some("narration_import"|"narration_export"|"narration_transcribe"|"narration_cancel"))=>{
                let action=spec["action"].as_str().expect("matched action").to_owned();
                self.local_narration(&path,&action,spec)
            },
            Request::ProjectClose{..} if self.groq.is_some()=>Err(denied("Cancel or finish the active narration job before closing its project")),
            other=>self.inner.call(other),
        }
    }
    fn describe(&self)->Value{self.inner.describe()}
    fn finish(&mut self){
        #[cfg(windows)]
        if let Some(mut job)=self.zip.take(){
            if let Some(worker)=job.worker.take(){
                let _=std::fs::write(&job.cancel,b"cancel");
                let _=worker.join();
            }
            let _=std::fs::remove_dir_all(&job.control_dir);
        }
        if let Some(job)=self.groq.take(){job.cancel.store(true,Ordering::Relaxed);let _=job.worker.join();}
        self.inner.finish();
    }
}


#[cfg(windows)]
struct ZipJob{
    project:PathBuf, control_dir:PathBuf, cancel:PathBuf,
    state:Arc<std::sync::Mutex<Value>>, worker:Option<JoinHandle<()>>,
}

impl SharedBuilder{
    #[cfg(not(windows))]
    fn zip_action(&mut self,_path:&str,_action:&str,_args:Value)->Result<Value,ApiError>{
        Err(denied("Offline GPU ZIP packer is available on Windows desktop only"))
    }
    #[cfg(windows)]
    fn zip_action(&mut self,path:&str,action:&str,args:Value)->Result<Value,ApiError>{
        let project=self.allowed_path(std::path::Path::new(path))?;
        if let Some(job)=self.zip.as_mut(){
            if job.worker.as_ref().is_some_and(|w|w.is_finished()){
                if let Some(worker)=job.worker.take(){
                    if worker.join().is_err(){
                        *job.state.lock().map_err(|_|denied("ZIP state unavailable"))?=json!({"state":"failed","error":"Offline ZIP worker stopped"});
                    }
                }
                let _=std::fs::remove_dir_all(&job.control_dir);
            }
        }
        if action=="gpu_zip_status"||action=="gpu_zip_cancel"{
            let job=self.zip.as_ref().filter(|j|j.project==project).ok_or_else(||denied("No ZIP job for this project"))?;
            if action=="gpu_zip_cancel" && job.worker.is_some(){
                std::fs::write(&job.cancel,b"cancel").map_err(|e|ApiError::failed(e.to_string()))?;
                let mut state=job.state.lock().map_err(|_|denied("ZIP state unavailable"))?;
                if state["state"]=="working"{state["state"]=json!("cancelling");}
            }
            return Ok(job.state.lock().map_err(|_|denied("ZIP state unavailable"))?.clone());
        }
        if args["confirm"]!=true{return Err(denied("Confirm offline ZIP preparation"));}
        if self.zip.as_ref().is_some_and(|j|j.worker.is_some()){return Err(denied("An offline ZIP job is already running"));}
        let parent=project.parent().ok_or_else(||denied("Project has no parent folder"))?;
        let parent=self.allowed_path(parent)?;
        let name=project.file_name().and_then(|n|n.to_str()).ok_or_else(||denied("Invalid project folder name"))?;
        let destination=parent.join(format!("{name}.zip"));
        match std::fs::symlink_metadata(&destination){
            Ok(_)=>return Err(denied("ZIP already exists; move it before preparing a new ZIP")),
            Err(e) if e.kind()==std::io::ErrorKind::NotFound=>{},
            Err(e)=>return Err(ApiError::failed(e.to_string())),
        }
        let view=self.inner.call(Request::ProjectGet{path:path.to_owned()})?;
        let revision=concat_mcp::production::revision(&view["project"]);
        if args["expectedRevision"].as_str()!=Some(revision.as_str()){return Err(denied("Project revision changed; inspect again"));}
        // Reject media outside granted roots before the offline helper reads it.
        for item in view["project"]["media"].as_array().ok_or_else(||denied("Missing media table"))?{
            if let Some(raw)=item["path"].as_str().filter(|s|!s.is_empty()){
                let media=PathBuf::from(raw);
                let media=if media.is_absolute(){media}else{project.join(media)};
                let media=self.allowed_path(&media)?;
                if !media.is_file(){return Err(denied("Project media is not a regular file"));}
            }
        }
        self.inner.call(Request::ProjectSave{path:path.to_owned(),name:None})?;
        let stamp=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(|e|ApiError::failed(e.to_string()))?.as_nanos();
        let control_dir=std::env::temp_dir().join(format!("concat-zip-control-{}-{stamp}",std::process::id()));
        std::fs::create_dir(&control_dir).map_err(|e|ApiError::failed(e.to_string()))?;
        let cancel=control_dir.join("cancel");
        let state=Arc::new(std::sync::Mutex::new(json!({"state":"working","progress":0,"path":destination,"revision":revision,"uploaded":false})));
        let shared=Arc::clone(&state);
        let marker=cancel.clone();
        let output=destination.clone();
        let project_string=project.to_string_lossy().into_owned();
        let worker=std::thread::Builder::new().name("concat-offline-zip".into()).spawn(move||{
            let result=crate::cloud_gpu::offline_bundle(project_string,output.clone(),marker.clone(),|event|{
                if let Ok(mut s)=shared.lock(){
                    if let Some(n)=event["progress"].as_i64().filter(|n|*n>=0){s["progress"]=json!(n.clamp(0,99));}
                    if let Some(message)=event["message"].as_str(){s["message"]=json!(message);}
                }
            });
            if let Ok(mut s)=shared.lock(){
                match result.and_then(|_|std::fs::metadata(&output).map_err(|e|e.to_string())){
                    Ok(meta) if meta.is_file()&&meta.len()>0=>{s["state"]=json!("done");s["progress"]=json!(100);s["bytes"]=json!(meta.len());s["integrityVerified"]=json!(true);}
                    Ok(_)=>{s["state"]=json!("failed");s["error"]=json!("ZIP output missing or empty");}
                    Err(error)=>{s["state"]=json!(if marker.exists()&&error.contains("cancelled"){"cancelled"}else{"failed"});s["error"]=json!(error);}
                }
            }
        }).map_err(|e|{let _=std::fs::remove_dir_all(&control_dir);ApiError::failed(e.to_string())})?;
        self.zip=Some(ZipJob{project,control_dir,cancel,state:Arc::clone(&state),worker:Some(worker)});
        let initial=state.lock().map_err(|_|denied("ZIP state unavailable"))?.clone();
        Ok(initial)
    }
}

// Headless local JSON deliberately does not upload audio or create GPU cache.
struct LocalNarration {
    dir: PathBuf,
    source: String,
    fingerprint: Value,
    transcript: Value,
}
struct GroqJob {
    dir:PathBuf, source:String, fingerprint:Value,
    cancel:Arc<AtomicBool>, worker:JoinHandle<Result<Value,String>>,
}
struct GroqTerminal { dir:PathBuf, source:String, state:&'static str, error:Option<String> }

fn denied(message:&str)->ApiError { ApiError::new(ErrorCode::Refused,message) }

// A locally exported transcript carries a source binding without exporting
// an absolute media path. Explicit imports from other projects remain portable.
fn source_binding(fingerprint:&Value)->Value {
    let mut binding=fingerprint.clone();
    if let Some(fields)=binding.as_object_mut(){fields.remove("path");}
    binding
}

fn validate_local_binding(value:&Value,source:&str,fingerprint:&Value,automatic:bool)->Result<(),ApiError>{
    if let Some(id)=value.get("sourceClipId") {
        let id=id.as_str().ok_or_else(||ApiError::invalid("Invalid narration source ID"))?;
        if automatic && id!=source {
            return Err(denied("Default narration export belongs to a different clip; select the matching sidecar"));
        }
        if id==source && value.get("sourceBinding").is_some_and(|binding|binding!=&source_binding(fingerprint)){
            return Err(denied("Narration media or trim changed; import a fresh matching transcript"));
        }
    }
    if let Some(stamp)=value.get("builderAudioStamp"){
        let modified=fingerprint["mtimeSec"].as_u64().and_then(|seconds|seconds.checked_mul(1_000_000_000))
            .and_then(|ns|ns.checked_add(fingerprint["mtimeNano"].as_u64()?));
        if value["sourceClipId"].as_str()!=Some(source)||modified.is_none()
            || stamp["modifiedNs"].as_u64()!=modified||stamp["bytes"]!=fingerprint["bytes"]
            || fingerprint["sourceStart"].as_f64()!=Some(0.0)||fingerprint["speed"].as_f64()!=Some(1.0){
            return Err(denied("Generated narration sidecar does not match the original untrimmed audio"));
        }
    }
    Ok(())
}


impl SharedBuilder {
    fn allowed_path(&self,path:&std::path::Path)->Result<PathBuf,ApiError>{
        let path=path.canonicalize().map_err(|e|ApiError::failed(e.to_string()))?;
        if !self.inner.describe()["writesUnder"].as_array().is_some_and(|roots|roots.iter()
            .filter_map(Value::as_str).filter_map(|p|PathBuf::from(p).canonicalize().ok()).any(|root|path.starts_with(root))){
            return Err(denied("Narration path outside authorized MCP roots"));
        }
        Ok(path)
    }

    fn narration_source(&self,dir:&std::path::Path,view:&Value,source:&str)->Result<(Value,u64,u64),ApiError>{
        let p=&view["project"];
        let t=p["timelines"].as_array().and_then(|ts|ts.iter().find(|t|t["id"]==p["activeTimelineId"]))
            .ok_or_else(||ApiError::invalid("No active timeline"))?;
        let c=t["clips"].as_array().and_then(|cs|cs.iter().find(|c|c["id"].as_str()==Some(source)))
            .ok_or_else(||denied("Narration clip not found"))?;
        let m=p["media"].as_array().and_then(|ms|ms.iter().find(|m|m["id"]==c["mediaId"]))
            .ok_or_else(||denied("Narration media missing"))?;
        if !(c["kind"]=="audio" || (c["kind"]=="video" && m["hasAudio"]==true)) || !c["speedCurve"].is_null() {
            return Err(denied("Choose an audio-bearing clip without a speed curve"));
        }
        let duration=c["duration"].as_f64().filter(|n|n.is_finite()&&*n>0.0&&*n<=14400.0)
            .ok_or_else(||denied("Invalid narration duration"))?;
        let start=c["start"].as_f64().filter(|n|n.is_finite()&&*n>=0.0)
            .ok_or_else(||denied("Invalid narration start"))?;
        let media_path=PathBuf::from(m["path"].as_str().ok_or_else(||denied("Missing audio path"))?);
        let absolute=if media_path.is_absolute(){media_path}else{dir.join(media_path)};
        let media_path=self.allowed_path(&absolute)?;
        let metadata=std::fs::metadata(&media_path).map_err(|e|ApiError::failed(e.to_string()))?;
        if !metadata.is_file(){return Err(denied("Narration media is not a regular file"));}
        let modified=metadata.modified().and_then(|t|t.duration_since(std::time::UNIX_EPOCH)
            .map_err(std::io::Error::other)).map_err(|e|ApiError::failed(e.to_string()))?;
        let fingerprint=json!({"timeline":t["id"],"media":c["mediaId"],"path":media_path,
            "bytes":metadata.len(),"mtimeSec":modified.as_secs(),"mtimeNano":modified.subsec_nanos(),
            "sourceStart":c["sourceStart"],"duration":c["duration"],"speed":c["speed"],"audioStream":c["audioStream"]});
        Ok((fingerprint,(start*1000.0).round() as u64,(duration*1000.0).round() as u64))
    }

    fn reap_groq(&mut self){
        if !self.groq.as_ref().is_some_and(|job|job.worker.is_finished()){return;}
        let job=self.groq.take().expect("finished job");
        let canceled=job.cancel.load(Ordering::Relaxed);
        let result=job.worker.join().unwrap_or_else(|_|Err("Narration worker failed".into()));
        let mut terminal=GroqTerminal{dir:job.dir.clone(),source:job.source.clone(),state:"error",error:None};
        if canceled{terminal.state="cancelled";}
        else{match result{
            Ok(transcript)=>{
                let current=self.inner.call(Request::ProjectGet{path:job.dir.to_string_lossy().into_owned()})
                    .and_then(|view|self.narration_source(&job.dir,&view,&job.source));
                if current.is_ok_and(|(fingerprint,_,_)|fingerprint==job.fingerprint){
                    self.narration=Some(LocalNarration{dir:job.dir,source:job.source,fingerprint:job.fingerprint,transcript});
                    terminal.state="ready";
                }else{terminal.error=Some("Narration source changed during transcription".into());}
            },
            Err(error)=>terminal.error=Some(error),
        }}
        self.groq_terminal=Some(terminal);
    }

    fn start_groq(&mut self,dir:PathBuf,source:&str,fingerprint:Value,args:&Value,revision:&str)->Result<Value,ApiError>{
        if args["confirmUpload"]!=true{return Err(denied("Explicitly approve sending narration audio to Groq"));}
        if args["applyCaptions"]==true{return Err(denied("Headless transcription is analysis-only; add native titles with batch_edit or use Live mode for automatic editable captions"));}
        if args.get("expectedRevision").is_some_and(|v|v.as_str()!=Some(revision)){
            return Err(denied("Project revision changed; inspect narration again"));
        }
        if self.groq.is_some(){return Err(denied("One narration job is already active"));}
        let cache=dir.join("groq-transcript.json");
        match std::fs::symlink_metadata(&cache){
            Ok(m) if !m.is_file()||m.file_type().is_symlink()=>return Err(denied("Unsafe narration cache path")),
            Err(e) if e.kind()!=std::io::ErrorKind::NotFound=>return Err(ApiError::failed(e.to_string())),
            _=>{},
        }
        let field=|key:&str|fingerprint[key].as_f64().ok_or_else(||ApiError::invalid("Invalid source timing"));
        let auto_language=concat_host::AppDirs::locate().ok().is_some_and(|dirs|crate::prefs::Preferences::load(&dirs).groq_auto_language);
        let request=concat_speech::groq::Request{
            path:fingerprint["path"].as_str().ok_or_else(||ApiError::invalid("Missing source path"))?.to_owned(),
            project_dir:dir.clone(),source_id:source.to_owned(),
            source_start:field("sourceStart")?,duration:field("duration")?,speed:field("speed")?,
            audio_stream:fingerprint["audioStream"].as_u64().and_then(|v|u32::try_from(v).ok()),
            language:if auto_language{None}else{Some("en".into())},
        };
        let cancel=Arc::new(AtomicBool::new(false));
        let flag=Arc::clone(&cancel);
        let worker=std::thread::Builder::new().name("concat-headless-groq".into())
            .spawn(move||concat_speech::groq::transcribe(&request,&flag,|_|{}))
            .map_err(|e|ApiError::failed(e.to_string()))?;
        self.groq=Some(GroqJob{dir,source:source.to_owned(),fingerprint,cancel,worker});
        self.groq_terminal=None;
        self.narration=None;
        Ok(json!({"started":true,"state":"working","sourceClipId":source,"transcriptReady":false,"headless":true,"applyCaptions":false}))
    }

    fn local_narration(&mut self,path:&str,action:&str,args:Value)->Result<Value,ApiError>{
        use std::io::{Read,Write};
        let dir=self.allowed_path(std::path::Path::new(path))?;
        let view=self.inner.call(Request::ProjectGet{path:path.to_owned()})?;
        if action=="narration_cancel"{
            let job=self.groq.as_ref().filter(|j|j.dir==dir).ok_or_else(||denied("No active narration job for this project"))?;
            job.cancel.store(true,Ordering::Relaxed);
            return Ok(json!({"state":"cancelling","sourceClipId":job.source,"cancelRequested":true}));
        }
        if action=="narration_status" {
            if let Some(job)=self.groq.as_ref().filter(|j|j.dir==dir){
                return Ok(json!({"state":if job.cancel.load(Ordering::Relaxed){"cancelling"}else{"working"},
                    "sourceClipId":job.source,"transcriptReady":false,"headless":true}));
            }
            let ready=self.narration.as_ref().filter(|n|n.dir==dir).filter(|n|
                self.narration_source(&dir,&view,&n.source).is_ok_and(|(f,_,_)|f==n.fingerprint));
            if ready.is_none(){if let Some(job)=self.groq_terminal.as_ref().filter(|j|j.dir==dir&&j.state!="ready"){
                return Ok(json!({"state":job.state,"sourceClipId":job.source,"error":job.error,"transcriptReady":false,"headless":true}));
            }}
            return Ok(json!({"state":if ready.is_some(){"ready"}else{"idle"},"transcriptReady":ready.is_some(),
                "sourceClipId":ready.map(|n|n.source.as_str()),"headless":true}));
        }
        let source=args["sourceClipId"].as_str().ok_or_else(||ApiError::invalid("Specify sourceClipId"))?;
        let (fingerprint,start,duration)=self.narration_source(&dir,&view,source)?;
        let name=view["settings"]["name"].as_str().unwrap_or("narration");
        let stem:String=name.chars().map(|c|if c.is_control()||matches!(c,'/'|'\\'|':'|'*'|'?'|'"'|'<'|'>'|'|'){ '_' }else{c}).collect();
        let default_name=format!("{}.captions.json",stem.trim_start_matches('.'));
        let revision=concat_mcp::production::revision(&view["project"]);
        if action=="narration_transcribe"{
            if args.get("expectedRevision").is_some_and(|v|v.as_str()!=Some(revision.as_str())){
                return Err(denied("Project revision changed; inspect narration again"));
            }
            if self.groq.is_some(){return Err(denied("One narration job is already active"));}
            // A valid already imported transcript or matching local sidecar
            // always wins over cloud transcription. Invalid sidecars fail
            // closed rather than silently uploading the audio.
            if let Some(n)=self.narration.as_ref().filter(|n|n.dir==dir&&n.source==source&&n.fingerprint==fingerprint){
                let transcript=n.transcript.clone();
                let apply=args["applyCaptions"]==true;
                if apply{
                    let artifact=concat_speech::groq::local_caption_artifact(&transcript,source,start,None);
                    self.inner.call(Request::EditApply{path:path.to_owned(),command:Box::new(concat_project::Command::ImportGpuCaptions{artifact})})?;
                }
                return Ok(json!({"state":"ready","sourceClipId":source,"transcriptReady":true,"apiCalled":false,"captionsApplied":apply}));
            }
            let mut candidates=vec![dir.join(&default_name),dir.join("narration.captions.json")];
            if let Some(media)=fingerprint["path"].as_str().map(PathBuf::from){
                if let Some(stem)=media.file_stem().and_then(|s|s.to_str()){candidates.push(dir.join(format!("{stem}.json")));}
                if let Ok(desktop)=self.desktop(){
                    let root=desktop.join("Scene builder").join("Narration");
                    if let Ok(root)=self.allowed_path(&root){
                        if media.parent()==Some(root.as_path())&&media.extension().and_then(|s|s.to_str()).is_some_and(|s|s.eq_ignore_ascii_case("mp3")){
                            candidates.push(media.with_extension("json"));
                        }
                    }
                }
            }
            for candidate in candidates{
                match std::fs::symlink_metadata(candidate){
                    Ok(_)=>return self.local_narration(path,"narration_import",json!({"sourceClipId":source,"confirmImport":true,"applyCaptions":args["applyCaptions"]==true})),
                    Err(e) if e.kind()==std::io::ErrorKind::NotFound=>{},
                    Err(e)=>return Err(ApiError::failed(e.to_string())),
                }
            }
            return self.start_groq(dir,source,fingerprint,&args,&revision);
        }
        if matches!(action,"narration_import"|"narration_normalization_preview"){
            let preview=action=="narration_normalization_preview";
            if !preview && self.groq.is_some(){return Err(denied("Finish or cancel the active narration job before importing"));}
            if !preview && args["confirmImport"]!=true{return Err(denied("Confirm local narration import"));}
            let filename=args["filename"].as_str().unwrap_or(&default_name);
            if filename.len()>240||filename.starts_with('.')||!filename.to_ascii_lowercase().ends_with(".json")||
                filename.chars().any(|c|c.is_control()||matches!(c,'/'|'\\'|':'|'*'|'?'|'"'|'<'|'>'|'|')){
                return Err(ApiError::invalid("Choose a project-local JSON filename"));
            }
            let mut local=dir.join(filename);
            let mut builder_sidecar=false;
            if args.get("filename").is_none() && matches!(std::fs::symlink_metadata(&local),Err(e) if e.kind()==std::io::ErrorKind::NotFound){
                if let Some(stem)=fingerprint["path"].as_str().and_then(|p|std::path::Path::new(p).file_stem()).and_then(|s|s.to_str()){
                    let candidate=dir.join(format!("{stem}.json"));
                    if !matches!(std::fs::symlink_metadata(&candidate),Err(e) if e.kind()==std::io::ErrorKind::NotFound){local=candidate;}
                }
            }
            if args.get("filename").is_none()
                && matches!(std::fs::symlink_metadata(&local),Err(e) if e.kind()==std::io::ErrorKind::NotFound){
                let candidate=dir.join("narration.captions.json");
                if candidate!=local && !matches!(std::fs::symlink_metadata(&candidate),Err(e) if e.kind()==std::io::ErrorKind::NotFound){
                    local=candidate;
                    builder_sidecar=true;
                }
            }
            // When no project-local export exists and no filename was
            // explicitly supplied, use only the exact shared MP3 sidecar.
            let (file,expected_parent,shared)=if args.get("filename").is_none() &&
                matches!(std::fs::symlink_metadata(&local),Err(e) if e.kind()==std::io::ErrorKind::NotFound) {
                if fingerprint["sourceStart"].as_f64()!=Some(0.0)||fingerprint["speed"].as_f64()!=Some(1.0){
                    return Err(denied("Shared narration JSON requires untrimmed normal-speed narration"));
                }
                let root=self.allowed_path(&self.desktop()?.join("Scene builder").join("Narration"))?;
                let media=PathBuf::from(fingerprint["path"].as_str().ok_or_else(||denied("Missing audio path"))?);
                if media.parent()!=Some(root.as_path())||!media.extension().and_then(|s|s.to_str()).is_some_and(|s|s.eq_ignore_ascii_case("mp3")){
                    return Err(denied("No project-local export or matching shared MP3 narration"));
                }
                (media.with_extension("json"),root,true)
            }else{(local,dir.clone(),false)};
            let meta=std::fs::symlink_metadata(&file).map_err(|e|ApiError::failed(e.to_string()))?;
            const MAX:u64=32*1024*1024;
            if !meta.is_file()||meta.file_type().is_symlink()||meta.len()>MAX{return Err(denied("Invalid local narration file"));}
            if self.allowed_path(&file)?.parent()!=Some(expected_parent.as_path()){return Err(denied("Narration file escapes project"));}
            let mut bytes=Vec::new();
            std::fs::File::open(&file).map_err(|e|ApiError::failed(e.to_string()))?.take(MAX+1).read_to_end(&mut bytes)
                .map_err(|e|ApiError::failed(e.to_string()))?;
            if bytes.len() as u64>MAX{return Err(denied("Narration JSON exceeds 32 MiB"));}
            let value:Value=serde_json::from_slice(&bytes).map_err(|e|ApiError::invalid(e.to_string()))?;
            if !shared {
                if builder_sidecar && value.get("builderAudioStamp").is_none(){
                    return Err(denied("Legacy narration sidecar is unbound; explicitly select its filename after checking the audio"));
                }
                validate_local_binding(&value,source,&fingerprint,args.get("filename").is_none())?;
            }
            // Refuse a transcript if the audio was replaced during the read.
            if self.narration_source(&dir,&view,source)?.0!=fingerprint {
                return Err(denied("Narration changed during import; retry with the current audio"));
            }
            let result:Result<Value,String>=if value["timeBase"].is_null() {
                // The builder copies the original sidecar into the project.
                // Phrase timing refers to the entire original normal-speed audio.
                if fingerprint["sourceStart"].as_f64()!=Some(0.0)||fingerprint["speed"].as_f64()!=Some(1.0){
                    return Err(denied("Raw narration JSON requires untrimmed normal-speed narration"));
                }
                if value.get("words").is_some(){concat_speech::groq::import_raw_words(&value,duration)}
                else{shared_segments(&value,duration)}
            }else if value["timing"]=="segment-timestamps"{
                if value["timeBase"]!="source-clip-playback-ms"||value["durationMs"].as_u64()!=Some(duration){
                    return Err(ApiError::invalid("Segment JSON does not match narration duration"));
                }
                shared_segments(&value,duration)
            }else{concat_speech::groq::import_transcript(&value,duration)};
            if preview {return Ok(concat_speech::groq::normalization_preview(result));}
            let transcript=result.map_err(ApiError::invalid)?;
            let count=transcript["cues"].as_array().map_or(0,Vec::len);
            let normalization=transcript["normalization"].clone();
            let apply=args["applyCaptions"]==true;
            if apply{
                let artifact=concat_speech::groq::local_caption_artifact(&transcript,source,start,args["presetId"].as_str());
                self.inner.call(Request::EditApply{path:path.to_owned(),command:Box::new(concat_project::Command::ImportGpuCaptions{artifact})})?;
            }
            let revision=if apply {let current=self.inner.call(Request::ProjectGet{path:path.to_owned()})?;concat_mcp::production::revision(&current["project"])}else{revision};
            self.groq_terminal=None;
            self.narration=Some(LocalNarration{dir,source:source.to_owned(),fingerprint,transcript});
            return Ok(json!({"imported":true,"transcriptReady":true,"cueCount":count,"sourceClipId":source,
                "apiCalled":false,"gpuCacheWritten":false,"sharedSidecar":shared,"captionsApplied":apply,"revision":revision,"normalization":normalization}));
        }
        let n=self.narration.as_ref().filter(|n|n.dir==dir&&n.source==source&&n.fingerprint==fingerprint)
            .ok_or_else(||denied("Import narration JSON again; no matching local transcript"))?;
        if action=="narration_read"{
            let mut page=concat_mcp::production::narration_page(&n.transcript,args["offset"].as_u64().unwrap_or(0) as usize,
                args["limit"].as_u64().unwrap_or(50) as usize,args["includeWords"].as_bool().unwrap_or(false)).map_err(ApiError::invalid)?;
            page["sourceClipId"]=json!(source);page["timelineStartMs"]=json!(start);
            page["durationMs"]=json!(duration);page["revision"]=json!(revision);
            page["wordTimingAvailable"]=json!(n.transcript["timing"]!="segment-timestamps");
            return Ok(page);
        }
        if action!="narration_export"||args["confirmExport"]!=true{return Err(denied("Confirm local narration export"));}
        if default_name.len()>240{return Err(ApiError::invalid("Export filename too long"));}
        let document=json!({"version":1,"projectName":name,"sourceClipId":source,"timelineStartMs":start,
            "durationMs":duration,"timeBase":"source-clip-playback-ms","model":"imported-json","sourceBinding":source_binding(&fingerprint),"timing":n.transcript["timing"],"cues":n.transcript["cues"]});
        let bytes=serde_json::to_vec_pretty(&document).map_err(|e|ApiError::failed(e.to_string()))?;
        if bytes.len()>32*1024*1024{return Err(denied("Narration JSON exceeds 32 MiB"));}
        let output=dir.join(&default_name);
        let mut file=std::fs::OpenOptions::new().write(true).create_new(true).open(&output)
            .map_err(|e|ApiError::failed(format!("Cannot create export (no overwrite): {e}")))?;
        if let Err(e)=file.write_all(&bytes).and_then(|_|file.sync_all()){
            drop(file);let _=std::fs::remove_file(&output);return Err(ApiError::failed(e.to_string()));
        }
        Ok(json!({"exported":true,"filename":default_name,"path":output,"bytes":bytes.len(),"uploaded":false}))
    }
}


/// Timed phrases from a shared narration sidecar; never invent word timing.
/// A phrase-only transcript is analysis-only, not a trusted Groq/GPU cache.
fn shared_segments(value:&Value,duration:u64)->Result<Value,String>{
    let rows=value.get("segments").and_then(Value::as_array)
        .or_else(||value.get("cues").and_then(Value::as_array))
        .or_else(||value.as_array()).ok_or("No timed narration segments")?;
    if rows.is_empty()||rows.len()>20_000{return Err("Invalid segment count".into());}
    let mut cues=Vec::new();
    let mut prev=0;
    for row in rows {
        let ms=|seconds:&str,millis:&str|->Option<u64>{
            if let Some(ms)=row.get(millis){return ms.as_u64();}
            let s=row.get(seconds)?.as_f64()?;
            (s.is_finite()&&s>=0.0&&s*1000.0<=duration as f64+0.5).then(||(s*1000.0).round() as u64)
        };
        let start=ms("start","startMs").ok_or("Missing segment start")?;
        let end=ms("end","endMs").ok_or("Missing segment end")?;
        let text=row["text"].as_str().filter(|s|!s.trim().is_empty()&&s.len()<=8192).ok_or("Invalid segment text")?;
        if start<prev||end<=start||end>duration{return Err("Invalid, overlapping or out-of-range segments".into());}
        prev=end;
        cues.push(json!({"startMs":start,"endMs":end,"text":text,"words":[]}));
    }
    Ok(json!({"version":1,"timing":"segment-timestamps","cues":cues}))
}

#[cfg(test)]
mod local_narration_tests{
    use super::*;
    #[test]
    fn local_export_binding_detects_stale_audio_and_wrong_default_clip(){
        let fingerprint=json!({"path":"private/audio.mp3","bytes":100,"mtimeSec":5,"duration":2.0});
        let value=json!({"sourceClipId":"voice","sourceBinding":source_binding(&fingerprint)});
        assert!(value["sourceBinding"].get("path").is_none());
        assert!(validate_local_binding(&value,"voice",&fingerprint,true).is_ok());
        assert!(validate_local_binding(&value,"other",&fingerprint,true).is_err());
        assert!(validate_local_binding(&value,"other",&fingerprint,false).is_ok());
        let mut changed=fingerprint.clone();changed["mtimeSec"]=json!(6);
        assert!(validate_local_binding(&value,"voice",&changed,true).is_err());
        assert!(validate_local_binding(&json!({"sourceClipId":"voice"}),"voice",&fingerprint,true).is_ok());
    }

    #[test]
    fn generated_sidecar_binding_refuses_wrong_or_changed_narration(){
        let fingerprint=json!({"bytes":100,"mtimeSec":5,"mtimeNano":7,"sourceStart":0.0,"speed":1.0});
        let value=json!({"sourceClipId":"c3","builderAudioStamp":{"bytes":100,"modifiedNs":5000000007u64}});
        assert!(validate_local_binding(&value,"c3",&fingerprint,true).is_ok());
        assert!(validate_local_binding(&value,"c4",&fingerprint,false).is_err());
        let mut changed=fingerprint.clone();changed["mtimeNano"]=json!(8);
        assert!(validate_local_binding(&value,"c3",&changed,true).is_err());
        changed=fingerprint.clone();changed["sourceStart"]=json!(0.1);
        assert!(validate_local_binding(&value,"c3",&changed,true).is_err());
    }

    #[test]
    fn headless_groq_rejects_unapproved_upload_and_caption_mutation(){
        struct Stub;
        impl Backend for Stub{
            fn call(&mut self,_:Request)->Result<Value,ApiError>{panic!("must not call backend")}
            fn describe(&self)->Value{json!({"mode":"headless"})}
        }
        let mut builder=SharedBuilder::new(Box::new(Stub));
        let fingerprint=json!({});
        let path=PathBuf::from("unused");
        assert!(builder.start_groq(path.clone(),"voice",fingerprint.clone(),&json!({}),"r").is_err());
        assert!(builder.start_groq(path.clone(),"voice",fingerprint.clone(),&json!({"confirmUpload":true,"applyCaptions":true}),"r").is_err());
        assert!(builder.start_groq(path,"voice",fingerprint,&json!({"confirmUpload":true,"expectedRevision":"stale"}),"r").is_err());
        assert!(builder.groq.is_none());
    }
    #[test]
    fn shared_phrase_timing_is_bounded_and_never_invents_words(){
        let v=json!({"segments":[{"start":0.0,"end":0.75,"text":"Opening"}]});
        let t=shared_segments(&v,1000).unwrap();
        assert_eq!(t["cues"][0]["endMs"],750);
        assert_eq!(t["cues"][0]["words"],json!([]));
        assert!(shared_segments(&v,500).is_err());
        assert!(shared_segments(&json!({"segments":[{"start":0,"end":0.7,"text":"one"},{"start":0.6,"end":0.9,"text":"two"}]}),1000).is_err());
    }
}
