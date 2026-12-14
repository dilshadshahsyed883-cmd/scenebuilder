// SPDX-License-Identifier: AGPL-3.0-or-later
//! HyperFrames integration for the existing Scene Builder MCP.
//!
//! HyperFrames authors editable HTML compositions and can render delivery
//! assets locally. Live projects can attach the workspace as a native source
//! for monitor preview without an intermediate video; explicit render/import
//! remains available when a flattened delivery asset is required.
use crate::backend::Backend;
use crate::production;
use concat_api::{ApiError, ErrorCode, Request};
use serde_json::{json, Value};
use std::{
    env,
    ffi::OsStr,
    fs::{self, File, OpenOptions},
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const WORKSPACE_NAME: &str = "HyperFrames";
const MAX_HTML_BYTES: usize = 2 * 1024 * 1024;
const MAX_SOURCE_CLIPS: usize = 100;
const MAX_MOTION_ASSERTIONS: usize = 128;
const MAX_MOTION_SELECTOR_BYTES: usize = 512;
const DEFAULT_PAGE_SIZE: usize = 100;
const DEFAULT_CATALOG_LIMIT: usize = 50;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Construct a non-interactive helper process without allocating or flashing
/// a Windows console. Keep stdout/stderr policy and child lifetime with caller.
fn background_command(program: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

#[path = "hyperframes_render_jobs.rs"]
mod render_jobs;

pub fn owned_render_job(project_root: &str, file: &str) -> Result<String, ApiError> {
    render_jobs::owned_render_for_file(project_root, file)
}

pub fn preview_frame(project_root: &str, time: f64, width: u32, height: u32, transform: Value) -> Result<Vec<u8>, ApiError> {
    render_jobs::preview_frame(project_root, time, width, height, transform)
}

pub fn preview_frame_at_rate(
    project_root: &str, time: f64, frame_rate: f64, width: u32, height: u32, transform: Value,
) -> Result<Vec<u8>, ApiError> {
    render_jobs::preview_frame_at_rate(project_root, time, frame_rate, width, height, transform)
}

pub fn preview_frame_for_composition_at_rate(
    project_root: &str, composition_id: &str, time: f64, frame_rate: f64,
    width: u32, height: u32, transform: Value,
) -> Result<Vec<u8>, ApiError> {
    render_jobs::preview_frame_for_composition_at_rate(
        project_root, composition_id, time, frame_rate, width, height, transform
    )
}

pub fn preview_revision(project_root: &str) -> Result<u64, ApiError> {
    render_jobs::preview_revision(project_root)
}

pub fn preview_invalidate(project_root: &str) {
    render_jobs::preview_invalidate(project_root);
}

/// Stop project-owned browser capture when the GUI closes the project.
pub fn project_closed(path: &str) -> Result<(), ApiError> {
    render_jobs::project_closed(path)
}

pub fn prepare_project_delete(path: &str) -> Result<(), ApiError> {
    render_jobs::prepare_project_delete(path)
}

#[path = "hyperframes_captions.rs"]
mod captions;
#[path = "hyperframes_media_audit.rs"]
mod media_audit;

pub(crate) fn shutdown() -> Result<(), ApiError> {
    let mut errors = Vec::new();
    if let Err(error) = render_jobs::shutdown() { errors.push(error.message); }
    if let Err(error) = render_jobs::preview_shutdown() { errors.push(error.message); }
    if errors.is_empty() { Ok(()) } else {
        Err(failed(format!("HyperFrames shutdown cleanup incomplete: {}", errors.join("; "))))
    }
}

pub fn is_action(name: &str) -> bool {
    matches!(
        name,
        "hyperframes_doctor"
            | "hyperframes_project"
            | "hyperframes_context"
            | "hyperframes_prepare_sources"
            | "hyperframes_catalog"
            | "hyperframes_add"
            | "hyperframes_compose"
            | "hyperframes_add_source"
            | "hyperframes_motion_assert"
            | "hyperframes_check"
            | "hyperframes_media"
            | "hyperframes_captions"
            | "hyperframes_media_audit"
            | "hyperframes_render"
            | "hyperframes_render_status"
            | "hyperframes_render_cancel"
            | "hyperframes_media_probe"
            | "hyperframes_media_filmstrip"
            | "hyperframes_preview_start"
            | "hyperframes_preview_status"
            | "hyperframes_preview_stop"
    )
}

pub fn schema(name: &str) -> Value {
    let path = json!({"type":"string","minLength":1,"maxLength":4096});
    match name {
        "hyperframes_doctor" => json!({
            "type":"object","properties":{},"additionalProperties":false
        }),
        "hyperframes_project" => json!({
            "type":"object",
            "properties":{
                "path":path,
                "transparentOverlay":{"type":"boolean","default":true}
            },
            "required":["path"],
            "additionalProperties":false
        }),
        "hyperframes_check" => json!({
            "type":"object",
            "properties":{"path":path},
            "required":["path"],
            "additionalProperties":false
        }),
        "hyperframes_context" => json!({
            "type":"object",
            "properties":{
                "path":path,
                "offset":{"type":"integer","minimum":0,"maximum":100000},
                "limit":{"type":"integer","minimum":1,"maximum":250}
            },
            "required":["path"],
            "additionalProperties":false
        }),
        "hyperframes_prepare_sources" => json!({
            "type":"object",
            "properties":{
                "path":path,
                "expectedRevision":{"type":"string","minLength":1,"maxLength":128},
                "clipIds":{"type":"array","minItems":1,"maxItems":100,"uniqueItems":true,
                    "items":{"type":"string","minLength":1,"maxLength":128}}
            },
            "required":["path","expectedRevision","clipIds"],
            "additionalProperties":false
        }),
        "hyperframes_catalog" => json!({
            "type":"object",
            "properties":{
                "path":path,
                "query":{"type":"string","minLength":1,"maxLength":240},
                "tag":{"type":"string","minLength":1,"maxLength":80},
                "type":{"type":"string","enum":["block","component"]},
                "limit":{"type":"integer","minimum":1,"maximum":100}
            },
            "required":["path"],
            "additionalProperties":false
        }),
        "hyperframes_add" => json!({
            "type":"object",
            "properties":{
                "path":path,
                "item":{"type":"string","minLength":1,"maxLength":64},
                "variables":{"type":"object","maxProperties":64},
                "start":{"type":"number","minimum":0,"maximum":86400},
                "duration":{"type":"number","exclusiveMinimum":0,"maximum":86400},
                "trackIndex":{"type":"integer","minimum":0,"maximum":1024},
                "timelineBinding":{
                    "type":"object",
                    "properties":{
                        "trackId":{"type":"string","minLength":1,"maxLength":128},
                        "start":{"type":"number","minimum":0,"maximum":86400},
                        "duration":{"type":"number","exclusiveMinimum":0,"maximum":86400},
                        "sourceOffset":{"type":"number","minimum":0,"maximum":86400,"default":0},
                        "speed":{"type":"number","minimum":0.1,"maximum":4,"default":1},
                        "opacity":{"type":"number","minimum":0,"maximum":1,"default":1},
                        "scale":{"type":"number","minimum":0.01,"maximum":10,"default":1},
                        "stretchX":{"type":"number","minimum":0.01,"maximum":10,"default":1},
                        "stretchY":{"type":"number","minimum":0.01,"maximum":10,"default":1},
                        "offsetX":{"type":"number","minimum":-2,"maximum":2,"default":0},
                        "offsetY":{"type":"number","minimum":-2,"maximum":2,"default":0},
                        "rotation":{"type":"number","minimum":-360,"maximum":360,"default":0},
                        "flipH":{"type":"boolean","default":false},
                        "flipV":{"type":"boolean","default":false},
                        "blend":{"type":"string","enum":["normal","multiply","screen","add","lighten","darken"],"default":"normal"},
                        "alpha":{"type":"boolean","default":true}
                    },
                    "additionalProperties":false
                }
            },
            "required":["path","item"],
            "additionalProperties":false
        }),
        "hyperframes_compose" => json!({
            "type":"object",
            "properties":{
                "path":path,
                "compositionId":{"type":"string","pattern":"^[a-z0-9][a-z0-9-]{0,63}$"},
                "html":{"type":"string","minLength":1,"maxLength":MAX_HTML_BYTES},
                "start":{"type":"number","minimum":0,"maximum":86400},
                "duration":{"type":"number","exclusiveMinimum":0,"maximum":86400},
                "trackIndex":{"type":"integer","minimum":0,"maximum":1024},
                "timelineBinding":{
                    "type":"object",
                    "properties":{
                        "trackId":{"type":"string","minLength":1,"maxLength":128},
                        "start":{"type":"number","minimum":0,"maximum":86400},
                        "duration":{"type":"number","exclusiveMinimum":0,"maximum":86400},
                        "sourceOffset":{"type":"number","minimum":0,"maximum":86400,"default":0},
                        "speed":{"type":"number","minimum":0.1,"maximum":4,"default":1},
                        "opacity":{"type":"number","minimum":0,"maximum":1,"default":1},
                        "scale":{"type":"number","minimum":0.01,"maximum":10,"default":1},
                        "stretchX":{"type":"number","minimum":0.01,"maximum":10,"default":1},
                        "stretchY":{"type":"number","minimum":0.01,"maximum":10,"default":1},
                        "offsetX":{"type":"number","minimum":-2,"maximum":2,"default":0},
                        "offsetY":{"type":"number","minimum":-2,"maximum":2,"default":0},
                        "rotation":{"type":"number","minimum":-360,"maximum":360,"default":0},
                        "flipH":{"type":"boolean","default":false},
                        "flipV":{"type":"boolean","default":false},
                        "blend":{"type":"string","enum":["normal","multiply","screen","add","lighten","darken"],"default":"normal"},
                        "alpha":{"type":"boolean","default":true}
                    },
                    "additionalProperties":false,
                    "description":"Explicit native timeline binding. Times are timeline seconds; sourceOffset and speed address the HyperFrames composition. trackId may be omitted to target the topmost visible video track."
                },
                "replaceExisting":{"type":"boolean"}
            },
            "required":["path","compositionId","html","start","duration"],
            "additionalProperties":false
        }),
        "hyperframes_add_source" => json!({
            "type":"object",
            "properties":{"path":path},
            "required":["path"],
            "additionalProperties":false
        }),
        "hyperframes_motion_assert" => json!({
            "type":"object",
            "properties":{
                "path":path,
                "assertions":{
                    "type":"array","minItems":1,"maxItems":MAX_MOTION_ASSERTIONS,
                    "items":{"oneOf":[
                        {"type":"object","properties":{
                            "kind":{"const":"appearsBy"},
                            "selector":{"type":"string","minLength":1,"maxLength":MAX_MOTION_SELECTOR_BYTES},
                            "bySec":{"type":"number","minimum":0}
                        },"required":["kind","selector","bySec"],"additionalProperties":false},
                        {"type":"object","properties":{
                            "kind":{"const":"before"},
                            "a":{"type":"string","minLength":1,"maxLength":MAX_MOTION_SELECTOR_BYTES},
                            "b":{"type":"string","minLength":1,"maxLength":MAX_MOTION_SELECTOR_BYTES}
                        },"required":["kind","a","b"],"additionalProperties":false},
                        {"type":"object","properties":{
                            "kind":{"const":"staysInFrame"},
                            "selector":{"type":"string","minLength":1,"maxLength":MAX_MOTION_SELECTOR_BYTES}
                        },"required":["kind","selector"],"additionalProperties":false},
                        {"type":"object","properties":{
                            "kind":{"const":"keepsMoving"},
                            "withinSelector":{"type":"string","minLength":1,"maxLength":MAX_MOTION_SELECTOR_BYTES},
                            "maxStaticSec":{"type":"number","exclusiveMinimum":0}
                        },"required":["kind"],"additionalProperties":false}
                    ]}
                },
                "replaceExisting":{"type":"boolean"}
            },
            "required":["path","assertions"],
            "additionalProperties":false
        }),
        "hyperframes_media" => json!({
            "type":"object",
            "properties":{
                "path":path,
                "operation":{"type":"string","enum":["audio","transcribe","grade"]},
                "input":{"type":"string","minLength":1,"maxLength":4096},
                "model":{"type":"string","enum":["tiny.en","base.en","small.en","medium.en","small","medium","large-v3"]},
                "language":{"type":"string","minLength":2,"maxLength":12},
                "format":{"type":"string","enum":["srt","vtt"],"description":"Optional subtitle file output format for transcription."},
                "selector":{"type":"string","minLength":1,"maxLength":512},
                "file":{"type":"string","minLength":1,"maxLength":4096},
                "grading":{"type":"object","maxProperties":64},
                "apply":{"type":"boolean"}
            },
            "required":["path","operation"],
            "oneOf":[
                {"properties":{"operation":{"const":"audio"}},"required":["operation","input"],"additionalProperties":true},
                {"properties":{"operation":{"const":"transcribe"}},"required":["operation","input"],"additionalProperties":true},
                {"properties":{"operation":{"const":"grade"}},"required":["operation","selector","grading"],"additionalProperties":true}
            ],
            "additionalProperties":false
        }),
        "hyperframes_captions" => captions::schema(),
        "hyperframes_media_audit" => media_audit::schema(),
        "hyperframes_render_status" | "hyperframes_render_cancel" | "hyperframes_media_probe" => json!({
            "type":"object","properties":{"path":path,"jobId":{"type":"string","minLength":1,"maxLength":128}},
            "required":["path","jobId"],"additionalProperties":false
        }),
        "hyperframes_media_filmstrip" => json!({
            "type":"object",
            "properties":{
                "path":path,
                "jobId":{"type":"string","minLength":1,"maxLength":128},
                "count":{"type":"integer","minimum":2,"maximum":12,"default":6},
                "height":{"type":"integer","minimum":64,"maximum":240,"default":120}
            },
            "required":["path","jobId"],
            "additionalProperties":false
        }),
        "hyperframes_preview_start" => json!({
            "type":"object",
            "properties":{
                "path":path,
                "port":{"type":"integer","minimum":1024,"maximum":65535,"default":3002,"description":"Preferred local port. If it is occupied, Scene Builder allocates an available project-scoped port and returns the actual port and serverUrl."},
                "open":{"type":"boolean","default":false,"description":"Open HyperFrames Studio in the default browser. Defaults to false."}
            },
            "required":["path"],
            "additionalProperties":false
        }),
        "hyperframes_preview_status" | "hyperframes_preview_stop" => json!({
            "type":"object",
            "properties":{
                "path":path,
                "sessionId":{"type":"string","minLength":1,"maxLength":128}
            },
            "required":["path","sessionId"],
            "additionalProperties":false
        }),
        "hyperframes_render" => json!({
            "type":"object",
            "properties":{
                "path":path,
                "expectedRevision":{"type":"string","minLength":1,"maxLength":128},
                "start":{"type":"number","minimum":0,"maximum":86400},
                "trackId":{"type":"string","minLength":1,"maxLength":128},
                "allowOverlap":{"type":"boolean"},
                "mode":{"type":"string","enum":["sync","start","import"],"default":"sync"},
                "jobId":{"type":"string","minLength":1,"maxLength":128},
                "format":{"type":"string","enum":["mp4","mov"],"default":"mp4"},
                "encoder":{"type":"string","enum":["gpu","software"],"default":"gpu","description":"Software encoding must be explicitly selected for transparent ProRes MOV. Browser capture always uses GPU."},
                "cutClipId":{"type":"string","minLength":1,"maxLength":128,"description":"Incoming clip at a real adjacent cut. Centers the overlay on its start without trimming either scene."},
                "offsetFrames":{"type":"integer","minimum":-86400,"maximum":86400},
                "quality":{"type":"string","enum":["draft","looks","delivery","standard","high"]}
            },
            "required":["path","expectedRevision"],
            "oneOf":[
                {"properties":{"mode":{"enum":["sync","start"]},"jobId":false},"additionalProperties":true},
                {"properties":{"mode":{"const":"import"},"start":false,"trackId":false,"allowOverlap":false,"quality":false,"format":false,"encoder":false,"cutClipId":false,"offsetFrames":false},
                 "required":["mode","jobId"],"additionalProperties":true}
            ],
            "additionalProperties":false
        }),
        _ => json!({"type":"object","properties":{},"additionalProperties":false}),
    }
}

pub fn run(
    name: &str,
    args: Value,
    backend: &mut dyn Backend,
) -> Result<Value, ApiError> {
    match name {
        "hyperframes_doctor" => doctor(),
        "hyperframes_project" => project(args, backend),
        "hyperframes_context" => context(args, backend),
        "hyperframes_prepare_sources" => prepare_sources(args, backend),
        "hyperframes_catalog" => catalog(args, backend),
        "hyperframes_add" => add_item(args, backend),
        "hyperframes_compose" => compose(args, backend),
        "hyperframes_add_source" => add_source(args, backend),
        "hyperframes_motion_assert" => motion_assert(args, backend),
        "hyperframes_check" => check(args, backend),
        "hyperframes_media" => media(args, backend),
        "hyperframes_captions" => captions::run(args, backend),
        "hyperframes_media_audit" => media_audit::run(args, backend),
        "hyperframes_render" => match args.get("mode").and_then(Value::as_str).unwrap_or("sync") {
            "start" => render_jobs::start(args, backend),
            "import" => render_jobs::import(args, backend),
            "sync" => render_import(args, backend),
            _ => Err(invalid("Unknown render mode")),
        },
        "hyperframes_render_status" => render_jobs::status(args),
        "hyperframes_render_cancel" => render_jobs::cancel(args),
        "hyperframes_media_probe" => render_jobs::media_probe(args, backend),
        "hyperframes_media_filmstrip" => render_jobs::media_filmstrip(args, backend),
        "hyperframes_preview_start" => render_jobs::preview_start(args, backend),
        "hyperframes_preview_status" => render_jobs::preview_status(args),
        "hyperframes_preview_stop" => render_jobs::preview_stop(args),
        _ => Err(ApiError::invalid(format!("unknown HyperFrames action {name:?}"))),
    }
}

#[derive(Debug)]
struct CliOutput {
    stdout: String,
    stderr: String,
    success: bool,
    exit_code: Option<i32>,
}

#[derive(Debug)]
struct CliCommand {
    program: PathBuf,
    prefix: Vec<String>,
    source: &'static str,
    node_executable: Option<PathBuf>,
    node_version: Option<String>,
}

#[derive(Debug)]
struct NodeRuntime {
    executable: PathBuf,
    version: String,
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

fn now_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

static UNIQUE_COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_token() -> String {
    format!(
        "{}-{}-{}",
        now_millis(),
        std::process::id(),
        UNIQUE_COUNTER.fetch_add(1,Ordering::Relaxed)
    )
}

fn push_unique_path(paths: &mut Vec<PathBuf>, path: PathBuf) {
    if !paths.iter().any(|existing| existing == &path) {
        paths.push(path);
    }
}

fn find_all_in_path(names: &[&str]) -> Vec<PathBuf> {
    let Some(path) = env::var_os("PATH") else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for directory in env::split_paths(&path) {
        for name in names {
            let candidate = directory.join(name);
            if candidate.is_file() {
                push_unique_path(&mut found, candidate);
            }
        }
    }
    found
}

fn find_in_path(names: &[&str]) -> Option<PathBuf> {
    find_all_in_path(names).into_iter().next()
}

fn windows_node_candidates() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    for key in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(root) = env::var_os(key) {
            push_unique_path(&mut candidates, PathBuf::from(root).join("nodejs").join("node.exe"));
        }
    }
    if let Some(root) = env::var_os("LOCALAPPDATA") {
        push_unique_path(&mut candidates, PathBuf::from(root.clone()).join("Programs").join("nodejs").join("node.exe"));
        push_unique_path(&mut candidates, PathBuf::from(root).join("Volta").join("bin").join("node.exe"));
    }
    if let Some(root) = env::var_os("USERPROFILE") {
        let root = PathBuf::from(root);
        push_unique_path(&mut candidates, root.join("scoop").join("apps").join("nodejs").join("current").join("node.exe"));
        push_unique_path(&mut candidates, root.join(".volta").join("bin").join("node.exe"));
    }
    for key in ["NVM_SYMLINK", "NVM_HOME", "FNM_MULTISHELL_PATH"] {
        if let Some(root) = env::var_os(key) {
            push_unique_path(&mut candidates, PathBuf::from(root).join("node.exe"));
        }
    }
    if let Some(root) = env::var_os("VOLTA_HOME") {
        push_unique_path(&mut candidates, PathBuf::from(root).join("bin").join("node.exe"));
    }
    candidates
}

fn windows_npm_prefixes() -> Vec<PathBuf> {
    let mut prefixes = Vec::new();
    for key in ["SCENEBUILDER_NPM_PREFIX", "NPM_CONFIG_PREFIX", "npm_config_prefix"] {
        if let Some(root) = env::var_os(key) {
            push_unique_path(&mut prefixes, PathBuf::from(root));
        }
    }
    if let Some(root) = env::var_os("APPDATA") {
        push_unique_path(&mut prefixes, PathBuf::from(root).join("npm"));
    }
    if let Some(root) = env::var_os("USERPROFILE") {
        push_unique_path(&mut prefixes, PathBuf::from(root).join("AppData").join("Roaming").join("npm"));
    }
    if let Some(root) = env::var_os("LOCALAPPDATA") {
        push_unique_path(&mut prefixes, PathBuf::from(root).join("npm"));
    }
    prefixes
}

fn append_hyperframes_candidates(candidates: &mut Vec<PathBuf>, prefix: PathBuf) {
    for name in ["hyperframes.cmd", "hyperframes.bat", "hyperframes.exe"] {
        push_unique_path(candidates, prefix.join(name));
    }
    push_unique_path(
        candidates,
        prefix.join("node_modules").join("hyperframes").join("bin").join("hyperframes.mjs"),
    );
}

fn windows_hyperframes_candidates() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    for prefix in windows_npm_prefixes() {
        append_hyperframes_candidates(&mut candidates, prefix);
    }
    for key in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(root) = env::var_os(key) {
            append_hyperframes_candidates(&mut candidates, PathBuf::from(root).join("nodejs"));
        }
    }
    if let Some(root) = env::var_os("LOCALAPPDATA") {
        append_hyperframes_candidates(
            &mut candidates,
            PathBuf::from(root).join("Programs").join("nodejs"),
        );
    }
    candidates
}

fn windows_npm_candidates() -> Vec<PathBuf> {
    let mut candidates = find_all_in_path(&["npm.cmd", "npm.bat", "npm.exe"]);
    for prefix in windows_npm_prefixes() {
        for name in ["npm.cmd", "npm.bat", "npm.exe"] {
            push_unique_path(&mut candidates, prefix.join(name));
        }
    }
    for key in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(root) = env::var_os(key) {
            for name in ["npm.cmd", "npm.bat", "npm.exe"] {
                push_unique_path(&mut candidates, PathBuf::from(root.clone()).join("nodejs").join(name));
            }
        }
    }
    candidates
}

