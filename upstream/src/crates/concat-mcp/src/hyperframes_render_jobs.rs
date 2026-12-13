// SPDX-License-Identifier: AGPL-3.0-or-later
//! Background capture/encoding only. Import remains on the calling MCP backend.
use super::*;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, atomic::AtomicBool};

struct State {
    phase: String,
    progress: Option<Value>,
    logs: String,
    error: Option<String>,
    output: Option<PathBuf>,
}

pub(super) struct Control {
    path: PathBuf,
    args: Value,
    started: Instant,
    cancel: AtomicBool,
    state: Mutex<State>,
    worker: Mutex<Option<thread::JoinHandle<()>>>,
}

impl Control {
    pub(super) fn cancelled(&self) -> bool { self.cancel.load(Ordering::SeqCst) }
    pub(super) fn phase(&self, phase: &str) {
        if let Ok(mut state) = self.state.lock() {
            state.phase = phase.to_owned();
            state.progress = Some(json!({
                "stage": phase,
                "percent": if phase == "queued" { Some(0) } else if phase == "ready" { Some(100) } else { None }
            }));
        }
    }
    pub(super) fn logs(&self, stdout: &Path, stderr: &Path) {
        // Read only a bounded tail; do not load growing logs into MCP memory.
        fn log_tail(path: &Path) -> String {
            use std::io::{Seek, SeekFrom};
            let Ok(mut file) = File::open(path) else { return String::new(); };
            let size = file.metadata().map(|m|m.len()).unwrap_or(0);
            let _ = file.seek(SeekFrom::Start(size.saturating_sub(4096)));
            let mut bytes = Vec::new();
            let _ = file.take(4096).read_to_end(&mut bytes);
            String::from_utf8_lossy(&bytes).into_owned()
        }
        if let Ok(mut state) = self.state.lock() {
            state.logs = format!("{}\n{}",log_tail(stdout),log_tail(stderr));
            let latest = state.logs.lines().rev().find(|line| {
                let lower = line.to_ascii_lowercase();
                lower.contains("browser") || lower.contains("frame") || lower.contains("encoding")
                    || lower.contains("muxing") || lower.contains("checking")
            }).map(str::to_owned);
            if let Some(line) = latest {
                let lower = line.to_ascii_lowercase();
                if lower.contains("encoding") || lower.contains("muxing") {
                    state.phase = "encoding".into();
                    state.progress = Some(json!({"stage":"encoding","percent":null,"message":line.trim()}));
                } else if let Some((done,total,reported)) = frame_progress(&line) {
                    let percent = reported.unwrap_or_else(|| done.saturating_mul(100).checked_div(total.max(1)).unwrap_or(0).min(100));
                    state.phase = "capturing_frames".into();
                    state.progress = Some(json!({
                        "stage":"capturing_frames","framesCompleted":done,"framesTotal":total,
                        "percent":percent,"message":format!("{done}/{total} frames")
                    }));
                } else if lower.contains("browser") || lower.contains("checking") {
                    state.phase = "preparing_browser".into();
                    state.progress = Some(json!({"stage":"preparing_browser","percent":null,"message":line.trim()}));
                }
            }
        }
    }
}

fn frame_progress(line: &str) -> Option<(u64,u64,Option<u64>)> {
    let lower = line.to_ascii_lowercase();
    let frame_position = lower.find("frame")?;
    let slash = line[..frame_position].rfind('/')?;
    let before = line[..slash].trim_end();
    let done_start = before.rfind(|character: char| !character.is_ascii_digit()).map_or(0, |index| index + 1);
    let done = before[done_start..].parse::<u64>().ok()?;
    let after = line[slash + 1..].trim_start();
    let total_end = after.find(|character: char| !character.is_ascii_digit()).unwrap_or(after.len());
    let total = after[..total_end].parse::<u64>().ok()?;
    if total == 0 || done > total { return None; }
    let percent = line.find('%').and_then(|end| {
        let prefix = line[..end].trim_end();
        let start = prefix.rfind(|character: char| !character.is_ascii_digit()).map_or(0, |index| index + 1);
        prefix[start..].parse::<u64>().ok()
    }).filter(|value| *value <= 100);
    Some((done,total,percent))
}

