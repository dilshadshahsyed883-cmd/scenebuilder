// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer and Concat contributors

//! The engine's services, started once, and the bridge between their
//! threads and the window's.
//!
//! Slint's models and properties may only be touched on the event-loop
//! thread. Everything slow - probes, decodes, renders, downloads - runs on
//! its own thread through [`spawn`], and hands its result back with
//! `slint::invoke_from_event_loop`, where [`Shell::with`] reaches the window
//! and its state again. The state itself never leaves the event-loop thread,
//! which is why it can live in a plain `RefCell` with no lock.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use concat_host::export::Exporter;
pub use concat_host::media::{strip_window, window_span, window_start};
use concat_host::playback::{Playback, PlaybackEvents};
use concat_host::preview::Monitor;
use concat_host::{AppDirs, media};
use concat_speech::{Speech, Transcriber};

use crate::gpu::Gpu;
use crate::studio::{Models, Studio};
use crate::ui::App;

/// The engine's long-lived services.
pub struct Host {
    /// Where recents, preferences and models live on this machine.
    pub dirs: AppDirs,
    /// The audio engine and the clock.
    pub playback: Arc<Playback>,
    /// The monitor's reader pool.
    pub monitor: Monitor,
    /// The one-export-at-a-time slot.
    pub exporter: Exporter,
    /// whisper.cpp, and its model downloads.
    pub transcriber: Arc<Transcriber>,
    /// Kokoro, and its model downloads.
    pub speech: Arc<Speech>,
    /// Titles painted to pictures, and the cache of them.
    pub titles: Arc<concat_host::Titles>,
    /// Revision-pinned Live MCP preview jobs.
    pub preview_jobs: concat_api::PreviewJobs,
    /// The cutout models, and the masks they find for the project's media.
    pub cutouts: Arc<concat_host::Cutouts>,
    /// The stabilization analysis, and the camera movement it measures.
    pub stabilizers: Arc<concat_host::Stabilizers>,
    /// The brush model, and the regions it reads under smart strokes.
    pub brushes: Arc<concat_host::Brushes>,
    /// The restoration model, and the enhanced copies it writes.
    pub enhancers: Arc<concat_host::Enhancers>,
    pub reversers: Arc<concat_host::Reversers>,
    /// The Concat API on a socket, while the Automation page has it on. Its
    /// own sessions, apart from the window's: a caller edits projects of
    /// its own, never the one on screen, which `open_projects` keeps it
    /// from opening; the export slot is shared, so one export at a time
    /// holds across the two.
    pub server: Option<concat_server::Server>,
    pub chatgpt_tunnel: crate::chatgpt_tunnel::Tunnel,
    /// Which project folders are open, here or over the socket.
    pub open_projects: concat_api::OpenProjects,
}

impl Host {
    /// Starts every service. The audio device may not be there yet; playback
    /// keeps trying on its own thread and says so through a toast. `gpu` is
    /// the window's device; with it the monitor composites where the window
    /// draws.
    pub fn start(gpu: Option<Gpu>) -> Result<Host, String> {
        let dirs = AppDirs::locate()?;
        let _ = std::fs::create_dir_all(&dirs.config);
        Ok(Host {
            titles: Arc::new(concat_host::Titles::new(&dirs)),
            preview_jobs: concat_api::PreviewJobs::default(),
            cutouts: Arc::new(concat_host::Cutouts::new(&dirs.data)),
            stabilizers: Arc::new(concat_host::Stabilizers::new()),
            brushes: Arc::new(concat_host::Brushes::new(&dirs.data)),
            enhancers: Arc::new(concat_host::Enhancers::new(&dirs.data)),
            reversers: Arc::new(concat_host::Reversers::new()),
            dirs,
            playback: Playback::start(Arc::new(Events))?,
            monitor: match gpu {
                Some(gpu) => Monitor::with_gpu(gpu.device, gpu.queue),
                None => Monitor::new(),
            },
            exporter: Exporter::new(),
            transcriber: Arc::new(Transcriber::new()),
            speech: Arc::new(Speech::new()),
            server: None,
            chatgpt_tunnel: crate::chatgpt_tunnel::Tunnel::default(),
            open_projects: concat_api::OpenProjects::default(),
        })
    }
}

/// Playback's way back to the window. The clock is polled by a timer while
/// playing, so only failures need to cross here.
struct Events;

impl PlaybackEvents for Events {
    fn position(&self, _seconds: f64) {}

    fn error(&self, message: String) {
        let _ = slint::invoke_from_event_loop(move || {
            Shell::with(|shell, app| {
                shell.studio.borrow_mut().notify(&message, true);
                shell.studio.borrow().publish(&app, &shell.models);
            });
        });
    }
}

/// Everything a handler needs: the window, the state and the models the
/// state publishes into. One per process, reachable from the event-loop
/// thread by [`Shell::with`].
pub struct Shell {
    /// The window, weakly: a callback that outlives it is a no-op.
    pub app: slint::Weak<App>,
    /// The window's state.
    pub studio: RefCell<Studio>,
    /// The live models, handed to Slint once and never replaced.
    pub models: Models,
}

thread_local! {
    static SHELL: RefCell<Option<Rc<Shell>>> = const { RefCell::new(None) };
}

impl Shell {
    /// Makes this the process's shell. Called once from `main`.
    pub fn install(shell: Rc<Shell>) {
        SHELL.with(|slot| *slot.borrow_mut() = Some(shell));
    }

    /// Runs `body` with the shell and a strong handle on the window, on the
    /// event-loop thread. Does nothing if the window is gone or the shell
    /// was never installed.
    pub fn with(body: impl FnOnce(&Shell, App)) {
        let shell = SHELL.with(|slot| slot.borrow().clone());
        if let Some(shell) = shell
            && let Some(app) = shell.app.upgrade()
        {
            body(&shell, app);
        }
    }
}

/// The workers every background job runs on: a few threads kept for the
/// life of the process, fed from one queue. A thread per job was a thread
/// per monitor frame, thirty a second during playback.
fn workers() -> &'static std::sync::mpsc::Sender<Box<dyn FnOnce() + Send>> {
    static WORKERS: std::sync::OnceLock<std::sync::mpsc::Sender<Box<dyn FnOnce() + Send>>> =
        std::sync::OnceLock::new();
    WORKERS.get_or_init(|| {
        let (sender, receiver) = std::sync::mpsc::channel::<Box<dyn FnOnce() + Send>>();
        let receiver = std::sync::Arc::new(std::sync::Mutex::new(receiver));
        // Three: the monitor's frame, its prefetch, and whatever thumbnail
        // or analysis is running, without any of them queuing behind the
        // others.
        for index in 0..3 {
            let receiver = std::sync::Arc::clone(&receiver);
            std::thread::Builder::new()
                .name(format!("concat-worker-{index}"))
                .spawn(move || {
                    loop {
                        let job = receiver
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .recv();
                        match job {
                            Ok(job) => job(),
                            Err(_) => return,
                        }
                    }
                })
                .expect("a worker thread");
        }
        sender
    })
}

/// Runs `work` on a worker with nothing to report: a prefetch, a warm-up.
pub fn spawn_detached(work: impl FnOnce() + Send + 'static) {
    let _ = workers().send(Box::new(work));
}

/// Runs `work` on a worker, then `then` on the event-loop thread with the
/// result, the state and the window - followed by a full publish, so a
/// completion never has to remember to redraw.
pub fn spawn<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
    then: impl FnOnce(&mut Studio, &App, &Models, T) + Send + 'static,
) {
    spawn_detached(move || deliver(None, work(), then));
}

