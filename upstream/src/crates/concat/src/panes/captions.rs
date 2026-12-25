// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer and Concat contributors

//! The captions sheet: the tray's Captions tool, as a form and then as a
//! progress report.
//!
//! One switch says what it captions: "Use Sample Voice", on, takes
//! the words from a clip with sound, chosen in the sheet from the clips on
//! the timeline that have any; off, from a script typed in it. It opens on
//! when a clip with sound is selected, or when a clip's menu opened it on
//! that clip, and off otherwise. Either lands as one batch of title clips,
//! one undo step.
//! The transcriber runs on a worker and reports as
//! [`CaptionsMsg::Progress`], ending as [`CaptionsMsg::Finished`].
//!
//! The sheet also reads a SubRip file in as captions, with the same look,
//! and writes the timeline's captions out as one.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use concat_project::Command;
use concat_project::model::{ClipKind, TextStyle};
use concat_project::srt;
use concat_speech::JobStage;
use concat_speech::transcribe::Segment;

use crate::host::{on_ui_in_project, spawn_in_project};
use crate::i18n::{t, tf};
use crate::panes::Msg;
use crate::panes::pace::{Pace, Stage, Timings};
use crate::panes::settings::installed;
use crate::studio::Studio;
use crate::ui::CaptionsSheetData;

/// Where a caption sits, by the sheet's row: a frame-height fraction from
/// the centre, positive down. Bottom, centre, top.
const CAPTION_OFFSETS: [f64; 3] = [0.35, 0.0, -0.35];
/// A caption's cap height by the sheet's row, as a fraction of the frame.
const CAPTION_SIZES: [f64; 3] = [0.04, 0.05, 0.065];
/// A rough speaking rate, for a script's timing and the speech sheet's
/// estimate.
pub const CHARS_PER_SECOND: f32 = 14.0;

/// Everything that can happen to the captions sheet.
#[derive(Clone, Debug)]
pub enum CaptionsMsg {
    GroqGenerate(Option<String>),
    /// Inspector Sources control: generate for narration and/or supporting clips.
    GroqSources { narration: bool, supporting: bool },
    GroqCancel,
    GroqSections { retry_failed: bool },
    GroqAdvance(String),
    ImportNarrationJson,
    ImportNarrationJsonFrom { path: PathBuf, project: String, source: String },
    ExportNarrationJson,
    GroqFinished { request: concat_speech::groq::Request, result: Result<serde_json::Value, String> },

    /// The tray's Captions tool: the selected clip's voice when it has
    /// sound, the script otherwise.
    Open,
    /// A clip's menu: the sheet on that clip's voice.
    OpenOnClip(String),
    Close,
    /// The "Use Sample Voice" switch.
    VoiceToggled(bool),
    /// Row in the list of clips with sound.
    SourceChanged(i32),
    TextEdited(String),
    ModelChanged(i32),
    KaraokeToggled(bool),
    /// Use the existing GPU queue instead of local speech inference.
    GpuToggled(bool),
    GpuRenderToggled(bool),
    /// Purple word backing or yellow phrase bar.
    PresetChanged(i32),
    /// Import the accurate editable result returned by the worker.
    ImportGpuJson,
    ImportGpuJsonFrom(PathBuf),
    PlacementChanged(i32),
    SizeChanged(i32),
    /// Run the pass the sheet describes.
    Begin,
    Cancel,
    /// The transcriber's worker reporting the stage it is in.
    Progress(JobStage),
    /// The transcriber's worker is done: what was said, or why not.
    Finished(Result<Vec<Segment>, String>),
    /// Asks for a SubRip file to read in.
    ImportSrt,
    /// The SubRip file chosen: its cues as captions.
    ImportSrtFrom(PathBuf),
    /// Asks where to write the captions as SubRip.
    ExportSrt,
    /// Where they go.
    ExportSrtTo(PathBuf),
}

/// The clip a transcription is running over, as the finished segments
/// need it: where it starts on the timeline and how fast it plays.
#[derive(Clone, Debug)]
struct Subject {
    timeline_id: String,
    clip: concat_project::model::Clip,
    media_path: String,
    start: f64,
    speed: f64,
    /// The look chosen when the run began.
    look: (f64, f64),
    /// The transcriber model, and the thirty-second windows whisper reads
    /// the sound in: what the run's timing is kept by.
    model: String,
    windows: f32,
    karaoke: bool,
}

#[path="caption_batch.rs"]
pub(crate) mod caption_batch;
use caption_batch::GroqBatch;

/// Seconds whisper takes over one thirty-second window, per megabyte of
/// model, before a run on the model has been timed: about a second for
/// base and ten for medium on eight cores of a recent CPU.
const WINDOW_SECONDS_PER_MB: f32 = 1.0 / 160.0;

#[derive(Default)]
struct GroqState {
    request: Option<concat_speech::groq::Request>,
    stamp: Option<(u64, std::time::SystemTime)>,
    transcript: Option<serde_json::Value>,
    error: Option<String>,
    cancel_requested: bool,
    apply_captions: bool,
    imported: bool,
}
fn media_stamp(path:&str)->Option<(u64,std::time::SystemTime)> {
    let m=std::fs::metadata(path).ok()?;
    if !m.is_file(){return None;}
    Some((m.len(),m.modified().ok()?))
}

/// The captions sheet's state.
#[derive(Default)]
pub struct CaptionsPane {
    pub open: bool,
    /// "Use Sample Voice": the words come from [`Self::clip`]'s sound
    /// when on, from [`Self::text`] when off.
    pub from_voice: bool,
    /// Opt in to audio-aligned, one-word caption clips.
    pub karaoke: bool,
    pub gpu: bool,
    pub render_after: bool,
    pub preset: usize,
    /// The clip whose voice is transcribed: one with sound, chosen from the
    /// timeline's. Kept while the switch is off, so turning it back on
    /// returns to the same clip. The panel floats over a live editor, so
    /// a clip with sound selected since is the one shown and run instead;
    /// see [`Self::subject_clip`].
    pub clip: Option<String>,
    /// The sole selection when [`Self::clip`] was chosen - opened on, or
    /// picked from the list - so a later selection can be told from it.
    chosen_with: Option<String>,
    /// The script's words.
    pub text: String,
    /// Row in the installed transcriber list.
    pub model: usize,
    /// 0 bottom, 1 centre, 2 top.
    pub placement: usize,
    /// 0 small, 1 medium, 2 large.
    pub size: usize,
    pub running: bool,
    pub groq_running: bool,
    groq_state: GroqState,
    groq_batch: Option<GroqBatch>,
    /// How far the running transcription looks.
    pub pace: Pace,
    /// Why the last run failed, when it did.
    pub message: String,
    /// The clip under the running transcription.
    subject: Option<Subject>,
    /// How long each model took this session, for the next run's bar.
    timings: Timings,
}

