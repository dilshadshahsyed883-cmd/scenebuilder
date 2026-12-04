#!/usr/bin/env python3
"""Stream a Cargo/unittest command and reject a successful zero-test run."""
import re
import subprocess
import sys


def executed_tests(output):
    output = re.sub(r"\x1b\[[0-9;]*m", "", output)
    cargo = re.findall(
        r"test result: ok\. (\d+) passed; (\d+) failed; (\d+) ignored;", output)
    if cargo:
        return sum(int(passed) + int(failed) for passed, failed, _ in cargo)
    python = re.findall(r"^Ran (\d+) tests? in ", output, re.MULTILINE)
    skipped = re.findall(r"^OK \(skipped=(\d+)\)", output, re.MULTILINE)
    return sum(map(int, python)) - sum(map(int, skipped))


def main(argv=None):
    command = list(sys.argv[1:] if argv is None else argv)
    if command[:1] == ["--"]:
        command.pop(0)
    if not command:
        raise SystemExit("Expected a Cargo test or Python unittest command")
    process = subprocess.Popen(command, stdout=subprocess.PIPE,
                               stderr=subprocess.STDOUT, text=True,
                               encoding="utf-8", errors="replace")
    output = []
    for line in process.stdout:
        print(line, end="", flush=True)
        output.append(line)
    status = process.wait()
    if status:
        return status
    count = executed_tests("".join(output))
    if count <= 0:
        print("::error::Test command succeeded without executing any active tests")
        return 1
    print(f"Verified {count} executed tests")
    return 0


if __name__ == "__main__":
    sys.exit(main())
