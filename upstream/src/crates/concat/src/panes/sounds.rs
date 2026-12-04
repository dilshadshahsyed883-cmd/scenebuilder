// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer and Concat contributors

//! The library's Audio page (#60): the user's own sounds, kept across
//! projects.
//!
//! A sound comes in by the page's Import button, or by being dropped on
//! the window while the page is up; it is copied into the app's own
//! folder (see `concat_host::sounds`) on a worker, and its card shows its
//! name, its length and its envelope. A click plays it through the source
//! preview, as a sound in the bin plays; its plus lays it at the playhead
//! on the first lane with room, and a drag lays it where it is dropped.
//! Either way it is copied into the project's folder and imported into the
//! bin first, so the project owns its own copy and a sound later removed
//! from the library takes nothing with it.
//!
//! A card is named by an id with its shelf in front - `mine-…` - so one
//! payload, `sound:<card>:<name>`, carries any shelf's sound.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use concat_host::sounds::{self, Catalogue, Library, Sound};
use concat_project::Command;
use slint::SharedString;

use crate::i18n::{t, tf};
use crate::panes::Msg;
use crate::studio::Studio;
use crate::ui::{SoundCardData, VoiceCardData};

// Reuse a project sound only when its bytes match, not merely its name
// and length. Read in bounded chunks even for long imported audio.
fn same_sound_file(left: &Path, right: &Path) -> std::io::Result<bool> {
    use std::io::{BufRead, BufReader};
    let meta = std::fs::symlink_metadata(right)?;
    if !meta.is_file() || meta.file_type().is_symlink()
        || std::fs::metadata(left)?.len() != meta.len() {
        return Ok(false);
    }
    let mut a = BufReader::new(std::fs::File::open(left)?);
    let mut b = BufReader::new(std::fs::File::open(right)?);
    loop {
        let x = a.fill_buf()?;
        let y = b.fill_buf()?;
        if x.is_empty() || y.is_empty() {
            return Ok(x.is_empty() && y.is_empty());
        }
        let n = x.len().min(y.len());
        if x[..n] != y[..n] { return Ok(false); }
        a.consume(n);
        b.consume(n);
    }
}

/// The prefix of a card id on the Mine shelf.
const MINE: &str = "mine-";
/// The prefix of a card id on the Concat shelf.
const CONCAT: &str = "concat-";
const BUILTIN: &str = "builtin-sfx-";

/// The Concat shelf's categories, as the manifest names them; the sidebar
/// shows them in the interface's language, after All.
pub const CATEGORIES: [&str; 5] = ["Whoosh", "Impact", "Riser", "Ambience", "Music"];

/// Where the Concat shelf stands.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ConcatState {
    /// Not asked for: the shelf offers to load it.
    #[default]
    Idle,
    Loading,
    Ready,
    /// The assets repository has no manifest yet.
    Soon,
    /// It could not be reached.
    Offline,
}

/// What to do with a Concat sound once it has arrived.
#[derive(Clone, Debug)]
pub enum Then {
    /// Play it.
    Preview,
    /// Lay it on this lane, or the first with room, at this moment.
    Place(Option<String>, f64, u64, String),
}

/// Everything that can happen to the Audio page.
#[derive(Clone, Debug)]
pub enum SoundsMsg {
    /// Files picked, or dropped while the page was up.
    Import(Vec<PathBuf>),
    /// The import's worker is done copying and reading.
    Imported(Vec<Result<Sound, String>>),
    /// A card clicked: play it, or pause it when it is the one playing.
    Preview(String),
    /// A card's plus: onto the timeline at the playhead.
    Add(String),
    /// "Remove from library": the copy deleted.
    Remove(String),
    /// Whether a library is showing the page, so a drop of sound files on
    /// the window goes into the library rather than the bin.
    Shown(bool),
    /// "Load Concat sounds", or Refresh: the manifest fetched.
    LoadConcat,
    /// The manifest's worker is done: the list, none yet, or why not.
    ConcatLoaded(Result<Option<Catalogue>, String>),
    /// A category of the Concat shelf picked: 0 All, then [`CATEGORIES`].
    ConcatCategory(i32),
    BuiltinFilter(String, i32),
    BuiltinFavorite(String),
    BuiltinGain(f32),
    /// A Concat sound's download, how far.
    Fetching(String, f32),
    /// A Concat sound's download is done.
    Fetched(String, Result<PathBuf, String>),
}

