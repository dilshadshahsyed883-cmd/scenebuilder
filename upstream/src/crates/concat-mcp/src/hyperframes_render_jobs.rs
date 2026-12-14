// SPDX-License-Identifier: AGPL-3.0-or-later
//! Background capture/encoding only. Import remains on the calling MCP backend.
use super::*;
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin};
use std::sync::{mpsc, Arc, Mutex, OnceLock, atomic::AtomicBool};
use sha2::{Digest, Sha256};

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
            if let Some(output) = &state.output {
                match fs::remove_file(output) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => return Err(failed(format!("Could not remove cancelled render {}: {error}",output.display()))),
                }
            }
            state.output = None;
            state.phase = "cancelled".into();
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
    verified_at: Instant,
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

#[derive(Clone)]
struct PreviewDetails {
    cli: Value,
    port: u16,
    studio_url: Option<String>,
    server_url: String,
}

const PREVIEW_PORT_ATTEMPTS: usize = 12;
const PREVIEW_PORT_SCAN_WINDOW: u16 = 64;
const PREVIEW_STATUS_RECHECK_INTERVAL: Duration = Duration::from_secs(5);

fn preview_url_port(url: &str) -> Option<u16> {
    let (_, remainder) = url.split_once("://")?;
    let authority = remainder.split(|character| matches!(character, '/' | '?' | '#'))
        .next()?.rsplit('@').next()?;
    authority.rsplit_once(':')?.1.parse::<u16>().ok()
}

fn preview_server_details(cli: &Value, fallback_port: Option<u16>) -> Result<PreviewDetails, ApiError> {
    let result = cli.get("result").unwrap_or(cli);
    let reported_port = result.get("port").and_then(Value::as_u64)
        .and_then(|port| u16::try_from(port).ok())
        .filter(|port| (1024..=65535).contains(port));
    let (studio_url, server_url) = preview_urls(cli);
    let url_port = server_url.as_deref().and_then(preview_url_port);
    let port = match (reported_port, url_port, fallback_port) {
        (Some(reported), Some(from_url), _) if reported != from_url => {
            return Err(failed(format!(
                "HyperFrames preview reported conflicting port values ({reported} and {from_url}); refusing to capture another project's server"
            )));
        }
        (Some(reported), _, _) => reported,
        (None, Some(from_url), _) => from_url,
        (None, None, Some(fallback)) => fallback,
        (None, None, None) => {
            return Err(failed("HyperFrames reports a running preview but did not provide its actual port or server URL"));
        }
    };
    if !(1024..=65535).contains(&port) {
        return Err(failed("HyperFrames preview returned a port outside the supported local range"));
    }
    let server_url = match server_url {
        Some(url) if preview_url_port(&url) == Some(port) => url,
        _ => format!("http://127.0.0.1:{port}"),
    };
    Ok(PreviewDetails {
        cli: cli.clone(),
        port,
        studio_url,
        server_url,
    })
}

fn preview_port_reserved(
    registry: &HashMap<String, PreviewSession>,
    port: u16,
    except_id: Option<&str>,
) -> bool {
    registry.iter().any(|(id, session)| {
        Some(id.as_str()) != except_id
            && session.port == port
            && matches!(session.phase.as_str(), "starting" | "running")
    })
}

fn select_available_preview_port<F>(
    preferred_port: u16,
    registry: &HashMap<String, PreviewSession>,
    excluded: &HashSet<u16>,
    mut is_available: F,
) -> Option<u16>
where
    F: FnMut(u16) -> bool,
{
    for offset in 0..PREVIEW_PORT_SCAN_WINDOW {
        let Some(port) = preferred_port.checked_add(offset) else { break; };
        if !excluded.contains(&port)
            && !preview_port_reserved(registry, port, None)
            && is_available(port)
        {
            return Some(port);
        }
    }
    for port in 3002..=3100 {
        if !excluded.contains(&port)
            && !preview_port_reserved(registry, port, None)
            && is_available(port)
        {
            return Some(port);
        }
    }
    None
}

fn allocate_preview_port(
    preferred_port: u16,
    registry: &HashMap<String, PreviewSession>,
    excluded: &HashSet<u16>,
) -> Result<u16, ApiError> {
    if let Some(port) = select_available_preview_port(
        preferred_port,
        registry,
        excluded,
        |port| std::net::TcpListener::bind(("127.0.0.1", port)).is_ok(),
    ) {
        return Ok(port);
    }

    // Fall back to an OS-assigned ephemeral port only after the preferred
    // range has been checked. The registry reservation below prevents two
    // Scene Builder sessions from choosing the same port concurrently.
    for _ in 0..8 {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0))
            .map_err(|error| failed(format!("Could not allocate a local HyperFrames preview port: {error}")))?;
        let port = listener.local_addr()
            .map_err(|error| failed(format!("Could not inspect the allocated HyperFrames preview port: {error}")))?
            .port();
        drop(listener);
        if !excluded.contains(&port) && !preview_port_reserved(registry, port, None) {
            return Ok(port);
        }
    }
    Err(refused("No available project-owned HyperFrames preview port could be allocated"))
}

fn reserve_preview_session(
    root: &Path,
    workspace: &Path,
    preferred_port: u16,
    excluded: &HashSet<u16>,
) -> Result<PreviewSession, ApiError> {
    let id = format!("hfp-{}", unique_token());
    let mut registry = previews().lock()
        .map_err(|_| failed("HyperFrames preview registry unavailable"))?;
    registry.retain(|_, item| matches!(item.phase.as_str(), "starting" | "running"));
    if registry.values().any(|item| item.path == root
        && matches!(item.phase.as_str(), "starting" | "running"))
    {
        return Err(refused("A HyperFrames preview for this project is already starting or running; reuse its session instead of starting another"));
    }
    if registry.len() >= 16 {
        return Err(refused("HyperFrames preview session limit reached"));
    }
    let port = allocate_preview_port(preferred_port, &registry, excluded)?;
    let session = PreviewSession {
        id: id.clone(),
        path: root.to_path_buf(),
        workspace: workspace.to_path_buf(),
        port,
        started: Instant::now(),
        verified_at: Instant::now(),
        phase: "starting".into(),
        owned_by_mcp: false,
        studio_url: None,
        server_url: None,
        cli_result: None,
    };
    registry.insert(id, session.clone());
    Ok(session)
}

fn remove_preview_session(id: &str) {
    if let Ok(mut registry) = previews().lock() {
        registry.remove(id);
    }
}

fn preview_port_conflict(diagnostic: &str) -> bool {
    let lower = diagnostic.to_ascii_lowercase();
    [
        "preview-port-unavailable",
        "already in use",
        "address already in use",
        "eaddrinuse",
        "port is occupied",
        "port conflict",
    ].iter().any(|needle| lower.contains(needle))
}

fn preview_reported_workspace_matches(
    cli: &Value,
    root: &Path,
    workspace: &Path,
) -> Option<bool> {
    let result = cli.get("result").unwrap_or(cli);
    let mut reported_any = false;
    for key in ["workspace", "workspacePath", "project", "projectPath", "projectRoot", "projectDirectory", "directory", "workingDirectory", "root", "cwd"] {
        let Some(value) = result.get(key).and_then(Value::as_str) else { continue; };
        let candidate = Path::new(value);
        if !candidate.is_absolute() { continue; }
        reported_any = true;
        let candidate = candidate.canonicalize().unwrap_or_else(|_| candidate.to_path_buf());
        if candidate == root || candidate == workspace {
            return Some(true);
        }
    }
    reported_any.then_some(false)
}

fn inspect_existing_preview(
    root: &Path,
    workspace: &Path,
    fallback_port: Option<u16>,
    require_project_identity: bool,
) -> Result<Option<PreviewDetails>, ApiError> {
    let output = run_cli_report(&cli_args(&["preview", "--status", "--json"]), workspace, 15)?;
    if !output.success {
        let diagnostic = tail(
            if output.stderr.trim().is_empty() { &output.stdout } else { &output.stderr },
            1800,
        );
        if let Ok(cli) = parse_json_output(&output.stdout, "preview status") {
            if !preview_is_running(&cli) {
                return Ok(None);
            }
            match preview_reported_workspace_matches(&cli, root, workspace) {
                Some(false) => return Ok(None),
                None if require_project_identity => return Ok(None),
                _ => {}
            }
            return preview_server_details(&cli, fallback_port).map(Some);
        }
        if preview_not_running_diagnostic(&diagnostic) {
            return Ok(None);
        }
        return Err(failed(format!("Could not verify the existing HyperFrames preview: {diagnostic}")));
    }
    let cli = parse_json_output(&output.stdout, "preview status")?;
    if !preview_is_running(&cli) {
        return Ok(None);
    }
    match preview_reported_workspace_matches(&cli, root, workspace) {
        Some(false) => Ok(None),
        None if require_project_identity => Ok(None),
        _ => preview_server_details(&cli, fallback_port).map(Some),
    }
}

