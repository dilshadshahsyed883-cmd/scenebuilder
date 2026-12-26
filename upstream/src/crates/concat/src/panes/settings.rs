// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer and Concat contributors

//! The settings sheet: the preferences, the two model lists, and the API
//! server's switch.
//!
//! Everything on the sheet is a preference or follows from one, so most
//! messages do three things: change the pane, write the preference, and
//! apply it - to the downloaders, to the server, to the words on screen.
//! The model lists are the one part with a worker behind them: a download
//! reports as [`SettingsMsg::ModelProgress`] and ends as
//! [`SettingsMsg::ModelFinished`], and the lists are rebuilt from what is
//! on disk after anything that could have changed it.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use concat_host::models::SourcePreference;
use concat_host::updates::{self, Fixed, Installed, Release, Standing, Version};
use slint::{ModelRc, SharedString, VecModel};

use crate::close_window;
use crate::host::{on_ui, spawn};
use crate::i18n::{self, t, tf};
use crate::keymap;
use crate::panes::Msg;
use crate::platform;
use crate::prefs;
use crate::studio::Studio;
use crate::ui::{ModelData, SettingsData, ShortcutData};

/// Everything that can happen to the settings sheet.
#[derive(Clone, Debug)]
pub enum SettingsMsg {
    /// The preferences read back on launch, and applied.
    Restore,
    /// The sheet is asked for: the menu, the tray or the shortcut.
    Open,
    Close,
    PageChanged(i32),
    /// The Shortcuts page: a row asked to hold the next key it should
    /// be bound to. The sheet closing puts the listening down too — see
    /// `Close` — so no key anywhere binds something the page stopped
    /// caring about.
    ShortcutCapture(String),
    /// One row put back as it ships, taking its chord off whoever holds
    /// it now, and every row put back at once.
    ShortcutReset(String),
    ShortcutResetAll,
    /// Show this run's log in the file manager.
    ShowLog,
    LanguageChanged(i32),
    /// The log level's row: an index into [`LOG_LEVELS`].
    LogLevelChanged(i32),
    PlayheadStopsChanged(bool),
    /// The proxies switch: whether large files get a smaller copy to play.
    ProxiesChanged(bool),
    /// The GPU switch: on, the window and the compositor draw on the GPU;
    /// off, in software. Read at the next launch.
    GpuChanged(bool),
    /// The magnetic timeline switch; the tray's button is the same fact.
    MagneticChanged(bool),
    DownloadSourceChanged(i32),
    DownloadBaseEdited(String),
    ServerEnabledChanged(bool),
    ChatGptConnect { binary: String, id: String, key: RuntimeKey, headless: bool },
    GroqSave(RuntimeKey),
    GroqTest,
    GroqTestFinished(Result<(), String>),
    GroqLanguage(bool),
    ChatGptDisconnect,
    ChatGptLink(i32),
    /// The address half of where the server listens; the port is its own
    /// field, so a person types "127.0.0.1" and "7420" and never a colon.
    ServerHostEdited(String),
    ServerPortEdited(i32),
    ServerTokenEdited(String),
    ServerTokenGenerated,
    /// Make this the model the engine uses.
    ModelActivated(String),
    ModelDownload(String),
    ModelCancel(String),
    ModelRemove(String),
    /// A download's worker reporting where it is.
    ModelProgress {
        id: String,
        /// Megabytes so far.
        fetched: f32,
        /// Megabytes in all, when the server said.
        total: Option<f32>,
        unpacking: bool,
    },
    /// A download's worker is done: the model on disk, or why not.
    ModelFinished {
        id: String,
        result: Result<(), String>,
    },
    /// The Version page asks GitHub for the releases.
    CheckUpdates,
    /// The releases, newest first, or why they could not be had.
    UpdatesFetched(Result<Vec<Release>, String>),
    /// A release picked from the Version page's list.
    VersionChosen(i32),
    /// Put the picked release in this one's place.
    InstallVersion,
    InstallCancel,
    /// The switch's worker reporting its download, in megabytes.
    InstallProgress {
        fetched: f32,
        total: f32,
    },
    /// The switch's worker is done: what it did, or why not.
    InstallFinished {
        version: Version,
        result: Result<Installed, String>,
    },
}

/// The Version page's index in the column of pages.
const VERSION_PAGE: i32 = 6;
/// The Shortcuts page's index, which the launch screen's Keyboard
/// shortcuts card opens the sheet on.
pub const SHORTCUTS_PAGE: i32 = 7;

/// One downloadable model, as the settings sheet shows it.
#[derive(Clone, Debug)]
pub struct ModelState {
    pub id: String,
    pub name: String,
    pub note: String,
    pub megabytes: f32,
    pub accuracy: i32,
    pub installed: bool,
    pub active: bool,
    /// Megabytes fetched so far while a download runs.
    pub fetched: Option<f32>,
    pub unpacking: bool,
}

impl ModelState {
    /// The model as one row of the sheet's list.
    fn row(&self) -> ModelData {
        let total = self.megabytes;
        let fetched = self.fetched.unwrap_or(0.0);
        ModelData {
            id: self.id.as_str().into(),
            name: self.name.as_str().into(),
            note: self.note.as_str().into(),
            size: format!("{total:.0} MB").into(),
            accuracy: self.accuracy,
            installed: self.installed,
            active: self.active && self.installed,
            downloading: self.fetched.is_some(),
            progress: if total > 0.0 {
                // Until the digest and atomic rename have completed, do not
                // claim 100% installation in the UI.
                (fetched / total).min(0.999)
            } else {
                0.0
            },
            transferred: if self.unpacking {
                t("settings.unpacking").into()
            } else {
                format!(
                    "{} · {:.1}%",
                    tf(
                        "settings.mbOfMb",
                        &[&format!("{fetched:.1}"), &format!("{total:.1}")],
                    ),
                    if total > 0.0 { (fetched / total * 100.0).clamp(0.0, 99.9) } else { 0.0 }
                )
                .into()
            },
            eta: SharedString::new(),
        }
    }
}

/// The models of a kind that are on disk, in the settings' order: the
/// rows of a sheet's model list.
pub fn installed(models: &[ModelState]) -> Vec<&ModelState> {
    models.iter().filter(|model| model.installed).collect()
}

/// A runtime key is secret. Settings messages may be logged; this
/// wrapper deliberately never formats the underlying secret.
#[derive(Clone)]
pub struct RuntimeKey(pub String);

#[cfg(test)]
#[test]
fn runtime_key_is_redacted_in_debug() {
    assert_eq!(format!("{:?}", RuntimeKey("test-secret".into())), "[redacted]");
}

impl std::fmt::Debug for RuntimeKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[redacted]")
    }
}

