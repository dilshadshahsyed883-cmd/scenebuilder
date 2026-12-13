import ast
import inspect
import unittest
from types import SimpleNamespace
from unittest.mock import patch

from cloud_render.scenebuilder.hybrid.contract import FrameSpan, cuda
from cloud_render.scenebuilder.hybrid.project import NativeCut, Picture
from cloud_render.scenebuilder.hybrid.render import native_transition_frame, timeline_frames
from cloud_render.scenebuilder.hybrid.creative_transitions import ripple_offset
from cloud_render.scenebuilder.hybrid.transitions import (Transition, render_transition,
    PROFESSIONAL_IDS, professional_controls, NATIVE_PRESET_IDS, NATIVE_PRESET_KINDS,
    native_preset_controls, NATIVE_TRANSITIONS, TRANSITION_TIMINGS, apply_timing,
    split_transition_shutter_params, temporal_sample_weights, temporal_blend_frames)


class TransitionTimingTests(unittest.TestCase):
    def test_overlap_has_exact_outgoing_and_incoming_endpoints(self):
        transition = Transition("dissolve", FrameSpan(10, 15))
        self.assertEqual([transition.progress(i) for i in range(9, 16)],
                         [0, 0, 0.25, 0.5, 0.75, 1, 1])

    def test_single_frame_overlap_is_a_cut(self):
        transition = Transition("wipe", FrameSpan(7, 8), "up")
        self.assertEqual([transition.progress(i) for i in range(6, 9)], [0, 1, 1])

    def test_timing_curves_are_bounded_monotonic_and_endpoint_exact(self):
        for timing in TRANSITION_TIMINGS:
            with self.subTest(timing=timing):
                values = [apply_timing(timing, frame / 100) for frame in range(101)]
                self.assertEqual(values[0], 0.0)
                self.assertEqual(values[-1], 1.0)
                self.assertTrue(all(0.0 <= value <= 1.0 for value in values))
                self.assertTrue(all(a <= b for a, b in zip(values, values[1:])))
        self.assertEqual(apply_timing("easeIn", 0.5), 0.25)
        self.assertEqual(apply_timing("easeOut", 0.5), 0.75)
        self.assertEqual(apply_timing("easeInOut", 0.25), 0.125)
        self.assertEqual(apply_timing("smoothstep", 0.25), 0.15625)

    def test_optional_timing_does_not_change_the_legacy_clock(self):
        linear = Transition("dissolve", FrameSpan(10, 15))
        eased = Transition("dissolve", FrameSpan(10, 15), timing="easeIn")
        self.assertEqual(linear.progress(12), 0.5)
        self.assertEqual(eased.progress(12), 0.25)
        self.assertEqual(eased.progress(9), 0.0)
        self.assertEqual(eased.progress(14), 1.0)

    def test_packaged_fade_progress_matches_half_open_native_span(self):
        for kind in ("native-fade-black", "native-fade-white"):
            with self.subTest(kind=kind):
                transition = Transition(kind, FrameSpan(10, 14))
                self.assertEqual([transition.progress(i) for i in range(9, 16)],
                                 [0, 0, .25, .5, .75, 1, 1])

    def test_professional_ids_and_controls_use_native_cut_contract(self):
        self.assertEqual(len(PROFESSIONAL_IDS), 5)
        for ident, kind in PROFESSIONAL_IDS.items():
            self.assertEqual(NATIVE_TRANSITIONS[ident], kind)
            self.assertEqual(Transition(kind, FrameSpan(10, 14)).progress(12), .5)
        self.assertEqual(professional_controls("motion-blur-slide", {"direction": 3, "speed": 2})["direction"], 3)
        self.assertEqual(professional_controls("blur-dissolve", {})["strength"], 60.)
        self.assertEqual(professional_controls("blur-dissolve", {"strength": 0})["strength"], 0.)
        for kind, controls in (("cross-dissolve", {"softness": 1}), ("motion-blur-slide", {"direction": 1.5}),
                               ("blur-dissolve", {"softness": 5}), ("dip-to-color", {"dip_red": -1})):
            with self.subTest(kind=kind), self.assertRaises(ValueError):
                Transition(kind, FrameSpan(10, 14), params=tuple(controls.items()))

    def test_remotion_inspired_package_controls_are_bounded(self):
        self.assertEqual(len(NATIVE_PRESET_IDS), 5)
        for ident, kind in NATIVE_PRESET_IDS.items():
            self.assertEqual(NATIVE_TRANSITIONS[ident], kind)
            self.assertEqual(Transition(kind, FrameSpan(10, 14)).progress(12), .5)
        self.assertEqual(native_preset_controls("iris", {})["softness"], 15.)
        self.assertEqual(native_preset_controls("film-burn", {})["strength"], 70.)
        invalid = (
            ("cube", {"softness": 10}),
            ("iris", {"softness": 101}),
            ("film-burn", {"heat": -1}),
            ("light-leak-transition", {"warmth": float("nan")}),
            ("zoom-blur-transition", {"strength": 101}),
        )
        for kind, params in invalid:
            with self.subTest(kind=kind), self.assertRaises(ValueError):
                Transition(kind, FrameSpan(10, 14), params=tuple(params.items()))

    def test_ripple_controls_are_registered_and_bounded(self):
        self.assertEqual(NATIVE_TRANSITIONS["concat.ripple"], "ripple")
        transition = Transition(
            "ripple", FrameSpan(10, 14),
            params=(("amplitude", 42.), ("frequency", 7.), ("decay", 2.)),
        )
        self.assertEqual(transition.progress(12), .5)
        with self.assertRaises(ValueError):
            Transition("ripple", FrameSpan(10, 14), params=(("amplitude", 65.),))
        with self.assertRaises(ValueError):
            Transition("page-curl", FrameSpan(10, 14), params=(("amplitude", 20.),))

    def test_temporal_shutter_is_opt_in_and_bounded(self):
        default = Transition("dissolve", FrameSpan(10, 15))
        self.assertEqual(default.shutter_angle, 0.0)
        self.assertEqual(default.shutter_samples, 16)
        enabled = Transition("dissolve", FrameSpan(10, 15),
                             shutter_angle=180, shutter_samples=16)
        self.assertEqual((enabled.shutter_angle, enabled.shutter_samples), (180, 16))
        for angle in (-1, 360.1, float("nan"), float("inf"), True):
            with self.subTest(angle=angle), self.assertRaises(ValueError):
                Transition("dissolve", FrameSpan(10, 15), shutter_angle=angle)
        for samples in (1, 17, 2.5, True):
            with self.subTest(samples=samples), self.assertRaises(ValueError):
                Transition("dissolve", FrameSpan(10, 15), shutter_samples=samples)

    def test_shutter_params_are_separated_from_effect_controls(self):
        params, angle, samples = split_transition_shutter_params({
            "softness": 2.0, "shutter_angle": 180, "shutter_samples": 12,
        })
        self.assertEqual(params, {"softness": 2.0})
        self.assertEqual((angle, samples), (180.0, 12))
        for value in ({"shutter_angle": -1}, {"shutter_angle": 361},
                      {"shutter_samples": 1}, {"shutter_samples": 8.5}):
            with self.subTest(value=value), self.assertRaises(ValueError):
                split_transition_shutter_params(value)

    def test_temporal_sample_weights_are_symmetric_bounded_and_sample_count_aware(self):
        disabled = temporal_sample_weights(10, 0, 8, 30)
        self.assertEqual(disabled, ((10, 1.0),))
        coarse = temporal_sample_weights(10, 180, 2, 30)
        fine = temporal_sample_weights(10, 180, 8, 30)
        for weights in (coarse, fine):
            self.assertLessEqual(len(weights), 3)
            self.assertEqual({frame for frame, _ in weights}, {9, 10, 11})
            self.assertAlmostEqual(sum(weight for _, weight in weights), 1.0)
            self.assertAlmostEqual(weights[0][1], weights[-1][1])
        self.assertNotEqual(coarse, fine)
        at_start = temporal_sample_weights(0, 360, 16, 30)
        self.assertEqual({frame for frame, _ in at_start}, {0, 1})
        self.assertEqual(temporal_sample_weights(0, 360, 8, 1), ((0, 1.0),))

    def test_temporal_shutter_samples_include_hyperframes_at_each_sample(self):
        tree = ast.parse(inspect.getsource(timeline_frames))
        timeline = next(node for node in tree.body
                        if isinstance(node, ast.FunctionDef) and node.name == "timeline_frames")
        temporal = next(node for node in timeline.body
                        if isinstance(node, ast.FunctionDef) and node.name == "temporal_blur_scope")
        self.assertIn("hyperframes", [argument.arg for argument in temporal.args.args])

        sample_calls = [
            node for node in ast.walk(temporal)
            if isinstance(node, ast.Call) and isinstance(node.func, ast.Name)
            and node.func.id == "render_scope"
        ]
        self.assertTrue(any(
            any(keyword.arg == "hyperframes"
                and isinstance(keyword.value, ast.Name)
                and keyword.value.id == "hyperframes"
                for keyword in call.keywords)
            for call in sample_calls
        ), "temporal sample frames must include HyperFrames at their own sample time")

        shutter_calls = [
            node for node in ast.walk(timeline)
            if isinstance(node, ast.Call) and isinstance(node.func, ast.Name)
            and node.func.id == "temporal_blur_scope"
        ]
        self.assertTrue(any(
            any(keyword.arg == "hyperframes"
                and isinstance(keyword.value, ast.Name)
                and keyword.value.id == "hyperframes"
                for keyword in call.keywords)
            for call in shutter_calls
        ), "render_scope must forward HyperFrames into temporal shutter sampling")

    def test_ripple_reference_offsets_are_bounded_and_endpoint_exact(self):
        self.assertEqual(ripple_offset(.8, .5, 0., 1920, 1080), (0.0, 0.0))
        self.assertEqual(ripple_offset(.8, .5, 1., 1920, 1080), (0.0, 0.0))
        dx, dy = ripple_offset(.8, .5, .5, 1920, 1080)
        self.assertGreater(abs(dx) + abs(dy), 0.0)
        self.assertLess(abs(dx), .01)
        self.assertEqual(dy, 0.0)

    def test_native_stage_composites_both_stacks_and_holds_the_outgoing_source(self):
        outgoing = Picture("old", "image", None, FrameSpan(0, 10), 0., 1., {})
        incoming = Picture("new", "image", None, FrameSpan(10, 20), 0., 1., {})
        cut = NativeCut(0, Transition("native-fade-white", FrameSpan(8, 14)),
                        outgoing, incoming, True)
        with (
            patch("cloud_render.scenebuilder.hybrid.render.picture", side_effect=["old", "new"]) as picture,
            patch("cloud_render.scenebuilder.hybrid.render.composite", side_effect=["from", "to"]) as composite,
            patch("cloud_render.scenebuilder.hybrid.render.render_transition") as combine,
        ):
            result = native_transition_frame("sources", ["lower"], cut, 11)
        self.assertIs(result, combine.return_value)
        self.assertEqual(picture.call_args_list[0].args, ("sources", outgoing, 9))
        self.assertEqual(picture.call_args_list[0].kwargs, {"tail": True, "placement_index": 10})
        self.assertEqual(picture.call_args_list[1].args, ("sources", incoming, 11))
        self.assertEqual(picture.call_args_list[1].kwargs, {"force_opacity": True})
        old_layers, new_layers = [call.args[0] for call in composite.call_args_list]
        self.assertEqual(old_layers[0], "lower")
        self.assertEqual(old_layers[1].texture, "old")
        self.assertEqual(new_layers[:2], old_layers)
        self.assertEqual(new_layers[2].texture, "new")
        combine.assert_called_once_with("from", "to", cut.transition, 11)

    def test_invalid_parameters_fail_before_cuda(self):
        with self.assertRaises(ValueError):
            Transition("crossfade?", FrameSpan(0, 2))
        with self.assertRaises(ValueError):
            Transition("slide", FrameSpan(0, 2), "diagonal")
        with self.assertRaises(TypeError):
            Transition("fade", (0, 2))
        with self.assertRaises(ValueError):
            Transition("fade", FrameSpan(0, 2), timing="bounce-unknown")
        with self.assertRaises(ValueError):
            Transition("fade", FrameSpan(0, 2), timing={"unknown": True})
        with self.assertRaises(ValueError):
            apply_timing([], 0.5)
        for invalid in (-1, 1.5, True):
            with self.subTest(frame=invalid), self.assertRaises(ValueError):
                Transition("zoom", FrameSpan(0, 3)).progress(invalid)


class TransitionGpuTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        try:
            cls.cp = cuda()
        except RuntimeError as error:
            raise unittest.SkipTest(str(error)) from error

    def setUp(self):
        cp = self.cp
        self.a = cp.zeros((4, 4, 4), dtype=cp.float32)
        self.b = cp.zeros_like(self.a)
        self.a[:, :, 0] = 1
        self.b[:, :, 2] = 1
        self.a[:, :, 3] = self.b[:, :, 3] = 1

    def render_middle(self, kind, direction="left"):
        return render_transition(self.a, self.b, Transition(kind, FrameSpan(7, 12),
                                                             direction), 9)

    def test_dissolve_handles_transparent_incoming_and_preserves_endpoints(self):
        cp = self.cp
        self.b[:, :, 3] = 0
        transition = Transition("dissolve", FrameSpan(7, 12))
        self.assertIs(render_transition(self.a, self.b, transition, 7), self.a)
        self.assertIs(render_transition(self.a, self.b, transition, 11), self.b)
        cp.testing.assert_allclose(self.render_middle("dissolve")[0, 0],
                                   cp.asarray([1, 0, 0, 0.5]), atol=1e-6)

    def test_professional_endpoints_and_pure_dissolve(self):
        cp = self.cp
        for kind in PROFESSIONAL_IDS.values():
            transition = Transition(kind, FrameSpan(10, 14))
            self.assertIs(render_transition(self.a, self.b, transition, 10), self.a)
            self.assertIs(render_transition(self.a, self.b, transition, 14), self.b)
            frame = render_transition(self.a, self.b, transition, 12)
            self.assertEqual(frame.shape, self.a.shape)
            self.assertTrue(bool(cp.isfinite(frame).all()))
        dissolve = Transition("cross-dissolve", FrameSpan(10, 14))
        cp.testing.assert_allclose(render_transition(self.a, self.b, dissolve, 12)[0, 0],
                                   cp.asarray([.5, 0, .5, 1]), atol=1e-6)
        eased = Transition("cross-dissolve", FrameSpan(10, 14), timing="easeIn")
        cp.testing.assert_allclose(render_transition(self.a, self.b, eased, 12)[0, 0],
                                   cp.asarray([.75, 0, .25, 1]), atol=1e-6)
        dip = Transition("dip-to-color", FrameSpan(10, 14), params=(("dip_green", 1.),))
        cp.testing.assert_allclose(render_transition(self.a, self.b, dip, 12)[0, 0],
                                   cp.asarray([0, 1, 0, 1]), atol=1e-6)
        slide = Transition("motion-blur-slide", FrameSpan(10, 14), params=(("direction", 1.),))
        frame = render_transition(self.a, self.b, slide, 12)
        self.assertGreater(float(frame[0, 0, 2]), float(frame[0, 0, 0]))
        self.assertGreater(float(frame[0, -1, 0]), float(frame[0, -1, 2]))

    def test_remotion_inspired_presets_render_on_cuda_with_exact_endpoints(self):
        cp = self.cp
        for kind in NATIVE_PRESET_KINDS:
            with self.subTest(kind=kind):
                transition = Transition(kind, FrameSpan(10, 14))
                self.assertIs(render_transition(self.a, self.b, transition, 10), self.a)
                self.assertIs(render_transition(self.a, self.b, transition, 14), self.b)
                frame = render_transition(self.a, self.b, transition, 12)
                self.assertEqual(frame.shape, self.a.shape)
                self.assertTrue(bool(cp.isfinite(frame).all()))
        iris = render_transition(self.a, self.b,
            Transition("iris", FrameSpan(10, 14)), 12)
        self.assertGreater(float(iris[1, 1, 2]), float(iris[1, 1, 0]))
        self.assertGreater(float(iris[0, 0, 0]), float(iris[0, 0, 2]))

    def test_temporal_blend_is_alpha_aware_and_cuda_resident(self):
        cp = self.cp
        outgoing = cp.empty((4, 4, 4), dtype=cp.float32)
        incoming = cp.empty_like(outgoing)
        outgoing[:] = cp.asarray([1., 0., 0., .5])
        incoming[:] = cp.asarray([0., 0., 1., 1.])
        frame = temporal_blend_frames(((outgoing, .5), (incoming, .5)))
        cp.testing.assert_allclose(frame[0, 0],
                                   cp.asarray([1/3, 0., 2/3, .75]), atol=1e-6)
        self.assertTrue(bool(cp.isfinite(frame).all()))

    def test_ripple_distorts_the_outgoing_surface_and_preserves_endpoints(self):
        cp = self.cp
        height, width = 64, 96
        y, x = cp.mgrid[0:height, 0:width]
        outgoing = cp.empty((height, width, 4), dtype=cp.float32)
        outgoing[..., 0] = x / (width - 1)
        outgoing[..., 1] = y / (height - 1)
        outgoing[..., 2] = .1
        outgoing[..., 3] = 1
        incoming = cp.empty_like(outgoing)
        incoming[:] = cp.asarray([.1, .2, .9, 1.], dtype=cp.float32)
        transition = Transition("ripple", FrameSpan(10, 14))
        self.assertIs(render_transition(outgoing, incoming, transition, 10), outgoing)
        self.assertIs(render_transition(outgoing, incoming, transition, 14), incoming)
        frame = render_transition(outgoing, incoming, transition, 12)
        unwarped = outgoing * .5 + incoming * .5
        self.assertGreater(float(cp.max(cp.abs(frame - unwarped)).get()), 1e-4)
        self.assertTrue(bool(cp.isfinite(frame).all()))

    def test_fade_middle_is_black(self):
        cp = self.cp
        cp.testing.assert_allclose(self.render_middle("fade")[0, 0],
                                   cp.asarray([0, 0, 0, 1]), atol=1e-6)

    def test_packaged_fades_match_native_display_mix_and_preserve_stage_alpha(self):
        cp = self.cp
        self.a[:] = cp.asarray([.25, .5, .75, .25])
        self.b[:] = cp.asarray([.5, .25, .75, .75])
        for kind, targets in (
            ("native-fade-black", ([.125, .25, .375, .25], [0, 0, 0, .75],
                                   [.25, .125, .375, .75])),
            ("native-fade-white", ([.625, .75, .875, .25], [1, 1, 1, .75],
                                   [.75, .625, .875, .75])),
        ):
            transition = Transition(kind, FrameSpan(8, 12))
            for frame, target in zip(range(9, 12), targets):
                with self.subTest(kind=kind, frame=frame):
                    actual = render_transition(self.a, self.b, transition, frame)
                    cp.testing.assert_allclose(actual[0, 0], cp.asarray(target), atol=1e-6)

    def test_wipe_and_slide_enter_from_the_correct_edge(self):
        for kind in ("wipe", "slide"):
            for direction, outgoing_pos, incoming_pos in (
                ("left", (0, 0), (0, 3)), ("right", (0, 3), (0, 0)),
                ("up", (0, 0), (3, 0)), ("down", (3, 0), (0, 0)),
            ):
                with self.subTest(kind=kind, direction=direction):
                    frame = self.render_middle(kind, direction)
                    self.assertEqual(frame[outgoing_pos].get().tolist(), [1, 0, 0, 1])
                    self.assertEqual(frame[incoming_pos].get().tolist(), [0, 0, 1, 1])
        self.a[0, 2] = self.cp.asarray([0, 1, 0, 1])
        self.assertEqual(self.render_middle("slide")[0, 0].get().tolist(), [0, 1, 0, 1])

    def test_zoom_resamples_before_blending(self):
        cp = self.cp
        self.a[:] = 0
        self.b[:] = 0
        self.a[0, 0] = cp.asarray([1, 0, 0, 1])
        dissolve = self.render_middle("dissolve")
        zoom = self.render_middle("zoom")
        self.assertEqual(float(dissolve[0, 0, 3]), 0.5)
        self.assertGreater(float(zoom[0, 0, 3]), 0)
        self.assertLess(float(zoom[0, 0, 3]), 0.5)
