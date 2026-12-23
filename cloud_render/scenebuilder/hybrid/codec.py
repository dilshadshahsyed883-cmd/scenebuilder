"""NVDEC, CUDA surfaces and NVENC for the hybrid renderer."""
from __future__ import annotations

from collections import deque
from dataclasses import dataclass
import json
import logging
from pathlib import Path
import subprocess

from .contract import FrameRate, cuda, rgba


LOG = logging.getLogger(__name__)
# A seek failure is not proof of EOF. Replay a bounded GPU-only window
# before shortening a source; never hide a missing interior frame.
_EOF_REPLAY_FRAMES = 32
_EOF_REPLAY_FROM_START = 512


def _is_seek_eof(error: Exception) -> bool:
    message = str(error).lower()
    return ("end of stream reached" in message
            or "seeking to or beyond the end of the stream" in message)


def _sdk():
    try:
        import PyNvVideoCodec as nvc
    except (ImportError, OSError, RuntimeError) as error:
        raise RuntimeError("NVDEC/NVENC requires PyNvVideoCodec and the NVIDIA driver") from error
    return nvc


def _check_resolution(width: int, height: int):
    if any(type(n) is not int or n < 2 or n % 2 for n in (width, height)):
        raise ValueError("4:2:0 video requires positive even dimensions")


def _context(cp):
    # Initialize CuPy's primary context before passing it to PyNvVideoCodec.
    cp.cuda.runtime.free(0)
    context = cp.cuda.driver.ctxGetCurrent()
    if not context:
        raise RuntimeError("No active CUDA context")
    return context


def _check_sdr_input(path: Path):
    try:
        probe = subprocess.run(
            ["ffprobe", "-v", "error", "-select_streams", "v",
             "-show_entries", "stream=pix_fmt,color_transfer", "-of", "json", str(path)],
            capture_output=True, text=True, timeout=30, check=True,
        )
        streams = json.loads(probe.stdout)["streams"]
    except (OSError, ValueError, KeyError, subprocess.SubprocessError) as error:
        raise ValueError("Unable to identify the video input") from error
    if len(streams) != 1:
        raise ValueError("NVDEC SDR input must have exactly one video stream")
    stream = streams[0]
    if (stream.get("pix_fmt") not in {"yuv420p", "yuvj420p"}
            or stream.get("color_transfer") in {"smpte2084", "arib-std-b67"}):
        raise ValueError("NVDEC SDR input requires 8-bit 4:2:0 SDR video")


@dataclass(frozen=True)
class DecodedFrame:
    index: int
    source_pts: int
    pixels: object


