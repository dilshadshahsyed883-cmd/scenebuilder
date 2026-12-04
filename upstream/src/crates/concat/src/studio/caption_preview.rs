// SPDX-License-Identifier: AGPL-3.0-or-later
//! A caption look auditioned on the monitor, outside document, echo and undo state.
use super::Studio;
use crate::ui::{App, CaptionPresetPreview, CaptionPreviewCard};
use concat_core::frame::Frame;
use concat_export::ExportClip;
use concat_project::caption_preview::{card_sample, stage_actual, stage_sample, NO_CAPTION_PRESET};
use concat_project::model::{Clip, ClipKind, CustomFont, Project, TextStyle, Track};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

#[derive(Default)]
struct CaptionIndex {
    revision: u64,
    timeline: String,
    project: String,
    selection: String,
    clips: Vec<Arc<Clip>>,
    latest_ends: Vec<f64>,
}
impl CaptionIndex {
    fn active(&self, at: f64) -> Option<Arc<Clip>> {
        let mut end = self.clips.partition_point(|c| c.start <= at);
        while end > 0 {
            end -= 1;
            if self.latest_ends[end] <= at {
                break;
            }
            let clip = &self.clips[end];
            if at < clip.start + clip.duration {
                return Some(Arc::clone(clip));
            }
        }
        None
    }
}
#[derive(Default)]
struct RegroupPreview {
    key:String,
    clips:Vec<Arc<Clip>>,
    error:Option<String>,
    active:bool,
}
#[derive(Default)]
struct RenderedPreview {
    key: String,
    suppressed: HashSet<String>,
    source_window: Option<(usize, f64, f64)>,
    hidden_tiles: Vec<ExportClip>,
    tiles: Vec<(ExportClip, Arc<Frame>)>,
    message: String,
    sample: bool,
}

/// The pending look and small caches. No saved project objects live here.
#[derive(Default)]
pub(crate) struct CaptionPreview {
    pub(crate) preset: Option<String>,
    pub(crate) style_override: Option<TextStyle>,
    pub(crate) group_override: Option<(usize, usize)>,
    browsing: bool,
    demo_timer: slint::Timer,
    demo_playing: bool,
    demo_override: bool,
    demo_time: f64,
    demo_anchor: f64,
    card_model: RefCell<Option<(String, ModelRc<CaptionPreviewCard>)>>,
    index: RefCell<CaptionIndex>,
    rendered: RefCell<RenderedPreview>,
    regrouped: RefCell<RegroupPreview>,
    cards: RefCell<HashMap<String, slint::Image>>,
}
impl CaptionPreview {
    /// Drop staged styling without changing a document or its history.
    pub(crate) fn clear(&mut self) {
        self.preset = None;
        self.style_override = None;
        self.group_override = None;
        self.demo_timer.stop();
        self.demo_playing = false;
        self.demo_override = false;
        self.demo_time = 0.0;
        *self.rendered.get_mut() = RenderedPreview::default();
        *self.regrouped.get_mut() = RegroupPreview::default();
    }
}

fn one_caption(project: &Project, mut clip: Clip, font: Option<&std::path::Path>) -> Project {
    // Audition retained text even while the saved caption is hidden.
    clip.extra.remove("captionPresetHidden");
    let mut staged = Project::with_video(project.active().video);
    staged.fonts = project.fonts.clone();
    if let Some(path) = font {
        if let Some(style) = clip.text.as_ref() {
            staged.fonts.push(CustomFont {
                family: style.font_family.trim_matches('"').to_owned(),
                path: path.to_string_lossy().into_owned(),
            });
        }
    }
    let timeline = staged.active_mut();
    timeline.tracks = project.active().tracks.clone();
    if !timeline.tracks.iter().any(|t| t.id == clip.track_id) {
        timeline.tracks.push(Track {
            id: clip.track_id.clone(),
            visible: true,
            muted: false,
            extra: Default::default(),
        });
    }
    timeline.clips = vec![Arc::new(clip)];
    staged
}

impl Studio {
    pub(crate) fn applied_caption_id(&self) -> Option<&str> {
        if self.project().extra.get("captionPresetDisabled").and_then(serde_json::Value::as_bool) == Some(true) {
            return Some(NO_CAPTION_PRESET);
        }
        self.project().extra.get("captionPreset")?
            .get("presetId")?.as_str()
    }

    pub(crate) fn caption_group_range(&self) -> Option<(usize, usize)> {
        self.caption_preview.group_override.or_else(|| {
            if let Some(custom)=self.caption_preview.preset.as_deref().and_then(|id|self.text_presets.iter().find(|p|p.id==id)).and_then(|p|p.custom.as_ref()) {
                return concat_project::gpu_captions::group_range(custom.word_group.as_ref()).ok().flatten();
            }
            concat_project::gpu_captions::group_range(self.project().extra.get("captionPreset").and_then(|v| v.get("wordGroup"))).ok().flatten()
        })
    }

