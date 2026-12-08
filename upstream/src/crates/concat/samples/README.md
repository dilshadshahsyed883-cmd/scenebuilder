# Reusable narration JSON

Use `narration-template.json` as a reusable starting format for any C Builder project. The JSON filename does not need to match the narration audio filename.

## Select it in C Builder

1. Select the narration audio.
2. Choose **Select JSON** and pick your edited transcript JSON.
3. C Builder validates the selected file and matches its segment text against the currently available media keyword groups.
4. The same selected JSON is used for supporting-clip placements and narration caption sidecars during preview and generation.
5. Selecting a different narration audio clears the prior JSON selection and discovers that audio's same-stem sidecar. Reselecting the same audio keeps a valid custom JSON selection. Select JSON again when you want to attach a different reusable transcript.

## Transcript format

- Root object: `segments` is the preferred array. `cues`, `sourceSegments`, or a top-level array are also accepted by the transcript parser.
- Each segment needs `start`, `end`, and non-empty `text`. `caption` or `content` may be used instead of `text`.
- Timestamps may be seconds (`start`, `end`) or milliseconds (`startMs`, `endMs`).
- `id` is optional; when present it should be unique and stable.
- Optional project context: `title`, `topic`, `subject`, and `description`.
- Segment start times must be ordered, end must be later than start, and every timestamp must fit within the selected narration duration.

## Supporting clips (optional)

Keep `supportingClipsVersion` set to `1`. Leave `supportingClips` as an empty array when no supporting clips are needed. Each placement uses:

- `mediaFilename`: path relative to the narration project's Supporting clips folder.
- `sourceStartSeconds` and `sourceEndSeconds`: source trim range; the end must not exceed the source media duration.
- `placement.type`: currently `after_segment`.
- `placement.segmentIndex`: zero-based index into `segments`.

The matching media must exist in the narration project's Supporting clips folder. The folder is resolved from the narration/project name; the JSON filename itself is not used to determine it.

## Limits

- Keep the file below 16 MiB and use no more than 100,000 transcript segments.
- Replace the sample wording and timestamps with your own narration.
- Do not leave example timestamps unchanged unless they match the audio.

## Select a project folder (single audio or sections)

Select **Project Folder** in C Builder. Keep the input package under
`Desktop/Scene builder/<Project Name>/` with these contents:

| Location | Contents |
| --- | --- |
| `<Project Name>.json` | Optional main project/timeline instructions in the root |
| `Narration/` | Narration audio files and transcript JSON files only |
| `Supporting clips/` | Supporting videos/images, retaining names such as S1C1.mp4 |
| `intro/` | Intro video files, optional `intro narration.mp3` and `intro music.mp3` |
| `Music/` | One optional background audio file |

Folder names and file references are matched without case sensitivity. The main
media library remains the shared `Scene builder/clips` folder. The input package
is separate from generated projects. Generated native projects and offline ZIPs
are saved in `Desktop/Scene builder/Zip and Project Folder/`; names are numbered
when they collide. **Prepare ZIP Only** uses this folder automatically.

### Detection

- Without a root JSON, one narration audio uses its same-stem transcript. If no
  same-stem JSON exists, a single transcript JSON in Narration can be used.
  No transcript is also valid for manual media selection.
- Multiple narration audios require a root project JSON with explicit section
  order. The `sections` array is playback order; filenames are never sorted into
  an inferred narration sequence.
- Multiple root JSON files, multiple unmatched transcripts, missing references,
  duplicate section IDs/audio references, and out-of-range placements are errors.
- Existing V1 supporting-clip JSON and V2 `concat.cbuilder.timeline-input` JSON
  remain accepted for single-audio packages. Transcript files in Narration stay
  separate from root timeline instructions. Unknown instructions are rejected.

### Root project JSON

Copy `project-folder-template.json` to the input project's root and rename it
as desired. Its schema is `concat.cbuilder.project`, version `1`.

- `project.name` is optional; the folder name is the default.
- `sections` is required and ordered. Each row has a unique `id`, an `audio`
  filename and a `transcript` filename, both relative to Narration.
- Each transcript uses the timestamped segments format documented above.
  Segment timestamps are local to that section audio, starting at zero.
- `supportingClips` is optional. `sectionId` identifies the narration section.
  `mediaFilename` is relative to Supporting clips. Source trims are local to the
  actual extracted media file, never timestamps from the original YouTube video.
