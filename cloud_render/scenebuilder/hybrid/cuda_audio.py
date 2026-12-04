"""Bounded CUDA audio summing for the hybrid renderer.

FFmpeg decodes and pitch-preserving retimes each source to 48 kHz stereo PCM.
CuPy mixes gain, sample-accurate timeline offsets and fades on the GPU.
FFmpeg then limits/encodes AAC: NVENC is a video-only encoder.
"""
from __future__ import annotations

from contextlib import ExitStack
from dataclasses import replace
from math import ceil
import subprocess
import tempfile

from .contract import cuda

SAMPLE_RATE = 48_000
CHANNELS = 2
SAMPLE_BYTES = 4
BLOCK_SAMPLES = 96_000
FRAME_SAMPLES = SAMPLE_RATE // 30


def tempo(speed):
    """Keep legacy FFmpeg atempo factors (which preserve audio pitch)."""
    factors = []
    while speed < 0.5:
        factors.append(0.5)
        speed *= 2
    while speed > 2:
        factors.append(2)
        speed /= 2
    return ",".join(f"atempo={factor:.9f}" for factor in (*factors, speed))


def start_sample(sound):
    """Standalone audio uses its exact sample offset; video handles remain frame-aligned."""
    exact = getattr(sound, "start_sample", None)
    return sound.start * FRAME_SAMPLES if exact is None else exact


def decoder_command(sound):
    """Return a PCM-only decode/retime pipeline, with no CPU mixing."""
    stream = "0:a:0" if sound.stream is None else f"0:{int(sound.stream)}"
    # atempo has a minimum analysis window; bypass unity speed to preserve
    # even very short unretimed transients.
    # Native audio clamps playback speed independently of picture speed.
    # Apply the same bound to both the trim and tempo filters.
    speed = min(16.0, max(0.0625, sound.speed))
    retime = "" if speed == 1.0 else tempo(speed) + ","
    filt = (f"atrim=duration={sound.seconds * speed:.9f},"
            f"asetpts=PTS-STARTPTS,{retime}"
            "aresample=48000,aformat=channel_layouts=stereo")
    chain = getattr(sound, "filter_chain", "")
    if chain:
        filt += "," + chain + ",aresample=48000,aformat=channel_layouts=stereo"
    return ["ffmpeg", "-hide_banner", "-nostdin", "-v", "error",
            "-ss", f"{sound.source_start:.9f}", "-i", str(sound.path),
            "-map", stream, "-filter:a", filt,
            "-ac", str(CHANNELS), "-ar", str(SAMPLE_RATE),
            "-f", "f32le", "-c:a", "pcm_f32le", "pipe:1"]


def speed_pieces(sound):
    """Same bounded piece count and integrated source positions as native audio_pieces."""
    from .project import speed_consumed
    points = sound.speed_curve
    count = min(400, max(8, ceil(sound.seconds / .1)))
    samples = round(sound.seconds * SAMPLE_RATE)
    for i in range(count):
        left, right = round(i*samples/count), round((i+1)*samples/count)
        if right <= left:
            continue
        x0, x1 = left/samples, right/samples
        consumed = speed_consumed(points, x0)
        mean = (speed_consumed(points, x1)-consumed)/(x1-x0)
        yield replace(sound, source_start=sound.source_start + consumed*sound.seconds,
                      seconds=(right-left)/SAMPLE_RATE, speed=min(16.0, max(.0625, mean)),
                      speed_curve=())


class CurvedSource:
    """Decode one bounded native tempo piece at a time; preserve outer gain/fades."""
    def __init__(self, sound):
        self.sound = sound
        self.start = start_sample(sound)
        self.end = self.start + round(sound.seconds*SAMPLE_RATE)
        self.pieces = iter(speed_pieces(sound))
        self.current = None
        self.remaining = 0

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.close()

    def close(self):
        if self.current is not None:
            self.current.close()
            self.current = None

    def read(self, count):
        chunks = []
        while count:
            if self.current is None:
                piece = next(self.pieces, None)
                if piece is None:
                    break
                self.current = DecodedSource(piece)
                self.remaining = round(piece.seconds*SAMPLE_RATE)
            take = min(count, self.remaining)
            data = self.current.read(take)
            # atempo can yield a few fewer samples; do not shift later pieces.
            chunks.append(data.ljust(take*CHANNELS*SAMPLE_BYTES, b"\0"))
            count -= take
            self.remaining -= take
            if not self.remaining:
                self.close()
        return b"".join(chunks)


