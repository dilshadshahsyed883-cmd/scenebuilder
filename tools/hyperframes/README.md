# Scene Builder × HyperFrames

This is the first isolated integration layer for the agreed eight HyperFrames capabilities. HyperFrames creates editable HTML/CSS/JavaScript motion-graphics projects and renders assets; Scene Builder remains the editor and final timeline renderer.

## Architecture

- HyperFrames is an optional sidecar renderer. It does not replace the native Scene Builder animation system, the GPU worker, CUDA, NVENC, project bundles, or existing timeline contracts.
- Rendered assets are ordinary MP4, transparent WebM, or ProRes MOV files. Import them through Scene Builder's existing Media Bin → Import flow, then place them on the timeline.
- The bridge does not overwrite source footage or existing exports. It creates collision-safe output names and a JSON provenance sidecar.
- The bridge never invokes paid HeyGen generation or account sign-in. Registry installs require an explicit add command; transcription, audio analysis and grading use the local HyperFrames CLI paths.
- Registry components that are paste-in snippets are installed and recorded in HYPERFRAMES_COMPONENTS.md; standalone registry blocks are mounted automatically.

## Requirements

- Node.js 22.19 or newer.
- HyperFrames CLI: npm install -g hyperframes.
- FFmpeg and FFprobe on PATH.
- A working HyperFrames browser/Chrome environment. Run the doctor command before creating assets.

From the repository root in PowerShell:

~~~powershell
python tools/hyperframes/bridge.py doctor
python tools/hyperframes/bridge.py init --project "$env:USERPROFILE\Desktop\Scene builder\HF-Test"
~~~

If the HyperFrames executable is installed in a non-standard location, set SCENEBUILDER_HYPERFRAMES to its executable or .mjs entrypoint.

## The eight integrations

| Priority | Integration | How the bridge uses HyperFrames |
| --- | --- | --- |
| 1 | Animation Registry | Search and install ready-made motion blocks and components from the official registry. |
| 2 | Cinematic Typography | Search title, kinetic-type and text-reveal blocks; mount standalone blocks into a project. |
| 3 | Source Cards | Install X, Reddit, YouTube-comment and news-ticker cards; author a custom newspaper visual recreation. |
| 4 | Caption Components | Install official caption snippets or generate a timed, transparent caption overlay with clean, highlight, karaoke or editorial styling. |
| 5 | Transition Library | Search and install the official dissolve, blur, push, scale, radial and other transition blocks. |
| 6 | Charts & Maps | Search and install animated chart, statistics, heatmap and map blocks. |
| 7 | Motion Doctrine | Validate a scene-seam ledger for axis, direction, mid-motion continuity and incoming speed. HyperFrames browser checks remain the final composition gate. |
| 8 | Media Tools | Run local transcription, audio inspection and validated colour-treatment commands. Remote/paid generation is not called by this bridge. |

The registry is live and changes over time. Search before choosing an item:

~~~powershell
python tools/hyperframes/bridge.py catalog animation-registry
python tools/hyperframes/bridge.py catalog cinematic-typography
python tools/hyperframes/bridge.py catalog source-cards
python tools/hyperframes/bridge.py catalog caption-components
python tools/hyperframes/bridge.py catalog transition-library
python tools/hyperframes/bridge.py catalog charts-maps
~~~

Catalog uses HyperFrames' default local word-search tier. It does not silently download the optional on-device semantic-search model.

## Install and mount a registry item

Create a project, then install a block. The CLI writes the source into the project and the bridge mounts standalone blocks in index.html.

~~~powershell
python tools/hyperframes/bridge.py init --project "$env:USERPROFILE\Desktop\Scene builder\Eagles-HF"
python tools/hyperframes/bridge.py add --project "$env:USERPROFILE\Desktop\Scene builder\Eagles-HF" --item x-post --start 2 --duration 5
~~~

Pass variable values only when the selected registry item declares them:

~~~powershell
python tools/hyperframes/bridge.py add --project .\Eagles-HF --item data-chart --variables '{"title":"Quarterback performance"}'
~~~

Some official components are source snippets rather than standalone compositions. They are installed without pretending they are mounted; follow the exact instructions recorded in HYPERFRAMES_COMPONENTS.md.

## Newspaper source card