/// The page's state.
#[derive(Default)]
pub struct SoundsPane {
    /// The user's own sounds.
    pub library: Library,
    /// A library is showing the page.
    pub shown: bool,
    /// A sound import running.
    pub importing: bool,
    /// Concat's sounds, once the manifest has been read, and where the
    /// shelf stands.
    pub catalogue: Catalogue,
    pub concat: ConcatState,
    /// The category shown: 0 All, then a row of [`CATEGORIES`].
    pub category: usize,
    pub builtin_query: String,
    pub builtin_category: i32,
    pub builtin_gain: Option<f64>,
    /// Downloads running, by card: how far, and what to do once in.
    fetching: HashMap<String, (f32, Then)>,
    /// Stops the downloads when the window goes.
    cancel: Arc<AtomicBool>,
    /// Where the downloads go: the app's data folder.
    dirs: Option<concat_host::AppDirs>,
    /// Each card's envelope as path commands, by card id: the cards are
    /// published on every frame of playback, and the path is the one
    /// expensive line of one.
    waves: RefCell<HashMap<String, SharedString>>,
}

impl SoundsPane {
    /// The library as it is on this machine's disk.
    pub fn open(dirs: &concat_host::AppDirs) -> SoundsPane {
        // The manifest as last fetched, if it ever was: the shelf is
        // there from the first frame, and no request is made for it.
        let catalogue = sounds::cached_catalogue(dirs);
        SoundsPane {
            library: Library::open(dirs),
            concat: if catalogue.is_some() {
                ConcatState::Ready
            } else {
                ConcatState::Idle
            },
            catalogue: catalogue.unwrap_or_default(),
            dirs: Some(dirs.clone()),
            ..SoundsPane::default()
        }
    }

