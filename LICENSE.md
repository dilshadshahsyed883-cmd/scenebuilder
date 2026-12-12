# Scene Builder licensing guide

This file identifies the repository's existing licensing documents. It is an index, not a new licence grant or a replacement for any component's terms.

## Upstream editor and covered modifications

Scene Builder includes the Concat editor, based on upstream commit [79116bd](https://github.com/jub0t/Concat/commit/79116bd0f9a103c633d888603ad27890e929dbdc).

The upstream editor and modifications covered by its licence remain under **GNU Affero General Public License, version 3 or later (AGPL-3.0-or-later)**. The full licence text is retained in [upstream/LICENSE](upstream/LICENSE). Preserve the applicable copyright notices, source attribution, and third-party notices.

The separate Scene Builder permission-only notice does not impose additional restrictions on AGPL-covered material.

## Original independent Scene Builder material

[SCENE_BUILDER_LICENSE.md](SCENE_BUILDER_LICENSE.md) contains the existing **Permission-Only Terms** for original Scene Builder code owned by the copyright holder that is a separate, independent work, is not derived from or combined into an AGPL-covered work, and is not already subject to another licence.

Those terms require prior written permission for the activities they describe, except as permitted by applicable law. They do not place the application as a whole under a proprietary licence. Moving or renaming code does not change its applicable licence.

For permission requests concerning material within that scope, contact the [repository owner](https://github.com/dilshadshahsyed883-cmd).

## Third-party components and assets

Libraries, fonts, models, shaders, sounds, images, and other third-party material retain their respective licences. Consult:

- [Upstream third-party notices](upstream/THIRD_PARTY_NOTICES.md).
- [Effect and sound asset upstream licences](upstream/src/crates/concat-api/src/sfx_assets/UPSTREAM-LICENSES.md).
- [Overlay asset licence](upstream/src/crates/concat-project/overlay-assets/LICENSE.txt).
- Font licence files in [upstream/src/crates/concat-text/fonts/](upstream/src/crates/concat-text/fonts/).
- Other licence and notice files adjacent to the material being used.

The notice collection describes component attribution; the actual dependencies and assets included in a particular build determine which component terms accompany that build.

## Scope of this guide

This repository does not apply one blanket licence to all files. This guide preserves the existing component distinctions and does not relicense third-party code, certify compliance for a particular binary, or grant rights over user-supplied media.
