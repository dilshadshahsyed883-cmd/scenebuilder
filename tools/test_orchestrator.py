#!/usr/bin/env python3
"""Manual source-test planner. GitHub step results are the ledger, not run-level badges."""
import argparse
import ast
from dataclasses import dataclass
import json
import os
from pathlib import Path
import re
import subprocess
from urllib.parse import urlencode

import yaml

WORKFLOWS = ".github/workflows/"
CRATES = "upstream/src/crates/"
DESKTOP = CRATES + "concat/"
PROJECT = CRATES + "concat-project/"
CORE = CRATES + "concat-core/"
PLANNED = "concat-planned-source.yml"
NATIVE = "c-builder-source-check.yml"
WINDOWS = "concat-windows-regression.yml"
MCP = "concat-mcp-source.yml"
GROQ_MCP = "concat-groq-mcp-source.yml"
GROQ_DESKTOP = "concat-groq-desktop-source.yml"
# These standalone static assertions are not inputs to the renderer or other tests.
UI_TESTS = {
    "animation_ui": "test_ui_animation_captions_contract.py",
    "layout_ui": "test_ui_shared_layout_contract.py",
    "caption_ui": "test_caption_preset_ui_71.py",
    "home_ui": "test_home_project_layout.py",
    "builder_ui": "test_c_builder_linked_ui_contract.py",
}
UI_FILES = {DESKTOP + "tests/" + v: k for k, v in UI_TESTS.items()}


@dataclass(frozen=True)
class Gate:
    key: str
    workflow: str
    job_id: str
    job_name: str
    steps: tuple
    # None means any production change may invalidate the proof.
    paths: tuple | None = None


def gate(key, workflow, job_id, job_name, steps, paths=None):
    return Gate(key, workflow, job_id, job_name,
                (steps,) if isinstance(steps, str) else tuple(steps), paths)


project_inputs = (PROJECT, CORE)
builder_inputs = project_inputs + (DESKTOP + "src/c_builder.rs",
                                  "tools/cbuilder-source-check/")
desktop_inputs = (DESKTOP, CRATES + "concat-api/", PROJECT, CORE)
worker_inputs = desktop_inputs + (CRATES + "concat-effects/", CRATES + "concat-render/",
    CRATES + "concat-text/", "cloud_render/", "scenebuilder_gpu/", "tools/cbuilder-source-check/")
planned_steps = {
    "project": ("Rust project, compatibility and undo tests", project_inputs),
    "canvas": ("Fixed Canvas viewport native GPU/reference parity", project_inputs +
               (CRATES + "concat-render/", CRATES + "concat-effects/")),
    "text": ("Native glyph rendering", (CRATES + "concat-text/",)),
    "effects": ("Complete effect catalogue fixtures", project_inputs + (CRATES + "concat-effects/",)),
    "builder": ("Real C Builder cached planner and document-writing tests (probe IO unavailable)", builder_inputs),
    "slint": ("Compile complete Slint tree without linking the application",
              (DESKTOP, "tools/slint-source-check/")),
    "syntax": ("Rust syntax and new module formatting", desktop_inputs),
    "worker": ("Worker source regressions", worker_inputs),
    **{k: (k.replace("_ui", " UI contract"), desktop_inputs) for k in UI_TESTS},
}
GATES = [gate(k, PLANNED, "source-tests", "source-tests", v[0], v[1])
         for k, v in planned_steps.items()]
for stage in ("compile", "mcp", "builder", "features", "gui"):
    GATES.append(gate("native_" + stage, NATIVE, "native-test-matrix",
        "Native verification", "Run isolated regression suite"))
for key, step in (
    ("project", "Test project editing and persistence"),
    ("mcp", "Test live MCP opt-in and transport"),
    ("tunnel", "Test ChatGPT tunnel configuration and loopback readiness"),
    ("host", "Test Recent Projects rename, forget and manifest safety"),
):
    GATES.append(gate("windows_" + key, WINDOWS, "windows-regression",
        "Windows regression (" + key + ")", step,
        project_inputs if key == "project" else None))
