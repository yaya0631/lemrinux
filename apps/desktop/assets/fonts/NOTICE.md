# Lemrinux Icons (Linux)

`LemrinuxIcons.ttf` is a renamed copy of the Material Design Icons web font
from `@mdi/font` 7.4.47 (Pictogrammers, <https://pictogrammers.com/>),
with only its character map changed: the legacy UI code points the Lemrinux
interface uses now point at the matching Material Design Icons glyphs. No
glyph outlines or metrics were modified, and no third-party UI font is
included.

- Package: `@mdi/font` 7.4.47 (`fonts/materialdesignicons-webfont.ttf`)
- License: Apache License 2.0 (`LICENSE-APACHE-2.0.txt`) and the
  Pictogrammers Free License (`LICENSE-MDI.txt`).
- Family name in this file: `Lemrinux Icons`.
- Rebuild/adjust with `node scripts/build-icon-font.mjs <unpacked @mdi/font> apps/desktop/assets/fonts/LemrinuxIcons.ttf`.

The font is registered with Slint at runtime (`unstable-fontique-011`) and
selected through `Theme.icons`.