pub(super) fn owned_render_for_file(project_root: &str, file: &str) -> Result<String, ApiError> {
    let root = canonical_project(project_root)?;
    let requested = Path::new(file).canonicalize()
        .map_err(|_| refused("Live inspection requires a completed render owned by this MCP session"))?;
    let registry = jobs().lock().map_err(|_| failed("Render job registry unavailable"))?;
    for (id, control) in registry.iter() {
        if control.path != root { continue; }
        let state = control.state.lock().map_err(|_| failed("Render job state unavailable"))?;
        if !matches!(state.phase.as_str(), "ready" | "imported") { continue; }
        let Some(output) = state.output.as_ref() else { continue; };
        if output.canonicalize().ok().as_deref() == Some(requested.as_path()) {
            return Ok(id.clone());
        }
    }
    Err(refused("Only completed HyperFrames renders created in this MCP session can be inspected in Live mode"))
}

fn jobs() -> &'static Mutex<HashMap<String, Arc<Control>>> {
    static JOBS: OnceLock<Mutex<HashMap<String,Arc<Control>>>> = OnceLock::new();
    JOBS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn job(args: &Value) -> Result<(String,Arc<Control>),ApiError> {
    let id = string_arg(args,"jobId")?.to_owned();
    let path = canonical_project(string_arg(args,"path")?)?;
    let control = jobs().lock().map_err(|_|failed("Render job registry unavailable"))?
        .get(&id).cloned().ok_or_else(||invalid("Unknown render job; jobs belong to this MCP session"))?;
    if control.path != path { return Err(refused("Render job belongs to another project")); }
    Ok((id,control))
}

pub(super) fn start(mut args: Value, backend: &mut dyn Backend) -> Result<Value,ApiError> {
    let path = string_arg(&args,"path")?;
    let root = canonical_project(path)?;
    let view = project_view(backend,path)?;
    require_revision(&view,string_arg(&args,"expectedRevision")?)?;
    validate_render_options(&view,&args)?;
    let workspace = ensure_workspace(&root,&view)?;
    let id = format!("hf-{}",unique_token());
    args["jobId"] = json!(id);
    let control = Arc::new(Control {
        path:root, args:args.clone(), started:Instant::now(), cancel:AtomicBool::new(false),
        worker:Mutex::new(None),
        state:Mutex::new(State { phase:"queued".into(), progress:Some(json!({"stage":"queued","percent":0})), logs:String::new(), error:None, output:None }),
    });
    {
        let mut registry = jobs().lock().map_err(|_|failed("Render job registry unavailable"))?;
        if registry.values().any(|job| job.path == control.path && job.state.lock()
            .map(|s|matches!(s.phase.as_str(),"queued"|"checking"|"rendering"|"ready"|"importing"))
            .unwrap_or(true)) {
            return Err(refused("This project already has an active or unimported render job. Import or cancel it first."));
        }
        if registry.len() >= 32 {
            registry.retain(|_,job| job.state.lock().map(|s|!matches!(s.phase.as_str(),"imported"|"cancelled"|"failed")).unwrap_or(true));
        }
        if registry.len() >= 32 { return Err(refused("Render job limit reached")); }
        registry.insert(id.clone(),control.clone());
    }
    let worker = control.clone();
    let worker_args = args.clone();
    let spawned = thread::Builder::new().name("hyperframes-render".into()).spawn(move || {
        let result = render_scene(&worker_args,&view,&workspace,Some(&worker));
        if let Ok(mut state) = worker.state.lock() {
            match result {
                Ok((output,logs)) if !worker.cancelled() => {
                    state.phase = "ready".into(); state.progress = Some(json!({"stage":"ready","percent":100})); state.output = Some(output);
                    state.logs = tail(&logs.stderr,4096);
                }
                Ok((output,_)) => { let _ = fs::remove_file(output); state.phase = "cancelled".into(); state.progress = Some(json!({"stage":"cancelled","percent":null})); }
                Err(error) => {
                    let phase = if worker.cancelled() { "cancelled" } else { "failed" };
                    state.phase = phase.into();
                    state.progress = Some(json!({"stage":phase,"percent":null}));
                    state.error = Some(error.message);
                }
            }
        };
    });
    match spawned {
        Ok(handle) => { *control.worker.lock().map_err(|_|failed("Render worker unavailable"))? = Some(handle); }
        Err(error) => {
        jobs().lock().map_err(|_|failed("Render job registry unavailable"))?.remove(&id);
        return Err(failed(format!("Could not start render worker: {error}")));
        }
    }
    Ok(json!({"ok":true,"jobId":id,"phase":"queued","timelineChanged":false,
        "next":"Poll hyperframes_render_status; call hyperframes_render mode=import when ready. Cancellation stops capture and encoding without importing."}))
}