GATES += [
    gate("windows_mcp_full", MCP, "mcp-schema-and-contracts", "mcp-schema-and-contracts",
         ("MCP production library compilation (no EXE)",
          "MCP native operation and schema regression tests (library only)")),
    gate("groq_transcript", GROQ_MCP, "narration-read", "narration-read",
         "Actual paginated transcript contract", project_inputs),
    gate("groq_mcp_syntax", GROQ_MCP, "narration-read", "narration-read",
         "Parse modified MCP and native Rust sources without EXE",
         desktop_inputs + (CRATES + "concat-mcp/",)),
    gate("groq_desktop", GROQ_DESKTOP, "groq-timing", "groq-timing",
         ("Actual timing conversion and rejection tests (no desktop build)",
          "Parse touched Rust sources"), desktop_inputs),
    gate("groq_zip", "concat-groq-targeted.yml", "groq-zip-contract", "groq-zip-contract",
         "Test existing ZIP contract and Groq transcript reuse",
         (DESKTOP + "src/concat_gpu_client.ps1", DESKTOP + "tests/test_groq_zip_reuse.ps1",
          DESKTOP + "tests/test_offline_zip_only.ps1", "scenebuilder_gpu/")),
    gate("offline_zip", "concat-offline-zip-tests.yml", "offline-zip-contract",
         "offline-zip-contract", (
             "Verify both bundled clients are identical and parse correctly",
             "Run offline ZIP parity and isolation regression tests",
             "Verify authenticated GPU caption retry/cancel without network",
             "Verify strict EXE render contract negotiation without network",
             "Verify friendly names and collision-safe downloads without network"),
         (DESKTOP + "src/concat_gpu_client.ps1", DESKTOP + "tests/", "scenebuilder_gpu/", "cloud_render/")),
    gate("home_windows", "concat-home-project-management-tests.yml", "windows-recycle-bin",
         "windows-recycle-bin", "Windows filesystem protections and actual Recycle Bin test",
         (CRATES + "concat-host/", "tools/home-project-source-check/")),
    gate("home_linux", "concat-home-project-management-tests.yml", "rust-filesystem-and-ui",
         "rust-filesystem-and-ui", ("Python Home UI and compatibility regression checks",
          "Rust syntax of changed source modules (no app build)",
          "Execute production Rust filesystem unit tests without FFmpeg or EXE",
          "Compile Slint UI source tree (no EXE)"),
         desktop_inputs + (CRATES + "concat-host/", "tools/home-project-source-check/",
                           "tools/slint-source-check/")),
    gate("gpu_windows", WINDOWS, "gpu-contract-preflight", "gpu-contract-preflight",
         ("Verify embedded GPU bundle contract",
          "Regression tests - offline Cancel/Delete and live GPU progress"),
         (DESKTOP + "src/concat_gpu_client.ps1", DESKTOP + "tests/", "scenebuilder_gpu/", "cloud_render/")),
]
# Additional source-only suites retain their exact existing execution definitions.
# Use conservative invalidation until per-suite dependency scopes are audited.
ADDITIONAL_SOURCE_SUITES = (
    ("canvas_native", "concat-canvas-group03-check.yml", "native-engine",
     ("Parse edited Rust files", "Check native Canvas and Basic/Physics project tests")),
    ("caption_presets", "concat-caption-presets-source.yml", "caption-source-regressions",
     ("Python source and nine-caption UI contracts", "Native caption schema, save/reopen, Undo/Redo and artifact tests", "Slint complete source tree syntax (no app build)", "Rust source parse only (no EXE)")),
    ("gpu_captions", "concat-gpu-captions-source.yml", "captions-source-only",
     ("Check source syntax", "Run mocked ASR, caption renderer and worker API tests (no Docker or GPU)")),
    ("gpu_concurrency", "concat-gpu-concurrency-tests.yml", "concurrency",
     ("Check Python syntax", "Run serial and parallel worker regressions")),
    ("gpu_png", "concat-gpu-png-support-tests.yml", "png-zip-source-only",
     ("Compile GPU worker source", "JPEG/PNG decode, alpha, actual ZIP and legacy retry", "Windows preflight to worker feature-validation parity")),
    ("groq_editor", "concat-groq-editor-wiring.yml", "editor-wiring",
     ("Parse edited Rust modules (no EXE or native typecheck)", "Slint UI source check only", "Existing caption UI contract")),
)
GATES.extend(gate(key, workflow, job, job, steps)
             for key, workflow, job, steps in ADDITIONAL_SOURCE_SUITES)
# Old workflow paths remain historical evidence identifiers after consolidation.
MERGED_SUITES = {key: workflow for key, workflow, _, _ in ADDITIONAL_SOURCE_SUITES}

