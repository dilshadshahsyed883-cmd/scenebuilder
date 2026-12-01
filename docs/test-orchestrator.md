# SceneBuilder selective source test orchestration

Use the existing manual planned-source workflow in orchestrator mode, or execute
the script from a full checkout with GitHub CLI authentication and PyYAML 6.0.2.

Preview (no test execution):
```powershell
gh workflow run concat-planned-source.yml --ref fix/consolidated-editor-training-20261130 -f orchestrate=true
```

Dispatch missing source gates only:
```powershell
gh workflow run concat-planned-source.yml --ref fix/consolidated-editor-training-20261130 -f orchestrate=true -f dispatch_pending=true
```

The planner reads the most recent 100 branch workflow runs, checks actual job
steps (including successful steps within failed workflows), verifies the
historical commit is an ancestor, compares relevant changed paths and execution
inputs, and reports the run and commit used as evidence. Unrecognized or changed
inputs remain pending. Running groups are not restarted. Separate workflows are
dispatched independently. Native and planned source workflows can select
nonconsecutive stages. Worker fixtures are still regenerated when required.

A skipped stage is never evidence of a pass. This is a development optimization,
not a release attestation. Source checks on older equivalent inputs are recorded
with their original SHA. The final real EXE, GPU hardware and visual regression
checks remain separate. Whole-job legacy workflows may repeat their own prerequisite
steps; the planner does not claim per-test reuse within those workflows.

Local preview:
```sh
python -m pip install PyYAML==6.0.2
python tools/test_orchestrator.py --repo dilshadshahsyed883-cmd/scenebuilder --branch fix/consolidated-editor-training-20261130
```

Use --dispatch only after reviewing the plan and resolving known compilation
blockers. The script fails closed on unavailable GitHub evidence or a moved
branch; it does not build an EXE, publish an image or merge.
