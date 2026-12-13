// SPDX-License-Identifier: AGPL-3.0-or-later
//! Session-scoped, non-interactive PowerShell execution for the Windows desktop.
//!
//! Commands run as the existing user, without elevation, shell profiles,
//! global PATH changes or execution-policy changes. Working directories are
//! confined to the selected Scene Builder project folder.
use concat_api::{ApiError, ErrorCode};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    env,
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex, OnceLock, atomic::{AtomicU64, Ordering}},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const MAX_SCRIPT_BYTES: usize = 20 * 1024;
const MAX_JOBS: usize = 16;
const MAX_OUTPUT_BYTES: usize = 32 * 1024;
const DEFAULT_TIMEOUT_SECONDS: u64 = 30;
const MAX_TIMEOUT_SECONDS: u64 = 300;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
static NEXT_JOB: AtomicU64 = AtomicU64::new(0);

struct JobState {
    phase: String,
    exit_code: Option<i32>,
    error: Option<String>,
    timed_out: bool,
    cancelled: bool,
}

struct Job {
    id: String,
    project: PathBuf,
    working_directory: PathBuf,
    started: Instant,
    child: Mutex<Option<Child>>,
    state: Mutex<JobState>,
    stdout_path: PathBuf,
    stderr_path: PathBuf,
}

fn jobs() -> &'static Mutex<HashMap<String, Arc<Job>>> {
    static JOBS: OnceLock<Mutex<HashMap<String, Arc<Job>>>> = OnceLock::new();
    JOBS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn invalid(message: impl Into<String>) -> ApiError {
    ApiError::invalid(message.into())
}

fn refused(message: impl Into<String>) -> ApiError {
    ApiError::new(ErrorCode::Refused, message.into())
}

fn failed(message: impl Into<String>) -> ApiError {
    ApiError::failed(message.into())
}

pub fn is_action(name: &str) -> bool {
    matches!(name, "powershell_execute" | "powershell_status" | "powershell_stop")
}

pub fn schema(name: &str) -> Value {
    let path = json!({"type":"string","minLength":1,"maxLength":4096});
    match name {
        "powershell_execute" => json!({
            "type":"object",
            "properties":{
                "path":path,
                "workingDirectory":{"type":"string","minLength":1,"maxLength":4096,
                    "description":"Optional absolute or project-relative directory. Defaults to the Scene Builder project root; must remain inside it."},
                "script":{"type":"string","minLength":1,"maxLength":MAX_SCRIPT_BYTES},
                "background":{"type":"boolean","default":false},
                "timeoutSeconds":{"type":"integer","minimum":1,"maximum":MAX_TIMEOUT_SECONDS,"default":DEFAULT_TIMEOUT_SECONDS},
                "confirm":{"const":true,"description":"Explicitly confirms running this script as the current Windows user."}
            },
            "required":["path","script","confirm"],
            "additionalProperties":false
        }),
        "powershell_status" | "powershell_stop" => json!({
            "type":"object",
            "properties":{
                "path":path,
                "jobId":{"type":"string","minLength":1,"maxLength":128}
            },
            "required":["path","jobId"],
            "additionalProperties":false
        }),
        _ => json!({"type":"object","properties":{},"additionalProperties":false})
    }
}

fn canonical_project(value: &str) -> Result<PathBuf, ApiError> {
    let path = Path::new(value).canonicalize()
        .map_err(|error| failed(format!("Could not resolve Scene Builder project folder: {error}")))?;
    if !path.is_dir() {
        return Err(invalid("path must identify a Scene Builder project directory"));
    }
    if !path.join("concat.json").is_file() && !path.join("wolfcut.json").is_file() {
        return Err(refused("PowerShell execution requires a Scene Builder project folder containing concat.json or wolfcut.json"));
    }
    Ok(path)
}