fn npm_executable() -> Option<PathBuf> {
    if cfg!(windows) {
        windows_npm_candidates().into_iter().find(|path| path.is_file())
    } else {
        find_in_path(&["npm"])
    }
}

fn node_executable() -> Result<PathBuf, ApiError> {
    resolve_node_runtime().map(|runtime| runtime.executable)
}

fn parse_node_version(value: &str) -> Option<(u32,u32,u32)> {
    let version = value.trim().trim_start_matches('v');
    let core = version.split(|character|character == '-' || character == '+').next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next().unwrap_or("0").parse().ok()?;
    Some((major,minor,patch))
}

fn inspect_node(node: &Path) -> Result<String, ApiError> {
    if !node.is_file() {
        return Err(refused(format!("Node.js executable does not exist: {}", node.display())));
    }
    let output = background_command(node)
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .map_err(|error| refused(format!("Could not launch Node.js at {}: {error}", node.display())))?;
    let version_text = if output.stdout.is_empty() {
        String::from_utf8_lossy(&output.stderr).into_owned()
    } else {
        String::from_utf8_lossy(&output.stdout).into_owned()
    };
    if !output.status.success() {
        return Err(refused(format!(
            "Node.js version check failed at {} ({}): {}",
            node.display(), output.status, tail(&version_text, 240)
        )));
    }
    let version = parse_node_version(&version_text).ok_or_else(|| refused(format!(
        "Could not parse Node.js version from {}: {}",
        node.display(), tail(&version_text, 120)
    )))?;
    if version < (22,19,0) {
        return Err(refused(format!(
            "Node.js 22.19.0 or newer is required; {} reports {}",
            node.display(), version_text.trim()
        )));
    }
    Ok(version_text.trim().to_owned())
}

fn resolve_node_runtime() -> Result<NodeRuntime, ApiError> {
    if let Some(configured) = env::var_os("SCENEBUILDER_NODE") {
        let configured = PathBuf::from(configured);
        let path = if configured.is_dir() {
            configured.join(if cfg!(windows) { "node.exe" } else { "node" })
        } else {
            configured
        };
        let version = inspect_node(&path).map_err(|error| refused(format!(
            "SCENEBUILDER_NODE is configured but unusable: {}",
            error.message
        )))?;
        return Ok(NodeRuntime { executable: path, version });
    }

    let mut candidates = if cfg!(windows) {
        find_all_in_path(&["node.exe", "node"])
    } else {
        find_all_in_path(&["node"])
    };
    if cfg!(windows) {
        for candidate in windows_node_candidates() {
            push_unique_path(&mut candidates, candidate);
        }
    }

    let mut failures = Vec::new();
    for candidate in candidates.iter().filter(|path| path.is_file()) {
        match inspect_node(candidate) {
            Ok(version) => return Ok(NodeRuntime {
                executable: candidate.to_path_buf(),
                version,
            }),
            Err(error) => failures.push(format!("{}: {}", candidate.display(), error.message)),
        }
    }

    if failures.is_empty() {
        return Err(refused(
            "Node.js was not found in PATH or standard Windows install locations. Install Node.js 22.19.0+ or set SCENEBUILDER_NODE to node.exe. Scene Builder will not install Node.js or modify the global PATH.",
        ));
    }
    Err(refused(format!(
        "Node.js candidates were found, but none is usable with HyperFrames (minimum 22.19.0). {}",
        tail(&failures.join("; "), 1800)
    )))
}

fn cli_from_mjs(script: PathBuf, source: &'static str) -> Result<CliCommand, ApiError> {
    if !script.is_file() {
        return Err(refused(format!(
            "HyperFrames entrypoint does not exist: {}",
            script.display()
        )));
    }
    let node = resolve_node_runtime().map_err(|error| refused(format!(
        "HyperFrames entrypoint exists at {}, but its Node.js runtime could not be resolved: {}",
        script.display(), error.message
    )))?;
    Ok(CliCommand {
        program: node.executable.clone(),
        prefix: vec![script.to_string_lossy().into_owned()],
        source,
        node_executable: Some(node.executable),
        node_version: Some(node.version),
    })
}

fn cli_from_windows_shim(shim: &Path, source: &'static str) -> Result<CliCommand, ApiError> {
    let text = fs::read_to_string(shim)
        .map_err(|error|refused(format!("Could not read HyperFrames Windows shim {}: {error}",shim.display())))?;
    let normalized = text.replace('/', "\\");
    if !normalized.to_ascii_lowercase().contains("node_modules\\hyperframes\\bin\\hyperframes.mjs") {
        return Err(refused(format!(
            "Found a HyperFrames npm shim at {}, but it points to an unexpected entrypoint. The PATH entry may be stale; reinstall HyperFrames with npm install -g hyperframes or set SCENEBUILDER_HYPERFRAMES to the current shim.",
            shim.display()
        )));
    }
    let parent = shim.parent()
        .ok_or_else(||refused("The HyperFrames Windows shim has no parent folder"))?;
    let relative = PathBuf::from("node_modules")
        .join("hyperframes")
        .join("bin")
        .join("hyperframes.mjs");
    let candidates = [
        parent.join(&relative),
        parent.join("..").join(&relative),
        parent.join("..").join("hyperframes").join("bin").join("hyperframes.mjs"),
    ];
    let script = candidates.into_iter().find(|candidate|candidate.is_file())
        .ok_or_else(||refused(format!(
            "HyperFrames shim {} was found, but its node_modules/hyperframes/bin/hyperframes.mjs target is missing. This is a stale npm shim; reinstall with npm install -g hyperframes.",
            shim.display()
        )))?;
    let node = resolve_node_runtime().map_err(|error| refused(format!(
        "HyperFrames shim {} was found, but its Node.js runtime could not be resolved: {}",
        shim.display(), error.message
    )))?;
    Ok(CliCommand {
        program: node.executable.clone(),
        prefix: vec![script.to_string_lossy().into_owned()],
        source,
        node_executable: Some(node.executable),
        node_version: Some(node.version),
    })
}

fn direct_cli(program: PathBuf, source: &'static str) -> CliCommand {
    CliCommand {
        program,
        prefix: Vec::new(),
        source,
        node_executable: None,
        node_version: None,
    }
}

fn resolve_cli() -> Result<CliCommand, ApiError> {
    if let Some(configured) = env::var_os("SCENEBUILDER_HYPERFRAMES") {
        let path = PathBuf::from(configured);
        if path.extension().and_then(|ext|ext.to_str()).is_some_and(|ext| ext.eq_ignore_ascii_case("mjs") || ext.eq_ignore_ascii_case("js")) {
            return cli_from_mjs(path, "SCENEBUILDER_HYPERFRAMES");
        }
        if cfg!(windows)
            && path.extension().and_then(|ext|ext.to_str()).is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
        {
            return cli_from_windows_shim(&path, "SCENEBUILDER_HYPERFRAMES");
        }
        if path.is_file() {
            return Ok(direct_cli(path, "SCENEBUILDER_HYPERFRAMES"));
        }
        return Err(refused(format!(
            "SCENEBUILDER_HYPERFRAMES is configured but does not point to a usable file: {}. Set it to hyperframes.cmd, hyperframes.mjs or a native executable.",
            path.display()
        )));
    }

    if cfg!(windows) {
        let mut stale_paths = Vec::new();
        for path in find_all_in_path(&["hyperframes.cmd", "hyperframes.bat"]) {
            match cli_from_windows_shim(&path, "PATH") {
                Ok(cli) => return Ok(cli),
                Err(error) => stale_paths.push(format!("{}: {}", path.display(), error.message)),
            }
        }
        if let Some(path) = find_all_in_path(&["hyperframes.exe"]).into_iter().next() {
            return Ok(direct_cli(path, "PATH"));
        }
        for path in windows_hyperframes_candidates().into_iter().filter(|path| path.is_file()) {
            let source = "Windows npm global install";
            let extension = path.extension().and_then(|value| value.to_str()).unwrap_or("");
            let resolved = if extension.eq_ignore_ascii_case("cmd") || extension.eq_ignore_ascii_case("bat") {
                cli_from_windows_shim(&path, source)
            } else if extension.eq_ignore_ascii_case("mjs") || extension.eq_ignore_ascii_case("js") {
                cli_from_mjs(path.clone(), source)
            } else {
                Ok(direct_cli(path.clone(), source))
            };
            match resolved {
                Ok(cli) => return Ok(cli),
                Err(error) => stale_paths.push(format!("{}: {}", path.display(), error.message)),
            }
        }

        let node = match resolve_node_runtime() {
            Ok(runtime) => format!("{} ({})", runtime.executable.display(), runtime.version),
            Err(error) => error.message,
        };
        let npm = npm_executable().map(|path| path.display().to_string())
            .unwrap_or_else(|| "not found".to_owned());
        let detail = if stale_paths.is_empty() {
            String::new()
        } else {
            format!(" Detected but unusable HyperFrames entries: {}.", tail(&stale_paths.join("; "), 1800))
        };
        return Err(refused(format!(
            "HyperFrames CLI could not be resolved. Node.js: {node}. npm: {npm}. Searched every PATH entry, configured npm prefixes, %APPDATA%\\npm, %LOCALAPPDATA%\\npm and standard Node.js install folders. If npm is installed, run npm install -g hyperframes; otherwise set SCENEBUILDER_HYPERFRAMES to the installed CLI entrypoint. Scene Builder does not install packages or modify global PATH.{detail}"
        )));
    }

    if let Some(path) = find_in_path(&["hyperframes"]) {
        return Ok(direct_cli(path, "PATH"));
    }

    Err(refused(
        "HyperFrames CLI was not found. Install Node.js 22.19.0 or newer and run npm install -g hyperframes. The Scene Builder MCP integration uses your local HyperFrames installation; it does not install packages or sign in automatically.",
    ))
}

fn run_cli(arguments: &[String], cwd: &Path, timeout_seconds: u64) -> Result<CliOutput, ApiError> {
    run_cli_internal(arguments,cwd,timeout_seconds,true)
}

fn run_cli_report(arguments: &[String], cwd: &Path, timeout_seconds: u64) -> Result<CliOutput, ApiError> {
    run_cli_internal(arguments,cwd,timeout_seconds,false)
}

fn run_cli_internal(
    arguments: &[String],
    cwd: &Path,
    timeout_seconds: u64,
    fail_on_nonzero: bool,
) -> Result<CliOutput, ApiError> {
    run_cli_controlled(arguments, cwd, timeout_seconds, fail_on_nonzero, None)
}

fn run_cli_controlled(arguments: &[String], cwd: &Path, timeout_seconds: u64,
    fail_on_nonzero: bool, control: Option<&render_jobs::Control>) -> Result<CliOutput, ApiError> {
    let cli = resolve_cli()?;
    run_cli_resolved(&cli, arguments, cwd, timeout_seconds, fail_on_nonzero, control)
}

fn run_cli_resolved(cli: &CliCommand, arguments: &[String], cwd: &Path, timeout_seconds: u64,
    fail_on_nonzero: bool, control: Option<&render_jobs::Control>) -> Result<CliOutput, ApiError> {
    let log_dir = env::temp_dir().join("scene-builder-hyperframes-mcp");
    fs::create_dir_all(&log_dir).map_err(|error| failed(format!("Could not create HyperFrames log directory: {error}")))?;
    let stem = format!("hf-{}",unique_token());
    let stdout_path = log_dir.join(format!("{stem}.out"));
    let stderr_path = log_dir.join(format!("{stem}.err"));
    let stdout_file = File::create(&stdout_path)
        .map_err(|error| failed(format!("Could not create HyperFrames stdout log: {error}")))?;
    let stderr_file = match File::create(&stderr_path) {
        Ok(file) => file,
        Err(error) => {
            drop(stdout_file);
            let _ = fs::remove_file(&stdout_path);
            return Err(failed(format!("Could not create HyperFrames stderr log: {error}")));
        }
    };

    let mut command = background_command(&cli.program);
    command
        .args(&cli.prefix)
        .args(arguments)
        .current_dir(cwd)
        .env("HYPERFRAMES_SKIP_SKILLS","1")
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file));

    #[cfg(unix)]
    { use std::os::unix::process::CommandExt; command.process_group(0); }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            drop(command);
            let _ = fs::remove_file(&stdout_path);
            let _ = fs::remove_file(&stderr_path);
            return Err(refused(format!(
                "Could not start HyperFrames executable {} (resolved from {}): {error}",
                cli.program.display(), cli.source
            )));
        }
    };
    let deadline = Instant::now() + Duration::from_secs(timeout_seconds.max(1));
    let status = loop {
        if let Some(control) = control {
            control.logs(&stdout_path, &stderr_path);
            if control.cancelled() {
                stop_cli_tree(&mut child)?;
                let _ = fs::remove_file(&stdout_path);
                let _ = fs::remove_file(&stderr_path);
                return Err(refused("HyperFrames render was cancelled"));
            }
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(100)),
            Ok(None) => {
                stop_cli_tree(&mut child)?;
                let stderr = fs::read_to_string(&stderr_path).unwrap_or_default();
                let _ = fs::remove_file(&stdout_path);
                let _ = fs::remove_file(&stderr_path);
                return Err(failed(format!(
                    "HyperFrames command timed out after {timeout_seconds}s. {}",
                    tail(&stderr, 2400)
                )));
            }
            Err(error) => {
                stop_cli_tree(&mut child)?;
                let _ = fs::remove_file(&stdout_path);
                let _ = fs::remove_file(&stderr_path);
                return Err(failed(format!("Could not wait for HyperFrames: {error}")));
            }
        }
    };

    let stdout = fs::read_to_string(&stdout_path).unwrap_or_default();
    let stderr = fs::read_to_string(&stderr_path).unwrap_or_default();
    let _ = fs::remove_file(&stdout_path);
    let _ = fs::remove_file(&stderr_path);
    if !status.success() && fail_on_nonzero {
        return Err(failed(format!(
            "HyperFrames exited with {status}. {}",
            tail(if stderr.trim().is_empty() { &stdout } else { &stderr }, 4000)
        )));
    }
    Ok(CliOutput {
        stdout,
        stderr,
        success:status.success(),
        exit_code:status.code()
    })
}

fn stop_cli_tree(child: &mut std::process::Child) -> Result<(), ApiError> {
    let pid=child.id();
    if child.try_wait().map_err(|e|failed(format!("Could not inspect owned HyperFrames process {pid}: {e}")))?.is_some(){return Ok(());}
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let output=Command::new("taskkill").args(["/PID",&pid.to_string(),"/T","/F"])
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW).output()
            .map_err(|e|failed(format!("Could not terminate owned HyperFrames process tree (PID {pid}): {e}")))?;
        if !output.status.success()&&child.try_wait().map_err(|e|failed(e.to_string()))?.is_none(){
            return Err(failed(format!("Could not terminate owned HyperFrames process tree (PID {pid}): {}",tail(&String::from_utf8_lossy(&output.stderr),800))));
        }
    }
    #[cfg(unix)]
    {
        let group=format!("-{pid}");
        let _=Command::new("kill").args(["-TERM","--",&group]).status();
        let grace=Instant::now()+Duration::from_secs(2);
        while Instant::now()<grace{
            if child.try_wait().map_err(|e|failed(e.to_string()))?.is_some(){return Ok(());}
            thread::sleep(Duration::from_millis(25));
        }
        if child.try_wait().map_err(|e|failed(e.to_string()))?.is_none(){
            let output=Command::new("kill").args(["-KILL","--",&group]).output().map_err(|e|failed(e.to_string()))?;
            if !output.status.success()&&child.try_wait().map_err(|e|failed(e.to_string()))?.is_none(){
                return Err(failed(format!("Could not force-stop owned HyperFrames process tree (PID {pid})")));
            }
        }
    }
    let deadline=Instant::now()+Duration::from_secs(5);
    loop{
        if child.try_wait().map_err(|e|failed(format!("Could not verify owned HyperFrames process {pid}: {e}")))?.is_some(){return Ok(());}
        if Instant::now()>=deadline{return Err(failed(format!("Owned HyperFrames process tree (PID {pid}) did not exit after bounded termination")));}
        thread::sleep(Duration::from_millis(25));
    }
}


fn tail(value: &str, maximum: usize) -> String {
    if value.chars().count() <= maximum {
        value.trim().to_owned()
    } else {
        let reversed: String = value.chars().rev().take(maximum).collect();
        reversed.chars().rev().collect::<String>().trim().to_owned()
    }
}

fn parse_json_output(output: &str, label: &str) -> Result<Value, ApiError> {
    let trimmed = output.trim();
    if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
        return Ok(value);
    }
    for line in trimmed.lines().rev() {
        let line = line.trim();
        if (line.starts_with('{') || line.starts_with('['))
            && let Ok(value) = serde_json::from_str::<Value>(line)
        {
            return Ok(value);
        }
    }
    let object_start = trimmed.find('{');
    let array_start = trimmed.find('[');
    let start = match (object_start, array_start) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (Some(a), None) | (None, Some(a)) => Some(a),
        (None, None) => None,
    };
    if let Some(start) = start {
        if let Ok(value) = serde_json::from_str::<Value>(&trimmed[start..]) {
            return Ok(value);
        }
    }
    Err(failed(format!(
        "HyperFrames {label} did not return valid JSON: {}",
        tail(output, 2500)
    )))
}

fn cli_args(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|part| (*part).to_owned()).collect()
}

fn project_view(backend: &mut dyn Backend, path: &str) -> Result<Value, ApiError> {
    backend.call(Request::ProjectGet {
        path: path.to_owned(),
    })
}

fn project_object(view: &Value) -> Result<&Value, ApiError> {
    view.get("project")
        .ok_or_else(|| failed("Scene Builder did not return the open project document"))
}

fn active_timeline<'a>(project: &'a Value) -> Result<&'a Value, ApiError> {
    let timelines = project
        .get("timelines")
        .and_then(Value::as_array)
        .ok_or_else(|| failed("The open project has no readable timelines"))?;
    let active_id = project.get("activeTimelineId").and_then(Value::as_str);
    timelines
        .iter()
        .find(|timeline| {
            active_id.is_some()
                && timeline.get("id").and_then(Value::as_str) == active_id
        })
        .or_else(|| timelines.first())
        .ok_or_else(|| failed("The open project has no active timeline"))
}

fn timeline_video_settings(view: &Value) -> Option<&Value> {
    let project = view.get("project")?;
    active_timeline(project).ok()?.get("video")
}

fn project_dimensions(view: &Value) -> (u32, u32) {
    let video = timeline_video_settings(view);
    let width = video.and_then(|item| item.get("width")).and_then(Value::as_u64).unwrap_or(1920) as u32;
    let height = video.and_then(|item| item.get("height")).and_then(Value::as_u64).unwrap_or(1080) as u32;
    (width.max(2), height.max(2))
}

fn project_fps(view: &Value) -> String {
    let video = timeline_video_settings(view);
    let numerator = video.and_then(|item| item.get("rateNum")).and_then(Value::as_i64).unwrap_or(30);
    let denominator = video.and_then(|item| item.get("rateDen")).and_then(Value::as_i64).unwrap_or(1).max(1);
    if denominator == 1 { numerator.to_string() } else { format!("{numerator}/{denominator}") }
}

fn project_color_space(view: &Value) -> &str {
    timeline_video_settings(view)
        .and_then(|video|video.get("colorSpace"))
        .and_then(Value::as_str)
        .unwrap_or("sdr")
}


fn sync_root_settings(workspace: &Path, view: &Value) -> Result<(), ApiError> {
    let index = checked_workspace_file("index.html",workspace)?;
    let source = fs::read_to_string(&index)
        .map_err(|error|failed(format!("Could not read HyperFrames index.html: {error}")))?;
    let (root_start,root_end,_) = find_root(&source)
        .ok_or_else(||failed("HyperFrames index.html has no complete #root element"))?;
    let (width,height) = project_dimensions(view);
    let fps = project_fps(view);
    let mut root_tag = source[root_start..root_end].to_owned();
    root_tag = set_attribute(&root_tag,"data-width",&width.to_string());
    root_tag = set_attribute(&root_tag,"data-height",&height.to_string());
    root_tag = set_attribute(&root_tag,"data-fps",&fps);
    if root_tag.as_str() != &source[root_start..root_end] {
        let updated = format!("{}{}{}",&source[..root_start],root_tag,&source[root_end..]);
        write_atomic(&index,&updated)?;
    }
    Ok(())
}

fn remove_starter_title(source: &str) -> String {
    let Some((_, root_end, root_close)) = find_root(source) else { return source.to_owned(); };
    let lower = source.to_ascii_lowercase();
    let mut cursor = root_end;
    while cursor < root_close {
        let Some(relative) = lower[cursor..root_close].find("<h1") else { break; };
        let open = cursor + relative;
        if !lower.as_bytes().get(open + 3).is_some_and(|byte| byte.is_ascii_whitespace() || *byte == b'>') {
            cursor = open + 3;
            continue;
        }
        let Some(end) = tag_end(source, open) else { break; };
        if attribute(&source[open..end], "id").as_deref() == Some("title") {
            if let Some(close) = lower[end..root_close].find("</h1>") {
                let after = end + close + 5;
                return format!("{}{}", &source[..open], &source[after..]);
            }
        }
        cursor = end;
    }
    source.to_owned()
}

fn transparent_root_style(source: &str) -> String {
    const MARKER: &str = "scene-builder-hyperframes-overlay-root";
    const STYLE: &str = "<style id=\"scene-builder-hyperframes-overlay-root\">html,body,#root{background:transparent!important;background-color:transparent!important}html,body{margin:0;padding:0}</style>";
    let lower = source.to_ascii_lowercase();
    if lower.contains(MARKER) { return source.to_owned(); }
    if let Some(position) = lower.find("</head>") {
        format!("{}{}{}", &source[..position], STYLE, &source[position..])
    } else {
        format!("{}{}", STYLE, source)
    }
}

fn prepare_fresh_workspace(workspace: &Path, transparent_overlay: bool) -> Result<(), ApiError> {
    let index = checked_workspace_file("index.html", workspace)?;
    let source = fs::read_to_string(&index)
        .map_err(|error| failed(format!("Could not read fresh HyperFrames index.html: {error}")))?;
    // Remove only the known generated starter title. This function is called
    // exclusively after a successful fresh init; reopening an existing
    // workspace never rewrites authored HTML.
    let without_title = remove_starter_title(&source);
    let prepared = if transparent_overlay {
        transparent_root_style(&without_title)
    } else {
        without_title
    };
    if prepared != source {
        write_atomic(&index, &prepared)?;
    }
    Ok(())
}

