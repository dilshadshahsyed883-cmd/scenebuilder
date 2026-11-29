// SPDX-License-Identifier-Identifier: AGPL-3.0-or-later
//! Connects desktop-only shared-folder generation to the headless MCP session.
use crate::c_builder_headless::Snapshot;
use concat_api::{ApiError, ErrorCode, Request};
use concat_mcp::Backend;
use serde::Deserialize;
use serde_json::Value;
use std::path::PathBuf;

#[derive(Deserialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
struct Inspect {story:Option<String>,#[serde(default)] offset:usize}
#[derive(Deserialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
struct Generate {
    expected_revision:String, intro_seconds:u32, intro_video_ids:Vec<usize>,
    confirm:bool, profile:Option<concat_project::planning::Profile>,
}
pub(crate) struct SharedBuilder {inner:Box<dyn Backend>, snapshot:Option<Snapshot>}
impl SharedBuilder {
    pub(crate) fn new(inner:Box<dyn Backend>)->Self{Self{inner,snapshot:None}}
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
        match request{
            Request::LiveInspect{path,action,args} if path=="c-builder-shared"&&action=="c_builder_headless_inspect"=>self.inspect(args),
            Request::LiveBulk{path,spec} if path=="c-builder-shared"&&spec["action"]=="c_builder_headless_generate"=>self.generate(spec),
            other=>self.inner.call(other),
        }
    }
    fn describe(&self)->Value{self.inner.describe()}
    fn finish(&mut self){self.inner.finish();}
}
