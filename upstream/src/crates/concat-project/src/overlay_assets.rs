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
