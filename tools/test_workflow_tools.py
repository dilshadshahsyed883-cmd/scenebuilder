"""Regression tests for evidence reuse, stage isolation and zero-test rejection."""
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch
from urllib.parse import parse_qs, urlsplit

import yaml

import test_orchestrator as planner
from run_verified_tests import executed_tests
from source_test_stages import CHECK_STEPS, STAGES, report, select

ROOT = Path(__file__).resolve().parents[1]


class EvidenceTests(unittest.TestCase):
    def test_native_matrix_requires_every_suite_and_successful_steps(self):
        document = yaml.safe_load((ROOT / planner.WORKFLOWS / planner.NATIVE).read_text())
        gate = next(g for g in planner.GATES if g.key == "native_mcp")
        cases = planner.native_cases(gate, document)
        self.assertGreater(len(cases), 1)
        jobs = [{"name": "native / Native verification — " + case["name"],
                 "status": "completed", "conclusion": "success",
                 "steps": [{"name": gate.steps[0], "conclusion": "success"}]}
                for case in cases]
        self.assertEqual(planner.native_evidence(gate, document, jobs)[0]["steps"][0]["conclusion"], "success")
        self.assertEqual(planner.native_evidence(gate, document, jobs[:-1])[0]["steps"][0]["conclusion"], "failure")
        jobs[-1]["steps"][0]["conclusion"] = "skipped"
        self.assertEqual(planner.native_evidence(gate, document, jobs)[0]["steps"][0]["conclusion"], "failure")
        jobs[-1]["status"] = "in_progress"
        self.assertEqual(planner.native_evidence(gate, document, jobs)[0]["status"], "in_progress")

    def test_native_command_changes_invalidate_evidence_and_old_jobs_fail_closed(self):
        import copy
        document = yaml.safe_load((ROOT / planner.WORKFLOWS / planner.NATIVE).read_text())
        gate = next(g for g in planner.GATES if g.key == "native_compile")
        previous = planner.signature(gate, document)
        changed = copy.deepcopy(document)
        step = changed["jobs"]["plan-native-tests"]["steps"][0]
        step["run"] = step["run"].replace("cargo check -p concat --lib", "cargo check -p concat --all-targets")
        self.assertNotEqual(previous, planner.signature(gate, changed))
        del changed["jobs"][gate.job_id]
        self.assertIsNone(planner.signature(gate, changed))

    def test_gpu_suite_test_edits_invalidate_old_pass(self):
        for key in ("worker", "gpu_captions", "gpu_concurrency", "gpu_png",
                    "caption_presets", "offline_zip", "gpu_windows"):
            gate = next(g for g in planner.GATES if g.key == key)
            with self.subTest(key=key):
                self.assertTrue(planner.relevant(
                    gate, "cloud_render/scenebuilder/tests/test_gpu_worker.py"))
        project = next(g for g in planner.GATES if g.key == "project")
        self.assertFalse(planner.relevant(
            project, "cloud_render/scenebuilder/tests/test_gpu_worker.py"))

    def test_guard_and_planner_edits_invalidate_all_gates(self):
        for gate in planner.GATES:
            for path in ("tools/run_verified_tests.py", "tools/test_orchestrator.py"):
                self.assertTrue(planner.relevant(gate, path), (gate.key, path))

    def test_history_and_jobs_paginate(self):
        calls = []

        def api(history, endpoint):
            calls.append(endpoint)
            page = int(parse_qs(urlsplit(endpoint).query)["page"][0])
            if endpoint.startswith("actions/runs?"):
                rows = [{"id": i, "event": "workflow_dispatch", "created_at": str(i)}
                        for i in (range(100) if page == 1 else [100])]
                return {"workflow_runs": rows}
            return {"jobs": [{"id": i} for i in
                             (range(100) if page == 1 else [100])]}

        with patch.object(planner.History, "api", api):
            history = planner.History("owner/repo", "main", "head", "")
            self.assertEqual(len(history.runs), 101)
            self.assertEqual(len(history.get_jobs({"id": 42})), 101)
        self.assertTrue(any("page=2" in c for c in calls))

    def test_matrix_stage_evidence_and_failed_stage_are_independent(self):
        document = yaml.safe_load((ROOT / ".github/workflows" / planner.PLANNED).read_text())
        stage = next(g for g in planner.GATES if g.key == "project")
        run = {"id": 1, "path": planner.WORKFLOWS + planner.PLANNED,
               "status": "completed", "head_sha": "head"}
        history = object.__new__(planner.History)
        history.head = "head"
        history.runs = [run]
        jobs = [
            {"name": "source-tests (text)", "status": "completed", "steps": [],
             "conclusion": "failure"},
            {"name": "source-tests (project)", "status": "completed",
             "steps": [{"name": stage.steps[0], "conclusion": "success"}]}]
        with patch.object(history, "document", return_value=document), \
             patch.object(history, "get_jobs", return_value=jobs), \
             patch.object(history, "changes", return_value=[]):
            self.assertEqual(history.decide(stage)[0], "passed")
            jobs[1]["steps"][0]["conclusion"] = "skipped"
            self.assertEqual(history.decide(stage)[0], "pending")