    /// Applies one message. The studio is the rest of the window; while
    /// this runs the studio's copy of the pane is a blank it must not read.
    pub fn update(&mut self, msg: SoundsMsg, studio: &mut Studio) {
        match msg {
            SoundsMsg::Shown(on) => self.shown = on,
            SoundsMsg::LoadConcat => {
                let Some(dirs) = self.dirs.clone() else {
                    return;
                };
                if self.concat == ConcatState::Loading {
                    return;
                }
                if self.concat != ConcatState::Ready {
                    self.concat = ConcatState::Loading;
                }
                crate::host::spawn(
                    move || sounds::fetch_catalogue(&dirs),
                    |studio, _, _, result| {
                        studio.handle(Msg::Sounds(SoundsMsg::ConcatLoaded(result)));
                    },
                );
            }
            SoundsMsg::ConcatLoaded(result) => match result {
                Ok(Some(catalogue)) => {
                    self.catalogue = catalogue;
                    self.concat = ConcatState::Ready;
                }
                Ok(None) => self.concat = ConcatState::Soon,
                Err(error) => {
                    log::info!("sounds: the Concat list could not be fetched: {error}");
                    // A list already on screen stays: the refresh failed,
                    // not the shelf.
                    if self.concat != ConcatState::Ready {
                        self.concat = ConcatState::Offline;
                    } else {
                        studio.notify(&t("sounds.offline"), true);
                    }
                }
            },
            SoundsMsg::BuiltinFilter(query, category) => {
                self.builtin_query=query;
                self.builtin_category=category.clamp(0,6);
            }
            SoundsMsg::BuiltinGain(gain) => {if gain.is_finite(){self.builtin_gain=Some(f64::from(gain.clamp(0.0,2.0)));}}
            SoundsMsg::BuiltinFavorite(card) => {
                if let (Some(id),Some(dirs))=(card.strip_prefix(BUILTIN),self.dirs.as_ref()){
                    let result=concat_api::sfx::catalogue(&dirs.config).and_then(|rows|{
                        let row=rows.iter().find(|r|r["id"]==id).ok_or_else(||concat_api::ApiError::invalid("Unknown built-in sound"))?;
                        concat_api::sfx::edit_library(&dirs.config,&serde_json::json!({"mode":"favorite","id":id,"favorite":row["favorite"]!=true,"confirm":true}))
                    });
                    if let Err(e)=result{studio.notify(&e.message,true);}
                }
            }
            SoundsMsg::ConcatCategory(index) => {
                self.category = (index.max(0) as usize).min(CATEGORIES.len());
            }
            SoundsMsg::Fetching(card, done) => {
                if let Some((progress, _)) = self.fetching.get_mut(&card) {
                    *progress = done;
                }
            }
            SoundsMsg::Fetched(card, result) => {
                let Some((_, then)) = self.fetching.remove(&card) else {
                    return;
                };
                let name = self
                    .listed(&card)
                    .map(|sound| sound.name.clone())
                    .unwrap_or_default();
                match result {
                    Ok(path) => match then {
                        Then::Preview => studio.preview_file(&card, &name, &path),
                        Then::Place(track_id, start, epoch, timeline_id) => {
                            // The library download is global, but the pending edit is not.
                            if studio.session.is_some()
                                && crate::host::project_epoch() == epoch
                                && studio.project().active_timeline_id == timeline_id
                            {
                                studio.place_sound(&name, &path, track_id, start);
                            }
                        }
                    },
                    Err(error) if error == "cancelled" => {}
                    Err(error) => {
                        studio.notify(&tf("sounds.downloadFailed", &[&name, &error]), true);
                    }
                }
            }
            SoundsMsg::Import(paths) => {
                let (taken, refused): (Vec<PathBuf>, Vec<PathBuf>) =
                    paths.into_iter().partition(|path| sounds::is_sound(path));
                if let Some(path) = refused.first() {
                    studio.notify(&tf("sounds.notASound", &[&display_name(path)]), true);
                }
                if taken.is_empty() {
                    return;
                }
                self.importing = true;
                let dir = self.library.dir.clone();
                crate::host::spawn(
                    move || {
                        taken
                            .iter()
                            .map(|path| sounds::prepare(&dir, path))
                            .collect::<Vec<_>>()
                    },
                    |studio, _, _, results| {
                        studio.handle(Msg::Sounds(SoundsMsg::Imported(results)));
                    },
                );
            }
            SoundsMsg::Imported(results) => {
                self.importing = false;
                let mut added = 0;
                let mut failure = None;
                // Oldest first, so the last picked ends up at the top
                // with the rest of them under it in the order picked.
                for result in results.into_iter().rev() {
                    match result.and_then(|sound| self.library.add(sound)) {
                        Ok(()) => added += 1,
                        Err(error) => failure = Some(error),
                    }
                }
                if let Some(error) = failure {
                    studio.notify(&error, true);
                } else if added == 1 {
                    studio.notify(&t("sounds.addedOne"), false);
                } else if added > 1 {
                    studio.notify(&tf("sounds.addedMany", &[&added]), false);
                }
            }
            SoundsMsg::Preview(card) => {
                if card.starts_with(BUILTIN) {
                    match self.prepare_builtin(&card) {
                        Ok((name,path))=>studio.preview_file(&card,&name,&path),
                        Err(error)=>studio.notify(&error,true),
                    }
                } else if let Some((name, path)) = self.file_of(&card) {
                    studio.preview_file(&card, &name, &path);
                } else {
                    self.fetch(&card, Then::Preview);
                }
            }
            SoundsMsg::Add(card) => {
                let start = f64::from(studio.playhead.max(0.0));
                if card.starts_with(BUILTIN) {
                    match self.prepare_builtin(&card) {
                        Ok((name,path))=>studio.place_sound_with_gain(&name,&path,None,start,self.card_gain(&card)),
                        Err(error)=>studio.notify(&error,true),
                    }
                } else if let Some((name, path)) = self.file_of(&card) {
                    studio.place_sound_with_gain(&name, &path, None, start, self.card_gain(&card));
                } else {
                    self.fetch(&card, Then::Place(None, start, crate::host::project_epoch(), studio.project().active_timeline_id.clone()));
                }
            }
            SoundsMsg::Remove(card) => {
                let Some(id) = card.strip_prefix(MINE) else {
                    return;
                };
                // Not playing what is about to be deleted.
                if studio
                    .source
                    .as_ref()
                    .is_some_and(|source| source.card == card)
                {
                    studio.close_source();
                }
                let name = self
                    .library
                    .get(id)
                    .map(|sound| sound.name.clone())
                    .unwrap_or_default();
                match self.library.remove(id) {
                    Ok(()) => {
                        self.waves.borrow_mut().remove(&card);
                        studio.notify(&tf("sounds.removed", &[&name]), false);
                    }
                    Err(error) => studio.notify(&error, true),
                }
            }
        }
    }