impl CaptionsPane {
    /// Applies one message. The studio is the rest of the window; while
    /// this runs the studio's copy of the pane is a blank it must not read.
    pub fn update(&mut self, msg: CaptionsMsg, studio: &mut Studio) {
        match msg {
            CaptionsMsg::GroqAdvance(token) => {
                if !self.groq_running && self.groq_batch.as_ref().is_some_and(|b|b.run_token==token && (!b.pending.is_empty()||b.current.is_none())){
                    self.advance_groq_batch(studio);
                }
            }
            CaptionsMsg::GroqSections { retry_failed } => {
                if let Err(error)=self.start_section_captions(studio,retry_failed){studio.notify(&error,true);}
            }
            CaptionsMsg::GroqCancel => {
                if self.caption_batch_busy() {
                    if let Some(batch)=self.groq_batch.as_mut(){batch.cancel();}
                    self.cancel_groq(&studio.host.transcriber);
                    studio.notify("Cancelling caption generation…", false);
                }
            }
            CaptionsMsg::GroqSources { narration, supporting } => {
                if self.caption_batch_busy() || self.running || studio.host.transcriber.is_busy() {
                    studio.notify("Finish or cancel the active transcription first", true);
                } else {
                    let (sources,narration_found,supporting_found)=
                        caption_batch::caption_sources(studio.project(),narration,supporting);
                    if sources.is_empty() {
                        let what=match (narration,supporting){
                            (true,true)=>"No narration or supporting clips (S#C#) found in this timeline",
                            (true,false)=>"No narration clips found — tag the narration track or clips first",
                            _=>"No supporting clips found — supporting clips are named S#C# or sit on a Supporting track",
                        };
                        studio.notify(what,true);
                    } else {
                        studio.notify(&format!("Generating captions: {narration_found} narration, {supporting_found} supporting clips"),false);
                        if sources.len()>1 {
                            let project=studio.session.as_ref().map(|session|session.path().to_owned()).unwrap_or_default();
                            self.groq_batch=Some(GroqBatch::select(self.groq_batch.take(),project,sources));
                            self.advance_groq_batch(studio);
                        } else {
                            self.groq_batch=None;
                            if let Err(error)=self.start_groq(studio,sources.into_iter().next(),true){studio.notify(&error,true);}
                        }
                    }
                }
            }
            CaptionsMsg::GroqGenerate(explicit) => {
                if explicit.is_none() && !self.caption_batch_busy() && !caption_batch::narration_sources(studio.project()).is_empty(){
                    if let Err(error)=self.start_section_captions(studio,false){studio.notify(&error,true);}
                    return;
                }
                if self.caption_batch_busy() {
                    if let Some(batch)=self.groq_batch.as_mut(){batch.cancel();}
                    self.cancel_groq(&studio.host.transcriber);
                    studio.notify("Cancelling Groq transcription…", false);
                } else {
                    let sources:Vec<_>=if let Some(source)=explicit {vec![source]}else{
                        studio.timeline().clips.iter().filter(|clip|
                            studio.selection.contains(&clip.id) && !clip.extra.contains_key("canvasOwner") && studio.clip_has_sound(clip)
                        ).map(|clip|clip.id.clone()).collect()
                    };
                    if sources.len()>1 {
                        let project=studio.session.as_ref().map(|session|session.path().to_owned()).unwrap_or_default();
                        self.groq_batch=Some(GroqBatch::select(self.groq_batch.take(),project,sources));
                        self.advance_groq_batch(studio);
                    }else{
                        self.groq_batch=None;
                        if let Err(error)=self.start_groq(studio,sources.into_iter().next(),true){studio.notify(&error,true);}
                    }
                }
            }
            CaptionsMsg::GroqFinished { request, result } => {
                let source=request.source_id.clone();
                self.finish_groq(studio,request,result);
                if self.groq_batch.as_ref().is_some_and(|batch|batch.current.as_deref()==Some(source.as_str())) {
                    let error=self.groq_state.error.clone();
                    if let Some(batch)=self.groq_batch.as_mut(){
                        batch.finish(source,error.map_or(Ok(()),Err));
                    }
                    if self.save_groq_batch(studio) && !self.groq_state.cancel_requested {self.advance_groq_batch(studio);}
                }
            }
            // A run in progress is shown as it is, however the panel is
            // asked for again: closing it never stopped the run.
            CaptionsMsg::Open | CaptionsMsg::OpenOnClip(_) if self.groq_running => studio.notify("Finish Groq transcription first", false),
            CaptionsMsg::Open | CaptionsMsg::OpenOnClip(_) if self.running => self.open = true,
            CaptionsMsg::Open => {
                let selected = studio.sole_selection();
                self.open_on(studio, selected, true);
            }
            CaptionsMsg::OpenOnClip(id) => self.open_on(studio, Some(id), true),
            CaptionsMsg::Close => self.open = false,
            CaptionsMsg::VoiceToggled(on) => {
                self.from_voice = on;
                self.message.clear();
                let sources = sources(studio);
                if on
                    && !self
                        .clip
                        .as_ref()
                        .is_some_and(|id| sources.iter().any(|s| &s.id == id))
                {
                    self.clip = sources.first().map(|source| source.id.clone());
                    self.chosen_with = studio.sole_selection();
                }
            }
            CaptionsMsg::SourceChanged(index) => {
                if let Some(source) = usize::try_from(index)
                    .ok()
                    .and_then(|index| sources(studio).into_iter().nth(index))
                {
                    self.clip = Some(source.id);
                    self.chosen_with = studio.sole_selection();
                    self.message.clear();
                }
            }
            CaptionsMsg::TextEdited(text) => self.text = text,
            CaptionsMsg::ModelChanged(index) => self.model = index.max(0) as usize,
            CaptionsMsg::KaraokeToggled(on) => self.karaoke = on,
            CaptionsMsg::GpuToggled(on) => { self.gpu = on; self.message.clear(); },
            CaptionsMsg::GpuRenderToggled(on) => self.render_after=on,
            CaptionsMsg::PresetChanged(index) => self.preset = (index.max(0) as usize).min(1),
            CaptionsMsg::ImportGpuJson => {
                crate::host::pick_files_then("Import GPU caption JSON".into(), Some(("GPU Caption JSON".into(), &["json"])),
                    |studio, _, _, paths| { if let Some(path) = paths.into_iter().next() {
                        studio.handle(Msg::Captions(CaptionsMsg::ImportGpuJsonFrom(path)));
                    }});
            }
            CaptionsMsg::ImportGpuJsonFrom(path) => {
                let result = std::fs::metadata(&path).map_err(|e| e.to_string()).and_then(|meta| {
                    if meta.len()>16*1024*1024 { return Err("Caption artifact exceeds 16 MiB".into()); }
                    let source=std::fs::read_to_string(path).map_err(|e|e.to_string())?;
                    let artifact: serde_json::Value = serde_json::from_str(&source).map_err(|e|e.to_string())?;
                    if studio.compound_view_bounds().is_some() || artifact["sourceClipId"].as_str().and_then(|id|studio.clip(id)).is_some_and(|c|concat_project::drag_edit::visible_compound_group(c).is_some()) {
                        return Err("Expand the compound and return to the main timeline before importing captions".into());
                    }
                    Ok(Command::ImportGpuCaptions { artifact })
                });
                match result.and_then(|command|studio.apply_result(command)) { Ok(_) => { self.open=false; },
                    Err(error) => self.message=error }
            }
            CaptionsMsg::PlacementChanged(index) => {
                self.placement = (index.max(0) as usize).min(2);
            }
            CaptionsMsg::SizeChanged(index) => self.size = (index.max(0) as usize).min(2),
            CaptionsMsg::Begin if self.running || self.groq_running || studio.host.transcriber.is_busy() => {
                self.message = "Another transcription is running".into();
            }
            CaptionsMsg::Begin if studio.compound_view_bounds().is_some() => {
                self.message="Return to the main timeline before creating captions".into();
            }
            CaptionsMsg::Begin if self.gpu && self.from_voice => {
                let available = sources(studio);
                if let Some(source_id) = self.subject_clip(studio, &available) {
                    let request = serde_json::json!({"version":1,"sourceClipId":source_id,
                        "model":"small","language":null,"wordTimestamps":true,
                        "preset":if self.preset==0 {"purple-word"} else {"yellow-bar"},"renderAfter":self.render_after});
                    if let Err(error)=studio.apply_result(Command::SetGpuCaptionRequest { request: Some(request) }) {self.message=error;return;}
                    self.message="GPU caption task prepared. Save this project, use File → Send to GPU, then Start Queue. Import the returned caption JSON to edit and preview before rendering.".into();
                } else { self.message="Select an audio/video source before preparing GPU captions".into(); }
            }
            CaptionsMsg::Begin => {
                if self.from_voice {
                    self.run_sound(studio);
                } else {
                    self.run_script(studio);
                }
            }
            CaptionsMsg::Cancel => {
                if self.running {
                    self.subject = None;
                    studio.host.transcriber.cancel();
                }
                self.open = false;
            }
            CaptionsMsg::Progress(stage) => self.pace.report(stage),
            CaptionsMsg::Finished(result) => {
                self.running = false;
                let subject = self.subject.take();
                if subject.is_none() { return; }
                if let (Ok(_), Some(subject)) = (&result, &subject) {
                    self.timings
                        .keep(&subject.model, self.pace.learned(subject.windows));
                }
                match result {
                    Ok(segments) => {
                        let Some(subject) = subject else {
                            return;
                        };
                        if studio.compound_view_bounds().is_some(){studio.notify("Return to the main timeline and generate captions again.",true);return;}
                        let source_unchanged = studio.project().active_timeline_id == subject.timeline_id
                            && studio.clip(&subject.clip.id).is_some_and(|clip| {
                                clip.media_id == subject.clip.media_id
                                    && clip.start == subject.clip.start
                                    && clip.source_start == subject.clip.source_start
                                    && clip.duration == subject.clip.duration
                                    && clip.speed == subject.clip.speed
                                    && clip.audio_stream == subject.clip.audio_stream
                                    && clip.speed_curve.is_none()
                                    && studio.project().media_by_id(&clip.media_id).is_some_and(|media| media.path == subject.media_path)
                            });
                        if !source_unchanged {
                            self.message = "Narration changed; generate captions again".into();
                            studio.notify(&self.message, true);
                            return;
                        }
                        let look = subject.look;
                        let base = studio.prefs.title_style.clone();
                        // Never mislabel guessed character-length pacing as
                        // voice alignment. Fail closed if experimental Whisper
                        // segmentation cannot provide one actual word per cue.
                        if subject.karaoke && !karaoke_words_aligned(&segments, subject.start, subject.speed) {
                            self.message = "Word timestamps unavailable for this transcription. Try another Whisper model.".into();
                            return;
                        }
                        let commands: Vec<Command> = segments
                            .into_iter()
                            .filter_map(|segment| {
                                let text = segment.text.trim().to_owned();
                                (!text.is_empty()).then(|| {
                                    caption_clip(
                                        text,
                                        subject.start + segment.start / subject.speed,
                                        if subject.karaoke {
                                            // Preserve ASR boundaries. Extending every word
                                            // to two frames would overlap the next word.
                                            (segment.end - segment.start) / subject.speed
                                        } else {
                                            ((segment.end - segment.start) / subject.speed).max(0.2)
                                        },
                                        look,
                                        base.as_ref(),
                                        subject.karaoke,
                                    )
                                })
                            })
                            .collect();
                        let count = commands.len();
                        self.open = false;
                        if count == 0 {
                            studio.notify(&t("captions.nothingSaidClip"), true);
                        } else {
                            match studio.apply_result(Command::Batch { commands }) {
                                Ok(_)=>studio.notify(&tf("captions.addedCaptions", &[&count]), false),
                                Err(error)=>studio.notify(&error,true),
                            }
                        }
                    }
                    // Asked for: the sheet is already on its way down.
                    Err(error) if error.contains("cancel") => self.open = false,
                    // Closed while it ran: the panel is not there to say
                    // it, so the notice does, and the panel too next time.
                    Err(error) => {
                        if !self.open {
                            studio.notify(&error, true);
                        }
                        self.message = error;
                    }
                }
            }
            // Asked with the studio unborrowed, on a turn of its own; see
            // `host::after_dialog`.
            CaptionsMsg::ImportNarrationJson => {
                if self.groq_running || self.running || studio.host.transcriber.is_busy() {
                    studio.notify("Finish the active transcription first",true);
                    return;
                }
                let Some(project)=studio.session.as_ref().map(|s|s.path().to_owned()) else {
                    studio.notify("Open a project first",true);return;
                };
                let selected=studio.sole_selection().and_then(|id|studio.clip(&id)).filter(|c|studio.clip_has_sound(c));
                let mut audio=studio.timeline().clips.iter().filter(|c|c.kind==ClipKind::Audio && studio.clip_has_sound(c));
                let Some(source)=selected.or_else(||{let first=audio.next()?;if audio.next().is_none(){Some(first)}else{None}}).map(|c|c.id.clone()) else {
                    studio.notify("Select one narration audio clip before importing JSON",true);return;
                };
                crate::host::pick_files_then("Import Narration JSON".into(),Some(("Caption JSON".into(), &["json"])),
                    move |studio,_,_,paths| {
                        if let Some(path)=paths.into_iter().next(){
                            studio.handle(Msg::Captions(CaptionsMsg::ImportNarrationJsonFrom{path,project,source}));
                        }
                    });
            }
            CaptionsMsg::ImportNarrationJsonFrom {path,project,source} => {
                if !studio.session.as_ref().is_some_and(|s|s.path()==project.as_str()){
                    studio.notify("Project changed; import cancelled",true);return;
                }
                match self.narration_import_path(studio,&source,&path) {
                    Ok(_)=>match self.apply_imported_captions(studio,&source,None) {
                        Ok(_)=>studio.notify("Local JSON imported — editable captions created",false),
                        Err(error)=>studio.notify(&error,true),
                    },
                    Err(error)=>studio.notify(&error,true),
                }
            }
            CaptionsMsg::ExportNarrationJson => {
                let Some(source)=self.groq_state.request.as_ref().map(|r|r.source_id.clone()) else {
                    studio.notify("Generate or import narration first",true);return;
                };
                match self.narration_export(studio,&source) {
                    Ok(result)=>studio.notify(&format!("Narration exported: {}",result["filename"].as_str().unwrap_or("JSON")),false),
                    Err(error)=>studio.notify(&error,true),
                }
            }
            CaptionsMsg::ImportSrt => crate::host::pick_files_then(
                t("captions.importSrt"),
                Some((t("captions.subRipSubtitles"), &["srt"])),
                |studio, _, _, paths| {
                    if let Some(path) = paths.into_iter().next() {
                        studio.handle(Msg::Captions(CaptionsMsg::ImportSrtFrom(path)));
                    }
                },
            ),
            CaptionsMsg::ImportSrtFrom(path) => self.import_srt(studio, &path),
            CaptionsMsg::ExportSrt => self.ask_export_srt(studio),
            CaptionsMsg::ExportSrtTo(path) => self.export_srt(studio, &path),
        }
    }

