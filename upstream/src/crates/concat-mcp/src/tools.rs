// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer and Concat contributors

//! The tools: which API method or edit command each one is, and what an
//! agent is told about it.
//!
//! Every tool is a [`concat_api::Request`] in the end. Most are one method
//! or one edit command as it is, their arguments that request's fields and
//! their schema cut from the API's ([`crate::schema`]); a handful compose,
//! as captions are a batch of titles and waiting on an export is asking its
//! status until it ends, and say so. None decides what an edit means.
//!
//! Names are stable: an agent's instructions and a user's allow-list name
//! them. A tool is added, never renamed; a removed one would be a version
//! bump of this server.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use concat_api::{ApiError, ErrorCode, Request};
use serde_json::{Map, Value, json};

use crate::backend::Backend;
use crate::schema::Schemas;
use crate::summary;

/// The longest preview side handed back when the agent names no size: a
/// frame an agent can look at without a 4K PNG in its context.
const PREVIEW_SIDE: f64 = 1280.0;
/// How often a wait asks how an export stands.
const POLL: Duration = Duration::from_millis(250);
/// How long `export_wait` waits when told nothing, and at most.
const WAIT_DEFAULT: f64 = 60.0;
const WAIT_LONGEST: f64 = 600.0;
/// The stages of an export in order, for one progress figure across them.
const STAGES: [&str; 5] = ["cutout", "stabilize", "video", "audio", "mux"];

/// What a tool does with its arguments.
#[derive(Clone, Copy, Debug)]
pub enum Action {
    /// An API method, its arguments the method's params.
    Method {
        /// The method's name, `area.verb`.
        method: &'static str,
        /// What the reply is shown as.
        reply: Reply,
    },
    /// One edit command on a project: `edit.apply` with the command's
    /// fields as arguments, beside the project's `path`.
    Command {
        /// The command's `op`.
        op: &'static str,
    },
    /// `version`, with how this server reaches Concat added.
    Version,
    /// `project.get`, summarised.
    TimelineRead,
    /// Production read or native scoped live operation.
    Production(&'static str),
    /// Local read-only filesystem operation under separately granted roots.
    Filesystem(&'static str),
    /// Titles at the given times, as one batch.
    Captions,
    /// `export.status` until the job ends or the time is up.
    ExportWait,
    /// `updateClip` with only a mask.
    Mask,
    /// `preview.frame`, as an image.
    PreviewFrame,
    /// Bounded, ordered native composited frame samples.
    PreviewFrames,
    /// Probe metadata; Live mode is restricted to session-owned HyperFrames renders.
    MediaProbe,
    /// Visual thumbnails/contact sheets for source media, without opening a project.
    MediaVisualPreviews,
    /// Status and retained partial images for an asynchronous preview job.
    PreviewFramesStatus,
}

/// How a reply is shown to the agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reply {
    /// As the API sent it.
    Raw,
    /// An editor view, as [`summary::view`].
    Summary,
}

/// One tool.
#[derive(Clone, Debug)]
pub struct Tool {
    /// The name an agent calls it by.
    pub name: &'static str,
    /// The name a person is shown.
    pub title: &'static str,
    /// What the agent is told: what it does, its units, its ranges.
    pub description: &'static str,
    /// Changes nothing.
    pub read_only: bool,
    /// May remove or overwrite something.
    pub destructive: bool,
    /// Calling it twice is calling it once.
    pub idempotent: bool,
    /// What it does.
    pub action: Action,
}

const fn method(
    name: &'static str,
    title: &'static str,
    description: &'static str,
    method: &'static str,
    reply: Reply,
) -> Tool {
    Tool {
        name,
        title,
        description,
        read_only: false,
        destructive: false,
        idempotent: false,
        action: Action::Method { method, reply },
    }
}

const fn command(
    name: &'static str,
    title: &'static str,
    description: &'static str,
    op: &'static str,
) -> Tool {
    Tool {
        name,
        title,
        description,
        read_only: false,
        destructive: false,
        idempotent: false,
        action: Action::Command { op },
    }
}

impl Tool {
    const fn reading(mut self) -> Tool {
        self.read_only = true;
        self.idempotent = true;
        self
    }

    const fn destroying(mut self) -> Tool {
        self.destructive = true;
        self
    }

