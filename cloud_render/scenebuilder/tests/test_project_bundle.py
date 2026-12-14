import json
import tempfile
import unittest
import zipfile
from pathlib import Path

from cloud_render.scenebuilder.project_bundle import TransferError, pack, restore


class TransferTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.project = self.root / "desktop"
        self.project.mkdir()
        self.media = self.project / "sound.wav"
        self.media.write_bytes(b"audio data")
        self.manifest = self.project / "concat.json"
        self.manifest.write_text(json.dumps({"media": [
            {"id": "m1", "path": str(self.media)}, {"id": "m2", "path": ""}]}))
        self.bundle = self.root / "transfer.zip"

    def test_round_trip_and_source_preserved(self):
        old = self.manifest.read_bytes()
        self.assertEqual(pack(self.project, self.bundle)["files"], 1)
        self.assertEqual(restore(self.bundle, self.root / "worker")["files"], 1)
        output = self.root / "worker"
        new_doc = json.loads((output / "concat.json").read_text())
        self.assertEqual(Path(new_doc["media"][0]["path"]).read_bytes(), b"audio data")
        self.assertEqual(new_doc["media"][1]["path"], "")
        self.assertEqual((output / "concat.json.original").read_bytes(), old)
        self.assertEqual(self.manifest.read_bytes(), old)

    def test_no_overwrite(self):
        pack(self.project, self.bundle)
        with self.assertRaises(TransferError):
            pack(self.project, self.bundle)
        (self.root / "worker").mkdir()
        with self.assertRaises(TransferError):
            restore(self.bundle, self.root / "worker")

    def test_reject_path_traversal_archive(self):
        pack(self.project, self.bundle)
        with zipfile.ZipFile(self.bundle, "a") as file:
            file.writestr("../escape", "bad")
        with self.assertRaisesRegex(TransferError, "unexpected"):
            restore(self.bundle, self.root / "worker")
        self.assertFalse((self.root / "escape").exists())

    def test_hash_check(self):
        pack(self.project, self.bundle)
        tampered = self.root / "tampered.zip"
        with zipfile.ZipFile(self.bundle) as original, zipfile.ZipFile(tampered, "w") as output:
            for member in original.namelist():
                content = original.read(member)
                output.writestr(member, bytes([content[0] ^ 1]) + content[1:] if member.startswith("media/") else content)
        with self.assertRaisesRegex(TransferError, "checksum"):
            restore(tampered, self.root / "worker")
        self.assertFalse((self.root / "worker").exists())

    def test_missing_media_fails_before_zip(self):
        self.media.unlink()
        with self.assertRaises(FileNotFoundError):
            pack(self.project, self.bundle)
        self.assertFalse(self.bundle.exists())

    def _prepare_hyperframes_project(self, reference_format="extra"):
        import os

        workspace = self.project / "HyperFrames"
        (workspace / "compositions").mkdir(parents=True)
        linked_media = workspace / "media" / "clip.mp4"
        linked_media.parent.mkdir(parents=True)
        os.link(self.media, linked_media)
        (workspace / "index.html").write_text(
            '<!doctype html><html><body><div id="root">'
            '<div data-composition-id="intro" data-composition-src="compositions/intro.html"></div>'
            '</div></body></html>',
            encoding="utf-8",
        )
        (workspace / "compositions" / "intro.html").write_text(
            '<!doctype html><video src="../media/clip.mp4"></video>',
            encoding="utf-8",
        )
        binding = {
            "compositionId": "intro",
            "source": "compositions/intro.html",
            "timelineId": "timeline-1",
            "timelineStart": 0,
            "timelineDuration": 2,
            "compositionDuration": 2,
            "sourceOffset": 0,
            "speed": 1,
            "opacity": 1,
            "scale": 1,
            "offsetX": 0,
            "offsetY": 0,
            "rotation": 0,
            "trackIndex": 0,
            "targetTrackId": None,
            "targetTrackPolicy": "topmost_visible_video",
            "blend": "normal",
            "alpha": True,
            "flipH": False,
            "flipV": False,
        }
        (workspace / "scene-builder-bindings.json").write_text(
            json.dumps({"schemaVersion": 1, "engine": "HyperFrames", "bindings": [binding]}),
            encoding="utf-8",
        )
        clip = {"id": "c43", "kind": "layer"}
        workspace_reference = str(workspace.resolve())
        if reference_format in {"extra", "both", "conflict"}:
            clip["extra"] = {"hyperframesWorkspace": workspace_reference}
        if reference_format in {"top_level", "both", "conflict"}:
            clip["hyperframesWorkspace"] = (
                "OtherWorkspace" if reference_format == "conflict" else workspace_reference
            )
        project_document = json.loads(self.manifest.read_text(encoding="utf-8"))
        project_document["activeTimelineId"] = "timeline-1"
        project_document["timelines"] = [{
            "id": "timeline-1",
            "clips": [clip],
        }]
        self.manifest.write_text(json.dumps(project_document), encoding="utf-8")
        return workspace

    def test_hyperframes_shared_media_is_linked_once_and_restored(self):
        workspace = self._prepare_hyperframes_project("extra")

        stats = pack(self.project, self.bundle)
        self.assertEqual(stats["files"], 1)
        self.assertEqual(stats["hyperframes_linked_files"], 1)
        with zipfile.ZipFile(self.bundle) as archive:
            control = json.loads(archive.read("bundle.json"))
            hyperframes = control["hyperframes"]
            self.assertEqual(hyperframes["workspace"], "HyperFrames")
            self.assertEqual(hyperframes["dependency_closure"], "static-local-v2")
            self.assertEqual(len(hyperframes["linked_files"]), 1)
            self.assertEqual(
                len([name for name in archive.namelist() if name.startswith("media/")]), 1
            )
            self.assertFalse(any(name.endswith("hyperframes/media/clip.mp4") for name in archive.namelist()))

        restored = self.root / "worker"
        result = restore(self.bundle, restored)
        self.assertEqual(result["hyperframes_linked_files"], 1)
        self.assertEqual(
            (restored / "HyperFrames" / "media" / "clip.mp4").read_bytes(),
            self.media.read_bytes(),
        )
        restored_document = json.loads((restored / "concat.json").read_text(encoding="utf-8"))
        self.assertEqual(
            Path(restored_document["media"][0]["path"]).read_bytes(),
            self.media.read_bytes(),
        )
        self.assertEqual(
            restored_document["timelines"][0]["clips"][0]["extra"]["hyperframesWorkspace"],
            "HyperFrames",
        )
        self.assertTrue((restored / "HyperFrames" / "index.html").is_file())

    def test_top_level_hyperframes_workspace_round_trips_through_gpu_bundle(self):
        self._prepare_hyperframes_project("top_level")
        pack(self.project, self.bundle)

        restored = self.root / "worker"
        result = restore(self.bundle, restored)
        self.assertEqual(result["hyperframes_linked_files"], 1)
        clip = json.loads((restored / "concat.json").read_text(encoding="utf-8"))["timelines"][0]["clips"][0]
        self.assertEqual(clip["hyperframesWorkspace"], "HyperFrames")
        self.assertNotIn("extra", clip)
        self.assertTrue((restored / "HyperFrames" / "index.html").is_file())

    def test_both_hyperframes_workspace_formats_round_trip(self):
        self._prepare_hyperframes_project("both")
        pack(self.project, self.bundle)

        restored = self.root / "worker"
        restore(self.bundle, restored)
        clip = json.loads((restored / "concat.json").read_text(encoding="utf-8"))["timelines"][0]["clips"][0]
        self.assertEqual(clip["hyperframesWorkspace"], "HyperFrames")
        self.assertEqual(clip["extra"]["hyperframesWorkspace"], "HyperFrames")

    def test_conflicting_hyperframes_workspace_formats_are_rejected(self):
        self._prepare_hyperframes_project("conflict")
        with self.assertRaisesRegex(TransferError, "conflicting workspace references"):
            pack(self.project, self.bundle)
        self.assertFalse(self.bundle.exists())

    def test_pack_rejects_hyperframes_workspace_outside_project(self):
        outside = self.root / "outside" / "HyperFrames"
        outside.mkdir(parents=True)
        document = json.loads(self.manifest.read_text(encoding="utf-8"))
        document["activeTimelineId"] = "timeline-1"
        document["timelines"] = [{
            "id": "timeline-1",
            "clips": [{
                "id": "c43",
                "kind": "layer",
                "extra": {"hyperframesWorkspace": str(outside)},
            }],
        }]
        self.manifest.write_text(json.dumps(document), encoding="utf-8")
        with self.assertRaisesRegex(TransferError, "inside the project folder"):
            pack(self.project, self.bundle)
        self.assertFalse(self.bundle.exists())

    def test_restore_rejects_native_hyperframes_layer_without_package(self):
        document = {
            "media": [],
            "activeTimelineId": "timeline-1",
            "timelines": [{
                "id": "timeline-1",
                "clips": [{
                    "id": "c43",
                    "kind": "layer",
                    "extra": {"hyperframesWorkspace": "C:/Users/desktop/HyperFrames"},
                }],
            }],
        }
        archive_path = self.root / "missing-hyperframes.zip"
        with zipfile.ZipFile(archive_path, "w") as archive:
            archive.writestr("bundle.json", json.dumps({
                "version": 1, "project_file": "concat.json", "references": [],
            }))
            archive.writestr("project/concat.json", json.dumps(document))
        with self.assertRaisesRegex(TransferError, "missing its HyperFrames package"):
            restore(archive_path, self.root / "worker")


if __name__ == "__main__":
    unittest.main()
