// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer and Concat contributors

//! Revision-pinned asynchronous preview batches shared by Live and Headless MCP.
//!
//! A job owns one immutable flattened clip list and one render signature.
//! Workers never read a mutable Session. The monitor clone shares its reader
//! pool and plan cache, while a process-wide-per-manager limiter bounds work.

use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, UNIX_EPOCH};

use concat_export::ExportClip;
use concat_host::preview::{FrameSpec, Monitor};
use concat_host::{Session, Titles};
use concat_project::DocumentSettings;
use concat_project::model::ColorSpace;
use serde_json::{Value, json};

use crate::{ApiError, ErrorCode};

const JOB_TTL: Duration = Duration::from_secs(30 * 60);
const MAX_RETAINED_JOBS: usize = 8;
const CACHE_TTL: Duration = Duration::from_secs(5 * 60);
const CACHE_MAX_BYTES: usize = 64 * 1024 * 1024;
const CACHE_MAX_ENTRIES: usize = 256;
const JOB_MAX_BYTES: usize = 16 * 1024 * 1024;
const MAX_FRAMES: usize = 32;
const MAX_SIDE: u32 = 1280;
const MAX_CONCURRENCY: usize = 2;

/// Inputs for one ordered batch. Optional values use the same defaults as
/// the MCP tool, so Live and Headless share one validation path.
#[derive(Clone, Debug)]
pub struct PreviewFramesSpec {
    pub path: String,
    pub times: Vec<f64>,
    pub request_id: Option<String>,
    pub frame_ids: Option<Vec<String>>,
    pub max_side: Option<u32>,
    pub start_index: Option<usize>,
    pub batch_limit: Option<usize>,
    pub concurrency: Option<usize>,
    /// Revision of project-local HyperFrames workspaces used by this batch.
    pub external_revision: Option<String>,
}

/// A caller-owned provider for the browser-backed sources in a preview plan.
pub type ExternalLayerProvider =
    Arc<dyn Fn(&mut concat_export::PreviewSources) -> Result<(), String> + Send + Sync>;

#[derive(Clone)]
pub struct PreviewJobs {
    inner: Arc<Mutex<JobsInner>>,
    cache: Arc<Mutex<FrameCache>>,
    limiter: Arc<WorkerLimiter>,
    batch_gate: Arc<Mutex<()>>,
}

#[derive(Default)]
struct JobsInner {
    next_id: u64,
    jobs: HashMap<String, Arc<JobCell>>,
}

struct JobCell {
    state: Mutex<JobData>,
    cancel: Arc<AtomicBool>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

#[derive(Clone)]
struct JobData {
    id: String,
    path: String,
    request_id: String,
    revision: String,
    external_revision: Option<String>,
    asset_fingerprint: u64,
    max_side: u32,
    width: u32,
    height: u32,
    times: Vec<f64>,
    frame_ids: Vec<String>,
    selected: Vec<usize>,
    frames: Vec<FrameResult>,
    status: String,
    stale: bool,
    renderer_was_warm: bool,
    budget_limited: bool,
    source_job: Option<String>,
    concurrency: usize,
    started_at: Instant,
    finished_at: Option<Instant>,
    metrics: JobMetrics,
}

#[derive(Clone)]
struct FrameResult {
    index: usize,
    frame_id: String,
    time: f64,
    status: String,
    width: Option<u32>,
    height: Option<u32>,
    png: Option<Arc<String>>,
    error: Option<String>,
    cached: bool,
    elapsed_ms: Option<u64>,
}

#[derive(Clone, Default)]
struct JobMetrics {
    flatten_ms: u64,
    title_preparation_ms: u64,
    renderer_startup_ms: Option<u64>,
    plan_build_ms: u64,
    media_decode_ms: u64,
    composite_ms: u64,
    png_encode_ms: u64,
    cache_hits: usize,
    cache_misses: usize,
    plan_cache_hits: usize,
    plan_cache_misses: usize,
    frames_rendered: usize,
    active_workers_peak: usize,
    first_frame_ms: Option<u64>,
    result_bytes_peak: usize,
}

struct Prepared {
    path: String,
    request_id: Option<String>,
    revision: String,
    external_revision: Option<String>,
    asset_fingerprint: u64,
    max_side: u32,
    width: u32,
    height: u32,
    times: Vec<f64>,
    frame_ids: Vec<String>,
    start_index: usize,
    batch_limit: usize,
    concurrency: usize,
    settings: DocumentSettings,
    color_space: ColorSpace,
    clips: Arc<Vec<ExportClip>>,
    flatten_ms: u64,
    title_preparation_ms: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
struct CacheKey {
    path: String,
    revision: String,
    asset_fingerprint: u64,
    time_bits: u64,
    width: u32,
    height: u32,
}

struct CacheEntry {
    png: Arc<String>,
    width: u32,
    height: u32,
    bytes: usize,
    used: Instant,
}

#[derive(Default)]
struct FrameCache {
    entries: HashMap<CacheKey, CacheEntry>,
    bytes: usize,
    peak_bytes: usize,
}

struct WorkerLimiter {
    active: Mutex<usize>,
    changed: Condvar,
    maximum: usize,
}

struct WorkerPermit {
    limiter: Arc<WorkerLimiter>,
    active: usize,
}

impl Default for PreviewJobs {
    fn default() -> Self {
        Self {
            inner: Arc::new(Mutex::new(JobsInner::default())),
            cache: Arc::new(Mutex::new(FrameCache::default())),
            limiter: Arc::new(WorkerLimiter {
                active: Mutex::new(0),
                changed: Condvar::new(),
                maximum: MAX_CONCURRENCY,
            }),
            batch_gate: Arc::new(Mutex::new(())),
        }
    }
}

impl WorkerLimiter {
    fn acquire(self: &Arc<Self>, cancel: &AtomicBool) -> Option<WorkerPermit> {
        let mut active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        while *active >= self.maximum && !cancel.load(Ordering::Acquire) {
            let waited = self
                .changed
                .wait_timeout(active, Duration::from_millis(100));
            active = match waited {
                Ok((guard, _)) => guard,
                Err(poisoned) => poisoned.into_inner().0,
            };
        }
        if cancel.load(Ordering::Acquire) {
            return None;
        }
        *active += 1;
        Some(WorkerPermit {
            limiter: Arc::clone(self),
            active: *active,
        })
    }

    fn wake_all(&self) {
        self.changed.notify_all();
    }