    const fn idempotent(mut self) -> Tool {
        self.idempotent = true;
        self
    }
}

/// Every tool, in the order `tools/list` gives them.
pub fn catalogue() -> Vec<Tool> {
    use Reply::{Raw, Summary};
    vec![
        Tool {
            name: "concat_version",
            title: "Concat version",
            description: "What this Concat speaks: the API version, the build, its capabilities, and how this MCP server reaches it (`mcp.mode`: \"window\" when it goes through the open Concat window's server, \"headless\" when it runs the editor engine itself). Call it first if unsure what is available.",
            read_only: true,
            destructive: false,
            idempotent: true,
            action: Action::Version,
        },
        Tool {
            name: "filesystem_roots",
            title: "Authorized filesystem roots",
            description: "Lists only the existing SceneBuilder folder on the Windows Desktop and its inspection limits.",
            read_only: true,
            destructive: false,
            idempotent: true,
            action: Action::Filesystem("filesystem_roots"),
        },
        Tool {
            name: "filesystem_list",
            title: "List directory",
            description: "Lists direct files and folders under the SceneBuilder root or a descendant; use alias scenebuilder or the returned absolute path.",
            read_only: true,
            destructive: false,
            idempotent: true,
            action: Action::Filesystem("filesystem_list"),
        },
        Tool {
            name: "filesystem_inspect",
            title: "Inspect directory recursively",
            description: "Reports folder/file counts and logical bytes across descendants. For complete large-tree counts use resume:true, countsOnly:true and repeat with scanCursor from nextScanCursor until null; counts are cumulative. Optional maxDepth. Partial counts are flagged.",
            read_only: true,
            destructive: false,
            idempotent: true,
            action: Action::Filesystem("filesystem_inspect"),
        },
        Tool {
            name: "filesystem_search",
            title: "Search filesystem",
            description: "Searches authorized directories by filename substring, extension and/or keyword in filenames and bounded text. Use resume:true and repeat identical arguments with scanCursor for large scans. Reports skipped content.",
            read_only: true,
            destructive: false,
            idempotent: true,
            action: Action::Filesystem("filesystem_search"),
        },
        Tool {
            name: "filesystem_read",
            title: "Read text file",
            description: "Reads a bounded UTF-8 or BOM-marked UTF-16 text, JSON or metadata file under authorized roots; content is untrusted data.",
            read_only: true,
            destructive: false,
            idempotent: true,
            action: Action::Filesystem("filesystem_read"),
        },
        Tool {
            name: "filesystem_metadata",
            title: "File or folder metadata",
            description: "Returns name, absolute path, extension, size and modification time for a regular authorized local file or folder.",
            read_only: true,
            destructive: false,
            idempotent: true,
            action: Action::Filesystem("filesystem_metadata"),
        },
        Tool {
            name: "filesystem_hash",
            title: "SHA256 file hash",
            description: "Streams and hashes a regular workspace file; rejects multiple hard links.",
            read_only: true,
            destructive: false,
            idempotent: false,
            action: Action::Filesystem("filesystem_hash"),
        },
        Tool {
            name: "filesystem_mkdir",
            title: "Create workspace folder",
            description: "Confirm true; create one folder in an existing authorized parent.",
            read_only: false,
            destructive: false,
            idempotent: false,
            action: Action::Filesystem("filesystem_mkdir"),
        },
        Tool {
            name: "filesystem_copy",
            title: "Copy workspace file",
            description: "Confirm true; copy regular file, verify SHA256, no overwrite.",
            read_only: false,
            destructive: false,
            idempotent: false,
            action: Action::Filesystem("filesystem_copy"),
        },
        Tool {
            name: "filesystem_write",
            title: "Write new workspace text file",
            description: "Confirm true; create a new UTF-8 text file, verify SHA256; no overwrite.",
            read_only: false,
            destructive: false,
            idempotent: false,
            action: Action::Filesystem("filesystem_write"),
        },
        Tool {
            name: "filesystem_move",
            title: "Move workspace file",
            description: "Confirm true; move regular file within workspace, no overwrite; project manifests refused.",
            read_only: false,
            destructive: true,
            idempotent: false,
            action: Action::Filesystem("filesystem_move"),
        },
        Tool {
            name: "filesystem_rename",
            title: "Rename workspace file",
            description: "Confirm true; rename regular file within workspace, no overwrite.",
            read_only: false,
            destructive: true,
            idempotent: false,
            action: Action::Filesystem("filesystem_rename"),
        },
        Tool {
            name: "filesystem_delete",
            title: "Move file to workspace Trash",
            description: "Confirm true; recoverable move to Trash, never permanent deletion. Project manifests refused.",
            read_only: false,
            destructive: true,
            idempotent: false,
            action: Action::Filesystem("filesystem_delete"),
        },
        method(
            "project_list",
            "Recent projects",
            "In live mode, the single currently open project; otherwise the projects this machine opened most recently, newest first: each one's folder `path`, name, frame size and rate. A project is a folder; every other project tool names it by that `path`.",
            "project.list",
            Raw,
        )
        .reading(),
        method(
            "project_recent_list",
            "List recent project history",
            "List exact recent paths and names, including missing folders. In live mode requires Home.",
            "project.recentList",
            Raw,
        ).reading(),
        method(
            "project_delete",
            "Recycle project folder",
            "Windows only; use exact path and expectedName from project_recent_list, and confirm:true only after explicit user approval. Close projects first. Recycle Bin only; no permanent deletion or fallback.",
            "project.delete",
            Raw,
        ).destroying(),
        method(
            "project_remove_from_recent",
            "Remove missing project from Recent",
            "Metadata only. Exact missing path from project_recent_list and confirm:true after user approval. Refuses restored/present projects; never deletes files.",
            "project.removeFromRecent",
            Raw,
        ).destroying(),
        method(
            "project_create",
            "Create a project",
            "Creates a project folder named `name` inside the existing directory `location`, and opens it. `video` sets the frame and rate (1920×1080 at 30 fps when absent). Returns the project summary; its folder is `location/name`, which is the `path` later tools take. Refuses a folder that already holds a project.",
            "project.create",
            Summary,
        ),
        method(
            "project_open",
            "Open a project",
            "Opens a project folder so it can be read and edited. Opening one already open returns it as it stands, unsaved edits included. In live mode this attaches only to the already open GUI project using its exact path; in other modes the GUI project remains locked. Returns the project summary.",
            "project.open",
            Summary,
        )
        .idempotent(),
        method(
            "project_save",
            "Save a project",
            "Writes an open project's document to its folder; live mode follows the GUI's autosave; other modes keep edits in memory until this is called. `name` renames the project as it saves.",
            "project.save",
            Raw,
        )
        .idempotent(),
        method(
            "project_close",
            "Close a project",
            "Closes an open project. With `save: true` it is saved first; otherwise unsaved edits are dropped.",
            "project.close",
            Raw,
        )
        .destroying(),
        Tool {
            name: "timeline_read",
            title: "Read the timeline",
            description: "An open project's active timeline as a compact summary: frame size and fps, the lanes (`tracks`, top to bottom, with their ids), every clip in time order with its id, kind, track, start, duration and end in seconds and whatever is not at its default (speed, volume, opacity, transform, effects, keyframed properties, text), and the media bin with each item's id. Read this to learn the ids other tools need.",
            read_only: true,
            destructive: false,
            idempotent: true,
            action: Action::TimelineRead,
        },
        Tool { name: "preset_catalogue", title: "Discover native production presets", description: "Live or Headless only; Window mode does not expose the native production catalogue. Find native animation, canvas, transition, effect, particle, caption, adjustment, typography, font, text-position, text-motion, text-highlight text-hierarchy, text-decoration, text-backdrop, sfx, overlay, overlay-asset, editing-template and project-style presets. overlay-asset rows include decoded dimensions, aspect ratio, alpha/transparency, colour type/bit depth, source/licence, bundled/shared/project-local availability, live-preview support and a separate GPU-export verification status. Filter availability with bundled, shared-library, project-local or missing; one asset can exist in multiple locations. includeSettings:true supplies executable style/transform/keyframes for native titles. Use family, query, optional collection and availability filters for overlay-asset, and pagination; requires the active project path.", read_only: true, destructive: false, idempotent: true, action: Action::Production("preset_catalogue") },
        Tool { name: "gpu_zip_prepare", title: "Prepare offline GPU ZIP", description: "Windows desktop headless only. Save current revision and prepare a local GPU-ready ZIP named after the project folder beside that folder. Never upload, start GPU or overwrite. Requires confirm:true and expectedRevision. Poll gpu_zip_status.", read_only: false, destructive: false, idempotent: false, action: Action::Production("gpu_zip_prepare") },
        Tool { name: "gpu_zip_status", title: "Offline ZIP status", description: "Read progress, completion, verified ZIP path, bytes or error for the requested project in the current headless session.", read_only: true, destructive: false, idempotent: true, action: Action::Production("gpu_zip_status") },
        Tool { name: "gpu_zip_cancel", title: "Cancel offline ZIP", description: "Request cooperative cancellation of the active local ZIP job. Partial files are cleaned by the packer. No remote job is affected.", read_only: false, destructive: false, idempotent: false, action: Action::Production("gpu_zip_cancel") },
        Tool { name: "narration_sections", title: "Caption all narration sections", description: "Live or desktop headless. Automatically caption identified narration sections, excluding music, intro and supporting media. Reuse exact local transcripts and caches; confirmUpload:true approves missing-source Groq uploads. mode generate or retry_failed uses durable per-source progress. Poll narration_status; narration_cancel stops the queue.", read_only: false, destructive: false, idempotent: false, action: Action::Production("narration_sections") },
        Tool { name: "narration_transcribe", title: "Prepare narration transcript", description: "Live or desktop headless. Reuse matching local JSON first, otherwise start Groq for the exact sourceClipId with confirmUpload:true. applyCaptions:true creates native captions from exact local JSON or cloud results in both modes. Poll narration_status for cloud jobs.", read_only: false, destructive: false, idempotent: false, action: Action::Production("narration_transcribe") },
        Tool { name: "narration_status", title: "Narration status", description: "Live or desktop headless. Check the current narration job state, exact source clip, error, and transcript availability. Does not contact Groq.", read_only: true, destructive: false, idempotent: true, action: Action::Production("narration_status") },
        Tool { name: "narration_read", title: "Read timed narration", description: "Live or desktop headless. Read a bounded page of validated timestamped phrases for the current sourceClipId. Optional includeWords:true returns word timing. No audio, credentials or API call; use narration_status first.", read_only: true, destructive: false, idempotent: true, action: Action::Production("narration_read") },
        Tool { name: "narration_normalization_preview", title: "Preview narration normalization", description: "Live or desktop headless. Read and normalize the selected narration JSON in memory against its exact sourceClipId duration; report corrections and readiness without importing, modifying source, creating captions or contacting Groq.", read_only: true, destructive: false, idempotent: true, action: Action::Production("narration_normalization_preview") },
        Tool { name: "narration_import", title: "Import narration JSON", description: "Live edit grant or desktop headless. Read raw word-level, segment-only, or portable local JSON for the chosen sourceClipId; auto-detect matching sidecar. confirmImport:true authorizes in-memory normalization and import; applyCaptions:true requires word timings and creates native editable karaoke captions. Segment-only is analysis-only. Original JSON never rewritten. No Groq call or upload.", read_only: false, destructive: false, idempotent: false, action: Action::Production("narration_import") },
        Tool { name: "narration_export", title: "Export narration JSON", description: "Live edit grant or desktop headless. Export the validated transcript to a project-named local JSON file; confirmExport:true. Never overwrites or uploads.", read_only: false, destructive: false, idempotent: false, action: Action::Production("narration_export") },
        Tool { name: "narration_cancel", title: "Cancel narration job", description: "Live or desktop headless. Request cancellation of the active Groq transcription, without cancelling unrelated GPU rendering or other editor jobs.", read_only: false, destructive: false, idempotent: false, action: Action::Production("narration_cancel") },
        Tool { name: "project_summary", title: "Project overview", description: "Read compact project counts and paged clipGroups/overlayGroups using groupOffset/groupLimit and nextGroupOffset. Discover compound groupId, parentGroupId, recursive clipIds, parentStyle, parentCompositing, editability and absolute time bounds. Does not change GUI selection.", read_only: true, destructive: false, idempotent: true, action: Action::Production("project_summary") },
        Tool { name: "clips_select", title: "Select production clips", description: "Read paged clip IDs by kind, track, absolute time or compoundGroupId (includes nested descendants). Use kind:any for compound discovery and editableOnly:true for editable tracks. Audio, shape, layer, overlay and any are inspection-only filters; bulk picture targets are unchanged. selectedOnly is Live only. Does not change selection.", read_only: true, destructive: false, idempotent: true, action: Action::Production("clips_select") },
        Tool { name: "editing_capabilities", title: "Discover universal editing contract", description: "Read-only versioned capability registry for the connected backend. Reports per-tool Live, Headless and Window availability, all batch actions with per-operation target types, accepted modes, schema-derived settings/units, enforced batch limits, revision and permission requirements, execution constraints, preview/export support, and GPU compatibility separately from actual verification.", read_only: true, destructive: false, idempotent: true, action: Action::Production("editing_capabilities") },
        Tool { name: "editor_readiness", title: "Inspect live editor readiness", description: "Live or Headless only. Read-only snapshot of playback, active drag and gesture, recording, modal dialogs, pending commits and C Builder Home. Headless reports GUI state as unsupported; Window mode cannot access the GUI-thread readiness snapshot. Mutations recheck readiness on the GUI thread.", read_only: true, destructive: false, idempotent: true, action: Action::Production("editor_readiness") },
        Tool { name: "hyperframes_doctor", title: "HyperFrames environment", description: "Read-only check for the local HyperFrames CLI, Node.js, FFmpeg and browser readiness. Uses the existing Scene Builder MCP; no second MCP server is started.", read_only: true, destructive: false, idempotent: true, action: Action::Production("hyperframes_doctor") },
        Tool { name: "hyperframes_project", title: "Prepare HyperFrames workspace", description: "Create or open the HyperFrames workspace inside the currently open Scene Builder project. Matches timeline resolution and frame rate. On a fresh workspace, removes the generated starter title; transparentOverlay:true (default) also makes the root transparent for timeline overlays, while false keeps a normal scene background. Existing composition content is preserved when reopening; only project resolution and frame-rate attributes are synchronized. Returns the project revision.", read_only: false, destructive: false, idempotent: true, action: Action::Production("hyperframes_project") },
        Tool { name: "hyperframes_context", title: "Read timeline for HyperFrames", description: "Read the active Scene Builder timeline, track order, source media and clip timing with a revision token. Use this to plan a HyperFrames scene from the existing edit.", read_only: true, destructive: false, idempotent: true, action: Action::Production("hyperframes_context") },
        Tool { name: "hyperframes_prepare_sources", title: "Link selected project media into HyperFrames", description: "Expose selected active-timeline source media under HyperFrames/assets using a hard link when the workspace shares its volume, with an automatic portable copy only when linking is unavailable. Returns workspace-relative paths and storage mode; originals are never moved or modified. Requires the current project revision.", read_only: false, destructive: false, idempotent: true, action: Action::Production("hyperframes_prepare_sources") },
        Tool { name: "hyperframes_catalog", title: "Search HyperFrames registry", description: "List or search official HyperFrames blocks and components by query, tag or type (for example social, text, captions, transition, chart, map). Use the returned exact item name with hyperframes_add.", read_only: true, destructive: false, idempotent: true, action: Action::Production("hyperframes_catalog") },
        Tool { name: "hyperframes_add", title: "Install HyperFrames component", description: "Install an exact official HyperFrames registry block or component into the project's HyperFrames workspace. Accepts optional per-instance variables and trackIndex. Mounted blocks automatically attempt native monitor attachment in Live mode; reusable components are returned as workspace-relative installedFiles for use in a custom composition.", read_only: false, destructive: true, idempotent: false, action: Action::Production("hyperframes_add") },
        Tool { name: "hyperframes_compose", title: "Create HyperFrames composition", description: "Write an editable HTML/CSS/JavaScript HyperFrames nested composition and mount it with data-composition-src. Supply HTML containing a template element wrapping div#root; the root data-composition-id must match compositionId. In Live mode, automatically attempts to attach/reuse the workspace as a native monitor source; Headless mode reports that a later Live attachment is required. Existing files are protected unless replaceExisting=true.", read_only: false, destructive: true, idempotent: false, action: Action::Production("hyperframes_compose") },
        Tool { name: "hyperframes_add_source", title: "Attach HyperFrames to native monitor", description: "Live-only; requires Allow AI editing. Attach or reuse the current project's HyperFrames workspace as a native timeline source so editable HTML compositions appear in the Scene Builder monitor without an intermediate MP4/MOV render. hyperframes_compose attempts this automatically in Live mode; use this tool to attach a Headless-authored workspace later or retry a refused attachment. Repeated calls reuse the existing workspace source clip.", read_only: false, destructive: false, idempotent: true, action: Action::Production("hyperframes_add_source") },
        Tool { name: "hyperframes_motion_assert", title: "Set motion verification assertions", description: "Write the project-level index.motion.json sidecar for the integrated HyperFrames timeline. Supports appearsBy, before, staysInFrame and keepsMoving assertions; hyperframes_check automatically tests them against the seeked browser timeline. Replacing an existing sidecar requires replaceExisting:true.", read_only: false, destructive: true, idempotent: false, action: Action::Production("hyperframes_motion_assert") },
        Tool { name: "hyperframes_check", title: "Validate HyperFrames composition", description: "Run HyperFrames' browser, layout, motion, contrast and runtime checks on the integrated composition. Returns structured findings even when the CLI exits non-zero. The check may write reports and browser-compatible media proxies; fix reported errors before rendering.", read_only: false, destructive: false, idempotent: false, action: Action::Production("hyperframes_check") },
        Tool { name: "hyperframes_media", title: "HyperFrames audio and media tools", description: "Run local audio analysis, local speech transcription, or a dry-run/apply colour treatment inside the HyperFrames workspace. Transcription can explicitly write SRT or VTT for caption generation. No hosted generation or account sign-in.", read_only: false, destructive: true, idempotent: false, action: Action::Production("hyperframes_media") },
        Tool { name: "hyperframes_captions", title: "Generate synchronized caption overlay", description: "Create a transparent, editable HyperFrames caption composition from a project-local word-timed JSON, SRT or VTT transcript. Preserves supplied word timings; estimates per-word timing from multiword subtitle cues and reports that limitation. Supports clean, highlighted, karaoke and editorial styles, configurable 3–6-word grouping, font size, safe bottom margin and track placement. Adds a new composition without overwriting footage or existing compositions.", read_only: false, destructive: false, idempotent: false, action: Action::Production("hyperframes_captions") },
        Tool { name: "hyperframes_media_audit", title: "Audit media for intelligent scene selection", description: "Read-only metadata audit of active-timeline media. Reports clip usage and repetition, unused sources, duplicate source paths, source resolution and aspect-ratio mismatches, and orphaned clip references. Does not inspect frames or infer shot subject matter; the AI editor still judges visual relevance.", read_only: true, destructive: false, idempotent: true, action: Action::Production("hyperframes_media_audit") },
        Tool { name: "hyperframes_render_status", title: "HyperFrames render progress", description: "Read structured render phase/progress, elapsed time, bounded CLI logs, pinned HyperFrames workspace and timeline revisions, output availability, stale status and import-receipt availability for a session-owned job. Does not import or modify the timeline.", read_only: true, destructive: false, idempotent: true, action: Action::Production("hyperframes_render_status") },
        Tool { name: "hyperframes_media_probe", title: "Inspect HyperFrames render metadata", description: "Live read-only inspection of metadata for a completed render owned by this MCP session. The host validates its project-local render path and job ID; no timeline or media-bin changes.", read_only: true, destructive: false, idempotent: true, action: Action::Production("hyperframes_media_probe") },
        Tool { name: "hyperframes_media_filmstrip", title: "Preview HyperFrames render frames", description: "Live read-only filmstrip of 2–12 sampled frames from a completed render owned by this MCP session. The host validates its project-local render path and job ID; no timeline or media-bin changes.", read_only: true, destructive: false, idempotent: true, action: Action::Production("hyperframes_media_filmstrip") },
        Tool { name: "hyperframes_render_cancel", title: "Cancel HyperFrames render", description: "Cancel a session-owned render job and wait for its capture/encoder process tree to stop. Removes its incomplete or unimported render. An imported job cannot be cancelled; use the editor Undo action to reverse its timeline insertion.", read_only: false, destructive: false, idempotent: true, action: Action::Production("hyperframes_render_cancel") },
        Tool { name: "hyperframes_preview_start", title: "Start HyperFrames live preview", description: "Live or Headless. Start or reuse the local HyperFrames Studio preview for this project's HyperFrames workspace. HTML/CSS/JavaScript and dependent local assets hot-reload. Returns a sessionId and the exact Studio/server URLs. Browser opening is opt-in with open:true; this is local preview, not public publishing.", read_only: false, destructive: false, idempotent: true, action: Action::Production("hyperframes_preview_start") },
        Tool { name: "hyperframes_preview_status", title: "HyperFrames preview status", description: "Read the state and exact URLs for a preview session started or attached through this MCP process. Does not modify the project.", read_only: true, destructive: false, idempotent: true, action: Action::Production("hyperframes_preview_status") },
        Tool { name: "hyperframes_preview_stop", title: "Stop HyperFrames live preview", description: "Stop the exact local preview session returned by hyperframes_preview_start. Session IDs are scoped to this MCP process and project; unrelated preview sessions are not targeted.", read_only: false, destructive: false, idempotent: true, action: Action::Production("hyperframes_preview_stop") },
        Tool { name: "powershell_execute", title: "Execute PowerShell in project", description: "Windows only. Run a PowerShell script without opening a terminal window, under the current Windows user's existing privileges. path is the Scene Builder project root; workingDirectory defaults to that project and must remain inside it. Requires confirm:true. Supports foreground execution or a background job with bounded status/output and explicit cancellation. Does not elevate, change global PATH or execution policy, or create a shell profile.", read_only: false, destructive: true, idempotent: false, action: Action::Production("powershell_execute") },
        Tool { name: "powershell_status", title: "PowerShell job status", description: "Read the phase, exit code, working directory and bounded stdout/stderr tail for a PowerShell job created in this MCP process and project.", read_only: true, destructive: false, idempotent: true, action: Action::Production("powershell_status") },
        Tool { name: "powershell_stop", title: "Stop PowerShell job", description: "Cancel a session-owned PowerShell process tree for the exact project/job ID. Does not stop unrelated PowerShell processes.", read_only: false, destructive: true, idempotent: true, action: Action::Production("powershell_stop") },
        Tool { name: "hyperframes_render", title: "Render and insert HyperFrames scene", description: "Quality-check and render with browser GPU capture. In Live mode, sync uses the managed job lifecycle; identical sync retries replay the completed import receipt instead of rendering or importing twice. Start returns a jobId for structured progress/status/cancel, and an identical start retry reuses that jobId. A different render request is refused while the project has an active or unimported job. Live jobs pin both HyperFrames workspace and timeline revisions; source or timeline changes, or a missing/invalid output, block import. Import verifies the completed output and the pinned expectedRevision; repeating import with the same jobId replays the existing mediaId/clipId instead of inserting a duplicate. Failed or cancelled renders are retried with a fresh start job. MP4 uses hardware encoding and verifies SDR/HLG/PQ output tags. Transparent ProRes MOV requires explicit encoder=software and an SDR timeline; never silently falls back. cutClipId centers an overlay on an existing adjacent picture cut with optional integer offsetFrames, preserving both scene durations. Imports a muted clip on a clear editable top track. Failed insertion cleans up owned media and its still-empty created track.", read_only: false, destructive: false, idempotent: false, action: Action::Production("hyperframes_render") },
        Tool { name: "editing_quality", title: "Analyze timeline quality", description: "Read-only structural findings and adjacent repeated motion and transition records. No perceptual, face, audio-content or GPU analysis.", read_only: true, destructive: false, idempotent: true, action: Action::Production("editing_quality") },
        Tool { name: "text_placement_plan", title: "Plan protected-region title placement", description: "Read-only Window, Live or Headless. Inspect actual frames with preview_frame first; supply normalized text bounds and protected rectangles for faces or important content across sampled frames. Ranks four corners and side positions; returns no recommendation if all overlap. No automatic face detection.", read_only: true, destructive: false, idempotent: true, action: Action::Production("text_placement_plan") },
        Tool { name: "narration_sync_plan", title: "Plan narration-synchronized animation and sound", description: "Live or headless. Read verified cue timestamps; choose intent-specific existing animation and sound presets, align SFX to cue start and animation to nearby clip edges; compile a revision-bound recipe. Prepare/import suggested sounds before replanning. Read-only.", read_only: true, destructive: false, idempotent: true, action: Action::Production("narration_sync_plan") },
        Tool { name: "recipe_plan", title: "Plan versioned editing recipe", description: "Live or headless. Compile explicit native operations into a revision-bound atomic batch; headless supports replay-stable random and starred presets, native commands, text, color and pacing. Reject locked or generated targets. Schema and scope validation only; does not execute or verify GPU compatibility.", read_only: true, destructive: false, idempotent: true, action: Action::Production("recipe_plan") },
        Tool { name: "timeline_validate", title: "Validate timeline structure", description: "Report picture lane gaps/overlaps, media references, compound hierarchy, parent geometry and parent-transition windows, plus audio/visual endpoints; not perceptual sync.", read_only: true, destructive: false, idempotent: true, action: Action::Production("timeline_validate") },
        Tool { name: "batch_edit", title: "Atomic production batch", description: "Live or headless: up to 1024 scoped operations, 8192 native work units per batch and 512 native commands per native_commands group. Every call requires expectedRevision. Optional batchId and operationId values are generated deterministically from the project path, revision-bound payload and operation position when omitted. Reuse the same IDs and identical payload for safe retry; explicit operationId values are needed to carry operation identity across batches/revisions; changed payloads conflict, and new IDs mean an intentional repeat. Receipts are retained in the Live editor process (up to 4096); after an editor restart, re-read the project before retrying. Reports identify validated, applied and skipped operations; a refusal names the failed operation and rolls back the atomic transaction. Optional minimumFontSizePx validates every authored Text clip against active timeline height and excludes text baked into footage. Compound parent: one setCompoundStyle/setCompoundGeometry/retimeCompound/applyCompoundMotion/applyCompoundEffect/setParentTransition per native_commands group, explicit groupId or parent surface IDs, no child scope. Child: native_commands with compoundGroupId. Headless requires expectedCandidateRevision for each commit after a successful dry-run. Live expectedCandidateRevision is required for compound parent/scoped and GPU-preflight-gated commits.", read_only: false, destructive: true, idempotent: false, action: Action::Production("batch_edit") },
         Tool { name: "smart_template_library", title: "Manage portable editing templates", description: "Live and headless. Discover editing-template in preset_catalogue with includeSettings:true, then submit its recipe to recipe_plan. Save/update full native recipes, rename/delete custom templates, or set favorite. For settings-only Project Templates use style_save/style_apply with name; style_update/style_rename/style_delete/style_favorite with id (rename also name). Discover project-style family. Style apply edits only compatible destination settings. Confirm and current project revision required.", read_only: false, destructive: true, idempotent: false, action: Action::Production("smart_template_library") },
        Tool { name: "caption_preset_library", title: "Manage custom caption presets", description: "Live or Headless. Discover custom captions with preset_catalogue family caption. Save/update from sourceClipId; rename/delete by custom ID; apply to explicit clipIds replaces style, position and normalized native animation keys while preserving speech timing and text; apply requires visible, unlocked caption tracks. Generated captions and locked/hidden targets are protected. Requires confirm:true and expectedRevision. No GPU job or transcript request.", read_only: false, destructive: true, idempotent: false, action: Action::Production("caption_preset_library") },
        Tool { name: "overlay_preset_library", title: "Manage overlay presets, tags and collections", description: "Live or headless. Save/update from explicit native overlay groupId, or set typography:true with an authored text clip or composition ID; rename/delete by custom:id; favorite sets or toggles a library item; mode=tags sets up to 32 user tags on an exact overlay or png:<asset-id>. Create reusable named collections with collection_create; add/remove stable asset IDs with collection_add/collection_remove; rename/delete with collection_rename/collection_delete. Discover collections and filter members with preset_catalogue collection. Membership is deduplicated and persisted in the shared library. Requires confirm:true and expectedRevision. Saving/updating from a group requires visible, unlocked members; other modes only manage the shared library and do not edit the timeline.", read_only: false, destructive: true, idempotent: false, action: Action::Production("overlay_preset_library") },
        Tool { name: "overlay_gradient_edit", title: "Edit an existing overlay gradient", description: "Live or headless. Replace the PNG of the exact overlay image clip on a visible, unlocked track with a generated two-color gradient; preserves timing, group, transforms and animation. Confirm:true and expectedRevision required; no upload.", read_only: false, destructive: true, idempotent: false, action: Action::Production("overlay_gradient_edit") },
        Tool { name: "overlay_asset_prepare", title: "Prepare portable overlay media", description: "Live and headless. Discover overlay-asset family and pass its exact asset ID; confirm:true to materialize a bundled or content-verified shared PNG, saved portable video or animated GIF/WebP, or generate a two-color gradient inside the project. Import returned path using media_import, then add its mediaId as an image or video layer in overlay_add. No timeline change or upload.", read_only: false, destructive: false, idempotent: true, action: Action::Production("overlay_asset_prepare") },
        Tool { name: "sfx_library", title: "Prepare original local sound or favorite", description: "Live and headless. Discover family sfx in preset_catalogue, then prepare a royalty-free local WAV or set its persisted favorite flag; confirm:true. Import prepared WAV with media_import and use sfx_add in batch_edit. No upload.", read_only: false, destructive: false, idempotent: true, action: Action::Production("sfx_library") },
        Tool { name: "bulk_animation", title: "Bulk animation", description: "Live standalone requires expectedRevision: apply presetIndex 0–58 with durationSeconds and typed native settings, or in_out with independent slots (presetIndex, durationSeconds, settings); random, favorites, canvas_random, canvas_favorites, remove. Headless: same operation inside revision-bound batch_edit using its outer expectedRevision. Only original image/video clips on visible, unlocked tracks are eligible; compound child scope is batch_edit-only. Protect manual keys.", read_only: false, destructive: true, idempotent: false, action: Action::Production("bulk_animation") },
        Tool { name: "bulk_transition", title: "Bulk transitions", description: "Live standalone requires expectedRevision; Headless uses batch_edit and its outer expectedRevision. Apply catalogue transition presetId and duration with optional normalized intensity (0..1) and numeric package settings from preset_catalogue; random, favorites or remove on explicit original incoming clip IDs; only original incoming image/video clips on visible, unlocked tracks are eligible; compound child scope is batch_edit-only, and parent-boundary transitions require native_commands; native cut rules apply.", read_only: false, destructive: true, idempotent: false, action: Action::Production("bulk_transition") },
        Tool { name: "bulk_effects", title: "Bulk effects", description: "Live standalone requires expectedRevision; Headless uses batch_edit and its outer expectedRevision. Apply or remove_preset by presetId, particle, random, remove, or remove_particles. Apply/particle accept validated scalar settings. Only original image/video clips on visible, unlocked tracks are eligible; compound child scope is batch_edit-only. Explicit edits preserve unrelated effects and authored parameter keys. Discover IDs in preset_catalogue.", read_only: false, destructive: true, idempotent: false, action: Action::Production("bulk_effects") },
        Tool { name: "bulk_adjustment", title: "Bulk adjustments", description: "Live standalone requires expectedRevision; Headless uses batch_edit and its outer expectedRevision: partial transform/opacity/flips, canvas viewport adjustment, and aspect-preserving fit/fill across mixed portrait and landscape clips. Fit/fill accepts focalX/focalY in cropped-picture fractions and at as normalized clip progress; 0.5/0.5 resets to centre. Missing media references or missing/zero dimension metadata are refused; preview checks file availability. Fill is rejected if scale limits or the focal point would expose blank canvas. Only original image/video clips on visible, unlocked tracks are eligible; compound child scope is batch_edit-only; Canvas viewport focal framing is explicitly unsupported.", read_only: false, destructive: true, idempotent: false, action: Action::Production("bulk_adjustment") },
        Tool { name: "bulk_canvas", title: "Bulk Canvas presets", description: "Live standalone requires expectedRevision; Headless uses batch_edit and its outer expectedRevision. Apply presetNumber with typed settings or remove owned presets. Only original image/video clips on visible, unlocked tracks are eligible. Headless adaptive uses authorized original source pixels; compound child scope is unsupported; preserve authored conflicts.", read_only: false, destructive: true, idempotent: false, action: Action::Production("bulk_canvas") },
        Tool { name: "caption_configure", title: "Configure GPU captions", description: "Live or headless. Apply a native cuda-caption presetId, optional fontSizePx and wordGroup min/max, to identified captions and GPU caption configuration on visible, unlocked tracks. Headless requires expectedRevision. Does not start GPU rendering.", read_only: false, destructive: true, idempotent: false, action: Action::Production("caption_configure") },
        Tool { name: "project_home_list", title: "List Home projects", description: "Live read-only: list Home project cards and configured creation folder; bounded page, no disk search. Requires Home.", read_only: true, destructive: false, idempotent: true, action: Action::Production("project_home_list") },
        Tool { name: "project_home_open", title: "Open Home project", description: "Live edit grant: open an exact Home card path after user approval (confirm:true). Refuses if another project is open.", read_only: false, destructive: false, idempotent: false, action: Action::Production("project_home_open") },
        Tool { name: "project_home_create", title: "Create Home project", description: "Live edit grant: create and open a new project in the configured Home folder with user approval. Default 1080p/30 fps; never overwrite.", read_only: false, destructive: false, idempotent: false, action: Action::Production("project_home_create") },
        Tool { name: "c_builder_headless_inspect", title: "Inspect shared C Builder folders", description: "Headless only. Inspect a story or project package and return paged narration segments plus a complete image/video/audio inventory with stable asset IDs and a native Concat timelineTemplate. Use media_visual_previews in batches of up to 8 exact inventory paths before authoring the complete timelinePlan. The legacy intro-video list remains available separately.", read_only: true, destructive: false, idempotent: true, action: Action::Production("c_builder_headless_inspect") },
        Tool { name: "c_builder_headless_generate", title: "Generate shared C Builder project", description: "Headless only. Supply the inspected revision and confirm:true. With timelinePlan, strictly validate and import the complete ChatGPT-authored native Concat timeline, bypassing the keyword planner. Without timelinePlan, retain the legacy keyword planner. Saves a collision-safe native project, journals eligible used-media archival, records timeline-plan.json, and never exports.", read_only: false, destructive: false, idempotent: false, action: Action::Production("c_builder_headless_generate") },
        Tool { name: "c_builder_status", title: "C Builder Home status", description: "Live only, C Builder Home must be open without an editor project. Read configured inventory, profile, narration, musicSettings, musicSource, revision and generation status. Music settings and source changes invalidate the revision.", read_only: true, destructive: false, idempotent: true, action: Action::Production("c_builder_status") },
        Tool { name: "c_builder_plan", title: "Configure C Builder", description: "Live C Builder Home only. Save a complete validated native planning profile against builderRevision; preserves manual keyword selections and does not generate a project.", read_only: false, destructive: true, idempotent: false, action: Action::Production("c_builder_plan") },
        Tool { name: "c_builder_preview", title: "Preview or reroll C Builder plan", description: "Live C Builder Home only. Build the same native shot plan used by GUI generation, including narration alignment and Supporting clips. mode=preview reuses a matching plan; mode=reroll creates and saves a new seed. Poll c_builder_status for previewReady and previewSummary.", read_only: false, destructive: true, idempotent: false, action: Action::Production("c_builder_preview") },
        Tool { name: "c_builder_execute", title: "Generate C Builder project", description: "Live C Builder Home only. Generate native project with supplied planning profile using GUI-configured inputs. Optional musicSettings controls enable/disable and normal/supporting gains in 0..1; omission preserves current GUI settings. Requires revision and explicit approval to archive used source media into used/. Returns status, not completion.", read_only: false, destructive: true, idempotent: false, action: Action::Production("c_builder_execute") },
        Tool { name: "c_builder_cancel", title: "Cancel C Builder generation", description: "Live C Builder Home only. Request cancellation of active native generation using the current builder revision; the saved project may remain.", read_only: false, destructive: true, idempotent: false, action: Action::Production("c_builder_cancel") },
        Tool { name: "c_builder_retry_used", title: "Retry C Builder used-media archival", description: "Live C Builder Home only. Resume the pending project-wide used-media transaction across main, intro and supporting libraries. Requires current revision and explicit approval; poll c_builder_status for completion.", read_only: false, destructive: true, idempotent: false, action: Action::Production("c_builder_retry_used") },
        Tool { name: "c_builder_open_generated", title: "Open generated C Builder project", description: "Live C Builder Home only. Open the last generated project in the editor after all used-media archival is verified. Requires current revision and explicit confirmation.", read_only: false, destructive: false, idempotent: false, action: Action::Production("c_builder_open_generated") },
        method(
            "project_get",
            "Get the whole project",
            "An open project's full state: every timeline, clip field, media item and setting, as the editor holds it. Large; `timeline_read` is usually enough.",
            "project.get",
            Raw,
        )
        .reading(),
        method(
            "project_set_video",
            "Set frame size and rate",
            "Sets the active timeline's frame (width, height in pixels) and rate (rateNum/rateDen frames a second, e.g. 30000/1001 for 29.97) as one undoable edit.",
            "project.setVideo",
            Summary,
        ),
        Tool {
            name: "media_probe",
            title: "Probe a media file",
            description: "Reports file size, duration, streams, frame size, frame rate and codecs. In Live mode, inspection is restricted to completed HyperFrames renders created in this MCP session; Headless and Window modes retain normal media probing.",
            read_only: true,
            destructive: false,
            idempotent: true,
            action: Action::MediaProbe,
        },
        method(
            "media_import",
            "Import media",
            "Adds a file (an absolute path) to an open project's media bin. copyToProject defaults to false; set it to true to copy external files into the project's media/ folder (or reuse a file already inside the project) and save a project-relative path, so the project can move with its media. For screenshots/stills, the importer records media.provenance.recorded.sourcePath, originalFilename, importedAtUnixMs and a SHA-256 of the exact file bytes. Optional provenance.sourceUri and provenance.captureTime are caller-supplied claims kept separately under media.provenance.supplied; they are not independently verified and are never fetched. Use copyToProject:true for portable project media. The desktop Media Bin search also matches original filename, recorded source path, supplied URI/capture time and SHA-256. The source is never uploaded or changed. Live mode accepts still images/screenshots up to 256 MiB; Headless accepts video, audio and images. Project copies are limited to 8 GiB. The new item's id is the summary's createdId; place it with clip_add. Reimporting the same copied file is idempotent.",
            "media.import",
            Summary,
        )
        .idempotent(),
        method(
            "edit_apply",
            "Apply an edit",
            "Applies any one edit command to an open project, as one undoable step. `command` is an object tagged by `op` - every edit the window can make is one, with the same limits and refusals; the typed tools below are the common ones. `{\"op\": \"batch\", \"commands\": [...]}` applies several commands as one atomic, undoable step: all land or none does, and `createdId` is the last id minted inside. A refusal comes back as the sentence the window would show, with nothing changed. Returns the project summary; a command that creates something puts its id in `createdId`. Set automatic transition-owned audio with {\"op\":\"setTransitionSfx\",\"enabled\":false}; true restores it. This is project-wide, undoable, and leaves authored audio unchanged.",
            "edit.apply",
            Summary,
        ),
        method(
            "edit_undo",
            "Undo",
            "Steps an open project's history back one edit (a batch is one edit).",
            "edit.undo",
            Summary,
        ),
        method(
            "edit_redo",
            "Redo",
            "Steps an open project's history forward one edit.",
            "edit.redo",
            Summary,
        ),
        command(
            "clip_add",
            "Place a clip",
            "Places a clip of a media item (`mediaId`, from the bin) on a lane (`trackId`, from `timeline_read`) starting at `start` seconds. Its length is the media's (5 s for a still). `ripple: true` pushes later clips on that lane right instead of overlapping them. The new clip's id is `createdId`.",
            "addClip",
        ),
        command(
            "clips_add_sequence",
            "Place clips end to end",
            "Lays several media items (`mediaIds`, from the bin, in order) end to end starting at `start` seconds, each its media's length (5 s for a still), in one undoable step. With no `trackId` they go on the lowest lane free for the whole run; on a named lane, `ripple: true` makes room as a drop does. `createdId` is the last clip's id; `timeline_read` lists the rest.",
            "addClipsInSequence",
        ),
        command(
            "clip_trim",
            "Trim a clip",
            "Moves one edge of a clip by `delta` seconds of timeline: `edge` \"start\" with a positive delta shortens it from the head (the picture does not slide), \"end\" with a positive delta lengthens it. A clip is never shorter than 1/60 s or longer than its media allows. `ripple: true` closes or opens the gap behind it on that lane.",
            "trimClip",
        ),
        command(
            "clips_split",
            "Split clips",
            "Cuts each named clip in two at `time` seconds on the timeline. The first part keeps the id; the second gets a new one. Clips the time does not fall inside are left alone.",
            "splitClips",
        ),
        command(
            "clips_move",
            "Move clips",
            "Moves clips in one undoable step: each to a new `start` (seconds, at least 0) and `trackId`. Unknown ids are skipped.",
            "moveClips",
        ),
        command(
            "clips_remove",
            "Delete clips",
            "Deletes clips from the active timeline. `ripple: true` closes the gaps they leave on their lanes; false leaves the gaps.",
            "removeClips",
        )
        .destroying(),
        command(
            "clip_update",
            "Change a clip",
            "Changes only the fields given in `patch`: volume (gain, 1 is unchanged, may exceed 1), fadeIn/fadeOut (seconds), opacity (0-1), muted, flipH/flipV, blend, crop (fractions off each edge, null to remove), videoEffects and filters (the whole chain: a list of {id, params}; ids from `effects_list`), transitionIn ({id, duration, timing?, params?} on the cut into the clip, null to remove; timing is linear (default), easeIn, easeOut, easeInOut, smoothstep or spring. Optional generic temporal shutter controls live in params for the hybrid CUDA render path: shutter_angle 0-360 degrees (0/off by default) and shutter_samples 2-16 (default 16); remaining params are the selected transition's effect-specific controls. These controls are applied by the hybrid CUDA renderer, desktop WGPU monitor preview and local WGPU export; visual parity and GPU acceptance remain under verification), text (a title's style, null to remove), mask (see `clip_mask`), background (the clip's own background, null to follow the timeline's) and audioStream.",
            "updateClip",
        ),
        Tool {
            name: "clip_mask",
            title: "Mask a clip",
            description: "Keeps part of a clip's picture with a shape, or with `mask: null` takes the mask off. The mask is evaluated on the effective picture after crop and flips, before clip placement. `x`/`y` are centre offsets as fractions of that picture's width/height (positive right/down); `width`/`height` are fractions of its shorter side; `rotation` is clockwise degrees in picture space; `roundness` and `feather` are 0-1; `expansion` is -1 to 1 shorter-side units; `opacity` is independent of clip opacity (0 bypasses the mask completely, 1 applies it fully); `invert` keeps the outside. Use `mask_geometry` to convert canvas-pixel offsets and get a full-reveal keyframe that preserves the existing mask and PNG alpha. If the clip has an incoming transition, explicitly choose `transitionBehavior`: `preserve` keeps it and applies a static mask; `replace` removes only the incoming visual transition; `combine` keeps it and animates mask opacity to a full reveal. Combine defaults to the incoming transition's duration (or 25% of the clip when there is no incoming transition) and refuses to overwrite existing maskOpacity keys or animate a zero-opacity mask. `entranceStartAt`/`entranceEndAt` override normalized clip progress for combine. For an explicitly scoped compound child, supply `compoundGroupId`; parent masks use the compound style command.",
            read_only: false,
            destructive: true,
            idempotent: false,
            action: Action::Mask,
        },
        Tool {
            name: "compositing_inspect",
            title: "Inspect compositing stack",
            description: "Read-only inspection of one selected visual clip at a timeline instant or bounded time range, with optional output-section selection: reports clip opacity after keyframes, blend mode, crop, mask, incoming transition, overlapping visible layers below and above it, and a revision-bound reversible track-isolation plan. Layer results are capped at 32 by default (up to 128 with maxLayers). Alpha-channel availability is reported as unknown because the project model has no decoded alpha probe field; filenames and extensions are never used as proof. Use preview_frame for the actual composited pixels.",
            read_only: true,
            destructive: false,
            idempotent: true,
            action: Action::Production("compositing_inspect"),
        },
        Tool {
            name: "framing_plan",
            title: "Resolve fit/fill crop bounds",
            description: "Read-only geometry plan for ordinary clips without a Canvas viewport: provide decoded source dimensions, timeline canvas dimensions, optional source crop fractions, clip rotation and focal point. Returns source-pixel crop bounds, resolved scale/offset and support range, plus the frame-corner quadrilateral and axis-aligned visible-source envelope. This is a calculation, not a media probe, mutation or composited preview; use preview_frame/preview_frames to inspect the actual render.",
            read_only: true,
            destructive: false,
            idempotent: true,
            action: Action::Production("framing_plan"),
        },
        Tool {
            name: "mask_geometry",
            title: "Convert mask geometry",
            description: "Read-only calculation: provide decoded source dimensions, timeline canvas dimensions, optional crop fractions, effective composed X/Y scale and clip rotation, plus a desired mask-centre offset in canvas pixels. Returns renderer-matched fitted dimensions and picture-relative mask x/y, and flags offsets outside the native ±2 range instead of clamping. The full-reveal helper uses keyframe_set maskOpacity=0, which bypasses the shape without changing clip opacity, existing mask geometry or PNG alpha. Works for portrait, landscape and panoramic sources; does not render or mutate.",
            read_only: true,
            destructive: false,
            idempotent: true,
            action: Action::Production("mask_geometry"),
        },
        command(
            "clip_stabilize",
            "Stabilize a clip",
            "Takes the camera's shake out of a video clip, or with `stabilize: null` stops. `smoothness` 0-1 (low keeps pans and removes jitter, high leaves only the slowest moves), `maxZoom` (at least 1) is how far the picture may be enlarged to hide the moving edges, `tripod: true` locks the frame entirely. The shake is measured when the clip is previewed or exported.",
            "setClipStabilize",
        ),
        command(
            "clip_frame",
            "Fit or fill the frame",
            "Sizes a picture to the frame without stretching: `framing` \"fit\" shows all of it (bars where the shapes differ), \"fill\" covers the frame and crops the overhang. Optional `focalX`/`focalY` (0-1 of the cropped picture; 0.5/0.5 is centre/reset) keeps that point aligned to the frame centre. `at` is normalized clip progress for keyed scale and position. Missing media references and missing/zero dimension metadata return actionable errors; preview checks file availability. Fill is refused if the focal point or scale limit exposes blank canvas. Focal positioning on Canvas viewport clips is currently refused.",
            "frameClip",
        ),
        command(
            "timeline_background",
            "Set the background",
            "Sets what shows behind pictures that do not cover the frame, on a whole timeline (`timelineId` from `timeline_read`): `{\"kind\": \"none\"}` (black), `{\"kind\": \"blur\", \"amount\": 0-1}` (the clip itself, enlarged and blurred), `{\"kind\": \"color\", \"color\": \"#rrggbb\"}` or `{\"kind\": \"image\", \"mediaId\": ...}`. One clip's own background is `clip_update`'s `background`.",
            "setTimelineBackground",
        ),
        command(
            "clip_transform",
            "Place, scale or rotate a clip",
            "Sets a picture's placement; only the fields given change. scale 0.05-8 (1 fits the frame), offsetX/offsetY as fractions of the frame's width/height from the centre (positive is right/down, within ±3), rotation in degrees, stretchX/stretchY 0.1-10.",
            "setClipTransform",
        ),
        command(
            "clip_speed",
            "Change a clip's speed",
            "Plays a clip faster or slower: `speed` from 0.0625 to 16 (2 is double speed). The same stretch of source is kept, so the clip's length on the timeline changes.",
            "setClipSpeed",
        ),
        command(
            "title_add",
            "Add a title",
            "Places a title (text over the picture) at `start` seconds for `duration` seconds (4 s when absent). `style` sets the words and look - `content`, `fontFamily`, `fontSize` (fraction of frame height, 0.09 by default), `fontWeight` (100-900), `color` (\"#rrggbb\"), `align`, `background`, `strokeWidth`... - and needs only the fields that differ from the default. `offsetY` places it vertically as a fraction of frame height from the centre (positive is down). With no `trackId` and `above: true` it lands on a lane above the picture. The new clip's id is `createdId`.",
            "addTextClip",
        ),
        Tool {
            name: "captions_add",
            title: "Add captions",
            description: "Places a run of captions in one undoable step: one title per entry, from `start` to `end` seconds, each on a lane above the picture. `style` applies to all of them (its `content` is ignored); without one they look like the window's captions - Hanken Grotesk, weight 600, 0.04 of the frame high. `offsetY` is where they sit, as a fraction of frame height from the centre: 0.35 (the default) is near the bottom, 0 the middle, -0.35 the top.",
            read_only: false,
            destructive: false,
            idempotent: false,
            action: Action::Captions,
        },
        command(
            "keyframe_set",
            "Set a keyframe",
            "Animates a clip: puts a key on `property` (scale, offsetX, offsetY, rotation, opacity, volume, or a mask's maskX, maskY, maskWidth, maskHeight, maskRotation, maskRoundness, maskFeather, maskExpansion, maskOpacity) at `at`, a fraction of the clip's length from 0 (its start) to 1 (its end), holding `value` in the property's own units - the number the inspector shows. A key already within a hair of `at` is replaced. `ease` is how the value is approached: [x1, y1, x2, y2] like a CSS cubic-bezier, linear when absent.",
            "setClipKey",
        ),
        command(
            "keyframe_clear",
            "Remove a keyframe",
            "Removes the key on `property` at `at` (a fraction of the clip's length), if there is one.",
            "clearClipKey",
        )
        .destroying(),
        command(
            "effect_layer_add",
            "Add an effect layer",
            "Places an effect or look as a layer over the timeline: from `start` for `duration` seconds (5 s when absent), it treats everything beneath it. `effectId` is a package id from `effects_list`; the layer's opacity (via `clip_update`) is how strongly it applies. To put an effect on one clip instead, set that clip's `videoEffects` with `clip_update`.",
            "addLayerClip",
        ),
        command(
            "effect_key_set",
            "Animate an effect parameter",
            "Puts a key on one parameter (`key`, from `effects_list`) of one effect in a clip's chain (`entry`, its index in the clip's videoEffects, from 0) at `at` (a fraction of the clip's length, 0-1), holding `value` in the parameter's own units. Keep the value within the range `effects_list` gives.",
            "setEffectKey",
        ),
        command(
            "track_add",
            "Add a lane",
            "Adds a lane to the active timeline: on top, or with `bottom: true` under every other. Its id is `createdId`.",
            "addTrack",
        ),
        method(
            "effects_list",
            "List effects",
            "Every effect package this build has - id, name, kind (\"effect\", \"filter\", \"audio\", \"transition\" or \"generator\"), category and each parameter's key, range, default and unit - so an effect chain, a layer or a transition can be built correctly. `kind` narrows the list.",
            "catalogue.list",
            Raw,
        )
        .reading(),
        method(
            "template_list",
            "List templates",
            "The template library: each template's folder, name and the slots (placeholder media ids) a project made from it must fill.",
            "template.list",
            Raw,
        )
        .reading(),
        method(
            "template_instantiate",
            "Make a project from a template",
            "Makes a project from a template - `template` (its folder), `location` and `name` as for `project_create` - with every slot filled by a file (`fills`: [{mediaId, file}]). Opens it and returns its summary.",
            "template.instantiate",
            Summary,
        ),
        method(
            "export_start",
            "Start an export",
            "Starts rendering an open project's active timeline to `output` (an .mp4 path), as the window's Export does. Returns at once with a `job` id; follow it with `export_wait` or `export_status`. Optional: crf (quality, lower is better, 20 by default), preset (x264 speed, \"medium\"), width/height, rateNum/rateDen, codec (\"h264\", \"hevc\" or \"av1\"), tenBit, colorRange, hdr. One export runs at a time; another is refused as busy.",
            "export.run",
            Raw,
        ),
        method(
            "export_status",
            "Export status",
            "How an export job stands, at once: `state` (\"running\", \"done\", \"cancelled\" or \"failed\"), `stage` (\"cutout\", \"stabilize\", \"video\", \"audio\", \"mux\"), frames done of total, `fraction` of the stage (0-1), and once done the file and its size, or the error.",
            "export.status",
            Raw,
        )
        .reading(),
        Tool {
            name: "export_wait",
            title: "Wait for an export",
            description: "Waits for an export job to end, up to `timeoutSeconds` (60 by default, 600 at most), reporting progress as it goes, and returns its status as `export_status` does. If it is still running when the time is up, call it again.",
            read_only: true,
            destructive: false,
            idempotent: true,
            action: Action::ExportWait,
        },
        method(
            "export_cancel",
            "Cancel an export",
            "Stops a running export job at its next frame; it then ends as \"cancelled\".",
            "export.cancel",
            Raw,
        )
        .destroying(),
        Tool {
            name: "preview_frame",
            title: "Preview a frame",
            description: "Renders the true composited frame at `time` seconds on an open project's timeline and returns it as an image to look at - titles, effects and transforms included. Live and headless. Default fits within 1280 pixels; live is inline-only and bounded to 1280 per side. Headless supports larger sizes (8192 at most) or writing a PNG with output.",
            read_only: true,
            destructive: false,
            idempotent: true,
            action: Action::PreviewFrame,
        },
        Tool {
            name: "preview_frames",
            title: "Preview sequential frames",
            description: "Live and Headless. Start a revision-pinned batch and wait for its ordered composited PNG samples. Up to 32 timestamps; 8 frames per call by default (batchLimit 1–32), concurrency 1–2. Every frame uses one immutable project snapshot. Returns partial results, stable frame IDs, retry/pending IDs, first-frame and per-frame timings, render/cache metrics and memory usage.",
            read_only: true,
            destructive: false,
            idempotent: false,
            action: Action::PreviewFrames,
        },
        Tool {
            name: "media_visual_previews",
            title: "Preview source media",
            description: "Headless accepts ordinary exact local image/video paths. Live accepts only completed HyperFrames renders created by this MCP session; each path is matched to its session job and validated inside the open project's HyperFrames/renders folder. Live previews sampled render frames, not arbitrary source-media paths. Up to 8 exact paths per call; use paths from the C Builder media inventory. Read-only.",
            read_only: true,
            destructive: false,
            idempotent: true,
            action: Action::MediaVisualPreviews,
        },
        method(
            "preview_frames_start",
            "Start asynchronous preview batch",
            "Start a revision-pinned preview job and return its stable job ID immediately. Poll preview_frames_status for progress and partial images; use preview_frames_cancel to stop while retaining completed frames.",
            "preview.frames.start",
            Raw,
        ).reading(),
        Tool {
            name: "preview_frames_status",
            title: "Preview batch status",
            description: "Read job state, progress, per-frame results and retained PNGs. Set includeFrames:false to poll metadata only, or afterIndex to fetch only newer frame images. Jobs and partial results are retained for 30 minutes while the project remains open; at most eight jobs are retained per manager. Status includes first-frame latency, per-frame elapsed time and bounded cache/result-memory usage.",
            read_only: true,
            destructive: false,
            idempotent: true,
            action: Action::PreviewFramesStatus,
        },
        method(
            "preview_frames_cancel",
            "Cancel preview batch",
            "Cancel a running preview job. Frames already completed remain available through preview_frames_status and can be resumed.",
            "preview.frames.cancel",
            Raw,
        ).idempotent(),
        method(
            "preview_frames_resume",
            "Resume or retry preview batch",
            "Create a new job from a retained job: mode=failed retries only failed frames, mode=pending renders unfinished frames, and mode=all reuses valid cache entries where possible. Previously successful frames are marked reused and remain available from sourceJob. Refuses stale project revisions.",
            "preview.frames.resume",
            Raw,
        ),
    ]
}

/// What a tool call came to: MCP content, and whether it is an error the
/// agent should read and correct.
pub struct Outcome {
    /// The content blocks.
    pub content: Vec<Value>,
    /// The same result as JSON, for a client that reads it structured.
    pub structured: Option<Value>,
    /// A tool execution error.
    pub is_error: bool,
}

impl Outcome {
    fn json(value: Value) -> Outcome {
        let text = serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string());
        Outcome {
            content: vec![json!({ "type": "text", "text": text })],
            structured: value.is_object().then_some(value),
            is_error: false,
        }
    }

