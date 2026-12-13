"""Source/contract and CUDA acceptance coverage for the native counterparts."""
import unittest
from scenebuilder.hybrid.contract import FrameSpan, cuda
from scenebuilder.hybrid.transitions import NATIVE_TRANSITIONS, Transition, render_transition
from scenebuilder.hybrid.presentation_transitions import PRESENTATION_KINDS

class PresentationContracts(unittest.TestCase):
    def test_registered_native_presentations_preserve_timing_and_reject_unknown_controls(self):
        for kind in PRESENTATION_KINDS:
            self.assertEqual(NATIVE_TRANSITIONS['concat.'+kind],kind)
            transition=Transition(kind,FrameSpan(10,20))
            self.assertEqual(transition.progress(10),0)
            self.assertEqual(transition.progress(20),1)
            with self.assertRaises(ValueError):
                Transition(kind,FrameSpan(10,20),params=(('unknown',1),))

    def test_cuda_presentations_keep_inputs_endpoints_alpha_and_scene_linear_range(self):
        try:
            cp=cuda()
        except (RuntimeError,ImportError) as error:
            import os
            if os.environ.get('CONCAT_REQUIRE_CUDA')=='1':raise
            self.skipTest(str(error))
        a=cp.zeros((17,31,4),dtype=cp.float32);a[:,:,0]=2.0;a[:,:,3]=.5
        b=cp.zeros_like(a);b[:,:,2]=1.5;b[:,:,3]=.8
        original_a=a.copy();original_b=b.copy()
        for kind in PRESENTATION_KINDS:
            transition=Transition(kind,FrameSpan(0,20))
            self.assertIs(render_transition(a,b,transition,0),a)
            self.assertIs(render_transition(a,b,transition,20),b)
            result=render_transition(a,b,transition,7)
            self.assertTrue(bool(cp.all(cp.isfinite(result))))
            self.assertTrue(bool(cp.all((result[:,:,3]>=0)&(result[:,:,3]<=1))))
            self.assertTrue(bool(cp.any(result[:,:,:3]>1)))
            yy,xx=cp.indices((17,31),dtype=cp.float32)
            ramp_a=a.copy();ramp_b=b.copy()
            ramp_a[:,:,0]=xx/15.0;ramp_b[:,:,2]=yy/8.0
            spatial=render_transition(ramp_a,ramp_b,transition,7)
            p=transition.progress(7);alpha=.5*(1-p)+.8*p
            flat=(ramp_a[:,:,:3]*.5*(1-p)+ramp_b[:,:,:3]*.8*p)/alpha
            self.assertGreater(float(cp.max(cp.abs(spatial[:,:,:3]-flat))),1e-4)
        cp.testing.assert_array_equal(a,original_a)
        cp.testing.assert_array_equal(b,original_b)