    fn release(&self) {
        let mut active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        *active = active.saturating_sub(1);
        self.changed.notify_one();
    }
}

impl Drop for WorkerPermit {
    fn drop(&mut self) {
        self.limiter.release();
    }
}

impl FrameCache {
    fn prune(&mut self) {
        let now = Instant::now();
        let expired: Vec<CacheKey> = self
            .entries
            .iter()
            .filter_map(|(key, entry)| {
                (now.duration_since(entry.used) > CACHE_TTL).then_some(key.clone())
            })
            .collect();
        for key in expired {
            if let Some(entry) = self.entries.remove(&key) {
                self.bytes = self.bytes.saturating_sub(entry.bytes);
            }
        }
    }

    fn get(&mut self, key: &CacheKey) -> Option<(Arc<String>, u32, u32)> {
        self.prune();
        let entry = self.entries.get_mut(key)?;
        entry.used = Instant::now();
        Some((Arc::clone(&entry.png), entry.width, entry.height))
    }

    fn insert(&mut self, key: CacheKey, png: Arc<String>, width: u32, height: u32) {
        let bytes = png.len();
        if bytes == 0 || bytes > CACHE_MAX_BYTES {
            return;
        }
        self.prune();
        if let Some(old) = self.entries.remove(&key) {
            self.bytes = self.bytes.saturating_sub(old.bytes);
        }
        while self.bytes.saturating_add(bytes) > CACHE_MAX_BYTES
            || self.entries.len() >= CACHE_MAX_ENTRIES
        {
            let oldest = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.used)
                .map(|(key, _)| key.clone());
            let Some(oldest) = oldest else { break };
            if let Some(old) = self.entries.remove(&oldest) {
                self.bytes = self.bytes.saturating_sub(old.bytes);
            }
        }
        self.bytes = self.bytes.saturating_add(bytes);
        self.peak_bytes = self.peak_bytes.max(self.bytes);
        self.entries.insert(
            key,
            CacheEntry {
                png,
                width,
                height,
                bytes,
                used: Instant::now(),
            },
        );
    }

    fn supersede(&mut self, path: &str, revision: &str) {
        let stale: Vec<CacheKey> = self
            .entries
            .keys()
            .filter(|key| key.path == path && key.revision != revision)
            .cloned()
            .collect();
        for key in stale {
            if let Some(entry) = self.entries.remove(&key) {
                self.bytes = self.bytes.saturating_sub(entry.bytes);
            }
        }
    }

    fn purge_path(&mut self, path: &str) {
        let stale: Vec<CacheKey> = self
            .entries
            .keys()
            .filter(|key| key.path == path)
            .cloned()
            .collect();
        for key in stale {
            if let Some(entry) = self.entries.remove(&key) {
                self.bytes = self.bytes.saturating_sub(entry.bytes);
            }
        }
    }
}

impl PreviewJobs {
    /// Starts a batch against one immutable project snapshot.
    pub fn start(
        &self,
        session: &Session,
        titles: &Titles,
        monitor: &Monitor,
        spec: PreviewFramesSpec,
    ) -> Result<Value, ApiError> {
        self.start_inner(session, titles, monitor, spec, None, None)
    }

    /// Starts a batch whose HyperFrames sources are populated by a caller-owned browser provider.
    pub fn start_with_external_layers(
        &self,
        session: &Session,
        titles: &Titles,
        monitor: &Monitor,
        spec: PreviewFramesSpec,
        base_clips: Vec<concat_export::ExportClip>,
        provider: ExternalLayerProvider,
    ) -> Result<Value, ApiError> {
        self.start_inner(session, titles, monitor, spec, Some(base_clips), Some(provider))
    }

    fn start_inner(
        &self,
        session: &Session,
        titles: &Titles,
        monitor: &Monitor,
        spec: PreviewFramesSpec,
        base_clips: Option<Vec<concat_export::ExportClip>>,
        external_layer_provider: Option<ExternalLayerProvider>,
    ) -> Result<Value, ApiError> {
        let prepared = prepare(session, titles, spec, base_clips)?;
        let end = prepared
            .start_index
            .saturating_add(prepared.batch_limit)
            .min(prepared.times.len());
        let selected: Vec<usize> = (prepared.start_index..end).collect();
        let frames = prepared
            .times
            .iter()
            .enumerate()
            .map(|(index, time)| FrameResult {
                index,
                frame_id: prepared.frame_ids[index].clone(),
                time: *time,
                status: if index < prepared.start_index {
                    "skipped"
                } else {
                    "pending"
                }
                .to_owned(),
                width: None,
                height: None,
                png: None,
                error: None,
                cached: false,
                elapsed_ms: None,
            })
            .collect();
        self.launch(prepared, monitor.clone(), frames, selected, None, external_layer_provider)
    }

    /// Returns ordered status and optionally the retained PNGs. A changed
    /// project revision cancels the worker and permanently marks its result stale.
    pub fn status(
        &self,
        session: &Session,
        job: &str,
        after_index: Option<usize>,
        include_frames: Option<bool>,
    ) -> Result<Value, ApiError> {
        self.status_with_external_revision(session, job, after_index, include_frames, None)
    }

