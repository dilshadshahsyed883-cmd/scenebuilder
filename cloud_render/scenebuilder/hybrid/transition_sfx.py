"""Project transition-owned audio onto a render-only manifest copy.

Shared by GPU preflight, offline packing, and direct local worker loading.
The native resolver supplies timing and gain; this module never regenerates
effects or adds authored clips to a desktop project.
"""
from pathlib import Path

TRACK = "__transition_sfx_render"
MEDIA_PREFIX = "__transition_sfx_media_"
CUE_PREFIX = "__transition_sfx_cue_"


def local_sfx_available(root, item):
    """Optional built-in cache files must stay inside their project cache."""
    try:
        path = root / Path(item["path"])
        if path.is_symlink() or path.parent.is_symlink():
            return False
        path = path.resolve(strict=True)
        return (path.parent == root / ".transition-sfx-v1"
                and path.suffix.lower() == ".wav" and path.is_file())
    except (KeyError, TypeError, ValueError, OSError):
        return False


def project_transition_audio(document, available=None):
    if not isinstance(document, dict) or "transitionSfxRender" not in document:
        return document
    result = dict(document)
    projection = result.pop("transitionSfxRender")
    if not projection or not result.get("transitionSfxEnabled", True):
        return result
    if not isinstance(projection, dict):
        raise ValueError("Invalid transition SFX projection")
    media, clips, track = (projection.get(k) for k in ("media", "clips", "track"))
    if (not isinstance(media, list) or not isinstance(clips, list)
            or not isinstance(track, dict) or track.get("id") != TRACK):
        raise ValueError("Invalid transition SFX render records")
    if len(media) > 56 or len(clips) > 50000:
        raise ValueError("Transition SFX projection exceeds catalogue limits")
    ids = set()
    kept = []
    for item in media:
        if (not isinstance(item, dict) or not isinstance(item.get("id"), str)
                or not item["id"].startswith(MEDIA_PREFIX) or item["id"] in ids
                or item.get("kind") != "audio" or not isinstance(item.get("path"), str)):
            raise ValueError("Invalid transition SFX media")
        ids.add(item["id"])
        if available is None or available(item):
            kept.append(item)
    kept_ids = {item["id"] for item in kept}
    cue_ids = set()
    cues = []
    for clip in clips:
        if (not isinstance(clip, dict) or not isinstance(clip.get("id"), str)
                or not clip["id"].startswith(CUE_PREFIX) or clip["id"] in cue_ids
                or clip.get("kind") != "audio" or clip.get("trackId") != TRACK
                or not isinstance(clip.get("mediaId"), str) or clip["mediaId"] not in ids):
            raise ValueError("Invalid transition SFX cue")
        cue_ids.add(clip["id"])
        if clip["mediaId"] in kept_ids:
            cues.append(clip)
    if not cues:
        return result
    timelines = result["timelines"]
    index = next((i for i, t in enumerate(timelines)
                  if t["id"] == result.get("activeTimelineId")), 0)
    active = timelines[index]
    if (any(t.get("id") == TRACK for t in active["tracks"])
            or any(c.get("id") in cue_ids for c in active["clips"])
            or any(m.get("id") in ids for m in result["media"])):
        raise ValueError("Transition SFX render ID collides with authored project")
    used = {clip["mediaId"] for clip in cues}
    active = dict(active, tracks=active["tracks"] + [track],
                  clips=active["clips"] + cues)
    timelines = list(timelines)
    timelines[index] = active
    return dict(result, timelines=timelines,
                media=result["media"] + [item for item in kept if item["id"] in used])