/// The settings sheet's state.
#[derive(Default)]
pub struct SettingsPane {
    pub open: bool,
    pub tab: i32,
    /// The Shortcuts page's row listening for its next key: the action
    /// that key will bind to. None when none is — and when the sheet
    /// closes under a listening row, so a key pressed in the editor
    /// afterwards dispatches rather than binding.
    pub capturing: Option<String>,
    pub language: usize,
    /// The switch that keeps the playhead inside the content.
    pub playhead_stops: bool,
    /// Index into `SourcePreference::ALL`: where model downloads look first.
    pub download_source: usize,
    /// The base URL of a custom download source.
    pub download_base: String,
    /// Why the server is not running when the switch is on: the bind that
    /// failed. Empty while it runs, or is off.
    pub server_error: String,
    /// Session-only, explicit permission for the active GUI project.
    live_enabled: bool,
    live_grant: Option<Arc<AtomicU64>>,
    live_edit: bool,
    tunnel_error: String,
    /// The transcriber models, installed or not.
    pub transcribers: Vec<ModelState>,
    groq_configured: bool,
    groq_testing: bool,
    groq_status: String,
    /// The voice models, installed or not.
    pub voices: Vec<ModelState>,
    /// The Version page's list: the stable releases from 0.2.5 on, newest
    /// first, once GitHub has been asked.
    pub releases: Vec<Release>,
    /// Which of `releases` the page's dropdown shows.
    pub version_choice: usize,
    /// What the Version page says under the version: looking, up to date,
    /// a newer release, or why it could not look.
    pub update_status: String,
    /// GitHub has been asked and has not answered yet.
    pub checking: bool,
    /// GitHub has answered this run: the page asks once when it is opened,
    /// and again only when the button is pressed.
    checked: bool,
    /// A switch in flight: megabytes fetched, and megabytes in all once
    /// the server has said.
    install: Option<(f32, f32)>,
    /// The running switch's stop flag.
    install_cancel: Arc<AtomicBool>,
}

/// Normalize saved Automation choices without coupling local permissions to
/// a ChatGPT connection. A disabled or non-loopback server cannot have a live
/// grant; reconnect must never create permission that was not saved.
fn restore_automation_preferences(prefs: &mut prefs::Preferences, saved_headless: bool) -> bool {
    // One master switch, persisted as the user left it: on stays on
    // across restarts, off stays off. The saved server flag is the
    // single source of truth; live access/edit derive from it on
    // loopback instead of a partial saved state forcing all off.
    let previous = (prefs.server.enabled, prefs.remember_live_access,
        prefs.remember_live_edit, prefs.reconnect_chatgpt_live);
    let local = prefs.server.listen.trim()
        .parse::<std::net::SocketAddr>().is_ok_and(|address| address.ip().is_loopback());
    let master = prefs.server.enabled && local;
    prefs.remember_live_access = master;
    prefs.remember_live_edit = master;
    prefs.reconnect_chatgpt_live &= master && !saved_headless;
    previous != (prefs.server.enabled, prefs.remember_live_access,
        prefs.remember_live_edit, prefs.reconnect_chatgpt_live)
}