    /// Returns status while also checking the current project-local HyperFrames revision.
    pub fn status_with_external_revision(
        &self,
        session: &Session,
        job: &str,
        after_index: Option<usize>,
        include_frames: Option<bool>,
        external_revision: Option<&str>,
    ) -> Result<Value, ApiError> {
        self.reap();
        let cell = self.lookup(session.path(), job)?;
        let current_revision = project_revision(session.project())?;
        let (cache_bytes, cache_peak_bytes, cache_entries) = {
            let cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            (cache.bytes, cache.peak_bytes, cache.entries.len())
        };
        let retained_jobs = self
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .jobs
            .len();
        let mut state = cell.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.revision != current_revision
            || state.external_revision.as_deref() != external_revision
        {
            state.stale = true;
            state.status = "stale".to_owned();
            cell.cancel.store(true, Ordering::Release);
            self.limiter.wake_all();
        }
        let include_frames = include_frames.unwrap_or(true);
        let after_index = after_index.unwrap_or(0);
        let success_count = state
            .frames
            .iter()
            .filter(|frame| frame.status == "succeeded" || frame.status == "reused")
            .count();
        let failed_count = state
            .frames
            .iter()
            .filter(|frame| frame.status == "failed")
            .count();
        let pending_count = state
            .frames
            .iter()
            .filter(|frame| frame.status == "pending")
            .count();
        let selected_done = state
            .selected
            .iter()
            .filter(|index| {
                state
                    .frames
                    .get(**index)
                    .is_some_and(|frame| frame.status != "pending")
            })
            .count();
        let progress = if state.selected.is_empty() {
            1.0
        } else {
            selected_done as f64 / state.selected.len() as f64
        };
        let frames: Vec<Value> = state
            .frames
            .iter()
            .map(|frame| {
                let mut value = json!({
                    "index":frame.index,
                    "frameId":frame.frame_id,
                    "time":frame.time,
                    "status":frame.status,
                    "width":frame.width,
                    "height":frame.height,
                    "error":frame.error,
                    "cached":frame.cached,
                    "elapsedMs":frame.elapsed_ms
                });
                if include_frames && frame.index >= after_index {
                    if let Some(png) = &frame.png {
                        value["png"] = json!(png.as_str());
                    }
                }
                value
            })
            .collect();
        let successful: Vec<Value> = state.frames.iter().filter(|frame| frame.status == "succeeded" || frame.status == "reused")
            .map(|frame| json!({
                "index":frame.index,"frameId":frame.frame_id,"time":frame.time,
                "width":frame.width,"height":frame.height,"cached":frame.cached,"elapsedMs":frame.elapsed_ms
            })).collect();
        let retry_ids: Vec<String> = state
            .frames
            .iter()
            .filter(|frame| frame.status == "failed")
            .map(|frame| frame.frame_id.clone())
            .collect();
        let pending_ids: Vec<String> = state
            .frames
            .iter()
            .filter(|frame| frame.status == "pending")
            .map(|frame| frame.frame_id.clone())
            .collect();
        let remaining_times: Vec<f64> = state
            .frames
            .iter()
            .filter(|frame| frame.status == "pending")
            .map(|frame| frame.time)
            .collect();
        let next_offset = state
            .frames
            .iter()
            .find(|frame| frame.status == "pending")
            .map(|frame| frame.index);
        let elapsed = state.started_at.elapsed().as_millis() as u64;
        let metrics = json!({
            "flattenMs":state.metrics.flatten_ms,
            "titlePreparationMs":state.metrics.title_preparation_ms,
            "rendererStartupMs":state.metrics.renderer_startup_ms,
            "rendererWasWarm":state.renderer_was_warm,
            "planBuildMs":state.metrics.plan_build_ms,
            "mediaDecodeMs":state.metrics.media_decode_ms,
            "compositeMs":state.metrics.composite_ms,
            "pngEncodeMs":state.metrics.png_encode_ms,
            "cacheHits":state.metrics.cache_hits,
            "cacheMisses":state.metrics.cache_misses,
            "planCacheHits":state.metrics.plan_cache_hits,
            "planCacheMisses":state.metrics.plan_cache_misses,
            "framesRendered":state.metrics.frames_rendered,
            "activeWorkersPeak":state.metrics.active_workers_peak,
            "firstFrameMs":state.metrics.first_frame_ms,
            "concurrency":state.concurrency,
            "totalElapsedMs":elapsed
        });
        Ok(json!({
            "job":state.id,
            "sourceJob":state.source_job,
            "requestId":state.request_id,
            "path":state.path,
            "projectRevision":state.revision,
            "state":state.status,
            "stale":state.stale,
            "width":state.width,
            "height":state.height,
            "totalFrames":state.frames.len(),
            "selectedCount":state.selected.len(),
            "completedCount":success_count + failed_count,
            "selectedCompletedCount":selected_done,
            "successCount":success_count,
            "failedCount":failed_count,
            "pendingCount":pending_count,
            "progress":progress,
            "frames":successful,
            "frameResults":frames,
            "retryFrameIds":retry_ids,
            "pendingFrameIds":pending_ids,
            "remainingTimes":remaining_times,
            "nextOffset":next_offset,
            "batchStart":state.selected.iter().min().copied().unwrap_or(0),
            "batchEnd":state.selected.iter().max().map(|index| index + 1).unwrap_or(0),
            "batchLimit":state.selected.len(),
            "cancelled":state.status == "cancelled" || state.status == "cancelling",
            "budgetLimited":state.budget_limited,
            "batchComplete":state.status != "running" && state.selected.iter().all(|index| state.frames[*index].status != "pending"),
            "complete":failed_count == 0 && pending_count == 0,
            "expiresAfterSeconds":JOB_TTL.as_secs(),
            "metrics":metrics,
            "memory":{
                "jobResultBytes":state.frames.iter().filter_map(|frame| frame.png.as_ref()).map(|png| png.len()).sum::<usize>(),
                "jobResultBytesPeak":state.metrics.result_bytes_peak,
                "maxJobResultBytes":JOB_MAX_BYTES,
                "cacheBytes":cache_bytes,
                "cacheBytesPeak":cache_peak_bytes,
                "cacheEntries":cache_entries,
                "maxCacheBytes":CACHE_MAX_BYTES,
                "retainedJobs":retained_jobs,
                "maxRetainedJobs":MAX_RETAINED_JOBS
            }
        }))
    }

    /// Cancels every running preview job, retaining all completed frames.
    pub fn cancel_all(&self) -> usize {
        let cells: Vec<Arc<JobCell>> = self
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .jobs
            .values()
            .cloned()
            .collect();
        let mut cancelled = 0;
        for cell in cells {
            let mut state = cell.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.status == "running" {
                state.status = "cancelling".to_owned();
                cell.cancel.store(true, Ordering::Release);
                cancelled += 1;
            }
        }
        self.limiter.wake_all();
        cancelled
    }

    /// Cancels jobs and drops cached frames when a project closes.
    pub fn cancel_path(&self, path: &str) -> usize {
        let cells: Vec<Arc<JobCell>> = self
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .jobs
            .values()
            .filter_map(|cell| {
                let mut state = cell.state.lock().unwrap_or_else(|e| e.into_inner());
                if state.path == path && state.status == "running" {
                    state.status = "cancelling".to_owned();
                    Some(Arc::clone(cell))
                } else {
                    None
                }
            })
            .collect();
        for cell in &cells {
            cell.cancel.store(true, Ordering::Release);
        }
        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .purge_path(path);
        self.limiter.wake_all();
        cells.len()
    }

    /// Number of preview jobs still rendering or waiting for a worker slot.
    pub fn running(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .jobs
            .values()
            .filter(|cell| {
                matches!(
                    cell.state
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .status
                        .as_str(),
                    "running" | "cancelling"
                )
            })
            .count()
    }

