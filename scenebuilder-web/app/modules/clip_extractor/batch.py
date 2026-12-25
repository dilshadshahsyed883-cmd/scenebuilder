"""YouTube Batch + Auto Select (Phase 2), desktop HyperFame parity.

Paste format is one ``link,keyword`` per line (keyword optional on web).
Auto Select analyzes a low-res copy of each source on the VPS CPU:
ffmpeg scene cuts + Pillow frame stats (motion, sharpness, brightness,
skin-tone face approximation, colour/edge density, static-band graphics
penalty). No OpenCV/scenedetect dependency: Pillow already ships with
the web app and ffmpeg is a system package. Quota, score floor and
max-per-source mirror the desktop engine (50/22/14/8/6, floor 44,
max 4/source); below-floor segments never fill the result.
"""
from __future__ import annotations

import hashlib
import json
import math
import re
import shutil
import subprocess
import tempfile
from pathlib import Path
from urllib.parse import parse_qs, urlsplit

from .download import DownloadError, download_analysis

MAX_LINKS = 30
QUOTA = {"face": 0.50, "action": 0.22, "bench": 0.14, "crowd": 0.08,
         "stadium": 0.06}
CATEGORY_LABEL = {"face": "Closeup", "action": "Action", "bench": "Sideline",
                  "crowd": "Crowd", "stadium": "Stadium"}
SCORE_FLOOR = 44.0
MAX_PER_SOURCE = 4
_YT_HOSTS = {"youtube.com", "www.youtube.com", "m.youtube.com",
             "music.youtube.com", "youtu.be", "www.youtu.be"}
_BAD = re.compile(r'[<>:"/\\|?*\x00-\x1f]')


class BatchError(ValueError):
    pass


def _video_id(url: str) -> str | None:
    parsed = urlsplit(url)
    host = (parsed.hostname or "").lower()
    if host not in _YT_HOSTS:
        return None
    if host.endswith("youtu.be"):
        vid = parsed.path.strip("/").split("/")[0]
    elif parsed.path.startswith(("/shorts/", "/live/", "/embed/")):
        vid = parsed.path.split("/")[2] if len(parsed.path.split("/")) > 2 else ""
    else:
        vid = (parse_qs(parsed.query).get("v") or [""])[0]
    return vid if re.fullmatch(r"[A-Za-z0-9_-]{6,20}", vid or "") else None


def sanitize_keyword(keyword: str) -> str:
    clean = _BAD.sub(" ", str(keyword or "")).strip(" .")
    clean = re.sub(r"\s+", " ", clean)[:60].strip(" .")
    return clean or "B-Roll"


def parse_link_keyword(text) -> tuple[list[dict], list[str]]:
    """One link,keyword per line; keyword optional. Returns (rows, warnings)."""
    rows, warnings, seen = [], [], set()
    for number, raw in enumerate(str(text or "").splitlines(), 1):
        line = raw.strip()
        if not line:
            continue
        link, _sep, keyword = line.partition(",")
        link, keyword = link.strip(), keyword.strip()
        if "://" not in link:
            link = "https://" + link
        vid = _video_id(link)
        if not vid:
            raise BatchError(f"Line {number}: not a YouTube video link")
        if vid in seen:
            warnings.append(f"Line {number}: duplicate link skipped")
            continue
        seen.add(vid)
        rows.append({"url": f"https://www.youtube.com/watch?v={vid}",
                     "video_id": vid,
                     "keyword": sanitize_keyword(keyword)})
    if not rows:
        raise BatchError("Paste one link,keyword per line.")
    if len(rows) > MAX_LINKS:
        raise BatchError(f"Too many links: {len(rows)} (max {MAX_LINKS})")
    return rows, warnings


def validate_settings(data: dict) -> dict:
    def num(key, default, low, high):
        try:
            value = float(data.get(key, default))
        except (TypeError, ValueError):
            raise BatchError(f"{key} must be a number") from None
        if not (low <= value <= high):
            raise BatchError(f"{key} must be between {low:g} and {high:g}")
        return value

    total = int(num("total", 100, 15, 1800))
    low = num("min_seconds", 2, 1, 15)
    high = num("max_seconds", 6, 1, 15)
    if low > high:
        raise BatchError("Minimum duration cannot exceed maximum.")
    cut = str(data.get("cut") or "smart").lower()
    if cut not in ("smart", "accurate"):
        raise BatchError("Cut must be smart or accurate")
    return {"total": total, "min_seconds": low, "max_seconds": high,
            "cut": cut, "audio": bool(data.get("audio")),
            "clips": int(num("clips", 90, 1, 200))}