fn resolution_name(width: u32, height: u32) -> &'static str {
    if width >= 3840 && height >= 2160 {
        if width >= height { "landscape-4k" } else { "portrait-4k" }
    } else if width >= 2160 && height >= 3840 {
        "portrait-4k"
    } else if width >= 2560 && height >= 1440 {
        if width >= height { "landscape-1440p" } else { "portrait-1440p" }
    } else if width >= 1440 && height >= 2560 {
        "portrait-1440p"
    } else if width == height {
        "square"
    } else if height > width {
        "portrait"
    } else {
        "landscape"
    }
}

fn canonical_project(path: &str) -> Result<PathBuf, ApiError> {
    let canonical = fs::canonicalize(path)
        .map_err(|error| failed(format!("Could not resolve the open Scene Builder project folder: {error}")))?;
    if !canonical.is_dir() {
        return Err(invalid("Scene Builder project path must be a directory"));
    }
    Ok(canonical)
}

fn workspace_path(project_root: &Path) -> Result<PathBuf, ApiError> {
    let workspace = project_root.join(WORKSPACE_NAME);
    match fs::symlink_metadata(&workspace) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err(refused(format!(
                    "Refusing to use a non-directory or symbolic-link HyperFrames workspace: {}",
                    workspace.display()
                )));
            }
            let canonical = fs::canonicalize(&workspace)
                .map_err(|error| failed(format!("Could not resolve the HyperFrames workspace: {error}")))?;
            if !canonical.starts_with(project_root) {
                return Err(refused("The HyperFrames workspace resolves outside the Scene Builder project"));
            }
            Ok(canonical)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(workspace),
        Err(error) => Err(failed(format!("Could not inspect the HyperFrames workspace: {error}"))),
    }
}

fn ensure_workspace(project_root: &Path, view: &Value) -> Result<PathBuf, ApiError> {
    ensure_workspace_mode(project_root, view, true).map(|(workspace, _)| workspace)
}

fn ensure_workspace_mode(project_root: &Path, view: &Value, transparent_overlay: bool) -> Result<(PathBuf, bool), ApiError> {
    let workspace = workspace_path(project_root)?;
    if !workspace.exists() {
        match fs::create_dir(&workspace) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => {
                return Err(failed(format!(
                    "Could not create the HyperFrames workspace {}: {error}",
                    workspace.display()
                )));
            }
        }
    }
    let workspace = workspace_path(project_root)?;
    let index = workspace.join("index.html");
    if index.is_file() {
        sync_root_settings(&workspace,view)?;
        return Ok((workspace, false));
    }
    if workspace.exists() {
        let empty = fs::read_dir(&workspace)
            .map_err(|error| failed(format!("Could not inspect HyperFrames workspace: {error}")))?
            .next()
            .is_none();
        if !empty {
            return Err(refused(format!(
                "The HyperFrames folder exists but has no index.html. It was left untouched: {}",
                workspace.display()
            )));
        }
    }
    let (width, height) = project_dimensions(view);
    let resolution = resolution_name(width, height);
    let args = vec![
        "init".to_owned(),
        workspace.to_string_lossy().into_owned(),
        "--non-interactive".to_owned(),
        "--skip-skills".to_owned(),
        "--resolution".to_owned(),
        resolution.to_owned(),
    ];
    run_cli(&args, project_root, 600)?;
    if !index.is_file() {
        return Err(failed(format!(
            "HyperFrames init completed but did not create index.html in {}",
            workspace.display()
        )));
    }
    prepare_fresh_workspace(&workspace, transparent_overlay)?;
    let workspace = workspace_path(project_root)?;
    sync_root_settings(&workspace,view)?;
    Ok((workspace, true))
}

fn require_revision(view: &Value, expected: &str) -> Result<(), ApiError> {
    let project = project_object(view)?;
    let actual = production::revision(project);
    if actual != expected {
        return Err(refused(format!(
            "The Scene Builder project changed. Expected revision {expected}, current revision {actual}. Read the project again before continuing."
        )));
    }
    Ok(())
}

fn project(args: Value, backend: &mut dyn Backend) -> Result<Value, ApiError> {
    let path = string_arg(&args, "path")?;
    let view = project_view(backend, path)?;
    let project = project_object(&view)?;
    let root = canonical_project(path)?;
    let transparent_overlay = args.get("transparentOverlay").and_then(Value::as_bool).unwrap_or(true);
    let (workspace, initialized) = ensure_workspace_mode(&root, &view, transparent_overlay)?;
    let (width, height) = project_dimensions(&view);
    let timeline = active_timeline(project)?;
    let duration = timeline
        .get("clips")
        .and_then(Value::as_array)
        .map(|clips| {
            clips.iter().fold(0.0_f64, |end, clip| {
                let start = clip.get("start").and_then(Value::as_f64).unwrap_or(0.0);
                let span = clip.get("duration").and_then(Value::as_f64).unwrap_or(0.0);
                end.max(start + span)
            })
        })
        .unwrap_or(0.0);
    Ok(json!({
        "ok":true,
        "workspace":workspace.to_string_lossy(),
        "resolution":resolution_name(width,height),
        "width":width,
        "height":height,
        "frameRate":project_fps(&view),
        "colorSpace":project_color_space(&view),
        "timelineDuration":duration,
        "workspaceInitialized":initialized,
        "workspaceMode":if initialized {
            if transparent_overlay { "transparent-overlay" } else { "scene" }
        } else {
            "existing-preserved"
        },
        "revision":production::revision(project),
        "mcp":"existing Scene Builder MCP",
        "separateMcpServer":false,
        "finalRenderer":"Scene Builder existing GPU renderer"
    }))
}

fn context(args: Value, backend: &mut dyn Backend) -> Result<Value, ApiError> {
    let path = string_arg(&args, "path")?;
    let view = project_view(backend, path)?;
    let project = project_object(&view)?;
    let timeline = active_timeline(project)?;
    let media = project
        .get("media")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let offset = args.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
    let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(DEFAULT_PAGE_SIZE as u64) as usize;
    let clips = timeline
        .get("clips")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let media_summary: Vec<Value> = media.iter().map(|item| {
        json!({
            "id":item.get("id"),
            "name":item.get("name"),
            "path":item.get("path"),
            "kind":item.get("kind"),
            "duration":item.get("duration"),
            "width":item.get("width"),
            "height":item.get("height"),
            "hasAudio":item.get("hasAudio"),
            "videoCodec":item.get("videoCodec")
        })
    }).collect();
    let end = offset.saturating_add(limit).min(clips.len());
    let page = if offset < clips.len() { &clips[offset..end] } else { &[] };
    let (width, height) = project_dimensions(&view);
    let tracks = timeline.get("tracks").and_then(Value::as_array).cloned().unwrap_or_default();
    let clips_summary: Vec<Value> = page.iter().map(|clip| {
        let media_id = clip.get("mediaId").and_then(Value::as_str);
        let media_item = media.iter().find(|item| item.get("id").and_then(Value::as_str) == media_id);
        json!({
            "id":clip.get("id"),
            "name":clip.get("name"),
            "mediaId":media_id,
            "mediaName":media_item.and_then(|item|item.get("name")),
            "mediaPath":media_item.and_then(|item|item.get("path")),
            "kind":clip.get("kind").or_else(||media_item.and_then(|item|item.get("kind"))),
            "trackId":clip.get("trackId"),
            "start":clip.get("start"),
            "duration":clip.get("duration"),
            "sourceStart":clip.get("sourceStart"),
            "playbackRate":clip.get("speed"),
            "hasAudio":media_item.and_then(|item|item.get("hasAudio"))
        })
    }).collect();
    Ok(json!({
        "ok":true,
        "revision":production::revision(project),
        "activeTimelineId":project.get("activeTimelineId"),
        "video":{"width":width,"height":height,"frameRate":project_fps(&view),"colorSpace":project_color_space(&view)},
        "tracks":tracks,
        "editableTrackIds":view.get("editableTrackIds"),
        "media":media_summary,
        "clips":clips_summary,
        "offset":offset,
        "limit":limit,
        "totalClips":clips.len(),
        "nextOffset":if end < clips.len() {Some(end)} else {None}
    }))
}

fn safe_filename(value: &str) -> String {
    let basename = Path::new(value)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("media");
    let sanitized: String = basename
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '.' | '-' | '_') {
                character
            } else {
                '_'
            }
        })
        .collect();
    if sanitized.len() <= 96 {
        return if sanitized.is_empty() { "media".to_owned() } else { sanitized };
    }
    let extension = Path::new(&sanitized).extension().and_then(|value|value.to_str())
        .map(|value|format!(".{}",value.chars().take(16).collect::<String>()))
        .unwrap_or_default();
    let stem = Path::new(&sanitized).file_stem().and_then(|value|value.to_str()).unwrap_or("media");
    let max_stem = 96usize.saturating_sub(extension.len());
    let shortened: String = stem.chars().take(max_stem).collect();
    if shortened.is_empty() { format!("media{extension}") } else { format!("{shortened}{extension}") }
}

fn validate_unique_clip_ids(values: &[Value]) -> Result<(), ApiError> {
    let mut seen = std::collections::HashSet::new();
    for value in values {
        let id = value.as_str().ok_or_else(||invalid("Every clipId must be a string"))?;
        if id.trim().is_empty() {
            return Err(invalid("clipIds must not contain empty values"));
        }
        if !seen.insert(id) {
            return Err(invalid(format!("clipIds contains duplicate ID {id:?}")));
        }
    }
    Ok(())
}

fn prepare_sources(args: Value, backend: &mut dyn Backend) -> Result<Value, ApiError> {
    let path = string_arg(&args, "path")?;
    let expected = string_arg(&args, "expectedRevision")?;
    let clip_ids = args
        .get("clipIds")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("clipIds must be an array"))?;
    if clip_ids.is_empty() || clip_ids.len() > MAX_SOURCE_CLIPS {
        return Err(invalid(format!("clipIds must contain 1 to {MAX_SOURCE_CLIPS} items")));
    }
    validate_unique_clip_ids(clip_ids)?;
    let view = project_view(backend, path)?;
    require_revision(&view, expected)?;
    let project = project_object(&view)?;
    let timeline = active_timeline(project)?;
    let clips = timeline.get("clips").and_then(Value::as_array).cloned().unwrap_or_default();
    let media = project.get("media").and_then(Value::as_array).cloned().unwrap_or_default();
    let root = canonical_project(path)?;
    let workspace = ensure_workspace(&root, &view)?;
    let assets = checked_workspace_dir("assets",&workspace)?;

    let mut copied: Vec<Value> = Vec::new();
    for clip_value in clip_ids {
        let clip_id = clip_value.as_str().ok_or_else(|| invalid("Every clipId must be a string"))?;
        let clip = clips
            .iter()
            .find(|clip| clip.get("id").and_then(Value::as_str) == Some(clip_id))
            .ok_or_else(|| invalid(format!("Clip {clip_id:?} is not on the active timeline")))?;
        let media_id = clip.get("mediaId").and_then(Value::as_str)
            .ok_or_else(|| invalid(format!("Clip {clip_id:?} has no source media")))?;
        let item = media.iter()
            .find(|item| item.get("id").and_then(Value::as_str) == Some(media_id))
            .ok_or_else(|| failed(format!("Source media {media_id:?} is missing from the project bin")))?;
        let kind = item.get("kind").and_then(Value::as_str).unwrap_or("unknown");
        if !matches!(kind, "video" | "image" | "audio") {
            return Err(invalid(format!("Source {media_id:?} has unsupported kind {kind:?}")));
        }
        let source_text = item.get("path").and_then(Value::as_str)
            .ok_or_else(|| failed(format!("Source media {media_id:?} has no file path")))?;
        let source_candidate = PathBuf::from(source_text);
        let source_candidate = if source_candidate.is_absolute() { source_candidate } else { root.join(source_candidate) };
        let source = fs::canonicalize(&source_candidate)
            .map_err(|error| failed(format!("Could not resolve source media {}: {error}",source_candidate.display())))?;
        if !source.is_file() {
            return Err(failed(format!("Source media file is missing: {}", source.display())));
        }
        let name = item.get("name").and_then(Value::as_str).unwrap_or("media");
        let filename = format!("{}-{}", safe_filename(media_id), safe_filename(name));
        let mut target = assets.join(&filename);
        let mut reuse_existing = false;
        if fs::symlink_metadata(&target).is_ok() {
            reject_symlink_file(&target)?;
            reuse_existing = files_equal(&source,&target)?;
            if !reuse_existing {
                let stem = Path::new(&filename).file_stem().and_then(|v|v.to_str()).unwrap_or("media");
                let extension = Path::new(&filename).extension().and_then(|v|v.to_str()).unwrap_or("");
                let suffix = if extension.is_empty() { String::new() } else { format!(".{extension}") };
                let fingerprint = file_fingerprint(&source)?;
                let mut collision = 0u32;
                loop {
                    let suffix_id = if collision == 0 {
                        format!("{fingerprint:016x}")
                    } else {
                        format!("{fingerprint:016x}-{collision}")
                    };
                    let candidate = assets.join(format!("{stem}-{suffix_id}{suffix}"));
                    if fs::symlink_metadata(&candidate).is_ok() {
                        reject_symlink_file(&candidate)?;
                        if files_equal(&source,&candidate)? {
                            target = candidate;
                            reuse_existing = true;
                            break;
                        }
                        collision = collision.saturating_add(1);
                    } else {
                        target = candidate;
                        break;
                    }
                }
            }
        }
        let storage_mode = if reuse_existing {
            "reused"
        } else {
            link_or_copy_new_file(&source,&target)?
        };
        let size = fs::metadata(&target).map(|meta| meta.len()).unwrap_or(0);
        copied.push(json!({
            "clipId":clip_id,
            "mediaId":media_id,
            "trackId":clip.get("trackId"),
            "name":name,
            "kind":kind,
            "relativePath":format!("assets/{}",target.file_name().and_then(|v|v.to_str()).unwrap_or("media")),
            "storageMode":storage_mode,
            "sizeBytes":size,
            "timelineStart":clip.get("start"),
            "duration":clip.get("duration"),
            "sourceStart":clip.get("sourceStart"),
            "playbackRate":clip.get("speed")
        }));
    }
    Ok(json!({
        "ok":true,
        "workspace":workspace.to_string_lossy(),
        "sources":copied,
        "note":"Existing project media is hard-linked into HyperFrames/assets when the filesystem allows it; cross-volume or unsupported links use an automatic portable copy. Originals are never moved or modified. Use each relativePath in the HyperFrames HTML."
    }))
}

fn catalog(args: Value, backend: &mut dyn Backend) -> Result<Value, ApiError> {
    let path = string_arg(&args, "path")?;
    let view = project_view(backend, path)?;
    let root = canonical_project(path)?;
    let workspace = workspace_path(&root)?;
    let cwd = if workspace.join("index.html").is_file() { workspace } else { root };
    let mut command = vec!["catalog".to_owned(), "--json".to_owned()];
    if let Some(query) = args.get("query").and_then(Value::as_str) {
        command.extend(["--query".to_owned(), query.to_owned()]);
    }
    if let Some(tag) = args.get("tag").and_then(Value::as_str) {
        command.extend(["--tag".to_owned(), tag.to_owned()]);
    }
    if let Some(kind) = args.get("type").and_then(Value::as_str) {
        command.extend(["--type".to_owned(), kind.to_owned()]);
    }
    let output = run_cli(&command, &cwd, 300)?;
    let mut payload = parse_json_output(&output.stdout, "catalog")?;
    let total_items = array_in_payload(&payload).map(Vec::len).unwrap_or(0);
    let limit = args.get("limit").and_then(Value::as_u64)
        .map(|value|value as usize)
        .unwrap_or(DEFAULT_CATALOG_LIMIT);
    if let Some(rows) = payload.as_array_mut() {
        rows.truncate(limit);
    } else if let Some(rows) = payload.get_mut("items").and_then(Value::as_array_mut) {
        rows.truncate(limit);
    } else if let Some(rows) = payload.get_mut("results").and_then(Value::as_array_mut) {
        rows.truncate(limit);
    } else if let Some(rows) = payload.get_mut("catalog").and_then(Value::as_array_mut) {
        rows.truncate(limit);
    }
    let _ = view;
    Ok(json!({
        "ok":true,
        "catalog":payload,
        "limit":limit,
        "totalItems":total_items,
        "truncated":total_items>limit,
        "stderr":tail(&output.stderr,1200),
        "registry":"official HyperFrames registry"
    }))
}

fn array_in_payload(payload: &Value) -> Option<&Vec<Value>> {
    payload
        .as_array()
        .or_else(|| payload.get("items").and_then(Value::as_array))
        .or_else(|| payload.get("results").and_then(Value::as_array))
        .or_else(|| payload.get("catalog").and_then(Value::as_array))
}

fn add_item(args: Value, backend: &mut dyn Backend) -> Result<Value, ApiError> {
    let path = string_arg(&args, "path")?;
    let item_name = string_arg(&args, "item")?;
    if !safe_slug(item_name) {
        return Err(invalid("Registry item names must use lowercase letters, numbers and hyphens"));
    }
    let start = number_arg(&args, "start").unwrap_or(0.0);
    let requested_duration = number_arg(&args, "duration");
    let track_index = args.get("trackIndex").and_then(Value::as_u64).unwrap_or(0) as u32;
    validate_span(start, requested_duration.unwrap_or(1.0))?;
    let view = project_view(backend, path)?;
    let project = project_object(&view)?;
    let timeline = active_timeline(project)?;
    let root = canonical_project(path)?;
    let workspace = ensure_workspace(&root, &view)?;

    let mut add_args = vec![
        "add".to_owned(),
        item_name.to_owned(),
        "--dir".to_owned(),
        workspace.to_string_lossy().into_owned(),
        "--no-clipboard".to_owned(),
        "--json".to_owned(),
    ];
    if let Some(variables) = args.get("variables").filter(|value|value.is_object()) {
        add_args.extend(["--vars".to_owned(),variables.to_string()]);
    }
    let add_output = run_cli(&add_args, &workspace, 900)?;
    let payload = parse_json_output(&add_output.stdout, "add")?;
    if payload.get("ok").and_then(Value::as_bool) == Some(false) {
        return Err(failed(format!("HyperFrames could not install {item_name}: {}", tail(&payload.to_string(), 3000))));
    }
    let item_type = payload.get("type").and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_owned();
    if !matches!(item_type.as_str(),"hyperframes:block"|"hyperframes:component") {
        return Err(failed(format!("HyperFrames add returned unsupported registry item type {item_type:?}")));
    }
    let is_block = item_type == "hyperframes:block";
    let mut mounted = false;
    let mut composition_path: Option<String> = None;
    let mut timeline_binding: Option<Value> = None;
    let note;
    if is_block {
        let snippet = payload.get("snippet").and_then(Value::as_str);
        let relative_source = snippet.and_then(|value|attribute(value,"data-composition-src"));
        let composition_id = snippet.and_then(|value|attribute(value,"data-composition-id"));
        let variable_values = snippet.and_then(|value|attribute(value,"data-variable-values"))
            .map(|value|decode_attribute_entities(&value));
        if let (Some(relative_source),Some(composition_id)) = (relative_source,composition_id) {
            if !safe_slug(&composition_id) || composition_id == "root" {
                return Err(invalid(format!(
                    "Registry block {item_name:?} declares an unsupported composition ID {composition_id:?}; its files were installed but not mounted."
                )));
            }
            let installed_path = checked_workspace_file(&relative_source,&workspace)?;
            let relative = installed_path.strip_prefix(&workspace)
                .map_err(|_|refused("Registry composition escaped the HyperFrames workspace"))?
                .to_string_lossy().replace('\\',"/");
            let duration = requested_duration
                .or_else(||snippet.and_then(|value|attribute(value,"data-duration")).and_then(|value|value.parse::<f64>().ok()))
                .unwrap_or(5.0);
            validate_span(start,duration)?;
            let (width,height) = project_dimensions(&view);
            mount_composition(&workspace,&composition_id,&relative,start,duration,track_index,width,height,variable_values.as_deref())?;
            timeline_binding = Some(record_composition_binding(
                &workspace, timeline, &composition_id, &relative, track_index,
                duration, start, args.get("timelineBinding")
            )?);
            mounted = true;
            composition_path = Some(relative);
            note = "Registry block installed and mounted as a native HyperFrames nested composition.";
        } else {
            note = "Registry block installed, but its official paste snippet did not include both data-composition-id and data-composition-src. It was left installed and was not mounted.";
        }
    } else {
        note = "Registry component installed. It is a reusable source snippet; include its installed file in a composition with hyperframes_compose.";
    }
    let native_attachment = if mounted {
        if backend.describe().get("mode").and_then(Value::as_str) == Some("live") {
            match attach_native_source(path, &workspace, &view, backend) {
                Ok(result) => result,
                Err(error) => json!({
                    "attached":false,
                    "error":error.message,
                    "retryTool":"hyperframes_add_source"
                })
            }
        } else {
            json!({
                "attached":false,
                "requiresMode":"live",
                "retryTool":"hyperframes_add_source",
                "message":"Switch to Live MCP and call hyperframes_add_source to attach this editable block to the native monitor."
            })
        }
    } else {
        Value::Null
    };
    let project_revision = native_attachment.get("projectRevision")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| production::revision(project));
    let installed_files = relative_installed_files(&payload,&workspace);
    Ok(json!({
        "ok":true,
        "item":item_name,
        "type":item_type,
        "mounted":mounted,
        "compositionPath":composition_path,
        "timelineBinding":timeline_binding,
        "bindingManifest":"scene-builder-bindings.json",
        "installedFiles":installed_files,
        "install":payload,
        "stderr":tail(&add_output.stderr,1200),
        "projectRevision":project_revision,
        "nativeAttachment":native_attachment,
        "note":note
    }))
}

