"""Require successful manual main-branch Web checks for the approved commit."""
import json
import sys

REPO = "dilshadshahsyed883-cmd/scenebuilder"
WORKFLOWS = {"concat-web-foundation-ci.yml", "concat-web-admin-security-ci.yml"}

def verified(payload, sha, workflow):
    if workflow not in WORKFLOWS or not isinstance(payload, dict):
        return False
    runs = payload.get("workflow_runs")
    if not isinstance(runs, list):
        return False
    return any(isinstance(run, dict) and run.get("head_sha") == sha
               and run.get("head_branch") == "main" and run.get("event") == "workflow_dispatch"
               and run.get("status") == "completed" and run.get("conclusion") == "success"
               and run.get("path") == ".github/workflows/" + workflow
               and (run.get("repository") or {}).get("full_name") == REPO
               and (run.get("head_repository") or {}).get("full_name") == REPO
               for run in runs)

if __name__ == "__main__":
    try:
        ok = verified(json.load(sys.stdin), sys.argv[1], sys.argv[2])
    except (ValueError, TypeError, AttributeError, IndexError):
        ok = False
    if not ok:
        sys.exit("Approved Web SHA has no successful required manual main-branch CI; deploy blocked")
    print("GITHUB_CI=PASS " + sys.argv[2])