fn reuse_preview_session(
    root: &Path,
    workspace: &Path,
) -> Result<Option<PreviewSession>, ApiError> {
    let existing = previews().lock()
        .map_err(|_| failed("HyperFrames preview registry unavailable"))?
        .values()
        .find(|session| session.path == root && session.workspace == workspace
            && matches!(session.phase.as_str(), "starting" | "running"))
        .cloned();

    if let Some(existing) = existing {
        if existing.phase == "starting" {
            return Err(refused("The HyperFrames preview for this project is still starting; retry the preview request shortly"));
        }
        // Native monitor frames call this path repeatedly. Trust the verified
        // project/session lease briefly rather than spawning a CLI status
        // process for every captured frame.
        if existing.verified_at.elapsed() < PREVIEW_STATUS_RECHECK_INTERVAL {
            return Ok(Some(existing));
        }
        match inspect_existing_preview(root, workspace, Some(existing.port), false)? {
            Some(details) => {
                let mut registry = previews().lock()
                    .map_err(|_| failed("HyperFrames preview registry unavailable"))?;
                if preview_port_reserved(&registry, details.port, Some(existing.id.as_str())) {
                    return Err(refused(format!(
                        "HyperFrames preview port {} is already assigned to another managed project; refusing cross-project reuse",
                        details.port
                    )));
                }
                let current = registry.get_mut(&existing.id)
                    .ok_or_else(|| failed("HyperFrames preview session disappeared during status verification"))?;
                current.port = details.port;
                current.phase = "running".into();
                current.verified_at = Instant::now();
                current.studio_url = details.studio_url;
                current.server_url = Some(details.server_url);
                current.cli_result = Some(details.cli);
                return Ok(Some(current.clone()));
            }
            None => {
                remove_preview_session(&existing.id);
                stop_capture(root)?;
                return Ok(None);
            }
        }
    }

    // A preview started before this MCP connection is reusable only when the
    // CLI verifies it from this exact project workspace. It remains user-owned.
    let Some(details) = inspect_existing_preview(root, workspace, None, true)? else {
        return Ok(None);
    };
    let mut registry = previews().lock()
        .map_err(|_| failed("HyperFrames preview registry unavailable"))?;
    if let Some(existing) = registry.values().find(|session| session.path == root
        && matches!(session.phase.as_str(), "starting" | "running"))
    {
        if existing.phase == "starting" {
            return Err(refused("The HyperFrames preview for this project is still starting; retry shortly"));
        }
        return Ok(Some(existing.clone()));
    }
    if preview_port_reserved(&registry, details.port, None) {
        return Err(refused(format!(
            "The existing HyperFrames preview reports port {}, which is already owned by another managed project; refusing cross-project reuse",
            details.port
        )));
    }
    registry.retain(|_, item| matches!(item.phase.as_str(), "starting" | "running"));
    if registry.len() >= 16 {
        return Err(refused("HyperFrames preview session limit reached"));
    }
    let session = PreviewSession {
        id: format!("hfp-{}", unique_token()),
        path: root.to_path_buf(),
        workspace: workspace.to_path_buf(),
        port: details.port,
        started: Instant::now(),
        verified_at: Instant::now(),
        phase: "running".into(),
        owned_by_mcp: false,
        studio_url: details.studio_url,
        server_url: Some(details.server_url),
        cli_result: Some(details.cli),
    };
    registry.insert(session.id.clone(), session.clone());
    Ok(Some(session))
}

fn start_preview_server(
    root: &Path,
    workspace: &Path,
    preferred_port: u16,
    open: bool,
) -> Result<PreviewSession, ApiError> {
    let index = checked_workspace_file("index.html", workspace)?;
    if !index.is_file() {
        return Err(refused("HyperFrames index.html is unavailable for live preview"));
    }
    if let Some(existing) = reuse_preview_session(root, workspace)? {
        return Ok(existing);
    }

    let mut excluded_ports = HashSet::new();
    let mut conflicts = Vec::new();
    for _ in 0..PREVIEW_PORT_ATTEMPTS {
        let session = reserve_preview_session(root, workspace, preferred_port, &excluded_ports)?;
        let mut command = vec![
            "preview".to_owned(),
            "--background".to_owned(),
            "--port".to_owned(),
            session.port.to_string(),
            "--json".to_owned(),
        ];
        command.push(if open { "--open" } else { "--no-open" }.to_owned());

        let output = match run_cli_report(&command, workspace, 120) {
            Ok(output) if output.success => output,
            Ok(output) => {
                let diagnostic = tail(
                    if output.stderr.trim().is_empty() { &output.stdout } else { &output.stderr },
                    2400,
                );
                remove_preview_session(&session.id);
                if preview_port_conflict(&diagnostic) {
                    excluded_ports.insert(session.port);
                    conflicts.push(diagnostic);
                    continue;
                }
                return Err(failed(format!("HyperFrames preview could not start: {diagnostic}")));
            }
            Err(error) => {
                remove_preview_session(&session.id);
                if preview_port_conflict(&error.message) {
                    excluded_ports.insert(session.port);
                    conflicts.push(error.message);
                    continue;
                }
                return Err(error);
            }
        };

        let cli = match parse_json_output(&output.stdout, "preview start") {
            Ok(value) => value,
            Err(error) => {
                remove_preview_session(&session.id);
                return Err(error);
            }
        };
        if cli.get("ok").and_then(Value::as_bool) == Some(false) {
            let diagnostic = tail(&cli.to_string(), 2000);
            remove_preview_session(&session.id);
            if preview_port_conflict(&diagnostic) {
                excluded_ports.insert(session.port);
                conflicts.push(diagnostic);
                continue;
            }
            return Err(failed(format!("HyperFrames preview start was refused: {diagnostic}")));
        }

        let result = cli.get("result").unwrap_or(&cli);
        let owned_by_mcp = result.get("state").and_then(Value::as_str)
            .is_some_and(|state| state.eq_ignore_ascii_case("started"));
        let details = match preview_server_details(&cli, Some(session.port)) {
            Ok(details) => details,
            Err(error) => {
                if owned_by_mcp {
                    let _ = stop_preview_server(&session);
                }
                remove_preview_session(&session.id);
                return Err(error);
            }
        };

        let mut registry = previews().lock()
            .map_err(|_| failed("HyperFrames preview registry unavailable"))?;
        if preview_port_reserved(&registry, details.port, Some(session.id.as_str())) {
            registry.remove(&session.id);
            return Err(refused(format!(
                "HyperFrames selected port {} that is already assigned to another managed project; refusing cross-project capture",
                details.port
            )));
        }
        let current = registry.get_mut(&session.id)
            .ok_or_else(|| failed("HyperFrames preview session disappeared while starting"))?;
        current.port = details.port;
        current.phase = "running".into();
        current.verified_at = Instant::now();
        current.owned_by_mcp = owned_by_mcp;
        current.studio_url = details.studio_url;
        current.server_url = Some(details.server_url);
        current.cli_result = Some(details.cli);
        return Ok(current.clone());
    }

    let detail = conflicts.last().map(|message| tail(message, 1200))
        .unwrap_or_else(|| "No free local port was found in the preferred preview range".to_owned());
    Err(refused(format!(
        "Could not allocate a conflict-free HyperFrames preview port after {PREVIEW_PORT_ATTEMPTS} attempts. {detail}"
    )))
}

const PREVIEW_WRAPPER_HTML: &str = include_str!("../../../../../tools/hyperframes/scene-builder-preview.html");
const PREVIEW_CAPTURE_SCRIPT: &str = include_str!("../../../../../tools/hyperframes/preview_capture.mjs");

struct CaptureResponse {
    header: Value,
    png: Option<Vec<u8>>,
}

const FRAME_TRANSFER_PROTOCOL_VERSION: u64 = 2;
const MAX_PREVIEW_PNG_BYTES: usize = 64 * 1024 * 1024;