fn record_composition_binding(
    workspace: &Path,
    timeline: &Value,
    composition_id: &str,
    source: &str,
    track_index: u32,
    composition_duration: f64,
    default_start: f64,
    binding: Option<&Value>,
) -> Result<Value, ApiError> {
    let timeline_id = timeline.get("id").and_then(Value::as_str)
        .ok_or_else(|| failed("The active Scene Builder timeline has no stable ID"))?;
    let number = |name: &str, fallback: f64| {
        binding.and_then(|value| value.get(name)).and_then(Value::as_f64).unwrap_or(fallback)
    };
    let start = number("start", default_start);
    let duration = number("duration", composition_duration);
    let source_offset = number("sourceOffset", 0.0);
    let speed = number("speed", 1.0);
    let opacity = number("opacity", 1.0);
    let scale = number("scale", 1.0);
    let stretch_x = number("stretchX", 1.0);
    let stretch_y = number("stretchY", 1.0);
    let offset_x = number("offsetX", 0.0);
    let offset_y = number("offsetY", 0.0);
    let rotation = number("rotation", 0.0);
    let flip_h = binding.and_then(|value| value.get("flipH")).and_then(Value::as_bool).unwrap_or(false);
    let flip_v = binding.and_then(|value| value.get("flipV")).and_then(Value::as_bool).unwrap_or(false);
    let alpha = binding.and_then(|value| value.get("alpha")).and_then(Value::as_bool).unwrap_or(true);
    let blend = binding.and_then(|value| value.get("blend")).and_then(Value::as_str).unwrap_or("normal");
    let target_track = binding.and_then(|value| value.get("trackId")).and_then(Value::as_str);

    if !start.is_finite() || start < 0.0 || !duration.is_finite() || duration <= 0.0
        || !source_offset.is_finite() || source_offset < 0.0
        || !speed.is_finite() || !(0.1..=4.0).contains(&speed)
        || !opacity.is_finite() || !(0.0..=1.0).contains(&opacity)
        || !scale.is_finite() || !(0.01..=10.0).contains(&scale)
        || !stretch_x.is_finite() || !(0.01..=10.0).contains(&stretch_x)
        || !stretch_y.is_finite() || !(0.01..=10.0).contains(&stretch_y)
        || !offset_x.is_finite() || !(-2.0..=2.0).contains(&offset_x)
        || !offset_y.is_finite() || !(-2.0..=2.0).contains(&offset_y)
        || !rotation.is_finite() || !(-360.0..=360.0).contains(&rotation)
    {
        return Err(invalid("Invalid HyperFrames native timeline binding values"));
    }
    if source_offset + duration * speed > composition_duration + 1e-6 {
        return Err(invalid("sourceOffset + timeline duration × speed exceeds the HyperFrames composition duration"));
    }
    if !matches!(blend, "normal" | "multiply" | "screen" | "add" | "lighten" | "darken") {
        return Err(invalid("Unsupported HyperFrames native blend mode"));
    }
    if let Some(track_id) = target_track {
        let tracks = timeline.get("tracks").and_then(Value::as_array)
            .ok_or_else(|| failed("The active timeline has no readable tracks"))?;
        let track = tracks.iter().find(|track| track.get("id").and_then(Value::as_str) == Some(track_id))
            .ok_or_else(|| invalid(format!("Unknown native timeline trackId {track_id:?}")))?;
        if track.get("visible").and_then(Value::as_bool) == Some(false)
            || track.get("locked").and_then(Value::as_bool) == Some(true)
        {
            return Err(refused("HyperFrames overlay target track must be visible and unlocked"));
        }
        let has_visual_clip = timeline.get("clips").and_then(Value::as_array).is_some_and(|clips| {
            clips.iter().any(|clip| {
                clip.get("trackId").and_then(Value::as_str) == Some(track_id)
                    && matches!(clip.get("kind").and_then(Value::as_str), Some("video" | "image"))
            })
        });
        if !has_visual_clip {
            return Err(invalid("HyperFrames overlay target must contain a native video or image clip"));
        }
    }

    let manifest_path = workspace.join("scene-builder-bindings.json");
    if manifest_path.is_symlink() {
        return Err(refused("Refusing to replace a symlinked HyperFrames binding manifest"));
    }
    let mut manifest = if manifest_path.is_file() {
        let source = fs::read_to_string(&manifest_path)
            .map_err(|error| failed(format!("Could not read HyperFrames binding manifest: {error}")))?;
        let value: Value = serde_json::from_str(&source)
            .map_err(|error| failed(format!("Invalid HyperFrames binding manifest: {error}")))?;
        if value.get("schemaVersion").and_then(Value::as_u64) != Some(1)
            || !value.get("bindings").is_some_and(Value::is_array)
        {
            return Err(refused("Unsupported HyperFrames binding manifest schema"));
        }
        value
    } else {
        json!({"schemaVersion":1,"engine":"HyperFrames","bindings":[]})
    };
    let bindings = manifest.get_mut("bindings").and_then(Value::as_array_mut)
        .ok_or_else(|| failed("HyperFrames binding manifest has no bindings array"))?;
    let existing = bindings.iter().position(|item| {
        item.get("compositionId").and_then(Value::as_str) == Some(composition_id)
    });
    if let Some(index) = existing { bindings.remove(index); }
    if bindings.len() >= 5000 {
        return Err(refused("HyperFrames binding manifest exceeds 5000 compositions"));
    }
    let record = json!({
        "compositionId":composition_id,
        "source":source,
        "timelineId":timeline_id,
        "timelineStart":start,
        "timelineDuration":duration,
        "compositionDuration":composition_duration,
        "sourceOffset":source_offset,
        "speed":speed,
        "trackIndex":track_index,
        "targetTrackId":target_track,
        "targetTrackPolicy":if target_track.is_some() { "explicit" } else { "topmost_visible_video" },
        "opacity":opacity,
        "scale":scale,
        "stretchX":stretch_x,
        "stretchY":stretch_y,
        "offsetX":offset_x,
        "offsetY":offset_y,
        "rotation":rotation,
        "flipH":flip_h,
        "flipV":flip_v,
        "blend":blend,
        "alpha":alpha
    });
    bindings.push(record.clone());
    let bytes = serde_json::to_vec_pretty(&manifest)
        .map_err(|error| failed(format!("Could not serialize HyperFrames binding manifest: {error}")))?;
    let text = String::from_utf8(bytes)
        .map_err(|error| failed(format!("HyperFrames binding manifest UTF-8 error: {error}")))?;
    write_atomic(&manifest_path, &text)?;
    Ok(record)
}

fn native_source_duration(workspace: &Path, timeline: &Value) -> Result<f64, ApiError> {
    let manifest_path = checked_workspace_file("scene-builder-bindings.json", workspace)?;
    let metadata = fs::metadata(&manifest_path)
        .map_err(|error| failed(format!("Could not inspect HyperFrames binding manifest: {error}")))?;
    if metadata.len() > 16 * 1024 * 1024 {
        return Err(refused("HyperFrames binding manifest exceeds the 16 MiB native-preview limit"));
    }
    let source = fs::read_to_string(&manifest_path)
        .map_err(|error| failed(format!("Could not read HyperFrames binding manifest: {error}")))?;
    let manifest: Value = serde_json::from_str(&source)
        .map_err(|error| failed(format!("Invalid HyperFrames binding manifest: {error}")))?;
    if manifest.get("schemaVersion").and_then(Value::as_u64) != Some(1)
        || manifest.get("engine").and_then(Value::as_str) != Some("HyperFrames")
    {
        return Err(refused("Unsupported HyperFrames binding manifest schema"));
    }
    let bindings = manifest.get("bindings").and_then(Value::as_array)
        .ok_or_else(|| failed("HyperFrames binding manifest has no bindings array"))?;
    if bindings.is_empty() || bindings.len() > 64 {
        return Err(refused("Native HyperFrames preview requires 1–64 composition bindings per workspace"));
    }
    let timeline_id = timeline.get("id").and_then(Value::as_str)
        .ok_or_else(|| failed("The active Scene Builder timeline has no stable ID"))?;
    let mut seen = std::collections::HashSet::new();
    let mut end = 0.0_f64;
    for (index, binding) in bindings.iter().enumerate() {
        let composition_id = binding.get("compositionId").and_then(Value::as_str)
            .ok_or_else(|| invalid(format!("bindings[{index}] is missing compositionId")))?;
        if !safe_slug(composition_id) || composition_id == "root" || !seen.insert(composition_id) {
            return Err(invalid(format!("bindings[{index}] has an invalid or duplicate compositionId")));
        }
        if binding.get("timelineId").and_then(Value::as_str) != Some(timeline_id) {
            return Err(refused(format!("HyperFrames composition {composition_id} belongs to a different native timeline")));
        }
        let source = binding.get("source").and_then(Value::as_str)
            .filter(|source| !source.is_empty() && !source.contains('\\'))
            .ok_or_else(|| invalid(format!("HyperFrames composition {composition_id} has an invalid source path")))?;
        let source_path = Path::new(source);
        if source_path.is_absolute() || source_path.components().any(|part| {
            matches!(part, std::path::Component::ParentDir | std::path::Component::RootDir | std::path::Component::Prefix(_))
        }) {
            return Err(refused(format!("HyperFrames composition {composition_id} source escapes its workspace")));
        }
        checked_workspace_file(source, workspace)?;
        let number = |key: &str, fallback: f64, min: f64, max: f64| -> Result<f64, ApiError> {
            let value = match binding.get(key) {
                None => fallback,
                Some(value) => value.as_f64()
                    .ok_or_else(|| invalid(format!("HyperFrames composition {composition_id} has a nonnumeric {key}")))?,
            };
            if !value.is_finite() || !(min..=max).contains(&value) {
                return Err(invalid(format!("HyperFrames composition {composition_id} has an invalid {key}")));
            }
            Ok(value)
        };
        let timeline_start = number("timelineStart", 0.0, 0.0, 86400.0)?;
        let duration = number("timelineDuration", 0.0, 0.000001, 86400.0)?;
        let composition_duration = number("compositionDuration", 0.0, 0.000001, 86400.0)?;
        let source_offset = number("sourceOffset", 0.0, 0.0, 86400.0)?;
        let speed = number("speed", 1.0, 0.1, 4.0)?;
        if source_offset + duration * speed > composition_duration + 1e-6 {
            return Err(invalid(format!("HyperFrames composition {composition_id} exceeds its source duration")));
        }
        let binding_end = timeline_start + duration;
        if !binding_end.is_finite() || binding_end > 86400.0 {
            return Err(invalid(format!("HyperFrames composition {composition_id} exceeds native timeline bounds")));
        }
        if !binding.get("trackIndex").and_then(Value::as_u64).is_some_and(|value| value <= 1024) {
            return Err(invalid(format!("HyperFrames composition {composition_id} has an invalid trackIndex")));
        }
        if binding.get("alpha").and_then(Value::as_bool) != Some(true) {
            return Err(invalid(format!("HyperFrames composition {composition_id} requires straight-alpha output")));
        }
        let blend = binding.get("blend").and_then(Value::as_str).unwrap_or("normal");
        if !matches!(blend, "normal" | "multiply" | "screen" | "add" | "lighten" | "darken") {
            return Err(invalid(format!("HyperFrames composition {composition_id} has an unsupported blend mode")));
        }
        for (key, fallback, min, max) in [
            ("opacity", 1.0, 0.0, 1.0),
            ("scale", 1.0, 0.01, 10.0),
            ("stretchX", 1.0, 0.01, 10.0),
            ("stretchY", 1.0, 0.01, 10.0),
            ("offsetX", 0.0, -2.0, 2.0),
            ("offsetY", 0.0, -2.0, 2.0),
            ("rotation", 0.0, -360.0, 360.0),
        ] {
            let _ = number(key, fallback, min, max)?;
        }
        if binding.get("flipH").is_some_and(|value| !value.is_boolean())
            || binding.get("flipV").is_some_and(|value| !value.is_boolean())
        {
            return Err(invalid(format!("HyperFrames composition {composition_id} has invalid flip flags")));
        }
        let tracks = timeline.get("tracks").and_then(Value::as_array)
            .ok_or_else(|| failed("The active timeline has no readable tracks"))?;
        let clips = timeline.get("clips").and_then(Value::as_array)
            .ok_or_else(|| failed("The active timeline has no readable clips"))?;
        let has_visual_clip = |track_id: &str| clips.iter().any(|clip| {
            clip.get("trackId").and_then(Value::as_str) == Some(track_id)
                && matches!(clip.get("kind").and_then(Value::as_str), Some("video" | "image"))
        });
        let is_locked = |track: &Value| {
            // Track::extra is flattened by serde in the project snapshot.
            track.get("locked").and_then(Value::as_bool) == Some(true)
        };
        match binding.get("targetTrackId") {
            None | Some(Value::Null) => {
                let topmost = tracks.iter().rev().find(|track| {
                    track.get("visible").and_then(Value::as_bool).unwrap_or(true)
                        && track.get("id").and_then(Value::as_str).is_some_and(|track_id| has_visual_clip(track_id))
                }).ok_or_else(|| invalid("HyperFrames native preview requires a visible native video/image track"))?;
                if is_locked(topmost) {
                    return Err(refused("The topmost visible native video/image track is locked; specify another visible, unlocked trackId"));
                }
            }
            Some(Value::String(track_id)) if !track_id.is_empty() => {
                let track = tracks.iter().find(|track| track.get("id").and_then(Value::as_str) == Some(track_id.as_str()))
                    .ok_or_else(|| invalid(format!("HyperFrames composition {composition_id} targets an unknown track")))?;
                if !track.get("visible").and_then(Value::as_bool).unwrap_or(true) || is_locked(track)
                    || !has_visual_clip(track_id)
                {
                    return Err(refused(format!("HyperFrames composition {composition_id} target must be a visible, unlocked video/image track")));
                }
            }
            _ => return Err(invalid(format!("HyperFrames composition {composition_id} has an invalid targetTrackId"))),
        }
        end = end.max(binding_end);
    }
    if end < 0.25 { Ok(0.25) } else { Ok(end) }
}

fn native_source_clip_id(project: &Value, workspace: &str) -> Option<String> {
    let timeline = active_timeline(project).ok()?;
    timeline.get("clips")?.as_array()?.iter().find(|clip| {
        // Clip::extra is flattened by serde in the project snapshot.
        clip.get("kind").and_then(Value::as_str) == Some("layer")
            && clip.get("hyperframesWorkspace").and_then(Value::as_str) == Some(workspace)
    }).and_then(|clip| clip.get("id").and_then(Value::as_str)).map(str::to_owned)
}

fn attach_native_source(
    path: &str,
    workspace: &Path,
    view: &Value,
    backend: &mut dyn Backend,
) -> Result<Value, ApiError> {
    let project = project_object(view)?;
    let timeline = active_timeline(project)?;
    let duration = native_source_duration(workspace, timeline)?;
    let workspace_text = workspace.to_str()
        .ok_or_else(|| invalid("HyperFrames workspace path is not valid Unicode"))?;
    let expected_revision = production::revision(project);
    let existing_id = native_source_clip_id(project, workspace_text);
    let reply = backend.call(Request::HyperFramesAddSource {
        path: path.to_owned(),
        workspace: workspace_text.to_owned(),
        expected_revision,
        start: 0.0,
        duration,
        source_start: 0.0,
        speed: 1.0,
    })?;
    let result_project = reply.get("project")
        .ok_or_else(|| failed("Native HyperFrames attachment returned no project snapshot"))?;
    let source_clip_id = native_source_clip_id(result_project, workspace_text)
        .ok_or_else(|| failed("Native HyperFrames attachment returned no matching source clip"))?;
    let source_track_id = active_timeline(result_project)?
        .get("clips").and_then(Value::as_array)
        .and_then(|clips| clips.iter().find(|clip| {
            clip.get("id").and_then(Value::as_str) == Some(source_clip_id.as_str())
        }))
        .and_then(|clip| clip.get("trackId")).and_then(Value::as_str)
        .ok_or_else(|| failed("Native HyperFrames attachment returned no source track"))?;
    Ok(json!({
        "attached":true,
        "sourceClipId":source_clip_id,
        "sourceTrackId":source_track_id,
        "reused":existing_id.is_some(),
        "workspace":workspace_text,
        "start":0.0,
        "duration":duration,
        "projectRevision":production::revision(result_project)
    }))
}

fn add_source(args: Value, backend: &mut dyn Backend) -> Result<Value, ApiError> {
    let path = string_arg(&args, "path")?;
    let view = project_view(backend, path)?;
    let root = canonical_project(path)?;
    let workspace = workspace_path(&root)?;
    if !workspace.is_dir() {
        return Err(refused("HyperFrames workspace is unavailable; run hyperframes_project first"));
    }
    checked_workspace_file("index.html", &workspace)?;
    attach_native_source(path, &workspace, &view, backend)
}

fn compose(args: Value, backend: &mut dyn Backend) -> Result<Value, ApiError> {
    let path = string_arg(&args, "path")?;
    let composition_id = string_arg(&args, "compositionId")?;
    let html = string_arg(&args, "html")?;
    let start = number_arg(&args, "start").unwrap_or(0.0);
    let duration = number_arg(&args, "duration").ok_or_else(|| invalid("duration is required"))?;
    let track_index = args.get("trackIndex").and_then(Value::as_u64).unwrap_or(0) as u32;
    let replace_existing = args.get("replaceExisting").and_then(Value::as_bool).unwrap_or(false);
    validate_span(start, duration)?;
    if !safe_slug(composition_id) || composition_id == "root" {
        return Err(invalid("compositionId must be a lowercase kebab-case ID other than the reserved root ID"));
    }
    if html.len() > MAX_HTML_BYTES {
        return Err(invalid(format!("HTML exceeds the {MAX_HTML_BYTES}-byte limit")));
    }

    let view = project_view(backend, path)?;
    let root = canonical_project(path)?;
    let workspace = ensure_workspace(&root, &view)?;
    let project = project_object(&view)?;
    let timeline = active_timeline(project)?;
    let (width,height) = project_dimensions(&view);
    let compositions = checked_workspace_dir("compositions",&workspace)?;
    let file = compositions.join(format!("{composition_id}.html"));

    let prepared = prepare_composition_html(html, composition_id, duration, width, height, &project_fps(&view))?;
    if file.exists() && !replace_existing {
        return Err(refused(format!(
            "Composition {} already exists. Set replaceExisting=true to replace it.",
            file.display()
        )));
    }
    if replace_existing {
        write_atomic(&file, &prepared)?;
    } else {
        write_exclusive(&file, &prepared)?;
    }
    let relative = format!("compositions/{composition_id}.html");
    mount_composition(&workspace,composition_id,&relative,start,duration,track_index,width,height,None)?;
    let binding = record_composition_binding(
        &workspace, timeline, composition_id, &relative, track_index,
        duration, start, args.get("timelineBinding")
    )?;
    let native_attachment = if backend.describe().get("mode").and_then(Value::as_str) == Some("live") {
        match attach_native_source(path, &workspace, &view, backend) {
            Ok(result) => result,
            Err(error) => json!({
                "attached":false,
                "error":error.message,
                "retryTool":"hyperframes_add_source"
            })
        }
    } else {
        json!({
            "attached":false,
            "requiresMode":"live",
            "retryTool":"hyperframes_add_source",
            "message":"Switch to Live MCP and call hyperframes_add_source to attach this editable workspace to the native monitor."
        })
    };
    Ok(json!({
        "ok":true,
        "compositionId":composition_id,
        "compositionPath":relative,
        "mounted":true,
        "start":start,
        "duration":duration,
        "trackIndex":track_index,
        "timelineBinding":binding,
        "bindingManifest":"scene-builder-bindings.json",
        "nativeAttachment":native_attachment,
        "resolution":{"width":width,"height":height},
        "workspace":workspace.to_string_lossy()
    }))
}

fn prepare_composition_html(
    html: &str,
    composition_id: &str,
    duration: f64,
    width: u32,
    height: u32,
    fps: &str,
) -> Result<String, ApiError> {
    let (open_start, open_end, root_close) = find_root(html)
        .ok_or_else(|| invalid("Composition HTML must contain a complete <div id=\"root\"> element"))?;
    let (template_open,template_close) = find_template_bounds(html)
        .ok_or_else(||invalid("Nested composition HTML must wrap its #root element in a <template>...</template> element"))?;
    if template_open >= open_start || template_close <= root_close {
        return Err(invalid("The complete #root element must be inside the composition's <template> element"));
    }
    let root_tag = &html[open_start..open_end];
    let actual_id = attribute(root_tag, "data-composition-id")
        .ok_or_else(|| invalid("Composition root is missing data-composition-id"))?;
    if actual_id != composition_id {
        return Err(invalid(format!(
            "Composition root data-composition-id must be {composition_id:?}, not {actual_id:?}"
        )));
    }
    let mut new_tag = root_tag.to_owned();
    new_tag = set_attribute(&new_tag, "data-width", &width.to_string());
    new_tag = set_attribute(&new_tag, "data-height", &height.to_string());
    new_tag = set_attribute(&new_tag, "data-duration", &format_seconds(duration));
    new_tag = set_attribute(&new_tag, "data-fps", fps);
    Ok(format!("{}{}{}", &html[..open_start], new_tag, &html[open_end..]))
}


fn motion_selector(
    object: &serde_json::Map<String, Value>,
    key: &str,
    assertion_index: usize,
) -> Result<String, ApiError> {
    let value = object.get(key).and_then(Value::as_str).map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| invalid(format!("assertions[{assertion_index}].{key} must be a non-empty CSS selector")))?;
    if value.len() > MAX_MOTION_SELECTOR_BYTES {
        return Err(invalid(format!(
            "assertions[{assertion_index}].{key} exceeds {MAX_MOTION_SELECTOR_BYTES} bytes"
        )));
    }
    Ok(value.to_owned())
}

fn build_motion_spec(
    assertions: &Value,
    duration: Option<f64>,
) -> Result<(String, usize), ApiError> {
    let values = assertions.as_array()
        .ok_or_else(|| invalid("assertions must be an array"))?;
    if values.is_empty() {
        return Err(invalid("At least one motion assertion is required"));
    }
    if values.len() > MAX_MOTION_ASSERTIONS {
        return Err(invalid(format!(
            "Motion assertions are limited to {MAX_MOTION_ASSERTIONS} entries"
        )));
    }

    let mut normalized = Vec::with_capacity(values.len());
    for (index, value) in values.iter().enumerate() {
        let object = value.as_object()
            .ok_or_else(|| invalid(format!("assertions[{index}] must be an object")))?;
        let kind = object.get("kind").and_then(Value::as_str)
            .ok_or_else(|| invalid(format!("assertions[{index}].kind must be a string")))?;
        let allowed: &[&str] = match kind {
            "appearsBy" => &["kind", "selector", "bySec"],
            "before" => &["kind", "a", "b"],
            "staysInFrame" => &["kind", "selector"],
            "keepsMoving" => &["kind", "withinSelector", "maxStaticSec"],
            _ => return Err(invalid(format!("assertions[{index}] has unknown motion assertion kind {kind:?}"))),
        };
        if object.keys().any(|key| !allowed.contains(&key.as_str())) {
            return Err(invalid(format!("assertions[{index}] contains unsupported fields for {kind}")));
        }

        let assertion = match kind {
            "appearsBy" => {
                let selector = motion_selector(object, "selector", index)?;
                let by_sec = object.get("bySec").and_then(Value::as_f64)
                    .filter(|value| value.is_finite() && *value >= 0.0)
                    .ok_or_else(|| invalid(format!(
                        "assertions[{index}].bySec must be a finite number greater than or equal to zero"
                    )))?;
                json!({"kind":"appearsBy","selector":selector,"bySec":by_sec})
            }
            "before" => {
                let a = motion_selector(object, "a", index)?;
                let b = motion_selector(object, "b", index)?;
                json!({"kind":"before","a":a,"b":b})
            }
            "staysInFrame" => {
                let selector = motion_selector(object, "selector", index)?;
                json!({"kind":"staysInFrame","selector":selector})
            }
            "keepsMoving" => {
                let mut assertion = json!({"kind":"keepsMoving"});
                if object.contains_key("withinSelector") {
                    let selector = motion_selector(object, "withinSelector", index)?;
                    if selector == "*" {
                        return Err(invalid(format!(
                            "assertions[{index}].withinSelector cannot be \"*\"; omit it to check the whole composition"
                        )));
                    }
                    assertion["withinSelector"] = json!(selector);
                }
                if object.contains_key("maxStaticSec") {
                    let max_static = object.get("maxStaticSec").and_then(Value::as_f64)
                        .filter(|value| value.is_finite() && *value > 0.0)
                        .ok_or_else(|| invalid(format!(
                            "assertions[{index}].maxStaticSec must be a finite number greater than zero"
                        )))?;
                    assertion["maxStaticSec"] = json!(max_static);
                }
                assertion
            }
            _ => unreachable!(),
        };
        normalized.push(assertion);
    }

    let mut spec = json!({"version":1,"assertions":normalized});
    if let Some(duration) = duration.filter(|value| value.is_finite() && *value > 0.0) {
        spec["duration"] = json!(duration);
    }
    let count = values.len();
    let serialized = serde_json::to_string_pretty(&spec)
        .map_err(|error| failed(format!("Could not serialize HyperFrames motion assertions: {error}")))?;
    Ok((serialized, count))
}

