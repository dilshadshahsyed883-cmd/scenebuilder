// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer and Concat contributors

//! The engine-owned editing session.
//!
//! Open a project folder and the engine holds the edit: every mutation is a
//! `concat_project` [`Command`], applied with undo recorded, and the new
//! state is what the window draws. The window never keeps a model of its
//! own; it renders the [`Project`] this session hands back.
//!
//! Saving reuses `projects::save`'s temp-file-and-rename, so the document on
//! disk is written by exactly one code path.

use concat_project::model::VideoSettings;
use concat_project::{Command, DocumentSettings, Editor, Project};
use std::path::{Path, PathBuf};
use serde::Serialize;

use crate::projects;

/// One open project: its folder, its settings and its undo history.
pub struct Session {
    /// The project folder, for saving.
    path: String,
    settings: DocumentSettings,
    editor: Editor,
    /// The links to retired effects the open rewrote, old id and new, each
    /// pair once: what the window names as the project opens.
    upgraded: Vec<(String, String)>,
    /// The clips whose retired fields the open took off.
    retired: concat_project::RetiredFields,
}

/// What every mutating call returns: the authoritative state plus history
/// availability, so undo/redo affordances are never guessing.
#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct EditorView {
    /// The whole project, as the engine holds it.
    pub project: Project,
    /// Whether there is something to undo.
    pub can_undo: bool,
    /// Whether there is something to redo.
    pub can_redo: bool,
    /// The settings as the session holds them - the document's own output
    /// size wins over the manifest's on open.
    pub settings: SettingsView,
    /// The id a creating command minted, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_id: Option<String>,
}

/// The session's settings, as the window shows them.
#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct SettingsView {
    /// Project name.
    pub name: String,
    /// Output width in pixels.
    pub width: u32,
    /// Output height in pixels.
    pub height: u32,
    /// Frame rate numerator.
    pub rate_num: i64,
    /// Frame rate denominator.
    pub rate_den: i64,
}

// The generic command path also accepts nested lock wrappers and the GUI's
// unmute-then-detach batch. Structural mixed batches cannot safely defer
// extracting until after all commands have run, so refuse them explicitly.
fn contains_audio_detach(command: &Command) -> bool {
    match command {
        Command::DetachAudio { .. } | Command::ExtractAudio { .. } => true,
        Command::Batch { commands } => commands.iter().any(contains_audio_detach),
        Command::EditCompoundChildren { command, .. } => contains_audio_detach(command),
        Command::ProtectTrackLocks { command, .. } | Command::ProtectCanvasTracks { command, .. } =>
            contains_audio_detach(command),
        _ => false,
    }
}

fn safe_detach_batch(command: &Command) -> bool {
    match command {
        Command::DetachAudio { .. } | Command::ExtractAudio { .. } | Command::UpdateClip { .. } => true,
        Command::Batch { commands } => commands.iter().all(safe_detach_batch),
        Command::EditCompoundChildren { command, .. } => matches!(command.as_ref(),Command::ExtractAudio { .. }),
        Command::ProtectTrackLocks { command, .. } | Command::ProtectCanvasTracks { command, .. } =>
            safe_detach_batch(command),
        _ => false,
    }
}

fn contains_speech_ducking(command: &Command) -> bool {
    match command {
        Command::ApplySpeechDucking { .. } => true,
        Command::Batch { commands } => commands.iter().any(contains_speech_ducking),
        Command::ProtectTrackLocks { command, .. } | Command::ProtectCanvasTracks { command, .. }
            | Command::EditCompoundChildren { command, .. } => contains_speech_ducking(command),
        _ => false,
    }
}

/// A host-analyzed edit, bound to the exact project snapshot. The fields
/// are private so wire callers cannot supply fabricated analysis data.
pub struct PreparedSpeechDucking {
    path: String,
    project: Project,
    command: Command,
}

impl PreparedSpeechDucking {
    /// Decode against an immutable snapshot on an application worker.
    pub fn prepare(path: String, project: Project, command: Command) -> Result<Self, String> {
        if !matches!(&command, Command::ApplySpeechDucking { .. }) {
            return Err("Expected a separate speech ducking command".into());
        }
        let command = Session::prepare_speech_ducking(&project, &path, command)?;
        Ok(Self { path, project, command })
    }
}