const MAX_PREVIEW_FRAME_CACHE_ENTRIES: usize = 8;
const MAX_PREVIEW_FRAME_CACHE_BYTES: usize = 32 * 1024 * 1024;

struct CachedPreviewFrame {
    composition_id: String,
    frame_index: u64,
    frame_rate_bits: u64,
    width: u32,
    height: u32,
    transform: Value,
    png: Vec<u8>,
}

struct CaptureSession {
    child: Child,
    server_url: String,
    stdin: ChildStdin,
    responses: mpsc::Receiver<CaptureResponse>,
    reader: Option<thread::JoinHandle<()>>,
    next_id: u64,
    /// Small LRU of exact, validated browser frames across active compositions.
    frame_cache: VecDeque<CachedPreviewFrame>,
    frame_cache_bytes: usize,
    /// Isolated browser profile and helper files, removed when capture stops.
    helper_dir: PathBuf,
    /// Last project-local source revision successfully loaded in the page.
    last_workspace_revision: u64,
}

/// Cheap, deterministic workspace revision for invalidating a live browser
/// capture when any project-local source or dependency changes. It hashes
/// paths, sizes and modification times without reading large media assets.
fn workspace_revision(workspace: &Path) -> Result<u64, ApiError> {
    let mut pending = vec![workspace.to_path_buf()];
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    while let Some(directory) = pending.pop() {
        let mut entries = fs::read_dir(&directory)
            .map_err(|error| failed(format!("Could not inspect HyperFrames preview dependencies: {error}")))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| failed(format!("Could not read HyperFrames preview dependency entry: {error}")))?;
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let name = entry.file_name();
            let folded = name.to_string_lossy().to_ascii_lowercase();
            let file_type = entry.file_type()
                .map_err(|error| failed(format!("Could not inspect HyperFrames preview dependency: {error}")))?;
            if matches!(folded.as_str(), "node_modules" | ".git" | ".cache" | "cache"
                | "renders" | "render" | "tmp" | "temp")
                && (file_type.is_dir() || file_type.is_symlink())
            {
                continue;
            }
            if file_type.is_symlink() {
                return Err(refused(format!(
                    "Refusing to follow a symbolic link in the HyperFrames preview workspace: {}",
                    entry.path().display()
                )));
            }
            if file_type.is_dir() {
                pending.push(entry.path());
            } else if file_type.is_file() {
                let metadata = entry.metadata()
                    .map_err(|error| failed(format!("Could not read HyperFrames preview dependency metadata: {error}")))?;
                let entry_path = entry.path();
                let relative = entry_path.strip_prefix(workspace)
                    .map_err(|_| refused("HyperFrames preview dependency escaped its workspace"))?;
                relative.to_string_lossy().hash(&mut hasher);
                metadata.len().hash(&mut hasher);
                let modified = metadata.modified().ok()
                    .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                    .map(|time| time.as_nanos())
                    .unwrap_or_default();
                modified.hash(&mut hasher);
            }
        }
    }
    Ok(hasher.finish())
}

/// Revision of the project-local HyperFrames sources, for the monitor's
/// paused-preview watcher. The caller never receives workspace file paths.
pub(super) fn preview_revision(project_root: &str) -> Result<u64, ApiError> {
    let root = canonical_project(project_root)?;
    let workspace = root.join(WORKSPACE_NAME);
    let metadata = fs::symlink_metadata(&workspace)
        .map_err(|_| refused("HyperFrames workspace is unavailable for live preview"))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(refused("HyperFrames workspace must be a regular directory"));
    }
    workspace_revision(&workspace)
}

/// Reloads the already-isolated browser page when project-local sources change.
/// A failed reload drops the capture session; the next preview starts cleanly.
pub(super) fn preview_invalidate(project_root: &str) {
    let Ok(root) = canonical_project(project_root) else { return; };
    let workspace = root.join(WORKSPACE_NAME);
    if reload_capture_if_changed(&root, &workspace).is_err() {
        let _ = stop_capture(&root);
    }
}

/// Reloads only when the workspace revision differs from the revision the
/// persistent page last acknowledged. Used both by the GUI watcher and by
/// direct Live MCP frame requests, which may have no active monitor watcher.
fn reload_capture_if_changed(root: &Path, workspace: &Path) -> Result<(), ApiError> {
    let current_revision = workspace_revision(workspace)?;
    let key = root.to_string_lossy().into_owned();
    let Some(session) = captures().lock()
        .map_err(|_| failed("HyperFrames capture registry unavailable"))?
        .get(&key).cloned()
    else {
        return Ok(());
    };
    let mut capture = session.lock()
        .map_err(|_| failed("HyperFrames capture session unavailable"))?;
    if capture.last_workspace_revision == current_revision {
        return Ok(());
    }
    if capture.child.try_wait()
        .map_err(|error| failed(format!("Could not inspect HyperFrames browser: {error}")))?
        .is_some()
    {
        return Err(failed("HyperFrames preview browser has exited"));
    }
    let id = capture.next_id;
    capture.next_id = capture.next_id.saturating_add(1);
    writeln!(capture.stdin, "{}", json!({"cmd":"reload","id":id}))
        .map_err(|error| failed(format!("Could not request HyperFrames preview reload: {error}")))?;
    capture.stdin.flush()
        .map_err(|error| failed(format!("Could not flush HyperFrames preview reload: {error}")))?;
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(failed("HyperFrames preview browser did not reload edited sources within 15 seconds"));
        }
        let response = capture.responses.recv_timeout(remaining)
            .map_err(|error| failed(format!("Could not complete HyperFrames preview reload: {error}")))?;
        let header = response.header;
        if header.get("id").and_then(Value::as_u64) != Some(id) {
            continue;
        }
        if header.get("ok").and_then(Value::as_bool) != Some(true)
            || header.get("reloaded").and_then(Value::as_bool) != Some(true)
        {
            return Err(failed(header.get("error").and_then(Value::as_str)
                .unwrap_or("HyperFrames preview browser rejected source reload")));
        }
        capture.frame_cache.clear();
        capture.frame_cache_bytes = 0;
        capture.last_workspace_revision = current_revision;
        return Ok(());
    }
}

fn captures() -> &'static Mutex<HashMap<String, Arc<Mutex<CaptureSession>>>> {
    static CAPTURES: OnceLock<Mutex<HashMap<String, Arc<Mutex<CaptureSession>>>>> = OnceLock::new();
    CAPTURES.get_or_init(|| Mutex::new(HashMap::new()))
}

