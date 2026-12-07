#!/usr/bin/env python3
"""Conservative PR source routing; only known pure Slint changes take the fast path."""
import argparse
import os
import subprocess

ROOT = "upstream/src/crates/concat/"
UI = ROOT + "ui/"
CONTRACTS = {
    "animation": {
        "workspace/media-pane.slint", "inspector/clip-inspector.slint",
        "timeline/model.slint", "workspace/seat.slint", "app.slint",
        "workspace/c-builder-home.slint", "workspace/config-pane.slint",
        "workspace/media-layout.slint", "workspace/animation-actions.slint",
        "workspace/caption-preset-preview.slint", "workspace/preview-pane.slint",
        "workspace/canvas-presets.slint",
    },
    "layout": {
        "workspace/media-pane.slint", "workspace/config-pane.slint",
        "workspace/canvas-presets.slint", "workspace/particle-effects.slint",
        "workspace/caption-preset-preview.slint", "inspector/controls.slint",
        "workspace/media-layout.slint",
    },
    "caption": {"workspace/caption-preset-preview.slint"},
    "home": {"start.slint", "primitives/modal.slint"},
    "builder": {
        "workspace/c-builder-home.slint", "workspace/c-builder.slint",
        "workspace/c-builder-selection.slint", "editor.slint",
        "workspace/seat.slint", "workspace/media-pane.slint",
    },
}
ALL = set(CONTRACTS)
IGNORED = ("docs/", "upstream/docs/", "scenebuilder-web/", ".github/release-requests/")
NON_SOURCE = (".github/workflows/",)
IGNORED_FILES = {"README.md", "CONTRIBUTING.md", "tools/select_source_tests.py"}

def source_paths(paths):
    return [p for p in paths if not p.startswith(IGNORED + NON_SOURCE)
            and p not in IGNORED_FILES]

def requires_native(paths):
    relevant = source_paths(paths)
    return any(not p.startswith(UI) or not p.endswith(".slint") for p in relevant)

def classify(paths):
    relevant = source_paths(paths)
    if not relevant or any(not p.startswith(UI) or not p.endswith(".slint")
                           for p in relevant):
        return False, ALL
    changed = {p[len(UI):] for p in relevant}
    # Shared UI infrastructure can affect all visual contracts.
    if any(p.startswith(("primitives/", "theme/")) or p in {
        "app.slint", "editor.slint", "dock.slint", "util.slint",
        "i18n.slint", "icons.slint", "workspace/seat.slint",
        "workspace/workspace.slint",
    } for p in changed):
        return True, ALL
    return True, {group for group, dependencies in CONTRACTS.items()
                  if changed & dependencies}

def self_test():
    cases = [
        ([UI + "title-bar.slint"], (True, set())),
        ([UI + "start.slint"], (True, {"home"})),
        ([UI + "workspace/caption-preset-preview.slint"],
         (True, {"animation", "layout", "caption"})),
        ([UI + "workspace/c-builder-selection.slint"], (True, {"builder"})),
        ([UI + "workspace/media-pane.slint"], (True, {"animation", "layout", "builder"})),
        ([UI + "workspace/config-pane.slint"], (True, {"animation", "layout"})),
        ([UI + "theme/dark.slint"], (True, ALL)),
        ([UI + "start.slint", ROOT + "src/studio.rs"], (False, ALL)),
        (["cloud_render/scenebuilder/gpu/worker.py"], (False, ALL)),
        (["upstream/src/Cargo.lock"], (False, ALL)),
        ([UI + "start.slint", "docs/README.md"], (True, {"home"})),
        ([UI + "assets/image.png"], (False, ALL)),
        ([], (False, ALL)),
    ]
    for paths, expected in cases:
        assert classify(paths) == expected, (paths, classify(paths), expected)
    native_cases = [
        ([UI + "workspace/config-pane.slint"], False),
        ([ROOT + "src/studio.rs"], True),
        (["docs/README.md"], False),
        ([".github/workflows/c-builder-source-check.yml"], False),
        (["tools/select_source_tests.py"], False),
        ([], False),
    ]
    for paths, expected in native_cases:
        assert requires_native(paths) is expected, (paths, requires_native(paths), expected)
    print(f"Source routing: {len(cases)} UI cases and {len(native_cases)} native-scope cases passed")

def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--self-test", action="store_true")
    parser.add_argument("--base")
    parser.add_argument("--head")
    args = parser.parse_args()
    self_test()
    if args.self_test:
        return
    ui_only, groups = False, ALL
    native_required, has_source_changes = True, True
    if args.base and args.head:
        try:
            raw = subprocess.check_output(
                ["git", "diff", "--name-only", "--no-renames", "-z",
                 args.base, args.head, "--"])
            paths = [p.decode("utf-8") for p in raw.split(b"\0") if p]
            ui_only, groups = classify(paths)
            relevant = source_paths(paths)
            native_required = requires_native(paths)
            has_source_changes = bool(relevant)
        except (OSError, subprocess.CalledProcessError, UnicodeError) as error:
            print(f"Diff unavailable; full source checks: {error}")
    outputs = {
        "ui_only": ui_only,
        "native_required": native_required,
        "has_source_changes": has_source_changes,
        **{group: group in groups for group in sorted(ALL)},
    }
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as out:
        for name, value in outputs.items():
            out.write(f"{name}={str(value).lower()}\n")
    print("Selected:", outputs)

if __name__ == "__main__":
    main()
