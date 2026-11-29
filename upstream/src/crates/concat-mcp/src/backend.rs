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
        Headless { api, stopper }
    }
}

impl Backend for Headless {
    fn call(&mut self, request: Request) -> Result<Value, ApiError> {
        if let Request::LiveBulk { path, spec } = &request {
            if spec["action"] == "batch_edit" { return self.headless_batch(path, spec); }
        }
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


// Headless owns its project lock, and uses the same native command engine and
// API save/rollback transaction. GUI-only preset operations fail closed.
impl Headless {
    fn headless_batch(&mut self, path: &str, spec: &Value) -> Result<Value, ApiError> {
        use serde_json::json;
        use crate::production::{self, revision};
        let refused = |msg: &str| ApiError::new(concat_api::ErrorCode::Refused,msg);
        let mut args = spec.clone();
        let fields = args.as_object_mut().ok_or_else(|| ApiError::invalid("Invalid batch"))?;
        fields.remove("action");
        fields.insert("path".into(), json!(path));
        let contract = production::schema("batch_edit");
        crate::schema::check(&contract,&args,&contract,"batch_edit").map_err(ApiError::invalid)?;
        if args["requireGpuPreflight"] == true {
            return Err(refused("Pinned GPU preflight is not implemented in headless mode"));
        }
        let dry = args["dryRun"].as_bool().unwrap_or(false);
        let include = args["includeCandidate"].as_bool().unwrap_or(false);
        if include && !dry { return Err(ApiError::invalid("Candidate manifest requires dryRun")); }
        let operations = args["operations"].as_array().ok_or_else(|| ApiError::invalid("Missing operations"))?;
        let mut work = 0usize;
        for op in operations {
            if !production::headless_operation(op) {
                return Err(refused("Unsupported headless operation; inspect editing_capabilities"));
            }
            if op["action"] != "native_commands" { continue; }
            production::native_command_targets(&op["commands"])?;
            for cmd in op["commands"].as_array().expect("validated command group") {
                work = work.saturating_add(cmd["moves"].as_array().map_or(1,Vec::len));
            }
        }
        if work > production::MAX_BATCH_NATIVE_COMMANDS { return Err(ApiError::invalid("Native command workload exceeds limit")); }
        let mut result = self.api.production_transaction(path,dry,|session| {
            let before = serde_json::to_value(session.view()).map_err(|e| ApiError::failed(e.to_string()))?;
            if args.get("expectedRevision").is_some_and(|v| v.as_str() != Some(revision(&before["project"]).as_str())) {
                return Err(refused("Project revision changed; inspect again"));
            }
            let mut reports = Vec::new();
            let mut adjusted_work=work;
            for op in operations {
                let mut view = serde_json::to_value(session.view()).map_err(|e| ApiError::failed(e.to_string()))?;
                production::headless_scope(&mut view)?;
                let timeline = production::active(&view)?;
                let timeline_id = timeline["id"].clone();
                let editable = view["editableTrackIds"].as_array().ok_or_else(|| ApiError::invalid("No editable tracks"))?;
                let locked: Vec<_> = timeline["tracks"].as_array().ok_or_else(|| ApiError::invalid("Missing tracks"))?
                    .iter().filter(|t| !editable.contains(&t["id"])).map(|t| t["id"].clone()).collect();
                // Resolve each explicit or scoped operation with the shared
                // recipe planner against the actual staged state.
                let resolved;
                let op=if op["action"]=="native_commands" {op} else {
                    let plan=production::inspect("recipe_plan",&view,&json!({"path":path,
                        "recipe":{"version":1,"name":"Headless batch scope","seed":"explicit","operations":[op]}}))?;
                    resolved=plan["batch"]["operations"][0].clone();
                    &resolved
                };
                let ids:Vec<String>=if op["action"]=="native_commands" {
                    production::native_command_targets(&op["commands"])?
                }else{
                    op["clipIds"].as_array().ok_or_else(||ApiError::invalid("Missing resolved IDs"))?
                        .iter().map(|v|v.as_str().map(str::to_owned).ok_or_else(||ApiError::invalid("Invalid clip ID"))).collect::<Result<_,_>>()?
                };
                let clips = timeline["clips"].as_array().ok_or_else(|| ApiError::invalid("Missing clips"))?;
                for id in &ids {
                    let c = clips.iter().find(|c| c["id"].as_str()==Some(id.as_str())).ok_or_else(||refused("Unknown target"))?;
                    if !production::original(c) || !editable.contains(&c["trackId"]) {
                        return Err(refused("Target is not an editable original picture"));
                    }
                }
                let mut moves = std::collections::BTreeMap::new();
                let commands=if op["action"]=="native_commands"{op["commands"].clone()}else{production::headless_adjustment_commands(op,clips,&ids)?};
                if op["action"]!="native_commands" {
                    adjusted_work=adjusted_work.saturating_add(commands.as_array().expect("validated").len());
                    if adjusted_work>production::MAX_BATCH_NATIVE_COMMANDS{return Err(ApiError::invalid("Native command workload exceeds limit"));}
                }
                for cmd in commands.as_array().expect("validated") {
                    if cmd["op"] == "moveClips" {
                        for m in cmd["moves"].as_array().expect("validated") {
                            if !editable.contains(&m["trackId"]) { return Err(refused("Move destination is hidden or protected")); }
                            let id=m["clipId"].as_str().expect("validated").to_owned();
                            if moves.insert(id,(m["trackId"].clone(),m["start"].as_f64().expect("validated"))).is_some() {
                                return Err(ApiError::invalid("Duplicate move destination"));
                            }
                        }
                    }
                }
                let command = serde_json::from_value(json!({"op":"protectTrackLocks","timelineId":timeline_id,
                    "lockedTracks":locked,"command":{"op":"batch","commands":commands}}))
                    .map_err(|e|ApiError::invalid(format!("Invalid native command: {e}")))?;
                let after = serde_json::to_value(session.apply(command).map_err(ApiError::failed)?)
                    .map_err(|e| ApiError::failed(e.to_string()))?;
                let after_clips = production::active(&after)?["clips"].as_array().ok_or_else(||ApiError::invalid("Missing clips"))?;
                for (id,(track,start)) in moves {
                    let clip=after_clips.iter().find(|c|c["id"].as_str()==Some(id.as_str())).ok_or_else(||refused("Moved clip disappeared"))?;
                    if clip["trackId"]!=track || (clip["start"].as_f64().unwrap_or(-1.0)-start).abs()>0.000001 {
                        return Err(refused("Exact move not accepted"));
                    }
                }
                let changed=ids.iter().filter(|id| {
                    let find_id=|c: &&Value| c["id"].as_str()==Some(id.as_str());
                    clips.iter().find(find_id)!=after_clips.iter().find(find_id)
                }).count();
                if changed==0 || (args["requireAll"]==true && changed!=ids.len()) {return Err(refused("Required targets did not change"));}
                reports.push(json!({"action":op["action"],"report":{"requested":ids.len(),"changed":changed}}));
            }
            let candidate=serde_json::to_value(session.project()).map_err(|e|ApiError::failed(e.to_string()))?;
            if candidate==before["project"] {return Err(refused("Batch made no net change"));}
            let candidate_revision=revision(&candidate);
            if args.get("expectedCandidateRevision").is_some_and(|v|v.as_str()!=Some(candidate_revision.as_str())) {
                return Err(refused("Candidate revision changed; dry-run again"));
            }
            let mut report=json!({"operationCount":reports.len(),"operations":reports,"dryRun":dry,
                "committed":!dry,"singleUndo":!dry,"candidateRevision":candidate_revision,"gpuVerified":false});
            if include {
                if serde_json::to_vec(&candidate).map_err(|e|ApiError::failed(e.to_string()))?.len()>8*1024*1024 {
                    return Err(refused("Candidate exceeds 8 MiB"));
                }
                report["candidateManifest"]=candidate;
            }
            Ok(report)
        })?;
        let mut view=self.call(Request::ProjectGet{path:path.to_owned()})?;
        view["batchReport"]=std::mem::take(&mut result);
        Ok(json!({"productionCompact":production::compact_edit(&view)?}))
    }
}


#[cfg(test)]
mod headless_production_tests {
    use super::*;
    use serde_json::json;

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
        // Fail the second operation and ensure the first staged edit is rolled back.
        let bad=json!({"path":path,"operations":[
            {"action":"bulk_adjustment","clipIds":[id],"mode":"set","settings":{"scale":1.3}},
            {"action":"native_commands","commands":[{"op":"setClipKey","clipId":"missing","property":"opacity","at":0.0,"value":0.4}]}
        ]});
        assert!(crate::production::run("batch_edit",bad,&mut b).is_err());
        assert_eq!(b.call(Request::ProjectGet{path:path.clone()}).unwrap()["project"],before["project"]);
        b.call(Request::ProjectClose{path,save:false}).unwrap();
    }
}
