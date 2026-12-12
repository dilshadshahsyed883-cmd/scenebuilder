#!/usr/bin/env python3
"""Caption Issue #71 source integration checks (no EXE/image build required)."""
from pathlib import Path
import ast
import re
import tomllib
import unittest

ROOT = Path(__file__).resolve().parents[1]
PROJECT = ROOT.parent / "concat-project" / "src"
STUDIO = (ROOT / "src/studio.rs").read_text(encoding="utf-8")
PREVIEW = (ROOT / "src/studio/caption_preview.rs").read_text(encoding="utf-8")
API = (ROOT.parent / "concat-api/src/caption_presets.rs").read_text(encoding="utf-8")
CONFIGURATION = API.split("pub fn gpu_caption_configuration", 1)[1].split("pub fn builtin_caption_commands", 1)[0]
UI = (ROOT / "ui/workspace/caption-preset-preview.slint").read_text(encoding="utf-8")
PRESETS = (ROOT / "src/presets.rs").read_text(encoding="utf-8")
STAGING = (PROJECT / "caption_preview.rs").read_text(encoding="utf-8")
EDITING = (PROJECT / "commands/editing.rs").read_text(encoding="utf-8")
COMMANDS = (PROJECT / "commands/mod.rs").read_text(encoding="utf-8")