fn write_motion_spec(
    workspace: &Path,
    content: &str,
    replace_existing: bool,
) -> Result<PathBuf, ApiError> {
    let path = workspace.join("index.motion.json");
    match fs::symlink_metadata(&path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_file() {
                return Err(refused(format!(
                    "Refusing to overwrite a non-regular or symbolic-link motion sidecar: {}",
                    path.display()
                )));
            }
            if !replace_existing {
                return Err(refused(
                    "index.motion.json already exists. Set replaceExisting=true to replace its project-level assertions."
                ));
            }
            write_atomic(&path, content)?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            write_exclusive(&path, content)?;
        }
        Err(error) => {
            return Err(failed(format!("Could not inspect motion sidecar {}: {error}", path.display())));
        }
    }
    Ok(path)
}

fn motion_assert(args: Value, backend: &mut dyn Backend) -> Result<Value, ApiError> {
    let path = string_arg(&args, "path")?;
    let assertions = args.get("assertions")
        .ok_or_else(|| invalid("assertions is required"))?;
    let replace_existing = args.get("replaceExisting")
        .and_then(Value::as_bool).unwrap_or(false);

    let view = project_view(backend, path)?;
    let root = canonical_project(path)?;
    let workspace = ensure_workspace(&root, &view)?;
    let index = checked_workspace_file("index.html", &workspace)?;
    let html = fs::read_to_string(&index)
        .map_err(|error| failed(format!("Could not read HyperFrames index.html: {error}")))?;
    let (root_start, root_end, _) = find_root(&html)
        .ok_or_else(|| failed("HyperFrames index.html has no complete #root element"))?;
    let root_tag = &html[root_start..root_end];
    let duration = attribute(root_tag, "data-duration")
        .and_then(|value| value.parse::<f64>().ok())
        .filter(|value| value.is_finite() && *value > 0.0);

    let (content, count) = build_motion_spec(assertions, duration)?;
    let sidecar = write_motion_spec(&workspace, &content, replace_existing)?;
    Ok(json!({
        "ok":true,
        "motionSpecPath":sidecar.file_name().and_then(|name|name.to_str()).unwrap_or("index.motion.json"),
        "assertionCount":count,
        "duration":duration,
        "replaceExisting":replace_existing,
        "workspace":workspace.to_string_lossy(),
        "note":"hyperframes_check discovers index.motion.json automatically and tests these assertions against the seeked browser timeline. A missing selector or failed assertion is reported as a finding; review and fix findings before rendering."
    }))
}

fn check(args: Value, backend: &mut dyn Backend) -> Result<Value, ApiError> {
    let path = string_arg(&args, "path")?;
    let _view = project_view(backend, path)?;
    let root = canonical_project(path)?;
    let workspace = workspace_path(&root)?;
    if !workspace.join("index.html").is_file() {
        return Err(refused("No HyperFrames workspace exists yet. Run hyperframes_project first."));
    }
    let _index = checked_workspace_file("index.html",&workspace)?;
    let motion_path = workspace.join("index.motion.json");
    let motion_assertions_enabled = match fs::symlink_metadata(&motion_path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
            return Err(refused(format!(
                "Refusing to let HyperFrames check follow a non-regular or symbolic-link motion sidecar: {}",
                motion_path.display()
            )));
        }
        Ok(_) => true,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => return Err(failed(format!(
            "Could not inspect HyperFrames motion sidecar {}: {error}",
            motion_path.display()
        ))),
    };
    let output = run_cli_report(&cli_args(&["check","--json"]), &workspace, 1800)?;
    let report = parse_json_output(&output.stdout, "check")
        .map_err(|error|failed(format!("HyperFrames check did not produce a JSON report. {} {}",error,tail(&output.stderr,1800))))?;
    let ok = report.get("ok").and_then(Value::as_bool).unwrap_or(output.success);
    Ok(json!({
        "ok":ok,
        "completed":output.success,
        "motionAssertionsEnabled":motion_assertions_enabled,
        "exitCode":output.exit_code,
        "report":report,
        "stderr":tail(&output.stderr,1800),
        "workspace":workspace.to_string_lossy()
    }))
}

fn media(args: Value, backend: &mut dyn Backend) -> Result<Value, ApiError> {
    let path = string_arg(&args, "path")?;
    let operation = string_arg(&args, "operation")?;
    let requested_format = match args.get("format") {
        Some(Value::String(format)) => Some(format.as_str()),
        Some(_) => return Err(invalid("format must be srt or vtt")),
        None => None,
    };
    if args.get("format").is_some() && operation != "transcribe" {
        return Err(invalid("format is supported only for the transcribe operation"));
    }
    if let Some(format) = requested_format {
        if !["srt", "vtt"].contains(&format) { return Err(invalid("format must be srt or vtt")); }
    }
    let view = project_view(backend, path)?;
    let root = canonical_project(path)?;
    let workspace = ensure_workspace(&root, &view)?;
    let mut command: Vec<String> = Vec::new();
    match operation {
        "audio" => {
            let input = checked_input_file(string_arg(&args,"input")?, &root, &workspace)?;
            command.extend(["audio".to_owned(),input.to_string_lossy().into_owned(),"--json".to_owned()]);
        }
        "transcribe" => {
            let input = checked_input_file(string_arg(&args,"input")?, &root, &workspace)?;
            command.extend([
                "transcribe".to_owned(),
                input.to_string_lossy().into_owned(),
                "--dir".to_owned(),
                workspace.to_string_lossy().into_owned(),
                "--json".to_owned()
            ]);
            if let Some(model) = args.get("model").and_then(Value::as_str) {
                command.extend(["--model".to_owned(),model.to_owned()]);
            }
            if let Some(language) = args.get("language").and_then(Value::as_str) {
                command.extend(["--language".to_owned(),language.to_owned()]);
            }
            if let Some(format) = requested_format {
                command.extend(["--to".to_owned(),format.to_owned()]);
            }
        }
        "grade" => {
            let selector = string_arg(&args,"selector")?;
            let grading = args.get("grading").filter(|value| value.is_object())
                .ok_or_else(|| invalid("grading must be a JSON object for the grade operation"))?;
            command.extend([
                "media-treatment".to_owned(),
                "--project".to_owned(),
                workspace.to_string_lossy().into_owned(),
                "--selector".to_owned(),
                selector.to_owned(),
                "--grading".to_owned(),
                grading.to_string(),
                "--json".to_owned()
            ]);
            if let Some(file) = args.get("file").and_then(Value::as_str) {
                let target = checked_workspace_file(file,&workspace)?;
                command.extend(["--file".to_owned(),target.to_string_lossy().into_owned()]);
            }
            if args.get("apply").and_then(Value::as_bool).unwrap_or(false) {
                command.push("--apply".to_owned());
            } else {
                command.push("--dry-run".to_owned());
            }
        }
        _ => return Err(invalid("operation must be audio, transcribe or grade")),
    }
    let output = run_cli(&command,&workspace,1800)?;
    let parsed = parse_json_output(&output.stdout,"media tool").ok();
    let raw_stdout = if parsed.is_none() { tail(&output.stdout,6000) } else { String::new() };
    Ok(json!({
        "ok":true,
        "operation":operation,
        "result":parsed,
        "stdout":raw_stdout,
        "stderr":tail(&output.stderr,1800),
        "workspace":workspace.to_string_lossy()
    }))
}

fn parse_frame_rate(value: &str) -> Option<f64> {
    let rate = if let Some((numerator,denominator)) = value.split_once('/') {
        let numerator = numerator.parse::<f64>().ok()?;
        let denominator = denominator.parse::<f64>().ok()?;
        if !denominator.is_finite() || denominator <= 0.0 {
            return None;
        }
        numerator / denominator
    } else {
        value.parse::<f64>().ok()?
    };
    (rate.is_finite() && rate > 0.0).then_some(rate)
}

fn validate_render_media(media: &Value, view: &Value) -> Result<f64, ApiError> {
    let (expected_width,expected_height) = project_dimensions(view);
    let width = media.get("width").and_then(Value::as_u64)
        .and_then(|value|u32::try_from(value).ok())
        .ok_or_else(||failed("Imported HyperFrames render has no readable supported video width"))?;
    let height = media.get("height").and_then(Value::as_u64)
        .and_then(|value|u32::try_from(value).ok())
        .ok_or_else(||failed("Imported HyperFrames render has no readable supported video height"))?;
    if width != expected_width || height != expected_height {
        return Err(refused(format!(
            "HyperFrames rendered {width}x{height}, but the active Scene Builder timeline is {expected_width}x{expected_height}. The render was imported into the bin but was not placed on the timeline."
        )));
    }
    let expected_fps = parse_frame_rate(&project_fps(view))
        .ok_or_else(||failed("The active Scene Builder timeline has an invalid frame rate"))?;
    let actual_fps = media.get("frameRateFraction").and_then(Value::as_str)
        .and_then(parse_frame_rate)
        .or_else(||media.get("frameRate").and_then(Value::as_f64)
            .filter(|value|value.is_finite() && *value > 0.0))
        .ok_or_else(||failed("Imported HyperFrames render has no readable frame rate"))?;
    if (actual_fps-expected_fps).abs() > 0.02 {
        return Err(refused(format!(
            "HyperFrames rendered at {actual_fps:.5} fps, but the active Scene Builder timeline is {:.5} fps. The render was imported into the bin but was not placed on the timeline.",
            expected_fps
        )));
    }
    let duration = media.get("duration").and_then(Value::as_f64)
        .filter(|value|value.is_finite() && *value > 0.0)
        .ok_or_else(||failed("Imported HyperFrames render has no valid positive duration"))?;
    Ok(duration)
}

fn track_has_overlap(clips: &[Value], track_id: &str, start: f64, duration: f64) -> bool {
    let end = start+duration;
    clips.iter().any(|clip| {
        if clip.get("trackId").and_then(Value::as_str) != Some(track_id) {
            return false;
        }
        let clip_start = clip.get("start").and_then(Value::as_f64).unwrap_or(0.0);
        let clip_duration = clip.get("duration").and_then(Value::as_f64).unwrap_or(f64::INFINITY);
        clip_start < end && clip_start+clip_duration > start
    })
}

fn track_is_visible(track: &Value) -> bool {
    track.get("visible").and_then(Value::as_bool).unwrap_or(true)
}

fn track_is_editable(track_id: &str, editable_ids: Option<&Vec<String>>) -> bool {
    editable_ids.map(|ids|ids.iter().any(|candidate|candidate==track_id)).unwrap_or(true)
}

fn topmost_visible_editable_track<'a>(
    tracks: &'a [Value],
    editable_ids: Option<&Vec<String>>,
) -> Option<&'a str> {
    tracks.iter().rev().find_map(|track| {
        let id = track.get("id").and_then(Value::as_str)?;
        (track_is_visible(track) && track_is_editable(id,editable_ids)).then_some(id)
    })
}

fn track_obscured_by_above(
    clips: &[Value],
    tracks: &[Value],
    track_id: &str,
    start: f64,
    duration: f64,
) -> bool {
    let Some(index) = tracks.iter().position(|track|track.get("id").and_then(Value::as_str)==Some(track_id)) else {
        return true;
    };
    tracks.iter().skip(index+1)
        .filter(|track|track_is_visible(track))
        .filter_map(|track|track.get("id").and_then(Value::as_str))
        .any(|upper_id|track_has_visual_overlap(clips,upper_id,start,duration))
}

fn track_has_visual_overlap(clips: &[Value], track_id: &str, start: f64, duration: f64) -> bool {
    let render_end = start + duration;
    clips.iter().any(|clip| {
        if clip.get("trackId").and_then(Value::as_str)!=Some(track_id)
            || clip.get("kind").and_then(Value::as_str)==Some("audio")
        {
            return false;
        }
        let clip_start = clip.get("start").and_then(Value::as_f64).unwrap_or(0.0);
        let clip_duration = clip.get("duration").and_then(Value::as_f64).unwrap_or(f64::INFINITY);
        clip_start < render_end && clip_start + clip_duration > start
    })
}

fn track_accepts_render(
    clips: &[Value],
    tracks: &[Value],
    track_id: &str,
    start: f64,
    duration: f64,
    allow_overlap: bool,
) -> bool {
    allow_overlap || (
        !track_has_overlap(clips,track_id,start,duration)
            && !track_obscured_by_above(clips,tracks,track_id,start,duration)
    )
}

fn newly_added_track_id<'a>(
    before: &[Value],
    after: &'a [Value],
    created_id: Option<&str>,
) -> Option<&'a str> {
    if let Some(created_id) = created_id {
        return after.iter()
            .find(|track|track.get("id").and_then(Value::as_str)==Some(created_id))
            .and_then(|track|track.get("id").and_then(Value::as_str));
    }
    let mut added = after.iter()
        .filter_map(|track|track.get("id").and_then(Value::as_str))
        .filter(|id|!before.iter().any(|track|track.get("id").and_then(Value::as_str)==Some(*id)));
    let id = added.next()?;
    if added.next().is_some() { None } else { Some(id) }
}

fn clip_matches_render(
    clip: &Value,
    media_id: &str,
    track_id: &str,
    start: f64,
    duration: f64,
    require_muted: bool,
) -> bool {
    clip.get("mediaId").and_then(Value::as_str)==Some(media_id)
        && clip.get("trackId").and_then(Value::as_str)==Some(track_id)
        && (clip.get("start").and_then(Value::as_f64).unwrap_or(-1.0)-start).abs()<0.1
        && (clip.get("duration").and_then(Value::as_f64).unwrap_or(-1.0)-duration).abs()<0.1
        && (!require_muted || clip.get("muted").and_then(Value::as_bool)==Some(true))
}

fn rollback_render(path: &str, media_id: Option<&str>, track_id: Option<&str>, backend: &mut dyn Backend) -> Vec<String> {
    let mut failures = Vec::new();
    if let Some(media_id) = media_id {
        if let Err(error) = backend.call(Request::EditApply {
            path: path.to_owned(),
            command: Box::new(concat_project::Command::RemoveMedia { media_id: media_id.to_owned() }),
        }) { failures.push(format!("media {media_id}: {}", error.message)); }
    }
    if let Some(track_id) = track_id {
        match project_view(backend, path) {
            Ok(view) => match project_object(&view).and_then(active_timeline) {
                Ok(timeline) => {
                    let tracks = timeline.get("tracks").and_then(Value::as_array);
                    let clips = timeline.get("clips").and_then(Value::as_array);
                    let exists = tracks.is_some_and(|items| items.iter().any(|t| t["id"] == track_id));
                    let empty = clips.is_some_and(|items| !items.iter().any(|c| c["trackId"] == track_id));
                    if exists && empty && tracks.is_some_and(|items| items.len() > 1) {
                        if let Err(error) = backend.call(Request::EditApply {
                            path: path.to_owned(),
                            command: Box::new(concat_project::Command::RemoveEmptyTrack { track_id: track_id.to_owned() }),
                        }) { failures.push(format!("track {track_id}: {}", error.message)); }
                    } else if exists {
                        failures.push(format!("kept track {track_id}: it contains content or is the last track"));
                    }
                }
                Err(error) => failures.push(error.message),
            },
            Err(error) => failures.push(format!("could not inspect created track: {}", error.message)),
        }
    }
    failures
}

fn validate_render_options(view: &Value, args: &Value) -> Result<(), ApiError> {
    let format = args["format"].as_str().unwrap_or("mp4");
    let encoder = args["encoder"].as_str().unwrap_or("gpu");
    if !matches!(format, "mp4" | "mov") || !matches!(encoder, "gpu" | "software") {
        return Err(invalid("Unsupported render format or encoder"));
    }
    if format == "mov" && encoder != "software" {
        return Err(invalid("Transparent ProRes MOV requires encoder=software explicitly; browser capture still uses GPU. No silent encoder fallback is allowed."));
    }
    if format == "mp4" && encoder != "gpu" {
        return Err(invalid("The full-scene MP4 path requires hardware encoding"));
    }
    if !matches!(project_color_space(view), "sdr" | "hlg" | "pq") {
        return Err(invalid("Unknown timeline colour space"));
    }
    if format == "mov" && project_color_space(view) != "sdr" {
        return Err(refused("HyperFrames alpha output is SDR only. Use MP4 for HDR; no silent tone mapping is allowed."));
    }
    if args.get("cutClipId").is_some() && args.get("start").is_some() {
        return Err(invalid("Choose start or cutClipId, not both"));
    }
    if args.get("offsetFrames").is_some() && args.get("cutClipId").is_none() {
        return Err(invalid("offsetFrames requires cutClipId"));
    }
    Ok(())
}

/// A selected incoming clip identifies an existing seam. No scene is trimmed.
fn overlay_start(args: &Value, view: &Value, duration: f64) -> Result<f64, ApiError> {
    let id = string_arg(args, "cutClipId")?;
    let timeline = active_timeline(project_object(view)?)?;
    let clips = timeline["clips"].as_array().ok_or_else(|| invalid("Timeline has no clips"))?;
    let incoming = clips.iter().find(|clip| clip["id"] == id)
        .ok_or_else(|| invalid("cutClipId is not in the active timeline"))?;
    if incoming.get("concatClipGroup").is_some() || incoming.get("concatCompoundPath").is_some() {
        return Err(invalid("Cut-relative placement requires an ungrouped adjacent cut; compound-authored coordinates are not a verified absolute seam"));
    }
    let seam = incoming["start"].as_f64().filter(|v| v.is_finite())
        .ok_or_else(|| invalid("Incoming clip has invalid timing"))?;
    let fps = parse_frame_rate(&project_fps(view)).ok_or_else(|| invalid("Invalid timeline FPS"))?;
    let outgoing = clips.iter().find(|clip| clip["id"] != id && clip["trackId"] == incoming["trackId"]
        && matches!(clip["kind"].as_str(), Some("video" | "image"))
        && clip["start"].as_f64().zip(clip["duration"].as_f64())
            .is_some_and(|(s,d)| s.is_finite() && d > 0.0 && (s+d-seam).abs() < 0.5/fps))
        .ok_or_else(|| invalid("Selected clip has no adjacent outgoing picture at its start"))?;
    if outgoing.get("concatClipGroup").is_some() || outgoing.get("concatCompoundPath").is_some() {
        return Err(invalid("Outgoing compound clip does not expose a verified absolute seam"));
    }
    if !matches!(incoming["kind"].as_str(), Some("video" | "image")) {
        return Err(invalid("Cut-relative overlays require adjacent picture clips"));
    }
    let offset = args["offsetFrames"].as_i64().unwrap_or(0) as f64;
    let start_frame = ((seam - duration/2.0)*fps).round() + offset;
    let start = start_frame/fps;
    let end = start + duration;
    let left = outgoing["start"].as_f64().unwrap_or(seam);
    let right = seam + incoming["duration"].as_f64().unwrap_or(0.0);
    if !start.is_finite() || start < left || end > right || start > seam || end < seam {
        return Err(invalid("Overlay must span the selected cut and fit inside both adjacent scenes' combined window"));
    }
    Ok(start)
}

fn render_scene(args: &Value, view: &Value, workspace: &Path,
    control: Option<&render_jobs::Control>) -> Result<(PathBuf, CliOutput), ApiError> {
    validate_render_options(view, args)?;
    let _lock = render_jobs::WorkspaceLock::acquire(workspace)?;
    if let Some(control) = control { control.phase("checking"); }
    let report_output = run_cli_controlled(&cli_args(&["check","--json","--browser-gpu"]), workspace, 1800, false, control)?;
    let report = parse_json_output(&report_output.stdout, "check")?;
    if !report_output.success || report["ok"].as_bool() != Some(true) || report["browserSkipped"].as_bool() == Some(true) {
        return Err(refused(format!("HyperFrames GPU quality gate failed: {}", tail(&report.to_string(),4500))));
    }
    let format = args["format"].as_str().unwrap_or("mp4");
    let encoder = args["encoder"].as_str().unwrap_or("gpu");
    let quality = args["quality"].as_str().unwrap_or("delivery");
    let job_id = string_arg(args, "jobId")?;
    if job_id.is_empty() || job_id.len() > 128
        || !job_id.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    {
        return Err(invalid("Invalid HyperFrames render job ID"));
    }
    let output = checked_workspace_dir("renders",workspace)?.join(format!("scene-builder-{job_id}.{format}"));
    let mut arguments = cli_args(&["render", "--browser-gpu", "--format", format, "--quality", quality, "--fps", &project_fps(view), "--output", &output.to_string_lossy()]);
    if encoder == "gpu" { arguments.push("--gpu".into()); }
    arguments.push(if project_color_space(view) == "sdr" { "--sdr" } else { "--hdr" }.into());
    if let Some(control) = control { control.phase("rendering"); }
    let result = run_cli_controlled(&arguments,workspace,7200,true,control);
    match result {
        Ok(logs) => {
            if !output.is_file() || fs::metadata(&output).map(|metadata| metadata.len()).unwrap_or(0) == 0 {
                let _ = fs::remove_file(&output);
                return Err(failed("HyperFrames produced no non-empty render; the incomplete output was removed"));
            }
            let output = match checked_workspace_file(&output.to_string_lossy(),workspace) {
                Ok(output) => output,
                Err(error) => {
                    let _ = fs::remove_file(&output);
                    return Err(error);
                }
            };
            if let Err(error) = validate_output_signal(&output,view,args) {
                let _ = fs::remove_file(&output);
                return Err(error);
            }
            Ok((output,logs))
        }
        Err(error) => { let _ = fs::remove_file(&output); Err(error) }
    }
}