/// The project the window is on, counted up at every open and close. A
/// worker's result made for an earlier project is told apart by it and
/// dropped in [`deliver`], in one place, rather than guarded against in
/// every closure: a probe, a caption run or a spoken line started in one
/// project must not land in the next (audit 2026-09-23, #3).
static PROJECT_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The project epoch now; see [`spawn_in_project`].
pub fn project_epoch() -> u64 {
    PROJECT_EPOCH.load(std::sync::atomic::Ordering::Acquire)
}

/// Starts the next project epoch: a project opened or closed.
pub fn next_project_epoch() {
    PROJECT_EPOCH.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
}

/// Whether a result made in `epoch` concerns a project no longer open.
fn stale(epoch: Option<u64>) -> bool {
    epoch.is_some_and(|epoch| epoch != project_epoch())
}

/// [`spawn`] for work that belongs to the open project: `then` runs only
/// while that project is still the open one, and is dropped otherwise.
/// Work that is not a project's - a poster for the launch screen, a model
/// download - goes through [`spawn`] and is always delivered.
pub fn spawn_in_project<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
    then: impl FnOnce(&mut Studio, &App, &Models, T) + Send + 'static,
) {
    let epoch = project_epoch();
    spawn_detached(move || deliver(Some(epoch), work(), then));
}

/// [`spawn_in_project`] for the monitor's frames. While playback runs a
/// frame arrives every few dozen milliseconds and changes nothing but the
/// picture, so only the picture is published then; the transport's own
/// tick publishes the lanes. Otherwise it is a full publish as usual, and
/// so is a frame that raised a toast - a failed one says so at once, not
/// when playback stops.
pub fn spawn_frame<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
    then: impl FnOnce(&mut Studio, &App, &Models, T) + Send + 'static,
) {
    use std::sync::atomic::{AtomicBool, Ordering};
    let epoch = project_epoch();
    spawn_detached(move || {
        let toasted = Arc::new(AtomicBool::new(false));
        let noted = Arc::clone(&toasted);
        deliver_then(
            Some(epoch),
            work(),
            move |studio, app, models, result| {
                let toast = studio.toast.token;
                then(studio, app, models, result);
                noted.store(studio.toast.token != toast, Ordering::Relaxed);
            },
            move |studio, app, models| {
                if studio.playing && !toasted.load(Ordering::Relaxed) {
                    studio.publish_frame(app);
                } else {
                    studio.publish(app, models);
                }
            },
        );
    });
}

/// Hands a worker's result to the event-loop thread: `then` with the state
/// and the window, and a full publish after it. A result made in a project
/// epoch that has passed is dropped here.
fn deliver<T: Send + 'static>(
    epoch: Option<u64>,
    result: T,
    then: impl FnOnce(&mut Studio, &App, &Models, T) + Send + 'static,
) {
    deliver_then(epoch, result, then, Studio::publish);
}

/// [`deliver`] with the publish after `then` chosen by the caller.
fn deliver_then<T: Send + 'static>(
    epoch: Option<u64>,
    result: T,
    then: impl FnOnce(&mut Studio, &App, &Models, T) + Send + 'static,
    publish: impl FnOnce(&Studio, &App, &Models) + Send + 'static,
) {
    let _ = slint::invoke_from_event_loop(move || {
        Shell::with(|shell, app| {
            if stale(epoch) {
                return;
            }
            {
                let mut studio = shell.studio.borrow_mut();
                then(&mut studio, &app, &shell.models, result);
            }
            publish(&shell.studio.borrow(), &app, &shell.models);
        });
    });
}

/// Like [`spawn`], on the engine's scheduler at the artwork priority:
/// `work` waits its turn behind the monitor's frames, the frames ahead of
/// the playhead and the filmstrips, and only a few artwork jobs ever run
/// together, whatever the size of the import (#52). See
/// `concat_host::scheduler`.
pub fn spawn_art<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
    then: impl FnOnce(&mut Studio, &App, &Models, T) + Send + 'static,
) {
    spawn_at(concat_media::Priority::Artwork, work, then);
}

/// Like [`spawn_art`], at the filmstrip priority: the lanes' pictures
/// come before the bin's, after the monitor's.
pub fn spawn_strip<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
    then: impl FnOnce(&mut Studio, &App, &Models, T) + Send + 'static,
) {
    spawn_at(concat_media::Priority::Filmstrip, work, then);
}

fn spawn_at<T: Send + 'static>(
    priority: concat_media::Priority,
    work: impl FnOnce() -> T + Send + 'static,
    then: impl FnOnce(&mut Studio, &App, &Models, T) + Send + 'static,
) {
    // Art is of the project open when it was asked for: a strip still
    // decoding when another project opens is dropped, not filed under it.
    let epoch = project_epoch();
    concat_host::scheduler().submit(priority, move || {
        deliver_then(Some(epoch), work(), then, schedule_art_publish)
    });
}

// Many media files can finish artwork in a burst. Install their results on
// the UI thread immediately, but publish the models once per short interval,
// not once per file. A timer yields to input and the window's paint events.
fn schedule_art_publish(_: &Studio, _: &App, _: &Models) {
    thread_local! {
        static PENDING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    if PENDING.with(|pending| pending.replace(true)) {
        return;
    }
    slint::Timer::single_shot(std::time::Duration::from_millis(80), || {
        PENDING.with(|pending| pending.set(false));
        Shell::with(|shell, app| {
            shell.studio.borrow().publish(&app, &shell.models);
        });
    });
}

/// Runs `body` on the event-loop thread from anywhere, with a full publish
/// after. For progress reports from a worker.
pub fn on_ui(body: impl FnOnce(&mut Studio, &App, &Models) + Send + 'static) {
    on_ui_gated(None, body);
}

/// [`on_ui`] for a report about the open project - a job's progress -
/// made in `epoch` (see [`project_epoch`]): dropped once that project has
/// closed, like a [`spawn_in_project`] result.
pub fn on_ui_in_project(
    epoch: u64,
    body: impl FnOnce(&mut Studio, &App, &Models) + Send + 'static,
) {
    on_ui_gated(Some(epoch), body);
}

/// Asks a native dialog on the event-loop thread with the studio
/// unborrowed, and hands its answer to `then` with the studio borrowed,
/// publishing after. For every file and folder dialog.
///
/// A dialog blocks, and on macOS it pumps Slint's timers while it is up;
/// the transport timer and the meters both `borrow_mut` the studio. A
/// dialog opened inside a handler, where the studio is already borrowed
/// for the handler's whole run, was a `BorrowMutError` the moment a timer
/// fired under it - Export › Browse while playing (audit 2026-10-09,
/// finding 6). Here `ask` runs on its own turn of the loop before anything
/// is borrowed, and nothing is published for an answer of `None`: a
/// cancelled dialog changed nothing.
static NATIVE_DIALOGS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
pub(crate) fn native_dialog_active() -> bool {
    NATIVE_DIALOGS.load(std::sync::atomic::Ordering::Acquire) != 0
}
struct NativeDialogGuard;
impl Drop for NativeDialogGuard {
    fn drop(&mut self) {
        NATIVE_DIALOGS.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

pub fn after_dialog<T: Send + 'static>(
    ask: impl FnOnce() -> Option<T> + Send + 'static,
    then: impl FnOnce(&mut Studio, &App, &Models, T) + Send + 'static,
) {
    let _ = slint::invoke_from_event_loop(move || {
        NATIVE_DIALOGS.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        let _dialog = NativeDialogGuard;
        let Some(answer) = ask() else {
            return;
        };
        Shell::with(|shell, app| {
            {
                let mut studio = shell.studio.borrow_mut();
                then(&mut studio, &app, &shell.models, answer);
            }
            shell.studio.borrow().publish(&app, &shell.models);
        });
    });
}

/// [`after_dialog`] for files, on every platform. The desktop's dialog is
/// asked on a turn of its own with the studio unborrowed. A phone's picker
/// is another screen, which answers later from whichever thread it likes,
/// so it is asked the same way and answered through [`on_ui`]. `then` is
/// not called for a picker dismissed with nothing chosen. `filter` names a
/// family and its extensions, for the desktop's dialog; a phone's offers
/// every kind of media on its own.
pub fn pick_files_then(
    title: String,
    filter: Option<(String, &'static [&'static str])>,
    then: impl FnOnce(&mut Studio, &App, &Models, Vec<std::path::PathBuf>) + Send + 'static,
) {
    pick_files_then_in(title, filter, None, then);
}

/// File picker with an optional desktop starting directory.
pub fn pick_files_then_in(
    title: String,
    filter: Option<(String, &'static [&'static str])>,
    directory: Option<std::path::PathBuf>,
    then: impl FnOnce(&mut Studio, &App, &Models, Vec<std::path::PathBuf>) + Send + 'static,
) {
    if cfg!(any(target_os = "android", target_os = "ios")) {
        let _ = slint::invoke_from_event_loop(move || {
            let filter = filter.as_ref().map(|(name, list)| (name.as_str(), *list));
            crate::platform::pick_files_async(&title, filter, move |paths| {
                if !paths.is_empty() {
                    on_ui(move |studio, app, models| then(studio, app, models, paths));
                }
            });
        });
    } else {
        after_dialog(
            move || {
                let filter = filter.as_ref().map(|(name, list)| (name.as_str(), *list));
                crate::platform::pick_files_in(&title, filter, directory.as_deref())
            },
            then,
        );
    }
}