# ---------------------------------------------------------------- scoring
def score_stats(stats: dict) -> tuple[float, str]:
    """Pure scoring from aggregated frame stats (0..100) + category.

    stats keys: motion, sharpness, brightness, skin (0..1 face approx),
    skin_frames (0..1 share), colour, edge, graphics (0..1 penalty).
    """
    motion = float(stats.get("motion", 0))
    if motion < 1.2:
        motion_score = motion / 1.2 * 6
    elif motion < 16:
        motion_score = 6 + (motion - 1.2) / 14.8 * 14
    elif motion < 34:
        motion_score = 20 - (motion - 16) / 18 * 8
    else:
        motion_score = max(2.0, 12 - (motion - 34) * 0.4)
    sharp_score = min(15.0, math.log10(float(stats.get("sharpness", 0)) + 1) / 3.2 * 15)
    bright = float(stats.get("brightness", 0))
    bright_score = bright / 35 * 4 if bright < 35 else (
        10.0 if bright <= 195 else max(3.0, 10 - (bright - 195) / 8))
    skin = float(stats.get("skin", 0))
    # Skin blob ~6% of frame reads as a proper closeup (face approximation).
    face_score = min(1.0, math.sqrt(skin / 0.06)) * 34 if skin > 0 else 0.0
    face_score += float(stats.get("skin_frames", 0)) * 6 if skin > 0 else 0.0
    colour_score = min(8.0, float(stats.get("colour", 0)) / 40 * 8)
    edge_score = min(7.0, float(stats.get("edge", 0)) / 0.08 * 7)
    score = (motion_score + sharp_score + bright_score + face_score
             + colour_score + edge_score)
    score *= 1 - 0.55 * min(1.0, float(stats.get("graphics", 0)))
    score = round(max(0.0, min(100.0, score)), 1)

    keyword = str(stats.get("keyword", "")).lower()
    if skin >= 0.018 and motion < 22:
        category = "face"
    elif any(w in keyword for w in ("crowd", "fans", "stands")) and skin < 0.018:
        category = "crowd"
    elif any(w in keyword for w in ("stadium", "arena", "wide")) and motion < 8:
        category = "stadium"
    elif any(w in keyword for w in ("bench", "sideline", "coach", "press")):
        category = "bench"
    elif motion >= 10:
        category = "action"
    elif skin >= 0.006:
        category = "bench"
    elif float(stats.get("edge", 0)) > 0.055 and motion < 6:
        category = "crowd"
    elif motion < 4 and float(stats.get("edge", 0)) <= 0.03:
        category = "stadium"
    else:
        category = "action"
    return score, category


def _overlaps(a: dict, b: dict) -> bool:
    return (a["source_index"] == b["source_index"]
            and a["start"] < b["end"] and b["start"] < a["end"])


def select_candidates(candidates: list[dict], total: int, *,
                      floor: float = SCORE_FLOOR,
                      max_per_source: int = MAX_PER_SOURCE) -> list[dict]:
    """Quota-first pick above the floor; fewer rather than weak fill."""
    pool = sorted((c for c in candidates if c["score"] >= floor),
                  key=lambda c: -c["score"])
    picked: list[dict] = []
    per_source: dict[int, int] = {}

    def take(cand) -> bool:
        if len(picked) >= total:
            return False
        if per_source.get(cand["source_index"], 0) >= max_per_source:
            return False
        if any(_overlaps(cand, other) for other in picked):
            return False
        picked.append(cand)
        per_source[cand["source_index"]] = per_source.get(cand["source_index"], 0) + 1
        return True

    for category, share in QUOTA.items():
        want = max(1, round(total * share)) if total >= 10 else total
        got = 0
        for cand in pool:
            if got >= want or len(picked) >= total:
                break
            if cand["category"] == category and cand not in picked and take(cand):
                got += 1
    for cand in pool:  # fill remaining slots by score, same guards
        if len(picked) >= total:
            break
        if cand not in picked:
            take(cand)
    picked.sort(key=lambda c: (c["source_index"], c["start"]))
    numbering: dict[str, int] = {}
    for cand in picked:
        base = f"{cand['keyword']} {CATEGORY_LABEL[cand['category']]}"
        numbering[base] = numbering.get(base, 0) + 1
        cand["name"] = f"{base} {numbering[base]}"
    return picked


def build_plan(selected: list[dict]) -> dict:
    """Portable Version 1 B-Roll JSON grouped by source URL."""
    videos: dict[str, dict] = {}
    for cand in selected:
        video = videos.setdefault(cand["url"], {"url": cand["url"], "segments": []})
        video["segments"].append({
            "name": cand["name"], "start": round(cand["start"], 2),
            "end": round(cand["end"], 2)})
    return {"version": 1, "videos": list(videos.values())}


def selection_stats(selected: list[dict], requested: int) -> dict:
    by = {key: 0 for key in QUOTA}
    for cand in selected:
        by[cand["category"]] = by.get(cand["category"], 0) + 1
    return {"selected": len(selected), "requested": requested, "by_category": by,
            "sources": len({c["source_index"] for c in selected})}


