"""Smoke-test MCP stdio using the actual packaged Windows GUI executable."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


def run(exe, args, env, messages):
    return subprocess.run(
        [str(exe), *args],
        input="".join(json.dumps(m) + "\n" for m in messages),
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        env=env,
        cwd=exe.parent,
        timeout=60,
    )


def main():
    exe = Path(sys.argv[1]).resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="concat-mcp-smoke-") as root:
        env = os.environ.copy()
        env.update(
            HOME=root,
            USERPROFILE=root,
            APPDATA=str(Path(root) / "AppData"),
            LOCALAPPDATA=str(Path(root) / "LocalAppData"),
            CONCAT_MCP_ROOTS=root,
            CONCAT_GPU="software",
        )
        for key in ("CONCAT_API_ADDRESS", "CONCAT_API_TOKEN", "CONCAT_MCP_MODE"):
            env.pop(key, None)
        result = run(exe, ["--mcp", "headless"], env, [
            {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
                "protocolVersion": "2025-06-18", "capabilities": {},
                "clientInfo": {"name": "packaged-smoke", "version": "1"}}},
            {"jsonrpc": "2.0", "method": "notifications/initialized"},
            {"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}},
            {"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {
                "name": "concat_version", "arguments": {}}},
        ])
        assert result.returncode == 0, result.stderr
        replies = {item["id"]: item for item in map(json.loads, result.stdout.splitlines())
                   if "id" in item}
        assert replies[1]["result"]["serverInfo"]["name"] == "concat", replies[1]
        names = {tool["name"] for tool in replies[2]["result"]["tools"]}
        assert {"timeline_read", "edit_apply", "edit_undo", "project_save"} <= names, names
        assert replies[3]["result"]["structuredContent"]["mcp"]["mode"] == "headless", replies[3]
        # Explicit live mode must fail closed without a running opted-in GUI,
        # not silently run a headless engine or claim a project lock.
        denied = run(exe, ["--mcp", "live"], env, [])
        assert denied.returncode != 0, "Live mode must fail without a GUI grant"
        assert not denied.stdout.strip(), denied.stdout
        print("PACKAGED_MCP_STDIO=PASS; LIVE_FAIL_CLOSED=PASS")


if __name__ == "__main__":
    main()
