"""Procedural CUDA overlay package contracts and deterministic references."""
from __future__ import annotations

import json
import os
from pathlib import Path
import tomllib
import unittest

from cloud_render.scenebuilder.hybrid.contract import cuda
from cloud_render.scenebuilder.hybrid.particles import (
    PARTICLE_IDS, BOUNDS, defaults, parse_effect, sample_reference, apply,
)

ROOT = Path(__file__).resolve().parents[3]
NEW_OVERLAYS = (
    "concat.particles-film-scratches",
    "concat.particles-lens-flare",
    "concat.particles-smoke",
    "concat.particles-film-dirt",
)


class ProceduralOverlayContractTests(unittest.TestCase):
    def test_new_overlays_have_matching_desktop_packages_and_gpu_allowlist(self):
        capabilities = json.loads(
            (ROOT / "cloud_render/scenebuilder/hybrid/gpu_ui_capabilities.json").read_text()
        )
        packages = ROOT / "upstream/src/crates/concat-effects/packages"
        for ident in NEW_OVERLAYS:
            with self.subTest(overlay=ident):
                self.assertIn(ident, PARTICLE_IDS)
                self.assertIn(ident, capabilities["video_effects"])
                folder = packages / ident
                manifest = tomllib.loads((folder / "effect.toml").read_text())
                self.assertEqual(manifest["effect"]["id"], ident)
                self.assertEqual(manifest["effect"]["kind"], "effect")
                self.assertEqual(manifest["effect"]["category"], "Particles")
                shader = (folder / "effect.wgsl").read_text()
                self.assertIn("fn effect(uv: vec2<f32>)", shader)
                self.assertIn("frame.time", shader)
                effect = parse_effect({"id": ident}, 0.0, 2.0)
                self.assertEqual(effect.id, ident)
                self.assertTrue(effect.full_canvas)
                self.assertFalse(
                    parse_effect({"id": ident, "params": {"scope": 0}}, 0.0, 2.0).full_canvas
                )
                self.assertEqual(len(effect.params), 19)
                expected = defaults(ident)
                metadata = {item["key"]: item for item in manifest["param"]}
                self.assertEqual(set(metadata), set(expected))
                for key, value in expected.items():
                    with self.subTest(overlay=ident, parameter=key):
                        self.assertAlmostEqual(metadata[key]["default"], value)
                        self.assertEqual(
                            (metadata[key]["min"], metadata[key]["max"]), BOUNDS[key]
                        )

    def test_new_overlay_reference_is_deterministic_and_bounded(self):
        for ident in NEW_OVERLAYS:
            with self.subTest(overlay=ident):
                p = defaults(ident)
                self.assertGreater(p["density"], 0)
                self.assertGreater(p["opacity"], 0)
                self.assertLessEqual(p["opacity"], 1)
                parse_effect({"id": ident}, 0.0, 2.0)
                frame_a = sample_reference(ident, {}, (0.5, 0.5), 0.5)
                frame_b = sample_reference(ident, {}, (0.5, 0.5), 0.5)
                self.assertEqual(frame_a, frame_b)
                self.assertEqual(len(frame_a), 3)

    def test_each_new_overlay_has_a_visible_reference_shape(self):
        params = {
            "density": 100.0, "size": 0.04, "size_variance": 0.0,
            "speed": 0.0, "direction": 0.0, "seed": 1.0,
            "lifetime": 8.0, "fade": 0.0, "opacity": 0.5,
            "glow": 0.0, "twinkle": 0.0,
        }
        base = (0.5, 0.5, 0.5)
        for ident in NEW_OVERLAYS:
            with self.subTest(overlay=ident):
                result = sample_reference(
                    ident, params, (0.5625, 0.5625), 0.0,
                    aspect=1.0, base=base,
                )
                self.assertNotEqual(result, base)


class CudaProceduralOverlayTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        try:
            cls.cp = cuda()
        except RuntimeError as error:
            if os.getenv("CONCAT_REQUIRE_CUDA") == "1":
                raise
            raise unittest.SkipTest(str(error)) from error

    def test_new_overlays_render_on_cuda_and_preserve_alpha(self):
        cp = self.cp
        frame = cp.full((64, 64, 4), .5, dtype=cp.float32)
        frame[..., 0] = .2
        frame[..., 1] = .3
        frame[..., 2] = .4
        frame[..., 3] = .8
        params = {
            "density": 100.0, "size": 0.04, "size_variance": 0.0,
            "speed": 0.0, "direction": 0.0, "seed": 1.0,
            "lifetime": 8.0, "fade": 0.0, "opacity": 0.5,
            "glow": 0.0, "twinkle": 0.0,
        }
        for ident in NEW_OVERLAYS:
            with self.subTest(overlay=ident):
                effect = parse_effect({"id": ident, "params": params}, 0.0, 2.0)
                result = apply(frame, effect, 0)
                self.assertEqual(result.shape, frame.shape)
                self.assertTrue(bool(cp.isfinite(result).all()))
                cp.testing.assert_allclose(result[..., 3], frame[..., 3], atol=1e-6)
                self.assertGreater(
                    float(cp.max(cp.abs(result[..., :3] - frame[..., :3]))), 1e-5
                )


if __name__ == "__main__":
    unittest.main()
