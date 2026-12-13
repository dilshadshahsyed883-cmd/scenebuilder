// SPDX-License-Identifier: AGPL-3.0-or-later
//! Live-only lifecycle safeguards around the existing HyperFrames render worker.
//! The worker remains the single owner of child processes, logs, output files and rollback.

use crate::backend::Backend;
use concat_api::{ApiError, ErrorCode, Request};
use concat_project::Command;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    thread,
    time::{Duration, Instant},
};

const JOB_TTL: Duration = Duration::from_secs(24 * 60 * 60);
const SYNC_TIMEOUT: Duration = Duration::from_secs(60 * 60);
const MAX_METADATA: usize = 64;

#[derive(Clone)]
struct JobMeta {
    project: PathBuf,
    workspace_revision: u64,
    expected_revision: String,
    request_fingerprint: String,
    started: Instant,
    phase: String,
    receipt: Option<Value>,
}

#[derive(Clone)]
struct ExistingClip {
    render_path: PathBuf,
    media_id: String,
    clip_id: String,
    track_id: String,
    timeline_id: String,
    start: f64,
    duration: f64,
    width: Value,
    height: Value,
    format: String,
}

fn registry() -> &'static Mutex<HashMap<String, JobMeta>> {
    static JOBS: OnceLock<Mutex<HashMap<String, JobMeta>>> = OnceLock::new();
    JOBS.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(super) fn handles(name: &str) -> bool {
    matches!(
        name,
        "hyperframes_render"
            | "hyperframes_render_status"
            | "hyperframes_render_cancel"
            | "hyperframes_media_probe"
            | "hyperframes_media_filmstrip"
    )
}

pub(super) fn run(
    name: &str,
    args: Value,
    backend: &mut dyn Backend,
) -> Result<Value, ApiError> {
    match name {
        "hyperframes_render" => match args.get("mode").and_then(Value::as_str).unwrap_or("sync") {
            "start" => start(args, backend, false),
            "import" => import(args, backend),
            "sync" => sync(args, backend),
            _ => crate::hyperframes::run(name, args, backend),
        },
        "hyperframes_render_status" => status(args, backend),
        "hyperframes_render_cancel" => cancel(args, backend),
        "hyperframes_media_probe" | "hyperframes_media_filmstrip" => {
            crate::hyperframes::run(name, args, backend)
        }
        _ => crate::hyperframes::run(name, args, backend),
    }
}

fn render_request_fingerprint(args: &Value) -> Result<String, ApiError> {
    let mut normalized = args.clone();
    let object = normalized
        .as_object_mut()
        .ok_or_else(|| ApiError::invalid("Render arguments must be an object"))?;
    object.remove("mode");
    object.remove("jobId");
    for (key, default) in [
        ("start", json!(0.0)),
        ("allowOverlap", json!(false)),
        ("offsetFrames", json!(0)),
        ("format", json!("mp4")),
        ("encoder", json!("gpu")),
        ("quality", json!("delivery")),
    ] {
        object.entry(key.to_owned()).or_insert(default);
    }
    if let Some(start) = object.get("start").and_then(Value::as_f64) {
        object.insert("start".into(), json!(start));
    }
    serde_json::to_string(&normalized)
        .map_err(|error| ApiError::failed(format!("Could not fingerprint render request: {error}")))
}

fn required_string<'a>(args: &'a Value, key: &str) -> Result<&'a str, ApiError> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| ApiError::invalid(format!("{key} is required")))
}

fn canonical_project(path: &str) -> Result<PathBuf, ApiError> {
    let root = Path::new(path)
        .canonicalize()
        .map_err(|error| ApiError::failed(format!("Could not resolve project path: {error}")))?;
    if !root.is_dir() {
        return Err(ApiError::invalid("Project path must be a directory"));
    }
    Ok(root)
}

fn render_lock_path(root: &Path) -> PathBuf {
    root.join("HyperFrames").join(".scene-builder-render.lock")
}

fn status_args(path: &str, job_id: &str) -> Value {
    json!({"path":path,"jobId":job_id})
}

fn status_raw(path: &str, job_id: &str, backend: &mut dyn Backend) -> Result<Value, ApiError> {
    crate::hyperframes::run("hyperframes_render_status", status_args(path, job_id), backend)
}

fn cancel_raw(path: &str, job_id: &str, backend: &mut dyn Backend) -> Result<Value, ApiError> {
    crate::hyperframes::run("hyperframes_render_cancel", status_args(path, job_id), backend)
}

fn metadata_for(job_id: &str, path: &str) -> Result<Option<JobMeta>, ApiError> {
    let root = canonical_project(&path)?;
    let jobs = registry()
        .lock()
        .map_err(|_| ApiError::failed("Render lifecycle metadata is unavailable"))?;
    let Some(meta) = jobs.get(job_id).cloned() else {
        return Ok(None);
    };
    if meta.project != root {
        return Err(ApiError::new(ErrorCode::Refused, "Render job belongs to another project"));
    }
    Ok(Some(meta))
}

fn remember_phase(job_id: &str, phase: &str) {
    if let Ok(mut jobs) = registry().lock() {
        if let Some(meta) = jobs.get_mut(job_id) {
            meta.phase = phase.to_owned();
        }
    }
}

