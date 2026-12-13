// SPDX-License-Identifier: AGPL-3.0-or-later
//! Background capture/encoding only. Import remains on the calling MCP backend.
use super::*;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, atomic::AtomicBool};

struct State {
    phase: String,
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
        if let Ok(mut state) = self.state.lock() { state.phase = phase.to_owned(); }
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
        if let Ok(mut state) = self.state.lock() { state.logs = format!("{}\n{}",log_tail(stdout),log_tail(stderr)); }
    }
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

pub(super) fn start(args: Value, backend: &mut dyn Backend) -> Result<Value,ApiError> {
    let path = string_arg(&args,"path")?;
    let root = canonical_project(path)?;
    let view = project_view(backend,path)?;
    require_revision(&view,string_arg(&args,"expectedRevision")?)?;
    validate_render_options(&view,&args)?;
    let workspace = ensure_workspace(&root,&view)?;
    let control = Arc::new(Control {
        path:root, args:args.clone(), started:Instant::now(), cancel:AtomicBool::new(false),
        worker:Mutex::new(None),
        state:Mutex::new(State { phase:"queued".into(), logs:String::new(), error:None, output:None }),
    });
    let id = format!("hf-{}",unique_token());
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
    let spawned = thread::Builder::new().name("hyperframes-render".into()).spawn(move || {
        let result = render_scene(&args,&view,&workspace,Some(&worker));
        if let Ok(mut state) = worker.state.lock() {
            match result {
                Ok((output,logs)) if !worker.cancelled() => {
                    state.phase = "ready".into(); state.output = Some(output);
                    state.logs = tail(&logs.stderr,4096);
                }
                Ok((output,_)) => { let _ = fs::remove_file(output); state.phase = "cancelled".into(); }
                Err(error) => {
                    state.phase = if worker.cancelled() { "cancelled" } else { "failed" }.into();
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

pub(super) fn status(args: Value) -> Result<Value,ApiError> {
    let (id,control) = job(&args)?;
    let state = control.state.lock().map_err(|_|failed("Render job state unavailable"))?;
    Ok(json!({"jobId":id,"phase":state.phase,"elapsedSeconds":control.started.elapsed().as_secs_f64(),
        "cancelRequested":control.cancelled(),"logs":state.logs,"error":state.error,"render":state.output,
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
        }
    }
    status(args)
}

pub(super) fn import(args: Value, backend: &mut dyn Backend) -> Result<Value,ApiError> {
    let (_,control) = job(&args)?;
    let (output,logs) = {
        let mut state = control.state.lock().map_err(|_|failed("Render job state unavailable"))?;
        if state.phase != "ready" || control.cancelled() { return Err(refused("Render job is not ready for import")); }
        let output = state.output.clone().ok_or_else(||failed("Render job has no output"))?;
        state.phase = "importing".into();
        (output,state.logs.clone())
    };
    let mut original = control.args.clone();
    // The caller must explicitly authorize the current project revision. No
    // render is automatically inserted by the background worker.
    original["expectedRevision"] = args["expectedRevision"].clone();
    let result = import_render(original,backend,Some((output,CliOutput { stdout:String::new(),stderr:logs,success:true,exit_code:Some(0) })));
    if let Ok(mut state) = control.state.lock() {
        state.phase = if result.is_ok() { "imported" } else { "ready" }.into();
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