This makes a self-contained, editable newspaper-style recreation. It is visibly labelled as a recreation and includes a source-reference line. It does not scrape or invent publication details.

~~~powershell
python tools/hyperframes/bridge.py newspaper --project .\Eagles-HF --publication "The Daily Chronicle" --date "January 12, 2026" --headline "The headline exactly as verified" --excerpt "A short excerpt copied from the source." --byline "Reporter name" --source-url "https://example.com/original-report"
~~~

Replace the example values with details verified against the original source. If no source URL is available, the card says so.

## Animated captions

Use a word-timed HyperFrames transcript JSON for precise karaoke timing. SRT/VTT is also accepted, but word timings are estimated across each cue and the bridge prints a warning.

~~~powershell
python tools/hyperframes/bridge.py transcribe --project .\Eagles-HF --input .\Narration\voiceover.mp3 --language en
python tools/hyperframes/bridge.py captions --project .\Eagles-HF --transcript .\Eagles-HF\assets\transcript.json --style highlight --font-size 50 --min-words 3 --max-words 6 --bottom 80
~~~

The generated caption overlay has a transparent background, bottom-centre placement and one group visible at a time. Review the word timings before export.

## Motion doctrine ledger

Create a JSON ledger for a multi-scene composition and validate each seam. Each scene has an entry and exit object with axis, direction, phase, and speed. Both sides of a cut must stay on the same axis and direction, meet mid-motion, and preserve at least half the outgoing speed.

~~~json
{
  "version": 1,
  "scenes": [
    {
      "id": "intro",
      "entry": {"axis": "x", "direction": "left", "phase": "mid-motion", "speed": 1.0},
      "exit": {"axis": "x", "direction": "left", "phase": "mid-motion", "speed": 1.0}
    },
    {
      "id": "reveal",
      "entry": {"axis": "x", "direction": "left", "phase": "mid-motion", "speed": 0.8},
      "exit": {"axis": "x", "direction": "left", "phase": "mid-motion", "speed": 0.9}
    }
  ]
}
~~~

~~~powershell
python tools/hyperframes/bridge.py motion-check --ledger .\motion-ledger.json
~~~

This checks the authored ledger, not the actual rendered pixels. The HyperFrames browser check and a visual review are still required.

## Media tools

~~~powershell
python tools/hyperframes/bridge.py audio --input .\Music\bed.mp3
python tools/hyperframes/bridge.py grade --project .\Eagles-HF --selector "#hero" --grading '{"preset":"warm-daylight","intensity":0.6}'
python tools/hyperframes/bridge.py grade --project .\Eagles-HF --selector "#hero" --grading '{"preset":"warm-daylight","intensity":0.6}' --apply
~~~

The grade command is a dry run unless --apply is supplied. The bridge does not call media-use generate, HeyGen voices, paid video/image generation, or other remote providers.

## Render and import into Scene Builder

Run the final browser gate, render, probe the output, and optionally export directly into a Scene Builder project's Clips\HyperFrames folder:

~~~powershell
python tools/hyperframes/bridge.py render --project .\Eagles-HF --format mp4 --quality looks --fps 30 --scene-builder-project "$env:USERPROFILE\Desktop\Scene builder\Eagles-Collapse"
~~~

For transparent overlays, choose WebM or ProRes MOV:

~~~powershell
python tools/hyperframes/bridge.py render --project .\Eagles-HF --format webm --scene-builder-project "$env:USERPROFILE\Desktop\Scene builder\Eagles-Collapse"
~~~

Then in Scene Builder:
1. Open the existing project.
2. In the Media Bin, choose Import and select the exported file from Clips\HyperFrames.
3. Drag the imported asset onto the required timeline track.
4. Check duration, alpha, audio and frame alignment in the actual editor.

MP4 is opaque. WebM/MOV can preserve transparency when the composition itself has a transparent background. The bridge does not claim visual or GPU-render parity until the asset has been inspected in Scene Builder.

## Safety and preservation

- Existing footage is copied or referenced, never moved or deleted.
- Existing output files are not overwritten; a numeric suffix is added.
- No automatic install, remote media generation, account sign-in, GPU build, EXE build, deployment or main-branch merge is performed.
- HyperFrames is an external Apache-2.0 project. The bridge does not vendor its source; registry items are fetched by the official HyperFrames CLI into the user's project.
