#!/usr/bin/env python3
"""Scene Builder bridge for HyperFrames motion-graphics assets.

HyperFrames remains an optional sidecar renderer. This adapter creates editable
projects, installs official registry items, authors documentary overlays,
validates and renders assets, then optionally exports them to Scene Builder.
"""
from __future__ import annotations

import argparse
import html as html_lib
import json
import math
import os
import re
import shutil
import subprocess
import sys
from html.parser import HTMLParser
from pathlib import Path
from typing import Any
from urllib.parse import urlparse


CATEGORY_QUERIES = {
    "animation-registry": "ready-made motion graphics animation camera movement reveal",
    "cinematic-typography": "cinematic title card kinetic typography animated text reveal",
    "source-cards": "social post card tweet reddit news headline newspaper visual",
    "caption-components": "animated captions subtitles karaoke word highlight caption style",
    "transition-library": "cinematic video transition dissolve blur push zoom wipe distortion",
    "charts-maps": "animated data chart statistics infographic geographic map",
}
RESOLUTIONS = {
    "landscape": (1920, 1080),
    "portrait": (1080, 1920),
    "square": (1080, 1080),
    "landscape-4k": (3840, 2160),
    "portrait-4k": (2160, 3840),
    "square-4k": (2160, 2160),
    "landscape-1440p": (2560, 1440),
    "portrait-1440p": (1440, 2560),
    "square-1440p": (1440, 1440),
}
VOID_TAGS = {
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link",
    "meta", "param", "source", "track", "wbr",
}


class BridgeError(RuntimeError):
    pass


def _windows_cli_script(wrapper: Path) -> Path | None:
    """Resolve the JS entrypoint from npm's Windows .cmd shim."""
    try:
        text = wrapper.read_text(encoding="utf-8", errors="replace")
    except OSError:
        return None
    match = re.search(
        r"node_modules[\\/]+hyperframes[\\/]+([^\"\r\n]+\.mjs)",
        text,
        flags=re.IGNORECASE,
    )
    if not match:
        return None
    relative = Path(match.group(1).replace("\\", os.sep).replace("/", os.sep))
    candidates = [
        wrapper.parent / "node_modules" / "hyperframes" / relative,
        wrapper.parent / relative,
    ]
    return next((candidate.resolve() for candidate in candidates if candidate.is_file()), None)


def cli_command() -> list[str]:
    configured = os.environ.get("SCENEBUILDER_HYPERFRAMES")
    if configured:
        candidate = Path(configured).expanduser()
        if candidate.suffix.lower() in {".mjs", ".js"}:
            node = shutil.which("node")
            if not node:
                raise BridgeError("Node.js is required to launch the configured HyperFrames script.")
            return [node, str(candidate.resolve())]
        if os.name == "nt" and candidate.suffix.lower() in {".cmd", ".bat"}:
            script = _windows_cli_script(candidate)
            node = shutil.which("node")
            if script and node:
                return [node, str(script)]
        if candidate.exists():
            return [str(candidate.resolve())]
        raise BridgeError(f"SCENEBUILDER_HYPERFRAMES does not exist: {candidate}")

    executable = shutil.which("hyperframes")
    if not executable:
        raise BridgeError(
            "HyperFrames CLI was not found. Install Node.js 22.19+ and FFmpeg, "
            "then run: npm install -g hyperframes"
        )
    path = Path(executable)
    if os.name == "nt" and path.suffix.lower() in {".cmd", ".bat"}:
        script = _windows_cli_script(path)
        node = shutil.which("node")
        if script and node:
            return [node, str(script)]
        raise BridgeError(
            "Could not resolve the HyperFrames npm entrypoint from its Windows shim. "
            "Reinstall it with: npm install -g hyperframes"
        )
    return [executable]


def run_cli(arguments: list[str], cwd: Path, timeout: int = 900) -> str:
    command = cli_command() + [str(value) for value in arguments]
    environment = os.environ.copy()
    environment["HYPERFRAMES_SKIP_SKILLS"] = "1"
    try:
        result = subprocess.run(
            command,
            cwd=str(cwd),
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=timeout,
            check=False,
            shell=False,
            env=environment,
        )
    except subprocess.TimeoutExpired as error:
        raise BridgeError(f"HyperFrames command timed out after {timeout}s: {arguments[0]}") from error
    except OSError as error:
        raise BridgeError(f"Could not start HyperFrames: {error}") from error
    if result.returncode != 0:
        detail = (result.stderr or result.stdout).strip()
        if len(detail) > 5000:
            detail = detail[-5000:]
        raise BridgeError(
            f"HyperFrames command failed ({result.returncode}): {' '.join(arguments)}\n{detail}"
        )
    return result.stdout.strip()


def parse_json_output(output: str, command: str) -> Any:
    candidates = [output.strip()]
    candidates.extend(line.strip() for line in reversed(output.splitlines()) if line.strip())
    for candidate in candidates:
        try:
            return json.loads(candidate)
        except json.JSONDecodeError:
            continue
    raise BridgeError(f"HyperFrames {command} did not return valid JSON:\n{output[-3000:]}")


def require_project(path: Path) -> Path:
    project = path.expanduser().resolve()
    if not project.is_dir() or not (project / "index.html").is_file():
        raise BridgeError(f"Not a HyperFrames project (index.html missing): {project}")
    return project


def init_project(path: Path, resolution: str = "landscape") -> Path:
    project = path.expanduser().resolve()
    if resolution not in RESOLUTIONS:
        raise BridgeError(f"Unsupported resolution: {resolution}")
    if project.exists():
        if (project / "index.html").is_file():
            return project
        if any(project.iterdir()):
            raise BridgeError(f"Refusing to initialize a non-empty folder: {project}")
    else:
        project.parent.mkdir(parents=True, exist_ok=True)
    run_cli(
        [
            "init", str(project), "--skip-skills", "--non-interactive",
            "--resolution", resolution,
        ],
        cwd=project.parent,
        timeout=300,
    )
    project = require_project(project)
    index = project / "index.html"
    original = index.read_text(encoding="utf-8")
    prepared = _transparent_root(_clear_blank_title(original))
    if prepared != original:
        write_atomic(index, prepared)
    return project


def _format_seconds(value: float) -> str:
    if not math.isfinite(value) or value < 0:
        raise BridgeError("Timeline times must be finite and non-negative.")
    return f"{value:.3f}".rstrip("0").rstrip(".")