    /// A SubRip file's cues as captions where the file times them, with
    /// the sheet's look: one batch, one undo step. A file that is not
    /// UTF-8 is read as best it can be.
    fn import_srt(&mut self, studio: &mut Studio, path: &Path) {
        if studio.compound_view_bounds().is_some(){self.message="Return to the main timeline before importing captions".into();return;}
        let cues = std::fs::read(path)
            .map_err(|error| error.to_string())
            .and_then(|bytes| {
                srt::parse(&String::from_utf8_lossy(&bytes)).map_err(|error| error.to_string())
            });
        let cues = match cues {
            Ok(cues) => cues,
            Err(error) => {
                log::warn!("captions: could not read {}: {error}", path.display());
                self.message = tf("captions.couldNotReadSubtitles", &[&error]);
                return;
            }
        };
        let look = self.look();
        let base = studio.prefs.title_style.clone();
        let commands = srt_commands(cues, look, base.as_ref());
        if commands.is_empty() {
            self.message = t("captions.noSubtitlesInFile");
            return;
        }
        let count = commands.len();
        self.open = false;
        studio.apply(Command::Batch { commands });
        studio.notify(&tf("captions.addedCaptions", &[&count]), false);
    }

    /// Asks where to write the captions, offering the project's folder
    /// and its name. A phone has no such dialog: the file is written
    /// beside the project under a name nothing there has, and handed to
    /// the phone to put where its file manager shows it.
    fn ask_export_srt(&mut self, studio: &mut Studio) {
        if export_lane(studio).is_none() {
            self.message = t("captions.noCaptionsToExport");
            return;
        }
        let name = format!("{}.srt", file_stem(studio));
        // No project, no project folder: Documents, as anywhere else a
        // file is written with nothing better to offer.
        let folder = studio
            .session
            .as_ref()
            .map(|session| PathBuf::from(session.path()))
            .unwrap_or_else(|| PathBuf::from(crate::studio::home_folder("Documents")));
        if cfg!(any(target_os = "android", target_os = "ios")) {
            let path = unique_path(&folder, &name);
            self.export_srt(studio, &path);
            return;
        }
        let title = t("captions.exportSrt");
        let family = t("captions.subRipSubtitles");
        crate::host::after_dialog(
            move || {
                let chosen = crate::platform::save_file(
                    &title,
                    &folder,
                    &name,
                    (family.as_str(), &["srt"]),
                )?;
                Some(
                    if chosen
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("srt"))
                    {
                        chosen
                    } else {
                        chosen.with_extension("srt")
                    },
                )
            },
            |studio, _, _, path| studio.handle(Msg::Captions(CaptionsMsg::ExportSrtTo(path))),
        );
    }

    /// Writes the captions to `path` as SubRip, and says how many and
    /// where - on a phone, once the phone has put the file where it shows
    /// it.
    fn export_srt(&mut self, studio: &mut Studio, path: &Path) {
        let Some(lane) = export_lane(studio) else {
            self.message = t("captions.noCaptionsToExport");
            return;
        };
        let cues = srt::title_cues(studio.timeline(), Some(&lane.track_id));
        if let Err(error) = std::fs::write(path, srt::write(&cues)) {
            log::warn!("captions: could not write {}: {error}", path.display());
            self.message = tf("captions.couldNotWriteSubtitles", &[&error]);
            return;
        }
        log::info!(
            "captions: wrote {} cue(s) to {}",
            cues.len(),
            path.display()
        );
        self.open = false;
        let count = cues.len();
        // Which lane was written goes without saying when it was the
        // selected title's, or the only lane with titles; otherwise the
        // notice says it was the busiest, and how to pick another.
        let busiest = lane.busiest && srt::title_lanes(studio.timeline()) > 1;
        let say = move |studio: &mut Studio, place: &str| {
            // Each key spelled out where it is used: scripts/locales.py
            // finds the strings the source asks for by reading it.
            let said = if busiest {
                tf("captions.exportedBusiestLane", &[&count, &place])
            } else {
                tf("captions.exportedCaptions", &[&count, &place])
            };
            studio.notify(&said, false);
        };
        let written = path.to_path_buf();
        let handed = crate::platform::publish_document(
            path.to_path_buf(),
            "application/x-subrip",
            move |result| {
                crate::host::on_ui(move |studio, _, _| match result {
                    Ok(place) => say(studio, &place),
                    Err(error) => {
                        log::warn!("captions: could not publish {}: {error}", written.display());
                        studio.notify(
                            &tf(
                                "captions.couldNotPublishSubtitles",
                                &[&written.display(), &error],
                            ),
                            true,
                        );
                    }
                });
            },
        );
        if !handed {
            say(studio, &path.display().to_string());
        }
    }

    /// The sheet opened afresh. `clip` is the clip it was opened on, if
    /// any: the switch starts on when that clip has sound, or when a clip's
    /// menu asked for its voice (`voice`), in which case a clip without
    /// sound falls to the first clip that has some.
    fn open_on(&mut self, studio: &Studio, clip: Option<String>, voice: bool) {
        let installed = installed(&studio.settings.transcribers);
        let model = installed.iter().position(|model| model.active).unwrap_or(0);
        let sources = sources(studio);
        let sounding = clip.filter(|id| sources.iter().any(|source| &source.id == id));
        let from_voice = voice || sounding.is_some();
        let clip = sounding.or_else(|| {
            from_voice
                .then(|| sources.first().map(|source| source.id.clone()))
                .flatten()
        });
        *self = CaptionsPane {
            open: true,
            from_voice,
            gpu: true,
            clip,
            chosen_with: studio.sole_selection(),
            model,
            placement: 0,
            size: 1,
            timings: std::mem::take(&mut self.timings),
            groq_state: std::mem::take(&mut self.groq_state),
            groq_batch: self.groq_batch.take(),
            ..CaptionsPane::default()
        };
    }

    /// The clip the panel transcribes, and the one its list shows - the
    /// same answer for both, so it never runs a clip it is not showing.
    /// The editor stays live under the panel: a clip with sound selected
    /// since the panel's clip was chosen is the one meant now, and is
    /// taken. Otherwise the chosen clip while it is still on the timeline
    /// with sound, and none - nothing to run - when it is not.
    fn subject_clip(&self, studio: &Studio, sources: &[Source]) -> Option<String> {
        follow_selection(
            studio.sole_selection(),
            self.chosen_with.as_deref(),
            self.clip.as_deref(),
            |id| sources.iter().any(|source| source.id == id),
        )
    }

    /// A caption's look, by the sheet's rows: where it sits and its size.
    fn look(&self) -> (f64, f64) {
        (
            CAPTION_OFFSETS[self.placement.min(2)],
            CAPTION_SIZES[self.size.min(2)],
        )
    }

    /// The script as titles, one after another from the playhead.
    fn run_script(&mut self, studio: &mut Studio) {
        let lines = script_captions(&self.text);
        if lines.is_empty() {
            self.message = t("captions.nothingToCaptionYet");
            return;
        }
        let look = self.look();
        let mut at = f64::from(studio.playhead);
        let base = studio.prefs.title_style.clone();
        let commands: Vec<Command> = lines
            .into_iter()
            .map(|(text, seconds)| {
                let command = caption_clip(text, at, seconds, look, base.as_ref(), false);
                at += seconds;
                command
            })
            .collect();
        let count = commands.len();
        self.open = false;
        studio.apply(Command::Batch { commands });
        studio.notify(&tf("captions.addedCaptions", &[&count]), false);
    }

    /// The sheet's clip through the transcriber on a worker, reporting into
    /// the sheet as it goes.
    pub(crate) fn cancel_groq(&mut self, transcriber:&concat_speech::Transcriber) {
        if let Some(batch)=self.groq_batch.as_mut(){batch.cancel();}
        if self.groq_running {
            self.groq_state.cancel_requested=true;
            transcriber.cancel();
        }
        if let Some(batch)=self.groq_batch.as_ref(){if let Err(error)=batch.save(){self.groq_state.error=Some(error);}}
    }

    pub(crate) fn reset_groq(&mut self, transcriber:&concat_speech::Transcriber) {
        self.cancel_groq(transcriber);
        self.groq_running=false;
        self.groq_state=GroqState::default();
        self.groq_batch=None;
    }

    fn groq_source_matches(&self,studio:&Studio,request:&concat_speech::groq::Request)->bool {
        let Some(clip)=studio.clip(&request.source_id) else{return false;};
        studio.session.as_ref().is_some_and(|s|Path::new(s.path())==request.project_dir.as_path())
            && studio.clip_has_sound(clip) && clip.speed_curve.is_none()
            && clip.source_start==request.source_start && clip.duration==request.duration
            && clip.speed==request.speed && clip.audio_stream==request.audio_stream
            && studio.project().media_by_id(&clip.media_id).is_some_and(|m|source_path(&request.project_dir,&m.path)==request.path)
            && self.groq_state.stamp.is_some() && media_stamp(&request.path)==self.groq_state.stamp
    }

    pub(crate) fn narration_status(&self,studio:&Studio)->serde_json::Value {
        let request=self.groq_state.request.as_ref();
        let valid=request.is_some_and(|r|self.groq_source_matches(studio,r));
        let ready=valid && self.groq_state.transcript.is_some() && !self.groq_running;
        let state=if self.caption_batch_busy() {
            if self.groq_state.cancel_requested{"cancelling"}else{"running"}
        } else if self.groq_state.error.is_some() || self.groq_batch.as_ref().is_some_and(|b|!b.failed.is_empty()) {"failed"} else if request.is_some()&&!valid {"stale"}
        else if ready {"ready"}else{"idle"};
        serde_json::json!({"state":state,"sourceClipId":request.map(|r|r.source_id.as_str()),
            "durationSeconds":request.map(|r|r.duration),"transcriptReady":ready,
            "wordTimingAvailable":ready&&self.groq_state.transcript.as_ref().is_some_and(|t|t["timing"]!="segment-timestamps"),
            "error":self.groq_state.error.as_deref(),
            "batch":self.groq_batch.as_ref().map(GroqBatch::status),
            "applyCaptions":self.groq_state.apply_captions,
            "model":if self.groq_state.imported {"imported-json"}else{concat_speech::groq::MODEL}})
    }

    pub(crate) fn narration_read(&self,studio:&Studio,source:&str,offset:usize,limit:usize,words:bool)->Result<serde_json::Value,String>{
        if self.groq_running{return Err("Narration job is still running".into());}
        let request=self.groq_state.request.as_ref().filter(|r|r.source_id==source)
            .ok_or("Prepare the requested narration with narration_transcribe first")?;
        if !self.groq_source_matches(studio,request){return Err("Narration changed; prepare it again".into());}
        let transcript=self.groq_state.transcript.as_ref().ok_or("Narration transcript is not ready")?;
        let mut page=concat_mcp::production::narration_page(transcript,offset,limit,words)?;
        page["wordTimingAvailable"]=serde_json::json!(transcript["timing"]!="segment-timestamps");
        page["sourceClipId"]=serde_json::json!(source);
        page["timelineStartMs"]=serde_json::json!((studio.clip(source).ok_or("Narration clip removed")?.start*1000.0).round() as u64);
        page["durationMs"]=serde_json::json!((request.duration*1000.0).round() as u64);
        Ok(page)
    }

    /// Manual, local export only. Do not overwrite an earlier export or
    /// transmit this document. The cached source must still match the editor.
    pub(crate) fn narration_export(&self,studio:&Studio,source:&str)->Result<serde_json::Value,String> {
        if self.groq_running{return Err("Narration job is still running".into());}
        let request=self.groq_state.request.as_ref().filter(|r|r.source_id==source)
            .ok_or("Prepare the requested narration first")?;
        if !self.groq_source_matches(studio,request){return Err("Narration changed; prepare it again".into());}
        let transcript=self.groq_state.transcript.as_ref().ok_or("Narration transcript is not ready")?;
        let cues=transcript["cues"].as_array().filter(|c|!c.is_empty()&&c.len()<=concat_mcp::production::MAX_NARRATION_OFFSET)
            .ok_or("Invalid narration cues")?;
        let session=studio.session.as_ref().ok_or("No project is open")?;
        let clip=studio.clip(source).ok_or("Narration clip removed")?;
        let name=session.settings().name;
        let filename=format!("{}.captions.json",file_stem(studio));
        let path=Path::new(session.path()).join(&filename);
        let document=serde_json::json!({
            "version":1,"projectName":name,"sourceClipId":source,
            "timelineStartMs":(clip.start*1000.0).round() as u64,
            "durationMs":(request.duration*1000.0).round() as u64,
            "timeBase":"source-clip-playback-ms","model":if self.groq_state.imported {"imported-json"}else{concat_speech::groq::MODEL},
            "timing":transcript["timing"],"cues":cues
        });
        let bytes=serde_json::to_vec_pretty(&document).map_err(|e|e.to_string())?;
        if bytes.len()>32*1024*1024 {return Err("Narration JSON exceeds 32 MiB".into());}
        use std::io::Write;
        let mut file=std::fs::OpenOptions::new().write(true).create_new(true).open(&path)
            .map_err(|e|format!("Cannot create {filename}: {e}. Existing exports are never overwritten."))?;
        if let Err(error)=file.write_all(&bytes).and_then(|_|file.sync_all()) {
            drop(file);
            let _=std::fs::remove_file(&path);
            return Err(format!("Caption JSON export failed: {error}"));
        }
        Ok(serde_json::json!({"exported":true,"filename":filename,"path":path,
            "cueCount":cues.len(),"bytes":bytes.len(),"uploaded":false}))
    }

    /// Explicit, local import into the narration analysis state. Imported
    /// data is never treated as a verified Groq cache for the GPU packer.
    pub(crate) fn narration_import(&mut self,studio:&Studio,source:&str,filename:Option<&str>)->Result<serde_json::Value,String>{
        if self.groq_running||self.running||studio.host.transcriber.is_busy(){
            return Err("Finish the active transcription first".into());
        }
        let path=Self::narration_import_file(studio,source,filename)?;
        self.narration_import_path(studio,source,&path)
    }

    fn narration_import_file(studio:&Studio,source:&str,filename:Option<&str>)->Result<PathBuf,String>{
        let session=studio.session.as_ref().ok_or("No project is open")?;
        let clip=studio.clip(source).filter(|c|studio.clip_has_sound(c)).ok_or("Choose a narration clip with audio")?;
        if clip.speed_curve.is_some()||!clip.duration.is_finite()||clip.duration<=0.0||clip.duration>14400.0{
            return Err("Unsupported narration playback duration or speed curve".into());
        }
        if filename.is_none() {
            if let Some(path)=Self::matching_json(studio,clip)? {
                return Ok(path);
            }
        }
        let default_name=format!("{}.captions.json",file_stem(studio));
        let filename=filename.unwrap_or(&default_name);
        if filename.len()>240||!filename.to_ascii_lowercase().ends_with(".json")
            || filename.chars().any(|c|c.is_control()||matches!(c,'/'|'\\'|':'|'*'|'?'|'"'|'<'|'>'|'|'))
            || filename.starts_with('.') {
            return Err("Choose a JSON filename in the open project folder".into());
        }
        Ok(Path::new(session.path()).join(filename))
    }

    pub(crate) fn narration_normalization_preview(&self,studio:&Studio,source:&str,filename:Option<&str>)->Result<serde_json::Value,String>{
        let path=Self::narration_import_file(studio,source,filename)?;
        Ok(concat_speech::groq::normalization_preview(Self::read_narration_import(studio,source,&path)))
    }

    // GUI file picker grants access to the selected file. MCP calls use
    // the stricter project-local filename wrapper above.
    fn narration_import_path(&mut self,studio:&Studio,source:&str,path:&Path)->Result<serde_json::Value,String>{
        if self.groq_running||self.running||studio.host.transcriber.is_busy(){
            return Err("Finish the active transcription first".into());
        }
        let transcript=Self::read_narration_import(studio,source,path)?;
        let session=studio.session.as_ref().ok_or("No project is open")?;
        let clip=studio.clip(source).filter(|c|studio.clip_has_sound(c)).ok_or("Choose a narration clip with audio")?;
        let dir=PathBuf::from(session.path());
        let filename=path.file_name().and_then(|n|n.to_str()).ok_or("Invalid JSON filename")?;
        let media=studio.project().media_by_id(&clip.media_id).ok_or("Narration media missing")?;
        let request=concat_speech::groq::Request{
            path:source_path(&dir,&media.path),project_dir:dir,source_id:clip.id.clone(),
            source_start:clip.source_start,duration:clip.duration,speed:clip.speed,
            audio_stream:clip.audio_stream,language:None,
        };
        let stamp=media_stamp(&request.path).ok_or("Narration source file is unavailable")?;
        let count=transcript["cues"].as_array().map_or(0,Vec::len);
        let normalization=transcript["normalization"].clone();
        let word_timing=transcript["timing"]!="segment-timestamps";
        self.groq_state=GroqState{request:Some(request),stamp:Some(stamp),transcript:Some(transcript),
            imported:true,..GroqState::default()};
        Ok(serde_json::json!({"imported":true,"filename":filename,"sourceClipId":source,
            "cueCount":count,"transcriptReady":true,"wordTimingAvailable":word_timing,"normalization":normalization,"apiCalled":false,"gpuCacheWritten":false}))
    }

    fn read_narration_import(studio:&Studio,source:&str,path:&Path)->Result<serde_json::Value,String>{
        studio.session.as_ref().ok_or("No project is open")?;
        let clip=studio.clip(source).filter(|c|studio.clip_has_sound(c)).ok_or("Choose a narration clip with audio")?;
        if clip.speed_curve.is_some()||!clip.duration.is_finite()||clip.duration<=0.0||clip.duration>14400.0{
            return Err("Unsupported narration playback duration or speed curve".into());
        }
        let filename=path.file_name().and_then(|n|n.to_str()).ok_or("Invalid JSON filename")?;
        if !filename.to_ascii_lowercase().ends_with(".json") {
            return Err("Choose a narration JSON file".into());
        }
        let meta=std::fs::symlink_metadata(path).map_err(|e|format!("Cannot read caption JSON: {e}"))?;
        const MAX:u64=32*1024*1024;
        if !meta.is_file()||meta.file_type().is_symlink()||meta.len()>MAX{
            return Err("Caption JSON must be a regular file up to 32 MiB".into());
        }
        use std::io::Read;
        let file=std::fs::File::open(&path).map_err(|e|e.to_string())?;
        let mut bytes=Vec::new();
        file.take(MAX+1).read_to_end(&mut bytes).map_err(|e|e.to_string())?;
        if bytes.len() as u64>MAX{return Err("Caption JSON exceeds 32 MiB".into());}
        let value:serde_json::Value=serde_json::from_slice(&bytes).map_err(|e|format!("Invalid caption JSON: {e}"))?;
        let media=studio.project().media_by_id(&clip.media_id).ok_or("Narration media missing")?;
        if value.get("builderAudioStamp").is_some(){
            let dir=PathBuf::from(studio.session.as_ref().ok_or("No project is open")?.path());
            let metadata=std::fs::metadata(source_path(&dir,&media.path)).map_err(|e|e.to_string())?;
            caption_batch::validate_builder_binding(&value,source,metadata.len(),
                metadata.modified().ok().and_then(|t|t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d|d.as_nanos()),
                clip.source_start,clip.duration,clip.speed)?;
        }
        concat_speech::groq::import_transcript_for_clip(&value,media.duration,
            clip.source_start,clip.duration,clip.speed)
    }

    /// Only project-local sidecars and the exact narration media sibling in
    /// the configured shared narration folder are automatically considered.
    fn matching_json(studio:&Studio,clip:&concat_project::model::Clip)->Result<Option<PathBuf>,String>{
        let session=studio.session.as_ref().ok_or("No project is open")?;
        let dir=PathBuf::from(session.path());
        let media=studio.project().media_by_id(&clip.media_id).ok_or("Narration media missing")?;
        let audio=source_path(&dir,&media.path);
        let mut candidates=vec![dir.join(format!("narration.{}.captions.json",clip.id)),
            dir.join(format!("{}.captions.json",file_stem(studio))),dir.join("narration.captions.json")];
        if let Some(stem)=Path::new(&audio).file_stem().and_then(|s|s.to_str()){
            candidates.push(dir.join(format!("{stem}.json")));
        }
        if let Ok(audio)=Path::new(&audio).canonicalize(){
            if let Some(desktop)=dirs::desktop_dir(){
                for library in ["Scene builder", "Alexa Media"] {
                    if let Ok(root)=desktop.join(library).join("Narration").canonicalize(){
                        if audio.parent()==Some(root.as_path()) {candidates.push(audio.with_extension("json"));}
                    }
                }
            }
        }
        for path in candidates {
            match std::fs::symlink_metadata(&path){
                Ok(meta)=>{
                    if !meta.is_file()||meta.file_type().is_symlink()||meta.len()>32*1024*1024{
                        return Err("Local narration JSON must be a regular file up to 32 MiB".into());
                    }
                    let bytes=std::fs::read(&path).map_err(|e|format!("Cannot read local narration JSON: {e}"))?;
                    let value:serde_json::Value=serde_json::from_slice(&bytes).map_err(|e|format!("Invalid local narration JSON: {e}"))?;
                    if value.get("sourceClipId").and_then(serde_json::Value::as_str).is_some_and(|bound|bound!=clip.id){continue;}
                    return Ok(Some(path));
                },
                Err(e) if e.kind()==std::io::ErrorKind::NotFound=>{},
                Err(e)=>return Err(format!("Cannot inspect local narration JSON: {e}")),
            }
        }
        Ok(None)
    }

    pub(crate) fn apply_imported_captions(&mut self,studio:&mut Studio,source:&str,preset:Option<&str>)->Result<serde_json::Value,String>{
        if studio.compound_view_bounds().is_some() || studio.clip(source).is_some_and(|c|concat_project::drag_edit::visible_compound_group(c).is_some()) {
            return Err("Expand the compound and return to the main timeline before creating captions".into());
        }
        let request=self.groq_state.request.as_ref().filter(|r|r.source_id==source).ok_or("Import matching narration first")?;
        if !self.groq_source_matches(studio,request){return Err("Narration changed after import".into());}
        let transcript=self.groq_state.transcript.as_ref().ok_or("Narration transcript is not ready")?;
        let start=(studio.clip(source).ok_or("Narration clip missing")?.start*1000.0).round() as u64;
        let preset=preset.or_else(||studio.project().extra.get("captionPreset")
            .and_then(|p|p.get("presetId")).and_then(|p|p.as_str()));
        let artifact=concat_speech::groq::local_caption_artifact(transcript,source,start,preset)?;
        studio.apply_result(Command::ImportGpuCaptions{artifact})?;
        self.groq_state.apply_captions=true;
        Ok(serde_json::json!({"captionsApplied":true,"apiCalled":false,"sourceClipId":source}))
    }

    fn finish_groq(&mut self,studio:&mut Studio,request:concat_speech::groq::Request,
        result:Result<serde_json::Value,String>){
        self.groq_running = false;
        if self.groq_state.cancel_requested {
            self.groq_state.error=Some("Groq transcription cancelled".into());
            self.groq_state.transcript=None;
            return;
        }
        match result {
            Ok(transcript) => {
                if !self.groq_source_matches(studio,&request) {
                    let error="Narration changed; generate captions again".to_owned();
                    self.groq_state.error=Some(error.clone());
                    studio.notify(&error,true);return;
                }
                self.groq_state.transcript=Some(transcript.clone());
                if !self.groq_state.apply_captions {
                    studio.notify("Narration transcript ready",false);
                    return;
                }
                let Some(clip)=studio.clip(&request.source_id) else {return;};
                if studio.compound_view_bounds().is_some() || concat_project::drag_edit::visible_compound_group(clip).is_some() {
                    let error="Transcript cached; expand the compound and return to the main timeline before creating captions.".to_owned();
                    self.groq_state.error=Some(error.clone());studio.notify(&error,true);return;
                }
                let start=(clip.start*1000.0).round() as u64;
                let preset=studio.project().extra.get("captionPreset")
                    .and_then(|p|p.get("presetId")).and_then(|p|p.as_str())
                    .unwrap_or("cuda-caption.classic-subtitle");
                let artifact=match concat_speech::groq::local_caption_artifact(&transcript,&request.source_id,start,Some(preset)) {
                    Ok(artifact)=>artifact,
                    Err(error)=>{self.groq_state.error=Some(error.clone());studio.notify(&error,true);return;}
                };
                // Import removes a consumed GPU task. Preserve an explicitly
                // configured task so the ZIP packer can inject the new cache.
                let mut commands=vec![Command::ImportGpuCaptions{artifact}];
                if let Some(mut pending)=studio.project().extra.get("gpuCaptionRequest").cloned() {
                    if pending["sourceClipId"].as_str()==Some(request.source_id.as_str()) {
                        if let Some(fields)=pending.as_object_mut(){fields.remove("transcript");}
                    }
                    commands.push(Command::SetGpuCaptionRequest{request:Some(pending)});
                }
                match studio.apply_result(Command::Batch{commands}) {
                    Ok(_)=>studio.notify("Groq captions generated and cached",false),
                    Err(error)=>{self.groq_state.error=Some(error.clone());studio.notify(&error,true);}
                }
            }
            Err(error) => {
                self.groq_state.error=Some(error.clone());
                studio.notify(&error,!error.contains("cancelled"));
            }
        }
    }

    pub(crate) fn restore_section_captions(&mut self,dir:&Path,project:&concat_project::Project){
        match GroqBatch::load(dir,project){Ok(batch)=>self.groq_batch=batch,Err(error)=>self.groq_state.error=Some(error)}
    }
    pub(crate) fn caption_batch_busy(&self)->bool{self.groq_running||self.groq_batch.as_ref().is_some_and(|b|b.current.is_some()||!b.pending.is_empty())}
    pub(crate) fn section_progress(&self)->String{self.groq_batch.as_ref().map(GroqBatch::progress).unwrap_or_default()}
    pub(crate) fn section_retry_available(&self)->bool{self.groq_batch.as_ref().is_some_and(|b|!b.failed.is_empty())}
    pub(crate) fn start_section_captions(&mut self,studio:&mut Studio,retry:bool)->Result<(),String>{
        if self.caption_batch_busy() || self.running || studio.host.transcriber.is_busy(){return Err("Finish or cancel the active transcription first".into());}
        let dir=PathBuf::from(studio.session.as_ref().ok_or("Open a project first")?.path());
        self.groq_batch=Some(GroqBatch::plan(&dir,studio.project(),retry)?);
        self.advance_groq_batch(studio);Ok(())
    }
    fn save_groq_batch(&mut self,studio:&mut Studio)->bool{
        if let Some(batch)=self.groq_batch.as_ref(){if let Err(error)=batch.save(){
            self.groq_state.error=Some(error.clone());
            if let Some(batch)=self.groq_batch.as_mut(){batch.cancel();if let Some(id)=batch.current.take(){batch.failed.insert(id,error.clone());}}
            studio.notify(&format!("Cannot save caption progress: {error}"),true);return false;
        }}true
    }

    fn advance_groq_batch(&mut self,studio:&mut Studio){
        loop {
            let Some(batch)=self.groq_batch.as_mut() else {return;};
            if !studio.session.as_ref().is_some_and(|session|batch.project_matches(Path::new(session.path()))) ||
                (!batch.timeline.is_empty() && batch.timeline!=studio.project().active().id){
                batch.cancel();studio.notify("Caption batch stopped because the project changed",true);return;
            }
            let Some(source)=batch.next() else {
                let retry=if batch.sections {" Use Retry Failed Sections to retry unsuccessful sections."}else{" Repeat Generate on the same selection to retry failed clips only."};
                studio.notify(&format!("Captions: {} completed, {} failed.{}",batch.completed.len(),batch.failed.len(),if batch.failed.is_empty(){""}else{retry}),!batch.failed.is_empty());
                return;
            };
            if !self.save_groq_batch(studio){return;}
            match self.start_groq(studio,Some(source.clone()),true){
                Ok(()) if self.groq_running=>return,
                Ok(())=>{if let Some(batch)=self.groq_batch.as_mut(){batch.finish(source,Ok(()));}},
                Err(error)=>{if let Some(batch)=self.groq_batch.as_mut(){batch.finish(source,Err(error));}},
            }
            if !self.save_groq_batch(studio){return;}
            let token=self.groq_batch.as_ref().map(|b|b.run_token.clone()).unwrap_or_default();
            on_ui_in_project(crate::host::project_epoch(),move |studio,_,_|studio.handle(Msg::Captions(CaptionsMsg::GroqAdvance(token))));
            return;
        }
    }

    pub(crate) fn start_groq(&mut self, studio: &mut Studio, explicit: Option<String>, apply_captions:bool) -> Result<(),String> {
        if self.groq_running || self.running || studio.host.transcriber.is_busy() ||
            self.groq_batch.as_ref().is_some_and(|batch|(!batch.pending.is_empty()||batch.current.is_some())&&explicit.as_deref()!=batch.current.as_deref()) {
            return Err("Another transcription is running".into());
        }
        let session=studio.session.as_ref().ok_or("Open a project first")?;
        let dir=PathBuf::from(session.path());
        let selected=explicit.as_ref().map(|id|studio.clip(id).filter(|c|studio.clip_has_sound(c)));
        let clip=match selected {
            Some(Some(clip))=>clip,
            Some(None)=>return Err("The requested narration clip does not contain audio".into()),
            None=>{
                let selection=studio.sole_selection().and_then(|id|studio.clip(&id)).filter(|c|studio.clip_has_sound(c));
                let mut narration=studio.timeline().clips.iter().filter(|c|c.kind==ClipKind::Audio);
                selection.or_else(||{let first=narration.next()?;if narration.next().is_none(){Some(first)}else{None}})
                    .ok_or("Select one narration audio clip before generating captions")?
            }
        };
        if apply_captions && (studio.compound_view_bounds().is_some() || concat_project::drag_edit::visible_compound_group(clip).is_some()) {
            return Err("Expand the compound and return to the main timeline before creating captions".into());
        }
        if clip.speed_curve.is_some(){return Err("Variable-speed narration is unsupported for timed captions".into());}
        let selected_source=clip.id.clone();
        if self.groq_state.imported && self.groq_state.transcript.is_some() &&
            self.groq_state.request.as_ref().is_some_and(|r|r.source_id==selected_source&&self.groq_source_matches(studio,r)){
            if apply_captions {self.apply_imported_captions(studio,&selected_source,None)?;}
            studio.notify("Imported narration reused — no Groq upload",false);
            return Ok(());
        }
        if let Some(local)=Self::matching_json(studio,clip)? {
            let source=clip.id.clone();
            self.narration_import_path(studio,&source,&local)?;
            if apply_captions {self.apply_imported_captions(studio,&source,None)?;}
            studio.notify("Existing narration JSON reused — no Groq upload",false);
            return Ok(());
        }
        let media=studio.project().media_by_id(&clip.media_id).ok_or("Narration media is missing")?;
        let request=concat_speech::groq::Request{
            path:source_path(&dir,&media.path),project_dir:dir,source_id:clip.id.clone(),
            source_start:clip.source_start,duration:clip.duration,speed:clip.speed,audio_stream:clip.audio_stream,
            language:if studio.prefs.groq_auto_language{None}else{Some("en".into())},
        };
        let stamp=media_stamp(&request.path).ok_or("Narration source file is unavailable")?;
        self.groq_state=GroqState{request:Some(request.clone()),stamp:Some(stamp),apply_captions,..GroqState::default()};
        let worker_request=request.clone();
        let transcriber=Arc::clone(&studio.host.transcriber);
        self.groq_running=true;
        self.open=false;
        studio.notify("Preparing narration transcript with Groq…",false);
        spawn_in_project(
            move||transcriber.groq_transcribe(&worker_request, |_| {}),
            move|studio,_,_,result|studio.handle(Msg::Captions(CaptionsMsg::GroqFinished{request,result})),
        );
        Ok(())
    }

    fn run_sound(&mut self, studio: &mut Studio) {
        // The clip the panel shows, and no other: see `subject_clip`.
        let Some(clip) = self
            .subject_clip(studio, &sources(studio))
            .and_then(|id| studio.clip(&id))
            .cloned()
        else {
            self.message = t("captions.clipNoLongerTimeline");
            return;
        };
        if clip.speed_curve.is_some() {
            self.message = "Variable-speed narration is unsupported for timed captions".into();
            return;
        }
        let Some(media) = studio.project().media_by_id(&clip.media_id).cloned() else {
            self.message = t("captions.clipHasNoFile");
            return;
        };
        let Some((model, megabytes)) = installed(&studio.settings.transcribers)
            .get(self.model)
            .map(|model| (model.id.clone(), model.megabytes))
        else {
            self.message = t("captions.downloadTranscriberModelFirst");
            return;
        };
        let request = concat_speech::transcribe::TranscribeRequest {
            path: media.path.clone(),
            audio_stream: clip.audio_stream,
            source_start: clip.source_start,
            window: clip.duration * clip.speed,
            model_id: model.clone(),
            word_level: self.karaoke,
        };
        let dirs = studio.host.dirs.clone();
        let transcriber = Arc::clone(&studio.host.transcriber);
        // The run as the bar lays it out: the sound read in at a few
        // hundred times its length, the model loaded unless it still is,
        // and whisper a window at a time - at the pace the last run on
        // this model measured, or the estimate by its size.
        let windows = (request.window / 30.0).ceil().max(1.0) as f32;
        let learned = self.timings.get(&model);
        let loaded = studio.host.transcriber.loaded_model().as_deref() == Some(model.as_str());
        let load = if loaded {
            0.0
        } else {
            learned.load.unwrap_or(0.5 + megabytes / 400.0)
        };
        let per_window = learned
            .per_unit
            .unwrap_or(0.3 + megabytes * WINDOW_SECONDS_PER_MB);
        self.pace = Pace::new(vec![
            (Stage::Reading, 0.2 + request.window as f32 / 400.0),
            (Stage::Loading, load),
            (Stage::Working, windows * per_window),
        ]);
        self.subject = Some(Subject {
            timeline_id: studio.project().active_timeline_id.clone(),
            clip: clip.clone(),
            media_path: media.path.clone(),
            start: clip.start,
            speed: clip.speed,
            look: self.look(),
            model,
            windows,
            karaoke: self.karaoke,
        });
        self.running = true;
        self.message.clear();
        let epoch = crate::host::project_epoch();
        spawn_in_project(
            move || {
                transcriber.transcribe(&dirs, &request, move |stage| {
                    on_ui_in_project(epoch, move |studio, _, _| {
                        studio.handle(Msg::Captions(CaptionsMsg::Progress(stage)));
                    });
                })
            },
            |studio, _, _, result| studio.handle(Msg::Captions(CaptionsMsg::Finished(result))),
        );
    }

    /// The sheet as Slint shows it.
    pub fn data(&self, studio: &Studio) -> CaptionsSheetData {
        let sources = if self.open {
            sources(studio)
        } else {
            Vec::new()
        };
        let source = self
            .subject_clip(studio, &sources)
            .and_then(|id| sources.iter().position(|source| source.id == id))
            .map_or(-1, |index| index as i32);
        let labels: Vec<slint::SharedString> = sources
            .into_iter()
            .map(|source| source.label.into())
            .collect();
        CaptionsSheetData {
            open: self.open,
            from_voice: self.from_voice,
            sources: std::rc::Rc::new(slint::VecModel::from(labels)).into(),
            source,
            text: self.text.as_str().into(),
            model: self.model as i32,
            placement: self.placement as i32,
            size: self.size as i32,
            karaoke: self.karaoke,
            gpu: self.gpu,
            render_after: self.render_after,
            preset: self.preset as i32,
            running: self.running,
            progress: self.pace.floor,
            ceiling: self.pace.ceiling,
            step: self.pace.step,
            left: self.pace.left,
            stage: match self.pace.stage() {
                Some(Stage::Loading) => t("captions.loadingTheModel"),
                Some(Stage::Working) => t("captions.transcribing"),
                _ => t("captions.readingTheSound"),
            }
            .into(),
            ready: self.gpu || !installed(&studio.settings.transcribers).is_empty(),
            message: self.message.as_str().into(),
        }
    }
}