# ---------------------------------------------------------------- analysis
def _ffmpeg() -> str | None:
    return shutil.which("ffmpeg") or ("/usr/bin/ffmpeg"
                                       if Path("/usr/bin/ffmpeg").is_file() else None)


def _probe_duration(path: Path) -> float:
    ffprobe = shutil.which("ffprobe") or "/usr/bin/ffprobe"
    try:
        out = subprocess.run(
            [ffprobe, "-v", "error", "-show_entries", "format=duration",
             "-of", "csv=p=0", str(path)],
            capture_output=True, text=True, timeout=60)
        return float(out.stdout.strip() or 0)
    except (OSError, ValueError, subprocess.TimeoutExpired):
        return 0.0


def _scene_cuts(ffmpeg: str, path: Path, duration: float) -> list[float]:
    try:
        proc = subprocess.run(
            [ffmpeg, "-v", "info", "-i", str(path), "-vf",
             "select='gt(scene,0.35)',showinfo", "-vsync", "vfr",
             "-f", "null", "-"],
            capture_output=True, text=True, timeout=600)
        cuts = [float(m) for m in re.findall(r"pts_time:([0-9.]+)", proc.stderr)]
    except (OSError, subprocess.TimeoutExpired):
        cuts = []
    return sorted({round(c, 2) for c in cuts if 0.5 < c < duration - 0.5})


def _windows(cuts: list[float], duration: float,
             low: float, high: float) -> list[tuple[float, float]]:
    bounds = [0.0] + cuts + [duration]
    windows = []
    for start, end in zip(bounds, bounds[1:]):
        cursor = start
        while end - cursor >= low:
            remaining = end - cursor
            if remaining <= high:
                length = remaining
            elif remaining - high < low:
                length = remaining / 2  # split, never exceed Max
            else:
                length = high
            windows.append((round(cursor, 2), round(cursor + length, 2)))
            cursor += length
    if not windows and duration >= low:
        step = high
        cursor = 0.0
        while cursor + low <= duration:
            windows.append((round(cursor, 2), round(min(duration, cursor + high), 2)))
            cursor += step
    # Cap candidate count per source; keep evenly spread windows.
    if len(windows) > 120:
        stride = len(windows) / 120
        windows = [windows[int(i * stride)] for i in range(120)]
    return windows


def _frame_stats(frames: list[Path]) -> list[dict]:
    """Per-second Pillow stats; index i covers second i of the copy."""
    from PIL import Image
    stats, previous = [], None
    for frame in frames:
        try:
            with Image.open(frame) as image:
                rgb = image.convert("RGB").resize((160, 90))
        except Exception:
            stats.append(None)
            previous = None
            continue
        pixels = list(rgb.getdata())
        count = len(pixels)
        gray = [0.299 * r + 0.587 * g + 0.114 * b for r, g, b in pixels]
        brightness = sum(gray) / count
        skin = sum(1 for r, g, b in pixels
                   if r > 95 and g > 40 and b > 20 and r > g and r > b
                   and 15 < r - g < 90 and abs(r - b) > 15) / count
        colour = sum(max(p) - min(p) for p in pixels) / count
        edges = sharp = 0.0
        width = 160
        for i in range(count - width - 1):
            diff = abs(gray[i] - gray[i + 1]) + abs(gray[i] - gray[i + width])
            sharp += diff * diff
            if diff > 42:
                edges += 1
        motion = 0.0
        if previous is not None:
            motion = sum(abs(a - b) for a, b in zip(gray, previous)) / count
        previous = gray
        # Static bottom band (ticker) share: rows 78-90 near-uniform.
        band = gray[78 * width:]
        band_var = (sum((v - sum(band) / len(band)) ** 2 for v in band)
                    / len(band)) if band else 0
        stats.append({
            "brightness": brightness, "skin": skin, "colour": colour,
            "edge": edges / count, "sharpness": sharp / count,
            "motion": motion, "graphics": 1.0 if band_var < 18 else 0.0})
    return stats