    /// Staged changes beat saved changes; otherwise the original library look.
    pub(crate) fn caption_effective_style(&self, id: &str) -> Option<TextStyle> {
        if self.caption_preview.preset.as_deref() == Some(id) {
            if let Some(staged) = self.caption_preview.style_override.as_ref() {
                return Some(staged.clone());
            }
        }
        self.project().extra.get("captionPreset")
            .filter(|v| v.get("presetId").and_then(|x| x.as_str()) == Some(id))
            .and_then(|v| v.get("style"))
            .and_then(|v| serde_json::from_value::<TextStyle>(v.clone()).ok())
            .or_else(|| self.text_presets.iter()
                .find(|p| p.id == id).map(|p| p.style.clone()))
    }

    /// The inspector controls only modify the audition until Apply.
    fn edit_caption_preview_style(&mut self, change: impl FnOnce(&mut TextStyle)) {
        let Some(id) = self.caption_preview.preset.clone()
            .or_else(|| self.applied_caption_id().map(str::to_owned)) else { return; };
        let Some(mut style) = self.caption_effective_style(&id) else { return; };
        change(&mut style);
        self.caption_preview.preset = Some(id);
        self.caption_preview.style_override = Some(style);
        self.request_preview();
    }

    /// Build an interval index only when the document, timeline or caption selection changes.
    fn caption_at_preview_time(&self, at: f64) -> Option<Arc<Clip>> {
        let selected = self.sole_selection().unwrap_or_default();
        let mut index = self.caption_preview.index.borrow_mut();
        let project_path = self
            .session
            .as_ref()
            .map(|s| s.path().to_owned())
            .unwrap_or_default();
        if index.project != project_path
            || index.revision != self.revision
            || index.timeline != self.timeline().id
            || index.selection != selected
        {
            let clips = concat_project::caption_preview::caption_candidates(
                self.timeline(),
                Some(&selected),
            );
            let mut end = 0.0_f64;
            let latest_ends = clips
                .iter()
                .map(|c| {
                    end = end.max(c.start + c.duration);
                    end
                })
                .collect();
            *index = CaptionIndex {
                revision: self.revision,
                timeline: self.timeline().id.clone(),
                project: project_path,
                selection: selected,
                clips,
                latest_ends,
            };
        }
        index.active(at)
    }

    /// Audition the same native regroup command on an isolated project clone.
    /// Cache by revision, selected lane, range and staged style; never touch undo or the document.
    fn regroup_preview_at(&self,at:f64,id:&str,style:&TextStyle)->(bool,Option<Arc<Clip>>,Option<String>){
        let Some((min,max))=self.caption_group_range() else{return (false,None,None);};
        let selected=self.sole_selection().unwrap_or_default();
        let lane=concat_project::caption_preview::caption_lane(self.timeline(),Some(&selected));
        let path=self.session.as_ref().map(|s|s.path()).unwrap_or("");
        let key=format!("{path}|{}|{}|{:?}|{id}|{min}|{max}|{:?}",self.timeline().id,self.revision,lane,style);
        let mut cache=self.caption_preview.regrouped.borrow_mut();
        if cache.key!=key {
            let ids:Vec<String>=self.timeline().clips.iter().filter(|c|lane.as_deref()==Some(c.track_id.as_str())&&c.kind==ClipKind::Text&&c.extra.contains_key("gpuCaptionSource")&&!self.locked(&c.track_id)).map(|c|c.id.clone()).collect();
            let mut result=RegroupPreview{key,..Default::default()};
            if !ids.is_empty(){
                let scope:HashSet<&str>=ids.iter().map(String::as_str).collect();
                let sources:HashSet<String>=self.timeline().clips.iter().filter(|c|scope.contains(c.id.as_str())).filter_map(|c|c.extra.get("gpuCaptionSource").and_then(serde_json::Value::as_str).map(str::to_owned)).collect();
                let mut candidate=self.project().clone();
                for clip in &mut candidate.active_mut().clips{
                    if scope.contains(clip.id.as_str()){
                        *clip=Arc::new(stage_actual(clip.as_ref(),style,id).clip);
                    }
                }
                let mut mint=concat_project::commands::IdMint::default();mint.adopt_project(&candidate);
                match concat_project::commands::apply(&mut candidate,&mut mint,concat_project::Command::RegroupCaptions{clip_ids:ids,min_words:min,max_words:max}){
                    Ok(_)=>{
                        result.active=true;
                        result.clips=candidate.active().clips.iter().filter(|c|lane.as_deref()==Some(c.track_id.as_str())&&c.extra.get("gpuCaptionSource").and_then(serde_json::Value::as_str).is_some_and(|s|sources.contains(s))).cloned().collect();
                        result.clips.sort_by(|a,b|a.start.total_cmp(&b.start));
                    }
                    Err(e)=>result.error=Some(format!("Regroup preview unavailable: {e}")),
                }
            }
            *cache=result;
        }
        let clip=cache.clips.iter().find(|c|c.start<=at&&at<c.start+c.duration).cloned();
        (cache.active,clip,cache.error.clone())
    }