fn on_ui_gated(epoch: Option<u64>, body: impl FnOnce(&mut Studio, &App, &Models) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || {
        Shell::with(|shell, app| {
            if stale(epoch) {
                return;
            }
            {
                let mut studio = shell.studio.borrow_mut();
                body(&mut studio, &app, &shell.models);
            }
            shell.studio.borrow().publish(&app, &shell.models);
        });
    });
}

/// Revocable session-only access levels. Enforced before any work and
/// again on the GUI thread immediately before execution.
pub(crate) const LIVE_REVOKED: u64 = 0;
pub(crate) const LIVE_READ: u64 = 1;
pub(crate) const LIVE_EDIT: u64 = 2;

/// The low two bits are access level, the remaining bits are generation.
/// A request queued under an earlier grant cannot regain authority even
/// when the user switches editing off and back on while it is waiting.
pub(crate) fn live_level(state: u64) -> u64 { state & 3 }

fn next_live_state(state: u64, level: u64) -> u64 {
    (state & !3).wrapping_add(4) | level
}

pub(crate) fn set_live_access(grant: &std::sync::atomic::AtomicU64, level: u64) {
    use std::sync::atomic::Ordering;
    let _ = grant.fetch_update(Ordering::AcqRel, Ordering::Acquire, |state| Some(next_live_state(state, level)));
}

pub(crate) fn downgrade_live_access(grant: &std::sync::atomic::AtomicU64) {
    use std::sync::atomic::Ordering;
    let _ = grant.fetch_update(Ordering::AcqRel, Ordering::Acquire, |state| {
        (live_level(state) == LIVE_EDIT).then(|| next_live_state(state, LIVE_READ))
    });
}

fn check_live_generation(initial: u64, current: u64) -> Result<(), concat_api::ApiError> {
    if initial == current {
        Ok(())
    } else {
        Err(concat_api::ApiError::new(concat_api::ErrorCode::Refused,
            "Live AI permission changed; re-read the timeline before retrying"))
    }
}

fn check_live_access(state: u64, request: &concat_api::Request) -> Result<(), concat_api::ApiError> {
    let level = live_level(state);
    use concat_api::{ApiError, ErrorCode, Request};
    let denied = |message| ApiError::new(ErrorCode::Refused, message);
    if level != LIVE_READ && level != LIVE_EDIT {
        return Err(denied("Live AI access was revoked"));
    }
    match request {
        Request::ProjectList | Request::ProjectRecentList | Request::ProjectOpen { .. } |
        Request::ProjectGet { .. } | Request::ProjectDocument { .. } | Request::LiveInspect { .. } |
        Request::HyperFramesMediaProbe { .. } | Request::HyperFramesMediaFilmstrip { .. } |
        Request::PreviewFrame { output: None, .. } | Request::PreviewFramesStart { .. } |
        Request::PreviewFramesStatus { .. } | Request::PreviewFramesCancel { .. } |
        Request::PreviewFramesResume { .. } => Ok(()),
        Request::ProjectDelete { .. } | Request::ProjectRemoveFromRecent { .. } |
        Request::ProjectSave { name: None, .. } | Request::ProjectSetVideo { .. } |
        Request::EditApply { .. } | Request::LiveBulk { .. } | Request::EditUndo { .. } | Request::EditRedo { .. } |
        Request::MediaImport { .. } | Request::HyperFramesImport { .. }
        | Request::HyperFramesAddSource { .. } if level == LIVE_EDIT => Ok(()),
        _ if level == LIVE_READ => Err(denied("Read-only AI access: enable Allow AI editing in Automation to make changes")),
        _ => Err(denied("This operation is outside live AI access; use the Concat GUI")),
    }
}

/// Only reviewed ordinary editing commands reach the live session.
/// Host-generated file snapshots and preconfirmed/internal commands are
/// refused, even inside a batch. New variants fail closed.
fn check_live_command(command: &concat_project::Command, depth: usize) -> Result<(), concat_api::ApiError> {
    use concat_project::Command as C;
    use concat_api::{ApiError, ErrorCode};
    let denied = || ApiError::new(ErrorCode::Refused, "This command requires the Concat GUI; use media_import for new media");
    if depth > 16 { return Err(denied()); }
    match command {
        C::Batch { commands } if commands.len() <= 256 => {
            for command in commands { check_live_command(command, depth + 1)?; }
            Ok(())
        }
        // Permit only the advertised independent audio operation in an explicit
        // compound scope; the studio adds its authoritative track locks.
        C::EditCompoundChildren { command, locked_tracks, .. }
            if locked_tracks.is_empty() && matches!(command.as_ref(), C::ExtractAudio { .. }) => {
            check_live_command(command, depth + 1)
        }
        C::RemoveMedia { .. } | C::SetMediaPlaceholder { .. } |
        C::AddClip { .. } | C::AddClipAtFirstFree { .. } | C::AddClipsInSequence { .. } |
        C::AddTextClip { .. } | C::AddShapeClip { .. } | C::AddLayerClip { .. } |
        C::SetClipSpeedCurve { .. } | C::SetClipKey { .. } | C::ClearClipKey { .. } |
        C::ClearClipKeys { .. } | C::SetEffectKey { .. } | C::ClearEffectKey { .. } |
        C::ClearEffectKeys { .. } | C::SetClipCutout { .. } | C::SetClipStabilize { .. } |
        C::AddCutoutStroke { .. } | C::ReplaceMediaInSlot { .. } |
        C::CloseTrackGaps { .. } | C::CloseAllTrackGaps { .. } | C::SetClipGroup { .. } |
        C::ClearCanvasPresets { .. } | C::SetTimelineMagnetic { .. } |
        C::MoveClips { .. } | C::TrimClip { .. } | C::SplitClips { .. } |
        C::SetClipEnhanced { .. } | C::MergeClips { .. } | C::RemoveClips { .. } |
        C::UpdateClip { .. } | C::SetClipSpeed { .. } | C::SetClipTransform { .. } |
        C::FrameClip { .. } | C::DetachAudio { .. } | C::ExtractAudio { .. } | C::ReattachAudio { .. } |
        C::ApplySpeechDucking { .. } if depth == 0 => Ok(()),
        C::ApplyMusicDucking { .. } | C::ClearMusicDucking { .. } |
        C::AddTrack { .. } | C::RemoveTrack { .. } | C::RemoveEmptyTrack { .. } | C::SetTrackFlag { .. } |
        C::AddTimeline | C::RemoveTimeline { .. } | C::SetTimelineVideo { .. } |
        C::SetTimelineBackground { .. } | C::RenameTimeline { .. } |
        C::SelectTimeline { .. } | C::MoveTimeline { .. } | C::SetMediaColorRange { .. } => Ok(()),
        _ => Err(denied()),
    }
}

