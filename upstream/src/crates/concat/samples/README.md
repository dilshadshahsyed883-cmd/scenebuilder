# Reusable narration JSON

Use `narration-template.json` as a reusable starting format for any C Builder project. The JSON filename does not need to match the narration audio filename.

## Select it in C Builder

1. Select the narration audio.
2. Choose **Select JSON** and pick your edited transcript JSON.
3. C Builder validates the selected file and matches its segment text against the currently available media keyword groups.
4. The selected JSON is reused when another narration is selected until a different JSON file is chosen.

## Format

- Root object: `segments` is the preferred array. `cues`, `sourceSegments`, or a top-level array are also accepted by the parser.
- Each segment needs `start`, `end`, and non-empty `text`. `caption` or `content` may be used instead of `text`.
- Timestamps may be seconds (`start`, `end`) or milliseconds (`startMs`, `endMs`).
- `id` is optional; when present it should be unique and stable.
- Optional project context: `title`, `topic`, `subject`, and `description`.
- Segment start times must be ordered, end must be later than start, and every timestamp must fit within the selected narration duration.
- Keep the file below 16 MiB and use no more than 100,000 segments.

Replace the sample wording and timestamps with your own narration. Do not leave the example timestamps unchanged unless they match the audio.