fn preview_browser_path() -> Result<PathBuf, ApiError> {
    for key in ["SCENEBUILDER_BROWSER", "CHROME_PATH", "EDGE_PATH"] {
        if let Some(value) = env::var_os(key) {
            let path = PathBuf::from(value);
            if path.is_file() { return Ok(path); }
        }
    }
    #[cfg(target_os = "windows")]
    {
        for key in ["PROGRAMFILES", "PROGRAMFILES(X86)", "LOCALAPPDATA"] {
            if let Some(root) = env::var_os(key) {
                let root = PathBuf::from(root);
                for candidate in [
                    root.join("Google/Chrome/Application/chrome.exe"),
                    root.join("Microsoft/Edge/Application/msedge.exe"),
                    root.join("BraveSoftware/Brave-Browser/Application/brave.exe"),
                ] {
                    if candidate.is_file() { return Ok(candidate); }
                }
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        for candidate in [
            PathBuf::from("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"),
            PathBuf::from("/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge"),
        ] {
            if candidate.is_file() { return Ok(candidate); }
        }
    }
    #[cfg(target_os = "linux")]
    {
        if let Some(path) = env::var_os("PATH") {
            for directory in env::split_paths(&path) {
                for name in ["google-chrome", "chromium", "chromium-browser", "microsoft-edge", "brave-browser"] {
                    let candidate = directory.join(name);
                    if candidate.is_file() { return Ok(candidate); }
                }
            }
        }
    }
    Err(failed("Chrome or Edge is required for the live HyperFrames monitor. Set SCENEBUILDER_BROWSER to its executable path."))
}

fn hyperframes_entrypoint() -> Result<PathBuf, ApiError> {
    if let Some(value) = env::var_os("SCENEBUILDER_HYPERFRAMES_ENTRYPOINT") {
        let path = PathBuf::from(value);
        if path.is_file() { return Ok(path); }
    }
    let cli = resolve_cli()?;
    if let Some(path) = cli.prefix.iter().map(PathBuf::from).find(|path| {
        path.is_file() && matches!(
            path.extension().and_then(|value| value.to_str()).unwrap_or("").to_ascii_lowercase().as_str(),
            "mjs" | "js" | "cjs"
        )
    }) {
        return Ok(path);
    }
    Err(failed("Could not locate the HyperFrames CLI JavaScript entrypoint needed to load its puppeteer-core dependency."))
}

fn ensure_preview_server(root: &Path, workspace: &Path) -> Result<PreviewSession, ApiError> {
    start_preview_server(root, workspace, 3002, false)
}

fn encode_preview_path_segment(value: &str) -> String {
    value.bytes().map(|byte| {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            (byte as char).to_string()
        } else {
            format!("%{byte:02X}")
        }
    }).collect()
}

fn ensure_capture_session(
    root: &Path,
    workspace: &Path,
    server_url: &str,
) -> Result<Arc<Mutex<CaptureSession>>, ApiError> {
    let key = root.to_string_lossy().into_owned();
    let existing = {
        let registry = captures().lock()
            .map_err(|_| failed("HyperFrames capture registry unavailable"))?;
        registry.get(&key).cloned()
    };
    if let Some(existing) = existing {
        let mut capture = existing.lock().map_err(|_| failed("HyperFrames capture session unavailable"))?;
        let same_server = capture.server_url == server_url;
        let browser_alive = capture.child.try_wait()
            .map_err(|error| failed(error.to_string()))?.is_none();
        if same_server && browser_alive {
            return Ok(existing.clone());
        }
        drop(capture);
        // Recreate the browser if the owned server moved to a new port or the
        // capture process exited. Never keep capturing from a stale URL.
        stop_capture(root)?;
    }

    let source_revision = workspace_revision(workspace)?;
    resolve_cli()?;
    let entrypoint = hyperframes_entrypoint()?;
    let browser = preview_browser_path()?;
    let node = node_executable()?;
    let helper_dir = env::temp_dir().join("SceneBuilderHyperFramesPreview").join(unique_token());
    fs::create_dir_all(&helper_dir).map_err(|error| failed(format!("Could not create preview helper folder: {error}")))?;
    let profile_dir = helper_dir.join("profile");
    fs::create_dir_all(&profile_dir)
        .map_err(|error| failed(format!("Could not create isolated preview browser profile: {error}")))?;
    let helper = helper_dir.join("preview_capture.mjs");
    fs::write(&helper, PREVIEW_CAPTURE_SCRIPT)
        .map_err(|error| failed(format!("Could not write preview capture helper: {error}")))?;
    let wrapper = workspace.join("scene-builder-preview.html");
    if !wrapper.exists() || fs::read_to_string(&wrapper).ok().as_deref() != Some(PREVIEW_WRAPPER_HTML) {
        write_atomic(&wrapper, PREVIEW_WRAPPER_HTML)?;
    }
    let project_id = workspace.file_name().and_then(|name| name.to_str())
        .ok_or_else(|| refused("HyperFrames workspace folder name is not a valid project ID"))?;
    let preview_url = format!(
        "{}/api/projects/{}/preview/scene-builder-preview.html",
        server_url.trim_end_matches('/'),
        encode_preview_path_segment(project_id),
    );
    let mut command = background_command(node);
    command.arg(&helper)
        .env("HYPERFRAMES_ENTRYPOINT", entrypoint)
        .env("HYPERFRAMES_BROWSER_PATH", browser)
        .env("HYPERFRAMES_PREVIEW_URL", preview_url)
        .env("HYPERFRAMES_USER_DATA_DIR", &profile_dir)
        .env("HYPERFRAMES_MAX_PAGES", "4")
        .env("PRODUCER_BROWSER_GPU_MODE", "hardware")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(unix)]
    { use std::os::unix::process::CommandExt; command.process_group(0); }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            let _ = fs::remove_dir_all(&helper_dir);
            return Err(failed(format!("Could not start HyperFrames monitor browser: {error}")));
        }
    };
    let stdin = match child.stdin.take() {
        Some(stdin) => stdin,
        None => {
            let _ = terminate_owned_process_tree(&mut child, "HyperFrames browser capture");
            let _ = fs::remove_dir_all(&helper_dir);
            return Err(failed("Preview capture stdin was not available"));
        }
    };
    let stdout = match child.stdout.take() {
        Some(stdout) => stdout,
        None => {
            let _ = terminate_owned_process_tree(&mut child, "HyperFrames browser capture");
            let _ = fs::remove_dir_all(&helper_dir);
            return Err(failed("Preview capture stdout was not available"));
        }
    };
    let (sender, responses) = mpsc::channel::<CaptureResponse>();
    let reader = thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            let Ok(header) = serde_json::from_str::<Value>(&line) else { break; };
            let png = if let Some(length) = header.get("pngBytes").and_then(Value::as_u64) {
                if length < 33 || length > MAX_PREVIEW_PNG_BYTES as u64 { break; }
                let mut png = vec![0u8; length as usize];
                if reader.read_exact(&mut png).is_err() { break; }
                let mut terminator = [0u8; 1];
                if reader.read_exact(&mut terminator).is_err() || terminator[0] != b'\n' { break; }
                Some(png)
            } else {
                None
            };
            if sender.send(CaptureResponse { header, png }).is_err() { break; }
        }
    });
    let ready = match responses.recv_timeout(Duration::from_secs(45)) {
        Ok(response) => response,
        Err(_) => {
            let _ = terminate_owned_process_tree(&mut child, "HyperFrames browser capture");
            let _ = fs::remove_dir_all(&helper_dir);
            return Err(failed("HyperFrames monitor browser did not become ready within 45 seconds"));
        }
    };
    let ready = ready.header;
    if ready.get("ready").and_then(Value::as_bool) != Some(true)
        || ready.get("protocolVersion").and_then(Value::as_u64) != Some(FRAME_TRANSFER_PROTOCOL_VERSION)
    {
        let _ = terminate_owned_process_tree(&mut child, "HyperFrames browser capture");
        let _ = fs::remove_dir_all(&helper_dir);
        return Err(failed(format!(
            "HyperFrames monitor browser did not negotiate frame protocol v{FRAME_TRANSFER_PROTOCOL_VERSION}: {}",
            tail(&ready.to_string(), 1800)
        )));
    }
    let session = Arc::new(Mutex::new(CaptureSession {
        child, server_url: server_url.to_owned(), stdin, responses, reader: Some(reader), next_id: 1,
        frame_cache: VecDeque::new(),
        frame_cache_bytes: 0,
        helper_dir,
        last_workspace_revision: source_revision,
    }));
    captures().lock().map_err(|_| failed("HyperFrames capture registry unavailable"))?
        .insert(key, session.clone());
    Ok(session)
}