fn remember_receipt(job_id: &str, receipt: Value) {
    if let Ok(mut jobs) = registry().lock() {
        if let Some(meta) = jobs.get_mut(job_id) {
            meta.phase = "imported".into();
            meta.receipt = Some(receipt);
        }
    }
}

fn remove_metadata(job_id: &str) {
    if let Ok(mut jobs) = registry().lock() {
        jobs.remove(job_id);
    }
}

fn validate_job_output(root: &Path, job_id: &str, status: &Value) -> Result<PathBuf, ApiError> {
    if job_id.is_empty()
        || job_id.len() > 128
        || !job_id.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    {
        return Err(ApiError::invalid("Invalid HyperFrames render job ID"));
    }
    let render = status["render"]
        .as_str()
        .filter(|path| !path.trim().is_empty())
        .ok_or_else(|| ApiError::failed("Completed render status has no output path"))?;
    let requested = Path::new(render);
    if !requested.is_absolute() {
        return Err(ApiError::new(
            ErrorCode::Refused,
            "Completed render output must be an absolute local path.",
        ));
    }

    let workspace_path = root.join("HyperFrames");
    let workspace_meta = std::fs::symlink_metadata(&workspace_path)
        .map_err(|_| ApiError::new(ErrorCode::Refused, "HyperFrames workspace is unavailable"))?;
    if workspace_meta.file_type().is_symlink() || !workspace_meta.is_dir() {
        return Err(ApiError::new(
            ErrorCode::Refused,
            "HyperFrames workspace must be a regular project folder.",
        ));
    }
    let workspace = workspace_path
        .canonicalize()
        .map_err(|error| ApiError::failed(format!("Could not resolve HyperFrames workspace: {error}")))?;
    if !workspace.starts_with(root) {
        return Err(ApiError::new(
            ErrorCode::Refused,
            "HyperFrames workspace resolves outside the project.",
        ));
    }

    let renders_path = workspace.join("renders");
    let renders_meta = std::fs::symlink_metadata(&renders_path)
        .map_err(|_| ApiError::new(ErrorCode::Refused, "HyperFrames render folder is unavailable"))?;
    if renders_meta.file_type().is_symlink() || !renders_meta.is_dir() {
        return Err(ApiError::new(
            ErrorCode::Refused,
            "HyperFrames render folder must be a regular directory.",
        ));
    }
    let renders = renders_path
        .canonicalize()
        .map_err(|error| ApiError::failed(format!("Could not resolve HyperFrames render folder: {error}")))?;
    if !renders.starts_with(&workspace) {
        return Err(ApiError::new(
            ErrorCode::Refused,
            "HyperFrames render folder resolves outside its workspace.",
        ));
    }

    let requested_meta = std::fs::symlink_metadata(requested)
        .map_err(|error| ApiError::failed(format!("Could not inspect completed render output: {error}")))?;
    if requested_meta.file_type().is_symlink() || !requested_meta.is_file() {
        return Err(ApiError::new(
            ErrorCode::Refused,
            "Completed HyperFrames render must be a regular file, not a link.",
        ));
    }
    let output = requested
        .canonicalize()
        .map_err(|error| ApiError::failed(format!("Could not resolve completed render output: {error}")))?;
    if output.parent() != Some(renders.as_path()) {
        return Err(ApiError::new(
            ErrorCode::Refused,
            "Render output is not directly inside the project-owned HyperFrames/renders folder.",
        ));
    }
    let extension = output
        .extension()
        .and_then(|value| value.to_str())
        .map(str::to_ascii_lowercase)
        .ok_or_else(|| ApiError::invalid("HyperFrames render must be MP4 or MOV"))?;
    if !matches!(extension.as_str(), "mp4" | "mov") {
        return Err(ApiError::new(
            ErrorCode::Refused,
            "Only MP4 or MOV HyperFrames renders can be imported.",
        ));
    }
    let expected_name = format!("scene-builder-{job_id}.{extension}");
    if output.file_name().and_then(|name| name.to_str()) != Some(expected_name.as_str()) {
        return Err(ApiError::new(
            ErrorCode::Refused,
            "Render filename does not exactly match its session-owned job ID.",
        ));
    }
    let metadata = std::fs::metadata(&output)
        .map_err(|error| ApiError::failed(format!("Could not inspect completed render output: {error}")))?;
    if metadata.len() == 0 {
        return Err(ApiError::new(
            ErrorCode::Refused,
            "Completed render output is empty.",
        ));
    }
    Ok(output)
}

fn active_phase(phase: &str) -> bool {
    matches!(
        phase,
        "queued" | "checking" | "preparing_browser" | "rendering"
            | "capturing_frames" | "encoding" | "ready" | "importing"
    )
}

fn terminal_phase(phase: &str) -> bool {
    matches!(phase, "failed" | "cancelled" | "imported")
}