class RootLocator(HTMLParser):
    """Locate the matching closing tag for the root composition div."""

    def __init__(self, source: str):
        super().__init__(convert_charrefs=False)
        self._line_starts = [0]
        self._line_starts.extend(match.end() for match in re.finditer("\n", source))
        self.depth: int | None = None
        self.open_start: int | None = None
        self.open_end: int | None = None
        self.close_start: int | None = None

    def _offset(self) -> int:
        line, column = self.getpos()
        return self._line_starts[line - 1] + column

    def handle_starttag(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
        if self.depth is None:
            if tag.lower() == "div" and dict(attrs).get("id") == "root":
                self.depth = 1
                self.open_start = self._offset()
                self.open_end = self._offset() + len(self.get_starttag_text() or "")
        elif tag.lower() not in VOID_TAGS:
            self.depth += 1

    def handle_endtag(self, tag: str) -> None:
        if self.depth is not None and tag.lower() not in VOID_TAGS:
            self.depth -= 1
            if self.depth == 0:
                self.close_start = self._offset()


def _root_location(source: str) -> RootLocator:
    parser = RootLocator(source)
    parser.feed(source)
    parser.close()
    if parser.open_start is None or parser.open_end is None or parser.close_start is None:
        raise BridgeError("Could not find a complete #root composition element in index.html.")
    return parser


def _replace_attribute(tag: str, name: str, value: str) -> str:
    escaped = html_lib.escape(value, quote=True)
    pattern = re.compile(r"(\s" + re.escape(name) + r"\s*=\s*)(['\"]).*?\2", re.IGNORECASE)
    if pattern.search(tag):
        return pattern.sub(lambda match: match.group(1) + '"' + escaped + '"', tag, count=1)
    return tag[:-1] + f' {name}="{escaped}">'


def _get_attribute(tag: str, name: str) -> str | None:
    match = re.search(
        r"\b" + re.escape(name) + r"\s*=\s*(['\"])(.*?)\1",
        tag,
        flags=re.IGNORECASE | re.DOTALL,
    )
    return match.group(2) if match else None


def _clear_blank_title(source: str) -> str:
    return re.sub(
        r"\s*<h1\b(?=[^>]*\bid\s*=\s*(['\"])title\1)[^>]*>.*?</h1>\s*",
        "\n",
        source,
        count=1,
        flags=re.IGNORECASE | re.DOTALL,
    )


def _transparent_root(source: str) -> str:
    marker = "scene-builder-hyperframes-overlay-root"
    if marker in source:
        return source
    style = (
        '<style id="scene-builder-hyperframes-overlay-root">'
        'html,body,#root{background:transparent!important;'
        'background-color:transparent!important}'
        'html,body{margin:0;padding:0}</style>'
    )
    if re.search(r"</head>", source, flags=re.IGNORECASE):
        return re.sub(r"</head>", style + "</head>", source, count=1, flags=re.IGNORECASE)
    return style + source


def _decorate_mount(
    snippet: str,
    start: float,
    duration: float | None,
    track_index: int,
) -> tuple[str, str, float]:
    if track_index < 0:
        raise BridgeError("Track index must be zero or greater.")
    match = re.match(r"\s*(<div\b[^>]*>)", snippet, flags=re.IGNORECASE | re.DOTALL)
    if not match:
        raise BridgeError(
            "This registry component is a paste-in snippet, not a standalone block. "
            "It was installed and recorded for manual wiring in HYPERFRAMES_COMPONENTS.md."
        )
    tag = match.group(1)
    composition_id = _get_attribute(tag, "data-composition-id")
    if not composition_id:
        raise BridgeError("Registry mount snippet is missing data-composition-id.")
    existing_duration = _get_attribute(tag, "data-duration")
    actual_duration = duration if duration is not None else float(existing_duration or 0)
    if actual_duration <= 0:
        raise BridgeError("The registry item has no valid duration; supply --duration.")
    tag = _replace_attribute(tag, "id", composition_id)
    tag = _replace_attribute(tag, "data-start", _format_seconds(start))
    tag = _replace_attribute(tag, "data-duration", _format_seconds(actual_duration))
    tag = _replace_attribute(tag, "data-track-index", str(track_index))
    return tag, composition_id, actual_duration


def inject_mount(project: Path, snippet: str, start: float, duration: float | None, track_index: int) -> str:
    index_path = project / "index.html"
    source = _clear_blank_title(index_path.read_text(encoding="utf-8"))
    tag, composition_id, actual_duration = _decorate_mount(snippet, start, duration, track_index)
    if f'data-composition-id="{composition_id}"' in source:
        raise BridgeError(
            f"Composition {composition_id!r} is already mounted. Add a different registry item "
            "or create a separate HyperFrames project to avoid duplicate timeline IDs."
        )
    locator = _root_location(source)
    root_tag = source[locator.open_start:locator.open_end]
    old_duration = float(_get_attribute(root_tag, "data-duration") or 0)
    new_duration = max(old_duration, start + actual_duration)
    new_root_tag = _replace_attribute(root_tag, "data-duration", _format_seconds(new_duration))
    source = source[:locator.open_start] + new_root_tag + source[locator.open_end:]
    locator = _root_location(source)
    updated = (
        source[:locator.close_start].rstrip()
        + "\n      " + tag + "\n    "
        + source[locator.close_start:]
    )
    write_atomic(index_path, updated)
    return composition_id


def write_atomic(path: Path, content: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    temporary = path.with_name(path.name + ".tmp")
    temporary.write_text(content, encoding="utf-8", newline="\n")
    os.replace(temporary, path)


def write_exclusive(path: Path, content: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    try:
        with path.open("x", encoding="utf-8", newline="\n") as handle:
            handle.write(content)
    except FileExistsError as error:
        raise BridgeError(f"Refusing to overwrite an existing composition: {path}") from error


def update_project_manifest(project: Path, record: dict[str, Any]) -> None:
    path = project / "scene-builder-hyperframes.json"
    if path.exists():
        try:
            manifest = json.loads(path.read_text(encoding="utf-8"))
        except json.JSONDecodeError as error:
            raise BridgeError(f"Invalid integration manifest: {path}") from error
    else:
        manifest = {"schemaVersion": 1, "engine": "HyperFrames", "assets": []}
    manifest.setdefault("assets", []).append(record)
    write_atomic(path, json.dumps(manifest, indent=2, ensure_ascii=False) + "\n")


def append_component_note(project: Path, item: str, result: dict[str, Any]) -> None:
    path = project / "HYPERFRAMES_COMPONENTS.md"
    if not path.exists():
        path.write_text(
            "# Installed HyperFrames components\n\n"
            "These registry components are installed as editable source snippets. "
            "They are not mounted automatically because they require host-scene wiring.\n\n",
            encoding="utf-8",
        )
    section = [
        f"## {item}",
        "",
        "Installed files:",
        *[f"- {name}" for name in result.get("written", [])],
        "",
        "Mounting guidance:",
        str(result.get("snippet", "")).strip(),
        "",
        "Open the installed HTML file, follow its usage comment, merge its markup/style/script "
        "into the intended scene, then run the HyperFrames check before rendering.",
        "",
    ]
    with path.open("a", encoding="utf-8", newline="\n") as handle:
        handle.write("\n".join(section))


def add_registry_item(
    project_path: Path,
    item: str,
    start: float = 0,
    duration: float | None = None,
    track_index: int = 0,
    variables: dict[str, Any] | None = None,
) -> dict[str, Any]:
    project = require_project(project_path)
    if not item.strip():
        raise BridgeError("A registry item name is required.")
    if start < 0 or not math.isfinite(start):
        raise BridgeError("Start time must be finite and non-negative.")
    if duration is not None and (duration <= 0 or not math.isfinite(duration)):
        raise BridgeError("Duration must be finite and greater than zero.")
    if track_index < 0:
        raise BridgeError("Track index must be zero or greater.")
    arguments = ["add", item, "--dir", str(project), "--no-clipboard", "--json"]
    if variables:
        arguments.extend(["--vars", json.dumps(variables, ensure_ascii=False)])
    payload = parse_json_output(run_cli(arguments, cwd=project, timeout=600), "add")
    if not payload.get("ok", False):
        errors = payload.get("errors", [])
        raise BridgeError(f"Could not install {item}: {errors}")
    if payload.get("type") == "hyperframes:block":
        snippet = str(payload.get("snippet", ""))
        composition_id = inject_mount(project, snippet, start, duration, track_index)
        actual_duration = duration
        if actual_duration is None:
            tag_match = re.match(r"\s*(<div\b[^>]*>)", snippet, flags=re.IGNORECASE)
            actual_duration = float(_get_attribute(tag_match.group(1), "data-duration") or 0) if tag_match else 0
        update_project_manifest(
            project,
            {
                "kind": "registry-block",
                "name": item,
                "compositionId": composition_id,
                "start": start,
                "duration": actual_duration,
                "trackIndex": track_index,
                "written": payload.get("written", []),
            },
        )
        payload["mounted"] = True
        payload["compositionId"] = composition_id
    else:
        append_component_note(project, item, payload)
        update_project_manifest(
            project,
            {
                "kind": "registry-component",
                "name": item,
                "mounted": False,
                "written": payload.get("written", []),
            },
        )
        payload["mounted"] = False
    return payload


def _safe_slug(value: str) -> str:
    slug = re.sub(r"[^a-zA-Z0-9_-]+", "-", value.strip()).strip("-_").lower()
    return slug[:48] or "hyperframes-asset"


def _unique_file(path: Path) -> Path:
    if not path.exists():
        return path
    for index in range(1, 1000):
        candidate = path.with_name(f"{path.stem}_{index:03d}{path.suffix}")
        if not candidate.exists():
            return candidate
    raise BridgeError(f"Too many existing files with the same name: {path}")


def _unique_composition_id(project: Path, base_id: str) -> str:
    source = (project / "index.html").read_text(encoding="utf-8")
    folder = project / "compositions"
    for index in range(1000):
        candidate = base_id if index == 0 else f"{base_id}-{index:03d}"
        if f'data-composition-id="{candidate}"' not in source and not (folder / f"{candidate}.html").exists():
            return candidate
    raise BridgeError(f"Could not allocate a unique composition ID for {base_id}.")


def _newspaper_composition(
    composition_id: str,
    width: int,
    height: int,
    duration: float,
    publication: str,
    date: str,
    headline: str,
    excerpt: str,
    byline: str,
    source_url: str,
) -> str:
    publication_html = html_lib.escape(publication)
    date_html = html_lib.escape(date)
    headline_html = html_lib.escape(headline)
    byline_html = html_lib.escape(byline)
    excerpt_html = "".join(
        "<p>" + html_lib.escape(line) + "</p>"
        for line in excerpt.splitlines()
        if line.strip()
    )
    source_html = html_lib.escape(source_url)
    attribution = (
        f'<div class="sb-news-source">Source reference: {source_html}</div>'
        if source_url else
        '<div class="sb-news-source">Source URL not supplied</div>'
    )
    byline_block = f'<div class="sb-news-byline">By {byline_html}</div>' if byline else ""
    return f"""<template>
  <style>
    #root {{
      position: absolute;
      inset: 0;
      overflow: hidden;
      display: grid;
      place-items: center;
      background: transparent;
    }}
    .sb-news-paper {{
      position: relative;
      width: 82%;
      height: 84%;
      padding: 3.5% 4.2%;
      overflow: hidden;
      color: #171713;
      background-color: #e9e1cd;
      background-image:
        repeating-linear-gradient(0deg, rgba(65, 51, 28, .018) 0, rgba(65, 51, 28, .018) 1px, transparent 1px, transparent 4px),
        radial-gradient(ellipse at 18% 14%, rgba(255,255,255,.42), transparent 52%),
        radial-gradient(ellipse at 82% 88%, rgba(112,89,48,.09), transparent 46%);
      border: 1px solid rgba(61, 48, 28, .42);
      box-shadow: 0 24px 70px rgba(0,0,0,.32), inset 0 0 48px rgba(92,73,42,.08);
      font-family: Georgia, "Times New Roman", serif;
    }}
    .sb-news-kicker {{
      display: flex;
      justify-content: space-between;
      align-items: center;
      font: 700 15px/1.2 Arial, sans-serif;
      letter-spacing: .16em;
      text-transform: uppercase;
      color: #5b5141;
    }}
    .sb-news-masthead {{
      margin: 18px 0 10px;
      text-align: center;
      font-size: clamp(34px, 4.2vw, 76px);
      font-weight: 900;
      line-height: .94;
      letter-spacing: -.055em;
      text-transform: uppercase;
    }}
    .sb-news-rule {{
      height: 4px;
      border-top: 2px solid #1b1a16;
      border-bottom: 1px solid #1b1a16;
      margin: 14px 0 20px;
    }}
    .sb-news-date {{
      display: flex;
      justify-content: space-between;
      font: 700 13px/1.2 Arial, sans-serif;
      letter-spacing: .08em;
      text-transform: uppercase;
      color: #4e473b;
    }}
    .sb-news-headline {{
      margin: 26px 0 16px;
      max-width: 100%;
      font-size: clamp(36px, 4.8vw, 88px);
      line-height: .98;
      font-weight: 900;
      letter-spacing: -.045em;
      text-wrap: balance;
    }}
    .sb-news-byline {{
      margin: 12px 0 18px;
      font: 700 14px/1.3 Arial, sans-serif;
      letter-spacing: .08em;
      text-transform: uppercase;
    }}
    .sb-news-columns {{
      display: grid;
      grid-template-columns: 1.1fr .9fr;
      gap: 4%;
      border-top: 1px solid rgba(28,25,19,.65);
      padding-top: 18px;
      font-size: clamp(16px, 1.35vw, 24px);
      line-height: 1.35;
    }}
    .sb-news-columns p {{ margin: 0 0 12px; }}
    .sb-news-label {{
      display: inline-block;
      margin-bottom: 12px;
      padding: 5px 8px;
      border: 1px solid #8d3026;
      color: #8d3026;
      font: 700 11px/1 Arial, sans-serif;
      letter-spacing: .12em;
    }}
    .sb-news-source {{
      position: absolute;
      left: 4.2%;
      right: 4.2%;
      bottom: 3%;
      overflow-wrap: anywhere;
      border-top: 1px solid rgba(28,25,19,.55);
      padding-top: 8px;
      color: #5b5141;
      font: 11px/1.3 Arial, sans-serif;
    }}
    .sb-news-paper, .sb-news-paper * {{ box-sizing: border-box; }}
  </style>
  <div id="root" class="sb-news-root" data-composition-id="{composition_id}" data-width="{width}" data-height="{height}">
    <article class="sb-news-paper clip" data-start="0" data-duration="{_format_seconds(duration)}" data-track-index="0">
      <div class="sb-news-kicker">
        <span>VISUAL RECREATION</span>
        <span>DOCUMENTARY SOURCE CARD</span>
      </div>
      <div class="sb-news-masthead">{publication_html}</div>
      <div class="sb-news-rule"></div>
      <div class="sb-news-date"><span>{date_html}</span><span>Verify against original source</span></div>
      <h1 class="sb-news-headline">{headline_html}</h1>
      {byline_block}
      <div class="sb-news-columns">
        <div><span class="sb-news-label">ARCHIVE / REPORT</span>{excerpt_html}</div>
        <div><p>This is a designed visual recreation, not an original newspaper scan. Confirm the wording, publication, and date before using it as documentary evidence.</p></div>
      </div>
      {attribution}
    </article>
  </div>
  <script>
    window.__timelines = window.__timelines || {{}};
    const tl = gsap.timeline({{ paused: true }});
    tl.fromTo(".sb-news-masthead", {{ y: -28, opacity: 0 }}, {{ y: 0, opacity: 1, duration: .38, ease: "power3.out" }}, .12);
    tl.fromTo(".sb-news-headline", {{ y: 24, opacity: 0, clipPath: "inset(0 0 100% 0)" }}, {{ y: 0, opacity: 1, clipPath: "inset(0 0 0% 0)", duration: .48, ease: "power3.out" }}, .34);
    tl.fromTo(".sb-news-columns", {{ opacity: 0, y: 14 }}, {{ opacity: 1, y: 0, duration: .32, ease: "power2.out" }}, .72);
    window.__timelines["{composition_id}"] = tl;
  </script>
</template>
"""


def _timestamp(value: str) -> float:
    normalized = value.strip().replace(",", ".")
    parts = normalized.split(":")
    if len(parts) == 3:
        hours_text, minutes_text, seconds_text = parts
    elif len(parts) == 2:
        hours_text = "0"
        minutes_text, seconds_text = parts
    else:
        raise ValueError(f"Invalid subtitle timestamp: {value}")
    try:
        hours = int(hours_text)
        minutes = int(minutes_text)
        seconds = float(seconds_text)
    except ValueError as error:
        raise ValueError(f"Invalid subtitle timestamp: {value}") from error
    if hours < 0 or not 0 <= minutes < 60 or not math.isfinite(seconds) or not 0 <= seconds < 60:
        raise ValueError(f"Invalid subtitle timestamp: {value}")
    return hours * 3600 + minutes * 60 + seconds


def _load_words(path: Path) -> tuple[list[dict[str, Any]], bool]:
    raw = path.read_text(encoding="utf-8-sig")
    estimated = False
    if path.suffix.lower() in {".srt", ".vtt"} or raw.lstrip().startswith("WEBVTT"):
        blocks = re.split(r"\n\s*\n", raw.replace("\r\n", "\n").strip())
        words: list[dict[str, Any]] = []
        for block in blocks:
            lines = [line.strip() for line in block.splitlines() if line.strip()]
            time_line = next((line for line in lines if "-->" in line), None)
            if not time_line:
                continue
            left, right = [part.strip().split()[0] for part in time_line.split("-->", 1)]
            start, end = _timestamp(left), _timestamp(right)
            cue = " ".join(line for line in lines[lines.index(time_line) + 1:] if not line.startswith("NOTE"))
            tokens = cue.split()
            if not tokens or end <= start:
                continue
            estimated = estimated or len(tokens) > 1
            span = (end - start) / len(tokens)
            for index, token in enumerate(tokens):
                words.append({
                    "text": token,
                    "start": start + index * span,
                    "end": start + (index + 1) * span,
                })
        if not words:
            raise BridgeError(f"No timed subtitle cues were found in {path}.")
        return words, estimated

    try:
        data = json.loads(raw)
    except json.JSONDecodeError as error:
        raise BridgeError(f"Transcript must be word-level JSON, SRT, or VTT: {path}") from error
    if isinstance(data, dict):
        data = data.get("words") or data.get("segments") or data.get("transcript")
    if not isinstance(data, list):
        raise BridgeError("Transcript JSON must contain a words, segments, or transcript array.")
    words = []
    for item in data:
        if not isinstance(item, dict):
            continue
        text = str(item.get("text", item.get("word", ""))).strip()
        if not text:
            continue
        try:
            start = float(item["start"])
            end = float(item["end"])
        except (KeyError, TypeError, ValueError):
            continue
        if not math.isfinite(start) or not math.isfinite(end) or end <= start:
            continue
        tokens = text.split()
        if len(tokens) == 1:
            words.append({"text": text, "start": start, "end": end})
        else:
            estimated = True
            span = (end - start) / len(tokens)
            for index, token in enumerate(tokens):
                words.append({
                    "text": token,
                    "start": start + index * span,
                    "end": start + (index + 1) * span,
                })
    words.sort(key=lambda word: (word["start"], word["end"]))
    if not words:
        raise BridgeError("No usable timed words were found in the transcript.")
    return words, estimated


def _ends_sentence(text: str) -> bool:
    return text.rstrip("\"')]}").endswith((".", "!", "?"))


def group_words(words: list[dict[str, Any]], minimum: int = 3, maximum: int = 6, pause: float = 0.15) -> list[list[dict[str, Any]]]:
    if minimum < 1 or maximum < minimum:
        raise BridgeError("Caption word limits must satisfy 1 <= minimum <= maximum.")
    if not math.isfinite(pause) or pause < 0:
        raise BridgeError("Caption pause must be finite and non-negative.")
    ordered_words: list[dict[str, Any]] = []
    for word in words:
        try:
            start, end = float(word["start"]), float(word["end"])
            text = str(word["text"]).strip()
        except (KeyError, TypeError, ValueError) as error:
            raise BridgeError("Every caption word needs text, start, and end values.") from error
        if not text or not math.isfinite(start) or not math.isfinite(end) or end <= start:
            raise BridgeError("Caption words must have text and finite, increasing timestamps.")
        ordered_words.append({**word, "text": text, "start": start, "end": end})
    ordered_words.sort(key=lambda word: (word["start"], word["end"]))
    groups: list[list[dict[str, Any]]] = []
    current: list[dict[str, Any]] = []
    for word in ordered_words:
        if current:
            gap = max(0.0, float(word["start"]) - float(current[-1]["end"]))
            if len(current) >= maximum or gap >= pause or _ends_sentence(str(current[-1]["text"])):
                groups.append(current)
                current = []
        current.append(word)
    if current:
        groups.append(current)
    if len(groups) > 1 and len(groups[-1]) < minimum:
        previous, tail = groups[-2], groups[-1]
        gap = max(0.0, float(tail[0]["start"]) - float(previous[-1]["end"]))
        if len(previous) + len(tail) <= maximum and gap < pause and not _ends_sentence(str(previous[-1]["text"])):
            groups[-2:] = [previous + tail]
    return groups


def _captions_composition(
    composition_id: str,
    width: int,
    height: int,
    groups: list[list[dict[str, Any]]],
    font_size: int,
    bottom: int,
    style: str,
) -> tuple[str, float]:
    if not groups:
        raise BridgeError("No caption groups were generated from the transcript.")
    duration = 0.0
    group_markup = []
    for group_index, group in enumerate(groups):
        first = float(group[0]["start"])
        last = float(group[-1]["end"])
        group_start = max(0.1, first)
        group_end = max(group_start + 0.12, last + 0.12)
        duration = max(duration, group_end)
        spans = []
        for word in group:
            text = html_lib.escape(str(word["text"]))
            spans.append(
                f'<span class="sb-caption-word" data-start="{_format_seconds(float(word["start"]))}" '
                f'data-end="{_format_seconds(float(word["end"]))}">{text}</span>'
            )
        group_markup.append(
            f'<div id="sb-caption-group-{group_index:03d}" class="sb-caption-group clip" '
            f'data-start="{_format_seconds(group_start)}" '
            f'data-duration="{_format_seconds(group_end - group_start)}" data-track-index="0">'
            + " ".join(spans) + "</div>"
        )
    family = "Georgia, 'Times New Roman', serif" if style == "editorial" else "Arial, sans-serif"
    base_colour = "#fff4df" if style == "editorial" else "#ffffff"
    accent_colour = "#ffd34e"
    active_background = "rgba(255, 211, 78, .96)" if style == "highlight" else "transparent"
    active_text = "#171717" if style == "highlight" else accent_colour
    source = f"""<template>
  <style>
    #root {{ position: absolute; inset: 0; overflow: hidden; background: transparent; }}
    .sb-caption-stage {{ position: absolute; inset: 0; pointer-events: none; }}
    .sb-caption-group {{
      position: absolute;
      left: 5%;
      right: 5%;
      bottom: {bottom}px;
      text-align: center;
      color: {base_colour};
      font-family: {family};
      font-size: {font_size}px;
      font-weight: 800;
      line-height: 1.16;
      letter-spacing: .005em;
      text-shadow: 0 3px 12px rgba(0,0,0,.82), 0 1px 2px rgba(0,0,0,.95);
      opacity: 0;
      white-space: normal;
    }}
    .sb-caption-word {{ display: inline-block; margin: 0 .13em; padding: .025em .04em; }}
  </style>
  <div id="root" class="sb-caption-stage" data-composition-id="{composition_id}" data-width="{width}" data-height="{height}">
    {"".join(group_markup)}
  </div>
  <script>
    window.__timelines = window.__timelines || {{}};
    const tl = gsap.timeline({{ paused: true }});
    document.querySelectorAll(".sb-caption-group").forEach((group) => {{
      const start = Number(group.dataset.start);
      const end = start + Number(group.dataset.duration);
      tl.fromTo(group, {{ opacity: 0, y: 14 }}, {{ opacity: 1, y: 0, duration: .16, ease: "power3.out" }}, start);
      if ("{style}" !== "clean") {{
        group.querySelectorAll(".sb-caption-word").forEach((word) => {{
          const wordStart = Number(word.dataset.start);
          const wordEnd = Number(word.dataset.end);
          tl.set(word, {{ color: "{active_text}", backgroundColor: "{active_background}" }}, wordStart);
          tl.set(word, {{ color: "{base_colour}", backgroundColor: "transparent" }}, wordEnd);
        }});
      }}
      tl.to(group, {{ opacity: 0, y: -6, duration: .12, ease: "power2.in" }}, Math.max(start, end - .12));
    }});
    window.__timelines["{composition_id}"] = tl;
  </script>
</template>
"""
    return source, duration


def _write_custom_composition(
    project: Path,
    file_stem: str,
    composition_id: str,
    source: str,
    duration: float,
    start: float,
    width: int,
    height: int,
    track_index: int = 0,
) -> Path:
    if start < 0 or duration <= 0 or track_index < 0:
        raise BridgeError("Start must be non-negative, duration positive, and track index non-negative.")
    folder = project / "compositions"
    folder.mkdir(parents=True, exist_ok=True)
    path = _unique_file(folder / f"{file_stem}.html")
    write_exclusive(path, source)
    relative_path = path.relative_to(project).as_posix()
    snippet = (
        f'<div id="{composition_id}-host" data-composition-id="{composition_id}" '
        f'data-composition-src="{relative_path}" data-start="{_format_seconds(start)}" '
        f'data-duration="{_format_seconds(duration)}" data-track-index="{track_index}" '
        f'data-width="{width}" data-height="{height}"></div>'
    )
    inject_mount(project, snippet, start, duration, track_index)
    update_project_manifest(
        project,
        {
            "kind": "custom-composition",
            "name": file_stem,
            "compositionId": composition_id,
            "compositionPath": relative_path,
            "start": start,
            "duration": duration,
            "trackIndex": track_index,
        },
    )
    return path


def verify_media(path: Path) -> dict[str, Any]:
    ffprobe = shutil.which("ffprobe")
    if not ffprobe:
        raise BridgeError("ffprobe was not found. Install FFmpeg and ensure ffprobe is on PATH.")
    result = subprocess.run(
        [
            ffprobe, "-v", "error",
            "-show_entries", "format=duration:stream=codec_type,codec_name,width,height,avg_frame_rate,pix_fmt",
            "-of", "json", str(path),
        ],
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=60,
        check=False,
    )
    if result.returncode != 0:
        raise BridgeError(f"ffprobe could not verify the rendered asset: {result.stderr.strip()}")
    payload = json.loads(result.stdout)
    streams = payload.get("streams", [])
    video = next((stream for stream in streams if stream.get("codec_type") == "video"), None)
    if not video or not video.get("width") or not video.get("height"):
        raise BridgeError("Rendered output has no readable video stream.")
    duration = float(payload.get("format", {}).get("duration") or 0)
    if duration <= 0:
        raise BridgeError("Rendered output has no valid duration.")
    return {
        "duration": duration,
        "width": video["width"],
        "height": video["height"],
        "fps": video.get("avg_frame_rate"),
        "codec": video.get("codec_name"),
        "pixelFormat": video.get("pix_fmt"),
    }


def render_project(
    project_path: Path,
    output: Path | None,
    output_format: str,
    quality: str,
    fps: int,
    scene_builder_project: Path | None = None,
    export_dir: Path | None = None,
) -> Path:
    project = require_project(project_path)
    if output_format not in {"mp4", "webm", "mov"}:
        raise BridgeError("Output format must be mp4, webm, or mov.")
    if not 1 <= fps <= 240:
        raise BridgeError("FPS must be between 1 and 240.")

    check_payload = parse_json_output(run_cli(["check", "--json"], cwd=project, timeout=900), "check")
    if not check_payload.get("ok", False) or check_payload.get("browserSkipped", False):
        raise BridgeError(
            "HyperFrames check did not pass. Fix the reported lint/runtime/layout/motion findings "
            "before rendering. Check report: " + json.dumps(check_payload, ensure_ascii=False)[:3500]
        )

    if output is not None:
        target = output.expanduser()
        if not target.is_absolute():
            target = project / target
    elif scene_builder_project is not None:
        target = scene_builder_project.expanduser().resolve() / "Clips" / "HyperFrames" / f"{_safe_slug(project.name)}.{output_format}"
    elif export_dir is not None:
        target = export_dir.expanduser().resolve() / f"{_safe_slug(project.name)}.{output_format}"
    else:
        target = project / "renders" / f"{_safe_slug(project.name)}.{output_format}"
    target.parent.mkdir(parents=True, exist_ok=True)
    target = _unique_file(target)

    run_cli(
        [
            "render", "--format", output_format, "--output", str(target),
            "--quality", quality, "--fps", str(fps),
        ],
        cwd=project,
        timeout=3600,
    )
    if not target.is_file() or target.stat().st_size <= 0:
        raise BridgeError(f"HyperFrames reported success but the output file is missing or empty: {target}")
    metadata = verify_media(target)
    sidecar = target.with_suffix(target.suffix + ".hyperframes.json")
    write_atomic(
        sidecar,
        json.dumps(
            {
                "schemaVersion": 1,
                "engine": "HyperFrames",
                "sourceProject": str(project),
                "output": str(target),
                "format": output_format,
                "quality": quality,
                "metadata": metadata,
            },
            indent=2,
        ) + "\n",
    )
    return target


def validate_motion_ledger(path: Path) -> tuple[list[str], list[str]]:
    try:
        data = json.loads(path.read_text(encoding="utf-8-sig"))
    except (OSError, json.JSONDecodeError) as error:
        raise BridgeError(f"Could not read motion ledger {path}: {error}") from error
    if not isinstance(data, dict) or data.get("version") != 1:
        raise BridgeError("Motion ledger must be a JSON object with version: 1.")
    scenes = data.get("scenes")
    if not isinstance(scenes, list) or len(scenes) < 2:
        raise BridgeError("Motion ledger needs at least two scenes to validate a seam.")
    errors: list[str] = []
    warnings: list[str] = []
    for index, (left, right) in enumerate(zip(scenes, scenes[1:]), start=1):
        if not isinstance(left, dict) or not isinstance(right, dict):
            errors.append(f"Seam {index}: each scene must be an object.")
            continue
        outgoing = left.get("exit", {})
        incoming = right.get("entry", {})
        if not isinstance(outgoing, dict) or not isinstance(incoming, dict):
            errors.append(f"Seam {index}: entry and exit must be objects.")
            continue
        left_id = str(left.get("id", f"scene-{index}"))
        right_id = str(right.get("id", f"scene-{index + 1}"))
        if outgoing.get("axis") != incoming.get("axis"):
            errors.append(f"{left_id} -> {right_id}: motion axis changes across the cut.")
        if outgoing.get("direction") != incoming.get("direction"):
            errors.append(f"{left_id} -> {right_id}: motion direction is mirrored across the cut.")
        if outgoing.get("phase") != "mid-motion" or incoming.get("phase") != "mid-motion":
            errors.append(f"{left_id} -> {right_id}: both sides of the seam must be moving at the cut.")
        try:
            exit_speed = float(outgoing.get("speed", 0))
            entry_speed = float(incoming.get("speed", 0))
            if (
                not math.isfinite(exit_speed)
                or not math.isfinite(entry_speed)
                or exit_speed <= 0
                or entry_speed <= 0
            ):
                errors.append(f"{left_id} -> {right_id}: seam speeds must be finite and greater than zero.")
            elif entry_speed < exit_speed * 0.5:
                warnings.append(f"{left_id} -> {right_id}: incoming speed is below 50% of outgoing speed.")
        except (TypeError, ValueError):
            errors.append(f"{left_id} -> {right_id}: seam speeds must be numeric.")
        if outgoing.get("axis") == "z":
            for edge_name, edge in (("exit", outgoing), ("entry", incoming)):
                delta = edge.get("scale_delta")
                direction = edge.get("direction")
                if delta is not None:
                    try:
                        value = float(delta)
                        if not math.isfinite(value):
                            errors.append(f"{left_id} -> {right_id}: Z-axis {edge_name} scale_delta must be finite.")
                        elif (direction == "push" and value <= 0) or (direction == "pull" and value >= 0):
                            errors.append(f"{left_id} -> {right_id}: Z-axis {edge_name} scale sign contradicts its direction.")
                    except (TypeError, ValueError):
                        errors.append(f"{left_id} -> {right_id}: Z-axis scale_delta must be numeric.")
    return errors, warnings


def command_doctor(_: argparse.Namespace) -> int:
    payload = parse_json_output(run_cli(["doctor", "--json"], cwd=Path.cwd(), timeout=300), "doctor")
    print(json.dumps(payload, indent=2, ensure_ascii=False))
    return 0 if payload.get("ok", False) else 1


def command_catalog(args: argparse.Namespace) -> int:
    query = args.query or CATEGORY_QUERIES[args.category]
    command = ["catalog", "--query", query, "--json"]
    if args.type:
        command.extend(["--type", args.type])
    output = run_cli(command, cwd=Path.cwd(), timeout=300)
    payload = parse_json_output(output, "catalog")
    print(json.dumps({"category": args.category, "query": query, "results": payload}, indent=2, ensure_ascii=False))
    return 0


def command_init(args: argparse.Namespace) -> int:
    project = init_project(args.project, args.resolution)
    print(f"HyperFrames project ready: {project}")
    return 0


def command_add(args: argparse.Namespace) -> int:
    variables = json.loads(args.variables) if args.variables else None
    result = add_registry_item(
        args.project,
        args.item,
        start=args.start,
        duration=args.duration,
        track_index=args.track_index,
        variables=variables,
    )
    print(json.dumps(result, indent=2, ensure_ascii=False))
    if result.get("mounted"):
        print(f"Mounted in {args.project.expanduser().resolve() / 'index.html'}")
    else:
        print("Component installed; see HYPERFRAMES_COMPONENTS.md for manual scene wiring.")
    return 0


def command_newspaper(args: argparse.Namespace) -> int:
    project = init_project(args.project, args.resolution)
    if args.duration <= 0 or args.start < 0 or args.track_index < 0:
        raise BridgeError("Duration must be positive; start and track index must be non-negative.")
    if args.source_url:
        parsed = urlparse(args.source_url)
        if parsed.scheme not in {"http", "https"} or not parsed.netloc:
            raise BridgeError("--source-url must be an http or https URL.")
    width, height = RESOLUTIONS[args.resolution]
    base_id = "sb-newspaper-" + _safe_slug(args.headline)[:24]
    composition_id = _unique_composition_id(project, base_id)
    html = _newspaper_composition(
        composition_id, width, height, args.duration,
        args.publication, args.date, args.headline, args.excerpt,
        args.byline, args.source_url,
    )
    path = _write_custom_composition(
        project, composition_id, composition_id, html,
        args.duration, args.start, width, height, args.track_index,
    )
    print(f"Newspaper source-card composition created: {path}")
    print("The card is labelled as a visual recreation; verify all source details before documentary use.")
    return 0


def command_captions(args: argparse.Namespace) -> int:
    project = init_project(args.project, args.resolution)
    transcript = args.transcript.expanduser().resolve()
    if not transcript.is_file():
        raise BridgeError(f"Transcript file not found: {transcript}")
    if args.font_size < 12 or args.bottom < 0 or args.track_index < 0:
        raise BridgeError("Font size must be at least 12px; bottom margin and track index must be non-negative.")
    words, estimated = _load_words(transcript)
    groups = group_words(words, args.min_words, args.max_words, args.pause)
    width, height = RESOLUTIONS[args.resolution]
    base_id = "sb-captions-" + _safe_slug(project.name)[:24]
    composition_id = _unique_composition_id(project, base_id)
    html, duration = _captions_composition(
        composition_id, width, height, groups,
        args.font_size, args.bottom, args.style,
    )
    path = _write_custom_composition(
        project, composition_id, composition_id, html,
        duration, 0, width, height, args.track_index,
    )
    print(f"Caption overlay created: {path}")
    print(f"Groups: {len(groups)} | words: {len(words)} | font: {args.font_size}px | style: {args.style}")
    if estimated:
        print("Warning: some word timings were estimated from cue/segment boundaries; review sync before export.")
    return 0


def command_motion_check(args: argparse.Namespace) -> int:
    errors, warnings = validate_motion_ledger(args.ledger.expanduser().resolve())
    for warning in warnings:
        print("WARNING: " + warning)
    for error in errors:
        print("ERROR: " + error)
    if not errors and not warnings:
        print("Motion ledger passed the seam continuity checks.")
    return 1 if errors else 0


def command_transcribe(args: argparse.Namespace) -> int:
    project = require_project(args.project)
    source = args.input.expanduser().resolve()
    if not source.is_file():
        raise BridgeError(f"Media file not found: {source}")
    command = ["transcribe", str(source), "--dir", str(project), "--model", args.model, "--json"]
    if args.language:
        command.extend(["--language", args.language])
    if args.to:
        command.extend(["--to", args.to])
    output = run_cli(command, cwd=project, timeout=args.timeout)
    print(output)
    return 0


def command_audio(args: argparse.Namespace) -> int:
    source = args.input.expanduser().resolve()
    if not source.is_file():
        raise BridgeError(f"Audio file not found: {source}")
    print(run_cli(["audio", str(source)], cwd=source.parent, timeout=300))
    return 0


def command_grade(args: argparse.Namespace) -> int:
    project = require_project(args.project)
    try:
        grading = json.loads(args.grading)
    except json.JSONDecodeError as error:
        raise BridgeError("--grading must be a valid JSON object.") from error
    if not isinstance(grading, dict):
        raise BridgeError("--grading must be a JSON object.")
    command = [
        "media-treatment", "--project", str(project), "--selector", args.selector,
        "--grading", json.dumps(grading, ensure_ascii=False), "--json",
    ]
    command.append("--apply" if args.apply else "--dry-run")
    print(run_cli(command, cwd=project, timeout=300))
    if not args.apply:
        print("Dry run only. Re-run with --apply to write the grade into the composition.")
    return 0


def command_render(args: argparse.Namespace) -> int:
    output = render_project(
        args.project, args.output, args.format, args.quality, args.fps,
        scene_builder_project=args.scene_builder_project,
        export_dir=args.export_dir,
    )
    print(f"Verified HyperFrames asset: {output}")
    if args.scene_builder_project:
        print("Import it in Scene Builder through Media Bin -> Import, then place it on the timeline.")
    return 0


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="Create and export HyperFrames motion-graphics assets for Scene Builder."
    )
    commands = parser.add_subparsers(dest="command", required=True)

    doctor = commands.add_parser("doctor", help="Check Node, FFmpeg, Chrome and HyperFrames readiness.")
    doctor.set_defaults(handler=command_doctor)

    catalog = commands.add_parser("catalog", help="Search the HyperFrames registry by integration category.")
    catalog.add_argument("category", choices=sorted(CATEGORY_QUERIES))
    catalog.add_argument("--query", help="Override the category's English registry search query.")
    catalog.add_argument("--type", choices=("block", "component"))
    catalog.set_defaults(handler=command_catalog)

    init = commands.add_parser("init", help="Create a HyperFrames project without installing agent skills.")
    init.add_argument("--project", type=Path, required=True)
    init.add_argument("--resolution", choices=sorted(RESOLUTIONS), default="landscape")
    init.set_defaults(handler=command_init)

    add = commands.add_parser("add", help="Install a registry item and mount blocks into the project timeline.")
    add.add_argument("--project", type=Path, required=True)
    add.add_argument("--item", required=True)
    add.add_argument("--variables", help="JSON object of registry variable values.")
    add.add_argument("--start", type=float, default=0)
    add.add_argument("--duration", type=float)
    add.add_argument("--track-index", type=int, default=0)
    add.set_defaults(handler=command_add)

    newspaper = commands.add_parser("newspaper", help="Create a documentary newspaper-style source-card composition.")
    newspaper.add_argument("--project", type=Path, required=True)
    newspaper.add_argument("--publication", required=True)
    newspaper.add_argument("--date", required=True)
    newspaper.add_argument("--headline", required=True)
    newspaper.add_argument("--excerpt", default="")
    newspaper.add_argument("--byline", default="")
    newspaper.add_argument("--source-url", default="")
    newspaper.add_argument("--duration", type=float, default=7)
    newspaper.add_argument("--start", type=float, default=0)
    newspaper.add_argument("--track-index", type=int, default=0)
    newspaper.add_argument("--resolution", choices=sorted(RESOLUTIONS), default="landscape")
    newspaper.set_defaults(handler=command_newspaper)

    captions = commands.add_parser("captions", help="Build a transparent animated caption overlay from timed text.")
    captions.add_argument("--project", type=Path, required=True)
    captions.add_argument("--transcript", type=Path, required=True)
    captions.add_argument("--style", choices=("clean", "highlight", "karaoke", "editorial"), default="highlight")
    captions.add_argument("--font-size", type=int, default=50)
    captions.add_argument("--bottom", type=int, default=80)
    captions.add_argument("--min-words", type=int, default=3)
    captions.add_argument("--max-words", type=int, default=6)
    captions.add_argument("--pause", type=float, default=0.15)
    captions.add_argument("--track-index", type=int, default=0)
    captions.add_argument("--resolution", choices=sorted(RESOLUTIONS), default="landscape")
    captions.set_defaults(handler=command_captions)

    motion = commands.add_parser("motion-check", help="Validate a motion ledger for continuous scene seams.")
    motion.add_argument("--ledger", type=Path, required=True)
    motion.set_defaults(handler=command_motion_check)

    transcribe = commands.add_parser("transcribe", help="Run HyperFrames local transcription for a media file.")
    transcribe.add_argument("--project", type=Path, required=True)
    transcribe.add_argument("--input", type=Path, required=True)
    transcribe.add_argument("--model", default="small.en")
    transcribe.add_argument("--language")
    transcribe.add_argument("--to", choices=("srt", "vtt"))
    transcribe.add_argument("--timeout", type=int, default=1800)
    transcribe.set_defaults(handler=command_transcribe)

    audio = commands.add_parser("audio", help="Inspect a local audio file with HyperFrames.")
    audio.add_argument("--input", type=Path, required=True)
    audio.set_defaults(handler=command_audio)

    grade = commands.add_parser("grade", help="Preview or apply a local HyperFrames media treatment.")
    grade.add_argument("--project", type=Path, required=True)
    grade.add_argument("--selector", required=True)
    grade.add_argument("--grading", required=True, help="Validated HyperFrames grading JSON.")
    grade.add_argument("--apply", action="store_true", help="Apply the grade. Without this flag, run a dry-run.")
    grade.set_defaults(handler=command_grade)

    render = commands.add_parser("render", help="Check, render, verify and optionally export to Scene Builder.")
    render.add_argument("--project", type=Path, required=True)
    render.add_argument("--format", choices=("mp4", "webm", "mov"), default="mp4")
    render.add_argument("--quality", choices=("draft", "looks", "delivery", "standard", "high"), default="looks")
    render.add_argument("--fps", type=int, default=30)
    render.add_argument("--output", type=Path)
    render.add_argument("--scene-builder-project", type=Path)
    render.add_argument("--export-dir", type=Path)
    render.set_defaults(handler=command_render)
    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    try:
        return int(args.handler(args))
    except (BridgeError, OSError, ValueError, json.JSONDecodeError) as error:
        print(f"HyperFrames bridge: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