fn capture_frame(
    session: &Arc<Mutex<CaptureSession>>,
    composition_id: &str,
    time: f64,
    frame_rate: f64,
    width: u32,
    height: u32,
    transform: &Value,
) -> Result<Vec<u8>, ApiError> {
    if width != 1920 || height != 1080 {
        return Err(invalid("HyperFrames monitor capture requires the fixed 1920x1080 browser viewport"));
    }
    if composition_id.is_empty() || composition_id.len() > 64
        || !composition_id.bytes().enumerate().all(|(index, byte)| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit()
                || (byte == b'-' && index > 0)
        })
        || !composition_id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
    {
        return Err(invalid("Invalid HyperFrames composition ID"));
    }
    if !frame_rate.is_finite() || !(1.0..=240.0).contains(&frame_rate) {
        return Err(invalid("HyperFrames monitor frame rate must be finite and within 1..240 fps"));
    }
    let frame_index = (time * frame_rate).round();
    if !frame_index.is_finite() || frame_index < 0.0 || frame_index > 9_007_199_254_740_991.0 {
        return Err(invalid("HyperFrames monitor time is outside the supported frame range"));
    }
    let frame_index = frame_index as u64;
    let capture_time = frame_index as f64 / frame_rate;
    let mut capture = session.lock().map_err(|_| failed("HyperFrames capture session unavailable"))?;
    let frame_rate_bits = frame_rate.to_bits();
    if let Some(index) = capture.frame_cache.iter().position(|cached| {
        cached.composition_id == composition_id
            && cached.frame_index == frame_index
            && cached.frame_rate_bits == frame_rate_bits
            && cached.width == width
            && cached.height == height
            && cached.transform == *transform
    }) {
        if let Some(cached) = capture.frame_cache.remove(index) {
            let png = cached.png.clone();
            capture.frame_cache.push_back(cached);
            return Ok(png);
        }
    }
    let id = capture.next_id;
    capture.next_id = capture.next_id.saturating_add(1);
    let request = json!({
        "cmd":"frame",
        "id":id,
        "compositionId":composition_id,
        "timeSeconds":capture_time,
        "frameIndex":frame_index,
        "frameRate":frame_rate,
        "width":width,
        "height":height,
        "transform":transform
    });
    writeln!(capture.stdin, "{request}").map_err(|error| failed(format!("Could not send preview seek: {error}")))?;
    capture.stdin.flush().map_err(|error| failed(format!("Could not flush preview seek: {error}")))?;
    // A composition switch or LRU page eviction can require a cold browser
    // navigation, iframe readiness and WebGL validation. The helper bounds
    // those stages to 65 seconds; leave a small transport/OS scheduling margin.
    let timeout = Duration::from_secs(75);
    let deadline = Instant::now() + timeout;
    let response = loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(failed("HyperFrames monitor frame capture timed out; the previous monitor frame was retained"));
        }
        let response = capture.responses.recv_timeout(remaining)
            .map_err(|error| failed(match error {
                mpsc::RecvTimeoutError::Timeout =>
                    "HyperFrames monitor frame capture timed out; the previous monitor frame was retained".to_owned(),
                mpsc::RecvTimeoutError::Disconnected =>
                    "HyperFrames monitor browser disconnected".to_owned(),
            }))?;
        if response.header.get("id").and_then(Value::as_u64) == Some(id) {
            break response;
        }
        // Discard every late response by request ID. Matching only composition
        // and time is insufficient because an older request may carry a
        // different transform for the same source frame.
    };
    let header = response.header;
    if header.get("ok").and_then(Value::as_bool) != Some(true) {
        return Err(failed(header.get("error").and_then(Value::as_str)
            .unwrap_or("HyperFrames frame capture failed")));
    }
    if header.get("protocolVersion").and_then(Value::as_u64) != Some(FRAME_TRANSFER_PROTOCOL_VERSION)
        || header.get("compositionId").and_then(Value::as_str) != Some(composition_id)
        || header.get("frameIndex").and_then(Value::as_u64) != Some(frame_index)
        || header.get("frameRate").and_then(Value::as_f64) != Some(frame_rate)
        || header.get("timeSeconds").and_then(Value::as_f64) != Some(capture_time)
        || header.get("width").and_then(Value::as_u64) != Some(1920)
        || header.get("height").and_then(Value::as_u64) != Some(1080)
        || header.get("format").and_then(Value::as_str) != Some("png")
        || header.get("bitDepth").and_then(Value::as_u64) != Some(8)
        || header.get("colorType").and_then(Value::as_u64) != Some(6)
        || header.get("alphaMode").and_then(Value::as_str) != Some("straight")
        || header.get("colorSpace").and_then(Value::as_str) != Some("srgb")
        || header.get("transferMode").and_then(Value::as_str) != Some("png-host-staging")
    {
        return Err(failed("HyperFrames monitor frame metadata violates the v2 RGBA8 alpha/color-space contract"));
    }
    let bytes = response.png.ok_or_else(|| failed("HyperFrames binary frame response contained no PNG payload"))?;
    let digest = format!("{:x}", Sha256::digest(&bytes));
    if header.get("pngBytes").and_then(Value::as_u64) != Some(bytes.len() as u64)
        || header.get("pngSha256").and_then(Value::as_str) != Some(digest.as_str())
        || bytes.len() < 33
        || bytes.len() > MAX_PREVIEW_PNG_BYTES
        || bytes.get(0..8) != Some(&b"\x89PNG\r\n\x1a\n"[..])
        || bytes.get(12..16) != Some(&b"IHDR"[..])
        || u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]) != 1920
        || u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]) != 1080
        || bytes[24] != 8
        || bytes[25] != 6
    {
        return Err(failed("HyperFrames binary PNG failed its bounded length, SHA-256 or RGBA8 header validation"));
    }
    if bytes.len() <= MAX_PREVIEW_FRAME_CACHE_BYTES {
        while capture.frame_cache.len() >= MAX_PREVIEW_FRAME_CACHE_ENTRIES
            || capture.frame_cache_bytes.saturating_add(bytes.len()) > MAX_PREVIEW_FRAME_CACHE_BYTES
        {
            let Some(evicted) = capture.frame_cache.pop_front() else { break; };
            capture.frame_cache_bytes = capture.frame_cache_bytes.saturating_sub(evicted.png.len());
        }
        capture.frame_cache_bytes = capture.frame_cache_bytes.saturating_add(bytes.len());
        capture.frame_cache.push_back(CachedPreviewFrame {
            composition_id: composition_id.to_owned(),
            frame_index,
            frame_rate_bits,
            width,
            height,
            transform: transform.clone(),
            png: bytes.clone(),
        });
    }
    Ok(bytes)
}

fn terminate_owned_process_tree(child: &mut Child, label: &str) -> Result<(), ApiError> {
    let pid = child.id();
    if child.try_wait().map_err(|e| failed(format!("Could not inspect owned {label} process {pid}: {e}")))?.is_some() { return Ok(()); }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let output = Command::new("taskkill").args(["/PID",&pid.to_string(),"/T","/F"])
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped())
            .creation_flags(0x0800_0000).output()
            .map_err(|e| failed(format!("Could not terminate owned {label} process tree (PID {pid}): {e}")))?;
        if !output.status.success() && child.try_wait().map_err(|e|failed(e.to_string()))?.is_none() {
            return Err(failed(format!("Could not terminate owned {label} process tree (PID {pid}): {}",tail(&String::from_utf8_lossy(&output.stderr),800))));
        }
    }
    #[cfg(unix)]
    {
        let group=format!("-{pid}");
        let _=Command::new("kill").args(["-TERM","--",&group]).status();
        let grace=Instant::now()+Duration::from_secs(2);
        while Instant::now()<grace {
            if child.try_wait().map_err(|e|failed(e.to_string()))?.is_some(){return Ok(());}
            thread::sleep(Duration::from_millis(25));
        }
        if child.try_wait().map_err(|e|failed(e.to_string()))?.is_none() {
            let output=Command::new("kill").args(["-KILL","--",&group]).output()
                .map_err(|e|failed(format!("Could not force-stop owned {label} process tree (PID {pid}): {e}")))?;
            if !output.status.success() && child.try_wait().map_err(|e|failed(e.to_string()))?.is_none(){
                return Err(failed(format!("Could not force-stop owned {label} process tree (PID {pid})")));
            }
        }
    }
    #[cfg(not(any(windows,unix)))]
    child.kill().map_err(|e|failed(format!("Could not stop owned {label} process {pid}: {e}")))?;
    let deadline=Instant::now()+Duration::from_secs(5);
    loop {
        if child.try_wait().map_err(|e|failed(format!("Could not verify owned {label} process {pid}: {e}")))?.is_some(){return Ok(());}
        if Instant::now()>=deadline{return Err(failed(format!("Owned {label} process tree (PID {pid}) did not exit after bounded termination")));}
        thread::sleep(Duration::from_millis(25));
    }
}

/// Stop only browser processes launched with this capture's unique user-data
/// directory. The Node helper may exit before Chrome's descendants; taskkill
/// on an already-exited helper PID cannot reach those orphaned processes.
#[cfg(windows)]
fn stop_profile_processes(profile_dir: &Path) -> Result<(), ApiError> {
    use std::os::windows::process::CommandExt;
    let profile = profile_dir.to_string_lossy().replace('\'', "''");
    let script = format!(
        "$profile = '{profile}'; Get-CimInstance Win32_Process | Where-Object {{ $_.CommandLine -and $_.CommandLine.ToLowerInvariant().Contains($profile.ToLowerInvariant()) }} | ForEach-Object {{ $_.ProcessId }}"
    );
    let output = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", &script])
        .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped())
        .creation_flags(0x0800_0000).output()
        .map_err(|e| failed(format!("Could not inspect HyperFrames isolated browser processes: {e}")))?;
    if !output.status.success() {
        return Err(failed(format!(
            "Could not inspect HyperFrames isolated browser processes: {}",
            tail(&String::from_utf8_lossy(&output.stderr), 800)
        )));
    }
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let Ok(pid) = line.trim().parse::<u32>() else { continue; };
        Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
            .creation_flags(0x0800_0000).status()
            .map_err(|e| failed(format!("Could not stop isolated HyperFrames browser process {pid}: {e}")))?;
    }
    Ok(())
}

