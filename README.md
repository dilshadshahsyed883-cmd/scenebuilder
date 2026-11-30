# SceneBuilder

<p align="center"><img src="assets/scenebuilder.svg" width="112" alt="SceneBuilder logo"></p>

**AI-assisted video editing, automated project creation and cloud GPU rendering.**

SceneBuilder is an independently branded modification of the original Concat editor. Original copyright, AGPL licensing and third-party notices remain intact. Existing internal identifiers and project formats are retained for compatibility.

The native Windows editor is based on Concat v0.2.8, pinned to [79116bd](https://github.com/jub0t/Concat/commit/79116bd0f9a103c633d888603ad27890e929dbdc). Its editable source, Cargo lockfile, licence and notices are in `upstream/`. The Windows workflow compiles and smoke-tests the edited Rust/Slint application. Download the development bundle from the run's artifacts.

The legacy desktop GPU Config and GPU Render Queue are retired; the native editor does not initialize the cloud queue or submit GPU jobs directly. Use the web queue for GPU rendering. The editor and GPU worker still share bundle version 1. GPU execution requires a CUDA-capable runner with NVDEC and NVENC.

Windows File menu offers **Prepare ZIP Only (Offline)...** (`Ctrl+Q`), with the save dialog defaulting to `Desktop/Concat`. This saves the current project using the same atomic save path, then asks for a local `.zip` destination and displays creation progress and the final file location. The archive uses the unchanged `Concat-Bundle` worker format, with a private temporary `concat.json` snapshot just like queued GPU preparation. No Salad credentials, connection, queue submission, VPS access, or Drive access is needed. Existing destination files and original media are never overwritten or removed. The prepared ZIP can be uploaded manually elsewhere for later GPU rendering.

The upstream editor retains its AGPL-3.0-or-later licence and third-party notices.

## Source and release map

| Component | Canonical source | Verification |
| --- | --- | --- |
| Windows editor | `upstream/src/` | Rust tests and frozen Windows smoke in `.github/workflows/concat-windows.yml` |
| Project bundle and GPU worker | `cloud_render/scenebuilder/` | `.github/workflows/concat-linux.yml` and component tests |
| Concat Web | `scenebuilder-web/` | Independent Web essential/security CI; manual VPS deployment only. See [Web README](scenebuilder-web/README.md). |
| Desktop GPU client | `scenebuilder_gpu/` | Offline packaging and queue-contract checks in the Windows workflow |

**Windows builds are artifact-only by default (including main).** Download `SceneBuilder-Windows-x64-dev` from Actions immediately after selected source preflights and the native build with mandatory smoke/checksum checks succeed. Selected detailed Windows regressions run in independent jobs afterward; a pending or failed regression does not invalidate the download but the artifact is not verified stable. Retry using Re-run failed jobs, not Re-run all jobs, to avoid repeating successful compilation. Unrelated heavy regression groups are skipped by default; manual dispatch `full_verification` runs all groups. Missing baseline or uncertain/shared changes select all groups. It contains the EXE, required DLLs, SHA256SUMS and exact source-SHA metadata, and expires after 3 days. No automatic GitHub Release or tag is created; a GPU candidate is not required for the desktop download. Release publication requires separate explicit owner approval and, for a matched EXE/GPU release, the same-SHA verification gate. A successful build or container startup is not real-GPU acceptance. Preserve `upstream/LICENSE` and third-party notices when distributing the editor.

## Repository maintenance

See the [repository guide](docs/REPOSITORY_GUIDE.md) for source ownership, validation and release/storage policy, and [CONTRIBUTING.md](CONTRIBUTING.md) for changes and review.

Web-only changes trigger only the Web verification workflows. Use the Windows workflow's manual dispatch on main, or a commit touching `.github/release-requests/windows-build-only.txt`, for an EXE-only build. Use the historical shared request paths only when both Windows and GPU candidate builds are explicitly requested; Web deployment packages only `scenebuilder-web/` and retains the existing service and runtime state. The former standalone Web repository is retained for rollback during migration.

Web releases use a reviewed Web CI-verified main-line commit with identical `scenebuilder-web/` tree and Web workflow definitions to current main. Unrelated EXE/GPU commits or build status cannot block Web deployment; changes to Web inputs require fresh Web CI.
