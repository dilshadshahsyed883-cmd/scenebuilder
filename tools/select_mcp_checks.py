#!/usr/bin/env python3
"""Conservative source routing for MCP-only PRs; manual/mixed checks stay full."""
import os
import subprocess

MCP = "upstream/src/crates/concat-mcp/"
DOCS = ("docs/", "upstream/docs/")
CI = {
    ".github/workflows/concat-mcp-source.yml",
    ".github/workflows/concat-planned-source.yml",
    "tools/select_mcp_checks.py",
}

def classify(paths):
    paths = set(paths)
    relevant = {p for p in paths if not p.startswith(DOCS)}
    # Limit this optimization to known MCP source/test files; manifests,
    # dependency updates, CI edits and all mixed changes retain full gates.
    mcp_only = bool(relevant) and all(
        p.startswith(MCP + "src/") and p.endswith(".rs")
        or p.startswith(MCP + "tests/") and p.endswith(".rs")
        for p in relevant
    )
    routing_only = bool(relevant) and relevant <= CI
    return mcp_only, routing_only

def self_test():
    cases = [
        ([MCP + "src/schema.rs"], (True, False)),
        ([MCP + "src/production.rs", MCP + "tests/contracts.rs"], (True, False)),
        ([MCP + "src/schema.rs", "upstream/docs/MCP.md"], (True, False)),
        ([MCP + "src/schema.rs", "upstream/src/crates/concat/src/studio.rs"], (False, False)),
        ([MCP + "Cargo.toml"], (False, False)),
        ([MCP + "src/schema.rs", "upstream/src/Cargo.lock"], (False, False)),
        ([MCP + "src/schema.rs", "cloud_render/scenebuilder/hybrid/project.py"], (False, False)),
        (["tools/select_mcp_checks.py"], (False, True)),
        (list(CI), (False, True)),
        (["tools/select_mcp_checks.py", MCP + "src/schema.rs"], (False, False)),
        (["upstream/docs/MCP.md"], (False, False)),
        ([], (False, False)),
    ]
    for paths, expected in cases:
        assert classify(paths) == expected, (paths, classify(paths), expected)
    print(f"MCP routing: {len(cases)} cases passed")

def main():
    self_test()
    base, head = os.environ.get("BASE", ""), os.environ.get("HEAD", "")
    mcp_only = routing_only = False
    if os.environ.get("EVENT") == "pull_request" and base and head:
        try:
            raw = subprocess.check_output(
                ["git", "diff", "--name-only", "--no-renames", "-z", base, head, "--"]
            )
            mcp_only, routing_only = classify(
                p.decode("utf-8") for p in raw.split(b"\0") if p
            )
        except (OSError, subprocess.CalledProcessError, UnicodeError) as exc:
            print(f"Diff unavailable; retaining full tests: {exc}")
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as out:
        for key, value in {"mcp_only": mcp_only, "routing_only": routing_only}.items():
            out.write(f"{key}={str(value).lower()}\n")

if __name__ == "__main__":
    main()
