# Scene Builder

**A Windows video editor with MCP automation, reusable editing workflows and a separate GPU-rendering pipeline.**

Scene Builder combines a native Rust/Slint editor with tools for timeline editing, media preparation, narration-led assembly and rendering. It is designed for documentary, narrated-video and repeatable content-production workflows.

The native editor builds on [Concat](https://github.com/jub0t/Concat), pinned to upstream commit [79116bd](https://github.com/jub0t/Concat/commit/79116bd0f9a103c633d888603ad27890e929dbdc). Its editable source, Cargo lockfile, licence and third-party notices are retained in [upstream/](upstream/).

> **Verification boundary:** source implementation, packaged Windows builds, live editing, exported media and real GPU output are separate checks. A feature in source or a successful CI job does not automatically prove that the connected executable or deployed worker supports it.

## Quick navigation

- [Repository components](#repository-components)
- [Download a Windows development build](#download-a-windows-development-build)
- [Connect an MCP client](#connect-an-mcp-client)
- [Prepare an offline project ZIP](#prepare-an-offline-project-zip)
- [GPU and web workflows](#gpu-and-web-workflows)
- [Development and verification](#development-and-verification)
- [Licensing](#licensing-and-attribution)

## Repository components

| Area | What it does |
| --- | --- |
| **Native editor** | Project and timeline editing, media import, titles, captions, effects, transitions, animation and undo/redo. |
| **MCP automation** | Lets a compatible AI client inspect projects and request supported editing operations through the application's API. |
| **Reusable workflows** | Native presets, scoped bulk edits, media/overlay workflows and narration-driven C Builder project preparation. |
| **Offline packaging** | Prepares a project ZIP locally for later transfer; it does not submit a cloud job. |
| **GPU worker** | Processes project bundles and renders on separately configured CUDA-capable infrastructure. |
| **Web application** | Separate FastAPI application for Studio, media, GPU queue and uploader workflows. See [scenebuilder-web/](scenebuilder-web/README.md). |

For exact tool names, parameters, permissions, modes and restrictions, query the connected build's concat_version, editing_capabilities, preset_catalogue and exposed tool schemas. The [MCP guide](upstream/docs/MCP.md) explains the workflows but does not replace runtime capability discovery.

## Download a Windows development build

1. Open [GitHub Actions → Windows workflow](https://github.com/dilshadshahsyed883-cmd/scenebuilder/actions/workflows/concat-windows.yml).
2. Select a run for the intended branch and exact source commit.
3. Download SceneBuilder-Windows-x64-dev only when the native compilation, packaging, smoke and checksum checks for that run have succeeded.
4. Extract the artifact while keeping the executable with its required runtime DLLs and licence notices.
5. Verify SHA256SUMS and the embedded source-SHA metadata. Check applicable manual regression results for the same commit separately.

Development artifacts have a **3-day retention period**. An available artifact is a development download, not automatically a stable release; detailed regressions may still be pending or failed.

Windows builds are artifact-only by default, including builds from main. They do not automatically publish a GitHub Release or tag. GPU image deployment, VPS changes and release publication remain separate approval and verification steps.

## Connect an MCP client

Scene Builder includes its MCP server. A compatible client launches the same application executable with the appropriate MCP mode.

### Live editing quick start

1. Open the intended project in Scene Builder.
2. Enable **Settings → Automation → Scripts and apps**.
3. Keep the listener bound to loopback (127.0.0.1).
4. Enable the built-in **Live** connection/editing controls.
5. Configure the client to launch the same executable with --mcp live.

Example Windows client configuration; replace the executable path with the actual installation path:

    {
      "mcpServers": {
        "concat": {
          "command": "C:\\Program Files\\SceneBuilder\\SceneBuilder.exe",
          "args": ["--mcp", "live"]
        }
      }
    }

Call concat_version and project_list first. Use the exact active GUI project path returned by the connected tool. Read the timeline and current revision before editing. If a request is interrupted or the connection drops, inspect the project before retrying because an operation may already have completed.

### MCP execution modes

| Mode | Session | Important boundaries |
| --- | --- | --- |
| **Live** | Uses the active GUI project and timeline, with GUI permissions, undo and autosave. | Does not export or render remote preview frames. Playback, manual gestures, conflicting dialogs or revoked permissions can block edits. |
| **Headless** | Runs a separate engine session with project locks and configured filesystem roots. | Save edits explicitly. Preview and export support depend on the connected build. |
| **Window** | Uses the separate Automation API path. | Not interchangeable with active-timeline Live editing; see the [MCP guide](upstream/docs/MCP.md). |

For ChatGPT tunnel setup, reconnect behaviour, credentials and mode restrictions, follow the [Windows tunnel guide](upstream/docs/MCP.md#windows-built-in-chatgpt-tunnel-controls). Keep tokens and runtime keys out of project files, logs and Git.

## Prepare an offline project ZIP

In the Windows editor, select **File → Prepare ZIP Only (Offline)...** or press **Ctrl+Q**.

The editor saves the current project through its atomic save path, prompts for a local ZIP destination and reports progress and the final location. The default destination is:

**Desktop/Scene builder/Zip and Project Folder**

This local workflow does not require Salad credentials, cloud connectivity, queue submission, VPS access or Drive access. It does not overwrite existing destination files or remove original media. Upload the ZIP manually only when a separate rendering workflow is ready.

## GPU and web workflows

The legacy desktop **GPU Config** and **GPU Render Queue** are retired. The native editor does not initialize the cloud queue or submit GPU jobs directly; queue operations belong to the separate web workflow.

- The editor and GPU worker share **project bundle version 1**.
- GPU execution requires a CUDA-capable runner with NVDEC and NVENC.
- Native editing eligibility, Live preview, export compatibility and verified GPU output are different checks.
- A source check, container startup or manifest check does not establish that a video rendered successfully.
- Web source/configuration does not establish current VPS or external-service health. Read the [Web README](scenebuilder-web/README.md) and [Web release gates](scenebuilder-web/deploy/RELEASE_GATES.md) before any deployment work.

## Source map

| Component | Canonical source | Build / verification reference |
| --- | --- | --- |
| Windows editor and native engine | [upstream/src/](upstream/src/) | [Windows workflow](.github/workflows/concat-windows.yml), [engine guide](upstream/src/README.md) |
| MCP implementation | [upstream/src/crates/concat-mcp/](upstream/src/crates/concat-mcp/) | [MCP guide](upstream/docs/MCP.md) |
| Project bundle and GPU worker | [cloud_render/scenebuilder/](cloud_render/scenebuilder/) | [Linux workflow](.github/workflows/concat-linux.yml) and component tests |
| Desktop GPU client components | [scenebuilder_gpu/](scenebuilder_gpu/) | Offline packaging and queue-contract checks in the Windows workflow |
| Web application | [scenebuilder-web/](scenebuilder-web/) | Independent Web essential/security CI; separately authorized manual VPS deployment |
| Maintenance and release policy | [docs/REPOSITORY_GUIDE.md](docs/REPOSITORY_GUIDE.md) | Exact source SHA, artifact checksums, regression results and platform acceptance |

## Development and verification

The current integration work is maintained on 11dec-improvements. The native Rust workspace is in upstream/src/; building it requires Rust, the appropriate native C/C++ tooling and FFmpeg development dependencies. Platform setup is documented in the [engine guide](upstream/src/README.md#build-and-run). Web and GPU components have their own dependencies.

Before changing code, read [AGENTS.md](AGENTS.md), [CONTRIBUTING.md](CONTRIBUTING.md) and the [repository guide](docs/REPOSITORY_GUIDE.md). Preserve the approved native UI, tool contracts and existing component boundaries.

During the current development cycle, tests and heavy builds remain deferred until the owner requests the verification stage. Do not infer that tests, builds, exports or visual regressions passed merely because documentation was updated.

### Verification and release boundaries

- Windows development artifacts require native compilation, portable packaging, packaged launch/MCP smoke and source-SHA/checksum checks.
- [Windows detailed regressions](.github/workflows/concat-windows-regression.yml) run by explicit manual dispatch, with one group or all six selectable, without rebuilding the EXE or GPU image.
- Stable verification also requires applicable same-SHA regressions and acceptance on the intended platform.
- Web-only changes use the Web essential/security workflows. Web deployment is a separate, manually authorized VPS operation; GitHub Actions does not perform SSH/Tailscale deployment, service restarts or Nginx cutover.
- No automatic release, tag, live deployment, service restart or cleanup follows from a documentation change.

See the [repository guide](docs/REPOSITORY_GUIDE.md) for full build, retention, compatibility and rollback policy.

## Licensing and attribution

**There is no single blanket licence for every component in this repository.**

| Material | Terms |
| --- | --- |
| Pinned upstream Concat editor and AGPL-covered modifications | [GNU AGPL-3.0-or-later](upstream/LICENSE), with upstream copyright and attribution retained. |
| Original, separately independent Scene Builder code within the stated scope | [Scene Builder Permission-Only Terms](SCENE_BUILDER_LICENSE.md). Written permission is required as described there. |
| Third-party libraries, fonts, models, shaders and other assets | Their individual licences and notices; start with [third-party notices](upstream/THIRD_PARTY_NOTICES.md) and component notices. |

Read [LICENSE.md](LICENSE.md) before copying, modifying, redistributing or commercially using any component. Public repository access does not replace the applicable licence, and the permission-only notice does not override AGPL or other third-party terms.

## Contributions

Open an issue or pull request with the user problem, reproduction steps, expected behaviour and affected execution modes. Report only tests actually performed and list unresolved runtime limitations. Follow [CONTRIBUTING.md](CONTRIBUTING.md) for branch, review, media-rights, licensing and release requirements.
