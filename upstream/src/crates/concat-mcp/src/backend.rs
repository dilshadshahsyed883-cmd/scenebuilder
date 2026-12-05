// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer and Concat contributors

//! Where a tool's request goes: the window's server, or an API of this
//! process's own.
//!
//! Both take a [`Request`] and give back its result as JSON, so a tool
//! cannot tell them apart and the meaning of every request stays the
//! API's. A third backend - the window's own open project, once the
//! window can be asked to edit it ("live mode", #337) - is one more
//! implementation of [`Backend`], with nothing above it changing.
//!
//! - [`Window`]: a JSON-RPC connection to the server the Automation page
//!   runs. Found through the listing the window writes
//!   (`concat_server::discovery`) or named by `CONCAT_API_ADDRESS` and
//!   `CONCAT_API_TOKEN`. Goes through the window's register of open
//!   projects, so the project on screen cannot be opened here and saved
//!   over, and through its one export slot.
//! - [`Headless`]: an [`Api`] in this process, writing under the user's
//!   home (or `CONCAT_MCP_ROOTS`). Nothing to start first, and nothing
//!   shared with a window: a project open in the window can be opened here
//!   too, which is why the window's server is preferred when it is there.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use concat_api::{Api, ApiError, AppDirs, Request, Response, Stopper};
use concat_server::client::Client;
use concat_server::discovery;
use serde_json::Value;

/// How long a connection to the window's server may take to open.
const PATIENCE: Duration = Duration::from_secs(3);

/// What a tool's request is handed to.
pub trait Backend: Send {
    /// Runs one request; its result as the JSON the API replies with.
    fn call(&mut self, request: Request) -> Result<Value, ApiError>;

    /// What this backend is, for the agent and the log: "window" or
    /// "headless", and where.
    fn describe(&self) -> Value;

    /// The session is over: stop what is running, and wait for it.
    fn finish(&mut self) {}
}

/// Which backend `concat --mcp` uses.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Mode {
    /// The window's server when it can be reached, this process otherwise.
    #[default]
    Auto,
    /// The window's server, or an error saying how to turn it on.
    Window,
    /// The explicitly permitted GUI-owned project; never falls back.
    Live,
    /// This process, whatever else is running.
    Headless,
}

impl Mode {
    /// The mode a word names: "auto", "window" or "headless".
    pub fn parse(word: &str) -> Option<Mode> {
        match word.trim().to_ascii_lowercase().as_str() {
            "" | "auto" => Some(Mode::Auto),
            "window" => Some(Mode::Window),
            "live" => Some(Mode::Live),
            "headless" => Some(Mode::Headless),
            _ => None,
        }
    }
}

/// The backend `mode` asks for, with the reason for whatever was not
/// chosen written to standard error, where an MCP client shows a server's
/// log.
pub fn open(mode: Mode) -> Result<Box<dyn Backend>, String> {
    match mode {
        Mode::Headless => Ok(Box::new(Headless::start()?)),
        Mode::Window => Ok(Box::new(Window::find()?)),
        Mode::Live => Ok(Box::new(Live::find()?)),
        Mode::Auto => match Window::find() {
            Ok(window) => Ok(Box::new(window)),
            Err(why) => {
                eprintln!("concat mcp: working headless: {why}");
                Ok(Box::new(Headless::start()?))
            }
        },
    }
}

/// Where the window's server is, and its token: the environment's if it
/// names them, the window's listing otherwise.
fn locate() -> Result<(SocketAddr, String), String> {
    let address = std::env::var("CONCAT_API_ADDRESS")
        .ok()
        .filter(|text| !text.is_empty());
    let token = std::env::var("CONCAT_API_TOKEN")
        .ok()
        .filter(|text| !text.is_empty());
    if let (Some(address), Some(token)) = (&address, &token) {
        let address = address.parse().map_err(|_| {
            format!("CONCAT_API_ADDRESS {address:?} is not an address like 127.0.0.1:7420")
        })?;
        return Ok((address, token.clone()));
    }
    if address.is_some() != token.is_some() {
        return Err("CONCAT_API_ADDRESS and CONCAT_API_TOKEN go together".to_owned());
    }
    let dirs = AppDirs::locate()?;
    let path = discovery::path_in(&dirs.config);
    match discovery::read(&path)? {
        Some(listing) => Ok((listing.address, listing.token)),
        None => Err(
            "the Concat window is not serving the API: open Concat, then Settings > Automation, and turn on Scripts and apps"
                .to_owned(),
        ),
    }
}

/// The window's server, over a connection that is reopened once if it
/// drops - the window restarted its server, say.
pub struct Window {
    client: Client,
}

