#!/usr/bin/env python3
"""Select independent source stages and summarize their actual job steps."""
import argparse
import json
import os
from pathlib import Path
import subprocess

STAGES = ("project", "canvas", "text", "effects", "builder", "slint",
          "syntax", "worker", "animation_ui", "layout_ui", "caption_ui",
          "home_ui", "builder_ui")
STATIC = {"slint", "syntax", "animation_ui", "layout_ui", "caption_ui",
          "home_ui", "builder_ui"}


def select(resume="full", explicit=""):
    if resume != "full" and resume not in STAGES:
        raise ValueError("Unknown resume stage: " + resume)
    selected = ([s.strip() for s in explicit.split(",")] if explicit.strip()
                else list(STAGES[0 if resume == "full" else STAGES.index(resume):]))
    if not selected or any(s not in STAGES for s in selected):
        raise ValueError("Invalid stage selection: " + explicit)
    return [s for s in STAGES if s in selected]


def report(jobs, sha):
    lines = ["# SceneBuilder source verification", "", "Commit: " + sha, "",
             "| Stage | Verification | Result | Evidence |",
             "|---|---|---|---|"]
    for stage in STAGES:
        matching = [j for j in jobs if j["name"].split(" / ")[-1] == f"source-tests ({stage})"]
        result, evidence = "unverified (not selected)", "-"
        if matching:
            job = matching[-1]
            conclusion = job.get("conclusion")
            # A green job with every verification step skipped is not a pass.
            checks = [s for s in job.get("steps", []) if s["name"] in CHECK_STEPS[stage]]
            if conclusion == "success":
                result = ("passed" if {s["name"] for s in checks} == CHECK_STEPS[stage]
                          and all(s.get("conclusion") == "success" for s in checks)
                          else "skipped / unverified")
            else:
                result = conclusion or job.get("status", "unverified")
            evidence = f"[job]({job['html_url']})"
        kind = "source contract / compilation" if stage in STATIC else "runtime tests"
        lines.append(f"| {stage} | {kind} | {result} | {evidence} |")
    lines += ["", "This reports selected source checks only. Packaged EXE handshake,",
              "hardware GPU rendering and visual playback require separate verification."]
    return "\n".join(lines) + "\n"


CHECK_STEPS = {
    "project": {"Rust project, compatibility and undo tests"},
    "canvas": {"Fixed Canvas viewport native GPU/reference parity"},
    "text": {"Native glyph rendering"},
    "effects": {"Complete effect catalogue fixtures"},
    "builder": {"Real C Builder cached planner and document-writing tests (probe IO unavailable)"},
    "slint": {"Compile complete Slint tree without linking the application"},
    "syntax": {"Rust syntax and new module formatting"},
    "worker": {"Worker source regressions"},
    **{s: {s.replace("_ui", " UI contract")} for s in STAGES if s.endswith("_ui")},
}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--report-run")
    args = parser.parse_args()
    if args.report_run:
        jobs, page = [], 1
        while True:
            raw = subprocess.check_output([
                "gh", "api", f"repos/{os.environ['GITHUB_REPOSITORY']}/actions/runs/"
                f"{args.report_run}/jobs?per_page=100&page={page}"], text=True)
            batch = json.loads(raw)["jobs"]
            jobs.extend(batch)
            if len(batch) < 100:
                break
            page += 1
        content = report(jobs, os.environ["GITHUB_SHA"])
        Path("source-test-results.md").write_text(content, encoding="utf-8")
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as out:
            out.write(content)
    else:
        stages = select(os.environ.get("RESUME_FROM", "full"),
                        os.environ.get("ONLY_STAGES", ""))
        with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as out:
            out.write("stages=" + json.dumps(stages) + "\n")
        print("Selected stages: " + ", ".join(stages))


if __name__ == "__main__":
    main()
