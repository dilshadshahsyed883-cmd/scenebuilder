"""Regression coverage for Desktop HyperFrames ZIP intake in Concat Web."""
import hashlib
import json
import tempfile
import unittest
import zipfile
from pathlib import Path

from app.modules.concat.engine.cloud_render_production import JobError, bundle_manifest


class HyperFramesBundleTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.path = Path(self.temp.name) / "project.zip"

    @staticmethod
    def sha(data):
        return hashlib.sha256(data).hexdigest()

    def write_bundle(self, *, hyperframes=True, bad_digest=False, extra_member=False,
                     unsafe_path=False, bad_link=False, project_has_layer=True,
                     layer_reference_format="extra"):
        index_html = b"<!doctype html><html><body>HyperFrames</body></html>"
        media_bytes = b"linked project media"
        media_member = "media/" + ("a" * 32) + ".mp4"
        project = {"media": [], "activeTimelineId": "timeline-1", "timelines": []}
        if project_has_layer:
            layer = {"id": "layer-1", "kind": "layer"}
            if layer_reference_format in {"top_level", "both", "conflict"}:
                layer["hyperframesWorkspace"] = (
                    "OtherWorkspace" if layer_reference_format == "conflict" else "HyperFrames"
                )
            if layer_reference_format in {"extra", "both", "conflict"}:
                layer["extra"] = {"hyperframesWorkspace": "HyperFrames"}
            project["timelines"] = [{
                "id": "timeline-1",
                "clips": [layer],
            }]
        control = {"version": 1, "project_file": "concat.json", "references": []}
        archive_files = {}
        if hyperframes:
            project["media"] = [{"id": "media-1", "path": "linked.mp4"}]
            digest = self.sha(index_html)
            relative = "../escape" if unsafe_path else "index.html"
            hyperframes_manifest = {
                "version": 1,
                "workspace": "HyperFrames",
                "dependency_closure": "static-local-v2",
                "binding_count": 0,
                "files": [{
                    "path": relative,
                    "member": "hyperframes/" + relative,
                    "sha256": ("0" * 64) if bad_digest else digest,
                    "size": len(index_html),
                }],
                "linked_files": [{
                    "path": "media/clip.mp4",
                    "member": ("media/" + ("b" * 32) + ".mp4") if bad_link else media_member,
                    "sha256": self.sha(media_bytes),
                    "size": len(media_bytes),
                }],
            }
            control["references"] = [{
                "index": 0,
                "member": media_member,
                "sha256": self.sha(media_bytes),
                "size": len(media_bytes),
            }]
            control["hyperframes"] = hyperframes_manifest
            archive_files["hyperframes/index.html" if not unsafe_path else "hyperframes/../escape"] = index_html
            archive_files[media_member] = media_bytes
        else:
            project["media"] = []
        with zipfile.ZipFile(self.path, "w", compression=zipfile.ZIP_DEFLATED) as archive:
            archive.writestr("bundle.json", json.dumps(control))
            archive.writestr("project/concat.json", json.dumps(project))
            for member, data in archive_files.items():
                archive.writestr(member, data)
            if extra_member:
                archive.writestr("hyperframes/unlisted.js", b"unexpected")
        return json.dumps(project).encode("utf-8")

    def test_legacy_project_zip_remains_supported(self):
        expected = self.write_bundle(hyperframes=False, project_has_layer=False)
        self.assertEqual(bundle_manifest(self.path), expected)

    def test_hyperframes_source_and_linked_media_are_accepted(self):
        expected = self.write_bundle()
        self.assertEqual(bundle_manifest(self.path), expected)

    def test_top_level_native_layer_workspace_reference_is_accepted(self):
        expected = self.write_bundle(layer_reference_format="top_level")
        self.assertEqual(bundle_manifest(self.path), expected)

    def test_matching_top_level_and_extra_workspace_references_are_accepted(self):
        expected = self.write_bundle(layer_reference_format="both")
        self.assertEqual(bundle_manifest(self.path), expected)

    def test_conflicting_top_level_and_extra_workspace_references_are_rejected(self):
        self.write_bundle(layer_reference_format="conflict")
        with self.assertRaisesRegex(JobError, "conflicting workspace references"):
            bundle_manifest(self.path)

    def test_hyperframes_source_checksum_is_verified(self):
        self.write_bundle(bad_digest=True)
        with self.assertRaisesRegex(JobError, "HyperFrames source checksum mismatch"):
            bundle_manifest(self.path)

    def test_unlisted_hyperframes_file_is_rejected(self):
        self.write_bundle(extra_member=True)
        with self.assertRaisesRegex(JobError, "missing or unexpected files"):
            bundle_manifest(self.path)

    def test_unsafe_hyperframes_relative_path_is_rejected(self):
        self.write_bundle(unsafe_path=True)
        with self.assertRaisesRegex(JobError, "Unsafe HyperFrames workspace path"):
            bundle_manifest(self.path)

    def test_linked_asset_must_match_verified_media(self):
        self.write_bundle(bad_link=True)
        with self.assertRaisesRegex(JobError, "linked asset does not match"):
            bundle_manifest(self.path)

    def test_hyperframes_package_requires_native_layer_reference(self):
        self.write_bundle(project_has_layer=False)
        with self.assertRaisesRegex(JobError, "no native Layer references"):
            bundle_manifest(self.path)

    def test_native_layer_requires_hyperframes_package(self):
        self.write_bundle(hyperframes=False, project_has_layer=True)
        with self.assertRaisesRegex(JobError, "missing its HyperFrames package"):
            bundle_manifest(self.path)


if __name__ == "__main__":
    unittest.main()