/// Reject dropped alpha or HDR-to-SDR fallback before the file is imported.
fn validate_output_signal(output: &Path, view: &Value, args: &Value) -> Result<(), ApiError> {
    let mut child = background_command("ffprobe").args(["-v","error","-select_streams","v:0","-show_entries",
        "stream=codec_name,pix_fmt,color_primaries,color_transfer","-of","json"])
        .arg(output).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()
        .map_err(|e| failed(format!("Could not verify render colour/alpha with ffprobe: {e}")))?;
    let deadline = Instant::now()+Duration::from_secs(30);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now()<deadline => thread::sleep(Duration::from_millis(50)),
            _ => { let _=child.kill();let _=child.wait();return Err(failed("Render metadata probe failed or timed out")); }
        }
    }
    let probe = child.wait_with_output().map_err(|e|failed(format!("Could not read render metadata: {e}")))?;
    if !probe.status.success() { return Err(failed("ffprobe could not inspect the completed render")); }
    let data: Value = serde_json::from_slice(&probe.stdout).map_err(|e| failed(e.to_string()))?;
    validate_signal_metadata(data["streams"].get(0).unwrap_or(&Value::Null),project_color_space(view),args["format"].as_str().unwrap_or("mp4"))
}

fn validate_signal_metadata(stream: &Value, color: &str, format: &str) -> Result<(), ApiError> {
    let transfer = stream["color_transfer"].as_str().unwrap_or("");
    let pixel = stream["pix_fmt"].as_str().unwrap_or("");
    if format == "mov" && !(pixel.starts_with("yuva") || pixel.starts_with("gbrap") || matches!(pixel,"rgba"|"bgra"|"argb"|"abgr")) {
        return Err(refused("Rendered MOV has no alpha-capable pixel format; refusing opaque overlay import"));
    }
    if color == "sdr" {
        if matches!(transfer,"smpte2084"|"arib-std-b67") { return Err(refused("Render unexpectedly contains HDR on an SDR timeline")); }
    } else {
        let expected = if color == "pq" { "smpte2084" } else { "arib-std-b67" };
        if transfer != expected || stream["color_primaries"] != "bt2020" || stream["codec_name"] != "hevc" || !pixel.contains("10") {
            return Err(refused(format!("Render must be BT.2020 10-bit HEVC with {expected} transfer to match the {color} timeline. Supply correctly tagged matching HDR sources; no retagging or silent SDR fallback is performed.")));
        }
    }
    Ok(())
}

fn render_import(args: Value, backend: &mut dyn Backend) -> Result<Value, ApiError> {
    import_render(args, backend, None)
}

fn import_render(mut args: Value, backend: &mut dyn Backend, prepared: Option<(PathBuf, CliOutput)>) -> Result<Value, ApiError> {
    if prepared.is_none() {
        args["jobId"] = json!(format!("hf-{}", unique_token()));
    }
    let path = string_arg(&args,"path")?;
    let mut owned_media: Option<String> = None;
    let mut owned_track: Option<String> = None;
    let outcome = (|| -> Result<Value, ApiError> {
        let expected_revision = string_arg(&args,"expectedRevision")?;
        let mut start = number_arg(&args,"start").unwrap_or(0.0);
        if !start.is_finite() || start < 0.0 || start > 86400.0 {
            return Err(invalid("start must be finite and between 0 and 86400 seconds"));
        }
        let quality = args.get("quality").and_then(Value::as_str).unwrap_or("delivery");
        if !matches!(quality,"draft"|"looks"|"delivery"|"standard"|"high") {
            return Err(invalid("quality must be draft, looks, delivery, standard or high"));
        }
        let requested_track = args.get("trackId").and_then(Value::as_str);
        let allow_overlap = args.get("allowOverlap").and_then(Value::as_bool).unwrap_or(false);

        let before = project_view(backend,path)?;
        require_revision(&before,&expected_revision)?;
        validate_render_options(&before, &args)?;
        let root = canonical_project(path)?;
        let workspace = ensure_workspace(&root,&before)?;
        let (output, render_output) = if let Some(prepared) = prepared {
            prepared
        } else {
            render_scene(&args, &before, &workspace, None)?
        };
        let output_text = output.to_string_lossy().into_owned();
        let output_canonical = checked_workspace_file(&output_text, &workspace)?;
        validate_output_signal(&output_canonical, &before, &args)?;

        let after_render = project_view(backend,path)?;
        require_revision(&after_render,&expected_revision)?;
        let job_id = string_arg(&args, "jobId")?.to_owned();
        let imported = if backend.describe()["mode"].as_str() == Some("live") {
            backend.call(Request::HyperFramesImport {
                path: path.to_owned(),
                file: output.to_string_lossy().into_owned(),
                expected_revision: expected_revision.to_owned(),
                job_id,
            })?
        } else {
            backend.call(Request::MediaImport {
                path: path.to_owned(),
                file: output.to_string_lossy().into_owned(),
                // The render output already lives in the project's managed workspace.
                // Keep its workspace path; do not create a duplicate media-folder copy.
                copy_to_project: false,
                provenance: None,
            })?
        };
        let after_import = imported.clone();
        let imported_media_id = imported.get("createdId").and_then(Value::as_str).map(str::to_owned);
        owned_media = imported_media_id.clone();
        let project_after = project_object(&after_import)?;
        let media_items = match project_after.get("media").and_then(Value::as_array) {
            Some(items) => items,
            None => {
                return Err(failed("Imported render is missing from the Scene Builder media bin"));
            }
        };
        let media_item = imported_media_id.as_deref()
            .and_then(|id|media_items.iter().find(|item|item.get("id").and_then(Value::as_str)==Some(id)))
            .or_else(||media_items.iter().find(|item| {
                item.get("path").and_then(Value::as_str)
                    .and_then(|media_path|{
                        let candidate = PathBuf::from(media_path);
                        let candidate = if candidate.is_absolute() { candidate } else { root.join(candidate) };
                        fs::canonicalize(candidate).ok()
                    })
                    .is_some_and(|media_path|media_path==output_canonical)
            }))
            .cloned();
        let Some(media_item) = media_item else {
            return Err(failed("Scene Builder did not report the imported HyperFrames MP4 in the media bin"));
        };
        let media_id = media_item.get("id").and_then(Value::as_str)
            .ok_or_else(||failed("Imported HyperFrames media has no media ID"))?.to_owned();
        owned_media = Some(media_id.clone());
        let media_path = media_item.get("path").and_then(Value::as_str)
            .ok_or_else(||failed("Imported HyperFrames media has no source path"))?;
        let media_path = PathBuf::from(media_path);
        let media_path = if media_path.is_absolute() { media_path } else { root.join(media_path) };
        let canonical_media_path = match fs::canonicalize(&media_path) {
            Ok(path) => path,
            Err(error) => {
                return Err(failed(format!("Could not verify imported HyperFrames media path: {error}")));
            }
        };
        if canonical_media_path != output_canonical {
            return Err(refused("Scene Builder imported a different file than the rendered HyperFrames file"));
        }
        let duration = validate_render_media(&media_item,&after_import)?;

        if args.get("cutClipId").is_some() {
            start = overlay_start(&args, &before, duration)?;
        }
        let project_for_track = project_after;
        let timeline = active_timeline(project_for_track)?;
        let tracks = timeline.get("tracks").and_then(Value::as_array).cloned().unwrap_or_default();
        let clips = timeline.get("clips").and_then(Value::as_array).cloned().unwrap_or_default();
        let editable_ids: Option<Vec<String>> = after_import.get("editableTrackIds")
            .and_then(Value::as_array)
            .map(|ids|ids.iter().filter_map(Value::as_str).map(str::to_owned).collect());
        let track_id: String;
        let mut created_track = false;
        let mut expected_revision_before_add = production::revision(project_for_track);

        if let Some(requested) = requested_track {
            let track = tracks.iter().find(|track|track.get("id").and_then(Value::as_str)==Some(requested));
            let valid = track.is_some_and(|track|track_is_visible(track) && track_is_editable(requested,editable_ids.as_ref()));
            if !valid {
                return Err(invalid(format!("trackId {requested:?} is not a visible editable track in the active timeline")));
            }
            if !track_accepts_render(&clips,&tracks,requested,start,duration,allow_overlap) {
                return Err(refused(format!("Track {requested:?} is occupied or obscured by a higher visible track during this render. Choose a clear top track or set allowOverlap=true to intentionally layer over it.")));
            }
            track_id = requested.to_owned();
        } else {
            let candidate = topmost_visible_editable_track(&tracks,editable_ids.as_ref())
                .filter(|id|track_accepts_render(&clips,&tracks,id,start,duration,allow_overlap));
            if let Some(candidate) = candidate {
                track_id = candidate.to_owned();
            } else {
                let revision_before_track = production::revision(project_for_track);
                let latest = project_view(backend,path)?;
                if let Err(error) = require_revision(&latest,&revision_before_track) {
                    return Err(error);
                }
                let add_track: concat_project::Command = (
                    serde_json::from_value(json!({"op":"addTrack"}))
                        .map_err(|error|failed(format!("Could not build the new top-track command: {error}"))))?;
                let add_track_result = match backend.call(Request::EditApply {
                    path:path.to_owned(),
                    command:Box::new(add_track)
                }) {
                    Ok(result) => result,
                    Err(error) => {
                        return Err(error);
                    }
                };
                owned_track = add_track_result.get("createdId").and_then(Value::as_str).map(str::to_owned);
                let after_track = project_view(backend,path)?;
                let project_with_track = project_object(&after_track)?;
                expected_revision_before_add = production::revision(project_with_track);
                let timeline_with_track = active_timeline(project_with_track)?;
                let new_tracks = timeline_with_track.get("tracks").and_then(Value::as_array).cloned().unwrap_or_default();
                let new_clips = timeline_with_track.get("clips").and_then(Value::as_array).cloned().unwrap_or_default();
                let new_editable: Option<Vec<String>> = after_track.get("editableTrackIds")
                    .and_then(Value::as_array)
                    .map(|ids|ids.iter().filter_map(Value::as_str).map(str::to_owned).collect());
                let candidate = newly_added_track_id(
                    &tracks,
                    &new_tracks,
                    add_track_result.get("createdId").and_then(Value::as_str)
                );
                let Some(candidate) = candidate else {
                    return Err(failed("Scene Builder did not identify the new HyperFrames top track"));
                };
                owned_track = Some(candidate.to_owned());
                let candidate_track = new_tracks.iter().find(|track|track.get("id").and_then(Value::as_str)==Some(candidate));
                let candidate_valid = candidate_track.is_some_and(|track| {
                    track_is_visible(track) && track_is_editable(candidate,new_editable.as_ref())
                });
                if !candidate_valid || !track_accepts_render(&new_clips,&new_tracks,candidate,start,duration,allow_overlap) {
                    return Err(failed("The newly created HyperFrames track is not visible, editable and clear for this render"));
                }
                track_id = candidate.to_owned();
                created_track = true;
            }
        }

        let latest_before_add = project_view(backend,path)?;
        if let Err(error) = require_revision(&latest_before_add,&expected_revision_before_add) {
            return Err(error);
        }

        let add_command = serde_json::from_value(json!({
            "op":"addClip",
            "mediaId":media_id,
            "trackId":track_id,
            "start":start,
            "ripple":false
        })).map_err(|error|failed(format!("Could not build the timeline insert command: {error}")));
        let add_command: concat_project::Command = add_command?;
        let add_result = match backend.call(Request::EditApply {
            path:path.to_owned(),
            command:Box::new(add_command)
        }) {
            Ok(result) => result,
            Err(error) => {
                return Err(error);
            }
        };
        let Some(clip_id) = add_result.get("createdId").and_then(Value::as_str).map(str::to_owned) else {
            return Err(failed("Scene Builder did not return the ID of the newly inserted HyperFrames clip"));
        };

        let after_add = project_view(backend,path)?;
        let project_added = project_object(&after_add)?;
        let timeline_added = active_timeline(project_added)?;
        let added_clip = timeline_added.get("clips").and_then(Value::as_array)
            .and_then(|clips|clips.iter().find(|clip| {
                clip.get("id").and_then(Value::as_str)==Some(clip_id.as_str())
                    && clip_matches_render(clip,&media_id,&track_id,start,duration,false)
            }));
        if added_clip.is_none() {
            return Err(failed("The exact HyperFrames clip returned by Scene Builder failed its insertion verification"));
        }
        let mute_command: concat_project::Command = match serde_json::from_value(json!({
            "op":"updateClip",
            "clipId":clip_id,
            "patch":{"muted":true}
        })) {
            Ok(command) => command,
            Err(error) => {
                return Err(failed(format!("Could not build the audio-safety patch: {error}")));
            }
        };
        if let Err(error) = backend.call(Request::EditApply {
            path:path.to_owned(),
            command:Box::new(mute_command)
        }) {
            return Err(error);
        }
        let after_mute = project_view(backend,path)?;
        let final_project = project_object(&after_mute)?;
        let final_timeline = active_timeline(final_project)?;
        let final_clips = final_timeline.get("clips").and_then(Value::as_array).cloned().unwrap_or_default();
        let final_tracks = final_timeline.get("tracks").and_then(Value::as_array).cloned().unwrap_or_default();
        let final_editable_ids: Option<Vec<String>> = after_mute.get("editableTrackIds")
            .and_then(Value::as_array)
            .map(|ids|ids.iter().filter_map(Value::as_str).map(str::to_owned).collect());
        let final_clip = final_clips.iter().find(|clip|clip.get("id").and_then(Value::as_str)==Some(clip_id.as_str()));
        let final_track = final_tracks.iter().find(|track|track.get("id").and_then(Value::as_str)==Some(track_id.as_str()));
        let other_clips: Vec<Value> = final_clips.iter()
            .filter(|clip|clip.get("id").and_then(Value::as_str)!=Some(clip_id.as_str()))
            .cloned()
            .collect();
        let clip_valid = final_clip.is_some_and(|clip|clip_matches_render(clip,&media_id,&track_id,start,duration,true));
        let track_valid = final_track.is_some_and(|track| {
            track_is_visible(track) && track_is_editable(&track_id,final_editable_ids.as_ref())
        });
        let stacking_valid = track_accepts_render(&other_clips,&final_tracks,&track_id,start,duration,allow_overlap);
        if let Err(error) = validate_render_options(&after_mute, &args) {
            return Err(error);
        }
        if project_dimensions(&after_mute) != project_dimensions(&after_import)
            || project_fps(&after_mute) != project_fps(&after_import)
            || project_color_space(&after_mute) != project_color_space(&before)
        {
            return Err(refused("Scene Builder resolution or frame rate changed during the HyperFrames render; the imported clip was rolled back"));
        }
        if !clip_valid || !track_valid || !stacking_valid {
            return Err(failed("The final HyperFrames clip failed verification: its source, timing, mute state, track visibility or stacking changed during insertion"));
        }

        Ok(json!({
            "ok":true,
            "render":output.to_string_lossy(),
            "mediaId":media_id,
            "clipId":clip_id,
            "trackId":track_id,
            "createdTrack":created_track,
            "start":start,
            "duration":duration,
            "frameRate":project_fps(&after_import),
            "resolution":{"width":media_item.get("width"),"height":media_item.get("height")},
            "hyperframesGpuBrowser":true,
            "hyperframesHardwareEncoder":args.get("encoder").and_then(Value::as_str).unwrap_or("gpu") == "gpu",
            "format":args.get("format").and_then(Value::as_str).unwrap_or("mp4"),
            "transparent":args.get("format").and_then(Value::as_str) == Some("mov"),
            "colorSpace":project_color_space(&before),
            "sceneBuilderFinalRenderer":"existing GPU export pipeline",
            "audioMuted":true,
            "imported":imported,
            "hyperframesStderr":tail(&render_output.stderr,1200),
            "note":"The render is muted and inserted without trimming adjacent scenes. MOV preserves alpha; MP4 is a full-frame scene. Original timeline clips remain in place."
        }))
    })();
    match outcome {
        Ok(value) => Ok(value),
        Err(mut error) => {
            let failures = rollback_render(path, owned_media.as_deref(), owned_track.as_deref(), backend);
            if !failures.is_empty() {
                error.message.push_str(&format!(" Cleanup requires attention: {}", failures.join("; ")));
            }
            Err(error)
        }
    }

}

fn doctor() -> Result<Value, ApiError> {
    let cwd = env::current_dir().map_err(|error|failed(format!("Could not read current directory: {error}")))?;
    let cli = resolve_cli()?;
    let npm = npm_executable();
    let runtime = json!({
        "hyperframesExecutable":cli.program.to_string_lossy(),
        "hyperframesSource":cli.source,
        "nodeExecutable":cli.node_executable.as_ref().map(|path|path.to_string_lossy().into_owned()),
        "nodeVersion":cli.node_version.as_deref(),
        "npmExecutable":npm.as_ref().map(|path|path.to_string_lossy().into_owned()),
        "npmAvailable":npm.is_some()
    });
    let output = run_cli_resolved(&cli,&cli_args(&["doctor","--json"]),&cwd,300,true,None)?;
    let report = parse_json_output(&output.stdout,"doctor")?;
    Ok(json!({
        "ok":report.get("ok").and_then(Value::as_bool).unwrap_or(false),
        "runtime":runtime,
        "report":report,
        "stderr":tail(&output.stderr,1600)
    }))
}

fn reject_symlink_file(path: &Path) -> Result<(), ApiError> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|error|failed(format!("Could not inspect destination {}: {error}",path.display())))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(refused(format!("Refusing to overwrite a non-regular or symbolic-link destination: {}",path.display())));
    }
    Ok(())
}

fn files_equal(left: &Path, right: &Path) -> Result<bool, ApiError> {
    let mut left_file = File::open(left).map_err(|error|failed(format!("Could not read {}: {error}",left.display())))?;
    let mut right_file = File::open(right).map_err(|error|failed(format!("Could not read {}: {error}",right.display())))?;
    let mut left_buffer = [0u8;65536];
    let mut right_buffer = [0u8;65536];
    loop {
        let left_count = left_file.read(&mut left_buffer)
            .map_err(|error|failed(format!("Could not compare {}: {error}",left.display())))?;
        let right_count = right_file.read(&mut right_buffer)
            .map_err(|error|failed(format!("Could not compare {}: {error}",right.display())))?;
        if left_count != right_count || left_buffer[..left_count] != right_buffer[..right_count] {
            return Ok(false);
        }
        if left_count == 0 {
            return Ok(true);
        }
    }
}

fn file_fingerprint(path: &Path) -> Result<u64, ApiError> {
    let mut file = File::open(path)
        .map_err(|error|failed(format!("Could not fingerprint {}: {error}",path.display())))?;
    let mut buffer = [0u8;65536];
    let mut hash = 0xcbf29ce484222325u64;
    loop {
        let count = file.read(&mut buffer)
            .map_err(|error|failed(format!("Could not fingerprint {}: {error}",path.display())))?;
        for byte in &buffer[..count] {
            hash ^= *byte as u64;
            hash = hash.wrapping_mul(0x100000001b3);
        }
        if count == 0 { break; }
    }
    Ok(hash)
}

fn link_or_copy_new_file(source: &Path, target: &Path) -> Result<&'static str, ApiError> {
    // A hard link makes HyperFrames and the native project share the same
    // media bytes on the common same-volume path. Cross-volume and filesystems
    // without hard-link support fall back to an automatic portable copy.
    match fs::hard_link(source, target) {
        Ok(()) => return Ok("hardlink"),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(refused(format!(
                "HyperFrames asset already exists; refusing to overwrite {}",
                target.display()
            )));
        }
        Err(_) => {}
    }
    let mut input = File::open(source)
        .map_err(|error|failed(format!("Could not read source {}: {error}",source.display())))?;
    let mut output = OpenOptions::new().write(true).create_new(true).open(target)
        .map_err(|error|refused(format!("Could not create a new HyperFrames asset {} without overwriting it: {error}",target.display())))?;
    if let Err(error) = std::io::copy(&mut input,&mut output) {
        let _ = fs::remove_file(target);
        return Err(failed(format!("Could not copy {} into the HyperFrames workspace: {error}",source.display())));
    }
    if let Err(error) = output.sync_all() {
        let _ = fs::remove_file(target);
        return Err(failed(format!("Could not flush copied asset {}: {error}",target.display())));
    }
    Ok("copy")
}

fn checked_input_file(input: &str, project_root: &Path, workspace: &Path) -> Result<PathBuf, ApiError> {
    let candidate = PathBuf::from(input);
    let candidate = if candidate.is_absolute() {
        candidate
    } else {
        let workspace_relative = workspace.join(&candidate);
        if workspace_relative.exists() { workspace_relative } else { project_root.join(candidate) }
    };
    let canonical = fs::canonicalize(&candidate)
        .map_err(|error|failed(format!("Could not resolve input file {}: {error}",candidate.display())))?;
    if !canonical.is_file() {
        return Err(invalid(format!("Input is not a file: {}",canonical.display())));
    }
    if !canonical.starts_with(project_root) {
        return Err(refused("HyperFrames media tools may read only files inside the open Scene Builder project"));
    }
    Ok(canonical)
}

fn checked_workspace_dir(relative: &str, workspace: &Path) -> Result<PathBuf, ApiError> {
    if relative.is_empty() || relative == "." || relative == ".."
        || relative.contains('/') || relative.contains('\\')
        || relative.contains(':') || relative.chars().any(char::is_control)
    {
        return Err(invalid("HyperFrames output directory must be a single safe child folder"));
    }
    let candidate = workspace.join(relative);
    match fs::symlink_metadata(&candidate) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            return Err(refused(format!("Refusing to use a non-directory or symbolic-link HyperFrames folder: {}",candidate.display())));
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir(&candidate)
                .map_err(|error|failed(format!("Could not create HyperFrames folder {}: {error}",candidate.display())))?;
        }
        Err(error) => return Err(failed(format!("Could not inspect HyperFrames folder {}: {error}",candidate.display()))),
    }
    let canonical = fs::canonicalize(&candidate)
        .map_err(|error|failed(format!("Could not resolve HyperFrames folder {}: {error}",candidate.display())))?;
    if !canonical.is_dir() || !canonical.starts_with(workspace) {
        return Err(refused(format!("HyperFrames folder {relative:?} resolves outside the workspace")));
    }
    Ok(canonical)
}