    /// Add a native Titles overlay to this monitor frame only. All video/audio clips survive unchanged.
    pub(crate) fn caption_preview_overlay(
        &self,
        base: &[ExportClip],
        width: u32,
        height: u32,
    ) -> Option<Vec<ExportClip>> {
        let id = self.caption_preview.preset.as_deref()?;
        if id == NO_CAPTION_PRESET {
            let ids = self.caption_visibility_ids(true);
            let (shown_w, shown_h) = crate::panes::monitor::MonitorPane::frame_size(self.quality_of(), (width, height));
            let key = format!("none|{}|{width}|{height}|{shown_w}|{shown_h}|{ids:?}", self.revision);
            let mut rendered = self.caption_preview.rendered.borrow_mut();
            if rendered.key != key {
                let mut hidden_tiles = Vec::new();
                for id in &ids {
                    let Some(clip) = self.clip(id) else { continue; };
                    if concat_project::caption_preview::caption_hidden(clip) { continue; }
                    let project = one_caption(self.project(), clip.clone(), None);
                    hidden_tiles.extend(self.host.titles.clips(&project, width, height).into_iter().map(|t| t.clip));
                    hidden_tiles.extend(self.host.titles.clips_live(&project, shown_w, shown_h).into_iter().map(|t| t.clip));
                }
                *rendered = RenderedPreview { key, hidden_tiles,
                    message: "No captions — preview only".into(), ..Default::default() };
            }
            return Some(base.iter().filter(|c| !rendered.hidden_tiles.iter().any(|t|
                c.path == t.path && c.track == t.track && c.start < t.start + t.duration
                    && t.start < c.start + c.duration)).cloned().collect());
        }
        let preset = self.text_presets.iter().find(|p| p.id == id)?;
        let style = self.caption_effective_style(id)?;
        let at = f64::from(self.preview_time());
        let source = self.caption_at_preview_time(at);
        let (grouped,grouped_source,group_error)=self.regroup_preview_at(at,id,&style);
        let preview_source=if grouped{grouped_source.as_ref()}else{source.as_ref()};
        let mut staged=preview_source.map(|c|stage_actual(c,&style,id)).unwrap_or_else(||stage_sample(&style,id,0.0,preset.offset_y));
        if grouped && preview_source.is_none() && source.is_some(){
            staged=stage_actual(source.as_ref().unwrap(),&style,id);
            if let Some(style)=staged.clip.text.as_mut(){style.content.clear();style.karaoke_words.clear();style.karaoke_word=None;}
            staged.message=Some("Regrouped speech gap — project unchanged".into());
        }
        if let Some(error)=group_error{staged.message=Some(error);}
        else if grouped&&preview_source.is_some(){staged.message=Some("Previewing regrouped speech words — project unchanged".into());}
        if let Some(custom)=preset.custom.as_ref(){
            let mut custom=custom.clone();custom.style=style.clone();custom.style.content.clear();custom.style.karaoke_words.clear();
            if let Some(source)=preview_source{
                match custom.staged(source){
                    Ok(clip)=>staged.clip=clip,
                    Err(error)=>staged.message=Some(format!("Cannot apply full saved look: {:?}",error)),
                }
            }else{
                staged.clip.offset_x=custom.offset_x;staged.clip.offset_y=custom.offset_y;
                staged.clip.scale=custom.scale;staged.clip.rotation=custom.rotation;
                staged.clip.opacity=custom.opacity;
            }
        }
        let (shown_w, shown_h) =
            crate::panes::monitor::MonitorPane::frame_size(self.quality_of(), (width, height));
        let key = format!(
            "{id}|{}|{width}|{height}|{shown_w}|{shown_h}|{:?}|{:?}",
            self.revision, staged.clip, source.as_ref().map(|c|c.id.as_str())
        );
        let mut rendered = self.caption_preview.rendered.borrow_mut();
        if rendered.key != key {
            let mut suppressed = HashSet::new();
            let source_window = source.as_ref().and_then(|c| {
                self.timeline()
                    .tracks
                    .iter()
                    .position(|t| t.id == c.track_id)
                    .map(|rank| (rank, c.start, c.start + c.duration))
            });
            if let Some(original) = source.as_ref() {
                let unchanged = one_caption(self.project(), (**original).clone(), None);
                for title in self.host.titles.clips(&unchanged, width, height) {
                    suppressed.insert(title.clip.path);
                }
                for title in self.host.titles.clips_live(&unchanged, shown_w, shown_h) {
                    suppressed.insert(title.clip.path);
                }
            }
            let project = one_caption(self.project(), staged.clip.clone(), preset.font.as_deref());
            let mut tiles = Vec::new();
            for title in self.host.titles.clips_live(&project, shown_w, shown_h) {
                if let Some(frame) = title.frame {
                    tiles.push((title.clip, frame));
                }
            }
            let message = staged.message.unwrap_or_else(|| {
                if staged.exact_words {
                    "Previewing actual caption text and speech word timing; project unchanged"
                        .into()
                } else {
                    "Previewing actual caption text; word timing unavailable; project unchanged"
                        .into()
                }
            });
            *rendered = RenderedPreview {
                key,
                suppressed,
                source_window,
                hidden_tiles: Vec::new(),
                tiles,
                message,
                sample: staged.sample,
            };
        }
        let mut clips: Vec<_> = base
            .iter()
            .filter(|c| {
                !(rendered.suppressed.contains(&c.path)
                    && rendered.source_window.is_some_and(|(rank, start, end)| {
                        c.track == rank && c.start < end && c.start + c.duration > start
                    }))
            })
            .cloned()
            .collect();
        let top = clips.iter().map(|c| c.track).max().map_or(0, |t| t + 1);
        let sample_time = if self.caption_preview.demo_override
            && (at - self.caption_preview.demo_anchor).abs() < 1e-5
        {
            self.caption_preview.demo_time
        } else {
            at.rem_euclid(2.4)
        };
        for (clip, frame) in &rendered.tiles {
            if rendered.sample
                && !(clip.start <= sample_time && sample_time < clip.start + clip.duration)
            {
                continue;
            }
            self.host
                .monitor
                .hold_still(std::path::Path::new(&clip.path), Arc::clone(frame));
            let mut clip = clip.clone();
            if rendered.sample {
                clip.track = top;
                // Select one already-painted demo state and place it at the real monitor time.
                // The independent demo clock never seeks or edits the project transport.
                clip.start = 0.0;
                clip.duration = f64::from(self.duration()).max(at + 1.0).max(1.0);
            }
            clips.push(clip);
        }
        Some(clips)
    }