    /// The name and the file a card stands for, when it is on disk: a
    /// sound of the user's own, or one of Concat's already downloaded.
    pub fn file_of(&self, card: &str) -> Option<(String, PathBuf)> {
        if card.starts_with(BUILTIN){return self.prepare_builtin(card).ok();}
        if let Some(sound) = self.listed(card) {
            let path = sounds::cached_file(self.dirs.as_ref()?, sound);
            return path.is_file().then(|| (sound.name.clone(), path));
        }
        let id = card.strip_prefix(MINE)?;
        let sound = self.library.get(id)?;
        Some((sound.name.clone(), self.library.path_of(sound)))
    }

    fn prepare_builtin(&self, card:&str)->Result<(String,PathBuf),String>{
        let id=card.strip_prefix(BUILTIN).ok_or_else(||"Invalid built-in sound card".to_owned())?;
        let dirs=self.dirs.as_ref().ok_or_else(||"Local sound library is unavailable".to_owned())?;
        let rows=concat_api::sfx::catalogue(&dirs.config).map_err(|e|e.message)?;
        let row=rows.iter().find(|r|r["id"]==id).ok_or_else(||"Unknown built-in sound".to_owned())?;
        let data=concat_api::sfx::edit_library(&dirs.config,&serde_json::json!({"mode":"prepare","id":id,"confirm":true})).map_err(|e|e.message)?;
        let name=row["name"].as_str().ok_or_else(||"Missing sound name".to_owned())?;
        let file=data["file"].as_str().ok_or_else(||"Missing prepared sound path".to_owned())?;
        Ok((name.to_owned(),PathBuf::from(file)))
    }

    /// A card as a payload names it, for a drop: its name and its length.
    pub fn summary(&self, card: &str) -> Option<(String, f64)> {
        if let Some(id)=card.strip_prefix(BUILTIN){
            let rows=concat_api::sfx::catalogue(&self.dirs.as_ref()?.config).ok()?;
            let row=rows.iter().find(|r|r["id"]==id)?;
            return Some((row["name"].as_str()?.to_owned(),row["durationSeconds"].as_f64()?));
        }
        if let Some(sound) = self.listed(card) {
            return Some((sound.name.clone(), sound.duration));
        }
        let id = card.strip_prefix(MINE)?;
        let sound = self.library.get(id)?;
        Some((sound.name.clone(), sound.duration))
    }

    /// The Concat sound a card names.
    fn listed(&self, card: &str) -> Option<&sounds::Listed> {
        self.catalogue.get(card.strip_prefix(CONCAT)?)
    }

    /// Downloads a Concat sound on a worker, then does `then` with it. A
    /// second ask while it comes only changes what is done with it.
    pub fn fetch(&mut self, card: &str, then: Then) {
        let (Some(sound), Some(dirs)) = (self.listed(card).cloned(), self.dirs.clone()) else {
            return;
        };
        if let Some((_, held)) = self.fetching.get_mut(card) {
            *held = then;
            return;
        }
        self.fetching.insert(card.to_owned(), (0.0, then));
        let cancel = Arc::clone(&self.cancel);
        let (key, done) = (card.to_owned(), card.to_owned());
        crate::host::spawn(
            move || {
                sounds::fetch_sound(&dirs, &sound, &cancel, &mut |received, total| {
                    if total > 0 {
                        let fraction = (received as f32 / total as f32).clamp(0.0, 1.0);
                        let key = key.clone();
                        crate::host::on_ui(move |studio, _, _| {
                            studio.handle(Msg::Sounds(SoundsMsg::Fetching(key, fraction)));
                        });
                    }
                })
            },
            move |studio, _, _, result| {
                studio.handle(Msg::Sounds(SoundsMsg::Fetched(done, result)));
            },
        );
    }

