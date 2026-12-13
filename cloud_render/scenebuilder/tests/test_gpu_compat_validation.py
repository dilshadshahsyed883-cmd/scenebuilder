"""GPU/desktop compatibility: reject unsupported edits before any media upload."""
import http.client
import importlib.util
import json
import tempfile
import tomllib
import threading
import unittest
from http.server import ThreadingHTTPServer
from pathlib import Path

from cloud_render.scenebuilder.gpu.worker import Handler, RenderWorker
from cloud_render.scenebuilder.hybrid.captions import CaptionRenderer, _glyph_texture, _tile_region
from cloud_render.scenebuilder.hybrid.contract import FrameRate
from cloud_render.scenebuilder.hybrid.project import NativeColorEffect, load_project, validate_gpu_manifest
from cloud_render.scenebuilder.hybrid.filters import CINEMATIC_EFFECT_PARAMS
from cloud_render.scenebuilder.hybrid.transitions import NATIVE_PRESET_IDS
from cloud_render.scenebuilder.hybrid.presentation_transitions import PRESENTATION_IDS


def minimal_project():
    return {
        "version": 1,
        "activeTimelineId": "timeline",
        "media": [{"id": "photo", "kind": "image", "path": "photo.jpg"}],
        "timelines": [{
            "id": "timeline",
            "video": {"width": 1920, "height": 1080, "rateNum": 30, "rateDen": 1},
            "tracks": [{"id": "video", "visible": True}],
            "clips": [{"id": "photo1", "kind": "image", "trackId": "video",
                       "mediaId": "photo", "start": 0.0, "duration": 1.0}],
        }],
    }


def native_caption(document, **style):
    timeline = document["timelines"][0]
    timeline["tracks"].append({"id": "caption", "visible": True, "muted": False})
    caption = {
        "id": "caption1", "kind": "text", "trackId": "caption", "mediaId": "",
        "name": "Hello", "start": 2 / 30, "duration": 4 / 30,
        "sourceStart": 0, "speed": 1, "volume": 1, "opacity": 1,
        "fadeIn": 0, "fadeOut": 0, "offsetX": -.1, "offsetY": .35,
        "rotation": 0, "scale": 1, "preservePitch": True, "filters": [], "videoEffects": [],
        # Every field written by concat_project::model::TextStyle's serializer.
        "text": {
            "content": "Hello world", "fontFamily": "Hanken Grotesk", "fontSize": .04,
            "fontWeight": 600, "italic": False, "color": "#ffffff", "align": "center",
            "opacity": 1, "strokeWidth": 0, "strokeColor": "#000000", "shadow": True,
            "background": "", "backgroundRadius": .0135, "backgroundPaddingX": .0315,
            "backgroundPaddingY": .018, "lineHeight": 1.2, "tracking": 0,
            "maxWidth": 0, "maxHeight": 0, **style,
        },
    }
    timeline["clips"].append(caption)
    return caption


def load_fixture(document):
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        (root / "concat.json").write_text(json.dumps(document))
        (root / "photo.jpg").write_bytes(b"dummy jpeg")
        return load_project(root, lambda _: None)


