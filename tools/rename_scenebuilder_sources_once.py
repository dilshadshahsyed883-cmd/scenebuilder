"""One-time source directory rename; keep persisted formats and VPS identities."""
import ast
import re
import subprocess
from pathlib import Path

ROOT = Path.cwd()
MOVES = {
    "concat-web": "scenebuilder-web",
    "concat_gpu": "scenebuilder_gpu",
    "cloud_render/concat": "cloud_render/scenebuilder",
}
SELF = "tools/rename_scenebuilder_sources_once.py"
WORKFLOW = ".github/workflows/scenebuilder-source-rename-once.yml"

def git(*args):
    return subprocess.check_output(["git", *args])

def change(text):
    # Both the installed worker and source import paths move together.
    text = text.replace("cloud_render/concat", "cloud_render/scenebuilder")
    text = text.replace("cloud_render.concat", "cloud_render.scenebuilder")
    text = text.replace(r"cloud_render\/concat", r"cloud_render\/scenebuilder")
    text = text.replace(r"cloud_render\\concat", r"cloud_render\\scenebuilder")
    text = text.replace(r"cloud_render\concat", r"cloud_render\scenebuilder")
    # Separate path components in Python, Rust, JS and test fixtures.
    text = re.sub(r"""(["']cloud_render["']\s*(?:/\s*|,\s*|\)\.join\(\s*|\)\.joinpath\(\s*)["'])concat(["'])""", r"\g<1>scenebuilder\2", text)
    text = re.sub(r'(?<![\w.-])concat_gpu(?=[/\\])', 'scenebuilder_gpu', text)
    text = re.sub(r"""(["'])concat_gpu\1""", r"\g<1>scenebuilder_gpu\1", text)
    # Protect deployed filesystem names, service names and the historic
    # standalone repo URL. Only rename checkout-relative Web paths.
    def web_path(m):
        left = text[max(0, m.start()-200):m.start()]
        if re.search(r'(?:/etc/|/srv/|/var/lib/|/var/backups/|/var/log/|/run/|/tmp/|/usr/local/sbin/|github\.com/[^/\s]+/)$', left):
            return m.group()
        return "scenebuilder-web"
    text = re.sub(r"(?<![\w.-])concat-web(?=[/\\])", web_path, text)
    text = re.sub(r"(working-directory:\s*)concat-web\b", r"\g<1>scenebuilder-web", text)
    text = re.sub(r"""(\$(?:approved|main_tip):)concat-web(?=["'])""", r"\g<1>scenebuilder-web", text)
    # Standalone repo-root path components, but not runtime service labels.
    text = re.sub(r"""((?:/|\.join\(|\.joinpath\(|Path\()\s*["'])concat-web(["'])""", r"\g<1>scenebuilder-web\2", text)
    text = re.sub(r"""(git\s+(?:add|mv|diff|ls-files)[^\n]*?\s)concat-web(?=\s|$)""", r"\g<1>scenebuilder-web", text)
    text = re.sub(r"dilshadshahsyed883-cmd/concat(?![-\w])", "dilshadshahsyed883-cmd/scenebuilder", text)
    return text

def main():
    assert not git("status", "--porcelain"), "checkout not clean"
    tracked = [Path(p.decode("utf-8")) for p in git("ls-files", "-z").split(b"\0") if p]
    assert all(Path(old).is_dir() and not Path(new).exists() for old, new in MOVES.items())
    count = 0
    for p in tracked:
        if p.as_posix() in {SELF, WORKFLOW} or p.is_symlink():
            continue
        # Preserve the upstream legal text and binary assets byte-for-byte.
        if p.name in {"LICENSE", "CLA.md", "TRADEMARK.md", "THIRD_PARTY_NOTICES.md"}:
            continue
        try:
            raw = p.read_bytes()
            if b"\0" in raw:
                continue
            before = raw.decode("utf-8")
        except UnicodeDecodeError:
            continue
        after = change(before)
        if p.as_posix() == "tools/gpu_manifest_preflight.py":
            old = "            from cloud_render.scenebuilder.hybrid.project import validate_gpu_manifest"
            assert old in after
            after = after.replace(old, """            # Previously approved immutable worker images retain their old module path.
            try:
                from cloud_render.scenebuilder.hybrid.project import validate_gpu_manifest
            except ModuleNotFoundError as exc:
                if exc.name not in ("cloud_render", "cloud_render.scenebuilder"):
                    raise
                from cloud_render.concat.hybrid.project import validate_gpu_manifest""")
        if after != before:
            if p.suffix == ".py":
                ast.parse(after, filename=str(p))
            p.write_bytes(after.encode("utf-8"))
            count += 1
    for old, new in MOVES.items():
        subprocess.run(["git", "mv", old, new], check=True)
    # Ensure no new code points to the removed source locations. The legacy
    # pinned-image import is deliberately the sole old Python package reference.
    for p in (Path(".github/workflows").glob("*.yml")):
        if p.as_posix() == WORKFLOW:
            continue
        s = p.read_text()
        assert not re.search(r"cloud_render(?:/|\.)concat\b|concat_gpu/|(?<![\w./-])concat-web/|working-directory:\s*concat-web\b", s), str(p)
    assert "cloud_render.scenebuilder.gpu.worker" in Path("cloud_render/scenebuilder/gpu/Dockerfile").read_text()
    assert "scenebuilder-web" in Path("scenebuilder-web/deploy/manual-integration-release.sh").read_text()
    assert "/etc/concat-web/concat-web.env" in Path("scenebuilder-web/deploy/manual-integration-release.sh").read_text()
    assert Path("scenebuilder_gpu/concat_gpu_client.ps1").is_file()
    print("Updated source files:", count)
    subprocess.run(["bash", "-n", "scenebuilder-web/deploy/manual-integration-release.sh"], check=True)
    subprocess.run(["python3", "-m", "unittest", "cloud_render.scenebuilder.tests.test_project_bundle", "scenebuilder-web.tests.test_release_security_contract"], check=True)
    # Keep the one-shot helper and workflow out of the resulting source tree.
    subprocess.run(["git", "rm", SELF, WORKFLOW], check=True)
    subprocess.run(["git", "add", "-A"], check=True)
    subprocess.run(["git", "diff", "--cached", "--check"], check=True)

if __name__ == "__main__":
    main()