    /// Publish card pixels drawn by the same native title painter used by preview/export.
    pub(crate) fn publish_caption_preview(&self, app: &App) {
        let ui = app.global::<CaptionPresetPreview>();
        let applied = self.applied_caption_id().unwrap_or_default();
        let chosen = self.caption_preview.preset.as_deref().unwrap_or(applied);
        if ui.get_chosen().as_str()!=chosen {
            ui.set_custom_name(self.text_presets.iter().find(|p|p.id==chosen&&p.custom.is_some()).map(|p|p.name.as_str()).unwrap_or("").into());
        }
        ui.set_chosen(chosen.into());
        ui.set_custom_selected(concat_api::caption_presets::is_custom(chosen));
        ui.set_can_capture(self.sole_selection().and_then(|id|self.clip(&id)).is_some_and(|c|
            c.kind==ClipKind::Text&&!c.extra.contains_key("canvasOwner")&&!self.locked(&c.track_id)));
        ui.set_applied(applied.into());
        ui.set_previewing(self.caption_preview.preset.is_some());
        let rendered = self.caption_preview.rendered.borrow();
        let status = if chosen == NO_CAPTION_PRESET {
            if self.caption_preview.preset.is_some() { "No captions — preview only" } else { "Captions disabled" }
        } else if self.caption_preview.preset.is_some() {
            if rendered.message.is_empty() { "Sample preview — project unchanged" }
            else { rendered.message.as_str() }
        } else if !applied.is_empty() {
            if self.project().extra.contains_key("gpuCaptionRequest") {
                "Preset Applied — captions will be generated on GPU"
            } else {
                "Preset Applied — captions will be generated on GPU once narration is added"
            }
        } else { "" };
        ui.set_status(status.into());
        ui.set_sample(self.caption_preview.preset.is_some() && rendered.sample);
        ui.set_demo_playing(self.caption_preview.demo_playing);
        let (min, max) = self.caption_group_range().unwrap_or((3, 7));
        ui.set_group_min(min as f32);
        ui.set_group_max(max as f32);
        if let Some(style) = self.caption_effective_style(chosen) {
            let index = match (style.font_family.as_str(), style.font_weight) {
                ("Hanken Grotesk", weight) if weight == 600.0 => 0,
                ("Hanken Grotesk", weight) if weight == 700.0 => 1,
                ("Inter", weight) if weight == 900.0 => 2,
                ("Inter", weight) if weight == 700.0 => 3,
                ("Montserrat", weight) if weight == 800.0 => 4,
                ("Archivo Black", _) => 5,
                ("Anton", _) => 6,
                ("Hanken Grotesk", weight) if weight == 400.0 => 7,
                ("Hanken Grotesk", weight) if weight == 500.0 => 8,
                ("Inter", weight) if weight == 400.0 => 9,
                ("Inter", weight) if weight == 600.0 => 10,
                ("Montserrat", weight) if weight == 400.0 => 11,
                ("Montserrat", weight) if weight == 700.0 => 12,
                ("Montserrat", weight) if weight == 900.0 => 13,
                ("Space Grotesk", weight) if weight == 400.0 => 14,
                ("Space Grotesk", weight) if weight == 500.0 => 15,
                ("Space Grotesk", weight) if weight == 700.0 => 16,
                ("Londrina Solid", weight) if weight == 400.0 => 17,
                ("Londrina Solid", weight) if weight == 900.0 => 18,
                ("Abril Fatface", weight) if weight == 400.0 => 19,
                ("Atomic Age", weight) if weight == 400.0 => 20,
                ("Bangers", weight) if weight == 400.0 => 21,
                ("Bebas Neue", weight) if weight == 400.0 => 22,
                ("Black Ops One", weight) if weight == 400.0 => 23,
                ("Bungee Hairline", weight) if weight == 400.0 => 24,
                ("Caveat Brush", weight) if weight == 400.0 => 25,
                ("DM Serif Display", weight) if weight == 400.0 => 26,
                ("Emilys Candy", weight) if weight == 400.0 => 27,
                ("Frijole", weight) if weight == 400.0 => 28,
                ("Germania One", weight) if weight == 400.0 => 29,
                ("Hammersmith One", weight) if weight == 400.0 => 30,
                ("Kosugi Maru", weight) if weight == 400.0 => 31,
                ("Lobster", weight) if weight == 400.0 => 32,
                ("Mystery Quest", weight) if weight == 400.0 => 33,
                ("Pacifico", weight) if weight == 400.0 => 34,
                ("Permanent Marker", weight) if weight == 400.0 => 35,
                ("Rubik Scribble", weight) if weight == 400.0 => 36,
                ("Secular One", weight) if weight == 400.0 => 37,
                ("Shadows Into Light Two", weight) if weight == 400.0 => 38,
                ("Staatliches", weight) if weight == 400.0 => 39,
                ("Zen Tokyo Zoo", weight) if weight == 400.0 => 40,
                ("Google Sans Code", weight) if weight == 400.0 => 41,
                ("Pixelify Sans", weight) if weight == 400.0 => 42,
                ("Noto Sans Arabic UI", weight) if weight == 400.0 => 43,
                ("Noto Sans Bengali", weight) if weight == 400.0 => 44,
                ("Noto Sans CJK SC", weight) if weight == 400.0 => 45,
                ("Noto Sans Devanagari", weight) if weight == 400.0 => 46,
                ("Noto Sans Hebrew", weight) if weight == 400.0 => 47,
                ("Noto Sans Thai", weight) if weight == 400.0 => 48,
                _ => 0,
            };
            ui.set_font_index(index);
            ui.set_line_spacing(style.line_height as f32);
            let frame_h=f64::from(self.project().active().video.height).max(1.0);
            ui.set_word_spacing_px((style.word_spacing*frame_h) as f32);
            ui.set_max_word_spacing_px((frame_h*0.1) as f32);
            ui.set_max_lines(style.max_lines as f32);
            let height = f64::from(self.project().active().video.height).max(6.0);
            ui.set_max_font_size_px(height as f32);
            ui.set_font_size_px((style.font_size * height) as f32);
            ui.set_text_hex(style.color.into());
            ui.set_background_hex(if style.background.is_empty() {
                "#000000".into()
            } else {
                style.background.into()
            });
        }
        ui.set_can_apply_selected(if chosen == NO_CAPTION_PRESET {
            !self.caption_visibility_ids(false).is_empty()
        } else { self.selection.iter().any(|id| {
            self.clip(id).is_some_and(|c| {
                c.kind == ClipKind::Text
                    && !c.extra.contains_key("canvasOwner")
                    && self
                        .timeline()
                        .track(&c.track_id)
                        .is_some_and(|t| t.visible)
                    && !self.locked(&c.track_id)
            })
        }) });
        // A project-level preset is legal with zero generated caption segments.
        ui.set_can_apply_all(!concat_api::caption_presets::is_custom(chosen)||ui.get_can_apply_selected()
            ||self.timeline().clips.iter().any(|c|c.kind==ClipKind::Text&&(c.extra.contains_key("gpuCaptionSource")
                ||c.extra.contains_key("captionWords")||c.text.as_ref().is_some_and(|t|!t.karaoke_words.is_empty()))));
        if !self.caption_preview.browsing {
            return;
        }
        // Keep the original rendered-card cache intact: filtering changes only
        // the visible catalogue and its aligned star states, never thumbnails,
        // staged caption style, selection, or project data.
        let show_cards = |model: &ModelRc<CaptionPreviewCard>| {
            let mut shown = vec![CaptionPreviewCard {
                id: NO_CAPTION_PRESET.into(), name: "None".into(), thumbnail: Default::default(),
            }];
            let mut stars = vec![false];
            for index in 0..model.row_count() {
                if let Some(card) = model.row_data(index) {
                    let starred = self.prefs.favourites.iter()
                        .any(|id| id.as_str() == card.id.as_str());
                    if !ui.get_favourites_only() || starred {
                        shown.push(card);
                        stars.push(starred);
                    }
                }
            }
            ui.set_favourites(ModelRc::new(VecModel::from(stars)));
            ui.set_cards(ModelRc::new(VecModel::from(shown)));
        };
        let signature = self
            .text_presets
            .iter()
            .filter(|p| concat_api::caption_presets::is_caption(&p.id))
            .map(|p| format!("{}|{}|{:?}", p.id,p.name,p.style))
            .collect::<Vec<_>>()
            .join(";");
        if let Some((old, model)) = self.caption_preview.card_model.borrow().as_ref() {
            if old == &signature {
                show_cards(model);
                return;
            }
        }
        let mut cached = self.caption_preview.cards.borrow_mut();
        let mut cards = Vec::new();
        for preset in self
            .text_presets
            .iter()
            .filter(|p| concat_api::caption_presets::is_caption(&p.id))
        {
            let key = format!("{}|{:?}", preset.id, preset.style);
            let thumbnail = cached
                .entry(key)
                .or_insert_with(|| {
                    let mut clip = Clip::blank(
                        "__caption_card",
                        "__caption_preview",
                        ClipKind::Text,
                        "Hello",
                        0.0,
                        1.0,
                    );
                    clip.text = Some(card_sample(&preset.style));
                    let project = one_caption(self.project(), clip, preset.font.as_deref());
                    self.host
                        .titles
                        .clips_live(&project, 320, 180)
                        .into_iter()
                        .find_map(|t| t.frame)
                        .map(|frame| crate::host::image_of(&frame))
                        .unwrap_or_default()
                })
                .clone();
            cards.push(CaptionPreviewCard {
                id: preset.id.as_str().into(),
                name: preset.name.as_str().into(),
                thumbnail,
            });
        }
        let model = ModelRc::from(Rc::new(VecModel::from(cards)));
        show_cards(&model);
        *self.caption_preview.card_model.borrow_mut() = Some((signature, model));
    }
}