impl Window {
    /// Connects to the window's server.
    pub fn find() -> Result<Window, String> {
        let (address, token) = locate()?;
        let client = Client::connect(address, &token, PATIENCE)
            .map_err(|error| format!("{error} (if the window has closed, its listing is stale)"))?;
        Ok(Window { client })
    }

    /// Connects to the server at `address` with `token`.
    pub fn connect(address: SocketAddr, token: &str) -> Result<Window, String> {
        Ok(Window {
            client: Client::connect(address, token, PATIENCE)?,
        })
    }
}

impl Backend for Window {
    fn call(&mut self, request: Request) -> Result<Value, ApiError> {
        match self.client.call(&request) {
            Err(error)
                if error
                    .message
                    .starts_with("the connection to the Concat server") =>
            {
                let again = Window::find().map_err(|why| {
                    ApiError::failed(format!(
                        "{} - and reconnecting failed: {why}",
                        error.message
                    ))
                })?;
                *self = again;
                self.client.call(&request)
            }
            outcome => outcome,
        }
    }

    fn describe(&self) -> Value {
        serde_json::json!({ "mode": "window", "address": self.client.address().to_string() })
    }
}

/// An explicit live connection. Never retry a possibly committed edit after
/// losing the reply: the next call can reconnect, but the caller must read
/// the timeline before deciding whether to repeat a failed operation.
struct Live {
    window: Option<Window>,
}

impl Live {
    fn find() -> Result<Self, String> {
        let (address, token) = locate()?;
        if !address.ip().is_loopback() {
            return Err("Live AI access requires a local loopback server".into());
        }
        let mut window = Window::connect(address, &token)?;
        let version = window.client.call(&Request::Version).map_err(|e| e.to_string())?;
        if !version["capabilities"].as_array().is_some_and(|items| items.iter().any(|item| item.as_str() == Some("live-mcp"))) {
            return Err("Enable Live AI editing in Concat Settings > Automation".into());
        }
        Ok(Self { window: Some(window) })
    }
}

impl Backend for Live {
    fn call(&mut self, request: Request) -> Result<Value, ApiError> {
        if self.window.is_none() {
            *self = Self::find().map_err(ApiError::failed)?;
        }
        let request = match request {
            Request::Version | Request::CatalogueList { .. } => request,
            other => Request::Live { request: serde_json::to_value(other)
                .map_err(|e| ApiError::invalid(e.to_string()))? },
        };
        let window = self.window.as_mut().ok_or_else(|| ApiError::failed("Live connection unavailable"))?;
        let result = window.client.call(&request);
        if result.as_ref().err().is_some_and(|error| error.message.starts_with("the connection to the Concat server")) {
            self.window = None;
            return Err(ApiError::failed("Live connection lost; the last edit may have completed. Re-read the timeline before retrying"));
        }
        result
    }
    fn describe(&self) -> Value {
        serde_json::json!({"mode":"live","address":self.window.as_ref().map(|w| w.client.address().to_string())})
    }
}

/// An API in this process.
pub struct Headless {
    api: Api,
    stopper: Stopper,
    production: crate::headless_production::State,
}

impl Headless {
    /// An API over this machine's app directories, writing under the
    /// roots `CONCAT_MCP_ROOTS` names (the platform's path-list syntax),
    /// or the user's home.
    pub fn start() -> Result<Headless, String> {
        Ok(Headless::with_api(Api::new(Arc::new(|_| {}))?))
    }

    /// An API made by the caller - a test's, over a scratch folder.
    pub fn with_api(mut api: Api) -> Headless {
        let roots: Vec<PathBuf> = std::env::var_os("CONCAT_MCP_ROOTS")
            .map(|roots| std::env::split_paths(&roots).collect())
            .filter(|roots: &Vec<PathBuf>| !roots.is_empty())
            .unwrap_or_else(concat_server::home_root);
        api.add_capability("mcp");
        if api.roots().is_empty() {
            api.restrict_writes_to(roots);
        }
        let stopper = api.stopper();
        Headless { api, stopper, production: Default::default() }
    }
}

impl Backend for Headless {
    fn call(&mut self, request: Request) -> Result<Value, ApiError> {
        let request=match request {
            Request::LiveInspect{path,action,args}=>return self.production.inspect(&mut self.api,&path,&action,&args),
            Request::LiveBulk{path,spec}=>return self.production.mutate(&mut self.api,&path,&spec),
            other=>other,
        };
        match self.api.dispatch(request) {
            Response::Result(reply) => serde_json::to_value(&reply)
                .map_err(|error| ApiError::failed(format!("the reply did not encode: {error}"))),
            Response::Error(error) => Err(error),
        }
    }