/// The worker's lock is a transient file included by the shared revision scanner.
/// Defer comparison while it exists; compare again when the worker releases it.
fn workspace_state(
    path: &str,
    root: &Path,
    meta: &JobMeta,
    phase: &str,
) -> Result<(bool, bool, Option<String>), ApiError> {
    if terminal_phase(phase) {
        return Ok((false, false, None));
    }
    if matches!(
        phase,
        "queued" | "checking" | "preparing_browser" | "rendering"
            | "capturing_frames" | "encoding"
    ) {
        // The lock itself participates in the existing workspace fingerprint.
        // Defer until the worker exits to avoid a lock-create/remove race.
        return Ok((false, true, None));
    }
    if phase == "ready" && render_lock_path(root).exists() {
        return Ok((
            true,
            false,
            Some("The render worker reported ready while its workspace lock is still present.".into()),
        ));
    }
    let current = crate::hyperframes::preview_revision(path)?;
    if current != meta.workspace_revision {
        return Ok((
            true,
            false,
            Some(format!(
                "HyperFrames workspace changed after render start (pinned {}, current {}). Start a fresh render before importing.",
                meta.workspace_revision, current
            )),
        ));
    }
    Ok((false, false, None))
}

fn cancel_and_wait(path: &str, job_id: &str, backend: &mut dyn Backend) -> Result<Value, ApiError> {
    let mut latest = cancel_raw(path, job_id, backend)?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let phase = latest["phase"].as_str().unwrap_or("unknown");
        if terminal_phase(phase) {
            return Ok(latest);
        }
        if phase == "importing" {
            return Err(ApiError::new(
                ErrorCode::Busy,
                "Render import is already in progress; cancellation cannot safely interrupt timeline edits.",
            ));
        }
        if Instant::now() >= deadline {
            return Err(ApiError::new(
                ErrorCode::Busy,
                "Cancellation was requested, but the owned process tree is still stopping. Poll status and retry after it becomes terminal.",
            ));
        }
        thread::sleep(Duration::from_millis(100));
        latest = status_raw(path, job_id, backend)?;
    }
}

fn prune_metadata() {
    if let Ok(mut jobs) = registry().lock() {
        jobs.retain(|_, meta| meta.started.elapsed() < JOB_TTL || active_phase(&meta.phase));
    }
}

fn reap_stale_jobs(
    current_path: &str,
    current_root: &Path,
    backend: &mut dyn Backend,
) -> Result<(), ApiError> {
    let candidates = {
        let jobs = registry()
            .lock()
            .map_err(|_| ApiError::failed("Render lifecycle metadata is unavailable"))?;
        jobs.iter()
            .filter(|(_, meta)| meta.receipt.is_none())
            .map(|(job_id, meta)| (job_id.clone(), meta.clone()))
            .collect::<Vec<_>>()
    };

    // The underlying render registry has a process-wide limit. Reap stale
    // entries across projects, not only the project starting the next job.
    for (job_id, meta) in candidates {
        let path = meta.project.to_string_lossy().into_owned();
        let status = match status_raw(&path, &job_id, backend) {
            Ok(status) => status,
            Err(_) => {
                remove_metadata(&job_id);
                continue;
            }
        };
        let phase = status["phase"].as_str().unwrap_or("unknown").to_owned();
        remember_phase(&job_id, &phase);
        if matches!(phase.as_str(), "importing" | "imported") || !active_phase(&phase) {
            continue;
        }
        let expired = meta.started.elapsed() >= JOB_TTL;
        let workspace_stale = match workspace_state(&path, &meta.project, &meta, &phase) {
            Ok((stale, _, _)) => stale,
            Err(_) => true,
        };
        let output_stale = phase == "ready"
            && validate_job_output(&meta.project, &job_id, &status).is_err();
        let timeline_stale = if meta.project.as_path() == current_root {
            match backend.call(Request::ProjectGet {
                path: current_path.to_owned(),
            }) {
                Ok(view) => super::revision(&view["project"]) != meta.expected_revision,
                // A transient GUI-busy response is not proof of timeline drift.
                // Import remains fail-closed when it can perform the revision check.
                Err(_) => false,
            }
        } else {
            false
        };
        if (expired || workspace_stale || output_stale || timeline_stale)
            && active_phase(&phase)
        {
            let stopped = cancel_and_wait(&path, &job_id, backend)?;
            remember_phase(&job_id, stopped["phase"].as_str().unwrap_or("cancelled"));
        }
    }
    prune_metadata();
    Ok(())
}