class DecodedSource:
    """Lazily stream one source; never materialize a full soundtrack in RAM."""
    def __init__(self, sound):
        self.sound = sound
        self.start = start_sample(sound)
        self.end = self.start + round(sound.seconds * SAMPLE_RATE)
        self.proc = None
        self.errors = None
        self.eof = False

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.close()

    def close(self):
        if self.proc is not None:
            if self.proc.poll() is None:
                self.proc.kill()
                self.proc.wait(timeout=5)
            if self.proc.stdout is not None:
                self.proc.stdout.close()
            self.proc = None
        if self.errors is not None:
            self.errors.close()
            self.errors = None

    def read(self, sample_count):
        if self.eof or not sample_count:
            return b""
        if self.proc is None:
            self.errors = tempfile.TemporaryFile()
            try:
                self.proc = subprocess.Popen(decoder_command(self.sound),
                                             stdout=subprocess.PIPE, stderr=self.errors)
            except BaseException:
                self.errors.close()
                self.errors = None
                raise
        data = self.proc.stdout.read(sample_count * CHANNELS * SAMPLE_BYTES)
        if len(data) % (CHANNELS * SAMPLE_BYTES):
            raise RuntimeError(f"Audio decoder returned an incomplete stereo sample: {self.sound.path}")
        if len(data) < sample_count * CHANNELS * SAMPLE_BYTES:
            self.eof = True
            code = self.proc.wait(timeout=30)
            if code:
                self.errors.seek(0)
                detail = self.errors.read(1800).decode("utf-8", "replace")
                raise RuntimeError(f"Audio decode failed for {self.sound.path}: {detail.strip()}")
        return data


def volume_envelope(indices, sound, xp):
    points = getattr(sound, "volume_keys", ())
    if not points:
        return xp.full(indices.shape, sound.volume, dtype=xp.float32)
    times = xp.asarray([p[0] for p in points], dtype=xp.float64)
    values = xp.asarray([p[1] for p in points], dtype=xp.float64)
    # Subtract the two timeline origins before adding the local clock. The
    # local clock is float64 for keyed audio, retaining individual samples
    # on long projects and across arbitrary CUDA block boundaries.
    fraction = xp.clip((indices + (start_sample(sound) / SAMPLE_RATE - sound.key_start)) / sound.key_duration, 0, 1)
    if all(tuple(p[2]) == (0, 0, 1, 1) for p in points):
        # Generated ducking uses linear ramps; avoid the per-sample Bezier
        # search and its temporary arrays for this common case.
        return xp.maximum(0, xp.interp(fraction, times, values)).astype(xp.float32)
    curves = xp.asarray([p[2] for p in points], dtype=xp.float64)
    right = xp.searchsorted(times, fraction, side="right")
    a = xp.clip(right - 1, 0, len(points) - 1)
    b = xp.clip(right, 0, len(points) - 1)
    width = times[b] - times[a]
    weight = xp.clip((fraction - times[a]) / xp.where(width > 0, width, 1), 0, 1)
    x1, y1, x2, y2 = curves[b].T
    x1, x2 = xp.clip(x1, 0, 1), xp.clip(x2, 0, 1)
    lo, hi = xp.zeros_like(weight), xp.ones_like(weight)
    for _ in range(18):
        t = (lo + hi) / 2
        inv = 1 - t
        x = 3 * inv * inv * t * x1 + 3 * inv * t * t * x2 + t * t * t
        lo, hi = xp.where(x < weight, t, lo), xp.where(x < weight, hi, t)
    t = (lo + hi) / 2
    inv = 1 - t
    eased = 3 * inv * inv * t * y1 + 3 * inv * t * t * y2 + t * t * t
    linear = (x1 == 0) & (y1 == 0) & (x2 == 1) & (y2 == 1)
    eased = xp.where(linear | (weight == 0) | (weight == 1), weight, eased)
    return xp.maximum(0, values[a] + (values[b] - values[a]) * eased).astype(xp.float32)


