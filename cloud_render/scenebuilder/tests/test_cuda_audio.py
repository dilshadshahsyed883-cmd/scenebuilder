"""Audio GPU mixer contract: CPU-only tests inject NumPy, never a production fallback."""
from __future__ import annotations

import json
import shutil
import subprocess
import tempfile
import unittest
import wave
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

try:
    import numpy as np
except ImportError:
    np = None

from cloud_render.scenebuilder.hybrid.cuda_audio import (
    FRAME_SAMPLES, add_audio_cuda, decoder_command, mixed_pcm, mux_cuda_audio,
    volume_envelope,
)


class FakeGpu:
    """NumPy API substitute used exclusively in tests without NVIDIA hardware."""
    if np is not None:
        float32 = np.float32
        float64 = np.float64
        int64 = np.int64
        interp = staticmethod(np.interp)
        maximum = staticmethod(np.maximum)
        searchsorted = staticmethod(np.searchsorted)
        where = staticmethod(np.where)
        zeros_like = staticmethod(np.zeros_like)
        ones_like = staticmethod(np.ones_like)
        zeros = staticmethod(np.zeros)
        arange = staticmethod(np.arange)
        full = staticmethod(np.full)
        clip = staticmethod(np.clip)
        asarray = staticmethod(np.asarray)
        asnumpy = staticmethod(np.asarray)


