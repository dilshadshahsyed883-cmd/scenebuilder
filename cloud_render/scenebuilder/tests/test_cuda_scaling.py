import unittest
from unittest.mock import patch

from cloud_render.scenebuilder.hybrid.scaling import fit_geometry
from cloud_render.scenebuilder.hybrid import render


class ScalingGeometryTests(unittest.TestCase):
    def test_1080p_landscape_fills_canvas_without_resampling(self):
        self.assertEqual(fit_geometry(1920, 1080, 1920, 1080), (1920, 1080, 0, 0, 1.0))

    def test_720p_landscape_upscales_to_full_hd(self):
        width, height, x, y, scale = fit_geometry(1280, 720, 1920, 1080)
        self.assertEqual((width, height, x, y), (1920, 1080, 0, 0))
        self.assertEqual(scale, 1.5)

    def test_four_three_media_is_centered_without_stretching(self):
        width, height, x, y, scale = fit_geometry(1600, 1200, 1920, 1080)
        self.assertEqual((width, height, x, y), (1440, 1080, 240, 0))
        self.assertAlmostEqual(scale, 0.9)

    def test_4k_downscale_preserves_aspect_ratio(self):
        self.assertEqual(fit_geometry(3840, 2160, 1920, 1080), (1920, 1080, 0, 0, 0.5))

    def test_invalid_geometry_is_rejected(self):
        for dimensions in ((0, 1080, 1920, 1080), (1920, -1, 1920, 1080),
                           (True, 1080, 1920, 1080)):
            with self.subTest(dimensions=dimensions), self.assertRaises(ValueError):
                fit_geometry(*dimensions)


class RenderScalingWiringTests(unittest.TestCase):
    def test_renderer_routes_every_non_native_size_through_cuda_fit_helper(self):
        marker = object()
        with patch("cloud_render.scenebuilder.hybrid.render.fit_rgba_to_canvas", return_value=marker) as fit:
            self.assertIs(render.fitted(marker), marker)
        fit.assert_called_once_with(marker, render.WIDTH, render.HEIGHT)


class CudaScalingTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        try:
            from cloud_render.scenebuilder.hybrid.contract import cuda
            cls.cp = cuda()
        except RuntimeError as error:
            import os
            if os.environ.get("CONCAT_REQUIRE_CUDA") == "1":
                raise
            raise unittest.SkipTest(str(error)) from error

    def test_bicubic_upscale_returns_bounded_cuda_rgba(self):
        cp = self.cp
        from cloud_render.scenebuilder.hybrid.scaling import fit_rgba_to_canvas
        pixels = cp.zeros((16, 16, 4), dtype=cp.float32)
        pixels[..., 0] = cp.linspace(0, 1, 16, dtype=cp.float32)[None, :]
        pixels[..., 3] = 1
        result = fit_rgba_to_canvas(pixels, 32, 32)
        self.assertEqual(result.shape, (32, 32, 4))
        self.assertEqual(result.dtype, cp.float32)
        self.assertTrue(bool(cp.all(cp.isfinite(result))))
        self.assertGreaterEqual(float(result.min()), 0.0)
        self.assertLessEqual(float(result.max()), 1.0)

    def test_downscale_antialiases_high_frequency_checkerboard(self):
        cp = self.cp
        from cloud_render.scenebuilder.hybrid.scaling import fit_rgba_to_canvas
        y, x = cp.indices((128, 128))
        checker = ((x + y) & 1).astype(cp.float32)
        pixels = cp.empty((128, 128, 4), dtype=cp.float32)
        pixels[..., :3] = checker[..., None]
        pixels[..., 3] = 1
        result = fit_rgba_to_canvas(pixels, 32, 32)
        self.assertLess(float(cp.std(result[..., 0])), 0.08)
        self.assertAlmostEqual(float(cp.mean(result[..., 0])), 0.5, delta=0.04)