    /// The Concat shelf's rows, narrowed to the category picked.
    pub fn concat_rows(&self) -> Vec<SoundCardData> {
        let category = self
            .category
            .checked_sub(1)
            .and_then(|row| CATEGORIES.get(row));
        let Some(dirs) = self.dirs.as_ref() else {
            return Vec::new();
        };
        self.catalogue
            .sounds
            .iter()
            .filter(|sound| {
                category.is_none_or(|wanted| sound.category.eq_ignore_ascii_case(wanted))
            })
            .map(|sound| {
                let card = format!("{CONCAT}{}", sound.id);
                let progress = self.fetching.get(&card).map_or(-1.0, |(done, _)| *done);
                SoundCardData {
                    ready: sounds::cached_file(dirs, sound).is_file(),
                    id: card.into(),
                    name: sound.name.as_str().into(),
                    duration: sound.duration as f32,
                    wave: SharedString::new(),
                    detail: category_label(&sound.category).into(),
                    removable: false,
                    builtin: false,
                    favorite: false,
                    progress,
                }
            })
            .collect()
    }

    pub fn card_gain(&self,card:&str)->Option<f64>{
        let id=card.strip_prefix(BUILTIN)?;
        self.builtin_gain.or_else(||concat_api::sfx::default_volume(id))
    }
    pub fn builtin_rows(&self)->Vec<SoundCardData>{
        let Some(dirs)=self.dirs.as_ref() else{return Vec::new();};
        let query=self.builtin_query.to_lowercase();
        let Ok(rows)=concat_api::sfx::catalogue(&dirs.config) else{return Vec::new();};
        rows.into_iter().filter(|r|{
            let category=r["category"].as_str().unwrap_or("");
            let selected=match self.builtin_category{1=>category=="Transitions",2=>category=="Impact",3=>category=="UI",4=>category=="Accent",5=>r["favorite"]==true,6=>matches!(category,"Typography"|"UI"|"Accent"),_=>true};
            selected && r.to_string().to_lowercase().contains(&query)
        }).map(|r|SoundCardData{
            id:format!("{BUILTIN}{}",r["id"].as_str().unwrap_or("")).into(),
            name:r["name"].as_str().unwrap_or("").into(),
            duration:r["durationSeconds"].as_f64().unwrap_or(0.0) as f32,
            wave:SharedString::new(), detail:format!("{} · CC0",r["category"].as_str().unwrap_or("")).into(),
            removable:false,ready:true,progress:-1.0,builtin:true,favorite:r["favorite"]==true,
        }).collect()
    }
    /// The Mine shelf's cards.
    pub fn mine(&self) -> Vec<SoundCardData> {
        self.library
            .sounds
            .iter()
            .map(|sound| {
                let card = format!("{MINE}{}", sound.id);
                SoundCardData {
                    wave: self.wave(&card, &sound.bars),
                    id: card.into(),
                    name: sound.name.as_str().into(),
                    duration: sound.duration as f32,
                    detail: SharedString::new(),
                    removable: true,
                    builtin: false,
                    favorite: false,
                    ready: true,
                    progress: -1.0,
                }
            })
            .collect()
    }

    /// The envelope of a card, drawn once.
    fn wave(&self, card: &str, bars: &[f32]) -> SharedString {
        if bars.is_empty() {
            return SharedString::new();
        }
        self.waves
            .borrow_mut()
            .entry(card.to_owned())
            .or_insert_with(|| crate::format::bars_path(bars, 0.7).into())
            .clone()
    }
}

/// A category as the interface says it: one of the five in its language,
/// or the manifest's own word.
pub fn category_label(category: &str) -> String {
    match category.to_ascii_lowercase().as_str() {
        "whoosh" => t("sounds.catWhoosh"),
        "impact" => t("sounds.catImpact"),
        "riser" => t("sounds.catRiser"),
        "ambience" => t("sounds.catAmbience"),
        "music" => t("sounds.catMusic"),
        _ => category.to_owned(),
    }
}

/// A file's name, for a notice.
fn display_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

