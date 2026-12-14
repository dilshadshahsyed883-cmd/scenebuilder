"""Issue #65 source contracts; actual slider interaction needs Windows acceptance."""
from pathlib import Path
import unittest

ROOT = Path(__file__).resolve().parents[1]
UI = ROOT / "ui"
SRC = ROOT / "src"


class CBuilderLinkedUiContracts(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.home = (UI / "workspace/c-builder-home.slint").read_text(encoding="utf-8")
        cls.pane = (UI / "workspace/c-builder.slint").read_text(encoding="utf-8")
        cls.primitives = (UI / "primitives/modal.slint").read_text(encoding="utf-8")
        cls.selection = (UI / "workspace/c-builder-selection.slint").read_text(encoding="utf-8")
        cls.editor = (UI / "editor.slint").read_text(encoding="utf-8")
        cls.studio = (SRC / "studio.rs").read_text(encoding="utf-8")
        cls.lib = (SRC / "lib.rs").read_text(encoding="utf-8")
        cls.builder_home = (SRC / "studio/c_builder_home.rs").read_text(encoding="utf-8")
        cls.intelligence = (SRC / "c_builder_intelligence.rs").read_text(encoding="utf-8")
        cls.headless = (SRC / "c_builder_headless.rs").read_text(encoding="utf-8")
        cls.engine = (SRC / "c_builder.rs").read_text(encoding="utf-8")
        cls.package = (SRC / "c_builder_package.rs").read_text(encoding="utf-8")
        cls.used = (SRC / "c_builder_used.rs").read_text(encoding="utf-8")

    def test_c_builder_remains_home_only_and_keeps_output_actions(self):
        self.assertIn("CBuilderPane {", self.home)
        self.assertNotIn("CBuilderPane {", self.editor)
        for phrase in ("Home", "Output Folder", "Open in Editor", "Retry used-media"):
            self.assertIn(phrase, self.home)
        for phrase in ("used-pending", "cb-project-name", "cb-name-preview", "cb-generate-project"):
            self.assertIn(phrase, self.home)

    def test_linked_rails_are_atomically_persisted_for_both_media_types(self):
        self.assertIn("rail: true", self.selection)
        self.assertIn("Each enabled keyword shares one 100% budget", self.selection)
        self.assertIn("root.changed(false, keyword, selected, weight)", self.selection)
        self.assertIn("root.changed(true, keyword, selected, weight)", self.selection)
        self.assertIn("root.equalize(false)", self.selection)
        self.assertIn("root.equalize(true)", self.selection)
        self.assertIn("selection.change_keyword(video,keyword,selected", self.studio)
        self.assertIn("selection.normalize()", self.studio)
        self.assertIn("editor.on_cb_equalize_keywords", self.lib)

    def test_compact_tiles_separate_toggle_from_percentage_popup(self):
        tile = self.selection.split("component KeywordTile", 1)[1].split("component KeywordGrid", 1)[0]
        body = tile.split("body-touch := TouchArea", 1)[1].split("chip := Rectangle", 1)[0]
        chip = tile.split("percent-touch := TouchArea", 1)[1].split("share-popup := PopupWindow", 1)[0]
        self.assertIn("root.changed(!root.entry.selected", body)
        self.assertNotIn("share-popup.show()", body)
        self.assertIn("share-popup.show()", chip)
        self.assertNotIn("root.changed(", chip)
        self.assertIn("Theme.accent-soft", tile)
        self.assertIn("root.entry.available", tile)
        self.assertIn("root.entry.required > root.entry.available", tile)
        self.assertIn("root.insufficient ? #542626", tile)
        grid = self.selection.split("component KeywordGrid", 1)[1].split("export component CBuilderSelectionPanel", 1)[0]
        self.assertNotIn("details-requested", self.selection)
        self.assertNotIn("details-popup.show()", tile)
        self.assertIn("root.show-details()", tile)
        self.assertIn('text: "Required: " + root.details-entry.required', grid)
        self.assertEqual(grid.count("details-popup := PopupWindow"), 1)
        self.assertIn("changed entries => { details-popup.close(); }", grid)
        self.assertIn("details-popup.show()", grid)
        self.assertIn("required:required_by_group.get(keyword)", (SRC / "studio.rs").read_text(encoding="utf-8"))
        self.assertIn("if !root.entry.selected { share-popup.close(); }", tile)
        self.assertIn("changed busy", tile)
        self.assertIn('label: "Done"', tile)
        self.assertIn("close-on-click-outside", tile)
        self.assertIn("root.width >= 720px ? 3 : root.width >= 480px ? 2 : 1", self.selection)
        self.assertIn("for entry[index] in root.entries: KeywordTile", self.selection)
        self.assertIn("KeywordGrid { entries: root.images", self.selection)
        self.assertIn("KeywordGrid { entries: root.videos", self.selection)
        self.assertNotIn("component KeywordRow", self.selection)

    def test_overall_ratio_and_unchecked_rails(self):
        self.assertIn("Overall Media Ratio", self.selection)
        self.assertIn("enabled: !root.busy && root.entry.selected", self.selection)
        self.assertIn("Editor.cb-overall-video-ratio-changed(value)", self.home)
        self.assertIn("editor.on_cb_overall_video_ratio_changed", self.lib)
        ratio = self.lib.split("editor.on_cb_overall_video_ratio_changed", 1)[1].split("editor.on_cb_videos_toggled", 1)[0]
        self.assertIn("profile.overall_video_percent=Some(percent)", ratio)
        self.assertIn("studio.c_builder.profile_json=", ratio)
        self.assertIn("profile.overall_video_percent.get_or_insert", self.intelligence)

    def test_compact_planning_form_is_wired_to_backend(self):
        for label in (
            "Media Library", "Media Selection", "Preview Plan", "Reroll",
            "Generate Native Concat Timeline",
            "Opening video %", "Ending video %", "Image min", "Image max",
            "Video min", "Video max", "Max video run", "Max image run",
            "Repeat limit", "Random seed",
        ):
            self.assertIn(label, self.pane)
        self.assertNotIn("Planning settings save automatically", self.pane)
        self.assertIn('root.planning-saved ? "Saved" : ""', self.pane)
        for label in ("Planning profile","Profile name","Advanced / Edit JSON","Pin Preview Shot","Clear Pins","Delete Saved",'label: "Store"','label: "Duplicate"','label: "Rename"','label: "Import"','label: "Export"'):
            self.assertNotIn(label,self.pane)
        self.assertIn('label: "Opening video %"',self.pane)
        self.assertIn('label: "Ending video %"',self.pane)
        self.assertIn("save_planning_settings",self.lib)
        self.assertIn("load_planning_settings",self.studio)
        self.assertIn("simplify_planning",self.lib)
        for label in ("Select Project Folder","root.name-save-status","root.status","root.narration-duration"):
            self.assertIn(label,self.pane)
        self.assertNotIn('label: "Select Audio"',self.pane)
        self.assertNotIn('label: "Select JSON"',self.pane)
        self.assertNotIn("root.name-preview",self.pane)
        self.assertNotIn("Use Audio Name",self.pane)
        self.assertLess(self.pane.index('label: "Select Project Folder"'),self.pane.index('Text { text: "Project name"'))
        self.assertLess(self.pane.index('Text { text: "Project name"'),self.pane.index('label: "Media Selection"'))
        self.assertIn("cb-name-save-status",self.editor)
        self.assertIn("schedule_c_builder_name_save",self.lib)
        for label in ('label:"Media Library"','label:"Timeline Builder"','label:"Media Selection"'):
            self.assertLess(self.home.index(label),self.home.index("        PaneScroll {"))
        self.assertIn("page <=> root.page",self.home)
        self.assertNotIn('label: "Timeline Builder"',self.pane)
        self.assertIn("callback tune-profile(", self.pane)
        self.assertIn("Editor.cb-tune-profile(", self.home)
        self.assertIn("callback cb-tune-profile(", self.editor)
        self.assertIn('caption: "Repeat limit"; value <=> root.tune-repeat-limit;', self.pane)
        self.assertIn("plan-repeat-limit: Editor.cb-plan-repeat-limit", self.home)
        self.assertIn("cb-plan-repeat-limit", self.editor)
        self.assertIn("repeat-limit:string, seed:string", self.editor)
        self.assertIn('profile.repeat_limit=parse_usize("Repeat limit",&repeat_limit)?;', self.lib)
        self.assertIn("editor.on_cb_tune_profile(", self.lib)
        self.assertIn("profile.validate()", self.lib)

    def test_timeline_builder_uses_grouped_panels_and_usable_advanced_grid(self):
        timeline = self.pane.split("if root.page == 1: VerticalLayout {", 1)[1]
        self.assertGreaterEqual(timeline.count("background: Theme.panel;"), 6)
        self.assertGreaterEqual(timeline.count("border-radius: Theme.r-lg;"), 6)
        self.assertIn('text: "Timeline"', timeline)
        self.assertIn('text: "Advanced timeline rules"', timeline)
        self.assertIn("GridLayout {", timeline)
        for cell in (
            "row: 0; col: 0", "row: 0; col: 1", "row: 0; col: 2", "row: 0; col: 3",
            "row: 1; col: 0", "row: 1; col: 1", "row: 1; col: 2", "row: 1; col: 3",
        ):
            self.assertIn(cell, timeline)
        self.assertNotIn('TuneField { max-width: 215px;', timeline)
        self.assertIn('width: 300px;', timeline)
        self.assertIn('label: root.generating ? "Generating timeline..." : "Generate Native Concat Timeline"', timeline)
        self.assertIn("root.music-settings-changed(root.tune-music-enabled", timeline)
        self.assertIn("root.intro-settings-changed(root.tune-intro-enabled", timeline)

    def test_intro_library_ui_is_removed_but_project_scanning_remains(self):
        engine = (SRC / "c_builder.rs").read_text(encoding="utf-8")
        for obsolete in (
            "Intro Clips Library", "intro-folder:", "intro-probed:", "intro-reused:",
            "intro-summary:", "intro-status:", "intro-scan-done", "intro-scan-total",
            "intro-scanning", "intro-keywords", "intro-selection-summary",
            "import-intro-folder", "refresh-intro-folder", "clear-intro-folder",
            "intro-keyword-changed", "equalize-intro-keywords",
        ):
            self.assertNotIn(obsolete, self.pane)
        self.assertNotIn("intro-videos", self.selection)
        self.assertNotIn("Equalize Intro Videos", self.selection)
        for obsolete in (
            "cb-intro-folder", "cb-intro-probed", "cb-intro-reused", "cb-intro-summary",
            "cb-intro-status", "cb-intro-scan-done", "cb-intro-scan-total",
            "cb-intro-scanning", "cb-intro-keywords", "cb-intro-selection-summary",
            "cb-import-intro-folder", "cb-refresh-intro-folder", "cb-clear-intro-folder",
            "cb-intro-keyword-changed", "cb-equalize-intro-keywords",
        ):
            self.assertNotIn(obsolete, self.editor)
        for obsolete in (
            "on_cb_import_intro_folder", "on_cb_refresh_intro_folder",
            "on_cb_clear_intro_folder", "on_cb_intro_keyword_changed",
            "on_cb_equalize_intro_keywords", "set_c_builder_intro_keyword",
            "equalize_c_builder_intro", "c_builder_intro_rows",
        ):
            self.assertNotIn(obsolete, self.lib + self.studio)
        self.assertIn("intro-count:Editor.cb-intro-count", self.home)
        self.assertIn("set_cb_intro_count", self.studio)
        self.assertIn("c_builder_intelligence::plan_profile", self.lib)
        self.assertIn("c_builder_intelligence::prepare_profile", self.lib)
        self.assertIn("crate::c_builder::plan_profile_with_intro", self.intelligence)
        self.assertIn("let has_selected_group", engine)
        self.assertIn("No usable project intro videos are available", engine)
        for adapter in (self.lib, self.headless):
            self.assertIn("c_builder_intelligence::plan_profile", adapter)
            self.assertIn("c_builder_intelligence::prepare_profile", adapter)
        self.assertIn("finish_all_libraries", self.lib)
        self.assertIn("c-builder-intro-cache.json", self.lib)
        self.assertIn("c_builder::scan_project_intro", self.lib)

    def test_intro_scan_is_background_only(self):
        page = self.pane.split("if root.page == 0:", 1)[1].split("if root.page == 2:", 1)[0]
        self.assertNotIn('Button { label:"Import Folder"', page)
        self.assertIn('Button { label:"Refresh"', page)
        self.assertIn("Clips/ folder is scanned here automatically",page)
        self.assertIn('label: "Select Project Folder"',self.pane)
        self.assertIn("root.scan-done", page)
        self.assertIn("root.scan-total>root.scan-done", page)
        self.assertNotIn("intro-scan", page)
        self.assertNotIn("intro-status", page)
        self.assertNotIn("intro-scanning", page)
        self.assertNotIn("intro-folder", page)
        self.assertNotIn("intro-keywords", self.pane)
        self.assertNotIn("Editor.cb-intro-scan-done", self.home)
        self.assertNotIn("set_cb_intro_scan_done", self.studio)
        self.assertIn("on_cb_project_name_edited", self.lib)
        self.assertIn("c_builder_intro_scan(studio,intro_root)", self.lib)
        self.assertIn("c_builder_intro_scan(&mut studio,folder)", self.lib)
        intro = self.lib.split("fn c_builder_intro_scan(", 1)[1]
        self.assertIn("studio.c_builder.intro_scan_done=done", intro)
        self.assertNotIn("studio.c_builder.scan_done=done", intro)
        self.assertIn("studio.c_builder.apply_intro_report(report)", intro)
        self.assertIn("self.c_builder.apply_intro_report(scan)", self.builder_home)
        engine = (SRC / "c_builder.rs").read_text(encoding="utf-8")
        summary = engine.split("pub fn apply_intro_report(", 1)[1].split("pub fn remembered_keyword_weight", 1)[0]
        self.assertIn('format!("{k}: {v} videos")', summary)
        self.assertNotIn("images,", summary)

    def test_playback_preview_buttons_and_shared_plan(self):
        labels=['label: "Preview Plan"','label: "Preview Intro"','label: "Preview Video"','label: "Reroll"']
        self.assertEqual(sorted(self.pane.index(label) for label in labels),[self.pane.index(label) for label in labels])
        self.assertIn('root.plan-intro > 0',self.pane)
        self.assertIn('open:Editor.cb-preview-open',self.home)
        self.assertIn('c_builder::preview_range_with_project_intro',self.lib)
        self.assertIn('c_builder::build_native_project_with_music',self.lib)
        self.assertIn('key==studio.c_builder.preview_plan_key',self.lib)
        self.assertIn('studio.builder_preview_close()',self.lib)

    def test_plan_text_is_only_shown_by_explicit_plan_preview(self):
        self.assertIn("property <bool> plan-text-visible: false;", self.pane)
        self.assertIn('if root.plan-text-visible && root.preview != "": Text', self.pane)
        self.assertNotIn('if root.preview != "": Text', self.pane)
        for label, visible in (("Preview Plan", "true"), ("Preview Intro", "false"),
                               ("Preview Video", "false"), ("Reroll", "false")):
            button = next(line for line in self.pane.splitlines() if f'label: "{label}"' in line)
            self.assertIn(f"clicked => {{ root.plan-text-visible = {visible}; root.plan-profile(", button)

    def test_compact_intro_music_and_readiness_controls(self):
        self.assertIn('label: root.tune-intro-enabled ? "Intro: Enabled" : "Intro: Disabled"', self.pane)
        self.assertIn('primary: root.tune-intro-enabled', self.pane)
        self.assertIn('root.intro-settings-changed(root.tune-intro-enabled', self.pane)
        self.assertIn('label: root.tune-music-enabled ? "Music: Enabled" : "Music: Disabled"', self.pane)
        self.assertIn('primary: root.tune-music-enabled', self.pane)
        self.assertIn('component ReadinessChip', self.pane)
        self.assertIn('ReadinessChip { label: "Name"', self.pane)
        self.assertNotIn('This project intro plays before the main narration.', self.pane)
        self.assertNotIn('One shared music.mp3 is loaded automatically', self.pane)
        self.assertNotIn('Narration & project', self.pane)

    def test_video_only_intro_is_wired(self):
        self.assertIn('label: "Main narration intro (s)"', self.pane)
        self.assertIn('Math.floor(root.narration-duration / 3)', self.pane)
        self.assertIn('root.tune-closing, root.tune-intro,', self.pane)
        self.assertIn('plan-intro: Editor.cb-plan-intro', self.home)
        self.assertIn('cb-plan-intro:0', self.editor)
        self.assertIn('set_cb_plan_intro', self.studio)
        self.assertIn('profile.video_intro_seconds=intro.round()', self.lib)

    def test_project_specific_intro_media_isolated_and_audio_is_conditional(self):
        engine = (SRC / "c_builder.rs").read_text(encoding="utf-8")
        for value in (
            'project_intro_slug', '"Scene builder"', '"intro"', '"intro narration.mp3"',
            '"intro music.mp3"', 'c-builder-intro-settings.json', 'ProjectIntroSettings',
            'min_clip_seconds: 2.0', 'max_clip_seconds: 4.0', 'plan_project_intro_clips',
            'load_project_intro', 'scan_intro_root', 'scan_project_intro',
            'project_intro_folder_in_root', 'project_intro_available_in_root',
            'is_project_intro_path', 'main_narration_clip_id', 'preview_range_with_project_intro',
            'write_native_with_project_intro_and_sidecars', 'video.muted=Some(true)', '"T2"', '"T4"',
        ):
            self.assertIn(value, engine)
        self.assertNotIn('direct_child_file(folder, "intro clips.mp4"', engine)
        self.assertIn('c_builder_load_project_intro(&intro_library,&project_intro_name,intro_settings)', self.lib)
        self.assertIn('c_builder_project_intro_available(&root,&project_name)', self.lib)
        self.assertIn('intro off', self.lib.lower())
        finish_intro = self.used.split("fn finish_kind(", 1)[1].split("pub fn finish_libraries", 1)[0]
        self.assertIn("scan_project_intro(library,&project_name,cache", finish_intro)
        self.assertNotIn("scan_intro(library,cache", finish_intro)
        self.assertIn('project_intro.as_ref()', self.lib)
        self.assertIn('project-intro-available', self.pane)
        self.assertIn('caption: "Total (s)"', self.pane)
        self.assertIn('caption: "Min (s)"', self.pane)
        self.assertIn('caption: "Max (s)"', self.pane)
        self.assertIn('cb-intro-settings-changed', self.editor)
        self.assertIn('editor.on_cb_intro_settings_changed', self.lib)
        self.assertIn('load_project_intro_settings', self.studio)
        self.assertIn('cb-project-intro-available', self.editor)
        self.assertIn('project-intro-available:Editor.cb-project-intro-available', self.home)
        self.assertIn('set_cb_project_intro_available', self.studio)

    def test_keyword_preservation_only_after_verified_archive(self):
        finished = self.builder_home.split("pub fn builder_archive_finished", 1)[1].split("pub fn builder_retry_used", 1)[0]
        success, failure = finished.split("\n            Err(error)=>", 1)
        self.assertIn("preserve_keyword_selections_after_build()", success)
        self.assertNotIn("preserve_keyword_selections_after_build()", failure)
        self.assertIn("remembered_keyword_weight(video,keyword)", self.studio)
        self.assertIn("forget_keyword_weight(video, keyword)", self.studio)
        self.assertIn('" saved"', self.selection)
        self.assertIn("enabled: !root.busy && root.entry.selected", self.selection)

    def test_music_controls_and_shared_preview_assembly_are_wired(self):
        fingerprint = self.builder_home.split("let fingerprint =", 1)[1].split("Ok(Reply::Document", 1)[0]
        self.assertIn('"musicSettings": state.music_settings', fingerprint)
        self.assertIn('"musicSource": &music_source', fingerprint)
        self.assertIn('spec.get("musicSettings")', self.builder_home)
        self.assertIn("self.c_builder.music_settings=previous_music", self.builder_home.replace(" ", ""))
        self.assertIn("c_builder::build_native_project_with_music", self.lib)
        self.assertIn("c_builder::write_native_with_music_and_sidecars", self.headless)
        self.assertIn("Music changed; inspect again", self.headless)

    def test_optional_music_errors_are_gated_and_project_music_is_supported(self):
        self.assertIn("validate_music_source_if_enabled(music_settings.enabled,&current_music)?", self.lib)
        self.assertIn("validate_music_source_if_enabled(music_settings.enabled,&current_music)?", self.headless)
        self.assertNotIn("Ambiguous optional music must fail discovery", self.lib)
        self.assertIn("if !settings.enabled { return Ok(false); }", self.engine)
        self.assertIn("pub fn validate_for_use(self)", self.engine)
        self.assertIn("settings.validate_for_use()", self.engine)
        self.assertIn("settings.validate_for_use()", self.lib)
        self.assertIn("validate_for_use()", self.headless)
        self.assertIn("if actual != source", self.engine)
        self.assertNotIn("Background music must remain at Scene builder/music/music.mp3", self.engine)
        self.assertIn("fn music_path(&self)", self.package)
        self.assertIn("Multiple background music files found in project Music/", self.package)

    def test_generation_does_not_publish_detailed_plan_preview(self):
        preview_callback = self.lib.split("editor.on_cb_plan_profile(", 1)[1].split("editor.on_cb_preview_toggle(", 1)[0]
        preview = self.lib.split("pub(crate) fn c_builder_preview_request(", 1)[1].split("pub(crate) fn c_builder_generate(", 1)[0]
        callback = self.lib.split("editor.on_cb_generate_project(", 1)[1].split("// ── the bin", 1)[0]
        self.assertIn("c_builder_preview_request(&mut studio,", preview_callback)
        self.assertIn("c_builder_generate(&mut studio,", callback)
        self.assertIn("studio.c_builder.preview=summary", preview)
        self.assertIn("studio.c_builder.preview_shots=shots", preview)
        self.assertIn('action=="reroll"', preview)
        generate = self.lib.split("pub(crate) fn c_builder_generate(", 1)[1].split("fn check_cb_libraries(", 1)[0]
        self.assertLess(generate.index("studio.c_builder.preview.clear()"), generate.index("host::spawn("))
        self.assertLess(generate.index("studio.c_builder.preview_shots.clear()"), generate.index("host::spawn("))
        self.assertNotIn("studio.c_builder.preview=", generate)
        self.assertIn("finish_all_libraries_with_supporting", generate)
        self.assertIn("pending.supporting.as_ref()", generate)
        self.assertIn("supporting_sources", generate)
        self.assertIn("intro:None", generate.replace(" ", ""))
        self.assertIn("pending.intro.as_ref(),&cancel", generate.replace(" ", ""))
        self.assertIn("studio.builder_archive_finished(pending,finish)", generate)
        self.assertIn("supporting_job", self.headless)
        self.assertIn("letexpected=normal.len()+supporting_job.as_ref()", self.headless.replace(" ", ""))

    def test_generate_timeline_uses_inline_busy_feedback_not_progress_panel(self):
        self.assertNotIn('if root.generating || root.generation-stage != "": Rectangle', self.home)
        self.assertIn("generation-stage:root.generation-stage;", self.home)
        self.assertIn('in property <string> generation-stage;', self.pane)
        self.assertIn('label: root.generating ? "Generating timeline..." : "Generate Native Concat Timeline"', self.pane)
        self.assertIn("busy: root.generating;", self.pane)
        self.assertIn("Timeline generated successfully. Preview first, then open in Editor.", self.pane)
        self.assertIn("in property <bool> busy;", self.primitives)
        self.assertIn('text: root.spinner-frame == 0 ? "◴"', self.primitives)
        self.assertIn("running: root.busy;", self.primitives)
        self.assertIn("enabled: root.enabled && !root.busy;", self.primitives)

    def test_legacy_and_generation_paths_use_canonical_shares(self):
        self.assertIn("if let Some(selection)=profile.media_selection.as_mut(){selection.normalize();}", self.lib)
        self.assertIn('profile.media_selection.as_mut().expect("selection prepared").normalize()', self.intelligence)
        self.assertIn("studio.builder_archive_finished(pending,finish)", self.lib)
        self.assertIn("studio.c_builder.effective_name()", self.lib)
        self.assertIn("studio.c_builder.profile_json=encoded.clone()", self.lib.replace(" ", ""))


if __name__ == "__main__":
    unittest.main()