fn start(
    args: Value,
    backend: &mut dyn Backend,
    replay_completed_sync: bool,
) -> Result<Value, ApiError> {
    let path = required_string(&args, "path")?.to_owned();
    let expected_revision = required_string(&args, "expectedRevision")?.to_owned();
    let root = canonical_project(&path)?;
    let mut fingerprint_args = args.clone();
    fingerprint_args["path"] = json!(root.to_string_lossy().to_string());
    let request_fingerprint = render_request_fingerprint(&fingerprint_args)?;

    reap_stale_jobs(&path, &root, backend)?;
    let existing = {
        let jobs = registry()
            .lock()
            .map_err(|_| ApiError::failed("Render lifecycle metadata is unavailable"))?;
        jobs.iter()
            .find(|(_, meta)| {
                meta.project.as_path() == root.as_path() && active_phase(&meta.phase)
            })
            .map(|(job_id, meta)| (job_id.clone(), meta.clone()))
    };
    if let Some((job_id, meta)) = existing {
        if meta.expected_revision == expected_revision
            && meta.request_fingerprint == request_fingerprint
        {
            let mut result = status(status_args(&path, &job_id), backend)?;
            result["reusedExistingJob"] = json!(true);
            result["retryPolicy"] = json!({
                "start":"Repeating the same start request returns this existing session-owned job.",
                "sync":"Repeating an identical sync request replays its completed import receipt instead of rendering and importing again.",
                "failedOrCancelledRender":"Start a new render job.",
                "import":"Retry with the same jobId; a completed insertion replays its mediaId and clipId."
            });
            return Ok(result);
        }
        return Err(ApiError::new(
            ErrorCode::Busy,
            format!("Render job {job_id} is still {} with different render arguments or a different pinned timeline revision. Import or cancel it before starting another render for this project.", meta.phase),
        ));
    }
    if replay_completed_sync {
        let completed_receipt = {
            let jobs = registry()
                .lock()
                .map_err(|_| ApiError::failed("Render lifecycle metadata is unavailable"))?;
            jobs.iter()
                .filter(|(_, meta)| {
                    meta.project.as_path() == root.as_path()
                        && meta.expected_revision == expected_revision
                        && meta.request_fingerprint == request_fingerprint
                        && meta.receipt.is_some()
                })
                .max_by_key(|(_, meta)| meta.started)
                .and_then(|(_, meta)| meta.receipt.clone())
        };
        if let Some(receipt) = completed_receipt {
            let mut replay = replay_receipt(&receipt);
            replay["reusedExistingJob"] = json!(true);
            replay["completedSyncRetry"] = json!(true);
            return Ok(replay);
        }
    }
    crate::hyperframes::run("hyperframes_project", json!({"path":path.clone()}), backend)?;
    let workspace_revision = crate::hyperframes::preview_revision(&path)?;

    let mut result = crate::hyperframes::run("hyperframes_render", args, backend)?;
    let job_id = result["jobId"]
        .as_str()
        .ok_or_else(|| ApiError::failed("Render worker did not return a job ID"))?
        .to_owned();

    let mut jobs = match registry().lock() {
        Ok(jobs) => jobs,
        Err(_) => {
            let _ = cancel_and_wait(&path, &job_id, backend);
            return Err(ApiError::failed(
                "Render lifecycle metadata could not be stored; the new render was cancelled.",
            ));
        }
    };
    jobs.retain(|_, meta| meta.started.elapsed() < JOB_TTL || active_phase(&meta.phase));
    if jobs.len() >= MAX_METADATA {
        drop(jobs);
        let _ = cancel_and_wait(&path, &job_id, backend);
        return Err(ApiError::new(
            ErrorCode::Busy,
            "Live render metadata limit reached. Complete or cancel older jobs before starting another.",
        ));
    }
    jobs.insert(
        job_id,
        JobMeta {
            project: root,
            workspace_revision,
            expected_revision: expected_revision.clone(),
            request_fingerprint,
            started: Instant::now(),
            phase: "queued".into(),
            receipt: None,
        },
    );
    drop(jobs);

    result["workspaceRevisionPinned"] = json!(true);
    result["workspaceRevision"] = json!(workspace_revision);
    result["timelineRevisionAtStart"] = json!(expected_revision);
    result["progressStages"] = json!([
        "queued", "checking", "preparing_browser", "rendering",
        "capturing_frames", "encoding", "ready"
    ]);
    result["outputVerification"] = json!("ffprobe validation completes before phase=ready");
    result["outputVerified"] = json!(false);
    result["retryPolicy"] = json!({
        "start":"Repeating identical start arguments returns the existing session-owned jobId; changed arguments are refused while it is active.",
        "sync":"Repeating an identical sync request replays its completed import receipt instead of rendering and importing again.",
        "failedOrCancelledRender":"Start a new render job.",
        "import":"Retry with the same jobId; a completed insertion replays its mediaId and clipId."
    });
    Ok(result)
}