impl Studio {
    /// The Voices shelf: the user's saved clones, the speakers of the voice
    /// models on disk, and the styles; and whether any model is on disk.
    pub fn voice_cards(
        &self,
    ) -> (
        Vec<VoiceCardData>,
        Vec<VoiceCardData>,
        Vec<VoiceCardData>,
        bool,
    ) {
        use crate::panes::speech::{STYLES, letter_avatar, voice_names};
        let saved = self
            .speech
            .saved
            .iter()
            .map(|voice| VoiceCardData {
                id: format!("saved-{}", voice.id).into(),
                name: voice.name.as_str().into(),
                detail: t("speech.savedVoice").into(),
                avatar: self.speech.saved_avatar(voice),
                removable: true,
            })
            .collect();
        let models = crate::panes::settings::installed(&self.settings.voices);
        let families: Vec<_> = models
            .iter()
            .map(|model| concat_speech::tts::family_of(&model.id))
            .collect();
        let builtin = self
            .speech
            .speakers
            .iter()
            .filter(|speaker| {
                families.contains(&speaker.family) && !concat_speech::tts::is_clone(speaker.id)
            })
            .map(|speaker| {
                let (name, detail) = voice_names(&speaker.name);
                VoiceCardData {
                    id: format!("builtin-{}", speaker.id).into(),
                    avatar: letter_avatar(&name),
                    name: name.into(),
                    detail: detail.into(),
                    removable: false,
                }
            })
            .collect();
        let catalogue = concat_effects::Catalogue::builtin();
        let styles = STYLES
            .iter()
            .enumerate()
            .map(|(row, style)| {
                let name = (style.name)();
                let effects: Vec<String> = style
                    .effects
                    .iter()
                    .filter_map(|id| catalogue.get(id))
                    .map(|package| package.manifest.effect.name.clone())
                    .collect();
                VoiceCardData {
                    id: format!("style-{row}").into(),
                    avatar: letter_avatar(&name),
                    name: name.into(),
                    detail: effects.join(" + ").into(),
                    removable: false,
                }
            })
            .collect();
        (saved, builtin, styles, !models.is_empty())
    }

    /// A card on the Voices shelf clicked: Text to speech on it.
    pub fn open_voice(&mut self, card: &str) {
        use crate::panes::speech::{SpeechMsg, VoiceChoice};
        let choice = if let Some(id) = card.strip_prefix("saved-") {
            VoiceChoice::Saved(id.to_owned())
        } else if let Some(id) = card.strip_prefix("builtin-").and_then(|id| id.parse().ok()) {
            VoiceChoice::Builtin(id)
        } else if let Some(row) = card.strip_prefix("style-").and_then(|row| row.parse().ok()) {
            VoiceChoice::Style(row)
        } else {
            return;
        };
        self.handle(Msg::Speech(SpeechMsg::OpenWith(choice)));
    }

    /// A saved voice's bin on the Voices shelf.
    pub fn forget_voice(&mut self, card: &str) {
        if let Some(id) = card.strip_prefix("saved-") {
            self.handle(Msg::Speech(crate::panes::speech::SpeechMsg::ForgetVoice(
                id.to_owned(),
            )));
        }
    }

    /// What a `sound:` payload's card is, for the drop's plan: its name
    /// and length.
    pub fn sound_summary(&self, card: &str) -> Option<(String, f64)> {
        self.sounds.summary(card)
    }

    /// A card dropped on a lane, or added at the playhead: see
    /// [`Studio::place_sound`].
    pub fn place_card(&mut self, card: &str, track_id: Option<String>, start: f64) {
        if card.starts_with(BUILTIN) {
            match self.sounds.prepare_builtin(card) {
                Ok((name,path))=>{
                    let gain=self.sounds.card_gain(card);
                    self.place_sound_with_gain(&name,&path,track_id,start,gain);
                }
                Err(error)=>self.notify(&error,true),
            }
        } else if let Some((name, path)) = self.sounds.file_of(card) {
            let gain=self.sounds.card_gain(card);
            self.place_sound_with_gain(&name, &path, track_id, start,gain);
        } else {
            // One of Concat's not downloaded yet: it lands where it was
            // dropped once it is in.
            let timeline_id = self.project().active_timeline_id.clone();
            self.sounds.fetch(card, Then::Place(track_id, start, crate::host::project_epoch(), timeline_id));
        }
    }