class StageTests(unittest.TestCase):
    def test_selection_preserves_resume_and_explicit_subset(self):
        self.assertEqual(select("effects"), list(STAGES[3:]))
        self.assertEqual(select("full", "worker, project,worker"), ["project", "worker"])
        with self.assertRaises(ValueError):
            select("full", "project,unknown")

    def test_summary_does_not_certify_skipped_tests(self):
        jobs = [{"name": "source-tests (project)", "conclusion": "success",
                 "html_url": "https://example.test/job",
                 "steps": [{"name": next(iter(CHECK_STEPS["project"])),
                            "conclusion": "skipped"}]}]
        summary = report(jobs, "abc123")
        self.assertIn("skipped / unverified", summary)
        self.assertIn("unverified (not selected)", summary)
        self.assertIn("abc123", summary)
        self.assertNotIn("| passed |", summary)

    def test_reusable_workflow_summary_recognizes_nested_job_names(self):
        jobs = [{"name": "source / source-tests (project)", "conclusion": "success",
                 "html_url": "https://example.test/job",
                 "steps": [{"name": name, "conclusion": "success"}
                           for name in CHECK_STEPS["project"]]}]
        self.assertIn("| project | runtime tests | passed |", report(jobs, "current"))
        jobs[0]["steps"][0]["conclusion"] = "skipped"
        self.assertIn("skipped / unverified", report(jobs, "current"))

    def test_complete_verification_preserves_independent_required_groups(self):
        workflow = yaml.safe_load((ROOT / ".github/workflows/concat-complete-verification.yml").read_text())
        jobs = workflow["jobs"]
        for name in ("source", "windows", "home", "offline-zip", "web-frontend", "web-security", "engine", "workflow-tools"):
            self.assertNotIn("needs", jobs[name])
        self.assertEqual(jobs["source"]["with"], {"orchestrate": False, "resume_from": "full"})
        self.assertFalse(jobs["engine"]["strategy"]["fail-fast"])
        self.assertIn("always()", jobs["result"]["if"])
        self.assertIn("group['result'] != 'success'", jobs["result"]["steps"][0]["run"])
        home = yaml.safe_load((ROOT / ".github/workflows/concat-home-project-management-tests.yml").read_text())
        self.assertNotIn("needs", home["jobs"]["windows-recycle-bin"])

    def test_reusable_web_stages_are_independent_and_keep_separate_concurrency(self):
        groups = []
        for path in ("concat-web-foundation-ci.yml", "concat-web-admin-security-ci.yml"):
            workflow = yaml.safe_load((ROOT / ".github/workflows" / path).read_text())
            triggers = workflow.get("on", workflow.get(True))
            self.assertEqual(triggers["push"]["branches"], ["main"])
            self.assertEqual(set(triggers["push"]["paths"]), {
                "scenebuilder-web/**", ".github/workflows/concat-web-*.yml", "tools/run_verified_tests.py"})
            groups.append(workflow["concurrency"]["group"])
            self.assertIn("github.workflow", workflow["concurrency"]["group"])
            for job in workflow["jobs"].values():
                self.assertTrue(any(s.get("id") == "dependencies" for s in job["steps"]))
                for step in job["steps"]:
                    if "name" in step:
                        self.assertIn("!cancelled()", step["if"])
                        self.assertIn("steps.dependencies.outcome == 'success'", step["if"])
        self.assertNotEqual(*groups)

    def test_workflow_isolates_stages_and_keeps_summary_after_failure(self):
        workflow = yaml.safe_load((ROOT / ".github/workflows" / planner.PLANNED).read_text())
        jobs = workflow["jobs"]
        self.assertFalse(jobs["source-tests"]["strategy"]["fail-fast"])
        self.assertEqual(jobs["source-tests"]["needs"], "stage-plan")
        self.assertIn("always()", jobs["source-summary"]["if"])
        commands = str(jobs["source-tests"]["steps"])
        self.assertIn("Regenerate native worker fixtures", commands)
        # Every gate still resolves to a real execution signature.
        for gate in planner.GATES:
            path = planner.PLANNED if gate.key in planner.MERGED_SUITES else gate.workflow
            document = yaml.safe_load((ROOT / planner.WORKFLOWS / path).read_text())
            self.assertIsNotNone(planner.signature(gate, document), gate.key)


class GuardTests(unittest.TestCase):
    def test_cargo_counts_only_active_tests(self):
        self.assertEqual(executed_tests(
            "test result: ok. 0 passed; 0 failed; 1 ignored; 200 filtered out;"), 0)
        self.assertEqual(executed_tests(
            "test result: ok. 3 passed; 0 failed; 0 ignored; 4 filtered out;"), 3)

    def test_unittest_counts_and_all_skipped(self):
        self.assertEqual(executed_tests("Ran 2 tests in 0.01s\n\nOK\n"), 2)
        self.assertEqual(executed_tests("Ran 2 tests in 0.01s\n\nOK (skipped=2)\n"), 0)

    def run_guard(self, *command):
        return subprocess.run([sys.executable, str(ROOT / "tools/run_verified_tests.py"),
                               "--", *command], capture_output=True, text=True)

    def test_zero_test_discovery_fails_and_nonempty_discovery_passes(self):
        with tempfile.TemporaryDirectory() as directory:
            command = (sys.executable, "-m", "unittest", "discover", "-s", directory)
            self.assertNotEqual(self.run_guard(*command).returncode, 0)
            Path(directory, "test_example.py").write_text(
                "import unittest\nclass Example(unittest.TestCase):\n"
                "    def test_example(self):\n        self.assertEqual(2 + 2, 4)\n")
            result = self.run_guard(*command)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_underlying_failure_is_preserved(self):
        result = self.run_guard(sys.executable, "-c", "raise SystemExit(7)")
        self.assertEqual(result.returncode, 7)

    def test_successful_zero_test_command_is_rejected(self):
        result = self.run_guard(sys.executable, "-c",
            "print('test result: ok. 0 passed; 0 failed; 0 ignored; 8 filtered out;')")
        self.assertEqual(result.returncode, 1)
        self.assertIn("without executing any active tests", result.stdout)


if __name__ == "__main__":
    unittest.main()