def analyze_source(row: dict, index: int, settings: dict, cache_dir: Path,
                   procs: set) -> tuple[list[dict], Path | None]:
    """Download/cache low-res copy, score candidate windows.

    Total = seconds analyzed per source (first N seconds). Returns
    (candidates, frames_dir) where frames_dir holds 1fps thumbnails
    named by second for the contact sheet, or None.
    """
    ffmpeg = _ffmpeg()
    if not ffmpeg:
        raise BatchError("ffmpeg is not installed on the server")
    total = settings["total"]
    key = hashlib.sha256(f"{row['video_id']}|{total}".encode()).hexdigest()[:24]
    cache_dir.mkdir(parents=True, exist_ok=True, mode=0o700)
    local = cache_dir / f"{key}.mp4"
    if not (local.is_file() and local.stat().st_size > 0):
        part = cache_dir / f"{key}.part.mp4"
        part.unlink(missing_ok=True)
        try:
            download_analysis(row["url"], part, total, procs)
        except DownloadError as exc:
            part.unlink(missing_ok=True)
            raise BatchError(str(exc)) from None
        part.replace(local)
    duration = min(_probe_duration(local), float(total))
    if duration < settings["min_seconds"]:
        raise BatchError("Source too short to analyze")
    frames_dir = cache_dir / f"{key}-frames"
    frames = sorted(frames_dir.glob("*.jpg")) if frames_dir.is_dir() else []
    if len(frames) < max(2, int(duration) - 2):
        frames_dir.mkdir(parents=True, exist_ok=True)
        for stale in frames_dir.glob("*.jpg"):
            stale.unlink()
        subprocess.run(
            [ffmpeg, "-y", "-v", "error", "-i", str(local), "-vf",
             "fps=1,scale=320:-2", "-q:v", "6",
             str(frames_dir / "%05d.jpg")],
            capture_output=True, timeout=600)
        frames = sorted(frames_dir.glob("*.jpg"))
    stats = _frame_stats(frames)
    cuts = _scene_cuts(ffmpeg, local, duration)
    candidates = []
    for start, end in _windows(cuts, duration, settings["min_seconds"],
                                settings["max_seconds"]):
        inside = [s for i, s in enumerate(stats)
                  if s and start <= i + 0.5 < end]
        if not inside:
            continue
        agg = {k: sum(s[k] for s in inside) / len(inside)
               for k in ("motion", "sharpness", "brightness", "colour", "edge")}
        agg["skin"] = max(s["skin"] for s in inside)
        agg["skin_frames"] = sum(s["skin"] > 0.004 for s in inside) / len(inside)
        agg["graphics"] = sum(s["graphics"] for s in inside) / len(inside)
        agg["keyword"] = row["keyword"]
        score, category = score_stats(agg)
        candidates.append({
            "source_index": index, "url": row["url"], "keyword": row["keyword"],
            "start": start, "end": end, "score": score, "category": category,
            "thumb_second": int((start + end) / 2), "frames_key": key})
    return candidates, frames_dir


def write_contact_sheet(selected: list[dict], cache_dir: Path,
                        out: Path) -> Path | None:
    if not selected:
        return None
    try:
        from PIL import Image, ImageDraw
    except Exception:
        return None
    cols, thumb_w, thumb_h, label_h = 6, 240, 135, 30
    rows = math.ceil(len(selected) / cols)
    sheet = Image.new("RGB", (cols * thumb_w, rows * (thumb_h + label_h)),
                      (16, 21, 38))
    draw = ImageDraw.Draw(sheet)
    for i, cand in enumerate(selected):
        x, y = (i % cols) * thumb_w, (i // cols) * (thumb_h + label_h)
        frame = (cache_dir / f"{cand.get('frames_key', '')}-frames"
                 / f"{cand.get('thumb_second', 0) + 1:05d}.jpg")
        try:
            with Image.open(frame) as image:
                sheet.paste(image.convert("RGB").resize((thumb_w, thumb_h)), (x, y))
        except Exception:
            draw.rectangle([x, y, x + thumb_w, y + thumb_h], fill=(40, 47, 73))
        draw.text((x + 6, y + thumb_h + 4),
                  f"{cand['name'][:34]}", fill=(255, 255, 255))
        draw.text((x + 6, y + thumb_h + 17),
                  f"{cand['category']} · score {cand['score']:.0f} · "
                  f"{cand['start']:.0f}s-{cand['end']:.0f}s",
                  fill=(170, 180, 213))
    out.parent.mkdir(parents=True, exist_ok=True)
    sheet.save(out, "JPEG", quality=82)
    return out


def run_auto_select(rows: list[dict], settings: dict, cache_dir: Path,
                    procs: set, progress=lambda done, total, stage: None,
                    should_stop=lambda: False) -> dict:
    """Analyze every source, select, return plan + stats + failures."""
    candidates, failures = [], []
    for index, row in enumerate(rows):
        if should_stop():
            raise BatchError("Stopped")
        progress(index, len(rows), "Analyzing")
        try:
            found, _ = analyze_source(row, index, settings, cache_dir, procs)
            candidates += found
        except BatchError as exc:
            failures.append({"url": row["url"], "keyword": row["keyword"],
                             "error": str(exc)[:240]})
    progress(len(rows), len(rows), "Selecting")
    selected = select_candidates(candidates, settings["clips"])
    return {"selected": selected, "plan": build_plan(selected),
            "stats": selection_stats(selected, settings["clips"]),
            "failures": failures, "candidates": len(candidates)}