fn working_directory(project: &Path, value: Option<&str>) -> Result<PathBuf, ApiError> {
    let Some(value) = value.filter(|value| !value.trim().is_empty()) else {
        return Ok(project.to_path_buf());
    };
    let requested = PathBuf::from(value);
    let resolved = if requested.is_absolute() { requested } else { project.join(requested) };
    let canonical = resolved.canonicalize()
        .map_err(|error| invalid(format!("Could not resolve PowerShell workingDirectory: {error}")))?;
    if !canonical.is_dir() || !canonical.starts_with(project) {
        return Err(refused("PowerShell workingDirectory must be an existing directory inside the Scene Builder project"));
    }
    Ok(canonical)
}

fn find_in_path(name: &str) -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    for directory in env::split_paths(&path) {
        let candidate = directory.join(name);
        if candidate.is_file() { return Some(candidate); }
    }
    None
}

fn powershell_executable() -> Result<PathBuf, ApiError> {
    #[cfg(not(windows))]
    {
        return Err(refused("PowerShell MCP execution is currently supported on Windows only"));
    }
    #[cfg(windows)]
    {
        if let Some(configured) = env::var_os("SCENEBUILDER_POWERSHELL") {
            let path = PathBuf::from(configured);
            if path.is_file() { return Ok(path); }
            return Err(refused(format!("SCENEBUILDER_POWERSHELL does not exist: {}", path.display())));
        }
        if let Some(path) = find_in_path("pwsh.exe").or_else(|| find_in_path("powershell.exe")) {
            return Ok(path);
        }
        let mut candidates = Vec::new();
        if let Some(root) = env::var_os("ProgramFiles") {
            candidates.push(PathBuf::from(root).join("PowerShell").join("7").join("pwsh.exe"));
        }
        if let Some(root) = env::var_os("SystemRoot") {
            candidates.push(PathBuf::from(root).join("System32").join("WindowsPowerShell").join("v1.0").join("powershell.exe"));
        }
        candidates.into_iter().find(|path| path.is_file())
            .ok_or_else(|| refused("PowerShell was not found in PATH or standard Windows install locations. Install PowerShell or set SCENEBUILDER_POWERSHELL to powershell.exe/pwsh.exe."))
    }
}

fn job_id() -> String {
    let millis = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis();
    format!("ps-{millis}-{}-{}", std::process::id(), NEXT_JOB.fetch_add(1, Ordering::Relaxed))
}

fn output_tail(path: &Path) -> (String, bool, u64) {
    let Ok(mut file) = File::open(path) else { return (String::new(), false, 0); };
    let size = file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
    let truncated = size > MAX_OUTPUT_BYTES as u64;
    let _ = file.seek(SeekFrom::Start(size.saturating_sub(MAX_OUTPUT_BYTES as u64)));
    let mut bytes = Vec::new();
    let _ = file.take(MAX_OUTPUT_BYTES as u64).read_to_end(&mut bytes);
    (String::from_utf8_lossy(&bytes).into_owned(), truncated, size)
}

fn refresh(job: &Job) -> Result<(), ApiError> {
    let mut child = job.child.lock().map_err(|_| failed("PowerShell child process state unavailable"))?;
    let Some(process) = child.as_mut() else { return Ok(()); };
    match process.try_wait() {
        Ok(Some(status)) => {
            let code = status.code();
            *child = None;
            let mut state = job.state.lock().map_err(|_| failed("PowerShell job state unavailable"))?;
            if state.phase == "running" {
                state.phase = if status.success() { "completed" } else { "failed" }.into();
            }
            state.exit_code = code;
        }
        Ok(None) => {}
        Err(error) => {
            let mut state = job.state.lock().map_err(|_| failed("PowerShell job state unavailable"))?;
            state.phase = "failed".into();
            state.error = Some(format!("Could not read PowerShell process status: {error}"));
        }
    }
    Ok(())
}