# Routing-only steps do not execute production checks. Execution inputs are
# otherwise compared, including setup actions, pinned versions and job env.
ROUTING = {"Classify exact PR diff (fail closed)", "Select source checks from changed paths",
           "Select explicit resume stage", "Validate selected native stages"}
WORKER_PREREQS = {"Regenerate native worker fixtures when earlier stages were skipped",
                  "Build shared animation generator for CUDA manifest parity"}
KNOWN_STEPS = {s for g in GATES for s in g.steps} | ROUTING | WORKER_PREREQS | {
    "Native glyph rendering and complete effect catalogue fixtures",
}
# Historical split of a combined step: successful cargo subcommand must be
# verified from the actual log, never from a failed step badge alone.
LEGACY_GLYPH = "Native glyph rendering and complete effect catalogue fixtures"


def capture(*argv):
    return subprocess.check_output(argv, text=True, encoding="utf-8")


def git(*argv):
    return capture("git", *argv)


def relevant(g, path):
    # Changes to the evidence reader or command guard invalidate all evidence.
    if path in ("tools/test_orchestrator.py", "tools/run_verified_tests.py"):
        return True
    if path.startswith(WORKFLOWS) or path == "docs/test-orchestrator.md":
        return False  # actual workflow execution signature checked separately
    if path in UI_FILES:
        # Worker reads UI/source contracts but does not execute these standalone scripts.
        return g.key == UI_FILES[path] or g.key == "home_linux" and UI_FILES[path] == "home_ui"
    if path.startswith(("docs/", "upstream/docs/")) or path in ("README.md", "CONTRIBUTING.md"):
        return False
    if path.startswith("cloud_render/scenebuilder/tests/"):
        # Shared fixtures and test helpers can affect every GPU source suite.
        return g.paths is None or g.key in (
            "worker", "offline_zip", "gpu_windows", "groq_zip")
    if g.paths is None:
        return True
    if any(path.startswith(prefix) for prefix in g.paths):
        return True
    # All workspace manifests, lockfiles, toolchain/build helpers and
    # unclassified paths invalidate rather than silently certifying a pass.
    if path.startswith(CRATES):
        known = {"concat", "concat-api", "concat-core", "concat-effects", "concat-export",
                 "concat-host", "concat-mcp", "concat-media", "concat-project", "concat-render",
                 "concat-server", "concat-speech", "concat-text", "concat-vision"}
        crate = path[len(CRATES):].split("/", 1)[0]
        return crate not in known or path.endswith("/Cargo.toml") or path.endswith("/build.rs")
    if path.startswith(("cloud_render/", "scenebuilder_gpu/")):
        return False
    return True


def normalize_step(step):
    # Selection conditions change when resuming; actual executed command,
    # environment, runtime and working directory must match.
    return {k: v for k, v in step.items() if k != "if"}


def signature(g, document, legacy=False):
    job = document.get("jobs", {}).get(g.job_id)
    if job is None:
        return None
    steps = job["steps"]
    targets = list(g.steps)
    if legacy and g.key == "text":
        targets = [LEGACY_GLYPH]
    selected = [normalize_step(s) for s in steps if s.get("name") in targets]
    if len(selected) != len(targets):
        return None
    if legacy:
        command = "cargo test --locked -p concat-text --lib"
        if selected[0].get("run", "").splitlines()[0] != command:
            return None
        selected[0]["name"] = g.steps[0]
        selected[0]["run"] = command
    setup = [normalize_step(s) for s in steps
             if not str(s.get("uses", "")).startswith("Swatinem/rust-cache@") and
             (s.get("name") not in KNOWN_STEPS or
              (g.key == "worker" and s.get("name") in WORKER_PREREQS))]
    config = {k: job[k] for k in ("runs-on", "env", "container", "services",
              "defaults", "strategy") if k in job}
    result = (document.get("env"), document.get("defaults"), config, setup, selected)
    if g.workflow == NATIVE:
        cases = native_cases(g, document)
        if not cases:
            return None
        result += (cases,)
    return result