fn checked_workspace_file(input: &str, workspace: &Path) -> Result<PathBuf, ApiError> {
    let candidate = PathBuf::from(input);
    let candidate = if candidate.is_absolute() { candidate } else { workspace.join(candidate) };
    let relative = candidate.strip_prefix(workspace)
        .map_err(|_|refused("HyperFrames composition file must be inside the HyperFrames workspace"))?;
    let mut cursor = workspace.to_path_buf();
    for component in relative.components() {
        match component {
            std::path::Component::CurDir => continue,
            std::path::Component::Normal(part) => cursor.push(part),
            _ => return Err(invalid("HyperFrames composition path must not contain parent or root components")),
        }
        let metadata = fs::symlink_metadata(&cursor)
            .map_err(|error|failed(format!("Could not inspect HyperFrames composition path {}: {error}",cursor.display())))?;
        if metadata.file_type().is_symlink() {
            return Err(refused(format!("Refusing to follow a symbolic link in HyperFrames workspace path: {}",cursor.display())));
        }
    }
    let canonical = fs::canonicalize(&candidate)
        .map_err(|error|failed(format!("Could not resolve composition file {}: {error}",candidate.display())))?;
    if !canonical.is_file() || !canonical.starts_with(workspace) {
        return Err(refused("HyperFrames composition file must be inside the HyperFrames workspace"));
    }
    Ok(canonical)
}

fn string_arg<'a>(args: &'a Value, key: &str) -> Result<&'a str, ApiError> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|value|!value.trim().is_empty())
        .ok_or_else(||invalid(format!("{key} is required and must be a non-empty string")))
}

fn number_arg(args: &Value, key: &str) -> Option<f64> {
    args.get(key).and_then(Value::as_f64)
}

fn validate_span(start: f64, duration: f64) -> Result<(), ApiError> {
    if !start.is_finite() || start < 0.0 || start > 86400.0 {
        return Err(invalid("start must be finite and between 0 and 86400 seconds"));
    }
    if !duration.is_finite() || duration <= 0.0 || duration > 86400.0 {
        return Err(invalid("duration must be finite, greater than zero and no more than 86400 seconds"));
    }
    Ok(())
}

fn safe_slug(value: &str) -> bool {
    let bytes = value.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 64
        && bytes[0].is_ascii_lowercase()
        && bytes.iter().all(|byte|byte.is_ascii_lowercase()||byte.is_ascii_digit()||*byte==b'-')
        && bytes.last().is_some_and(|byte|byte.is_ascii_lowercase()||byte.is_ascii_digit())
}

fn format_seconds(value: f64) -> String {
    format!("{value:.3}").trim_end_matches('0').trim_end_matches('.').to_owned()
}

fn attribute(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let needle = format!("{}=",name.to_ascii_lowercase());
    let mut search = 0usize;
    while let Some(relative) = lower[search..].find(&needle) {
        let start = search + relative;
        if start > 0 && !tag.as_bytes()[start-1].is_ascii_whitespace() {
            search = start + needle.len();
            continue;
        }
        let value_start = start + needle.len();
        let quote = *tag.as_bytes().get(value_start)?;
        if quote != b'\'' && quote != b'"' {
            search = value_start;
            continue;
        }
        let content_start = value_start + 1;
        let end = tag[content_start..].find(quote as char)? + content_start;
        return Some(tag[content_start..end].to_owned());
    }
    None
}

fn set_attribute(tag: &str, name: &str, value: &str) -> String {
    if attribute(tag,name).is_some() {
        let lower = tag.to_ascii_lowercase();
        let needle = format!("{}=",name.to_ascii_lowercase());
        let mut search = 0usize;
        while let Some(relative) = lower[search..].find(&needle) {
            let start = search + relative;
            if start > 0 && !tag.as_bytes()[start-1].is_ascii_whitespace() {
                search = start + needle.len();
                continue;
            }
            let value_start = start + needle.len();
            if let Some(quote) = tag.as_bytes().get(value_start).copied() {
                if quote == b'\'' || quote == b'"' {
                    let content_start = value_start + 1;
                    if let Some(relative_end) = tag[content_start..].find(quote as char) {
                        let end = content_start + relative_end;
                        let mut result = tag.to_owned();
                        result.replace_range(content_start..end,&escape_attribute(value));
                        return result;
                    }
                }
            }
            search = value_start;
        }
    }
    let insert_at = tag.rfind('>').unwrap_or(tag.len());
    let mut result = tag.to_owned();
    result.insert_str(insert_at,&format!(" {}=\"{}\"",name,escape_attribute(value)));
    result
}

fn decode_attribute_entities(value: &str) -> String {
    value.replace("&#39;","'")
        .replace("&quot;","\"")
        .replace("&lt;","<")
        .replace("&gt;",">")
        .replace("&amp;","&")
}

fn relative_installed_files(payload: &Value, workspace: &Path) -> Vec<String> {
    let mut files = Vec::new();
    for field in ["written","preserved"] {
        if let Some(entries) = payload.get(field).and_then(Value::as_array) {
            for entry in entries {
                let Some(value) = entry.as_str()
                    .or_else(||entry.get("path").and_then(Value::as_str))
                    .or_else(||entry.get("target").and_then(Value::as_str)) else {
                        continue;
                    };
                let candidate = PathBuf::from(value);
                let candidate = if candidate.is_absolute() { candidate } else { workspace.join(candidate) };
                let Ok(canonical) = fs::canonicalize(&candidate) else { continue; };
                if !canonical.is_file() || !canonical.starts_with(workspace) {
                    continue;
                }
                let Ok(relative) = canonical.strip_prefix(workspace) else { continue; };
                let relative = relative.to_string_lossy().replace('\\',"/");
                if !files.contains(&relative) {
                    files.push(relative);
                }
            }
        }
    }
    files
}

fn escape_attribute(value: &str) -> String {
    value.replace('&',"&amp;").replace('"',"&quot;").replace('<',"&lt;").replace('>',"&gt;")
}

fn tag_end(source: &str, start: usize) -> Option<usize> {
    let bytes = source.as_bytes();
    let mut quote = None;
    for index in start..bytes.len() {
        let byte = bytes[index];
        if let Some(active) = quote {
            if byte == active { quote = None; }
        } else if byte == b'\'' || byte == b'"' {
            quote = Some(byte);
        } else if byte == b'>' {
            return Some(index + 1);
        }
    }
    None
}

fn next_tag(source: &str, from: usize) -> Option<(usize,usize,String,bool,bool,String)> {
    let mut search = from;
    loop {
        let start = search + source[search..].find('<')?;
        if source[start..].starts_with("<!--") {
            let end = source[start+4..].find("-->")? + start + 7;
            search = end;
            continue;
        }
        let end = tag_end(source,start)?;
        let raw = source[start..end].to_owned();
        let body = raw.trim_start_matches('<').trim_end_matches('>').trim();
        if body.starts_with('!') || body.starts_with('?') || body.is_empty() {
            search = end;
            continue;
        }
        let closing = body.starts_with('/');
        let body = body.trim_start_matches('/').trim_start();
        let name = body.split(|character:char|character.is_ascii_whitespace()||character=='/'||character=='>')
            .next().unwrap_or("").to_ascii_lowercase();
        let self_closing = body.trim_end().ends_with('/');
        return Some((start,end,name,closing,self_closing,raw));
    }
}

fn skip_raw_text(source: &str, after_open: usize, name: &str) -> usize {
    let lower = source[after_open..].to_ascii_lowercase();
    let needle = format!("</{name}");
    if let Some(relative) = lower.find(&needle) {
        let start = after_open + relative;
        tag_end(source,start).unwrap_or(source.len())
    } else {
        source.len()
    }
}

fn find_template_bounds(source: &str) -> Option<(usize,usize)> {
    let mut cursor = 0usize;
    let mut open = None;
    while let Some((start,end,name,closing,self_closing,_raw)) = next_tag(source,cursor) {
        cursor = end;
        if !closing && !self_closing && (name=="script" || name=="style") {
            cursor = skip_raw_text(source,cursor,&name);
            continue;
        }
        if name != "template" {
            continue;
        }
        if closing {
            if let Some(open_start) = open.take() {
                return Some((open_start,start));
            }
        } else if !self_closing && open.is_none() {
            open = Some(start);
        }
    }
    None
}

fn find_root(source: &str) -> Option<(usize,usize,usize)> {
    let mut cursor = 0usize;
    let mut root_open = None;
    let mut root_end = 0usize;
    let mut depth = 0usize;
    while let Some((start,end,name,closing,self_closing,raw)) = next_tag(source,cursor) {
        cursor = end;
        if root_open.is_none() {
            if !closing && name=="div" && attribute(&raw,"id").as_deref()==Some("root") {
                root_open = Some(start);
                root_end = end;
                depth = 1;
            }
            continue;
        }
        if !closing && !self_closing && (name=="script"||name=="style") {
            cursor = skip_raw_text(source,cursor,&name);
            continue;
        }
        if name=="div" {
            if closing {
                depth = depth.saturating_sub(1);
                if depth==0 {
                    return Some((root_open?,root_end,start));
                }
            } else if !self_closing {
                depth += 1;
            }
        }
    }
    None
}

fn write_atomic(path: &Path, content: &str) -> Result<(), ApiError> {
    let parent = path.parent().ok_or_else(||invalid("Output path has no parent folder"))?;
    fs::create_dir_all(parent).map_err(|error|failed(format!("Could not create {}: {error}",parent.display())))?;
    let temporary = path.with_file_name(format!(
        ".{}.{}.tmp",
        path.file_name().and_then(|name|name.to_str()).unwrap_or("hyperframes"),
        unique_token()
    ));
    fs::write(&temporary,content).map_err(|error|failed(format!("Could not write {}: {error}",temporary.display())))?;
    if path.exists() {
        let backup = path.with_file_name(format!(
            ".{}.{}.bak",
            path.file_name().and_then(|name|name.to_str()).unwrap_or("hyperframes"),
            unique_token()
        ));
        fs::rename(path,&backup).map_err(|error|failed(format!("Could not preserve existing {} before replacement: {error}",path.display())))?;
        if let Err(error) = fs::rename(&temporary,path) {
            let _ = fs::rename(&backup,path);
            let _ = fs::remove_file(&temporary);
            return Err(failed(format!("Could not replace {}: {error}",path.display())));
        }
        let _ = fs::remove_file(backup);
    } else {
        fs::rename(&temporary,path).map_err(|error|failed(format!("Could not finalize {}: {error}",path.display())))?;
    }
    Ok(())
}

fn write_exclusive(path: &Path, content: &str) -> Result<(), ApiError> {
    let parent = path.parent().ok_or_else(||invalid("Output path has no parent folder"))?;
    fs::create_dir_all(parent).map_err(|error|failed(format!("Could not create {}: {error}",parent.display())))?;
    let mut file = fs::OpenOptions::new().write(true).create_new(true).open(path)
        .map_err(|error|refused(format!("Could not create {} without overwriting it: {error}",path.display())))?;
    use std::io::Write;
    file.write_all(content.as_bytes()).map_err(|error|failed(format!("Could not write {}: {error}",path.display())))?;
    Ok(())
}

fn mount_composition(
    workspace: &Path,
    composition_id: &str,
    relative_source: &str,
    start: f64,
    duration: f64,
    track_index: u32,
    width: u32,
    height: u32,
    variable_values: Option<&str>,
) -> Result<bool, ApiError> {
    if !safe_slug(composition_id) || composition_id == "root" {
        return Err(invalid("Nested composition IDs must be lowercase kebab-case and cannot be the reserved root ID"));
    }
    validate_span(start,duration)?;
    let source_file = checked_workspace_file(relative_source,workspace)?;
    let relative_source = source_file.strip_prefix(workspace)
        .map_err(|_|refused("Nested composition escaped the HyperFrames workspace"))?
        .to_string_lossy().replace('\\',"/");
    let index = checked_workspace_file("index.html",workspace)?;
    let source = fs::read_to_string(&index)
        .map_err(|error|failed(format!("Could not read HyperFrames index.html: {error}")))?;

    let mut existing_host = None;
    let mut conflicting_id = false;
    let mut cursor = 0usize;
    while let Some((tag_start,tag_stop,name,closing,_self_closing,raw)) = next_tag(&source,cursor) {
        cursor = tag_stop;
        if closing || name != "div" {
            continue;
        }
        if attribute(&raw,"data-composition-id").as_deref() == Some(composition_id) {
            if attribute(&raw,"data-composition-src").is_some() {
                existing_host = Some((tag_start,tag_stop,raw));
                break;
            }
            conflicting_id = true;
        }
    }
    if existing_host.is_none() && conflicting_id {
        return Err(refused(format!(
            "A different inline element already uses composition ID {composition_id:?}; choose a unique ID."
        )));
    }

    let mut updated = source.clone();
    if let Some((tag_start,tag_stop,mut tag)) = existing_host {
        tag = set_attribute(&tag,"id",&format!("hf-{composition_id}"));
        tag = set_attribute(&tag,"data-composition-id",composition_id);
        tag = set_attribute(&tag,"data-composition-src",&relative_source);
        tag = set_attribute(&tag,"data-start",&format_seconds(start));
        tag = set_attribute(&tag,"data-duration",&format_seconds(duration));
        tag = set_attribute(&tag,"data-track-index",&track_index.to_string());
        tag = set_attribute(&tag,"data-width",&width.to_string());
        tag = set_attribute(&tag,"data-height",&height.to_string());
        if let Some(values) = variable_values {
            tag = set_attribute(&tag,"data-variable-values",values);
        }
        updated.replace_range(tag_start..tag_stop,&tag);
    } else {
        let (_,_,root_close) = find_root(&source)
            .ok_or_else(||failed("HyperFrames index.html has no complete #root element"))?;
        let mut host_open = format!(
            "<div id=\"hf-{composition_id}\" data-composition-id=\"{}\" data-composition-src=\"{}\" data-start=\"{}\" data-duration=\"{}\" data-track-index=\"{}\" data-width=\"{}\" data-height=\"{}\">",
            escape_attribute(composition_id),
            escape_attribute(&relative_source),
            format_seconds(start),
            format_seconds(duration),
            track_index,
            width,
            height
        );
        if let Some(values) = variable_values {
            host_open = set_attribute(&host_open,"data-variable-values",values);
        }
        let host = format!("\n    {host_open}</div>\n");
        updated.insert_str(root_close,&host);
    }

    let (root_start,root_end,_) = find_root(&updated)
        .ok_or_else(||failed("Could not relocate HyperFrames root after mounting the composition"))?;
    let root_tag = &updated[root_start..root_end];
    let old_duration = attribute(root_tag,"data-duration")
        .and_then(|value|value.parse::<f64>().ok())
        .unwrap_or(0.0);
    let new_duration = old_duration.max(start+duration);
    let new_root = set_attribute(root_tag,"data-duration",&format_seconds(new_duration));
    updated.replace_range(root_start..root_end,&new_root);
    write_atomic(&index,&updated)?;
    Ok(true)
}


