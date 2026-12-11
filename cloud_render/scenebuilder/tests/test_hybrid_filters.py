import math
import os
from array import array
import numpy as np
from pathlib import Path
import tempfile
import unittest

from cloud_render.scenebuilder.hybrid.contract import cuda
from cloud_render.scenebuilder.hybrid.filters import (CubeLut, FilterSettings, apply, apply_contrast,
    apply_exposure, CINEMATIC_EFFECT_PARAMS, apply_cinematic_effect)


def identity_cube():
    return ["TITLE \"Test # identity\"", "LUT_3D_SIZE 2"] + [
        f"{r} {g} {b}" for b in range(2) for g in range(2) for r in range(2)
    ]


def _to_linear(values):
    values = np.asarray(values, dtype=np.float64)
    return np.sign(values) * np.abs(values) ** 2.4


def _to_display(values):
    values = np.asarray(values, dtype=np.float64)
    return np.sign(values) * np.abs(values) ** (1.0 / 2.4)


def _sample_linear(frame, px, py):
    """Bilinear texture sample after decoding each source texel to linear light."""
    height, width = frame.shape[:2]
    fx = float(np.clip(px - .5, 0.0, width - 1.0))
    fy = float(np.clip(py - .5, 0.0, height - 1.0))
    x0, y0 = int(math.floor(fx)), int(math.floor(fy))
    x1, y1 = min(width - 1, x0 + 1), min(height - 1, y0 + 1)
    tx, ty = fx - x0, fy - y0

    def texel(x, y):
        pixel = frame[y, x]
        return np.concatenate((_to_linear(pixel[:3]), [pixel[3]]))

    a, b = texel(x0, y0), texel(x1, y0)
    c, d = texel(x0, y1), texel(x1, y1)
    top = a + (b - a) * tx
    bottom = c + (d - c) * tx
    return top + (bottom - top) * ty


def _scene_linear_effect_reference(frame, ident, amount):
    """Small CPU oracle for the CUDA effects whose native shaders run scene-linear."""
    height, width = frame.shape[:2]
    result = np.empty_like(frame, dtype=np.float64)
    for y in range(height):
        for x in range(width):
            u, v = (x + .5) / width, (y + .5) / height
            current = frame[y, x]
            if ident == "concat.vignette":
                strength = amount * .01
                distance = math.hypot(2 * u - 1, 2 * v - 1)
                lo, hi = 1.4 - strength * .9, 1.6 - strength * .3
                t = float(np.clip((distance - lo) / (hi - lo), 0.0, 1.0))
                fall = t * t * (3 - 2 * t)
                display_factor = 1 - fall * (.4 + .6 * strength)
                result[y, x, :3] = current[:3] * display_factor
                result[y, x, 3] = current[3]
            elif ident == "concat.chromatic-aberration":
                scale = amount / (.5 * width)
                red_u = .5 + (u - .5) / (1 + scale)
                blue_u = .5 + (u - .5) / max(1 - scale, .01)
                red = _sample_linear(frame, red_u * width, v * height)
                blue = _sample_linear(frame, blue_u * width, v * height)
                result[y, x] = (
                    _to_display(red[0]), current[1],
                    _to_display(blue[2]), current[3],
                )
            elif ident == "concat.fisheye":
                strength = amount * .006
                aspect = width / height
                px, py = (u - .5) * aspect, v - .5
                corner = .5 * math.sqrt(aspect * aspect + 1)
                radius = math.hypot(px, py) / corner
                pulled = (1 - strength) + strength * radius * radius
                su, sv = .5 + px * pulled / aspect, .5 + py * pulled
                sample = _sample_linear(frame, su * width, sv * height)
                result[y, x, :3] = _to_display(sample[:3])
                result[y, x, 3] = sample[3]
            elif ident == "concat.pixelate":
                block = max(round(amount), 1)
                corner_x = math.floor((x + .5) / block) * block
                corner_y = math.floor((y + .5) / block) * block
                total_rgb, total_alpha = np.zeros(3), 0.0
                for sy in range(4):
                    for sx in range(4):
                        px = corner_x + (sx + .5) * block * .25
                        py = corner_y + (sy + .5) * block * .25
                        sample = _sample_linear(frame, px, py)
                        total_rgb += sample[:3] * sample[3]
                        total_alpha += sample[3]
                mean_alpha = total_alpha / 16
                mean_rgb = (total_rgb / 16) / max(mean_alpha, 1e-6)
                result[y, x, :3] = _to_display(mean_rgb)
                result[y, x, 3] = mean_alpha
            else:
                raise AssertionError(f"no reference for {ident}")
    return result


