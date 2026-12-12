// SPDX-License-Identifier: AGPL-3.0-or-later
//! A first-class Home workflow sharing the existing builder state, without a dummy project.
use super::*;
impl Studio {
    pub(super) fn refresh_home_projects(&mut self) {
        self.recents = projects::recents_in_folders(&self.host.dirs.config, &[
            crate::panes::start::default_location().into(),
            self.start.location.clone().into(), self.cb_output_folder.clone().into(),
        ]);
    }
    pub fn builder_home(&mut self) {
        if self.c_builder.scanning {return;}
        if self.session.is_some() && self.close_project().is_err() {return;}
        self.on_start=true;self.cb_home=true;
    }
    pub fn builder_return_home(&mut self,_profile:&str) {
        if self.c_builder.scanning {return;}
        self.builder_preview_close();
        self.cb_home=false;self.on_start=true;
        self.refresh_home_projects();
    }
    pub fn builder_open_generated_checked(&mut self)->Result<String,String> {
        if self.c_builder.scanning || self.cb_pending_used.is_some() || self.cb_generated_project.is_empty() {
            return Err("No fully archived generated project is ready to open".into());
        }
        let path=self.cb_generated_project.clone();
        if self.session.is_some(){self.close_project().map_err(|e|format!("Could not close current project: {e}"))?;}
        let info=projects::open(&path).map_err(|e|format!("Could not open generated project: {e}"))?;
        self.open_project(info).map_err(|e|format!("Could not open generated project: {e}"))?;
        self.cb_home=false;self.on_start=false;
        Ok(path)
    }
    pub fn builder_open_generated(&mut self) {
        if let Err(error)=self.builder_open_generated_checked(){self.notify(&error,true);}
    }
}