impl SettingsPane {
    /// Applies one message. The studio is the rest of the window; while
    /// this runs the studio's copy of the pane is a blank it must not read.
    pub fn update(&mut self, msg: SettingsMsg, studio: &mut Studio) {
        match msg {
            SettingsMsg::Restore => {
                self.language = studio
                    .languages
                    .iter()
                    .position(|language| {
                        Some(language.code.as_str()) == studio.prefs.locale.as_deref()
                    })
                    .unwrap_or(0);
                self.playhead_stops = studio.prefs.playhead_stops_at_end;
                // Not a choice: the app decodes on whatever hardware the
                // platform has, and a file the hardware will not take opens
                // in software (concat_media::hardware). Linux has no default
                // device, so there this is software as before.
                concat_media::set_hardware_decode(true);
                self.download_source = Self::download_source(studio).0;
                self.download_base = studio.prefs.download_base.clone().unwrap_or_default();
                Self::apply_download_source(studio);
                // Local automation is independent of the optional ChatGPT tunnel.
                // Restore the user's saved permissions, never infer edit access
                // from the tunnel profile or reconnect flag.
                if restore_automation_preferences(&mut studio.prefs, studio.host.chatgpt_tunnel.saved_headless()) {
                    studio.prefs.save(&studio.host.dirs);
                }
                self.live_enabled = studio.prefs.remember_live_access;
                self.apply_server(studio);
                if studio.prefs.reconnect_chatgpt_live && self.live_grant.is_some() {
                    let binary = studio.host.chatgpt_tunnel.saved_binary();
                    let id = studio.host.chatgpt_tunnel.saved_id().to_owned();
                    if !id.is_empty() {
                        self.connect_chatgpt(studio, binary, id, String::new(), false, false);
                    }
                }
                self.refresh(studio);
            }
            SettingsMsg::Open => {
                // Application settings are available only on the main Home screen.
                if studio.on_start && !studio.cb_home {
                    self.refresh(studio);
                    self.open = true;
                }
            }
            SettingsMsg::Close => {
                // A row left listening when the sheet goes would take
                // the next key anywhere in the window; it is put down
                // with the sheet.
                self.capturing = None;
                self.open = false;
            }
            SettingsMsg::PageChanged(index) => {
                self.tab = index;
                // The Version page looks for the releases the first time it
                // is opened in a run, so it has something to say and to list
                // without a press; the button looks again.
                if index == VERSION_PAGE && !self.checked {
                    self.check_updates();
                }
            }
            SettingsMsg::ShortcutCapture(id) => self.capturing = Some(id),
            SettingsMsg::ShortcutReset(id) => {
                self.capturing = None;
                let lost = keymap::reset(&mut studio.prefs, &id);
                studio.prefs.save(&studio.host.dirs);
                // The shipped chord came back off whoever was holding
                // it, and that row now has no key until it is reset.
                if let Some(lost) = lost {
                    studio.notify(&tf("shortcuts.unboundNow", &[&keymap::name(lost)]), false);
                }
            }
            SettingsMsg::ShortcutResetAll => {
                self.capturing = None;
                keymap::reset_all(&mut studio.prefs);
                studio.prefs.save(&studio.host.dirs);
            }
            SettingsMsg::ShowLog => {
                // The file this run is writing, when there is one, so the
                // manager opens with it selected; the folder when there is
                // not, which is still where the previous runs are.
                let target = concat_host::logs::current()
                    .map(std::path::Path::to_path_buf)
                    .unwrap_or_else(|| concat_host::logs::folder(&studio.host.dirs));
                if let Err(error) = platform::reveal(&target.to_string_lossy()) {
                    studio.notify(&i18n::tf("settings.couldNotShowLog", &[&error]), true);
                }
            }
            SettingsMsg::LanguageChanged(index) => {
                let index = index.max(0) as usize;
                if let Some(language) = studio.languages.get(index).cloned() {
                    self.language = index;
                    studio.prefs.locale = Some(language.code.clone());
                    // The words change on the publish that follows: Rust's
                    // on their way through `t`, the tree's through
                    // `I18n.lang`.
                    i18n::select(&language.code, &studio.host.dirs);
                }
                studio.prefs.save(&studio.host.dirs);
            }
            SettingsMsg::LogLevelChanged(index) => {
                let Some(level) = LOG_LEVELS.get(index.max(0) as usize) else {
                    return;
                };
                studio.prefs.log_level = Some(concat_host::logs::level_name(*level).to_owned());
                studio.prefs.save(&studio.host.dirs);
                // Applied now, whatever the environment said: a person at
                // the sheet is asking for this run too.
                concat_host::logs::set_level(*level);
            }
            SettingsMsg::PlayheadStopsChanged(on) => {
                self.playhead_stops = on;
                studio.prefs.playhead_stops_at_end = on;
                studio.prefs.save(&studio.host.dirs);
                // A playhead already out past the end comes back in when
                // the switch goes on; seek does the clamp.
                let at = studio.playhead;
                studio.seek(at);
            }
            SettingsMsg::ProxiesChanged(on) => {
                studio.prefs.proxies = on;
                studio.prefs.save(&studio.host.dirs);
                // On, the media already in the project gets its proxies
                // straight away (refresh_art's stamp holds the switch);
                // off, playback reads the files from the next frame.
            }
            SettingsMsg::GpuChanged(on) => {
                studio.prefs.software_gpu = !on;
                studio.prefs.save(&studio.host.dirs);
                studio.notify(&t("settings.gpuNextStart"), false);
            }
            SettingsMsg::MagneticChanged(on) => {
                studio.apply(concat_project::Command::SetTimelineMagnetic { enabled: on });
                studio.prefs.magnetic = on;
                studio.prefs.save(&studio.host.dirs);
            }
            SettingsMsg::DownloadSourceChanged(index) => {
                let index = (index.max(0) as usize).min(SourcePreference::ALL.len() - 1);
                self.download_source = index;
                studio.prefs.download_source = Some(SourcePreference::ALL[index].name().to_owned());
                studio.prefs.save(&studio.host.dirs);
                Self::apply_download_source(studio);
            }
            SettingsMsg::DownloadBaseEdited(text) => {
                let base = text.trim().to_owned();
                self.download_base = base.clone();
                studio.prefs.download_base = (!base.is_empty()).then_some(base);
                studio.prefs.save(&studio.host.dirs);
                Self::apply_download_source(studio);
            }
            // The one master switch: on starts the server with local
            // live access and live edits together; off revokes and
            // stops all three. Muse and ChatGPT share this grant.
            SettingsMsg::ServerEnabledChanged(on) => {
                if on {
                    studio.prefs.server.enabled = true;
                    self.live_enabled = true;
                    studio.prefs.remember_live_access = true;
                    studio.prefs.remember_live_edit = true;
                } else {
                    self.revoke_remembered_live(studio);
                    studio.prefs.server.enabled = false;
                }
                studio.prefs.save(&studio.host.dirs);
                self.apply_server(studio);
            }
            SettingsMsg::ChatGptConnect { binary, id, key, headless } => {
                self.connect_chatgpt(studio, binary, id, key.0, headless, true);
            }
            SettingsMsg::GroqSave(key) => {
                if self.groq_testing { return; }
                match concat_speech::groq::save_key(key.0.trim()) {
                    Ok(()) => { self.groq_configured = true; self.groq_status = "API key saved securely. Test connection before use.".into(); }
                    Err(error) => { self.groq_status = error; }
                }
            }
            SettingsMsg::GroqTest => {
                if self.groq_testing { return; }
                self.groq_testing = true;
                self.groq_status = "Checking Groq connection…".into();
                spawn(concat_speech::groq::test_connection, |studio, _, _, result| {
                    studio.handle(Msg::Settings(SettingsMsg::GroqTestFinished(result)));
                });
            }
            SettingsMsg::GroqTestFinished(result) => {
                self.groq_testing = false;
                self.groq_status = match result { Ok(()) => "Groq connected — Whisper Large V3 Turbo available".into(), Err(error) => error };
            }
            SettingsMsg::GroqLanguage(auto) => {
                studio.prefs.groq_auto_language = auto;
                studio.prefs.save(&studio.host.dirs);
            }
            SettingsMsg::ChatGptDisconnect => {
                // Revoke the live grant before stopping the tunnel; a stale
                // MCP child must not be able to commit another edit. The
                // grant is shared, so the master switch goes off with it.
                self.revoke_remembered_live(studio);
                studio.prefs.server.enabled = false;
                studio.prefs.save(&studio.host.dirs);
                studio.host.chatgpt_tunnel.disconnect();
                self.tunnel_error.clear();
                self.apply_server(studio);
            }
            SettingsMsg::ChatGptLink(action) => {
                let url = match action {
                    0 => "https://github.com/openai/tunnel-client/releases/latest",
                    1 => "https://platform.openai.com/settings/organization/tunnels",
                    _ => return,
                };
                if let Err(error) = platform::open_link(url) {
                    self.tunnel_error = error;
                }
            }
            SettingsMsg::ServerHostEdited(text) => {
                self.revoke_remembered_live(studio);
                let (_, port) = split_listen(&studio.prefs.server.listen);
                studio.prefs.server.listen = join_listen(&text, port);
                studio.prefs.save(&studio.host.dirs);
                if studio.prefs.server.enabled {
                    // Master switch is still on: the new endpoint gets
                    // the same all-on grant, not a silent downgrade.
                    self.live_enabled = true;
                    studio.prefs.remember_live_access = true;
                    studio.prefs.remember_live_edit = true;
                    studio.prefs.save(&studio.host.dirs);
                }
                self.apply_server(studio);
            }
            SettingsMsg::ServerPortEdited(port) => {
                self.revoke_remembered_live(studio);
                let (host, _) = split_listen(&studio.prefs.server.listen);
                studio.prefs.server.listen = join_listen(&host, port.clamp(0, 65535) as u16);
                studio.prefs.save(&studio.host.dirs);
                if studio.prefs.server.enabled {
                    // Master switch is still on: the new endpoint gets
                    // the same all-on grant, not a silent downgrade.
                    self.live_enabled = true;
                    studio.prefs.remember_live_access = true;
                    studio.prefs.remember_live_edit = true;
                    studio.prefs.save(&studio.host.dirs);
                }
                self.apply_server(studio);
            }
            SettingsMsg::ServerTokenEdited(text) => {
                self.revoke_remembered_live(studio);
                studio.prefs.server.token = text.trim().to_owned();
                studio.prefs.save(&studio.host.dirs);
                if studio.prefs.server.enabled {
                    // Master switch is still on: the new endpoint gets
                    // the same all-on grant, not a silent downgrade.
                    self.live_enabled = true;
                    studio.prefs.remember_live_access = true;
                    studio.prefs.remember_live_edit = true;
                    studio.prefs.save(&studio.host.dirs);
                }
                self.apply_server(studio);
            }
            SettingsMsg::ServerTokenGenerated => {
                self.revoke_remembered_live(studio);
                studio.prefs.server.token = new_token();
                studio.prefs.save(&studio.host.dirs);
                if studio.prefs.server.enabled {
                    // Master switch is still on: the new endpoint gets
                    // the same all-on grant, not a silent downgrade.
                    self.live_enabled = true;
                    studio.prefs.remember_live_access = true;
                    studio.prefs.remember_live_edit = true;
                    studio.prefs.save(&studio.host.dirs);
                }
                self.apply_server(studio);
            }
            SettingsMsg::ModelActivated(id) => {
                if self.is_transcriber(&id) {
                    studio.prefs.transcriber_model = Some(id);
                } else {
                    studio.prefs.tts_model = Some(id);
                }
                studio.prefs.save(&studio.host.dirs);
                self.refresh(studio);
            }
            SettingsMsg::ModelDownload(id) => self.download(&id, studio),
            SettingsMsg::ModelCancel(id) => {
                if self.is_transcriber(&id) {
                    studio.host.transcriber.cancel_download();
                } else {
                    studio.host.speech.cancel_download();
                }
            }
            SettingsMsg::ModelRemove(id) => {
                let result = if self.is_transcriber(&id) {
                    studio.host.transcriber.delete_model(&studio.host.dirs, &id)
                } else {
                    studio.host.speech.delete_model(&studio.host.dirs, &id)
                };
                if let Err(error) = result {
                    studio.notify(&error, true);
                }
                self.refresh(studio);
            }
            SettingsMsg::ModelProgress {
                id,
                fetched,
                total,
                unpacking,
            } => {
                if let Some(model) = self.model_mut(&id) {
                    model.fetched = Some(fetched);
                    model.unpacking = unpacking;
                    if let Some(total) = total {
                        model.megabytes = total;
                    }
                }
            }
            SettingsMsg::ModelFinished { id, result } => {
                if let Some(model) = self.model_mut(&id) {
                    model.fetched = None;
                    model.unpacking = false;
                }
                match result {
                    Ok(()) => {
                        studio.notify(&t("settings.modelReady"), false);
                        if self.is_transcriber(&id) && studio.prefs.transcriber_model.is_none() {
                            studio.prefs.transcriber_model = Some(id.clone());
                        } else if !self.is_transcriber(&id) && studio.prefs.tts_model.is_none() {
                            studio.prefs.tts_model = Some(id.clone());
                        }
                        studio.prefs.save(&studio.host.dirs);
                    }
                    Err(error) => studio.notify(&error, true),
                }
                self.refresh(studio);
            }
            SettingsMsg::CheckUpdates => self.check_updates(),
            SettingsMsg::UpdatesFetched(result) => {
                self.checking = false;
                match result {
                    Ok(releases) => {
                        self.checked = true;
                        let current = Version::current();
                        self.update_status = match updates::standing(current, &releases) {
                            Standing::Latest => tf("settings.upToDate", &[&current]),
                            Standing::Behind(newer) => {
                                tf("settings.updateAvailable", &[&newer, &current])
                            }
                            Standing::Ahead => tf("settings.aheadOfReleases", &[&current]),
                            Standing::NoReleases => t("settings.noReleasesYet"),
                        };
                        // The list starts on its newest release, which is
                        // the one most people opened the page for.
                        self.version_choice = 0;
                        self.releases = releases;
                    }
                    Err(error) => self.update_status = tf("settings.couldNotCheck", &[&error]),
                }
            }
            SettingsMsg::VersionChosen(index) => {
                self.version_choice =
                    (index.max(0) as usize).min(self.releases.len().saturating_sub(1));
            }
            SettingsMsg::InstallVersion => self.install_version(studio),
            SettingsMsg::InstallCancel => self.install_cancel.store(true, Ordering::Relaxed),
            SettingsMsg::InstallProgress { fetched, total } => {
                if self.install.is_some() {
                    self.install = Some((fetched, total));
                }
            }
            SettingsMsg::InstallFinished { version, result } => {
                self.install = None;
                match result {
                    Ok(Installed::InstallerRunning) => {
                        log::info!("update: the installer for {version} is running; closing");
                        studio.notify(&tf("settings.installerOpened", &[&version]), false);
                        quit_for_switch(|| {});
                    }
                    Ok(Installed::Replaced) => {
                        // The bundle on disk is already the new build; what
                        // is left is to start it, and that waits on the
                        // project being saved.
                        log::info!("update: {version} is in place; starting it");
                        studio.notify(&tf("settings.versionInstalled", &[&version]), false);
                        quit_for_switch(|| {
                            if let Err(error) = updates::relaunch() {
                                log::warn!("update: could not arrange the start: {error}");
                            }
                        });
                    }
                    Ok(Installed::Opened) => {
                        studio.notify(&tf("settings.packageOpened", &[&version]), false);
                    }
                    // A cancel is a choice, not a failure worth a toast.
                    Err(_) if self.install_cancel.load(Ordering::Relaxed) => {}
                    Err(error) => {
                        log::warn!("update: {version} could not be installed: {error}");
                        studio.notify(&tf("settings.couldNotInstall", &[&version, &error]), true);
                    }
                }
            }
        }
    }

