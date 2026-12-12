# C Builder AI-authored timeline plan v1

C Builder keeps the existing keyword planner as a fallback. When ChatGPT supplies
`timelinePlan`, the model is the editorial planner and Concat is the deterministic
document validator, source verifier, native project writer, and media archiver.
No second embedded AI or keyword-scoring planner is introduced.

## Workflow

1. Call `c_builder_headless_inspect` for the story or project folder.
2. Read all `narrationSegments` pages using `narrationOffset` (100 per page).
3. Read all `mediaInventory` pages using `mediaOffset` (50 per page).
4. Visually inspect every candidate image/video using `media_visual_previews`
   in batches of at most eight exact inventory paths. Images return a thumbnail;
   videos return a sampled contact sheet. Audio is inventoried but is not sent
   to the visual-preview tool.
5. Author one complete native Concat document starting from the returned
   `timelineTemplate`. The template already contains every narration source as
   an audio media item and a full-length audio clip on the narration lane.
6. Submit the complete document in `timelinePlan` with the exact
   `builderRevision` and only the non-narration `assetIds` referenced by
   `document.media`.
7. C Builder validates the document and writes a native `concat.json` project.
   It also records the submitted plan as `timeline-plan.json`. It does not export.

## Plan envelope

```json
{
  "schema": "concat.cbuilder.timeline-plan",
  "version": 1,
  "source": {
    "builderRevision": "<64-character revision returned by inspect>",
    "assetIds": ["<exact asset IDs used by document.media>"],
    "story": "<optional exact story name>"
  },
  "document": {
    "...": "complete native Concat document from timelineTemplate"
  },
  "editorialNotes": "optional short explanation of editorial choices"
}
```

## Validation contract

- The document must contain exactly one active native Concat timeline.
- Track, clip, and media IDs must be unique; every clip must reference an existing
  track and every media reference must resolve.
- Only exact, unchanged paths from the inspected inventory may be used, apart
  from the narration sources already present in `timelineTemplate`.
- `source.assetIds` must contain each selected non-narration inventory asset
  exactly once. Unused media entries and unused asset IDs are rejected.
- Media kind, audio-stream metadata, file size, modification time, and known
  duration must agree with the inspected inventory.
- Every narration source must remain present in full, at normal speed, in its
  original order and relative timing. A single constant pre-roll offset is
  allowed so an authored opening can precede narration; individual sections
  cannot be independently shifted, trimmed, duplicated, or omitted.
- Timeline dimensions and frame rate must be positive. The plan is bounded to
  1,000 media items, 64 tracks, 20,000 clips, and a 32 MiB document.
- The native document must survive Concat's document-reader round trip.
- Any inventory, narration, project-intro settings, music inventory, or learned
  C Builder rules change after inspection invalidates the revision. Inspect and
  plan again rather than silently using stale inputs.

## Editorial ownership

ChatGPT chooses the shot order, durations, image/video balance, caption wording
and timing, typography, transitions, animation, overlays, effects, SFX, music,
and track layout. It must use only native Concat fields and supported package
IDs. C Builder does not silently add keyword-selected shots to an AI-authored
plan. If `timelinePlan` is omitted, the existing legacy planner continues to
run unchanged.

The project is written under `Desktop/Scene builder/Zip and Project Folder`
with collision-safe naming. Selected main-library visuals are journal-archived
to the main Clips library's `used/` folder, and selected Supporting clips are
archived to `Supporting clips/used/` while preserving any per-story subfolder.
The native project paths are rewritten after archival. Intro, project-intro,
Music, and Narration media remain in their source libraries, matching the
current C Builder archival scope.
