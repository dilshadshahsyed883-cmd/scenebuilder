"""CUDA parent-transition planning, atomic surfaces and SFX handoff contracts."""
import json
import tempfile
import unittest
from pathlib import Path

from cloud_render.scenebuilder.hybrid.project import load_project, validate_gpu_manifest


def document_for(clips, transition, *, scope_id=None):
    return {
        "version": 1,
        "activeTimelineId": "timeline",
        "media": [{"id": "photo", "kind": "image", "path": "photo.jpg"}],
        "timelines": [{
            "id": "timeline",
            "video": {"width": 1920, "height": 1080, "rateNum": 30, "rateDen": 1},
            "tracks": [{"id": "video", "visible": True, "muted": False}],
            "clips": clips,
            "concatCompoundTransitionsV1": {
                transition["incomingId"]: {
                    "scopeId": scope_id,
                    "outgoingId": transition["outgoingId"],
                    "incomingId": transition["incomingId"],
                    "transition": {
                        "id": transition.get("id", "concat.cross-dissolve"),
                        "duration": transition.get("duration", .4),
                        **({"intensity": transition["intensity"]}
                           if "intensity" in transition else {}),
                        **({"params": transition["params"]}
                           if "params" in transition else {}),
                    },
                },
            },
        }],
    }


def clip(ident, start, duration, *, group=None, ancestors=(), kind="image"):
    result = {
        "id": ident, "kind": kind, "trackId": "video",
        "mediaId": "photo" if kind == "image" else "",
        "start": start, "duration": duration,
    }
    if group is not None:
        result["concatClipGroup"] = group
    if ancestors:
        result["concatClipGroupAncestors"] = list(ancestors)
    return result


def load_fixture(document, *, with_sfx=False):
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        (root / "photo.jpg").write_bytes(b"fixture")
        if with_sfx:
            cache = root / ".transition-sfx-v1"
            cache.mkdir()
            (cache / "whoosh.wav").write_bytes(b"fixture")
            document["transitionSfxRender"] = {
                "track": {"id": "__transition_sfx_render", "visible": True, "muted": False},
                "media": [{
                    "id": "__transition_sfx_media_1", "kind": "audio",
                    "path": ".transition-sfx-v1/whoosh.wav",
                }],
                "clips": [{
                    "id": "__transition_sfx_cue_1", "kind": "audio",
                    "trackId": "__transition_sfx_render",
                    "mediaId": "__transition_sfx_media_1",
                    "start": 1.8, "duration": .4, "volume": .5,
                }],
            }
        (root / "concat.json").write_text(json.dumps(document))
        return load_project(root, lambda _: None)