    /// Asks GitHub for the releases on a worker; the answer comes back as
    /// [`SettingsMsg::UpdatesFetched`].
    fn check_updates(&mut self) {
        if self.checking {
            return;
        }
        self.checking = true;
        self.update_status = t("settings.checkingForUpdates");
        spawn(updates::fetch_releases, |studio, _, _, result| {
            studio.handle(Msg::Settings(SettingsMsg::UpdatesFetched(result)));
        });
    }

    /// Fetches the chosen release's package for this machine on a worker,
    /// checks it against the release's digest, and puts it in place. The
    /// download reports as [`SettingsMsg::InstallProgress`] and the whole
    /// ends as [`SettingsMsg::InstallFinished`].
    fn install_version(&mut self, studio: &mut Studio) {
        if self.install.is_some() {
            return;
        }
        let Some(release) = self.releases.get(self.version_choice).cloned() else {
            return;
        };
        let kind = match updates::installed_as() {
            Ok(kind) => kind,
            Err(why) => {
                studio.notify(&fixed_note(why), true);
                return;
            }
        };
        let cancel = Arc::new(AtomicBool::new(false));
        self.install_cancel = Arc::clone(&cancel);
        self.install = Some((0.0, 0.0));
        let folder = updates::folder(&studio.host.dirs);
        let version = release.version;
        log::info!(
            "update: switching to {version} by its {} package",
            kind.key()
        );
        spawn(
            move || {
                let result = updates::fetch_package(&release, kind)
                    .and_then(|package| {
                        let mut report = |received: u64, total: u64| {
                            let msg = SettingsMsg::InstallProgress {
                                fetched: received as f32 / 1_000_000.0,
                                total: total as f32 / 1_000_000.0,
                            };
                            on_ui(move |studio, _, _| studio.handle(Msg::Settings(msg)));
                        };
                        updates::download_package(&package, &folder, &cancel, &mut report)
                    })
                    .and_then(|path| updates::install(&path, kind));
                (version, result)
            },
            |studio, _, _, (version, result)| {
                studio.handle(Msg::Settings(SettingsMsg::InstallFinished {
                    version,
                    result,
                }));
            },
        );
    }

    /// The Version page's list: each release's number.
    pub fn version_rows(&self) -> Vec<SharedString> {
        self.releases
            .iter()
            .map(|release| release.version.to_string().into())
            .collect()
    }

