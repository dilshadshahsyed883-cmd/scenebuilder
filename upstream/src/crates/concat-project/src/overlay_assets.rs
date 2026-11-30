// SPDX-License-Identifier: AGPL-3.0-or-later
//! Embedded original PNG library; callers must materialize project-owned media
//! before using these assets in native clips or GPU packages.
use serde::{Deserialize, Serialize};
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverlayAssetInfo {
    pub id: String,
    pub name: String,
    pub category: String,
    pub width: u32,
    pub height: u32,
    pub license: String,
    pub origin: String,
}
pub fn builtin_catalog() -> Result<Vec<OverlayAssetInfo>, serde_json::Error> {
    serde_json::from_str(include_str!("../overlay-assets/catalog.json"))
}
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