pub(super) fn media_probe(args: Value, backend: &mut dyn Backend) -> Result<Value,ApiError> {
    let (id, control) = job(&args)?;
    let output = {
        let state = control.state.lock().map_err(|_|failed("Render job state unavailable"))?;
        if !matches!(state.phase.as_str(), "ready" | "imported") {
            return Err(refused("Only a completed session-owned HyperFrames render can be inspected"));
        }
        state.output.clone().ok_or_else(||failed("Completed HyperFrames render has no output path"))?
    };
    backend.call(concat_api::Request::HyperFramesMediaProbe {
        path: string_arg(&args, "path")?.to_owned(),
        file: output.to_string_lossy().into_owned(),
        job_id: id,
    })
}

pub(super) fn media_filmstrip(args: Value, backend: &mut dyn Backend) -> Result<Value,ApiError> {
    let (id, control) = job(&args)?;
    let output = {
        let state = control.state.lock().map_err(|_|failed("Render job state unavailable"))?;
        if !matches!(state.phase.as_str(), "ready" | "imported") {
            return Err(refused("Only a completed session-owned HyperFrames render can be inspected"));
        }
        state.output.clone().ok_or_else(||failed("Completed HyperFrames render has no output path"))?
    };
    let count = args.get("count").and_then(Value::as_u64).unwrap_or(6) as u32;
    let height = args.get("height").and_then(Value::as_u64).unwrap_or(120) as u32;
    backend.call(concat_api::Request::HyperFramesMediaFilmstrip {
        path: string_arg(&args, "path")?.to_owned(),
        file: output.to_string_lossy().into_owned(),
        job_id: id,
        count,
        height,
    })
}

pub(super) fn status(args: Value) -> Result<Value,ApiError> {
    let (id,control) = job(&args)?;
    let state = control.state.lock().map_err(|_|failed("Render job state unavailable"))?;
    Ok(json!({"jobId":id,"phase":state.phase,"elapsedSeconds":control.started.elapsed().as_secs_f64(),
        "cancelRequested":control.cancelled(),"progress":state.progress,"logs":state.logs,"error":state.error,"render":state.output,
        "readyToImport":state.phase == "ready","sessionScoped":true}))
}

pub(super) fn cancel(args: Value) -> Result<Value,ApiError> {
    let (_,control) = job(&args)?;
    {
        let mut state = control.state.lock().map_err(|_|failed("Render job state unavailable"))?;
        if matches!(state.phase.as_str(),"importing"|"imported") { return Err(refused("Import has started or completed; render cancellation cannot undo timeline edits")); }
        control.cancel.store(true,Ordering::SeqCst);
        if state.phase == "ready" {
            if let Some(output) = &state.output { fs::remove_file(output).map_err(|e|failed(format!("Could not remove cancelled render: {e}")))?; }
            state.output = None; state.phase = "cancelled".into();
            state.progress = Some(json!({"stage":"cancelled","percent":null}));
        }
    }
    status(args)
}

#[derive(Clone)]
struct PreviewSession {
    id: String,
    path: PathBuf,
    workspace: PathBuf,
    port: u16,
    started: Instant,
    phase: String,
    owned_by_mcp: bool,
    studio_url: Option<String>,
    server_url: Option<String>,
    cli_result: Option<Value>,
}