fn status(args: Value, backend: &mut dyn Backend) -> Result<Value, ApiError> {
    let path = required_string(&args, "path")?.to_owned();
    let job_id = required_string(&args, "jobId")?.to_owned();
    let mut result = crate::hyperframes::run("hyperframes_render_status", args, backend)?;
    let Some(meta) = metadata_for(&job_id, &path)? else {
        result["workspaceRevisionPinned"] = json!(false);
        result["readyToImport"] = json!(false);
        result["stale"] = json!(true);
        result["staleReason"] = json!("Lifecycle metadata is unavailable. Start a new render in this MCP session.");
        result["importReceiptAvailable"] = json!(false);
        return Ok(result);
    };

    let raw_phase = result["phase"].as_str().unwrap_or("unknown").to_owned();
    let mut stale = false;
    let mut deferred = false;
    let mut stale_reason = None;
    if meta.receipt.is_none() {
        match workspace_state(&path, &meta.project, &meta, &raw_phase) {
            Ok((is_stale, is_deferred, reason)) => {
                stale = is_stale;
                deferred = is_deferred;
                stale_reason = reason;
            }
            Err(error) => {
                stale = true;
                stale_reason = Some(error.message);
            }
        }
    }

    let mut timeline_revision_current = None;
    let mut timeline_revision_changed = false;
    let mut timeline_revision_verified = false;
    let mut timeline_revision_error = None;
    if matches!(raw_phase.as_str(), "ready" | "imported") {
        match backend.call(Request::ProjectGet { path: path.clone() }) {
            Ok(view) => {
                let current = super::revision(&view["project"]);
                timeline_revision_changed = current != meta.expected_revision;
                timeline_revision_current = Some(current);
                timeline_revision_verified = true;
            }
            Err(error) => {
                // A transient GUI-busy response is not proof of stale work.
                // Keep import disabled until a later read can verify the pin.
                timeline_revision_error = Some(error.message);
            }
        }
    }
    if raw_phase == "ready" && timeline_revision_changed {
        stale = true;
        if stale_reason.is_none() {
            stale_reason = Some(format!(
                "Timeline revision changed after render start (pinned {}, current {}). Start a fresh render before importing.",
                meta.expected_revision,
                timeline_revision_current.as_deref().unwrap_or("unavailable")
            ));
        }
    }

    let output_error = if matches!(raw_phase.as_str(), "ready" | "imported") {
        validate_job_output(&meta.project, &job_id, &result)
            .err()
            .map(|error| error.message)
    } else {
        None
    };
    let output_available = matches!(raw_phase.as_str(), "ready" | "imported")
        && output_error.is_none();
    if raw_phase == "ready" && !output_available {
        stale = true;
        if stale_reason.is_none() {
            stale_reason = output_error.clone();
        }
    }

    if let Some(receipt) = meta.receipt.as_ref() {
        result["phase"] = json!("imported");
        result["readyToImport"] = json!(false);
        result["importedMediaId"] = receipt["mediaId"].clone();
        result["importedClipId"] = receipt["clipId"].clone();
        result["importReceiptAvailable"] = json!(true);
    } else {
        result["importReceiptAvailable"] = json!(false);
        if stale {
            result["readyToImport"] = json!(false);
        }
    }

    let effective_phase = if meta.receipt.is_some() { "imported" } else { raw_phase.as_str() };
    result["workspaceRevisionPinned"] = json!(true);
    result["workspaceRevision"] = json!(meta.workspace_revision);
    result["timelineRevisionAtStart"] = json!(meta.expected_revision);
    result["workspaceCheckDeferred"] = json!(deferred);
    result["stale"] = json!(stale);
    result["renderOutputAvailable"] = json!(output_available);
    result["outputVerified"] = json!(
        matches!(effective_phase, "ready" | "imported") && output_available
    );
    if let Some(error) = output_error {
        result["renderOutputError"] = json!(error);
    }
    if let Some(reason) = stale_reason {
        result["staleReason"] = json!(reason);
    }
    if let Some(error) = timeline_revision_error {
        result["timelineRevisionError"] = json!(error);
    }
    result["timelineRevisionVerified"] = json!(timeline_revision_verified);
    result["timelineRevisionChanged"] = json!(timeline_revision_changed);
    if let Some(current) = timeline_revision_current {
        result["timelineRevisionCurrent"] = json!(current);
    }
    result["timelineStale"] = json!(raw_phase == "ready" && timeline_revision_changed);
    if raw_phase == "ready" && !timeline_revision_verified {
        result["readyToImport"] = json!(false);
    }
    result["canImport"] = json!(
        effective_phase == "ready"
            && !stale
            && timeline_revision_verified
            && !timeline_revision_changed
            && output_available
            && meta.receipt.is_none()
    );
    result["canRestartRender"] = json!(
        matches!(effective_phase, "failed" | "cancelled")
            || (effective_phase == "ready" && stale)
    );
    remember_phase(&job_id, effective_phase);
    Ok(result)
}

fn cancel(args: Value, backend: &mut dyn Backend) -> Result<Value, ApiError> {
    let path = required_string(&args, "path")?;
    let job_id = required_string(&args, "jobId")?;
    let meta = metadata_for(job_id, path)?.ok_or_else(|| {
        ApiError::new(
            ErrorCode::Refused,
            "Unknown render job. Cancellation is limited to jobs started in this MCP session.",
        )
    })?;
    if meta.receipt.is_some() || meta.phase == "imported" {
        return Err(ApiError::new(
            ErrorCode::Refused,
            "This render is already imported. Use the editor Undo action to reverse its timeline insertion.",
        ));
    }

    // Do not report cancellation as complete until the worker has reaped its
    // browser/encoder process tree and finalized output cleanup.
    let result = cancel_and_wait(path, job_id, backend)?;
    remember_phase(job_id, result["phase"].as_str().unwrap_or("unknown"));
    Ok(result)
}

fn replay_receipt(receipt: &Value) -> Value {
    let mut replay = receipt.clone();
    replay["alreadyImported"] = json!(true);
    replay["idempotentReplay"] = json!(true);
    replay
}