    fn error(error: &ApiError) -> Outcome {
        let code = serde_json::to_value(error.code)
            .ok()
            .and_then(|code| code.as_str().map(str::to_owned))
            .unwrap_or_default();
        Outcome {
            content: vec![
                json!({ "type": "text", "text": format!("{} (code: {code})", error.message) }),
            ],
            structured: Some(json!({ "error": { "code": code, "message": error.message } })),
            is_error: true,
        }
    }
}

/// What a call may use besides its arguments.
pub struct Context<'a> {
    /// Where requests go.
    pub backend: &'a mut dyn Backend,
    /// Set when the client cancels the call.
    pub cancelled: &'a AtomicBool,
    /// Reports progress, when the client asked for it: done so far, out
    /// of a total, and a sentence.
    pub progress: Option<&'a dyn Fn(f64, f64, String)>,
}

/// The tools with their schemas, made once.
pub struct Toolbox {
    tools: Vec<(Tool, Value)>,
    schemas: Schemas,
    // Immutable, per-process catalogue shared by Live and Headless.
    listed: Vec<Value>,
    capabilities: &'static crate::capabilities::Registry,
}

impl Toolbox {
    /// Every tool in [`catalogue`], with the schema the API gives it.
    /// Panics on a tool whose method or command the API does not have: a
    /// test builds this, so the panic is a failed build, not a user's.
    pub fn new() -> Toolbox {
        Self::new_for_mode("live")
    }

