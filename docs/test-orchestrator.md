# SceneBuilder selective source test orchestration

Use the existing manual planned-source workflow in orchestrator mode, or execute
the script from a full checkout with GitHub CLI authentication and PyYAML 6.0.2.

Preview (no test execution):
```powershell
gh workflow run concat-planned-source.yml --ref main -f orchestrate=true
```

Dispatch missing source gates only:
```powershell
gh workflow run concat-planned-source.yml --ref main -f orchestrate=true -f dispatch_pending=true
```

The planner paginates available branch workflow runs and their jobs, checks actual job
steps (including successful steps within failed workflows), verifies the
historical commit is an ancestor, compares relevant changed paths and execution
inputs, and reports the run and commit used as evidence. Unrecognized or changed
inputs remain pending. Running groups are not restarted. Separate workflows are
dispatched independently. Native and planned source workflows can select
nonconsecutive stages. Worker fixtures are still regenerated when required.

Planned source stages execute in separate matrix jobs, with at most four jobs
running at once and fail-fast disabled. A failed stage does not prevent the other
selected stages from executing. Each worker job regenerates its own native
fixtures; it does not rely on another runner's temporary files.

Changing GPU test modules or shared fixtures invalidates the affected GPU suite
evidence. Changing the evidence planner or test execution guard invalidates all
gates. Workflow commands, setup and runtime inputs must still match before reuse.

Cargo test and Python unittest commands in the planned, native, focused MCP,
Windows regression and two-renderer-regression workflows use
`tools/run_verified_tests.py`. It streams logs, preserves command failures and
rejects successful commands that ran zero active tests. Compilation and static
source-contract scripts keep their separate checks.

The orchestrator publishes `source-test-plan.md` with passed, reused, running,
failed/incomplete and unverified states and evidence SHAs. Direct planned-stage
runs publish `source-test-results.md` after the matrix finishes, including when a
stage fails. The summary distinguishes static checks from runtime tests; a green
job with skipped verification steps is not reported as passed. Both reports are
available in the run summary and as workflow artifacts. A dispatch plan is a
snapshot; dispatched child runs produce their own results.

A skipped stage is never evidence of a pass. This is a development optimization,
not a release attestation. Source checks on older equivalent inputs are recorded
with their original SHA. The final real EXE, GPU hardware and visual regression
checks remain separate. Whole-job legacy workflows may repeat their own prerequisite
steps; the planner does not claim per-test reuse within those workflows.

Local preview:
```sh
python -m pip install PyYAML==6.0.2
python tools/test_orchestrator.py --repo dilshadshahsyed883-cmd/scenebuilder --branch main
```

Use --dispatch only after reviewing the plan and resolving known compilation
blockers. The script fails closed on unavailable GitHub evidence or a moved
branch; it does not build an EXE, publish an image or merge.

Validate the workflow helpers locally without building the application:
```sh
python -m unittest discover -s tools -p test_workflow_tools.py -v
python tools/test_orchestrator.py --self-test
```