class Nvdec:
    """Decode a seekable video on NVDEC to CUDA SDR RGBA surfaces."""

    def __init__(self, path: str | Path):
        path = Path(path).resolve()
        if not path.is_file():
            raise ValueError("NVDEC input must be a local seekable video file")
        _check_sdr_input(path)
        cp = cuda()
        self._gpu = cp.cuda.Device().id
        self._path = path
        self._decoder = self._open_decoder(cp)
        # With stream scanning enabled, len() waits for the scanned count
        # rather than trusting the container's duration-derived estimate.
        self._frame_count = len(self._decoder)
        self._recovered_tail = None

    def _open_decoder(self, cp):
        nvc = _sdk()
        return nvc.SimpleDecoder(
            str(self._path), gpu_id=self._gpu, cuda_context=_context(cp),
            use_device_memory=True, output_color_type=nvc.OutputColorType.RGBP,
            need_scanned_stream_metadata=True,
        )

    def __len__(self):
        return self._frame_count

    def decode(self, frame_index: int) -> DecodedFrame:
        if type(frame_index) is not int or not 0 <= frame_index < len(self):
            raise IndexError("Frame index outside the decoded stream")
        cp = cuda()
        if cp.cuda.Device().id != self._gpu:
            raise ValueError("NVDEC session belongs to a different CUDA device")
        if self._recovered_tail is not None and frame_index == self._recovered_tail.index:
            return self._recovered_tail
        try:
            decoded = self._decoder[frame_index]
        except Exception as error:
            if not _is_seek_eof(error):
                raise
            return self._recover_seek_eof(cp, frame_index, error)
        return self._as_rgba(cp, decoded, frame_index)

    def _recover_seek_eof(self, cp, requested: int, original: Exception) -> DecodedFrame:
        # Reset the failed native seek state. A fresh sequential GPU decode
        # can retrieve frames that indexed seeking misses (e.g. delayed
        # output at the end of a GOP). Do not reuse a stale surface.
        advertised = self._frame_count
        start = (0 if requested < _EOF_REPLAY_FROM_START
                 else max(0, requested - _EOF_REPLAY_FRAMES))
        LOG.warning("NVDEC seek EOF: source=%s requested=%d scanned_frames=%d replay_start=%d",
                    self._path, requested, advertised, start)
        self._decoder = None
        self._decoder = self._open_decoder(cp)
        if start:
            self._decoder.seek_to_index(start)
        last = None
        for index in range(start, requested + 1):
            try:
                frames = self._decoder.get_batch_frames(1)
            except Exception as error:
                if not _is_seek_eof(error):
                    raise
                break
            if not frames:
                break
            # Only retain independently owned CUDA pixels near the target.
            # Native frame memory may be recycled by the following call.
            if index >= requested - _EOF_REPLAY_FRAMES:
                last = self._as_rgba(cp, frames[0], index)
            del frames
            if index == requested:
                LOG.info("NVDEC sequential recovery succeeded: source=%s frame=%d",
                         self._path, requested)
                return last
        # A bounded replay must actually reach a real frame near the scanned
        # stream tail. Do not mask a broken decoder or an interior failure.
        if last is None or advertised - 1 - last.index > _EOF_REPLAY_FRAMES:
            raise RuntimeError(
                f"NVDEC unrecoverable seek EOF: source={self._path} "
                f"requested={requested} scanned_frames={advertised} "
                f"last_decoded={None if last is None else last.index}"
            ) from original
        self._frame_count = last.index + 1
        self._recovered_tail = last
        LOG.warning("NVDEC verified early EOF: source=%s requested=%d "
                    "scanned_frames=%d decodable_frames=%d holding_frame=%d",
                    self._path, requested, advertised, self._frame_count, last.index)
        return last

    def _as_rgba(self, cp, decoded, frame_index: int) -> DecodedFrame:
        if decoded.__dlpack_device__() != (2, self._gpu):
            raise RuntimeError("NVDEC did not return a CUDA DLPack surface")
        rgb = cp.from_dlpack(decoded)
        if rgb.ndim != 3 or rgb.shape[0] != 3 or rgb.dtype != cp.uint8:
            raise ValueError("NVDEC SDR path requires an 8-bit planar RGB surface")
        height, width = rgb.shape[1:]
        pixels = cp.empty((height, width, 4), dtype=cp.float32)
        pixels[..., :3] = rgb.transpose(1, 2, 0) * cp.float32(1 / 255)
        pixels[..., 3] = 1
        # Complete the conversion before the decoder can recycle its surface.
        cp.cuda.get_current_stream().synchronize()
        return DecodedFrame(frame_index, decoded.getPTS(), pixels)

    def frame(self, frame_index: int):
        return self.decode(frame_index).pixels