def add_audio_cuda(target, samples, relative_start, sound, xp):
    """GPU gain envelope and additive float32 mixing (xp is NumPy in CPU-only tests)."""
    if not samples.size:
        return
    # Float32 sample indices lose individual samples after about six
    # minutes; fades, like keyed volume, need an exact local sample clock.
    clock = xp.float64 if (sound.fade_in or sound.fade_out or getattr(sound, "volume_keys", ())) else xp.float32
    indices = (xp.arange(samples.shape[0], dtype=clock) + relative_start) / SAMPLE_RATE
    gain = volume_envelope(indices, sound, xp)
    if sound.fade_in:
        gain *= xp.clip(indices / min(sound.fade_in, sound.seconds), 0, 1)
    if sound.fade_out:
        fade = min(sound.fade_out, sound.seconds)
        gain *= xp.clip((sound.seconds - indices) / fade, 0, 1)
    window = getattr(sound, "compound_window", None)
    if window is not None:
        start_sample = sound.start_sample if sound.start_sample is not None else sound.start * FRAME_SAMPLES
        absolute = xp.arange(samples.shape[0], dtype=xp.int64) + relative_start + start_sample
        gain *= (absolute >= window[0]) & (absolute < window[1])
    target += samples * gain[:, None]


def mixed_pcm(sounds, frames, *, backend=None, block_samples=BLOCK_SAMPLES):
    """Yield 48k stereo float32 PCM chunks, mixed on CUDA in production.

    Bounded to one output block plus one PCM chunk per overlapping sound.
    No CPU/NumPy fallback is used by production; backend is a test seam.
    """
    if block_samples <= 0:
        raise ValueError("Audio chunk size must be positive")
    xp = cuda() if backend is None else backend
    import numpy as np  # zero-copy view of FFmpeg's decoded PCM, not CPU mixing

    total = frames * FRAME_SAMPLES
    with ExitStack() as stack:
        sources = [stack.enter_context(CurvedSource(sound) if getattr(sound, "speed_curve", ())
                                       else DecodedSource(sound)) for sound in sounds]
        for left in range(0, total, block_samples):
            right = min(left + block_samples, total)
            mixed = xp.zeros((right - left, CHANNELS), dtype=xp.float32)
            for source in sources:
                # Release completed decoder processes and their pipe handles
                # during long projects rather than only when the mux finishes.
                if source.end <= left:
                    source.close()
                    continue
                overlap_left = max(left, source.start)
                overlap_right = min(right, source.end)
                if overlap_left >= overlap_right:
                    continue
                raw = source.read(overlap_right - overlap_left)
                if not raw:
                    continue
                samples = np.frombuffer(raw, dtype="<f4").reshape((-1, CHANNELS))
                gpu_samples = xp.asarray(samples, dtype=xp.float32)
                offset = overlap_left - left
                end = offset + len(samples)
                add_audio_cuda(mixed[offset:end], gpu_samples,
                               overlap_left - source.start, source.sound, xp)
            # Encoding requires host PCM; never mix it on the host.
            yield xp.asnumpy(mixed).astype("<f4", copy=False).tobytes()


def mux_cuda_audio(bitstream, output, sounds, frames, *, backend=None):
    """CUDA-mix audio into an H.264 bytestream; encode final AAC via FFmpeg."""
    if not sounds:
        raise ValueError("CUDA audio mux requires at least one sound")
    seconds = frames / 30
    command = ["ffmpeg", "-hide_banner", "-nostdin", "-v", "error",
               "-f", "h264", "-r", "30", "-i", str(bitstream),
               "-f", "f32le", "-ar", str(SAMPLE_RATE), "-ac", str(CHANNELS),
               "-i", "pipe:0", "-map", "0:v:0", "-map", "1:a:0",
               # Dynamic limiting remains in FFmpeg; no hard clipping.
               "-af", f"alimiter=limit=1:attack=5:release=50:level=0:latency=1,apad,atrim=duration={seconds:.9f}",
               "-c:a", "aac", "-b:a", "192k", "-c:v", "copy",
               "-video_track_timescale", "90000", "-movflags", "+faststart",
               "-n", str(output)]
    with tempfile.TemporaryFile() as errors:
        proc = subprocess.Popen(command, stdin=subprocess.PIPE,
                                stdout=subprocess.DEVNULL, stderr=errors)
        try:
            for pcm in mixed_pcm(sounds, frames, backend=backend):
                proc.stdin.write(pcm)
            proc.stdin.close()
            code = proc.wait(timeout=3600)
            if code:
                errors.seek(0)
                raise RuntimeError("FFmpeg audio encode/mux failed: "
                                   + errors.read(1800).decode("utf-8", "replace"))
        except BaseException as exc:
            if proc.poll() is None:
                proc.kill()
            proc.wait(timeout=10)
            if isinstance(exc, BrokenPipeError):
                errors.seek(0)
                raise RuntimeError("FFmpeg audio mux pipe closed: "
                                   + errors.read(1800).decode("utf-8", "replace")) from exc
            raise
        finally:
            proc.stdin.close()