fn validate_hyperframes_render_path(
    project_path: &str,
    file: &str,
    job_id: &str,
) -> Result<std::path::PathBuf, concat_api::ApiError> {
    use concat_api::{ApiError, ErrorCode};
    if job_id.is_empty() || job_id.len() > 128
        || !job_id.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    {
        return Err(ApiError::invalid("Invalid HyperFrames render job ID"));
    }
    let project_root = std::path::Path::new(project_path).canonicalize()
        .map_err(|error| ApiError::failed(format!("Could not resolve the open project: {error}")))?;
    let workspace = project_root.join("HyperFrames");
    let workspace_meta = std::fs::symlink_metadata(&workspace)
        .map_err(|_| ApiError::new(ErrorCode::Refused, "HyperFrames workspace is unavailable"))?;
    if workspace_meta.file_type().is_symlink() || !workspace_meta.is_dir() {
        return Err(ApiError::new(ErrorCode::Refused, "HyperFrames workspace must be a regular project folder"));
    }
    let workspace = std::fs::canonicalize(&workspace)
        .map_err(|error| ApiError::failed(format!("Could not resolve HyperFrames workspace: {error}")))?;
    if !workspace.starts_with(&project_root) {
        return Err(ApiError::new(ErrorCode::Refused, "HyperFrames workspace resolves outside the open project"));
    }
    let renders = workspace.join("renders");
    let renders_meta = std::fs::symlink_metadata(&renders)
        .map_err(|_| ApiError::new(ErrorCode::Refused, "HyperFrames render folder is unavailable"))?;
    if renders_meta.file_type().is_symlink() || !renders_meta.is_dir() {
        return Err(ApiError::new(ErrorCode::Refused, "HyperFrames render folder must be a regular directory"));
    }
    let renders = std::fs::canonicalize(&renders)
        .map_err(|error| ApiError::failed(format!("Could not resolve HyperFrames render folder: {error}")))?;
    if !renders.starts_with(&workspace) {
        return Err(ApiError::new(ErrorCode::Refused, "HyperFrames render folder resolves outside its workspace"));
    }
    let requested = std::path::Path::new(file);
    if !local_media_path(requested) {
        return Err(ApiError::new(ErrorCode::Refused, "HyperFrames inspection requires an absolute local render path"));
    }
    let requested_meta = std::fs::symlink_metadata(requested)
        .map_err(|_| ApiError::new(ErrorCode::Refused, "HyperFrames render file is unavailable"))?;
    if requested_meta.file_type().is_symlink() || !requested_meta.is_file() {
        return Err(ApiError::new(ErrorCode::Refused, "HyperFrames render must be a regular file, not a link"));
    }
    let canonical = requested.canonicalize()
        .map_err(|error| ApiError::failed(format!("Could not resolve HyperFrames render: {error}")))?;
    if !canonical.starts_with(&renders) {
        return Err(ApiError::new(ErrorCode::Refused, "Only a render inside this project's HyperFrames/renders folder can be inspected"));
    }
    let extension = canonical.extension().and_then(|value| value.to_str())
        .map(str::to_ascii_lowercase)
        .ok_or_else(|| ApiError::invalid("HyperFrames render must be MP4 or MOV"))?;
    if !matches!(extension.as_str(), "mp4" | "mov") {
        return Err(ApiError::new(ErrorCode::Refused, "Only MP4 or MOV HyperFrames renders can be inspected"));
    }
    let expected_name = format!("scene-builder-{job_id}.{extension}");
    if canonical.file_name().and_then(|value| value.to_str()) != Some(expected_name.as_str()) {
        return Err(ApiError::new(ErrorCode::Refused, "Render filename does not belong to the supplied HyperFrames job"));
    }
    let size = std::fs::metadata(&canonical).map_err(|error| ApiError::failed(error.to_string()))?.len();
    if size == 0 || size > 4_u64 * 1024 * 1024 * 1024 {
        return Err(ApiError::new(ErrorCode::Refused, "HyperFrames render is empty or exceeds the 4 GiB Live access limit"));
    }
    Ok(canonical)
}

fn validate_hyperframes_workspace(
    project_path: &str,
    workspace_path: &str,
) -> Result<std::path::PathBuf, concat_api::ApiError> {
    use concat_api::{ApiError, ErrorCode};
    let project_root = std::path::Path::new(project_path).canonicalize()
        .map_err(|error| ApiError::failed(format!("Could not resolve the open project: {error}")))?;
    let requested = std::path::Path::new(workspace_path);
    if !local_media_path(requested) {
        return Err(ApiError::new(ErrorCode::Refused, "HyperFrames source requires an absolute project-local workspace path"));
    }
    let requested_meta = std::fs::symlink_metadata(requested)
        .map_err(|_| ApiError::new(ErrorCode::Refused, "HyperFrames workspace is unavailable"))?;
    if requested_meta.file_type().is_symlink() || !requested_meta.is_dir() {
        return Err(ApiError::new(ErrorCode::Refused, "HyperFrames workspace must be a regular directory"));
    }
    let canonical = requested.canonicalize()
        .map_err(|error| ApiError::failed(format!("Could not resolve HyperFrames workspace: {error}")))?;
    let expected = project_root.join("HyperFrames").canonicalize()
        .map_err(|_| ApiError::new(ErrorCode::Refused, "Project HyperFrames workspace is unavailable"))?;
    if canonical != expected || !canonical.starts_with(&project_root) {
        return Err(ApiError::new(ErrorCode::Refused, "HyperFrames source must reference this project's HyperFrames workspace"));
    }
    let index = canonical.join("index.html");
    let index_meta = std::fs::symlink_metadata(&index)
        .map_err(|_| ApiError::new(ErrorCode::Refused, "HyperFrames index.html is unavailable"))?;
    if index_meta.file_type().is_symlink() || !index_meta.is_file() {
        return Err(ApiError::new(ErrorCode::Refused, "HyperFrames index.html must be a regular file"));
    }
    let index_canonical = index.canonicalize()
        .map_err(|error| ApiError::failed(format!("Could not resolve HyperFrames index.html: {error}")))?;
    if !index_canonical.starts_with(&canonical) {
        return Err(ApiError::new(ErrorCode::Refused, "HyperFrames index.html resolves outside its workspace"));
    }
    Ok(canonical)
}

fn local_media_path(path: &std::path::Path) -> bool {
    if !path.is_absolute() { return false; }
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        if !matches!(path.components().next(),
            Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))) {
            return false;
        }
    }
    !path.components().any(|component| matches!(component, std::path::Component::ParentDir))
}

