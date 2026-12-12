// SPDX-License-Identifier-Identifier: AGPL-3.0-or-later
//! Connects desktop-only shared-folder generation to the headless MCP session.
use crate::c_builder_headless::Snapshot;
use crate::panes::captions::caption_batch::GroqBatch;
use concat_api::{ApiError, ErrorCode, Request};
use concat_mcp::Backend;
use serde::Deserialize;
use serde_json::{Value,json};
use std::path::PathBuf;
use std::sync::{Arc,atomic::{AtomicBool,Ordering}};
use std::thread::JoinHandle;

#[derive(Deserialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
struct Inspect {
    story:Option<String>,
    project_folder:Option<String>,
    #[serde(default)] offset:usize,
    #[serde(default)] media_offset:usize,
    #[serde(default)] narration_offset:usize,
}
#[derive(Deserialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
struct Generate {
    expected_revision:String,
    #[serde(default)] intro_seconds:u32,
    #[serde(default)] intro_video_ids:Vec<usize>,
    confirm:bool,
    profile:Option<concat_project::planning::Profile>,
    music_settings:Option<crate::c_builder::BackgroundMusicSettings>,
    timeline_plan:Option<Value>,
}
pub(crate) struct SharedBuilder {inner:Box<dyn Backend>, snapshot:Option<Snapshot>, narration:Option<LocalNarration>, groq:Option<GroqJob>, groq_terminal:Option<GroqTerminal>, batch:Option<GroqBatch>, #[cfg(windows)] zip:Option<ZipJob>}
impl SharedBuilder {
    pub(crate) fn new(inner:Box<dyn Backend>)->Self{Self{inner,snapshot:None,narration:None,groq:None,groq_terminal:None,batch:None,#[cfg(windows)] zip:None}}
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
        let package_root=request.project_folder.as_ref().map(|path|self.allowed_path(std::path::Path::new(path))).transpose()?;
        if request.story.is_some()&&package_root.is_some(){return Err(ApiError::invalid("Choose story or projectFolder, not both"));}
        if request.offset>0||request.media_offset>0||request.narration_offset>0{
            let s=self.snapshot.as_ref().ok_or_else(||ApiError::invalid("Inspect the first inventory page first"))?;
            if request.story.as_deref().is_some_and(|name|name!=s.story()){
                return Err(ApiError::invalid("Inventory page story changed"));
            }
            if package_root.as_deref().is_some_and(|root|s.package_root()!=Some(root)){return Err(ApiError::invalid("Inventory project folder changed"));}
            return s.page(request.offset,request.media_offset,request.narration_offset).map_err(ApiError::invalid);
        }
        self.snapshot=None;
        let (snapshot,value)=match package_root.as_deref(){
            Some(root)=>Snapshot::inspect_package(&desktop,root),None=>Snapshot::inspect(&desktop,request.story.as_deref()),
        }.map_err(ApiError::failed)?;
        self.snapshot=snapshot;Ok(value)
    }
    fn generate(&mut self,mut spec:Value)->Result<Value,ApiError>{
        spec.as_object_mut().ok_or_else(||ApiError::invalid("Invalid generation request"))?.remove("action");
        let args:Generate=serde_json::from_value(spec).map_err(|e|ApiError::invalid(e.to_string()))?;
        if !args.confirm{return Err(ApiError::new(ErrorCode::Refused,"Confirm native project creation first"));}
        self.desktop()?;
        let s=self.snapshot.as_ref().ok_or_else(||ApiError::invalid("Inspect narration and intro inventory first"))?;
        let result=s.generate(&args.expected_revision,args.intro_seconds,&args.intro_video_ids,args.profile,args.music_settings,args.timeline_plan).map_err(ApiError::failed)?;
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
            Request::MediaFilmstrip{path,count,height}=>{
                let checked=self.allowed_path(std::path::Path::new(&path))?;
                self.inner.call(Request::MediaFilmstrip{path:checked.to_string_lossy().into_owned(),count,height})
            },
            Request::LiveInspect{path,action,args} if path=="c-builder-shared"&&action=="c_builder_headless_inspect"=>self.inspect(args),
            Request::LiveBulk{path,spec} if path=="c-builder-shared"&&spec["action"]=="c_builder_headless_generate"=>self.generate(spec),
            Request::LiveInspect{path,action,args} if matches!(action.as_str(),"narration_status"|"narration_read"|"narration_normalization_preview")=>self.local_narration(&path,&action,args),
            Request::LiveBulk{path,spec} if spec["action"]=="narration_sections"=>self.sections_action(&path,spec),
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
    cancel:Arc<AtomicBool>, worker:JoinHandle<Result<Value,String>>, apply_captions:bool, preset:Option<String>,
}
struct GroqTerminal { dir:PathBuf, source:String, state:&'static str, error:Option<String> }

fn denied(message:&str)->ApiError { ApiError::new(ErrorCode::Refused,message) }

// A locally exported transcript carries a source binding without exporting
// an absolute media path. Explicit imports from other projects remain portable.
fn source_binding(fingerprint:&Value)->Value {
    let mut binding=fingerprint.clone();
    if let Some(fields)=binding.as_object_mut(){fields.remove("path");fields.remove("mediaDuration");}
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
    if value.get("builderAudioStamp").is_some(){
        let modified=fingerprint["mtimeSec"].as_u64().and_then(|seconds|seconds.checked_mul(1_000_000_000))
            .and_then(|ns|ns.checked_add(fingerprint["mtimeNano"].as_u64()?)).map(u128::from);
        crate::panes::captions::caption_batch::validate_builder_binding(value,source,
            fingerprint["bytes"].as_u64().ok_or_else(||denied("Missing narration size"))?,modified,
            fingerprint["sourceStart"].as_f64().unwrap_or(f64::NAN),fingerprint["duration"].as_f64().unwrap_or(f64::NAN),
            fingerprint["speed"].as_f64().unwrap_or(f64::NAN)).map_err(|error|denied(&error))?;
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
            "sourceStart":c["sourceStart"],"duration":c["duration"],"speed":c["speed"],"audioStream":c["audioStream"],"mediaDuration":m["duration"]});
        Ok((fingerprint,(start*1000.0).round() as u64,(duration*1000.0).round() as u64))
    }

    fn reap_groq(&mut self){
        if !self.groq.as_ref().is_some_and(|job|job.worker.is_finished()){return;}
        let job=self.groq.take().expect("finished job");
        let canceled=job.cancel.load(Ordering::Relaxed);
        let result=job.worker.join().unwrap_or_else(|_|Err("Narration worker failed".into()));
        let mut terminal=GroqTerminal{dir:job.dir.clone(),source:job.source.clone(),state:"failed",error:None};
        if canceled{terminal.state="cancelled";terminal.error=Some("Caption generation cancelled".into());}
        else{match result{
            Ok(transcript)=>{
                let current=self.inner.call(Request::ProjectGet{path:job.dir.to_string_lossy().into_owned()})
                    .and_then(|view|self.narration_source(&job.dir,&view,&job.source));
                match current {
                    Ok((fingerprint,start,_)) if fingerprint==job.fingerprint=>{
                        let applied=if job.apply_captions {
                            concat_speech::groq::local_caption_artifact(&transcript,&job.source,start,job.preset.as_deref())
                                .map_err(ApiError::invalid).and_then(|artifact|self.inner.call(Request::EditApply{
                                    path:job.dir.to_string_lossy().into_owned(),command:Box::new(concat_project::Command::ImportGpuCaptions{artifact})}))
                                .and_then(|_|self.inner.call(Request::ProjectSave{path:job.dir.to_string_lossy().into_owned(),name:None}))
                        }else{Ok(json!({}))};
                        self.narration=Some(LocalNarration{dir:job.dir.clone(),source:job.source.clone(),fingerprint:job.fingerprint,transcript});
                        match applied{Ok(_)=>terminal.state="ready",Err(error)=>terminal.error=Some(error.message)}
                    },
                    _=>terminal.error=Some("Narration source changed during transcription".into()),
                }
            },
            Err(error)=>terminal.error=Some(error),
        }}
        let batch_job=self.batch.as_ref().is_some_and(|b|b.project==job.dir.to_string_lossy()&&b.current.as_deref()==Some(job.source.as_str()));
        let mut batch_state_saved=true;
        if batch_job {
            if let Some(batch)=self.batch.as_mut(){
                batch.finish(job.source.clone(),terminal.error.clone().map_or(Ok(()),Err));
                if canceled{batch.cancel();}
                if let Err(error)=batch.save(){batch_state_saved=false;terminal.state="failed";terminal.error=Some(error);}
            }
        }
        let can_continue=batch_job&&!canceled&&batch_state_saved;
        self.groq_terminal=Some(terminal);
        if can_continue{if let Err(error)=self.advance_section_batch(){
            self.groq_terminal=Some(GroqTerminal{dir:job.dir,source:job.source,state:"failed",error:Some(error.message)});
        }}
    }

    fn sections_action(&mut self,path:&str,args:Value)->Result<Value,ApiError>{
        if args["confirmUpload"]!=true{return Err(denied("Approve Groq upload for sections without matching transcripts"));}
        if self.groq.is_some(){return Err(denied("Finish or cancel the active transcription first"));}
        let dir=self.allowed_path(std::path::Path::new(path))?;
        let view=self.inner.call(Request::ProjectGet{path:path.into()})?;
        if args.get("expectedRevision").is_some_and(|expected|expected.as_str()!=Some(concat_mcp::production::revision(&view["project"]).as_str())){
            return Err(denied("Project revision changed; inspect again"));
        }
        let retry=match args["mode"].as_str().unwrap_or("generate"){"generate"=>false,"retry_failed"=>true,_=>return Err(ApiError::invalid("Invalid section-caption mode"))};
        let project=serde_json::from_value(view["project"].clone()).map_err(|e|ApiError::invalid(format!("Invalid project: {e}")))?;
        self.batch=Some(GroqBatch::plan(&dir,&project,retry).map_err(ApiError::failed)?);
        self.advance_section_batch()?;
        self.local_narration(path,"narration_status",json!({}))
    }
    fn advance_section_batch(&mut self)->Result<(),ApiError>{
        loop {
            let Some(batch)=self.batch.as_mut() else{return Ok(());};
            let path=batch.project.clone();
            let timeline=batch.timeline.clone();
            let view=self.inner.call(Request::ProjectGet{path:path.clone()})?;
            if view["project"]["activeTimelineId"].as_str()!=Some(timeline.as_str()){
                if let Some(batch)=self.batch.as_mut(){batch.cancel();batch.save().map_err(ApiError::failed)?;}
                return Err(denied("Caption batch stopped because the active timeline changed"));
            }
            let batch=self.batch.as_mut().ok_or_else(||denied("Caption batch missing"))?;
            let Some(source)=batch.next() else {batch.save().map_err(ApiError::failed)?;return Ok(());};
            batch.save().map_err(ApiError::failed)?;
            let result=self.local_narration(&path,"narration_transcribe",json!({"sourceClipId":source,"confirmUpload":true,"applyCaptions":true}));
            if self.groq.is_some(){return Ok(());}
            let result=result.and_then(|_|self.inner.call(Request::ProjectSave{path:path.clone(),name:None}));
            if let Some(batch)=self.batch.as_mut(){
                batch.finish(source,result.map(|_|()).map_err(|error|error.message));
                batch.save().map_err(ApiError::failed)?;
            }
        }
    }

    fn start_groq(&mut self,dir:PathBuf,source:&str,fingerprint:Value,args:&Value,revision:&str)->Result<Value,ApiError>{
        if args["confirmUpload"]!=true{return Err(denied("Explicitly approve sending narration audio to Groq"));}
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
        self.groq=Some(GroqJob{dir,source:source.to_owned(),fingerprint,cancel,worker,
            apply_captions:args["applyCaptions"]==true,preset:args["presetId"].as_str().map(str::to_owned)});
        self.groq_terminal=None;
        self.narration=None;
        Ok(json!({"started":true,"state":"working","sourceClipId":source,"transcriptReady":false,"headless":true,"applyCaptions":args["applyCaptions"]==true}))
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
            if !self.batch.as_ref().is_some_and(|b|b.project==dir.to_string_lossy()&&(b.current.is_some()||!b.pending.is_empty())){
                let project=serde_json::from_value(view["project"].clone()).map_err(|e|ApiError::invalid(format!("Invalid project: {e}")))?;
                self.batch=GroqBatch::load(&dir,&project).map_err(ApiError::failed)?;
            }
            let batch=self.batch.as_ref().filter(|b|b.project==dir.to_string_lossy()).map(GroqBatch::status);
            if let Some(job)=self.groq.as_ref().filter(|j|j.dir==dir){
                return Ok(json!({"state":if job.cancel.load(Ordering::Relaxed){"cancelling"}else{"working"},
                    "sourceClipId":job.source,"transcriptReady":false,"headless":true,"batch":batch}));
            }
            let ready=self.narration.as_ref().filter(|n|n.dir==dir).filter(|n|
                self.narration_source(&dir,&view,&n.source).is_ok_and(|(f,_,_)|f==n.fingerprint));
            let error=self.groq_terminal.as_ref().filter(|j|j.dir==dir&&j.state!="ready");
            return Ok(json!({"state":if let Some(error)=error{error.state}else if batch.as_ref().is_some_and(|b|b["failed"].as_u64().unwrap_or(0)>0){"failed"}else if ready.is_some()||batch.is_some(){"ready"}else{"idle"},
                "transcriptReady":ready.is_some(),"error":error.and_then(|j|j.error.as_ref()),
                "wordTimingAvailable":ready.is_some_and(|n|n.transcript["timing"]!="segment-timestamps"),
                "sourceClipId":ready.map(|n|n.source.as_str()),"headless":true,"batch":batch}));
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
                    let artifact=concat_speech::groq::local_caption_artifact(&transcript,source,start,view["project"]["captionPreset"]["presetId"].as_str()).map_err(ApiError::invalid)?;
                    self.inner.call(Request::EditApply{path:path.to_owned(),command:Box::new(concat_project::Command::ImportGpuCaptions{artifact})})?;
                }
                return Ok(json!({"state":"ready","sourceClipId":source,"transcriptReady":true,"apiCalled":false,"captionsApplied":apply,
                    "wordTimingAvailable":transcript["timing"]!="segment-timestamps"}));
            }
            let mut candidates=Vec::new();
            if source.bytes().all(|b|b.is_ascii_alphanumeric()||matches!(b,b'-'|b'_')){
                candidates.push(dir.join(format!("narration.{source}.captions.json")));
            }
            candidates.extend([dir.join(&default_name),dir.join("narration.captions.json")]);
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
                match std::fs::symlink_metadata(&candidate){
                    Ok(meta)=>{
                        if !meta.is_file()||meta.file_type().is_symlink()||meta.len()>32*1024*1024{return Err(denied("Invalid narration sidecar"));}
                        let value:Value=serde_json::from_slice(&std::fs::read(&candidate).map_err(|e|ApiError::failed(e.to_string()))?).map_err(|e|ApiError::invalid(e.to_string()))?;
                        if value["sourceClipId"].as_str().is_some_and(|id|id!=source){continue;}
                        let mut import=json!({"sourceClipId":source,"confirmImport":true,"automatic":true,"applyCaptions":args["applyCaptions"]==true});
                        if candidate.parent()==Some(dir.as_path()) {import["filename"]=json!(candidate.file_name().and_then(|n|n.to_str()).ok_or_else(||ApiError::invalid("Invalid sidecar filename"))?);}
                        return self.local_narration(path,"narration_import",import);
                    },
                    Err(e) if e.kind()==std::io::ErrorKind::NotFound=>{},
                    Err(e)=>return Err(ApiError::failed(e.to_string())),
                }
            }
            let mut cloud_args=args.clone();
            cloud_args["presetId"]=view["project"]["captionPreset"]["presetId"].clone();
            return self.start_groq(dir,source,fingerprint,&cloud_args,&revision);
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
                validate_local_binding(&value,source,&fingerprint,args["automatic"]==true||args.get("filename").is_none())?;
            }
            // Refuse a transcript if the audio was replaced during the read.
            if self.narration_source(&dir,&view,source)?.0!=fingerprint {
                return Err(denied("Narration changed during import; retry with the current audio"));
            }
            let result=concat_speech::groq::import_transcript_for_clip(&value,
                fingerprint["mediaDuration"].as_f64(),
                fingerprint["sourceStart"].as_f64().unwrap_or(f64::NAN),
                fingerprint["duration"].as_f64().unwrap_or(f64::NAN),
                fingerprint["speed"].as_f64().unwrap_or(f64::NAN));
            if preview {return Ok(concat_speech::groq::normalization_preview(result));}
            let transcript=result.map_err(ApiError::invalid)?;
            let count=transcript["cues"].as_array().map_or(0,Vec::len);
            let normalization=transcript["normalization"].clone();
            let word_timing=transcript["timing"]!="segment-timestamps";
            let apply=args["applyCaptions"]==true;
            if apply{
                let artifact=concat_speech::groq::local_caption_artifact(&transcript,source,start,args["presetId"].as_str().or_else(||view["project"]["captionPreset"]["presetId"].as_str())).map_err(ApiError::invalid)?;
                self.inner.call(Request::EditApply{path:path.to_owned(),command:Box::new(concat_project::Command::ImportGpuCaptions{artifact})})?;
            }
            let revision=if apply {let current=self.inner.call(Request::ProjectGet{path:path.to_owned()})?;concat_mcp::production::revision(&current["project"])}else{revision};
            self.groq_terminal=None;
            self.narration=Some(LocalNarration{dir,source:source.to_owned(),fingerprint,transcript});
            return Ok(json!({"imported":true,"transcriptReady":true,"cueCount":count,"sourceClipId":source,
                "apiCalled":false,"gpuCacheWritten":false,"sharedSidecar":shared,"captionsApplied":apply,"revision":revision,"normalization":normalization,"wordTimingAvailable":word_timing}));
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
    fn headless_groq_rejects_unapproved_upload_and_invalid_sources(){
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
        let t=concat_speech::groq::import_transcript(&v,1000).unwrap();
        assert_eq!(t["cues"][0]["endMs"],750);
        assert_eq!(t["cues"][0]["words"],json!([]));
        assert!(concat_speech::groq::import_transcript(&v,500).is_err());
        assert!(concat_speech::groq::import_transcript(&json!({"segments":[{"start":0,"end":0.7,"text":"one"},{"start":0.6,"end":0.9,"text":"two"}]}),1000).is_err());
    }
}