class FilterValidationTests(unittest.TestCase):
    def test_rejects_nonfinite_and_out_of_range_settings(self):
        for settings in ({"brightness": float("nan")}, {"contrast": -1}, {"exposure": 9},
                         {"saturation": float("inf")}, {"temperature": -2},
                         {"blur_radius": True}, {"blur_radius": 17}, {"sharpen": 5}):
            with self.subTest(settings=settings), self.assertRaises(ValueError):
                FilterSettings(**settings)

    def test_vignette_strength_validation_is_fail_closed(self):
        for strength in (9, 101, float("nan"), float("inf"), True, "50"):
            with self.subTest(strength=strength), self.assertRaisesRegex(ValueError, "concat.vignette intensity"):
                apply_cinematic_effect(None, "concat.vignette", strength)

    def test_cinematic_effect_registry_has_bounded_package_parameters(self):
        self.assertEqual(set(CINEMATIC_EFFECT_PARAMS), {
            "concat.vignette", "concat.film-grain", "concat.chromatic-aberration",
            "concat.fisheye", "concat.pixelate", "concat.halftone",
            "concat.glow", "concat.sharpen",
        })
        for ident, (parameter, low, high, default) in CINEMATIC_EFFECT_PARAMS.items():
            with self.subTest(effect=ident):
                self.assertLess(low, high)
                self.assertGreaterEqual(default, low)
                self.assertLessEqual(default, high)
                self.assertTrue(parameter)

    def test_cube_retains_red_fastest_axis_order(self):
        lut = CubeLut.parse(identity_cube())
        values = array("f")
        values.frombytes(lut.entries)
        self.assertEqual(lut.size, 2)
        self.assertEqual(lut.domain_min, (0, 0, 0))
        self.assertEqual(lut.domain_max, (1, 1, 1))
        self.assertEqual(tuple(values[0:12]), (0, 0, 0, 1, 0, 0, 0, 1, 0, 1, 1, 0))

    def test_cube_accepts_utf8_bom_and_asymmetric_domain(self):
        rows = identity_cube()
        rows[2:2] = ["DOMAIN_MIN -1 -2 -3", "DOMAIN_MAX 1 2 3"]
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory, "grade.cube")
            path.write_text("\n".join(rows), encoding="utf-8-sig")
            lut = CubeLut.load(path)
        self.assertEqual(lut.domain_min, (-1, -2, -3))
        self.assertEqual(lut.domain_max, (1, 2, 3))

    def test_rejects_malformed_cube(self):
        rows = identity_cube()
        invalid = [
            rows[:-1], rows + ["1 1 1"], rows[:-1] + ["1 1 nan"],
            ["LUT_1D_SIZE 2", *rows], ["DOMAIN_MAX 0 1 1", *rows],
            ["LUT_3D_SIZE 10000", *rows],
        ]
        for cube in invalid:
            with self.subTest(cube=cube), self.assertRaises(ValueError):
                CubeLut.parse(cube)


class NativeVignetteDispatchTests(unittest.TestCase):
    def test_leaf_and_full_canvas_layer_dispatch_use_cinematic_effect_handler(self):
        from types import SimpleNamespace
        from unittest.mock import patch
        from cloud_render.scenebuilder.hybrid.project import NativeColorEffect
        from cloud_render.scenebuilder.hybrid import render as gpu_render

        settings = NativeColorEffect("concat.vignette", 75, (), 0, 1, (10, 100))
        clip = SimpleNamespace(filters=(settings,))
        expected = ("native", "concat.vignette", 75, 15)
        with patch.object(gpu_render, "apply_cinematic_effect",
                          side_effect=lambda pixels, ident, amount, frame:
                              ("native", ident, amount, frame)):
            self.assertEqual(gpu_render.apply_picture_filters("input", clip, 15), expected)
            self.assertEqual(gpu_render.apply_layer_filters("input", clip, 15), expected)


class CudaFilterTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        try:
            cls.cp = cuda()
        except RuntimeError as error:
            if os.getenv("CONCAT_REQUIRE_CUDA") == "1":
                raise
            raise unittest.SkipTest(str(error)) from error

    def test_color_pipeline_preserves_alpha_and_input(self):
        cp = self.cp
        frame = cp.array([[[0.25, 0.25, 0.25, 0.4]]], dtype=cp.float32)
        original = frame.copy()
        result = apply(frame, FilterSettings(brightness=0.1, contrast=0.5,
                                             exposure=1, temperature=0.4))
        cp.testing.assert_allclose(result, cp.array([[[0.66, 0.6, 0.54, 0.4]]]),
                                   atol=1e-6)
        cp.testing.assert_array_equal(frame, original)
        self.assertIs(apply(frame), frame)

    def test_saturation_zero_uses_luminance(self):
        cp = self.cp
        frame = cp.array([[[1, 0, 0, 1]]], dtype=cp.float32)
        result = apply(frame, FilterSettings(saturation=0))
        cp.testing.assert_allclose(result, cp.array([[[0.2126, 0.2126, 0.2126, 1]]]),
                                   atol=1e-6)

    def test_alpha_weighted_blur_and_sharpen(self):
        cp = self.cp
        frame = cp.array([[[1, 0, 0, 0], [0, 0, 0.6, 1], [0, 0, 0, 1]]],
                         dtype=cp.float32)
        blurred = apply(frame, FilterSettings(blur_radius=1))
        self.assertAlmostEqual(float(blurred[0, 1, 2]), 0.3, places=5)
        self.assertEqual(float(blurred[0, 1, 0]), 0.0)
        cp.testing.assert_array_equal(blurred[..., 3], frame[..., 3])
        sharpened = apply(frame, FilterSettings(sharpen=1))
        self.assertAlmostEqual(float(sharpened[0, 1, 2]), 0.9, places=5)

    def test_vignette_matches_native_shader_and_preserves_alpha(self):
        cp = self.cp
        frame = cp.ones((5, 5, 4), dtype=cp.float32)
        frame[..., 3] = .35
        original = frame.copy()
        expected = []
        for y in range(5):
            row = []
            for x in range(5):
                u, v = (x + .5) / 5, (y + .5) / 5
                distance = (((u - .5) * 2) ** 2 + ((v - .5) * 2) ** 2) ** .5
                amount = 1.0
                edge0, edge1 = 1.4 - amount * .9, 1.6 - amount * .3
                t = min(1.0, max(0.0, (distance - edge0) / (edge1 - edge0)))
                falloff = t * t * (3 - 2 * t)
                gain = (1 - falloff * (0.4 + 0.6 * amount)) ** 2.4
                row.append([gain, gain, gain, .35])
            expected.append(row)
        result = apply_vignette(frame, 100)
        cp.testing.assert_allclose(result, cp.asarray(expected, dtype=cp.float32), atol=1e-6)
        cp.testing.assert_array_equal(frame, original)
        self.assertAlmostEqual(float(result[2, 2, 0]), 1.0, places=6)
        self.assertLess(float(result[0, 0, 0]), float(result[2, 2, 0]))

    def test_native_exposure_matches_light_gain_and_retains_highlights(self):
        cp = self.cp
        frame = cp.array([[[.2, .8, .9, .5], [0, .5, .1, 1]]], dtype=cp.float32)
        expected = cp.power(cp.power(frame[..., :3], 2.4) * 4, 1 / 2.4)
        raised = apply_exposure(frame, 2)
        cp.testing.assert_allclose(raised[..., :3], expected, atol=1e-6)
        cp.testing.assert_array_equal(raised[..., 3], frame[..., 3])
        self.assertGreater(float(raised[0, 0, 2]), 1)
        cp.testing.assert_allclose(apply_exposure(raised, -2), frame, atol=1e-6)

    def test_native_contrast_matches_desktop_linear_light_shader(self):
        cp = self.cp
        gray = .18 ** (1 / 2.4)
        frame = cp.array([[[0, gray, 1, .5], [.2, .7, 1.5, 1]]], dtype=cp.float32)
        light = cp.power(frame[..., :3], 2.4)
        for amount in (-100, 0, 100):
            with self.subTest(amount=amount):
                expected = cp.where(
                    light > 0, .18 * cp.power(cp.maximum(light, 1e-10) / .18, 1 + amount / 100), light)
                result = apply_contrast(frame, amount)
                cp.testing.assert_allclose(result[..., :3], cp.power(expected, 1 / 2.4), atol=1e-6)
                cp.testing.assert_array_equal(result[..., 3], frame[..., 3])

    def test_cinematic_effects_stay_on_cuda_preserve_alpha_and_are_deterministic(self):
        cp = self.cp
        yy, xx = cp.mgrid[0:32, 0:32]
        rgb = cp.stack((xx / 31, yy / 31, (xx + yy) / 62), axis=2).astype(cp.float32)
        alpha = cp.full((32, 32, 1), .65, dtype=cp.float32)
        frame = cp.concatenate((rgb, alpha), axis=2)
        for ident, (_, _, _, default) in CINEMATIC_EFFECT_PARAMS.items():
            with self.subTest(effect=ident):
                result = apply_cinematic_effect(frame, ident, default, 7)
                self.assertEqual(result.shape, frame.shape)
                self.assertTrue(bool(cp.isfinite(result).all()))
                cp.testing.assert_allclose(result[..., 3], frame[..., 3], atol=1e-6)
                self.assertGreater(
                    float(cp.max(cp.abs(result[..., :3] - frame[..., :3]))), 1e-6
                )
        first = apply_cinematic_effect(frame, "concat.film-grain", 12, 7)
        again = apply_cinematic_effect(frame, "concat.film-grain", 12, 7)
        later = apply_cinematic_effect(frame, "concat.film-grain", 12, 8)
        cp.testing.assert_array_equal(first, again)
        self.assertGreater(float(cp.max(cp.abs(first[..., :3] - later[..., :3]))), 0)

    def test_scene_linear_spatial_effects_match_native_shader_sampling(self):
        cp = self.cp
        height = width = 16
        yy, xx = np.mgrid[0:height, 0:width]
        linear_rgb = np.stack((
            .05 + .9 * xx / (width - 1),
            .08 + .8 * yy / (height - 1),
            .9 - .7 * xx / (width - 1),
        ), axis=2)
        display_rgb = _to_display(linear_rgb)
        alpha = .2 + .7 * (xx + yy) / (height + width - 2)
        frame_np = np.concatenate((display_rgb, alpha[..., None]), axis=2).astype(np.float32)
        frame = cp.asarray(frame_np)
        for ident, amount in (
            ("concat.vignette", 50.0),
            ("concat.chromatic-aberration", 4.0),
            ("concat.fisheye", 50.0),
            ("concat.pixelate", 16.0),
        ):
            with self.subTest(effect=ident):
                result = apply_cinematic_effect(frame, ident, amount, 0)
                expected = _scene_linear_effect_reference(frame_np, ident, amount)
                cp.testing.assert_allclose(
                    result, cp.asarray(expected, dtype=cp.float32), rtol=0, atol=3e-5
                )

    def test_film_grain_matches_native_linear_log_probe(self):
        cp = self.cp
        encoded = float(_to_display(.18))
        frame = cp.full((8, 8, 4), encoded, dtype=cp.float32)
        frame[..., 3] = 1
        result = apply_cinematic_effect(frame, "concat.film-grain", 12.0, 0)
        actual_linear = cp.sign(result[4, 4, 0]) * cp.abs(result[4, 4, 0]) ** 2.4
        self.assertAlmostEqual(float(actual_linear), .166379, delta=1e-4)

    def test_glow_uses_linear_light_premultiplication_and_preserves_alpha(self):
        cp = self.cp
        frame = cp.full((32, 32, 4), .5, dtype=cp.float32)
        frame[..., 3] = .5
        result = apply_cinematic_effect(frame, "concat.glow", 45)
        bloom_display = (.5 ** 2.4 * .5) ** (1 / 2.4)
        screened = 1 - (1 - .5) * (1 - bloom_display)
        expected = .5 + (screened - .5) * .45
        cp.testing.assert_allclose(result[..., :3], expected, atol=2e-5)
        cp.testing.assert_array_equal(result[..., 3], frame[..., 3])

    def test_glow_does_not_miss_off_grid_highlights_or_bloom_transparent_pixels(self):
        cp = self.cp
        frame = cp.zeros((32, 32, 4), dtype=cp.float32)
        frame[..., 3] = 1
        frame[1, 1, :3] = 1
        result = apply_cinematic_effect(frame, "concat.glow", 45)
        self.assertGreater(float(result[4, 4, 0]), 0.0)
        transparent = cp.zeros((32, 32, 4), dtype=cp.float32)
        transparent[1, 1, :3] = 1
        transparent[1, 1, 3] = 0
        no_bloom = apply_cinematic_effect(transparent, "concat.glow", 45)
        self.assertEqual(float(no_bloom[4, 4, 0]), 0.0)
        cp.testing.assert_array_equal(no_bloom[..., 3], transparent[..., 3])

    def test_trilinear_identity_with_asymmetric_channels_and_strides(self):
        cp = self.cp
        lut = CubeLut.parse(identity_cube()).upload()
        frame = cp.array([[[0.13, 0.46, 0.71, 0.5], [0.9, 0.25, 0, 1]]],
                         dtype=cp.float32)[:, ::-1]
        cp.testing.assert_allclose(apply(frame, lut=lut), frame, atol=1e-6)


if __name__ == "__main__":
    unittest.main()