    fn describe(&self) -> Value {
        let roots: Vec<String> = self
            .api
            .roots()
            .iter()
            .map(|root| root.display().to_string())
            .collect();
        serde_json::json!({ "mode": "headless", "writesUnder": roots })
    }

    fn finish(&mut self) {
        self.stopper.cancel_all();
        self.api.finish();
    }
}

#[cfg(test)]
mod headless_production_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn headless_native_motion_and_sound_share_one_undo_and_exact_sync(){
        let tmp=tempfile::tempdir().unwrap();
        let mut api=Api::with_dirs(AppDirs{config:tmp.path().join("config"),data:tmp.path().join("data")},Arc::new(|_|{}));
        api.restrict_writes_to(vec![tmp.path().to_path_buf()]);
        let mut b=Headless::with_api(api);
        let path=tmp.path().join("Cut").to_string_lossy().into_owned();
        b.call(Request::ProjectCreate{location:tmp.path().to_string_lossy().into_owned(),name:"Cut".into(),video:None}).unwrap();
        let prepared=crate::production::run("sfx_library",json!({"path":path,"mode":"prepare","id":"sfx.whoosh","confirm":true}),&mut b).unwrap();
        assert_eq!(prepared["license"],"CC0-1.0");
        let wav=prepared["file"].as_str().unwrap();
        assert!(std::path::Path::new(wav).is_file());
        let add=|b:&mut Headless,item:Value|->String{
            b.call(serde_json::from_value(json!({"method":"edit.apply","path":path,"command":{"op":"addMedia","item":item}})).unwrap()).unwrap()["createdId"].as_str().unwrap().to_owned()
        };
        let picture=add(&mut b,json!({"path":"/nowhere/still.png","name":"still.png","kind":"image","width":640,"height":360,"hasAudio":false,"audioTracks":[]}));
        let sound=add(&mut b,json!({"path":wav,"name":"sfx.whoosh.wav","kind":"audio","duration":0.52,"hasAudio":true,"audioTracks":[]}));
        let picture_clip=b.call(serde_json::from_value(json!({"method":"edit.apply","path":path,"command":{"op":"addClipAtFirstFree","mediaId":picture,"start":0}})).unwrap()).unwrap()["createdId"].as_str().unwrap().to_owned();
        let lane=b.call(serde_json::from_value(json!({"method":"edit.apply","path":path,"command":{"op":"addTrack","bottom":false}})).unwrap()).unwrap()["createdId"].as_str().unwrap().to_owned();
        b.call(Request::ProjectSave{path:path.clone(),name:None}).unwrap();
        let before=b.call(Request::ProjectGet{path:path.clone()}).unwrap();
        let mut batch=json!({"path":path,"expectedRevision":crate::production::revision(&before["project"]),"dryRun":true,"requireAll":true,"operations":[
            {"action":"bulk_animation","mode":"in_out","clipIds":[picture_clip],"settings":{"in":{"presetIndex":8,"durationSeconds":0.5},"out":{"presetIndex":41,"durationSeconds":0.4}}},
            {"action":"sfx_add","mediaId":sound,"trackId":lane,"start":1.237,"volume":0.26}
        ]});
        let dry=crate::production::run("batch_edit",batch.clone(),&mut b).unwrap();
        assert_eq!(b.call(Request::ProjectGet{path:path.clone()}).unwrap()["project"],before["project"]);
        batch["dryRun"]=json!(false);
        batch["expectedCandidateRevision"]=dry["batchReport"]["candidateRevision"].clone();
        let applied=crate::production::run("batch_edit",batch,&mut b).unwrap();
        assert_eq!(applied["batchReport"]["singleUndo"],true);
        let after=b.call(Request::ProjectGet{path:path.clone()}).unwrap();
        let clips=crate::production::active(&after).unwrap()["clips"].as_array().unwrap();
        let sfx=clips.iter().find(|c|c["mediaId"]==sound).unwrap();
        assert_eq!(sfx["kind"],"audio");assert_eq!(sfx["trackId"],lane);
        assert!((sfx["start"].as_f64().unwrap()-1.237).abs()<1e-6);
        assert_eq!(sfx["volume"],0.26);
        assert!(clips.iter().find(|c|c["id"]==picture_clip).unwrap()["keys"].as_array().unwrap().len()>=4);
        assert_eq!(b.call(Request::EditUndo{path:path.clone()}).unwrap()["project"],before["project"]);
        b.call(Request::ProjectClose{path,save:false}).unwrap();
    }

    #[test]
    fn headless_compound_parent_timing_uses_revision_bound_native_batch_and_undo(){
        let tmp=tempfile::tempdir().unwrap();
        let mut api=Api::with_dirs(AppDirs{config:tmp.path().join("config"),data:tmp.path().join("data")},Arc::new(|_|{}));
        api.restrict_writes_to(vec![tmp.path().to_path_buf()]);
        let mut b=Headless::with_api(api);
        let location=tmp.path().to_string_lossy().into_owned();
        let path=tmp.path().join("Cut").to_string_lossy().into_owned();
        b.call(Request::ProjectCreate{location,name:"Cut".into(),video:None}).unwrap();
        let add=|b:&mut Headless,item:Value|->String{
            b.call(serde_json::from_value(json!({"method":"edit.apply","path":path,"command":{"op":"addMedia","item":item}})).unwrap()).unwrap()["createdId"].as_str().unwrap().to_owned()
        };
        let media=add(&mut b,json!({"path":"/nowhere/still.png","name":"still.png","kind":"image","width":640,"height":360,"hasAudio":false,"audioTracks":[]}));
        let first=b.call(serde_json::from_value(json!({"method":"edit.apply","path":path,"command":{"op":"addClipAtFirstFree","mediaId":media,"start":0}})).unwrap()).unwrap()["createdId"].as_str().unwrap().to_owned();
        let second=b.call(serde_json::from_value(json!({"method":"edit.apply","path":path,"command":{"op":"addClipAtFirstFree","mediaId":media,"start":0}})).unwrap()).unwrap()["createdId"].as_str().unwrap().to_owned();
        b.call(serde_json::from_value(json!({"method":"edit.apply","path":path,"command":{
            "op":"setClipGroup","clipIds":[first,second],"lockedTracks":[],"grouped":true
        }})).unwrap()).unwrap();
        b.call(Request::ProjectSave{path:path.clone(),name:None}).unwrap();
        let before=b.call(Request::ProjectGet{path:path.clone()}).unwrap();
        let group=crate::production::active(&before).unwrap()["clips"][0]["concatClipGroup"].as_str().unwrap().to_owned();
        let mut batch=json!({"path":path,"expectedRevision":crate::production::revision(&before["project"]),
            "dryRun":true,"requireAll":true,"operations":[
                {"action":"native_commands","commands":[{"op":"setCompoundGeometry","groupId":group,"geometry":{"start":0.0,"duration":1.0}}]},
                {"action":"native_commands","commands":[{"op":"retimeCompound","groupId":group,"factor":2.0}]}
            ]});
        let dry=crate::production::run("batch_edit",batch.clone(),&mut b).unwrap();
        assert_eq!(b.call(Request::ProjectGet{path:path.clone()}).unwrap()["project"],before["project"]);
        batch["dryRun"]=json!(false);
        batch["expectedCandidateRevision"]=dry["batchReport"]["candidateRevision"].clone();
        let applied=crate::production::run("batch_edit",batch,&mut b).unwrap();
        assert_eq!(applied["batchReport"]["singleUndo"],true);
        let after=b.call(Request::ProjectGet{path:path.clone()}).unwrap();
        let timeline=crate::production::active(&after).unwrap();
        let duration=timeline["concatCompoundGeometryV1"][group]["duration"].as_f64().unwrap();
        assert!((duration-0.5).abs()<1e-6);
        assert_eq!(b.call(Request::EditUndo{path:path.clone()}).unwrap()["project"],before["project"]);
        b.call(Request::ProjectClose{path,save:false}).unwrap();
    }

    #[test]
    fn headless_recipe_batch_dry_run_commit_and_undo() {
        let tmp=tempfile::tempdir().unwrap();
        let mut api=Api::with_dirs(AppDirs{config:tmp.path().join("config"),data:tmp.path().join("data")},Arc::new(|_|{}));
        api.restrict_writes_to(vec![tmp.path().to_path_buf()]);
        let mut b=Headless::with_api(api);
        let location=tmp.path().to_string_lossy().into_owned();
        let path=tmp.path().join("Cut").to_string_lossy().into_owned();
        b.call(Request::ProjectCreate{location,name:"Cut".into(),video:None}).unwrap();
        let added=b.call(serde_json::from_value(json!({"method":"edit.apply","path":path,"command":{
            "op":"addMedia","item":{"path":"/nowhere/still.png","name":"still.png","kind":"image",
            "width":640,"height":360,"hasAudio":false,"audioTracks":[]}
        }})).unwrap()).unwrap();
        let media=added["createdId"].as_str().unwrap();
        let placed=b.call(serde_json::from_value(json!({"method":"edit.apply","path":path,
            "command":{"op":"addClipAtFirstFree","mediaId":media,"start":0}})).unwrap()).unwrap();
        let id=placed["createdId"].as_str().unwrap();
        b.call(Request::ProjectSave{path:path.clone(),name:None}).unwrap();
        let before=b.call(Request::ProjectGet{path:path.clone()}).unwrap();
        let plan=crate::production::run("recipe_plan",json!({"path":path,"recipe":{
            "version":1,"name":"headless smoke","seed":"fixed","operations":[
                {"action":"bulk_adjustment","clipIds":[id],"mode":"set","settings":{"scale":1.2,"flip_h":true}},
                {"action":"native_commands","commands":[{"op":"setClipKey","clipId":id,"property":"opacity","at":0.0,"value":0.5}]}
            ]}}),&mut b).unwrap();
        let dry=crate::production::run("batch_edit",plan["batch"].clone(),&mut b).unwrap();
        assert_eq!(dry["batchReport"]["committed"],false);
        assert_eq!(b.call(Request::ProjectGet{path:path.clone()}).unwrap()["project"],before["project"]);
        let mut commit=plan["batch"].clone();
        commit["dryRun"]=json!(false);
        commit["expectedCandidateRevision"]=dry["batchReport"]["candidateRevision"].clone();
        let result=crate::production::run("batch_edit",commit.clone(),&mut b).unwrap();
        assert_eq!(result["batchReport"]["singleUndo"],true);
        assert_eq!(result["batchReport"]["candidateRevision"],dry["batchReport"]["candidateRevision"]);
        assert!(crate::production::run("batch_edit",commit,&mut b).is_err(),"stale revision rejected");
        let changed=b.call(Request::ProjectGet{path:path.clone()}).unwrap();
        let clip=&crate::production::active(&changed).unwrap()["clips"][0];
        assert_eq!(clip["scale"],1.2);
        assert_eq!(clip["flipH"],true);
        let undone=b.call(Request::EditUndo{path:path.clone()}).unwrap();
        assert_eq!(undone["project"],before["project"]);
        b.call(Request::ProjectSave{path:path.clone(),name:None}).unwrap();
        // The opening clip has no incoming transition. In explicit
        // best-effort mode that optional preset must not discard a valid edit.
        let optional=json!({"path":path,"expectedRevision":crate::production::revision(&before["project"]),
            "dryRun":true,"requireAll":false,"operations":[
                {"action":"bulk_adjustment","clipIds":[id],"mode":"set","settings":{"scale":1.3}},
                {"action":"bulk_transition","clipIds":[id],"mode":"remove"}
            ]});
        let mut strict=optional.clone();strict["requireAll"]=json!(true);
        assert!(crate::production::run("batch_edit",strict,&mut b).is_err());
        let dry=crate::production::run("batch_edit",optional.clone(),&mut b).unwrap();
        assert_eq!(dry["batchReport"]["operations"][1]["skipped"],true);
        assert_eq!(b.call(Request::ProjectGet{path:path.clone()}).unwrap()["project"],before["project"]);
        let mut commit=optional;
        commit["dryRun"]=json!(false);
        commit["expectedCandidateRevision"]=dry["batchReport"]["candidateRevision"].clone();
        let result=crate::production::run("batch_edit",commit,&mut b).unwrap();
        assert_eq!(result["batchReport"]["committed"],true);
        let saved=b.call(Request::ProjectGet{path:path.clone()}).unwrap();
        assert_eq!(crate::production::active(&saved).unwrap()["clips"][0]["scale"],1.3);
        assert_eq!(b.call(Request::EditUndo{path:path.clone()}).unwrap()["project"],before["project"]);
        b.call(Request::ProjectSave{path:path.clone(),name:None}).unwrap();
        // Fail the second operation and ensure the first staged edit is rolled back.
        let bad=json!({"path":path,"expectedRevision":crate::production::revision(&before["project"]),"dryRun":true,"operations":[
            {"action":"bulk_adjustment","clipIds":[id],"mode":"set","settings":{"scale":1.3}},
            {"action":"native_commands","commands":[{"op":"setClipKey","clipId":"missing","property":"opacity","at":0.0,"value":0.4}]}
        ]});
        assert!(crate::production::run("batch_edit",bad,&mut b).is_err());
        assert_eq!(b.call(Request::ProjectGet{path:path.clone()}).unwrap()["project"],before["project"]);
        b.call(Request::ProjectClose{path,save:false}).unwrap();
    }
}