    /// Beside each release: the day it came out, or that it is this one.
    pub fn version_details(&self) -> Vec<SharedString> {
        let current = Version::current();
        self.releases
            .iter()
            .map(|release| {
                if release.version == current {
                    t("settings.thisVersion").into()
                } else {
                    release.published.as_str().into()
                }
            })
            .collect()
    }

    /// The remembered download source: its place in the menu, and itself.
    pub fn download_source(studio: &Studio) -> (usize, SourcePreference) {
        let preference =
            SourcePreference::parse(studio.prefs.download_source.as_deref().unwrap_or_default());
        let index = SourcePreference::ALL
            .iter()
            .position(|candidate| *candidate == preference)
            .unwrap_or(0);
        (index, preference)
    }

    /// Tells the downloaders where to look first, from the preferences.
    fn apply_download_source(studio: &Studio) {
        let (_, preference) = Self::download_source(studio);
        concat_host::models::set_preference(
            preference,
            studio.prefs.download_base.as_deref().unwrap_or_default(),
        );
    }

    /// Starts or stops the API's server to match the preferences. A server
    /// already running is stopped first, so an edited address or token
    /// takes effect; a bind that fails turns the switch back off and says
    /// why on the page.
    fn revoke_remembered_live(&mut self, studio: &mut Studio) {
        if let Some(grant) = self.live_grant.as_ref() {
            crate::host::set_live_access(grant, crate::host::LIVE_REVOKED);
        }
        self.live_enabled = false;
        self.live_edit = false;
        studio.prefs.remember_live_access = false;
        studio.prefs.remember_live_edit = false;
        studio.prefs.reconnect_chatgpt_live = false;
    }

    fn connect_chatgpt(&mut self, studio: &mut Studio, binary: String, id: String, key: String, headless: bool, explicit: bool) {
        self.tunnel_error.clear();
        if studio.host.chatgpt_tunnel.status().active {
            // Only a deliberate selection of the opposite mode may replace
            // an active connection. Reuse the saved profile, not edited fields.
            if !explicit || studio.host.chatgpt_tunnel.saved_headless() == headless { return; }
            if !headless && !studio.prefs.server.listen.trim().parse::<std::net::SocketAddr>()
                .is_ok_and(|address| address.ip().is_loopback()) {
                self.tunnel_error = "Live ChatGPT requires loopback Automation".into();
                return;
            }
            let binary = studio.host.chatgpt_tunnel.saved_binary();
            let id = studio.host.chatgpt_tunnel.saved_id().to_owned();
            if let Some(grant) = self.live_grant.as_ref() {
                crate::host::set_live_access(grant, crate::host::LIVE_REVOKED);
            }
            self.revoke_remembered_live(studio);
            studio.prefs.save(&studio.host.dirs);
            let stopped = studio.host.chatgpt_tunnel.stop_for_switch();
            self.apply_server(studio);
            if let Err(error) = stopped {
                self.tunnel_error = error;
                return;
            }
            self.connect_chatgpt(studio, binary, id, String::new(), headless, true);
            return;
        }
        if headless {
            // Revoke before starting Headless, even if the new launch fails.
            // Shared grant: the master switch goes off with it.
            self.revoke_remembered_live(studio);
            studio.prefs.server.enabled = false;
            studio.prefs.save(&studio.host.dirs);
            self.apply_server(studio);
            if let Err(error) = studio.host.chatgpt_tunnel.start_detached(&binary, &id, key) {
                self.tunnel_error = error;
            }
            return;
        }
        if explicit {
            let local = studio.prefs.server.listen.trim().parse::<std::net::SocketAddr>()
                .is_ok_and(|address| address.ip().is_loopback());
            if !local { self.tunnel_error = "Live ChatGPT requires loopback Automation".into(); return; }
            // Never carry an old edit grant into a new credential/connection.
            self.revoke_remembered_live(studio);
            studio.prefs.server.enabled = true;
            self.live_enabled = true;
            // Connect itself is the explicit grant; persist only after successful start.
            self.apply_server(studio);
        }
        let result = (|| {
            let server = studio.host.server.as_ref().ok_or("Local Automation is not running")?;
            let address = server.json_addr().ok_or("Local Automation is not listening")?;
            let token = server.token().to_owned();
            let grant = self.live_grant.clone().ok_or("Live AI permission is unavailable")?;
            let dir = studio.host.dirs.config.clone();
            studio.host.chatgpt_tunnel.start(&binary, &id, key, address, &token, &dir, grant.clone())?;
            // An explicit Live connection grants editing. A restarted
            // connection must retain the previously selected read/edit level.
            if explicit {
                crate::host::set_live_access(&grant, crate::host::LIVE_EDIT);
                self.live_edit = true;
                studio.prefs.remember_live_access = true;
                studio.prefs.remember_live_edit = true;
            }
            studio.prefs.reconnect_chatgpt_live = true;
            studio.prefs.save(&studio.host.dirs);
            Ok::<(), String>(())
        })();
        if let Err(error) = result {
            self.revoke_remembered_live(studio);
            studio.prefs.server.enabled = false;
            studio.prefs.save(&studio.host.dirs);
            self.apply_server(studio);
            self.tunnel_error = error;
        }
    }

    fn apply_server(&mut self, studio: &mut Studio) {
        if let Some(grant) = self.live_grant.take() {
            crate::host::set_live_access(&grant, crate::host::LIVE_REVOKED);
        }
        self.live_edit = false;
        // Every change to the local endpoint invalidates its tunnel.
        studio.host.chatgpt_tunnel.stop();
        self.tunnel_error.clear();
        // Detached: the address is free again when this returns, and a
        // call or an export the old server was in the middle of is
        // cancelled and finished off the event loop, not waited for on it.
        if let Some(server) = studio.host.server.take() {
            server.stop_detached();
        }
        self.server_error.clear();
        let exporter = studio.host.exporter.clone();
        let open_projects = studio.host.open_projects.clone();
        let dirs = studio.host.dirs.clone();
        let prefs = &studio.prefs.server;
        if !prefs.enabled {
            self.live_enabled = false;
            return;
        }
        // A token being typed is weak until it is long enough; the switch
        // stays on and the server waits for it, rather than the switch
        // flipping off at the first keystroke.
        if !prefs.token.is_empty() && concat_server::check_token(&prefs.token).is_err() {
            self.server_error = tf("settings.tokenTooWeak", &[&concat_server::MIN_TOKEN_CHARS]);
            return;
        }
        let started = prefs
            .listen
            .trim()
            .parse::<std::net::SocketAddr>()
            .map_err(|_| tf("settings.notAnAddress", &[&prefs.listen]))
            .and_then(|address| {
                self.live_enabled &= address.ip().is_loopback();
                self.live_edit = self.live_enabled && studio.prefs.remember_live_edit;
                let grant = self.live_enabled.then(|| Arc::new(AtomicU64::new(
                    if self.live_edit { crate::host::LIVE_EDIT } else { crate::host::LIVE_READ })));
                self.live_grant = grant.clone();
                let config = concat_server::Config {
                    json: Some(address),
                    token: Some(prefs.token.clone()).filter(|token| !token.is_empty()),
                    // Where `concat --mcp`, started by an agent, finds this
                    // server rather than opening projects behind its back.
                    discovery: Some(concat_server::discovery::path_in(&dirs.config)),
                    ..concat_server::Config::default()
                };
                // The window's export slot and its register of open
                // projects, so one export at a time holds across the two
                // and a caller never edits the project on screen.
                concat_server::Server::start(config, move |events| {
                    let mut api = concat_api::Api::new(events)?;
                    api.share_exporter(exporter);
                    api.share_open_projects(open_projects);
                    if let Some(grant) = grant {
                        api.enable_live(move |request| crate::host::live_request(request, grant.clone()));
                    }
                    Ok(api)
                })
            });
        match started {
            Ok(server) => studio.host.server = Some(server),
            Err(error) => {
                self.live_enabled = false;
                if let Some(grant) = self.live_grant.take() {
                    crate::host::set_live_access(&grant, crate::host::LIVE_REVOKED);
                }
                // A failed start (port busy, duplicate instance) must
                // not persist the master switch off: the user's saved
                // on/off choice survives to the next restart.
                self.server_error = error.clone();
                studio.notify(&error, true);
            }
        }
    }