fn import(args: Value, backend: &mut dyn Backend) -> Result<Value, ApiError> {
    let path = required_string(&args, "path")?;
    let job_id = required_string(&args, "jobId")?;
    let expected_revision = required_string(&args, "expectedRevision")?;
    let meta = metadata_for(job_id, path)?.ok_or_else(|| ApiError::new(
        ErrorCode::Refused,
        "Unknown render job. Live imports are limited to jobs started in this MCP session.",
    ))?;

    if let Some(receipt) = meta.receipt.as_ref() {
        return Ok(replay_receipt(receipt));
    }

    let raw_status = status_raw(path, job_id, backend)?;
    let phase = raw_status["phase"].as_str().unwrap_or("unknown");
    if phase == "imported" {
        let view = backend.call(Request::ProjectGet { path: path.to_owned() })?;
        if let Some(receipt) = existing_import_receipt(
            &meta.project, job_id, &raw_status, &view, meta.workspace_revision
        )? {
            remember_receipt(job_id, receipt.clone());
            return Ok(replay_receipt(&receipt));
        }
        return Err(ApiError::new(
            ErrorCode::Refused,
            "The job is marked imported but its verified timeline clip is unavailable. No duplicate clip was created; inspect project history before retrying.",
        ));
    }
    if phase != "ready" {
        return Err(ApiError::new(
            ErrorCode::Refused,
            format!("Render job is not ready to import (phase: {phase}). Failed or cancelled renders require a new start job."),
        ));
    }
    if expected_revision != meta.expected_revision {
        return Err(ApiError::new(
            ErrorCode::Refused,
            format!(
                "Import expectedRevision must match the timeline revision pinned at render start (pinned {}, supplied {}). Start a fresh render after timeline edits.",
                meta.expected_revision,
                expected_revision
            ),
        ));
    }
    if let Err(error) = validate_job_output(&meta.project, job_id, &raw_status) {
        let _ = cancel_and_wait(path, job_id, backend);
        remember_phase(job_id, "cancelled");
        return Err(ApiError::new(
            ErrorCode::Refused,
            format!("Completed render output failed ownership/integrity checks and was cancelled: {}", error.message),
        ));
    }

    let (stale, deferred, reason) = match workspace_state(path, &meta.project, &meta, phase) {
        Ok(state) => state,
        Err(error) => {
            let _ = cancel_and_wait(path, job_id, backend);
            remember_phase(job_id, "cancelled");
            return Err(ApiError::new(
                ErrorCode::Refused,
                format!("Could not verify the pinned HyperFrames workspace before import: {}", error.message),
            ));
        }
    };
    if stale || deferred {
        let _ = cancel_and_wait(path, job_id, backend);
        remember_phase(job_id, "cancelled");
        return Err(ApiError::new(
            ErrorCode::Refused,
            reason.unwrap_or_else(|| "The HyperFrames render lock is still present; wait for the worker to finish before importing.".into()),
        ));
    }

    let view = backend.call(Request::ProjectGet { path: path.to_owned() })?;
    let current_revision = super::revision(&view["project"]);
    if current_revision != expected_revision {
        return Err(ApiError::new(
            ErrorCode::Refused,
            format!("The Scene Builder project changed before import. Expected revision {expected_revision}, current revision {current_revision}. Read the project again before retrying."),
        ));
    }

    let existing = find_existing_clip(&meta.project, job_id, &raw_status, &view)?;
    match run_import_with_replay(&args, backend, existing) {
        Ok(mut result) => {
            result["jobId"] = json!(job_id);
            result["workspaceRevisionPinned"] = json!(true);
            result["workspaceRevision"] = json!(meta.workspace_revision);
            result["outputVerified"] = json!(true);
            result["alreadyImported"] = json!(false);
            result["idempotentReplay"] = json!(false);
            result["sessionScoped"] = json!(true);
            remember_receipt(job_id, result.clone());
            Ok(result)
        }
        Err(mut error) => {
            let after_status = status_raw(path, job_id, backend);
            let after_view = backend.call(Request::ProjectGet { path: path.to_owned() });
            if let (Ok(after_status), Ok(after_view)) = (after_status, after_view) {
                match find_existing_clip(&meta.project, job_id, &after_status, &after_view) {
                    Ok(Some(existing)) => {
                        match run_import_with_replay(&args, backend, Some(existing)) {
                            Ok(mut result) => {
                                result["jobId"] = json!(job_id);
                                result["workspaceRevisionPinned"] = json!(true);
                                result["workspaceRevision"] = json!(meta.workspace_revision);
                                result["outputVerified"] = json!(true);
                                result["alreadyImported"] = json!(true);
                                result["idempotentReplay"] = json!(true);
                                result["sessionScoped"] = json!(true);
                                remember_receipt(job_id, result.clone());
                                return Ok(result);
                            }
                            Err(retry_error) => error.message.push_str(&format!(
                                " Safe import replay also failed: {}", retry_error.message
                            )),
                        }
                    }
                    Ok(None) => {}
                    Err(reconcile_error) => error.message.push_str(&format!(
                        " Import retry reconciliation: {}", reconcile_error.message
                    )),
                }
            }
            Err(error)
        }
    }
}

fn run_import_with_replay(
    args: &Value,
    backend: &mut dyn Backend,
    existing: Option<ExistingClip>,
) -> Result<Value, ApiError> {
    if let Some(existing) = existing {
        let mut replay_backend = ReplayBackend {
            inner: backend,
            existing,
            after_media_import: false,
            replayed_add: false,
        };
        crate::hyperframes::run("hyperframes_render", args.clone(), &mut replay_backend)
    } else {
        crate::hyperframes::run("hyperframes_render", args.clone(), backend)
    }
}

struct ReplayBackend<'a> {
    inner: &'a mut dyn Backend,
    existing: ExistingClip,
    after_media_import: bool,
    replayed_add: bool,
}

