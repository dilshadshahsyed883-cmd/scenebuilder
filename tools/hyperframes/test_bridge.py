import json
import tempfile
import unittest
from pathlib import Path

from bridge import (
    BridgeError,
    _captions_composition,
    _decorate_mount,
    _newspaper_composition,
    _timestamp,
    group_words,
    inject_mount,
    validate_motion_ledger,
)


class CaptionGroupingTests(unittest.TestCase):
    def test_groups_respect_maximum_word_count(self):
        words = [
            {"text": f"w{i}", "start": i * 0.3, "end": i * 0.3 + 0.2}
            for i in range(8)
        ]
        groups = group_words(words, minimum=3, maximum=6, pause=0.15)
        self.assertEqual([len(group) for group in groups], [6, 2])

    def test_sentence_boundary_starts_a_new_group(self):
        words = [
            {"text": "First.", "start": 0.0, "end": 0.3},
            {"text": "Second", "start": 0.31, "end": 0.6},
        ]
        groups = group_words(words, minimum=1, maximum=6, pause=0.15)
        self.assertEqual(len(groups), 2)

    def test_sentence_boundary_handles_closing_quotes(self):
        words = [
            {"text": 'First."', "start": 0.0, "end": 0.3},
            {"text": "Second", "start": 0.31, "end": 0.6},
        ]
        self.assertEqual(len(group_words(words, minimum=1, maximum=6)), 2)

    def test_vtt_timestamps_without_hours_are_supported(self):
        self.assertAlmostEqual(_timestamp("01:02.500"), 62.5)
        self.assertAlmostEqual(_timestamp("00:01:02,500"), 62.5)

    def test_caption_pause_must_be_finite_and_non_negative(self):
        words = [{"text": "word", "start": 0.0, "end": 0.2}]
        with self.assertRaises(BridgeError):
            group_words(words, pause=-0.1)


class CompositionTests(unittest.TestCase):
    def test_newspaper_escapes_untrusted_source_text(self):
        result = _newspaper_composition(
            "sb-newspaper-test", 1920, 1080, 7,
            "Paper <Name>", "Jan 1", "A <headline>", "<script>alert(1)</script>",
            "Reporter", "https://example.com/story",
        )
        self.assertNotIn("<script>alert(1)</script>", result)
        self.assertIn("&lt;headline&gt;", result)
        self.assertIn("VISUAL RECREATION", result)

    def test_caption_composition_has_transparent_root_and_paused_timeline(self):
        group = [[
            {"text": "One", "start": 0.0, "end": 0.2},
            {"text": "two", "start": 0.2, "end": 0.4},
            {"text": "three", "start": 0.4, "end": 0.7},
        ]]
        source, duration = _captions_composition("sb-captions-test", 1920, 1080, group, 50, 80, "highlight")
        self.assertIn("background: transparent", source)
        self.assertIn("gsap.timeline({ paused: true })", source)
        self.assertAlmostEqual(duration, 0.82)
        self.assertGreater(duration, 0.6)


class TimelineMountTests(unittest.TestCase):
    def test_registry_mount_updates_root_duration_and_removes_placeholder(self):
        with tempfile.TemporaryDirectory() as temporary:
            project = Path(temporary)
            (project / "index.html").write_text(
                '<html><body><div id="root" data-composition-id="main" data-duration="10">'
                '<h1 id="title" class="clip">Title</h1></div></body></html>',
                encoding="utf-8",
            )
            snippet = (
                '<div data-composition-id="x-post" data-composition-src="compositions/x-post.html" '
                'data-duration="5" data-width="1920" data-height="1080"></div>'
            )
            mounted = inject_mount(project, snippet, 12, None, 0)
            source = (project / "index.html").read_text(encoding="utf-8")
            self.assertEqual(mounted, "x-post")
            self.assertIn('data-duration="17"', source)
            self.assertNotIn('id="title"', source)
            self.assertIn('data-start="12"', source)

    def test_mount_has_a_stable_id_and_track_index(self):
        snippet, composition_id, duration = _decorate_mount(
            '<div data-composition-id="x-post" data-composition-src="x.html" data-duration="5"></div>',
            0, None, 0,
        )
        self.assertEqual(composition_id, "x-post")
        self.assertEqual(duration, 5)
        self.assertIn('id="x-post"', snippet)
        self.assertIn('data-track-index="0"', snippet)


class MotionLedgerTests(unittest.TestCase):
    def test_continuous_seam_passes(self):
        ledger = {
            "version": 1,
            "scenes": [
                {
                    "id": "a",
                    "exit": {"axis": "x", "direction": "left", "phase": "mid-motion", "speed": 1},
                },
                {
                    "id": "b",
                    "entry": {"axis": "x", "direction": "left", "phase": "mid-motion", "speed": 0.8},
                },
            ],
        }
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "ledger.json"
            path.write_text(json.dumps(ledger), encoding="utf-8")
            errors, warnings = validate_motion_ledger(path)
        self.assertEqual(errors, [])
        self.assertEqual(warnings, [])

    def test_non_finite_speed_fails(self):
        ledger = {
            "version": 1,
            "scenes": [
                {"id": "a", "exit": {"axis": "x", "direction": "left", "phase": "mid-motion", "speed": float("nan")}},
                {"id": "b", "entry": {"axis": "x", "direction": "left", "phase": "mid-motion", "speed": 1}},
            ],
        }
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "ledger.json"
            path.write_text(json.dumps(ledger), encoding="utf-8")
            errors, _ = validate_motion_ledger(path)
        self.assertTrue(any("finite" in error for error in errors))

    def test_mirrored_direction_fails(self):
        ledger = {
            "version": 1,
            "scenes": [
                {
                    "id": "a",
                    "exit": {"axis": "x", "direction": "left", "phase": "mid-motion", "speed": 1},
                },
                {
                    "id": "b",
                    "entry": {"axis": "x", "direction": "right", "phase": "mid-motion", "speed": 1},
                },
            ],
        }
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "ledger.json"
            path.write_text(json.dumps(ledger), encoding="utf-8")
            errors, _ = validate_motion_ledger(path)
        self.assertTrue(any("direction is mirrored" in error for error in errors))


if __name__ == "__main__":
    unittest.main()