/// Word-mode clips must come from Whisper's actual token-timestamp
/// segmentation. This intentionally rejects segment-wide length estimates.
fn karaoke_words_aligned(segments: &[Segment], start: f64, speed: f64) -> bool {
    if segments.is_empty() || !start.is_finite() || !speed.is_finite() || speed <= 0.0 {
        return false;
    }
    let mut previous_end = i64::MIN;
    segments.iter().all(|part| {
        if part.text.split_whitespace().count() != 1
            || !part.start.is_finite() || !part.end.is_finite()
            || part.end <= part.start {
            return false;
        }
        // The GPU output is 30fps: reject unrepresentable or overlapping
        // word highlights instead of inventing word timing.
        let first = ((start + part.start / speed) * 30.0).round();
        let last = ((start + part.end / speed) * 30.0).round();
        if !first.is_finite() || !last.is_finite()
            || first < 0.0 || last <= first || first < previous_end as f64 {
            return false;
        }
        previous_end = last as i64;
        true
    })
}

/// Imported cues keep the file's timing, including captions shorter than
/// generated speech segments. The title command applies the engine's minimum
/// clip duration where needed.
fn srt_commands(cues: Vec<srt::Cue>, look: (f64, f64), base: Option<&TextStyle>) -> Vec<Command> {
    cues.into_iter()
        .filter(|cue| !cue.text.trim().is_empty())
        .map(|cue| {
            caption_clip(
                cue.text.trim().to_owned(),
                cue.start,
                cue.end - cue.start,
                look,
                base,
                false,
            )
        })
        .collect()
}