impl Backend for ReplayBackend<'_> {
    fn call(&mut self, request: Request) -> Result<Value, ApiError> {
        match request {
            request @ Request::HyperFramesImport { .. } => {
                let mut result = self.inner.call(request)?;
                let active_id = super::active(&result)?
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                if active_id != self.existing.timeline_id {
                    return Err(ApiError::new(
                        ErrorCode::Refused,
                        "The active timeline changed during import retry. Select the timeline containing the existing render clip and retry.",
                    ));
                }
                hide_existing_clip(&mut result, &self.existing);
                self.after_media_import = true;
                Ok(result)
            }
            Request::ProjectGet { path } => {
                let mut view = self.inner.call(Request::ProjectGet { path })?;
                if self.after_media_import && !self.replayed_add {
                    let active_id = super::active(&view)?
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    if active_id != self.existing.timeline_id {
                        return Err(ApiError::new(
                            ErrorCode::Refused,
                            "The active timeline changed during import retry. Select the timeline containing the existing render clip and retry.",
                        ));
                    }
                    hide_existing_clip(&mut view, &self.existing);
                }
                Ok(view)
            }
            Request::EditApply { path, command } => {
                if let Command::AddClip { media_id, track_id, start, ripple } = command.as_ref() {
                    if media_id == &self.existing.media_id {
                        if self.replayed_add {
                            return Err(ApiError::new(
                                ErrorCode::Refused,
                                "The same render attempted more than one timeline insertion during retry.",
                            ));
                        }
                        if *ripple
                            || track_id != &self.existing.track_id
                            || (*start - self.existing.start).abs() >= 0.1
                        {
                            return Err(ApiError::new(
                                ErrorCode::Refused,
                                "The existing render clip has moved or its destination changed. Restore its original placement before retrying; no duplicate clip was inserted.",
                            ));
                        }
                        self.replayed_add = true;
                        return Ok(json!({"createdId":self.existing.clip_id,"idempotentReplay":true}));
                    }
                }
                if let Command::RemoveMedia { media_id } = command.as_ref() {
                    if media_id == &self.existing.media_id {
                        return Ok(json!({"removed":false,"preservedExistingMedia":true}));
                    }
                }
                self.inner.call(Request::EditApply { path, command })
            }
            _ => self.inner.call(request),
        }
    }

    fn describe(&self) -> Value {
        self.inner.describe()
    }
}

fn hide_existing_clip(view: &mut Value, existing: &ExistingClip) {
    if let Some(timelines) = view.pointer_mut("/project/timelines").and_then(Value::as_array_mut) {
        for timeline in timelines {
            if timeline["id"].as_str() == Some(existing.timeline_id.as_str()) {
                if let Some(clips) = timeline["clips"].as_array_mut() {
                    clips.retain(|clip| clip["id"].as_str() != Some(existing.clip_id.as_str()));
                }
            }
        }
    }
}

fn existing_import_receipt(
    root: &Path,
    job_id: &str,
    status: &Value,
    view: &Value,
    workspace_revision: u64,
) -> Result<Option<Value>, ApiError> {
    Ok(find_existing_clip(root, job_id, status, view)?
        .map(|existing| receipt_from_existing(job_id, &existing, workspace_revision)))
}

fn find_existing_clip(
    root: &Path,
    job_id: &str,
    status: &Value,
    view: &Value,
) -> Result<Option<ExistingClip>, ApiError> {
    let output = validate_job_output(root, job_id, status)?;

    let project = &view["project"];
    let media = project["media"].as_array()
        .ok_or_else(|| ApiError::failed("Project view has no media collection"))?;
    let matching_media = media.iter().filter(|item| {
        item["path"].as_str().is_some_and(|path| same_media_path(path, root, &output))
    }).collect::<Vec<_>>();
    if matching_media.is_empty() {
        return Ok(None);
    }
    if matching_media.len() != 1 {
        return Err(ApiError::new(ErrorCode::Refused, "More than one media-bin item resolves to this render; refusing an ambiguous retry."));
    }

    let media_item = matching_media[0];
    let media_id = media_item["id"].as_str().filter(|id| !id.is_empty())
        .ok_or_else(|| ApiError::failed("Existing HyperFrames media item has no ID"))?;
    if media_item["kind"].as_str() != Some("video") {
        return Err(ApiError::new(
            ErrorCode::Refused,
            "The existing media item for this render is not verified as a video.",
        ));
    }
    let digest = concat_host::media::sha256_file(&output).map_err(ApiError::failed)?;
    if let Some(recorded) = media_item.pointer("/provenance/recorded/contentSha256").and_then(Value::as_str) {
        if !recorded.eq_ignore_ascii_case(&digest) {
            return Err(ApiError::new(ErrorCode::Refused, "The render file changed after media import; refusing to reuse a mismatched timeline item."));
        }
    }

    let timelines = project["timelines"].as_array()
        .ok_or_else(|| ApiError::failed("Project view has no timelines"))?;
    let mut clips = Vec::new();
    for timeline in timelines {
        if let Some(items) = timeline["clips"].as_array() {
            for clip in items {
                if clip["mediaId"].as_str() == Some(media_id) {
                    clips.push((timeline, clip));
                }
            }
        }
    }
    if clips.is_empty() {
        return Ok(None);
    }
    if clips.len() != 1 {
        return Err(ApiError::new(ErrorCode::Refused, "This render already has multiple timeline clips; refusing to add another."));
    }

    let (timeline, clip) = clips[0];
    if clip["muted"].as_bool() != Some(true) {
        return Err(ApiError::new(ErrorCode::Refused, "The existing render clip is not audio-muted; refusing a duplicate."));
    }
    let active = super::active(view)?;
    if timeline["id"].as_str() != active["id"].as_str() {
        return Err(ApiError::new(ErrorCode::Refused, "This render is on another timeline. Select that timeline before retrying its import."));
    }

    let start = clip["start"].as_f64()
        .ok_or_else(|| ApiError::failed("Existing render clip has no valid start time"))?;
    let duration = clip["duration"].as_f64()
        .ok_or_else(|| ApiError::failed("Existing render clip has no valid duration"))?;
    let media_duration = media_item["duration"].as_f64().unwrap_or(duration);
    if (duration - media_duration).abs() >= 0.1 {
        return Err(ApiError::new(ErrorCode::Refused, "The existing render clip duration no longer matches its media; restore its original timing before retrying."));
    }
    let track_id = clip["trackId"].as_str().filter(|id| !id.is_empty())
        .ok_or_else(|| ApiError::failed("Existing render clip has no track ID"))?;
    let timeline_id = timeline["id"].as_str().filter(|id| !id.is_empty())
        .ok_or_else(|| ApiError::failed("Existing render timeline has no ID"))?;
    let clip_id = clip["id"].as_str().filter(|id| !id.is_empty())
        .ok_or_else(|| ApiError::failed("Existing render clip has no ID"))?;

    Ok(Some(ExistingClip {
        render_path: output.clone(),
        media_id: media_id.to_owned(),
        clip_id: clip_id.to_owned(),
        track_id: track_id.to_owned(),
        timeline_id: timeline_id.to_owned(),
        start,
        duration,
        width: media_item["width"].clone(),
        height: media_item["height"].clone(),
        format: output.extension().and_then(|value| value.to_str()).unwrap_or("").to_owned(),
    }))
}

