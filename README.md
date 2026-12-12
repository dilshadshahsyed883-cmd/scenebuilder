# Scene Builder

**A Windows video editor with MCP automation, reusable editing workflows, and a separate GPU-rendering pipeline.**

Scene Builder combines a native Rust/Slint editing interface with tools for AI-assisted timeline work, media preparation, narration-driven assembly, and rendering. It is intended for workflows such as documentaries, narrated videos, and repeatable content production.

The native editor builds on [Concat](https://github.com/jub0t/Concat), pinned to upstream commit [79116bd](https://github.com/jub0t/Concat/commit/79116bd0f9a103c633d888603ad27890e929dbdc). Its editable source, Cargo lockfile, licence, and third-party notices are retained in [`upstream/`](upstream/).

> **Development status:** implementation, packaged-build verification, and real GPU acceptance are separate milestones. Features present in source are not automatically verified in a downloaded executable or deployed worker. Check the exact build's capabilities and verification results before relying on a workflow.

## What is in this repository?

| Area | Purpose |
| --- | --- |
| Native editing | Project and timeline editing, media import, titles, captions, effects, transitions, animation, and undo/redo through the desktop application. |
| MCP automation | Let a compatible AI client inspect projects and execute supported editing operations through the application's API. Live mode works with the active GUI session; headless mode uses a separate session. |
| Reusable workflows | Native presets, scoped bulk edits, media/overlay workflows, and narration-driven C Builder project preparation. Availability depends on the connected build and mode. |
| Offline project packaging | Prepare a ZIP locally for later transfer and rendering without submitting a cloud job from the editor. |
| GPU worker | Separate project-bundle processing and rendering components for CUDA-capable infrastructure. |
| Web application | A separately deployed FastAPI application for Studio, media, GPU queue, and uploader workflows. See its [README](scenebuilder-web/README.md). |

For exact tools, parameters, permissions, and restrictions, use the connected build's `concat_version`, `editing_capabilities`, `preset_catalogue`, and exposed tool schemas. The [MCP guide](upstream/docs/MCP.md) documents the editing workflows; it is not a substitute for checking the installed build.

## Get a Windows development build

1. Open [GitHub Actions](https://github.com/dilshadshahsyed883-cmd/scenebuilder/actions/workflows/concat-windows.yml).
2. Select a run for the intended branch and source commit whose native Windows compilation, packaging, smoke, and checksum checks succeeded.
3. Download the **SceneBuilder-Windows-x64-dev** artifact, extract it, and keep the EXE with its required runtime DLLs and licensing notices.
4. Check the included **SHA256SUMS** and exact source-SHA metadata. Review any applicable manual regression results for the same commit.

Development artifacts expire after **3 days**. A downloadable artifact may exist while independent detailed regressions are pending or failed; that is a development download, not a verified stable release.

Windows builds are **artifact-only by default**, including builds on `main`. They do not automatically publish a GitHub Release or tag. Build or release publication, GPU image deployment, and VPS changes require their existing separate approvals and validation.

## Connect an MCP client

### Edit the active GUI project

1. Open the intended project in Scene Builder.
2. Enable **Settings → Automation → Scripts and apps** and keep the listener on loopback (`127.0.0.1`).
3. Enable the built-in **Live** connection/editing controls.
4. Configure a compatible MCP client to launch the same executable with `--mcp live`.

Example configuration; replace the executable path with your actual installed or extracted location:

```json
{
  "mcpServers": {
    "concat": {
      "command": "C:\\Program Files\\SceneBuilder\\SceneBuilder.exe",
      "args": ["--mcp", "live"]
    }
  }
}
```

Read `concat_version` and `project_list` first. In Live mode, use the exact active GUI project path returned by the tool. Inspect the timeline before editing, and pass revision checks where required. After an interrupted call, inspect the project before retrying because the operation may already have completed.

| Mode | Session and limitations |
| --- | --- |
| Live | Uses the active GUI timeline, permission checks, undo, and autosave. It does not export or render remote preview frames. Conflicting dialogs, playback, gestures, or revoked permissions can block edits. |
| Headless | Runs a separate engine session with project locks and configured filesystem roots. Save edits explicitly. Export and preview support must be checked against the connected build. |
| Window | A separate Automation API path; it is not interchangeable with active-timeline Live editing. See the [MCP guide](upstream/docs/MCP.md). |

For ChatGPT's tunnel setup, reconnect behaviour, credentials, and mode-specific restrictions, follow the [MCP setup guide](upstream/docs/MCP.md#windows-built-in-chatgpt-tunnel-controls). Keep tokens and runtime keys out of project files, logs, and the repository.

## Prepare an offline project ZIP

In the Windows editor, choose **File → Prepare ZIP Only (Offline)...** or press **Ctrl+Q**.

This saves the current project through the atomic save path, prompts for a local ZIP destination, and reports progress and the final location. The default save location is `Desktop/Scene builder/Zip and Project Folder`.

No Salad credentials, cloud connection, queue submission, VPS access, or Drive access is required. Existing destination files and original media are not overwritten or removed. Upload the prepared ZIP manually when a separate rendering workflow is ready.

## GPU rendering and web workflows

The legacy desktop **GPU Config** and **GPU Render Queue** are retired. The native editor does not initialize the cloud queue or submit GPU jobs directly; GPU queue operations belong to the separate web workflow.

- The editor and GPU worker share **bundle version 1**.
- GPU execution requires a **CUDA-capable runner with NVDEC and NVENC**.
- Native editing eligibility, live preview, export compatibility, and verified GPU output are different checks.
- A successful source check, container startup, or manifest check does not establish a successful rendered video.
- Web source and configuration do not establish current VPS or external-service health. Consult the [Web README](scenebuilder-web/README.md) and [release gates](scenebuilder-web/deploy/RELEASE_GATES.md) before deployment.

## Source map

| Component | Canonical source | Build / verification entry point |
| --- | --- | --- |
| Windows editor and native engine | [`upstream/src/`](upstream/src/) | [Windows workflow](.github/workflows/concat-windows.yml), [engine guide](upstream/src/README.md) |
| MCP implementation and usage | [`upstream/src/crates/concat-mcp/`](upstream/src/crates/concat-mcp/) | [MCP guide](upstream/docs/MCP.md) |
| Project bundle and GPU worker | [`cloud_render/scenebuilder/`](cloud_render/scenebuilder/) | [Linux workflow](.github/workflows/concat-linux.yml) and component tests |
| Desktop packaging / GPU client components | [`scenebuilder_gpu/`](scenebuilder_gpu/) | Offline packaging and queue-contract checks in the Windows workflow |
| Web application | [`scenebuilder-web/`](scenebuilder-web/) | Independent Web essential/security CI; separately authorized manual VPS deployment |
| Maintenance and release policy | [`docs/REPOSITORY_GUIDE.md`](docs/REPOSITORY_GUIDE.md) | Exact source SHA, artifact checksums, regression results, and platform acceptance |

## Development

Clone the repository and use the active integration branch for the current development cycle:

```sh
git clone https://github.com/dilshadshahsyed883-cmd/scenebuilder.git
cd scenebuilder
git switch 11dec-improvements
```

The native Rust workspace is in `upstream/src/`. Building it requires Rust, the appropriate native C/C++ tooling, and FFmpeg development dependencies; platform setup is documented in the [engine guide](upstream/src/README.md#build-and-run) and checked-in workflows. The web and GPU components have their own dependencies.

Read [AGENTS.md](AGENTS.md), [CONTRIBUTING.md](CONTRIBUTING.md), and the [repository guide](docs/REPOSITORY_GUIDE.md) before making changes. Preserve the approved native UI and existing component contracts. During the current development cycle, tests and heavy builds remain deferred until the owner requests the verification stage.

## Verification and release boundaries

- Windows development artifacts require native compilation, portable packaging, packaged launch/MCP smoke, and source-SHA/checksum checks.
- [Windows detailed regressions](.github/workflows/concat-windows-regression.yml) run by explicit manual dispatch, with one group or all six selectable, without rebuilding the EXE or GPU image.
- Normal matched EXE/GPU requests start the GPU candidate after successful EXE packaging and smoke checks, then verify exact-SHA compatibility. A GPU candidate is not required for a desktop-only download.
- Stable verification still requires applicable regressions and actual platform/render acceptance on the intended versions.
- Web-only changes trigger Web verification workflows. Web deployment uses a reviewed, Web CI-verified main-line commit whose Web tree and workflow definitions match current `main`; unrelated EXE/GPU commits do not invalidate that Web approval.
- Use the Windows workflow's manual dispatch, or `.github/release-requests/windows-build-only.txt`, for a separately approved EXE-only build. Historical shared request markers are for matched Windows/GPU requests.
- No automatic release, tag, live deployment, service restart, or cleanup follows from a documentation change.

See the [repository guide](docs/REPOSITORY_GUIDE.md) for the full build, retention, compatibility, and rollback rules.

## Licensing and attribution

**This repository contains components under different terms; it does not have a single blanket MIT or proprietary licence.**

| Material | Applicable terms |
| --- | --- |
| Upstream Concat editor and AGPL-covered modifications | [GNU AGPL-3.0-or-later](upstream/LICENSE), with existing copyright and attribution retained. |
| Original, separately independent Scene Builder code within the stated scope | [Scene Builder Permission-Only Terms](SCENE_BUILDER_LICENSE.md). Written permission is required as specified there. |
| Third-party libraries, fonts, models, shaders, media, and other assets | Their respective licences and notices; start with [third-party notices](upstream/THIRD_PARTY_NOTICES.md) and adjacent component notices. |

Read the root [licensing guide](LICENSE.md) before copying, modifying, redistributing, or commercially using components. Public repository access does not replace the applicable licence. The permission-only notice does not override AGPL or other existing licences.

## Contributions

Describe the user problem, reproduction steps, intended behaviour, and affected execution modes in an issue or pull request. Report tests actually performed and unresolved runtime limitations; do not label unrun checks as passed.

Follow [CONTRIBUTING.md](CONTRIBUTING.md) for the shared integration branch, review, media rights, licensing, and release policy.
