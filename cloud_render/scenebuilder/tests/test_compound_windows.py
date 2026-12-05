"""Independent compound geometry must be consumed without a parent style."""
import unittest

from cloud_render.scenebuilder.hybrid.project import _compound_plan


class CompoundWindowTests(unittest.TestCase):
    def timeline(self):
        return {
            "clips": [{"id": "a", "kind": "image", "trackId": "T1",
                       "start": 0, "duration": 8, "concatClipGroup": "outer",
                       "concatClipGroupAncestors": ["inner"]}],
            "concatCompoundGeometryV1": {
                "outer": {"start": 2, "duration": 4},
                "inner": {"start": 3, "duration": 2},
            },
        }

    def test_geometry_only_nested_parents(self):
        parents, paths = _compound_plan(self.timeline(), {"T1": 0})
        self.assertEqual(paths["a"], ("outer", "inner"))
        self.assertEqual(parents["outer"][1].compound_timing, (2, 4))
        self.assertEqual(parents["inner"][1].compound_timing, (3, 2))

    def test_style_uses_explicit_geometry(self):
        timeline = self.timeline()
        timeline["concatCompoundStylesV1"] = {"outer": {"opacity": .5}}
        parents, _ = _compound_plan(timeline, {"T1": 0})
        self.assertEqual(parents["outer"][1].progress(120), .5)

    def test_invalid_or_disjoint_window_refused(self):
        for geometry in ({"start": 9, "duration": 1},
                         {"start": 0, "duration": 0},
                         {"start": -1, "duration": 2}):
            timeline = self.timeline()
            timeline["concatCompoundGeometryV1"]["outer"] = geometry
            with self.assertRaises(ValueError):
                _compound_plan(timeline, {"T1": 0})

    def test_plain_groups_do_not_activate(self):
        timeline = self.timeline()
        del timeline["concatCompoundGeometryV1"]
        self.assertEqual(_compound_plan(timeline, {"T1": 0}), ({}, {}))

    def test_animation_clock_independent_of_visibility(self):
        timeline = self.timeline()
        timeline["concatCompoundStylesV1"] = {"outer": {
            "animationClock": {"offset": -2, "duration": 8},
            "keys": [{"property": "opacity", "at": 0, "value": 0},
                     {"property": "opacity", "at": 1, "value": 1}],
        }}
        parents, _ = _compound_plan(timeline, {"T1": 0})
        parent = parents["outer"][1]
        self.assertEqual(parent.compound_timing, (2, 4))
        self.assertEqual(parent.progress(60), .25)
        self.assertEqual(parent.progress(120), .5)

    def test_invalid_animation_clock_refused(self):
        timeline = self.timeline()
        timeline["concatCompoundStylesV1"] = {"outer": {
            "animationClock": {"offset": 0, "duration": 0},
        }}
        with self.assertRaises(ValueError):
            _compound_plan(timeline, {"T1": 0})