    /// Lays a library sound on the timeline: copied into the project's
    /// folder and imported into the bin first - once; a second use finds
    /// the copy already there - then cut onto `track_id` at `start`, or at
    /// `start` on the first lane with room. Selects what it made.
    pub fn place_sound(&mut self, name: &str, path: &Path, track_id: Option<String>, start: f64) {
        self.place_sound_with_gain(name,path,track_id,start,None);
    }
    pub fn place_sound_with_gain(&mut self,name:&str,path:&Path,track_id:Option<String>,start:f64,gain:Option<f64>){
        let media_id = match self.adopt_sound(name, path) {
            Ok(id) => id,
            Err(error) => {
                self.notify(&error, true);
                return;
            }
        };
        // A built-in cue is placed at the requested time without rippling
        // neighboring clips. General sound-library drag behavior is unchanged.
        if gain.is_some() {
            if let Some(track)=track_id.as_deref() {
                let duration=self.project().media_by_id(&media_id).and_then(|m|m.duration).unwrap_or(0.0);
                if !duration.is_finite() || duration<=0.0
                    || !self.timeline().tracks.iter().any(|t|t.id==track&&t.visible&&!t.muted&&!self.locked(track))
                    || self.timeline().clips.iter().any(|c|c.track_id==track&&c.start<start+duration-1e-6&&c.start+c.duration>start+1e-6) {
                    self.notify("Choose an unlocked, visible, unmuted track with room for the sound effect.",true);
                    return;
                }
            }
        }
        // Onto the timeline: the monitor and the speakers go back to it.
        self.close_source();
        let created = match track_id {
            Some(track_id) => self.apply(Command::AddClip {
                media_id,
                track_id,
                start,
                ripple: gain.is_none(),
            }),
            None => self.apply(Command::AddClipAtFirstFree { media_id, start }),
        };
        if let Some(id) = created {
            if let Some(gain)=gain {self.apply(Command::UpdateClip{clip_id:id.clone(),patch:concat_project::commands::ClipPatch{volume:Some(gain),..Default::default()}});}
            self.selection = vec![id];
        }
    }

    /// The bin's id for a library sound in this project: its copy in the
    /// project's `audio` folder, made and imported when it is not there
    /// yet. A file of that name that is not this sound is left alone
    /// and the copy takes a numbered name.
    fn adopt_sound(&mut self, name: &str, path: &Path) -> Result<String, String> {
        let project = self
            .session
            .as_ref()
            .map(|session| PathBuf::from(session.path()))
            .ok_or_else(|| t("sounds.openProjectFirst"))?;
        let folder = project.join("audio");
        std::fs::metadata(path)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        let stem = path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_else(|| name.to_owned());
        let extension = path
            .extension()
            .map(|extension| format!(".{}", extension.to_string_lossy()))
            .unwrap_or_default();
        let mut target = folder.join(format!("{stem}{extension}"));
        let mut n = 2;
        loop {
            match std::fs::symlink_metadata(&target) {
                Ok(_) if same_sound_file(path, &target).unwrap_or(false) => break,
                Ok(_) => {
                    target = folder.join(format!("{stem} {n}{extension}"));
                    n += 1;
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    std::fs::create_dir_all(&folder)
                        .map_err(|error| tf("sounds.couldNotCopy", &[&name, &error]))?;
                    let mut input = std::fs::File::open(path)
                        .map_err(|error| tf("sounds.couldNotCopy", &[&name, &error]))?;
                    let mut output = match std::fs::OpenOptions::new().write(true).create_new(true).open(&target) {
                        Ok(file) => file,
                        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                        Err(error) => return Err(tf("sounds.couldNotCopy", &[&name, &error])),
                    };
                    if let Err(error) = std::io::copy(&mut input, &mut output).and_then(|_| output.sync_all()) {
                        drop(output);
                        let _ = std::fs::remove_file(&target);
                        return Err(tf("sounds.couldNotCopy", &[&name, &error]));
                    }
                    break;
                }
                Err(error) => return Err(tf("sounds.couldNotCopy", &[&name, &error])),
            }
        }
        let target_text = target.to_string_lossy().into_owned();
        if let Some(item) = self
            .project()
            .media
            .iter()
            .find(|item| item.path == target_text)
        {
            return Ok(item.id.clone());
        }
        let summary = concat_host::media::probe(&target_text)?;
        let mut item = summary.to_new_media();
        item.name = format!("{name}{extension}");
        let created = self.apply(Command::AddMedia { item });
        created
            .or_else(|| {
                self.project()
                    .media
                    .iter()
                    .find(|item| item.path == target_text)
                    .map(|item| item.id.clone())
            })
            .ok_or_else(|| tf("sounds.couldNotCopy", &[&name, &"?"]))
    }
}