    /// What the Automation page says under the switch.
    fn server_status(&self, studio: &Studio) -> String {
        match &studio.host.server {
            Some(server) => {
                let address = server
                    .json_addr()
                    .map(|address| address.to_string())
                    .unwrap_or_default();
                tf(
                    "settings.listeningOnConnected",
                    &[&address, &server.connections()],
                )
            }
            None if !self.server_error.is_empty() => self.server_error.clone(),
            None => t("settings.off"),
        }
    }

    /// The two model lists, from what is on disk. A download in flight
    /// keeps its progress across the rebuild.
    fn refresh(&mut self, studio: &mut Studio) {
        let dirs = &studio.host.dirs;
        let downloading: HashMap<String, (Option<f32>, bool)> = self
            .transcribers
            .iter()
            .chain(self.voices.iter())
            .filter(|model| model.fetched.is_some())
            .map(|model| (model.id.clone(), (model.fetched, model.unpacking)))
            .collect();
        // Desktop transcription is cloud-only. Speech/TTS model handling stays intact.
        self.transcribers.clear();
        self.groq_configured = concat_speech::groq::configured();
        let chosen_voice = studio.prefs.tts_model.clone();
        if let Ok(status) = concat_speech::Speech::status(dirs) {
            studio.speech.speakers = status.voices.clone();
            self.voices = status
                .models
                .iter()
                .map(|model| {
                    let (fetched, unpacking) =
                        downloading.get(&model.id).copied().unwrap_or((None, false));
                    ModelState {
                        id: model.id.clone(),
                        name: model.label.clone(),
                        note: model.blurb.clone(),
                        megabytes: model.size_bytes as f32 / 1_000_000.0,
                        accuracy: if model.id.contains("int8") { 4 } else { 5 },
                        installed: model.downloaded,
                        active: chosen_voice.as_deref() == Some(model.id.as_str()),
                        fetched,
                        unpacking,
                    }
                })
                .collect();
        }
        // An engine with nothing chosen falls back to whatever is installed,
        // rather than silently having no model at all.
        for list in [&mut self.transcribers, &mut self.voices] {
            if !list.iter().any(|model| model.active && model.installed)
                && let Some(first) = list.iter_mut().find(|model| model.installed)
            {
                first.active = true;
            }
        }
    }

    fn is_transcriber(&self, id: &str) -> bool {
        self.transcribers.iter().any(|model| model.id == id)
    }

    fn model_mut(&mut self, id: &str) -> Option<&mut ModelState> {
        self.transcribers
            .iter_mut()
            .chain(self.voices.iter_mut())
            .find(|model| model.id == id)
    }

    /// Starts a download on a worker. Its reports come back as messages.
    fn download(&mut self, id: &str, studio: &Studio) {
        let transcriber = self.is_transcriber(id);
        let Some(model) = self.model_mut(id) else {
            return;
        };
        if model.installed || model.fetched.is_some() {
            return;
        }
        model.fetched = Some(0.0);
        let id = id.to_owned();
        let dirs = studio.host.dirs.clone();
        let whisper = Arc::clone(&studio.host.transcriber);
        let kokoro = Arc::clone(&studio.host.speech);
        spawn(
            move || {
                let report = |progress: concat_speech::DownloadProgress| {
                    let msg = SettingsMsg::ModelProgress {
                        id: progress.id,
                        fetched: progress.received as f32 / 1_000_000.0,
                        total: (progress.total > 0).then(|| progress.total as f32 / 1_000_000.0),
                        unpacking: progress.unpacking,
                    };
                    on_ui(move |studio, _, _| studio.handle(Msg::Settings(msg)));
                };
                let result = if transcriber {
                    whisper.download_model(&dirs, &id, report)
                } else {
                    kokoro.download_model(&dirs, &id, report)
                };
                (id, result)
            },
            |studio, _, _, (id, result)| {
                studio.handle(Msg::Settings(SettingsMsg::ModelFinished { id, result }));
            },
        );
    }

    /// The transcriber list's rows.
    pub fn transcriber_rows(&self) -> Vec<ModelData> {
        self.transcribers.iter().map(ModelState::row).collect()
    }

    /// The voice list's rows.
    pub fn voice_rows(&self) -> Vec<ModelData> {
        self.voices.iter().map(ModelState::row).collect()
    }