fn receipt_from_existing(job_id: &str, existing: &ExistingClip, workspace_revision: u64) -> Value {
    json!({
        "ok":true,
        "jobId":job_id,
        "render":existing.render_path.to_string_lossy(),
        "mediaId":existing.media_id,
        "clipId":existing.clip_id,
        "trackId":existing.track_id,
        "timelineId":existing.timeline_id,
        "start":existing.start,
        "duration":existing.duration,
        "resolution":{"width":existing.width,"height":existing.height},
        "format":existing.format,
        "audioMuted":true,
        "imported":true,
        "alreadyImported":true,
        "idempotentReplay":true,
        "outputVerified":true,
        "workspaceRevisionPinned":true,
        "workspaceRevision":workspace_revision,
        "sessionScoped":true,
        "note":"Existing verified HyperFrames clip found; returning its media and clip IDs without inserting another clip."
    })
}

fn same_media_path(candidate: &str, root: &Path, output: &Path) -> bool {
    let candidate = Path::new(candidate);
    let resolved = if candidate.is_absolute() { candidate.to_path_buf() } else { root.join(candidate) };
    resolved.canonicalize().ok().as_deref() == Some(output)
}

fn sync(args: Value, backend: &mut dyn Backend) -> Result<Value, ApiError> {
    let path = required_string(&args, "path")?.to_owned();
    let expected_revision = required_string(&args, "expectedRevision")?.to_owned();
    let mut start_args = args.clone();
    start_args["mode"] = json!("start");
    let started = start(start_args, backend, true)?;
    if started["completedSyncRetry"].as_bool() == Some(true)
        || started["alreadyImported"].as_bool() == Some(true)
    {
        return Ok(started);
    }
    let job_id = started["jobId"].as_str()
        .ok_or_else(|| ApiError::failed("Render worker did not return a job ID"))?.to_owned();
    let deadline = Instant::now() + SYNC_TIMEOUT;

    loop {
        let current = status(status_args(&path, &job_id), backend)?;
        let phase = current["phase"].as_str().unwrap_or("unknown");
        if current["stale"].as_bool() == Some(true) {
            let _ = cancel(status_args(&path, &job_id), backend);
            return Err(ApiError::new(
                ErrorCode::Refused,
                current["staleReason"].as_str().unwrap_or("HyperFrames workspace changed during rendering.").to_owned(),
            ));
        }
        match phase {
            "ready" | "imported" => {
                return import(json!({
                    "path":path,
                    "mode":"import",
                    "jobId":job_id,
                    "expectedRevision":expected_revision
                }), backend);
            }
            "failed" => {
                let message = current["error"].as_str().unwrap_or("The HyperFrames render failed.");
                let logs = current["logs"].as_str().unwrap_or("");
                return Err(ApiError::failed(format!("{message} Recent render logs: {logs}")));
            }
            "cancelled" => {
                return Err(ApiError::new(ErrorCode::Cancelled, "The HyperFrames render was cancelled before timeline import."));
            }
            _ => {}
        }
        if Instant::now() >= deadline {
            let _ = cancel(status_args(&path, &job_id), backend);
            return Err(ApiError::failed("Timed out waiting for the managed HyperFrames render. The owned job was cancelled; inspect status before starting a replacement."));
        }
        thread::sleep(Duration::from_millis(250));
    }
}
