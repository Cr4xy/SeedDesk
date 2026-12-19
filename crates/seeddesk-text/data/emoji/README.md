# Emoji names and keywords, Emoji 18.0 and CLDR 49

The Start menu's Emoji heading lists every emoji a keyboard should offer, with
the names and search words people know them by in English and German. The
data is Unicode's, under Unicode License V3 (`Unicode-3.0`); the complete
permission and copyright notice is `license.txt`.

Retrieved on 2026-10-27:

| Source | Bytes | SHA256 |
| --- | ---: | --- |
| [emoji-test.txt](https://www.unicode.org/Public/18.0.0/emoji/emoji-test.txt) | 671,655 | `8f3735cda1f92a779d78af67cf86066bb1f07143dc22f2ac29394d9bc57ab21a` |
| [annotations/en](https://raw.githubusercontent.com/unicode-org/cldr-json/49.0.0/cldr-json/cldr-annotations-full/annotations/en/annotations.json) | 440,667 | `6b6b6e0e5f211bc31cf3fa39f385d80dea6cd19ee19bbc6db9071fce3ae5d360` |
| [annotations/de](https://raw.githubusercontent.com/unicode-org/cldr-json/49.0.0/cldr-json/cldr-annotations-full/annotations/de/annotations.json) | 452,118 | `4cf155867afb33b66b935edaac882e316c9c96a675e9c4a39af35c07f382d87c` |
| [annotationsDerived/en](https://raw.githubusercontent.com/unicode-org/cldr-json/49.0.0/cldr-json/cldr-annotations-derived-full/annotationsDerived/en/annotations.json) | 785,793 | `7aad034f689cb6553f8d7366bfee8c4ea2818c7776907bc5118aab575223dea3` |
| [annotationsDerived/de](https://raw.githubusercontent.com/unicode-org/cldr-json/49.0.0/cldr-json/cldr-annotations-derived-full/annotationsDerived/de/annotations.json) | 753,431 | `f16e90bd7b197dbfa40ffc42ca284e01e4e614bd4f1c7874b67e244056699fb7` |
| [license.txt](https://www.unicode.org/license.txt) | 1,995 | `e7a93b009565cfce55919a381437ac4db883e9da2126fa28b91d12732bc53d96` |

Only `emoji.tsv` (439,762 bytes, SHA256
`fbc164e71e60fc37aa75556e45192d8e2061539dff9a0e4e6228e36cb0d5b548`) is kept
and compiled in; the sources above are not. It was derived as follows.

The first line is `# ` followed by the names of `emoji-test.txt`'s groups in
order, `|`-separated, leaving out `Component` (skin tones and hair styles
alone). Every other line is one `fully-qualified` entry of `emoji-test.txt`
outside that group, in the file's order, as seven tab-separated fields:

1. the index of its group in the first line;
2. `1` when the sequence holds a skin-tone modifier (U+1F3FB–U+1F3FF), else `0`;
3. the emoji itself, as UTF-8;
4. its English name: the CLDR `tts` value, falling back to the name
   `emoji-test.txt` gives;
5. its English keywords: CLDR's `default` list without the name itself,
   `|`-separated, and empty for a skin-tone variant, whose name already
   carries its base's words and its tone;
6. and 7. the German name and keywords, chosen the same way.

CLDR is looked up by the sequence with U+FE0F removed, which is how CLDR keys
its entries, and then by the exact sequence; `annotations` entries take
precedence over `annotationsDerived` ones.
