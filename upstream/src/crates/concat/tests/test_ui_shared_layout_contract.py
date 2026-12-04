#!/usr/bin/env python3
"""Regression contracts for #93 shared editor library and inspector routing.

Source-level checks only: native Slint/Rust and Windows visual tests are separate.
"""
from pathlib import Path
import unittest

ROOT = Path(__file__).resolve().parents[1]
UI = ROOT / "ui/workspace"
SRC = ROOT / "src"


def source(path):
    return path.read_text(encoding="utf-8")


class SharedLayoutContractTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.media = source(UI / "media-pane.slint")
        cls.inspector = source(UI / "config-pane.slint")
        cls.canvas = source(UI / "canvas-presets.slint")
        cls.particle = source(UI / "particle-effects.slint")
        cls.caption = source(UI / "caption-preset-preview.slint")
        cls.caption_rs = source(SRC / "studio/caption_preview.rs")

    def test_all_library_inspector_routes_have_explicit_context(self):
        for page in range(1, 10):
            self.assertIn("LibraryFocus.page == " + str(page), self.inspector)
        self.assertIn("LibraryFocus.page = -1;", self.inspector)
        self.assertIn("changed project-folder =>", self.inspector)
        self.assertIn("changed selected =>", self.inspector)
        self.assertIn("root.show-library();", self.media)

    def test_cards_inspect_without_changing_apply_semantics(self):
        self.assertIn("callback inspected();", self.media)
        self.assertIn("callback favourited(on: bool);", self.media)
        self.assertIn("root.inspected();", self.media)
        self.assertIn("Library.favourite(entry.id, on);", self.media)
        self.assertIn("auditions: false;", self.media)
        self.assertIn("root.apply-effect(id);", self.media)
        # The sidebar also has a tab-3 layout. Inspect the catalogue body,
        # identified by its transition search, rather than the first tab match.
        transition = self.media.split('placeholder: I18n.t1("common.searchKind", I18n.t("mediaPane.transition"));', 1)[1].split("if root.tab == 4:", 1)[0]
        self.assertIn("entries: root.catalogue-transitions;", transition)
        self.assertIn("inspect-only: true;", transition)
        self.assertNotIn("root.apply-transition(id)", transition)
        self.assertIn("Editor.library-apply-transition-scoped(LibraryFocus.selected-id", self.inspector)
        self.assertIn("payload-kind: \"filter\";", self.media)
        self.assertIn("auditioned(id) => { root.audition-filter(id); }", self.media)

    def test_scrollable_settings_with_fixed_right_apply_footers(self):
        for marker in ("CanvasPresetApplyBar", "ParticleApplyBar",
                       "CaptionPresetApplyBar"):
            self.assertIn(marker, self.inspector)
        self.assertIn("vertical-stretch: 1;", self.inspector)
        self.assertIn("if LibraryFocus.page == 8 && CanvasPresets.selected != 0: CanvasPresetApplyBar", self.inspector)
        self.assertIn("if LibraryFocus.page == 9: ParticleApplyBar", self.inspector)
        self.assertIn("if LibraryFocus.page == 6 && GpuCompatibility.enabled && CaptionPresetPreview.chosen != \"\": CaptionPresetApplyBar", self.inspector)
        self.assertIn('label: "Apply Canvas Preset"', self.canvas)
        for label in ("Apply Selected", "Apply All"):
            self.assertIn('label: "' + label + '"', self.particle)
        for label in ("Random All", "Random Selected", "Favorites Randomly"):
            self.assertNotIn('label: "' + label + '"', self.particle)
        self.assertIn("if root.tab == 6: VerticalLayout {", self.media)
        self.assertNotIn("if root.tab == 6: PaneScroll {", self.media)

    def test_effect_defaults_fixed_and_particle_parameters_are_browser_only(self):
        settings, footer = self.particle.split("export component EffectDefaultBar", 1)
        self.assertNotIn("ParticleBulk.save-default(", settings)
        self.assertNotIn("ParticleBulk.reset-default(", settings)
        self.assertIn('label: "Save Default"', footer)
        self.assertIn('label: "Reset Default"', footer)
        self.assertIn("ParticleBulk.save-default(ParticleBulk.draft-id);", footer)
        self.assertIn("ParticleBulk.reset-default(ParticleBulk.draft-id);", footer)
        self.assertIn("ParticleBulk.draft-id == LibraryFocus.selected-id: EffectDefaultBar", self.inspector)
        self.assertLess(self.inspector.index("EffectDefaultBar { }"), self.inspector.index("if LibraryFocus.page == 9: ParticleApplyBar"))
        studio = source(SRC / "studio.rs")
        browser = studio.split("fn effect_draft_rows(", 1)[1].split("pub fn effect_select(", 1)[0]
        self.assertIn("params.retain(|p| particle_browser_param_visible", browser)
        self.assertIn("key: PARTICLE_BROWSER_RGB.into()", browser)
        self.assertIn('channel("red"), channel("green"), channel("blue")', browser)
        colour = studio.split("pub fn effect_set_colour(", 1)[1].split("pub fn effect_save_default(", 1)[0]
        self.assertIn("PARTICLE_BROWSER_RGB_KEYS.into_iter().zip(channels)", colour)
        self.assertIn("draft.extend(values.into_iter()", colour)
        self.assertIn("self.request_preview();", colour)

    def test_effect_browser_single_field_preserves_manifest_values(self):
        settings = self.particle.split("export component EffectSettings", 1)[1].split("export component EffectDefaultBar", 1)[0]
        for token in ('single-value: true;', 'ParticleBulk.index-of(ParticleBulk.draft-id) >= 0',
                      'p.key == "size" || p.key == "opacity" || p.key == "glow"',
                      'unit-scale: parent.particle-percent ? 100 : 1;',
                      'root.particle && p.key == "direction" ? "°" : p.unit',
                      'minimum-precision: root.particle && p.key == "speed" ? 3 : 0;',
                      'value: p.value;', 'minimum: p.min;', 'maximum: p.max;',
                      'step: p.step;', 'default-value: p.default-value;',
                      'ParticleBulk.change-param(ParticleBulk.draft-id, p.key, value)'):
            self.assertIn(token, settings)
        controls = source(ROOT / "ui/inspector/controls.slint")
        self.assertIn('if root.unit == "" && !root.single-value: Text', controls)
        self.assertIn('minimum-precision: 0;', controls)
        self.assertIn('t.to-float() / root.unit-scale', controls)

    def test_canvas_preset_numeric_fields_use_one_native_scaled_value(self):
        rows = [line for line in self.canvas.splitlines() if "fmt: ParamFormat." in line]
        self.assertEqual(len(rows), 20)
        for row in rows:
            if "ParamFormat.fraction" in row or "ParamFormat.outline" in row:
                self.assertIn('unit: "%"; unit-scale: 100;', row)
            elif "ParamFormat.percent" in row:
                self.assertIn('unit: "%";', row)
                self.assertNotIn("unit-scale: 100", row)
                self.assertIn("minimum: 40; maximum: 130; step: 1; default-value: 120;", row)
            elif "ParamFormat.degrees" in row:
                self.assertIn('unit: "°";', row)
                self.assertIn("minimum: -12; maximum: 12; step: 1;", row)
            else:
                self.fail("Unmapped Canvas numeric format: " + row)

    def test_caption_favourites_do_not_stage_or_apply(self):
        self.assertIn("callback toggle-favourite(id: string);", self.caption)
        self.assertIn("callback filter-favourites(on: bool);", self.caption)
        self.assertIn("CaptionPresetPreview.toggle-favourite(card.id);", self.caption)
        self.assertIn("CaptionPresetPreview.filter-favourites(", self.caption)
        self.assertIn("CaptionPresetPreview.stage(card.id);", self.caption)
        self.assertIn("ui.on_toggle_favourite(|id|", self.caption_rs)
        self.assertIn("studio.library_favourite(id.as_str(), !starred);", self.caption_rs)
        self.assertIn("ui.on_filter_favourites(|only|", self.caption_rs)
        self.assertIn("ui.set_favourites(", self.caption_rs)
        self.assertIn("ui.set_cards(", self.caption_rs)
        self.assertIn("caption_preview.card_model", self.caption_rs)
        self.assertIn("self.prefs.favourites", self.caption_rs)

    def test_favourites_and_no_results_for_all_real_catalogues(self):
        for key in ("No starred transitions", "No starred video effects",
                    "No starred audio effects", "No starred filters",
                    "No favorite LUTs yet."):
            self.assertIn(key, self.media)
        self.assertIn("No starred Canvas presets", self.canvas)
        self.assertIn("No starred particle presets", self.particle)
        self.assertIn("No starred caption presets", self.caption)
        self.assertNotIn('label: I18n.t("mediaPane.templates");', self.media)

    def test_phone_lut_shelf_uses_the_shared_builtin_operation(self):
        phone = source(ROOT / "ui/phone/editor.slint")
        self.assertNotIn("library-import-lut", phone)
        self.assertNotIn("library-apply-lut(", phone)
        self.assertIn("entries: Editor.catalogue-luts;", phone)
        self.assertIn("Editor.library-apply-cinematic-lut(id, 0, Editor.lut-intensity, true, true, true);", phone)

    def test_canvas_presets_retain_legacy_ids_and_distinct_single_media_families(self):
        library = self.canvas.split("export component CanvasPresetLibrary", 1)[1]
        names = library.split("property <[string]> names: [", 1)[1].split("];", 1)[0]
        self.assertEqual(names, '"Sports Frame", "Adaptive Blur (Blurred Fill)", "Gallery Mat", "Floating Card", "Photo Print", "Diagonal Cut", "Browser Window", "Taped Memory"')
        for retired in ("Cinema Frame", "Editorial Panel", "Orange Frame",
                        "Broadcast Edge", "Focus Island", "Projector Slide",
                        "Mirror Stage", "Image Echo", "Edge Bleed"):
            self.assertNotIn(retired, names)
        model = source(ROOT.parent / "concat-project/src/canvas_preset.rs")
        self.assertIn("pub const ACTIVE_PRESETS: [u32; 8] = [1, 3, 4, 5, 6, 13, 15, 16];", model)
        self.assertIn("const DECODABLE_PRESETS: [u32; 20] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 12, 13, 14, 15, 16, 18, 11, 19, 20, 10, 17];", model)
        self.assertIn("7 => { // Cinema Frame", model)
        self.assertIn("8 => { // Editorial Panel", model)
        self.assertIn('property <[int]> ids: [1, 3, 4, 5, 6, 13, 15, 16];', library)
        self.assertIn('CanvasPresets.toggle-favourite(root.ids[index]);', library)
        self.assertIn('root.ids[index] == 13 ? "Angled graphic edges"', library)
        self.assertIn('root.ids[index] == 15 ? "Digital window frame"', library)
        for retired in ("Broken Grid", "Arch Window", "Orbital Frame"):
            self.assertNotIn(retired, names)
        studio = source(SRC / "studio.rs")
        self.assertIn("ACTIVE_PRESETS.into_iter().filter(|preset|self.prefs.canvas_preset_favourites", studio)
        self.assertIn("ACTIVE_PRESETS.contains(&config.preset)", studio)
        self.assertIn('CanvasPresets.edit-number("borderWidth", v);', self.canvas)
        self.assertIn('CanvasPresets.edit-colour("borderColor", c);', self.canvas)
        self.assertIn('CanvasPresets.edit-number("rotation", v);', self.canvas)
        self.assertIn('minimum: 0; maximum: 0.1;', self.canvas)
        self.assertIn('CanvasPresets.save-default(CanvasPresets.profile);', self.canvas)
        self.assertIn('CanvasPresets.reset-default();', self.canvas)
        self.assertIn('if root.advanced-open: VerticalLayout', self.canvas)
        for excluded in ("Split Screen", "Picture-in-Picture",
                         "Three-Panel Story", "Collage Grid"):
            self.assertNotIn(excluded, self.canvas)
        self.assertIn('["Transform", "Mirror / Flip", "Canvas", "Canvas Presets"]', self.media)
        self.assertIn('root.adjustment-page == 3: CanvasPresetLibrary', self.media)
        self.assertIn('if LibraryFocus.page == 8 && CanvasPresets.selected != 0: CanvasPresetApplyBar', self.inspector)

    def test_canvas_none_inspects_and_clear_has_its_own_footer(self):
        none = self.canvas.split('label: CanvasPresets.selected == 0', 1)[1].split('if root.favourites-only', 1)[0]
        self.assertIn('CanvasPresets.selected = 0;', none)
        self.assertNotIn('CanvasPresets.clear(', none)
        self.assertNotIn('CanvasPresets.apply(', none)
        self.assertIn('if LibraryFocus.page == 8 && CanvasPresets.selected == 0: CanvasPresetClearBar', self.inspector)
        self.assertIn('if LibraryFocus.page == 8 && CanvasPresets.selected != 0: CanvasPresetApplyBar', self.inspector)
        self.assertIn('CanvasPresets.clear(Keyframes.animation-scope == 1, root.images, root.videos);', self.canvas)

    def test_particle_apply_paths_share_exclusive_family_rule(self):
        model = source(ROOT.parent / "concat-project/src/model.rs")
        bulk = source(ROOT / "src/studio/particle_bulk.rs")
        studio = source(ROOT / "src/studio.rs")
        self.assertIn('entry.id.starts_with("concat.particles-")', model)
        self.assertIn('chain.retain(|old|!old.id.starts_with("concat.particles-"))', model)
        self.assertIn("model::upsert_effect(&mut effects, entry)", bulk)
        self.assertIn("model::upsert_effect(&mut effects,entry)", studio)
        self.assertIn("model::upsert_effect(&mut flat.effects, draft)", studio)

    def test_content_crop_uses_transform_percentage_units_and_shared_values(self):
        layout = source(UI / "media-layout.slint")
        for transform, crop, shared in (
            ("Scale", "Content Zoom", "scale"),
            ("Position X", "Content X", "position-x"),
            ("Position Y", "Content Y", "position-y"),
        ):
            for label in (transform, crop):
                row = next(line for line in layout.splitlines()
                           if f'label:"{label.replace(" ", "")}"' in line.replace(" ", ""))
                compact = row.replace(" ", "")
                self.assertIn(f"value<=>Adjustment.{shared};", compact)
                self.assertIn('unit:"%";', compact)
                self.assertIn("unit-scale:100;", compact)
        self.assertNotIn("property <float> content-zoom", layout)
        self.assertIn("property <float> scale: 1.2;", layout)
        self.assertIn("property <float> position-y: 0.09;", layout)
        self.assertIn("property <float> position-x: 0;", layout)
        for label, default in (("Content Zoom", "1.2"), ("Content X", "0"), ("Content Y", "0.09")):
            row = next(line for line in layout.splitlines() if f'label:"{label}"' in line)
            self.assertIn(f"default-value:{default};", row)
        self.assertIn("scale = selected.scale; position-x = selected.offset-x; position-y = selected.offset-y;", layout)
        self.assertIn("Keyframes.animation-scope == 1,1,0,0,Adjustment.rotation", layout)
        self.assertEqual(layout.count('root.page == 0 && Adjustment.canvas-content-only ? 3 : root.page'), 2)
        self.assertIn('Keyframes.apply-adjustment(root.effective-page,', layout)


    def test_stable_canvas_and_particle_target_scopes(self):
        self.assertIn("CanvasPresets.apply(CanvasPresets.profile, Keyframes.animation-scope != 1, root.images, root.videos);", self.canvas)
        self.assertIn("CanvasPresets.random-favourites(root.images,root.videos,Keyframes.animation-scope == 1);", self.canvas)
        for selected in ("true", "false"):
            call = "ParticleBulk.apply(root.preset, {}, root.images, root.videos);".format(selected)
            self.assertIn(call, self.particle)
        bulk = source(SRC / "studio/particle_bulk.rs")
        self.assertNotIn("mode: i32", bulk)
        self.assertNotIn("self.prefs.favourites", bulk)
        self.assertIn("IDS.get(preset as usize)", bulk)
        self.assertIn("self.effect_application(&id)", bulk)
        self.assertIn("ParticleBulk.apply(ParticleBulk.index-of(entry.id), true,", self.media)


if __name__ == "__main__":
    unittest.main(verbosity=2)