    /// Invalidates jobs and cached frames for a project after an edit.
    /// Old jobs are cancelled and remain readable as stale partial results.
    pub fn invalidate(&self, session: &Session) -> Result<(), ApiError> {
        let path = session.path();
        let revision = project_revision(session.project())?;
        let cells: Vec<Arc<JobCell>> = self
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .jobs
            .values()
            .cloned()
            .collect();
        for cell in cells {
            let mut state = cell.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.path == path && state.revision != revision {
                state.stale = true;
                state.status = "stale".to_owned();
                cell.cancel.store(true, Ordering::Release);
            }
        }
        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .supersede(path, &revision);
        self.limiter.wake_all();
        Ok(())
    }

    /// Requests cancellation. Results already completed remain attached to the job.
    pub fn cancel(&self, path: &str, job: &str) -> Result<(), ApiError> {
        let cell = self.lookup(path, job)?;
        let mut state = cell.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.status == "running" {
            state.status = "cancelling".to_owned();
            cell.cancel.store(true, Ordering::Release);
            self.limiter.wake_all();
        }
        Ok(())
    }

    /// Starts a new job from a retained job's failed, pending or all frames.
    /// Successful frames are retained and the revision/cache must still match.
    pub fn resume(
        &self,
        session: &Session,
        titles: &Titles,
        monitor: &Monitor,
        job: &str,
        mode: &str,
        concurrency: Option<usize>,
    ) -> Result<Value, ApiError> {
        self.resume_inner(session, titles, monitor, job, mode, concurrency, None, None, None)
    }

    /// Resumes a Live batch only if the workspace revision still matches its source job.
    pub fn resume_with_external_layers(
        &self,
        session: &Session,
        titles: &Titles,
        monitor: &Monitor,
        job: &str,
        mode: &str,
        concurrency: Option<usize>,
        external_revision: Option<String>,
        base_clips: Vec<concat_export::ExportClip>,
        provider: ExternalLayerProvider,
    ) -> Result<Value, ApiError> {
        self.resume_inner(
            session, titles, monitor, job, mode, concurrency,
            external_revision, Some(base_clips), Some(provider),
        )
    }

    fn resume_inner(
        &self,
        session: &Session,
        titles: &Titles,
        monitor: &Monitor,
        job: &str,
        mode: &str,
        concurrency: Option<usize>,
        external_revision: Option<String>,
        base_clips: Option<Vec<concat_export::ExportClip>>,
        external_layer_provider: Option<ExternalLayerProvider>,
    ) -> Result<Value, ApiError> {
        self.reap();
        let old_cell = self.lookup(session.path(), job)?;
        let old = old_cell
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if matches!(old.status.as_str(), "running" | "cancelling") {
            return Err(ApiError::new(
                ErrorCode::Busy,
                "Wait for the preview job to finish cancelling before resuming it",
            ));
        }
        if old.stale
            || old.revision != project_revision(session.project())?
            || old.external_revision != external_revision
        {
            return Err(ApiError::new(
                ErrorCode::Refused,
                "The project revision changed; start a new preview batch instead of resuming stale frames",
            ));
        }
        let selected = resume_indices(&old.frames, mode)?;
        let spec = PreviewFramesSpec {
            path: session.path().to_owned(),
            times: old.times.clone(),
            request_id: Some(old.request_id.clone()),
            frame_ids: Some(old.frame_ids.clone()),
            max_side: Some(old.max_side),
            start_index: Some(0),
            batch_limit: Some(old.times.len()),
            concurrency: concurrency.or(Some(old.concurrency)),
            external_revision: external_revision.clone(),
        };
        let prepared = prepare(session, titles, spec, base_clips)?;
        if prepared.revision != old.revision
            || prepared.asset_fingerprint != old.asset_fingerprint
            || prepared.width != old.width
            || prepared.height != old.height
        {
            return Err(ApiError::new(
                ErrorCode::Refused,
                "Preview render inputs changed; start a new batch",
            ));
        }
        let mut frames = old.frames.clone();
        for frame in &mut frames {
            if frame.status == "succeeded" {
                frame.status = "reused".to_owned();
                frame.png = None;
                frame.cached = true;
            }
        }
        for index in &selected {
            frames[*index].status = "pending".to_owned();
            frames[*index].width = None;
            frames[*index].height = None;
            frames[*index].png = None;
            frames[*index].error = None;
            frames[*index].cached = false;
            frames[*index].elapsed_ms = None;
        }
        self.launch(
            prepared,
            monitor.clone(),
            frames,
            selected,
            Some(job.to_owned()),
            external_layer_provider,
        )
    }

    /// Remove expired jobs and cache entries. Running jobs are never expired.
    pub fn reap(&self) {
        let now = Instant::now();
        let expired = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let ids: Vec<String> = inner
                .jobs
                .iter()
                .filter_map(|(id, cell)| {
                    let state = cell.state.lock().unwrap_or_else(|e| e.into_inner());
                    state
                        .finished_at
                        .is_some_and(|at| now.duration_since(at) > JOB_TTL)
                        .then_some(id.clone())
                })
                .collect();
            ids.into_iter()
                .filter_map(|id| inner.jobs.remove(&id))
                .collect::<Vec<_>>()
        };
        for cell in expired {
            join_if_finished(&cell);
        }
        self.cache.lock().unwrap_or_else(|e| e.into_inner()).prune();
    }

    /// Stops and joins all preview workers before their owning process exits.
    pub fn finish(&self) {
        let cells: Vec<Arc<JobCell>> = self
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .jobs
            .values()
            .cloned()
            .collect();
        for cell in &cells {
            cell.cancel.store(true, Ordering::Release);
        }
        self.limiter.wake_all();
        for cell in cells {
            if let Some(handle) = cell.thread.lock().unwrap_or_else(|e| e.into_inner()).take() {
                let _ = handle.join();
            }
        }
    }

