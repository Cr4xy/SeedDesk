# American-English spelling data

This directory contains only the generated American-English size 60,
variant level 1 word list from en-wl/wordlist commit
`1e5b7d3a72f47a71da5d28686c1dd4b397178485`:
https://github.com/en-wl/wordlist/tree/1e5b7d3a72f47a71da5d28686c1dd4b397178485

Generation used the pinned upstream commands:

    python3 combine.py create-db scowl.db
    python3 scowl word-list 60 A 1

The unique words are ordered by Unicode scalar length, then exact word,
with LF separators and a final LF. There are 109,143 words and 1,024,741
UTF-8 bytes. Case and accents are retained. Frequency, case-rule, phonetic,
and NOSUGGEST metadata are absent; this flat data is not a grammar checker.

Copyright.txt is the exact upstream Copyright section before its first
`===` separator, retaining the 2000–2026 Kevin Atkinson grant and source
attribution. Upstream says this notice covers non-Australian official
spelling lists. This selection contains no Australian, D, larger-than-80,
part-of-speech/database export, LGPL phonetic file, or helper program.

The custom permissive grant is accurately identified as LicenseRef-ESDB,
not the standard MIT license. It permits use, copying, modification,
distribution and sale, while requiring copyright and supporting-documentation
notices. Copyright.txt accompanies both the data and generated app notices.

SeedDesk's maintainer approved this requested offline English spelling feature and the
exact material on 2026-10-15, on the condition that it conflicts with no
license. The selected notice and source restrictions were reviewed
before adoption. The exception covers this pinned word list only; it does not
widen SeedDesk's license allowlist or permit other upstream materials.

Exact approved files:

- en_US-size60-A1.txt: SHA-256
  d80d2c90c276fe68101909e7536d65585179bdff4559eed57717f58304fc6048
- Copyright.txt: SHA-256
  be34ec9ac84800bd84f9ddbfececcf62e227e8a99af63ddd39fee81429dbf9a3

The native review loads and indexes this data only when requested. Dictionary
RSS, latency, suggestion quality and language coverage are not certified by
the data byte count. The review's token/case rules are documented in its model.
