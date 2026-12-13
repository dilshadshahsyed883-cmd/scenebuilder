// SPDX-License-Identifier: AGPL-3.0-or-later
//! C Builder: persistent, non-destructive media catalogue and native Concat timeline generation.
//! All expensive probes happen on the caller's background worker, never during timeline generation.
#![allow(missing_docs, dead_code)]
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use serde::{Deserialize, Serialize};
use concat_host::media;
use concat_project::doc::{self, DocumentSettings};
use concat_project::model::{Clip, ClipKey, ClipKind, KeyEase, KeyProperty, MediaItem, MediaKind, Project, Track};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Asset {
    pub path: String,
    pub keyword: String,
    pub kind: String,
    pub size: u64,
    pub modified_ns: u64,
    pub duration: Option<f64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub frame_rate: Option<f64>,
    pub frame_rate_fraction: Option<String>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub has_audio: bool,
    #[serde(default)]
    pub used_count: u32,
}
#[derive(Clone, Debug)]
pub struct IntroAudio {
    pub path: String,
    pub duration: f64,
    pub size: u64,
    pub modified_ns: u64,
    pub audio_codec: Option<String>,
}
/// One source on the continuous narration clock (supporting inserts are excluded).
#[derive(Clone, Debug)]
pub struct NarrationSource {
    pub path: PathBuf,
    pub offset_us: u64,
    pub duration_us: u64,
}
/// Intersect a narration part with section boundaries, retaining local source timing.
pub fn section_windows(sources: &[NarrationSource], start: u64, duration: u64) -> Vec<(usize,u64,u64,u64)> {
    sources.iter().enumerate().filter_map(|(index, source)| {
        let a=start.max(source.offset_us);
        let b=start.saturating_add(duration).min(source.offset_us+source.duration_us);
        (b>a).then(||(index,a-source.offset_us,a-start,b-a))
    }).collect()
}
/// Replace the temporary continuous narration reference with the actual section files.
/// The base assembler already accounts for intros and supporting-clip interruptions.
pub fn apply_narration_sources(project: &mut Project, sources: &[NarrationSource]) -> Result<(),String> {
    if sources.is_empty() { return Ok(()); }
    let mut cursor=0;
    for source in sources {
        if source.offset_us!=cursor || source.duration_us==0 { return Err("Invalid narration section coverage".into()); }
        cursor+=source.duration_us;
    }
    let voices=project.active_mut().clips.iter().filter(|clip|clip.track_id=="T3" && clip.kind==ClipKind::Audio)
        .map(|clip|(**clip).clone()).collect::<Vec<_>>();
    let old_ids=voices.iter().map(|clip|clip.media_id.clone()).collect::<HashSet<_>>();
    project.media.retain(|media|!old_ids.contains(&media.id));
    let mut ids=Vec::new();
    for (index,source) in sources.iter().enumerate() {
        let id=format!("cb-section-{}",index+1);
        project.media.push(MediaItem {id:id.clone(),path:source.path.to_string_lossy().into_owned(),
            name:source.path.file_name().unwrap_or_default().to_string_lossy().into_owned(),
            duration:Some(source.duration_us as f64/1e6),kind:MediaKind::Audio,has_audio:true,..MediaItem::default()});
        ids.push(id);
    }
    let timeline=project.active_mut();
    timeline.clips.retain(|clip|!(clip.track_id=="T3" && clip.kind==ClipKind::Audio));
    for voice in voices {
        let start=(voice.source_start*1e6).round() as u64;
        let duration=(voice.duration*1e6).round() as u64;
        let windows=section_windows(sources,start,duration);
        if windows.iter().map(|row|row.3).sum::<u64>()!=duration {return Err("Section audio does not cover narration part".into());}
        for (index,local,offset,length) in windows {
            let mut part=voice.clone();
            part.id=format!("{}s{}",voice.id,index+1);
            part.media_id=ids[index].clone();part.source_start=local as f64/1e6;
            part.start=voice.start+offset as f64/1e6;part.duration=length as f64/1e6;
            part.extra.insert("captionRole".into(),serde_json::json!("narration"));
            part.name=sources[index].path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            timeline.clips.push(Arc::new(part));
        }
    }
    Ok(())
}
/// C Builder background-music settings. Volumes are linear gains in 0..=1.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct BackgroundMusicSettings {
    pub enabled: bool,
    pub normal_volume: f64,
    pub supporting_volume: f64,
}
impl Default for BackgroundMusicSettings {
    fn default() -> Self {
        Self { enabled: true, normal_volume: 0.15, supporting_volume: 0.05 }
    }
}
impl BackgroundMusicSettings {
    pub fn validate(self) -> Result<Self, String> {
        if !self.normal_volume.is_finite() || !(0.0..=1.0).contains(&self.normal_volume)
            || !self.supporting_volume.is_finite() || !(0.0..=1.0).contains(&self.supporting_volume) {
            return Err("Background music volumes must be between 0 and 100 percent".into());
        }
        Ok(self)
    }
    /// Disabled music is not a generation dependency. Sanitize stale volume
    /// values instead of allowing them to block a timeline with no music.
    pub fn validate_for_use(self) -> Result<Self, String> {
        if self.enabled { return self.validate(); }
        let defaults = Self::default();
        Ok(Self {
            enabled: false,
            normal_volume: if self.normal_volume.is_finite() && (0.0..=1.0).contains(&self.normal_volume) {
                self.normal_volume
            } else { defaults.normal_volume },
            supporting_volume: if self.supporting_volume.is_finite() && (0.0..=1.0).contains(&self.supporting_volume) {
                self.supporting_volume
            } else { defaults.supporting_volume },
        })
    }
}

/// Timing controls for the project-specific intro sourced from the
/// available videos in Scene builder/intro/<project-name>/.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct ProjectIntroSettings {
    /// Include the project-specific intro in previews and generated timelines.
    pub enabled: bool,
    /// Follow the intro narration when present; otherwise use the available
    /// clips' natural durations constrained by the clip range.
    pub automatic_duration: bool,
    /// Used only when automatic_duration is false. Never truncates narration.
    pub manual_duration_seconds: f64,
    /// Preferred minimum timeline duration for each intro segment.
    pub min_clip_seconds: f64,
    /// Maximum timeline duration for each intro segment.
    pub max_clip_seconds: f64,
}
impl Default for ProjectIntroSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            automatic_duration: true,
            manual_duration_seconds: 0.0,
            min_clip_seconds: 2.0,
            max_clip_seconds: 4.0,
        }
    }
}
impl ProjectIntroSettings {
    pub fn validate(self) -> Result<Self, String> {
        if !self.min_clip_seconds.is_finite()
            || !(0.25..=30.0).contains(&self.min_clip_seconds)
            || !self.max_clip_seconds.is_finite()
            || !(self.min_clip_seconds..=30.0).contains(&self.max_clip_seconds) {
            return Err("Intro clip durations must be between 0.25 and 30 seconds, with minimum no greater than maximum".into());
        }
        if !self.manual_duration_seconds.is_finite()
            || !(0.0..=86_400.0).contains(&self.manual_duration_seconds) {
            return Err("Manual intro duration must be between 0 and 86400 seconds".into());
        }
        Ok(self)
    }
}
const PROJECT_INTRO_SETTINGS_FILE: &str = "c-builder-intro-settings.json";
pub fn load_project_intro_settings(config: &Path) -> Result<ProjectIntroSettings, String> {
    let path = config.join(PROJECT_INTRO_SETTINGS_FILE);
    let backup = path.with_extension("backup");
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => match fs::read(&backup) {
            Ok(bytes) => bytes,
            Err(backup_error) if backup_error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(ProjectIntroSettings::default());
            }
            Err(backup_error) => return Err(format!("Could not read C Builder intro-settings backup: {backup_error}")),
        },
        Err(error) => return Err(format!("Could not read C Builder intro settings: {error}")),
    };
    let settings: ProjectIntroSettings = serde_json::from_slice(&bytes)
        .map_err(|error| format!("C Builder intro settings are invalid: {error}"))?;
    settings.validate()
}
pub fn project_intro_settings_saved(config: &Path) -> bool {
    let path=config.join(PROJECT_INTRO_SETTINGS_FILE);
    path.is_file() || path.with_extension("backup").is_file()
}
pub fn save_project_intro_settings(config: &Path, settings: ProjectIntroSettings) -> Result<(), String> {
    let settings = settings.validate()?;
    fs::create_dir_all(config).map_err(|error| format!("Could not create C Builder settings folder: {error}"))?;
    let path = config.join(PROJECT_INTRO_SETTINGS_FILE);
    let backup = path.with_extension("backup");
    let nonce = SystemTime::now().duration_since(UNIX_EPOCH)
        .map_err(|error| error.to_string())?.as_nanos();
    let temporary = path.with_file_name(format!("c-builder-intro-settings-{}-{nonce}.pending", std::process::id()));
    let bytes = serde_json::to_vec_pretty(&settings).map_err(|error| error.to_string())?;
    fs::write(&temporary, bytes).map_err(|error| format!("Could not write C Builder intro settings: {error}"))?;
    let existing = path.exists();
    if existing {
        if backup.exists() { fs::remove_file(&backup).map_err(|error| error.to_string())?; }
        fs::rename(&path, &backup).map_err(|error| error.to_string())?;
    }
    if let Err(error) = fs::rename(&temporary, &path) {
        if existing { let _ = fs::rename(&backup, &path); }
        let _ = fs::remove_file(&temporary);
        return Err(format!("Could not save C Builder intro settings: {error}"));
    }
    if existing { let _ = fs::remove_file(&backup); }
    Ok(())
}

