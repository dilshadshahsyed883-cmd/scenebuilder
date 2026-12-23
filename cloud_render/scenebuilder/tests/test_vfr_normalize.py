import json
import shutil
import subprocess
from fractions import Fraction

import pytest

from cloud_render.scenebuilder.hybrid.render import Sources, invoke


@pytest.mark.skipif(not shutil.which("ffmpeg") or not shutil.which("ffprobe"),
                    reason="FFmpeg and FFprobe required")
def test_vfr_source_is_normalized_to_cfr(tmp_path):
    source = tmp_path / "vfr.mp4"
    subprocess.run(["ffmpeg", "-v", "error", "-y", "-f", "lavfi",
                    "-i", "color=red:s=320x180:r=30:d=2",
                    "-c:v", "libx264", "-pix_fmt", "yuv420p", str(source)],
                   check=True)
    sources = Sources(tmp_path)
    normalized = sources.normalized_video(source, Fraction(30, 1))
    assert normalized.is_file()
    stream = json.loads(invoke(
        ["ffprobe", "-v", "error", "-select_streams", "v:0",
         "-show_entries", "stream=avg_frame_rate,r_frame_rate",
         "-of", "json", str(normalized)], timeout=30))["streams"][0]
    assert Fraction(stream["avg_frame_rate"]) == Fraction(stream["r_frame_rate"])
    # Second call reuses the cached normalization.
    assert sources.normalized_video(source, Fraction(30, 1)) == normalized