    /// The sheet as Slint shows it.
    pub fn data(&self, studio: &Studio) -> SettingsData {
        let tunnel = studio.host.chatgpt_tunnel.status();
        SettingsData {
            open: self.open,
            tab: self.tab,
            groq_configured: self.groq_configured,
            groq_testing: self.groq_testing,
            groq_status: self.groq_status.as_str().into(),
            groq_auto_language: studio.prefs.groq_auto_language,
            // The keymap's rows as the page draws them: the chord each
            // action is on now, and whether that moved from the one it
            // ships on — which is the row's cue to offer its reset.
            shortcuts: ModelRc::from(Rc::new(VecModel::from(
                keymap::ACTIONS
                    .iter()
                    .map(|action| ShortcutData {
                        id: action.id.into(),
                        label: keymap::name(action.id).into(),
                        keys: keymap::bound(&studio.prefs, action.id)
                            .map(keymap::display)
                            .unwrap_or_default()
                            .into(),
                        custom: studio.prefs.keybinds.contains_key(action.id),
                    })
                    .collect::<Vec<_>>(),
            ))),
            capturing: self.capturing.clone().unwrap_or_default().into(),
            language: self.language as i32,
            log_level: LOG_LEVELS
                .iter()
                .position(|level| *level == log::max_level())
                .unwrap_or(2) as i32,
            playhead_stops: self.playhead_stops,
            proxies: studio.prefs.proxies,
            gpu: !studio.prefs.software_gpu,
            gpu_switchable: cfg!(any(windows, target_os = "linux")),
            magnetic: studio.magnetic(),
            download_source: self.download_source as i32,
            download_base: self.download_base.as_str().into(),
            server_enabled: studio.prefs.server.enabled,
            tunnel_supported: cfg!(windows),
            tunnel_binary: studio.host.chatgpt_tunnel.saved_binary().into(),
            tunnel_id: studio.host.chatgpt_tunnel.saved_id().into(),
            tunnel_key_saved: studio.host.chatgpt_tunnel.has_saved_key(),
            tunnel_headless: studio.host.chatgpt_tunnel.saved_headless(),
            tunnel_active: tunnel.active,
            tunnel_ready: tunnel.ready,
            tunnel_status: if self.tunnel_error.is_empty() {
                let message = tunnel.message;
                if message.is_empty() { "Disconnected".into() } else { message.into() }
            } else { self.tunnel_error.as_str().into() },
            server_host: split_listen(&studio.prefs.server.listen).0.into(),
            server_port: i32::from(split_listen(&studio.prefs.server.listen).1),
            server_token: match &studio.host.server {
                // A token the server minted for itself is shown where a
                // chosen one would be typed: it is how a caller gets in.
                Some(server) if studio.prefs.server.token.is_empty() => server.token().into(),
                _ => studio.prefs.server.token.as_str().into(),
            },
            server_status: self.server_status(studio).into(),
            server_state: match &studio.host.server {
                Some(_) => 1,
                None if !self.server_error.is_empty() => 2,
                None => 0,
            },
            server_local: is_loopback(&split_listen(&studio.prefs.server.listen).0),
            disk: {
                let on_disk: Vec<&ModelState> = installed(&self.transcribers)
                    .into_iter()
                    .chain(installed(&self.voices))
                    .collect();
                let megabytes: f32 = on_disk.iter().map(|model| model.megabytes).sum();
                tf(
                    "settings.installedMbOnDisk",
                    &[&on_disk.len(), &format!("{megabytes:.0}")],
                )
                .into()
            },
            version: env!("CARGO_PKG_VERSION").into(),
            update_status: self.update_status.as_str().into(),
            checking: self.checking,
            version_choice: self.version_choice as i32,
            installing: self.install.is_some(),
            install_progress: match self.install {
                Some((fetched, total)) if total > 0.0 => (fetched / total).min(1.0),
                _ => 0.0,
            },
            install_transferred: match self.install {
                Some((fetched, total)) if total > 0.0 => tf(
                    "settings.mbOfMb",
                    &[&format!("{fetched:.0}"), &format!("{total:.0}")],
                ),
                Some(_) => tf(
                    "settings.downloadingVersion",
                    &[&self
                        .releases
                        .get(self.version_choice)
                        .map(|release| release.version.to_string())
                        .unwrap_or_default()],
                ),
                None => String::new(),
            }
            .into(),
            can_install: self.install.is_none()
                && !self.releases.is_empty()
                && updates::installed_as().is_ok(),
            install_note: updates::installed_as()
                .err()
                .map(fixed_note)
                .unwrap_or_default()
                .into(),
        }
    }
}

/// Why the Install button is off, in words.
fn fixed_note(why: Fixed) -> String {
    match why {
        Fixed::Flatpak => t("settings.fromFlatpak"),
        Fixed::Store => t("settings.fromStore"),
        Fixed::NotFromPackage => t("settings.notFromPackage"),
    }
}

/// Saves and closes the project, then quits - running `after`, the start of
/// a build already replaced on disk, only once the project has been written.
///
/// A switch is only worth making if the save lands first. The relaunch of a
/// replaced build used to be scheduled before the save, so a save that then
/// failed started the new build over a window that still held the old
/// session. Now a failed save starts nothing and quits nothing: the window
/// stays up with `close_project`'s reason, and the bundle already on disk
/// can be started by hand.
fn quit_for_switch(after: impl FnOnce() + Send + 'static) {
    on_ui(move |studio, app, models| {
        log::info!("close: quitting for a version switch");
        let outcome = close_window(
            || studio.close_project(),
            || {
                after();
                slint::ComponentHandle::window(app).hide().ok();
                slint::quit_event_loop().ok();
            },
        );
        if let Err(error) = outcome {
            log::warn!("close: not switching, project could not be saved: {error}");
            studio.offer_quit_without_saving(error);
            studio.refresh_art();
            studio.publish(app, models);
        }
    });
}

/// A fresh token: 128 bits from the OS's randomness, as the standard
/// library hands it out through its hasher's seed, spelled in hex.
/// The log level row's choices, in the order the sheet lists them:
/// errors only, warnings, normal, debug, everything.
/// https://github.com/jub0t/Concat/issues/223
const LOG_LEVELS: [log::LevelFilter; 5] = [
    log::LevelFilter::Error,
    log::LevelFilter::Warn,
    log::LevelFilter::Info,
    log::LevelFilter::Debug,
    log::LevelFilter::Trace,
];

pub fn new_token() -> String {
    // The server's own minting, from the operating system's randomness.
    // The hasher's seed below is the fallback for a platform where that
    // fails, which none the app ships on does.
    if let Ok(token) = concat_server::mint_token() {
        return token;
    }
    use std::hash::{BuildHasher, Hasher};
    let word = |salt: u64| {
        let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
        hasher.write_u64(salt);
        hasher.finish()
    };
    format!("{:016x}{:016x}", word(1), word(2))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_token_is_thirty_two_hex_digits_and_never_the_same_twice() {
        let a = new_token();
        let b = new_token();
        assert_eq!(a.len(), 32);
        assert!(a.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[test]
    fn a_row_shows_the_download_as_a_fraction_of_the_whole() {
        let model = ModelState {
            id: "base".into(),
            name: "Base".into(),
            note: String::new(),
            megabytes: 200.0,
            accuracy: 3,
            installed: false,
            active: true,
            fetched: Some(50.0),
            unpacking: false,
        };
        let row = model.row();
        assert!(row.downloading);
        assert!(!row.active, "a model that is not installed is not active");
        assert!((row.progress - 0.25).abs() < 1e-6);
    }

    #[test]
    fn installed_keeps_the_settings_order() {
        let model = |id: &str, installed: bool| ModelState {
            id: id.into(),
            name: id.into(),
            note: String::new(),
            megabytes: 1.0,
            accuracy: 1,
            installed,
            active: false,
            fetched: None,
            unpacking: false,
        };
        let list = [model("a", true), model("b", false), model("c", true)];
        let ids: Vec<&str> = installed(&list).iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["a", "c"]);
    }
}

/// The listen address as its two halves: the host and the port. The
/// stored form is one string, "127.0.0.1:7420", because that is what the
/// server binds and the CLI takes; the sheet shows and edits the halves.
/// A bracketed IPv6 host keeps its brackets. An address with no port, or
/// a port that is not a number, gets the default port; an empty host gets
/// loopback.
/// Whether a listening host is this computer's alone: a loopback address
/// or "localhost". Anything else - 0.0.0.0, a LAN address, a name - can
/// be reached from the network, and the Automation page says so.
pub fn is_loopback(host: &str) -> bool {
    let host = host.trim().trim_start_matches('[').trim_end_matches(']');
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|address| address.is_loopback())
}