    fn launch(
        &self,
        prepared: Prepared,
        monitor: Monitor,
        mut frames: Vec<FrameResult>,
        selected: Vec<usize>,
        source_job: Option<String>,
        external_layer_provider: Option<ExternalLayerProvider>,
    ) -> Result<Value, ApiError> {
        self.reap();
        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .supersede(&prepared.path, &prepared.revision);
        let (id, cell, evicted) = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let mut evicted = Vec::new();
            while inner.jobs.len() >= MAX_RETAINED_JOBS {
                let oldest = inner
                    .jobs
                    .iter()
                    .filter_map(|(id, cell)| {
                        let state = cell.state.lock().unwrap_or_else(|e| e.into_inner());
                        state.finished_at.map(|finished| (finished, id.clone()))
                    })
                    .min_by_key(|(finished, _)| *finished)
                    .map(|(_, id)| id);
                let Some(oldest) = oldest else {
                    return Err(ApiError::new(
                        ErrorCode::Busy,
                        "All retained preview job slots are still active",
                    ));
                };
                if let Some(cell) = inner.jobs.remove(&oldest) {
                    evicted.push(cell);
                }
            }
            inner.next_id = inner.next_id.saturating_add(1);
            let id = format!("preview-{:08}", inner.next_id);
            let request_id = prepared
                .request_id
                .clone()
                .unwrap_or_else(|| format!("request-{id}"));
            let now = Instant::now();
            let data = JobData {
                id: id.clone(),
                path: prepared.path.clone(),
                request_id,
                revision: prepared.revision.clone(),
                external_revision: prepared.external_revision.clone(),
                asset_fingerprint: prepared.asset_fingerprint,
                max_side: prepared.max_side,
                width: prepared.width,
                height: prepared.height,
                times: prepared.times.clone(),
                frame_ids: prepared.frame_ids.clone(),
                selected: selected.clone(),
                frames: std::mem::take(&mut frames),
                status: "running".to_owned(),
                stale: false,
                renderer_was_warm: false,
                budget_limited: false,
                source_job,
                concurrency: prepared.concurrency,
                started_at: now,
                finished_at: None,
                metrics: JobMetrics {
                    flatten_ms: prepared.flatten_ms,
                    title_preparation_ms: prepared.title_preparation_ms,
                    ..JobMetrics::default()
                },
            };
            let cell = Arc::new(JobCell {
                state: Mutex::new(data),
                cancel: Arc::new(AtomicBool::new(false)),
                thread: Mutex::new(None),
            });
            inner.jobs.insert(id.clone(), Arc::clone(&cell));
            (id, cell, evicted)
        };
        for old in evicted {
            join_if_finished(&old);
        }
        let start_info = {
            let state = cell.state.lock().unwrap_or_else(|e| e.into_inner());
            json!({
                "job":id,
                "sourceJob":state.source_job,
                "requestId":state.request_id,
                "path":state.path,
                "projectRevision":state.revision,
                "state":"running",
                "width":state.width,
                "height":state.height,
                "totalFrames":state.frames.len(),
                "selectedCount":state.selected.len(),
                "concurrency":state.concurrency,
                "expiresAfterSeconds":JOB_TTL.as_secs()
            })
        };
        let worker_cell = Arc::clone(&cell);
        let cache = Arc::clone(&self.cache);
        let limiter = Arc::clone(&self.limiter);
        let batch_gate = Arc::clone(&self.batch_gate);
        let worker = match thread::Builder::new()
            .name(format!("preview-{id}"))
            .spawn(move || {
                run_job(
                    worker_cell,
                    prepared,
                    monitor,
                    selected,
                    cache,
                    limiter,
                    batch_gate,
                    external_layer_provider,
                )
            }) {
            Ok(worker) => worker,
            Err(error) => {
                self.inner
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .jobs
                    .remove(&id);
                return Err(ApiError::failed(format!(
                    "could not start preview job: {error}"
                )));
            }
        };
        *cell.thread.lock().unwrap_or_else(|e| e.into_inner()) = Some(worker);
        Ok(start_info)
    }

    fn lookup(&self, path: &str, job: &str) -> Result<Arc<JobCell>, ApiError> {
        let cell = self
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .jobs
            .get(job)
            .cloned()
            .ok_or_else(|| {
                ApiError::new(
                    ErrorCode::NotFound,
                    format!("no preview job {job}; it may have expired"),
                )
            })?;
        let state = cell.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.path != path {
            return Err(ApiError::new(
                ErrorCode::Refused,
                "Preview job belongs to a different project",
            ));
        }
        drop(state);
        Ok(cell)
    }
}

impl Drop for PreviewJobs {
    fn drop(&mut self) {
        if Arc::strong_count(&self.inner) == 1 {
            self.finish();
        }
    }
}

fn prepare(
    session: &Session,
    titles: &Titles,
    spec: PreviewFramesSpec,
    base_clips: Option<Vec<concat_export::ExportClip>>,
) -> Result<Prepared, ApiError> {
    if spec.path != session.path() {
        return Err(ApiError::new(
            ErrorCode::Refused,
            "Preview path does not match the open project",
        ));
    }
    if spec.times.is_empty() || spec.times.len() > MAX_FRAMES {
        return Err(ApiError::invalid("times must contain one to 32 timestamps"));
    }
    for (index, time) in spec.times.iter().enumerate() {
        if !time.is_finite() || *time < 0.0 || (index > 0 && *time <= spec.times[index - 1]) {
            return Err(ApiError::invalid(
                "timestamps must be finite, nonnegative and strictly increasing",
            ));
        }
    }
    if spec
        .request_id
        .as_ref()
        .is_some_and(|id| id.trim().is_empty() || id.len() > 128)
    {
        return Err(ApiError::invalid(
            "requestId must be a nonempty string of at most 128 bytes",
        ));
    }
    let frame_ids = match spec.frame_ids {
        Some(ids) => {
            if ids.len() != spec.times.len() {
                return Err(ApiError::invalid(
                    "frameIds must contain one ID for every timestamp",
                ));
            }
            let mut unique = BTreeSet::new();
            if ids
                .iter()
                .any(|id| id.trim().is_empty() || id.len() > 128 || !unique.insert(id.clone()))
            {
                return Err(ApiError::invalid(
                    "frameIds must be unique nonempty strings of at most 128 bytes",
                ));
            }
            ids
        }
        None => (0..spec.times.len())
            .map(|index| format!("frame-{index}"))
            .collect(),
    };
    let max_side = spec.max_side.unwrap_or(480);
    if !(64..=MAX_SIDE).contains(&max_side) {
        return Err(ApiError::invalid("maxSide must be between 64 and 1280"));
    }
    let start_index = spec.start_index.unwrap_or(0);
    if start_index >= spec.times.len() {
        return Err(ApiError::invalid(
            "startIndex must identify an existing timestamp",
        ));
    }
    let batch_limit = spec.batch_limit.unwrap_or(8);
    if batch_limit == 0 || batch_limit > MAX_FRAMES {
        return Err(ApiError::invalid("batchLimit must be between 1 and 32"));
    }
    let concurrency = spec.concurrency.unwrap_or(2);
    if concurrency == 0 || concurrency > MAX_CONCURRENCY {
        return Err(ApiError::invalid("concurrency must be 1 or 2"));
    }
    let revision = project_revision(session.project())?;
    let settings = session.settings();
    if settings.width == 0 || settings.height == 0 {
        return Err(ApiError::invalid(
            "The project has invalid preview dimensions",
        ));
    }
    let scale = (f64::from(max_side) / f64::from(settings.width.max(settings.height))).min(1.0);
    let width = (f64::from(settings.width) * scale).round().max(1.0) as u32;
    let height = (f64::from(settings.height) * scale).round().max(1.0) as u32;

    let flatten_started = Instant::now();
    let mut clips = base_clips.unwrap_or_else(|| session.flattened_clips());
    let flatten_ms = flatten_started.elapsed().as_millis() as u64;
    let title_started = Instant::now();
    let first = *spec.times.first().unwrap_or(&0.0);
    let last = *spec.times.last().unwrap_or(&first);
    clips.extend(
        titles
            .clips_in_range(session.project(), width, height, first, last, &|| false)
            .into_iter()
            .map(|title| title.clip),
    );
    let title_preparation_ms = title_started.elapsed().as_millis() as u64;
    let asset_fingerprint = asset_fingerprint(&clips, spec.external_revision.as_deref());
    Ok(Prepared {
        path: spec.path,
        request_id: spec.request_id,
        revision,
        external_revision: spec.external_revision,
        asset_fingerprint,
        max_side,
        width,
        height,
        times: spec.times,
        frame_ids,
        start_index,
        batch_limit,
        concurrency,
        settings,
        color_space: session.video().color_space,
        clips: Arc::new(clips),
        flatten_ms,
        title_preparation_ms,
    })
}