/// A project-local media copy remains provisional until the GUI confirms
/// the corresponding AddMedia edit. Dropping the queued request rolls it back.
#[derive(Default)]
struct PendingLiveMediaImport {
    path: Option<std::path::PathBuf>,
}
impl PendingLiveMediaImport {
    fn keep(&mut self) {
        self.path = None;
    }
}
impl Drop for PendingLiveMediaImport {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Bridge live API requests to the GUI's single owner of the edit.
/// The epoch and revocable grant are checked again on the event loop.
/// A timed-out queued call is cancelled before it can mutate the project.
pub(crate) fn live_request(
    request: concat_api::Request,
    grant: std::sync::Arc<std::sync::atomic::AtomicU64>,
) -> Result<concat_api::Reply, concat_api::ApiError> {
    use concat_api::{ApiError, ErrorCode, Request};
    use std::sync::atomic::{AtomicU8, Ordering};
    use std::sync::mpsc::{self, RecvTimeoutError};
    let initial_grant = grant.load(Ordering::Acquire);
    check_live_access(initial_grant, &request)?;
    if let Request::EditApply { command, .. } = &request {
        check_live_command(command, 0)?;
    }
    let epoch = project_epoch();
    let mut prepared_speech = None;
    let mut prepared_hyperframes = None;
    let mut pending_media_import = PendingLiveMediaImport::default();
    // Probing and copying can take seconds; both belong on this API worker,
    // not the GUI thread. The eventual add is still a normal GUI edit command.
    let request = match request {
        Request::HyperFramesMediaProbe { path, file, job_id } => {
            live_request(Request::ProjectOpen { path: path.clone() }, grant.clone())?;
            check_live_generation(initial_grant, grant.load(Ordering::Acquire))?;
            let canonical = validate_hyperframes_render_path(&path, &file, &job_id)?;
            let file_text = canonical.to_str().ok_or_else(|| ApiError::invalid("HyperFrames render path is not valid Unicode"))?;
            let summary = concat_host::media::probe(file_text).map_err(ApiError::failed)?;
            if summary.kind != concat_project::model::MediaKind::Video {
                return Err(ApiError::new(ErrorCode::Refused, "Session-owned HyperFrames output is not a video"));
            }
            check_live_generation(initial_grant, grant.load(Ordering::Acquire))?;
            return Ok(concat_api::Reply::Media(summary));
        }
        Request::HyperFramesMediaFilmstrip { path, file, job_id, count, height } => {
            live_request(Request::ProjectOpen { path: path.clone() }, grant.clone())?;
            check_live_generation(initial_grant, grant.load(Ordering::Acquire))?;
            if !(2..=12).contains(&count) || !(64..=240).contains(&height) {
                return Err(ApiError::invalid("Filmstrip count must be 2–12 and height 64–240"));
            }
            let canonical = validate_hyperframes_render_path(&path, &file, &job_id)?;
            let file_text = canonical.to_str().ok_or_else(|| ApiError::invalid("HyperFrames render path is not valid Unicode"))?;
            let summary = concat_host::media::probe(file_text).map_err(ApiError::failed)?;
            if summary.kind != concat_project::model::MediaKind::Video {
                return Err(ApiError::new(ErrorCode::Refused, "Session-owned HyperFrames output is not a video"));
            }
            let frame = concat_host::media::filmstrip(file_text, count, height).map_err(ApiError::failed)?;
            let picture = concat_api::picture_from_pixels(frame.width(), frame.height(), frame.pixels())?;
            check_live_generation(initial_grant, grant.load(Ordering::Acquire))?;
            return Ok(concat_api::Reply::Picture(picture));
        }
        Request::EditApply { path, command } if matches!(command.as_ref(), concat_project::Command::ApplySpeechDucking { .. }) => {
            let snapshot = match live_request(Request::ProjectGet { path: path.clone() }, grant.clone())? {
                concat_api::Reply::View(view) => view.project.clone(),
                _ => return Err(ApiError::failed("Live project snapshot unavailable")),
            };
            check_live_generation(initial_grant, grant.load(Ordering::Acquire))?;
            if epoch != project_epoch() {
                return Err(ApiError::new(ErrorCode::Refused, "Active project changed during narration analysis"));
            }
            prepared_speech = Some(concat_host::session::PreparedSpeechDucking::prepare(path.clone(), snapshot, (*command).clone()).map_err(ApiError::failed)?);
            Request::EditApply { path, command }
        }
        Request::HyperFramesAddSource { path, workspace, expected_revision, start, duration, source_start, speed } => {
            live_request(Request::ProjectOpen { path: path.clone() }, grant.clone())?;
            check_live_generation(initial_grant, grant.load(Ordering::Acquire))?;
            if expected_revision.trim().is_empty() || expected_revision.len() > 128 {
                return Err(ApiError::invalid("HyperFrames source insertion requires a valid expectedRevision"));
            }
            if !start.is_finite() || start < 0.0 || !duration.is_finite() || duration < 0.25
                || !source_start.is_finite() || source_start < 0.0
                || !speed.is_finite() || !(0.05..=16.0).contains(&speed)
            {
                return Err(ApiError::invalid("Invalid HyperFrames source timing or speed"));
            }
            let canonical_workspace = validate_hyperframes_workspace(&path, &workspace)?;
            prepared_hyperframes = Some(concat_project::Command::AddHyperFramesClip {
                workspace: canonical_workspace.to_string_lossy().into_owned(),
                start,
                duration,
                source_start,
                speed,
            });
            Request::HyperFramesAddSource {
                path,
                workspace: canonical_workspace.to_string_lossy().into_owned(),
                expected_revision,
                start,
                duration,
                source_start,
                speed,
            }
        }
        Request::HyperFramesImport { path, file, expected_revision, job_id } => {
            live_request(Request::ProjectOpen { path: path.clone() }, grant.clone())?;
            check_live_generation(initial_grant, grant.load(Ordering::Acquire))?;
            if expected_revision.trim().is_empty() || expected_revision.len() > 128 {
                return Err(ApiError::invalid("HyperFrames import requires a valid expectedRevision"));
            }
            if job_id.is_empty() || job_id.len() > 128
                || !job_id.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            {
                return Err(ApiError::invalid("Invalid HyperFrames render job ID"));
            }
            let canonical = validate_hyperframes_render_path(&path, &file, &job_id)?;
            let canonical_text = canonical.to_str()
                .ok_or_else(|| ApiError::invalid("HyperFrames render path is not valid Unicode"))?;
            let summary = concat_host::media::probe(canonical_text).map_err(ApiError::failed)?;
            if summary.kind != concat_project::model::MediaKind::Video {
                return Err(ApiError::new(ErrorCode::Refused, "HyperFrames job output is not a video render"));
            }
            let item = summary.to_new_media();
            let digest = concat_host::media::sha256_file(&canonical).map_err(ApiError::failed)?;
            let snapshot = live_request(Request::ProjectGet { path: path.clone() }, grant.clone())?;
            check_live_generation(initial_grant, grant.load(Ordering::Acquire))?;
            let view = match &snapshot {
                concat_api::Reply::View(view) => view.as_ref(),
                _ => return Err(ApiError::failed("Could not inspect the project before HyperFrames import")),
            };
            let project_value = serde_json::to_value(&view.project)
                .map_err(|error| ApiError::failed(format!("Could not inspect existing HyperFrames media: {error}")))?;
            let current_revision = concat_mcp::production::revision(&project_value);
            if current_revision != expected_revision {
                return Err(ApiError::new(
                    ErrorCode::Refused,
                    format!("The Scene Builder project changed before HyperFrames import. Expected revision {expected_revision}, current revision {current_revision}. Read the project again before retrying."),
                ));
            }
            if let Some(existing) = view.project.media.iter().find(|existing| {
                std::path::Path::new(&existing.path).canonicalize().ok().as_deref() == Some(canonical.as_path())
            }) {
                if existing.path != canonical_text {
                    return Err(ApiError::new(
                        ErrorCode::Refused,
                        "This HyperFrames render is already referenced through a different media path; refusing a duplicate import.",
                    ));
                }
                if existing.kind != concat_project::model::MediaKind::Video {
                    return Err(ApiError::new(
                        ErrorCode::Refused,
                        "The existing media item for this HyperFrames render is not a video.",
                    ));
                }
                if let Some(existing_provenance) = existing.provenance.as_ref() {
                    if !existing_provenance.recorded.content_sha256.eq_ignore_ascii_case(&digest) {
                        return Err(ApiError::new(
                            ErrorCode::Refused,
                            "The file at this HyperFrames render path no longer matches the media item's recorded SHA-256; refusing to reuse it.",
                        ));
                    }
                }
            }
            let provenance = concat_host::media::make_provenance(&canonical, &digest, None).map_err(ApiError::failed)?;
            prepared_hyperframes = Some(concat_project::Command::AddMediaWithProvenance { item, provenance });
            Request::HyperFramesImport {
                path,
                file: canonical.to_string_lossy().into_owned(),
                expected_revision,
                job_id,
            }
        }
        Request::MediaImport { path, file, copy_to_project, provenance } => {
            // Verify project before any file I/O; check epoch again at commit.
            live_request(Request::ProjectOpen { path: path.clone() }, grant.clone())?;
            check_live_generation(initial_grant, grant.load(Ordering::Acquire))?;
            let requested = std::path::Path::new(&file);
            if !local_media_path(requested) {
                return Err(ApiError::new(ErrorCode::Refused, "Import requires an absolute local media file"));
            }
            let canonical = requested.canonicalize().map_err(|_| ApiError::failed("Media file is unavailable"))?;
            if !local_media_path(&canonical) || !canonical.is_file() {
                return Err(ApiError::new(ErrorCode::Refused, "Import requires a regular local media file"));
            }
            let source_size = std::fs::metadata(&canonical).map_err(|e| ApiError::failed(e.to_string()))?.len();
            if source_size > 256 * 1024 * 1024 {
                return Err(ApiError::new(ErrorCode::Refused, "Live MCP screenshot/image import is limited to 256 MiB; use Headless MCP for larger media."));
            }
            let file = canonical.to_str().ok_or_else(|| ApiError::invalid("Media path is not valid Unicode"))?;
            let source = concat_host::media::probe(file).map_err(ApiError::failed)?;
            let display_name = source.to_new_media().name;
            if source.kind != concat_project::model::MediaKind::Image {
                return Err(ApiError::new(ErrorCode::Refused, "Live MCP media import supports still images and screenshots only; use the GUI or Headless MCP for video/audio imports."));
            }
            let project_root = std::path::Path::new(&path).canonicalize().map_err(|e| ApiError::failed(e.to_string()))?;
            let (import_path, created, digest) = if copy_to_project {
                let copied = concat_host::media::copy_to_project(&project_root, file).map_err(ApiError::failed)?;
                (copied.path, copied.created_file, copied.sha256)
            } else {
                let digest = concat_host::media::sha256_file(&canonical).map_err(ApiError::failed)?;
                (canonical.clone(), false, digest)
            };
            if created {
                pending_media_import.path = Some(import_path.clone());
            }
            let provenance = concat_host::media::make_provenance(&canonical, &digest, provenance)
                .map_err(ApiError::failed)?;
            let import_size = std::fs::metadata(&import_path)
                .map_err(|e| ApiError::failed(e.to_string()))?.len();
            if import_size > 256 * 1024 * 1024 {
                return Err(ApiError::new(ErrorCode::Refused, "Live MCP screenshot/image import is limited to 256 MiB; use Headless MCP for larger media."));
            }
            let import_text = import_path.to_str()
                .ok_or_else(|| ApiError::invalid("Media path is not valid Unicode"))?;
            let summary = if copy_to_project {
                concat_host::media::probe(import_text).map_err(ApiError::failed)?
            } else {
                source
            };
            let mut item = summary.to_new_media();
            item.name = display_name;
            Request::EditApply {
                path,
                command: Box::new(concat_project::Command::AddMediaWithProvenance { item, provenance }),
            }
        }
        other => other,
    };
    let state = std::sync::Arc::new(AtomicU8::new(0));
    let queued = state.clone();
    let (send, receive) = mpsc::sync_channel(1);
    let mut pending_media_import = pending_media_import;
    slint::invoke_from_event_loop(move || {
        if queued.compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire).is_err() {
            return;
        }
        Shell::with(|shell, app| {
            let current_grant = grant.load(Ordering::Acquire);
            let access = check_live_generation(initial_grant, current_grant)
                .and_then(|()| check_live_access(current_grant, &request));
            let result = if let Err(error) = access {
                Err(error)
            } else if epoch != project_epoch() {
                Err(ApiError::new(ErrorCode::Refused, "Active project changed; read project_list again"))
            } else if let Ok(mut studio) = shell.studio.try_borrow_mut() {
                let inspection = matches!(&request, Request::LiveInspect { .. } | Request::PreviewFrame { .. } |
                    Request::PreviewFramesStart { .. } | Request::PreviewFramesStatus { .. } |
                    Request::PreviewFramesCancel { .. } | Request::PreviewFramesResume { .. });
                let result = if prepared_speech.is_some() || prepared_hyperframes.is_some() {
                    studio.live_request_prepared(request, prepared_speech, prepared_hyperframes)
                } else { studio.live_request(request) };
                if result.is_ok() && !inspection {
                    studio.refresh_art();
                }
                drop(studio);
                if result.is_ok() && !inspection {
                    shell.studio.borrow().publish(&app, &shell.models);
                }
                result
            } else {
                Err(ApiError::new(ErrorCode::Busy, "GUI is busy; finish the current operation"))
            };
            if result.is_ok() {
                pending_media_import.keep();
            }
            let _ = send.send(result);
        });
    }).map_err(|_| ApiError::failed("Concat GUI event loop is unavailable"))?;
    match receive.recv_timeout(std::time::Duration::from_secs(5)) {
        Ok(result) => result,
        Err(RecvTimeoutError::Timeout) => {
            // Cancel only before the GUI starts. If it started already,
            // wait for its actual result rather than misreporting a commit.
            if state.compare_exchange(0, 2, Ordering::AcqRel, Ordering::Acquire).is_ok() {
                Err(ApiError::new(ErrorCode::Busy, "GUI did not accept the live request"))
            } else {
                receive.recv().map_err(|_| ApiError::failed("GUI closed during live request"))?
            }
        }
        Err(RecvTimeoutError::Disconnected) => Err(ApiError::failed("Concat GUI is unavailable")),
    }
}