fn previews() -> &'static Mutex<HashMap<String, PreviewSession>> {
    static PREVIEWS: OnceLock<Mutex<HashMap<String, PreviewSession>>> = OnceLock::new();
    PREVIEWS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn preview_session(args: &Value) -> Result<PreviewSession, ApiError> {
    let id = string_arg(args, "sessionId")?;
    let path = canonical_project(string_arg(args, "path")?)?;
    let session = previews().lock()
        .map_err(|_| failed("HyperFrames preview registry unavailable"))?
        .get(id).cloned()
        .ok_or_else(|| invalid("Unknown preview session; sessions belong to this MCP connection"))?;
    if session.path != path {
        return Err(refused("Preview session belongs to another Scene Builder project"));
    }
    Ok(session)
}

fn preview_urls(value: &Value) -> (Option<String>, Option<String>) {
    let result = value.get("result").unwrap_or(value);
    let studio = result.get("studioUrl").or_else(|| result.get("studioURL"))
        .and_then(Value::as_str).map(str::to_owned);
    let server = result.get("serverUrl").or_else(|| result.get("url"))
        .and_then(Value::as_str).map(str::to_owned);
    (studio, server)
}

pub(super) fn preview_start(args: Value, backend: &mut dyn Backend) -> Result<Value, ApiError> {
    let path = string_arg(&args, "path")?;
    let requested_port = args.get("port").and_then(Value::as_u64).unwrap_or(3002);
    if !(1024..=65535).contains(&requested_port) {
        return Err(invalid("Preview port must be between 1024 and 65535"));
    }
    let open = args.get("open").and_then(Value::as_bool).unwrap_or(false);
    let view = project_view(backend, path)?;
    let root = canonical_project(path)?;
    let workspace = ensure_workspace(&root, &view)?;

    {
        let registry = previews().lock()
            .map_err(|_| failed("HyperFrames preview registry unavailable"))?;
        if let Some(existing) = registry.values().find(|session| {
            session.path == root && matches!(session.phase.as_str(), "starting" | "running")
        }) {
            return Ok(json!({
                "ok":true,
                "sessionId":existing.id,
                "phase":existing.phase,
                "alreadyManaged":true,
                "ownedByMcp":existing.owned_by_mcp,
                "port":existing.port,
                "studioUrl":existing.studio_url,
                "serverUrl":existing.server_url,
                "elapsedSeconds":existing.started.elapsed().as_secs_f64(),
                "cli":existing.cli_result
            }));
        }
    }

    let id = format!("hfp-{}", unique_token());
    let session = PreviewSession {
        id:id.clone(), path:root.clone(), workspace:workspace.clone(),
        port:requested_port as u16, started:Instant::now(), phase:"starting".into(),
        owned_by_mcp:false, studio_url:None, server_url:None, cli_result:None
    };
    {
        let mut registry = previews().lock()
            .map_err(|_| failed("HyperFrames preview registry unavailable"))?;
        if registry.len() >= 16 {
            registry.retain(|_, item| item.phase == "running");
        }
        if registry.len() >= 16 {
            return Err(refused("HyperFrames preview session limit reached"));
        }
        registry.insert(id.clone(), session);
    }

    let mut command = vec![
        "preview".to_owned(), "--background".to_owned(),
        "--port".to_owned(), requested_port.to_string(),
        "--json".to_owned()
    ];
    command.push(if open { "--open" } else { "--no-open" }.to_owned());
    let output = run_cli_report(&command, &workspace, 120);
    let cli = match output {
        Ok(output) if output.success => match parse_json_output(&output.stdout, "preview start") {
            Ok(value) => value,
            Err(error) => {
                if let Ok(mut registry) = previews().lock() { registry.remove(&id); }
                return Err(error);
            }
        },
        Ok(output) => {
            if let Ok(mut registry) = previews().lock() { registry.remove(&id); }
            return Err(failed(format!(
                "HyperFrames preview could not start: {}",
                tail(if output.stderr.trim().is_empty() { &output.stdout } else { &output.stderr }, 2400)
            )));
        }
        Err(error) => {
            if let Ok(mut registry) = previews().lock() { registry.remove(&id); }
            return Err(error);
        }
    };
    if cli.get("ok").and_then(Value::as_bool) == Some(false) {
        if let Ok(mut registry) = previews().lock() { registry.remove(&id); }
        return Err(failed(format!("HyperFrames preview start was refused: {}", tail(&cli.to_string(), 2000))));
    }
    let result = cli.get("result").unwrap_or(&cli);
    let state = result.get("state").and_then(Value::as_str).unwrap_or("");
    let actual_port = result.get("port").and_then(Value::as_u64)
        .filter(|port| (1..=65535).contains(port)).unwrap_or(requested_port) as u16;
    let (studio_url, server_url) = preview_urls(&cli);
    let owned_by_mcp = state.eq_ignore_ascii_case("started");
    if let Ok(mut registry) = previews().lock() {
        if let Some(session) = registry.get_mut(&id) {
            session.port = actual_port;
            session.phase = "running".into();
            session.owned_by_mcp = owned_by_mcp;
            session.studio_url = studio_url.clone();
            session.server_url = server_url.clone();
            session.cli_result = Some(cli.clone());
        }
    }
    Ok(json!({
        "ok":true,
        "sessionId":id,
        "phase":"running",
        "project":root.to_string_lossy(),
        "workspace":workspace.to_string_lossy(),
        "port":actual_port,
        "studioUrl":studio_url,
        "serverUrl":server_url,
        "browserOpened":result.get("browserOpened"),
        "ownedByMcp":owned_by_mcp,
        "hotReload":true,
        "cli":cli,
        "next":"Use hyperframes_preview_status to read the session and hyperframes_preview_stop to stop it."
    }))
}