fn run_job(
    cell: Arc<JobCell>,
    prepared: Prepared,
    monitor: Monitor,
    selected: Vec<usize>,
    cache: Arc<Mutex<FrameCache>>,
    limiter: Arc<WorkerLimiter>,
    batch_gate: Arc<Mutex<()>>,
    external_layer_provider: Option<ExternalLayerProvider>,
) {
    let _batch = batch_gate.lock().unwrap_or_else(|e| e.into_inner());
    let renderer_startup_before = concat_export::preview_renderer_startup_ms();
    cell.state
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .renderer_was_warm = renderer_startup_before.is_some();
    if cell.cancel.load(Ordering::Acquire) {
        let mut state = cell.state.lock().unwrap_or_else(|e| e.into_inner());
        state.status = if state.stale { "stale" } else { "cancelled" }.to_owned();
        state.finished_at = Some(Instant::now());
        return;
    }
    let selected = Arc::new(selected);
    let next = Arc::new(AtomicUsize::new(0));
    let bytes = Arc::new(AtomicUsize::new({
        let state = cell.state.lock().unwrap_or_else(|e| e.into_inner());
        state
            .frames
            .iter()
            .filter_map(|frame| frame.png.as_ref())
            .map(|png| png.len())
            .sum()
    }));
    let budget_limited = Arc::new(AtomicBool::new(false));
    let workers = prepared.concurrency.min(selected.len()).max(1);
    let mut handles = Vec::with_capacity(workers);
    for _ in 0..workers {
        let cell = Arc::clone(&cell);
        let prepared_clips = Arc::clone(&prepared.clips);
        let settings = prepared.settings.clone();
        let monitor = monitor.clone();
        let selected = Arc::clone(&selected);
        let next = Arc::clone(&next);
        let bytes = Arc::clone(&bytes);
        let budget_limited = Arc::clone(&budget_limited);
        let cache = Arc::clone(&cache);
        let limiter = Arc::clone(&limiter);
        let cancel = Arc::clone(&cell.cancel);
        let path = prepared.path.clone();
        let revision = prepared.revision.clone();
        let asset_fingerprint = prepared.asset_fingerprint;
        let width = prepared.width;
        let height = prepared.height;
        let color_space = prepared.color_space;
        let times = prepared.times.clone();
        let frame_ids = prepared.frame_ids.clone();
        let renderer_startup_before = renderer_startup_before;
        let external_layer_provider = external_layer_provider.clone();
        handles.push(thread::spawn(move || loop {
            if cancel.load(Ordering::Acquire) { break; }
            let position = next.fetch_add(1, Ordering::AcqRel);
            if position >= selected.len() { break; }
            let index = selected[position];
            let Some(_permit) = limiter.acquire(&cancel) else { break };
            if cancel.load(Ordering::Acquire) { break; }
            let frame_started = Instant::now();
            let time = times[index];
            let key = CacheKey {
                path: path.clone(),
                revision: revision.clone(),
                asset_fingerprint,
                time_bits: time.to_bits(),
                width,
                height,
            };
            let cached = cache.lock().unwrap_or_else(|e| e.into_inner()).get(&key);
            let (png, frame_width, frame_height, from_cache) = if let Some((png, w, h)) = cached {
                (png, w, h, true)
            } else {
                {
                    let mut state = cell.state.lock().unwrap_or_else(|e| e.into_inner());
                    state.metrics.cache_misses += 1;
                }
                let render_started = Instant::now();
                let frame_spec = FrameSpec {
                    time, width, height, moving: false, proxy: false, color_space,
                };
                let rendered = if let Some(provider) = external_layer_provider.as_ref() {
                    monitor.frame_with_metrics_and_external_layers(
                        Arc::clone(&prepared_clips), &settings, frame_spec,
                        |sources| provider(sources),
                    )
                } else {
                    monitor.frame_with_metrics(Arc::clone(&prepared_clips), &settings, frame_spec)
                };
                let (pixels, frame_metrics) = match rendered {
                    Ok(value) => value,
                    Err(error) => {
                        record_failure(&cell, index, error, frame_started.elapsed().as_millis() as u64);
                        continue;
                    }
                };
                let encode_started = Instant::now();
                let picture = match super::picture_from_pixels(width, height, &pixels) {
                    Ok(picture) => picture,
                    Err(error) => {
                        record_failure(&cell, index, error.message, frame_started.elapsed().as_millis() as u64);
                        continue;
                    }
                };
                let encode_ms = encode_started.elapsed().as_millis() as u64;
                let png = Arc::new(picture.png);
                cache.lock().unwrap_or_else(|e| e.into_inner())
                    .insert(key, Arc::clone(&png), width, height);
                {
                    let mut state = cell.state.lock().unwrap_or_else(|e| e.into_inner());
                    state.metrics.plan_build_ms = state.metrics.plan_build_ms.saturating_add(frame_metrics.plan_ms);
                    state.metrics.media_decode_ms = state.metrics.media_decode_ms.saturating_add(frame_metrics.source_ms);
                    state.metrics.composite_ms = state.metrics.composite_ms.saturating_add(frame_metrics.composite_ms);
                    state.metrics.png_encode_ms = state.metrics.png_encode_ms.saturating_add(encode_ms);
                    state.metrics.frames_rendered = state.metrics.frames_rendered.saturating_add(1);
                    if frame_metrics.plan_cache_hit {
                        state.metrics.plan_cache_hits += 1;
                    } else {
                        state.metrics.plan_cache_misses += 1;
                    }
                    if renderer_startup_before.is_none() && state.metrics.renderer_startup_ms.is_none() {
                        state.metrics.renderer_startup_ms = concat_export::preview_renderer_startup_ms();
                    }
                }
                let _render_ms = render_started.elapsed().as_millis() as u64;
                (png, width, height, false)
            };
            if !reserve_bytes(&bytes, png.len()) {
                budget_limited.store(true, Ordering::Release);
                cell.cancel.store(true, Ordering::Release);
                let mut state = cell.state.lock().unwrap_or_else(|e| e.into_inner());
                state.budget_limited = true;
                state.frames[index] = FrameResult {
                    index, frame_id: frame_ids[index].clone(), time,
                    status: "failed".to_owned(), width: None, height: None,
                    png: None,
                    error: Some("response payload budget reached; retry this frame alone or reduce maxSide".to_owned()),
                    cached: from_cache,
                    elapsed_ms: Some(frame_started.elapsed().as_millis() as u64),
                };
                if state.metrics.first_frame_ms.is_none() {
                    state.metrics.first_frame_ms = Some(state.started_at.elapsed().as_millis() as u64);
                }
                continue;
            }
            {
                let mut state = cell.state.lock().unwrap_or_else(|e| e.into_inner());
                if from_cache { state.metrics.cache_hits += 1; }
                state.frames[index] = FrameResult {
                    index,
                    frame_id: frame_ids[index].clone(),
                    time,
                    status: "succeeded".to_owned(),
                    width: Some(frame_width),
                    height: Some(frame_height),
                    png: Some(png.clone()),
                    error: None,
                    cached: from_cache,
                    elapsed_ms: Some(frame_started.elapsed().as_millis() as u64),
                };
                let result_bytes = bytes.load(Ordering::Acquire);
                state.metrics.result_bytes_peak = state.metrics.result_bytes_peak.max(result_bytes);
                if state.metrics.first_frame_ms.is_none() {
                    state.metrics.first_frame_ms = Some(state.started_at.elapsed().as_millis() as u64);
                }
                state.metrics.active_workers_peak = state.metrics.active_workers_peak.max(_permit.active);
            }
        }));
    }
    for handle in handles {
        let _ = handle.join();
    }
    let mut state = cell.state.lock().unwrap_or_else(|e| e.into_inner());
    state.budget_limited |= budget_limited.load(Ordering::Acquire);
    if state.stale {
        state.status = "stale".to_owned();
    } else if state.budget_limited {
        state.status = "completed".to_owned();
    } else if cell.cancel.load(Ordering::Acquire) {
        state.status = "cancelled".to_owned();
    } else {
        state.status = "completed".to_owned();
    }
    state.finished_at = Some(Instant::now());
}

