# Scene Builder EXE ↔ Salad GPU render compatibility contract

**Owner:** `dilshadshahsyed883-cmd/scenebuilder` (desktop packaging and Salad worker).
**HyperFame:** HyperFame's native GPU Worker adapter consumes this same CUDA/NVENC image and Concat ZIP contract; it does not require a separate renderer image.
**VPS_1 role:** authenticated, bounded ZIP relay and persistent queue only; no video-feature gatekeeping.

## Explicit versioned handshake

The Windows Scene Builder GPU client authenticates to the worker and checks
`GET /api/capabilities` for supported worker API/bundle/render modes, plus:

```json
"render_contract": {"id": "concat-cuda-hybrid-v1", "version": 2}
```

`Prepare ZIP Only` / `Send to GPU` write the same render contract into
`bundle.json`. The Scene Builder worker validates any declared render contract
during package restore and rejects unknown or mismatched identifiers/versions.
The offline Python packer writes the same value.
The ID is case-sensitive and the version is an integer; null, boolean, string
and floating-point declarations are rejected by both clients and restore.

The capabilities response separately advertises
`compound_parent_transition_version: 1`. The Windows client checks the active
timeline's `concatCompoundTransitionsV1` records and refuses an upload when the
worker lacks this capability. Older images remain usable for projects without
parent-transition records.

Older saved **v1 ZIPs without `render_contract`** remain recoverable by
the current worker for retry/backward compatibility. This does **not** imply
all their contained editing features are supported by all images.

Update the explicit contract version for incompatible changes, and update
the PowerShell client, Python shared contract, tests and matching worker
image together. Never promote an EXE/image pair without matching contract
tests and Windows/source build and worker startup verification. Actual CUDA
rendering requires an NVIDIA GPU; CI simulation is not GPU acceptance.

## VPS_1 is transport, not renderer

VPS_1 must retain:

- secure Drive link parsing, canonical Drive Bridge, authenticated API/CSRF;
- bound ZIP size, bounded central directory, safe media paths/checksums;
- resumable chunks with SHA-256 and idempotent worker job identity;
- queue persistence/offline retry and verified MP4 download/Drive delivery.

VPS_1 does **not** call Scene Builder `POST /api/validate` before uploading, does
not decide whether PNG/JPEG, transitions, effects or captions are renderable,
and does not invent renderer feature flags. The worker owns final validation
and communicates its real failed/rendered status.

The EXE may call `POST /api/validate` directly for immediate user feedback
before upload. The current CUDA worker accepts still JPEG/PNG files
(`.jpg`, `.jpeg`, `.png`) and verifies that the file contents match the
extension. It normalizes RGB, RGBA, grayscale, palette transparency and CMYK
JPEG through Pillow, applies EXIF orientation, preserves PNG alpha and uses
alpha-aware CUDA resizing/compositing. Still-image inputs are limited to
100 million pixels; GIF, WebP, TIFF and BMP are not admitted. Video decoding
uses the worker's NVDEC path. This format support does not imply physical GPU
acceptance or GPU ASR availability.

## Timeline transition boundary tolerance

The desktop accepts an incoming transition when the outgoing clip's authored
end and incoming clip's authored start differ by less than half a frame at the
timeline frame rate. The worker applies that same check to authored seconds
before rounding either endpoint to a frame. Their rounded frame indices can
legitimately differ by one when the boundary straddles a rounding midpoint;
that alone is not a gap or overlap. Real gaps/overlaps outside the half-frame
tolerance, unsupported clip kinds and unsupported transition IDs remain
rejected. Parent-owned transitions require direct image/video endpoints or
compound surfaces containing at least one image/video member; shape/text-only
surfaces are not transition endpoints.

## Fixed Canvas viewports (contract version 2)

Version 2 composes ordinary content transforms/keys inside the fixed `canvasViewportV1` opening. Both desktop preview and CUDA render clip output at the same rounded/rotated aperture. Original native crop/stretch restrictions remain. The standalone and embedded Windows helpers require a version 2 worker before upload; a version 1 worker would not understand the new geometry. Version 1 project documents and stored version 1 ZIPs remain readable by the version 2 worker. Publish the EXE and image from the same full source SHA, and verify startup/contract evidence separately from physical GPU acceptance.

## Portable title and caption font compatibility

The worker accepts the complete shipped desktop font catalogue, normalizes family names, resolves native weights in the 100–900 range to the nearest available face, and uses packaged italic faces where available. Windows-only names use deterministic bundled substitutions (e.g. Arial -> Inter; unknown families -> Hanken Grotesk). This is a portable approximation, not pixel-exact reproduction of a Windows-only font or synthetic italic. Substitutions are logged; missing packaged files and invalid input remain errors. The authenticated capabilities endpoint describes the policy and supported face catalogue. No arbitrary project-controlled paths or font downloads are accepted.

The same resolver is used by manifest validation and caption rendering; the candidate image smoke suite checks every shipped font asset and exercises animated native titles across the catalogue. Existing strict guards for unsupported non-font renderer features are preserved. A candidate passing software checks is not evidence of physical GPU rendering or exact desktop text shaping parity.

Glyph coverage is checked against the bundled font cmap and visible glyph masks. Missing grapheme clusters use deterministic bundled fallback runs, preserving the selected face wherever it covers the text. Measurement, wrapping, outline, fill and karaoke positioning share the same layout; unsupported characters use a visible replacement with a warning. Complex bidi isolates and cross-font shaping remain approximate; custom system fonts and exact desktop rasterization are not promised. The image gate includes mixed-script and missing-glyph tests in addition to the full native title matrix.