pub(super) fn preview_status(args: Value) -> Result<Value, ApiError> {
    let session = preview_session(&args)?;
    let command = cli_args(&["preview", "--status", "--json"]);
    let output = run_cli_report(&command, &session.workspace, 30)?;
    if !output.success {
        if let Ok(mut registry) = previews().lock() {
            if let Some(current) = registry.get_mut(&session.id) { current.phase = "stopped".into(); }
        }
        return Ok(json!({
            "ok":false,"sessionId":session.id,"phase":"stopped",
            "ownedByMcp":session.owned_by_mcp,
            "diagnostic":tail(if output.stderr.trim().is_empty() { &output.stdout } else { &output.stderr }, 1800)
        }));
    }
    let cli = parse_json_output(&output.stdout, "preview status")?;
    let result = cli.get("result").unwrap_or(&cli);
    let state = result.get("state").and_then(Value::as_str).unwrap_or("");
    let is_running = cli.get("ok").and_then(Value::as_bool).unwrap_or(true)
        && !matches!(state.to_ascii_lowercase().as_str(), "stopped" | "not-running" | "missing");
    let (studio_url, server_url) = preview_urls(&cli);
    if let Ok(mut registry) = previews().lock() {
        if let Some(current) = registry.get_mut(&session.id) {
            current.phase = if is_running { "running" } else { "stopped" }.into();
            if studio_url.is_some() { current.studio_url = studio_url.clone(); }
            if server_url.is_some() { current.server_url = server_url.clone(); }
            current.cli_result = Some(cli.clone());
        }
    }
    Ok(json!({
        "ok":is_running,
        "sessionId":session.id,
        "phase":if is_running { "running" } else { "stopped" },
        "project":session.path.to_string_lossy(),
        "port":session.port,
        "studioUrl":studio_url.or(session.studio_url),
        "serverUrl":server_url.or(session.server_url),
        "ownedByMcp":session.owned_by_mcp,
        "elapsedSeconds":session.started.elapsed().as_secs_f64(),
        "cli":cli
    }))
}