fn reserve_bytes(total: &AtomicUsize, amount: usize) -> bool {
    loop {
        let current = total.load(Ordering::Acquire);
        let Some(next) = current.checked_add(amount) else {
            return false;
        };
        if next > JOB_MAX_BYTES {
            return false;
        }
        if total
            .compare_exchange(current, next, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            return true;
        }
    }
}

fn record_failure(cell: &JobCell, index: usize, error: String, elapsed_ms: u64) {
    let mut state = cell.state.lock().unwrap_or_else(|e| e.into_inner());
    let frame_id = state.frame_ids[index].clone();
    let time = state.times[index];
    state.frames[index] = FrameResult {
        index,
        frame_id,
        time,
        status: "failed".to_owned(),
        width: None,
        height: None,
        png: None,
        error: Some(error),
        cached: false,
        elapsed_ms: Some(elapsed_ms),
    };
    if state.metrics.first_frame_ms.is_none() {
        state.metrics.first_frame_ms = Some(state.started_at.elapsed().as_millis() as u64);
    }
}

fn resume_indices(frames: &[FrameResult], mode: &str) -> Result<Vec<usize>, ApiError> {
    let selected: Vec<usize> = match mode {
        "failed" => frames
            .iter()
            .filter(|frame| frame.status == "failed")
            .map(|frame| frame.index)
            .collect(),
        "pending" => frames
            .iter()
            .filter(|frame| frame.status == "pending")
            .map(|frame| frame.index)
            .collect(),
        "all" => (0..frames.len()).collect(),
        _ => return Err(ApiError::invalid("mode must be failed, pending or all")),
    };
    if selected.is_empty() {
        return Err(ApiError::invalid(
            "There are no frames matching the requested resume mode",
        ));
    }
    Ok(selected)
}

fn project_revision(project: &concat_project::Project) -> Result<String, ApiError> {
    let value =
        serde_json::to_value(project).map_err(|error| ApiError::failed(error.to_string()))?;
    let mut hasher = DefaultHasher::new();
    value.to_string().hash(&mut hasher);
    Ok(format!("{:016x}", hasher.finish()))
}

fn asset_fingerprint(clips: &[ExportClip], external_revision: Option<&str>) -> u64 {
    let mut paths = BTreeSet::new();
    for clip in clips {
        if !clip.path.is_empty() {
            paths.insert(clip.path.clone());
        }
    }
    let mut hasher = DefaultHasher::new();
    external_revision.hash(&mut hasher);
    for path in paths {
        path.hash(&mut hasher);
        match fs::metadata(&path) {
            Ok(metadata) => {
                metadata.len().hash(&mut hasher);
                metadata
                    .modified()
                    .ok()
                    .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                    .map(|duration| duration.as_nanos() as u64)
                    .hash(&mut hasher);
            }
            Err(error) => error.kind().hash(&mut hasher),
        }
    }
    hasher.finish()
}