/// A decoded frame as a Slint image.
pub fn image_of(frame: &concat_core::frame::Frame) -> slint::Image {
    let buffer = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
        frame.pixels(),
        frame.width(),
        frame.height(),
    );
    slint::Image::from_rgba8(buffer)
}

/// The JPEG at `path`, if it can be read, as a Slint image.
pub fn image_at(path: &std::path::Path) -> Option<slint::Image> {
    slint::Image::load_from_path(path).ok()
}

/// Decode cached JPEGs on the artwork worker, never on the window thread.
/// Only the packed RGBA frame crosses threads; Slint images stay on the UI.
fn cached_frame(path: &std::path::Path) -> Option<concat_core::frame::Frame> {
    let image = image::open(path).ok()?.into_rgba8();
    let (width, height) = image.dimensions();
    concat_core::frame::Frame::from_rgba(width, height, image.into_raw())
}

struct CachedMediaArt {
    thumbnail: Option<concat_core::frame::Frame>,
    strip: Option<(concat_core::frame::Frame, u32)>,
}

fn cached_strip(
    dir: &std::path::Path,
    prefix: &str,
) -> Option<(concat_core::frame::Frame, u32)> {
    std::fs::read_dir(dir).ok()?.filter_map(Result::ok).find_map(|entry| {
        let name = entry.file_name();
        let rest = name.to_str()?.strip_prefix(prefix)?.strip_suffix(".jpg")?;
        let mut parts = rest.split('.');
        let frames: u32 = parts.next()?.parse().ok()?;
        let frame_width: u32 = parts.next()?.parse().ok()?;
        let height: u32 = parts.next()?.parse().ok()?;
        if parts.next().is_some() || frames == 0 || frame_width == 0 || height == 0 {
            return None;
        }
        let frame = cached_frame(&entry.path())?;
        if frame.width() != frames.checked_mul(frame_width)? || frame.height() != height {
            return None;
        }
        Some((frame, frames))
    })
}