pub(super) fn preview_stop(args: Value) -> Result<Value, ApiError> {
    let session = preview_session(&args)?;
    let command = cli_args(&["preview", "--stop", "--json"]);
    let output = run_cli_report(&command, &session.workspace, 30)?;
    let cli_result = if output.stdout.trim().is_empty() {
        Ok(json!({"ok":output.success,"stderr":tail(&output.stderr,1800)}))
    } else {
        parse_json_output(&output.stdout, "preview stop")
    };
    if let Ok(mut registry) = previews().lock() { registry.remove(&session.id); }
    let cli = cli_result?;
    Ok(json!({
        "ok":output.success && cli.get("ok").and_then(Value::as_bool).unwrap_or(true),
        "sessionId":session.id,
        "phase":"stopped",
        "project":session.path.to_string_lossy(),
        "ownedByMcp":session.owned_by_mcp,
        "cli":cli
    }))
}

/// Only previews created by this MCP process are stopped automatically.
/// A session merely attached to an existing CLI preview remains user-owned.
pub(super) fn preview_shutdown() {
    let sessions = match previews().lock() {
        Ok(registry) => registry.values().filter(|session| session.owned_by_mcp && session.phase == "running")
            .cloned().collect::<Vec<_>>(),
        Err(_) => return,
    };
    for session in sessions {
        let _ = run_cli_report(&cli_args(&["preview", "--stop", "--json"]), &session.workspace, 30);
        if let Ok(mut registry) = previews().lock() { registry.remove(&session.id); }
    }
}

pub(super) fn import(args: Value, backend: &mut dyn Backend) -> Result<Value,ApiError> {
    let (_,control) = job(&args)?;
    let (output,logs) = {
        let mut state = control.state.lock().map_err(|_|failed("Render job state unavailable"))?;
        if state.phase != "ready" || control.cancelled() { return Err(refused("Render job is not ready for import")); }
        let output = state.output.clone().ok_or_else(||failed("Render job has no output"))?;
        state.phase = "importing".into();
        state.progress = Some(json!({"stage":"importing","percent":100}));
        (output,state.logs.clone())
    };
    let mut original = control.args.clone();
    // The caller must explicitly authorize the current project revision. No
    // render is automatically inserted by the background worker.
    original["expectedRevision"] = args["expectedRevision"].clone();
    let result = import_render(original,backend,Some((output,CliOutput { stdout:String::new(),stderr:logs,success:true,exit_code:Some(0) })));
    if let Ok(mut state) = control.state.lock() {
        let phase = if result.is_ok() { "imported" } else { "ready" };
        state.phase = phase.into();
        state.progress = Some(json!({"stage":phase,"percent":100}));
        state.error = result.as_ref().err().map(|e|e.message.clone());
    }
    result
}

/// Filesystem lock also excludes synchronous renders and other MCP processes.
/// A crash leaves the lock for explicit operator inspection, never auto-stealing it.
pub(super) struct WorkspaceLock(PathBuf);
impl WorkspaceLock {
    pub(super) fn acquire(workspace: &Path) -> Result<Self,ApiError> {
        let path = workspace.join(".scene-builder-render.lock");
        let mut file = OpenOptions::new().write(true).create_new(true).open(&path)
            .map_err(|e|refused(format!("Workspace render lock unavailable (another render, or a lock left by a stopped process): {e}")))?;
        use std::io::Write;
        if let Err(error) = writeln!(file,"pid={}",std::process::id()) {
            let _ = fs::remove_file(&path); return Err(failed(error.to_string()));
        }
        Ok(Self(path))
    }
}
impl Drop for WorkspaceLock { fn drop(&mut self) { let _ = fs::remove_file(&self.0); } }

/// Cancel and reap capture/encoding before the MCP backend is torn down.
pub(super) fn shutdown() {
    let controls = match jobs().lock() { Ok(jobs) => jobs.values().cloned().collect::<Vec<_>>(), Err(_) => return };
    for control in &controls { control.cancel.store(true,Ordering::SeqCst); }
    for control in controls {
        if let Ok(mut handle) = control.worker.lock() {
            if let Some(handle) = handle.take() { let _ = handle.join(); }
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn workspace_lock_excludes_parallel_renders_and_releases_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let first = WorkspaceLock::acquire(dir.path()).unwrap();
        assert!(WorkspaceLock::acquire(dir.path()).is_err());
        drop(first);
        assert!(WorkspaceLock::acquire(dir.path()).is_ok());
    }
}