/// The lane an SRT export writes out.
struct ExportLane {
    track_id: String,
    /// Chosen as the lane with the most titles, not by a selected title.
    busiest: bool,
}

/// The lane whose titles are written out as captions: the selected
/// title's; or with no title selected, the lane with the most titles -
/// captions come many to a lane, a title card one or two, and nothing
/// else in the document tells them apart (see `srt::busiest_title_lane`).
/// None when the timeline has no title.
fn export_lane(studio: &Studio) -> Option<ExportLane> {
    let selected = studio
        .sole_selection()
        .and_then(|id| studio.clip(&id))
        .filter(|clip| clip.kind == ClipKind::Text)
        .map(|clip| clip.track_id.clone());
    match selected {
        Some(track_id) => Some(ExportLane {
            track_id,
            busiest: false,
        }),
        None => srt::busiest_title_lane(studio.timeline()).map(|track_id| ExportLane {
            track_id,
            busiest: true,
        }),
    }
}

/// The name an export is offered under: the project's, as one file name,
/// or "captions" with no project or no usable name.
fn file_stem(studio: &Studio) -> String {
    let name = studio
        .session
        .as_ref()
        .map(|session| session.settings().name)
        .unwrap_or_default();
    let stem: String = name
        .trim()
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    let stem = stem.trim_matches(|c: char| c == '.' || c.is_whitespace());
    if stem.is_empty() {
        "captions".to_owned()
    } else {
        stem.to_owned()
    }
}

