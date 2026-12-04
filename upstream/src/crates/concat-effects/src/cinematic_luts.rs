// SPDX-License-Identifier: AGPL-3.0-or-later
//! Original display-referred cinematic tables, embedded rather than imported.
use crate::{Error, Package};

pub const IDS: &[&str] = &[
    "concat.lut-teal-orange",
    "concat.lut-dark-cinema",
    "concat.lut-black-gold",
    "concat.lut-kodak-2383-style",
    "concat.lut-arctic-blue",
    "concat.lut-golden-hour",
    "concat.lut-bleach-bypass",
    "concat.lut-vintage-film",
    "concat.lut-soft-cinema",
    "concat.lut-cyberpunk",
];
pub fn contains(id: &str) -> bool { IDS.contains(&id) }
const SOURCES: &[(&str, &str, &str)] = &[
    ("concat.lut-teal-orange", "Teal & Orange", include_str!("../cinematic-luts/teal-orange.cube")),
    ("concat.lut-dark-cinema", "Dark Cinema", include_str!("../cinematic-luts/dark-cinema.cube")),
    ("concat.lut-black-gold", "Black & Gold", include_str!("../cinematic-luts/black-gold.cube")),
    ("concat.lut-kodak-2383-style", "Kodak 2383 Style", include_str!("../cinematic-luts/kodak-2383-style.cube")),
    ("concat.lut-arctic-blue", "Arctic Blue", include_str!("../cinematic-luts/arctic-blue.cube")),
    ("concat.lut-golden-hour", "Golden Hour", include_str!("../cinematic-luts/golden-hour.cube")),
    ("concat.lut-bleach-bypass", "Bleach Bypass", include_str!("../cinematic-luts/bleach-bypass.cube")),
    ("concat.lut-vintage-film", "Vintage Film", include_str!("../cinematic-luts/vintage-film.cube")),
    ("concat.lut-soft-cinema", "Soft Cinema", include_str!("../cinematic-luts/soft-cinema.cube")),
    ("concat.lut-cyberpunk", "Cyberpunk", include_str!("../cinematic-luts/cyberpunk.cube")),
];
const SHADER: &str = "fn effect(uv: vec2<f32>) -> vec4<f32> { let c = sample(uv); return vec4<f32>(look(c.rgb), c.a); }";
pub(crate) fn packages() -> impl Iterator<Item = Result<Package, Error>> {
    SOURCES.iter().map(|&(id, name, table)| {
        let description = if id == "concat.lut-kodak-2383-style" {
            "Original film-print-inspired look; not an official Kodak LUT."
        } else { "Original cinematic 3D color look." };
        let manifest = format!(
            "format = 2\n[effect]\nid = {id:?}\nname = {name:?}\nkind = \"filter\"\ncategory = \"Cinematic LUTs\"\ndescription = {description:?}\n[lut]\nfile = \"look.cube\"\n[wgsl]\nentry = \"effect.wgsl\"\nspace = \"display\"\n[card.params]\nintensity = 75\n"
        );
        Package::from_embedded_lut(&manifest, SHADER, table)
    })
}