    /// Builds discovery for the connected backend mode.
    pub fn new_for_mode(mode: &str) -> Toolbox {
        let schemas = Schemas::generate();
        let tools: Vec<(Tool, Value)> = catalogue()
            .into_iter()
            .map(|tool| {
                let schema = input_schema(&schemas, &tool)
                    .unwrap_or_else(|| panic!("the API has nothing for the {} tool", tool.name));
                (tool, schema)
            })
            .collect();
        let capabilities = crate::capabilities::registry();
        let listed = Self::advertise(&tools, capabilities, mode);
        Toolbox {
            tools,
            schemas,
            listed,
            capabilities,
        }
    }

    /// `tools/list`'s complete list, independent of transport pagination.
    pub fn list(&self) -> Vec<Value> {
        self.listed.clone()
    }

    fn advertise(
        tools: &[(Tool, Value)],
        capabilities: &crate::capabilities::Registry,
        mode: &str,
    ) -> Vec<Value> {
        tools
            .iter()
            .map(|(tool, schema)| {
                // Keep the full internal schema for request validation.
                // Production tools already have deliberately concise schemas;
                // compact the generated legacy schemas only for discovery.
                let mut discovery_schema =
                    if matches!(&tool.action, Action::Production(_) | Action::Filesystem(_)) {
                        schema.clone()
                    } else {
                        crate::schema::compact(schema.clone())
                    };
                if let Action::Production(name) = tool.action {
                    if let Some(capability) = capabilities.schema_extension(name, mode) {
                        discovery_schema["x-scene-builder-capability"] = capability;
                    }
                }
                // Keep small, simple schemas inline for older clients.
                // Large schemas already use local references; sharing exact
                // repeated nodes is lossless and never changes request handling.
                let discovery_schema = if discovery_schema.to_string().len() >= 4096 {
                    crate::schema::share_discovery_nodes(discovery_schema)
                } else {
                    discovery_schema
                };
                json!({
                    "name": tool.name,
                    "title": tool.title,
                    "description": tool.description,
                    "inputSchema": discovery_schema,
                    "annotations": {
                        "title": tool.title,
                        "readOnlyHint": tool.read_only,
                        "destructiveHint": tool.destructive,
                        "idempotentHint": tool.idempotent,
                        "openWorldHint": false,
                    },
                })
            })
            .collect()
    }

    /// Ordinary discovery returns the complete catalogue. Clients opt in
    /// to cursor pagination with an explicit byte target.
    pub fn list_page(&self, params: &Value) -> Result<Value, String> {
        let target = params.pointer("/_meta/scenebuilder.toolsPageBytes");
        let cursor = params.get("cursor");
        if target.is_none() && cursor.is_none() {
            return Ok(json!({"tools": &self.listed}));
        }
        let (offset, budget) = if let Some(cursor) = cursor {
            let cursor = cursor
                .as_str()
                .ok_or("tools/list cursor must be a string")?;
            let rest = cursor
                .strip_prefix("sb-tools-v1:")
                .ok_or("invalid tools/list cursor")?;
            let (offset, budget) = rest.split_once(':').ok_or("invalid tools/list cursor")?;
            let offset = offset
                .parse::<usize>()
                .map_err(|_| "invalid tools/list cursor offset")?;
            let budget = budget
                .parse::<usize>()
                .map_err(|_| "invalid tools/list cursor budget")?;
            if offset == 0 || !(MIN_PAGE_BYTES..=MAX_PAGE_BYTES).contains(&budget) {
                return Err("invalid tools/list cursor".into());
            }
            if let Some(target) = target {
                if target.as_u64() != Some(budget as u64) {
                    return Err(
                        "tools/list page budget cannot change within a cursor sequence".into(),
                    );
                }
            }
            (offset, budget)
        } else {
            let budget = match target {
                Some(target) => target
                    .as_u64()
                    .filter(|n| (MIN_PAGE_BYTES as u64..=MAX_PAGE_BYTES as u64).contains(n))
                    .ok_or("tools/list page byte target must be an integer from 16384 to 262144")?
                    as usize,
                None => return Err("tools/list pagination requires a page byte target".into()),
            };
            (0, budget)
        };
        let listed = &self.listed;
        if offset == 0 && discovery_size(listed) <= budget {
            return Ok(json!({"tools": listed}));
        }
        if offset >= listed.len() && (offset != 0 || !listed.is_empty()) {
            return Err("tools/list cursor is outside the catalogue".into());
        }
        let mut page = Vec::new();
        // Include envelope/cursor headroom; never split an individual schema.
        let mut bytes = 128usize;
        for tool in listed.iter().skip(offset) {
            let size = tool.to_string().len() + 1;
            if !page.is_empty() && bytes.saturating_add(size) > budget {
                break;
            }
            bytes = bytes.saturating_add(size);
            page.push(tool.clone());
        }
        let end = offset + page.len();
        let mut result = json!({"tools": page});
        if end < listed.len() {
            result["nextCursor"] = json!(format!("sb-tools-v1:{end}:{budget}"));
        }
        Ok(result)
    }

    /// A read-only fingerprint of exactly what this stdio process advertises.
    /// It diagnoses a stale client registry without claiming remote refresh.
    pub fn discovery_report(&self) -> Value {
        let listed = self.list();
        let bytes = serde_json::to_vec(&listed).expect("serializable discovery");
        // Stable FNV-1a, diagnostic only (not an authorization digest).
        let fingerprint = bytes.iter().fold(0xcbf29ce484222325u64, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x100000001b3)
        });
        let names: Vec<_> = listed.iter().map(|tool| &tool["name"]).collect();
        let schema = |name: &str| {
            listed
                .iter()
                .find(|tool| tool["name"].as_str() == Some(name))
                .map(|tool| &tool["inputSchema"])
        };
        let sfx_family = schema("preset_catalogue")
            .and_then(|s| s.pointer("/properties/family/enum"))
            .and_then(Value::as_array)
            .is_some_and(|values| values.contains(&json!("sfx")));
        let sfx_add = schema("batch_edit").is_some_and(|s|
            crate::schema::check(s, &json!({"path":"/tmp/Cut","expectedRevision":"fixture-revision","batchId":"sfx-batch",
                "operations":[{"action":"sfx_add","operationId":"sfx-op-1","mediaId":"m1","trackId":"t1","start":1.25,"volume":0.26}]}), s, "batch_edit").is_ok());
        json!({"fingerprint":format!("{fingerprint:016x}"),"toolCount":listed.len(),
            "schemaBytes":discovery_size(&listed),"toolNames":names,
            "schemaBudgetBytes":DISCOVERY_WARNING_BYTES,
            "schemaBudgetExceeded":discovery_size(&listed)>DISCOVERY_WARNING_BYTES,
            "largestToolBytes":listed.iter().map(|tool| tool.to_string().len()).max().unwrap_or(0),
            "toolSchemaBytes":listed.iter().map(|tool| (tool["name"].as_str().unwrap_or("").to_owned(), json!(tool.to_string().len()))).collect::<Map<String, Value>>(),
            "toolPagination":{"optIn":true,"automatic":false,"defaultPageBytes":null,
                "pageBytesMetaKey":"scenebuilder.toolsPageBytes",
                "minPageBytes":MIN_PAGE_BYTES,"maxPageBytes":MAX_PAGE_BYTES},
            "sfx":{"library":self.find("sfx_library").is_some(),"catalogue":sfx_family,
                "batchAdd":sfx_add,"narrationSync":self.find("narration_sync_plan").is_some()},
            "filesystem":{"readOnly":false,"writeRequiresConfirm":true,"overwrite":false,"deleteMode":"workspace Trash","rootScope":"SceneBuilder Desktop folder only","windowsOnly":true,"recursive":true,"unlimitedDepthByDefault":true,"search":true,"pagination":true,"resumable":true},
            "scope":"local stdio registry; remote client discovery must be verified separately"})
    }

    /// The tool called `name`, with its schema.
    pub fn find(&self, name: &str) -> Option<&(Tool, Value)> {
        self.tools.iter().find(|(tool, _)| tool.name == name)
    }

    /// The schemas tools are cut from.
    pub fn schemas(&self) -> &Schemas {
        &self.schemas
    }

    /// Runs the tool `name`; `None` when there is no such tool.
    pub fn call(&self, name: &str, arguments: Value, context: Context<'_>) -> Option<Outcome> {
        let (tool, schema) = self.find(name)?;
        let mode = context.backend.describe()["mode"]
            .as_str()
            .unwrap_or("unknown")
            .to_owned();
        let arguments = match arguments {
            Value::Null => Value::Object(Map::new()),
            other => other,
        };
        // Enforce the advertised contract before either backend dispatches.
        if let Err(why) = crate::schema::check(schema, &arguments, schema, name) {
            return Some(Outcome::error(&ApiError::invalid(why)));
        }
        Some(match run(tool, arguments, context) {
            Ok(mut outcome) => {
                if matches!(tool.action, Action::Version) {
                    if let Some(mut value) = outcome.structured.take() {
                        value["mcp"]["discovery"] = self.discovery_report();
                        value["mcp"]["capabilities"] = self.capabilities.summary(&mode);
                        outcome = Outcome::json(value);
                    }
                }
                outcome
            }
            Err(error) => Outcome::error(&error),
        })
    }
}