/// Persistent keyword preferences learned from explicit GUI/MCP corrections.
/// Rules are keyed by the exact normalized media-group label and are only
/// applied when that group exists in a later library.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all="camelCase",default,deny_unknown_fields)]
pub struct IntelligenceRules {
    pub version:u32,
    pub images:BTreeMap<String,concat_project::planning::KeywordSelection>,
    pub videos:BTreeMap<String,concat_project::planning::KeywordSelection>,
    pub videos_enabled:Option<bool>,
}
impl Default for IntelligenceRules {
    fn default()->Self {
        Self {version:1,images:BTreeMap::new(),videos:BTreeMap::new(),videos_enabled:None}
    }
}
impl IntelligenceRules {
    fn validate(&self)->Result<(),String>{
        if self.version!=1{return Err("Unsupported C Builder intelligence-rules version".into());}
        if self.images.len().saturating_add(self.videos.len())>20_000
            || self.images.iter().chain(self.videos.iter()).any(|(keyword,row)|{
                keyword.trim().is_empty()||keyword.len()>256||row.weight>100
            }) {
            return Err("C Builder intelligence rules contain invalid keyword selections".into());
        }
        Ok(())
    }
}
struct IntelligenceRulesLock(PathBuf);
impl Drop for IntelligenceRulesLock {
    fn drop(&mut self){let _=fs::remove_file(&self.0);}
}
pub fn load_intelligence_rules(config:&Path)->Result<IntelligenceRules,String>{
    let path=config.join("c-builder-intelligence-rules.json");
    let backup=path.with_extension("backup");
    let bytes=match fs::read(&path){
        Ok(bytes)=>bytes,
        Err(error) if error.kind()==std::io::ErrorKind::NotFound=>{
            match fs::read(&backup){
                Ok(bytes)=>bytes,
                Err(backup_error) if backup_error.kind()==std::io::ErrorKind::NotFound=>return Ok(IntelligenceRules::default()),
                Err(backup_error)=>return Err(format!("Could not read C Builder intelligence rules backup: {backup_error}")),
            }
        }
        Err(error)=>return Err(format!("Could not read C Builder intelligence rules: {error}")),
    };
    if bytes.len()>2*1024*1024{return Err("C Builder intelligence rules exceed the 2 MiB limit".into());}
    let rules:IntelligenceRules=serde_json::from_slice(&bytes)
        .map_err(|error|format!("C Builder intelligence rules are invalid: {error}"))?;
    rules.validate()?;
    Ok(rules)
}
pub fn save_intelligence_rules(config:&Path,state:&State)->Result<(),String>{
    let rules=IntelligenceRules {
        version:1,
        images:state.learned_image_rules.clone(),
        videos:state.learned_video_rules.clone(),
        videos_enabled:state.learned_videos_enabled,
    };
    rules.validate()?;
    let path=config.join("c-builder-intelligence-rules.json");
    fs::create_dir_all(config).map_err(|error|format!("Could not create C Builder settings folder: {error}"))?;
    let lock_path=path.with_extension("lock");
    let lock_file=match std::fs::OpenOptions::new().write(true).create_new(true).open(&lock_path) {
        Ok(file)=>file,
        Err(error) if error.kind()==std::io::ErrorKind::AlreadyExists=>{
            let stale=fs::metadata(&lock_path).ok().and_then(|meta|meta.modified().ok())
                .and_then(|modified|SystemTime::now().duration_since(modified).ok())
                .is_some_and(|age|age>std::time::Duration::from_secs(300));
            if !stale{return Err("C Builder learning rules are being updated by another process".into());}
            fs::remove_file(&lock_path).map_err(|remove_error|remove_error.to_string())?;
            std::fs::OpenOptions::new().write(true).create_new(true).open(&lock_path)
                .map_err(|retry_error|format!("Could not acquire C Builder learning-rule lock: {retry_error}"))?
        }
        Err(error)=>return Err(format!("Could not acquire C Builder learning-rule lock: {error}")),
    };
    drop(lock_file);
    let _lock=IntelligenceRulesLock(lock_path);
    let bytes=serde_json::to_vec_pretty(&rules).map_err(|error|error.to_string())?;
    if bytes.len()>2*1024*1024{return Err("C Builder intelligence rules exceed the 2 MiB limit".into());}
    let nonce=SystemTime::now().duration_since(UNIX_EPOCH).map_err(|error|error.to_string())?.as_nanos();
    let tmp=path.with_file_name(format!("c-builder-intelligence-rules-{}-{nonce}.pending",std::process::id()));
    let backup=path.with_extension("backup");
    fs::write(&tmp,bytes).map_err(|error|format!("Could not write C Builder intelligence rules: {error}"))?;
    let existing=path.exists();
    if existing {
        if backup.exists(){fs::remove_file(&backup).map_err(|error|error.to_string())?;}
        fs::rename(&path,&backup).map_err(|error|error.to_string())?;
    }
    if let Err(error)=fs::rename(&tmp,&path){
        if existing{let _=fs::rename(&backup,&path);}
        let _=fs::remove_file(&tmp);
        return Err(format!("Could not save C Builder intelligence rules: {error}"));
    }
    if existing{let _=fs::remove_file(&backup);}
    Ok(())
}
#[derive(Clone, Debug)]
pub struct ProjectIntroClip {
    pub asset: Asset,
    pub source_start: f64,
    pub duration: f64,
    pub speed: f64,
}
#[derive(Clone, Debug)]
pub struct ProjectIntro {
    pub folder: String,
    /// Sequential segments. A source may be reused only after every source
    /// has appeared once, and its source in-point advances on later passes.
    pub clips: Vec<ProjectIntroClip>,
    /// Exact opening duration, including any final partial segment.
    pub duration: f64,
    /// Automatic target before a manual override is applied.
    pub automatic_duration: f64,
    pub narration: Option<IntroAudio>,
    pub music: Option<IntroAudio>,
}
impl ProjectIntro {
    pub fn duration(&self) -> f64 { self.duration }
    pub fn clip_count(&self) -> usize {
        self.clips.len() + (if self.narration.is_some() { 1 } else { 0 })
            + (if self.music.is_some() { 1 } else { 0 })
    }
}
#[derive(Default, Serialize, Deserialize)]
struct Cache { #[serde(default)] entries: BTreeMap<String, Asset> }
#[derive(Clone, Debug)]
pub struct ScanReport {
    pub root: PathBuf,
    pub assets: Vec<Asset>,
    pub probed: usize,
    pub reused: usize,
    pub removed: usize,
    pub failures: Vec<String>,
}
impl ScanReport {
    pub fn images(&self) -> usize { self.assets.iter().filter(|a| a.kind == "image").count() }
    pub fn videos(&self) -> usize { self.assets.iter().filter(|a| a.kind == "video").count() }
    pub fn keywords(&self) -> String {
        let mut totals: BTreeMap<String, (usize, usize)> = BTreeMap::new();
        for a in &self.assets {
            let entry = totals.entry(a.keyword.clone()).or_default();
            if a.kind == "image" { entry.0 += 1; } else { entry.1 += 1; }
        }
        totals.into_iter().map(|(k, (i, v))| format!("{k}: {i} images, {v} videos"))
            .collect::<Vec<_>>().join("\n")
    }
}
fn keyword(path: &Path) -> String {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let trimmed = stem.trim_end_matches(|c: char| c.is_ascii_digit());
    let prefix = trimmed.trim_end_matches(|c: char| c == ' ' || c == '_' || c == '-');
    if prefix.len() < stem.len() && !prefix.is_empty() { prefix.into() } else { stem.into_owned() }
}
fn supported(path: &Path) -> bool {
    matches!(path.extension().unwrap_or_default().to_string_lossy().to_ascii_lowercase().as_str(),
        "jpg"|"jpeg"|"png"|"webp"|"bmp"|"gif"|"tif"|"tiff"|"heic"|"heif"|"avif"|
        "mp4"|"m4v"|"mov"|"mkv"|"webm"|"avi")
}
fn stamp(metadata: &fs::Metadata) -> u64 {
    metadata.modified().ok().and_then(|m| m.duration_since(UNIX_EPOCH).ok())
        .and_then(|d| u64::try_from(d.as_nanos()).ok()).unwrap_or(0)
}
fn read_cache(path: &Path) -> Result<Cache, String> {
    if !path.exists() { return Ok(Cache::default()); }
    serde_json::from_slice(&fs::read(path).map_err(|e| e.to_string())?)
        .map_err(|e| format!("Media cache unreadable; existing cache preserved: {e}"))
}
fn save_cache(path: &Path, cache: &Cache) -> Result<(), String> {
    if let Some(parent) = path.parent() { fs::create_dir_all(parent).map_err(|e| e.to_string())?; }
    let tmp = path.with_extension("pending");
    let backup = path.with_extension("backup");
    let bytes = serde_json::to_vec_pretty(cache).map_err(|e| e.to_string())?;
    fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
    if backup.exists() { fs::remove_file(&backup).map_err(|e| e.to_string())?; }
    let existing = path.exists();
    if existing { fs::rename(&path, &backup).map_err(|e| e.to_string())?; }
    if let Err(e) = fs::rename(&tmp, path) {
        if existing { let _ = fs::rename(&backup, &path); }
        return Err(e.to_string());
    }
    if existing { let _ = fs::remove_file(backup); }
    Ok(())
}
fn collect_direct(folder: &Path) -> Result<Vec<PathBuf>, String> {
    if !folder.is_dir() { return Err("Choose an existing media folder".into()); }
    let mut files=Vec::new();
    for entry in fs::read_dir(folder).map_err(|e|format!("{}: {e}",folder.display()))? {
        let entry=entry.map_err(|e|e.to_string())?;
        let kind=entry.file_type().map_err(|e|e.to_string())?;
        if kind.is_file() && !kind.is_symlink() && supported(&entry.path()) {
            files.push(entry.path());
        }
    }
    files.sort();
    Ok(files)
}
fn collect(folder: &Path) -> Result<Vec<PathBuf>, String> {
    if !folder.is_dir() { return Err("Choose an existing media folder".into()); }
    let mut todo = vec![folder.to_path_buf()];
    let mut files = Vec::new();
    while let Some(folder) = todo.pop() {
        let children = fs::read_dir(&folder).map_err(|e| format!("{}: {e}", folder.display()))?;
        for entry in children {
            let entry = entry.map_err(|e| e.to_string())?;
            let ty = entry.file_type().map_err(|e| e.to_string())?;
            if ty.is_symlink() { continue; }
            if ty.is_dir() {
                let name=entry.file_name();
                if !name.to_string_lossy().eq_ignore_ascii_case("used")
                    && !name.to_string_lossy().eq_ignore_ascii_case("Supporting clips")
                    && !is_project_intro_path(&entry.path()) {
                    todo.push(entry.path());
                }
            } else if ty.is_file() && supported(&entry.path()) {
                files.push(entry.path());
            }
        }
    }
    files.sort();
    Ok(files)
}
pub fn scan(folder: &Path, cache_path: &Path, progress: impl FnMut(usize, usize)) -> Result<ScanReport, String> {
    if is_project_intro_path(folder) {
        return Err("Project-specific intro folders cannot be scanned as the general media library".into());
    }
    scan_filtered(folder,cache_path,progress,false,false)
}
pub fn scan_intro(folder: &Path, cache_path: &Path, progress: impl FnMut(usize, usize)) -> Result<ScanReport, String> {
    scan_filtered(folder,cache_path,progress,true,false)
}
/// Scan only files placed directly in the shared intro root. Project-named
/// subfolders are intentionally excluded to prevent cross-project discovery.
pub fn scan_intro_root(folder: &Path, cache_path: &Path, progress: impl FnMut(usize, usize)) -> Result<ScanReport, String> {
    scan_filtered(folder,cache_path,progress,true,true)
}
/// Scan every supported video directly inside the selected project's intro
/// folder. No filename is reserved or required; the same collection can also
/// be offered to the optional video-only planner.
pub fn scan_project_intro(root: &Path, project_name: &str, cache_path: &Path,
    progress: impl FnMut(usize, usize)) -> Result<Option<ScanReport>, String> {
    let Some(folder)=project_intro_folder_in_root(root,project_name)? else { return Ok(None); };
    match scan_filtered(&folder,cache_path,progress,true,true) {
        Ok(report)=>Ok(Some(report)),
        Err(_) if !folder.is_dir()=>Ok(None),
        Err(error)=>Err(error),
    }
}
fn scan_filtered(folder: &Path, cache_path: &Path, mut progress: impl FnMut(usize, usize), videos_only:bool, direct_only:bool) -> Result<ScanReport, String> {
    let root = folder.canonicalize().map_err(|e| e.to_string())?;
    if !direct_only && is_project_intro_path(&root) {
        return Err("Project-specific intro folders cannot be scanned as shared intro libraries".into());
    }
    let excluded=crate::c_builder_used::excluded_paths(&root)?;
    let collected=if direct_only{collect_direct(&root)?}else{collect(&root)?};
    let files:Vec<_>=collected.into_iter().filter(|p|!excluded.contains(p) && (!videos_only || matches!(p.extension().unwrap_or_default().to_string_lossy().to_ascii_lowercase().as_str(),"mp4"|"m4v"|"mov"|"mkv"|"webm"|"avi"))).collect();
    let mut cache = read_cache(cache_path)?;
    let mut assets = Vec::with_capacity(files.len());
    let mut seen = HashSet::new();
    let mut probed = 0; let mut reused = 0; let mut failures = Vec::new();
    progress(0, files.len());
    for (index, path) in files.iter().enumerate() {
        let absolute = path.canonicalize().map_err(|e| e.to_string())?;
        let name = absolute.to_string_lossy().into_owned();
        seen.insert(name.clone());
        let metadata = fs::metadata(&absolute).map_err(|e| e.to_string())?;
        let old = cache.entries.get(&name);
        let hit = old.filter(|a| a.size == metadata.len() && a.modified_ns == stamp(&metadata));
        let asset = if let Some(old) = hit {
            reused += 1; Some(old.clone())
        } else {
            match media::probe(&name) {
                Ok(summary) if matches!(summary.kind, MediaKind::Video | MediaKind::Image) => {
                    probed += 1;
                    let a = Asset {
                        path: name.clone(), keyword: keyword(&absolute),
                        kind: if summary.kind == MediaKind::Image { "image" } else { "video" }.into(),
                        size: metadata.len(), modified_ns: stamp(&metadata), duration: summary.duration,
                        width: summary.video.as_ref().map(|s| s.width),
                        height: summary.video.as_ref().map(|s| s.height),
                        frame_rate: summary.video.as_ref().map(|s| s.frame_rate),
                        frame_rate_fraction: summary.video.as_ref().map(|s| s.frame_rate_fraction.clone()),
                        video_codec: summary.video.as_ref().map(|s| s.codec.clone()),
                        audio_codec: summary.audio.as_ref().map(|s| s.codec.clone()),
                        has_audio: summary.audio.is_some(),
                        used_count: old.map(|a| a.used_count).unwrap_or_default(),
                    };
                    cache.entries.insert(name, a.clone());
                    Some(a)
                }
                Ok(_) => { failures.push(format!("Not a supported visual: {}", absolute.display())); None }
                Err(e) => { failures.push(format!("{}: {e}", absolute.display())); None }
            }
        };
        if let Some(asset) = asset { if !videos_only||asset.kind=="video" {assets.push(asset);} }
        progress(index + 1, files.len());
    }
    let before = cache.entries.len();
    cache.entries.retain(|p, _| !Path::new(p).starts_with(&root) || seen.contains(p));
    let removed = before - cache.entries.len();
    save_cache(cache_path, &cache)?;
    Ok(ScanReport { root, assets, probed, reused, removed, failures })
}
pub fn mark_used(cache_path: &Path, paths: &[String]) -> Result<(), String> {
    let mut cache = read_cache(cache_path)?;
    for path in paths {
        if let Some(asset) = cache.entries.get_mut(path) {
            asset.used_count = asset.used_count.saturating_add(1);
        }
    }
    save_cache(cache_path, &cache)
}
#[derive(Clone, Debug)]
pub struct Shot {
    pub asset: Asset,
    pub start_us: u64,
    pub duration_us: u64,
    /// Playback rate; duration_us remains the final timeline duration.
    pub speed: f64,
    pub trim_us: u64,
}
impl Shot { pub fn end_us(&self) -> u64 { self.start_us + self.duration_us } }
fn strengths(input: &str, pool: &[&Asset]) -> Result<HashMap<String, u32>, String> {
    let mut known: HashMap<String, String> = HashMap::new();
    for a in pool { known.insert(a.keyword.to_lowercase(), a.keyword.clone()); }
    if known.is_empty() { return Err("No available media for this media type".into()); }
    if input.trim().is_empty() {
        return Ok(known.into_values().map(|name| (name, 1)).collect());
    }
    let mut requested = HashMap::new();
    for pair in input.split([',', ';', '\n']) {
        if pair.trim().is_empty() { continue; }
        let (name, value) = pair.split_once('=')
            .ok_or_else(|| format!("Use Keyword=Strength, e.g. Alex Eala=60: {pair}"))?;
        let normalized = known.get(&name.trim().to_lowercase())
            .ok_or_else(|| format!("Unknown keyword: {}", name.trim()))?;
        let weight = value.trim().parse::<u32>().map_err(|_| format!("Invalid strength: {pair}"))?;
        if weight > 100 { return Err(format!("Strength must be between 0 and 100: {pair}")); }
        if weight > 0 { requested.insert(normalized.clone(), weight); }
    }
    if requested.is_empty() { return Err("Select at least one keyword".into()); }
    Ok(requested)
}
pub fn plan(assets: &[Asset], seconds: f64, image_weights: &str, video_weights: &str,
    coverage: u32, seed: u64) -> Result<Vec<Shot>, String> {
    if coverage > 100 { return Err("Coverage must be 0–100%".into()); }
    let mut profile = concat_project::planning::Profile::default();
    profile.curve = vec![concat_project::planning::Anchor { at: 0.0, video: coverage as f64/100.0 },
        concat_project::planning::Anchor { at: 1.0, video: coverage as f64/100.0 }];
    profile.seed = seed;
    profile.max_videos = 0;
    plan_profile(assets, seconds, image_weights, video_weights, &profile).map(|p| p.0)
}
pub fn plan_profile(assets: &[Asset], seconds: f64, image_weights: &str, video_weights: &str,
    profile: &concat_project::planning::Profile) -> Result<(Vec<Shot>, String), String> {
    plan_profile_with_intro(assets,None,seconds,image_weights,video_weights,profile)
}
pub fn plan_profile_with_intro(normal_assets: &[Asset], intro_assets:Option<&[Asset]>, seconds:f64,image_weights:&str,video_weights:&str,
    profile:&concat_project::planning::Profile)->Result<(Vec<Shot>,String),String>{
    let intro_assets=intro_assets.filter(|_|profile.video_intro_seconds>0);
    let assets=normal_assets;
    if !seconds.is_finite() || seconds <= 0.0 || seconds > 86_400.0 {
        return Err("Narration duration must be between 0 and 24 hours".into());
    }
    let images: Vec<_> = assets.iter().filter(|a| a.kind == "image").collect();
    let videos: Vec<_> = assets.iter().filter(|a| a.kind == "video").collect();
    let (iw,vw)=if let Some(selection)=&profile.media_selection {
        let weights=|map:&BTreeMap<String,concat_project::planning::KeywordSelection>|map.iter().filter(|(_,v)|v.selected&&v.weight>0).map(|(k,v)|(k.clone(),v.weight)).collect::<HashMap<_,_>>();
        (weights(&selection.images),if selection.videos_enabled {weights(&selection.videos)}else{HashMap::new()})
    } else {
        (if images.is_empty(){HashMap::new()}else{strengths(image_weights,&images)?},if videos.is_empty(){HashMap::new()}else{strengths(video_weights,&videos)?})
    };
    let mut group_totals=HashMap::<(String,String),f64>::new();
    for asset in assets { *group_totals.entry((asset.kind.clone(),asset.keyword.clone())).or_default()+=1.0/(1.0+f64::from(asset.used_count)); }
    let mut sources: Vec<_> = assets.iter().map(|a| concat_project::planning::Source {
        id: a.path.clone(), group:a.keyword.clone(), video: a.kind == "video",
        duration_us: a.duration.filter(|d| d.is_finite() && *d > 0.0)
            .map(|d| (d*1e6) as u64).unwrap_or(0),
        weight: f64::from(*if a.kind == "video" { vw.get(&a.keyword) } else { iw.get(&a.keyword) }.unwrap_or(&0))
            / (1.0 + f64::from(a.used_count)) / group_totals[&(a.kind.clone(),a.keyword.clone())],
    }).collect();
    if !sources.iter().any(|s|s.weight>0.) {return Err("Select at least one image keyword with a positive slider weight, or enable and select videos".into());}
    if profile.pins.iter().any(|p|sources.iter().find(|s|s.id==p.source_id).is_none_or(|s|s.weight<=0.)){return Err("A pinned shot belongs to an excluded keyword; clear that pin or enable its media group".into());}
    let split=intro_assets.map(|_|sources.len());
    let mut combined=normal_assets.to_vec();
    if let Some(intro)=intro_assets {
        let mut selection=profile.intro_selection.clone().unwrap_or_default();
        selection.normalize();
        // Preserve an explicit selection when it still names available groups.
        // Otherwise use every available intro-video group automatically.
        let has_selected_group=intro.iter().filter(|a|a.kind=="video").any(|asset|
            selection.videos.get(&asset.keyword).is_some_and(|row|row.selected&&row.weight>0));
        let mut totals=HashMap::<String,f64>::new();
        for a in intro.iter().filter(|a|a.kind=="video"){*totals.entry(a.keyword.clone()).or_default()+=1.0/(1.0+f64::from(a.used_count));}
        for a in intro.iter().filter(|a|a.kind=="video"){
            let weight=if has_selected_group {
                selection.videos.get(&a.keyword).filter(|row|row.selected).map_or(0,|row|row.weight)
            } else {
                1
            };
            sources.push(concat_project::planning::Source{id:a.path.clone(),group:a.keyword.clone(),video:true,
                duration_us:a.duration.filter(|d|d.is_finite()&&*d>0.0).map(|d|(d*1e6) as u64).unwrap_or(0),
                weight:f64::from(weight)/(1.0+f64::from(a.used_count))/totals[&a.keyword]});
            combined.push(a.clone());
        }
        if !sources[split.unwrap()..].iter().any(|s|s.weight>0.0){return Err("No usable project intro videos are available".into());}
    }
    let assets=&combined;
    let result = concat_project::planning::generate_with_intro_pool(&sources, (seconds*1e6).round() as u64, profile,split)?;
    let stats = result.stats(&sources);
    let count = stats.images+stats.videos;
    let mut summary = format!("{} shots; video {:.1}% by count / {:.1}% by seconds. Seed {}.",
        count, stats.videos as f64/count as f64*100.0, stats.video_us as f64/(seconds*1e6)*100.0, profile.seed);
    let intro_us=u64::from(profile.video_intro_seconds)*1_000_000;
    let body_us=(seconds*1e6).round() as u64-intro_us;
    if intro_us>0{summary.push_str(&format!("\nVideo-only intro: {}s; remaining timeline: {:.2}s",profile.video_intro_seconds,body_us as f64/1e6));}
    if let Some(target)=profile.overall_video_percent {summary.push_str(&format!("\nOverall video duration target: {target}%{}",if intro_us>0{" of remaining timeline"}else{""}));}
    for pair in profile.curve.windows(2) {
        let lo=intro_us+(pair[0].at*body_us as f64).round() as u64;let hi=intro_us+(pair[1].at*body_us as f64).round() as u64;
        let(mut video_us,mut image_us,mut videos,mut images)=(0_u64,0_u64,0_u64,0_u64);
        for shot in &result.shots {let overlap=(shot.start_us+shot.duration_us).min(hi).saturating_sub(shot.start_us.max(lo));
            if sources[shot.source].video {video_us+=overlap;if shot.start_us>=lo&&shot.start_us<hi{videos+=1;}}
            else{image_us+=overlap;if shot.start_us>=lo&&shot.start_us<hi{images+=1;}}
        }
        summary.push_str(&format!("\nZone {:.0}–{:.0}%: {videos} videos / {images} images; video {:.1}% by count, {:.1}% by seconds",pair[0].at*100.,pair[1].at*100.,
            if videos+images>0{videos as f64/(videos+images) as f64*100.}else{0.},if video_us+image_us>0{video_us as f64/(video_us+image_us) as f64*100.}else{0.}));
    }
    for warning in result.warnings { summary.push_str(&format!("\n{warning}")); }
    let shots: Vec<_> = result.shots.into_iter().map(|s| Shot { asset: assets[s.source].clone(),
        start_us: s.start_us, duration_us: s.duration_us, speed:1.0,trim_us: s.trim_us }).collect();
    validate(&shots, (seconds*1e6).round() as u64)?;
    for (i,s) in shots.iter().enumerate().take(200) {
        summary.push_str(&format!("\n{}: {:.2}–{:.2}s {} {}", i+1, s.start_us as f64/1e6,
            s.end_us() as f64/1e6, s.asset.kind, Path::new(&s.asset.path).file_name().unwrap_or_default().to_string_lossy()));
    }
    if shots.len() > 200 { summary.push_str("\nPreview limited to first 200 shots."); }
    Ok((shots, summary))
}
pub(crate) fn validate(shots: &[Shot], total: u64) -> Result<(), String> {
    if shots.is_empty() { return Err("Timeline has no visual media".into()); }
    let mut cursor = 0;
    for shot in shots {
        if shot.start_us != cursor || shot.duration_us == 0 { return Err("Timeline contains a gap or overlap".into()); }
        if !shot.speed.is_finite() || !(0.0625..=16.0).contains(&shot.speed) {
            return Err("Video speed must be between 0.0625x and 16x".into());
        }
        if shot.asset.kind == "video" && shot.asset.duration.unwrap_or(0.0)*1e6+1.0
            < shot.trim_us as f64 + shot.duration_us as f64 * shot.speed {
            return Err("Video trim and playback speed exceed source duration".into());
        }
        if shot.asset.kind == "image" && (shot.speed-1.0).abs()>0.0001 {
            return Err("Only video clips can use a non-1x playback speed".into());
        }
        if !matches!(shot.asset.kind.as_str(), "image" | "video") { return Err("Unsupported visual type".into()); }
        cursor = cursor.checked_add(shot.duration_us).ok_or("Timeline overflow")?;
    }
    if cursor != total { return Err("Timeline endpoint differs from narration".into()); }
    Ok(())
}

#[derive(Clone, Debug)]
pub struct SupportingPlacement {
    pub asset: Asset,
    pub media_filename: String,
    pub source_start_us: u64,
    pub source_end_us: u64,
    pub segment_index: usize,
    pub anchor_us: u64,
}
impl SupportingPlacement {
    pub fn duration_us(&self) -> u64 { self.source_end_us.saturating_sub(self.source_start_us) }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NarrationPart {
    pub source_start_us: u64,
    pub timeline_start_us: u64,
    pub duration_us: u64,
}
#[derive(Clone, Debug)]
pub struct SupportingAssembly {
    pub shots: Vec<Shot>,
    pub narration_parts: Vec<NarrationPart>,
    pub placements: Vec<SupportingPlacement>,
    pub narration_duration_us: u64,
    pub total_duration_us: u64,
}
impl SupportingAssembly {
    pub fn supporting_duration_us(&self) -> u64 {
        self.placements.iter().map(SupportingPlacement::duration_us).sum()
    }
}
fn append_main_visual_range(source:&[Shot],source_start:u64,source_end:u64,
    timeline_cursor:&mut u64,output:&mut Vec<Shot>)->Result<(),String>{
    if source_end<=source_start{return Ok(());}
    let mut covered=source_start;
    for shot in source{
        let start=shot.start_us.max(source_start);
        let end=shot.end_us().min(source_end);
        if end<=start{continue;}
        if start!=covered{return Err("Main visual plan has a gap or overlap at a supporting insertion boundary".into());}
        let duration=end-start;
        let trim=if shot.asset.kind=="video"{
            let consumed=((start-shot.start_us) as f64*shot.speed).round();
            if !consumed.is_finite()||consumed<0.0||consumed>u64::MAX as f64{return Err("Video trim overflow".into());}
            shot.trim_us.checked_add(consumed as u64).ok_or("Video trim overflow")?
        }else{0};
        output.push(Shot{asset:shot.asset.clone(),start_us:*timeline_cursor,duration_us:duration,speed:shot.speed,trim_us:trim});
        *timeline_cursor=timeline_cursor.checked_add(duration).ok_or("Expanded timeline overflow")?;
        covered=end;
        if covered==source_end{break;}
    }
    if covered!=source_end{return Err("Main visual plan does not cover the full narration range".into());}
    Ok(())
}
pub fn assemble_supporting_clips(main_shots:&[Shot],duration:f64,placements:&[SupportingPlacement])->Result<SupportingAssembly,String>{
    if !duration.is_finite()||duration<=0.0||duration>86_400.0{return Err("Narration duration must be between 0 and 24 hours".into());}
    let narration_duration_us=(duration*1_000_000.0).round() as u64;
    validate(main_shots,narration_duration_us)?;
    let mut ordered=placements.to_vec();
    ordered.sort_by_key(|p|p.anchor_us);
    let mut shots=Vec::with_capacity(main_shots.len()+ordered.len());
    let mut narration_parts=Vec::with_capacity(ordered.len()+1);
    let(mut source_cursor,mut timeline_cursor,mut index)=(0_u64,0_u64,0_usize);
    while index<ordered.len(){
        let anchor=ordered[index].anchor_us;
        if anchor>narration_duration_us||anchor<source_cursor{return Err("Supporting clip anchor is outside or out of order on narration timeline".into());}
        let part_start=timeline_cursor;
        append_main_visual_range(main_shots,source_cursor,anchor,&mut timeline_cursor,&mut shots)?;
        if anchor>source_cursor{narration_parts.push(NarrationPart{source_start_us:source_cursor,timeline_start_us:part_start,duration_us:anchor-source_cursor});}
        source_cursor=anchor;
        while index<ordered.len()&&ordered[index].anchor_us==anchor{
            let p=&ordered[index];
            if p.source_end_us<=p.source_start_us{return Err(format!("Invalid source range for {}",p.media_filename));}
            if p.asset.kind=="video"{
                let d=p.asset.duration.filter(|d|d.is_finite()&&*d>0.0).ok_or("Supporting video duration unavailable")?;
                if p.source_end_us as f64/1e6>d+0.001{return Err(format!("Supporting source range exceeds media duration: {}",p.media_filename));}
            }else if p.asset.kind=="image"{
                if p.source_start_us!=0{return Err("Still image source start must be zero".into());}
            }else{return Err("Unsupported supporting media type".into());}
            let d=p.duration_us();
            shots.push(Shot{asset:p.asset.clone(),start_us:timeline_cursor,duration_us:d,speed:1.0,trim_us:p.source_start_us});
            timeline_cursor=timeline_cursor.checked_add(d).ok_or("Expanded timeline overflow")?;
            index+=1;
        }
    }
    let part_start=timeline_cursor;
    append_main_visual_range(main_shots,source_cursor,narration_duration_us,&mut timeline_cursor,&mut shots)?;
    if narration_duration_us>source_cursor{narration_parts.push(NarrationPart{source_start_us:source_cursor,timeline_start_us:part_start,duration_us:narration_duration_us-source_cursor});}
    let result=SupportingAssembly{shots,narration_parts,placements:ordered,narration_duration_us,total_duration_us:timeline_cursor};
    validate_supporting_assembly(&result)?;
    Ok(result)
}
pub fn validate_supporting_assembly(plan:&SupportingAssembly)->Result<(),String>{
    validate(&plan.shots,plan.total_duration_us)?;
    let(mut source_cursor,mut timeline_cursor,mut pi)=(0_u64,0_u64,0_usize);
    while pi<plan.placements.len()&&plan.placements[pi].anchor_us==source_cursor {
        timeline_cursor=timeline_cursor.checked_add(plan.placements[pi].duration_us()).ok_or("Supporting duration overflow")?;
        pi+=1;
    }
    for part in &plan.narration_parts{
        if part.source_start_us!=source_cursor||part.duration_us==0||part.timeline_start_us!=timeline_cursor{
            return Err("Narration parts contain a gap, overlap or invalid placement".into());
        }
        source_cursor=source_cursor.checked_add(part.duration_us).ok_or("Narration source overflow")?;
        timeline_cursor=timeline_cursor.checked_add(part.duration_us).ok_or("Narration timeline overflow")?;
        while pi<plan.placements.len()&&plan.placements[pi].anchor_us==source_cursor{
            timeline_cursor=timeline_cursor.checked_add(plan.placements[pi].duration_us()).ok_or("Supporting duration overflow")?;
            pi+=1;
        }
    }
    if source_cursor!=plan.narration_duration_us||timeline_cursor!=plan.total_duration_us||pi!=plan.placements.len(){
        return Err("Narration parts do not exactly cover source and expanded timeline".into());
    }
    Ok(())
}

/// Read-only validation and structural analysis of the narration sidecar.
/// The original JSON is never rewritten by this function.
#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct NarrationKeywordSegment {
    pub id:String,
    pub start:f64,
    pub end:f64,
    pub caption:String,
    pub keywords:Vec<String>,
}
#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct NarrationKeyword {
    pub keyword:String,
    pub frequency:usize,
    pub segment_ids:Vec<String>,
}
#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct NarrationJsonAnalysis {
    pub status:String,
    pub json_path:String,
    pub segment_count:usize,
    pub caption_count:usize,
    pub has_segment_ids:bool,
    pub master_keywords:Vec<NarrationKeyword>,
    pub segments:Vec<NarrationKeywordSegment>,
    pub error:Option<String>,
}
fn caption_matches_group(caption:&str,group:&str)->bool {
    crate::c_builder_intelligence::caption_matches_group(caption,group)
}
pub fn analyze_narration_segments(
    audio:&Path,
    parsed:Option<&crate::c_builder_intelligence::NarrationAnalysis>,
    error:Option<String>,
    available_groups:&[String],
)->NarrationJsonAnalysis {
    let mut result=NarrationJsonAnalysis {
        status:"Failed".into(),
        json_path:audio.with_extension("json").to_string_lossy().into_owned(),
        ..Default::default()
    };
    let Some(parsed)=parsed else {
        result.error=Some(error.unwrap_or_else(||"Matching narration JSON not found".into()));
        return result;
    };
    for segment in &parsed.segments {
        let keywords=available_groups.iter()
            .filter(|group|crate::c_builder_intelligence::caption_matches_group(&segment.text,group))
            .cloned().collect::<Vec<_>>();
        result.segments.push(NarrationKeywordSegment {
            id:segment.id.clone(),
            start:segment.start_us as f64/1_000_000.0,
            end:segment.end_us as f64/1_000_000.0,
            caption:segment.text.clone(),
            keywords:keywords.clone(),
        });
        for keyword in keywords {
            if let Some(existing)=result.master_keywords.iter_mut().find(|item|item.keyword==keyword) {
                existing.frequency+=1;
                existing.segment_ids.push(segment.id.clone());
            } else {
                result.master_keywords.push(NarrationKeyword {
                    keyword,frequency:1,segment_ids:vec![segment.id.clone()],
                });
            }
        }
    }
    result.segment_count=parsed.segments.len();
    result.caption_count=parsed.segments.len();
    result.has_segment_ids=parsed.has_segment_ids;
    result.status="Completed".into();
    result
}
pub fn analyze_narration_json(audio:&Path,duration:f64,available_groups:&[String])->NarrationJsonAnalysis {
    match crate::c_builder_intelligence::load_for_audio(audio,duration) {
        Ok(parsed)=>analyze_narration_segments(audio,parsed.as_ref(),None,available_groups),
        Err(error)=>analyze_narration_segments(audio,None,Some(error),available_groups),
    }
}
pub fn narration_seconds(path: &Path) -> Result<f64, String> {
    let summary = media::probe(&path.to_string_lossy())?;
    if summary.kind != MediaKind::Audio { return Err("Please select an audio narration".into()); }
    let seconds = summary.duration.ok_or("Narration has no audio duration")?;
    if seconds <= 0.0 || !seconds.is_finite() { return Err("Invalid narration duration".into()); }
    Ok(seconds)
}
fn direct_child_dir(parent: &Path, name: &str) -> Result<Option<PathBuf>, String> {
    let candidate = parent.join(name);
    let metadata = match fs::symlink_metadata(&candidate) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("{}: {error}", candidate.display())),
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(format!("Expected a real directory: {}", candidate.display()));
    }
    let actual = candidate.canonicalize().map_err(|e| e.to_string())?;
    if actual.parent() != Some(parent) {
        return Err(format!("Intro directory escapes its parent: {}", candidate.display()));
    }
    Ok(Some(actual))
}
pub(crate) fn direct_child_dir_case_insensitive(parent: &Path, name: &str) -> Result<Option<PathBuf>, String> {
    let mut found=None;
    for entry in fs::read_dir(parent).map_err(|e|format!("{}: {e}",parent.display()))? {
        let entry=entry.map_err(|e|e.to_string())?;
        if !entry.file_name().to_string_lossy().eq_ignore_ascii_case(name) { continue; }
        let candidate=entry.path();
        let metadata=entry.file_type().map_err(|e|e.to_string())?;
        if metadata.is_symlink() || !metadata.is_dir() {
            return Err(format!("Expected a real directory: {}",candidate.display()));
        }
        let actual=candidate.canonicalize().map_err(|e|e.to_string())?;
        if actual.parent()!=Some(parent) {
            return Err(format!("Intro directory escapes its parent: {}",candidate.display()));
        }
        if found.replace(actual).is_some() {
            return Err(format!("Multiple case-insensitive '{name}' directories exist in {}",parent.display()));
        }
    }
    Ok(found)
}
fn direct_child_project_dir(parent: &Path, project_name: &str) -> Result<Option<PathBuf>, String> {
    let expected=project_intro_slug(project_name);
    if expected.is_empty() { return Ok(None); }
    let mut found=None;
    for entry in fs::read_dir(parent).map_err(|e|format!("{}: {e}",parent.display()))? {
        let entry=entry.map_err(|e|e.to_string())?;
        let metadata=entry.file_type().map_err(|e|e.to_string())?;
        if metadata.is_symlink() || !metadata.is_dir() { continue; }
        let folder_name=entry.file_name().to_string_lossy().into_owned();
        if project_intro_slug(&folder_name)!=expected { continue; }
        let candidate=entry.path();
        let actual=candidate.canonicalize().map_err(|e|e.to_string())?;
        if actual.parent()!=Some(parent) {
            return Err(format!("Project intro directory escapes its root: {}",candidate.display()));
        }
        if found.replace(actual).is_some() {
            return Err(format!("Multiple intro folders match project '{project_name}' in {}",parent.display()));
        }
    }
    Ok(found)
}
fn direct_child_file(parent: &Path, name: &str) -> Result<Option<PathBuf>, String> {
    let candidate = parent.join(name);
    let metadata = match fs::symlink_metadata(&candidate) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("{}: {error}", candidate.display())),
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(format!("Expected a regular intro media file: {}", candidate.display()));
    }
    let actual = candidate.canonicalize().map_err(|e| e.to_string())?;
    if actual.parent() != Some(parent) {
        return Err(format!("Intro media escapes its project folder: {}", candidate.display()));
    }
    Ok(Some(actual))
}
/// Locate the one shared background-music file at
/// Desktop/Scene builder/music/music.mp3. Absence is intentionally non-fatal.
pub fn shared_music_folder(desktop: &Path) -> Result<Option<PathBuf>, String> {
    let desktop = match desktop.canonicalize() {
        Ok(path) => path,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    let Some(library) = direct_child_dir(&desktop, "Scene builder")? else { return Ok(None); };
    direct_child_dir(&library, "music")
}
pub fn shared_background_music_path(desktop: &Path) -> Result<Option<PathBuf>, String> {
    let Some(folder) = shared_music_folder(desktop)? else { return Ok(None); };
    direct_child_file(&folder, "music.mp3")
}
pub fn load_shared_background_music(desktop: &Path) -> Result<Option<IntroAudio>, String> {
    shared_background_music_path(desktop)?
        .map(|path| probe_intro_audio(&path))
        .transpose()
}
/// Lightweight source identity for MCP status/revision checks; never probes or
/// decodes music on the UI thread. Errors remain visible without blocking Cancel.
pub fn background_music_source(desktop: &Path) -> serde_json::Value {
    let inspect = || -> Result<serde_json::Value, String> {
        let Some(path) = shared_background_music_path(desktop)? else {
            return Ok(serde_json::json!({"available":false}));
        };
        let metadata = fs::metadata(&path).map_err(|error|error.to_string())?;
        Ok(serde_json::json!({"available":true,"path":path,
            "size":metadata.len(),"modifiedNs":stamp(&metadata)}))
    };
    inspect().unwrap_or_else(|error|serde_json::json!({"available":false,"error":error}))
}
pub fn project_intro_slug(project_name: &str) -> String {
    let mut slug = String::new();
    let mut separator = false;
    for character in project_name.trim().chars() {
        if character.is_alphanumeric() {
            if separator && !slug.is_empty() { slug.push('-'); }
            separator = false;
            for lower in character.to_lowercase() { slug.push(lower); }
        } else {
            separator = true;
        }
    }
    slug.trim_matches('-').to_owned()
}
pub fn project_intro_folder_in_root(root: &Path, project_name: &str) -> Result<Option<PathBuf>, String> {
    if project_intro_slug(project_name).is_empty() { return Ok(None); }
    let metadata=match fs::symlink_metadata(root) {
        Ok(metadata)=>metadata,
        Err(error) if error.kind()==std::io::ErrorKind::NotFound=>return Ok(None),
        Err(error)=>return Err(error.to_string()),
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(format!("Expected a real intro root directory: {}",root.display()));
    }
    let canonical=root.canonicalize().map_err(|e|e.to_string())?;
    direct_child_project_dir(&canonical,project_name)
}
pub fn project_intro_folder(desktop: &Path, project_name: &str) -> Result<Option<PathBuf>, String> {
    let desktop=match desktop.canonicalize() {
        Ok(path)=>path,
        Err(error) if error.kind()==std::io::ErrorKind::NotFound=>return Ok(None),
        Err(error)=>return Err(error.to_string()),
    };
    let Some(library)=direct_child_dir_case_insensitive(&desktop,"Scene builder")? else {return Ok(None);};
    let Some(intro_root)=direct_child_dir_case_insensitive(&library,"intro")? else {return Ok(None);};
    project_intro_folder_in_root(&intro_root,project_name)
}
fn is_intro_video_path(path: &Path) -> bool {
    matches!(path.extension().unwrap_or_default().to_string_lossy().to_ascii_lowercase().as_str(),
        "mp4" | "m4v" | "mov" | "mkv" | "webm" | "avi")
}
pub fn project_intro_available_in_root(root: &Path, project_name: &str) -> bool {
    let Ok(Some(folder)) = project_intro_folder_in_root(root, project_name) else { return false; };
    collect_direct(&folder).is_ok_and(|files| files.iter().any(|path| is_intro_video_path(path)))
}
pub fn project_intro_available(desktop: &Path, project_name: &str) -> bool {
    let Ok(Some(folder)) = project_intro_folder(desktop, project_name) else { return false; };
    collect_direct(&folder).is_ok_and(|files| files.iter().any(|path| is_intro_video_path(path)))
}
pub fn is_project_intro_path(path: &Path) -> bool {
    let original=path;
    let mut current=path;
    while let Some(parent)=current.parent() {
        if current.file_name().is_some_and(|name|name.to_string_lossy().eq_ignore_ascii_case("intro"))
            && parent.file_name().is_some_and(|name|name.to_string_lossy().eq_ignore_ascii_case("Scene builder")) {
            // Scene builder/intro is the shared root. Only a child of that root
            // is project-specific and excluded from ordinary media libraries.
            return current!=original;
        }
        current=parent;
    }
    false
}
pub(crate) fn load_project_intro_in_folder(
    folder: &Path,
    project_name: &str,
    settings: ProjectIntroSettings,
) -> Result<Option<ProjectIntro>, String> {
    let settings = settings.validate()?;
    let files=match collect_direct(folder) {
        Ok(files)=>files,
        Err(_) if !folder.is_dir()=>return Ok(None),
        Err(error)=>return Err(error),
    };
    let mut videos = Vec::new();
    for path in files.into_iter().filter(|path| is_intro_video_path(path)) {
        // One damaged or unsupported file must not prevent the remaining
        // valid intro clips from being assembled.
        if let Ok(asset) = probe_intro_video(&path, project_name) {
            if asset.duration.is_some_and(|duration| duration >= 0.25) {
                videos.push(asset);
            }
        }
    }
    if videos.is_empty() { return Ok(None); }

    let narration = direct_child_file(folder, "intro narration.mp3").ok().flatten()
        .and_then(|path| probe_intro_audio(&path).ok());
    let music = direct_child_file(folder, "intro music.mp3").ok().flatten()
        .and_then(|path| probe_intro_audio(&path).ok());

    let automatic_duration = narration.as_ref().map_or_else(
        || videos.iter().map(|asset| asset.duration.unwrap_or(0.0)
            .clamp(settings.min_clip_seconds, settings.max_clip_seconds)).sum(),
        |audio| audio.duration,
    );
    if !automatic_duration.is_finite() || automatic_duration <= 0.0 || automatic_duration > 86_400.0 {
        return Err("Automatic intro duration must be between 0 and 24 hours".into());
    }
    let requested_duration = if settings.automatic_duration || settings.manual_duration_seconds <= 0.0 {
        automatic_duration
    } else {
        settings.manual_duration_seconds
    };
    // A manual duration may extend the intro, but it must never truncate its
    // narration. Automatic mode already matches the narration exactly.
    let duration = narration.as_ref().map_or(requested_duration, |audio|
        requested_duration.max(audio.duration));
    let clips = plan_project_intro_clips(&videos, duration, settings)?;
    Ok(Some(ProjectIntro {
        folder: folder.to_string_lossy().into_owned(),
        clips,
        duration,
        automatic_duration,
        narration,
        music,
    }))
}
pub fn load_project_intro_from_root(
    root: &Path,
    project_name: &str,
    settings: ProjectIntroSettings,
) -> Result<Option<ProjectIntro>, String> {
    let Some(folder) = project_intro_folder_in_root(root, project_name)? else { return Ok(None); };
    load_project_intro_in_folder(&folder, project_name, settings)
}
pub fn load_project_intro(
    desktop: &Path,
    project_name: &str,
    settings: ProjectIntroSettings,
) -> Result<Option<ProjectIntro>, String> {
    let Some(folder) = project_intro_folder(desktop, project_name)? else { return Ok(None); };
    load_project_intro_in_folder(&folder, project_name, settings)
}
pub fn plan_project_intro_clips(
    videos: &[Asset],
    total_duration: f64,
    settings: ProjectIntroSettings,
) -> Result<Vec<ProjectIntroClip>, String> {
    let settings = settings.validate()?;
    if videos.is_empty() { return Err("Project intro has no valid video clips".into()); }
    if !total_duration.is_finite() || total_duration <= 0.0 || total_duration > 86_400.0 {
        return Err("Project intro duration must be between 0 and 24 hours".into());
    }
    let valid = videos.iter().filter(|asset| asset.kind == "video")
        .filter_map(|asset| asset.duration.filter(|duration| duration.is_finite() && *duration >= 0.25))
        .collect::<Vec<_>>();
    if valid.len() != videos.len() {
        return Err("Project intro contains a video without a usable source duration".into());
    }

    // The total duration is authoritative (normally the intro narration).
    // Use as many distinct sources as can fit without violating the configured
    // clip range. When there is not enough time for every source, retain the
    // longest eligible sources and repeat those; never create undersized clips.
    let mut ranked = videos.iter().enumerate().collect::<Vec<_>>();
    ranked.sort_by(|(left_index, left), (right_index, right)| {
        right.duration.unwrap_or(0.0).total_cmp(&left.duration.unwrap_or(0.0))
            .then_with(|| left.path.cmp(&right.path))
            .then_with(|| left_index.cmp(right_index))
    });

    let minimum_segments = (total_duration / settings.max_clip_seconds).ceil().max(1.0) as usize;
    // A total shorter than the requested minimum cannot be divided into
    // minimum-sized clips. In that one unavoidable case, use a single clip
    // and preserve the exact narration duration.
    let maximum_segments = if total_duration + 0.000_001 < settings.min_clip_seconds {
        1
    } else {
        (total_duration / settings.min_clip_seconds).floor().max(1.0).min(50_000.0) as usize
    };
    if minimum_segments > 50_000 || minimum_segments > maximum_segments {
        return Err("Intro duration cannot be divided into clips within the configured minimum and maximum".into());
    }

    let first_segment_count = minimum_segments
        .max(ranked.len().min(maximum_segments))
        .max(1);
    let mut selected_plan: Option<(usize, Vec<&Asset>)> = None;
    for segment_count in first_segment_count..=maximum_segments {
        let segment_duration = total_duration / segment_count as f64;
        if segment_duration > settings.max_clip_seconds + 0.001 {
            continue;
        }
        if total_duration + 0.000_001 >= settings.min_clip_seconds
            && segment_duration + 0.001 < settings.min_clip_seconds {
            continue;
        }

        // A short source may be slowed by at most 16x. If the current segment
        // size excludes some sources, try one more segment before giving up;
        // that may make more distinct clips eligible while keeping the minimum.
        let eligible = ranked.iter()
            .filter(|(_, asset)| asset.duration.unwrap_or(0.0) * 16.0 + 0.001 >= segment_duration)
            .map(|(_, asset)| *asset)
            .collect::<Vec<_>>();
        let required_unique = ranked.len().min(segment_count);
        if eligible.is_empty() {
            continue;
        }
        if eligible.len() < required_unique && segment_count < maximum_segments {
            continue;
        }
        let selected = eligible.into_iter().take(segment_count).collect::<Vec<_>>();
        selected_plan = Some((segment_count, selected));
        break;
    }

    let (segment_count, selected) = selected_plan.ok_or(
        "No available intro video can fill the configured clip duration within the 16x slow-motion limit"
    )?;
    if selected.is_empty() || segment_count > 50_000 {
        return Err("Project intro would require an invalid number of video segments".into());
    }

    let base_duration = total_duration / segment_count as f64;
    if !base_duration.is_finite() || base_duration <= 0.0 {
        return Err("Project intro could not be divided into valid video segments".into());
    }

    let mut occurrences = HashMap::<String, usize>::new();
    let mut clips = Vec::with_capacity(segment_count);
    let mut elapsed = 0.0;
    for index in 0..segment_count {
        let asset = selected[index % selected.len()];
        let source_duration = asset.duration.expect("validated intro source duration");
        let duration = if index + 1 == segment_count {
            (total_duration - elapsed).max(0.0)
        } else {
            base_duration
        };
        if duration <= 0.0 { continue; }
        if total_duration + 0.000_001 >= settings.min_clip_seconds
            && (duration + 0.001 < settings.min_clip_seconds
                || duration > settings.max_clip_seconds + 0.001) {
            return Err("Generated intro segment violates the configured minimum or maximum duration".into());
        }

        let speed = if source_duration < duration {
            source_duration / duration
        } else {
            1.0
        };
        if !(0.0625..=16.0).contains(&speed) {
            return Err(format!("Intro source cannot fill its segment within the 16x slow-motion limit: {}", asset.path));
        }
        let consumed_source = duration * speed;
        let occurrence = occurrences.entry(asset.path.clone()).or_default();
        let source_start = if speed >= 1.0 && *occurrence > 0 {
            let candidate = (*occurrence as f64 * consumed_source) % source_duration;
            if candidate + consumed_source <= source_duration + 0.0001 { candidate } else { 0.0 }
        } else {
            0.0
        };
        *occurrence += 1;
        clips.push(ProjectIntroClip {
            asset: asset.clone(),
            source_start,
            duration,
            speed,
        });
        elapsed += duration;
    }
    if clips.is_empty() || (elapsed - total_duration).abs() > 0.001 {
        return Err("Project intro segments do not cover the requested duration".into());
    }
    Ok(clips)
}

fn probe_intro_video(path: &Path, project_name: &str) -> Result<Asset, String> {
    let metadata = fs::metadata(path).map_err(|e| e.to_string())?;
    let name = path.to_string_lossy().into_owned();
    let summary = media::probe(&name).map_err(|e| format!("Intro video probe failed: {e}"))?;
    if summary.kind != MediaKind::Video {
        return Err(format!("{} must contain video", path.file_name().unwrap_or_default().to_string_lossy()));
    }
    let duration = summary.duration.filter(|d| d.is_finite() && *d > 0.0)
        .ok_or("Intro video has no valid duration")?;
    let video = summary.video.as_ref().ok_or("Intro video stream metadata is missing")?;
    Ok(Asset {
        path: name,
        keyword: project_name.to_owned(),
        kind: "video".into(),
        size: metadata.len(),
        modified_ns: stamp(&metadata),
        duration: Some(duration),
        width: Some(video.width),
        height: Some(video.height),
        frame_rate: Some(video.frame_rate),
        frame_rate_fraction: Some(video.frame_rate_fraction.clone()),
        video_codec: Some(video.codec.clone()),
        audio_codec: summary.audio.as_ref().map(|audio| audio.codec.clone()),
        has_audio: summary.audio.is_some(),
        used_count: 0,
    })
}
pub(crate) fn probe_intro_audio(path: &Path) -> Result<IntroAudio, String> {
    let metadata = fs::metadata(path).map_err(|e| e.to_string())?;
    let name = path.to_string_lossy().into_owned();
    let summary = media::probe(&name).map_err(|e| format!("Intro audio probe failed: {e}"))?;
    if summary.kind != MediaKind::Audio || summary.audio.is_none() {
        return Err(format!("{} must contain audio", path.file_name().unwrap_or_default().to_string_lossy()));
    }
    let duration = summary.duration.filter(|d| d.is_finite() && *d > 0.0)
        .ok_or("Intro audio has no valid duration")?;
    Ok(IntroAudio {
        path: name,
        duration,
        size: metadata.len(),
        modified_ns: stamp(&metadata),
        audio_codec: summary.audio.as_ref().map(|audio| audio.codec.clone()),
    })
}
fn verify_intro_file(path: &str, folder: &Path, size: u64, modified_ns: u64) -> Result<PathBuf, String> {
    let source = Path::new(path);
    let metadata = fs::symlink_metadata(source).map_err(|e| e.to_string())?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(format!("Intro media is no longer a regular file: {}", source.display()));
    }
    let actual = source.canonicalize().map_err(|e| e.to_string())?;
    if actual != source || actual.parent() != Some(folder) {
        return Err(format!("Intro media moved outside its project folder: {}", source.display()));
    }
    if metadata.len() != size || stamp(&metadata) != modified_ns {
        return Err(format!("Intro media changed after discovery: {}", source.display()));
    }
    Ok(actual)
}
pub(crate) fn intro_audio_item(asset: &IntroAudio, id: String) -> MediaItem {
    MediaItem {
        id,
        path: asset.path.clone(),
        name: Path::new(&asset.path).file_name().unwrap_or_default().to_string_lossy().into_owned(),
        duration: Some(asset.duration),
        kind: MediaKind::Audio,
        audio_codec: asset.audio_codec.clone(),
        has_audio: true,
        ..MediaItem::default()
    }
}
/// Convert supporting placements from narration-source time to expanded timeline time.
/// Consecutive placements at one anchor are kept contiguous and are ducked as one interval.
pub fn supporting_music_duck_intervals(plan: Option<&SupportingAssembly>) -> Vec<(u64, u64)> {
    let Some(plan) = plan else { return Vec::new(); };
    let mut placements = plan.placements.iter().collect::<Vec<_>>();
    placements.sort_by_key(|p| p.anchor_us);
    let mut added = 0_u64;
    let mut intervals: Vec<(u64, u64)> = Vec::new();
    for placement in placements {
        let start = placement.anchor_us.saturating_add(added);
        let end = start.saturating_add(placement.duration_us());
        if end > start {
            if let Some(last) = intervals.last_mut() {
                if start <= last.1.saturating_add(1_000_000) {
                    last.1 = last.1.max(end);
                } else {
                    intervals.push((start, end));
                }
            } else {
                intervals.push((start, end));
            }
        }
        added = added.saturating_add(placement.duration_us());
    }
    intervals
}

