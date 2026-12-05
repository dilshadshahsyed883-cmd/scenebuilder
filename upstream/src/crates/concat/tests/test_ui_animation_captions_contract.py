#!/usr/bin/env python3
"""Focused desktop UI contract checks; no native EXE or GPU required."""
from pathlib import Path
import unittest

ROOT = Path(__file__).resolve().parents[1]
MEDIA = (ROOT / "ui/workspace/media-pane.slint").read_text(encoding="utf-8")
INSPECTOR = (ROOT / "ui/inspector/clip-inspector.slint").read_text(encoding="utf-8")
KEYFRAMES = (ROOT / "ui/timeline/model.slint").read_text(encoding="utf-8")
SEAT = (ROOT / "ui/workspace/seat.slint").read_text(encoding="utf-8")
LIB = (ROOT / "src/lib.rs").read_text(encoding="utf-8")
BULK = (ROOT / "src/studio/bulk_presets.rs").read_text(encoding="utf-8")
APP = (ROOT / "ui/app.slint").read_text(encoding="utf-8")

PHYSICS = (
    "Spring Zoom", "Pendulum Swing", "Gravity Bounce",
    "Elastic Pop", "Inertia Glide", "Damped Shake",
)
TABS = (
    '"common.media"', '"common.text"',
    '"mediaPane.transitions"', '"Animations"',
    '"common.effects"', '"Adjustment"', '"Templates"',
)