#[cfg(not(windows))]
fn stop_profile_processes(_profile_dir: &Path) -> Result<(), ApiError> { Ok(()) }

fn is_profile_sharing_violation(error: &std::io::Error) -> bool {
    matches!(error.raw_os_error(), Some(32 | 33))
}

fn release_capture_directory(helper_dir: &Path) -> Result<(), ApiError> {
    let profile_dir = helper_dir.join("profile");
    let deadline = Instant::now() + Duration::from_secs(6);
    let mut retries = 0u32;
    let mut last_error = None;
    loop {
        // Re-scan the unique profile between attempts: a browser descendant may
        // outlive its parent and continue holding the profile's lock.
        stop_profile_processes(&profile_dir)?;
        match fs::remove_dir_all(helper_dir) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) if cfg!(windows) && is_profile_sharing_violation(&error) => {
                last_error = Some(error);
            }
            Err(error) => {
                return Err(failed(format!(
                    "Could not release the HyperFrames isolated profile at {}: {error}. Project deletion remains blocked.",
                    helper_dir.display()
                )));
            }
        }
        if Instant::now() >= deadline { break; }
        retries += 1;
        thread::sleep(Duration::from_millis((u64::from(retries) * 250).min(750)));
    }
    Err(failed(format!(
        "HyperFrames browser processes were stopped, but its isolated profile could not be released at {} after {retries} bounded sharing-violation retries: {}. Project deletion remains blocked; retry close/delete after the remaining handle is released.",
        helper_dir.display(), last_error.map(|error| error.to_string()).unwrap_or_else(|| "unknown filesystem error".into())
    )))
}

fn stop_capture(root: &Path) -> Result<(), ApiError> {
    let key=root.to_string_lossy().into_owned();
    let session=captures().lock().map_err(|_|failed("HyperFrames capture registry unavailable"))?.get(&key).cloned();
    let Some(session)=session else{return Ok(());};
    let (helper_dir,reader)={
        let mut capture=session.lock().map_err(|_|failed("HyperFrames capture session unavailable during shutdown"))?;
        if capture.child.try_wait().map_err(|e|failed(format!("Could not inspect HyperFrames browser capture: {e}")))?.is_none() {
            let sent=writeln!(capture.stdin,"{{\"cmd\":\"stop\"}}").and_then(|_|capture.stdin.flush()).is_ok();
            if sent {
                let deadline=Instant::now()+Duration::from_secs(3);
                while Instant::now()<deadline {
                    if capture.child.try_wait().map_err(|e|failed(format!("Could not wait for HyperFrames browser capture: {e}")))?.is_some(){break;}
                    thread::sleep(Duration::from_millis(25));
                }
            }
            if capture.child.try_wait().map_err(|e|failed(e.to_string()))?.is_none(){
                terminate_owned_process_tree(&mut capture.child,"HyperFrames browser capture")?;
            }
        }
        if capture.child.try_wait().map_err(|e|failed(e.to_string()))?.is_none(){
            return Err(failed("HyperFrames browser capture still owns project resources; retry close/delete after it exits"));
        }
        (capture.helper_dir.clone(),capture.reader.take())
    };
    if let Some(reader)=reader { reader.join().map_err(|_|failed("HyperFrames browser capture output reader did not finish"))?; }
    // Always inspect the unique profile, even if the Node parent has already
    // exited. Chrome descendants carry the same --user-data-dir argument.
    release_capture_directory(&helper_dir)?;
    let mut registry=captures().lock().map_err(|_|failed("HyperFrames capture registry unavailable after shutdown"))?;
    if registry.get(&key).is_some_and(|current|Arc::ptr_eq(current,&session)){registry.remove(&key);}
    Ok(())
}

fn capture_running(root: &Path) -> bool {
    let key = root.to_string_lossy().into_owned();
    let capture = captures().lock().ok().and_then(|registry| registry.get(&key).cloned());
    capture.and_then(|capture| {
        let mut capture = capture.lock().ok()?;
        capture.child.try_wait().ok().flatten().is_none().then_some(())
    }).is_some()
}

pub(super) fn preview_frame(
    project_root: &str,
    time: f64,
    width: u32,
    height: u32,
    transform: Value,
) -> Result<Vec<u8>, ApiError> {
    preview_frame_at_rate(project_root, time, 30.0, width, height, transform)
}

pub(super) fn preview_frame_at_rate(
    project_root: &str,
    time: f64,
    frame_rate: f64,
    width: u32,
    height: u32,
    transform: Value,
) -> Result<Vec<u8>, ApiError> {
    preview_frame_for_composition_at_rate(
        project_root, "root", time, frame_rate, width, height, transform
    )
}

pub(super) fn preview_frame_for_composition_at_rate(
    project_root: &str,
    composition_id: &str,
    time: f64,
    frame_rate: f64,
    width: u32,
    height: u32,
    transform: Value,
) -> Result<Vec<u8>, ApiError> {
    if !time.is_finite() || time < 0.0 || !frame_rate.is_finite()
        || !(1.0..=240.0).contains(&frame_rate)
        || !(2..=4096).contains(&width) || !(2..=4096).contains(&height)
        || u64::from(width) * u64::from(height) > 16_777_216
    {
        return Err(invalid("Invalid HyperFrames preview time, frame rate or frame dimensions"));
    }
    let root = canonical_project(project_root)?;
    let workspace = root.join(WORKSPACE_NAME);
    let meta = fs::symlink_metadata(&workspace)
        .map_err(|_| refused("HyperFrames workspace is unavailable for live preview"))?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(refused("HyperFrames workspace must be a regular directory"));
    }
    let index = checked_workspace_file("index.html", &workspace)?;
    if !index.is_file() { return Err(refused("HyperFrames index.html is unavailable for live preview")); }
    let wrapper = workspace.join("scene-builder-preview.html");
    if !wrapper.exists() || fs::read_to_string(&wrapper).ok().as_deref() != Some(PREVIEW_WRAPPER_HTML) {
        write_atomic(&wrapper, PREVIEW_WRAPPER_HTML)?;
    }
    let preview = ensure_preview_server(&root, &workspace)?;
    let server_url = preview.server_url.unwrap_or_else(|| format!("http://127.0.0.1:{}", preview.port));
    let capture = ensure_capture_session(&root, &workspace, &server_url)?;
    if let Err(error) = reload_capture_if_changed(&root, &workspace) {
        let _ = stop_capture(&root);
        return Err(error);
    }
    capture_frame(&capture, composition_id, time, frame_rate, width, height, &transform)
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

fn preview_is_running(cli: &Value) -> bool {
    let result = cli.get("result").unwrap_or(cli);
    let state = result.get("state").and_then(Value::as_str).unwrap_or("");
    !matches!(state.to_ascii_lowercase().as_str(), "stopped" | "not-running" | "missing")
}

fn preview_not_running_diagnostic(diagnostic: &str) -> bool {
    let lower = diagnostic.to_ascii_lowercase();
    [
        "not running",
        "not-running",
        "no preview",
        "no running preview",
        "preview not found",
        "preview server not found",
        "preview is stopped",
        "preview server is stopped",
        "not active",
    ]
    .iter()
    .any(|phrase| lower.contains(*phrase))
}

