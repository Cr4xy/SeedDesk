# Bundled theme and international fallback faces

`LICENSE` covers the four DejaVu faces. Orbitron, Space Grotesk, Cabin and
JetBrains Mono are the additional faces a theme may select. Noto Color Emoji,
Math, CJK SC and Devanagari form the shared international fallback catalog;
they are selected by source coverage, independently of the theme's interface
language.
CJK loads from SeedDesk's shared runtime font asset; standalone apps without
that asset have no CJK fallback.
Each file is unmodified upstream material with its provenance, content hash
and license notice retained below.
Builds compress the DejaVu, emoji, math and Devanagari faces losslessly;
each face is decoded once when first used, preserving its original bytes.

Shared shaping indexes OpenType face tables lazily. Every face, the bundled
ones and the international fallbacks alike, loads only the requested glyph's
outline, or an emoji's colour layers, through skrifa, and one rasterizer draws
them all; no face is expanded at startup.
Variable files use their default instance; the faces here default to Regular
weight.

## Orbitron

`Orbitron.ttf` is Orbitron 2.001, a geometric display face with wide, squared
letters, for numerals and titles read at a glance. It is
`ofl/orbitron/Orbitron[wght].ttf` from
[google/fonts](https://github.com/google/fonts), commit
`66928797f271fed5ee428544e7229685e2d90127`. Its default instance is weight 400.

SHA-256: `f42db2dd16e642258e35782916eceb1dcdbea06fb958d77ad71dc5963587e8fd`

`LICENSE-Orbitron.txt` is `ofl/orbitron/OFL.txt` from the same commit. It
reserves the font name "Orbitron".

## Space Grotesk

`SpaceGrotesk-Regular.ttf` is Space Grotesk 2.000 Regular, a technical
grotesque for interface text. It is `fonts/ttf/static/SpaceGrotesk-Regular.ttf`
from [floriankarsten/space-grotesk](https://github.com/floriankarsten/space-grotesk),
commit `03507d024a01282884232081fc6011c09ff4e849`. It comes from upstream's
static instances because the variable file's default instance is Light.

SHA-256: `5ede28c4425f3fe4830c8f4754b39e9a87a93d0c3baa5e0a9924532aaa8a98bd`

`LICENSE-SpaceGrotesk.txt` is `OFL.txt` from the same commit.

## Cabin

`Cabin.ttf` is Cabin 3.001, a humanist sans in the line of Johnston and Gill,
for interface text. It is `ofl/cabin/Cabin[wdth,wght].ttf` from google/fonts,
commit `66928797f271fed5ee428544e7229685e2d90127`. Its default instance is
weight 400 at full width.

SHA-256: `a16576e6cec01cf994c46838ed1c17ffdb62cf6da8430edfbcb011f57dd62457`

`LICENSE-Cabin.txt` is `ofl/cabin/OFL.txt` from the same commit.

## JetBrains Mono

`JetBrainsMono.ttf` is JetBrains Mono 2.211, a monospace drawn for reading
code. It is `ofl/jetbrainsmono/JetBrainsMono[wght].ttf` from google/fonts,
commit `66928797f271fed5ee428544e7229685e2d90127`. Its default instance is
weight 400.

SHA-256: `48715a42ec242c21e9f02692891e147d022299a52e48d5e413e1a942193ffeda`

`LICENSE-JetBrainsMono.txt` is `ofl/jetbrainsmono/OFL.txt` from the same
commit.

## Shared international fallback catalog

Noto Color Emoji, Noto Sans Math and Noto Sans CJK SC retain their unmodified bytes,
hashes and notices. Their provenance is recorded below. The shared catalog parses only face tables; outline work
is done by glyph index on demand, without expanding every glyph at startup.

# Noto Color Emoji

`NotoColorEmoji-COLRv1.ttf` is the unmodified Noto Color Emoji 2.057 face
(Unicode Emoji 18) in its scalable COLRv1 form, from
[googlefonts/noto-emoji](https://github.com/googlefonts/noto-emoji), commit
`1ffdd21391dd1f25c081fa93a9dea0c7c029442b`, path `2D/fonts/Noto-COLRv1.ttf`.
Its glyphs are colour layers (COLR/CPAL) over outlines, painted by
`text_layout::color` at any size rather than from fixed-size bitmaps.
Builds embed a losslessly compressed copy. The shared fallback decodes it
once per process into the original bytes; neither glyph coverage nor colour
data changes.

SHA-256: `b8e25ea68db82f9e4d0aee921f4420be2be39887bd5c893a2ad98710531f9d0c`

`LICENSE-NotoColorEmoji.txt` is `2D/fonts/LICENSE` from the same commit: the
SIL Open Font License 1.1. The font states `Copyright 2022 Google Inc.` in its
name table and declares no Reserved Font Name.

# Noto Sans CJK

`NotoSansCJKsc-Regular.otf` is the unmodified Noto Sans CJK SC Regular
2.004 face from [notofonts/noto-cjk](https://github.com/notofonts/noto-cjk),
commit `523d033d6cb47f4a80c58a35753646f5c3608a78` (tag `Sans2.004`),
path `Sans/OTF/SimplifiedChinese/NotoSansCJKsc-Regular.otf`.

SHA-256: `2c76254f6fc379fddfce0a7e84fb5385bb135d3e399294f6eeb6680d0365b74b`

`LICENSE-NotoSansCJK.txt` is upstream's own `LICENSE`: the SIL Open Font
License 1.1 text, which upstream ships without a copyright line. The font
states its own copyright, `© 2014-2021 Adobe (http://www.adobe.com/).`, in
its name table, along with the Adobe and Google Fonts designers credited there.
It declares no Reserved Font Name. This face covers Chinese ideographs and
Japanese kana and kanji and Korean Hangul with Simplified Chinese regional
glyph forms by default. Shared shaping accepts independent OpenType language
hints for regional alternates and composes grapheme sequences.

# Noto Sans Math

`NotoSansMath-Regular.ttf` is the unmodified full TrueType face from
[notofonts/math NotoSansMath-v3.000](https://github.com/notofonts/math/releases/tag/NotoSansMath-v3.000),
source commit `00e9941d95b2a355399a66f3990ffde6e4985676`, release archive
`NotoSansMath-v3.000.zip`, path `NotoSansMath/full/ttf/NotoSansMath-Regular.ttf`.

SHA-256: `7283c396e9b22699bb542d9631030dc804a7e5b954f193d8f8f5b5f1162fbc61`

Upstream's SIL OFL 1.1 notice is retained in `LICENSE-NotoSansMath.txt`.
SeedDesk's maintainer approved it on 2026-10-07 for drawing script
and fraktur math letters, at first as an exception for this exact file; since
2026-10-12 the license policy allows SIL OFL 1.1 for every font file in a
`fonts` directory, which covers it. The shared catalog caches this face once
per process and resolves mathematical letters after ordinary and emoji faces,
before CJK.

## Noto Sans Devanagari

`NotoSansDevanagari.ttf` is the unmodified variable face at its default Regular
instance, from google/fonts commit `66928797f271fed5ee428544e7229685e2d90127`,
path `ofl/notosansdevanagari/NotoSansDevanagari[wdth,wght].ttf`.

SHA-256: `14ec4af41f27482216d1c2229f417ff9b1425e1babb014e57d1d40d03229853e`

Its same-commit SIL OFL 1.1 notice is `LICENSE-NotoSansDevanagari.txt`.