class DesktopUiContractTests(unittest.TestCase):
    def test_exact_seven_editor_tabs_with_home_only_builder(self):
        start = MEDIA.index("                        LibraryTab {")
        end = MEDIA.index("// The end buttons", start)
        strip = MEDIA[start:end]
        gpu_strip = strip.split('// Legacy non-GPU editing features remain reachable.', 1)[0]
        indices = [gpu_strip.index(tab) for tab in TABS]
        self.assertEqual(indices, sorted(indices))
        self.assertEqual(gpu_strip.count('LibraryTab {'), len(TABS))
        self.assertNotIn('label: I18n.t("mediaPane.filters");', gpu_strip)
        self.assertNotIn('label: I18n.t("common.audio");', strip)
        self.assertNotIn('label: "C Builder";', strip)
        self.assertNotIn('CBuilderPane', MEDIA)
        home=(ROOT/'ui/workspace/c-builder-home.slint').read_text(encoding="utf-8")
        self.assertIn('CBuilderPane',home)
        self.assertIn('open-c-builder',APP)
        self.assertIn('label: "Sounds & Voices";', MEDIA)
        self.assertIn('root.tab == 0 && root.media-audio-view', MEDIA)
        self.assertIn("Sounds.mine", MEDIA)
        self.assertIn("Sounds.concat", MEDIA)
        self.assertIn("VoiceList {", MEDIA)

    def test_six_physics_presets_live_only_in_animations(self):
        self.assertIn("if root.tab == 10 && GpuCompatibility.enabled", MEDIA)
        for name in PHYSICS:
            self.assertIn('"' + name + '"', MEDIA)
            self.assertNotIn('label: "' + name + '";', INSPECTOR)
        self.assertIn("Keyframes.toggle-physics-favourite(index);", MEDIA)

    def test_type_scope_and_shared_inspector_controls(self):
        config = (ROOT / "ui/workspace/config-pane.slint").read_text()
        layout = (ROOT / "ui/workspace/media-layout.slint").read_text()
        self.assertIn("MediaTargetControls { }", config)
        for typ in ("images", "videos"):
            self.assertIn("checked: Keyframes.animation-" + typ + ";", layout)
            self.assertNotIn("checked: Keyframes.animation-" + typ + ";", MEDIA)
        # Automatic motion retains one shared target selector and native operation.
        self.assertIn("AnimationApplyBar { }", config)
        self.assertIn("keys.on_apply_unified_motion(", LIB)
        self.assertIn("NativeEditor::saved_preset_operation", BULK)
        self.assertIn("keys.on_apply_unified_motion(", LIB)
        self.assertIn("requested_picture(c,images,videos)", BULK)
        self.assertIn("if selected_only && selected.is_empty()", BULK)

    def test_left_layout_subtabs_and_consolidated_motion_presets(self):
        layout = (ROOT / "ui/workspace/media-layout.slint").read_text()
        self.assertIn('["Transform", "Mirror / Flip", "Canvas", "Canvas Presets"]', MEDIA)
        self.assertIn('options: ["Standard Transform", "Canvas Content Only"]', layout)
        self.assertIn('Adjustment.canvas-content-only = index == 1', layout)
        self.assertEqual(layout.count('root.page == 0 && Adjustment.canvas-content-only ? 3 : root.page'), 2)
        self.assertIn('Keyframes.apply-adjustment(root.effective-page,', layout)
        self.assertIn('if root.effective-page == 3:', layout)
        self.assertIn('label:"Content Zoom"', layout)
        self.assertNotIn('root.animation-page', MEDIA)
        for name in ("Push In", "Pan Right", "Fade In"):
            self.assertIn('"' + name + '"', MEDIA)
        for field in ("Scale", "Position X", "Position Y", "Rotation", "Opacity"):
            self.assertIn('label: "' + field + '"', layout)
        self.assertIn("Backdrop.apply-bulk(", layout)
        self.assertIn("keys.on_apply_adjustment(", LIB)
        self.assertIn("backdrop.on_apply_bulk(", LIB)

    def test_animation_and_caption_views_have_no_nested_scrollers(self):
        pages = MEDIA.split("pages := PaneScroll {", 1)[1]
        config = (ROOT / "ui/workspace/config-pane.slint").read_text()
        self.assertNotIn("if root.tab == 10 && GpuCompatibility.enabled: PaneScroll {", pages)
        self.assertIn("if root.tab == 10 && GpuCompatibility.enabled: VerticalLayout {", pages)
        self.assertIn("if root.tab == 1 && GpuCompatibility.enabled && root.text-category == 1: CaptionPresetPreviewPanel {", pages)
        self.assertIn("CanvasPresetLibrary {", pages)
        self.assertNotIn("MediaLayoutPanel {", pages)
        self.assertIn("MediaLayoutPanel {", config)
        self.assertIn("ANIMATION SETTINGS", config)
        self.assertIn("CanvasPresetPanel {", config)
        self.assertIn("AnimationApplyBar { }", config)
        self.assertIn("library-only: true;", pages)
        self.assertIn("inspector-only: true;", config)

    def test_explicit_transform_canvas_scopes_and_selection_fallback(self):
        layout = (ROOT / "ui/workspace/media-layout.slint").read_text()
        actions = (ROOT / "ui/workspace/animation-actions.slint").read_text()
        self.assertIn("root.apply(true);", layout)
        self.assertIn("root.apply(false);", layout)
        self.assertIn('options: ["Framing…", "Fit", "Fill"];', layout)
        self.assertIn('Keyframes.apply-unified-motion(', actions)
        self.assertIn('Keyframes.animation-images,Keyframes.animation-videos,Keyframes.animation-scope == 1', actions)
        self.assertIn('Keyframes.animation-scope == 1', actions)
        self.assertIn('Select eligible timeline media first.', BULK)

    def test_caption_gallery_preview_staged_separately_from_apply(self):
        gallery = (ROOT / "ui/workspace/caption-preset-preview.slint").read_text(encoding="utf-8")
        for item in ("CaptionPresetPreview.cards.length == 0", "min-card: 144px",
                     "CaptionPresetPreview.stage(card.id);",
                     "CaptionPresetPreview.apply(false);", "CaptionPresetPreview.apply(true);",
                     "Select the previewed card again or leave the shelf to dismiss its preview."):
            self.assertIn(item, gallery)
        preview = (ROOT / "ui/workspace/preview-pane.slint").read_text(encoding="utf-8")
        self.assertIn("CaptionPreviewBadge", preview)

    def test_canvas_preset_all_actions_are_not_selection_limited(self):
        actions = (ROOT / "ui/workspace/animation-actions.slint").read_text()
        presets = (ROOT / "ui/workspace/canvas-presets.slint").read_text()
        self.assertIn('label: Keyframes.animation-selected == -1 ? "Remove Animation" : "Apply Animation"', actions)
        self.assertIn('root.apply(0);', actions)
        self.assertIn('root.apply(2);', actions)
        self.assertIn('root.apply(3);', actions)
        self.assertIn('Keyframes.apply-unified-motion(Keyframes.animation-phase,Keyframes.animation-selected,mode,', actions)
        self.assertIn('Keyframes.animation-scope == 1', actions)
        self.assertIn('label: "Apply Canvas Preset"', presets)
        self.assertIn('CanvasPresets.apply(CanvasPresets.profile, Keyframes.animation-scope != 1, root.images, root.videos);', presets)
        self.assertIn('label: "Apply Favorites Randomly"', presets)

    def test_none_clear_selection_never_implicitly_edits_other_media(self):
        actions = (ROOT / "ui/workspace/animation-actions.slint").read_text()
        config = (ROOT / "ui/workspace/config-pane.slint").read_text()
        model = (ROOT / "ui/timeline/model.slint").read_text()
        project = (ROOT.parent / "concat-project/src/motion_preset.rs").read_text()
        properties = (ROOT.parent / "concat-project/src/commands/properties.rs").read_text()

        self.assertIn("picked => { root.picked(-1); }", MEDIA)
        self.assertIn("picked(index) => { root.pick-motion(index); }", MEDIA)
        pick = MEDIA.split("function pick-motion(index: int) {", 1)[1].split("property <int> animation-filter", 1)[0]
        for phase, slot in enumerate(("full", "in", "out")):
            self.assertIn(f"if Keyframes.animation-phase == {phase} {{ Keyframes.animation-{slot}-index = index; }}", pick)
        self.assertIn("Keyframes.inspect(index);", pick)
        self.assertNotIn("Keyframes.clear-generated-motion(", pick)
        self.assertNotIn("Keyframes.apply", pick)
        self.assertIn('Keyframes.animation-selected == -1', actions)
        self.assertIn('Keyframes.apply-unified-motion(', actions)
        self.assertIn('0 if index<0=>"unified_remove"', BULK)
        self.assertIn('(!selected_only||self.selection.contains(&c.id))', BULK)
        self.assertIn('callback apply-unified-motion(', model)
        self.assertIn('keys.on_apply_unified_motion(', LIB)
        native = (ROOT.parent / "concat-api/src/native_production.rs").read_text()
        self.assertIn('"unified_remove"', native)
        self.assertIn('!c.extra.contains_key("canvasOwner")', BULK)
        self.assertIn('!c.extra.contains_key("concatOverlayMember")', BULK)
        self.assertIn('pub fn clear_generated(', project)
        self.assertIn('Command::ClearGeneratedMotion', properties)

        self.assertIn('LibraryFocus.selected-id = "__none_transition__";', MEDIA)
        self.assertIn('LibraryFocus.selected-id = "__none_effect__";', MEDIA)
        # Issue 116: None can only clear via the two explicit actions.
        self.assertIn('label: "Clear Selected Transition(s)"', config)
        self.assertIn('label: "Clear All Eligible Transitions"', config)
        self.assertIn('Editor.transition-clear(true, Editor.transition-images, Editor.transition-videos)', config)
        self.assertIn('Editor.transition-clear(false, Editor.transition-images, Editor.transition-videos)', config)
        self.assertNotIn('label: "Remove Selected Transition"', config)
        self.assertIn('label: "Apply Transition"', config)
        self.assertIn('label: "Apply Randomly"', config)
        self.assertIn('label: "Apply Favorites Randomly"', config)
        self.assertIn('LibraryFocus.selected-id != "__none_transition__"', config)
        self.assertIn('LibraryFocus.selected-id == "__none_transition__"', config)
        self.assertIn('transition-scope', config)
        self.assertIn('inspect-only: true;', MEDIA)
        self.assertNotIn('root.apply-transition(id);', MEDIA)
        # None effects use explicit scoped bulk clear actions, not individual remove labels.
        self.assertIn('label: "Clear Selected Effects"', config)
        self.assertIn('label: "Clear All Effects"', config)
        self.assertIn('Editor.library-clear-effects(true, Keyframes.animation-images, Keyframes.animation-videos)', config)
        self.assertIn('Editor.library-clear-effects(false, Keyframes.animation-images, Keyframes.animation-videos)', config)
        self.assertIn('root.chain-remove(false, index);', config)
        self.assertIn('LibraryFocus.selected-id != "__none_effect__"', config)
        # No None selection may be forwarded through the normal Apply IDs.
        self.assertNotIn('root.apply-transition("__none_transition__")', MEDIA)
        self.assertNotIn('root.apply-effect("__none_effect__")', MEDIA)

    def test_animation_favorites_use_responsive_grid_columns(self):
        favorites = MEDIA.split("component AnimationFavoriteCards inherits Rectangle {", 1)[1].split("export component MediaPane", 1)[0]
        for line in (
            "property <length> min-card: 140px;",
            "property <int> cols: Math.max(1, Math.floor((root.width + root.gap) / (root.min-card + root.gap)));",
            "property <length> card-w: (root.width - (root.cols - 1) * root.gap) / root.cols;",
        ):
            self.assertIn(line, favorites)
        self.assertIn("Math.ceil(root.visible-count / root.cols)", favorites)
        self.assertEqual(favorites.count("Math.mod(self.compact-index, root.cols)"), 2)
        self.assertEqual(favorites.count("Math.floor(self.compact-index / root.cols)"), 2)
        self.assertEqual(favorites.count("visible: root.eligible(entry.index);"), 2)
        self.assertIn("!root.favorites-only || Keyframes.physics-favourites[index]", favorites)
        for phase in ("in", "out", "combo"):
            self.assertIn("Keyframes.animation-" + phase + "-compatible[index]", favorites)

    def test_transition_apply_footer_is_compact_and_non_growing(self):
        config = (ROOT / "ui/workspace/config-pane.slint").read_text()
        actions = config.split("component TransitionRandomActions inherits VerticalLayout {", 1)[1]
        actions = actions.split("component TransitionTimingControls", 1)[0]
        self.assertIn("vertical-stretch: 0;", actions)
        self.assertIn('if !root.preset-footer: Text { text: "Random transitions"', actions)
        labels = ['label: "Apply Transition"', 'label: "Apply Randomly"', 'label: "Apply Favorites Randomly"']
        self.assertEqual([actions.index(label) for label in labels],
                         sorted(actions.index(label) for label in labels))
        self.assertIn('LibraryFocus.selected-id != "__none_transition__": TransitionRandomActions {\n                preset-footer: true;', config)
        self.assertIn('Editor.library-apply-transition-scoped(LibraryFocus.selected-id, Editor.transition-images, Editor.transition-videos, Editor.transition-scope == 1);', actions)
        for mode in (0, 1):
            self.assertIn(f'Editor.library-apply-random-transitions({mode}, Editor.transition-images, Editor.transition-videos, Editor.transition-scope == 1);', actions)
        self.assertIn('PaneScroll {\n                vertical-stretch: 1;', config)

    def test_generate_captions_reuses_existing_sheet(self):
        self.assertIn('label: "Generate Captions";', MEDIA)
        self.assertIn("root.generate-captions();", MEDIA)
        self.assertIn("generate-captions => { Editor.captions(); }", SEAT)
        self.assertIn("CaptionsDialog {", APP)
        self.assertIn("captions-import-srt", APP)
        self.assertIn("captions-export-srt", APP)



    def test_animation_phases_have_distinct_catalogues_and_categories(self):
        unified = (ROOT.parent / "concat-project/src/unified_motion.rs").read_text(encoding="utf-8")
        for label in (
            "Fade & Reveal", "Zoom & Pop", "Slide & Fly-in",
            "Spring & Bounce", "Orbit & Glide",
            "Fade & Dissolve", "Zoom & Pull-away", "Slide & Fly-out",
            "Spin & Tumble", "Drop & Recoil",
            "Breathing & Floating", "Pendulum & Swing",
            "Boomerang & Return", "Orbit & Spiral", "Multi-point Paths",
        ):
            self.assertIn(label, MEDIA)
        self.assertIn("root.category-for(index) == root.category", MEDIA)
        self.assertIn('return "Slide Out Right";', MEDIA)
        self.assertIn('return "Slide Out Left";', MEDIA)
        self.assertIn("Phase::In=>matches!", unified)
        self.assertIn("Phase::Out=>matches!", unified)
        self.assertIn("Phase::Combo=>matches!", unified)
        self.assertIn("phase_libraries_are_curated_and_not_the_same_collection", unified)


    def test_one_shared_animation_speed_control_drives_all_motion_families(self):
        config = (ROOT / "ui/workspace/config-pane.slint").read_text(encoding="utf-8")
        actions = (ROOT / "ui/workspace/animation-actions.slint").read_text(encoding="utf-8")
        unified = (ROOT.parent / "concat-project/src/unified_motion.rs").read_text(encoding="utf-8")
        native = (ROOT.parent / "concat-api/src/native_production.rs").read_text(encoding="utf-8")
        self.assertEqual(config.count('label: "Speed";'), 1)
        self.assertIn("value <=> Keyframes.animation-speed;", config)
        self.assertIn("Keyframes.animation-speed);", actions)
        self.assertIn("animation-speed: 1.0;", KEYFRAMES)
        self.assertIn("speed:f32", LIB)
        self.assertIn('"speed":speed', BULK)
        self.assertIn("command_with_geometry_speed", native)
        self.assertIn("slots.speed", unified)
        self.assertIn("nominal_seconds(slot.preset_index)", unified)
        self.assertIn("schedule_segments(duration,slots)", unified)
        self.assertIn("COMBO_CYCLE_SECONDS/slots.speed", unified)
        self.assertIn("at<segment.3", unified)
        self.assertIn("scale_log", unified)
        self.assertIn("short_clip_truncates_both_edges_at_its_boundary", unified)
        self.assertIn("combo_repeats_only_at_its_real_cycle_duration", unified)

if __name__ == "__main__":
    unittest.main(verbosity=2)