// Resolve a media path relative to the project even when Windows spells the
// same directory through an 8.3 alias or a verbatim/ordinary path variant.
fn relative_media_path(root: &Path, candidate: &Path) -> Option<PathBuf> {
    if let Ok(relative) = candidate.strip_prefix(root) {
        return Some(relative.to_path_buf());
    }

    #[cfg(windows)]
    {
        let root_text = root.to_string_lossy();
        let mut ancestor = candidate;
        let mut tail = Vec::new();
        loop {
            let ancestor_text = ancestor.to_string_lossy();
            if projects::same_path(ancestor_text.as_ref(), root_text.as_ref()) {
                let mut relative = PathBuf::new();
                for component in tail.iter().rev() {
                    relative.push(component);
                }
                return Some(relative);
            }
            tail.push(ancestor.file_name()?.to_os_string());
            ancestor = ancestor.parent()?;
        }
    }

    #[cfg(not(windows))]
    {
        None
    }
}

impl Session {
    /// Opens a project folder as the editing session.
    ///
    /// A folder with no document yet opens as an empty project rather than
    /// failing, but a document that is there and cannot be read or parsed
    /// is an error, because silently replacing an edit with emptiness is
    /// how projects get lost. `settings` come from the manifest and seed the first timeline
    /// of a project that has no document yet; a document that loads brings
    /// every timeline's own frame with it, and those win, because that is
    /// where an edited frame was saved.
    pub fn open(path: &str, settings: DocumentSettings) -> Result<Session, String> {
        let editor = match projects::read_document(path) {
            Ok(Some(document)) => match Editor::from_document(&document) {
                Some(editor) => editor,
                // The settings-only manifest `create` writes: a project
                // closed before its first edit reopens empty, it is not
                // corrupt.
                None if projects::is_settings_only(&document) => {
                    Editor::with_video(settings.video())
                }
                None if concat_project::document_version(&document)
                    > concat_project::DOCUMENT_VERSION =>
                {
                    return Err(format!(
                        "{path} was saved by a newer Concat than this one: update to open it"
                    ));
                }
                None => {
                    return Err(format!("{path}: {}. Original project retained.", concat_project::doc::document_read_error(&document)));
                }
            },
            // No document yet - a project created moments ago.
            Ok(None) => Editor::with_video(settings.video()),
            // Unreadable or not JSON: a save cut short, a disk in trouble.
            // The one thing open must not do is answer with an empty
            // project, since the next save would replace what was edited.
            Err(error) => return Err(error),
        };
        // A link to a retired effect opens as a link to the one that stands
        // in for it, its knobs carried over (`[[replaces]]`).
        let mut editor = editor;
        // Keep the spelling the caller selected for paths exposed to the
        // editor (notably Windows 8.3 paths). Use the canonical root only for
        // containment and symlink validation.
        let project_root_display = if Path::new(path).is_absolute() {
            Path::new(path).to_path_buf()
        } else {
            std::env::current_dir()
                .map_err(|e| format!("could not resolve current directory: {e}"))?
                .join(path)
        };
        let project_root = Path::new(path).canonicalize()
            .map_err(|e| format!("could not resolve project folder {path}: {e}"))?;
        for media in &editor.project().media {
            let media_path = Path::new(&media.path);
            if media_path.is_absolute() { continue; }
            if media_path.components().any(|part| matches!(part, std::path::Component::ParentDir)) {
                return Err(format!("project-relative media path escapes the project folder: {}", media.path));
            }
            let candidate = project_root.join(media_path);
            for ancestor in candidate.ancestors().take_while(|ancestor| ancestor.starts_with(&project_root)) {
                match std::fs::symlink_metadata(ancestor) {
                    Ok(meta) if meta.file_type().is_symlink() => {
                        let resolved = ancestor.canonicalize().map_err(|e|
                            format!("unsafe project-relative media symlink {}: {e}", ancestor.display()))?;
                        if !resolved.starts_with(&project_root) {
                            return Err(format!("project-relative media path resolves outside the project: {}", media.path));
                        }
                    }
                    Ok(_) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => return Err(format!("could not inspect project media path {}: {error}", ancestor.display())),
                }
            }
            if let Ok(resolved) = candidate.canonicalize() {
                if !resolved.starts_with(&project_root) {
                    return Err(format!("project-relative media path resolves outside the project: {}", media.path));
                }
            }
        }
        editor.map_media_paths(|media_path| {
            let candidate = Path::new(media_path);
            if candidate.is_absolute() {
                return candidate.canonicalize().unwrap_or_else(|_| candidate.to_path_buf())
                    .to_string_lossy().into_owned();
            }
            project_root_display.join(candidate).to_string_lossy().into_owned()
        });
        let catalogue = concat_effects::Catalogue::builtin();
        let mut upgraded: Vec<(String, String)> = Vec::new();
        editor.upgrade_links(|link| {
            let old = link.id.clone();
            let changed = catalogue.upgrade(link);
            let pair = (old, link.id.clone());
            if changed && !upgraded.contains(&pair) {
                upgraded.push(pair);
            }
            changed
        });
        // 0.2.4's mask effects, retired with no stand-in on the chain,
        // open as the clip's own mask (#239).
        for old in editor.upgrade_mask_effects() {
            upgraded.push((old, "mask".to_owned()));
        }
        // Fields an earlier version wrote and this one does not read, off
        // the clips, with the clips named for the window to say so.
        let retired = editor.drop_retired_fields();
        Ok(Session {
            path: path.to_owned(),
            settings,
            editor,
            upgraded,
            retired,
        })
    }