class GpuManifestValidationTests(unittest.TestCase):
    def test_accepts_supported_basic_edit_and_filter(self):
        document = minimal_project()
        document["timelines"][0]["clips"][0]["videoEffects"] = [
            {"id": "concat.box-blur", "params": {"radius": 4}}]
        self.assertEqual(validate_gpu_manifest(document)["id"], "timeline")
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "concat.json").write_text(json.dumps(document))
            (root / "photo.jpg").write_bytes(b"dummy jpeg")
            warnings = []
            result = load_project(root, warnings.append)
            self.assertEqual(result.frames, 30)
            self.assertEqual(warnings, [])

    def test_rejects_unsupported_effect_in_preflight_and_renderer(self):
        document = minimal_project()
        document["timelines"][0]["clips"][0]["videoEffects"] = [
            {"id": "concat.chroma-key", "params": {}}]
        with self.assertRaisesRegex(ValueError, r"concat.chroma-key.*photo1"):
            validate_gpu_manifest(document)
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "concat.json").write_text(json.dumps(document))
            (root / "photo.jpg").write_bytes(b"dummy jpeg")
            with self.assertRaisesRegex(ValueError, "chroma-key"):
                load_project(root, lambda _: None)

    def test_rejects_unsupported_keyframes_and_effects(self):
        for field, value in (("cutout", {"kind": "unknown"}),
                             ("speedCurve", [1, 2]),
                             ("keys", [{"property": "volume", "at": 0, "value": 2}]),
                             ("transitionIn", {"id": "unknown"})):
            with self.subTest(field=field):
                document = minimal_project()
                document["timelines"][0]["clips"][0][field] = value
                with self.assertRaisesRegex(ValueError, "Unsupported"):
                    validate_gpu_manifest(document)


    def test_supported_legacy_worker_transitions_still_render(self):
        for transition_id in ("cross-fade", "fade-black", "push", "zoom", "wipe-left", "wipe-right"):
            with self.subTest(transition=transition_id):
                document = minimal_project()
                document["timelines"][0]["clips"].append({
                    "id": "photo2", "kind": "image", "trackId": "video",
                    "mediaId": "photo", "start": 1.0, "duration": 1.0,
                    "transitionIn": {"id": transition_id, "duration": 0.4},
                })
                validate_gpu_manifest(document)
                with tempfile.TemporaryDirectory() as directory:
                    root = Path(directory)
                    (root / "concat.json").write_text(json.dumps(document))
                    (root / "photo.jpg").write_bytes(b"dummy jpeg")
                    project = load_project(root, lambda _: None)
                    self.assertEqual(project.frames, 60)
                    self.assertTrue(any(clip.transition for lane in project.lanes
                                        for clip in lane))

    def test_remotion_inspired_transition_packages_are_admitted_by_cuda_preflight(self):
        packages = Path(__file__).parents[3] / "upstream/src/crates/concat-effects/packages"
        profile = json.loads((Path(__file__).parents[1] / "hybrid/gpu_ui_capabilities.json").read_text())
        params_by_id = {
            "concat.cube": {},
            "concat.iris": {"softness": 15},
            "concat.film-burn": {"heat": 70},
            "concat.light-leak-transition": {"warmth": 70},
            "concat.zoom-blur-transition": {"strength": 70},
        }
        self.assertEqual(set(params_by_id), set(NATIVE_PRESET_IDS))
        for ident, params in params_by_id.items():
            with self.subTest(transition=ident):
                self.assertIn(ident, profile["transitions"])
                manifest_path = packages / ident / "effect.toml"
                manifest = tomllib.loads(manifest_path.read_text())
                self.assertEqual(manifest["effect"]["kind"], "transition")
                document = minimal_project()
                document["timelines"][0]["clips"].append({
                    "id": "photo2", "kind": "image", "trackId": "video",
                    "mediaId": "photo", "start": 1.0, "duration": 1.0,
                    "transitionIn": {"id": ident, "duration": 0.5, "params": params},
                })
                validate_gpu_manifest(document)
                with tempfile.TemporaryDirectory() as directory:
                    root = Path(directory)
                    (root / "concat.json").write_text(json.dumps(document))
                    (root / "photo.jpg").write_bytes(b"dummy jpeg")
                    project = load_project(root, lambda _: None)
                    self.assertEqual(project.frames, 60)

    def test_transition_timing_is_validated_by_gpu_preflight(self):
        document = minimal_project()
        document["timelines"][0]["clips"].append({
            "id": "photo2", "kind": "image", "trackId": "video",
            "mediaId": "photo", "start": 1.0, "duration": 1.0,
            "transitionIn": {"id": "concat.cube", "duration": 0.5, "params": {},
                             "timing": "easeInOut"},
        })
        validate_gpu_manifest(document)
        document["timelines"][0]["clips"][1]["transitionIn"]["timing"] = {"not": "a string"}
        with self.assertRaises(ValueError):
            validate_gpu_manifest(document)

    def test_remotion_cinematic_effect_packages_are_admitted_by_cuda_preflight(self):
        packages = Path(__file__).parents[3] / "upstream/src/crates/concat-effects/packages"
        profile = json.loads((Path(__file__).parents[1] / "hybrid/gpu_ui_capabilities.json").read_text())
        for ident, (parameter, low, high, default) in CINEMATIC_EFFECT_PARAMS.items():
            with self.subTest(effect=ident):
                self.assertIn(ident, profile["video_effects"])
                manifest = tomllib.loads((packages / ident / "effect.toml").read_text())
                self.assertEqual(manifest["effect"]["id"], ident)
                self.assertEqual(manifest["effect"]["kind"], "effect")
                metadata = next(item for item in manifest["param"] if item["key"] == parameter)
                self.assertEqual((metadata["min"], metadata["max"], metadata["default"]),
                                 (low, high, default))
                document = minimal_project()
                document["timelines"][0]["clips"][0]["videoEffects"] = [
                    {"id": ident, "params": {parameter: default}}]
                validate_gpu_manifest(document)
                project = load_fixture(document)
                self.assertEqual(project.lanes[0][0].filters[0].id, ident)
                self.assertEqual(project.lanes[0][0].filters[0].value, default)

    def test_new_procedural_overlays_are_admitted_by_cuda_preflight(self):
        packages = Path(__file__).parents[3] / "upstream/src/crates/concat-effects/packages"
        profile = json.loads((Path(__file__).parents[1] / "hybrid/gpu_ui_capabilities.json").read_text())
        for ident in (
            "concat.particles-film-scratches", "concat.particles-lens-flare",
            "concat.particles-smoke", "concat.particles-film-dirt",
        ):
            with self.subTest(overlay=ident):
                self.assertIn(ident, profile["video_effects"])
                manifest = tomllib.loads((packages / ident / "effect.toml").read_text())
                self.assertEqual(manifest["effect"]["id"], ident)
                self.assertEqual(manifest["effect"]["kind"], "effect")
                document = minimal_project()
                document["timelines"][0]["clips"][0]["videoEffects"] = [{"id": ident}]
                validate_gpu_manifest(document)
                project = load_fixture(document)
                self.assertEqual(project.lanes[0][0].filters[0].id, ident)

    def test_native_in_out_and_sfx_use_existing_worker_contract(self):
        document = minimal_project()
        timeline = document["timelines"][0]
        photo = timeline["clips"][0]
        photo["duration"] = 4.0
        keys = [
            {"property": "opacity", "at": 0.0, "value": 0.0},
            {"property": "opacity", "at": 0.2, "value": 1.0},
            {"property": "opacity", "at": 0.8, "value": 1.0},
            {"property": "opacity", "at": 119/120, "value": 0.0},
        ]
        photo["keys"] = keys
        photo["generatedMotionV1"] = {
            "version": 1, "preset": "motion.in-out", "keys": keys,
            "recipe": {"version": 1, "slotSettings": {
                "in": {"presetIndex": 8, "durationSeconds": 0.8},
                "out": {"presetIndex": 41, "durationSeconds": 0.8}}},
            "style": None,
        }
        timeline["tracks"].append({"id": "sound", "visible": True, "muted": False})
        document["media"].append({"id": "whoosh", "kind": "audio",
                                  "path": "sfx.whoosh.wav", "duration": .52, "hasAudio": True})
        timeline["clips"].append({
            "id": "whoosh1", "kind": "audio", "trackId": "sound", "mediaId": "whoosh",
            "start": 1.237, "duration": .52, "sourceStart": 0, "speed": 1,
            "volume": .26, "preservePitch": True,
        })
        validate_gpu_manifest(document)
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "concat.json").write_text(json.dumps(document))
            (root / "photo.jpg").write_bytes(b"dummy jpeg")
            import wave
            with wave.open(str(root / "sfx.whoosh.wav"), "wb") as output:
                output.setparams((1, 2, 48000, 0, "NONE", "not compressed"))
                output.writeframes(b"\0\0" * 24960)
            project = load_project(root, lambda _: None)
            picture = project.lanes[0][0]
            self.assertAlmostEqual(picture.transform(0).opacity, 0)
            self.assertAlmostEqual(picture.transform(60).opacity, 1)
            self.assertAlmostEqual(picture.transform(119).opacity, 0)
            sound, = project.sounds
            # Existing GPU contract rounds audio placement to timeline frames.
            self.assertEqual(sound.start, round(1.237 * 30))
            self.assertAlmostEqual(sound.volume, .26)
            self.assertEqual(project.frames, 120)

    def test_audio_pitch_change_is_rejected_before_upload(self):
        document = minimal_project()
        document["media"].append({"id": "voice", "kind": "audio", "path": "voice.mp3"})
        document["timelines"][0]["clips"].append({
            "id": "voice1", "kind": "audio", "trackId": "video",
            "mediaId": "voice", "start": 0.0, "duration": 1.0,
            "preservePitch": False,
        })
        with self.assertRaisesRegex(ValueError, "preserved audio pitch"):
            validate_gpu_manifest(document)

    def test_native_trimmed_jpeg_keeps_timeline_span(self):
        document = minimal_project()
        document["timelines"][0]["clips"][0].update(start=.5, duration=1.5, sourceStart=.75)
        validate_gpu_manifest(document)
        project = load_fixture(document)
        picture = project.lanes[0][0]
        self.assertEqual((picture.span.start, picture.span.end, project.frames), (15, 60, 60))
        self.assertEqual(picture.source_start, .75)
        document["timelines"][0]["clips"][0]["sourceStart"] = -.75
        with self.assertRaisesRegex(ValueError, "source start"):
            validate_gpu_manifest(document)

    def test_native_crop_and_blend_are_preserved_in_picture_plan(self):
        document = minimal_project()
        clip = document["timelines"][0]["clips"][0]
        clip["crop"] = {"left": .2, "top": .1, "right": .3, "bottom": .15}
        for mode in ("normal", "multiply", "screen", "add", "lighten", "darken"):
            with self.subTest(mode=mode):
                clip["blend"] = mode
                validate_gpu_manifest(document)
                picture = load_fixture(document).lanes[0][0]
                self.assertEqual(picture.crop, (.2, .1, .3, .15))
                self.assertEqual(picture.blend, mode)
                self.assertEqual(picture.span.end, 30)
        clip["blend"] = "unknown"
        with self.assertRaisesRegex(ValueError, "blend"):
            validate_gpu_manifest(document)
        clip["blend"] = "normal"
        clip["crop"]["right"] = .8
        with self.assertRaisesRegex(ValueError, "crop"):
            validate_gpu_manifest(document)

    def test_native_picture_stretch_preserves_axes_and_timeline_span(self):
        for kind, filename in (("image", "photo.jpg"), ("video", "photo.mp4")):
            with self.subTest(kind=kind):
                document = minimal_project()
                document["media"][0].update(kind=kind, path=filename)
                clip = document["timelines"][0]["clips"][0]
                clip.update(kind=kind, stretchX=1.5, stretchY=.6, rotation=30, scale=1.2)
                validate_gpu_manifest(document)
                with tempfile.TemporaryDirectory() as directory:
                    root = Path(directory)
                    (root / "concat.json").write_text(json.dumps(document))
                    (root / filename).write_bytes(b"fixture")
                    project = load_project(root, lambda _: None)
                    t = project.lanes[0][0].transform(0)
                    self.assertEqual((t.stretch_x, t.stretch_y, t.scale, t.rotation_degrees),
                                     (1.5, .6, 1.2, 30))
                    self.assertEqual(project.frames, 30)
                for bad in (0, .09, 10.1, "1.2"):
                    clip["stretchX"] = bad
                    with self.assertRaisesRegex(ValueError, "stretchX"):
                        validate_gpu_manifest(document)

    def test_accepts_png_and_jpeg_before_upload_and_rejects_other_images(self):
        document = minimal_project()
        for filename in ("picture.png", "PICTURE.PNG", "picture.jpg", "picture.jpeg"):
            with self.subTest(filename=filename):
                document["media"][0]["path"] = filename
                self.assertEqual(validate_gpu_manifest(document)["id"], "timeline")
        document["media"][0]["path"] = "picture.gif"
        document["timelines"][0]["clips"][0]["id"] = "c200"
        with self.assertRaisesRegex(ValueError, r"c200.*JPEG or PNG"):
            validate_gpu_manifest(document)

    def test_native_caption_preserves_font_position_shadow_and_frame_boundaries(self):
        document = minimal_project()
        native_caption(document, opacity=.6)
        validate_gpu_manifest(document)
        cue, style = load_fixture(document).captions[0]
        self.assertTrue(Path(style.font).is_file())
        self.assertEqual(Path(style.font).name, "HankenGrotesk-SemiBold.ttf")
        self.assertEqual(style.anchor, (.4, .85))
        self.assertTrue(style.shadow)
        self.assertEqual(style.opacity, .6)
        renderer = CaptionRenderer([cue], style)
        rate = FrameRate(30, 1)
        self.assertEqual([bool(renderer.active(index, rate)) for index in range(7)],
                         [False, False, True, True, True, True, False])

    @unittest.skipUnless(importlib.util.find_spec("PIL"), "caption glyph dependency unavailable")
    def test_caption_glyphs_use_native_anchor_and_shadow(self):
        document = minimal_project()
        native_caption(document, content="First line\n\nSecond line")
        cue, style = load_fixture(document).captions[0]
        tile = _glyph_texture(cue, None, style, 1920, 1080)
        top, left, visible_top, visible_bottom, visible_left, visible_right = _tile_region(
            (1080, 1920, 4), (tile.height, tile.width, 4), style, 0)
        self.assertAlmostEqual(top + tile.height / 2, 1080 * .85, delta=1)
        self.assertAlmostEqual(left + tile.width / 2, 1920 * .4, delta=1)
        # The shared native painter returns a transparent full-frame surface.
        # Its padding may be clipped; all visible glyph and shadow pixels must fit.
        self.assertEqual(tile.size, (1920, 1080))
        self.assertIsNotNone(style.native_title)
        bounds = tile.getchannel("A").getbbox()
        self.assertIsNotNone(bounds)
        self.assertGreaterEqual(top + bounds[1], visible_top)
        self.assertLessEqual(top + bounds[3], visible_bottom)
        self.assertGreaterEqual(left + bounds[0], visible_left)
        self.assertLessEqual(left + bounds[2], visible_right)
        colors = tile.getcolors(tile.width * tile.height)
        self.assertTrue(any(alpha and red == green == blue == 0
                            for _, (red, green, blue, alpha) in colors))

    def test_existing_custom_caption_style_is_not_silently_dropped(self):
        for field, value in (("fontFamily", 123), ("fontWeight", 901), ("italic", "yes"),
                             ("tracking", 2.0), ("background", "not-a-color")):
            with self.subTest(field=field):
                document = minimal_project()
                native_caption(document, **{field: value})
                with self.assertRaisesRegex(ValueError, rf"caption styling.*{field}.*caption1"):
                    validate_gpu_manifest(document)
                with self.assertRaisesRegex(ValueError, rf"caption styling.*{field}.*caption1"):
                    load_fixture(document)

    def test_portable_font_catalogue_covers_every_packaged_desktop_face(self):
        from cloud_render.scenebuilder.hybrid.fonts import FACES, ITALIC_FACES, font_roots, resolve_font
        expected = {p.name for root in font_roots() if root.is_dir()
                    for p in root.iterdir() if p.suffix.lower() in (".ttf", ".otf")}
        listed = {file for faces in (*FACES.values(), *ITALIC_FACES.values())
                  for file in faces.values()}
        self.assertTrue(expected)
        self.assertEqual(expected, listed)
        for family, faces in FACES.items():
            for weight, filename in faces.items():
                with self.subTest(family=family, weight=weight):
                    self.assertEqual(resolve_font(family, weight).name, filename)
            for weight in (100, 333, 500, 800, 900):
                self.assertTrue(resolve_font(family, weight).is_file())
        for family, faces in ITALIC_FACES.items():
            for weight, filename in faces.items():
                self.assertEqual(resolve_font(family, weight, True).name, filename)

    @unittest.skipUnless(importlib.util.find_spec("PIL"), "caption glyph dependency unavailable")
    def test_native_title_font_matrix_passes_validation_and_rasterizes(self):
        from cloud_render.scenebuilder.hybrid.fonts import FACES
        for family in (*FACES, "Arial", "Calibri", "Times New Roman", "Windows-only custom face"):
            for italic in (False, True):
                with self.subTest(family=family, italic=italic):
                    document = minimal_project()
                    clip = native_caption(document, content="FIRST WTA TITLE", fontFamily=family,
                                          fontWeight=800, italic=italic, fontSize=.055,
                                          color="#FFD84A", strokeColor="#111111", strokeWidth=.003,
                                          maxWidth=.8, shadow=True)
                    clip.update(offsetX=0, offsetY=-.33, keys=[
                        {"property": "opacity", "at": 0, "value": 0},
                        {"property": "opacity", "at": .12, "value": 1},
                        {"property": "opacity", "at": .85, "value": 1},
                        {"property": "opacity", "at": 1, "value": 0},
                    ])
                    validate_gpu_manifest(document)
                    cue, style = load_fixture(document).captions[0]
                    self.assertIsNotNone(style.motion)
                    self.assertTrue(Path(style.font).is_file())
                    tile = _glyph_texture(cue, None, style, 1920, 1080)
                    self.assertIsNotNone(tile.getbbox())

    @unittest.skipUnless(importlib.util.find_spec("PIL"), "caption glyph dependency unavailable")
    def test_glyph_fallback_preserves_selected_face_and_shapes_mixed_scripts(self):
        from cloud_render.scenebuilder.hybrid.fonts import resolve_font
        from cloud_render.scenebuilder.hybrid.font_layout import FontLayout
        from PIL import Image, ImageDraw
        primary = str(resolve_font("Noto Sans CJK SC", 400))
        layout = FontLayout(primary, 48)
        runs = layout.runs("中文 FIRST WTA TITLE")
        self.assertTrue(any(path == primary and "中" in value for path, value, _ in runs))
        self.assertTrue(any(path != primary and "FIRST" in value for path, value, _ in runs))
        for family, text in (("Inter", "English 中文"), ("Inter", "English اردو"),
                             ("Inter", "हिन्दी English"), ("Inter", "ไทย English"),
                             ("Inter", "עברית English"), ("Inter", "বাংলা English")):
            with self.subTest(family=family, text=text):
                font = FontLayout(str(resolve_font(family, 400)), 48)
                runs = font.runs(text)
                self.assertGreater(len(runs), 1)
                self.assertNotIn("\uFFFD", "".join(value for _, value, _ in runs))
                self.assertGreater(font.getlength(text), 0)
                left, top, right, bottom = font.getbbox(text)
                canvas = Image.new("L", (right-left+8, bottom-top+8))
                font.draw(ImageDraw.Draw(canvas), (4-left, 4-top), text, fill=255, anchor="ls")
                self.assertIsNotNone(canvas.getbbox())

    @unittest.skipUnless(importlib.util.find_spec("PIL"), "caption glyph dependency unavailable")
    def test_glyph_fallback_replacement_is_visible(self):
        from cloud_render.scenebuilder.hybrid.fonts import resolve_font
        from cloud_render.scenebuilder.hybrid.font_layout import FontLayout
        font = FontLayout(str(resolve_font("Inter", 400)), 40)
        runs = font.runs(chr(0x10FFFF))
        self.assertIn(runs[0][1], ("\uFFFD", "?"))
        self.assertGreater(font.getlength(chr(0x10FFFF)), 0)

    def test_system_alias_and_unknown_family_are_deterministic(self):
        from cloud_render.scenebuilder.hybrid.fonts import resolve_font
        self.assertEqual(resolve_font(' "Arial" ', 800), resolve_font("Inter", 800))
        self.assertEqual(resolve_font("WINDOWS-ONLY FACE", 333), resolve_font("Hanken Grotesk", 333))
        self.assertEqual(resolve_font("Montserrat", 800).name, "Montserrat-ExtraBold.ttf")
        self.assertEqual(resolve_font("Archivo Black", 900).name, "ArchivoBlack-Regular.ttf")

    def test_invalid_caption_alignment_is_rejected(self):
        document = minimal_project()
        native_caption(document, align="justify")
        with self.assertRaisesRegex(ValueError, r"alignment.*caption1"):
            validate_gpu_manifest(document)
        with self.assertRaisesRegex(ValueError, r"alignment.*caption1"):
            load_fixture(document)

    @unittest.skipUnless(importlib.util.find_spec("PIL"), "caption glyph dependency unavailable")
    def test_supported_caption_alignment_is_preserved_and_rendered(self):
        positions = {}
        coverage = {}
        for align in ("left", "center", "right"):
            with self.subTest(align=align):
                document = minimal_project()
                native_caption(document, content="Hello", align=align, maxWidth=.4, shadow=False)
                validate_gpu_manifest(document)
                cue, style = load_fixture(document).captions[0]
                self.assertEqual(style.align, align)
                tile = _glyph_texture(cue, None, style, 1920, 1080)
                self.assertEqual(tile.size, (1920, 1080))
                self.assertIsNotNone(style.native_title)
                bounds = tile.getchannel("A").getbbox()
                self.assertIsNotNone(bounds)
                positions[align] = (bounds[0], bounds[2])
                coverage[align] = sum(value * count for value, count in
                                      enumerate(tile.getchannel("A").histogram()))
        left, center, right = (positions[align] for align in ("left", "center", "right"))
        # Native alignment anchors the chosen block edge at the canvas center.
        self.assertGreater(left[0], center[0])
        self.assertGreater(center[0], right[0])
        self.assertAlmostEqual(left[0], 960, delta=15)
        self.assertAlmostEqual((center[0] + center[1]) / 2, 960, delta=15)
        self.assertAlmostEqual(right[1], 960, delta=15)
        # Half-pixel anchors can change antialiased bounds by one pixel.
        # They must preserve the glyph dimensions and total visible coverage.
        self.assertAlmostEqual(left[1] - left[0], center[1] - center[0], delta=1)
        self.assertAlmostEqual(center[1] - center[0], right[1] - right[0], delta=1)
        for align in ("left", "right"):
            self.assertAlmostEqual(coverage[align] / coverage["center"], 1.0, delta=.01)
        self.assertAlmostEqual(left[0] - center[0], center[0] - right[0], delta=1)

    def test_seven_caption_looks_and_karaoke_timing_pass_worker_validation(self):
        document = minimal_project()
        native_caption(document, content="Hello world", karaoke=True,
                       karaokeColor="#ffe13c", background="#e61c32ef")
        validate_gpu_manifest(document)
        cue, style = load_fixture(document).captions[0]
        self.assertEqual([word.text for word in cue.words], ["Hello", "world"])
        self.assertEqual(cue.words[0].start_ms, cue.start_ms)
        self.assertEqual(cue.words[-1].end_ms, cue.end_ms)
        self.assertEqual(style.highlight, (255, 225, 60, 255))
        self.assertEqual(style.background, (230, 28, 50, 239))
        self.assertGreater(style.plate_radius, 0)
        renderer = CaptionRenderer([cue], style)
        rate = FrameRate(30, 1)
        self.assertNotEqual(renderer.active(2, rate)[0][1],
                            renderer.active(5, rate)[0][1])

    def test_karaoke_rejects_more_words_than_visible_frames(self):
        document = minimal_project()
        native_caption(document, content="one two three four five")
        document["timelines"][0]["clips"][-1]["text"]["karaoke"] = True
        with self.assertRaisesRegex(ValueError, "at least one frame per word"):
            validate_gpu_manifest(document)

    def test_track_order_and_caption_stacking_are_native(self):
        document = minimal_project()
        caption = native_caption(document)
        timeline = document["timelines"][0]
        timeline["tracks"].insert(1, {"id": "overlay", "visible": True})
        timeline["clips"].append({
            "id": "overlay1", "kind": "image", "trackId": "overlay",
            "mediaId": "photo", "start": 0, "duration": 1,
        })
        validate_gpu_manifest(document)
        self.assertEqual([[clip.id for clip in lane] for lane in load_fixture(document).lanes],
                         [["photo1"], ["overlay1"], []])
        caption["trackId"] = "video"
        with self.assertRaisesRegex(ValueError, "caption1.*overlaps video or effects on its track"):
            validate_gpu_manifest(document)

    def test_accepts_native_cross_dissolve_when_subframe_boundary_rounds_apart(self):
        document = minimal_project()
        timeline = document["timelines"][0]
        timeline["clips"][0]["duration"] = 1.0 + 1.49 / 30
        timeline["clips"].append({
            "id": "photo2", "kind": "image", "trackId": "video", "mediaId": "photo",
            "start": 1.0 + 1.51 / 30, "duration": 1.0,
            "transitionIn": {"id": "concat.cross-dissolve", "duration": 0.4},
        })

        validate_gpu_manifest(document)
        project = load_fixture(document)
        outgoing, incoming = project.lanes[0]
        # This is the regression: frame rounding differs by one even though
        # the original desktop boundary is less than half a frame apart.
        self.assertEqual(incoming.span.start - outgoing.span.end, 1)
        cut, = project.native_cuts
        self.assertEqual((cut.outgoing.id, cut.incoming.id), ("photo1", "photo2"))
        self.assertEqual(cut.transition.kind, "cross-dissolve")
        self.assertEqual(cut.transition.span.end - cut.transition.span.start, 12)

    def test_rejects_unaligned_transition_in_preflight_and_renderer(self):
        document = minimal_project()
        document["timelines"][0]["clips"].append({
            "id": "photo2", "kind": "image", "trackId": "video", "mediaId": "photo",
            "start": 1.5, "duration": 1.0,
            "transitionIn": {"id": "cross-fade", "duration": 0.5}
        })
        for operation in (validate_gpu_manifest, load_fixture):
            with self.assertRaisesRegex(ValueError, "unaligned.*photo2"):
                operation(document)

    def test_rejects_inexact_packaged_transitions_in_preflight(self):
        capabilities = json.loads((Path(__file__).parents[1] / "hybrid"
                                   / "gpu_ui_capabilities.json").read_text())
        from cloud_render.scenebuilder.hybrid.capcut_transitions import CAPCUT_IDS
        from cloud_render.scenebuilder.hybrid.creative_transitions import CREATIVE_IDS
        self.assertEqual(set(capabilities["transitions"]),
                         {"concat.fade-black", "concat.fade-white", *CAPCUT_IDS, *CREATIVE_IDS,
                          *NATIVE_PRESET_IDS, *PRESENTATION_IDS,
                          "concat.cross-dissolve", "concat.dip-to-color", "concat.smooth-zoom",
                          "concat.motion-blur-slide", "concat.blur-dissolve"})
        for native_id in PRESENTATION_IDS:
            with self.subTest(transition=native_id):
                document = minimal_project()
                document["timelines"][0]["clips"].append({
                    "id": "photo2", "kind": "image", "trackId": "video", "mediaId": "photo",
                    "start": 1, "duration": 1,
                    "transitionIn": {"id": native_id, "duration": 0.4},
                })
                validate_gpu_manifest(document)
        for native_id in ("concat.dissolve", "concat.zoom-transition"):
            with self.subTest(transition=native_id):
                document = minimal_project()
                document["timelines"][0]["clips"].append({
                    "id": "photo2", "kind": "image", "trackId": "video", "mediaId": "photo",
                    "start": 1, "duration": 1,
                    "transitionIn": {"id": native_id, "duration": .4},
                })
                with self.assertRaisesRegex(ValueError, rf"{native_id}.*photo2"):
                    validate_gpu_manifest(document)

    def test_native_push_passes_preflight_and_preserves_cut(self):
        document = minimal_project()
        document["timelines"][0]["clips"].append({
            "id": "photo2", "kind": "image", "trackId": "video", "mediaId": "photo",
            "start": 1, "duration": 1, "transitionIn": {"id": "concat.push", "duration": .4},
        })
        validate_gpu_manifest(document)
        cut, = load_fixture(document).native_cuts
        self.assertEqual(cut.transition.kind, "native-push")
        self.assertEqual(cut.incoming.id, "photo2")
        self.assertEqual(cut.transition.span.end - cut.transition.span.start, 12)

    def test_professional_transitions_pass_preflight_and_preserve_native_cut(self):
        cases = (
            ("concat.cross-dissolve", "cross-dissolve", {"speed": 2.0}),
            ("concat.dip-to-color", "dip-to-color", {"dip_green": .5, "speed": 1.5}),
            ("concat.smooth-zoom", "smooth-zoom", {"speed": .75}),
            ("concat.motion-blur-slide", "motion-blur-slide", {"direction": 3, "softness": 2.0}),
            ("concat.blur-dissolve", "blur-dissolve", {"strength": 45.0, "softness": .5}),
        )
        for ident, kind, params in cases:
            with self.subTest(transition=ident):
                document = minimal_project()
                document["timelines"][0]["clips"].append({
                    "id": "photo2", "kind": "image", "trackId": "video",
                    "mediaId": "photo", "start": 1, "duration": 1,
                    "transitionIn": {"id": ident, "duration": .4, "params": params},
                })
                validate_gpu_manifest(document)
                project = load_fixture(document)
                cut, = project.native_cuts
                self.assertEqual(project.frames, 60)
                self.assertEqual((cut.transition.span.start, cut.transition.span.end), (24, 36))
                self.assertEqual((cut.outgoing.id, cut.incoming.id), ("photo1", "photo2"))
                self.assertEqual(cut.transition.kind, kind)
                self.assertEqual(dict(cut.transition.params), params)

    def test_packaged_fades_plan_centered_still_cut_without_changing_length(self):
        document = minimal_project()
        incoming = {"id": "photo2", "kind": "image", "trackId": "video",
                    "mediaId": "photo", "start": 1, "duration": 1}
        document["timelines"][0]["clips"].append(incoming)
        for ident, kind in (("concat.fade-black", "native-fade-black"),
                            ("concat.fade-white", "native-fade-white")):
            with self.subTest(transition=ident):
                incoming["transitionIn"] = {"id": ident, "duration": .4}
                validate_gpu_manifest(document)
                project = load_fixture(document)
                cut, = project.native_cuts
                self.assertEqual(project.frames, 60)
                self.assertEqual((cut.transition.span.start, cut.transition.span.end), (24, 36))
                self.assertEqual((cut.incoming.id, cut.outgoing.id), ("photo2", "photo1"))
                self.assertEqual(cut.transition.kind, kind)
                self.assertEqual(cut.transition.progress(30), .5)
                self.assertFalse(cut.hold_outgoing)

    def test_packaged_fades_shift_later_when_video_has_no_incoming_handle(self):
        document = minimal_project()
        timeline = document["timelines"][0]
        document["media"].append({"id": "video1", "kind": "video", "path": "photo.jpg",
                                  "duration": 1})
        timeline["clips"][0].update(kind="video", mediaId="video1")
        incoming = {"id": "clip2", "kind": "video", "trackId": "video",
                    "mediaId": "video1", "start": 1, "duration": .7, "sourceStart": 0,
                    "transitionIn": {"id": "concat.fade-white", "duration": .4}}
        timeline["clips"].append(incoming)
        validate_gpu_manifest(document)
        cut, = load_fixture(document).native_cuts
        self.assertEqual((cut.transition.span.start, cut.transition.span.end), (30, 42))
        self.assertTrue(cut.hold_outgoing)
        self.assertEqual(cut.outgoing_frame(31), 29)
        incoming["sourceStart"] = .1
        cut, = load_fixture(document).native_cuts
        self.assertEqual((cut.transition.span.start, cut.transition.span.end), (27, 39))

    def test_packaged_fade_audio_reads_same_source_at_original_cut(self):
        document = minimal_project()
        timeline = document["timelines"][0]
        document["media"].append({"id": "video1", "kind": "video", "path": "photo.jpg",
                                  "duration": 3, "hasAudio": True})
        timeline["clips"][0].update(kind="video", mediaId="video1")
        timeline["clips"].append({
            "id": "clip2", "kind": "video", "trackId": "video", "mediaId": "video1",
            "start": 1, "duration": 1, "sourceStart": .6, "speed": 2,
            "transitionIn": {"id": "concat.fade-white", "duration": .4},
        })
        project = load_fixture(document)
        first, second = project.sounds
        self.assertAlmostEqual(first.seconds, 1.2)
        self.assertAlmostEqual(first.fade_out, .4)
        self.assertEqual(second.start, 24)
        self.assertAlmostEqual(second.fade_in, .4)
        self.assertAlmostEqual(second.source_start + (30 - second.start) * second.speed / 30, .6)
        self.assertEqual(project.frames, 60)

    def test_overlapping_packaged_fades_on_independent_tracks_are_preserved(self):
        document = minimal_project()
        timeline = document["timelines"][0]
        timeline["tracks"].append({"id": "upper"})
        first = timeline["clips"][0]
        timeline["clips"] += [
            {**first, "id": "upper1", "trackId": "upper"},
            {**first, "id": "photo2", "start": 1,
             "transitionIn": {"id": "concat.fade-black", "duration": .4}},
            {**first, "id": "upper2", "trackId": "upper", "start": 1,
             "transitionIn": {"id": "concat.fade-white", "duration": .4}},
        ]
        validate_gpu_manifest(document)
        cuts = load_fixture(document).native_cuts
        self.assertEqual(len(cuts), 2)
        self.assertEqual({cut.incoming.id for cut in cuts}, {"photo2", "upper2"})
        self.assertEqual({cut.rank for cut in cuts}, {0, 1})
        self.assertEqual(cuts[0].transition.span, cuts[1].transition.span)
        self.assertEqual({cut.transition.kind for cut in cuts}, {"native-fade-black", "native-fade-white"})

    def test_rejects_inexact_packaged_filters_in_preflight(self):
        capabilities = json.loads((Path(__file__).parents[1] / "hybrid"
                                   / "gpu_ui_capabilities.json").read_text())
        from cloud_render.scenebuilder.hybrid.particles import PARTICLE_IDS
        from cloud_render.scenebuilder.hybrid.filters import CINEMATIC_LUT_IDS
        self.assertEqual(set(capabilities["video_effects"]), {
            *CINEMATIC_LUT_IDS, *CINEMATIC_EFFECT_PARAMS,
            "concat.exposure", "concat.contrast", "concat.saturation", "concat.adjust",
            "concat.gaussian-blur", "concat.motion-blur", "concat.animation-motion-blur",
            *PARTICLE_IDS,
        })
        for effect_id in ("concat.fake-sharpen", "concat.unsupported-test-effect"):
            with self.subTest(effect=effect_id):
                document = minimal_project()
                document["timelines"][0]["clips"][0]["videoEffects"] = [{"id": effect_id}]
                with self.assertRaisesRegex(ValueError, rf"{effect_id}.*photo1"):
                    validate_gpu_manifest(document)

    def test_native_vignette_is_admitted_for_clips_and_global_layers(self):
        document = minimal_project()
        clip = document["timelines"][0]["clips"][0]
        clip["videoEffects"] = [{"id": "concat.vignette"}]
        validate_gpu_manifest(document)
        vignette, = load_fixture(document).lanes[0][0].filters
        self.assertIsInstance(vignette, NativeColorEffect)
        self.assertEqual(vignette.id, "concat.vignette")
        self.assertEqual(vignette.value, 50)
        self.assertEqual(vignette.bounds, (10, 100))

        document = minimal_project()
        timeline = document["timelines"][0]
        timeline["tracks"].append({"id": "vignette-layer", "visible": True})
        timeline["clips"].append({
            "id": "vignette-layer-clip", "kind": "layer", "trackId": "vignette-layer",
            "start": 0.0, "duration": 1.0, "opacity": .55,
            "videoEffects": [{"id": "concat.vignette", "params": {"strength": 75}}],
        })
        validate_gpu_manifest(document)
        layer, = load_fixture(document).lanes[1]
        vignette, = layer.filters
        self.assertIsInstance(vignette, NativeColorEffect)
        self.assertEqual(vignette.id, "concat.vignette")
        self.assertEqual(vignette.value, 75)

        document = minimal_project()
        clip = document["timelines"][0]["clips"][0]
        clip.update(start=.5, duration=2, videoEffects=[{
            "id": "concat.vignette", "params": {"strength": 20},
            "keys": {"strength": [
                {"at": .25, "value": 20}, {"at": .75, "value": 80},
            ]},
        }])
        validate_gpu_manifest(document)
        vignette, = load_fixture(document).lanes[0][0].filters
        self.assertAlmostEqual(vignette.at_frame(45), 50)

    def test_invalid_native_vignette_strength_is_rejected(self):
        for effect in (
            {"id": "concat.vignette", "params": {"strength": 9}},
            {"id": "concat.vignette", "params": {"strength": 101}},
            {"id": "concat.vignette", "params": {"amount": 50}},
            {"id": "concat.vignette", "keys": {"strength": [{"at": .5, "value": 101}]}},
        ):
            with self.subTest(effect=effect):
                document = minimal_project()
                document["timelines"][0]["clips"][0]["videoEffects"] = [effect]
                with self.assertRaisesRegex(ValueError, r"concat.vignette.*photo1"):
                    validate_gpu_manifest(document)

    def test_native_saturation_and_adjust_are_admitted_and_parsed(self):
        from cloud_render.scenebuilder.hybrid.adjust import Adjust
        document = minimal_project()
        clip = document["timelines"][0]["clips"][0]
        clip["videoEffects"] = [
            {"id": "concat.saturation", "params": {"amount": 42}},
            {"id": "concat.adjust", "params": {"saturation": -20}},
        ]
        validate_gpu_manifest(document)
        saturation, adjust = load_fixture(document).lanes[0][0].filters
        self.assertIsInstance(saturation, NativeColorEffect)
        self.assertEqual(saturation.id, "concat.saturation")
        self.assertEqual(saturation.at_frame(0), 42)
        self.assertIsInstance(adjust, Adjust)
        self.assertEqual(adjust.at_frame(0)["saturation"], -20)
        for index, parameter in ((0, "amount"), (1, "saturation")):
            with self.subTest(effect=clip["videoEffects"][index]["id"]):
                effect = clip["videoEffects"][index]
                original = effect["params"][parameter]
                effect["params"][parameter] = 101
                with self.assertRaisesRegex(ValueError, rf"{effect['id']}.*photo1"):
                    validate_gpu_manifest(document)
                effect["params"][parameter] = original

    def test_native_exposure_plans_animated_stops(self):
        document = minimal_project()
        clip = document["timelines"][0]["clips"][0]
        clip.update(start=.5, duration=2, videoEffects=[{
            "id": "concat.exposure", "params": {"stops": -1},
            "keys": {"stops": [{"at": 0.25, "value": 0},
                               {"at": 0.75, "value": 2, "ease": [0, 0, 1, 1]}]},
        }])
        validate_gpu_manifest(document)
        exposure, = load_fixture(document).lanes[0][0].filters
        self.assertIsInstance(exposure, NativeColorEffect)
        self.assertAlmostEqual(exposure.at_frame(45), 1, places=5)
        self.assertEqual((exposure.at_frame(15), exposure.at_frame(70)), (0, 2))

    def test_invalid_exposure_rejected_before_upload(self):
        for effect in ({"params": {"stops": 5}}, {"params": {"wrong": 1}},
                       {"keys": {"stops": [{"at": .5, "value": 1, "ease": [0, 1]}]}}):
            with self.subTest(effect=effect):
                document = minimal_project()
                document["timelines"][0]["clips"][0]["videoEffects"] = [
                    {"id": "concat.exposure", **effect}]
                with self.assertRaisesRegex(ValueError, "concat.exposure.*photo1"):
                    validate_gpu_manifest(document)

    def test_native_contrast_uses_catalogue_amount_and_validates_limits(self):
        document = minimal_project()
        clip = document["timelines"][0]["clips"][0]
        clip["videoEffects"] = [{"id": "concat.contrast", "params": {"amount": 42}}]
        validate_gpu_manifest(document)
        contrast, = load_fixture(document).lanes[0][0].filters
        self.assertEqual(contrast.id, "concat.contrast")
        self.assertEqual(contrast.at_frame(0), 42)
        clip["videoEffects"][0]["params"]["amount"] = 101
        with self.assertRaisesRegex(ValueError, "concat.contrast.*photo1"):
            validate_gpu_manifest(document)

    def test_preflight_validates_timing_and_filter_parameters(self):
        for update, error in (({"duration": .001}, "sub-frame duration"),
                              ({"videoEffects": [{"id": "concat.box-blur",
                                                 "params": {"unknown": 12}}]},
                               "unknown effect parameters")):
            with self.subTest(update=update):
                document = minimal_project()
                document["timelines"][0]["clips"][0].update(update)
                with self.assertRaisesRegex(ValueError, error):
                    validate_gpu_manifest(document)