impl Default for Toolbox {
    fn default() -> Self {
        Toolbox::new()
    }
}

/// Default discovery budget uses the existing maximum supported page target.
/// Also serves as an advisory aggregate telemetry threshold, not a validity limit.
pub(crate) const DISCOVERY_WARNING_BYTES: usize = MAX_PAGE_BYTES;
const MIN_PAGE_BYTES: usize = 16_384;
const MAX_PAGE_BYTES: usize = 262_144;

fn discovery_size(tools: &[Value]) -> usize {
    serde_json::to_vec(&json!({"tools": tools}))
        .expect("serializable tools")
        .len()
}

/// The schema a tool's arguments follow.
fn input_schema(schemas: &Schemas, tool: &Tool) -> Option<Value> {
    match tool.action {
        Action::Method { method, .. } => schemas.method(method),
        Action::Command { op } => schemas.command(op),
        Action::Version => schemas.method("version"),
        Action::TimelineRead => schemas.method("project.get"),
        Action::Production(name) => Some(crate::production::schema(name)),
        Action::Filesystem(name) => Some(crate::filesystem::schema(name)),
        Action::ExportWait => {
            let mut schema = schemas.method("export.status")?;
            schema["properties"]["timeoutSeconds"] = json!({
                "type": "number",
                "minimum": 0,
                "maximum": WAIT_LONGEST,
                "default": WAIT_DEFAULT,
                "description": "How long to wait, in seconds.",
            });
            Some(schema)
        }
        Action::PreviewFrame => schemas.method("preview.frame"),
        Action::MediaProbe => schemas.method("media.probe"),
        Action::PreviewFramesStatus => schemas.method("preview.frames.status"),
        Action::PreviewFrames => Some(json!({
            "type": "object", "additionalProperties": false,
            "properties": {
                "path": schemas.method("project.get")?.pointer("/properties/path")?.clone(),
                "times": {"type":"array","minItems":1,"maxItems":SAMPLE_MAX_FRAMES,"items":{"type":"number","minimum":0}},
                "maxSide": {"type":"integer","minimum":64,"maximum":SAMPLE_MAX_SIDE,"default":480},
                "requestId": {"type":"string","minLength":1,"maxLength":128,"description":"Stable caller-supplied identifier for correlating a preview batch and its retries."},
                "frameIds": {"type":"array","minItems":1,"maxItems":SAMPLE_MAX_FRAMES,"items":{"type":"string","minLength":1,"maxLength":128},"description":"Optional unique IDs aligned one-to-one with times; reuse the same IDs when retrying selected frames."},
                "startIndex": {"type":"integer","minimum":0,"maximum":SAMPLE_MAX_FRAMES-1,"default":0,"description":"First timestamp index to process when resuming the original ordered times array."},
                "batchLimit": {"type":"integer","minimum":1,"maximum":SAMPLE_MAX_BATCH,"default":SAMPLE_DEFAULT_BATCH,"description":"Maximum frames rendered in this request; keeps preview calls bounded."},
                "concurrency": {"type":"integer","minimum":1,"maximum":2,"default":2,"description":"Maximum simultaneous frame workers for this batch. The shared manager serializes batches and caps total workers at two to protect the live editor."}
            }, "required":["path","times"]
        })),
        Action::MediaVisualPreviews => Some(json!({
            "type":"object","additionalProperties":false,
            "properties":{
                "paths":{"type":"array","minItems":1,"maxItems":8,"items":{"type":"string","minLength":1,"maxLength":4096},
                    "description":"Exact image/video paths returned by the C Builder media inventory."},
                "framesPerVideo":{"type":"integer","minimum":2,"maximum":12,"default":6},
                "height":{"type":"integer","minimum":64,"maximum":240,"default":160}
            },
            "required":["paths"]
        })),
        Action::Mask => {
            let command = schemas.command("setClipMask")?;
            let mut mask = schemas.def("ClipMask")?;
            mask["type"] = json!(["object", "null"]);
            mask["description"] = json!("The shape and its numbers, or null to take the mask off.");
            Some(json!({
                "type": "object",
                "properties": {
                    "path": command.pointer("/properties/path")?.clone(),
                    "clipId": command.pointer("/properties/clipId")?.clone(),
                    "mask": mask,
                    "compoundGroupId": {"type":"string","minLength":1,"description":"Explicit compound child scope; omitted for ordinary clips."},
                    "transitionBehavior": command.pointer("/properties/transitionBehavior")?.clone(),
                    "entranceStartAt": command.pointer("/properties/entranceStartAt")?.clone(),
                    "entranceEndAt": command.pointer("/properties/entranceEndAt")?.clone(),
                },
                "required": ["path", "clipId", "mask"],
            }))
        }
        Action::Captions => {
            let path = schemas
                .method("project.get")?
                .pointer("/properties/path")?
                .clone();
            let mut style = schemas.def("TextStyle")?;
            style["description"] = json!(
                "The look every caption shares, as a title's style; only the fields that differ from the default are needed. Its content is replaced by each caption's text."
            );
            Some(json!({
                "type": "object",
                "properties": {
                    "path": path,
                    "captions": {
                        "type": "array",
                        "minItems": 1,
                        "description": "The captions, each shown from start to end.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "start": { "type": "number", "minimum": 0, "description": "When it appears, in seconds on the timeline." },
                                "end": { "type": "number", "minimum": 0, "description": "When it goes, in seconds on the timeline; after start." },
                                "text": { "type": "string", "description": "The words. A newline breaks the line." },
                            },
                            "required": ["start", "end", "text"],
                        },
                    },
                    "style": style,
                    "offsetY": {
                        "type": "number",
                        "default": 0.35,
                        "minimum": -3,
                        "maximum": 3,
                        "description": "Vertical placement as a fraction of frame height from the centre, positive down.",
                    },
                },
                "required": ["path", "captions"],
            }))
        }
    }
}

/// A request from a method's arguments.
fn request(method: &str, mut arguments: Value) -> Result<Request, ApiError> {
    let Some(fields) = arguments.as_object_mut() else {
        return Err(ApiError::invalid("the arguments are an object"));
    };
    fields.insert("method".to_owned(), json!(method));
    serde_json::from_value(arguments)
        .map_err(|error| ApiError::invalid(format!("invalid arguments: {error}")))
}

/// `edit.apply` of one command, from the command's arguments and the
/// project's `path` beside them.
fn edit(op: &str, mut arguments: Value) -> Result<Request, ApiError> {
    let Some(fields) = arguments.as_object_mut() else {
        return Err(ApiError::invalid("the arguments are an object"));
    };
    let path = fields
        .remove("path")
        .ok_or_else(|| ApiError::invalid("invalid arguments: missing field `path`"))?;
    fields.insert("op".to_owned(), json!(op));
    request("edit.apply", json!({ "path": path, "command": arguments }))
}

fn run(tool: &Tool, arguments: Value, context: Context<'_>) -> Result<Outcome, ApiError> {
    let backend = context.backend;
    match tool.action {
        Action::Method { method, reply } => {
            let result = backend.call(request(method, arguments)?)?;
            Ok(Outcome::json(match reply {
                Reply::Raw => result,
                Reply::Summary => summary::view(&result),
            }))
        }
        Action::Command { op } => {
            let result = backend.call(edit(op, arguments)?)?;
            Ok(Outcome::json(summary::view(&result)))
        }
        Action::Version => {
            let mut result = backend.call(request("version", arguments)?)?;
            result["mcp"] = backend.describe();
            Ok(Outcome::json(result))
        }
        Action::TimelineRead => {
            let result = backend.call(request("project.get", arguments)?)?;
            Ok(Outcome::json(summary::view(&result)))
        }
        Action::Production(name) => Ok(Outcome::json(crate::production::run(
            name, arguments, backend,
        )?)),
        Action::Filesystem(name) => Ok(Outcome::json(crate::filesystem::run(
            name,
            arguments,
            backend,
            context.cancelled,
        )?)),
        Action::Captions => {
            let result = backend.call(captions(arguments)?)?;
            Ok(Outcome::json(summary::view(&result)))
        }
        Action::ExportWait => export_wait(arguments, backend, context.cancelled, context.progress),
        Action::PreviewFrame => preview(arguments, backend),
        Action::MediaProbe => media_probe(arguments, backend),
        Action::PreviewFrames => {
            preview_frames(arguments, backend, context.cancelled, context.progress)
        }
        Action::MediaVisualPreviews => {
            media_visual_previews(arguments, backend, context.cancelled, context.progress)
        }
        Action::PreviewFramesStatus => {
            let result = backend.call(request("preview.frames.status", arguments)?)?;
            preview_frames_status_outcome(result)
        }
        Action::Mask => {
            let result = backend.call(mask(arguments)?)?;
            Ok(Outcome::json(summary::view(&result)))
        }
    }
}

/// `clip_mask`: set a mask with an explicit incoming-transition policy.
fn mask(mut arguments: Value) -> Result<Request, ApiError> {
    let invalid = |why: &str| ApiError::invalid(format!("invalid arguments: {why}"));
    let fields = arguments
        .as_object_mut()
        .ok_or_else(|| invalid("the arguments are an object"))?;
    let path = fields
        .remove("path")
        .ok_or_else(|| invalid("missing field `path`"))?;
    let clip = fields
        .remove("clipId")
        .ok_or_else(|| invalid("missing field `clipId`"))?;
    let mask = fields
        .remove("mask")
        .ok_or_else(|| invalid("missing field `mask`"))?;
    let compound = fields.remove("compoundGroupId");
    let transition_behavior = fields.remove("transitionBehavior");
    let entrance_start_at = fields.remove("entranceStartAt");
    let entrance_end_at = fields.remove("entranceEndAt");
    if let Some(unknown) = fields.keys().next() {
        return Err(invalid(&format!("unknown field `{unknown}`")));
    }
    let mut command_args = json!({"clipId":clip.clone(),"mask":mask.clone()});
    if let Some(value) = transition_behavior.clone() {
        command_args["transitionBehavior"] = value;
    }
    if let Some(value) = entrance_start_at {
        command_args["entranceStartAt"] = value;
    }
    if let Some(value) = entrance_end_at {
        command_args["entranceEndAt"] = value;
    }
    if let Some(group) = compound {
        let group = group
            .as_str()
            .filter(|id| !id.trim().is_empty())
            .ok_or_else(|| invalid("compoundGroupId must be a nonempty string"))?;
        let mut command = command_args;
        command["op"] = json!("setClipMask");
        edit(
            "editCompoundChildren",
            json!({
                "path": path, "groupId": group, "lockedTracks": [],
                "command": command
            }),
        )
    } else {
        command_args["path"] = path;
        edit("setClipMask", command_args)
    }
}

/// `captions_add`: one batch of titles.
fn captions(mut arguments: Value) -> Result<Request, ApiError> {
    let invalid = |why: &str| ApiError::invalid(format!("invalid arguments: {why}"));
    let fields = arguments
        .as_object_mut()
        .ok_or_else(|| invalid("the arguments are an object"))?;
    let path = fields
        .remove("path")
        .ok_or_else(|| invalid("missing field `path`"))?;
    let captions = match fields.remove("captions") {
        Some(Value::Array(captions)) if !captions.is_empty() => captions,
        _ => return Err(invalid("`captions` is a list of {start, end, text}")),
    };
    let offset = match fields.remove("offsetY") {
        None | Some(Value::Null) => 0.35,
        Some(value) => value
            .as_f64()
            .ok_or_else(|| invalid("`offsetY` is a number"))?,
    };
    let style = match fields.remove("style") {
        None | Some(Value::Null) => json!({
            "fontFamily": "Hanken Grotesk",
            "fontSize": 0.04,
            "fontWeight": 600,
        }),
        Some(Value::Object(style)) => Value::Object(style),
        Some(_) => return Err(invalid("`style` is an object")),
    };
    if let Some(unknown) = fields.keys().next() {
        return Err(invalid(&format!("unknown field `{unknown}`")));
    }
    let mut commands = Vec::with_capacity(captions.len());
    for (index, caption) in captions.iter().enumerate() {
        let number = |key: &str| caption.get(key).and_then(Value::as_f64);
        let (Some(start), Some(end), Some(text)) = (
            number("start"),
            number("end"),
            caption.get("text").and_then(Value::as_str),
        ) else {
            return Err(invalid(&format!(
                "caption {index} needs a start, an end and a text"
            )));
        };
        if !(start >= 0.0 && end > start) {
            return Err(invalid(&format!(
                "caption {index} ends at {end} s, not after its start at {start} s"
            )));
        }
        let mut style = style.clone();
        style["content"] = json!(text);
        commands.push(json!({
            "op": "addTextClip",
            "trackId": null,
            "above": true,
            "start": start,
            "duration": end - start,
            "style": style,
            "offsetY": offset,
        }));
    }
    request(
        "edit.apply",
        json!({ "path": path, "command": { "op": "batch", "commands": commands } }),
    )
}

/// `export_wait`: the job's status once it has ended, or when the time is
/// up, with progress reported on the way.
fn export_wait(
    mut arguments: Value,
    backend: &mut dyn Backend,
    cancelled: &AtomicBool,
    progress: Option<&dyn Fn(f64, f64, String)>,
) -> Result<Outcome, ApiError> {
    let timeout = match arguments
        .as_object_mut()
        .and_then(|fields| fields.remove("timeoutSeconds"))
    {
        None | Some(Value::Null) => WAIT_DEFAULT,
        Some(value) => value
            .as_f64()
            .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
            .ok_or_else(|| {
                ApiError::invalid("invalid arguments: `timeoutSeconds` is a number of seconds")
            })?
            .min(WAIT_LONGEST),
    };
    let status = request("export.status", arguments)?;
    let until = Instant::now() + Duration::from_secs_f64(timeout);
    let mut reported = -1.0_f64;
    loop {
        let mut current = backend.call(status.clone())?;
        let running = current["state"] == "running";
        if let Some(progress) = progress {
            let stage = current["stage"].as_str().unwrap_or_default();
            let place = STAGES.iter().position(|known| *known == stage).unwrap_or(0) as f64;
            let fraction = current["fraction"].as_f64().unwrap_or(0.0).clamp(0.0, 1.0);
            let overall = if running {
                ((place + fraction) / STAGES.len() as f64 * 100.0).min(99.9)
            } else {
                100.0
            };
            // A progress value must rise; a stage that starts over at 0
            // says nothing new until it passes where the last one was.
            if overall > reported {
                reported = overall;
                let frames = match (current["frame"].as_i64(), current["total"].as_i64()) {
                    (Some(frame), Some(total)) if total > 0 => format!(" {frame}/{total}"),
                    _ => String::new(),
                };
                let state = current["state"].as_str().unwrap_or_default();
                progress(
                    (overall * 10.0).round() / 10.0,
                    100.0,
                    format!("{state} {stage}{frames}").trim().to_owned(),
                );
            }
        }
        if !running {
            return Ok(Outcome::json(current));
        }
        if cancelled.load(Ordering::Relaxed) {
            return Err(ApiError::new(
                ErrorCode::Cancelled,
                "stopped waiting; the export goes on",
            ));
        }
        if Instant::now() >= until {
            current["note"] = json!("still running: call export_wait again, or export_status");
            return Ok(Outcome::json(current));
        }
        std::thread::sleep(POLL);
    }
}

/// `preview_frame`: the picture as an image, or the file written.
fn preview(mut arguments: Value, backend: &mut dyn Backend) -> Result<Outcome, ApiError> {
    let wants_file = arguments
        .get("output")
        .is_some_and(|output| !output.is_null());
    let sized = ["width", "height"]
        .iter()
        .all(|key| arguments.get(*key).is_some_and(|value| !value.is_null()));
    if !wants_file && !sized {
        // The timeline's own frame, fitted within PREVIEW_SIDE.
        let path = arguments.get("path").cloned().unwrap_or(Value::Null);
        let view = backend.call(request("project.get", json!({ "path": path }))?)?;
        let width = view
            .pointer("/settings/width")
            .and_then(Value::as_f64)
            .unwrap_or(1920.0);
        let height = view
            .pointer("/settings/height")
            .and_then(Value::as_f64)
            .unwrap_or(1080.0);
        let scale = (PREVIEW_SIDE / width.max(height)).min(1.0);
        if let Some(fields) = arguments.as_object_mut() {
            fields.insert(
                "width".to_owned(),
                json!(((width * scale).round() as u32).max(1)),
            );
            fields.insert(
                "height".to_owned(),
                json!(((height * scale).round() as u32).max(1)),
            );
        }
    }
    let time = arguments.get("time").cloned().unwrap_or(Value::Null);
    let result = backend.call(request("preview.frame", arguments)?)?;
    let Some(png) = result.get("png").and_then(Value::as_str) else {
        return Ok(Outcome::json(result));
    };
    Ok(Outcome {
        content: vec![
            json!({ "type": "image", "data": png, "mimeType": "image/png" }),
            json!({
                "type": "text",
                "text": format!("The frame at {time} s, {}×{}.", result["width"], result["height"]),
            }),
        ],
        structured: Some(
            json!({ "width": result["width"], "height": result["height"], "time": time }),
        ),
        is_error: false,
    })
}

const MEDIA_PREVIEW_MAX_BYTES: usize = 16 * 1024 * 1024;