    /// Opens the project a [`projects::ProjectInfo`] describes.
    pub fn open_info(info: &projects::ProjectInfo) -> Result<Session, String> {
        Session::open(
            &info.path,
            DocumentSettings {
                name: info.name.clone(),
                width: info.width,
                height: info.height,
                rate_num: info.rate_num,
                rate_den: info.rate_den,
            },
        )
    }

    /// The links to retired effects this open read as links to the
    /// effects that stand in for them, old id and new. Empty when the
    /// document named none; the change is the document's once it is saved.
    pub fn upgraded(&self) -> &[(String, String)] {
        &self.upgraded
    }

    /// The clips this open found with fields an earlier version wrote and
    /// this one no longer reads, now taken off: reversed ones that play
    /// forwards, animated ones that hold still. Empty for most documents.
    pub fn retired(&self) -> &concat_project::RetiredFields {
        &self.retired
    }

    /// The project folder.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The session's settings: the project's name, and the frame and rate of
    /// the timeline being edited.
    ///
    /// Built rather than stored, because the frame is the active timeline's
    /// and the active timeline changes under a tab click. Everything that
    /// renders - the monitor, the export - asks here and gets the frame of
    /// whatever it is about to draw.
    pub fn settings(&self) -> DocumentSettings {
        let video = self.editor.project().active().video;
        DocumentSettings {
            name: self.settings.name.clone(),
            width: video.width,
            height: video.height,
            rate_num: video.rate_num,
            rate_den: video.rate_den,
        }
    }

    /// The active timeline's frame and rate.
    pub fn video(&self) -> VideoSettings {
        self.editor.project().active().video
    }

    /// Sets the active timeline's frame and rate, as an edit - undoable,
    /// and this timeline's alone. Anything a frame could not be is ignored
    /// by the command, for the reason a zero dimension is in
    /// [`Session::prepare_save`].
    pub fn set_video(&mut self, video: VideoSettings) -> Result<EditorView, String> {
        let timeline_id = self.editor.project().active_timeline_id.clone();
        self.apply(Command::SetTimelineVideo { timeline_id, video })
    }

    /// The edit as it stands.
    pub fn project(&self) -> &Project {
        self.editor.project()
    }

    /// Whether there is something to undo.
    pub fn can_undo(&self) -> bool {
        self.editor.can_undo()
    }

    /// Whether there is something to redo.
    pub fn can_redo(&self) -> bool {
        self.editor.can_redo()
    }

    /// The current state without changing anything.
    pub fn view(&self) -> EditorView {
        self.view_with(None)
    }

    fn view_with(&self, created_id: Option<String>) -> EditorView {
        let settings = self.settings();
        EditorView {
            project: self.editor.project().clone(),
            can_undo: self.editor.can_undo(),
            can_redo: self.editor.can_redo(),
            settings: SettingsView {
                name: settings.name,
                width: settings.width,
                height: settings.height,
                rate_num: settings.rate_num,
                rate_den: settings.rate_den,
            },
            created_id,
        }
    }