/// C Builder background music uses a dedicated track below narration and intro audio.
const BACKGROUND_MUSIC_TRACK_ID: &str = "T5";
const MAX_BACKGROUND_MUSIC_CLIPS: usize = 10_000;

/// Add source-bounded shared background-music repeats on T5, after the intro and across the
/// complete expanded narration timeline. Ducking keyframes affect this clip only.
pub fn add_background_music(
    project: &mut Project,
    audio: Option<&IntroAudio>,
    intro_duration: f64,
    narration_timeline_duration: f64,
    supporting: Option<&SupportingAssembly>,
    settings: BackgroundMusicSettings,
) -> Result<bool, String> {
    let settings = settings.validate_for_use()?;
    project.extra.insert("cBuilderBackgroundMusic".into(), serde_json::json!({
        "enabled": settings.enabled,
        "normalVolume": settings.normal_volume,
        "supportingVolume": settings.supporting_volume,
        "trackId": BACKGROUND_MUSIC_TRACK_ID,
        "mediaPath": audio.map(|item| item.path.as_str())
    }));
    if !settings.enabled { return Ok(false); }
    let Some(audio) = audio else { return Ok(false); };
    if !intro_duration.is_finite() || intro_duration < 0.0
        || !narration_timeline_duration.is_finite() || narration_timeline_duration <= 0.0 {
        return Err("Invalid background music timeline boundaries".into());
    }
    let source = Path::new(&audio.path);
    let metadata = fs::symlink_metadata(source).map_err(|e| format!("Background music is unavailable: {e}"))?;
    if metadata.file_type().is_symlink() || !metadata.is_file()
        || metadata.len() != audio.size || stamp(&metadata) != audio.modified_ns {
        return Err("Shared background music changed after discovery".into());
    }
    let actual = source.canonicalize().map_err(|e| e.to_string())?;
    // Shared music and project-package music are both valid sources. The
    // caller performs source-specific discovery; generation only requires
    // the exact, non-symlink regular file discovered earlier.
    if actual != source {
        return Err("Background music source is no longer at its validated path".into());
    }
    if !audio.duration.is_finite() || audio.duration <= 0.0 {
        return Err("Shared background music has no valid duration".into());
    }
    let total_end = intro_duration + narration_timeline_duration;
    if !total_end.is_finite() || total_end <= intro_duration {
        return Err("Invalid background music end boundary".into());
    }
    let repeat_count=(narration_timeline_duration/audio.duration).ceil();
    if !repeat_count.is_finite()||repeat_count>MAX_BACKGROUND_MUSIC_CLIPS as f64 {
        return Err(format!("Background music would require more than {MAX_BACKGROUND_MUSIC_CLIPS} repeat clips; use a longer music source"));
    }
    let media_id = format!("m{}", project.media.len() + 1);
    project.media.push(intro_audio_item(audio, media_id.clone()));
    if project.active().track(BACKGROUND_MUSIC_TRACK_ID).is_none() {
        project.active_mut().tracks.push(Track { id: BACKGROUND_MUSIC_TRACK_ID.into(), ..Track::default() });
    }
    let mut clip_number = project.active().clips.iter()
        .filter_map(|clip| clip.id.strip_prefix('c').and_then(|n| n.parse::<usize>().ok()))
        .max().unwrap_or(0) + 1;
    const RAMP_SECONDS: f64 = 0.5;
    let mut keys: Vec<(f64, f64)> = vec![(0.0, settings.normal_volume), (1.0, settings.normal_volume)];
    for (start_us, end_us) in supporting_music_duck_intervals(supporting) {
        let start = start_us as f64 / 1_000_000.0;
        let end = end_us as f64 / 1_000_000.0;
        let down_at = (start - RAMP_SECONDS).max(0.0).min(narration_timeline_duration);
        let low_at = start.max(0.0).min(narration_timeline_duration);
        let high_at = end.max(0.0).min(narration_timeline_duration);
        let up_at = (end + RAMP_SECONDS).max(0.0).min(narration_timeline_duration);
        if down_at <= narration_timeline_duration {
            keys.push((down_at / narration_timeline_duration, settings.normal_volume));
            keys.push((low_at / narration_timeline_duration, settings.supporting_volume));
            keys.push((high_at / narration_timeline_duration, settings.supporting_volume));
            keys.push((up_at / narration_timeline_duration, settings.normal_volume));
        }
    }
    keys.sort_by(|a,b| a.0.total_cmp(&b.0));
    let mut compact: Vec<(f64,f64)> = Vec::new();
    for key in keys {
        if let Some(last) = compact.last_mut() {
            if (last.0-key.0).abs() < 0.000_001 { last.1=key.1; continue; }
        }
        compact.push(key);
    }
    // Split the global envelope at source-repeat boundaries, interpolating
    // boundary gains so ducking remains continuous across adjacent clips.
    let gain_at = |at: f64| -> f64 {
        let i = compact.partition_point(|key| key.0 < at);
        if i == 0 { return compact[0].1; }
        if i == compact.len() { return compact[i - 1].1; }
        let (x0, y0) = compact[i - 1];
        let (x1, y1) = compact[i];
        y0 + (y1 - y0) * ((at - x0) / (x1 - x0))
    };
    let mut offset = 0.0;
    while offset < narration_timeline_duration {
        let duration = audio.duration.min(narration_timeline_duration - offset);
        let next = offset + duration;
        if next <= offset { return Err("Background music repeat cannot advance timeline".into()); }
        let lo = offset / narration_timeline_duration;
        let hi = next / narration_timeline_duration;
        let music_name = source.file_name().map(|name| name.to_string_lossy().into_owned())
            .filter(|name| !name.is_empty()).unwrap_or_else(|| "Background music".into());
        let mut clip = Clip::blank(format!("c{clip_number}"), BACKGROUND_MUSIC_TRACK_ID,
            ClipKind::Audio, &music_name, intro_duration + offset, duration);
        clip.media_id = media_id.clone();
        clip.volume = settings.normal_volume;
        let mut local = vec![(0.0, gain_at(lo))];
        local.extend(compact.iter().filter(|key| key.0 > lo && key.0 < hi)
            .map(|&(at, value)| ((at - lo) / (hi - lo), value)));
        local.push((1.0, gain_at(hi)));
        clip.keys = local.into_iter().map(|(at, value)| ClipKey {
            property: KeyProperty::Volume, at: at.clamp(0.0, 1.0), value, ease: KeyEase::LINEAR
        }).collect();
        project.active_mut().clips.push(Arc::new(clip));
        clip_number += 1;
        offset = next;
    }
    Ok(true)
}
pub fn main_narration_clip_id(shot_count: usize, intro: Option<&ProjectIntro>) -> String {
    format!("c{}", shot_count + intro.map_or(0, ProjectIntro::clip_count) + 1)
}
fn media_item(asset: &Asset, id: String) -> MediaItem {
    MediaItem {
        id, path: asset.path.clone(),
        name: Path::new(&asset.path).file_name().unwrap_or_default().to_string_lossy().into_owned(),
        duration: asset.duration,
        kind: if asset.kind == "image" { MediaKind::Image } else { MediaKind::Video },
        width: asset.width, height: asset.height, frame_rate: asset.frame_rate,
        frame_rate_fraction: asset.frame_rate_fraction.clone(),
        video_codec: asset.video_codec.clone(), audio_codec: asset.audio_codec.clone(),
        has_audio: asset.has_audio, ..MediaItem::default()
    }
}
/// Write a fully authored native Concat document without invoking the keyword shot planner.
pub fn write_native_document_with_sidecars<F>(
    document: &serde_json::Value,
    parent: &Path,
    name: &str,
    sidecars: F,
) -> Result<PathBuf, String>
where
    F: FnOnce(&Path) -> Result<(), String>,
{
    let project = doc::from_document(document)
        .ok_or_else(|| doc::document_read_error(document))?;
    let active = project.active();
    let normalized = doc::to_document(&DocumentSettings {
        name: name.to_owned(),
        width: active.video.width,
        height: active.video.height,
        rate_num: active.video.rate_num,
        rate_den: active.video.rate_den,
    }, &project);
    if doc::from_document(&normalized).is_none() {
        return Err("AI-authored project failed Concat round-trip verification".into());
    }

    let base_name = concat_project::naming::basename(name);
    let mut chosen = None;
    for number in 1..10_000 {
        let folder_name = concat_project::naming::numbered(&base_name, number);
        let root = parent.join(&folder_name);
        match fs::create_dir(&root) {
            Ok(()) => { chosen = Some((root, folder_name)); break; }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(format!("Could not create project directory: {error}")),
        }
    }
    let (root, folder_name) = chosen.ok_or("Too many project name collisions")?;
    let outcome = (|| -> Result<(), String> {
        let document = doc::to_document(&DocumentSettings {
            name: folder_name,
            width: active.video.width,
            height: active.video.height,
            rate_num: active.video.rate_num,
            rate_den: active.video.rate_den,
        }, &project);
        let pending = root.join("concat.json.pending");
        let bytes = serde_json::to_vec_pretty(&document).map_err(|error| error.to_string())?;
        use std::io::Write;
        let mut file = fs::OpenOptions::new().write(true).create_new(true).open(&pending)
            .map_err(|error| error.to_string())?;
        file.write_all(&bytes).and_then(|_| file.sync_all()).map_err(|error| error.to_string())?;
        sidecars(&root)?;
        fs::rename(&pending, root.join("concat.json")).map_err(|error| error.to_string())?;
        Ok(())
    })();
    if outcome.is_err() {
        let _ = fs::remove_dir_all(&root);
    }
    outcome.map(|()| root)
}