@unittest.skipUnless(np is not None and shutil.which("ffmpeg"), "FFmpeg/NumPy required")
class CudaAudioContractTests(unittest.TestCase):
    def setUp(self):
        self.folder = tempfile.TemporaryDirectory()
        self.addCleanup(self.folder.cleanup)
        self.path = Path(self.folder.name) / "tone.wav"
        with wave.open(str(self.path), "wb") as wav:
            wav.setframerate(48_000)
            wav.setnchannels(2)
            wav.setsampwidth(2)
            wav.writeframes((np.ones((48_000, 2), dtype=np.int16) * 8192).tobytes())

    def sound(self, **fields):
        values = dict(path=self.path, start=0, source_start=0., seconds=.4,
                      speed=1., stream=None, volume=.5, fade_in=0., fade_out=0.)
        values.update(fields)
        return SimpleNamespace(**values)

    def test_gain_fade_and_frame_aligned_delay(self):
        sound = self.sound(start=3, seconds=.2, fade_in=.1, fade_out=.1)
        pcm = np.frombuffer(b"".join(mixed_pcm([sound], 30, backend=FakeGpu,
                                                 block_samples=7000)), dtype="<f4")
        pcm = pcm.reshape((-1, 2))
        self.assertEqual(pcm.shape, (48_000, 2))
        self.assertTrue(np.all(pcm[:3*FRAME_SAMPLES] == 0))
        self.assertAlmostEqual(float(pcm[3*FRAME_SAMPLES, 0]), 0, places=3)
        self.assertAlmostEqual(float(pcm[3*FRAME_SAMPLES+4800, 0]), .125, delta=.003)
        self.assertAlmostEqual(float(pcm[3*FRAME_SAMPLES+9599, 0]), 0, delta=.003)
        self.assertTrue(np.all(pcm[3*FRAME_SAMPLES+9600:] == 0))

    def test_compound_window_preserves_gain_clock_across_blocks(self):
        sound = self.sound(start=1, seconds=.2, fade_in=.1,
                           compound_window=(FRAME_SAMPLES+1234, FRAME_SAMPLES+5678))
        def mix(block):
            return np.frombuffer(b"".join(mixed_pcm([sound], 30,
                backend=FakeGpu, block_samples=block)), dtype="<f4").reshape((-1, 2))
        small, large = mix(997), mix(4096)
        np.testing.assert_array_equal(small, large)
        first, last = sound.compound_window
        self.assertTrue(np.all(small[:first] == 0))
        self.assertTrue(np.all(small[last:] == 0))
        self.assertAlmostEqual(float(small[first, 0]), .125*1234/4800, delta=.002)
        self.assertAlmostEqual(float(small[last-1, 0]), .125, delta=.002)

    def test_additive_mix_is_independent_of_chunk_boundary(self):
        sound = self.sound(volume=.4)
        small = np.frombuffer(b"".join(mixed_pcm([sound, sound], 30,
                          backend=FakeGpu, block_samples=900)), dtype="<f4")
        large = np.frombuffer(b"".join(mixed_pcm([sound, sound], 30,
                          backend=FakeGpu, block_samples=4096)), dtype="<f4")
        self.assertTrue(np.array_equal(small, large))
        self.assertAlmostEqual(float(small[0]), .2, delta=.002)

    def test_ducking_keys_survive_manifest_and_mix_attack_hold_release(self):
        from cloud_render.scenebuilder.hybrid.project import _volume_keys
        curve = [(0., .8), (.1, .8), (.2, .2), (.6, .2), (.8, .8), (1., .8)]
        keys = _volume_keys({"keys": [{"property": "volume", "at": at,
                                     "value": value, "ease": [0, 0, 1, 1]}
                                    for at, value in curve]})
        sound = self.sound(seconds=1., key_start=0., key_duration=1.,
                           volume_keys=keys, volume=.8)
        small = np.frombuffer(b"".join(mixed_pcm([sound], 30,
                          backend=FakeGpu, block_samples=997)), dtype="<f4")
        large = np.frombuffer(b"".join(mixed_pcm([sound], 30,
                          backend=FakeGpu, block_samples=4096)), dtype="<f4")
        np.testing.assert_array_equal(small, large)
        pcm = small.reshape((-1, 2))
        # Source is a constant .25 signal; ducking gains are absolute.
        for time, gain in [(0., .8), (.15, .5), (.4, .2), (.7, .5), (.9, .8)]:
            self.assertAlmostEqual(float(pcm[round(time * 48000), 0]), .25 * gain, delta=.002)

    def test_long_ducking_clip_keeps_sample_clock_precision(self):
        linear = (0, 0, 1, 1)
        offset = 48_000 * 1800
        duration = 3600.
        start = offset / 48_000
        sound = self.sound(seconds=duration, key_start=0., key_duration=duration,
                           volume_keys=((0., .8, linear), (start/duration, .8, linear),
                                        ((start+.01)/duration, .2, linear), (1., .2, linear)))
        samples = np.ones((480, 2), dtype=np.float32)
        output = np.zeros_like(samples)
        add_audio_cuda(output, samples, offset, sound, FakeGpu)
        self.assertAlmostEqual(float(output[0, 0]), .8, places=5)
        self.assertAlmostEqual(float(output[240, 0]), .5, places=5)
        self.assertTrue(np.all(np.diff(output[:, 0]) < 0))

    def test_bad_source_fails_without_silent_audio_loss(self):
        sound = self.sound(path=Path(self.folder.name)/"missing.wav")
        with self.assertRaisesRegex(RuntimeError, "Audio decode failed"):
            list(mixed_pcm([sound], 30, backend=FakeGpu))

    def test_decode_keeps_pitch_preserving_tempo_and_selected_stream(self):
        cmd = decoder_command(self.sound(stream=2, speed=4.0, source_start=1.0))
        self.assertIn("0:2", cmd)
        self.assertIn("-ss", cmd)
        self.assertIn("atempo=2.000000000", " ".join(cmd))
        self.assertNotIn("amix", " ".join(cmd))

    def test_cuda_unavailable_does_not_fall_back_to_cpu_mixing(self):
        with patch("cloud_render.scenebuilder.hybrid.cuda_audio.cuda",
                   side_effect=RuntimeError("CUDA unavailable")):
            with self.assertRaisesRegex(RuntimeError, "CUDA unavailable"):
                list(mixed_pcm([self.sound()], 30))

    @unittest.skipUnless(shutil.which("ffprobe"), "ffprobe required")
    def test_video_unchanged_and_audio_aac_mux_timestamp(self):
        raw = Path(self.folder.name) / "source.h264"
        result = Path(self.folder.name) / "result.mp4"
        subprocess.run(["ffmpeg", "-hide_banner", "-nostdin", "-v", "error",
                        "-f", "lavfi", "-i", "color=c=blue:s=320x240:r=30",
                        "-frames:v", "30", "-an", "-c:v", "libx264",
                        "-preset", "ultrafast", "-bf", "0", "-pix_fmt", "yuv420p",
                        "-f", "h264", "-y", str(raw)], check=True,
                       capture_output=True, timeout=60)
        mux_cuda_audio(raw, result, [self.sound(seconds=1.)], 30, backend=FakeGpu)
        probe = subprocess.run(["ffprobe", "-v", "error", "-show_streams",
                                "-of", "json", str(result)], check=True,
                               capture_output=True, text=True, timeout=20)
        streams = json.loads(probe.stdout)["streams"]
        video = next(s for s in streams if s["codec_type"] == "video")
        audio = next(s for s in streams if s["codec_type"] == "audio")
        self.assertEqual(video["codec_name"], "h264")
        self.assertEqual(video["avg_frame_rate"], "30/1")
        self.assertEqual(video["nb_frames"], "30")
        self.assertEqual(audio["codec_name"], "aac")
        self.assertLess(abs(float(video["start_time"])-float(audio["start_time"])), 1/30)
        self.assertLess(abs(float(audio["duration"])-1), 1/30)




