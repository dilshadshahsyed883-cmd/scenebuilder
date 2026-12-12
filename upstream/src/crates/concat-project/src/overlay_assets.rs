// SPDX-License-Identifier: AGPL-3.0-or-later
//! Embedded original PNG library; callers must materialize project-owned media
//! before using these assets in native clips or GPU packages.
use serde::{Deserialize, Serialize};
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
/// Metadata for a bundled overlay asset.
pub struct OverlayAssetInfo {
    /// Stable asset identifier.
    pub id: String,
    /// Display name of the asset.
    pub name: String,
    /// Asset category.
    pub category: String,
    /// Native image width in pixels.
    pub width: u32,
    /// Height of the rendered element.
    pub height: u32,
    /// Recorded licence information.
    pub license: String,
    /// Recorded asset source.
    pub origin: String,
    #[serde(default)]
    /// Search tags associated with the asset.
    pub tags: Vec<String>,
}
/// Read the bundled overlay asset catalogue.
pub fn builtin_catalog() -> Result<Vec<OverlayAssetInfo>, serde_json::Error> {
    serde_json::from_str(include_str!("../overlay-assets/catalog.json"))
}
/// Return the bundled PNG bytes for an asset identifier.
pub fn builtin_png(id: &str) -> Option<&'static [u8]> {
    match id {
        "torn-paper" => Some(include_bytes!("../overlay-assets/torn-paper.png")),
        "masking-tape" => Some(include_bytes!("../overlay-assets/masking-tape.png")),
        "brush-stroke" => Some(include_bytes!("../overlay-assets/brush-stroke.png")),
        "handdrawn-arrow" => Some(include_bytes!("../overlay-assets/handdrawn-arrow.png")),
        "corner-frame" => Some(include_bytes!("../overlay-assets/corner-frame.png")),
        "soft-vignette" => Some(include_bytes!("../overlay-assets/soft-vignette.png")),
        "marker-underline" => Some(include_bytes!("../overlay-assets/marker-underline.png")),
        "highlight-circle" => Some(include_bytes!("../overlay-assets/highlight-circle.png")),
        "film-frame" => Some(include_bytes!("../overlay-assets/film-frame.png")),
        "dust-grain" => Some(include_bytes!("../overlay-assets/dust-grain.png")),
        "film-scratches" => Some(include_bytes!("../overlay-assets/film-scratches.png")),
        "warm-glow" => Some(include_bytes!("../overlay-assets/warm-glow.png")),
        "kraft-paper" => Some(include_bytes!("../overlay-assets/kraft-paper.png")),
        "white-paper-strip" => Some(include_bytes!("../overlay-assets/white-paper-strip.png")),
        "notebook-paper" => Some(include_bytes!("../overlay-assets/notebook-paper.png")),
        "washi-tape" => Some(include_bytes!("../overlay-assets/washi-tape.png")),
        "black-paper-rip" => Some(include_bytes!("../overlay-assets/black-paper-rip.png")),
        "receipt-paper" => Some(include_bytes!("../overlay-assets/receipt-paper.png")),
        "curved-arrow" => Some(include_bytes!("../overlay-assets/curved-arrow.png")),
        "double-arrow" => Some(include_bytes!("../overlay-assets/double-arrow.png")),
        "dashed-circle" => Some(include_bytes!("../overlay-assets/dashed-circle.png")),
        "focus-rectangle" => Some(include_bytes!("../overlay-assets/focus-rectangle.png")),
        "check-mark" => Some(include_bytes!("../overlay-assets/check-mark.png")),
        "crosshair-target" => Some(include_bytes!("../overlay-assets/crosshair-target.png")),
        "dry-brush" => Some(include_bytes!("../overlay-assets/dry-brush.png")),
        "ink-swipe" => Some(include_bytes!("../overlay-assets/ink-swipe.png")),
        "red-paint-streak" => Some(include_bytes!("../overlay-assets/red-paint-streak.png")),
        "highlighter-strip" => Some(include_bytes!("../overlay-assets/highlighter-strip.png")),
        "chalk-underline" => Some(include_bytes!("../overlay-assets/chalk-underline.png")),
        "double-underline" => Some(include_bytes!("../overlay-assets/double-underline.png")),
        "diagonal-swipe" => Some(include_bytes!("../overlay-assets/diagonal-swipe.png")),
        "letterbox-frame" => Some(include_bytes!("../overlay-assets/letterbox-frame.png")),
        "thin-white-border" => Some(include_bytes!("../overlay-assets/thin-white-border.png")),
        "viewfinder-frame" => Some(include_bytes!("../overlay-assets/viewfinder-frame.png")),
        "instant-photo-frame" => Some(include_bytes!("../overlay-assets/instant-photo-frame.png")),
        "amber-light-leak" => Some(include_bytes!("../overlay-assets/amber-light-leak.png")),
        "blue-light-leak" => Some(include_bytes!("../overlay-assets/blue-light-leak.png")),
        "prism-flare" => Some(include_bytes!("../overlay-assets/prism-flare.png")),
        "soft-spotlight" => Some(include_bytes!("../overlay-assets/soft-spotlight.png")),
        "fine-film-grain" => Some(include_bytes!("../overlay-assets/fine-film-grain.png")),
        "heavy-film-grain" => Some(include_bytes!("../overlay-assets/heavy-film-grain.png")),
        "floating-dust" => Some(include_bytes!("../overlay-assets/floating-dust.png")),
        "vertical-film-wear" => Some(include_bytes!("../overlay-assets/vertical-film-wear.png")),
        "grunge-edges" => Some(include_bytes!("../overlay-assets/grunge-edges.png")),
        "paper-fibers" => Some(include_bytes!("../overlay-assets/paper-fibers.png")),
        "ink-splatter" => Some(include_bytes!("../overlay-assets/ink-splatter.png")),
        "distressed-speckles" => Some(include_bytes!("../overlay-assets/distressed-speckles.png")),
        "cracked-surface" => Some(include_bytes!("../overlay-assets/cracked-surface.png")),
        "smudged-corners" => Some(include_bytes!("../overlay-assets/smudged-corners.png")),
        "starburst-badge" => Some(include_bytes!("../overlay-assets/starburst-badge.png")),
        "speech-bubble" => Some(include_bytes!("../overlay-assets/speech-bubble.png")),
        "comic-burst" => Some(include_bytes!("../overlay-assets/comic-burst.png")),
        "map-pin" => Some(include_bytes!("../overlay-assets/map-pin.png")),
        "sparkle-cluster" => Some(include_bytes!("../overlay-assets/sparkle-cluster.png")),
        "ribbon-banner" => Some(include_bytes!("../overlay-assets/ribbon-banner.png")),
        "rating-stars" => Some(include_bytes!("../overlay-assets/rating-stars.png")),
        _ => None,
    }
}