fn join_if_finished(cell: &JobCell) {
    let mut slot = cell.thread.lock().unwrap_or_else(|e| e.into_inner());
    if slot.as_ref().is_some_and(JoinHandle::is_finished) {
        if let Some(handle) = slot.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_cache_key_covers_revision_time_and_dimensions() {
        let base = CacheKey {
            path: "/project".into(),
            revision: "rev-a".into(),
            asset_fingerprint: 7,
            time_bits: 1.0f64.to_bits(),
            width: 640,
            height: 360,
        };
        let mut changed = base.clone();
        changed.revision = "rev-b".into();
        assert_ne!(base, changed);
        changed = base.clone();
        changed.time_bits = 2.0f64.to_bits();
        assert_ne!(base, changed);
        changed = base.clone();
        changed.width = 1280;
        assert_ne!(base, changed);
        changed = base.clone();
        changed.asset_fingerprint = 8;
        assert_ne!(base, changed);
        changed = base.clone();
        changed.path = "/another-project".into();
        assert_ne!(base, changed);
        changed = base.clone();
        changed.height = 720;
        assert_ne!(base, changed);
    }

    #[test]
    fn frame_cache_supersedes_old_project_revisions() {
        let mut cache = FrameCache::default();
        let old = CacheKey {
            path: "/project".into(),
            revision: "old".into(),
            asset_fingerprint: 1,
            time_bits: 0.0f64.to_bits(),
            width: 640,
            height: 360,
        };
        cache.insert(old.clone(), Arc::new("png".to_owned()), 640, 360);
        assert_eq!(cache.peak_bytes, 3);
        cache.supersede("/project", "new");
        assert!(cache.get(&old).is_none());
        assert_eq!(cache.bytes, 0);
        assert_eq!(cache.peak_bytes, 3);
    }

    #[test]
    fn frame_cache_expires_entries_and_evicts_the_least_recently_used_entry() {
        let mut cache = FrameCache::default();
        let expired = CacheKey {
            path: "/project".into(),
            revision: "rev".into(),
            asset_fingerprint: 1,
            time_bits: 0.0f64.to_bits(),
            width: 640,
            height: 360,
        };
        cache.insert(expired.clone(), Arc::new("png".to_owned()), 640, 360);
        cache.entries.get_mut(&expired).unwrap().used =
            Instant::now() - CACHE_TTL - Duration::from_secs(1);
        cache.prune();
        assert!(cache.entries.is_empty());
        assert_eq!(cache.bytes, 0);

        let mut cache = FrameCache::default();
        let mut oldest = None;
        for index in 0..CACHE_MAX_ENTRIES {
            let key = CacheKey {
                path: "/project".into(),
                revision: "rev".into(),
                asset_fingerprint: 1,
                time_bits: (index as f64).to_bits(),
                width: 640,
                height: 360,
            };
            if index == 0 {
                oldest = Some(key.clone());
            }
            cache.insert(key, Arc::new("p".to_owned()), 640, 360);
        }
        let oldest = oldest.unwrap();
        cache.entries.get_mut(&oldest).unwrap().used = Instant::now() - Duration::from_secs(10);
        let newest = CacheKey {
            path: "/project".into(),
            revision: "rev".into(),
            asset_fingerprint: 1,
            time_bits: 999.0f64.to_bits(),
            width: 640,
            height: 360,
        };
        cache.insert(newest, Arc::new("p".to_owned()), 640, 360);
        assert_eq!(cache.entries.len(), CACHE_MAX_ENTRIES);
        assert!(!cache.entries.contains_key(&oldest));
    }

    #[test]
    fn resume_selects_only_failed_or_pending_frames_and_rejects_empty_work() {
        let frame = |index: usize, status: &str| FrameResult {
            index,
            frame_id: format!("frame-{index}"),
            time: index as f64,
            status: status.to_owned(),
            width: None,
            height: None,
            png: None,
            error: None,
            cached: false,
            elapsed_ms: None,
        };
        let frames = vec![
            frame(0, "succeeded"),
            frame(1, "failed"),
            frame(2, "pending"),
            frame(3, "reused"),
        ];
        assert_eq!(resume_indices(&frames, "failed").unwrap(), vec![1]);
        assert_eq!(resume_indices(&frames, "pending").unwrap(), vec![2]);
        assert_eq!(resume_indices(&frames, "all").unwrap(), vec![0, 1, 2, 3]);
        assert!(resume_indices(&frames, "unknown").is_err());
        assert!(resume_indices(&[frame(0, "succeeded")], "failed").is_err());
    }

    #[test]
    fn project_revision_changes_when_render_settings_change() {
        let mut project = concat_project::Project::new();
        let original = project_revision(&project).unwrap();
        let width = project.active().video.width;
        project.active_mut().video.width = width.saturating_add(1);
        assert_ne!(original, project_revision(&project).unwrap());
    }

    #[test]
    fn cancelled_waiters_do_not_acquire_or_leak_worker_slots() {
        let limiter = Arc::new(WorkerLimiter {
            active: Mutex::new(0),
            changed: Condvar::new(),
            maximum: 1,
        });
        let holder_cancel = AtomicBool::new(false);
        let held = limiter
            .acquire(&holder_cancel)
            .expect("first worker permit");
        let waiter_cancel = Arc::new(AtomicBool::new(false));
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let waiter_limiter = Arc::clone(&limiter);
        let waiter_flag = Arc::clone(&waiter_cancel);
        let waiter = thread::spawn(move || {
            started_tx.send(()).unwrap();
            waiter_limiter.acquire(&waiter_flag).is_some()
        });
        started_rx.recv().unwrap();
        waiter_cancel.store(true, Ordering::Release);
        limiter.wake_all();
        assert!(!waiter.join().unwrap());
        assert_eq!(*limiter.active.lock().unwrap(), 1);
        drop(held);
        assert_eq!(*limiter.active.lock().unwrap(), 0);
    }

    #[test]
    fn worker_limiter_never_exceeds_its_configured_bound() {
        let limiter = Arc::new(WorkerLimiter {
            active: Mutex::new(0),
            changed: Condvar::new(),
            maximum: 2,
        });
        let cancel = Arc::new(AtomicBool::new(false));
        let mut handles = Vec::new();
        for _ in 0..6 {
            let limiter = Arc::clone(&limiter);
            let cancel = Arc::clone(&cancel);
            handles.push(thread::spawn(move || {
                let permit = limiter.acquire(&cancel).expect("permit");
                assert!(permit.active <= 2);
            }));
        }
        for handle in handles {
            handle.join().expect("worker");
        }
        assert_eq!(*limiter.active.lock().unwrap(), 0);
    }
}