#[derive(Clone)]
pub struct PendingUsed {
    pub library:std::path::PathBuf,
    pub project:std::path::PathBuf,
    pub sources:Vec<std::path::PathBuf>,
    pub cache:std::path::PathBuf,
    pub supporting:Option<(std::path::PathBuf,Vec<std::path::PathBuf>)>,
    pub intro:Option<(std::path::PathBuf,Vec<std::path::PathBuf>,std::path::PathBuf)>,
}
impl Studio {
    pub fn builder_cancel_generation(&mut self) {
        if let Some(cancel)=&self.cb_generation_cancel {
            cancel.store(true,std::sync::atomic::Ordering::Relaxed);
            self.c_builder.generation_stage="cancelling".into();
            self.c_builder.status="Cancelling generation; preserving original source files...".into();
        }
    }
    pub fn builder_archive_finished(&mut self,pending:PendingUsed,finish:crate::c_builder_used::Finish) {
        self.c_builder.scanning=false;self.cb_generation_cancel=None;
        self.cb_generated_project=pending.project.to_string_lossy().into_owned();
        // The native project is already saved, even if used-media archival
        // needs a retry. Register it without requiring Open in Editor.
        match projects::open(&self.cb_generated_project)
            .and_then(|info| projects::remember(&self.host.dirs.config, &info)) {
            Ok(()) => {},
            Err(error) => self.notify(&format!("Project saved; recent history update failed: {error}"), true),
        }
        self.refresh_home_projects();
        let refresh_package_root=if finish.result.is_ok()&&pending.supporting.is_some(){
            self.c_builder.project_package.as_ref().and_then(|package|package.root.clone())
        }else{None};
        if let Some(scan)=finish.intro_refresh {self.c_builder.apply_intro_report(scan);}
        match finish.result {
            Ok(report)=>{
                let used:std::collections::HashSet<_>=pending.sources.iter().map(|p|p.to_string_lossy().into_owned()).collect();
                self.c_builder.assets.retain(|a|!used.contains(&a.path));
                if let Some((_,sources,_))=&pending.intro{let used:std::collections::HashSet<_>=sources.iter().map(|p|p.to_string_lossy().into_owned()).collect();self.c_builder.intro_assets.retain(|a|!used.contains(&a.path));}
                if let Some(scan)=finish.refresh {
                    self.c_builder.folder=scan.root.to_string_lossy().into_owned();self.c_builder.keyword_summary=scan.keywords();
                    self.c_builder.scan_done=scan.assets.len()+scan.failures.len();self.c_builder.scan_total=self.c_builder.scan_done;
                    self.c_builder.assets=scan.assets;self.c_builder.probed=scan.probed;self.c_builder.reused=scan.reused;self.c_builder.removed=scan.removed;
                }
                self.cb_pending_used=None;
                // Archival changes the available media groups even without a
                // full rescan. Refresh shared rules before rebuilding automatic matches.
                self.refresh_c_builder_learned_rules();
                self.c_builder.invalidate_narration_matching();
                let mut base_status=format!("{} media archived in their library used/ folders ({} archived now, {} already completed); {} remaining; 0 archival failures. {} compatibility links created.{}",
                    report.entries.len()+report.already_archived,report.entries.len(),report.already_archived,self.c_builder.assets.len(),report.compatibility_links,
                    finish.cache_warning.map(|e|format!(" Cache warning: {e}")).unwrap_or_default());
                if let Some(analysis)=self.c_builder.narration_analysis.clone().filter(|_|!self.c_builder.assets.is_empty()) {
                    let assets=self.c_builder.assets.clone();
                    self.c_builder.scanning=true;
                    self.c_builder.status=format!("{base_status} Refreshing narration matches...");
                    crate::host::spawn(
                        move||Ok::<_,String>(crate::c_builder_intelligence::match_assets(&analysis,&assets)),
                        move|studio,_,_,result|{
                            studio.c_builder.scanning=false;
                            let match_status=match result {
                                Ok(alignment)=>match studio.c_builder.apply_narration_alignment(alignment) {
                                    Ok(count)=>format!(" {count} narration-matched groups refreshed."),
                                    Err(error)=>{
                                        studio.notify(&format!("Project saved; narration keyword refresh failed: {error}"),true);
                                        format!(" Narration refresh failed: {error}")
                                    }
                                },
                                Err(error)=>{
                                    studio.notify(&format!("Project saved; narration keyword refresh failed: {error}"),true);
                                    format!(" Narration refresh failed: {error}")
                                }
                            };
                            if let Err(error)=studio.c_builder.preserve_keyword_selections_after_build() {
                                studio.notify(&format!("Project saved; keyword selection preservation failed: {error}"),true);
                            }
                            studio.c_builder.generation_stage="completed".into();
                            studio.c_builder.generation_step=3;
                            studio.c_builder.status=format!("{base_status}{match_status}");
                            studio.notify("C Builder project and used media verified. Open in Editor when ready.",false);
                            if let Some(root)=refresh_package_root.clone(){
                                crate::c_builder_load_input_with_mode(studio,root,true,false);
                            }
                        }
                    );
                    return;
                }
                if let Err(error) = self.c_builder.preserve_keyword_selections_after_build() {
                    self.notify(&format!("Project saved; keyword selection preservation failed: {error}"), true);
                }
                self.c_builder.generation_stage="completed".into();
                self.c_builder.generation_step=3;
                self.c_builder.status=base_status;
                self.notify("C Builder project and used media verified. Open in Editor when ready.",false);
                if let Some(root)=refresh_package_root{
                    crate::c_builder_load_input_with_mode(self,root,true,false);
                }
            }
            Err(error)=>{
                let cancelled=error.to_ascii_lowercase().contains("cancelled");
                self.c_builder.generation_stage=(if cancelled {"cancelled"} else {"failed"}).into();
                let pending_count=pending.sources.len()
                    +pending.supporting.as_ref().map_or(0,|(_,sources)|sources.len())
                    +pending.intro.as_ref().map_or(0,|(_,sources,_)|sources.len());
                self.c_builder.status=format!("Project retained at {}. Used-media completion is not confirmed; {} cached media entries; {} sources require retry or recovery. {error}",pending.project.display(),self.c_builder.assets.len(),pending_count);
                let has_pending_sources=!pending.sources.is_empty()
                    ||pending.supporting.as_ref().is_some_and(|(_,sources)|!sources.is_empty())
                    ||pending.intro.as_ref().is_some_and(|(_,sources,_)|!sources.is_empty());
                self.cb_pending_used=if cancelled&&!has_pending_sources{None}else{Some(pending)};
                self.notify(&error,true);
            }
        }
    }
    pub fn builder_retry_used(&mut self) {
        if self.c_builder.scanning {return;}
        let Some(pending)=self.cb_pending_used.clone() else{return;};
        let cancel=std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));self.cb_generation_cancel=Some(cancel.clone());
        self.c_builder.scanning=true;
        self.c_builder.generation_stage="archival".into();
        self.c_builder.generation_step=2;
        self.c_builder.status="Retrying used-media transaction and refreshing inventory...".into();
        let work=pending.clone();
        crate::host::spawn(move||crate::c_builder_used::finish_all_libraries_with_supporting(
            &work.library,&work.project,&work.sources,&work.cache,work.supporting.as_ref(),work.intro.as_ref(),&cancel),
            move|studio,_,_,result|studio.builder_archive_finished(pending,result));
    }
}


