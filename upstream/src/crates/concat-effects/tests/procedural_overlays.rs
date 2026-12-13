// SPDX-License-Identifier: AGPL-3.0-or-later
//! The procedural overlay packages must be part of the built-in desktop
//! catalogue and their preview shaders must satisfy the native WGSL contract.

use concat_effects::Catalogue;

#[test]
fn new_procedural_overlays_load_as_native_gpu_effects() {
    let catalogue = Catalogue::builtin();
    for id in [
        "concat.particles-film-scratches",
        "concat.particles-lens-flare",
        "concat.particles-smoke",
        "concat.particles-film-dirt",
    ] {
        let package = catalogue
            .get(id)
            .unwrap_or_else(|| panic!("{id}: missing from built-in effect catalogue"));
        assert!(package.shader().is_some(), "{id}: missing preview shader");
        assert!(!package.probes.is_empty(), "{id}: missing GPU colour probes");
        assert!(package.transition().is_none(), "{id}: overlay must not be a transition");
        assert!(
            package.check_fixtures().is_empty(),
            "{id}: overlay fixture contract failed"
        );
    }
}
