//! Actual production queue methods run in a deterministic event-loop fixture.
use std::{path::{Path,PathBuf},collections::VecDeque,cell::RefCell};
use concat_project::{Project,model::{Clip,ClipKind}};
use crate::{caption_batch::{self,GroqBatch},groq};
use serde_json::{Value,json};
thread_local!{static EVENTS:RefCell<VecDeque<Box<dyn FnOnce(&mut Studio)>>> = RefCell::new(VecDeque::new());}
fn on_ui_in_project(_:u64,body:impl FnOnce(&mut Studio,&(),&())+Send+'static){EVENTS.with(|q|q.borrow_mut().push_back(Box::new(move|studio|body(studio,&(),&()))));}
#[derive(Default)]struct Transcriber;
impl Transcriber{fn is_busy(&self)->bool{false}}
#[derive(Default)]struct Host{transcriber:Transcriber}
struct Session{path:String}impl Session{fn path(&self)->&str{&self.path}}
#[derive(Default)]struct GroqState{error:Option<String>,cancel_requested:bool}
#[derive(Default)]struct GuiPane{groq_batch:Option<GroqBatch>,groq_state:GroqState,groq_running:bool,running:bool}
enum CaptionsMsg{GroqGenerate(Option<String>),GroqSections{retry_failed:bool},GroqAdvance(String),GroqFinished{request:groq::Request,result:Result<Value,String>}}
enum Msg{Captions(CaptionsMsg)}
struct Studio{project:Project,session:Option<Session>,selection:Vec<String>,host:Host,pane:GuiPane,processed:Vec<String>,notifications:Vec<String>}
impl Studio{
 fn project(&self)->&Project{&self.project}fn timeline(&self)->&concat_project::model::Timeline{self.project.active()}
 fn clip_has_sound(&self,c:&Clip)->bool{c.kind==ClipKind::Audio}
 fn notify(&mut self,text:&str,_:bool){self.notifications.push(text.into());}
 fn handle(&mut self,msg:Msg){let mut pane=std::mem::take(&mut self.pane);let Msg::Captions(msg)=msg;pane.update(msg,self);self.pane=pane;}
}
impl GuiPane{
 fn cancel_groq(&mut self,_:&Transcriber){if let Some(batch)=self.groq_batch.as_mut(){batch.cancel();batch.save().unwrap();}self.groq_state.cancel_requested=true;}
 fn finish_groq(&mut self,_:&mut Studio,_:groq::Request,result:Result<Value,String>){self.groq_running=false;self.groq_state.error=result.err();}
 fn start_groq(&mut self,studio:&mut Studio,source:Option<String>,_:bool)->Result<(),String>{
  let source=source.ok_or("No source")?;studio.processed.push(source.clone());self.groq_state=GroqState::default();
  let mut c=Clip::blank(format!("caption-{source}"),"T4",ClipKind::Text,"caption",0.0,1.0);c.extra.insert("gpuCaptionSource".into(),json!(source));studio.project.active_mut().clips.push(c.into());Ok(())
 }
}
include!(concat!(env!("OUT_DIR"),"/gui_queue.rs"));
#[test]
fn real_gui_queue_targets_sections_yields_for_progress_and_can_cancel_then_retry(){
 let dir=std::env::temp_dir().join(format!("gui-sections-{}",std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));std::fs::create_dir(&dir).unwrap();
 let mut project=Project::new();for (id,role) in [("voice1",true),("voice2",true),("music",false)]{let mut c=Clip::blank(id,"T3",ClipKind::Audio,id,0.0,1.0);if role{c.extra.insert("captionRole".into(),json!("narration"));}project.active_mut().clips.push(c.into());}
 let mut studio=Studio{project,session:Some(Session{path:dir.to_string_lossy().into_owned()}),selection:vec!["music".into()],host:Host::default(),pane:GuiPane::default(),processed:vec![],notifications:vec![]};
 studio.handle(Msg::Captions(CaptionsMsg::GroqGenerate(None)));assert_eq!(studio.processed,vec!["voice1"]);assert!(studio.pane.section_progress().contains("1 of 2"));assert!(studio.pane.caption_batch_busy());
 studio.handle(Msg::Captions(CaptionsMsg::GroqGenerate(None)));assert!(!studio.pane.caption_batch_busy());assert!(studio.pane.section_retry_available());
 studio.handle(Msg::Captions(CaptionsMsg::GroqSections{retry_failed:true}));
 assert_eq!(studio.processed,vec!["voice1","voice2"]);assert!(!studio.pane.section_retry_available());
 while let Some(event)=EVENTS.with(|q|q.borrow_mut().pop_front()){event(&mut studio);}
 assert!(studio.pane.section_progress().contains("2 of 2"));std::fs::remove_dir_all(dir).unwrap();
}