#[cfg(test)]
mod cloud_caption_completion_tests {
    use super::*;
    use concat_project::{Editor,DocumentSettings,model::{Project,Clip,ClipKind,MediaItem,MediaKind}};
    use std::sync::Mutex;
    struct Engine{dir:PathBuf,editor:Arc<Mutex<Editor>>}
    impl Backend for Engine{
        fn describe(&self)->Value{json!({"mode":"headless","writesUnder":[self.dir]})}
        fn call(&mut self,request:Request)->Result<Value,ApiError>{match request{
            Request::ProjectGet{..}=>Ok(json!({"project":self.editor.lock().unwrap().project(),"settings":{"name":"voice"}})),
            Request::EditApply{command,..}=>{self.editor.lock().unwrap().apply(*command).map_err(|e|ApiError::failed(e.to_string()))?;Ok(json!({}))},
            Request::ProjectSave{..}=>Ok(json!({})),_=>Err(ApiError::failed("Unexpected request")),
        }}
    }
    #[test]
    fn headless_cloud_results_insert_captions_and_report_insertion_failure(){
        let dir=std::env::temp_dir().join(format!("cloud-caption-completion-{}-{}",std::process::id(),std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));std::fs::create_dir(&dir).unwrap();
        let audio=dir.join("voice.mp3");std::fs::write(&audio,b"audio fixture").unwrap();
        let mut p=Project::new();p.media.push(MediaItem{id:"audio".into(),path:audio.to_string_lossy().into_owned(),kind:MediaKind::Audio,duration:Some(1.0),has_audio:true,..MediaItem::default()});
        let mut clip=Clip::blank("voice","T3",ClipKind::Audio,"voice",10.0,1.0);clip.media_id="audio".into();p.active_mut().clips.push(clip.into());
        let settings=DocumentSettings{name:"voice".into(),width:1920,height:1080,rate_num:30,rate_den:1};
        let editor=Arc::new(Mutex::new(Editor::from_document(&concat_project::to_document(&settings,&p)).unwrap()));
        let mut builder=SharedBuilder::new(Box::new(Engine{dir:dir.clone(),editor:editor.clone()}));
        let transcript=concat_speech::groq::import_transcript(&json!({"segments":[{"start":0.0,"end":0.8,"text":"Real phrase"}]}),1000).unwrap();
        for (preset,expected) in [("cuda-caption.classic-subtitle","ready"),("unsupported-look","failed")]{
            let view=builder.inner.call(Request::ProjectGet{path:dir.to_string_lossy().into_owned()}).unwrap();
            let (fingerprint,_,_)=builder.narration_source(&dir,&view,"voice").unwrap();let output=transcript.clone();
            builder.groq=Some(GroqJob{dir:dir.clone(),source:"voice".into(),fingerprint,cancel:Arc::new(AtomicBool::new(false)),worker:std::thread::spawn(move||Ok(output)),apply_captions:true,preset:Some(preset.into())});
            let deadline=std::time::Instant::now()+std::time::Duration::from_secs(5);
            while !builder.groq.as_ref().unwrap().worker.is_finished(){assert!(std::time::Instant::now()<deadline);std::thread::yield_now();}
            builder.reap_groq();let status=builder.local_narration(&dir.to_string_lossy(),"narration_status",json!({})).unwrap();
            assert_eq!(status["state"],expected);assert_eq!(status["transcriptReady"],true);
        }
        assert_eq!(editor.lock().unwrap().project().active().clips.iter().filter(|c|c.extra.get("gpuCaptionSource")==Some(&json!("voice"))).count(),1);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
