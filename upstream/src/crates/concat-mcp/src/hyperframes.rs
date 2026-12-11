// SPDX-License-Identifier: AGPL-3.0-or-later
//! HyperFrames integration for the existing Scene Builder MCP.
//!
//! HyperFrames authors and renders a complete scene locally. The rendered
//! H.264 asset is imported through the normal Scene Builder API and placed
//! on the active timeline. Scene Builder remains responsible for the final
//! project render through its existing GPU export path.
use crate::backend::Backend;
use crate::production;
use concat_api::{ApiError, ErrorCode, Request};
use serde_json::{json, Value};
use std::{
    env,
    fs::{self, File},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const WORKSPACE_NAME: &str = "HyperFrames";
const MAX_HTML_BYTES: usize = 2 * 1024 * 1024;
const MAX_SOURCE_CLIPS: usize = 100;
const DEFAULT_PAGE_SIZE: usize = 100;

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
            | "hyperframes_check"
            | "hyperframes_media"
            | "hyperframes_render"
    )
}

pub fn schema(name: &str) -> Value {
    let path = json!({"type":"string","minLength":1,"maxLength":4096});
    match name {
        "hyperframes_doctor" => json!({
            "type":"object","properties":{},"additionalProperties":false
        }),
        "hyperframes_project" | "hyperframes_check" => json!({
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
            "anyOf":[{"required":["query"]},{"required":["tag"]}],
            "additionalProperties":false
        }),
        "hyperframes_add" => json!({
            "type":"object",
            "properties":{
                "path":path,
                "item":{"type":"string","minLength":1,"maxLength":128},
                "start":{"type":"number","minimum":0,"maximum":86400},
                "duration":{"type":"number","exclusiveMinimum":0,"maximum":86400}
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
                "replaceExisting":{"type":"boolean"}
            },
            "required":["path","compositionId","html","start","duration"],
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
                "selector":{"type":"string","minLength":1,"maxLength":512},
                "file":{"type":"string","minLength":1,"maxLength":4096},
                "grading":{"type":"object","maxProperties":64},
                "apply":{"type":"boolean"}
            },
            "required":["path","operation"],
            "additionalProperties":false
        }),
        "hyperframes_render" => json!({
            "type":"object",
            "properties":{
                "path":path,
                "expectedRevision":{"type":"string","minLength":1,"maxLength":128},
                "start":{"type":"number","minimum":0,"maximum":86400},
                "trackId":{"type":"string","minLength":1,"maxLength":128},
                "quality":{"type":"string","enum":["draft","looks","delivery","standard","high"]}
            },
            "required":["path","expectedRevision"],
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
        "hyperframes_check" => check(args, backend),
        "hyperframes_media" => media(args, backend),
        "hyperframes_render" => render_import(args, backend),
        _ => Err(ApiError::invalid(format!("unknown HyperFrames action {name:?}"))),
    }
}

#[derive(Debug)]
struct CliOutput {
    stdout: String,
    stderr: String,
}

#[derive(Debug)]
struct CliCommand {
    program: PathBuf,
    prefix: Vec<String>,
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

fn find_in_path(names: &[&str]) -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    for directory in env::split_paths(&path) {
        for name in names {
            let candidate = directory.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn node_executable() -> Option<PathBuf> {
    if let Some(configured) = env::var_os("SCENEBUILDER_NODE") {
        let path = PathBuf::from(configured);
        if path.is_file() {
            return Some(path);
        }
    }
    if cfg!(windows) {
        find_in_path(&["node.exe", "node"])
    } else {
        find_in_path(&["node"])
    }
}

fn cli_from_mjs(script: PathBuf) -> Result<CliCommand, ApiError> {
    if !script.is_file() {
        return Err(refused(format!(
            "HyperFrames entrypoint does not exist: {}",
            script.display()
        )));
    }
    let node = node_executable().ok_or_else(|| {
        refused("Node.js 22.19 or newer is required. Install Node.js, then install HyperFrames with npm install -g hyperframes.")
    })?;
    Ok(CliCommand {
        program: node,
        prefix: vec![script.to_string_lossy().into_owned()],
    })
}

fn cli_from_windows_shim(shim: &Path) -> Option<CliCommand> {
    let text = fs::read_to_string(shim).ok()?;
    let normalized = text.replace('/', "\\");
    if !normalized.to_ascii_lowercase().contains("node_modules\\hyperframes\\bin\\hyperframes.mjs") {
        return None;
    }
    let parent = shim.parent()?;
    let relative = PathBuf::from("node_modules")
        .join("hyperframes")
        .join("bin")
        .join("hyperframes.mjs");
    let candidates = [
        parent.join(&relative),
        parent.join("..").join(&relative),
        parent.join("..").join("hyperframes").join("bin").join("hyperframes.mjs"),
    ];
    let script = candidates.into_iter().find(|candidate| candidate.is_file())?;
    let node = node_executable()?;
    Some(CliCommand {
        program: node,
        prefix: vec![script.to_string_lossy().into_owned()],
    })
}

fn resolve_cli() -> Result<CliCommand, ApiError> {
    if let Some(configured) = env::var_os("SCENEBUILDER_HYPERFRAMES") {
        let path = PathBuf::from(configured);
        if path.extension().and_then(|ext|ext.to_str()).is_some_and(|ext| ext.eq_ignore_ascii_case("mjs") || ext.eq_ignore_ascii_case("js")) {
            return cli_from_mjs(path);
        }
        if cfg!(windows)
            && path.extension().and_then(|ext|ext.to_str()).is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
        {
            return cli_from_windows_shim(&path).ok_or_else(|| {
                refused("Could not resolve the HyperFrames Node entrypoint from SCENEBUILDER_HYPERFRAMES. Point it at the installed hyperframes.mjs file instead.")
            });
        }
        if path.is_file() {
            return Ok(CliCommand {
                program: path,
                prefix: Vec::new(),
            });
        }
        return Err(refused(format!(
            "SCENEBUILDER_HYPERFRAMES does not exist: {}",
            path.display()
        )));
    }

    if cfg!(windows) {
        if let Some(path) = find_in_path(&["hyperframes.cmd", "hyperframes.bat"]) {
            return cli_from_windows_shim(&path).ok_or_else(|| {
                refused("Found the HyperFrames Windows shim but could not locate node_modules/hyperframes/bin/hyperframes.mjs. Reinstall HyperFrames with npm install -g hyperframes or set SCENEBUILDER_HYPERFRAMES to the .mjs entrypoint.")
            });
        }
        if let Some(path) = find_in_path(&["hyperframes.exe"]) {
            return Ok(CliCommand { program: path, prefix: Vec::new() });
        }
    } else if let Some(path) = find_in_path(&["hyperframes"]) {
        return Ok(CliCommand { program: path, prefix: Vec::new() });
    }

    Err(refused(
        "HyperFrames CLI was not found. Install Node.js 22.19 or newer and run npm install -g hyperframes. The Scene Builder MCP integration uses your local HyperFrames installation; it does not install packages or sign in automatically.",
    ))
}

fn run_cli(
    arguments: &[String],
    cwd: &Path,
    timeout_seconds: u64,
) -> Result<CliOutput, ApiError> {
    let cli = resolve_cli()?;
    let log_dir = env::temp_dir().join("scene-builder-hyperframes-mcp");
    fs::create_dir_all(&log_dir).map_err(|error| failed(format!("Could not create HyperFrames log directory: {error}")))?;
    let stem = format!("hf-{}-{}", std::process::id(), now_millis());
    let stdout_path = log_dir.join(format!("{stem}.out"));
    let stderr_path = log_dir.join(format!("{stem}.err"));
    let stdout_file = File::create(&stdout_path).map_err(|error| failed(format!("Could not create HyperFrames stdout log: {error}")))?;
    let stderr_file = File::create(&stderr_path).map_err(|error| failed(format!("Could not create HyperFrames stderr log: {error}")))?;

    let mut command = Command::new(&cli.program);
    command
        .args(&cli.prefix)
        .args(arguments)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file));

    let mut child = command
        .spawn()
        .map_err(|error| refused(format!("Could not start HyperFrames CLI: {error}")))?;
    let deadline = Instant::now() + Duration::from_secs(timeout_seconds.max(1));
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(100)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                let stderr = fs::read_to_string(&stderr_path).unwrap_or_default();
                let _ = fs::remove_file(&stdout_path);
                let _ = fs::remove_file(&stderr_path);
                return Err(failed(format!(
                    "HyperFrames command timed out after {timeout_seconds}s. {}",
                    tail(&stderr, 2400)
                )));
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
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
    if !status.success() {
        return Err(failed(format!(
            "HyperFrames exited with {status}. {}",
            tail(if stderr.trim().is_empty() { &stdout } else { &stderr }, 4000)
        )));
    }
    Ok(CliOutput { stdout, stderr })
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

fn require_sdr(view: &Value) -> Result<(), ApiError> {
    let color_space = project_color_space(view);
    if color_space != "sdr" {
        return Err(refused(format!(
            "The current HyperFrames GPU-import path is SDR-only; the active Scene Builder timeline is {color_space}. No render or timeline change was made."
        )));
    }
    Ok(())
}

fn sync_root_settings(workspace: &Path, view: &Value) -> Result<(), ApiError> {
    let index = workspace.join("index.html");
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
    if workspace.exists() {
        let canonical = fs::canonicalize(&workspace)
            .map_err(|error| failed(format!("Could not resolve the HyperFrames workspace: {error}")))?;
        if !canonical.starts_with(project_root) {
            return Err(refused("The HyperFrames workspace resolves outside the Scene Builder project"));
        }
        Ok(canonical)
    } else {
        Ok(workspace)
    }
}

fn ensure_workspace(project_root: &Path, view: &Value) -> Result<PathBuf, ApiError> {
    let workspace = workspace_path(project_root)?;
    let index = workspace.join("index.html");
    if index.is_file() {
        sync_root_settings(&workspace,view)?;
        return Ok(workspace);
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
    let workspace = workspace_path(project_root)?;
    sync_root_settings(&workspace,view)?;
    Ok(workspace)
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
    let workspace = ensure_workspace(&root, &view)?;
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
    basename
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '.' | '-' | '_') {
                character
            } else {
                '_'
            }
        })
        .collect()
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
    let view = project_view(backend, path)?;
    require_revision(&view, expected)?;
    let project = project_object(&view)?;
    let timeline = active_timeline(project)?;
    let clips = timeline.get("clips").and_then(Value::as_array).cloned().unwrap_or_default();
    let media = project.get("media").and_then(Value::as_array).cloned().unwrap_or_default();
    let root = canonical_project(path)?;
    let workspace = ensure_workspace(&root, &view)?;
    let assets = workspace.join("assets");
    fs::create_dir_all(&assets).map_err(|error| failed(format!("Could not create HyperFrames assets folder: {error}")))?;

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
        let source = fs::canonicalize(source_text)
            .map_err(|error| failed(format!("Could not resolve source media {source_text:?}: {error}")))?;
        if !source.is_file() {
            return Err(failed(format!("Source media file is missing: {}", source.display())));
        }
        let name = item.get("name").and_then(Value::as_str).unwrap_or("media");
        let filename = format!("{}-{}", safe_filename(media_id), safe_filename(name));
        let mut target = assets.join(&filename);
        if target.exists() {
            let source_size = fs::metadata(&source).map(|meta| meta.len()).unwrap_or(0);
            let target_size = fs::metadata(&target).map(|meta| meta.len()).unwrap_or(u64::MAX);
            if source_size != target_size {
                let stem = Path::new(&filename).file_stem().and_then(|v|v.to_str()).unwrap_or("media");
                let extension = Path::new(&filename).extension().and_then(|v|v.to_str()).unwrap_or("");
                let suffix = if extension.is_empty() { String::new() } else { format!(".{extension}") };
                target = assets.join(format!("{stem}-{}{}", now_millis(), suffix));
            }
        }
        if !target.exists() {
            fs::copy(&source, &target)
                .map_err(|error| failed(format!("Could not copy {} into the HyperFrames workspace: {error}", source.display())))?;
        }
        let size = fs::metadata(&target).map(|meta| meta.len()).unwrap_or(0);
        copied.push(json!({
            "clipId":clip_id,
            "mediaId":media_id,
            "trackId":clip.get("trackId"),
            "name":name,
            "kind":kind,
            "relativePath":format!("assets/{}",target.file_name().and_then(|v|v.to_str()).unwrap_or("media")),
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
        "note":"Original Scene Builder media was copied, never moved or modified. Use each relativePath in the HyperFrames HTML."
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
    if let Some(limit) = args.get("limit").and_then(Value::as_u64) {
        let limit = limit as usize;
        if let Some(rows) = payload.as_array_mut() {
            rows.truncate(limit);
        } else if let Some(rows) = payload.get_mut("items").and_then(Value::as_array_mut) {
            rows.truncate(limit);
        } else if let Some(rows) = payload.get_mut("results").and_then(Value::as_array_mut) {
            rows.truncate(limit);
        }
    }
    let _ = view;
    Ok(json!({
        "ok":true,
        "catalog":payload,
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
    validate_span(start, requested_duration.unwrap_or(1.0))?;
    let view = project_view(backend, path)?;
    let project = project_object(&view)?;
    let root = canonical_project(path)?;
    let workspace = ensure_workspace(&root, &view)?;

    let catalog_output = run_cli(&cli_args(&["catalog","--json"]), &workspace, 300)?;
    let catalog_payload = parse_json_output(&catalog_output.stdout, "catalog")?;
    let metadata = array_in_payload(&catalog_payload)
        .and_then(|items| items.iter().find(|item| item.get("name").and_then(Value::as_str) == Some(item_name)))
        .cloned()
        .ok_or_else(||invalid(format!("Registry item {item_name:?} was not found. Search with hyperframes_catalog and use the exact returned name.")))?;

    let add_args = vec![
        "add".to_owned(),
        item_name.to_owned(),
        "--dir".to_owned(),
        workspace.to_string_lossy().into_owned(),
        "--no-clipboard".to_owned(),
        "--json".to_owned(),
    ];
    let add_output = run_cli(&add_args, &workspace, 900)?;
    let payload = parse_json_output(&add_output.stdout, "add")?;
    if payload.get("ok").and_then(Value::as_bool) == Some(false) {
        return Err(failed(format!("HyperFrames could not install {item_name}: {}", tail(&payload.to_string(), 3000))));
    }
    let item_type = metadata.get("type").and_then(Value::as_str)
        .or_else(|| payload.get("type").and_then(Value::as_str))
        .unwrap_or("unknown")
        .to_owned();
    let is_block = item_type.contains("block");
    let mut mounted = false;
    let mut composition_path = None;
    if is_block {
        let default_path = workspace.join("compositions").join(format!("{item_name}.html"));
        let written_path = payload.get("written")
            .and_then(Value::as_array)
            .and_then(|written| written.iter().find_map(|entry| {
                let path = entry.as_str()
                    .or_else(|| entry.get("path").and_then(Value::as_str))
                    .or_else(|| entry.get("target").and_then(Value::as_str))?;
                if path.ends_with(".html") && path.replace('\\',"/").contains("compositions/") {
                    Some(workspace.join(path))
                } else { None }
            }));
        let snippet_path = payload.get("snippet")
            .and_then(Value::as_str)
            .and_then(|snippet| attribute(snippet,"src"))
            .map(|src|workspace.join(src));
        let installed_path = written_path
            .or(snippet_path)
            .filter(|candidate|candidate.is_file())
            .unwrap_or(default_path);
        if !installed_path.is_file() {
            return Err(failed(format!(
                "HyperFrames installed {item_name}, but its composition HTML was not found. Inspect the add result: {}",
                tail(&payload.to_string(), 2500)
            )));
        }
        let duration = requested_duration
            .or_else(|| metadata.get("duration").and_then(Value::as_f64))
            .unwrap_or(5.0);
        validate_span(start, duration)?;
        let relative = installed_path.strip_prefix(&workspace)
            .map_err(|_| refused("Registry composition escaped the HyperFrames workspace"))?
            .to_string_lossy().replace('\\',"/");
        let (width,height) = project_dimensions(&view);
        mounted = mount_iframe(&workspace, item_name, &relative, start, duration, width, height)?;
        composition_path = Some(relative);
    }
    Ok(json!({
        "ok":true,
        "item":item_name,
        "type":item_type,
        "mounted":mounted,
        "compositionPath":composition_path,
        "install":payload,
        "stderr":tail(&add_output.stderr,1200),
        "projectRevision":production::revision(project),
        "note":if is_block {"Registry block installed and mounted in the HyperFrames project."} else {"Registry component installed. It is a reusable source snippet; include its installed file in a composition with hyperframes_compose."}
    }))
}

fn compose(args: Value, backend: &mut dyn Backend) -> Result<Value, ApiError> {
    let path = string_arg(&args, "path")?;
    let composition_id = string_arg(&args, "compositionId")?;
    let html = string_arg(&args, "html")?;
    let start = number_arg(&args, "start").unwrap_or(0.0);
    let duration = number_arg(&args, "duration").ok_or_else(|| invalid("duration is required"))?;
    let replace_existing = args.get("replaceExisting").and_then(Value::as_bool).unwrap_or(false);
    validate_span(start, duration)?;
    if !safe_slug(composition_id) {
        return Err(invalid("compositionId must be a lowercase kebab-case ID"));
    }
    if html.len() > MAX_HTML_BYTES {
        return Err(invalid(format!("HTML exceeds the {MAX_HTML_BYTES}-byte limit")));
    }

    let view = project_view(backend, path)?;
    let root = canonical_project(path)?;
    let workspace = ensure_workspace(&root, &view)?;
    let (width,height) = project_dimensions(&view);
    let file = workspace.join("compositions").join(format!("{composition_id}.html"));
    fs::create_dir_all(file.parent().expect("composition file has a parent"))
        .map_err(|error| failed(format!("Could not create composition folder: {error}")))?;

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
    let mounted = mount_iframe(&workspace, composition_id, &relative, start, duration, width, height)?;
    Ok(json!({
        "ok":true,
        "compositionId":composition_id,
        "compositionPath":relative,
        "mounted":mounted,
        "start":start,
        "duration":duration,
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
    let (open_start, open_end, _) = find_root(html)
        .ok_or_else(|| invalid("Composition HTML must contain a complete <div id=\"root\"> element"))?;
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

fn check(args: Value, backend: &mut dyn Backend) -> Result<Value, ApiError> {
    let path = string_arg(&args, "path")?;
    let _view = project_view(backend, path)?;
    let root = canonical_project(path)?;
    let workspace = workspace_path(&root)?;
    if !workspace.join("index.html").is_file() {
        return Err(refused("No HyperFrames workspace exists yet. Run hyperframes_project first."));
    }
    let output = run_cli(&cli_args(&["check","--json"]), &workspace, 1800)?;
    let report = parse_json_output(&output.stdout, "check")?;
    Ok(json!({
        "ok":report.get("ok").and_then(Value::as_bool).unwrap_or(false),
        "report":report,
        "stderr":tail(&output.stderr,1800),
        "workspace":workspace.to_string_lossy()
    }))
}

fn media(args: Value, backend: &mut dyn Backend) -> Result<Value, ApiError> {
    let path = string_arg(&args, "path")?;
    let operation = string_arg(&args, "operation")?;
    let view = project_view(backend, path)?;
    let root = canonical_project(path)?;
    let workspace = ensure_workspace(&root, &view)?;
    let mut command: Vec<String> = Vec::new();
    match operation {
        "audio" => {
            let input = checked_input_file(string_arg(&args,"input")?, &root)?;
            command.extend(["audio".to_owned(),input.to_string_lossy().into_owned(),"--json".to_owned()]);
        }
        "transcribe" => {
            let input = checked_input_file(string_arg(&args,"input")?, &root)?;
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

fn render_import(args: Value, backend: &mut dyn Backend) -> Result<Value, ApiError> {
    let path = string_arg(&args,"path")?;
    let expected_revision = string_arg(&args,"expectedRevision")?;
    let start = number_arg(&args,"start").unwrap_or(0.0);
    if !start.is_finite() || start < 0.0 {
        return Err(invalid("start must be a finite non-negative timeline time"));
    }
    let quality = args.get("quality").and_then(Value::as_str).unwrap_or("delivery");
    if !matches!(quality,"draft"|"looks"|"delivery"|"standard"|"high") {
        return Err(invalid("quality must be draft, looks, delivery, standard or high"));
    }

    let before = project_view(backend,path)?;
    require_revision(&before,&expected_revision)?;
    require_sdr(&before)?;
    let root = canonical_project(path)?;
    let workspace = ensure_workspace(&root,&before)?;
    let report_output = run_cli(&cli_args(&["check","--json"]),&workspace,1800)?;
    let report = parse_json_output(&report_output.stdout,"check")?;
    if report.get("ok").and_then(Value::as_bool) != Some(true)
        || report.get("browserSkipped").and_then(Value::as_bool) == Some(true)
    {
        return Err(refused(format!(
            "HyperFrames quality check did not pass. Fix its findings before rendering: {}",
            tail(&report.to_string(),4500)
        )));
    }

    let renders = workspace.join("renders");
    fs::create_dir_all(&renders).map_err(|error| failed(format!("Could not create render folder: {error}")))?;
    let output = renders.join(format!("scene-builder-{}.mp4",now_millis()));
    let render_args = vec![
        "render".to_owned(),
        "--gpu".to_owned(),
        "--browser-gpu".to_owned(),
        "--format".to_owned(),
        "mp4".to_owned(),
        "--quality".to_owned(),
        quality.to_owned(),
        "--fps".to_owned(),
        project_fps(&before),
        "--output".to_owned(),
        output.to_string_lossy().into_owned()
    ];
    let render_output = run_cli(&render_args,&workspace,7200)?;
    if !output.is_file() || fs::metadata(&output).map(|meta|meta.len()).unwrap_or(0)==0 {
        return Err(failed("HyperFrames finished without producing a non-empty MP4"));
    }

    let after_render = project_view(backend,path)?;
    require_revision(&after_render,&expected_revision)?;
    let imported = backend.call(Request::MediaImport {
        path:path.to_owned(),
        file:output.to_string_lossy().into_owned()
    })?;
    let after_import = project_view(backend,path)?;
    let project_after = project_object(&after_import)?;
    let output_canonical = fs::canonicalize(&output).unwrap_or(output.clone());
    let media_items = project_after.get("media").and_then(Value::as_array)
        .ok_or_else(|| failed("Imported render is missing from the Scene Builder media bin"))?;
    let media_item = media_items.iter().find(|item| {
        item.get("path").and_then(Value::as_str)
            .and_then(|media_path|fs::canonicalize(media_path).ok())
            .is_some_and(|media_path|media_path==output_canonical)
    }).ok_or_else(|| failed("Scene Builder did not report the imported HyperFrames MP4 in the media bin"))?;
    let media_id = media_item.get("id").and_then(Value::as_str)
        .ok_or_else(|| failed("Imported HyperFrames media has no media ID"))?;
    let timeline = active_timeline(project_after)?;
    let tracks = timeline.get("tracks").and_then(Value::as_array).cloned().unwrap_or_default();
    let editable_ids: Vec<String> = after_import.get("editableTrackIds")
        .and_then(Value::as_array)
        .map(|ids|ids.iter().filter_map(Value::as_str).map(str::to_owned).collect())
        .unwrap_or_default();
    let requested_track = args.get("trackId").and_then(Value::as_str);
    let track = if let Some(track_id) = requested_track {
        tracks.iter().find(|track|track.get("id").and_then(Value::as_str)==Some(track_id))
            .filter(|track|track.get("visible").and_then(Value::as_bool).unwrap_or(true))
            .ok_or_else(||invalid(format!("trackId {track_id:?} is not a visible track in the active timeline")))?
    } else {
        tracks.iter()
            .filter(|track|track.get("visible").and_then(Value::as_bool).unwrap_or(true))
            .find(|track|editable_ids.is_empty() || track.get("id").and_then(Value::as_str).is_some_and(|id|editable_ids.iter().any(|candidate|candidate==id)))
            .ok_or_else(||failed("No visible editable track is available for the HyperFrames render"))?
    };
    let track_id = track.get("id").and_then(Value::as_str)
        .ok_or_else(||failed("Target track has no ID"))?.to_owned();
    if !editable_ids.is_empty() && !editable_ids.iter().any(|id|id==&track_id) {
        return Err(refused(format!("Track {track_id:?} is not editable in the active project")));
    }

    let add_command: concat_project::Command = serde_json::from_value(json!({
        "op":"addClip",
        "mediaId":media_id,
        "trackId":track_id,
        "start":start,
        "ripple":false
    })).map_err(|error|failed(format!("Could not build the timeline insert command: {error}")))?;
    backend.call(Request::EditApply {
        path:path.to_owned(),
        command:Box::new(add_command)
    })?;

    let after_add = project_view(backend,path)?;
    let project_added = project_object(&after_add)?;
    let timeline_added = active_timeline(project_added)?;
    let added_clip = timeline_added.get("clips").and_then(Value::as_array)
        .and_then(|clips|clips.iter().find(|clip| {
            clip.get("mediaId").and_then(Value::as_str)==Some(media_id)
                && clip.get("trackId").and_then(Value::as_str)==Some(track_id.as_str())
                && (clip.get("start").and_then(Value::as_f64).unwrap_or(-1.0)-start).abs()<0.1
        }))
        .ok_or_else(||failed("The HyperFrames MP4 was imported but its new timeline clip could not be found"))?;
    let clip_id = added_clip.get("id").and_then(Value::as_str)
        .ok_or_else(||failed("The new HyperFrames timeline clip has no ID"))?.to_owned();
    let mute_command: concat_project::Command = serde_json::from_value(json!({
        "op":"updateClip",
        "clipId":clip_id,
        "patch":{"muted":true}
    })).map_err(|error|failed(format!("Could not build the audio-safety patch: {error}")))?;
    backend.call(Request::EditApply {
        path:path.to_owned(),
        command:Box::new(mute_command)
    })?;

    Ok(json!({
        "ok":true,
        "render":output.to_string_lossy(),
        "mediaId":media_id,
        "clipId":clip_id,
        "trackId":track_id,
        "start":start,
        "frameRate":project_fps(&after_import),
        "duration":media_item.get("duration"),
        "resolution":{"width":media_item.get("width"),"height":media_item.get("height")},
        "hyperframesGpuBrowser":true,
        "hyperframesHardwareEncoder":true,
        "sceneBuilderFinalRenderer":"existing GPU export pipeline",
        "audioMuted":true,
        "imported":imported,
        "hyperframesStderr":tail(&render_output.stderr,1200),
        "note":"The MP4 is a full-frame opaque scene. Include the base footage in the HyperFrames composition if this clip is placed above existing footage. Original timeline clips were not removed."
    }))
}

fn doctor() -> Result<Value, ApiError> {
    let cwd = env::current_dir().map_err(|error|failed(format!("Could not read current directory: {error}")))?;
    let output = run_cli(&cli_args(&["doctor","--json"]),&cwd,300)?;
    let report = parse_json_output(&output.stdout,"doctor")?;
    Ok(json!({
        "ok":report.get("ok").and_then(Value::as_bool).unwrap_or(false),
        "report":report,
        "stderr":tail(&output.stderr,1600)
    }))
}

fn checked_input_file(input: &str, project_root: &Path) -> Result<PathBuf, ApiError> {
    let candidate = PathBuf::from(input);
    let candidate = if candidate.is_absolute() { candidate } else { project_root.join(candidate) };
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

fn checked_workspace_file(input: &str, workspace: &Path) -> Result<PathBuf, ApiError> {
    let candidate = PathBuf::from(input);
    let candidate = if candidate.is_absolute() { candidate } else { workspace.join(candidate) };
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
        now_millis()
    ));
    fs::write(&temporary,content).map_err(|error|failed(format!("Could not write {}: {error}",temporary.display())))?;
    if path.exists() {
        let backup = path.with_file_name(format!(
            ".{}.{}.bak",
            path.file_name().and_then(|name|name.to_str()).unwrap_or("hyperframes"),
            now_millis()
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

fn mount_iframe(
    workspace: &Path,
    composition_id: &str,
    relative_source: &str,
    start: f64,
    duration: f64,
    width: u32,
    height: u32,
) -> Result<bool, ApiError> {
    let index = workspace.join("index.html");
    let source = fs::read_to_string(&index)
        .map_err(|error|failed(format!("Could not read HyperFrames index.html: {error}")))?;
    let marker = format!("id=\"hf-{composition_id}\"");
    let mut updated = source.clone();
    let mut newly_mounted = true;

    if let Some(marker_at) = source.find(&marker) {
        let tag_start = source[..marker_at].rfind("<iframe")
            .ok_or_else(||failed("Found the HyperFrames composition ID but could not locate its iframe"))?;
        let tag_stop = tag_end(&source,tag_start)
            .ok_or_else(||failed("Existing HyperFrames iframe tag is incomplete"))?;
        let old_tag = &source[tag_start..tag_stop];
        let mut new_tag = old_tag.to_owned();
        new_tag = set_attribute(&new_tag,"src",relative_source);
        new_tag = set_attribute(&new_tag,"data-composition-id",composition_id);
        new_tag = set_attribute(&new_tag,"data-start",&format_seconds(start));
        new_tag = set_attribute(&new_tag,"data-duration",&format_seconds(duration));
        new_tag = set_attribute(&new_tag,"data-width",&width.to_string());
        new_tag = set_attribute(&new_tag,"data-height",&height.to_string());
        updated.replace_range(tag_start..tag_stop,&new_tag);
        newly_mounted = false;
    } else {
        if source.contains(&format!("data-composition-id=\"{composition_id}\""))
            || source.contains(&format!("data-composition-id='{composition_id}'"))
        {
            return Ok(false);
        }
        let (root_start,root_end,_) = find_root(&source)
            .ok_or_else(||failed("HyperFrames index.html has no complete #root element"))?;
        let iframe = format!(
            "\n    <iframe id=\"hf-{composition_id}\" src=\"{}\" data-composition-id=\"{}\" data-start=\"{}\" data-duration=\"{}\" data-width=\"{}\" data-height=\"{}\" style=\"position:absolute;inset:0;width:100%;height:100%;border:0;background:transparent;\"></iframe>\n",
            escape_attribute(relative_source),
            escape_attribute(composition_id),
            format_seconds(start),
            format_seconds(duration),
            width,
            height
        );
        let (_,_,root_close) = find_root(&source)
            .ok_or_else(||failed("Could not locate the HyperFrames root closing tag"))?;
        updated.insert_str(root_close,&iframe);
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
    Ok(newly_mounted)
}