def native_cases(g, document):
    """Read literal matrix cases without executing workflow shell or Python."""
    for step in document.get("jobs", {}).get("plan-native-tests", {}).get("steps", []):
        command = step.get("run", "")
        if "python3 - <<'PY'\n" not in command:
            continue
        source = command.split("python3 - <<'PY'\n", 1)[1].rsplit("\nPY", 1)[0]
        for node in ast.parse(source).body:
            if isinstance(node, ast.Assign) and any(
                    isinstance(target, ast.Name) and target.id == "cases"
                    for target in node.targets):
                return [case for case in ast.literal_eval(node.value)
                        if case["stage"] == g.key.removeprefix("native_")]
    return []


def native_evidence(g, document, jobs):
    """A stage passes only when every case has successful execution evidence."""
    expected = {"Native verification — " + case["name"]
                for case in native_cases(g, document)}
    matched = {name: job for job in jobs for name in expected
               if job["name"] == name or job["name"].endswith(" / " + name)}
    if not matched:
        return []
    active = any(job["status"] != "completed" for job in matched.values())
    passed = set(matched) == expected and all(
        job.get("conclusion") == "success" and all(
            any(step["name"] == required and step.get("conclusion") == "success"
                for step in job.get("steps", [])) for required in g.steps)
        for job in matched.values())
    return [{"name": g.job_name, "status": "in_progress" if active else "completed",
             "steps": [{"name": step, "conclusion": "success" if passed else "failure"}
                       for step in g.steps]}]