def nv12_from_rgba(pixels):
    """Pack BT.709 transfer-encoded SDR RGB as limited-range NV12 on CUDA.

    Transparent input is composited over black before encoding.
    """
    pixels = rgba(pixels)
    cp = cuda()
    height, width = pixels.shape[:2]
    _check_resolution(width, height)
    rgb = cp.clip(pixels[..., :3], 0, 1) * cp.clip(pixels[..., 3:4], 0, 1)
    red, green, blue = rgb[..., 0], rgb[..., 1], rgb[..., 2]
    luma = 0.2126 * red + 0.7152 * green + 0.0722 * blue
    chroma_b = ((blue - luma) / 1.8556).reshape(height // 2, 2, width // 2, 2)
    chroma_r = ((red - luma) / 1.5748).reshape(height // 2, 2, width // 2, 2)
    packed = cp.empty((height * 3 // 2, width), dtype=cp.uint8)
    packed[:height] = cp.rint(16 + 219 * luma)
    packed[height:, 0::2] = cp.rint(128 + 224 * chroma_b.mean(axis=(1, 3)))
    packed[height:, 1::2] = cp.rint(128 + 224 * chroma_r.mean(axis=(1, 3)))
    return packed


@dataclass(frozen=True)
class EncodedPacket:
    data: bytes
    frame_index: int
    picture_type: int


class _Planes:
    """Expose the two views NVENC needs without transferring pixel data."""

    def __init__(self, packed, width: int, height: int):
        self.luma = packed[:height].reshape(height, width, 1)
        self.chroma = packed[height:].reshape(height // 2, width // 2, 2)

    def cuda(self):
        return [self.luma, self.chroma]


def _packets(result):
    return tuple(EncodedPacket(bytes(packet["data"]), packet["timestamp"],
                               packet["picture_type"]) for packet in result)



def _nvenc_quality_options(width: int, height: int, fps: int, *,
                           bitrate: int | None = None,
                           max_bitrate: int | None = None) -> dict:
    """VOD settings tuned for render speed; bitrate scales with pixel rate.

    P4 without multipass: P6 + fullres multipass (Dec 8) roughly halved
    encode throughput for a quality gain invisible after YouTube re-encode
    at 12 Mbps VBR.
    """
    if type(fps) is not int or fps < 1:
        raise ValueError("NVENC frame rate must be a positive integer")
    if bitrate is None:
        pixel_rate = width * height * fps
        bitrate = max(1_000_000, round(12_000_000 * pixel_rate / (1920 * 1080 * 30)))
    if type(bitrate) is not int or not 0 < bitrate <= 2**32 - 1:
        raise ValueError("NVENC bitrate must be a positive 32-bit integer")
    if max_bitrate is None:
        max_bitrate = min(2**32 - 1, round(bitrate * 1.5))
    if type(max_bitrate) is not int or not bitrate <= max_bitrate <= 2**32 - 1:
        raise ValueError("NVENC maximum bitrate must be at least the target and fit in 32 bits")
    return {
        "preset": "P4", "tuning_info": "high_quality", "rc": "vbr",
        "bitrate": bitrate, "maxbitrate": max_bitrate, "multipass": "disabled",
        # The raw Annex-B mux path writes packets in frame order and has no
        # packet PTS/DTS table. Keep B-frame reordering disabled.
        "bf": 0, "repeatspspps": 1,
    }


class Nvenc:
    """CFR GPU encoder for packed NV12 or P010 video surfaces."""

    def __init__(self, width: int, height: int, rate: FrameRate, *,
                 codec: str = "h264", pixel_format: str = "NV12",
                 bitrate: int | None = None, max_bitrate: int | None = None):
        _check_resolution(width, height)
        if codec not in ("h264", "hevc") or pixel_format not in ("NV12", "P010"):
            raise ValueError("Supported NVENC outputs are H.264/NV12, HEVC/NV12 and HEVC/P010")
        if pixel_format == "P010" and codec != "hevc":
            raise ValueError("P010 encoding requires HEVC")
        fps = rate.seconds(1)
        if fps.numerator != 1:
            raise ValueError("NVENC currently requires a whole-number frame rate")
        options = _nvenc_quality_options(
            width, height, fps.denominator, bitrate=bitrate, max_bitrate=max_bitrate)

        self.width, self.height, self.rate = width, height, rate
        self.codec, self.pixel_format = codec, pixel_format
        self.settings = {
            "codec": codec, "preset": options["preset"],
            "tuning_info": options["tuning_info"], "rate_control": options["rc"],
            "target_bitrate": options["bitrate"], "max_bitrate": options["maxbitrate"],
            "multipass": options["multipass"], "b_frames": options["bf"],
        }
        cp = cuda()
        self._nvc = _sdk()
        self._gpu = cp.cuda.Device().id
        self._stream = cp.cuda.Stream(non_blocking=True)
        self._encoder = self._nvc.CreateEncoder(
            width, height, pixel_format, False, gpu_id=self._gpu,
            cudacontext=_context(cp), cudastream=self._stream.ptr,
            codec=codec, fps=fps.denominator, **options,
        )
        self._next_index = 0
        self._finished = False
        # Packed surfaces whose encoder-stream copy may still be in flight.
        # Bounded ring: compositing of later frames overlaps the copy/encode
        # instead of two full stream synchronizations per frame.
        self._pending = deque()

    def sequence_parameters(self) -> bytes:
        return bytes(self._encoder.GetSequenceParams())

    def encode(self, packed, frame_index: int) -> tuple[EncodedPacket, ...]:
        if self._finished:
            raise RuntimeError("NVENC session was already flushed")
        if type(frame_index) is not int or frame_index != self._next_index:
            raise ValueError("NVENC frames must arrive in contiguous timeline order from frame zero")
        cp = cuda()
        if not isinstance(packed, cp.ndarray):
            raise TypeError("NVENC requires a GPU-resident CuPy surface")
        if self._gpu != cp.cuda.Device().id or packed.device.id != self._gpu:
            raise ValueError("NVENC input is on a different CUDA device")
        expected_dtype = cp.uint8 if self.pixel_format == "NV12" else cp.uint16
        if (packed.shape != (self.height * 3 // 2, self.width)
                or packed.dtype != expected_dtype or not packed.flags.c_contiguous):
            raise ValueError(f"NVENC requires a contiguous packed {self.pixel_format} surface")
        # Order the encoder stream after the producer with an event instead
        # of synchronizing both streams: the CPU can composite the next
        # frame while NVENC consumes this one.
        ready = cp.cuda.Event()
        ready.record()
        self._stream.wait_event(ready)
        params = self._nvc.NV_ENC_PIC_PARAMS()
        params.inputTimeStamp = frame_index
        result = self._encoder.Encode(_Planes(packed, self.width, self.height), params)
        done = cp.cuda.Event()
        done.record(self._stream)
        self._pending.append((packed, done))
        while len(self._pending) > 4:
            _, oldest = self._pending.popleft()
            oldest.synchronize()
        self._next_index += 1
        return _packets(result)

    def finish(self) -> tuple[EncodedPacket, ...]:
        if self._finished:
            return ()
        if cuda().cuda.Device().id != self._gpu:
            raise ValueError("NVENC session belongs to a different CUDA device")
        self._finished = True
        packets = _packets(self._encoder.EndEncode())
        while self._pending:
            _, done = self._pending.popleft()
            done.synchronize()
        return packets