/// `name` in `dir`, or `name (2)`, `name (3)`... until nothing there is
/// written over.
fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let (stem, ext) = match name.rfind('.') {
        Some(dot) if dot > 0 => (&name[..dot], &name[dot..]),
        _ => (name, ""),
    };
    (2..)
        .map(|n| dir.join(format!("{stem} ({n}){ext}")))
        .find(|path| !path.exists())
        .unwrap_or(first)
}

/// [`CaptionsPane::subject_clip`] with the studio taken out: `selected`
/// the sole selection, `chosen_with` the selection when `clip` was chosen,
/// and `sounds` whether a clip is on the timeline with sound.
fn follow_selection(
    selected: Option<String>,
    chosen_with: Option<&str>,
    clip: Option<&str>,
    sounds: impl Fn(&str) -> bool,
) -> Option<String> {
    if let Some(selected) = selected.filter(|id| sounds(id))
        && Some(selected.as_str()) != chosen_with
    {
        return Some(selected);
    }
    clip.filter(|id| sounds(id)).map(str::to_owned)
}

/// A clip on the timeline whose voice can be captioned, as the sheet's
/// list shows it.
struct Source {
    id: String,
    label: String,
}

/// The clips on the current timeline that have sound, in the order they
/// play: an audio clip, or a video whose file has an audio stream.
fn sources(studio: &Studio) -> Vec<Source> {
    let project = studio.project();
    let mut clips: Vec<_> = studio
        .timeline()
        .clips
        .iter()
        .filter(|clip| studio.clip_has_sound(clip) && concat_project::drag_edit::visible_compound_group(clip).is_none())
        .map(|clip| {
            let name = project
                .media_by_id(&clip.media_id)
                .map_or(clip.name.as_str(), |media| media.name.as_str());
            (clip.start, clip.id.clone(), name.to_owned())
        })
        .collect();
    clips.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    clips
        .into_iter()
        .map(|(start, id, name)| Source {
            id,
            label: source_label(&name, start),
        })
        .collect()
}