#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn unique_tokens_do_not_collide_in_one_process() {
        assert_ne!(unique_token(),unique_token());
    }

    #[test]
    fn parses_node_engine_versions() {
        assert_eq!(parse_node_version("v22.19.0\n"),Some((22,19,0)));
        assert_eq!(parse_node_version("v23.2.1"),Some((23,2,1)));
        assert_eq!(parse_node_version("not-node"),None);
    }

    #[test]
    fn fresh_workspace_removes_starter_title_and_adds_transparent_root_once() {
        let temp = tempdir().unwrap();
        let workspace = temp.path().join(WORKSPACE_NAME);
        fs::create_dir(&workspace).unwrap();
        let index = workspace.join("index.html");
        fs::write(&index, r#"<!doctype html><html><head></head><body>
            <div id="root"><h1 id="title">Starter</h1><h1 id="authored">Keep me</h1></div>
        </body></html>"#).unwrap();

        prepare_fresh_workspace(&workspace, true).unwrap();
        let prepared = fs::read_to_string(&index).unwrap();
        assert!(!prepared.contains("Starter"));
        assert!(prepared.contains(r#"<h1 id="authored">Keep me</h1>"#));
        assert!(prepared.contains("background:transparent!important"));
        assert_eq!(prepared.matches("scene-builder-hyperframes-overlay-root").count(), 1);

        prepare_fresh_workspace(&workspace, true).unwrap();
        assert_eq!(fs::read_to_string(&index).unwrap(), prepared);
    }

    #[test]
    fn reopening_existing_workspace_preserves_authored_title() {
        let temp = tempdir().unwrap();
        let workspace = temp.path().join(WORKSPACE_NAME);
        fs::create_dir(&workspace).unwrap();
        let index = workspace.join("index.html");
        fs::write(&index, r#"<!doctype html><html><head></head><body>
            <div id="root"><h1 id="title">Authored title</h1></div>
        </body></html>"#).unwrap();

        sync_root_settings(&workspace, &json!({})).unwrap();
        let reopened = fs::read_to_string(&index).unwrap();
        assert!(reopened.contains("Authored title"));
        assert!(!reopened.contains("scene-builder-hyperframes-overlay-root"));
    }

    #[test]
    fn registry_catalog_can_list_without_query_or_tag() {
        let args = json!({"path":"C:/SceneBuilderProject"});
        let contract = schema("hyperframes_catalog");
        assert!(crate::schema::check(&contract,&args,&contract,"hyperframes_catalog").is_ok());
    }

    #[test]
    fn long_source_filenames_keep_their_extension() {
        let long = format!("{}.mp4","a".repeat(180));
        let safe = safe_filename(&long);
        assert!(safe.len() <= 96);
        assert!(safe.ends_with(".mp4"));
    }

    #[test]
    fn composition_requires_template_wrapper() {
        let html = r#"<div id="root" data-composition-id="intro"></div>"#;
        assert!(prepare_composition_html(html,"intro",3.0,1920,1080,"30").is_err());
    }

    #[test]
    fn composition_root_must_be_inside_template() {
        let html = r#"<template><div id="other"></div></template><div id="root" data-composition-id="intro"></div>"#;
        assert!(prepare_composition_html(html,"intro",3.0,1920,1080,"30").is_err());
    }

    #[test]
    fn composition_root_receives_project_settings() {
        let html = r#"<template><div id="root" data-composition-id="intro"></div></template>"#;
        let prepared = prepare_composition_html(html,"intro",3.5,1080,1920,"30000/1001").unwrap();
        assert!(prepared.contains(r#"data-width="1080""#));
        assert!(prepared.contains(r#"data-height="1920""#));
        assert!(prepared.contains(r#"data-duration="3.5""#));
        assert!(prepared.contains(r#"data-fps="30000/1001""#));
    }


    #[test]
    fn motion_assertions_serialize_a_versioned_project_level_spec() {
        let assertions = json!([
            {"kind":"appearsBy","selector":"#headline","bySec":0.5},
            {"kind":"before","a":"#headline","b":"#cta"},
            {"kind":"staysInFrame","selector":".card"},
            {"kind":"keepsMoving","withinSelector":".scene","maxStaticSec":1.5}
        ]);
        let (content, count) = build_motion_spec(&assertions, Some(6.0)).unwrap();
        let spec: Value = serde_json::from_str(&content).unwrap();
        assert_eq!(count, 4);
        assert_eq!(spec["version"], 1);
        assert_eq!(spec["duration"], 6.0);
        assert_eq!(spec["assertions"].as_array().unwrap().len(), 4);
        assert_eq!(spec["assertions"][3]["maxStaticSec"], 1.5);
    }

    #[test]
    fn motion_assertions_reject_unknown_fields_kinds_and_invalid_thresholds() {
        for assertions in [
            json!([{"kind":"unknown","selector":"#x"}]),
            json!([{"kind":"appearsBy","selector":"#x","bySec":-0.1}]),
            json!([{"kind":"staysInFrame","selector":"  "}]),
            json!([{"kind":"keepsMoving","withinSelector":"*"}]),
            json!([{"kind":"keepsMoving","maxStaticSec":0}]),
            json!([{"kind":"staysInFrame","selector":".card","extra":true}]),
        ] {
            assert!(build_motion_spec(&assertions, Some(5.0)).is_err(), "{assertions}");
        }
    }

    #[test]
    fn motion_assertions_are_bounded() {
        let too_many = Value::Array((0..=MAX_MOTION_ASSERTIONS)
            .map(|_| json!({"kind":"staysInFrame","selector":".card"}))
            .collect());
        assert!(build_motion_spec(&too_many, Some(5.0)).is_err());
    }

    #[test]
    fn motion_sidecar_requires_explicit_replace_and_keeps_existing_content_safe() {
        let temp = tempdir().unwrap();
        let first = r#"{"version":1,"assertions":[{"kind":"staysInFrame","selector":".card"}]}"#;
        let second = r#"{"version":1,"assertions":[{"kind":"keepsMoving"}]}"#;
        let path = write_motion_spec(temp.path(), first, false).unwrap();
        assert_eq!(path.file_name().unwrap(), "index.motion.json");
        assert_eq!(fs::read_to_string(&path).unwrap(), first);
        assert!(write_motion_spec(temp.path(), second, false).is_err());
        write_motion_spec(temp.path(), second, true).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), second);
    }


    #[cfg(unix)]
    #[test]
    fn motion_sidecar_refuses_symbolic_link_destinations() {
        let temp = tempdir().unwrap();
        let outside = temp.path().join("outside.json");
        fs::write(&outside, "{}").unwrap();
        std::os::unix::fs::symlink(&outside, temp.path().join("index.motion.json")).unwrap();
        assert!(write_motion_spec(temp.path(), "{}", true).is_err());
        assert_eq!(fs::read_to_string(outside).unwrap(), "{}");
    }

    #[cfg(windows)]
    #[test]
    fn motion_sidecar_refuses_symbolic_link_destinations() {
        let temp = tempdir().unwrap();
        let outside = temp.path().join("outside.json");
        fs::write(&outside, "{}").unwrap();
        let link = temp.path().join("index.motion.json");
        if let Err(error) = std::os::windows::fs::symlink_file(&outside, &link) {
            eprintln!("Skipping Windows motion-sidecar symlink creation because the runner denied it: {error}");
            return;
        }
        assert!(write_motion_spec(temp.path(), "{}", true).is_err());
        assert_eq!(fs::read_to_string(outside).unwrap(), "{}");
    }

    #[test]
    fn motion_assert_schema_is_explicit_and_bounded() {
        let contract = schema("hyperframes_motion_assert");
        let args = json!({
            "path":"C:/SceneBuilderProject",
            "assertions":[
                {"kind":"appearsBy","selector":"#headline","bySec":0.5},
                {"kind":"before","a":"#headline","b":"#cta"},
                {"kind":"staysInFrame","selector":".card"},
                {"kind":"keepsMoving","withinSelector":".scene"}
            ]
        });
        assert!(crate::schema::check(
            &contract,&args,&contract,"hyperframes_motion_assert"
        ).is_ok());
        let invalid = json!({"path":"C:/SceneBuilderProject","assertions":[]});
        assert!(crate::schema::check(
            &contract,&invalid,&contract,"hyperframes_motion_assert"
        ).is_err());
    }

    #[test]
    fn native_mount_uses_official_nested_composition_contract() {
        let temp = tempdir().unwrap();
        let workspace = temp.path();
        fs::create_dir_all(workspace.join("compositions")).unwrap();
        fs::write(workspace.join("index.html"),r#"<div id="root" data-composition-id="root" data-width="1920" data-height="1080" data-duration="1"></div>"#).unwrap();
        fs::write(workspace.join("compositions/intro.html"),r#"<template><div id="root" data-composition-id="intro"></div></template>"#).unwrap();

        // Windows canonicalize() returns an extended-length path; production passes this canonical workspace.
        let workspace = fs::canonicalize(workspace).unwrap();

        mount_composition(&workspace,"intro","compositions/intro.html",2.0,4.0,7,1920,1080,Some(r#"{"title":"A & B"}"#)).unwrap();
        let first = fs::read_to_string(workspace.join("index.html")).unwrap();
        assert!(first.contains(r#"data-composition-src="compositions/intro.html""#));
        assert!(first.contains(r#"data-start="2""#));
        assert!(first.contains(r#"data-duration="4""#));
        assert!(first.contains(r#"data-track-index="7""#));
        assert!(first.contains(r#"data-variable-values="{&quot;title&quot;:&quot;A &amp; B&quot; }""#) || first.contains(r#"data-variable-values="{&quot;title&quot;:&quot;A &amp; B&quot;}"#));
        assert!(!first.contains("<iframe"));

        mount_composition(&workspace,"intro","compositions/intro.html",5.0,6.0,9,1920,1080,None).unwrap();
        let second = fs::read_to_string(workspace.join("index.html")).unwrap();
        assert_eq!(second.matches(r#"data-composition-id="intro""#).count(),1);
        assert!(second.contains(r#"data-start="5""#));
        assert!(second.contains(r#"data-duration="6""#));
        assert!(second.contains(r#"data-track-index="9""#));
    }

    #[cfg(unix)]
    #[test]
    fn workspace_file_guard_rejects_symlink_escape() {
        let temp = tempdir().unwrap();
        let workspace = temp.path().join("HyperFrames");
        let outside = temp.path().join("outside.html");
        fs::create_dir_all(&workspace).unwrap();
        fs::write(&outside,"outside").unwrap();
        std::os::unix::fs::symlink(&outside,workspace.join("escape.html")).unwrap();
        assert!(checked_workspace_file("escape.html",&workspace).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn workspace_file_guard_rejects_symlink_escape() {
        let temp = tempdir().unwrap();
        let workspace = temp.path().join("HyperFrames");
        let outside = temp.path().join("outside.html");
        fs::create_dir_all(&workspace).unwrap();
        fs::write(&outside,"outside").unwrap();
        let link = workspace.join("escape.html");
        if let Err(error) = std::os::windows::fs::symlink_file(&outside,&link) {
            eprintln!("Skipping Windows symlink creation because the runner denied it: {error}");
            return;
        }
        assert!(checked_workspace_file("escape.html",&workspace).is_err());
    }

    #[test]
    fn workspace_file_guard_rejects_parent_traversal() {
        let temp = tempdir().unwrap();
        let workspace = temp.path().join("HyperFrames");
        fs::create_dir_all(&workspace).unwrap();
        fs::write(temp.path().join("outside.html"),"outside").unwrap();
        assert!(checked_workspace_file("../outside.html",&workspace).is_err());
    }

    #[test]
    fn workspace_directory_guard_rejects_unsafe_relative_paths() {
        let temp = tempdir().unwrap();
        let workspace = temp.path().join("HyperFrames");
        fs::create_dir_all(&workspace).unwrap();
        for relative in ["", ".", "..", "../outside", "nested/assets", r"..\outside", r"C:\outside"] {
            assert!(
                checked_workspace_dir(relative,&workspace).is_err(),
                "unsafe workspace folder was accepted: {relative:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn workspace_file_guard_rejects_internal_symlink() {
        let temp = tempdir().unwrap();
        let workspace = temp.path().join("HyperFrames");
        fs::create_dir_all(&workspace).unwrap();
        fs::write(workspace.join("real.html"),"inside").unwrap();
        std::os::unix::fs::symlink(workspace.join("real.html"),workspace.join("alias.html")).unwrap();
        assert!(checked_workspace_file("alias.html",&workspace).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn workspace_file_guard_rejects_internal_symlink() {
        let temp = tempdir().unwrap();
        let workspace = temp.path().join("HyperFrames");
        fs::create_dir_all(&workspace).unwrap();
        fs::write(workspace.join("real.html"),"inside").unwrap();
        let link = workspace.join("alias.html");
        if let Err(error) = std::os::windows::fs::symlink_file(workspace.join("real.html"),&link) {
            eprintln!("Skipping Windows symlink creation because the runner denied it: {error}");
            return;
        }
        assert!(checked_workspace_file("alias.html",&workspace).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn workspace_directory_guard_rejects_symlink_escape() {
        let temp = tempdir().unwrap();
        let workspace = temp.path().join("HyperFrames");
        let outside = temp.path().join("outside");
        fs::create_dir_all(&workspace).unwrap();
        fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside,workspace.join("assets")).unwrap();
        assert!(checked_workspace_dir("assets",&workspace).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn workspace_directory_guard_rejects_symlink_escape() {
        let temp = tempdir().unwrap();
        let workspace = temp.path().join("HyperFrames");
        let outside = temp.path().join("outside");
        fs::create_dir_all(&workspace).unwrap();
        fs::create_dir_all(&outside).unwrap();
        let link = workspace.join("assets");
        if let Err(error) = std::os::windows::fs::symlink_dir(&outside,&link) {
            eprintln!("Skipping Windows symlink creation because the runner denied it: {error}");
            return;
        }
        assert!(checked_workspace_dir("assets",&workspace).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn workspace_root_guard_rejects_symlink_escape() {
        let temp = tempdir().unwrap();
        let project = temp.path().join("Project");
        let outside = temp.path().join("outside");
        fs::create_dir_all(&project).unwrap();
        fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside,project.join(WORKSPACE_NAME)).unwrap();
        assert!(workspace_path(&project).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn workspace_root_guard_rejects_symlink_escape() {
        let temp = tempdir().unwrap();
        let project = temp.path().join("Project");
        let outside = temp.path().join("outside");
        fs::create_dir_all(&project).unwrap();
        fs::create_dir_all(&outside).unwrap();
        let link = project.join(WORKSPACE_NAME);
        if let Err(error) = std::os::windows::fs::symlink_dir(&outside,&link) {
            eprintln!("Skipping Windows symlink creation because the runner denied it: {error}");
            return;
        }
        assert!(workspace_path(&project).is_err());
    }

    #[test]
    fn file_fingerprint_is_stable_for_unchanged_media() {
        let temp = tempdir().unwrap();
        let source = temp.path().join("source.bin");
        fs::write(&source,b"same bytes").unwrap();
        assert_eq!(file_fingerprint(&source).unwrap(),file_fingerprint(&source).unwrap());
    }

    #[test]
    fn installed_file_list_includes_written_and_preserved_paths() {
        let temp = tempdir().unwrap();
        let workspace = temp.path();
        fs::create_dir_all(workspace.join("blocks")).unwrap();
        fs::create_dir_all(workspace.join("components")).unwrap();
        fs::write(workspace.join("blocks/card.html"),"block").unwrap();
        fs::write(workspace.join("components/shared.html"),"component").unwrap();
        let workspace = fs::canonicalize(workspace).unwrap();
        let written = workspace.join("blocks/card.html").to_string_lossy().into_owned();
        let preserved = workspace.join("components/shared.html").to_string_lossy().into_owned();
        let payload = json!({"written":[written],"preserved":[preserved]});
        let files = relative_installed_files(&payload,&workspace);
        assert_eq!(files,vec!["blocks/card.html".to_owned(),"components/shared.html".to_owned()]);
    }

    #[test]
    fn imported_render_must_match_project_dimensions_and_frame_rate() {
        let view = json!({
            "project":{
                "activeTimelineId":"t1",
                "timelines":[{
                    "id":"t1",
                    "video":{"width":1920,"height":1080,"rateNum":30000,"rateDen":1001,"colorSpace":"sdr"},
                    "clips":[]
                }]
            }
        });
        let media = json!({"width":1920,"height":1080,"frameRateFraction":"30000/1001","duration":12.5});
        assert_eq!(validate_render_media(&media,&view).unwrap(),12.5);
        let wrong_size = json!({"width":1280,"height":720,"frameRateFraction":"30000/1001","duration":12.5});
        assert!(validate_render_media(&wrong_size,&view).is_err());
        let wrong_rate = json!({"width":1920,"height":1080,"frameRateFraction":"25/1","duration":12.5});
        assert!(validate_render_media(&wrong_rate,&view).is_err());
        let wrapped_width = json!({"width":4294969216u64,"height":1080,"frameRateFraction":"30000/1001","duration":12.5});
        assert!(validate_render_media(&wrapped_width,&view).is_err());
        let non_finite_rate = json!({"width":1920,"height":1080,"frameRateFraction":"NaN","duration":12.5});
        assert!(validate_render_media(&non_finite_rate,&view).is_err());
    }

    #[test]
    fn asset_copy_never_overwrites_an_existing_destination() {
        let temp = tempdir().unwrap();
        let source = temp.path().join("source.bin");
        let target = temp.path().join("target.bin");
        fs::write(&source,b"new").unwrap();
        fs::write(&target,b"old").unwrap();
        assert!(!files_equal(&source,&target).unwrap());
        assert!(link_or_copy_new_file(&source,&target).is_err());
        assert_eq!(fs::read(&target).unwrap(),b"old");
    }

    #[test]
    fn media_inputs_accept_workspace_relative_paths_but_not_project_escapes() {
        let temp = tempdir().unwrap();
        let root = temp.path().join("project");
        let workspace = root.join("HyperFrames");
        fs::create_dir_all(workspace.join("assets")).unwrap();
        fs::write(workspace.join("assets/clip.mp4"),b"video").unwrap();
        fs::write(temp.path().join("outside.mp4"),b"outside").unwrap();

        let root = fs::canonicalize(root).unwrap();
        let workspace = fs::canonicalize(workspace).unwrap();

        assert_eq!(
            checked_input_file("assets/clip.mp4",&root,&workspace).unwrap(),
            fs::canonicalize(workspace.join("assets/clip.mp4")).unwrap()
        );
        assert!(checked_input_file("../../outside.mp4",&root,&workspace).is_err());
    }

    #[test]
    fn frame_rate_parser_accepts_integer_and_rational_values() {
        assert_eq!(parse_frame_rate("30"),Some(30.0));
        assert!((parse_frame_rate("30000/1001").unwrap()-29.97002997).abs()<0.000001);
        assert_eq!(parse_frame_rate("30/0"),None);
        assert_eq!(parse_frame_rate("0"),None);
        assert_eq!(parse_frame_rate("-30"),None);
        assert_eq!(parse_frame_rate("NaN"),None);
        assert_eq!(parse_frame_rate("inf"),None);
        assert_eq!(parse_frame_rate("30/NaN"),None);
    }

    #[test]
    fn clip_id_validation_rejects_duplicates_and_empty_values() {
        assert!(validate_unique_clip_ids(&[json!("a"),json!("b")]).is_ok());
        assert!(validate_unique_clip_ids(&[json!("a"),json!("a")]).is_err());
        assert!(validate_unique_clip_ids(&[json!("")]).is_err());
    }

    #[test]
    fn created_track_selection_prefers_the_edit_response_id() {
        let before = vec![json!({"id":"T1"})];
        let after = vec![json!({"id":"T1"}),json!({"id":"T2"}),json!({"id":"T3"})];
        assert_eq!(newly_added_track_id(&before,&after,Some("T2")),Some("T2"));
        assert_eq!(newly_added_track_id(&before,&after,None),None);
        let one_new = vec![json!({"id":"T1"}),json!({"id":"T2"})];
        assert_eq!(newly_added_track_id(&before,&one_new,None),Some("T2"));
    }

    #[test]
    fn render_clip_verification_checks_source_timing_and_mute_state() {
        let clip = json!({"mediaId":"M1","trackId":"T2","start":3.0,"duration":5.0,"muted":true});
        assert!(clip_matches_render(&clip,"M1","T2",3.0,5.0,false));
        assert!(clip_matches_render(&clip,"M1","T2",3.0,5.0,true));
        assert!(!clip_matches_render(&clip,"M1","T2",3.0,6.0,false));
        let unmuted = json!({"mediaId":"M1","trackId":"T2","start":3.0,"duration":5.0,"muted":false});
        assert!(!clip_matches_render(&unmuted,"M1","T2",3.0,5.0,true));
    }

    #[test]
    fn track_overlap_detection_uses_timeline_intervals() {
        let clips = vec![
            json!({"trackId":"T1","start":0.0,"duration":5.0}),
            json!({"trackId":"T2","start":2.0,"duration":3.0})
        ];
        assert!(track_has_overlap(&clips,"T1",4.0,2.0));
        assert!(!track_has_overlap(&clips,"T1",5.0,2.0));
        assert!(track_has_overlap(&clips,"T2",2.0,1.0));
    }

    #[test]
    fn default_render_track_is_the_topmost_visible_editable_track() {
        let tracks = vec![
            json!({"id":"T1","visible":true}),
            json!({"id":"T2","visible":false}),
            json!({"id":"T3","visible":true})
        ];
        assert_eq!(topmost_visible_editable_track(&tracks,None),Some("T3"));
        let editable = vec!["T1".to_owned()];
        assert_eq!(topmost_visible_editable_track(&tracks,Some(&editable)),Some("T1"));
        let none_editable = vec!["T2".to_owned()];
        assert_eq!(topmost_visible_editable_track(&tracks,Some(&none_editable)),None);
    }

    #[test]
    fn occupied_upper_track_prevents_render_from_being_hidden() {
        let tracks = vec![
            json!({"id":"T1","visible":true}),
            json!({"id":"T2","visible":true})
        ];
        let clips = vec![
            json!({"trackId":"T2","start":2.0,"duration":3.0})
        ];
        assert!(track_obscured_by_above(&clips,&tracks,"T1",2.5,1.0));
        assert!(!track_obscured_by_above(&clips,&tracks,"T1",5.0,1.0));
        assert!(!track_obscured_by_above(&clips,&tracks,"T2",2.5,1.0));
    }

    #[test]
    fn noneditable_upper_track_cannot_hide_default_render() {
        let tracks = vec![
            json!({"id":"T1","visible":true}),
            json!({"id":"T2","visible":true})
        ];
        let editable = vec!["T1".to_owned()];
        let clips = vec![
            json!({"trackId":"T2","start":2.0,"duration":3.0})
        ];
        assert_eq!(topmost_visible_editable_track(&tracks,Some(&editable)),Some("T1"));
        assert!(!track_accepts_render(&clips,&tracks,"T1",2.5,1.0,false));
        assert!(track_accepts_render(&clips,&tracks,"T1",2.5,1.0,true));
        assert!(track_accepts_render(&clips,&tracks,"T1",5.0,1.0,false));
    }

    #[test]
    fn upper_audio_track_does_not_obscure_a_render() {
        let tracks = vec![
            json!({"id":"T1","visible":true}),
            json!({"id":"T2","visible":true})
        ];
        let clips = vec![
            json!({"trackId":"T2","kind":"audio","start":2.0,"duration":3.0})
        ];
        assert!(!track_has_visual_overlap(&clips,"T2",2.5,1.0));
        assert!(!track_obscured_by_above(&clips,&tracks,"T1",2.5,1.0));
        assert!(track_accepts_render(&clips,&tracks,"T1",2.5,1.0,false));
    }
    #[test]
    fn signal_validation_rejects_lost_alpha_and_hdr_fallback() {
        assert!(validate_signal_metadata(&json!({"pix_fmt":"yuv420p"}),"sdr","mov").is_err());
        assert!(validate_signal_metadata(&json!({"pix_fmt":"yuva444p12le"}),"sdr","mov").is_ok());
        let hlg = json!({"codec_name":"hevc","pix_fmt":"yuv420p10le","color_primaries":"bt2020","color_transfer":"arib-std-b67"});
        assert!(validate_signal_metadata(&hlg,"hlg","mp4").is_ok());
        assert!(validate_signal_metadata(&hlg,"pq","mp4").is_err());
        assert!(validate_signal_metadata(&hlg,"sdr","mp4").is_err());
        assert!(validate_signal_metadata(&json!({"codec_name":"h264","pix_fmt":"yuv420p"}),"hlg","mp4").is_err());
    }

    #[test]
    fn cut_overlay_is_frame_aligned_and_keeps_source_timing() {
        let view = json!({"project":{"activeTimelineId":"main","timelines":[{
            "id":"main","video":{"rateNum":30,"rateDen":1},"clips":[
                {"id":"out","trackId":"V1","kind":"video","start":0.0,"duration":5.0},
                {"id":"in","trackId":"V1","kind":"image","start":5.0,"duration":5.0}
            ]
        }]}});
        let original = view.clone();
        assert_eq!(overlay_start(&json!({"cutClipId":"in"}),&view,2.0).unwrap(),4.0);
        assert_eq!(overlay_start(&json!({"cutClipId":"in","offsetFrames":3}),&view,2.0).unwrap(),4.1);
        assert!(overlay_start(&json!({"cutClipId":"out"}),&view,2.0).is_err());
        assert!(overlay_start(&json!({"cutClipId":"in","offsetFrames":300}),&view,2.0).is_err());
        assert_eq!(view,original);
    }

    #[test]
    fn transparent_encoding_is_explicit_and_never_silent_hdr_fallback() {
        let sdr = json!({"project":{"timelines":[{"video":{"colorSpace":"sdr"}}]}});
        assert!(validate_render_options(&sdr,&json!({"format":"mov"})).is_err());
        assert!(validate_render_options(&sdr,&json!({"format":"mov","encoder":"software"})).is_ok());
        let hdr = json!({"project":{"timelines":[{"video":{"colorSpace":"pq"}}]}});
        assert!(validate_render_options(&hdr,&json!({"format":"mov","encoder":"software"})).is_err());
        assert!(validate_render_options(&hdr,&json!({"format":"mp4"})).is_ok());
    }

    #[test]
    fn native_source_span_covers_every_bound_composition() {
        let temp = tempdir().unwrap();
        let workspace = temp.path().join(WORKSPACE_NAME);
        fs::create_dir_all(workspace.join("compositions")).unwrap();
        fs::write(workspace.join("index.html"), "<html></html>").unwrap();
        fs::write(workspace.join("compositions/first.html"), "<template></template>").unwrap();
        fs::write(workspace.join("compositions/second.html"), "<template></template>").unwrap();
        let manifest = json!({
            "schemaVersion":1,"engine":"HyperFrames","bindings":[
                {"compositionId":"first","source":"compositions/first.html","timelineId":"main",
                 "timelineStart":2.0,"timelineDuration":4.0,"compositionDuration":4.0,
                 "sourceOffset":0.0,"speed":1.0,"trackIndex":0},
                {"compositionId":"second","source":"compositions/second.html","timelineId":"main",
                 "timelineStart":12.0,"timelineDuration":3.0,"compositionDuration":3.0,
                 "sourceOffset":0.0,"speed":1.0,"trackIndex":0}
            ]
        });
        fs::write(workspace.join("scene-builder-bindings.json"), serde_json::to_vec(&manifest).unwrap()).unwrap();
        let timeline = json!({
            "id":"main",
            "tracks":[{"id":"V1","visible":true,"extra":{}}],
            "clips":[{"id":"footage","trackId":"V1","kind":"video"}]
        });
        assert_eq!(native_source_duration(&workspace, &timeline).unwrap(), 15.0);
    }

    #[test]
    fn native_source_span_rejects_foreign_timelines_and_escaping_sources() {
        let temp = tempdir().unwrap();
        let workspace = temp.path().join(WORKSPACE_NAME);
        fs::create_dir_all(workspace.join("compositions")).unwrap();
        fs::write(workspace.join("index.html"), "<html></html>").unwrap();
        fs::write(workspace.join("compositions/scene.html"), "<template></template>").unwrap();
        let base = json!({
            "schemaVersion":1,"engine":"HyperFrames","bindings":[{
                "compositionId":"scene","source":"compositions/scene.html","timelineId":"main",
                "timelineStart":0.0,"timelineDuration":2.0,"compositionDuration":2.0,
                "sourceOffset":0.0,"speed":1.0,"trackIndex":0
            }]
        });
        fs::write(workspace.join("scene-builder-bindings.json"), serde_json::to_vec(&base).unwrap()).unwrap();
        let timeline = json!({
            "id":"main",
            "tracks":[{"id":"V1","visible":true,"extra":{}}],
            "clips":[{"id":"footage","trackId":"V1","kind":"video"}]
        });
        let mut other_timeline = timeline.clone();
        other_timeline["id"] = json!("other");
        assert!(native_source_duration(&workspace, &other_timeline).is_err());
        let mut invalid_target = base.clone();
        invalid_target["bindings"][0]["targetTrackId"] = json!("missing");
        fs::write(workspace.join("scene-builder-bindings.json"), serde_json::to_vec(&invalid_target).unwrap()).unwrap();
        assert!(native_source_duration(&workspace, &timeline).is_err());
        let mut escaping = base;
        escaping["bindings"][0]["source"] = json!("../outside.html");
        fs::write(workspace.join("scene-builder-bindings.json"), serde_json::to_vec(&escaping).unwrap()).unwrap();
        assert!(native_source_duration(&workspace, &timeline).is_err());
    }

    #[test]
    fn native_source_attachment_is_registered_as_a_path_only_live_action() {
        assert!(is_action("hyperframes_add_source"));
        let contract = schema("hyperframes_add_source");
        let args = json!({"path":"C:/SceneBuilderProject"});
        assert!(crate::schema::check(&contract, &args, &contract, "hyperframes_add_source").is_ok());
        assert!(crate::schema::check(
            &contract, &json!({"path":"C:/SceneBuilderProject","start":0}),
            &contract, "hyperframes_add_source"
        ).is_err());
    }


    #[test]
    fn native_source_clip_lookup_detects_an_existing_workspace_anchor() {
        let project = json!({
            "activeTimelineId":"main",
            "timelines":[{
                "id":"main",
                "clips":[{
                    "id":"c-native-hf",
                    "kind":"layer",
                    "hyperframesWorkspace":"C:/Projects/Cut/HyperFrames"
                }]
            }]
        });
        assert_eq!(
            native_source_clip_id(&project, "C:/Projects/Cut/HyperFrames").as_deref(),
            Some("c-native-hf")
        );
    }


}