/// Install isolated callbacks; the root window calls this once during setup.
pub(crate) fn install(app: &App) {
    let ui = app.global::<CaptionPresetPreview>();
    ui.on_custom_action(|mode,label|{
        crate::host::Shell::with(|shell,app|{
            {
                let mut studio=shell.studio.borrow_mut();
                studio.flush_commit();
                let chosen=studio.caption_preview.preset.clone().or_else(||studio.applied_caption_id().map(str::to_owned));
                let mut source=studio.sole_selection().and_then(|id|studio.clip(&id)).filter(|c|!studio.locked(&c.track_id)).cloned();
                if matches!(mode.as_str(),"save"|"update") {
                    if let (Some(clip),Some(style))=(source.as_mut(),studio.caption_preview.style_override.as_ref()) {
                        clip.text=Some(style.clone());
                    }
                }
                let mut spec=serde_json::json!({"mode":mode.as_str(),"name":label.as_str(),"id":chosen,"confirm":true});
                if matches!(mode.as_str(),"save"|"update"){if let Some((min,max))=studio.caption_group_range(){spec["wordGroup"]=serde_json::json!({"min":min,"max":max});}}
                match concat_api::caption_presets::edit(&studio.host.dirs.config,&spec,source.as_ref()){
                    Ok(result)=>{
                        studio.reload_custom_caption_presets();
                        if let Some(id)=result["preset"]["id"].as_str(){
                            studio.caption_preview.preset=Some(id.to_owned());
                            studio.caption_preview.style_override=None;
                            studio.caption_preview.group_override=None;
                        }else if result.get("deleted").is_some(){studio.caption_preview.clear();}
                        app.global::<CaptionPresetPreview>().set_custom_name(result["preset"]["name"].as_str().unwrap_or("").into());
                        studio.notify("Caption preset library updated",false);studio.request_preview();
                    }
                    Err(error)=>studio.notify(&format!("{:?}",error),true),
                }
            }
            shell.studio.borrow().publish(&app,&shell.models);
        })
    });
    ui.on_toggle_favourite(|id| {
        crate::host::Shell::with(|shell, app| {
            {
                let mut studio = shell.studio.borrow_mut();
                if !studio.text_presets.iter()
                    .any(|preset| preset.id == id.as_str()
                        && concat_api::caption_presets::is_caption(&preset.id)) {
                    return;
                }
                let starred = studio.prefs.favourites.iter()
                    .any(|entry| entry.as_str() == id.as_str());
                studio.library_favourite(id.as_str(), !starred);
            }
            shell.studio.borrow().publish(&app, &shell.models);
        })
    });
    ui.on_filter_favourites(|only| {
        crate::host::Shell::with(|shell, app| {
            app.global::<CaptionPresetPreview>().set_favourites_only(only);
            shell.studio.borrow().publish(&app, &shell.models);
        })
    });
    ui.on_stage(|id| {
        crate::host::Shell::with(|shell, app| {
            {
                let mut studio = shell.studio.borrow_mut();
                if id.as_str() != NO_CAPTION_PRESET && !studio
                    .text_presets
                    .iter()
                    .any(|p| p.id == id.as_str() && concat_api::caption_presets::is_caption(&p.id))
                {
                    return;
                }
                studio.flush_commit();
                studio.close_source();
                if studio.caption_preview.preset.as_deref() == Some(id.as_str()) {
                    studio.caption_preview.clear();
                } else {
                    studio.caption_preview.clear();
                    studio.caption_preview.preset = Some(id.to_string());
                }
                studio.request_preview();
            }
            shell.studio.borrow().publish(&app, &shell.models);
        })
    });
    ui.on_cancel(|| {
        crate::host::Shell::with(|shell, app| {
            {
                let mut studio = shell.studio.borrow_mut();
                studio.caption_preview.clear();
                studio.request_preview();
            }
            shell.studio.borrow().publish(&app, &shell.models);
        })
    });
    ui.on_scope(|active| {
        // Scope changes can be emitted by a Slint property during publish;
        // defer the state borrow to avoid re-entering the current publish borrow.
        let _ = slint::invoke_from_event_loop(move || {
            crate::host::Shell::with(|shell, app| {
                {
                    let mut studio = shell.studio.borrow_mut();
                    studio.caption_preview.browsing = active;
                    if !active && studio.caption_preview.preset.is_some() {
                        studio.caption_preview.clear();
                        studio.request_preview();
                    }
                }
                shell.studio.borrow().publish(&app, &shell.models);
            })
        });
    });
    ui.on_demo_toggle(|| {
        crate::host::Shell::with(|shell, app| {
            {
                let mut studio = shell.studio.borrow_mut();
                if studio.caption_preview.preset.is_none()
                    || !studio.caption_preview.rendered.borrow().sample
                {
                    return;
                }
                studio.caption_preview.demo_playing = !studio.caption_preview.demo_playing;
                if studio.caption_preview.demo_playing {
                    studio.caption_preview.demo_override = true;
                    studio.caption_preview.demo_anchor = f64::from(studio.preview_time());
                    studio.caption_preview.demo_timer.start(
                        slint::TimerMode::Repeated,
                        std::time::Duration::from_millis(80),
                        || {
                            crate::host::Shell::with(|shell, app| {
                                {
                                    let mut studio = shell.studio.borrow_mut();
                                    if !studio.caption_preview.rendered.borrow().sample
                                        || studio.caption_preview.preset.is_none()
                                        || (f64::from(studio.preview_time())
                                            - studio.caption_preview.demo_anchor)
                                            .abs()
                                            > 1e-5
                                    {
                                        studio.caption_preview.demo_timer.stop();
                                        studio.caption_preview.demo_playing = false;
                                    } else {
                                        studio.caption_preview.demo_time =
                                            (studio.caption_preview.demo_time + 0.08)
                                                .rem_euclid(2.4);
                                        studio.request_preview();
                                    }
                                }
                                shell.studio.borrow().publish(&app, &shell.models);
                            });
                        },
                    );
                } else {
                    studio.caption_preview.demo_timer.stop();
                }
            }
            shell.studio.borrow().publish(&app, &shell.models);
        })
    });
    ui.on_style_font(|index| {
        crate::host::Shell::with(|shell, app| {
            {
                let mut studio = shell.studio.borrow_mut();
                studio.edit_caption_preview_style(|style| {
                    let (family, weight) = match index {
                        0 => ("Hanken Grotesk", 600.0),
                        1 => ("Hanken Grotesk", 700.0),
                        2 => ("Inter", 900.0),
                        3 => ("Inter", 700.0),
                        4 => ("Montserrat", 800.0),
                        5 => ("Archivo Black", 400.0),
                        6 => ("Anton", 400.0),
                        7 => ("Hanken Grotesk", 400.0),
                        8 => ("Hanken Grotesk", 500.0),
                        9 => ("Inter", 400.0),
                        10 => ("Inter", 600.0),
                        11 => ("Montserrat", 400.0),
                        12 => ("Montserrat", 700.0),
                        13 => ("Montserrat", 900.0),
                        14 => ("Space Grotesk", 400.0),
                        15 => ("Space Grotesk", 500.0),
                        16 => ("Space Grotesk", 700.0),
                        17 => ("Londrina Solid", 400.0),
                        18 => ("Londrina Solid", 900.0),
                        19 => ("Abril Fatface", 400.0),
                        20 => ("Atomic Age", 400.0),
                        21 => ("Bangers", 400.0),
                        22 => ("Bebas Neue", 400.0),
                        23 => ("Black Ops One", 400.0),
                        24 => ("Bungee Hairline", 400.0),
                        25 => ("Caveat Brush", 400.0),
                        26 => ("DM Serif Display", 400.0),
                        27 => ("Emilys Candy", 400.0),
                        28 => ("Frijole", 400.0),
                        29 => ("Germania One", 400.0),
                        30 => ("Hammersmith One", 400.0),
                        31 => ("Kosugi Maru", 400.0),
                        32 => ("Lobster", 400.0),
                        33 => ("Mystery Quest", 400.0),
                        34 => ("Pacifico", 400.0),
                        35 => ("Permanent Marker", 400.0),
                        36 => ("Rubik Scribble", 400.0),
                        37 => ("Secular One", 400.0),
                        38 => ("Shadows Into Light Two", 400.0),
                        39 => ("Staatliches", 400.0),
                        40 => ("Zen Tokyo Zoo", 400.0),
                        41 => ("Google Sans Code", 400.0),
                        42 => ("Pixelify Sans", 400.0),
                        43 => ("Noto Sans Arabic UI", 400.0),
                        44 => ("Noto Sans Bengali", 400.0),
                        45 => ("Noto Sans CJK SC", 400.0),
                        46 => ("Noto Sans Devanagari", 400.0),
                        47 => ("Noto Sans Hebrew", 400.0),
                        48 => ("Noto Sans Thai", 400.0),
                        _ => return,
                    };
                    style.font_family = family.into();
                    style.font_weight = weight;
                });
            }
            shell.studio.borrow().publish(&app, &shell.models);
        })
    });
    ui.on_group_range(|which, value| {
        if !value.is_finite() { return; }
        crate::host::Shell::with(|shell, app| {
            {
                let mut studio = shell.studio.borrow_mut();
                let Some(id) = studio.caption_preview.preset.clone().or_else(|| studio.applied_caption_id().map(str::to_owned)) else { return; };
                if id == NO_CAPTION_PRESET { return; }
                let (min, max) = studio.caption_group_range().unwrap_or((3, 7));
                let value = value.round().clamp(1.0, 20.0) as usize;
                let range = match which.as_str() { "min" => (value.min(max), max), "max" => (min, value.max(min)), _ => return };
                studio.caption_preview.preset = Some(id);
                studio.caption_preview.group_override = Some(range);
                studio.request_preview();
            }
            shell.studio.borrow().publish(&app, &shell.models);
        })
    });
    ui.on_style_word_spacing(|value| {
        if !value.is_finite(){return;}
        crate::host::Shell::with(|shell,app|{
            {let mut studio=shell.studio.borrow_mut();let height=f64::from(studio.project().active().video.height).max(1.0);studio.edit_caption_preview_style(|style|style.word_spacing=(f64::from(value)/height).clamp(0.0,0.1));}
            shell.studio.borrow().publish(&app,&shell.models);
        })
    });
    ui.on_style_max_lines(|value| {
        if !value.is_finite(){return;}
        crate::host::Shell::with(|shell,app|{
            shell.studio.borrow_mut().edit_caption_preview_style(|style|style.max_lines=value.round().clamp(0.0,3.0) as u32);
            shell.studio.borrow().publish(&app,&shell.models);
        })
    });
    ui.on_style_line_spacing(|value| {
        if !value.is_finite() { return; }
        crate::host::Shell::with(|shell, app| {
            {
                let mut studio = shell.studio.borrow_mut();
                studio.edit_caption_preview_style(|style| style.line_height=f64::from(value).clamp(0.5,3.0));
            }
            shell.studio.borrow().publish(&app,&shell.models);
        })
    });
    ui.on_style_size(|px| {
        if !px.is_finite() { return; }
        crate::host::Shell::with(|shell, app| {
            {
                let mut studio = shell.studio.borrow_mut();
                let height = f64::from(studio.project().active().video.height).max(6.0);
                studio.edit_caption_preview_style(|style| {
                    style.font_size = (f64::from(px) / height).clamp(0.005, 1.0);
                });
            }
            shell.studio.borrow().publish(&app, &shell.models);
        })
    });
    ui.on_style_color(|field, hex| {
        if hex.len() != 7 || !hex.starts_with('#')
            || !hex.as_bytes()[1..].iter().all(|b| b.is_ascii_hexdigit())
        {
            return;
        }
        crate::host::Shell::with(|shell, app| {
            {
                let mut studio = shell.studio.borrow_mut();
                studio.edit_caption_preview_style(|style| {
                    if field.as_str() == "text" { style.color = hex.to_string(); }
                    else if field.as_str() == "background" { style.background = hex.to_string(); }
                });
            }
            shell.studio.borrow().publish(&app, &shell.models);
        })
    });
    ui.on_apply(|all| {
        crate::host::Shell::with(|shell, app| {
            {
                let mut studio = shell.studio.borrow_mut();
                if let Some(id) = studio.caption_preview.preset.clone()
                    .or_else(|| studio.applied_caption_id().map(str::to_owned))
                {
                    studio.flush_commit();
                    let revision = studio.revision;
                    studio.apply_caption_preset(&id, all);
                    if studio.revision != revision && (id == NO_CAPTION_PRESET || (all && studio.applied_caption_id() == Some(id.as_str()))) {
                        studio.caption_preview.clear();
                    }
                    studio.request_preview();
                }
            }
            shell.studio.borrow().publish(&app, &shell.models);
        })
    });
}