class ParentTransitionGpuPlanningTests(unittest.TestCase):
    def test_clip_to_clip_at_root(self):
        doc = document_for(
            [clip("out", 0, 2), clip("in", 2, 2)],
            {"outgoingId": "out", "incomingId": "in"})
        project = load_fixture(doc)
        cut, = [item for item in project.native_cuts if item.parent_owned]
        self.assertEqual((cut.outgoing.id, cut.incoming.id), ("out", "in"))
        self.assertEqual(cut.scope_path, ())
        self.assertEqual(project.compound_parents, {})

    def test_clip_to_compound(self):
        doc = document_for(
            [clip("out", 0, 2), clip("in-leaf", 2, 2, group="incoming")],
            {"outgoingId": "out", "incomingId": "incoming"})
        project = load_fixture(doc)
        cut, = [item for item in project.native_cuts if item.parent_owned]
        self.assertEqual((cut.outgoing.id, cut.incoming.id), ("out", "incoming"))
        self.assertEqual(cut.scope_path, ())
        self.assertEqual((cut.transition.span.start, cut.transition.span.end), (54, 66))
        self.assertEqual(cut.seam_frame, 60)
        self.assertFalse(cut.extend_audio)
        self.assertIn("incoming", project.compound_parents)
        self.assertEqual(project.compound_surface_paths["incoming"], ("incoming",))

    def test_compound_to_clip(self):
        doc = document_for(
            [clip("out-leaf", 0, 2, group="outgoing"), clip("in", 2, 2)],
            {"outgoingId": "outgoing", "incomingId": "in"})
        project = load_fixture(doc)
        cut, = [item for item in project.native_cuts if item.parent_owned]
        self.assertEqual((cut.outgoing.id, cut.incoming.id), ("outgoing", "in"))

    def test_clip_to_clip_inside_parent_uses_canonical_scope(self):
        doc = document_for(
            [clip("out", 0, 2, group="parent"), clip("in", 2, 2, group="parent")],
            {"outgoingId": "out", "incomingId": "in"}, scope_id="parent")
        project = load_fixture(doc)
        cut, = [item for item in project.native_cuts if item.parent_owned]
        self.assertEqual(cut.scope_path, ("parent",))
        self.assertIn("parent", project.compound_parents)

    def test_rejects_shape_only_parent_transition_surfaces(self):
        shape = {"kind": "square", "size": .35, "fill": "#ffffff"}

        direct_shape = clip("out-shape", 0, 2, kind="shape")
        direct_shape["shape"] = shape
        doc = document_for(
            [direct_shape, clip("in", 2, 2)],
            {"outgoingId": "out-shape", "incomingId": "in"})
        with self.assertRaisesRegex(ValueError, "Unsupported CUDA parent transition surface out-shape"):
            validate_gpu_manifest(doc)

        grouped_shape = clip("out-shape", 0, 2, group="outgoing", kind="shape")
        grouped_shape["shape"] = shape
        doc = document_for(
            [grouped_shape, clip("in", 2, 2, group="incoming")],
            {"outgoingId": "outgoing", "incomingId": "incoming"})
        with self.assertRaisesRegex(ValueError, "outgoing has no image/video members"):
            validate_gpu_manifest(doc)

    def test_compound_parent_rank_uses_picture_members_not_shape_overlays(self):
        shape = clip("out-shape", 0, 2, group="outgoing", kind="shape")
        shape["shape"] = {"kind": "square", "size": .35, "fill": "#ffffff"}
        shape["trackId"] = "overlay"
        doc = document_for(
            [clip("out-image", 0, 2, group="outgoing"), shape,
             clip("in-image", 2, 2, group="incoming")],
            {"outgoingId": "outgoing", "incomingId": "incoming"})
        doc["timelines"][0]["tracks"].append(
            {"id": "overlay", "visible": True, "muted": False})

        project = load_fixture(doc)
        self.assertEqual(project.compound_parents["outgoing"][0], 0)
        self.assertEqual(project.compound_parents["incoming"][0], 0)
        cut, = [item for item in project.native_cuts if item.parent_owned]
        self.assertEqual(cut.rank, 0)

    def test_rejects_root_scope_for_clips_still_inside_parent(self):
        doc = document_for(
            [clip("out", 0, 2, group="parent"), clip("in", 2, 2, group="parent")],
            {"outgoingId": "out", "incomingId": "in"})
        with self.assertRaisesRegex(ValueError, "scope"):
            validate_gpu_manifest(doc)

    def test_compound_to_compound(self):
        doc = document_for(
            [clip("out-leaf", 0, 2, group="outgoing"),
             clip("in-leaf", 2, 2, group="incoming")],
            {"outgoingId": "outgoing", "incomingId": "incoming"})
        project = load_fixture(doc)
        cut, = [item for item in project.native_cuts if item.parent_owned]
        self.assertEqual((cut.outgoing.id, cut.incoming.id), ("outgoing", "incoming"))
        self.assertEqual(project.compound_surface_paths["outgoing"], ("outgoing",))
        self.assertEqual(project.compound_surface_paths["incoming"], ("incoming",))
        self.assertEqual(project.compound_parents["outgoing"][1].transform(0).opacity, 1)

    def test_nested_compound_to_compound_uses_lowest_common_scope(self):
        doc = document_for(
            [clip("out-leaf", 0, 2, group="outer", ancestors=("left",)),
             clip("in-leaf", 2, 2, group="outer", ancestors=("right",))],
            {"outgoingId": "left", "incomingId": "right"}, scope_id="outer")
        project = load_fixture(doc)
        cut, = [item for item in project.native_cuts if item.parent_owned]
        self.assertEqual(cut.scope_path, ("outer",))
        self.assertEqual(project.compound_surface_paths["left"], ("outer", "left"))
        self.assertEqual(project.compound_surface_paths["right"], ("outer", "right"))
        self.assertIn("outer", project.compound_parents)

    def test_parent_transition_sfx_projection_reaches_gpu_audio_plan(self):
        doc = document_for(
            [clip("out", 0, 2), clip("in-leaf", 2, 2, group="incoming")],
            {"outgoingId": "out", "incomingId": "incoming"})
        project = load_fixture(doc, with_sfx=True)
        cue = next(sound for sound in project.sounds
                   if sound.path.name == "whoosh.wav")
        cut = next(item for item in project.native_cuts if item.parent_owned)
        self.assertEqual(cue.start, 54)
        self.assertAlmostEqual(cue.seconds, .4)
        self.assertEqual(cue.start, cut.transition.span.start)
        self.assertEqual(round(cue.seconds * 30),
                         cut.transition.span.end - cut.transition.span.start)

    def test_rejects_duplicate_leaf_and_parent_owned_boundary(self):
        clips = [
            clip("out-leaf", 0, 2, group="outer", ancestors=("left",)),
            clip("in-leaf", 2, 2, group="outer", ancestors=("right",)),
        ]
        clips[1]["transitionIn"] = {"id": "concat.cross-dissolve", "duration": .4}
        doc = document_for(
            clips, {"outgoingId": "left", "incomingId": "right"}, scope_id="outer")
        with self.assertRaisesRegex(ValueError, "Duplicate leaf and parent transition"):
            validate_gpu_manifest(doc)

    def test_rejects_unaligned_or_oversized_parent_boundary(self):
        cases = (
            (2.2, .4, "out", "incoming"),
            (2.0, 2.1, "out", "incoming"),
        )
        for incoming_start, duration, outgoing_id, incoming_id in cases:
            with self.subTest(incoming_start=incoming_start, duration=duration):
                clips = [clip("out", 0, 2), clip("in-leaf", incoming_start, 2, group="incoming")]
                doc = document_for(
                    clips, {"outgoingId": outgoing_id, "incomingId": incoming_id,
                            "duration": duration})
                with self.assertRaises(ValueError):
                    validate_gpu_manifest(doc)

    def test_rejects_unknown_scope_or_unsupported_transition(self):
        doc = document_for(
            [clip("out", 0, 2), clip("in-leaf", 2, 2, group="incoming")],
            {"outgoingId": "out", "incomingId": "incoming"}, scope_id="wrong-parent")
        with self.assertRaisesRegex(ValueError, "scope"):
            validate_gpu_manifest(doc)
        doc = document_for(
            [clip("out", 0, 2), clip("in-leaf", 2, 2, group="incoming")],
            {"outgoingId": "out", "incomingId": "incoming", "id": "unknown.transition"})
        with self.assertRaisesRegex(ValueError, "Unsupported CUDA parent transition"):
            validate_gpu_manifest(doc)

    def test_rejects_parent_transition_outside_rewindowed_parent(self):
        doc = document_for(
            [clip("out-leaf", 0, 2, group="outer", ancestors=("left",)),
             clip("in-leaf", 2, 2, group="outer", ancestors=("right",))],
            {"outgoingId": "left", "incomingId": "right"}, scope_id="outer")
        doc["timelines"][0]["concatCompoundGeometryV1"] = {
            "outer": {"start": 0, "duration": 2.1},
        }
        with self.assertRaisesRegex(ValueError, "visible parent window"):
            validate_gpu_manifest(doc)

    def test_rejects_parent_transition_with_deleted_endpoint(self):
        doc = document_for(
            [clip("in", 2, 2)],
            {"outgoingId": "deleted-parent", "incomingId": "in"})
        with self.assertRaisesRegex(ValueError, "no longer exists"):
            validate_gpu_manifest(doc)

    def test_rejects_hidden_parent_transition_members(self):
        doc = document_for(
            [clip("out", 0, 2, group="outgoing"),
             clip("in-leaf", 2, 2, group="incoming")],
            {"outgoingId": "outgoing", "incomingId": "incoming"})
        doc["timelines"][0]["tracks"][0]["visible"] = False
        with self.assertRaisesRegex(ValueError, "hidden or locked"):
            validate_gpu_manifest(doc)


if __name__ == "__main__":
    unittest.main()