fn snapshot(job: &Job) -> Result<Value, ApiError> {
    refresh(job)?;
    let state = job.state.lock().map_err(|_| failed("PowerShell job state unavailable"))?;
    let (stdout, stdout_truncated, stdout_bytes) = output_tail(&job.stdout_path);
    let (stderr, stderr_truncated, stderr_bytes) = output_tail(&job.stderr_path);
    Ok(json!({
        "jobId":job.id,
        "phase":state.phase,
        "workingDirectory":job.working_directory.to_string_lossy(),
        "elapsedSeconds":job.started.elapsed().as_secs_f64(),
        "exitCode":state.exit_code,
        "timedOut":state.timed_out,
        "cancelled":state.cancelled,
        "error":state.error,
        "stdout":stdout,
        "stderr":stderr,
        "outputTruncated":stdout_truncated || stderr_truncated,
        "stdoutBytes":stdout_bytes,
        "stderrBytes":stderr_bytes,
        "sessionScoped":true
    }))
}

fn find_job(args: &Value) -> Result<Arc<Job>, ApiError> {
    let id = args.get("jobId").and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| invalid("jobId is required"))?;
    let project = canonical_project(args.get("path").and_then(Value::as_str)
        .ok_or_else(|| invalid("path is required"))?)?;
    let job = jobs().lock().map_err(|_| failed("PowerShell job registry unavailable"))?
        .get(id).cloned().ok_or_else(|| invalid("Unknown PowerShell job; jobs belong to this MCP process"))?;
    if job.project != project {
        return Err(refused("PowerShell job belongs to another Scene Builder project"));
    }
    Ok(job)
}

