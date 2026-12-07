# Reusable narration JSON

Use `narration-template.json` as a reusable starting format for any C Builder project. The JSON filename does not need to match the narration audio filename.

## Select it in C Builder

1. Select the narration audio.
2. Choose **Select JSON** and pick your edited transcript JSON.
3. C Builder validates the selected file and matches its segment text against the currently available media keyword groups.
4. The same selected JSON is used for supporting-clip placements and narration caption sidecars during preview and generation.
5. The selected JSON remains selected when you change narration audio. Choose another JSON file whenever you want to change the transcript/placements.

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
