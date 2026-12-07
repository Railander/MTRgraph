# Embedded font provenance

MTRgraph embeds vector glyph outlines for printable ASCII and the accented
Latin letters used by its Brazilian Portuguese interface. They are a
development-time outline trace of permissively licensed OpenType fonts; no
font binary, generation script, build script, or build-time dependency is
committed or required.

## Source

- Family: **MonaspiceNe Nerd Font Mono** (Monaspace Neon, Nerd Fonts patch)
- Weight: **Medium**
- File: `MonaspiceNeNerdFontMono-Medium.otf`
- Upstream: <https://github.com/githubnext/monaspace> and
  <https://github.com/ryanoasis/nerd-fonts>
- Monaspace version field: 1.200 (`78643`, i.e. `0x13333` in 16.16)
- SHA-256 of the source OTF:
  `3a005fae79e3eb5eadc2b5e4ab1d9daa3a5e444a05722b590c8dac58a56851b7`

The ASCII 32..=126 outlines come from the Mono Medium OTF above. The 26
accented letters used by the translated interface (the Latin-1 uppercase and
lowercase forms of A, C, E, I, O, and U with acute, grave, circumflex, tilde,
diaeresis, or cedilla where applicable) were extracted from the **Monaspace
Neon 1.200 variable font** at weight **500**. Both are the same typeface
family; the variable font was used because the static Mono build does not
carry the complete accented set in the form required by the UI.

The Nerd Fonts patched binary leaves its copyright name field empty. The
upstream Monaspace copyright and license are reproduced in full in
`LICENSE-Monaspace.txt`; that upstream notice is the authoritative license for
this derivative.

## Derivation (development-time only)

The committed outline tables were produced once, outside the repository, from
the two source fonts:

1. Extract the TrueType/OpenType glyph outlines for ASCII 32..=126 and for the
   26 translated Latin letters.
2. Convert each contour to move/line/quadratic/close commands and store the
   coordinates as `i16` values in font units. The embedded outline data uses
   2000 units per em and a monospace advance of 1240 units.
3. Record, for every glyph, the range of commands and the starting coordinate
   index in `src/ui/font_outlines.rs`. Accented glyphs also declare the extra
   top padding their accents need so the runtime atlas can align baselines.
4. The generation script was intentionally not committed and is not part of
   the build. The committed tables are the complete printable ASCII set plus
   the accented letters listed in `LATIN_GLYPHS`.

At runtime `src/ui/font.rs` renders those outlines analytically into a
thread-local coverage atlas, once per requested pixel height, with a small
auto-hinting pass. The rasterizer and cache are part of MTRgraph, not font
data. The derivative is named **MTRgraph Mono** and is not presented as
Monaspace, MonaspiceNe, or Nerd Fonts.

## License

The source fonts are distributed under the SIL Open Font License, Version 1.1,
Copyright (c) 2023 GitHub, with the Reserved Font Name "Monaspace" and its
subfamily names. The full license text, including the copyright and reserved
name statement, is committed next to this notice as
`LICENSE-Monaspace.txt`.

The outline tables in `src/ui/font_outlines.rs` are a Modified Version of the
Font Software under the OFL. They are distributed under the OFL 1.1, and the
derivative is named `MTRgraph Mono` so it does not use a Reserved Font Name.
The OFL permits embedding and redistribution with software provided the
copyright notice and license accompany it; they are in this directory. The
OFL applies to the font derivative, not to the rest of MTRgraph, which is
licensed under the GNU General Public License, Version 2 (`GPL-2.0-only`; see
the root `LICENSE` file).

No other fonts are embedded.