/// Cache keys retain the source size and modification time, so replacement
/// media cannot accidentally reuse an older picture.
fn cached_media_art(project: &str, id: &str, path: &str) -> CachedMediaArt {
    let dir = art_cache_dir(project);
    let stem = art_cache_stem(id, path);
    CachedMediaArt {
        thumbnail: cached_frame(&dir.join(format!("{stem}.thumb.jpg"))),
        strip: cached_strip(&dir, &format!("{stem}.strip.")),
    }
}

fn art_cache_dir(project: &str) -> std::path::PathBuf {
    std::path::Path::new(project).join("cache").join("art")
}

fn art_cache_stem(id: &str, path: &str) -> String {
    format!("{}-{}", clean_cache_part(id), source_stamp(path))
}

fn clean_cache_part(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn source_stamp(path: &str) -> String {
    let Ok(meta) = std::fs::metadata(path) else {
        return "missing".to_owned();
    };
    let len = meta.len();
    let modified = meta
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    format!("{len:x}-{modified:x}")
}

fn save_media_art_cache(
    project: &str,
    id: &str,
    path: &str,
    thumbnail: Option<&concat_core::frame::Frame>,
    strip: Option<(&concat_core::frame::Frame, u32)>,
) {
    let dir = art_cache_dir(project);
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }

    let stem = art_cache_stem(id, path);

    if let Some(frame) = thumbnail {
        let _ = save_frame_jpeg(&dir.join(format!("{stem}.thumb.jpg")), frame, 82);
    }

    if let Some((frame, frames)) = strip {
        let frames = frames.max(1);
        let frame_width = frame.width() / frames;
        let name = format!("{stem}.strip.{frames}.{frame_width}.{}.jpg", frame.height());
        let _ = save_frame_jpeg(&dir.join(name), frame, 78);
    }
}

fn save_frame_jpeg(
    path: &std::path::Path,
    frame: &concat_core::frame::Frame,
    quality: u8,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut rgb = Vec::with_capacity(frame.width() as usize * frame.height() as usize * 3);
    for pixel in frame.pixels().chunks_exact(4) {
        rgb.extend_from_slice(&pixel[..3]);
    }

    let file = std::fs::File::create(path)?;
    let mut writer = std::io::BufWriter::new(file);
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut writer, quality);
    encoder.encode(
        &rgb,
        frame.width(),
        frame.height(),
        image::ColorType::Rgb8.into(),
    )?;
    Ok(())
}

/// A filmstrip of one stretch of a media item, restored from the cache.
///
/// The stretches are cells on a grid over the footage: at `level` k a cell
/// spans 1/2^k of it, and cell `j` starts at j/2^(k+1), so cells overlap by
/// half and any cut no longer than half a cell fits wholly in one. See
/// [`strip_window`].
fn cached_window_art(
    project: &str,
    id: &str,
    path: &str,
    level: u32,
    cell: u32,
) -> Option<(concat_core::frame::Frame, u32)> {
    let dir = art_cache_dir(project);
    let stem = art_cache_stem(id, path);
    cached_strip(&dir, &format!("{stem}.win.{level}.{cell}."))
}

fn save_window_art_cache(
    project: &str,
    id: &str,
    path: &str,
    level: u32,
    cell: u32,
    frame: &concat_core::frame::Frame,
    frames: u32,
) {
    let dir = art_cache_dir(project);
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let stem = art_cache_stem(id, path);
    let frames = frames.max(1);
    let frame_width = frame.width() / frames;
    let name = format!(
        "{stem}.win.{level}.{cell}.{frames}.{frame_width}.{}.jpg",
        frame.height()
    );
    let _ = save_frame_jpeg(&dir.join(name), frame, 78);
}

/// The strip of one cell of a media item, decoded on a worker.
pub struct WindowArt {
    /// The media id the strip belongs to.
    pub id: String,
    pub level: u32,
    pub cell: u32,
    /// The frames, side by side, and how many there are.
    pub strip: Option<(concat_core::frame::Frame, u32)>,
}

/// Samples the frames of one cell of a media item - see [`strip_window`] -
/// and writes them to the project's artwork cache beside the file's own.
pub fn window_art(
    id: String,
    path: String,
    project: String,
    level: u32,
    cell: u32,
    duration: f64,
) -> WindowArt {
    if let Some(strip) = cached_window_art(&project, &id, &path, level, cell) {
        return WindowArt { id, level, cell, strip: Some(strip) };
    }
    let from = window_start(level, cell) * duration;
    let to = from + window_span(level) * duration;
    let strip = media::filmstrip_between(&path, from, to, STRIP_FRAMES, STRIP_HEIGHT)
        .ok()
        .map(|frame| (frame, STRIP_FRAMES));
    if let Some((frame, frames)) = &strip {
        save_window_art_cache(&project, &id, &path, level, cell, frame, *frames);
    }
    WindowArt {
        id,
        level,
        cell,
        strip,
    }
}

/// A probe's error, in the words a toast can use.
pub fn probe_error(error: &str) -> String {
    format!("Could not import: {error}")
}

/// The still and the peaks for one media item, decoded on a worker.
pub struct MediaArt {
    /// The media id the art belongs to.
    pub id: String,
    /// Which audio stream the peaks are of: `None` for the file's first,
    /// which is the media's own art, or a named one a clip plays. Named
    /// streams get peaks only, never a picture.
    pub stream: Option<u32>,
    /// A small first frame, for footage and stills. A frame rather than an
    /// image: a Slint image cannot cross a thread, and this is made on one.
    pub thumbnail: Option<concat_core::frame::Frame>,
    /// The waveform, for anything with sound.
    pub peaks: Option<Arc<concat_media::Pyramid>>,
    /// Frames sampled evenly across the footage, side by side in one
    /// picture, and how many there are. A still is a strip of one.
    pub strip: Option<(concat_core::frame::Frame, u32)>,
}

/// Frames in a filmstrip, and the strip's height in logical pixels.
///
/// Twenty-four across a file is enough that a clip a few seconds long
/// shows different pictures along its length; the height is the tallest
/// lane's body, so the lanes never upscale it.
const STRIP_FRAMES: u32 = 24;
const STRIP_HEIGHT: u32 = 64;