/// A clip as the list names it: its file and where it starts on the
/// timeline, so two clips of one file are told apart.
fn source_path(dir: &Path, value: &str) -> String {
    let path=Path::new(value);
    if path.is_absolute() { value.to_owned() } else { dir.join(path).to_string_lossy().into_owned() }
}

fn source_label(name: &str, start: f64) -> String {
    let seconds = start.max(0.0).floor() as u64;
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{name} · {hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{name} · {minutes}:{seconds:02}")
    }
}

/// One caption as a title clip: its words, when and for how long, and
/// its look.
fn caption_clip(
    text: String,
    start: f64,
    duration: f64,
    look: (f64, f64),
    base: Option<&TextStyle>,
    karaoke: bool,
) -> Command {
    let (offset_y, font_size) = look;
    // The kept look where there is one - family, weight, colours, stroke,
    // shadow, background - at the caption's own size and place; the
    // bundled face otherwise.
    let style = match base.filter(|_| !cfg!(windows)) {
        Some(base) => TextStyle {
            content: text,
            karaoke,
            font_size,
            max_width: 0.0,
            max_height: 0.0,
            ..base.clone()
        },
        None => TextStyle {
            content: text,
            karaoke,
            font_family: "Hanken Grotesk".to_owned(),
            font_size,
            font_weight: 600.0,
            ..TextStyle::default()
        },
    };
    Command::AddTextClip {
        track_id: None,
        above: true,
        start,
        style: Some(style),
        duration: Some(duration),
        offset_y: Some(offset_y),
    }
}