class CaptionPresetRegression(unittest.TestCase):
    def test_all_can_apply_with_zero_caption_segments(self):
        self.assertIn("ui.set_can_apply_all(!concat_api::caption_presets::is_custom(chosen)", PREVIEW)
        body = STUDIO.split("pub fn apply_caption_preset", 1)[1].split("fn add_title", 1)[0]
        self.assertRegex(body, r'if all\s*\{\s*' + re.escape('let mut config=concat_api::caption_presets::gpu_caption_configuration_with_range(self.project(),preset,&style,self.caption_group_range().or(Some((3,7))));'))
        self.assertIn('commands.extend(config);', body)
        self.assertIn("Command::SetCaptionPresetSettings", CONFIGURATION)
        self.assertIn('let mut settings = serde_json::json!({', CONFIGURATION)
        self.assertIn('commands.push(Command::SetCaptionPresetSettings { settings });', CONFIGURATION)
        self.assertIn("sourceClipId", CONFIGURATION)
        self.assertIn('generateOnGpu', CONFIGURATION)
        command_source = re.sub(r"///[^\n]*", "", COMMANDS)
        self.assertRegex(command_source, r"SetCaptionPresetSettings\s*\{\s*settings:\s*serde_json::Value\s*\}")

    def test_no_synthetic_words_are_saved_as_project_captions(self):
        body = STUDIO.split("pub fn apply_caption_preset", 1)[1].split("fn add_title", 1)[0]
        self.assertNotIn("AddTextClip", body)
        self.assertNotIn("SetClipTransform", body)
        self.assertIn('fields.remove("content")', CONFIGURATION)
        self.assertIn('fields.remove("karaokeWords")', CONFIGURATION)
        self.assertIn('fields.remove("karaokeWord")', CONFIGURATION)
        self.assertNotIn("AddTextClip", CONFIGURATION)
        self.assertNotIn("SetClipTransform", CONFIGURATION)
        self.assertIn("gpu_caption_configuration_with_range(self.project(),preset,&style,self.caption_group_range().or(Some((3,7))))", body)
        self.assertIn("set_regroup_scope(&mut config,&regroup_ids)", body)
        self.assertIn("Command::Batch { commands }", body)
        self.assertIn('style.contains_key("content")', EDITING)
        self.assertIn('style.contains_key("karaokeWords")', EDITING)

    def test_bottom_center_and_manual_position_preservation(self):
        self.assertIn('if file.id.starts_with("cuda-caption.") { Some(0.35) }', PRESETS)
        self.assertNotIn('clip.offset_y = -0.35;', STAGING)
        self.assertIn('clip.offset_y = offset_y.unwrap_or(0.35);', STAGING)
        self.assertIn('"anchor": "bottom-center"', CONFIGURATION)
        self.assertIn('"safeMargin": 0.08', CONFIGURATION)
        self.assertIn('.and_then(|old| old.get("position")).cloned()', CONFIGURATION)

    def test_apply_all_matches_pr76_worker_v1_contract(self):
        body = CONFIGURATION
        for token in ('"model": "small"', '"wordTimestamps": true',
                      '"renderAfter": true', '"preset": preset',
                      '"position": gpu_position', '"style": gpu_style',
                      "fields.retain(|field, _|", '"style": wire_style',
                      "SetGpuCaptionRequest { request: None }"):
            self.assertIn(token, body)
        # Native project retains all user controls, but worker request must
        # exclude fields rejected by PR #76's STYLE_FIELDS validator.
        native_only = ('"italic"', '"align"', '"tracking"')
        gpu_only = body.split("fields.retain(|field, _|", 1)[1].split("));", 1)[0]
        worker = ROOT.parents[3] / 'cloud_render/scenebuilder/gpu/caption_jobs.py'
        module = ast.parse(worker.read_text(encoding='utf-8'))
        supported = next(ast.literal_eval(node.value) for node in module.body
                         if isinstance(node, ast.Assign)
                         and any(isinstance(t, ast.Name) and t.id == 'STYLE_FIELDS'
                                 for t in node.targets))
        self.assertEqual(set(re.findall(r'"(\w+)"', gpu_only)), supported)
        for key in native_only:
            self.assertNotIn(key, gpu_only)
        for key in ('"fontFamily"', '"fontWeight"', '"color"', '"background"',
                    '"backgroundRadius"', '"backgroundPaddingX"',
                    '"backgroundPaddingY"', '"karaokeColor"', '"lineHeight"',
                    '"wordSpacing"', '"maxLines"'):
            self.assertIn(key, gpu_only)
        self.assertIn('"x": (0.5 + position.get("offsetX")', body)
        self.assertIn('"y": (0.5 + position.get("offsetY")', body)

    def test_all_nine_text_caption_presets_have_native_ids_and_no_canvas_bars(self):
        paths = sorted((ROOT / "text-presets").glob("cuda-*/preset.toml"))
        self.assertEqual(len(paths), 9)
        ids = set()
        for path in paths:
            with path.open("rb") as f:
                item = tomllib.load(f)
            self.assertTrue(item["id"].startswith("cuda-caption."))
            self.assertNotIn(item["id"], ids)
            ids.add(item["id"])
            self.assertIn(item["id"], EDITING)
            self.assertLessEqual(len(item["name"]), 70)
        self.assertIn("cuda-caption.preset-2-yellow-bar", ids)
        with (ROOT / "text-presets/cuda-preset-2-yellow-bar/preset.toml").open("rb") as f:
            yellow = tomllib.load(f)
        self.assertEqual(yellow["style"]["background"], "#ffff00")
        self.assertEqual(yellow["style"]["color"], "#000000")
        self.assertEqual(yellow["style"]["fontWeight"], 900)
        self.assertIn('concat_api::caption_presets::is_caption(&p.id)', PREVIEW)
        self.assertIn('self.host', PREVIEW)
        self.assertIn('titles', PREVIEW)
        self.assertIn("CaptionPresetPreview.applied", UI)
        self.assertIn("CaptionPresetPreview.chosen", UI)

    def test_imported_gpu_artifacts_preserve_preset_and_word_timing(self):
        artifacts = (PROJECT / "gpu_captions.rs").read_text(encoding="utf-8")
        self.assertIn('"cuda-caption.preset-2-yellow-bar"', artifacts)
        self.assertIn('"cuda-caption.karaoke-highlight"', artifacts)
        self.assertIn("offset_y: Some(0.35)", artifacts)
        self.assertNotIn("offset_y: Some(if purple { 0.28 } else { -0.35 })", artifacts)
        self.assertIn("styled.content = generated.content.clone()", EDITING)
        self.assertIn("styled.karaoke_words = generated.karaoke_words.clone()", EDITING)
        self.assertIn("clip.offset_y = y;", EDITING)

    def test_imported_srt_lane_is_eligible_only_when_explicitly_selected(self):
        body = STUDIO.split("pub(crate) fn caption_visibility_ids", 1)[1].split("pub fn apply_caption_preset", 1)[0]
        self.assertIn("selected_lane.as_deref() == Some(c.track_id.as_str())", body)
        self.assertIn("identified_caption(c)", body)
        self.assertIn("caption_target(c)", body)
        self.assertIn("!self.locked(&c.track_id)", body)
        target = (PROJECT / "caption_preview.rs").read_text(encoding="utf-8")
        self.assertIn('!clip.extra.contains_key("canvasOwner")', target)
        self.assertIn('clip.extra.contains_key("gpuCaptionSource")', target)
        apply = STUDIO.split("pub fn apply_caption_preset", 1)[1].split("fn add_title", 1)[0]
        self.assertGreaterEqual(apply.count("self.caption_visibility_ids(all)"), 2)

    def test_stage_and_applied_state_are_separate(self):
        for token in ("on_style_font", "on_style_color", "applied_caption_id",
                      "caption_effective_style", "ui.set_applied",
                      "ui.set_previewing", "style_override"):
            self.assertIn(token, PREVIEW)
        for token in ("CaptionPresetPreview.applied", "CaptionPresetPreview.previewing",
                      "Apply to All Captions", "Apply to Selected Captions",
                      "Select a caption to enable Apply Selected.",
                      "CaptionPresetPreview.stage(card.id)"):
            self.assertIn(token, UI)
        # The inspector no longer exposes dedicated demo/cancel buttons.
        self.assertIn("studio.caption_preview.clear();", PREVIEW)
        self.assertIn("ui.on_scope", PREVIEW)

    def test_none_is_reversible_and_never_a_gpu_preset(self):
        self.assertIn("NO_CAPTION_PRESET", PREVIEW)
        self.assertIn('name: "None".into()', PREVIEW)
        self.assertIn('captionPresetHidden', EDITING)
        self.assertIn('staged.extra.remove("captionPreset")', EDITING)
        self.assertIn('staged.extra.remove("gpuCaptionRequest")', EDITING)
        self.assertIn('clip.extra.remove("captionPresetHidden")', EDITING)
        self.assertIn('visibility_command(ids, true, all)', STUDIO)
        self.assertIn('visibility_command(restore_ids, false, all)', STUDIO)
        self.assertIn('caption_hidden(original)', (ROOT.parent / "concat-host/src/titles.rs").read_text(encoding="utf-8"))
        self.assertIn('clip.get("captionPresetHidden") is True', (ROOT.parents[3] / "cloud_render/scenebuilder/hybrid/project.py").read_text(encoding="utf-8"))

    def test_compact_caption_inspector(self):
        panel = UI.split("export component CaptionPresetPreviewPanel", 1)[1].split("export component CaptionPresetApplyBar", 1)[0]
        for token in ('label: "Line Spacing"', 'label: "Word Spacing"',
                      'label: "Maximum Lines (0 = Auto)"', 'label: "Cancel Preview"',
                      '"Play Sample Demo"', "CaptionPresetPreview.demo-toggle()",
                      "CaptionPresetPreview.cancel()"):
            self.assertNotIn(token, panel)
        for token in ("property <bool> manage-custom-presets: false",
                      "if root.manage-custom-presets: VerticalLayout",
                      "CaptionPresetPreview.group-min", "CaptionPresetPreview.group-max",
                      'CaptionPresetPreview.group-range("min", v)',
                      'CaptionPresetPreview.group-range("max", v)',
                      'CaptionPresetPreview.custom-action("save",',
                      'CaptionPresetPreview.custom-action("rename",',
                      'CaptionPresetPreview.custom-action("update",',
                      'CaptionPresetPreview.custom-action("delete",'):
            self.assertIn(token, panel)


if __name__ == "__main__":
    unittest.main(verbosity=2)