fn stop_preview_server(session: &PreviewSession) -> Result<Value,ApiError> {
    let stop_output=run_cli_report(&cli_args(&["preview","--stop","--json"]),&session.workspace,30)?;
    let stop_result=if stop_output.stdout.trim().is_empty(){
        json!({"ok":stop_output.success,"stderr":tail(&stop_output.stderr,1800)})
    }else{parse_json_output(&stop_output.stdout,"preview stop")?};
    let deadline=Instant::now()+Duration::from_secs(6);
    loop {
        let status_output=run_cli_report(&cli_args(&["preview","--status","--json"]),&session.workspace,15)?;
        if !status_output.success {
            let diagnostic=tail(if status_output.stderr.trim().is_empty(){&status_output.stdout}else{&status_output.stderr},1200);
            if preview_not_running_diagnostic(&diagnostic) {
                return Ok(stop_result);
            }
            return Err(failed(format!("HyperFrames preview stop could not be verified for {}: {diagnostic}",session.path.display())));
        }
        let status=parse_json_output(&status_output.stdout,"preview stop verification")?;
        if !preview_is_running(&status){return Ok(json!({"stop":stop_result,"status":status}));}
        if Instant::now()>=deadline {
            return Err(failed(format!("HyperFrames preview server for {} is still running after the stop timeout; project deletion is blocked. Retry after the server exits.",session.path.display())));
        }
        thread::sleep(Duration::from_millis(100));
    }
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
    let session = start_preview_server(&root, &workspace, requested_port as u16, open)?;
    let cli = session.cli_result.clone().unwrap_or(Value::Null);
    let result = cli.get("result").unwrap_or(&cli);
    Ok(json!({
        "ok":true,
        "sessionId":session.id,
        "phase":session.phase,
        "project":root.to_string_lossy(),
        "workspace":workspace.to_string_lossy(),
        "port":session.port,
        "studioUrl":session.studio_url,
        "serverUrl":session.server_url,
        "browserOpened":result.get("browserOpened"),
        "ownedByMcp":session.owned_by_mcp,
        "elapsedSeconds":session.started.elapsed().as_secs_f64(),
        "hotReload":true,
        "cli":cli,
        "next":"Use hyperframes_preview_status to read the session and hyperframes_preview_stop to stop it."
    }))
}

pub(super) fn preview_status(args: Value) -> Result<Value, ApiError> {
    let session = preview_session(&args)?;
    let details = match inspect_existing_preview(&session.path, &session.workspace, Some(session.port), false)? {
        Some(details) => details,
        None => {
            if let Ok(mut registry) = previews().lock() {
                if let Some(current) = registry.get_mut(&session.id) {
                    current.phase = "stopped".into();
                }
            }
            return Ok(json!({
                "ok":false,
                "sessionId":session.id,
                "phase":"stopped",
                "port":session.port,
                "studioUrl":session.studio_url,
                "serverUrl":session.server_url,
                "ownedByMcp":session.owned_by_mcp,
                "captureReady":capture_running(&session.path),
                "elapsedSeconds":session.started.elapsed().as_secs_f64(),
                "diagnostic":"HyperFrames preview server is stopped or unavailable"
            }));
        }
    };
    let mut registry = previews().lock()
        .map_err(|_| failed("HyperFrames preview registry unavailable"))?;
    if preview_port_reserved(&registry, details.port, Some(session.id.as_str())) {
        return Err(refused(format!(
            "HyperFrames preview status reported port {} already assigned to another managed project",
            details.port
        )));
    }
    let current = registry.get_mut(&session.id)
        .ok_or_else(|| failed("HyperFrames preview session disappeared during status check"))?;
    current.phase = "running".into();
    current.port = details.port;
    current.verified_at = Instant::now();
    current.studio_url = details.studio_url.clone();
    current.server_url = Some(details.server_url.clone());
    current.cli_result = Some(details.cli.clone());
    Ok(json!({
        "ok":true,
        "sessionId":session.id,
        "phase":"running",
        "project":session.path.to_string_lossy(),
        "port":details.port,
        "studioUrl":details.studio_url.or(session.studio_url),
        "serverUrl":details.server_url,
        "ownedByMcp":session.owned_by_mcp,
        "captureReady":capture_running(&session.path),
        "elapsedSeconds":session.started.elapsed().as_secs_f64(),
        "cli":details.cli
    }))
}

pub(super) fn preview_stop(args: Value) -> Result<Value, ApiError> {
    let session=preview_session(&args)?;
    let mut errors=Vec::new();
    if let Err(e)=stop_capture(&session.path){errors.push(e.message);}
    let cli=match stop_preview_server(&session){Ok(v)=>v,Err(e)=>{errors.push(e.message);Value::Null}};
    if !errors.is_empty(){return Err(failed(errors.join("; ")));}
    previews().lock().map_err(|_|failed("HyperFrames preview registry unavailable"))?.remove(&session.id);
    Ok(json!({"ok":true,"sessionId":session.id,"phase":"stopped","project":session.path.to_string_lossy(),"ownedByMcp":session.owned_by_mcp,"cli":cli}))
}

/// Stop project-owned browser/server resources when the GUI releases a project.
/// A preview that predates this MCP process remains user-owned and is preserved.
pub(super) fn project_closed(path: &str) -> Result<(), ApiError> {
    let root=Path::new(path).canonicalize().unwrap_or_else(|_|PathBuf::from(path));
    let controls=jobs().lock().map_err(|_|failed("Render job registry unavailable"))?.values()
        .filter(|control|control.path==root).cloned().collect::<Vec<_>>();
    let mut errors=Vec::new();
    let mut cancellable = Vec::new();
    for control in controls {
        // Copy the state decision out of the lock scope before moving the control.
        // Keeping the MutexGuard temporary alive through the match caused E0505 on
        // Windows when the non-importing control was queued for cancellation.
        let is_importing = match control.state.lock() {
            Ok(state) => state.phase == "importing",
            Err(_) => {
                errors.push("HyperFrames render state unavailable during project close".to_owned());
                continue;
            }
        };
        if is_importing {
            errors.push("A HyperFrames render import is still active; deletion is blocked until it finishes".to_owned());
        } else {
            cancellable.push(control);
        }
    }
    if let Err(e)=cancel_and_join_unimported(cancellable){errors.push(e.message);}
    if let Err(e)=stop_capture(&root){errors.push(e.message);}
    let sessions=previews().lock().map_err(|_|failed("HyperFrames preview registry unavailable"))?.values()
        .filter(|session|session.path==root).cloned().collect::<Vec<_>>();
    for session in sessions {
        if session.phase=="starting" {
            errors.push(format!("HyperFrames preview startup is still in progress for {}; retry project close",session.path.display()));
        } else if session.phase=="running" && session.owned_by_mcp {
            match stop_preview_server(&session) {
                Ok(_)=>{if let Ok(mut registry)=previews().lock(){registry.remove(&session.id);}}
                Err(e)=>errors.push(e.message),
            }
        } else if session.phase!="running" {
            if let Ok(mut registry)=previews().lock(){registry.remove(&session.id);}
        }
        // Running previews attached from outside this MCP session remain user-owned.
    }
    if errors.is_empty(){Ok(())}else{Err(failed(format!("Project-owned HyperFrames cleanup incomplete: {}",errors.join("; "))))}
}

/// Refuse deletion while an unimported render or external preview still uses the project.
pub(super) fn prepare_project_delete(path:&str)->Result<(),ApiError>{
    let root=canonical_project(path)?;
    // Project close can return with a retryable profile lock. A later delete
    // attempt must finish this same session-owned cleanup before proceeding.
    stop_capture(&root)?;
    let controls=jobs().lock().map_err(|_|failed("Render job registry unavailable"))?.values()
        .filter(|control|control.path==root).cloned().collect::<Vec<_>>();
    for control in controls {
        let state=control.state.lock().map_err(|_|failed("Render job state unavailable"))?;
        if !matches!(state.phase.as_str(),"imported"|"cancelled"|"failed"){
            return Err(refused(format!("Project has a HyperFrames render job in phase {:?}; import or cancel it before deleting the project",state.phase)));
        }
        if state.error.as_deref().is_some_and(|e|e.contains("Could not terminate owned HyperFrames process tree")||e.contains("Cleanup requires attention")){
            return Err(refused(format!("Project still has an owned HyperFrames process/output cleanup failure: {}",state.error.as_deref().unwrap_or("unknown cleanup error"))));
        }
    }
    let sessions=previews().lock().map_err(|_|failed("HyperFrames preview registry unavailable"))?.values()
        .filter(|session|session.path==root).cloned().collect::<Vec<_>>();
    for session in sessions {
        if session.phase=="starting"{return Err(refused("A HyperFrames preview is still starting; wait for it to finish before deleting the project"));}
        if session.phase=="running"&&!session.owned_by_mcp{
            return Err(refused("A HyperFrames preview that was already running before this MCP session is still using the project. Stop that preview explicitly, then retry deletion."));
        }
    }
    Ok(())
}