fn project_root_for_hyperframes_output(file: &str) -> Result<String, ApiError> {
    let path = std::path::Path::new(file);
    let renders = path.parent().ok_or_else(|| ApiError::invalid("HyperFrames render path has no parent"))?;
    if !renders.file_name().and_then(|value| value.to_str()).is_some_and(|name| name.eq_ignore_ascii_case("renders")) {
        return Err(ApiError::new(ErrorCode::Refused, "Live media inspection only accepts HyperFrames/renders outputs"));
    }
    let workspace = renders.parent().ok_or_else(|| ApiError::invalid("HyperFrames render path has no workspace"))?;
    if !workspace.file_name().and_then(|value| value.to_str()).is_some_and(|name| name.eq_ignore_ascii_case("HyperFrames")) {
        return Err(ApiError::new(ErrorCode::Refused, "Live media inspection only accepts HyperFrames/renders outputs"));
    }
    let project = workspace.parent().ok_or_else(|| ApiError::invalid("HyperFrames render path has no project root"))?;
    Ok(project.to_string_lossy().into_owned())
}

fn media_probe(arguments: Value, backend: &mut dyn Backend) -> Result<Outcome, ApiError> {
    let fields = arguments.as_object().ok_or_else(|| ApiError::invalid("arguments must be an object"))?;
    if fields.keys().any(|key| key != "path") {
        return Err(ApiError::invalid("unknown media_probe argument"));
    }
    let path = fields.get("path").and_then(Value::as_str)
        .filter(|path| !path.trim().is_empty())
        .ok_or_else(|| ApiError::invalid("path must be a nonempty absolute file path"))?;
    if path.len() > 4096 || !std::path::Path::new(path).is_absolute() {
        return Err(ApiError::invalid("path must be an absolute path of at most 4096 bytes"));
    }
    let request = if backend.describe()["mode"].as_str() == Some("live") {
        let project = project_root_for_hyperframes_output(path)?;
        let job_id = crate::hyperframes::owned_render_job(&project, path)?;
        Request::HyperFramesMediaProbe { path: project, file: path.to_owned(), job_id }
    } else {
        Request::MediaProbe { path: path.to_owned() }
    };
    Ok(Outcome::json(backend.call(request)?))
}

/// Source-media thumbnails and filmstrips, read-only and independent of a project.
fn media_visual_previews(
    arguments: Value,
    backend: &mut dyn Backend,
    cancelled: &AtomicBool,
    progress: Option<&dyn Fn(f64, f64, String)>,
) -> Result<Outcome, ApiError> {
    let fields = arguments
        .as_object()
        .ok_or_else(|| ApiError::invalid("arguments must be an object"))?;
    if fields
        .keys()
        .any(|key| !matches!(key.as_str(), "paths" | "framesPerVideo" | "height"))
    {
        return Err(ApiError::invalid("unknown media_visual_previews argument"));
    }
    let paths = fields
        .get("paths")
        .and_then(Value::as_array)
        .filter(|paths| !paths.is_empty() && paths.len() <= 8)
        .ok_or_else(|| ApiError::invalid("paths must contain 1–8 media paths"))?;
    let count = fields
        .get("framesPerVideo")
        .and_then(Value::as_u64)
        .unwrap_or(6);
    let height = fields.get("height").and_then(Value::as_u64).unwrap_or(160);
    if !(2..=12).contains(&count) || !(64..=240).contains(&height) {
        return Err(ApiError::invalid(
            "framesPerVideo must be 2–12 and height 64–240",
        ));
    }
    let mut content = Vec::new();
    let mut previews = Vec::new();
    let mut bytes = 0usize;
    for (index, value) in paths.iter().enumerate() {
        if cancelled.load(Ordering::Relaxed) {
            return Err(ApiError::new(
                ErrorCode::Cancelled,
                "Media preview cancelled",
            ));
        }
        let path = value
            .as_str()
            .filter(|path| !path.trim().is_empty())
            .ok_or_else(|| ApiError::invalid("each path must be a nonempty string"))?;
        if path.len() > 4096 || !std::path::Path::new(path).is_absolute() {
            return Err(ApiError::invalid(
                "each media preview path must be an absolute path of at most 4096 bytes",
            ));
        }
        let request = if backend.describe()["mode"].as_str() == Some("live") {
            let project = project_root_for_hyperframes_output(path)?;
            let job_id = crate::hyperframes::owned_render_job(&project, path)?;
            Request::HyperFramesMediaFilmstrip {
                path: project,
                file: path.to_owned(),
                job_id,
                count: count as u32,
                height: height as u32,
            }
        } else {
            Request::MediaFilmstrip {
                path: path.to_owned(),
                count: count as u32,
                height: height as u32,
            }
        };
        let result = backend.call(request)?;
        let png = result
            .get("png")
            .and_then(Value::as_str)
            .ok_or_else(|| ApiError::failed("native media preview did not return an inline PNG"))?;
        bytes = bytes.saturating_add(png.len());
        if bytes > MEDIA_PREVIEW_MAX_BYTES {
            return Err(ApiError::failed(
                "media previews exceed the 16 MiB response budget; send fewer paths",
            ));
        }
        previews.push(json!({"path":path,"width":result["width"],"height":result["height"]}));
        content.push(json!({"type":"text","text":format!("Source media: {path}")}));
        content.push(json!({"type":"image","data":png,"mimeType":"image/png"}));
        if let Some(report) = progress {
            report(
                (index + 1) as f64,
                paths.len() as f64,
                format!("Previewed media {}", index + 1),
            );
        }
    }
    content
        .push(json!({"type":"text","text":format!("Previewed {} source assets.",previews.len())}));
    Ok(Outcome {
        content,
        structured: Some(json!({"previews":previews,"complete":true})),
        is_error: false,
    })
}

const SAMPLE_MAX_FRAMES: usize = 32;
const SAMPLE_DEFAULT_BATCH: usize = 8;
const SAMPLE_MAX_BATCH: usize = 32;
const SAMPLE_MAX_SIDE: u32 = 1280;
const SAMPLE_MAX_CONCURRENCY: usize = 2;

struct PreviewFrameBatch<'a> {
    path: &'a str,
    request_id: Option<String>,
    times: Vec<f64>,
    frame_ids: Vec<String>,
    side: u32,
    start_index: usize,
    batch_limit: usize,
    concurrency: usize,
}

fn preview_frame_samples(arguments: &Value) -> Result<PreviewFrameBatch<'_>, ApiError> {
    let fields = arguments
        .as_object()
        .ok_or_else(|| ApiError::invalid("arguments must be an object"))?;
    if fields.keys().any(|key| {
        !matches!(
            key.as_str(),
            "path"
                | "times"
                | "maxSide"
                | "requestId"
                | "frameIds"
                | "startIndex"
                | "batchLimit"
                | "concurrency"
        )
    }) {
        return Err(ApiError::invalid("unknown preview_frames argument"));
    }
    let path = fields
        .get("path")
        .and_then(Value::as_str)
        .filter(|p| !p.is_empty())
        .ok_or_else(|| ApiError::invalid("path is required"))?;
    let input = fields
        .get("times")
        .and_then(Value::as_array)
        .filter(|v| (1..=SAMPLE_MAX_FRAMES).contains(&v.len()))
        .ok_or_else(|| ApiError::invalid("times must contain one to 32 timestamps"))?;
    let mut times = Vec::with_capacity(input.len());
    for entry in input {
        let time = entry
            .as_f64()
            .filter(|t| t.is_finite() && *t >= 0.0)
            .ok_or_else(|| ApiError::invalid("timestamps must be finite and nonnegative"))?;
        if times.last().is_some_and(|last| time <= *last) {
            return Err(ApiError::invalid("timestamps must be strictly increasing"));
        }
        times.push(time);
    }
    let request_id = fields
        .get("requestId")
        .map(|value| {
            value
                .as_str()
                .filter(|id| !id.trim().is_empty() && id.len() <= 128)
                .map(str::to_owned)
                .ok_or_else(|| {
                    ApiError::invalid("requestId must be a nonempty string of at most 128 bytes")
                })
        })
        .transpose()?;
    let frame_ids = if let Some(value) = fields.get("frameIds") {
        let ids = value
            .as_array()
            .filter(|ids| ids.len() == times.len())
            .ok_or_else(|| ApiError::invalid("frameIds must contain one ID for every timestamp"))?;
        let mut output: Vec<String> = Vec::with_capacity(ids.len());
        for value in ids {
            let id = value
                .as_str()
                .filter(|id| !id.trim().is_empty() && id.len() <= 128)
                .ok_or_else(|| {
                    ApiError::invalid("frameIds must be nonempty strings of at most 128 bytes")
                })?;
            if output.iter().any(|existing| existing.as_str() == id) {
                return Err(ApiError::invalid(
                    "frameIds must be unique within the request",
                ));
            }
            output.push(id.to_owned());
        }
        output
    } else {
        (0..times.len())
            .map(|index| format!("frame-{index}"))
            .collect()
    };
    let side = match fields.get("maxSide") {
        None => 480,
        Some(value) => value
            .as_u64()
            .filter(|v| (64..=u64::from(SAMPLE_MAX_SIDE)).contains(v))
            .ok_or_else(|| ApiError::invalid("maxSide must be an integer between 64 and 1280"))?
            as u32,
    };
    let start_index = match fields.get("startIndex") {
        None => 0,
        Some(value) => value
            .as_u64()
            .filter(|index| *index < times.len() as u64)
            .ok_or_else(|| ApiError::invalid("startIndex must identify an existing timestamp"))?
            as usize,
    };
    let batch_limit = match fields.get("batchLimit") {
        None => SAMPLE_DEFAULT_BATCH,
        Some(value) => value
            .as_u64()
            .filter(|limit| (1..=SAMPLE_MAX_BATCH as u64).contains(limit))
            .ok_or_else(|| ApiError::invalid("batchLimit must be an integer between 1 and 32"))?
            as usize,
    };
    let concurrency = match fields.get("concurrency") {
        None => 2,
        Some(value) => value
            .as_u64()
            .filter(|workers| (1..=SAMPLE_MAX_CONCURRENCY as u64).contains(workers))
            .ok_or_else(|| ApiError::invalid("concurrency must be 1 or 2"))?
            as usize,
    };
    Ok(PreviewFrameBatch {
        path,
        request_id,
        times,
        frame_ids,
        side,
        start_index,
        batch_limit,
        concurrency,
    })
}

/// Synchronous compatibility wrapper over the durable asynchronous job API.
/// Polling never returns PNG payloads until the final response, and cancel
/// leaves every already completed frame attached to the job.
fn preview_frames(
    arguments: Value,
    backend: &mut dyn Backend,
    cancelled: &AtomicBool,
    progress: Option<&dyn Fn(f64, f64, String)>,
) -> Result<Outcome, ApiError> {
    let batch = preview_frame_samples(&arguments)?;
    let PreviewFrameBatch {
        path,
        request_id,
        times,
        frame_ids,
        side,
        start_index,
        batch_limit,
        concurrency,
    } = batch;
    let selected_end = start_index.saturating_add(batch_limit).min(times.len());
    if cancelled.load(Ordering::Acquire) {
        return Ok(Outcome::json(cancelled_preview_summary(
            request_id,
            &times,
            &frame_ids,
            start_index,
            selected_end,
            batch_limit,
        )));
    }
    let started = backend.call(Request::PreviewFramesStart {
        path: path.to_owned(),
        times,
        request_id,
        frame_ids: Some(frame_ids),
        max_side: Some(side),
        start_index: Some(start_index),
        batch_limit: Some(batch_limit),
        concurrency: Some(concurrency),
    })?;
    let job = started
        .get("job")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::failed("preview.frames.start did not return a job identifier"))?
        .to_owned();

    loop {
        if cancelled.load(Ordering::Acquire) {
            let _ = backend.call(Request::PreviewFramesCancel {
                path: path.to_owned(),
                job: job.clone(),
            });
            break;
        }
        let status = backend.call(Request::PreviewFramesStatus {
            path: path.to_owned(),
            job: job.clone(),
            after_index: Some(0),
            include_frames: Some(false),
        })?;
        let completed = status
            .get("selectedCompletedCount")
            .or_else(|| status.get("completedCount"))
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let selected = status
            .get("selectedCount")
            .and_then(Value::as_f64)
            .unwrap_or((selected_end - start_index) as f64);
        if let Some(report) = progress {
            report(
                completed.min(selected),
                selected,
                format!("Preview job {job}: {completed:.0}/{selected:.0} frames"),
            );
        }
        if status.get("state").and_then(Value::as_str) != Some("running") {
            break;
        }
        std::thread::sleep(POLL);
    }

    let status = backend.call(Request::PreviewFramesStatus {
        path: path.to_owned(),
        job,
        after_index: Some(0),
        include_frames: Some(true),
    })?;
    preview_frames_status_outcome(status)
}

fn cancelled_preview_summary(
    request_id: Option<String>,
    times: &[f64],
    frame_ids: &[String],
    start_index: usize,
    selected_end: usize,
    batch_limit: usize,
) -> Value {
    let frame_results: Vec<Value> = times
        .iter()
        .enumerate()
        .map(|(index, time)| {
            json!({
                "index":index,
                "frameId":frame_ids[index],
                "time":time,
                "status":if index < start_index { "skipped" } else { "pending" }
            })
        })
        .collect();
    let pending_ids: Vec<String> = frame_ids.iter().skip(start_index).cloned().collect();
    json!({
        "requestId":request_id,
        "frames":[],
        "frameResults":frame_results,
        "retryFrameIds":[],
        "pendingFrameIds":pending_ids,
        "remainingTimes":times.iter().skip(start_index).copied().collect::<Vec<_>>(),
        "nextOffset":start_index,
        "totalFrames":times.len(),
        "batchStart":start_index,
        "batchEnd":selected_end,
        "batchLimit":batch_limit,
        "successCount":0,
        "failedCount":0,
        "pendingCount":times.len().saturating_sub(start_index),
        "cancelled":true,
        "budgetLimited":false,
        "batchComplete":false,
        "complete":false
    })
}