/// Write a known immutable embedded PNG to a project-owned directory. Never
/// replace a user file or follow a link outside the canonical project folder.
pub fn materialize(project: &std::path::Path, id: &str) -> Result<std::path::PathBuf,String> {
    let bytes=builtin_png(id).ok_or("Unknown built-in overlay PNG")?;
    materialize_bytes(project,id,bytes)
}

/// Only allow stable built-in IDs or content-addressed custom IDs.
pub fn valid_asset_id(id:&str)->bool {
    builtin_png(id).is_some() || id.strip_prefix("custom-").is_some_and(|hash|hash.len()==64&&hash.bytes().all(|b|b.is_ascii_digit()||(b'a'..=b'f').contains(&b)))
}

/// Write verified asset bytes into the project.
pub fn materialize_bytes(project:&std::path::Path,id:&str,bytes:&[u8])->Result<std::path::PathBuf,String>{
    use std::io::Write;
    if !valid_asset_id(id)||bytes.is_empty()||bytes.len()>16*1024*1024{return Err("Invalid overlay asset ID or size".into());}
    let project=project.canonicalize().map_err(|e|e.to_string())?;
    if !project.is_dir(){return Err("Overlay project must be a directory".into());}
    let folder=project.join("overlay-assets");
    std::fs::create_dir_all(&folder).map_err(|e|e.to_string())?;
    if std::fs::symlink_metadata(&folder).map_err(|e|e.to_string())?.file_type().is_symlink()
        ||folder.canonicalize().map_err(|e|e.to_string())?!=folder {
        return Err("Unsafe overlay asset directory".into());
    }
    let path=folder.join(format!("{id}.png"));
    match std::fs::OpenOptions::new().write(true).create_new(true).open(&path){
        Ok(mut file)=>{
            if let Err(e)=file.write_all(bytes).and_then(|_|file.sync_all()){
                drop(file);let _=std::fs::remove_file(&path);return Err(e.to_string());
            }
        },
        Err(e) if e.kind()==std::io::ErrorKind::AlreadyExists=>{
            let meta=std::fs::symlink_metadata(&path).map_err(|e|e.to_string())?;
            if !meta.is_file()||meta.file_type().is_symlink()||meta.len()!=bytes.len() as u64
                ||path.canonicalize().map_err(|e|e.to_string())?!=path
                ||std::fs::read(&path).map_err(|e|e.to_string())?!=bytes{
                return Err("Existing overlay asset differs; refusing overwrite".into());
            }
        },
        Err(e)=>return Err(e.to_string()),
    }
    Ok(path)
}
