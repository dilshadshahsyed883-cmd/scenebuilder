"""Smoke-test MCP stdio using the actual packaged Windows GUI executable."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time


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


# Budgets are advisory: actual release gates are contract and protocol validity.
CATALOGUE_WARNING_BYTES = 160_000
TOOL_WARNING_BYTES = 64_000


def validate_schema(schema, root=None):
    """Check generated schema structure and every local reference."""
    if root is None:
        root = schema
        assert isinstance(schema, dict) and schema.get("type") == "object", schema
    if isinstance(schema, bool):
        return
    assert isinstance(schema, dict), schema
    if "$ref" in schema:
        ref = schema["$ref"]
        assert isinstance(ref, str) and ref.startswith("#/"), ref
        target = root
        for part in ref[2:].split("/"):
            key = part.replace("~1", "/").replace("~0", "~")
            assert isinstance(target, dict) and key in target, ref
            target = target[key]
        assert isinstance(target, (dict, bool)), ref
    if "type" in schema:
        types = schema["type"] if isinstance(schema["type"], list) else [schema["type"]]
        assert types and all(t in ("object", "array", "string", "number", "integer", "boolean", "null")
                             for t in types), types
    if "required" in schema:
        required = schema["required"]
        assert isinstance(required, list) and all(isinstance(k, str) for k in required), required
        assert len(required) == len(set(required)), required
    for key in ("properties", "patternProperties", "$defs", "dependentSchemas"):
        if key in schema:
            assert isinstance(schema[key], dict), key
            for child in schema[key].values():
                validate_schema(child, root)
    for key in ("allOf", "anyOf", "oneOf", "prefixItems"):
        if key in schema:
            assert isinstance(schema[key], list) and schema[key], key
            for child in schema[key]:
                validate_schema(child, root)
    for key in ("items", "additionalProperties", "unevaluatedProperties", "unevaluatedItems",
                "propertyNames", "contains", "not", "if", "then", "else"):
        if key in schema:
            validate_schema(schema[key], root)


def run_background_powershell_lifecycle(exe, env, project):
    process = subprocess.Popen(
        [str(exe), "--mcp", "headless"],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        env=env,
        text=True,
        encoding="utf-8",
        errors="replace",
        cwd=exe.parent,
        bufsize=1,
    )

    def request(request_id, method, params):
        message = {"jsonrpc": "2.0", "id": request_id, "method": method, "params": params}
        process.stdin.write(json.dumps(message) + "\n")
        process.stdin.flush()
        while True:
            line = process.stdout.readline()
            assert line, f"Packaged MCP exited before replying to {method}"
            reply = json.loads(line)
            if reply.get("id") == request_id:
                return reply

    try:
        initialized = request(1, "initialize", {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "packaged-powershell-lifecycle-smoke", "version": "1"},
        })
        assert initialized["result"]["serverInfo"]["name"] == "concat", initialized
        process.stdin.write(json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"}) + "\n")
        process.stdin.flush()

        args = {
            "path": str(project),
            "script": "Start-Sleep -Seconds 30; Write-Output 'SCENEBUILDER_BACKGROUND_SMOKE'",
            "confirm": True,
            "background": True,
            "timeoutSeconds": 60,
        }
        first = request(2, "tools/call", {"name": "powershell_execute", "arguments": args})
        first_job = first["result"]["structuredContent"]
        assert first_job["phase"] == "running" and first_job["background"] is True, first_job

        second = request(3, "tools/call", {"name": "powershell_execute", "arguments": args})
        second_job = second["result"]["structuredContent"]
        assert second_job["phase"] == "running" and second_job["background"] is True, second_job
        assert first_job["jobId"] != second_job["jobId"], (first_job, second_job)

        status = request(4, "tools/call", {"name": "powershell_status", "arguments": {
            "path": str(project), "jobId": first_job["jobId"],
        }})["result"]["structuredContent"]
        assert status["phase"] == "running", status

        stopped = request(5, "tools/call", {"name": "powershell_stop", "arguments": {
            "path": str(project), "jobId": first_job["jobId"],
        }})["result"]["structuredContent"]
        assert stopped["phase"] == "cancelled" and stopped["cancelled"] is True, stopped

        stopped_second = request(6, "tools/call", {"name": "powershell_stop", "arguments": {
            "path": str(project), "jobId": second_job["jobId"],
        }})["result"]["structuredContent"]
        assert stopped_second["phase"] == "cancelled" and stopped_second["cancelled"] is True, stopped_second
        process.stdin.close()
        assert process.wait(timeout=15) == 0, "Packaged MCP did not exit cleanly after PowerShell cancellation"
    finally:
        if process.poll() is None:
            process.kill()
            process.wait(timeout=5)


def run_background_powershell_shutdown(exe, env, project):
    pid_file = project / "shutdown-powershell-pid.txt"
    shutdown_env = env.copy()
    shutdown_env["SCENEBUILDER_SMOKE_PID_FILE"] = str(pid_file)
    process = subprocess.Popen(
        [str(exe), "--mcp", "headless"],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        env=shutdown_env,
        text=True,
        encoding="utf-8",
        errors="replace",
        cwd=exe.parent,
        bufsize=1,
    )

    def request(request_id, method, params):
        process.stdin.write(json.dumps({
            "jsonrpc": "2.0", "id": request_id, "method": method, "params": params,
        }) + "\n")
        process.stdin.flush()
        while True:
            line = process.stdout.readline()
            assert line, f"Packaged MCP exited before replying to {method}"
            reply = json.loads(line)
            if reply.get("id") == request_id:
                return reply

    try:
        initialized = request(1, "initialize", {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "packaged-powershell-shutdown-smoke", "version": "1"},
        })
        assert initialized["result"]["serverInfo"]["name"] == "concat", initialized
        process.stdin.write(json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"}) + "\n")
        process.stdin.flush()
        script = (
            "[System.IO.File]::WriteAllText($env:SCENEBUILDER_SMOKE_PID_FILE, [string]$PID); "
            "Start-Sleep -Seconds 30"
        )
        started = request(2, "tools/call", {"name": "powershell_execute", "arguments": {
            "path": str(project), "script": script, "confirm": True,
            "background": True, "timeoutSeconds": 60,
        }})["result"]["structuredContent"]
        assert started["phase"] == "running" and started["background"] is True, started
        deadline = time.monotonic() + 5
        while not pid_file.exists() and time.monotonic() < deadline:
            time.sleep(0.05)
        assert pid_file.is_file(), "Background PowerShell did not publish its process ID"
        child_pid = pid_file.read_text(encoding="utf-8").strip()
        assert child_pid.isdigit(), child_pid

        # EOF must invoke powershell::shutdown and reap the child process tree.
        process.stdin.close()
        assert process.wait(timeout=15) == 0, "Packaged MCP did not exit cleanly"
        remaining = subprocess.run(
            ["tasklist", "/FI", f"PID eq {child_pid}", "/NH"],
            capture_output=True, text=True, timeout=10,
        )
        assert child_pid not in remaining.stdout, (
            f"PowerShell child {child_pid} survived MCP shutdown: {remaining.stdout}"
        )
    finally:
        if process.poll() is None:
            process.kill()
            process.wait(timeout=5)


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
        powershell_project = Path(root) / "PowerShellSmoke"
        powershell_project.mkdir()
        (powershell_project / "concat.json").write_text("{}", encoding="utf-8")
        result = run(exe, ["--mcp", "headless"], env, [
            {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
                "protocolVersion": "2025-06-18", "capabilities": {},
                "clientInfo": {"name": "packaged-smoke", "version": "1"}}},
            {"jsonrpc": "2.0", "method": "notifications/initialized"},
            {"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}},
            {"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {
                "name": "concat_version", "arguments": {}}},
            {"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {
                "name": "preset_catalogue", "arguments": {"path": root, "family": "animation"}}},
            {"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {
                "name": "c_builder_status", "arguments": {}}},
            {"jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": {
                "name": "project_home_list", "arguments": {}}},
            {"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {
                "name": "project_home_open", "arguments": {"path": root, "confirm": True}}},
            {"jsonrpc": "2.0", "id": 8, "method": "tools/call", "params": {
                "name": "project_home_create", "arguments": {
                    "location": root, "name": "ForbiddenHomeSmoke", "confirm": True}}},
            {"jsonrpc": "2.0", "id": 9, "method": "tools/list",
             "params": {"_meta": {"scenebuilder.toolsPageBytes": 16384}}},
            {"jsonrpc": "2.0", "id": 10, "method": "tools/list", "params": {"cursor": "invalid"}},
            {"jsonrpc": "2.0", "id": 11, "method": "tools/call", "params": {
                "name": "powershell_execute", "arguments": {
                    "path": str(powershell_project),
                    "script": "Write-Output 'SCENEBUILDER_POWERSHELL_SMOKE_OK'",
                    "confirm": True, "timeoutSeconds": 10}}},
        ])
        assert result.returncode == 0, result.stderr
        replies = {item["id"]: item for item in map(json.loads, result.stdout.splitlines())
                   if "id" in item}
        assert replies[1]["result"]["serverInfo"]["name"] == "concat", replies[1]
        names = {tool["name"] for tool in replies[2]["result"]["tools"]}
        assert {"timeline_read", "edit_apply", "edit_undo", "project_save",
                "project_summary", "clips_select", "timeline_validate", "preset_catalogue",
                "editing_capabilities", "editing_quality", "recipe_plan",
                "batch_edit", "bulk_animation", "bulk_transition", "bulk_effects",
                "bulk_canvas", "bulk_adjustment", "caption_configure",
                "c_builder_plan", "c_builder_status", "c_builder_execute", "c_builder_cancel",
                "project_home_list", "project_home_open", "project_home_create",
                "powershell_execute", "powershell_status", "powershell_stop"} <= names, names
        listed = replies[2]["result"]["tools"]
        assert len(listed) == len(names), "Duplicate tool names"
        assert "nextCursor" not in replies[2]["result"], "Legacy discovery must remain complete"
        page = replies[9]["result"]
        assert page["tools"] and page["tools"] == listed[:len(page["tools"])], page
        assert ("nextCursor" in page) == (len(page["tools"]) < len(listed)), page
        assert replies[10]["error"]["code"] == -32602, replies[10]
        assert {"c_builder_headless_inspect", "c_builder_headless_generate", "narration_import",
                "narration_status", "narration_read", "narration_export", "narration_transcribe",
                "narration_cancel", "recipe_plan", "batch_edit"} <= names, names
        sizes = {tool["name"]: len(json.dumps(tool, ensure_ascii=False, separators=(",", ":")).encode("utf-8"))
                 for tool in listed}
        for tool in listed:
            validate_schema(tool["inputSchema"])
        total = sum(sizes.values())
        print(f"MCP_DISCOVERY={len(names)} tools; schema catalogue={total} bytes")
        print("MCP_SCHEMA_SIZES=" + json.dumps(sizes, sort_keys=True))
        print("MCP_LARGEST_TOOLS=" + json.dumps(sorted(sizes.items(), key=lambda item: -item[1])[:10]))
        if total > CATALOGUE_WARNING_BYTES:
            print(f"::warning::MCP catalogue {total} bytes exceeds advisory {CATALOGUE_WARNING_BYTES}")
        for name, size in sizes.items():
            if size > TOOL_WARNING_BYTES:
                print(f"::warning::MCP tool {name} is {size} bytes; review schema growth")
        tools = {tool["name"]: tool for tool in listed}
        assert {"sfx_library", "narration_sync_plan"} <= names, names
        assert "sfx" in tools["preset_catalogue"]["inputSchema"]["properties"]["family"]["enum"]
        sfx_schema = tools["sfx_library"]["inputSchema"]
        assert {"mode", "id", "confirm"} <= set(sfx_schema["required"])
        assert set(sfx_schema["properties"]["mode"]["enum"]) == {"prepare", "favorite"}
        assert sfx_schema["properties"]["confirm"]["enum"] == [True]
        batch_fields = tools["batch_edit"]["inputSchema"]["properties"]
        sfx_choices = [choice for choice in batch_fields["operations"]["items"]["oneOf"]
                       if choice.get("properties", {}).get("action", {}).get("const") == "sfx_add"]
        assert len(sfx_choices) == 1, sfx_choices
        assert {"mediaId", "trackId", "start", "volume", "action"} <= set(sfx_choices[0]["required"])
        discovery = replies[3]["result"]["structuredContent"]["mcp"]["discovery"]
        assert discovery["toolCount"] == len(names)
        assert set(discovery["toolNames"]) == names
        assert all(discovery["sfx"][key] for key in ("library", "catalogue", "batchAdd", "narrationSync"))
        assert len(discovery["fingerprint"]) == 16
        print("SFX_DISCOVERY=PASS; FINGERPRINT=" + discovery["fingerprint"])
        assert {"dryRun", "includeCandidate", "expectedCandidateRevision"} <= set(batch_fields)
        recipe_fields = tools["recipe_plan"]["inputSchema"]["properties"]["recipe"]
        assert {"version", "name", "operations", "seed"} <= set(recipe_fields["required"])
        modes = tools["bulk_effects"]["inputSchema"]["properties"]["mode"]["enum"]
        assert {"apply", "remove_preset", "particle"} <= set(modes), modes
        assert tools["c_builder_execute"]["inputSchema"]["properties"]["confirmArchiveUsed"]["enum"] == [True]
        for name in ("project_home_open", "project_home_create"):
            schema = tools[name]["inputSchema"]
            assert "confirm" in schema["required"], schema
            assert schema["properties"]["confirm"]["enum"] == [True], schema
        powershell_schema = tools["powershell_execute"]["inputSchema"]
        assert {"path", "script", "confirm"} <= set(powershell_schema["required"])
        assert powershell_schema["properties"]["confirm"]["const"] is True
        assert powershell_schema["properties"]["timeoutSeconds"]["maximum"] <= 300
        for name in ("powershell_status", "powershell_stop"):
            assert {"path", "jobId"} <= set(tools[name]["inputSchema"]["required"])
        assert tools["project_home_list"]["inputSchema"]["properties"]["limit"]["maximum"] == 100
        for request_id in (4, 5, 6, 7, 8):
            reply = replies[request_id]
            assert "error" in reply or reply.get("result", {}).get("isError") is True, reply
        assert not (Path(root) / "ForbiddenHomeSmoke").exists(), "Headless Home creation mutated disk"
        assert replies[3]["result"]["structuredContent"]["mcp"]["mode"] == "headless", replies[3]
        powershell = replies[11]["result"]["structuredContent"]
        assert powershell["phase"] == "completed" and powershell["exitCode"] == 0, powershell
        assert "SCENEBUILDER_POWERSHELL_SMOKE_OK" in powershell["stdout"], powershell
        assert powershell["background"] is False, powershell
        run_background_powershell_lifecycle(exe, env, powershell_project)
        run_background_powershell_shutdown(exe, env, powershell_project)
        # Explicit live mode must fail closed without a running opted-in GUI,
        # not silently run a headless engine or claim a project lock.
        denied = run(exe, ["--mcp", "live"], env, [])
        assert denied.returncode != 0, "Live mode must fail without a GUI grant"
        assert not denied.stdout.strip(), denied.stdout
        print("PACKAGED_MCP_STDIO=PASS; LIVE_FAIL_CLOSED=PASS")


if __name__ == "__main__":
    main()