/// Decodes the art for one media item. `project` is where the peaks cache
/// lives. With a `stream` named, only that stream's peaks: the pictures are
/// the media's, made once with the default stream's peaks.
pub fn media_art(
    id: String,
    path: String,
    kind: concat_project::model::MediaKind,
    has_audio: bool,
    duration: Option<f64>,
    project: String,
    stream: Option<u32>,
    pictures: bool,
    range: Option<concat_media::ColorRange>,
) -> MediaArt {
    use concat_project::model::MediaKind;
    if stream.is_some() {
        return MediaArt {
            id,
            stream,
            thumbnail: None,
            peaks: media::peaks(&path, stream, Some(&project))
                .ok()
                .map(|peaks| Arc::new(concat_media::Pyramid::of(peaks))),
            strip: None,
        };
    }
    let cached = if pictures && kind != MediaKind::Audio {
        cached_media_art(&project, &id, &path)
    } else {
        CachedMediaArt { thumbnail: None, strip: None }
    };
    let cache_complete = cached.thumbnail.is_some() && cached.strip.is_some();
    let thumbnail = if pictures {
        cached.thumbnail.or_else(|| match kind {
            MediaKind::Video | MediaKind::Image => {
                // Within the first two seconds, so the walk from the keyframe
                // before it is at most those two seconds of frames.
                let at = duration.map_or(0.0, |seconds| (seconds * 0.25).min(2.0));
                media::still_at(&path, if kind == MediaKind::Image { 0.0 } else { at }, 160).ok()
            }
            MediaKind::Audio => None,
        })
    } else {
        None
    };
    let peaks = (kind == MediaKind::Audio || has_audio)
        .then(|| {
            media::peaks(&path, None, Some(&project))
                .ok()
                .map(|peaks| Arc::new(concat_media::Pyramid::of(peaks)))
        })
        .flatten();
    // The filmstrip reads the proxy where the file has one: the tiles are
    // small, and a 4K file's frames cost more than they show.
    let strip_source = concat_host::proxy::existing(std::path::Path::new(&project), &path, range)
        .map(|proxy| proxy.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.clone());
    let strip = if pictures {
        cached.strip.or_else(|| match kind {
            MediaKind::Video => media::filmstrip(&strip_source, STRIP_FRAMES, STRIP_HEIGHT)
                .ok()
                .map(|frame| (frame, STRIP_FRAMES)),
            MediaKind::Image => thumbnail.clone().map(|frame| (frame, 1)),
            MediaKind::Audio => None,
        })
    } else {
        None
    };

    if pictures && !cache_complete {
        save_media_art_cache(
            &project,
            &id,
            &path,
            thumbnail.as_ref(),
            strip.as_ref().map(|(frame, frames)| (frame, *frames)),
        );
    }

    MediaArt {
        id,
        stream: None,
        thumbnail,
        peaks,
        strip,
    }
}

#[cfg(test)]
mod epoch_tests {
    #[test]
    fn a_result_from_an_earlier_project_is_stale() {
        let then = super::project_epoch();
        assert!(
            !super::stale(None),
            "work that is nobody's project is never stale"
        );
        assert!(!super::stale(Some(then)));
        super::next_project_epoch();
        assert!(
            super::stale(Some(then)),
            "the project it was made in has closed"
        );
        assert!(!super::stale(Some(super::project_epoch())));
    }
}

#[cfg(test)]
mod live_access_tests {
    use super::*;
    use concat_api::Request;
    #[test]
    fn live_access_fails_closed_and_downgrades_to_read_only() {
        let delete = Request::ProjectDelete { path: "project".into(), expected_name: "Project".into(), confirm: true };
        let forget = Request::ProjectRemoveFromRecent { path: "project".into(), confirm: true };
        for request in [&delete, &forget] {
            assert!(check_live_access(LIVE_READ, request).is_err());
            assert!(check_live_access(LIVE_EDIT, request).is_ok());
        }
        let read = Request::ProjectGet { path: "project".into() };
        let edit = Request::EditUndo { path: "project".into() };
        assert!(check_live_access(LIVE_REVOKED, &read).is_err());
        assert!(check_live_access(255, &read).is_err());
        assert!(check_live_access(LIVE_READ, &read).is_ok());
        assert!(check_live_access(LIVE_READ, &edit).is_err());
        let inspection = Request::LiveInspect { path: "project".into(), action: "clips_select".into(), args: serde_json::json!({}) };
        let bulk = Request::LiveBulk { path: "project".into(), spec: serde_json::json!({}) };
        assert!(check_live_access(LIVE_REVOKED, &inspection).is_err());
        assert!(check_live_access(LIVE_READ, &inspection).is_ok());
        assert!(check_live_access(LIVE_READ, &bulk).is_err());
        let home_list = Request::LiveInspect { path: "project-home".into(), action: "project_home_list".into(), args: serde_json::json!({}) };
        for action in ["project_home_open", "project_home_create"] {
            let mutation = Request::LiveBulk { path: "project-home".into(), spec: serde_json::json!({"action":action}) };
            assert!(check_live_access(LIVE_REVOKED, &mutation).is_err());
            assert!(check_live_access(LIVE_READ, &mutation).is_err());
            assert!(check_live_access(LIVE_EDIT, &mutation).is_ok());
        }
        assert!(check_live_access(LIVE_REVOKED, &home_list).is_err());
        assert!(check_live_access(LIVE_READ, &home_list).is_ok());
        let frame=Request::PreviewFrame{path:"project".into(),time:0.0,output:None,width:Some(640),height:Some(360)};
        assert!(check_live_access(LIVE_READ,&frame).is_ok());
        assert!(check_live_access(LIVE_REVOKED,&frame).is_err());
        let file=Request::PreviewFrame{path:"project".into(),time:0.0,output:Some("frame.png".into()),width:None,height:None};
        assert!(check_live_access(LIVE_READ,&file).is_err());
        assert!(check_live_access(LIVE_EDIT,&file).is_err());
        assert!(check_live_access(LIVE_EDIT, &edit).is_ok());
        assert!(check_live_access(LIVE_EDIT, &Request::MediaProbe { path: "file".into() }).is_err());
        assert!(check_live_access(LIVE_EDIT, &Request::ProjectSave { path: "project".into(), name: Some("renamed".into()) }).is_err());
    }
    #[test]
    fn revoked_then_regranted_access_cannot_revive_a_queued_edit() {
        use std::sync::atomic::{AtomicU64, Ordering};
        let grant = AtomicU64::new(LIVE_EDIT);
        let initial = grant.load(Ordering::Acquire);
        set_live_access(&grant, LIVE_READ);
        set_live_access(&grant, LIVE_EDIT);
        let current = grant.load(Ordering::Acquire);
        assert_eq!(live_level(current), LIVE_EDIT);
        assert!(check_live_generation(initial, current).is_err());
        downgrade_live_access(&grant);
        assert_eq!(live_level(grant.load(Ordering::Acquire)), LIVE_READ);
        set_live_access(&grant, LIVE_REVOKED);
        downgrade_live_access(&grant);
        assert_eq!(live_level(grant.load(Ordering::Acquire)), LIVE_REVOKED);
    }
    #[test]
    fn live_access_allows_native_independent_audio_extraction() {
        use concat_project::Command as C;
        let extract = C::ExtractAudio { clip_id: "c1".into() };
        assert!(check_live_command(&extract, 0).is_ok());
        let scoped = C::EditCompoundChildren {
            group_id: "g1".into(), locked_tracks: Vec::new(), command: Box::new(extract),
        };
        assert!(check_live_command(&scoped, 0).is_ok());
        let unrelated = C::EditCompoundChildren {
            group_id: "g1".into(), locked_tracks: Vec::new(),
            command: Box::new(C::SetTimelineMagnetic { enabled: true }),
        };
        assert!(check_live_command(&unrelated, 0).is_err());
    }
    #[test]
    fn live_access_rejects_nested_unreviewed_commands() {
        use concat_project::Command as C;
        let change = C::SetTimelineMagnetic { enabled: true };
        assert!(check_live_command(&change, 0).is_ok());
        assert!(check_live_command(&change, 17).is_err());
        let wrapped = C::ProtectTrackLocks { timeline_id: "t".into(), locked_tracks: Vec::new(), command: Box::new(change) };
        assert!(check_live_command(&C::Batch { commands: vec![wrapped] }, 0).is_err());
    }
}