impl Studio {
    /// The live builder is deliberately separate from the active-project API.
    /// It can only inspect and run the user-configured C Builder Home.
    pub(super) fn live_builder_status(&self) -> Result<concat_api::Reply, concat_api::ApiError> {
        use concat_api::{ApiError, ErrorCode, Reply};
        if !self.cb_home || self.session.is_some() {
            return Err(ApiError::new(ErrorCode::Refused, "Open C Builder on Home first; no editor project may be open"));
        }
        let state = &self.c_builder;
        let profile = serde_json::from_str::<serde_json::Value>(&state.profile_json).unwrap_or(serde_json::Value::Null);
        let music_source = crate::c_builder_selected_music_source(state);
        let fingerprint = serde_json::json!({
            "folder": &state.folder, "introFolder": &state.intro_folder,
            "assets": &state.assets, "introAssets": &state.intro_assets,
            "narration": &state.narration, "narrationJson": &state.narration_json, "duration": state.duration,
            "projectRoot":state.project_package.as_ref().and_then(|p|p.root.as_ref()),
            "selectedProjectFolder":&state.project_folder,
            "sectionSources":state.project_package.as_ref().map(|p|p.sections.iter().map(|s|serde_json::json!({"id":s.id,"audio":s.source.path,"transcript":s.transcript,"offsetUs":s.source.offset_us,"durationUs":s.source.duration_us})).collect::<Vec<_>>()),
            "inputError":state.input_error,
            "profile": &state.profile_json, "projectName": state.effective_name(),
            "learnedImageRules": &state.learned_image_rules,
            "learnedVideoRules": &state.learned_video_rules,
            "learnedVideosEnabled": state.learned_videos_enabled,
            "output": &self.cb_output_folder, "ratio": self.prefs.c_builder_video_ratio,
            "musicSettings": state.music_settings, "musicSource": &music_source,
            "introSettings": state.intro_settings,
            "projectIntroAvailable": state.project_intro_available,
            "projectIntroNarrationDurationSeconds": state.project_intro_narration_duration,
            "projectIntroAutomaticDurationSeconds": state.project_intro_auto_duration,
            "projectIntroClipSegments": state.project_intro_clip_count,
            "busy": state.scanning, "introBusy": state.intro_scanning,
            "generationActive": self.cb_generation_cancel.is_some(),
            "generationStage": &state.generation_stage,
            "generationStep": state.generation_step,
            "archivePending": self.cb_pending_used.is_some(),
            "generatedProject": &self.cb_generated_project, "status": &state.status,
        });
        Ok(Reply::Document(serde_json::json!({
            "builderRevision": concat_mcp::production::revision(&fingerprint),
            "projectRoot":fingerprint["projectRoot"],"selectedProjectFolder":state.project_folder,"sections":fingerprint["sectionSources"],"inputError":state.input_error,
            "busy": state.scanning || state.intro_scanning,
            "generationActive": self.cb_generation_cancel.is_some(),
            "generationStage": &state.generation_stage,
            "generationStep": state.generation_step,
            "archivePending": self.cb_pending_used.is_some(),
            "pendingUsedProject": self.cb_pending_used.as_ref().map(|pending|pending.project.to_string_lossy().into_owned()),
            "previewOpen": self.cb_playback_preview.is_some(),
            "previewReady": !state.preview_shots.is_empty(),
            "previewSummary": &state.preview,
            "generatedProject": &self.cb_generated_project,
            "status": &state.status, "profile": profile,
            "musicSettings": state.music_settings, "musicSource": music_source,
            "introSettings": state.intro_settings,
            "projectIntroAvailable": state.project_intro_available,
            "projectIntroNarrationDurationSeconds": state.project_intro_narration_duration,
            "projectIntroAutomaticDurationSeconds": state.project_intro_auto_duration,
            "projectIntroClipSegments": state.project_intro_clip_count,
            "narration": &state.narration, "narrationJson": &state.narration_json, "durationSeconds": state.duration,
            "mediaFolder": &state.folder, "introFolder": &state.intro_folder,
            "outputFolder": &self.cb_output_folder, "projectName": state.effective_name(),
            "imageCount": state.images(), "videoCount": state.videos(),
            "introCount": state.intro_assets.len(), "keywords": &state.keyword_summary,
            "introKeywords": &state.intro_summary,
            "overallVideoPercent": profile["overallVideoPercent"].as_u64()
                .unwrap_or(u64::from(self.prefs.c_builder_video_ratio.unwrap_or(30))).min(100),
            "learnedKeywordRuleCount":state.learned_image_rules.len()+state.learned_video_rules.len(),
        })))
    }

