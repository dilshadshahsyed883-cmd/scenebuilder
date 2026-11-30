import os
import unittest

from cloud_render.scenebuilder.hybrid.adjust import ADJUST, BOUNDS, parse_adjust, apply_adjust
from cloud_render.scenebuilder.hybrid.captions import CaptionRenderer, CaptionStyle, Cue
from cloud_render.scenebuilder.hybrid.contract import FrameRate, cuda
from cloud_render.scenebuilder.hybrid.project import filters_for, _caption


class NativeAdjustContractTests(unittest.TestCase):
    def test_all_native_controls_and_keyframes(self):
        effect={"id":ADJUST,"params":{k:v[2] for k,v in BOUNDS.items()},
                "keys":{"brightness":[{"at":0,"value":0},{"at":1,"value":50}]}}
        effect["params"].update({"gain.x":.2,"gain.m":.3,"red.0.x":0,"red.0.y":0,
                                "red.1.x":.5,"red.1.y":.7,"red.2.x":1,"red.2.y":1})
        settings,=filters_for({"id":"a","videoEffects":[effect]},0,2)
        self.assertAlmostEqual(settings.at_frame(30)["brightness"],25)
        self.assertAlmostEqual(settings.at_frame(60)["brightness"],50)
        self.assertEqual(len(settings.curves["red"]),3)

    def test_fail_closed_invalid_parameters(self):
        for bad in ({"unknown":1},{"temperature":100},{"gain.x":1,"gain.y":1},
                    {"luma.0.x":0},{"brightness":float("nan")},
                    {"red.0.x":0,"red.0.y":0,"red.1.x":0,"red.1.y":1}):
            with self.subTest(bad=bad),self.assertRaises(ValueError):
                parse_adjust({"params":bad},0,1)
        with self.assertRaises(ValueError):
            parse_adjust({"keys":{"red.0.x":[{"at":0,"value":.5}]}},0,1)

    def test_title_parser_routes_native_motion_and_style(self):
        clip={"id":"title","start":0,"duration":2,
              "text":{"content":"Heading","fontFamily":"Hanken Grotesk",
                      "fontWeight":600,"align":"left","lineHeight":1.5},
              "offsetY":.2,"scale":1.2,
              "keys":[{"property":"opacity","at":0,"value":0},
                      {"property":"opacity","at":1,"value":1}]}
        cue,style=_caption(clip,0,60,1,2)
        self.assertEqual(style.align,"left")
        self.assertEqual(style.line_height,1.5)
        renderer=CaptionRenderer([cue],style)
        transform=renderer._motion_transform(30)
        self.assertAlmostEqual(transform.opacity,.5)
        self.assertAlmostEqual(transform.scale,1.2)
        self.assertAlmostEqual(transform.pan_y,.2)
        clip["keys"][1]["value"]=2
        with self.assertRaises(ValueError):
            _caption(clip,0,60,1,2)


class NativeAdjustCudaTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        try: cls.cp=cuda()
        except RuntimeError as error:
            if os.getenv("CONCAT_REQUIRE_CUDA")=="1": raise
            raise unittest.SkipTest(str(error)) from error

    def test_native_defaults_and_brightness(self):
        cp=self.cp
        frame=cp.full((4,4,4),.25,dtype=cp.float32)
        original=frame.copy()
        self.assertIs(apply_adjust(frame,parse_adjust({},0,1),0),frame)
        out=apply_adjust(frame,parse_adjust({"params":{"brightness":20}},0,1),0)
        cp.testing.assert_allclose(out[...,:3],.35,atol=1e-6)
        cp.testing.assert_array_equal(out[...,3],frame[...,3])
        cp.testing.assert_array_equal(frame,original)

    def test_all_adjustments_combined_are_finite_and_preserve_alpha(self):
        cp=self.cp
        frame=cp.linspace(.05,.9,8*8*4,dtype=cp.float32).reshape(8,8,4)
        params={"temperature":7200,"tint":10,"brightness":12,"contrast":15,"exposure":.5,
                "saturation":-20,"highlights":10,"shadows":-10,"whites":15,"blacks":-10,
                "sharpen":10,"fade":20,"vignette":15,"lift.x":.2,"gamma.y":.3,"gain.m":.1,
                "luma.0.x":0,"luma.0.y":0,"luma.1.x":.5,"luma.1.y":.65,
                "luma.2.x":1,"luma.2.y":1}
        out=apply_adjust(frame,parse_adjust({"params":params},0,1),0)
        self.assertTrue(bool(cp.isfinite(out).all()))
        cp.testing.assert_array_equal(out[...,3],frame[...,3])
        self.assertGreater(float(cp.abs(out[...,:3]-frame[...,:3]).max()),.01)

    def test_picture_stretch_axes_rotate_with_picture_and_preserve_alpha(self):
        from cloud_render.scenebuilder.hybrid.animations import Transform, apply_transform
        cp = self.cp
        frame = cp.zeros((13, 13, 4), dtype=cp.float32)
        frame[5:8, 5:8] = cp.asarray([.8, .3, .1, 1], dtype=cp.float32)
        original = frame.copy()
        wide = apply_transform(frame, Transform(stretch_x=2, stretch_y=1))
        rotated = apply_transform(frame, Transform(stretch_x=2, stretch_y=1,
                                                    rotation_degrees=90))
        cp.testing.assert_allclose(rotated, cp.rot90(wide, -1), atol=1e-5)
        self.assertGreater(float(wide[6, 9, 3]), 0)
        self.assertEqual(float(wide[9, 6, 3]), 0)
        self.assertGreater(float(rotated[9, 6, 3]), 0)
        self.assertEqual(float(rotated[6, 9, 3]), 0)
        cp.testing.assert_array_equal(frame, original)
        cp.testing.assert_allclose(wide[6, 6], frame[6, 6], atol=1e-6)

    def test_crop_removes_source_edges_before_fitting(self):
        from cloud_render.scenebuilder.hybrid.render import crop_source, cropped_size
        cp = self.cp
        source = cp.arange(8*10*4, dtype=cp.float32).reshape(8,10,4)
        crop = (.2, .25, .3, .125)
        cropped = crop_source(source, crop)
        self.assertEqual(cropped_size((10, 8), crop), (5, 5))
        cp.testing.assert_array_equal(cropped, source[2:7, 2:7])
        cropped[...] = 0
        self.assertNotEqual(float(source[2, 2, 0]), 0)

    def test_all_native_blend_modes_and_transparent_backdrop(self):
        from cloud_render.scenebuilder.hybrid.compositor import Layer, composite
        cp = self.cp
        foreground = cp.asarray([[[.8, .2, .4, .5]]], dtype=cp.float32)
        base = (.5, .6, .2, 1)
        expected = {
            "normal": (.65, .4, .3),
            "multiply": (.45, .36, .14),
            "screen": (.7, .64, .36),
            "add": (.75, .7, .4),
            "lighten": (.65, .6, .3),
            "darken": (.5, .4, .2),
        }
        for mode, rgb in expected.items():
            with self.subTest(mode=mode):
                out = composite([Layer(foreground, blend=mode)], width=1, height=1,
                                background=base)
                cp.testing.assert_allclose(out[0, 0], cp.asarray([*rgb, 1]), atol=1e-6)
                transparent = composite([Layer(foreground, blend=mode)], width=1, height=1)
                cp.testing.assert_allclose(transparent, foreground, atol=1e-6)
        out = composite([Layer(foreground, opacity=.5, blend="multiply")],
                        width=1, height=1, background=(.5,.6,.2,.5))
        # Source-only, overlap, and backdrop-only regions all contribute.
        cp.testing.assert_allclose(out[0, 0], cp.asarray([.54,.424,.216,.625]), atol=1e-6)

    def test_animated_title_uses_existing_cuda_transform(self):
        cp=self.cp
        frame=cp.zeros((180,320,4),dtype=cp.float32)
        frame[...,3]=1
        cue=Cue(1,0,2000,"Hello")
        constants=(("opacity",1.),("scale",1.),("pan_x",0.),("pan_y",0.),("rotation_degrees",0.))
        keys=(("opacity",((0.,0.,None),(1.,1.,None))),)
        style=CaptionStyle(font_size=20,anchor=(.5,.5),background=(0,0,0,0),
                           padding=0,margin=0,motion=(constants,keys,0,60))
        renderer=CaptionRenderer([cue],style)
        cp.testing.assert_array_equal(renderer.apply(frame,0,FrameRate(30)),frame)
        self.assertGreater(float(renderer.apply(frame,30,FrameRate(30))[...,:3].max()),0)