class History:
    def __init__(self, repo, branch, head, exclude):
        self.repo, self.branch, self.head = repo, branch, head
        self.diffs, self.documents, self.jobs, self.logs = {}, {}, {}, {}
        query = urlencode({"branch": branch})
        self.runs = self.pages("actions/runs?" + query, "workflow_runs")
        self.runs = sorted((r for r in self.runs if str(r["id"]) != exclude
            and r["event"] == "workflow_dispatch"
            and not r.get("display_title", "").startswith("SceneBuilder test orchestrator")),
            key=lambda r: r["created_at"], reverse=True)

    def api(self, endpoint):
        return json.loads(capture("gh", "api", "repos/" + self.repo + "/" + endpoint))

    def pages(self, endpoint, key):
        rows = []
        page = 1
        while True:
            separator = "&" if "?" in endpoint else "?"
            batch = self.api(endpoint + separator + urlencode(
                {"per_page": 100, "page": page}))[key]
            rows.extend(batch)
            if len(batch) < 100:
                return rows
            page += 1

    def get_jobs(self, run):
        if run["id"] not in self.jobs:
            self.jobs[run["id"]] = self.pages(
                "actions/runs/" + str(run["id"]) + "/jobs", "jobs")
        return self.jobs[run["id"]]

    def changes(self, sha):
        if sha not in self.diffs:
            result = subprocess.run(["git", "merge-base", "--is-ancestor", sha, self.head],
                                    stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            self.diffs[sha] = (git("diff", "--name-only", "--no-renames", "-z", sha, self.head).split("\0")
                               if result.returncode == 0 else None)
        return self.diffs[sha]

    def document(self, sha, workflow):
        key = (sha, workflow)
        if key not in self.documents:
            self.documents[key] = yaml.safe_load(git("show", sha + ":" + WORKFLOWS + workflow))
        return self.documents[key]

    def legacy_glyph_ok(self, job):
        key = job["id"]
        if key not in self.logs:
            raw = capture("gh", "run", "view", "--repo", self.repo, "--job", str(key), "--log")
            raw = re.sub(r"\x1b\[[0-9;]*m", "", raw)
            self.logs[key] = bool(re.search(
                r"Running unittests[^\n]*concat_text-[^\n]*\n(?:(?!Running unittests|Running tests)[\s\S])*?"
                r"test result: ok\. [1-9][0-9]* passed; 0 failed;", raw))
        return self.logs[key]

    def decide(self, g):
        merged = g.key in MERGED_SUITES
        current_workflow = PLANNED if merged else g.workflow
        current = signature(g, self.document(self.head, current_workflow))
        if current is None:
            raise RuntimeError("Current gate definition missing: " + g.key)
        changed = None
        for run in self.runs:
            path = run["path"]
            title = run.get("display_title", "")
            if merged and path == WORKFLOWS + PLANNED:
                if not title.startswith(f"SceneBuilder source suite ({g.key}) @ "):
                    continue
                evidence_workflow = PLANNED
            elif path == WORKFLOWS + g.workflow:
                if g.workflow == PLANNED and title.startswith("SceneBuilder source suite ("):
                    continue
                evidence_workflow = g.workflow
            else:
                continue
            jobs = self.get_jobs(run)
            matching = native_evidence(g, self.document(self.head, current_workflow), jobs) if g.workflow == NATIVE else [j for j in jobs if j["name"] == g.job_name or
                        (g.workflow == PLANNED and g.job_id == "source-tests"
                         and j["name"] == f"source-tests ({g.key})")]
            if not matching and run["status"] != "completed" and not jobs:
                return "running", run, "queued workflow; do not duplicate"
            for job in matching:
                if run["status"] != "completed" and job["status"] != "completed":
                    return "running", run, "active job; inspect its result before retry"
                step_results = {s["name"]: s["conclusion"] for s in job.get("steps", [])}
                legacy = g.key == "text" and LEGACY_GLYPH in step_results and g.steps[0] not in step_results
                outcomes = [step_results.get(s) for s in g.steps]
                if not legacy and not any(x in ("success", "failure") for x in outcomes):
                    continue
                paths = self.changes(run["head_sha"])
                if paths is None:
                    continue
                invalid = [p for p in paths if p and relevant(g, p)]
                if invalid:
                    changed = invalid[0]
                    continue
                old = signature(g, self.document(run["head_sha"], evidence_workflow), legacy)
                if old != current:
                    changed = "workflow execution inputs changed"
                    continue
                if legacy:
                    if self.legacy_glyph_ok(job):
                        return "passed", run, "successful glyph subcommand verified from log"
                    continue
                if all(x == "success" for x in outcomes):
                    return "passed", run, "unchanged execution inputs and successful steps"
                return "pending", run, "latest applicable execution failed or did not finish every required step"
        return "pending", None, changed or "no applicable successful evidence"


def dispatch_plan(states):
    pending = {key for key, state in states.items() if state == "pending"}
    running = {key for key, state in states.items() if state == "running"}
    calls = []
    planned = [k for k in planned_steps if k in pending]
    if planned and not (running & set(planned_steps)):
        calls.append((PLANNED, {"orchestrate": "false", "only_stages": ",".join(planned)}))
    native = [k.removeprefix("native_") for k in ("native_compile", "native_mcp", "native_builder", "native_features", "native_gui") if k in pending]
    if native and not any(k.startswith("native_") for k in running):
        calls.append((NATIVE, {"full_native_check": "true", "native_only": "true",
                              "native_stages": ",".join(native)}))
    for key, group in (("windows_project", "project"), ("windows_mcp", "mcp"),
                       ("windows_tunnel", "tunnel"), ("windows_host", "host"), ("gpu_windows", "gpu")):
        if key in pending:
            calls.append((WINDOWS, {"group": group}))
    if "windows_mcp_full" in pending:
        calls.append((MCP, {"windows_only": "true"}))
    if pending & {"groq_transcript", "groq_mcp_syntax"} and not running & {"groq_transcript", "groq_mcp_syntax"}:
        selection = pending & {"groq_transcript", "groq_mcp_syntax"}
        mode = "syntax" if selection == {"groq_mcp_syntax"} else "transcript" if selection == {"groq_transcript"} else "full"
        calls.append((GROQ_MCP, {"resume_from": mode}))
    if "groq_desktop" in pending:
        calls.append((GROQ_DESKTOP, {}))
    if "groq_zip" in pending:
        calls.append(("concat-groq-targeted.yml", {}))
    if "offline_zip" in pending:
        calls.append(("concat-offline-zip-tests.yml", {}))
    if pending & {"home_linux", "home_windows"} and not running & {"home_linux", "home_windows"}:
        selection = pending & {"home_linux", "home_windows"}
        mode = "linux" if selection == {"home_linux"} else "windows" if selection == {"home_windows"} else "all"
        calls.append(("concat-home-project-management-tests.yml", {"group": mode}))
    for key, _, _, _ in ADDITIONAL_SOURCE_SUITES:
        if key in pending:
            calls.append((PLANNED, {"orchestrate": "false", "suite": key}))
    return calls


def self_test():
    assert dispatch_plan({g.key: "passed" for g in GATES}) == []
    assert dispatch_plan({"worker": "passed", "caption_ui": "pending",
                          "home_ui": "passed"}) == [(PLANNED, {"orchestrate": "false", "only_stages": "caption_ui"})]
    assert dispatch_plan({"worker": "running", "caption_ui": "pending"}) == []
    assert dispatch_plan({"gpu_captions": "pending", "canvas_native": "passed"}) == [
        (PLANNED, {"orchestrate": "false", "suite": "gpu_captions"})]
    assert dispatch_plan({"native_compile": "passed", "native_mcp": "pending"}) == [
        (NATIVE, {"full_native_check": "true", "native_only": "true", "native_stages": "mcp"})]
    assert dispatch_plan({"groq_transcript": "passed", "groq_mcp_syntax": "pending"}) == [
        (GROQ_MCP, {"resume_from": "syntax"})]
    worker = next(g for g in GATES if g.key == "worker")
    assert relevant(worker, "cloud_render/scenebuilder/gpu/worker.py")
    assert not relevant(worker, CRATES + "concat-mcp/src/production.rs")
    assert not relevant(worker, DESKTOP + "tests/test_caption_preset_ui_71.py")
    assert relevant(worker, "upstream/src/Cargo.lock")
    assert relevant(worker, CRATES + "unknown-new-crate/src/lib.rs")
    assert dispatch_plan({"home_windows": "passed", "home_linux": "pending"}) == [
        ("concat-home-project-management-tests.yml", {"group": "linux"})]
    assert dispatch_plan({"groq_transcript": "pending", "groq_mcp_syntax": "passed"}) == [
        (GROQ_MCP, {"resume_from": "transcript"})]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo")
    parser.add_argument("--branch")
    parser.add_argument("--head", default="")
    parser.add_argument("--exclude-run", default="")
    parser.add_argument("--dispatch", action="store_true")
    parser.add_argument("--self-test", action="store_true")
    args = parser.parse_args()
    self_test()
    if args.self_test:
        print("Orchestrator selector self-tests passed")
        return
    if not args.repo or not args.branch:
        parser.error("--repo and --branch are required")
    head = args.head or git("rev-parse", "HEAD").strip()
    if git("rev-parse", "HEAD").strip() != head:
        raise SystemExit("Checkout is not the requested commit")
    history = History(args.repo, args.branch, head, args.exclude_run)
    selected = set(os.environ.get("TEST_GATES", "").split(",")) - {""}
    if selected - {g.key for g in GATES}:
        raise SystemExit("Unknown test gate selection")
    results = {g.key: history.decide(g) for g in GATES if not selected or g.key in selected}
    calls = dispatch_plan({key: value[0] for key, value in results.items()})
    lines = ["# SceneBuilder source test plan", "", "Commit: " + head, "",
             "| Gate | State | Evidence | Reason |", "|---|---|---|---|"]
    counts = {}
    for key, (state, run, reason) in results.items():
        display = state
        if state == "passed" and run and run["head_sha"] != head:
            display = "reused"
        elif state == "pending":
            display = "failed / incomplete" if run else "unverified"
        counts[display] = counts.get(display, 0) + 1
        evidence = ("[" + str(run["id"]) + "](" + run["html_url"] + ") @" + run["head_sha"][:7]
                    if run else "-")
        lines.append(f"| {key} | {display} | {evidence} | {reason.replace('|', '/')} |")
    lines += ["", "Results: " + ", ".join(f"{v} {k}" for k, v in sorted(counts.items()))]
    lines += ["", "Passed means reusable source-test evidence, not a full release pass.",
              "Skipped hardware tests, EXE builds, GPU images and manual playback are outside this plan.",
              "", "## Pending dispatches"]
    for workflow, fields in calls:
        lines.append("- " + workflow + " " + json.dumps(fields, sort_keys=True))
    if not calls:
        lines.append("No independent pending groups to dispatch.")
    report = "\n".join(lines) + "\n"
    print(report)
    Path("source-test-plan.md").write_text(report, encoding="utf-8")
    if os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as out:
            out.write(report)
    if args.dispatch:
        for workflow, fields in calls:
            remote = history.api("git/ref/heads/" + args.branch)["object"]["sha"]
            if remote != head:
                raise SystemExit("Branch moved during planning; stop and re-plan")
            command = ["gh", "workflow", "run", workflow, "--repo", args.repo, "--ref", args.branch]
            for key, value in fields.items():
                command += ["-f", key + "=" + value]
            subprocess.run(command, check=True)


if __name__ == "__main__":
    main()