/// Converts retained PNGs into MCP image blocks while keeping structured
/// metadata compact and preserving the original requested frame order.
fn preview_frames_status_outcome(mut result: Value) -> Result<Outcome, ApiError> {
    let mut content = Vec::new();
    if let Some(frame_results) = result.get_mut("frameResults").and_then(Value::as_array_mut) {
        for frame in frame_results {
            let png = frame.get("png").and_then(Value::as_str).map(str::to_owned);
            if let Some(png) = png {
                let frame_id = frame
                    .get("frameId")
                    .and_then(Value::as_str)
                    .unwrap_or("frame");
                let time = frame.get("time").and_then(Value::as_f64).unwrap_or(0.0);
                let width = frame.get("width").and_then(Value::as_u64).unwrap_or(0);
                let height = frame.get("height").and_then(Value::as_u64).unwrap_or(0);
                content.push(json!({"type":"text","text":format!(
                    "Frame {frame_id} at {time:.3} s ({width}×{height})"
                )}));
                content.push(json!({"type":"image","data":png,"mimeType":"image/png"}));
                if let Some(fields) = frame.as_object_mut() {
                    fields.remove("png");
                }
            }
        }
    }
    let job = result
        .get("job")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let state = result
        .get("state")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let completed = result
        .get("selectedCompletedCount")
        .or_else(|| result.get("completedCount"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let total = result
        .get("selectedCount")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    content.push(json!({"type":"text","text":format!(
        "Preview job {job}: {state}; {completed}/{total} selected frames completed."
    )}));
    Ok(Outcome {
        content,
        structured: Some(result),
        is_error: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::check;

    /// One call each tool may take, as an agent would write it.
    fn samples() -> Vec<(&'static str, Value)> {
        vec![
            ("concat_version", json!({})),
            ("filesystem_roots", json!({})),
            ("filesystem_list", json!({"path":"scenebuilder"})),
            ("filesystem_inspect", json!({"path":"scenebuilder"})),
            (
                "filesystem_search",
                json!({"path":"scenebuilder","extension":"mp4"}),
            ),
            (
                "filesystem_read",
                json!({"path":"scenebuilder/example.txt"}),
            ),
            ("filesystem_metadata", json!({"path":"scenebuilder"})),
            (
                "filesystem_hash",
                json!({"path":"scenebuilder/example.txt"}),
            ),
            (
                "filesystem_mkdir",
                json!({"path":"scenebuilder/example.txt","confirm":true}),
            ),
            (
                "filesystem_copy",
                json!({"path":"scenebuilder/example.txt","destination":"scenebuilder/example2.txt","confirm":true}),
            ),
            (
                "filesystem_write",
                json!({"path":"scenebuilder/example.txt","content":"hello","confirm":true}),
            ),
            (
                "filesystem_move",
                json!({"path":"scenebuilder/example.txt","destination":"scenebuilder/example2.txt","confirm":true}),
            ),
            (
                "filesystem_rename",
                json!({"path":"scenebuilder/example.txt","destination":"scenebuilder/example2.txt","confirm":true}),
            ),
            (
                "filesystem_delete",
                json!({"path":"scenebuilder/example.txt","confirm":true}),
            ),
            ("project_list", json!({})),
            ("project_recent_list", json!({})),
            (
                "project_delete",
                json!({"path":"/tmp/Disposable","expectedName":"Disposable","confirm":true}),
            ),
            (
                "project_remove_from_recent",
                json!({"path":"/tmp/Missing","confirm":true}),
            ),
            (
                "project_create",
                json!({ "location": "/tmp", "name": "Cut", "video": { "width": 1080, "height": 1920, "rateNum": 30, "rateDen": 1 } }),
            ),
            ("project_open", json!({ "path": "/tmp/Cut" })),
            ("project_save", json!({ "path": "/tmp/Cut" })),
            ("project_close", json!({ "path": "/tmp/Cut", "save": true })),
            ("timeline_read", json!({ "path": "/tmp/Cut" })),
            (
                "preset_catalogue",
                json!({"path":"/tmp/Cut","family":"animation","limit":10}),
            ),
            (
                "narration_sections",
                json!({"path":"/tmp/Cut","confirmUpload":true,"mode":"generate"}),
            ),
            (
                "narration_transcribe",
                json!({"path":"/tmp/Cut","sourceClipId":"voice","confirmUpload":true}),
            ),
            ("narration_status", json!({"path":"/tmp/Cut"})),
            (
                "narration_read",
                json!({"path":"/tmp/Cut","sourceClipId":"voice","limit":10}),
            ),
            (
                "narration_normalization_preview",
                json!({"path":"/tmp/Cut","sourceClipId":"voice"}),
            ),
            ("narration_cancel", json!({"path":"/tmp/Cut"})),
            (
                "gpu_zip_prepare",
                json!({"path":"/tmp/Cut","confirm":true,"expectedRevision":"r"}),
            ),
            ("gpu_zip_status", json!({"path":"/tmp/Cut"})),
            ("gpu_zip_cancel", json!({"path":"/tmp/Cut"})),
            (
                "narration_export",
                json!({"path":"/tmp/Cut","sourceClipId":"voice","confirmExport":true}),
            ),
            (
                "narration_import",
                json!({"path":"/tmp/Cut","sourceClipId":"voice","confirmImport":true}),
            ),
            ("project_summary", json!({"path":"/tmp/Cut"})),
            ("clips_select", json!({"path":"/tmp/Cut"})),
            ("timeline_validate", json!({"path":"/tmp/Cut"})),
            ("editing_capabilities", json!({"path":"/tmp/Cut"})),
            ("editor_readiness", json!({"path":"/tmp/Cut"})),
            ("hyperframes_doctor", json!({})),
            ("hyperframes_project", json!({"path":"/tmp/Cut"})),
            ("hyperframes_context", json!({"path":"/tmp/Cut","offset":0,"limit":25})),
            ("hyperframes_prepare_sources", json!({"path":"/tmp/Cut","expectedRevision":"rev-1","clipIds":["c1"]})),
            ("hyperframes_catalog", json!({"path":"/tmp/Cut","query":"headline","type":"block","limit":10})),
            ("hyperframes_add", json!({"path":"/tmp/Cut","item":"editorial-card","start":0.0,"duration":2.0})),
            ("hyperframes_compose", json!({"path":"/tmp/Cut","compositionId":"test-scene","html":"<template><div id=\"root\" data-composition-id=\"test-scene\"></div></template>","start":0.0,"duration":2.0})),
            ("hyperframes_add_source", json!({"path":"/tmp/Cut"})),
            ("hyperframes_motion_assert", json!({"path":"/tmp/Cut","assertions":[{"kind":"appearsBy","selector":"#title","bySec":1.0}]})),
            ("hyperframes_check", json!({"path":"/tmp/Cut"})),
            ("hyperframes_media", json!({"path":"/tmp/Cut","operation":"audio","input":"assets/voice.wav"})),
            ("hyperframes_captions", json!({"path":"/tmp/Cut","transcript":"transcripts/voice.srt"})),
            ("hyperframes_media_audit", json!({"path":"/tmp/Cut","includeUnused":true,"limit":50})),
            ("hyperframes_render", json!({"path":"/tmp/Cut","expectedRevision":"rev-1","quality":"draft"})),
            ("hyperframes_render", json!({"path":"/tmp/Cut","expectedRevision":"rev-1","mode":"start","format":"mov","encoder":"software","cutClipId":"incoming","offsetFrames":0})),
            ("hyperframes_render", json!({"path":"/tmp/Cut","expectedRevision":"rev-2","mode":"import","jobId":"hf-job"})),
            ("hyperframes_render_status", json!({"path":"/tmp/Cut","jobId":"hf-job"})),
            ("hyperframes_media_probe", json!({"path":"/tmp/Cut","jobId":"hf-job"})),
            ("hyperframes_media_filmstrip", json!({"path":"/tmp/Cut","jobId":"hf-job","count":6,"height":120})),
            ("hyperframes_render_cancel", json!({"path":"/tmp/Cut","jobId":"hf-job"})),
            ("hyperframes_preview_start", json!({"path":"/tmp/Cut","port":3002,"open":false})),
            ("hyperframes_preview_status", json!({"path":"/tmp/Cut","sessionId":"hfp-job"})),
            ("hyperframes_preview_stop", json!({"path":"/tmp/Cut","sessionId":"hfp-job"})),
            ("powershell_execute", json!({"path":"/tmp/Cut","script":"Get-Location","confirm":true,"background":true,"timeoutSeconds":30})),
            ("powershell_status", json!({"path":"/tmp/Cut","jobId":"ps-job"})),
            ("powershell_stop", json!({"path":"/tmp/Cut","jobId":"ps-job"})),
            ("editing_quality", json!({"path":"/tmp/Cut"})),
            (
                "smart_template_library",
                json!({"path":"/tmp/Cut","mode":"favorite","id":"Documentary","favorite":true,"confirm":true,"expectedRevision":"abc"}),
            ),
            (
                "caption_preset_library",
                json!({"path":"/tmp/Cut","mode":"save","sourceClipId":"c1","name":"Editorial","confirm":true,"expectedRevision":"abc"}),
            ),
            (
                "overlay_preset_library",
                json!({"path":"/tmp/Cut","mode":"save","groupId":"g1","name":"Editorial overlay","confirm":true,"expectedRevision":"abc"}),
            ),
            (
                "overlay_gradient_edit",
                json!({"path":"/tmp/Cut","clipId":"c1","gradient":{"from":"#112233","to":"#445566","angle":45},"confirm":true,"expectedRevision":"abc"}),
            ),
            (
                "overlay_asset_prepare",
                json!({"path":"/tmp/Cut","gradient":{"from":"#112233","to":"#445566","angle":45},"confirm":true}),
            ),
            (
                "text_placement_plan",
                json!({"path":"/tmp/Cut","width":0.3,"height":0.2,"protectedFrames":[{"time":0,"regions":[]}]}),
            ),
            (
                "narration_sync_plan",
                json!({"path":"/tmp/Cut","sourceClipId":"voice","visualTrackId":"T1","moments":[{"cueIndex":0,"intent":"opening"}]}),
            ),
            (
                "sfx_library",
                json!({"path":"/tmp/Cut","mode":"prepare","id":"sfx.whoosh","confirm":true}),
            ),
            (
                "recipe_plan",
                json!({"path":"/tmp/Cut","recipe":{"version":1,"name":"Test","seed":"fixed","operations":[{"action":"bulk_adjustment","clipIds":["c1"],"mode":"set","settings":{"scale":1.2}}]}}),
            ),
            (
                "batch_edit",
                json!({"path":"/tmp/Cut","expectedRevision":"fixture-revision","batchId":"fixture-batch","minimumFontSizePx":70,
                "operations":[{"action":"bulk_animation","operationId":"remove-motion","clipIds":["c1"],"mode":"remove"},
                    {"action":"bulk_effects","operationId":"apply-effects","target":{"kind":"video"},"mode":"random"},
                    {"action":"text_add","operationId":"add-title","trackId":"t1","start":0.0,"duration":1.0,
                        "style":{"content":"Documentary title","fontSizePx":70}}]}),
            ),
            (
                "bulk_animation",
                json!({"path":"/tmp/Cut","expectedRevision":"0000000000000000000000000000000000000000000000000000000000000000","clipIds":["c1"],"mode":"remove"}),
            ),
            (
                "bulk_transition",
                json!({"path":"/tmp/Cut","expectedRevision":"0000000000000000000000000000000000000000000000000000000000000000","clipIds":["c1"],"mode":"remove"}),
            ),
            (
                "bulk_effects",
                json!({"path":"/tmp/Cut","expectedRevision":"0000000000000000000000000000000000000000000000000000000000000000","clipIds":["c1"],"mode":"remove"}),
            ),
            (
                "bulk_canvas",
                json!({"path":"/tmp/Cut","expectedRevision":"0000000000000000000000000000000000000000000000000000000000000000","clipIds":["c1"],"mode":"remove"}),
            ),
            (
                "bulk_adjustment",
                json!({"path":"/tmp/Cut","expectedRevision":"0000000000000000000000000000000000000000000000000000000000000000","clipIds":["c1"],"mode":"fill","focalX":0.32,"focalY":0.58,"at":0.5}),
            ),
            (
                "caption_configure",
                json!({"path":"/tmp/Cut","expectedRevision":"0000000000000000000000000000000000000000000000000000000000000000","presetId":"cuda-caption.classic-subtitle"}),
            ),
            ("project_home_list", json!({})),
            (
                "project_home_open",
                json!({"path":"/tmp/Cut","confirm":true}),
            ),
            (
                "project_home_create",
                json!({"location":"/tmp","name":"Cut","confirm":true}),
            ),
            ("c_builder_headless_inspect", json!({})),
            (
                "c_builder_headless_generate",
                json!({"expectedRevision":"0".repeat(64),"introSeconds":5,"introVideoIds":[0],"confirm":true}),
            ),
            ("c_builder_status", json!({})),
            (
                "c_builder_execute",
                json!({"expectedRevision":"r","profile":{},"confirmArchiveUsed":true}),
            ),
            ("c_builder_cancel", json!({"expectedRevision":"r"})),
            (
                "c_builder_preview",
                json!({"expectedRevision":"r","profile":{},"mode":"preview"}),
            ),
            (
                "c_builder_retry_used",
                json!({"expectedRevision":"r","confirmArchiveUsed":true}),
            ),
            (
                "c_builder_open_generated",
                json!({"expectedRevision":"r","confirm":true}),
            ),
            (
                "c_builder_plan",
                json!({"expectedRevision":"r","profile":{}}),
            ),
            ("project_get", json!({ "path": "/tmp/Cut" })),
            (
                "project_set_video",
                json!({ "path": "/tmp/Cut", "video": { "width": 1920, "height": 1080, "rateNum": 30000, "rateDen": 1001 } }),
            ),
            ("media_probe", json!({ "path": "/tmp/a.mp4" })),
            (
                "media_visual_previews",
                json!({"paths":["/tmp/a.mp4"],"framesPerVideo":6,"height":160}),
            ),
            (
                "media_import",
                json!({ "path": "/tmp/Cut", "file": "/tmp/a.mp4", "copyToProject": true }),
            ),
            (
                "edit_apply",
                json!({ "path": "/tmp/Cut", "command": { "op": "batch", "commands": [
                    {"op": "addTrack"}, {"op": "setTransitionSfx", "enabled": false}
                ] } }),
            ),
            ("edit_undo", json!({ "path": "/tmp/Cut" })),
            ("edit_redo", json!({ "path": "/tmp/Cut" })),
            (
                "clip_add",
                json!({ "path": "/tmp/Cut", "mediaId": "m1", "trackId": "t1", "start": 2.5 }),
            ),
            (
                "clip_trim",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "edge": "end", "delta": -1.0, "ripple": true }),
            ),
            (
                "clips_split",
                json!({ "path": "/tmp/Cut", "clipIds": ["c1"], "time": 3.0 }),
            ),
            (
                "clips_move",
                json!({ "path": "/tmp/Cut", "moves": [{ "clipId": "c1", "start": 0.0, "trackId": "t2" }] }),
            ),
            (
                "clips_remove",
                json!({ "path": "/tmp/Cut", "clipIds": ["c1"], "ripple": false }),
            ),
            (
                "clip_update",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "patch": { "volume": 0.5, "crop": null, "transitionIn": { "id": "cross-fade", "duration": 0.5, "timing": "easeInOut", "params": { "shutter_angle": 180, "shutter_samples": 16 } }, "videoEffects": [{ "id": "concat.warm", "params": { "amount": 0.4 } }] } }),
            ),
            (
                "clip_transform",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "scale": 1.2, "rotation": 15.0 }),
            ),
            (
                "clip_speed",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "speed": 0.5 }),
            ),
            (
                "title_add",
                json!({ "path": "/tmp/Cut", "start": 1.0, "duration": 3.0, "above": true, "style": { "content": "Hello", "fontSize": 0.08, "align": "left" }, "offsetY": -0.3 }),
            ),
            (
                "captions_add",
                json!({ "path": "/tmp/Cut", "captions": [{ "start": 0.0, "end": 1.5, "text": "Hi" }], "style": { "color": "#ffff00" }, "offsetY": 0.3 }),
            ),
            (
                "keyframe_set",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "property": "scale", "at": 0.0, "value": 1.0, "ease": [0.42, 0.0, 0.58, 1.0] }),
            ),
            (
                "keyframe_clear",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "property": "opacity", "at": 1.0 }),
            ),
            (
                "effect_layer_add",
                json!({ "path": "/tmp/Cut", "start": 0.0, "duration": 2.0, "effectId": "concat.warm", "name": "Warm", "trackId": null }),
            ),
            (
                "effect_key_set",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "entry": 0, "key": "amount", "at": 0.5, "value": 0.8 }),
            ),
            ("track_add", json!({ "path": "/tmp/Cut", "bottom": false })),
            (
                "clips_add_sequence",
                json!({ "path": "/tmp/Cut", "mediaIds": ["m1", "m2"], "start": 0.0 }),
            ),
            (
                "clip_mask",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "mask": { "shape": "heart", "width": 0.5, "feather": 0.1, "invert": true },
                    "transitionBehavior":"combine","entranceStartAt":0.0,"entranceEndAt":0.25 }),
            ),
            (
                "compositing_inspect",
                json!({"path":"/tmp/Cut","clipId":"c1","startTime":1.0,"endTime":2.0,
                "fields":["opacity","blend","underlyingLayers"]}),
            ),
            (
                "framing_plan",
                json!({"sourceWidth":1920,"sourceHeight":1080,
                "canvasWidth":1080,"canvasHeight":1920,"cropLeft":0.05,"cropRight":0.05,
                "framing":"fill","rotationDegrees":0.0,"focalX":0.7,"focalY":0.45}),
            ),
            (
                "mask_geometry",
                json!({"sourceWidth":4000,"sourceHeight":1000,
                "canvasWidth":1920,"canvasHeight":1080,"cropLeft":0.1,"cropRight":0.1,
                "effectiveScaleX":1.2,"effectiveScaleY":0.9,"clipRotationDegrees":15.0,
                "canvasOffsetXPx":120.0,"canvasOffsetYPx":-40.0}),
            ),
            (
                "clip_stabilize",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "stabilize": { "smoothness": 0.7, "maxZoom": 1.2, "tripod": false } }),
            ),
            (
                "clip_frame",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "framing": "fill", "focalX": 0.32, "focalY": 0.58, "at": 0.5 }),
            ),
            (
                "timeline_background",
                json!({ "path": "/tmp/Cut", "timelineId": "tl1", "background": { "kind": "blur", "amount": 0.5 } }),
            ),
            ("effects_list", json!({ "kind": "transition" })),
            ("template_list", json!({})),
            (
                "template_instantiate",
                json!({ "template": "/t", "location": "/tmp", "name": "From", "fills": [{ "mediaId": "m1", "file": "/tmp/a.mp4" }] }),
            ),
            (
                "export_start",
                json!({ "path": "/tmp/Cut", "output": "/tmp/cut.mp4", "crf": 23, "codec": "h264" }),
            ),
            ("export_status", json!({ "job": "j1" })),
            ("export_wait", json!({ "job": "j1", "timeoutSeconds": 5 })),
            ("export_cancel", json!({ "job": "j1" })),
            (
                "preview_frame",
                json!({ "path": "/tmp/Cut", "time": 1.5, "width": 320, "height": 180 }),
            ),
            (
                "preview_frames",
                json!({"path":"/tmp/Cut","times":[0.0,0.5,1.0],"maxSide":320}),
            ),
            (
                "preview_frames_start",
                json!({"path":"/tmp/Cut","times":[0.0,0.5],"maxSide":320}),
            ),
            (
                "preview_frames_status",
                json!({"path":"/tmp/Cut","job":"preview-00000001","includeFrames":false}),
            ),
            (
                "preview_frames_cancel",
                json!({"path":"/tmp/Cut","job":"preview-00000001"}),
            ),
            (
                "preview_frames_resume",
                json!({"path":"/tmp/Cut","job":"preview-00000001","mode":"failed"}),
            ),
        ]
    }

    #[test]
    fn discovery_capability_extensions_follow_backend_mode() {
        let live = Toolbox::new_for_mode("live")
            .list()
            .into_iter()
            .find(|tool| tool["name"] == "batch_edit")
            .expect("live batch_edit tool");
        let headless = Toolbox::new_for_mode("headless")
            .list()
            .into_iter()
            .find(|tool| tool["name"] == "batch_edit")
            .expect("headless batch_edit tool");
        let live_capability = &live["inputSchema"]["x-scene-builder-capability"];
        let headless_capability = &headless["inputSchema"]["x-scene-builder-capability"];
        let has_live_audio = |capability: &Value| {
            capability["batchActions"]
                .as_array()
                .is_some_and(|actions| actions.contains(&json!("bulk_audio")))
        };

        assert!(has_live_audio(live_capability));
        assert!(!has_live_audio(headless_capability));
        assert!(
            live_capability["batchOperationCapabilities"]
                .get("bulk_audio")
                .is_some()
        );
        assert!(
            headless_capability["batchOperationCapabilities"]
                .get("bulk_audio")
                .is_none()
        );
    }

    #[test]
    fn every_tool_has_a_schema_and_a_sample_and_names_are_unique() {
        let toolbox = Toolbox::new();
        let listed = toolbox.list();
        let samples = samples();
        let advertised: std::collections::BTreeSet<_> = listed
            .iter()
            .map(|tool| tool["name"].as_str().expect("named"))
            .collect();
        let sampled: std::collections::BTreeSet<_> =
            samples.iter().map(|(name, _)| *name).collect();
        assert_eq!(advertised, sampled, "every tool must have at least one sample");
        let mut names: Vec<&str> = listed
            .iter()
            .filter_map(|tool| tool["name"].as_str())
            .collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), listed.len(), "unique names");
        for tool in &listed {
            let name = tool["name"].as_str().expect("named");
            assert!(
                name.len() <= 64 && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'),
                "{name}"
            );
            assert_eq!(tool["inputSchema"]["type"], "object", "{name}");
            assert!(
                tool["description"]
                    .as_str()
                    .is_some_and(|text| text.len() > 40),
                "{name}"
            );
        }
    }

    #[test]
    fn combined_discovery_reports_size_and_preserves_tool_contracts() {
        let toolbox = Toolbox::new();
        let listed = toolbox.list();
        let size = discovery_size(&listed);
        eprintln!(
            "Combined MCP tools/list: {} tools, {} bytes",
            listed.len(),
            size
        );
        if size > DISCOVERY_WARNING_BYTES {
            eprintln!(
                "MCP discovery size warning: {size} bytes exceeds advisory {DISCOVERY_WARNING_BYTES}"
            );
        }
        let advertised: std::collections::BTreeSet<_> = listed
            .iter()
            .map(|tool| tool["name"].as_str().expect("named"))
            .collect();
        let samples = samples();
        let sampled: std::collections::BTreeSet<_> =
            samples.iter().map(|(name, _)| *name).collect();
        assert_eq!(advertised, sampled, "exact discovery/sample coverage");
        for (name, sample) in samples {
            let advertised_tool = listed
                .iter()
                .find(|tool| tool["name"].as_str() == Some(name))
                .unwrap();
            let schema = &advertised_tool["inputSchema"];
            check(schema, &sample, schema, name).unwrap_or_else(|why| panic!("{why}"));
            let (tool, internal) = toolbox.find(name).unwrap();
            let expected = if matches!(&tool.action, Action::Production(_) | Action::Filesystem(_))
            {
                internal.clone()
            } else {
                crate::schema::compact(internal.clone())
            };
            let mut json_schema = schema.clone();
            if name == "preset_catalogue" {
                assert!(json_schema.get("x-scene-builder-capability").is_some());
            }
            if let Some(properties) = json_schema.as_object_mut() {
                properties.remove("x-scene-builder-capability");
            }
            assert_eq!(
                crate::schema::expand_discovery_nodes(&expected, json_schema),
                expected,
                "{name}: discovery contract or guidance changed"
            );
        }
    }

    #[test]
    fn sfx_discovery_contract_is_complete_and_stable() {
        let toolbox = Toolbox::new();
        let report = toolbox.discovery_report();
        assert_eq!(report, Toolbox::new().discovery_report());
        assert_eq!(report["toolCount"], json!(toolbox.list().len()));
        for feature in ["library", "catalogue", "batchAdd", "narrationSync"] {
            assert_eq!(report["sfx"][feature], true, "{feature}");
        }
        for (name, sample) in [
            (
                "preset_catalogue",
                json!({"path":"/tmp/Cut","family":"sfx"}),
            ),
            (
                "sfx_library",
                json!({"path":"/tmp/Cut","mode":"favorite","id":"sfx.whoosh","favorite":true,"confirm":true}),
            ),
            (
                "batch_edit",
                json!({"path":"/tmp/Cut","expectedRevision":"fixture-revision","batchId":"sfx-batch",
                "operations":[{"action":"sfx_add","operationId":"sfx-op-1","mediaId":"m1","trackId":"t1","start":1.25,"volume":0.26}]}),
            ),
        ] {
            let listed = toolbox.list();
            let tool = listed.iter().find(|tool| tool["name"] == name).unwrap();
            let schema = &tool["inputSchema"];
            check(schema, &sample, schema, name).unwrap();
        }
    }

    #[test]
    fn paginated_discovery_preserves_full_legacy_catalogue() {
        let toolbox = Toolbox::new();
        let full = toolbox.list();
        for name in [
            "filesystem_roots",
            "filesystem_list",
            "filesystem_inspect",
            "filesystem_search",
            "filesystem_read",
            "filesystem_metadata",
            "narration_normalization_preview",
        ] {
            assert_eq!(
                full.iter().filter(|tool| tool["name"] == name).count(),
                1,
                "missing or duplicate {name}"
            );
        }
        assert_eq!(
            toolbox.list_page(&json!({})).unwrap(),
            json!({"tools": &full})
        );
        for (mut params, budget) in [
            (
                json!({"_meta":{"scenebuilder.toolsPageBytes":16384}}),
                MIN_PAGE_BYTES,
            ),
            (
                json!({"_meta":{"scenebuilder.toolsPageBytes":262144}}),
                MAX_PAGE_BYTES,
            ),
        ] {
            let mut gathered = Vec::new();
            let mut seen = std::collections::BTreeSet::new();
            loop {
                let result = toolbox.list_page(&params).unwrap();
                let page = result["tools"].as_array().unwrap();
                assert!(!page.is_empty());
                // Every explicit target is soft for a single indivisible tool.
                assert!(result.to_string().len() <= budget || page.len() == 1);
                gathered.extend(page.iter().cloned());
                if let Some(cursor) = result["nextCursor"].as_str() {
                    assert!(seen.insert(cursor.to_owned()), "repeated cursor");
                    params = json!({"cursor":cursor});
                } else {
                    break;
                }
            }
            assert_eq!(gathered, full);
        }
        for invalid in [
            json!({"cursor":123}),
            json!({"cursor":"bad"}),
            json!({"cursor":"sb-tools-v1:0:16384"}),
            json!({"cursor":"sb-tools-v1:999999:16384"}),
            json!({"_meta":{"scenebuilder.toolsPageBytes":1}}),
            json!({"cursor":"sb-tools-v1:1:16384","_meta":{"scenebuilder.toolsPageBytes":32768}}),
        ] {
            assert!(toolbox.list_page(&invalid).is_err(), "{invalid}");
        }
    }

    /// The round trip: what each tool's schema accepts is what its Rust
    /// type reads, and what the Rust type writes the schema accepts.
    #[test]
    fn every_sample_fits_its_schema_and_reads_as_its_request() {
        let toolbox = Toolbox::new();
        for (name, sample) in samples() {
            let (tool, schema) = toolbox.find(name).unwrap_or_else(|| panic!("no {name}"));
            check(schema, &sample, schema, name).unwrap_or_else(|why| panic!("{why}"));
            if matches!(tool.action, Action::Production("mask_geometry")) {
                assert!(
                    crate::production::mask_geometry(&sample).is_ok(),
                    "mask_geometry calculation"
                );
                continue;
            }
            if matches!(tool.action, Action::Production("framing_plan")) {
                assert!(
                    crate::production::framing_plan(&sample).is_ok(),
                    "framing_plan calculation"
                );
                continue;
            }
            if matches!(tool.action, Action::Production("compositing_inspect")) {
                continue; // Requires a real project snapshot; covered by its fixture test.
            }
            let built = match tool.action {
                Action::Method { method, .. } => request(method, sample.clone()),
                Action::Command { op } => edit(op, sample.clone()),
                Action::Version => request("version", sample.clone()),
                Action::TimelineRead => request("project.get", sample.clone()),
                // HyperFrames actions use production::run's native HyperFrames dispatcher,
                // not the legacy API request builder exercised by this round-trip test.
                Action::Production(name) if crate::hyperframes::is_action(name) => continue,
                Action::Production(name) if crate::powershell::is_action(name) => continue,
                Action::Production(name) => crate::production::build_request(name, sample.clone()),
                // Local filesystem tools do not construct editing API requests.
                Action::Filesystem(_) => continue,
                Action::Captions => captions(sample.clone()),
                Action::ExportWait => {
                    let mut sample = sample.clone();
                    sample
                        .as_object_mut()
                        .map(|fields| fields.remove("timeoutSeconds"));
                    request("export.status", sample)
                }
                Action::PreviewFrame => request("preview.frame", sample.clone()),
                Action::MediaProbe => request("media.probe", sample.clone()),
                Action::PreviewFramesStatus => request("preview.frames.status", sample.clone()),
                Action::MediaVisualPreviews => request(
                    "media.filmstrip",
                    json!({
                        "path": sample["paths"][0],
                        "count": sample["framesPerVideo"].as_u64().unwrap_or(6),
                        "height": sample["height"].as_u64().unwrap_or(160),
                    }),
                ),
                Action::PreviewFrames => {
                    let batch = preview_frame_samples(&sample).expect("valid frame sample");
                    Ok(Request::PreviewFramesStart {
                        path: batch.path.to_owned(),
                        times: batch.times,
                        request_id: batch.request_id,
                        frame_ids: Some(batch.frame_ids),
                        max_side: Some(batch.side),
                        start_index: Some(batch.start_index),
                        batch_limit: Some(batch.batch_limit),
                        concurrency: Some(batch.concurrency),
                    })
                }
                Action::Mask => mask(sample.clone()),
            };
            let built = built.unwrap_or_else(|error| panic!("{name}: {error}"));
            // Back again: the request as the API writes it fits the API's
            // own schema for requests.
            let written = serde_json::to_value(&built).expect("writes");
            let root = concat_api::request_schema();
            check(&root, &written, &root, name).unwrap_or_else(|why| panic!("{why}"));
        }
    }

    #[test]
    fn mask_compound_scope_preserves_the_native_command_envelope() {
        let plain = mask(json!({"path":"/p","clipId":"c1","mask":null})).unwrap();
        let plain = serde_json::to_value(plain).unwrap();
        assert_eq!(plain["command"]["op"], "setClipMask");
        assert!(plain["command"]["mask"].is_null());
        let scoped = mask(json!({"path":"/p","clipId":"c1","compoundGroupId":"g1",
            "mask":{"shape":"rectangle","roundness":0.4}}))
        .unwrap();
        let scoped = serde_json::to_value(scoped).unwrap();
        assert_eq!(scoped["command"]["op"], "editCompoundChildren");
        assert_eq!(scoped["command"]["groupId"], "g1");
        assert_eq!(scoped["command"]["command"]["op"], "setClipMask");
        assert_eq!(scoped["command"]["command"]["clipId"], "c1");
        assert_eq!(scoped["command"]["command"]["mask"]["shape"], "rectangle");
        let combined = mask(json!({"path":"/p","clipId":"c2","mask":{"shape":"circle"},
            "transitionBehavior":"combine","entranceStartAt":0.0,"entranceEndAt":0.3}))
        .unwrap();
        let combined = serde_json::to_value(combined).unwrap();
        assert_eq!(combined["command"]["transitionBehavior"], "combine");
        assert_eq!(combined["command"]["entranceEndAt"], 0.3);
        assert!(mask(json!({"path":"/p","clipId":"c1","mask":null,"compoundGroupId":""})).is_err());
        assert!(mask(json!({"path":"/p","clipId":"c1","mask":null,"compoundGroupId":12})).is_err());
    }

    #[test]
    fn sequential_preview_validates_bounds_order_and_retry_identifiers() {
        let valid = json!({"path":"/p","times":[0.0,0.5,1.0]});
        let batch = preview_frame_samples(&valid).unwrap();
        assert_eq!(batch.times, vec![0.0, 0.5, 1.0]);
        assert_eq!(batch.side, 480);
        assert_eq!(batch.batch_limit, SAMPLE_DEFAULT_BATCH);
        assert_eq!(batch.frame_ids, vec!["frame-0", "frame-1", "frame-2"]);
        let full = json!({"path":"/p","times":(0..32).collect::<Vec<_>>(),"maxSide":1280});
        let batch = preview_frame_samples(&full).unwrap();
        assert_eq!(batch.times.len(), 32);
        assert_eq!(batch.side, 1280);
        assert_eq!(batch.batch_limit, SAMPLE_DEFAULT_BATCH);
        let resumed = json!({"path":"/p","times":[0.0,0.5,1.0],"requestId":"r1",
            "frameIds":["a","b","c"],"startIndex":1,"batchLimit":2});
        let batch = preview_frame_samples(&resumed).unwrap();
        assert_eq!(batch.request_id.as_deref(), Some("r1"));
        assert_eq!(batch.start_index, 1);
        assert_eq!(batch.batch_limit, 2);
        assert_eq!(batch.frame_ids, vec!["a", "b", "c"]);
        for invalid in [
            json!({"path":"/p","times":[]}),
            json!({"path":"/p","times":[1,0]}),
            json!({"path":"/p","times":[1,1]}),
            json!({"path":"/p","times":[-1]}),
            json!({"path":"/p","times":[0],"maxSide":1281}),
            json!({"path":"/p","times":[0],"output":"/tmp/file"}),
            json!({"path":"/p","times":(0..33).collect::<Vec<_>>()}),
            json!({"path":"/p","times":[0,1],"frameIds":["same","same"]}),
            json!({"path":"/p","times":[0,1],"frameIds":["only-one"]}),
            json!({"path":"/p","times":[0,1],"startIndex":2}),
            json!({"path":"/p","times":[0,1],"batchLimit":0}),
            json!({"path":"/p","times":[0,1],"batchLimit":33}),
            json!({"path":"/p","times":[0,1],"concurrency":0}),
            json!({"path":"/p","times":[0,1],"concurrency":3}),
        ] {
            assert!(preview_frame_samples(&invalid).is_err(), "{invalid}");
        }
    }

    struct PreviewFixtureBackend {
        fail_at: Option<f64>,
        calls: usize,
        batch: Option<(Vec<f64>, Vec<String>, Option<String>)>,
    }

    impl Backend for PreviewFixtureBackend {
        fn call(&mut self, request: Request) -> Result<Value, ApiError> {
            self.calls += 1;
            match request {
                Request::PreviewFramesStart {
                    times,
                    frame_ids,
                    request_id,
                    ..
                } => {
                    let ids = frame_ids.unwrap_or_else(|| {
                        (0..times.len())
                            .map(|index| format!("frame-{index}"))
                            .collect()
                    });
                    self.batch = Some((times.clone(), ids, request_id));
                    Ok(json!({"job":"preview-1","selectedCount":times.len(),"state":"running"}))
                }
                Request::PreviewFramesStatus { .. } => {
                    let (times, ids, request_id) = self
                        .batch
                        .clone()
                        .ok_or_else(|| ApiError::invalid("preview job was not started"))?;
                    let mut frame_results = Vec::new();
                    let mut frames = Vec::new();
                    let mut retry_ids = Vec::new();
                    for (index, time) in times.iter().enumerate() {
                        if self
                            .fail_at
                            .is_some_and(|failed| (failed - *time).abs() < 0.0001)
                        {
                            retry_ids.push(ids[index].clone());
                            frame_results.push(json!({
                                "index":index,"frameId":ids[index],"time":time,
                                "status":"failed","error":"simulated preview timeout"
                            }));
                        } else {
                            frames.push(json!({
                                "index":index,"frameId":ids[index],"time":time,
                                "width":320,"height":180
                            }));
                            frame_results.push(json!({
                                "index":index,"frameId":ids[index],"time":time,
                                "status":"succeeded","width":320,"height":180,"png":"AQID"
                            }));
                        }
                    }
                    let failed = retry_ids.len();
                    Ok(json!({
                        "job":"preview-1","requestId":request_id,"state":"completed",
                        "selectedCount":times.len(),"completedCount":times.len(),"progress":1.0,
                        "totalFrames":times.len(),"batchStart":0,"batchEnd":times.len(),"batchLimit":times.len(),
                        "frames":frames,"frameResults":frame_results,"retryFrameIds":retry_ids,
                        "pendingFrameIds":[],"remainingTimes":[],"nextOffset":null,
                        "successCount":times.len()-failed,"failedCount":failed,"pendingCount":0,
                        "cancelled":false,"budgetLimited":false,"batchComplete":true,"complete":failed==0
                    }))
                }
                Request::PreviewFramesCancel { .. } => Ok(json!({})),
                _ => Err(ApiError::invalid("unexpected preview fixture request")),
            }
        }

        fn describe(&self) -> Value {
            json!({"mode":"headless"})
        }
    }

    #[test]
    fn preview_batch_preserves_successes_and_exposes_targeted_retries() {
        let mut backend = PreviewFixtureBackend {
            fail_at: Some(0.5),
            calls: 0,
            batch: None,
        };
        let cancelled = AtomicBool::new(false);
        let outcome = preview_frames(
            json!({
                "path":"/p","times":[0.0,0.5,1.0],"requestId":"doc-30s",
                "frameIds":["opening","middle","ending"],"batchLimit":3
            }),
            &mut backend,
            &cancelled,
            None,
        )
        .unwrap();
        let result = outcome.structured.unwrap();
        assert_eq!(result["requestId"], "doc-30s");
        assert_eq!(result["frames"].as_array().unwrap().len(), 2);
        assert_eq!(result["frameResults"][0]["status"], "succeeded");
        assert_eq!(result["frameResults"][1]["status"], "failed");
        assert_eq!(result["frameResults"][2]["status"], "succeeded");
        assert_eq!(result["retryFrameIds"], json!(["middle"]));
        assert_eq!(result["complete"], false);
        assert_eq!(result["pendingCount"], 0);
        assert!(!outcome.is_error);
    }

    #[test]
    fn cancelled_preview_returns_completed_state_without_losing_retry_context() {
        let mut backend = PreviewFixtureBackend {
            fail_at: None,
            calls: 0,
            batch: None,
        };
        let cancelled = AtomicBool::new(true);
        let outcome = preview_frames(
            json!({
                "path":"/p","times":[0.0,0.5],"requestId":"cancelled-batch",
                "frameIds":["a","b"]
            }),
            &mut backend,
            &cancelled,
            None,
        )
        .unwrap();
        let result = outcome.structured.unwrap();
        assert_eq!(result["cancelled"], true);
        assert_eq!(result["frames"], json!([]));
        assert_eq!(result["pendingFrameIds"], json!(["a", "b"]));
        assert_eq!(result["nextOffset"], 0);
        assert_eq!(backend.calls, 0);
    }

    #[test]
    fn a_wrong_argument_is_refused_by_the_schema_and_by_the_type_alike() {
        let toolbox = Toolbox::new();
        let (_, schema) = toolbox.find("clip_speed").expect("a tool");
        let wrong = json!({ "path": "/p", "clipId": "c1", "speed": "fast" });
        assert!(check(schema, &wrong, schema, "clip_speed").is_err());
        let error = edit("setClipSpeed", wrong).expect_err("refused");
        assert_eq!(error.code, ErrorCode::Invalid);
        let missing = request("project.open", json!({}));
        assert!(missing.expect_err("refused").message.contains("path"));
        assert!(
            captions(json!({ "path": "/p", "captions": [{ "start": 2, "end": 1, "text": "x" }] }))
                .is_err()
        );
    }
}