pub fn split_listen(listen: &str) -> (String, u16) {
    let (default_host, default_port) = match split_once_port(prefs::DEFAULT_LISTEN) {
        Some((host, Some(port))) => (host, port),
        _ => ("127.0.0.1", 7420),
    };
    let listen = listen.trim();
    // A host with a port that does not parse keeps the host: "host:" or
    // "host:abc" is a host and the default port, not a host of that name.
    let (host, port) = match split_once_port(listen) {
        Some((host, port)) => (host, port.unwrap_or(default_port)),
        None => (listen, default_port),
    };
    let host = host.trim();
    (
        if host.is_empty() {
            default_host.to_owned()
        } else {
            host.to_owned()
        },
        port,
    )
}

/// The host before the last colon and the port after it, when there is
/// such a place for a port: `None` for text with no colon or a bare IPv6
/// address, and a `None` port when what follows the colon is not one.
fn split_once_port(listen: &str) -> Option<(&str, Option<u16>)> {
    let (host, port) = listen.rsplit_once(':')?;
    // "::1" with no brackets is all colons; only a bracketed IPv6 host, or
    // a plain host, has a port after its last colon.
    if host.contains(':') && !host.ends_with(']') {
        return None;
    }
    Some((host, port.trim().parse().ok()))
}

/// The inverse of [`split_listen`]: the one string the server binds.
pub fn join_listen(host: &str, port: u16) -> String {
    let host = host.trim();
    let host = if host.is_empty() {
        split_listen(prefs::DEFAULT_LISTEN).0
    } else if host.contains(':') && !host.starts_with('[') {
        // A bare IPv6 address needs its brackets to take a port.
        format!("[{host}]")
    } else {
        host.to_owned()
    };
    format!("{host}:{port}")
}

#[cfg(test)]
mod listen_tests {
    use super::*;

    #[test]
    fn master_switch_migrates_saved_toggles_all_or_nothing() {
        // All three old toggles on: master stays on.
        let mut prefs = prefs::Preferences::default();
        prefs.server.enabled = true;
        prefs.remember_live_access = true;
        prefs.remember_live_edit = true;
        assert!(!restore_automation_preferences(&mut prefs, false));
        assert!(prefs.server.enabled && prefs.remember_live_access && prefs.remember_live_edit);
        // The saved master flag wins: on stays on (live grant derives
        // from it), off stays off, whatever partial state was saved.
        for (enabled, access, edit) in [(true, false, false), (true, true, false),
                                        (false, true, true), (true, false, true)] {
            let mut prefs = prefs::Preferences::default();
            prefs.server.enabled = enabled;
            prefs.remember_live_access = access;
            prefs.remember_live_edit = edit;
            prefs.reconnect_chatgpt_live = true;
            restore_automation_preferences(&mut prefs, false);
            assert_eq!(prefs.server.enabled, enabled);
            assert_eq!(prefs.remember_live_access, enabled);
            assert_eq!(prefs.remember_live_edit, enabled);
            assert_eq!(prefs.reconnect_chatgpt_live, enabled);
        }
    }

    #[test]
    fn restored_reconnect_needs_master_on_and_live_mode() {
        let mut prefs = prefs::Preferences::default();
        prefs.server.enabled = true;
        prefs.remember_live_access = true;
        prefs.remember_live_edit = true;
        prefs.reconnect_chatgpt_live = true;
        assert!(!restore_automation_preferences(&mut prefs, false));
        assert!(prefs.reconnect_chatgpt_live);
        assert!(restore_automation_preferences(&mut prefs, true));
        assert!(!prefs.reconnect_chatgpt_live);
        assert!(prefs.server.enabled && prefs.remember_live_edit);
    }

    #[test]
    fn restored_master_requires_loopback_automation() {
        let mut prefs = prefs::Preferences::default();
        prefs.server.enabled = true;
        prefs.server.listen = "0.0.0.0:7420".into();
        prefs.remember_live_access = true;
        prefs.remember_live_edit = true;
        prefs.reconnect_chatgpt_live = true;
        assert!(restore_automation_preferences(&mut prefs, false));
        // Non-loopback keeps the saved server choice but no live grant.
        assert!(prefs.server.enabled && !prefs.remember_live_access
            && !prefs.remember_live_edit && !prefs.reconnect_chatgpt_live);
    }

    #[test]
    fn a_listen_address_splits_into_host_and_port_and_joins_back() {
        assert_eq!(
            split_listen("127.0.0.1:7420"),
            ("127.0.0.1".to_owned(), 7420)
        );
        assert_eq!(split_listen("0.0.0.0:80"), ("0.0.0.0".to_owned(), 80));
        assert_eq!(split_listen("[::1]:7420"), ("[::1]".to_owned(), 7420));
        assert_eq!(
            split_listen("  10.0.0.5 : 9000 "),
            ("10.0.0.5".to_owned(), 9000)
        );
        assert_eq!(join_listen("127.0.0.1", 7420), "127.0.0.1:7420");
        assert_eq!(join_listen("[::1]", 1), "[::1]:1");
        assert_eq!(
            join_listen("::1", 7420),
            "[::1]:7420",
            "brackets are put on"
        );
        for listen in ["127.0.0.1:7420", "[::1]:7420", "0.0.0.0:65535"] {
            let (host, port) = split_listen(listen);
            assert_eq!(join_listen(&host, port), listen);
        }
    }

    /// The Automation page warns for any host past this computer.
    #[test]
    fn only_a_loopback_host_is_this_computer_alone() {
        for host in [
            "127.0.0.1",
            "127.0.0.2",
            "[::1]",
            "::1",
            "localhost",
            " LocalHost ",
        ] {
            assert!(is_loopback(host), "{host}");
        }
        for host in ["0.0.0.0", "192.168.1.9", "[::]", "example.com", ""] {
            assert!(!is_loopback(host), "{host}");
        }
    }

    #[test]
    fn a_missing_or_bad_half_gets_the_default() {
        assert_eq!(
            split_listen("192.168.1.9"),
            ("192.168.1.9".to_owned(), 7420)
        );
        assert_eq!(
            split_listen("192.168.1.9:"),
            ("192.168.1.9".to_owned(), 7420)
        );
        assert_eq!(
            split_listen("192.168.1.9:abc"),
            ("192.168.1.9".to_owned(), 7420)
        );
        assert_eq!(
            split_listen("192.168.1.9:70000"),
            ("192.168.1.9".to_owned(), 7420)
        );
        assert_eq!(split_listen(":9000"), ("127.0.0.1".to_owned(), 9000));
        assert_eq!(split_listen(""), ("127.0.0.1".to_owned(), 7420));
        assert_eq!(
            split_listen("::1"),
            ("::1".to_owned(), 7420),
            "bare IPv6 is a host"
        );
        assert_eq!(join_listen("", 9000), "127.0.0.1:9000");
    }
}