pub fn write_native(shots: &[Shot], narration: &Path, duration: f64,
    parent: &Path, name: &str) -> Result<PathBuf, String> {
    write_native_with_profile(shots,narration,duration,parent,name,None)
}
pub fn write_native_with_profile(shots:&[Shot],narration:&Path,duration:f64,parent:&Path,name:&str,
    profile:Option<&concat_project::planning::Profile>)->Result<PathBuf,String>{
    write_native_with_profile_and_sidecars(shots,narration,duration,parent,name,profile,|_|Ok(()))
}
/// Write the native project with its optional project-specific intro.
pub fn write_native_with_project_intro_and_sidecars<F>(shots:&[Shot],narration:&Path,duration:f64,parent:&Path,name:&str,
    profile:Option<&concat_project::planning::Profile>,intro:Option<&ProjectIntro>,sidecars:F)->Result<PathBuf,String>
where F:FnOnce(&Path)->Result<(),String>{
    write_native_with_supporting_and_sidecars(shots,narration,duration,parent,name,profile,intro,None,sidecars)
}
/// Publish concat.json last, only after all required companion files succeed.
pub fn write_native_with_profile_and_sidecars<F>(shots:&[Shot],narration:&Path,duration:f64,parent:&Path,name:&str,
    profile:Option<&concat_project::planning::Profile>,sidecars:F)->Result<PathBuf,String>
where F:FnOnce(&Path)->Result<(),String>{
    write_native_with_project_intro_and_sidecars(shots,narration,duration,parent,name,profile,None,sidecars)
}
pub fn write_native_with_supporting_and_sidecars<F>(shots:&[Shot],narration:&Path,duration:f64,parent:&Path,name:&str,
    profile:Option<&concat_project::planning::Profile>,intro:Option<&ProjectIntro>,supporting:Option<&SupportingAssembly>,sidecars:F)->Result<PathBuf,String>
where F:FnOnce(&Path)->Result<(),String>{
    let music=match dirs::desktop_dir(){Some(desktop)=>load_shared_background_music(&desktop)?,None=>None};
    write_native_with_music_and_sidecars(shots,narration,duration,parent,name,profile,intro,supporting,music.as_ref(),BackgroundMusicSettings::default(),sidecars)
}
pub fn write_native_with_music_and_sidecars<F>(shots:&[Shot],narration:&Path,duration:f64,parent:&Path,name:&str,
    profile:Option<&concat_project::planning::Profile>,intro:Option<&ProjectIntro>,supporting:Option<&SupportingAssembly>,
    music:Option<&IntroAudio>,music_settings:BackgroundMusicSettings,sidecars:F)->Result<PathBuf,String>
where F:FnOnce(&Path)->Result<(),String>{
    write_native_with_sources_and_sidecars(shots,narration,duration,parent,name,profile,intro,supporting,music,music_settings,&[],sidecars)
}
pub fn write_native_with_sources_and_sidecars<F>(shots:&[Shot],narration:&Path,duration:f64,parent:&Path,name:&str,
    profile:Option<&concat_project::planning::Profile>,intro:Option<&ProjectIntro>,supporting:Option<&SupportingAssembly>,
    music:Option<&IntroAudio>,music_settings:BackgroundMusicSettings,sources:&[NarrationSource],sidecars:F)->Result<PathBuf,String>
where F:FnOnce(&Path)->Result<(),String>{
    write_native_with_package_and_sources_and_sidecars(shots,narration,duration,parent,name,profile,intro,supporting,
        music,music_settings,sources,None,sidecars)
}
pub fn write_native_with_package_and_sources_and_sidecars<F>(shots:&[Shot],narration:&Path,duration:f64,parent:&Path,name:&str,
    profile:Option<&concat_project::planning::Profile>,intro:Option<&ProjectIntro>,supporting:Option<&SupportingAssembly>,
    music:Option<&IntroAudio>,music_settings:BackgroundMusicSettings,sources:&[NarrationSource],
    package:Option<&crate::c_builder_package::ProjectPackage>,sidecars:F)->Result<PathBuf,String>
where F:FnOnce(&Path)->Result<(),String>{
    if let Some(package)=package{package.verify()?;}
    if let Some(profile)=profile {profile.validate()?;}
    let base_name=concat_project::naming::basename(name);
    let total = supporting.map_or((duration * 1_000_000.0).round() as u64, |plan| plan.total_duration_us);
    if let Some(plan)=supporting { if plan.total_duration_us != total { return Err("Expanded duration differs from assembled timeline".into()); } validate_supporting_assembly(plan)?; } else { validate(shots,total)?; }
    let mut chosen=None;
    for n in 1..10000 {
        let name=concat_project::naming::numbered(&base_name,n);
        let root=parent.join(&name);
        match fs::create_dir(&root) {
            Ok(())=>{chosen=Some((root,name));break;}
            Err(e) if e.kind()==std::io::ErrorKind::AlreadyExists=>continue,
            Err(e)=>return Err(format!("Could not create project directory: {e}")),
        }
    }
    let (root,name)=chosen.ok_or("Too many project name collisions")?;
    let outcome = (|| -> Result<(), String> {
        let source_duration=supporting.map_or(duration,|plan|plan.narration_duration_us as f64/1e6);
        let mut project=build_native_project_with_music(shots,narration,source_duration,&name,profile,intro,supporting,music,music_settings)?;
        apply_narration_sources(&mut project,sources)?;
        if let Some(package)=package{
            let intro_duration=intro.map_or(0.0,ProjectIntro::duration)
                +profile.map_or(0.0,|p|p.video_intro_seconds as f64);
            package.apply_timeline_instructions(&mut project,intro_duration,supporting)?;
        }
        let settings = DocumentSettings {
            name: name.to_owned(), width: 1920, height: 1080, rate_num: 30, rate_den: 1
        };
        let document = doc::to_document(&settings, &project);
        if doc::from_document(&document).is_none() {
            return Err("Generated project failed Concat round-trip verification".into());
        }
        let pending=root.join("concat.json.pending");
        let bytes=serde_json::to_vec_pretty(&document).map_err(|e|e.to_string())?;
        use std::io::Write;
        let mut file=fs::OpenOptions::new().write(true).create_new(true).open(&pending).map_err(|e|e.to_string())?;
        file.write_all(&bytes).and_then(|_|file.sync_all()).map_err(|e|e.to_string())?;
        drop(file);
        sidecars(&root)?;
        fs::rename(&pending,root.join("concat.json")).map_err(|e|e.to_string())?;
        Ok(())
    })();
    if outcome.is_err() { let _ = fs::remove_dir_all(&root); }
    outcome.map(|()| root)
}
/// Complete native assembly shared by preview, GUI/Live save and Headless save.
/// Resolves expanded narration timing once and applies the same music automation.
pub fn build_native_project_with_music(shots:&[Shot],narration:&Path,duration:f64,name:&str,
    profile:Option<&concat_project::planning::Profile>,intro:Option<&ProjectIntro>,
    supporting:Option<&SupportingAssembly>,music:Option<&IntroAudio>,
    music_settings:BackgroundMusicSettings)->Result<Project,String>{
    let mut project=build_native_project_with_supporting(shots,narration,duration,name,profile,intro,supporting)?;
    let expanded=supporting.map_or(duration,|plan|plan.total_duration_us as f64/1e6);
    add_background_music(&mut project,music,intro.map_or(0.0,ProjectIntro::duration),expanded,supporting,music_settings)?;
    Ok(project)
}
/// Construct the base native timeline without optional background music.
pub fn build_native_project(shots:&[Shot],narration:&Path,duration:f64,name:&str,
    profile:Option<&concat_project::planning::Profile>)->Result<Project,String>{
    build_native_project_with_intro(shots,narration,duration,name,profile,None)
}
pub fn build_native_project_with_intro(shots:&[Shot],narration:&Path,duration:f64,name:&str,
    profile:Option<&concat_project::planning::Profile>,intro:Option<&ProjectIntro>)->Result<Project,String>{
    build_native_project_with_supporting(shots,narration,duration,name,profile,intro,None)
}
pub fn build_native_project_with_supporting(shots:&[Shot],narration:&Path,duration:f64,name:&str,
    profile:Option<&concat_project::planning::Profile>,intro:Option<&ProjectIntro>,
    supporting:Option<&SupportingAssembly>)->Result<Project,String>{
    if let Some(plan)=supporting{
        if (plan.narration_duration_us as f64/1e6-duration).abs()>0.001{return Err("Supporting plan narration duration changed".into());}
        validate_supporting_assembly(plan)?;
    }else{validate(shots,(duration*1e6).round() as u64)?;}
    if let Some(profile)=profile{profile.validate()?;}
    let intro_duration=intro.map_or(0.0,ProjectIntro::duration);
    if !intro_duration.is_finite()||intro_duration<0.0{return Err("Invalid project intro duration".into());}
    let visual_shots=supporting.map(|p|p.shots.as_slice()).unwrap_or(shots);
    let mut project=Project::new();
    if let Some(profile)=profile{project.extra.insert("cBuilderPlanning".into(),serde_json::to_value(profile).map_err(|e|e.to_string())?);}
    let mut intro_video_ids=HashMap::<String,String>::new();
    let(mut intro_narration_id,mut intro_music_id)=(None,None);
    if let Some(intro)=intro{
        let folder=Path::new(&intro.folder).canonicalize().map_err(|e|e.to_string())?;
        if folder!=Path::new(&intro.folder)||!folder.is_dir(){return Err("Project intro folder changed after discovery".into());}
        if intro_duration<=0.0||intro.clips.is_empty(){return Err("Project intro has no valid video segments".into());}
        let mut intro_clip_total=0.0;
        for segment in &intro.clips {
            if !segment.duration.is_finite()||segment.duration<=0.0
                ||!segment.speed.is_finite()||!(0.0625..=16.0).contains(&segment.speed)
                ||!segment.source_start.is_finite()||segment.source_start<0.0 {
                return Err("Project intro contains invalid clip timing".into());
            }
            let source_duration=segment.asset.duration.filter(|value|value.is_finite()&&*value>0.0)
                .ok_or("Project intro source has no valid duration")?;
            if segment.source_start+segment.duration*segment.speed>source_duration+0.05 {
                return Err(format!("Intro clip trim exceeds source: {}",segment.asset.path));
            }
            let video_path=verify_intro_file(&segment.asset.path,&folder,segment.asset.size,segment.asset.modified_ns)?;
            if visual_shots.iter().any(|shot|shot.asset.path==video_path.to_string_lossy().as_ref()) {
                return Err("Project intro media cannot also be selected as main documentary media".into());
            }
            if !intro_video_ids.contains_key(&segment.asset.path) {
                let id=format!("m{}",project.media.len()+1);
                project.media.push(media_item(&segment.asset,id.clone()));
                intro_video_ids.insert(segment.asset.path.clone(),id);
            }
            intro_clip_total+=segment.duration;
        }
        if !intro_clip_total.is_finite()||(intro_clip_total-intro_duration).abs()>0.001 {
            return Err("Project intro segments do not match the configured total duration".into());
        }
        if let Some(audio)=&intro.narration{
            if !audio.duration.is_finite()||audio.duration<=0.0||audio.duration>intro_duration+0.001{return Err("Manual intro duration cannot be shorter than intro narration".into());}
            verify_intro_file(&audio.path,&folder,audio.size,audio.modified_ns)?;
            let id=format!("m{}",project.media.len()+1);project.media.push(intro_audio_item(audio,id.clone()));intro_narration_id=Some(id);
        }
        if let Some(audio)=&intro.music{
            if !audio.duration.is_finite()||audio.duration<=0.0{return Err("Intro music has no valid duration".into());}
            verify_intro_file(&audio.path,&folder,audio.size,audio.modified_ns)?;
            let id=format!("m{}",project.media.len()+1);project.media.push(intro_audio_item(audio,id.clone()));intro_music_id=Some(id);
        }
    }
    let supporting_paths:HashSet<String>=supporting.map(|p|p.placements.iter().map(|x|x.asset.path.clone()).collect()).unwrap_or_default();
    let mut media_ids:HashMap<String,String>=HashMap::new();
    for shot in visual_shots{
        let source=Path::new(&shot.asset.path);
        let metadata=fs::metadata(source).map_err(|_|format!("Missing source: {}",shot.asset.path))?;
        if metadata.len()!=shot.asset.size||stamp(&metadata)!=shot.asset.modified_ns{return Err(format!("Media changed since scanning: {}",shot.asset.path));}
        if !media_ids.contains_key(&shot.asset.path){
            let id=format!("m{}",project.media.len()+1);project.media.push(media_item(&shot.asset,id.clone()));media_ids.insert(shot.asset.path.clone(),id);
        }
    }
    let audio_path=narration.canonicalize().map_err(|e|e.to_string())?;
    let audio_name=audio_path.to_string_lossy().into_owned();
    let audio_id=format!("m{}",project.media.len()+1);
    project.media.push(MediaItem{id:audio_id.clone(),path:audio_name.clone(),
        name:audio_path.file_name().unwrap_or_default().to_string_lossy().into_owned(),
        duration:Some(duration),kind:MediaKind::Audio,audio_codec:None,has_audio:true,..MediaItem::default()});
    let timeline=project.active_mut();timeline.name=name.to_owned();
    let mut clip_number=1usize;
    if let Some(intro)=intro{
        let mut intro_start=0.0;
        for segment in &intro.clips {
            let filename=Path::new(&segment.asset.path).file_name().unwrap_or_default().to_string_lossy();
            let mut video=Clip::blank(format!("c{clip_number}"),"T1",ClipKind::Video,filename,intro_start,segment.duration);
            video.media_id=intro_video_ids[&segment.asset.path].clone();
            video.source_start=segment.source_start;
            video.speed=segment.speed;
            if intro.narration.is_some(){video.muted=Some(true);video.volume=0.0;}
            timeline.clips.push(Arc::new(video));
            intro_start+=segment.duration;
            clip_number+=1;
        }
        if let(Some(audio),Some(id))=(&intro.narration,intro_narration_id){
            let mut voice=Clip::blank(format!("c{clip_number}"),"T2",ClipKind::Audio,"intro narration.mp3",0.0,audio.duration.min(intro_duration));
            voice.media_id=id;timeline.clips.push(Arc::new(voice));clip_number+=1;
        }
        if let(Some(audio),Some(id))=(&intro.music,intro_music_id){
            let repeats=(intro_duration/audio.duration).ceil();
            if !repeats.is_finite()||repeats>MAX_BACKGROUND_MUSIC_CLIPS as f64 {
                return Err(format!("Intro music would require more than {MAX_BACKGROUND_MUSIC_CLIPS} repeat clips; use a longer music source"));
            }
            let mut offset=0.0;
            while offset<intro_duration {
                let remaining=intro_duration-offset;
                // Avoid a floating-point-sized extra repeat at the intro edge.
                let final_segment=remaining<=audio.duration+1e-9;
                let clip_duration=if final_segment{remaining}else{audio.duration};
                if clip_duration<=0.0{return Err("Intro music repeat cannot advance timeline".into());}
                let mut music=Clip::blank(format!("c{clip_number}"),"T4",ClipKind::Audio,"intro music.mp3",offset,clip_duration);
                // Fade only the last repeat; earlier loop boundaries stay at full gain.
                if final_segment{music.fade_out=clip_duration.min(2.0);}
                music.media_id=id.clone();timeline.clips.push(Arc::new(music));
                clip_number+=1;
                offset=if final_segment{intro_duration}else{offset+clip_duration};
            }
        }
    }
    for shot in visual_shots{
        let image=shot.asset.kind=="image";
        let mut clip=Clip::blank(format!("c{clip_number}"),"T1",
            if image{ClipKind::Image}else{ClipKind::Video},
            Path::new(&shot.asset.path).file_name().unwrap_or_default().to_string_lossy(),
            intro_duration+shot.start_us as f64/1e6,shot.duration_us as f64/1e6);
        clip.media_id=media_ids[&shot.asset.path].clone();clip.source_start=shot.trim_us as f64/1e6;clip.speed=shot.speed;
        // Ordinary documentary visuals stay muted as before. Supporting clips
        // retain their embedded source audio, matching the established T1 workflow.
        if !image&&!supporting_paths.contains(&shot.asset.path){clip.muted=Some(true);clip.volume=0.0;}
        timeline.clips.push(Arc::new(clip));clip_number+=1;
    }
    if let Some(plan)=supporting{
        for part in &plan.narration_parts{
            let mut voice=Clip::blank(format!("c{clip_number}"),"T3",ClipKind::Audio,
                audio_path.file_name().unwrap_or_default().to_string_lossy(),
                intro_duration+part.timeline_start_us as f64/1e6,part.duration_us as f64/1e6);
            voice.extra.insert("captionRole".into(),serde_json::json!("narration"));
            voice.media_id=audio_id.clone();voice.source_start=part.source_start_us as f64/1e6;
            timeline.clips.push(Arc::new(voice));clip_number+=1;
        }
    }else{
        let mut voice=Clip::blank(format!("c{clip_number}"),"T3",ClipKind::Audio,
            audio_path.file_name().unwrap_or_default().to_string_lossy(),intro_duration,duration);
        voice.extra.insert("captionRole".into(),serde_json::json!("narration"));
        voice.media_id=audio_id;timeline.clips.push(Arc::new(voice));
    }
    Ok(project)
}
/// Key includes every deterministic planning input and inventory, not just the seed.
pub fn preview_plan_key(assets:&[Asset],intro:Option<&[Asset]>,duration:f64,narration:&str,iw:&str,vw:&str,
    profile:&concat_project::planning::Profile)->String{
    use sha2::{Digest,Sha256};
    serde_json::to_vec(&(assets,intro,duration,narration,iw,vw,profile)).map(|bytes|format!("{:x}",Sha256::digest(bytes))).unwrap_or_default()
}
pub fn preview_range(duration:f64,intro:u32,intro_only:bool)->Result<(f64,f64),String>{
    let boundary=f64::from(intro);
    if !duration.is_finite()||duration<=0.0||boundary>duration/3.0{return Err("Invalid preview duration".into());}
    if intro_only{if intro==0{return Err("Enable Video-only Intro first".into());}Ok((0.0,boundary))}
    else{Ok((boundary,duration))}
}
pub fn preview_range_with_project_intro(duration:f64,planner_intro:u32,intro_only:bool,project_intro:f64)->Result<(f64,f64),String>{
    if !duration.is_finite()||duration<=0.0||!project_intro.is_finite()||project_intro<0.0
        ||f64::from(planner_intro)>duration/3.0{return Err("Invalid preview duration".into());}
    if intro_only {
        if planner_intro==0 && project_intro==0.0 {return Err("No project intro or video-only intro is configured".into());}
        Ok((0.0,project_intro+f64::from(planner_intro)))
    } else {
        Ok((project_intro+f64::from(planner_intro),project_intro+duration))
    }
}
pub fn random_seed() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(1)
}
#[cfg(test)]
mod tests {
    use super::*;
    fn image(name: &str) -> Asset {
        Asset { path: format!("/fake/{name}.jpg"), keyword: "Eala".into(), kind: "image".into(),
            size: 10, modified_ns: 1, duration: None, width: Some(1920), height: Some(1080),
            frame_rate: None, frame_rate_fraction: None, video_codec: None, audio_codec: None,
            has_audio: false, used_count: 0 }
    }