    pub(super) fn live_builder_mutate(&mut self, spec: &serde_json::Value) -> Result<concat_api::Reply, concat_api::ApiError> {
        use concat_api::{ApiError, ErrorCode, Reply};
        let refused = |message| ApiError::new(ErrorCode::Refused, message);
        let invalid = |message| ApiError::invalid(message);
        let Reply::Document(status) = self.live_builder_status()? else {
            return Err(invalid("Unexpected builder state"));
        };
        let action = spec["action"].as_str().ok_or_else(|| invalid("Missing builder action"))?;
        let fields = spec.as_object().ok_or_else(|| invalid("Expected builder operation object"))?;
        let allowed: &[&str] = match action {
            "c_builder_execute" => &["action", "expectedRevision", "profile", "confirmArchiveUsed", "musicSettings"],
            "c_builder_plan" => &["action", "expectedRevision", "profile"],
            "c_builder_preview" => &["action", "expectedRevision", "profile", "images", "videos", "mode"],
            "c_builder_cancel" => &["action", "expectedRevision"],
            "c_builder_retry_used" => &["action", "expectedRevision", "confirmArchiveUsed"],
            "c_builder_open_generated" => &["action", "expectedRevision", "confirm"],
            _ => return Err(invalid("Unsupported builder action")),
        };
        if fields.keys().any(|k| !allowed.contains(&k.as_str())) {
            return Err(invalid("Unknown builder operation field"));
        }
        if spec["expectedRevision"].as_str().is_none() || spec["expectedRevision"] != status["builderRevision"] {
            return Err(refused("Builder changed; read c_builder_status again"));
        }
        if self.confirm.is_some() { return Err(refused("Finish the GUI confirmation first")); }
        match action {
            "c_builder_cancel" => {
                if self.cb_generation_cancel.is_none() { return Err(refused("No active builder generation or archive retry")); }
                self.builder_cancel_generation();
                return self.live_builder_status();
            }
            "c_builder_retry_used" => {
                if spec["confirmArchiveUsed"].as_bool()!=Some(true) {return Err(refused("Explicit approval is required to retry moving used source media"));}
                if self.cb_pending_used.is_none() || self.c_builder.scanning {return Err(refused("No pending used-media transaction is ready to retry"));}
                self.builder_retry_used();
                return self.live_builder_status();
            }
            "c_builder_open_generated" => {
                if spec["confirm"].as_bool()!=Some(true) {return Err(refused("Explicit confirmation is required to open the generated project"));}
                let path=self.builder_open_generated_checked().map_err(|error|ApiError::new(ErrorCode::Refused,error))?;
                return Ok(Reply::Document(serde_json::json!({"opened":true,"projectPath":path})));
            }
            _ => {}
        }
        if self.c_builder.scanning || self.c_builder.intro_scanning || self.cb_pending_used.is_some()
            || self.cb_playback_preview.is_some() {
            return Err(refused("Finish the current scan, preview, generation or blocked archival step first"));
        }
        if self.c_builder.duration.is_none() || self.c_builder.narration.is_empty()
            || self.c_builder.folder.is_empty() || self.c_builder.assets.is_empty() {
            return Err(refused("Configure and scan the media library and choose narration in C Builder Home first"));
        }
        let profile_value=spec.get("profile").filter(|v|v.is_object()).ok_or_else(||invalid("Supply the complete native planning profile"))?;
        let mut parsed=concat_project::planning::Profile::from_json(&profile_value.to_string()).map_err(|e|ApiError::invalid(e.to_string()))?;
        if parsed.media_selection.is_none(){return Err(invalid("Profile must include native keyword selection"));}
        // The Home/MCP surface shares the GUI's background-computed alignment.
        // Do not run fuzzy matching inside a synchronous MCP request.
        let alignment=self.c_builder.narration_alignment.clone();
        if self.c_builder.narration_analysis.is_some() && alignment.is_none() {
            return Err(refused("Narration matching is still pending; wait for the media library refresh to finish"));
        }
        crate::c_builder_intelligence::prepare_profile_with_alignment(
            &mut parsed,alignment.as_ref(),self.prefs.c_builder_video_ratio.unwrap_or(30))
            .map_err(ApiError::invalid)?;
        let profile=serde_json::to_string_pretty(&parsed).unwrap_or_default();
        match action {
            "c_builder_plan" => {
                crate::c_builder::save_planning_settings(&self.host.dirs.config,&parsed)
                    .map_err(|error|ApiError::new(ErrorCode::Refused,error))?;
                if let Some(selection)=parsed.media_selection.as_ref(){
                    self.c_builder.remember_manual_selection(selection);
                    if let Err(error)=crate::c_builder::save_intelligence_rules(&self.c_builder_rules_directory(),&self.c_builder) {
                        self.notify(&format!("Selection applied, but learning rules could not be saved: {error}"),true);
                    }
                }
                self.c_builder.profile_json=profile;
                self.c_builder.narration_alignment=alignment;
                self.c_builder.auto_selection_applied=true;
                self.c_builder.preview.clear();self.c_builder.preview_shots.clear();self.c_builder.preview_plan_key.clear();
                self.prefs.c_builder_video_ratio=parsed.overall_video_percent;
                self.prefs.save(&self.host.dirs);
                self.live_builder_status()
            }
            "c_builder_preview" => {
                if let Some(selection)=parsed.media_selection.as_ref(){
                    self.c_builder.remember_manual_selection(selection);
                    if let Err(error)=crate::c_builder::save_intelligence_rules(&self.c_builder_rules_directory(),&self.c_builder) {
                        self.notify(&format!("Selection applied, but learning rules could not be saved: {error}"),true);
                    }
                }
                let mode=spec["mode"].as_str().ok_or_else(||invalid("Choose preview or reroll mode"))?;
                if !matches!(mode,"preview"|"reroll"){return Err(invalid("Preview mode must be preview or reroll"));}
                let images=spec["images"].as_str().unwrap_or("");
                let videos=spec["videos"].as_str().unwrap_or("");
                if !crate::c_builder_preview_request(self,&profile,images,videos,mode){return Err(refused("Native preview planning did not start; inspect C Builder status"));}
                self.live_builder_status()
            }
            "c_builder_execute" => {
                if spec["confirmArchiveUsed"].as_bool()!=Some(true) {
                    return Err(refused("Explicit approval required: generation archives used source media into used/."));
                }
                if self.cb_output_folder.trim().is_empty(){return Err(refused("Choose an output folder in C Builder Home first"));}
                let previous_music=self.c_builder.music_settings;
                if let Some(value)=spec.get("musicSettings"){
                    let settings=serde_json::from_value::<crate::c_builder::BackgroundMusicSettings>(value.clone())
                        .map_err(|error|ApiError::invalid(error.to_string()))?;
                    self.c_builder.music_settings=settings.validate().map_err(ApiError::invalid)?;
                }
                if !crate::c_builder_generate(self,"","","",&profile){
                    self.c_builder.music_settings=previous_music;
                    return Err(refused("Native builder did not accept generation; inspect GUI notification"));
                }
                if let Some(selection)=parsed.media_selection.as_ref(){
                    self.c_builder.remember_manual_selection(selection);
                    if let Err(error)=crate::c_builder::save_intelligence_rules(&self.c_builder_rules_directory(),&self.c_builder) {
                        self.notify(&format!("Selection applied, but learning rules could not be saved: {error}"),true);
                    }
                }
                self.live_builder_status()
            }
            _ => Err(invalid("Unsupported builder action")),
        }
    }
}