/// Stop all resources owned by this MCP process, leaving user-owned previews alone.
pub(super) fn preview_shutdown()->Result<(),ApiError>{
    let roots=captures().lock().map_err(|_|failed("HyperFrames capture registry unavailable"))?.keys()
        .map(|key|PathBuf::from(key.as_str())).collect::<Vec<_>>();
    let mut errors=Vec::new();
    for root in roots{if let Err(e)=stop_capture(&root){errors.push(e.message);}}
    let sessions=previews().lock().map_err(|_|failed("HyperFrames preview registry unavailable"))?.values()
        .filter(|s|s.owned_by_mcp&&s.phase=="running").cloned().collect::<Vec<_>>();
    for session in sessions{
        match stop_preview_server(&session){
            Ok(_)=>{if let Ok(mut registry)=previews().lock(){registry.remove(&session.id);}}
            Err(e)=>errors.push(e.message),
        }
    }
    if errors.is_empty(){Ok(())}else{Err(failed(format!("HyperFrames shutdown cleanup incomplete: {}",errors.join("; "))))}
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
        let mut phase = if result.is_ok() { "imported" } else { "ready" };
        let mut error = result.as_ref().err().map(|e|e.message.clone());
        if result.is_err() && control.cancelled() {
            // Project close or MCP shutdown may request cleanup while the GUI
            // import transaction is in flight. Preserve output if rollback
            // reported a failure; it may still be referenced by project state.
            let rollback_incomplete = error.as_deref()
                .is_some_and(|message| message.contains("Cleanup requires attention"));
            if rollback_incomplete {
                phase = "failed";
            } else if let Some(output) = state.output.as_ref() {
                match fs::remove_file(output) {
                    Ok(()) => { state.output = None; phase = "cancelled"; }
                    Err(remove_error) if remove_error.kind() == std::io::ErrorKind::NotFound => {
                        state.output = None;
                        phase = "cancelled";
                    }
                    Err(remove_error) => {
                        phase = "failed";
                        let cleanup = format!("Could not remove unimported render {} after project close: {remove_error}", output.display());
                        error = Some(match error {
                            Some(message) => format!("{message} {cleanup}"),
                            None => cleanup,
                        });
                    }
                }
            } else {
                phase = "cancelled";
            }
        }
        state.phase = phase.into();
        state.progress = Some(json!({"stage":phase,"percent":100}));
        state.error = error;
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
pub(super) fn shutdown() -> Result<(), ApiError> {
    let controls=jobs().lock().map_err(|_|failed("Render job registry unavailable"))?.values().cloned().collect::<Vec<_>>();
    cancel_and_join_unimported(controls)
}

/// Cancel owned capture/encode workers and remove unimported output files.
/// An import already executing on the GUI event loop is allowed to finish;
/// if it fails, its caller observes the cancellation flag and cleans up.
fn cancel_and_join_unimported(controls: Vec<Arc<Control>>) -> Result<(), ApiError> {
    for control in &controls {
        if let Ok(mut state)=control.state.lock(){
            if matches!(state.phase.as_str(),"imported"|"importing"){continue;}
            control.cancel.store(true,Ordering::SeqCst);
            if state.phase=="ready"{
                if let Some(output)=state.output.take(){let _=fs::remove_file(output);}
                state.phase="cancelled".into();
                state.progress=Some(json!({"stage":"cancelled","percent":null}));
            }
        }
    }
    let mut errors=Vec::new();
    for control in controls{
        if let Ok(mut handle)=control.worker.lock(){
            if let Some(handle)=handle.take(){
                if handle.join().is_err(){errors.push("HyperFrames render worker panicked during shutdown".to_owned());}
            }
        }
        if let Ok(mut state)=control.state.lock(){
            if !matches!(state.phase.as_str(),"importing"|"imported"){
                let rollback_incomplete=state.error.as_deref().is_some_and(|m|m.contains("Cleanup requires attention"));
                if !rollback_incomplete{if let Some(output)=state.output.take(){let _=fs::remove_file(output);}}
                if state.phase=="ready"{state.phase="cancelled".into();state.progress=Some(json!({"stage":"cancelled","percent":null}));}
            }
            if let Some(error)=state.error.as_deref().filter(|m|m.contains("Could not terminate owned HyperFrames process tree")||m.contains("did not exit after bounded termination")){
                errors.push(error.to_owned());
            }
            if state.phase=="importing"{errors.push("A HyperFrames render import is still in progress".to_owned());}
        }
    }
    if errors.is_empty(){Ok(())}else{Err(failed(format!("Could not fully stop HyperFrames render work: {}",errors.join("; "))))}
}


#[cfg(test)]
mod tests {
    use super::*;

    fn make_preview_session(id: &str, port: u16, phase: &str) -> PreviewSession {
        PreviewSession {
            id: id.to_owned(),
            path: PathBuf::from(format!("project-{id}")),
            workspace: PathBuf::from(format!("project-{id}/HyperFrames")),
            port,
            started: Instant::now(),
            verified_at: Instant::now(),
            phase: phase.to_owned(),
            owned_by_mcp: true,
            studio_url: None,
            server_url: None,
            cli_result: None,
        }
    }

    #[test]
    fn preview_port_allocator_skips_busy_and_other_project_ports() {
        let mut registry = HashMap::new();
        registry.insert("other".to_owned(), make_preview_session("other", 3003, "running"));
        let selected = select_available_preview_port(3002, &registry, &HashSet::new(), |port| port != 3002);
        assert_eq!(selected, Some(3004));
    }

    #[test]
    fn stopped_preview_sessions_do_not_reserve_their_ports() {
        let mut registry = HashMap::new();
        registry.insert("stopped".to_owned(), make_preview_session("stopped", 3002, "stopped"));
        let selected = select_available_preview_port(3002, &registry, &HashSet::new(), |_| true);
        assert_eq!(selected, Some(3002));
    }

    #[test]
    fn preview_url_port_is_read_from_the_actual_server_url() {
        assert_eq!(preview_url_port("http://127.0.0.1:3004/index.html"), Some(3004));
        assert_eq!(preview_url_port("http://localhost:3100"), Some(3100));
        assert_eq!(preview_url_port("http://localhost"), None);
    }

    #[test]
    fn preview_details_reject_a_port_url_mismatch() {
        let cli = json!({
            "result": {
                "port": 3002,
                "serverUrl": "http://127.0.0.1:3004"
            }
        });
        assert!(preview_server_details(&cli, None).is_err());
    }
    #[test]
    fn preview_status_identity_must_match_the_project_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        let workspace = root.join("HyperFrames");
        std::fs::create_dir_all(&workspace).unwrap();
        let other = dir.path().join("other");
        std::fs::create_dir_all(&other).unwrap();
        let matching = json!({"result":{"workspace":workspace.to_string_lossy()}});
        let mismatching = json!({"result":{"projectRoot":other.to_string_lossy()}});
        let unknown = json!({"result":{"state":"running","port":3002}});
        assert_eq!(preview_reported_workspace_matches(&matching, &root, &workspace), Some(true));
        assert_eq!(preview_reported_workspace_matches(&mismatching, &root, &workspace), Some(false));
        assert_eq!(preview_reported_workspace_matches(&unknown, &root, &workspace), None);
    }


    #[test]
    fn profile_cleanup_retries_only_windows_sharing_violations() {
        assert!(is_profile_sharing_violation(&std::io::Error::from_raw_os_error(32)));
        assert!(is_profile_sharing_violation(&std::io::Error::from_raw_os_error(33)));
        assert!(!is_profile_sharing_violation(&std::io::Error::from_raw_os_error(5)));
    }

    #[test]
    fn profile_cleanup_is_idempotent_after_success_or_prior_removal() {
        let dir = tempfile::tempdir().unwrap();
        let helper = dir.path().join("capture");
        let profile = helper.join("profile");
        fs::create_dir_all(&profile).unwrap();
        fs::write(profile.join("SingletonLock"), "owned").unwrap();
        release_capture_directory(&helper).unwrap();
        assert!(!helper.exists());
        release_capture_directory(&helper).unwrap();
    }

    #[test]
    fn workspace_lock_excludes_parallel_renders_and_releases_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let first = WorkspaceLock::acquire(dir.path()).unwrap();
        assert!(WorkspaceLock::acquire(dir.path()).is_err());
        drop(first);
        assert!(WorkspaceLock::acquire(dir.path()).is_ok());
    }
}