    fn intro_video(name:&str,duration:f64)->Asset {
        Asset {path:format!("/fake/{name}.mp4"),keyword:name.into(),kind:"video".into(),
            size:10,modified_ns:1,duration:Some(duration),width:Some(1920),height:Some(1080),
            frame_rate:Some(30.0),frame_rate_fraction:Some("30/1".into()),video_codec:Some("h264".into()),
            audio_codec:None,has_audio:false,used_count:0}
    }
    fn fixture_asset(path: &Path, kind: &str, duration: Option<f64>, has_audio: bool) -> Asset {
        let metadata=fs::metadata(path).unwrap();
        Asset {
            path:path.canonicalize().unwrap().to_string_lossy().into_owned(),
            keyword:"intro".into(),kind:kind.into(),size:metadata.len(),modified_ns:stamp(&metadata),
            duration,width:Some(1920),height:Some(1080),frame_rate:Some(30.0),
            frame_rate_fraction:Some("30/1".into()),video_codec:Some("h264".into()),
            audio_codec:has_audio.then(||"aac".into()),has_audio,used_count:0,
        }
    }
    fn fixture_audio(path: &Path, duration: f64) -> IntroAudio {
        let metadata=fs::metadata(path).unwrap();
        IntroAudio {path:path.canonicalize().unwrap().to_string_lossy().into_owned(),duration,
            size:metadata.len(),modified_ns:stamp(&metadata),audio_codec:Some("aac".into())}
    }
    #[test]
    fn shared_music_source_identity_changes_when_file_appears_changes_or_disappears() {
        let desktop=std::env::temp_dir().join(format!("c-builder-music-revision-{}",random_seed()));
        let folder=desktop.join("Scene builder").join("music");
        fs::create_dir_all(&folder).unwrap();
        let absent=background_music_source(&desktop);
        assert_eq!(absent["available"],false);
        let file=folder.join("music.mp3");
        fs::write(&file,b"one").unwrap();
        let first=background_music_source(&desktop);
        assert_eq!(first["available"],true);
        assert_ne!(first,absent);
        fs::write(&file,b"a different size").unwrap();
        assert_ne!(background_music_source(&desktop),first);
        fs::remove_file(&file).unwrap();
        assert_eq!(background_music_source(&desktop),absent);
        fs::remove_dir_all(&desktop).unwrap();
    }
    #[test]
    fn disabled_music_sanitizes_invalid_volumes_without_blocking_generation() {
        let disabled=BackgroundMusicSettings{enabled:false,normal_volume:f64::NAN,supporting_volume:2.0};
        let safe=disabled.validate_for_use().unwrap();
        assert!(!safe.enabled);
        assert_eq!(safe.normal_volume,0.15);
        assert_eq!(safe.supporting_volume,0.05);
        assert!(BackgroundMusicSettings{enabled:true,normal_volume:f64::NAN,..Default::default()}
            .validate_for_use().is_err());
    }
    #[test]
    fn music_controls_reject_out_of_range_and_unknown_inputs() {
        assert!(BackgroundMusicSettings{normal_volume:f64::NAN,..Default::default()}.validate().is_err());
        assert!(BackgroundMusicSettings{supporting_volume:1.01,..Default::default()}.validate().is_err());
        assert!(serde_json::from_value::<BackgroundMusicSettings>(serde_json::json!({"normalVolume":0.2,"unknown":true})).is_err());
        let settings=BackgroundMusicSettings{enabled:false,normal_volume:0.7,supporting_volume:0.1};
        assert_eq!(serde_json::from_value::<BackgroundMusicSettings>(serde_json::to_value(settings).unwrap()).unwrap(),settings);
    }
    #[test]
    fn shared_music_is_optional_and_uses_one_exact_shared_location() {
        let desktop=std::env::temp_dir().join(format!("c-builder-shared-music-{}",random_seed()));
        assert_eq!(shared_background_music_path(&desktop).unwrap(),None);
        let folder=desktop.join("Scene builder").join("music");
        fs::create_dir_all(&folder).unwrap();
        assert_eq!(shared_background_music_path(&desktop).unwrap(),None);
        let music=folder.join("music.mp3");
        fs::write(&music,b"placeholder").unwrap();
        assert_eq!(shared_background_music_path(&desktop).unwrap(),Some(music.canonicalize().unwrap()));
        fs::remove_file(&music).unwrap();
        fs::remove_dir_all(&desktop).unwrap();
    }
    #[test]
    fn shared_music_rejects_symlinked_music_folder_and_file() {
        #[cfg(unix)] {
            use std::os::unix::fs::symlink;
            let desktop=std::env::temp_dir().join(format!("c-builder-shared-music-link-{}",random_seed()));
            let external=desktop.join("external");
            fs::create_dir_all(&external).unwrap();
            let library=desktop.join("Scene builder");
            fs::create_dir_all(&library).unwrap();
            symlink(&external,library.join("music")).unwrap();
            assert!(shared_background_music_path(&desktop).is_err());
            fs::remove_file(library.join("music")).unwrap();
            let folder=library.join("music");fs::create_dir_all(&folder).unwrap();
            let outside=external.join("music.mp3");fs::write(&outside,b"placeholder").unwrap();
            symlink(&outside,folder.join("music.mp3")).unwrap();
            assert!(shared_background_music_path(&desktop).is_err());
            fs::remove_dir_all(&desktop).unwrap();
        }
    }
    #[test]
    fn background_music_repeats_and_trims_to_narration_end() {
        let desktop = std::env::temp_dir().join(format!("c-builder-music-repeat-{}", random_seed()));
        let folder = desktop.join("Scene builder").join("music");
        fs::create_dir_all(&folder).unwrap();
        let path = folder.join("music.mp3");
        fs::write(&path, b"fixture").unwrap();
        let audio = fixture_audio(&path, 4.0);
        let mut project = Project::new();
        assert!(add_background_music(&mut project, Some(&audio), 5.0, 10.0, None,
            BackgroundMusicSettings::default()).unwrap());
        let clips = project.active().clips.iter().filter(|c| c.track_id == BACKGROUND_MUSIC_TRACK_ID)
            .collect::<Vec<_>>();
        assert_eq!(clips.iter().map(|c| (c.start, c.duration)).collect::<Vec<_>>(),
            vec![(5.0, 4.0), (9.0, 4.0), (13.0, 2.0)]);
        assert!(clips.iter().all(|c| c.media_id == clips[0].media_id));
        fs::remove_dir_all(&desktop).unwrap();
    }
    #[test]
    fn background_music_is_separate_after_intro_and_ducks_only_its_own_clip() {
        let desktop=std::env::temp_dir().join(format!("c-builder-music-track-{}",random_seed()));
        let folder=desktop.join("Scene builder").join("music");
        fs::create_dir_all(&folder).unwrap();
        let path=folder.join("music.mp3");
        fs::write(&path,b"fixture").unwrap();
        let audio=fixture_audio(&path,120.0);
        let mut project=Project::new();
        let plan=SupportingAssembly {
            shots:Vec::new(), narration_parts:Vec::new(),
            placements:vec![SupportingPlacement {
                asset:image("supporting"), media_filename:"supporting.jpg".into(),
                source_start_us:0, source_end_us:2_000_000, segment_index:0, anchor_us:4_000_000,
            }],
            narration_duration_us:10_000_000,total_duration_us:12_000_000,
        };
        let settings=BackgroundMusicSettings{enabled:true,normal_volume:0.2,supporting_volume:0.04};
        assert!(add_background_music(&mut project,Some(&audio),5.0,12.0,Some(&plan),settings).unwrap());
        let timeline=project.active();
        let music=timeline.clips.iter().find(|clip|clip.name=="music.mp3").unwrap();
        assert_eq!(music.track_id,BACKGROUND_MUSIC_TRACK_ID);
        assert_eq!((music.start,music.duration,music.volume),(5.0,12.0,0.2));
        let keys=music.keys.iter().filter(|key|key.property==KeyProperty::Volume).collect::<Vec<_>>();
        assert!(keys.iter().any(|key|(key.at-(3.5/12.0)).abs()<0.000001 && (key.value-0.2).abs()<0.000001));
        assert!(keys.iter().any(|key|(key.at-(4.0/12.0)).abs()<0.000001 && (key.value-0.04).abs()<0.000001));
        assert!(keys.iter().any(|key|(key.at-(6.0/12.0)).abs()<0.000001 && (key.value-0.04).abs()<0.000001));
        assert!(keys.iter().any(|key|(key.at-(6.5/12.0)).abs()<0.000001 && (key.value-0.2).abs()<0.000001));
        let music_metadata=&project.extra["cBuilderBackgroundMusic"];
        assert_eq!(music_metadata["trackId"].as_str(),Some(music.track_id.as_str()));
        assert_eq!(music_metadata["mediaPath"].as_str(),Some(path.canonicalize().unwrap().to_string_lossy().as_ref()));
        let document=doc::to_document(&DocumentSettings{name:"Music test".into(),width:1920,height:1080,rate_num:30,rate_den:1},&project);
        let reopened=doc::from_document(&document).expect("music project must round-trip");
        let reopened_music=reopened.active().clips.iter().find(|clip|clip.name=="music.mp3").unwrap();
        assert_eq!(reopened_music.track_id,BACKGROUND_MUSIC_TRACK_ID);
        assert_eq!(reopened_music.keys,music.keys);
        assert_eq!(reopened_music.start,music.start);
        fs::remove_dir_all(&desktop).unwrap();
    }
    #[test]
    fn supporting_preview_and_generated_project_share_expanded_timing() {
        let root=std::env::temp_dir().join(format!("c-builder-preview-parity-{}",random_seed()));
        let music_folder=root.join("Scene builder").join("music");
        fs::create_dir_all(&music_folder).unwrap();
        let body_path=root.join("body.jpg");
        let support_path=root.join("support.jpg");
        let narration=root.join("narration.mp3");
        let music_path=music_folder.join("music.mp3");
        for path in [&body_path,&support_path,&narration,&music_path] { fs::write(path,b"fixture").unwrap(); }
        let body=fixture_asset(&body_path,"image",None,false);
        let support=fixture_asset(&support_path,"image",None,false);
        let audio=fixture_audio(&music_path,30.0);
        let main=vec![Shot{asset:body,start_us:0,duration_us:10_000_000,speed:1.0,trim_us:0}];
        let placement=SupportingPlacement{
            asset:support,media_filename:"support.jpg".into(),source_start_us:0,
            source_end_us:2_000_000,segment_index:0,anchor_us:4_000_000,
        };
        let assembly=assemble_supporting_clips(&main,10.0,&[placement]).unwrap();
        let settings=BackgroundMusicSettings{enabled:true,normal_volume:0.2,supporting_volume:0.04};
        let preview=build_native_project_with_music(
            &assembly.shots,&narration,10.0,"Preview",None,None,Some(&assembly),Some(&audio),settings
        ).unwrap();
        let output=write_native_with_music_and_sidecars(&assembly.shots,&narration,10.0,&root,
            "Generated",None,None,Some(&assembly),Some(&audio),settings,|_|Ok(())).unwrap();
        let document=serde_json::from_slice(&fs::read(output.join("concat.json")).unwrap()).unwrap();
        let generated=doc::from_document(&document).unwrap();
        let snapshot=|project:&Project|project.active().clips.iter().map(|clip|
            (clip.track_id.clone(),clip.start,clip.duration,clip.source_start,clip.volume,clip.keys.clone()))
            .collect::<Vec<_>>();
        assert_eq!(snapshot(&preview),snapshot(&generated));
        assert_eq!(preview.extra["cBuilderBackgroundMusic"],generated.extra["cBuilderBackgroundMusic"]);
        assert!(preview.active().clips.iter().any(|clip|clip.name=="music.mp3"));
        let preview_end=preview_range_with_project_intro(10.0,0,false,0.0).unwrap().1
            +assembly.supporting_duration_us() as f64/1e6;
        let generated_music=generated.active().clips.iter().find(|clip|clip.name=="music.mp3").unwrap();
        assert!((generated_music.start+generated_music.duration-preview_end).abs()<0.000001);
        let visual_end=generated.active().clips.iter().map(|clip|clip.start+clip.duration)
            .fold(0.0f64,f64::max);
        assert!((visual_end-preview_end).abs()<0.000001);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn near_consecutive_supporting_clips_do_not_trigger_volume_bounce() {
        let plan=SupportingAssembly {
            shots:Vec::new(),narration_parts:Vec::new(),
            placements:vec![
                SupportingPlacement{asset:image("first"),media_filename:"first.jpg".into(),source_start_us:0,source_end_us:1_000_000,segment_index:0,anchor_us:2_000_000},
                SupportingPlacement{asset:image("second"),media_filename:"second.jpg".into(),source_start_us:0,source_end_us:1_000_000,segment_index:1,anchor_us:2_700_000},
            ],
            narration_duration_us:8_000_000,total_duration_us:10_000_000,
        };
        assert_eq!(supporting_music_duck_intervals(Some(&plan)),vec![(2_000_000,4_700_000)]);
    }
    #[test]
    fn supporting_music_ducking_covers_clips_at_narration_start_and_end() {
        let main=vec![Shot{asset:image("body"),start_us:0,duration_us:10_000_000,speed:1.0,trim_us:0}];
        let placements=vec![
            SupportingPlacement{asset:image("start"),media_filename:"start.jpg".into(),source_start_us:0,source_end_us:1_000_000,segment_index:0,anchor_us:0},
            SupportingPlacement{asset:image("end"),media_filename:"end.jpg".into(),source_start_us:0,source_end_us:2_000_000,segment_index:1,anchor_us:10_000_000},
        ];
        let plan=assemble_supporting_clips(&main,10.0,&placements).unwrap();
        assert_eq!(plan.total_duration_us,13_000_000);
        assert_eq!(supporting_music_duck_intervals(Some(&plan)),vec![(0,1_000_000),(11_000_000,13_000_000)]);
    }
    #[test]
    fn supporting_assembly_preserves_every_narration_sample_in_native_timeline() {
        let root=std::env::temp_dir().join(format!("c-builder-supporting-audio-{}",random_seed()));
        fs::create_dir_all(&root).unwrap();
        let body_path=root.join("body.jpg");
        let support_path=root.join("support.jpg");
        let narration=root.join("narration.mp3");
        fs::write(&body_path,b"body").unwrap();
        fs::write(&support_path,b"support").unwrap();
        fs::write(&narration,b"narration").unwrap();
        let body=fixture_asset(&body_path,"image",None,false);
        let support=fixture_asset(&support_path,"image",None,false);
        let main=vec![Shot{asset:body,start_us:0,duration_us:10_000_000,speed:1.0,trim_us:0}];
        let placement=SupportingPlacement{
            asset:support,media_filename:"support.jpg".into(),source_start_us:0,
            source_end_us:2_000_000,segment_index:0,anchor_us:4_000_000,
        };
        let assembly=assemble_supporting_clips(&main,10.0,&[placement]).unwrap();
        let project=build_native_project_with_supporting(
            &assembly.shots,&narration,10.0,"Supporting audio test",None,None,Some(&assembly)
        ).unwrap();
        let voice=project.active().clips.iter().filter(|clip|clip.track_id=="T3").collect::<Vec<_>>();
        assert_eq!(voice.len(),2);
        assert_eq!((voice[0].start,voice[0].duration,voice[0].source_start),(0.0,4.0,0.0));
        assert_eq!((voice[1].start,voice[1].duration,voice[1].source_start),(6.0,6.0,4.0));
        assert!((voice.iter().map(|clip|clip.duration).sum::<f64>()-10.0).abs()<0.000001);
        assert_eq!(assembly.total_duration_us,12_000_000);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn adjacent_supporting_clips_produce_one_continuous_duck() {
        let plan=SupportingAssembly {
            shots:Vec::new(),narration_parts:Vec::new(),
            placements:vec![
                SupportingPlacement{asset:image("one"),media_filename:"one.jpg".into(),source_start_us:0,source_end_us:2_000_000,segment_index:0,anchor_us:4_000_000},
                SupportingPlacement{asset:image("two"),media_filename:"two.jpg".into(),source_start_us:0,source_end_us:3_000_000,segment_index:1,anchor_us:4_000_000},
            ],
            narration_duration_us:10_000_000,total_duration_us:15_000_000,
        };
        assert_eq!(supporting_music_duck_intervals(Some(&plan)),vec![(4_000_000,9_000_000)]);
    }
    #[test]
    fn disabled_or_missing_background_music_adds_no_track() {
        let mut project=Project::new();
        assert!(!add_background_music(&mut project,None,3.0,10.0,None,BackgroundMusicSettings::default()).unwrap());
        assert!(project.active().clips.is_empty());
        let root=std::env::temp_dir().join(format!("c-builder-music-disabled-{}",random_seed()));
        let folder=root.join("Scene builder").join("music");fs::create_dir_all(&folder).unwrap();
        let path=folder.join("music.mp3");fs::write(&path,b"fixture").unwrap();
        let audio=fixture_audio(&path,20.0);
        let disabled=BackgroundMusicSettings{enabled:false,..BackgroundMusicSettings::default()};
        fs::remove_file(&path).unwrap();
        assert!(!add_background_music(&mut project,Some(&audio),3.0,10.0,None,disabled).unwrap());
        assert!(project.active().clips.is_empty());
        fs::remove_dir_all(&root).unwrap();
    }
    #[test]
    fn project_folder_music_is_accepted_and_keeps_its_original_filename() {
        let root=std::env::temp_dir().join(format!("c-builder-project-music-{}",random_seed()));
        let folder=root.join("Cyn").join("Music");
        fs::create_dir_all(&folder).unwrap();
        let path=folder.join("ambient.wav");
        fs::write(&path,b"fixture").unwrap();
        let audio=fixture_audio(&path,20.0);
        let mut project=Project::new();
        assert!(add_background_music(&mut project,Some(&audio),2.0,10.0,None,
            BackgroundMusicSettings::default()).unwrap());
        let clip=project.active().clips.iter().find(|clip|clip.track_id==BACKGROUND_MUSIC_TRACK_ID).unwrap();
        assert_eq!(clip.name,"ambient.wav");
        assert_eq!(clip.start,2.0);
        assert_eq!(clip.duration,10.0);
        assert_eq!(project.extra["cBuilderBackgroundMusic"]["mediaPath"],audio.path);
        fs::remove_dir_all(&root).unwrap();
    }
    #[test]
    fn intro_segments_respect_minimum_and_maximum_when_the_total_allows_it() {
        let videos=(0..8).map(|index|intro_video(&format!("clip-{index}"),8.0)).collect::<Vec<_>>();
        let settings=ProjectIntroSettings{min_clip_seconds:2.0,max_clip_seconds:4.0,..Default::default()};
        let clips=plan_project_intro_clips(&videos,10.0,settings).unwrap();
        assert_eq!(clips.len(),5);
        assert!(clips.iter().all(|clip|clip.duration>=1.999&&clip.duration<=4.001));
        assert_eq!(clips.iter().map(|clip|clip.asset.path.as_str()).collect::<HashSet<_>>().len(),5);
        assert!((clips.iter().map(|clip|clip.duration).sum::<f64>()-10.0).abs()<0.001);
    }

    #[test]
    fn intro_uses_one_short_segment_when_the_entire_narration_is_below_the_minimum() {
        let videos=vec![intro_video("one",5.0),intro_video("two",4.0)];
        let settings=ProjectIntroSettings{min_clip_seconds:2.0,max_clip_seconds:4.0,..Default::default()};
        let clips=plan_project_intro_clips(&videos,1.5,settings).unwrap();
        assert_eq!(clips.len(),1);
        assert!((clips[0].duration-1.5).abs()<0.001);
    }

    #[test]
    fn intro_increases_segment_count_to_slow_short_sources_without_breaking_minimum() {
        let videos=vec![intro_video("short-a",0.25),intro_video("short-b",0.5)];
        let settings=ProjectIntroSettings{min_clip_seconds:2.0,max_clip_seconds:30.0,..Default::default()};
        let clips=plan_project_intro_clips(&videos,12.0,settings).unwrap();
        assert_eq!(clips.len(),3);
        assert!(clips.iter().all(|clip|clip.duration>=1.999&&clip.duration<=30.001));
        assert!(clips.iter().all(|clip|(0.0625..=16.0).contains(&clip.speed)));
        assert_eq!(clips.iter().map(|clip|clip.asset.path.as_str()).collect::<HashSet<_>>().len(),2);
    }

    #[test]
    fn project_intro_slug_is_lowercase_and_project_specific() {
        assert_eq!(project_intro_slug("CYN"),"cyn");
        assert_eq!(project_intro_slug("Another Project"),"another-project");
        assert_eq!(project_intro_slug("  NFL_Rivalries  "),"nfl-rivalries");
        assert_eq!(project_intro_slug("..."),"");
    }
    #[test]
    fn project_intro_folder_matches_only_the_selected_project_without_projects_subfolder() {
        let desktop=std::env::temp_dir().join(format!("c-builder-intro-folders-{}",random_seed()));
        let intro_root=desktop.join("Scene builder").join("intro");
        let cyn=intro_root.join("CyN");
        fs::create_dir_all(&cyn).unwrap();
        let expected=cyn.canonicalize().unwrap();
        let canonical_root=intro_root.canonicalize().unwrap();
        assert_eq!(project_intro_folder(&desktop,"CYN").unwrap(),Some(expected.clone()));
        assert_eq!(project_intro_folder(&desktop,"cyN").unwrap(),Some(expected.clone()));
        assert_eq!(project_intro_folder(&desktop,"Another Project").unwrap(),None);
        assert!(!is_project_intro_path(&canonical_root));
        assert!(is_project_intro_path(&expected));
        assert!(!is_project_intro_path(&desktop.join("Scene builder").join("clips")));
        fs::write(cyn.join("test.mp4"),b"fixture").unwrap();
        assert!(project_intro_available_in_root(&canonical_root,"cyn"));
        assert!(!project_intro_available_in_root(&canonical_root,"another project"));
        assert!(load_project_intro_from_root(&canonical_root,"another project",ProjectIntroSettings::default()).unwrap().is_none());
        fs::remove_dir_all(desktop).unwrap();
    }
    #[test]
    fn project_intro_audio_tracks_and_main_narration_are_offset_without_truncation() {
        let root=std::env::temp_dir().join(format!("c-builder-intro-native-{}",random_seed()));
        fs::create_dir_all(&root).unwrap();
        let video=root.join("test.mp4");
        let intro_voice=root.join("intro narration.mp3");
        let music=root.join("intro music.mp3");
        let body=root.join("body.jpg");
        let narration=root.join("main narration.mp3");
        for path in [&video,&intro_voice,&music,&body,&narration] {fs::write(path,b"fixture").unwrap();}
        let intro=ProjectIntro {
            folder:root.canonicalize().unwrap().to_string_lossy().into_owned(),
            clips:vec![ProjectIntroClip{asset:fixture_asset(&video,"video",Some(15.0),true),source_start:0.0,duration:15.0,speed:1.0}],
            duration:15.0,automatic_duration:15.0,
            narration:Some(fixture_audio(&intro_voice,8.0)),
            music:Some(fixture_audio(&music,30.0)),
        };
        let shots=vec![Shot{asset:fixture_asset(&body,"image",None,false),start_us:0,duration_us:10_000_000,speed:1.0,trim_us:0}];
        let project=build_native_project_with_intro(&shots,&narration,10.0,"CYN",None,Some(&intro)).unwrap();
        let clips=&project.active().clips;
        assert_eq!(clips.len(),5);
        assert_eq!((clips[0].start,clips[0].duration,clips[0].muted,clips[0].volume),(0.0,15.0,Some(true),0.0));
        assert_eq!((clips[1].track_id.as_str(),clips[1].start,clips[1].duration),("T2",0.0,8.0));
        assert_eq!((clips[2].track_id.as_str(),clips[2].start,clips[2].duration),("T4",0.0,15.0));
        assert_eq!((clips[3].start,clips[3].duration),(15.0,10.0));
        assert_eq!((clips[4].track_id.as_str(),clips[4].start,clips[4].duration),("T3",15.0,10.0));
        assert_eq!(main_narration_clip_id(shots.len(),Some(&intro)),"c5");
        assert!(project.media.iter().any(|item|item.path==narration.canonicalize().unwrap().to_string_lossy().as_ref()));
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn intro_music_fades_only_its_final_segment_and_handles_short_decimal_repeats() {
        let root=std::env::temp_dir().join(format!("c-builder-intro-fade-{}",random_seed()));
        fs::create_dir_all(&root).unwrap();
        let video=root.join("intro.mp4");let music=root.join("intro music.mp3");
        let body=root.join("body.jpg");let narration=root.join("main narration.mp3");
        for path in [&video,&music,&body,&narration]{fs::write(path,b"fixture").unwrap();}
        for (intro_duration,music_duration,expected_count) in [(20.0,102.857,1),(20.0,6.0,4),(0.75,30.0,1),(0.3,0.1,3)] {
            let intro=ProjectIntro {
                folder:root.canonicalize().unwrap().to_string_lossy().into_owned(),
                clips:vec![ProjectIntroClip{asset:fixture_asset(&video,"video",Some(intro_duration),true),
                    source_start:0.0,duration:intro_duration,speed:1.0}],
                duration:intro_duration,automatic_duration:intro_duration,narration:None,
                music:Some(fixture_audio(&music,music_duration)),
            };
            let shots=vec![Shot{asset:fixture_asset(&body,"image",None,false),start_us:0,duration_us:10_000_000,speed:1.0,trim_us:0}];
            let project=build_native_project_with_intro(&shots,&narration,10.0,"AXD",None,Some(&intro)).unwrap();
            let music:Vec<_>=project.active().clips.iter().filter(|clip|clip.track_id=="T4").collect();
            assert_eq!(music.len(),expected_count);
            for clip in &music[..music.len()-1]{assert_eq!(clip.fade_out,0.0);}
            let last=music.last().unwrap();
            assert!((last.start+last.duration-intro_duration).abs()<1e-8);
            assert_eq!(last.fade_out,last.duration.min(2.0));
            assert!(last.fade_out>0.0);
            if intro_duration==20.0 {
                assert!((last.start+last.duration-last.fade_out-18.0).abs()<1e-8);
            }
            assert!(project.active().clips.iter().filter(|clip|clip.track_id=="T3").all(|clip|clip.start>=intro_duration));
        }
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn project_intro_without_narration_keeps_video_audio_and_music_confined_to_intro() {
        let root=std::env::temp_dir().join(format!("c-builder-intro-audio-{}",random_seed()));
        fs::create_dir_all(&root).unwrap();
        let video=root.join("test.mp4");
        let music=root.join("intro music.mp3");
        let body=root.join("body.jpg");
        let narration=root.join("main narration.mp3");
        for path in [&video,&music,&body,&narration] {fs::write(path,b"fixture").unwrap();}
        let intro=ProjectIntro {
            folder:root.canonicalize().unwrap().to_string_lossy().into_owned(),
            clips:vec![ProjectIntroClip{asset:fixture_asset(&video,"video",Some(15.0),true),source_start:0.0,duration:15.0,speed:1.0}],
            duration:15.0,automatic_duration:15.0,narration:None,
            music:Some(fixture_audio(&music,30.0)),
        };
        let shots=vec![Shot{asset:fixture_asset(&body,"image",None,false),start_us:0,duration_us:10_000_000,speed:1.0,trim_us:0}];
        let project=build_native_project_with_intro(&shots,&narration,10.0,"CYN",None,Some(&intro)).unwrap();
        assert_eq!(project.active().clips[0].muted,None);
        assert_eq!(project.active().clips[0].volume,1.0);
        assert_eq!((project.active().clips[1].track_id.as_str(),project.active().clips[1].duration),("T4",15.0));
        assert_eq!(project.active().clips[2].start,15.0);
        assert_eq!(project.active().clips[3].start,15.0);
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn project_intro_video_only_keeps_its_original_audio_enabled() {
        let root=std::env::temp_dir().join(format!("c-builder-intro-video-{}",random_seed()));
        fs::create_dir_all(&root).unwrap();
        let video=root.join("test.mp4");
        let body=root.join("body.jpg");
        let narration=root.join("main narration.mp3");
        for path in [&video,&body,&narration] {fs::write(path,b"fixture").unwrap();}
        let intro=ProjectIntro {
            folder:root.canonicalize().unwrap().to_string_lossy().into_owned(),
            clips:vec![ProjectIntroClip{asset:fixture_asset(&video,"video",Some(15.0),true),source_start:0.0,duration:15.0,speed:1.0}],
            duration:15.0,automatic_duration:15.0,narration:None,music:None,
        };
        let shots=vec![Shot{asset:fixture_asset(&body,"image",None,false),start_us:0,duration_us:10_000_000,speed:1.0,trim_us:0}];
        let project=build_native_project_with_intro(&shots,&narration,10.0,"CYN",None,Some(&intro)).unwrap();
        assert_eq!(project.active().clips[0].muted,None);
        assert_eq!(project.active().clips[0].volume,1.0);
        assert_eq!(project.active().clips[1].start,15.0);
        assert_eq!(project.active().clips[2].start,15.0);
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn intro_preview_includes_project_intro_and_main_video_starts_after_both_intro_segments() {
        assert_eq!(preview_range_with_project_intro(600.0,0,true,15.0).unwrap(),(0.0,15.0));
        assert_eq!(preview_range_with_project_intro(600.0,5,true,15.0).unwrap(),(0.0,20.0));
        assert_eq!(preview_range_with_project_intro(600.0,5,false,15.0).unwrap(),(20.0,615.0));
        assert!(preview_range_with_project_intro(600.0,0,true,0.0).is_err());
    }

    #[test]
    fn playback_ranges_exclude_intro_and_zero_means_full_video(){
        assert_eq!(preview_range(600.,30,true).unwrap(),(0.,30.));
        assert_eq!(preview_range(600.,30,false).unwrap(),(30.,600.));
        assert_eq!(preview_range(600.,0,false).unwrap(),(0.,600.));
        assert!(preview_range(600.,0,true).is_err());
        assert!(preview_range(600.,201,false).is_err());
    }
    #[test]
    fn plan_cache_key_changes_with_narration_seed_and_intro_inventory(){
        let assets=[image("one")];
        let intro=[image("two")];
        let mut p=concat_project::planning::Profile::default();
        let key=preview_plan_key(&assets,None,60.,"voice.wav","","",&p);
        assert_ne!(key,preview_plan_key(&assets,None,60.,"other.wav","","",&p));
        assert_ne!(key,preview_plan_key(&assets,Some(&intro),60.,"voice.wav","","",&p));
        p.seed+=1;
        assert_ne!(key,preview_plan_key(&assets,None,60.,"voice.wav","","",&p));
    }
    #[test]
    fn intro_automatically_uses_available_groups_when_no_saved_selection_exists() {
        use concat_project::planning::Profile;
        let normal=image("body");
        let mut first=intro_video("intro-a",20.0);
        first.keyword="Opening".into();
        let mut second=intro_video("intro-b",20.0);
        second.keyword="Closing".into();
        let mut profile=Profile::default();
        profile.video_intro_seconds=5;
        profile.repeat_limit=20;
        let result=plan_profile_with_intro(&[normal],Some(&[first.clone(),second.clone()]),30.0,"","",&profile);
        assert!(result.is_ok());
        let (shots,_)=result.unwrap();
        let intro_shots=shots.iter().filter(|shot|shot.start_us<5_000_000).collect::<Vec<_>>();
        assert!(!intro_shots.is_empty());
        assert!(intro_shots.iter().all(|shot|shot.asset.path==first.path||shot.asset.path==second.path));
    }

    #[test]
    fn intro_keyword_budget_uses_only_selected_dedicated_clips(){
        use concat_project::planning::{KeywordSelection,Profile};
        let normal=image("body");
        let mut a=image("intro");a.kind="video".into();a.duration=Some(20.0);
        let mut b=a.clone();b.path="/fake/other.mp4".into();b.keyword="Other".into();
        let mut p=Profile::default();p.video_intro_seconds=5;p.overall_video_percent=Some(0);p.repeat_limit=20;
        let intro=p.intro_selection.get_or_insert_with(Default::default);
        intro.videos.insert("Eala".into(),KeywordSelection{selected:true,weight:100});
        let (shots,_)=plan_profile_with_intro(&[normal.clone()],Some(&[a.clone(),b]),30.,"","",&p).unwrap();
        assert!(shots.iter().filter(|s|s.start_us<5_000_000).all(|s|s.asset.path==a.path));
        assert!(shots.iter().filter(|s|s.start_us>=5_000_000).all(|s|s.asset.path==normal.path));
        assert!(plan_profile_with_intro(&[normal.clone()],Some(&[]),30.,"","",&p).is_err());
        p.video_intro_seconds=0;
        assert!(plan_profile_with_intro(&[normal],Some(&[]),30.,"","",&p).is_ok());
    }
    #[test]
    fn automatic_keyword_percentages_survive_project_regeneration() {
        let mut jalen=image("jalen");
        jalen.keyword="Jalen Hurts".into();
        let mut eagles=image("eagles");
        eagles.keyword="Eagles".into();
        let analysis=crate::c_builder_intelligence::NarrationAnalysis {
            segments:vec![
                crate::c_builder_intelligence::TranscriptSegment{id:"s1".into(),has_source_id:true,start_us:0,end_us:5_000_000,text:"Jalen Hurts leads the Eagles".into()},
                crate::c_builder_intelligence::TranscriptSegment{id:"s2".into(),has_source_id:true,start_us:5_000_000,end_us:10_000_000,text:"Jalen Hurts returns".into()},
            ],
            context:String::new(),signature:"fixture".into(),has_segment_ids:true,
        };
        let mut state=State{assets:vec![jalen,eagles],narration_analysis:Some(analysis),..Default::default()};
        state.apply_narration_intelligence().unwrap();
        let generated=concat_project::planning::Profile::from_json(&state.profile_json).unwrap();
        let before=generated.media_selection.as_ref().unwrap().images.clone();
        assert_eq!(before.values().map(|row|row.weight).sum::<u32>(),100);
        state.preserve_keyword_selections_after_build().unwrap();
        let regenerated=concat_project::planning::Profile::from_json(&state.profile_json).unwrap();
        assert_eq!(regenerated.media_selection.unwrap().images,before);
    }
    #[test]
    fn explicit_video_disable_survives_automatic_keyword_matching() {
        let mut video=image("video");
        video.keyword="Eagles".into();
        video.kind="video".into();
        video.duration=Some(8.0);
        let analysis=crate::c_builder_intelligence::NarrationAnalysis {
            segments:vec![crate::c_builder_intelligence::TranscriptSegment{
                id:"s1".into(),has_source_id:true,start_us:0,end_us:5_000_000,text:"Eagles win".into()
            }],
            context:String::new(),signature:"fixture".into(),has_segment_ids:true,
        };
        let mut state=State {
            assets:vec![video],
            narration_analysis:Some(analysis),
            manual_videos_enabled:Some(false),
            ..Default::default()
        };
        state.apply_narration_intelligence().unwrap();
        let profile=concat_project::planning::Profile::from_json(&state.profile_json).unwrap();
        assert!(!profile.media_selection.unwrap().videos_enabled);
    }
    #[test]
    fn successful_build_preserves_automatic_and_manual_keyword_percentages() {
        use concat_project::planning::{KeywordSelection, Profile};
        let mut profile = Profile::default();
        profile.seed = 42;
        profile.overall_video_percent = Some(30);
        let selection = profile.media_selection.get_or_insert_with(Default::default);
        selection.videos_enabled = true;
        selection.images.insert("Eala".into(), KeywordSelection { selected: true, weight: 40 });
        selection.images.insert("Osaka".into(), KeywordSelection { selected: true, weight: 60 });
        selection.videos.insert("Eala".into(), KeywordSelection { selected: true, weight: 100 });
        selection.videos.insert("Other".into(), KeywordSelection { selected: false, weight: 0 });
        let saved_project_profile = profile.clone();
        let mut state = State { profile_json: serde_json::to_string(&profile).unwrap(), ..Default::default() };
        state.preserve_keyword_selections_after_build().unwrap();
        assert_eq!(state.remembered_keyword_weight(false, "Eala"), 40);
        assert_eq!(state.remembered_keyword_weight(false, "Osaka"), 60);
        assert_eq!(state.remembered_keyword_weight(true, "Eala"), 100);
        assert_eq!(state.remembered_keyword_weight(true, "Other"), 0);
        let draft = Profile::from_json(&state.profile_json).unwrap();
        assert_eq!(draft, saved_project_profile);
        let shots=plan_profile(&[image("one")], 10., "", "", &draft).unwrap().0;
        assert_eq!(shots.first().map(|shot|shot.start_us),Some(0));
        assert_eq!(shots.last().map(|shot|shot.end_us()),Some(10_000_000));
        state.preserve_keyword_selections_after_build().unwrap();
        assert_eq!(Profile::from_json(&state.profile_json).unwrap(),saved_project_profile);
        state.forget_keyword_weight(false, "Eala");
        assert_eq!(state.remembered_keyword_weight(false, "Eala"), 0);
        assert_eq!(state.remembered_keyword_weight(true, "Eala"), 100);
    }
    #[test]
    fn manual_percentage_overrides_keep_exact_values_and_allocate_only_the_remainder() {
        use concat_project::planning::KeywordSelection;
        let mut automatic=BTreeMap::from([
            ("A".into(),KeywordSelection{selected:true,weight:60}),
            ("B".into(),KeywordSelection{selected:true,weight:40}),
        ]);
        let manual=BTreeMap::from([
            ("A".into(),KeywordSelection{selected:true,weight:35}),
            ("Gone".into(),KeywordSelection{selected:true,weight:65}),
        ]);
        let available=BTreeSet::from(["A".to_owned(),"B".to_owned()]);
        merge_manual_keyword_overrides(&mut automatic,&manual,&available).unwrap();
        assert_eq!(automatic["A"],KeywordSelection{selected:true,weight:35});
        assert_eq!(automatic["B"],KeywordSelection{selected:true,weight:65});
        assert!(!automatic.contains_key("Gone"));
        assert_eq!(automatic.values().filter(|row|row.selected).map(|row|row.weight).sum::<u32>(),100);
    }
    #[test]
    fn narration_auto_percentages_are_overlaid_by_manual_selections_and_survive_build() {
        use concat_project::planning::{KeywordSelection,Profile};
        let analysis=crate::c_builder_intelligence::NarrationAnalysis {
            segments:vec![crate::c_builder_intelligence::TranscriptSegment {
                id:"s1".into(),has_source_id:true,start_us:0,end_us:5_000_000,text:"Jalen Hurts".into()
            }],
            context:String::new(),signature:"fixture".into(),has_segment_ids:true,
        };
        let mut state=State {
            assets:vec![image("jalen"),image("eagles"),image("chiefs")],
            narration_analysis:Some(analysis),
            manual_image_overrides:BTreeMap::from([
                ("Jalen Hurts".into(),KeywordSelection{selected:true,weight:35}),
                ("Eagles".into(),KeywordSelection{selected:true,weight:65}),
                ("Chiefs".into(),KeywordSelection{selected:false,weight:0}),
            ]),
            ..Default::default()
        };
        state.assets[0].keyword="Jalen Hurts".into();
        state.assets[1].keyword="Eagles".into();
        state.assets[2].keyword="Chiefs".into();
        assert_eq!(state.apply_narration_intelligence().unwrap(),1);
        let profile=Profile::from_json(&state.profile_json).unwrap();
        let media_selection=profile.media_selection.unwrap();
        let selected=&media_selection.images;
        assert_eq!(selected["Jalen Hurts"],KeywordSelection{selected:true,weight:35});
        assert_eq!(selected["Eagles"],KeywordSelection{selected:true,weight:65});
        assert_eq!(selected["Chiefs"],KeywordSelection{selected:false,weight:0});
        state.preserve_keyword_selections_after_build().unwrap();
        let regenerated=Profile::from_json(&state.profile_json).unwrap();
        let regenerated_selection=regenerated.media_selection.unwrap();
        let rows=&regenerated_selection.images;
        assert_eq!(rows["Jalen Hurts"],KeywordSelection{selected:true,weight:35});
        assert_eq!(rows["Eagles"],KeywordSelection{selected:true,weight:65});
        assert_eq!(rows["Chiefs"],KeywordSelection{selected:false,weight:0});
    }

    #[test]
    fn same_library_refresh_reapplies_narration_matches_and_preserves_manual_weights() {
        use concat_project::planning::{KeywordSelection, Profile};

        let analysis = crate::c_builder_intelligence::NarrationAnalysis {
            segments:vec![crate::c_builder_intelligence::TranscriptSegment {
                id:"s1".into(), has_source_id:true, start_us:0, end_us:10_000_000,
                text:"Eagles and Packers".into(),
            }],
            context:String::new(), signature:"same-library-refresh".into(), has_segment_ids:true,
        };
        let mut eagles = image("eagles");
        eagles.keyword = "Eagles".into();
        let mut state = State {
            assets:vec![eagles.clone()],
            narration_analysis:Some(analysis),
            ..Default::default()
        };

        assert_eq!(state.apply_narration_intelligence().unwrap(), 1);
        state.manual_image_overrides = BTreeMap::from([
            ("Eagles".into(), KeywordSelection { selected:true, weight:60 }),
        ]);
        let mut packers = image("packers");
        packers.keyword = "Packers".into();
        state.assets = vec![eagles, packers];

        // A completed first pass must not suppress a refresh of the same folder.
        assert_eq!(state.apply_narration_intelligence().unwrap(), 0);
        state.invalidate_narration_matching();
        assert_eq!(state.apply_narration_intelligence().unwrap(), 2);

        let profile = Profile::from_json(&state.profile_json).unwrap();
        let selection = profile.media_selection.unwrap();
        assert_eq!(selection.images["Eagles"], KeywordSelection { selected:true, weight:60 });
        assert_eq!(selection.images["Packers"], KeywordSelection { selected:true, weight:40 });
    }


    #[test]
    fn precomputed_narration_alignment_applies_without_reparsing_json() {
        let mut eagles = image("eagles");
        eagles.keyword = "Eagles".into();
        let mut state = State {
            assets:vec![eagles],
            ..Default::default()
        };
        let alignment = crate::c_builder_intelligence::KeywordAlignment {
            segments:vec![crate::c_builder_intelligence::SegmentKeywords {
                start_us:0, end_us:5_000_000,
                groups:BTreeSet::from(["Eagles".to_owned()]),
            }],
            image_scores:BTreeMap::from([("Eagles".to_owned(), 1)]),
            video_scores:BTreeMap::new(),
            matched_groups:1,
            confidence_by_segment:BTreeMap::new(),
            ambiguous_phonetic_terms:0,
        };

        assert_eq!(state.apply_narration_alignment(alignment).unwrap(), 1);
        let profile = concat_project::planning::Profile::from_json(&state.profile_json).unwrap();
        let selection = profile.media_selection.unwrap();
        assert_eq!(selection.images["Eagles"].weight, 100);
        assert!(state.auto_selection_applied);
        assert!(state.narration_alignment.is_some());
    }

    #[test]
    fn keyword_suffixes_preserve_base() {
        assert_eq!(keyword(Path::new("Alex Eala_001.jpg")), "Alex Eala");
        assert_eq!(keyword(Path::new("Alex Eala.jpg")), "Alex Eala");
    }
    #[test]
    fn image_only_covers_exact_audio_and_repeats_when_needed() {
        let mut profile = concat_project::planning::Profile::default();
        profile.repeat_limit = 20;
        profile.seed = 12;
        profile.overall_video_percent = Some(0);
        let (shots, _) = plan_profile(&[image("one"), image("two")], 75.37, "", "", &profile).unwrap();
        validate(&shots, 75_370_000).unwrap();
        assert_eq!(shots.last().unwrap().end_us(), 75_370_000);
        assert!(shots.len() > 2);
    }
    #[test]
    fn video_segments_separated_and_unique() {
        let mut pool = vec![image("one"), image("two")];
        for n in 1..=15 {
            let mut item = image(&format!("clip{n}"));
            item.path = format!("/fake/video{n}.mp4");
            item.kind = "video".into(); item.duration = Some(15.0);
            pool.push(item);
        }
        let shots = plan(&pool, 160.0, "", "", 20, 31).unwrap();
        validate(&shots, 160_000_000).unwrap();
        assert!(shots.iter().any(|s| s.asset.kind == "video"));
    }
    #[test]
    fn persistent_cache_roundtrip_preserves_usage() {
        let root = std::env::temp_dir().join(format!("c-builder-cache-test-{}", random_seed()));
        fs::create_dir(&root).unwrap();
        let path = root.join("catalog.json");
        let mut cache = Cache::default();
        let mut asset = image("one");
        asset.used_count = 4;
        cache.entries.insert(asset.path.clone(), asset);
        save_cache(&path, &cache).unwrap();
        let loaded = read_cache(&path).unwrap();
        assert_eq!(loaded.entries["/fake/one.jpg"].used_count, 4);
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn native_project_reopens_and_original_media_is_not_moved() {
        let root = std::env::temp_dir().join(format!("c-builder-native-test-{}", random_seed()));
        fs::create_dir(&root).unwrap();
        let picture = root.join("Eala 001.jpg");
        let narration = root.join("voice.wav");
        fs::write(&picture, b"fixture-image").unwrap();
        fs::write(&narration, b"fixture-audio").unwrap();
        let meta = fs::metadata(&picture).unwrap();
        let mut asset = image("one");
        asset.path = picture.to_string_lossy().into_owned();
        asset.size = meta.len();
        asset.modified_ns = stamp(&meta);
        let shots = plan(&[asset], 17.4, "", "", 0, 21).unwrap();
        let project_dir = write_native(&shots, &narration, 17.4, &root, "Demo").unwrap();
        let raw = fs::read_to_string(project_dir.join("concat.json")).unwrap();
        let document: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let reopened = doc::from_document(&document).unwrap();
        assert_eq!(reopened.active().clips.len(), shots.len() + 1);
        assert!(picture.exists());
        assert!(narration.exists());
        let second=write_native(&shots,&narration,17.4,&root,"Demo").unwrap();
        assert_ne!(second,project_dir);
        assert_eq!(second.file_name().unwrap(),"Demo (2)");
        assert_eq!(fs::read_to_string(project_dir.join("concat.json")).unwrap(),raw);
        let next:serde_json::Value=serde_json::from_slice(&fs::read(second.join("concat.json")).unwrap()).unwrap();
        assert_eq!(next["name"],"Demo (2)");
        assert_eq!(doc::from_document(&next).unwrap().active().name,"Demo (2)");
        let failed=write_native_with_profile_and_sidecars(&shots,&narration,17.4,&root,"Failed",None,|folder|{
            assert!(!folder.join("concat.json").exists());
            fs::write(folder.join("narration.captions.json"),b"partial").map_err(|e|e.to_string())?;
            Err("simulated sidecar write failure".into())
        });
        assert!(failed.is_err());
        assert!(!root.join("Failed").exists());
        assert!(picture.exists()&&narration.exists());
        let complete=write_native_with_profile_and_sidecars(&shots,&narration,17.4,&root,"Complete",None,|folder|{
            assert!(!folder.join("concat.json").exists());
            fs::write(folder.join("narration.captions.json"),b"{}").map_err(|e|e.to_string())
        }).unwrap();
        assert!(complete.join("concat.json").is_file());
        assert!(complete.join("narration.captions.json").is_file());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn narration_name_defaults_manual_override_and_reset_are_independent_of_media() {
        let mut state=State::default();
        state.choose_narration_name(Path::new("/voice/s2.mp3"));assert_eq!(state.effective_name(),"s2");
        assert!(state.naming_preview().contains("s2.zip"));assert!(state.naming_preview().contains("s2.mp4"));
        state.choose_narration_name(Path::new("/voice/story.v2.wav"));assert_eq!(state.effective_name(),"story.v2");
        state.edit_project_name("Episode 03");state.choose_narration_name(Path::new("/voice/another.wav"));
        assert_eq!(state.effective_name(),"Episode 03");assert!(state.name_overridden);
        state.reset_project_name();assert_eq!(state.effective_name(),"another");assert!(!state.name_overridden);
    }
    #[test]
    fn archived_compatibility_paths_leave_inventory_without_reprobing_remaining_files() {
        let root=std::env::temp_dir().join(format!("c-builder-archive-cache-{}",random_seed()));
        let library=root.join("library");let outputs=root.join("projects");let clips=library.join("Clips");
        let supporting=library.join("Supporting clips");fs::create_dir_all(&clips).unwrap();fs::create_dir(&supporting).unwrap();fs::create_dir(&outputs).unwrap();
        let library=library.canonicalize().unwrap();let clips=library.join("Clips");let voice=root.join("narration.wav");fs::write(&voice,b"voice").unwrap();
        let supporting_file=supporting.join("not-main.jpg");fs::write(&supporting_file,b"supporting").unwrap();
        let mut cache=Cache::default();let mut sources=Vec::new();
        for index in 0..2 {let path=clips.join(format!("Eala {index}.jpg"));fs::write(&path,format!("source {index}")).unwrap();
            let mut asset=image("fixture");let m=fs::metadata(&path).unwrap();asset.path=path.to_string_lossy().into_owned();asset.size=m.len();asset.modified_ns=stamp(&m);cache.entries.insert(asset.path.clone(),asset.clone());sources.push(asset);}
        let cache_path=root.join("cache.json");save_cache(&cache_path,&cache).unwrap();
        let shots=vec![Shot{asset:sources[0].clone(),start_us:0,duration_us:1_000_000,speed:1.0,trim_us:0}];
        let project=write_native(&shots,&voice,1.0,&outputs,"Story").unwrap();
        crate::c_builder_used::relocate_used(&library,&project,&[PathBuf::from(&sources[0].path)]).unwrap();
        let collected=collect(&library).unwrap();
        assert!(!collected.contains(&supporting_file));
        assert!(!collected.iter().any(|path|path.starts_with(clips.join("used"))));
        let report=scan(&library,&cache_path,|_,_|{}).unwrap();assert_eq!(report.assets.len(),1);assert_eq!(report.probed,0);assert_eq!(report.reused,1);
        assert_eq!(report.assets[0].path,sources[1].path);assert!(!Path::new(&sources[0].path).exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn mixed_visual_sequence_reopens_on_one_track_with_separate_narration() {
        let root = std::env::temp_dir().join(format!("c-builder-mixed-test-{}", random_seed()));
        fs::create_dir(&root).unwrap();
        let still_path = root.join("Eala.jpg");
        let video_path = root.join("Eala.mp4");
        let narration = root.join("voice.wav");
        fs::write(&still_path, b"original-still").unwrap();
        fs::write(&video_path, b"original-video").unwrap();
        fs::write(&narration, b"original-audio").unwrap();
        let mut still = image("still");
        still.path = still_path.to_string_lossy().into_owned();
        let still_meta = fs::metadata(&still_path).unwrap();
        still.size = still_meta.len();
        still.modified_ns = stamp(&still_meta);
        let mut video = image("video");
        video.path = video_path.to_string_lossy().into_owned();
        video.kind = "video".into();
        video.duration = Some(12.0);
        video.video_codec = Some("h264".into());
        video.frame_rate = Some(30.0);
        video.frame_rate_fraction = Some("30/1".into());
        let video_meta = fs::metadata(&video_path).unwrap();
        video.size = video_meta.len();
        video.modified_ns = stamp(&video_meta);
        let shots = vec![
            Shot { asset: still.clone(), start_us: 0, duration_us: 3_000_000, speed:1.0,trim_us: 0 },
            Shot { asset: video.clone(), start_us: 3_000_000, duration_us: 3_000_000,
                speed:1.0,trim_us: 500_000 },
            Shot { asset: still, start_us: 6_000_000, duration_us: 4_000_000, speed:1.0,trim_us: 0 },
        ];
        let project_dir = write_native(&shots, &narration, 10.0, &root, "Mixed").unwrap();
        let raw = fs::read_to_string(project_dir.join("concat.json")).unwrap();
        let saved: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let reopened = doc::from_document(&saved).unwrap();
        let clips = &reopened.active().clips;
        assert_eq!(clips.len(), 4);
        assert_eq!(clips[0].kind, ClipKind::Image);
        assert_eq!(clips[1].kind, ClipKind::Video);
        assert_eq!(clips[2].kind, ClipKind::Image);
        assert!(clips[..3].iter().all(|clip| clip.track_id == "T1"));
        assert_eq!(clips[3].track_id, "T3");
        assert_eq!(clips[3].kind, ClipKind::Audio);
        assert_eq!(clips[1].source_start, 0.5);
        assert_eq!(clips[1].start, 3.0);
        assert_eq!(clips[2].start, 6.0);
        assert_eq!(clips[3].duration, 10.0);
        assert!(reopened.media.iter().any(|media|
            media.path == video.path && media.video_codec.as_deref() == Some("h264")
                && media.frame_rate_fraction.as_deref() == Some("30/1")));
        assert!(still_path.exists() && video_path.exists() && narration.exists());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn slider_selection_excludes_unchecked_zero_and_disabled_video_groups() {
        use concat_project::planning::{KeywordSelection,MediaSelection,Profile};
        let mut first=image("first");first.keyword="Antonia".into();
        let mut other=image("other");other.keyword="Maria Sakkari".into();
        let mut video=first.clone();video.path="/fake/clip.mp4".into();video.kind="video".into();video.duration=Some(20.);
        let mut selection=MediaSelection::default();selection.images.insert("Antonia".into(),KeywordSelection {selected:true,weight:100});
        selection.images.insert("Maria Sakkari".into(),KeywordSelection {selected:false,weight:100});
        selection.videos.insert("Antonia".into(),KeywordSelection {selected:true,weight:100});
        let mut profile=Profile::default();profile.repeat_limit=100;profile.media_selection=Some(selection);
        let assets=[first,other,video];
        let(shots,_)=plan_profile(&assets,120.,"","",&profile).unwrap();
        assert!(shots.iter().all(|s|s.asset.keyword=="Antonia"&&s.asset.kind=="image"));
        profile.media_selection.as_mut().unwrap().images.get_mut("Antonia").unwrap().weight=0;
        assert!(plan_profile(&assets,120.,"","",&profile).is_err());
        assert_eq!(profile,Profile::from_json(&serde_json::to_string(&profile).unwrap()).unwrap());
    }
    #[test]
    fn keyword_slider_shares_do_not_depend_on_group_library_size() {
        use concat_project::planning::{Anchor,KeywordSelection,MediaSelection,Profile};
        let mut assets=Vec::new();
        for(group,count)in [("Antonia",113),("Maria Sakkari",10)] {for n in 0..count {let mut a=image(&format!("{group}{n}"));a.keyword=group.into();assets.push(a);}}
        let mut selection=MediaSelection::default();
        selection.images.insert("Antonia".into(),KeywordSelection {selected:true,weight:70});selection.images.insert("Maria Sakkari".into(),KeywordSelection {selected:true,weight:30});
        let mut profile=Profile::default();profile.repeat_limit=100;profile.curve=vec![Anchor {at:0.,video:0.},Anchor {at:1.,video:0.}];profile.media_selection=Some(selection);
        let(shots,_)=plan_profile(&assets,1200.,"","",&profile).unwrap();
        let ratio=shots.iter().filter(|s|s.asset.keyword=="Antonia").count() as f64/shots.len() as f64;
        assert!((ratio-0.70).abs()<0.10,"actual share {ratio}");
    }
    #[test]
    fn legacy_keyword_shares_preserve_planner_results_after_reopen() {
        use concat_project::planning::{KeywordSelection,MediaSelection,Profile};
        let mut assets=Vec::new();
        let mut selection=MediaSelection::default();
        for key in ["alpha","beta","gamma","delta"] {
            let mut a=image(key);
            a.keyword=key.into();
            assets.push(a);
            selection.images.insert(key.into(),KeywordSelection {selected:true,weight:100});
        }
        let mut profile=Profile::default();
        profile.repeat_limit=100;
        profile.media_selection=Some(selection);
        let (before,_)=plan_profile(&assets,120.,"","",&profile).unwrap();
        profile.media_selection.as_mut().unwrap().normalize();
        let saved=serde_json::to_string(&profile).unwrap();
        let reopened=Profile::from_json(&saved).unwrap();
        let (after,_)=plan_profile(&assets,120.,"","",&reopened).unwrap();
        assert_eq!(reopened.media_selection.as_ref().unwrap().images.values().map(|x|x.weight).collect::<Vec<_>>(),vec![25,25,25,25]);
        let identity=|shots:Vec<Shot>|shots.into_iter().map(|s|(s.asset.path,s.start_us,s.duration_us,s.trim_us)).collect::<Vec<_>>();
        assert_eq!(identity(before),identity(after));
    }
    #[test]
    fn validates_gaps() {
        let bad = vec![Shot { asset: image("one"), start_us: 2, duration_us: 1_000_000, speed:1.0,trim_us: 0 }];
        assert!(validate(&bad, 1_000_002).is_err());
    }
}

/// Live desktop panel view; the cache itself is kept outside project files.
#[derive(Default)]
pub struct State {
    pub project_name:String,
    pub project_intro_available:bool,
    /// Saved project-intro clip range and automatic/manual total duration.
    pub intro_settings:ProjectIntroSettings,
    pub intro_settings_saved:bool,
    /// Refreshed from the project's intro narration and discovered video clips.
    pub project_intro_narration_duration:f64,
    pub project_intro_auto_duration:f64,
    pub project_intro_clip_count:usize,
    pub name_overridden:bool,
    /// The compact autosave confirmation shown beside the project-name field.
    pub name_save_status:String,
    pub auto_name:String,
    pub folder: String,
    pub assets: Vec<Asset>,
    pub intro_folder:String,
    pub intro_assets:Vec<Asset>,
    pub intro_summary:String,
    pub intro_probed:usize,
    pub intro_reused:usize,
    pub intro_status:String,
    pub intro_scan_done:usize,
    pub intro_scan_total:usize,
    pub intro_scanning:bool,
    pub keyword_summary: String,
    pub narration: String,
    /// File identity captured when narration is selected; generation rejects later replacement.
    pub narration_audio_stamp: Option<(u64,u64)>,
    /// Optional reusable transcript JSON selected independently of the audio file.
    pub narration_json: String,
    pub project_package: Option<crate::c_builder_package::ProjectPackage>,
    /// Last chosen project root, retained even if validation fails so Refresh can retry.
    pub project_folder: String,
    pub input_error: String,
    pub duration: Option<f64>,
    pub status: String,
    /// Visible phase of the most recent C Builder generation.
    pub generation_stage: String,
    /// Zero-based active phase: planning, assembly, archival, then complete.
    pub generation_step: i32,
    pub scanning: bool,
    pub scan_done: usize,
    pub scan_total: usize,
    pub probed: usize,
    pub reused: usize,
    pub removed: usize,
    pub profile_json: String,
    // Session-local preferences are separate from active planner weights.
    pub remembered_image_weights: BTreeMap<String, u32>,
    pub remembered_video_weights: BTreeMap<String, u32>,
    /// Explicit user edits take precedence over every narration-derived refresh.
    pub manual_image_overrides: BTreeMap<String, concat_project::planning::KeywordSelection>,
    pub manual_video_overrides: BTreeMap<String, concat_project::planning::KeywordSelection>,
    /// Cross-project preferences learned from explicit user corrections.
    pub learned_image_rules: BTreeMap<String, concat_project::planning::KeywordSelection>,
    pub learned_video_rules: BTreeMap<String, concat_project::planning::KeywordSelection>,
    pub learned_videos_enabled: Option<bool>,
    /// Explicit video-enable preference; None means infer from available matches.
    pub manual_videos_enabled: Option<bool>,
    pub preview: String,
    pub preview_shots: Vec<Shot>,
    pub preview_plan_key:String,
    /// Parsed same-stem narration JSON; loaded asynchronously when audio is selected.
    pub narration_analysis: Option<crate::c_builder_intelligence::NarrationAnalysis>,
    /// Per-segment matches against the currently scanned media keyword groups.
    pub narration_alignment: Option<crate::c_builder_intelligence::KeywordAlignment>,
    /// Prevent background refreshes from overwriting the user's manual selection.
    pub auto_selection_applied: bool,
    /// C Builder's new-project background music controls.
    pub music_settings: BackgroundMusicSettings,
    /// Whether the current Timeline Planning values were persisted successfully.
    pub planning_settings_saved: bool,
    /// Whether the current background music values were persisted successfully.
    pub music_settings_saved: bool,
}
fn merge_manual_keyword_overrides(
    automatic:&mut BTreeMap<String,concat_project::planning::KeywordSelection>,
    manual:&BTreeMap<String,concat_project::planning::KeywordSelection>,
    available:&BTreeSet<String>,
)->Result<(),String>{
    use concat_project::planning::KeywordSelection;
    let applicable=manual.iter().filter(|(keyword,_)|available.contains(*keyword))
        .map(|(keyword,row)|(keyword.clone(),row.clone())).collect::<BTreeMap<_,_>>();
    if applicable.is_empty(){return Ok(());}
    let fixed_total:u64=applicable.values().filter(|row|row.selected).map(|row|row.weight as u64).sum();
    if fixed_total>100{return Err("Manual keyword percentages exceed the 100% budget".into());}
    let weighted=automatic.iter().filter(|(keyword,row)|row.selected&&row.weight>0&&!applicable.contains_key(*keyword))
        .map(|(keyword,row)|(keyword.clone(),row.weight)).collect::<Vec<_>>();
    for (keyword,row) in &applicable { automatic.insert(keyword.clone(),row.clone()); }
    let budget=100-fixed_total as u32;
    let total:u128=weighted.iter().map(|(_,weight)|*weight as u128).sum();
    if weighted.is_empty()||total==0{return Ok(());}
    let mut allocated=0_u32;
    let mut shares=weighted.iter().map(|(keyword,weight)|{
        let numerator=budget as u128*(*weight as u128);
        let base=(numerator/total) as u32;
        allocated+=base;
        (keyword.clone(),base,numerator%total)
    }).collect::<Vec<_>>();
    let mut order=(0..shares.len()).collect::<Vec<_>>();
    order.sort_by(|a,b|shares[*b].2.cmp(&shares[*a].2).then_with(||shares[*a].0.cmp(&shares[*b].0)));
    for index in order.into_iter().take((budget-allocated) as usize){shares[index].1+=1;}
    for (keyword,weight,_) in shares {
        automatic.insert(keyword,KeywordSelection{selected:true,weight});
    }
    Ok(())
}

/// Canonical key for cross-project learning: case and punctuation changes
/// should not split the same named media group into separate preferences.
pub fn learned_keyword_key(value:&str)->String{
    let mut output=String::new();
    let mut pending_space=false;
    for character in value.chars().flat_map(char::to_lowercase){
        if character.is_alphanumeric(){
            if pending_space&&!output.is_empty(){output.push(' ');}
            output.push(character);
            pending_space=false;
        }else if !output.is_empty(){
            pending_space=true;
        }
    }
    if output.is_empty(){value.trim().to_lowercase()}else{output}
}

/// Fit cross-project learned weights to a bounded share of the current
/// library's budget. The remaining share stays available for newly encountered
/// groups, while current-project manual edits are applied afterward at full priority.
fn learned_rules_for_library(
    rules:&BTreeMap<String,concat_project::planning::KeywordSelection>,
    available:&BTreeSet<String>,
    budget:u32,
)->BTreeMap<String,concat_project::planning::KeywordSelection>{
    use concat_project::planning::KeywordSelection;
    let mut available_by_key=BTreeMap::<String,Vec<String>>::new();
    for keyword in available {
        available_by_key.entry(learned_keyword_key(keyword)).or_default().push(keyword.clone());
    }
    let mut applicable=BTreeMap::new();
    for (keyword,row) in rules {
        if let Some(actuals)=available_by_key.get(&learned_keyword_key(keyword)) {
            let count=actuals.len() as u32;
            let base=row.weight/count.max(1);
            let remainder=row.weight%count.max(1);
            for (index,actual) in actuals.iter().enumerate() {
                applicable.insert(actual.clone(),concat_project::planning::KeywordSelection {
                    selected:row.selected,
                    weight:if row.selected {base+(((index as u32)<remainder) as u32)} else {0},
                });
            }
        }
    }
    let total:u128=applicable.values().filter(|row|row.selected)
        .map(|row|row.weight as u128).sum();
    if total<=budget as u128 || total==0{return applicable;}
    let mut shares=applicable.iter().filter(|(_,row)|row.selected&&row.weight>0)
        .map(|(keyword,row)|{
            let numerator=budget as u128*row.weight as u128;
            (keyword.clone(),(numerator/total) as u32,numerator%total)
        }).collect::<Vec<_>>();
    let allocated:u32=shares.iter().map(|row|row.1).sum();
    let mut order=(0..shares.len()).collect::<Vec<_>>();
    order.sort_by(|a,b|shares[*b].2.cmp(&shares[*a].2).then_with(||shares[*a].0.cmp(&shares[*b].0)));
    for index in order.into_iter().take((budget-allocated) as usize){shares[index].1+=1;}
    for (keyword,weight,_) in shares {
        applicable.insert(keyword,KeywordSelection{selected:true,weight});
    }
    applicable
}

impl State {
    /// An audio selection starts discovery for that audio, not a previous file.
    /// Retain an existing custom transcript only when reselecting the same audio.
    pub fn prepare_audio_json_selection(&mut self,audio:&Path) {
        let changed=!self.narration.eq_ignore_ascii_case(&audio.to_string_lossy());
        let missing=!self.narration_json.trim().is_empty()&&fs::symlink_metadata(&self.narration_json)
            .is_err_and(|error|error.kind()==std::io::ErrorKind::NotFound);
        if changed||missing {self.narration_json.clear();}
    }

    /// Use the selected narration stem as the default project name unless the
    /// user has explicitly overridden it.
    pub fn choose_narration_name(&mut self, narration: &Path) {
        let Some(stem) = narration.file_stem().and_then(|value| value.to_str())
            .map(str::trim).filter(|value| !value.is_empty()) else { return; };
        self.auto_name = concat_project::naming::basename(stem);
        if !self.name_overridden {
            self.project_name = self.auto_name.clone();
        }
    }

    /// An edited name remains authoritative when a different narration is selected.
    pub fn edit_project_name(&mut self, name: &str) {
        let name = concat_project::naming::basename(name.trim());
        if name.is_empty() {
            self.project_name.clear();
            self.name_overridden = false;
        } else {
            self.project_name = name;
            self.name_overridden = true;
        }
    }

    /// Restore the latest narration-derived name.
    pub fn reset_project_name(&mut self) {
        self.name_overridden = false;
        self.project_name = self.auto_name.clone();
    }

    pub fn effective_name(&self) -> String {
        if self.name_overridden && !self.project_name.is_empty() {
            self.project_name.clone()
        } else if !self.auto_name.is_empty() {
            self.auto_name.clone()
        } else if !self.project_name.is_empty() {
            self.project_name.clone()
        } else {
            "Untitled project".to_owned()
        }
    }

    /// Count the currently scanned main-library images.
    pub fn images(&self) -> usize {
        self.assets.iter().filter(|asset| asset.kind == "image").count()
    }

    /// Count the currently scanned main-library videos.
    pub fn videos(&self) -> usize {
        self.assets.iter().filter(|asset| asset.kind == "video").count()
    }

    /// Preview the two output names generated from the same project stem.
    pub fn naming_preview(&self) -> String {
        let name = self.effective_name();
        format!("{name}.zip · {name}.mp4")
    }

    /// Explicit MCP selections have the same precedence as GUI checkbox/slider
    /// edits when a later narration or library refresh initializes defaults.
    pub fn remember_manual_selection(&mut self, selection: &concat_project::planning::MediaSelection) {
        let mut selection = selection.clone();
        selection.normalize();
        self.manual_image_overrides = selection.images.clone();
        self.manual_video_overrides = selection.videos.clone();
        self.learned_image_rules.extend(selection.images.into_iter()
            .map(|(keyword,row)|(learned_keyword_key(&keyword),row)));
        self.learned_video_rules.extend(selection.videos.into_iter()
            .map(|(keyword,row)|(learned_keyword_key(&keyword),row)));
        self.manual_videos_enabled = Some(selection.videos_enabled);
        self.learned_videos_enabled = Some(selection.videos_enabled);
    }

    /// A media-library scan can change available groups even when its folder
    /// path is unchanged. Recompute narration matches without clearing manual edits.
    pub fn invalidate_narration_matching(&mut self) {
        self.auto_selection_applied = false;
        self.narration_alignment = None;
    }

    pub fn apply_intro_report(&mut self, report: ScanReport) {
        let mut totals = BTreeMap::<String, usize>::new();
        for asset in &report.assets {
            if asset.kind == "video" { *totals.entry(asset.keyword.clone()).or_default() += 1; }
        }
        self.intro_summary = totals.into_iter().map(|(k, v)| format!("{k}: {v} videos")).collect::<Vec<_>>().join("\n");
        self.intro_status = format!("Intro library ready: {} videos; {} probed, {} cached, {} errors", report.videos(), report.probed, report.reused, report.failures.len());
        self.intro_scan_done = report.assets.len() + report.failures.len();
        self.intro_scan_total = self.intro_scan_done;
        self.intro_probed = report.probed;
        self.intro_reused = report.reused;
        self.intro_assets = report.assets;
    }
    pub fn remembered_keyword_weight(&self, video: bool, keyword: &str) -> u32 {
        let weights = if video { &self.remembered_video_weights } else { &self.remembered_image_weights };
        weights.get(keyword).copied().unwrap_or(0)
    }

    /// Apply a precomputed narration alignment. Fuzzy matching is performed by
    /// the caller's background worker; this method only merges selections and updates UI state.
    pub fn apply_narration_alignment(
        &mut self,
        alignment: crate::c_builder_intelligence::KeywordAlignment,
    ) -> Result<usize, String> {
        if self.auto_selection_applied || self.assets.is_empty() {
            return Ok(0);
        }
        let current = if self.profile_json.trim().is_empty() {
            concat_project::planning::Profile::default()
        } else {
            concat_project::planning::Profile::from_json(&self.profile_json)?
        };
        let videos_enabled = self.manual_videos_enabled.or(self.learned_videos_enabled).unwrap_or_else(|| {
            current.media_selection.as_ref()
                .map_or(self.assets.iter().any(|asset|asset.kind=="video"), |selection| selection.videos_enabled)
        });
        let mut selection = crate::c_builder_intelligence::automatic_selection(&alignment, videos_enabled);
        // When narration has no usable keyword match, keep the automatic planner
        // operational by distributing enabled budgets over the scanned media groups.
        // Explicit project/manual/learned selections are merged afterwards and retain precedence.
        let available_images=self.assets.iter().filter(|asset|asset.kind=="image")
            .map(|asset|asset.keyword.clone()).collect::<BTreeSet<_>>();
        let available_videos=self.assets.iter().filter(|asset|asset.kind=="video")
            .map(|asset|asset.keyword.clone()).collect::<BTreeSet<_>>();
        if selection.images.is_empty() {
            selection.images.extend(available_images.iter().cloned().map(|keyword|
                (keyword,concat_project::planning::KeywordSelection{selected:true,weight:1})));
        }
        if videos_enabled && selection.videos.is_empty() {
            selection.videos.extend(available_videos.iter().cloned().map(|keyword|
                (keyword,concat_project::planning::KeywordSelection{selected:true,weight:1})));
        }
        selection.normalize();
        if let Some(existing)=current.media_selection.as_ref(){
            merge_manual_keyword_overrides(&mut selection.images,&existing.images,&available_images)?;
            merge_manual_keyword_overrides(&mut selection.videos,&existing.videos,&available_videos)?;
        }
        // Learned preferences seed future projects; corrections made in the
        // current project take precedence over those long-term defaults.
        let learned_images=learned_rules_for_library(&self.learned_image_rules,&available_images,70);
        let learned_videos=learned_rules_for_library(&self.learned_video_rules,&available_videos,70);
        merge_manual_keyword_overrides(&mut selection.images,&learned_images,&available_images)?;
        merge_manual_keyword_overrides(&mut selection.videos,&learned_videos,&available_videos)?;
        merge_manual_keyword_overrides(&mut selection.images,&self.manual_image_overrides,&available_images)?;
        merge_manual_keyword_overrides(&mut selection.videos,&self.manual_video_overrides,&available_videos)?;
        let matched = alignment.matched_groups;
        let mut profile = current;
        profile.media_selection = Some(selection);
        profile.media_selection.as_mut().expect("selection inserted").normalize();
        self.profile_json = serde_json::to_string_pretty(&profile).map_err(|error| error.to_string())?;
        self.narration_alignment = Some(alignment);
        self.auto_selection_applied = true;
        self.preview.clear();
        self.preview_shots.clear();
        self.preview_plan_key.clear();
        Ok(matched)
    }

    /// Synchronous convenience wrapper for tests and non-UI callers. GUI
    /// selection flows should precompute alignment on a worker and call the method above.
    pub fn apply_narration_intelligence(&mut self) -> Result<usize, String> {
        if self.auto_selection_applied || self.assets.is_empty() {
            return Ok(0);
        }
        let Some(analysis) = self.narration_analysis.as_ref() else {
            return Ok(0);
        };
        let alignment = crate::c_builder_intelligence::match_assets(analysis, &self.assets);
        self.apply_narration_alignment(alignment)
    }

    pub fn forget_keyword_weight(&mut self, video: bool, keyword: &str) {
        let weights = if video { &mut self.remembered_video_weights } else { &mut self.remembered_image_weights };
        weights.remove(keyword);
    }

    /// Keep automatic percentages and manual overrides intact after generation.
    /// Used-media archival changes inventory, not the user's next-run selection policy.
    pub fn preserve_keyword_selections_after_build(&mut self) -> Result<(), String> {
        let mut profile = if self.profile_json.trim().is_empty() {
            concat_project::planning::Profile::default()
        } else {
            concat_project::planning::Profile::from_json(&self.profile_json)?
        };
        let selection = profile.media_selection.get_or_insert_with(Default::default);
        selection.normalize();
        for (keyword, row) in &selection.images {
            self.remembered_image_weights.insert(keyword.clone(), row.weight);
        }
        for (keyword, row) in &selection.videos {
            self.remembered_video_weights.insert(keyword.clone(), row.weight);
        }
        self.profile_json = serde_json::to_string_pretty(&profile).map_err(|e| e.to_string())?;
        self.preview_shots.clear();
        self.preview.clear();
        self.preview_plan_key.clear();
        self.auto_selection_applied = true;
        Ok(())
    }
}

/// Simplify the internal configuration without changing the shared planner.
pub fn simplify_planning(p:&mut concat_project::planning::Profile){
    use concat_project::planning::Anchor;
    let opening=p.curve.first().map_or(0.65,|a|a.video);
    let ending=p.curve.last().map_or(0.05,|a|a.video);
    p.name="Timeline Planning".into();
    p.curve=vec![Anchor{at:0.,video:opening},Anchor{at:1.,video:ending}];
    p.pins.clear();p.ratio_by_seconds=true;
}
const PLANNING_SETTINGS:&str="c-builder-planning.json";
pub fn load_planning_settings(config:&Path)->concat_project::planning::Profile {
    let path=config.join(PLANNING_SETTINGS);
    let mut p=[path.clone(),path.with_extension("json.backup")].iter().filter_map(|p|fs::read_to_string(p).ok())
        .find_map(|s|concat_project::planning::Profile::from_json(&s).ok()).unwrap_or_default();
    simplify_planning(&mut p);p.media_selection=None;p.intro_selection=None;p.overall_video_percent=None;p
}
pub fn save_planning_settings(config:&Path,p:&concat_project::planning::Profile)->Result<(),String>{
    let mut p=p.clone();simplify_planning(&mut p);p.media_selection=None;p.intro_selection=None;p.overall_video_percent=None;p.validate()?;
    fs::create_dir_all(config).map_err(|e|e.to_string())?;
    let path=config.join(PLANNING_SETTINGS);
    let bytes=serde_json::to_vec_pretty(&p).map_err(|e|e.to_string())?;
    let pending = path.with_extension("json.pending");
    let backup = path.with_extension("json.backup");
    fs::write(&pending, bytes).map_err(|e| e.to_string())?;
    if backup.exists() && !path.exists(){fs::rename(&backup,&path).map_err(|e|e.to_string())?;}
    if backup.exists() { fs::remove_file(&backup).map_err(|e| e.to_string())?; }
    let existed = path.exists();
    if existed { fs::rename(&path, &backup).map_err(|e| e.to_string())?; }
    if let Err(e) = fs::rename(&pending, &path) {
        if existed { let _ = fs::rename(&backup, &path); }
        return Err(e.to_string());
    }
    if existed { let _ = fs::remove_file(backup); }
    Ok(())
}

#[cfg(test)]
mod narration_json_analysis_tests {
    use super::*;
    fn fixture(name:&str,json:&str)->(PathBuf,PathBuf){
        let root=std::env::temp_dir().join(format!("cb-narration-analysis-{}-{name}",random_seed()));
        fs::create_dir_all(&root).unwrap();
        let audio=root.join("story.mp3");
        fs::write(&audio,b"not probed by this test").unwrap();
        let sidecar=audio.with_extension("json");
        fs::write(&sidecar,json).unwrap();
        (audio,root)
    }
    #[test]
    fn analyzes_matching_sidecar_without_modifying_original(){
        let (audio,root)=fixture("valid",r#"{"segments":[{"id":"s1","start":0.0,"end":1.5,"text":"Opening"},{"id":"s2","start":1.5,"end":3.0,"text":"Main story"}]}"#);
        let sidecar=audio.with_extension("json");
        let before=fs::read(&sidecar).unwrap();
        let result=analyze_narration_json(&audio,3.0,&[]);
        assert_eq!(result.status,"Completed");
        assert_eq!(result.segment_count,2);
        assert_eq!(result.caption_count,2);
        assert!(result.has_segment_ids);
        assert_eq!(fs::read(&sidecar).unwrap(),before);
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn extracts_only_existing_media_groups_and_maps_them_to_segments(){
        let (audio,root)=fixture("keywords",r#"{"segments":[{"id":"s1","start":0.0,"end":1.5,"text":"Jalen Hurts leads the Eagles."},{"id":"s2","start":1.5,"end":3.0,"text":"The quarterback celebrates."}]}"#);
        let groups=vec!["Jalen Hurts".to_owned(),"Eagles".to_owned(),"Kansas City Chiefs".to_owned()];
        let result=analyze_narration_json(&audio,3.0,&groups);
        assert_eq!(result.status,"Completed");
        assert_eq!(result.segments[0].keywords,vec!["Jalen Hurts".to_owned(),"Eagles".to_owned()]);
        assert!(result.segments[1].keywords.is_empty());
        assert_eq!(result.master_keywords.len(),2);
        assert!(result.master_keywords.iter().all(|item|item.frequency==1));
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn normalizes_common_spelling_variants_and_initials(){
        assert!(caption_matches_group("Jalen Hurts is back","Jalen Hurts"));
        assert!(caption_matches_group("The Philadelphia Eagles won","Philadelphia Eagles"));
        assert!(caption_matches_group("The Fildelphia Eagles won","Philadelphia Eagles"));
        assert!(caption_matches_group("The NFL season begins","National Football League"));
        assert!(!caption_matches_group("The quarterback won","Jalen Hurts"));
    }
    #[test]
    fn reports_invalid_timestamp_and_missing_sidecar(){
        let (audio,root)=fixture("invalid",r#"{"segments":[{"id":1,"start":2.0,"end":1.0,"text":"Bad"}]}"#);
        let result=analyze_narration_json(&audio,3.0,&[]);
        assert_eq!(result.status,"Failed");
        assert!(result.error.unwrap().contains("timestamps"));
        fs::remove_file(audio.with_extension("json")).unwrap();
        let missing=analyze_narration_json(&audio,3.0,&[]);
        assert_eq!(missing.status,"Failed");
        assert!(missing.error.unwrap().contains("not found"));
        fs::remove_dir_all(root).unwrap();
    }
}
#[cfg(test)]
mod planning_settings_tests {
    use super::*;
    #[test]
    fn configuration_survives_restart_without_project_selections(){
        let root=std::env::temp_dir().join(format!("concat-planning-settings-{}",random_seed()));
        let mut p=concat_project::planning::Profile::default();
        p.max_videos=4;p.image_seconds=[2.,6.];p.seed=42;p.video_intro_seconds=30;p.media_selection=Some(Default::default());p.overall_video_percent=Some(30);
        save_planning_settings(&root,&p).unwrap();let saved=load_planning_settings(&root);
        assert_eq!(saved.max_videos,4);assert_eq!(saved.image_seconds,[2.,6.]);assert_eq!(saved.seed,42);assert_eq!(saved.video_intro_seconds,30);
        assert_eq!(saved.curve.len(),2);assert!(saved.pins.is_empty());assert!(saved.media_selection.is_none());assert!(saved.overall_video_percent.is_none());
        p.image_seconds=[6.,2.];assert!(save_planning_settings(&root,&p).is_err());assert_eq!(load_planning_settings(&root),saved);
        fs::remove_dir_all(root).unwrap();
    }
}



#[cfg(test)]
mod section_audio_tests {
    use super::*;
    #[test]
    fn supporting_interruptions_cross_section_boundaries_without_losing_audio(){
        let sources=vec![NarrationSource{path:"S1.mp3".into(),offset_us:0,duration_us:4_000_000},
            NarrationSource{path:"S2.mp3".into(),offset_us:4_000_000,duration_us:6_000_000}];
        let mut project=Project::new();
        project.media.push(MediaItem{id:"voice".into(),path:"S1.mp3".into(),kind:MediaKind::Audio,..Default::default()});
        for (id,source,start,duration) in [("c7",0.,2.,3.),("c8",3.,7.,7.)]{
            let mut clip=Clip::blank(id,"T3",ClipKind::Audio,"narration",start,duration);
            clip.source_start=source;clip.media_id="voice".into();project.active_mut().clips.push(Arc::new(clip));
        }
        apply_narration_sources(&mut project,&sources).unwrap();
        let voices=&project.active_mut().clips;
        assert_eq!(voices.len(),3);
        assert_eq!((voices[0].id.as_str(),voices[0].start,voices[0].duration),("c7s1",2.,3.));
        assert_eq!((voices[1].id.as_str(),voices[1].source_start,voices[1].start,voices[1].duration),("c8s1",3.,7.,1.));
        assert_eq!((voices[2].id.as_str(),voices[2].source_start,voices[2].start,voices[2].duration),("c8s2",0.,8.,6.));
        assert!(!project.media.iter().any(|media|media.id=="voice"));
    }
}

#[cfg(test)]
mod audio_json_selection_tests {
    use super::*;
    #[test]
    fn selecting_audio_does_not_reuse_an_unrelated_or_missing_transcript(){
        let root=std::env::temp_dir().join(format!("cb-json-selection-{}",random_seed()));fs::create_dir(&root).unwrap();
        let first=root.join("first.mp3");let second=root.join("second.mp3");let custom=root.join("custom.json");fs::write(&custom,b"{}").unwrap();
        let mut state=State{narration:first.to_string_lossy().into_owned(),narration_json:custom.to_string_lossy().into_owned(),..Default::default()};
        state.prepare_audio_json_selection(&first);assert!(!state.narration_json.is_empty());
        state.prepare_audio_json_selection(&second);assert!(state.narration_json.is_empty());
        state.narration_json=root.join("missing.json").to_string_lossy().into_owned();
        state.prepare_audio_json_selection(&first);assert!(state.narration_json.is_empty());
        fs::remove_dir_all(root).unwrap();
    }
}



#[cfg(test)]
mod automatic_media_selection_fallback_tests {
    use super::*;

    fn asset(path:&str,keyword:&str,kind:&str)->Asset{
        Asset{
            path:path.into(),keyword:keyword.into(),kind:kind.into(),size:1,modified_ns:1,
            duration:Some(5.0),width:Some(1920),height:Some(1080),frame_rate:Some(30.0),
            frame_rate_fraction:Some("30/1".into()),video_codec:Some("h264".into()),
            audio_codec:None,has_audio:false,used_count:0,
        }
    }

    #[test]
    fn no_keyword_matches_fall_back_to_all_available_image_and_video_groups(){
        let mut state=State{
            assets:vec![
                asset("/clips/images/eagles.jpg","Eagles","image"),
                asset("/clips/images/cowboys.jpg","Cowboys","image"),
                asset("/clips/videos/training.mp4","Training","video"),
                asset("/clips/videos/stadium.mp4","Stadium","video"),
            ],
            ..Default::default()
        };
        assert_eq!(state.apply_narration_alignment(crate::c_builder_intelligence::KeywordAlignment::default()).unwrap(),0);
        let profile=concat_project::planning::Profile::from_json(&state.profile_json).unwrap();
        let selection=profile.media_selection.unwrap();
        assert_eq!(selection.images.len(),2);
        assert_eq!(selection.videos.len(),2);
        assert!(selection.videos_enabled);
        assert!(selection.images.values().all(|row|row.selected));
        assert!(selection.videos.values().all(|row|row.selected));
        assert_eq!(selection.images.values().map(|row|row.weight).sum::<u32>(),100);
        assert_eq!(selection.videos.values().map(|row|row.weight).sum::<u32>(),100);
    }
}
