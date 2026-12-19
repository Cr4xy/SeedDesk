# Unicode character names, 18.0.0

Settings' deliberate character-reference tool uses the official final Unicode
18.0.0 Name property and formal aliases, under Unicode License V3
(`Unicode-3.0`). The complete permission and copyright notice is in
`license.txt` and Settings' generated third-party inventory.

Retrieved on 2026-10-15:

| Source | Bytes | SHA256 |
| --- | ---: | --- |
| [DerivedName.txt](https://www.unicode.org/Public/18.0.0/ucd/extracted/DerivedName.txt) | 1,931,286 | `ac6cf808ea4ee29323031d5ba9449de13da51398a3f5ce401546d8fceb976df7` |
| [NameAliases.txt](https://www.unicode.org/Public/18.0.0/ucd/NameAliases.txt) | 16,714 | `3d5cf5e468901b080cd99adf2230061b748083705fe633db43ac8b73ec7a13da` |
| [license.txt](https://www.unicode.org/license.txt) | 1,995 | `e7a93b009565cfce55919a381437ac4db883e9da2126fa28b91d12732bc53d96` |

The embedded compressed files are 284,890 bytes (`DerivedName.txt.gz`, SHA256
`2d97d4a3fbc1fa73a2df5dbfeba68d2df5dc8ae25bf39ae949423404d80dbad0`)
and 4,898 bytes (`NameAliases.txt.gz`, SHA256
`8575f1fecb51c38f959554aa1c17811bc9dfed883e748c023be37de3d039aee3`):
289,788 bytes total. Raw sources plus license are 1,949,995 bytes; keeping those
and the compressed files in the source tree costs 2,239,783 bytes before this
README and mappings. Decoded source lengths are 1,948,000 bytes, not an RSS or
allocator-capacity measurement.

The raw files are provenance inputs. Only their `.gz` counterparts are embedded
as runtime provider data; the app embeds the license through its notices.
The existing shared gzip decoder expands the two files on a worker only when
the tool opens, checks the exact decoded lengths and SHA256 hashes, and retains
the resulting 1,948,000 source bytes only for that open tool. No offsets, folded
name table or expanded scalar ranges are cached. Closing clears the cache;
in-flight read-only work drops its local borrow at its next cancellation check.
Worker replies contain only the requested result page, never the dataset.

To reproduce the gzip inputs with Python's standard library from this directory:

```python
import gzip
from pathlib import Path
for name in ("DerivedName.txt", "NameAliases.txt"):
    source = Path(name)
    source.with_suffix(source.suffix + ".gz").write_bytes(
        gzip.compress(source.read_bytes(), compresslevel=9, mtime=0)
    )
```

Compression bytes may differ with the development zlib version; the decoded
bytes and pinned hashes must stay exact. This is offline build-time preparation,
never runtime downloading, writing or updating. Adopt a newer Unicode release
deliberately with new source pins and regenerated notices.

The source contains 46,543 derived-name rows, covering 172,808 scalars, including
19 ranges and one singleton with hexadecimal name patterns; 11,172 Hangul names
are listed individually. There are 481 alias rows. These are source facts,
not measurements of the application. Runtime cold-load CPU, RSS, query latency
under load and glyph-cache costs remain unmeasured. A name record cannot prove
that the current font has its glyph. No translation, emoji sequence, Unicode
normalization, IME or extra font data is included.