    /// Applies one edit command and returns the new state.
    pub fn apply(&mut self, command: Command) -> Result<EditorView, String> {
        self.apply_within(None, command)
    }

    /// Applies one edit command as a move of `gesture`, so that a knob
    /// dragged through many values is one undo step; see
    /// `concat_project::Editor::apply_within`. `None` is a step of its own.
    pub fn apply_within(
        &mut self,
        gesture: Option<&str>,
        command: Command,
    ) -> Result<EditorView, String> {
        if contains_audio_detach(&command) {
            return self.apply_persistent_detach(command);
        }
        let command = if contains_speech_ducking(&command) { Self::prepare_speech_ducking(self.editor.project(), &self.path, command)? } else { command };
        let outcome = self
            .editor
            .apply_within(gesture, command)
            .map_err(|error| error.to_string())?;
        Ok(self.view_with(outcome.created_id))
    }

    // Prepare the native command using the session's actual decoded media.
    // External activity fields are ignored; callers cannot substitute fake PCM results.
    fn prepare_speech_ducking(project: &Project, project_path: &str, command: Command) -> Result<Command, String> {
        use concat_project::commands::DuckingActivity;
        match command {
            Command::ApplySpeechDucking { music_clip_ids, narration_clip_ids, duck_gain, attack_seconds,
                release_seconds, threshold_db, minimum_speech_seconds, .. } => {
                if music_clip_ids.is_empty() || music_clip_ids.len() > 256 || narration_clip_ids.is_empty()
                    || narration_clip_ids.len() > 256 || !(-80.0..=-6.0).contains(&threshold_db)
                    || !(0.02..=2.0).contains(&minimum_speech_seconds) || !(0.0..1.0).contains(&duck_gain)
                    || !(0.01..=10.0).contains(&attack_seconds) || !(0.01..=10.0).contains(&release_seconds) {
                    return Err("Invalid speech ducking selection or settings".into());
                }
                let mut activity = Vec::new();
                let mut seen = std::collections::HashSet::new();
                let mut total = 0.0;
                for id in &narration_clip_ids {
                    if !seen.insert(id) || music_clip_ids.contains(id) {
                        return Err("Narration and music IDs must be unique and distinct".into());
                    }
                    let clip = project.active().clip(id).ok_or("Narration clip missing")?;
                    let media = project.media_by_id(&clip.media_id).ok_or("Narration media missing")?;
                    let mean = clip.speed_curve.as_deref().and_then(concat_project::speed::curve_of).map_or(clip.speed, |curve| curve.mean());
                    let end = clip.source_start + clip.duration * mean;
                    if media.placeholder || !media.has_audio
                        || !(0.0625..=16.0).contains(&mean) || !end.is_finite()
                        || clip.source_start < 0.0 || end <= clip.source_start {
                        return Err("Speech ducking needs original audio and supported forward speed".into());
                    }
                    total += end - clip.source_start;
                    if total > 7200.0 { return Err("Analyze at most two source hours per ducking operation".into()); }
                    let path = std::path::Path::new(project_path).join(&media.path);
                    let spans = concat_media::peaks::narration_activity(&path,
                        clip.audio_stream.map(|index| index as usize), clip.source_start, end,
                        threshold_db, minimum_speech_seconds * mean)?;
                    activity.push(DuckingActivity { clip_id: id.clone(), media_id: clip.media_id.clone(),
                        audio_stream: clip.audio_stream, source_start: clip.source_start, source_end: end, spans });
                }
                Ok(Command::ApplySpeechDucking { music_clip_ids, narration_clip_ids, duck_gain, attack_seconds,
                    release_seconds, threshold_db, minimum_speech_seconds, activity: Some(activity) })
            }
            Command::ProtectTrackLocks { timeline_id, locked_tracks, command } => Ok(Command::ProtectTrackLocks {
                timeline_id, locked_tracks, command: Box::new(Self::prepare_speech_ducking(project, project_path, *command)?),
            }),
            Command::ProtectCanvasTracks { timeline_id, locked_tracks, command } => Ok(Command::ProtectCanvasTracks {
                timeline_id, locked_tracks, command: Box::new(Self::prepare_speech_ducking(project, project_path, *command)?),
            }),
            _ => Err("Analyze speech ducking as one separate main-timeline operation".into()),
        }
    }