- Placements accept `after_segment`/`before_segment` with `segmentId` or a
  zero-based `segmentIndex`, or `at_time` with section-local `timeSeconds`.
  Multiple clips at one point retain their JSON order.
- An optional `planning` object accepts a complete native C Builder planning
  profile. Intro/music enable switches, duration controls and volume controls
  continue to use the existing UI settings. The flat package intro replaces the
  separate video-only intro selection when a package is selected.
- Narration and media durations are measured from the files. C Builder computes
  section offsets and inserted durations. Supporting clips pause narration,
  keep original audio, and extend the timeline. Narration remains complete.
- Section audios remain separate editable sources in the native project. Each
  split narration clip receives a caption sidecar bound to its own source window.
- Unsupported render effects/overlays are not silently accepted as instructions.

Both **Select Audio** and **Select JSON** remain enabled while idle. Select Audio
retains the complete-narration workflow. Select JSON accepts a root project JSON,
V2 timeline input, or a transcript; when no audio is selected, transcript input
looks for a same-stem audio beside it. An ambiguous/missing match requires selecting
an audio or providing explicit section references, rather than guessing.

Headless MCP uses the same resolver via optional `projectFolder` on
`c_builder_headless_inspect`. The existing `story` input remains available;
`projectFolder` and `story` are mutually exclusive. The folder must be within the
connection's authorized roots. GUI, Live MCP preview/generation and Headless MCP
share the native section assembly and supporting-clip engine.

## Ordered sections without authored timestamps

Use `project-ordered-sections-template.json` in the project root when Narration
contains several audio/transcript pairs. Replace the example filenames with the
actual filenames. The `sections` array is playback order. A supporting clip's
`sectionId` identifies which narration audio it follows; `placement.type` can be
`after_section` or `before_section`. No timestamp or transcript segment index is
needed for these boundaries. The app measures the complete audio duration and
converts the section boundary onto the existing narration timeline.

The example plays section_001, S1C1, section_002, S1C2, then section_003. Supporting
videos play their full measured length when source trims are omitted. Existing
`sourceStartSeconds`/`sourceEndSeconds` trims remain available; still images need
`durationSeconds` (or an explicit source end) to specify display length. Multiple
supporting clips at a shared boundary keep their order in the supportingClips
array. Narration audio is not dropped or overlapped, and captions use the original
section transcripts. Those transcripts still contain audio-derived timestamps;
the root JSON needs ordering only.

This extends the existing project schema, not the proposed
`concat.cbuilder.sequence` schema. Text-only sequence JSON remains unsupported.

For ordered section audios without separate transcript files, `transcript` may be
omitted and `text` may contain the exact section script. The planner can match
visual keywords across that section's measured duration. This is section-level
script matching; it does not manufacture word timing or caption sidecars. Use
`after_section`/`before_section` for these sections. `after_segment` and
`before_segment` require a real timestamped transcript. If neither text nor a
transcript is supplied, manual media selection remains available. A referenced
transcript that is missing or invalid is still an error.

## Audio-only fallback

Select Audio does not require a transcript JSON. If the automatic same-stem JSON
is absent, audio processing continues without an error and media selection stays
manual. Existing manual keyword shares are preserved by the planner. An available
valid sidecar is still loaded for automatic relevant-media matching. Malformed or
unreadable JSON is not treated as missing, and an explicitly selected missing JSON
still reports an error. Unused supporting media is not scanned when no placement
instructions exist; merely having a supporting-clips folder cannot make an
otherwise valid audio-only preview or native generation fail.

## Refresh the selected project folder

Use Refresh beside Media Selection to reload the current project without reopening
a folder picker. It rereads the root instructions, narration files and durations,
transcripts, supporting media and placements, intro, and music. The sibling shared
clips catalogue is refreshed with its existing metadata cache. The work stays on
background workers and generation is disabled until validation finishes.

Refresh preserves the current project name, output directory, planning controls,
intro/music settings and manual keyword overrides. It clears stale previews and
recomputes automatic matching using the new inputs. An explicitly selected main
JSON is retained if it still exists; if removed, the root is searched again. A
failed folder load retains the selected root so Refresh can retry after files are
corrected. The button is disabled until a project folder is selected and while a
scan/generation or blocked used-media transaction is active.

For section entries without an explicit transcript filename, loading/refreshing
now discovers an exact same-stem JSON beside the section audio. For example,
Narration/section_001.json becomes available when refreshing section_001.mp3.
Unrelated files such as narration_sections.json are not substituted as a section
transcript. An explicitly declared transcript reference continues to take priority.