class TransitionSfxProjectionTests(unittest.TestCase):
    def fixture(self):
        from cloud_render.scenebuilder.hybrid.transition_sfx import TRACK, MEDIA_PREFIX, CUE_PREFIX
        return {"activeTimelineId": "active", "media": [{"id": "music", "kind": "audio"}],
                "timelines": [{"id": "other", "tracks": [], "clips": []},
                              {"id": "active", "tracks": [{"id": "music"}],
                               "clips": [{"id": "authored", "trackId": "music", "volume": .7}]}],
                "transitionSfxRender": {"track": {"id": TRACK, "visible": True, "muted": False},
                    "media": [{"id": MEDIA_PREFIX + "1", "kind": "audio",
                               "path": ".transition-sfx-v1/sfx.whoosh.wav"}],
                    "clips": [{"id": CUE_PREFIX + "1", "kind": "audio", "trackId": TRACK,
                               "mediaId": MEDIA_PREFIX + "1", "start": .8, "duration": .2, "volume": .3}]}}

    def test_projection_preserves_authored_state_and_only_changes_active_render_copy(self):
        import copy
        from cloud_render.scenebuilder.hybrid.transition_sfx import project_transition_audio
        document = self.fixture()
        before = copy.deepcopy(document)
        projected = project_transition_audio(document)
        self.assertEqual(document, before)
        self.assertNotIn("transitionSfxRender", projected)
        self.assertEqual(projected["timelines"][0], before["timelines"][0])
        self.assertEqual(projected["timelines"][1]["clips"][0], before["timelines"][1]["clips"][0])
        self.assertEqual(len(projected["timelines"][1]["clips"]), 2)
        self.assertEqual(len(projected["media"]), 2)
        self.assertEqual(project_transition_audio(projected), projected)

    def test_disabled_missing_cache_duplicate_and_collision_paths(self):
        from cloud_render.scenebuilder.hybrid.transition_sfx import project_transition_audio, TRACK
        document = self.fixture()
        document["transitionSfxEnabled"] = False
        self.assertEqual(len(project_transition_audio(document)["media"]), 1)
        document["transitionSfxEnabled"] = True
        self.assertEqual(len(project_transition_audio(document, lambda _: False)["media"]), 1)
        document["transitionSfxRender"]["media"] *= 2
        with self.assertRaisesRegex(ValueError, "media"):
            project_transition_audio(document)
        document = self.fixture()
        document["timelines"][1]["tracks"].append({"id": TRACK})
        with self.assertRaisesRegex(ValueError, "collides"):
            project_transition_audio(document)

    def test_cache_references_stay_in_project_private_sound_folder(self):
        import tempfile
        from pathlib import Path
        from cloud_render.scenebuilder.hybrid.transition_sfx import local_sfx_available
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            cache = root / ".transition-sfx-v1"
            cache.mkdir()
            (cache / "sound.wav").write_bytes(b"fixture")
            (root / "outside.wav").write_bytes(b"authored")
            self.assertTrue(local_sfx_available(root, {"path": ".transition-sfx-v1/sound.wav"}))
            for path in ("outside.wav", ".transition-sfx-v1/../outside.wav", "missing.wav"):
                with self.subTest(path=path):
                    self.assertFalse(local_sfx_available(root, {"path": path}))


if __name__ == "__main__":
    unittest.main()