class WorkerPreflightTests(unittest.TestCase):
    def test_authenticated_validation_before_upload(self):
        with tempfile.TemporaryDirectory() as directory:
            token = "gpu-validation-test-" * 3
            worker = RenderWorker(Path(directory), token=token)
            with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
                server.worker = worker
                runner = threading.Thread(target=server.serve_forever, daemon=True)
                runner.start()
                try:
                    client = http.client.HTTPConnection(*server.server_address, timeout=5)
                    try:
                        document = minimal_project()
                        native_caption(document)
                        payload = json.dumps(document).encode("utf-8")
                        client.request("POST", "/api/validate", body=payload,
                                       headers={"Content-Type": "application/json"})
                        unauthorized = client.getresponse()
                        self.assertEqual(unauthorized.status, 401)
                        unauthorized.read()
                        client.close()
                        headers = {"Content-Type": "application/json",
                                   "Authorization": "Bearer " + token}
                        client.request("POST", "/api/validate", body=payload, headers=headers)
                        accepted = client.getresponse()
                        self.assertEqual(accepted.status, 200)
                        self.assertTrue(json.loads(accepted.read())["ok"])
                        # Windows calls this worker endpoint with the native
                        # document before it creates/uploads the matching ZIP.
                        document["media"][0]["path"] = "transparent.PNG"
                        client.request("POST", "/api/validate",
                                       body=json.dumps(document).encode("utf-8"),
                                       headers=headers)
                        png_preflight = client.getresponse()
                        self.assertEqual(png_preflight.status, 200)
                        self.assertTrue(json.loads(png_preflight.read())["ok"])
                        invalid = minimal_project()
                        invalid["timelines"][0]["clips"][0]["videoEffects"] = [
                            {"id": "concat.unsupported-filter"}]
                        client.request("POST", "/api/validate",
                                       body=json.dumps(invalid).encode("utf-8"), headers=headers)
                        rejected = client.getresponse()
                        self.assertEqual(rejected.status, 200)
                        result = json.loads(rejected.read())
                        self.assertFalse(result["ok"])
                        self.assertIn("concat.unsupported-filter", result["errors"][0])
                        self.assertEqual(list((Path(directory) / "jobs").glob("*.zip")), [])
                    finally:
                        client.close()
                finally:
                    server.shutdown()
                    runner.join()
                    worker.pool.shutdown()


if __name__ == "__main__":
    unittest.main()