impl Studio {
    /// Save the current C Builder name after typing pauses, without a manual button.
    pub(crate) fn schedule_c_builder_name_save(&mut self) {
        self.c_builder.name_save_status.clear();
        self.cb_name_save_timer.start(
            slint::TimerMode::SingleShot,
            std::time::Duration::from_millis(450),
            || {
                crate::host::Shell::with(|shell, app| {
                    let mut studio = shell.studio.borrow_mut();
                    let saved_name = if !studio.c_builder.project_name.trim().is_empty() {
                        studio.c_builder.project_name.trim().to_owned()
                    } else {
                        studio.c_builder.auto_name.clone()
                    };
                    studio.prefs.c_builder_project_name =
                        if saved_name.is_empty() { None } else { Some(saved_name) };
                    studio.prefs.c_builder_name_overridden =
                        studio.c_builder.name_overridden && !studio.c_builder.project_name.trim().is_empty();
                    let save_result = studio.prefs.save_checked(&studio.host.dirs);
                    studio.c_builder.name_save_status = match save_result {
                        Ok(()) => "Saved".to_owned(),
                        Err(error) => {
                            studio.notify(&format!("Project name could not be saved: {error}"), true);
                            String::new()
                        }
                    };
                    studio.publish(&app, &shell.models);
                });
            },
        );
    }
}