/// Longest a caption line gets before it is wrapped: about what two lines
/// of broadcast subtitle hold, and what a reader takes in at a glance.
const CAPTION_CHARS: usize = 42;

/// A script as caption lines, each with how long it stays up: a line's
/// reading time at [`CHARS_PER_SECOND`], held to one second at least so
/// a short word is not a flicker, and seven at most so a long line does
/// not hang. A line break in the script is a break the author asked for;
/// within a paragraph a sentence is a caption, and a long sentence wraps
/// at its words.
fn script_captions(text: &str) -> Vec<(String, f64)> {
    text.lines()
        .flat_map(sentences)
        .flat_map(|sentence| wrap_caption(&sentence))
        .map(|line| {
            let seconds =
                (line.chars().count() as f64 / f64::from(CHARS_PER_SECOND)).clamp(1.0, 7.0);
            (line, seconds)
        })
        .collect()
}

/// A paragraph's sentences. A full stop, question or exclamation mark ends
/// one when it is followed by space or by the end - so "3.5" and "e.g." hold
/// together - and the CJK marks end one on their own.
fn sentences(paragraph: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut chars = paragraph.chars().peekable();
    while let Some(ch) = chars.next() {
        current.push(ch);
        let ends = match ch {
            '。' | '！' | '？' => true,
            '.' | '!' | '?' => chars.peek().is_none_or(|next| next.is_whitespace()),
            _ => false,
        };
        if ends {
            let sentence = current.trim();
            if !sentence.is_empty() {
                out.push(sentence.to_owned());
            }
            current.clear();
        }
    }
    let rest = current.trim();
    if !rest.is_empty() {
        out.push(rest.to_owned());
    }
    out
}

/// A sentence in lines of at most [`CAPTION_CHARS`], broken between words;
/// a word longer than a line, or a run of CJK with no spaces, is broken
/// where it must be.
fn wrap_caption(sentence: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    let mut line_chars = 0;
    for word in sentence.split_whitespace() {
        let word_chars = word.chars().count();
        if line_chars > 0 && line_chars + 1 + word_chars > CAPTION_CHARS {
            lines.push(std::mem::take(&mut line));
            line_chars = 0;
        }
        if word_chars > CAPTION_CHARS {
            let mut piece = String::new();
            for ch in word.chars() {
                piece.push(ch);
                if piece.chars().count() == CAPTION_CHARS {
                    lines.push(std::mem::take(&mut piece));
                }
            }
            line = piece;
            line_chars = line.chars().count();
            continue;
        }
        if line_chars > 0 {
            line.push(' ');
            line_chars += 1;
        }
        line.push_str(word);
        line_chars += word_chars;
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::{karaoke_words_aligned, script_captions, source_label};
    use concat_speech::transcribe::Segment;
    #[test]
    fn karaoke_requires_real_one_word_asr_intervals() {
        let good = vec![
            Segment { start: 0.1, end: 0.3, text: "Hello".into() },
            Segment { start: 0.3, end: 0.6, text: "world".into() },
        ];
        assert!(karaoke_words_aligned(&good, 0.0, 1.0));
        assert!(!karaoke_words_aligned(&[
            Segment { start: 0.1, end: 0.6, text: "Hello world".into() }
        ], 0.0, 1.0));
        assert!(!karaoke_words_aligned(&[
            Segment { start: 0.3, end: 0.2, text: "Hello".into() }
        ], 0.0, 1.0));
        assert!(karaoke_words_aligned(&good, 2.0, 0.5));
        assert!(!karaoke_words_aligned(&good, 2.0, 0.0));
        assert!(!karaoke_words_aligned(&[], 0.0, 1.0));
        assert!(!karaoke_words_aligned(&[
            Segment { start: 0.10, end: 0.11, text: "too-short".into() },
        ], 0.0, 1.0));
        assert!(!karaoke_words_aligned(&[
            Segment { start: 0.1, end: 0.2, text: "overlap".into() },
            Segment { start: 0.19, end: 0.3, text: "next".into() },
        ], 0.0, 1.0));
    }



    #[test]
    fn imported_srt_preserves_short_cues_and_multiline_text() {
        let cues = concat_project::srt::parse(
            "1\n00:00:01,000 --> 00:00:01,100\nOlá\nAção\n\n2\n00:00:02,000 --> 00:00:03,000\nFim\n",
        ).unwrap();
        let commands = super::srt_commands(cues.clone(), (0.35, 0.04), None);
        let mut editor = concat_project::Editor::new();
        editor
            .apply(concat_project::Command::Batch { commands })
            .unwrap();
        let exported = concat_project::srt::write(&concat_project::srt::title_cues(
            editor.project().active(),
            None,
        ));
        assert_eq!(concat_project::srt::parse(&exported).unwrap(), cues);
        assert!(editor.undo());
        assert!(editor.project().active().clips.is_empty());
        assert!(editor.redo());
        assert_eq!(
            concat_project::srt::title_cues(editor.project().active(), None).len(),
            2
        );
    }

    /// The panel floats over a live editor: a clip with sound selected
    /// since the panel's clip was chosen is the one it shows and runs; a
    /// pick from its list holds until the selection moves again; and a
    /// chosen clip gone from the timeline is not run unseen.
    #[test]
    fn the_captioned_clip_follows_a_new_selection_of_a_clip_with_sound() {
        let sounds = |id: &str| ["a", "b", "c"].contains(&id);
        let follow = |selected: Option<&str>, chosen_with: Option<&str>, clip: Option<&str>| {
            super::follow_selection(selected.map(str::to_owned), chosen_with, clip, sounds)
        };
        // Opened on A, A still selected: A.
        assert_eq!(
            follow(Some("a"), Some("a"), Some("a")).as_deref(),
            Some("a")
        );
        // B selected on the timeline since: B.
        assert_eq!(
            follow(Some("b"), Some("a"), Some("a")).as_deref(),
            Some("b")
        );
        // C picked from the list with B selected: C, until the selection moves.
        assert_eq!(
            follow(Some("b"), Some("b"), Some("c")).as_deref(),
            Some("c")
        );
        // A title selected - no sound - leaves the choice alone.
        assert_eq!(
            follow(Some("t"), Some("b"), Some("c")).as_deref(),
            Some("c")
        );
        // The chosen clip deleted: nothing to run, rather than a clip unseen.
        assert_eq!(follow(None, None, Some("gone")), None);
    }

    #[test]
    fn imported_srt_ignores_empty_captions() {
        let cues = vec![concat_project::srt::Cue {
            start: 0.0,
            end: 1.0,
            text: "  ".into(),
        }];
        assert!(super::srt_commands(cues, (0.35, 0.04), None).is_empty());
    }

    /// A clip in the voice list is its file and where it starts, in
    /// minutes and seconds, with hours once there are any.
    #[test]
    fn a_voice_is_named_by_its_file_and_where_it_starts() {
        assert_eq!(source_label("Interview.mp4", 0.0), "Interview.mp4 · 0:00");
        assert_eq!(source_label("Interview.mp4", 72.9), "Interview.mp4 · 1:12");
        assert_eq!(source_label("Talk.wav", 3_725.0), "Talk.wav · 1:02:05");
        assert_eq!(source_label("Talk.wav", -1.0), "Talk.wav · 0:00");
    }

    /// A script becomes one caption per sentence, a hand line break is
    /// kept, a long sentence wraps at its words, and each line is held for
    /// its reading time within one to seven seconds.
    #[test]
    fn a_script_is_cut_into_readable_lines() {
        let lines = script_captions(
            "Hello there. This is version 3.5, mind!\n\nA sentence that runs on for far \
             longer than a caption line has any business running on for. Ok?",
        );
        let text: Vec<&str> = lines.iter().map(|(line, _)| line.as_str()).collect();
        assert_eq!(
            text,
            [
                "Hello there.",
                "This is version 3.5, mind!",
                "A sentence that runs on for far longer",
                "than a caption line has any business",
                "running on for.",
                "Ok?",
            ]
        );
        assert!(
            lines
                .iter()
                .all(|(_, seconds)| (1.0..=7.0).contains(seconds))
        );
        assert_eq!(lines[0].1, 1.0);
        assert!(lines[2].1 > lines[0].1);
        assert!(script_captions("  \n ").is_empty());
        assert_eq!(script_captions("你好。再见！").len(), 2);
    }
}