fn stop_tree(child: &mut Child) {
    #[cfg(windows)]
    {
        let mut taskkill = Command::new("taskkill");
        taskkill.args(["/PID", &child.id().to_string(), "/T", "/F"])
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        use std::os::windows::process::CommandExt;
        let _ = taskkill.creation_flags(CREATE_NO_WINDOW).status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn stop_job(job: &Job, timed_out: bool) -> Result<(), ApiError> {
    let mut child = job.child.lock().map_err(|_| failed("PowerShell child process state unavailable"))?;
    if let Some(mut process) = child.take() {
        stop_tree(&mut process);
    }
    let mut state = job.state.lock().map_err(|_| failed("PowerShell job state unavailable"))?;
    state.phase = if timed_out { "timed_out" } else { "cancelled" }.into();
    state.timed_out = timed_out;
    state.cancelled = !timed_out;
    Ok(())
}

fn prune_jobs() -> Result<(), ApiError> {
    let mut registry = jobs().lock().map_err(|_| failed("PowerShell job registry unavailable"))?;
    if registry.len() < MAX_JOBS { return Ok(()); }
    let mut completed: Vec<(Instant, String)> = registry.values().filter_map(|job| {
        let state = job.state.lock().ok()?;
        (!matches!(state.phase.as_str(), "running")).then(|| (job.started, job.id.clone()))
    }).collect();
    completed.sort_by_key(|(started, _)| *started);
    for (_, id) in completed {
        if registry.len() < MAX_JOBS { break; }
        if let Some(job) = registry.remove(&id) {
            let _ = fs::remove_file(job.stdout_path);
            let _ = fs::remove_file(job.stderr_path);
        }
    }
    if registry.len() >= MAX_JOBS {
        return Err(refused("PowerShell job limit reached; stop or wait for an existing job"));
    }
    Ok(())
}

pub fn run(name: &str, args: Value) -> Result<Value, ApiError> {
    match name {
        "powershell_execute" => execute(args),
        "powershell_status" => {
            let job = find_job(&args)?;
            snapshot(&job)
        }
        "powershell_stop" => {
            let job = find_job(&args)?;
            stop_job(&job, false)?;
            snapshot(&job)
        }
        _ => Err(invalid(format!("Unknown PowerShell action {name:?}")))
    }
}

fn execute(args: Value) -> Result<Value, ApiError> {
    let confirm = args.get("confirm").and_then(Value::as_bool).unwrap_or(false);
    if !confirm { return Err(refused("PowerShell execution requires confirm:true")); }
    let script = args.get("script").and_then(Value::as_str)
        .filter(|script| !script.trim().is_empty())
        .ok_or_else(|| invalid("script must be a nonempty string"))?;
    if script.len() > MAX_SCRIPT_BYTES {
        return Err(invalid(format!("script exceeds {MAX_SCRIPT_BYTES} bytes")));
    }
    let project = canonical_project(args.get("path").and_then(Value::as_str)
        .ok_or_else(|| invalid("path is required"))?)?;
    let working = working_directory(&project, args.get("workingDirectory").and_then(Value::as_str))?;
    let background = args.get("background").and_then(Value::as_bool).unwrap_or(false);
    let timeout = args.get("timeoutSeconds").and_then(Value::as_u64).unwrap_or(DEFAULT_TIMEOUT_SECONDS);
    if !(1..=MAX_TIMEOUT_SECONDS).contains(&timeout) {
        return Err(invalid(format!("timeoutSeconds must be 1–{MAX_TIMEOUT_SECONDS}")));
    }
    prune_jobs()?;
    let executable = powershell_executable()?;
    let directory = env::temp_dir().join("scene-builder-powershell-mcp");
    fs::create_dir_all(&directory).map_err(|error| failed(format!("Could not create PowerShell job log folder: {error}")))?;
    let id = job_id();
    let stdout_path = directory.join(format!("{id}.out"));
    let stderr_path = directory.join(format!("{id}.err"));
    let stdout = File::create(&stdout_path).map_err(|error| failed(format!("Could not create PowerShell stdout log: {error}")))?;
    let stderr = match File::create(&stderr_path) {
        Ok(file) => file,
        Err(error) => { let _ = fs::remove_file(&stdout_path); return Err(failed(format!("Could not create PowerShell stderr log: {error}"))); }
    };
    let mut command = Command::new(&executable);
    command.args(["-NoLogo", "-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command"])
        .arg(script)
        .current_dir(&working)
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            let _ = fs::remove_file(&stdout_path);
            let _ = fs::remove_file(&stderr_path);
            return Err(refused(format!("Could not start PowerShell executable {}: {error}", executable.display())));
        }
    };
    let job = Arc::new(Job {
        id:id.clone(), project, working_directory:working, started:Instant::now(),
        child:Mutex::new(Some(child)),
        state:Mutex::new(JobState { phase:"running".into(), exit_code:None, error:None, timed_out:false, cancelled:false }),
        stdout_path, stderr_path
    });
    jobs().lock().map_err(|_| failed("PowerShell job registry unavailable"))?.insert(id.clone(), job.clone());

    if background {
        return snapshot(&job).map(|mut result| {
            result["background"] = json!(true);
            result
        });
    }

    let deadline = Instant::now() + Duration::from_secs(timeout);
    loop {
        refresh(&job)?;
        let phase = job.state.lock().map_err(|_| failed("PowerShell job state unavailable"))?.phase.clone();
        if phase != "running" { break; }
        if Instant::now() >= deadline {
            stop_job(&job, true)?;
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    snapshot(&job).map(|mut result| {
        result["background"] = json!(false);
        result
    })
}

/// Reap all processes owned by this MCP session when its transport closes.
pub fn shutdown() {
    let active = match jobs().lock() {
        Ok(registry) => registry.values().cloned().collect::<Vec<_>>(),
        Err(_) => return,
    };
    for job in active {
        let running = job.state.lock().map(|state| state.phase == "running").unwrap_or(false);
        if running { let _ = stop_job(&job, false); }
        let _ = fs::remove_file(job.stdout_path);
        let _ = fs::remove_file(job.stderr_path);
    }
}
