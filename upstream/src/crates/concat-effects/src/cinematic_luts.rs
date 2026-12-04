// SPDX-License-Identifier: AGPL-3.0-or-later
//! Original display-referred cinematic tables, embedded rather than imported.
use crate::{At, Error, Package, Probe};

pub use concat_project::model::CINEMATIC_LUT_IDS as IDS;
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

// Pinned LUT vertices decoded from SDR display RGB into the working light space.
const VERTEX_PROBES: &[(&str, [[f32; 4]; 5])] = &[
    ("concat.lut-arctic-blue", [[0.000024549, 0.000024549, 0.000024549, 1.0], [1.000000000, 1.000000000, 1.000000000, 1.0], [0.597078468, 0.000352082, 0.002220029, 1.0], [0.007608376, 0.946871187, 0.021934001, 1.0], [0.000000000, 0.000048526, 0.669708759, 1.0]]),
    ("concat.lut-black-gold", [[0.000000000, 0.000000000, 0.000000000, 1.0], [1.000000000, 1.000000000, 1.000000000, 1.0], [0.318961815, 0.000301667, 0.000094258, 1.0], [0.107494030, 0.884194124, 0.051823233, 1.0], [0.000000000, 0.000000000, 0.255865025, 1.0]]),
    ("concat.lut-bleach-bypass", [[0.000000881, 0.000000881, 0.000000881, 1.0], [1.000000000, 1.000000000, 1.000000000, 1.0], [0.150426470, 0.001922024, 0.001866886, 1.0], [0.197091438, 0.742840766, 0.181143294, 1.0], [0.000022027, 0.000021935, 0.105272903, 1.0]]),
    ("concat.lut-cyberpunk", [[0.000000881, 0.000000881, 0.000000881, 1.0], [1.000000000, 1.000000000, 1.000000000, 1.0], [1.000000000, 0.000000000, 0.000000000, 1.0], [0.000000000, 1.000000000, 0.000000000, 1.0], [0.000000000, 0.000000000, 1.000000000, 1.0]]),
    ("concat.lut-dark-cinema", [[0.000000000, 0.000000000, 0.000000000, 1.0], [1.000000000, 1.000000000, 1.000000000, 1.0], [0.487954380, 0.000000000, 0.000000000, 1.0], [0.025573579, 0.970545058, 0.017914302, 1.0], [0.000000000, 0.000000000, 0.501068208, 1.0]]),
    ("concat.lut-golden-hour", [[0.000056634, 0.000056634, 0.000056634, 1.0], [1.000000000, 1.000000000, 1.000000000, 1.0], [1.000000000, 0.000000000, 0.000000000, 1.0], [0.000000383, 1.000000000, 0.000000000, 1.0], [0.000017213, 0.000003992, 1.000000000, 1.0]]),
    ("concat.lut-kodak-2383-style", [[0.000024549, 0.000024549, 0.000024549, 1.0], [1.000000000, 1.000000000, 1.000000000, 1.0], [1.000000000, 0.000000000, 0.000000000, 1.0], [0.000387176, 1.000000000, 0.000000000, 1.0], [0.000000000, 0.000000000, 1.000000000, 1.0]]),
    ("concat.lut-soft-cinema", [[0.000094043, 0.000094043, 0.000094043, 1.0], [1.000000000, 1.000000000, 1.000000000, 1.0], [0.922277989, 0.001059288, 0.001253242, 1.0], [0.001981915, 0.938407927, 0.000364748, 1.0], [0.000381800, 0.000400058, 0.887324572, 1.0]]),
    ("concat.lut-teal-orange", [[0.000003003, 0.000003003, 0.000003003, 1.0], [1.000000000, 1.000000000, 1.000000000, 1.0], [0.993412700, 0.000000000, 0.000001021, 1.0], [0.000034154, 1.000000000, 0.000000000, 1.0], [0.000000000, 0.000000000, 1.000000000, 1.0]]),
    ("concat.lut-vintage-film", [[0.000496362, 0.000496362, 0.000496362, 1.0], [1.000000000, 1.000000000, 1.000000000, 1.0], [0.804210206, 0.005896193, 0.006385739, 1.0], [0.017102804, 0.882363572, 0.005897395, 1.0], [0.002541170, 0.002031247, 0.694862746, 1.0]]),
];

pub(crate) fn packages() -> impl Iterator<Item = Result<Package, Error>> {
    SOURCES.iter().map(|&(id, name, table)| {
        let description = if id == "concat.lut-kodak-2383-style" {
            "Original film-print-inspired look; not an official Kodak LUT."
        } else { "Original cinematic 3D color look." };
        let manifest = format!(
            "format = 2\n[effect]\nid = {id:?}\nname = {name:?}\nkind = \"filter\"\ncategory = \"Cinematic LUTs\"\ndescription = {description:?}\n[lut]\nfile = \"look.cube\"\n[wgsl]\nentry = \"effect.wgsl\"\nspace = \"display\"\n[card.params]\nintensity = 75\n"
        );
        let mut package = Package::from_embedded_lut(&manifest, SHADER, table)?;
        let expected = VERTEX_PROBES.iter().find(|(key, _)| *key == id)
            .expect("every cinematic table has pinned vertex probes").1;
        for (input, expect) in [
            [0.0, 0.0, 0.0, 1.0], [1.0, 1.0, 1.0, 1.0],
            [1.0, 0.0, 0.0, 1.0], [0.0, 1.0, 0.0, 1.0], [0.0, 0.0, 1.0, 1.0],
        ].into_iter().zip(expected) {
            package.probes.push(Probe { name: format!("{id} vertex {input:?}"),
                at: At::Default, params: Default::default(), input, to: None,
                progress: None, expect, tolerance: 0.004 });
        }
        Ok(package)
    })
}
