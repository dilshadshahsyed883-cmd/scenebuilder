#!/usr/bin/env python3
"""Issue #66: Home/Slint project management source and callback regressions.

Actual filesystem behavior is tested by the lightweight Rust source-check
harness, which compiles the production Rust modules directly.
"""
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
HOME = (ROOT / "concat/ui/start.slint").read_text(encoding="utf-8")
CONFIRM = (ROOT / "concat/ui/dialogs/confirm.slint").read_text(encoding="utf-8")
PANE = (ROOT / "concat/src/panes/start.rs").read_text(encoding="utf-8")
STUDIO = (ROOT / "concat/src/studio.rs").read_text(encoding="utf-8")
BACKEND = (ROOT / "concat-host/src/project_delete.rs").read_text(encoding="utf-8")
HOST_PROJECTS = (ROOT / "concat-host/src/projects.rs").read_text(encoding="utf-8")


class HomeProjectManagement(unittest.TestCase):
    def test_home_only_c_builder_launcher_without_removed_gpu_queue(self):
        wide = HOME.split("component WideHome inherits", 1)[1].split(
            "component NarrowHome inherits", 1
        )[0]
        narrow = HOME.split("component NarrowHome inherits", 1)[1].split(
            "export component StartScreen inherits", 1
        )[0]
        for page in (wide, narrow):
            self.assertIn('label: "C Builder";', page)
            self.assertNotIn('I18n.t("cloudGpu.gpuQueue")', page)
            self.assertIn("root.open-c-builder()", page)
            self.assertNotIn('BarAction { glyph:Glyph.slot;', page)
        self.assertNotIn("component CBuilderPane inherits", HOME)

    def test_settings_launchers_are_home_only(self):
        wide = HOME.split("component WideHome inherits", 1)[1].split("component NarrowHome inherits", 1)[0]
        narrow = HOME.split("component NarrowHome inherits", 1)[1].split("export component StartScreen inherits", 1)[0]
        for page in (wide, narrow):
            self.assertEqual(page.count('label: I18n.t("common.settings");'), 1)
            row = page.split('label: "C Builder";', 1)[1].split('clicked => { root.open-settings(); }', 1)[0]
            self.assertIn('label: I18n.t("common.settings");', row)
        app = (ROOT / "concat/ui/app.slint").read_text(encoding="utf-8")
        title = (ROOT / "concat/ui/title-bar.slint").read_text(encoding="utf-8")
        phone = (ROOT / "concat/ui/phone/editor.slint").read_text(encoding="utf-8")
        settings = (ROOT / "concat/src/panes/settings.rs").read_text(encoding="utf-8")
        self.assertEqual(app.count("open-settings => { root.open-settings(); }"), 1)
        self.assertNotIn("root.open-settings()", title)
        self.assertNotIn("root.open-settings()", phone)
        self.assertIn("if studio.on_start && !studio.cb_home {", settings)
        self.assertIn("SettingsDialog {", app)

    def test_recycle_uses_native_com_without_child_process(self):
        self.assertIn("IFileOperation", BACKEND)
        self.assertIn("CoInitializeEx", BACKEND)
        self.assertIn("CoUninitialize", BACKEND)
        self.assertNotIn("powershell.exe", BACKEND)
        self.assertIn("TSF_DELETE_RECYCLE_IF_POSSIBLE", BACKEND)

    def test_separate_visible_delete_with_no_card_open_callback(self):
        card = HOME.split("component PosterCard inherits Pressable {", 1)[1].split(
            "component ProjectsGrid inherits Rectangle {", 1
        )[0]
        self.assertIn('label: root.project.missing ? "Remove from Recent" : "Delete";', card)
        self.assertIn("glyph: Glyph.trash;", card)
        self.assertIn("root.delete-requested();", card)
        self.assertIn("clicked => { if !root.project.missing { root.opened(); } }", card)
        self.assertNotIn("root.forgotten();", card)
        delete = card.split('// This is a child hit target', 1)[1]
        self.assertNotIn("root.opened()", delete)
        narrow = HOME.split("component ProjectRow inherits Pressable {", 1)[1].split(
            "component SearchField inherits", 1
        )[0]
        self.assertIn("callback delete-requested();", narrow)
        self.assertIn("root.delete-requested();", narrow)
        self.assertNotIn("root.forgotten();", narrow)
        self.assertIn("delete-recent(path) => { root.delete-recent(path); }", HOME)

    def test_card_metadata_has_own_rows_and_delete_space(self):
        card = HOME.split("component PosterCard inherits Pressable {", 1)[1].split(
            "component ProjectsGrid inherits Rectangle {", 1
        )[0]
        self.assertIn('text: root.project.missing ? root.project.path : root.project.detail;', card)
        self.assertIn('text: root.project.missing ? I18n.t("start.folderNotFound") : root.project.when;', card)
        self.assertIn("root.width - 2 * root.inset - 103px", card)
        self.assertIn("x: root.width - self.width - 12px;", card)
        self.assertIn("width: root.project.missing ? 160px : 82px;", card)
        self.assertIn("visible: !root.project.missing;", card)
        for card_width in (220, 260, 320, 400):
            for button_width in (82, 160):
                x = card_width - button_width - 12
                self.assertGreaterEqual(x, 0)
                self.assertEqual(x + button_width, card_width - 12)
                if button_width == 82:
                    self.assertEqual(x, card_width - 94)

    def test_yes_cancel_and_resolved_path_before_recycle(self):
        self.assertIn('root.data.required-name == "" || root.typed-name == root.data.required-name', CONFIRM)
        self.assertIn('if root.data.required-name != ""', CONFIRM)
        self.assertIn('label: I18n.t("common.cancel")', CONFIRM)
        self.assertIn("if (root.authorized) { root.confirmed(); }", CONFIRM)
        self.assertIn("resolved_path: target.path.to_string_lossy()", PANE)
        dialog = STUDIO.split("Confirm::DeleteRecent { name, resolved_path, .. } =>", 1)[1].split("pub fn row_track", 1)[0]
        self.assertIn('title: "Delete Project from disk"', dialog)
        self.assertIn('action: "Yes".into()', dialog)
        self.assertIn('required_name: "".into()', dialog)
        self.assertIn("Windows Recycle Bin?", dialog)
        self.assertIn("{resolved_path}", dialog)
        self.assertNotIn("Type the exact project name", dialog)
        self.assertIn('concat_host::project_delete::recycle(', STUDIO)
        self.assertIn("let target = prepare(config, selected_path, expected_name, active_path)?;", BACKEND)

    def test_remove_from_list_only_exposed_for_missing_projects(self):
        app = (ROOT / "concat/ui/app.slint").read_text(encoding="utf-8")
        lib = (ROOT / "concat/src/lib.rs").read_text(encoding="utf-8")
        for token in ("start.removeFromList", "forget-recent", "callback forgotten", "root.forgotten", "root.deleted", "Key.Backspace", "Key.Delete"):
            self.assertNotIn(token, HOME)
        self.assertNotIn("start-forget-recent", app)
        self.assertNotIn("on_start_forget_recent", lib)
        self.assertNotIn("ForgetRecent", PANE)
        self.assertIn("RemoveMissingRecent", PANE)
        self.assertIn("projects::forget_missing(", PANE)
        self.assertIn("start-remove-missing-recent", app)
        self.assertNotIn("projects::forget(&studio.host.dirs.config, &path)", PANE)

    def test_tooltip_clears_on_screen_changes(self):
        app = (ROOT / "concat/ui/app.slint").read_text(encoding="utf-8")
        for trigger in ("changed on-start", "changed c-builder-home", "changed sheet-open"):
            self.assertIn("Tips.close();", app.split(trigger + " => {", 1)[1].split("}", 1)[0])

    def test_delete_still_recycles_safely(self):
        self.assertIn("concat_host::project_delete::recycle(", STUDIO)
        self.assertNotIn("concat_host::projects::forget(&self.host.dirs.config, &path)", STUDIO)
        self.assertIn("pub fn forget(", HOST_PROJECTS)
        self.assertIn("pub fn recycle(", BACKEND)
        self.assertNotIn("remove_dir_all(", BACKEND)
        self.assertIn("FOFX_RECYCLEONDELETE", BACKEND)
        self.assertIn("GetAnyOperationsAborted", BACKEND)
        self.assertIn("PostDeleteItem", BACKEND)
        self.assertIn("Project moved to Recycle Bin, but Recent metadata", BACKEND)

    def test_no_independent_editor_c_builder_tab_is_added(self):
        app = (ROOT / "concat/ui/app.slint").read_text(encoding="utf-8")
        self.assertIn("if root.on-start && !root.c-builder-home: StartScreen", app)


    def test_project_process_cleanup_precedes_recycle(self):
        delete = STUDIO.split("Some(Confirm::DeleteRecent", 1)[1].split("None =>", 1)[0]
        preflight = delete.index("concat_mcp::prepare_project_delete(&path)")
        cleanup = delete.index("concat_mcp::project_closed(&path)")
        recycle = delete.index("concat_host::project_delete::recycle(")
        self.assertLess(preflight, cleanup)
        self.assertLess(cleanup, recycle)
        release = STUDIO.split("fn release_project(&mut self)", 1)[1].split("fn request_posters", 1)[0]
        self.assertIn("concat_mcp::project_closed(&path)", release)
        capture = (ROOT / "concat-mcp/src/hyperframes_render_jobs.rs").read_text(encoding="utf-8")
        powershell = (ROOT / "concat-mcp/src/powershell.rs").read_text(encoding="utf-8")
        self.assertIn("terminate_owned_process_tree", capture)
        self.assertIn("stop_preview_server", capture)
        self.assertIn("taskkill", powershell)


if __name__ == "__main__":
    unittest.main()