    /// Commit only an authentic host analysis of the still-current project,
    /// using authoritative current lane locks and normal undo bookkeeping.
    pub fn apply_prepared_speech_ducking(&mut self, prepared: PreparedSpeechDucking, locked_tracks: Vec<String>) -> Result<EditorView, String> {
        if prepared.path != self.path || &prepared.project != self.editor.project() {
            return Err("Timeline changed during narration analysis; apply ducking again".into());
        }
        let command = if locked_tracks.is_empty() { prepared.command } else {
            Command::ProtectTrackLocks {
                timeline_id: self.editor.project().active().id.clone(),
                locked_tracks,
                command: Box::new(prepared.command),
            }
        };
        let outcome = self.editor.apply_within(None, command).map_err(|error| error.to_string())?;
        Ok(self.view_with(outcome.created_id))
    }

    /// Both the GUI and headless API use this session. Stage the native
    /// command first (including track-lock validation), extract every stream,
    /// then publish the new media and mute together. On error the original
    /// editor and its undo history are untouched.
    fn apply_persistent_detach(&mut self, command: Command) -> Result<EditorView, String> {
        if !safe_detach_batch(&command) {
            return Err("Detach audio separately from structural or media replacement edits".into());
        }
        let checkpoint = self.editor.clone();
        let mut staged = checkpoint.clone();
        let outcome = staged.apply_within(None, command).map_err(|error| error.to_string())?;
        let sounds: Vec<_> = staged.project().active().clips.iter()
            .filter(|clip| clip.kind == concat_project::model::ClipKind::Audio
                && (clip.detached_from.is_some() || clip.extra.get("detachedAudioSource").and_then(serde_json::Value::as_str).is_some())
                && checkpoint.project().active().clip(&clip.id).is_none())
            .map(|clip| (clip.id.clone(), clip.media_id.clone(), clip.audio_stream, clip.name.clone()))
            .collect();
        if sounds.is_empty() {
            self.editor = staged;
            return Ok(self.view_with(outcome.created_id));
        }
        let root = std::fs::canonicalize(&self.path).map_err(|error| error.to_string())?;
        let audio = root.join("audio");
        std::fs::create_dir_all(&audio).map_err(|error| error.to_string())?;
        let audio = std::fs::canonicalize(audio).map_err(|error| error.to_string())?;
        if !audio.starts_with(&root) {
            return Err("Detached audio folder must be inside the project".into());
        }
        // Never overwrite a previous asset, including files retained for redo.
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
            .map_err(|error| error.to_string())?.as_nanos();
        let mut attempt = 0u32;
        let folder = loop {
            let candidate = audio.join(format!("detached-{stamp}-{attempt}"));
            match std::fs::create_dir(&candidate) {
                Ok(()) => break candidate,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    attempt = attempt.checked_add(1).ok_or("Too many detached audio folders")?;
                }
                Err(error) => return Err(error.to_string()),
            }
        };
        let result = (|| -> Result<(), String> {
            for (number, (id, media_id, stream, name)) in sounds.iter().enumerate() {
                let media = staged.project().media_by_id(media_id)
                    .ok_or("Original audio source is missing")?;
                let source = root.join(&media.path);
                let destination = folder.join(format!("track-{}.mka", number + 1));
                concat_media::audio::extract_audio_stream(&source, stream.map(|index| index as usize), &destination)
                    .map_err(crate::media::describe)?;
                let mut item = crate::media::probe(&destination.to_string_lossy())?.to_new_media();
                item.name = format!("{name} (Audio)");
                staged.materialize_detached_audio(id, item).map_err(|error| error.to_string())?;
            }
            Ok(())
        })();
        if let Err(error) = result {
            let _ = std::fs::remove_dir_all(&folder);
            return Err(error);
        }
        staged.finish_transaction(checkpoint, true);
        self.editor = staged;
        Ok(self.view_with(outcome.created_id))
    }

    pub fn apply_hyperfame_sync(&mut self, spec: &serde_json::Value, locked: &[String],
        source_root: &std::path::Path) -> Result<bool, String> {
        self.editor.apply_hyperfame_sync(spec, locked, source_root)
    }

    /// Snapshot the editor and its history for an exclusive GUI transaction.
    pub fn transaction_checkpoint(&self) -> Editor { self.editor.clone() }

    pub fn finish_transaction(&mut self, checkpoint: Editor, commit: bool) -> bool {
        self.editor.finish_transaction(checkpoint, commit)
    }

    /// Ends the gesture in progress: the next command naming it starts a
    /// new undo step.
    pub fn end_gesture(&mut self) {
        self.editor.end_gesture();
    }

    /// Steps the history back one edit.
    pub fn undo(&mut self) -> EditorView {
        self.editor.undo();
        self.view()
    }

    /// Steps the history forward one edit.
    pub fn redo(&mut self) -> EditorView {
        self.editor.redo();
        self.view()
    }

    /// Takes a new name, if there is one, and hands back what a save must
    /// write: the folder and the document. The frame is not a parameter any
    /// more - it is the active timeline's, set through [`Session::set_video`]
    /// as an edit. The disk write is the caller's, so it can happen off the
    /// thread that owns the session; [`Session::save`] does both.
    pub fn prepare_save(&mut self, name: Option<&str>) -> (String, serde_json::Value) {
        if let Some(name) = name {
            let trimmed = name.trim();
            if !trimmed.is_empty() {
                self.settings.name = trimmed.to_owned();
            }
        }
        (self.path.clone(), self.document())
    }

    /// Stage a named save without changing the open session until the
    /// supplied writer confirms success. GUI settings edits still use
    /// prepare_save; synchronous save callers share this commit boundary.
    pub fn save_with<T, E>(&mut self, name: Option<&str>,
        write: impl FnOnce(&str, &serde_json::Value) -> Result<T, E>) -> Result<T, E> {
        let name = name.map(str::trim).filter(|name| !name.is_empty());
        let mut document = self.document();
        if let Some(name) = name {
            document["name"] = serde_json::json!(name);
        }
        let result = write(&self.path, &document)?;
        if let Some(name) = name {
            self.settings.name = name.to_owned();
        }
        Ok(result)
    }

    /// Writes the session's document to its project folder.
    pub fn save(&mut self, name: Option<&str>) -> Result<(), String> {
        self.save_with(name, |path, document| {
            match projects::save_ordered(path, document, projects::ticket())? {
                projects::Saved::Written => Ok(()),
                projects::Saved::Superseded => Err("Save superseded by a newer snapshot".into()),
            }
        })
    }

    /// The document as it would be saved.
    pub fn document(&self) -> serde_json::Value {
        let mut document = self.editor.to_document(&self.settings);
        // Store files inside the project by relative path. The in-memory
        // editor keeps absolute paths for the decoder and UI; Session::open
        // resolves these relative references again after a folder is moved.
        if let Ok(root) = Path::new(&self.path).canonicalize() {
            if let Some(media) = document.get_mut("media").and_then(serde_json::Value::as_array_mut) {
                for item in media {
                    let Some(raw) = item.get("path").and_then(serde_json::Value::as_str) else { continue; };
                    let source = Path::new(raw);
                    let candidate = if source.is_absolute() { source.to_path_buf() } else { root.join(source) };
                    let resolved = candidate.canonicalize().unwrap_or(candidate);
                    if let Some(relative) = relative_media_path(&root, &resolved) {
                        if !relative.components().any(|part| matches!(part, std::path::Component::ParentDir)) {
                            item["path"] = serde_json::Value::String(relative.to_string_lossy().replace('\\', "/"));
                        }
                    }
                }
            }
        }
        let project = self.editor.project();
        if !project.transition_sfx_enabled() { return document; }
        let path = std::path::Path::new(&self.path);
        let base = concat_export::flatten::flatten_timeline_in(project, None, Some(path));
        let video = project.active().video;
        let cues = concat_export::transition_sfx::cues_with_parent_transitions(
            &base, project.active(), video.rate_num, video.rate_den, path,
        );
        if cues.is_empty() { return document; }
        // These records are transport-only; the editor reads the authored
        // project, and the bundle adds the derived audio to its render copy.
        let mut media = Vec::new();
        let mut clips = Vec::new();
        let mut paths = std::collections::BTreeMap::new();
        for (i, generated) in cues.iter().enumerate() {
            let cue = &generated.clip;
            let id = paths.entry(cue.path.clone()).or_insert_with(|| {
                let id = format!("__transition_sfx_media_{i}");
                media.push(serde_json::json!({"id":id,"name":"Transition SFX","path":cue.path,
                    "kind":"audio","duration":cue.media_duration,"hasAudio":true}));
                id
            });
            let cue_id = generated.generated_id.clone()
                .unwrap_or_else(|| format!("__transition_sfx_cue_{i}"));
            clips.push(serde_json::json!({"id":cue_id,
                "trackId":"__transition_sfx_render","mediaId":id,"kind":"audio",
                "start":cue.start,"duration":cue.duration,"sourceStart":cue.source_start,
                "speed":cue.speed,"volume":cue.volume,"fadeIn":cue.fade_in,"fadeOut":cue.fade_out,
                "preservePitch":cue.preserve_pitch}));
        }
        // Avoid collision with any existing authored ID, including imported
        // project IDs not minted by the editor.
        let active = project.active();
        if active.tracks.iter().any(|t| t.id == "__transition_sfx_render") ||
            active.clips.iter().any(|c| c.id.starts_with("__transition_sfx_cue_")) ||
            project.media.iter().any(|m| m.id.starts_with("__transition_sfx_media_")) {
            return document;
        }
        document["transitionSfxRender"] = serde_json::json!({"media":media,"clips":clips,
            "track":{"id":"__transition_sfx_render","visible":true,"muted":false}});
        document
    }

    /// The active timeline flattened for rendering. This is what export and
    /// preview consume: the engine flattens its own session, so the pixels
    /// rendered are the model's, never a copy of it.
    pub fn flattened_clips(&self) -> Vec<concat_export::ExportClip> {
        let project = self.editor.project();
        let mut clips = concat_export::flatten::flatten_timeline_in(
            project, None, Some(std::path::Path::new(&self.path)),
        );
        if project.transition_sfx_enabled() {
            let video = project.active().video;
            let cues = concat_export::transition_sfx::cues_with_parent_transitions(
                &clips, project.active(), video.rate_num, video.rate_den,
                std::path::Path::new(&self.path),
            );
            clips.extend(cues.into_iter().map(|generated| generated.clip));
        }
        clips
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> DocumentSettings {
        DocumentSettings {
            name: "Test".to_owned(),
            width: 1920,
            height: 1080,
            rate_num: 30,
            rate_den: 1,
        }
    }

    #[test]
    fn a_fresh_project_opens_empty_and_round_trips_a_save() {
        let scratch =
            std::env::temp_dir().join(format!("concat-session-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&scratch);
        std::fs::create_dir_all(&scratch).expect("scratch dir");
        let info = projects::create(&scratch.to_string_lossy(), "Fresh", 1920, 1080, 30, 1)
            .expect("creates");

        let mut session = Session::open_info(&info).expect("opens the settings-only manifest");
        assert!(!session.can_undo());
        assert_eq!(
            (session.settings().width, session.settings().height),
            (1920, 1080),
            "the manifest's frame seeds the first timeline"
        );
        let view = session
            .apply(Command::AddTrack { bottom: false })
            .expect("adds a track");
        assert!(view.can_undo);
        session
            .set_video(VideoSettings {
                width: 1280,
                height: 720,
                rate_num: 25,
                rate_den: 1,
                color_space: Default::default(),
            })
            .expect("sets the frame");
        session.save(Some("Renamed")).expect("saves");

        let reopened = Session::open(&info.path, settings()).expect("reopens");
        assert_eq!(
            reopened.settings().name,
            "Test",
            "the manifest's name is what open gets"
        );
        assert_eq!(
            (reopened.settings().width, reopened.settings().height),
            (1280, 720),
            "the document's frame wins over the manifest's"
        );
        assert_eq!(reopened.settings().rate_num, 25, "and so does its rate");
        assert_eq!(
            reopened.project().active().tracks.len(),
            session.project().active().tracks.len()
        );

        let _ = std::fs::remove_dir_all(&scratch);
    }

    #[test]
    fn project_media_paths_round_trip_after_the_project_folder_moves() {
        let scratch = tempfile::tempdir().expect("temporary root");
        let info = projects::create(scratch.path().to_str().expect("root path"), "Portable",
            1920, 1080, 30, 1).expect("creates project");
        let media_dir = Path::new(&info.path).join("media");
        std::fs::create_dir_all(&media_dir).expect("creates media folder");
        let media_path = media_dir.join("capture.png");
        std::fs::write(&media_path, b"portable screenshot").expect("writes media");

        let mut session = Session::open_info(&info).expect("opens project");
        session.apply(Command::AddMedia {
            item: concat_project::commands::NewMedia {
                path: media_path.to_string_lossy().into_owned(),
                name: "capture.png".into(),
                duration: None,
                kind: concat_project::model::MediaKind::Image,
                width: Some(1),
                height: Some(1),
                frame_rate: None,
                frame_rate_fraction: None,
                video_codec: None,
                audio_codec: None,
                has_audio: false,
                audio_tracks: Vec::new(),
                origin: None,
                color_space: Default::default(),
            },
        }).expect("adds project media");
        assert_eq!(session.document()["media"][0]["path"], "media/capture.png");
        session.save(None).expect("saves relative media reference");
        drop(session);

        let moved = scratch.path().join("Moved");
        std::fs::rename(&info.path, &moved).expect("moves complete project folder");
        let moved_text = moved.to_string_lossy().into_owned();
        let reopened = Session::open(&moved_text, settings()).expect("opens moved project");
        assert_eq!(
            reopened.project().media[0].path,
            moved.join("media/capture.png").to_string_lossy().into_owned()
        );
        assert_eq!(reopened.document()["media"][0]["path"], "media/capture.png");
    }

    #[cfg(unix)]
    #[test]
    fn project_relative_media_paths_cannot_escape_through_a_symlinked_folder() {
        let scratch = tempfile::tempdir().expect("temporary root");
        let info = projects::create(scratch.path().to_str().expect("root path"), "Symlink",
            1920, 1080, 30, 1).expect("creates project");
        let media_dir = Path::new(&info.path).join("media");
        std::fs::create_dir_all(&media_dir).expect("creates media folder");
        let media_file = media_dir.join("missing.png");
        std::fs::write(&media_file, b"temporary media").expect("writes media file");

        let mut session = Session::open_info(&info).expect("opens project");
        session.apply(Command::AddMedia {
            item: concat_project::commands::NewMedia {
                path: media_file.to_string_lossy().into_owned(),
                name: "missing.png".into(),
                duration: None,
                kind: concat_project::model::MediaKind::Image,
                width: Some(1),
                height: Some(1),
                frame_rate: None,
                frame_rate_fraction: None,
                video_codec: None,
                audio_codec: None,
                has_audio: false,
                audio_tracks: Vec::new(),
                origin: None,
                color_space: Default::default(),
            },
        }).expect("adds missing media reference");
        session.save(None).expect("saves relative media reference");
        drop(session);

        let outside = scratch.path().join("outside");
        std::fs::create_dir(&outside).expect("creates outside folder");
        std::fs::remove_dir_all(&media_dir).expect("removes real media folder");
        std::os::unix::fs::symlink(&outside, &media_dir).expect("installs outside symlink");
        assert!(Session::open(&info.path, settings()).is_err());
    }

    #[test]
    fn a_corrupt_document_is_refused() {
        let scratch =
            std::env::temp_dir().join(format!("concat-corrupt-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&scratch);
        std::fs::create_dir_all(&scratch).expect("scratch dir");
        std::fs::write(scratch.join("concat.json"), br#"{"timelines": "garbage"}"#)
            .expect("writes");
        assert!(Session::open(&scratch.to_string_lossy(), settings()).is_err());
        let _ = std::fs::remove_dir_all(&scratch);
    }

    #[test]
    fn a_truncated_document_is_refused_rather_than_replaced() {
        let scratch =
            std::env::temp_dir().join(format!("concat-truncated-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&scratch);
        std::fs::create_dir_all(&scratch).expect("scratch dir");
        // A save cut short by a power cut or an outside tool: the file is
        // there, and it is not JSON. Opening it as an empty project would
        // let the next save replace whatever was edited.
        std::fs::write(
            scratch.join("concat.json"),
            br#"{"version": 1, "timelines": ["#,
        )
        .expect("writes");
        let opened = Session::open(&scratch.to_string_lossy(), settings());
        assert!(opened.is_err(), "a half document is not an empty project");
        let _ = std::fs::remove_dir_all(&scratch);
    }
}
