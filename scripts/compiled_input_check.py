"""Rust compiles a file in through an environment variable only where a kept build can be compared: a `make tree-check` rule.

`include_str!`, `include_bytes!` and `include!` of a path an environment
variable names (`env!("NAME")`, alone or first in `concat!`) make rustc's
dep-info list that file, and a checked test build records every file its
dep-info lists as an input that another checkout's source is compared by
before that checkout takes the build (`scripts/checked_test_reuse.py`). A file
a wrapper or a build generates for the compilation is no source another
checkout holds: recorded as a plain file, the notice inventory an app build
compiles in refused 25 app builds of a full run from a sealed capture of the
commit, which held no generated file, and a checkout still holding an older
copy could take a build its own export would not match. `make tree-check`,
which runs first in every gate, the Flake Gate and the flake hunt, runs this
check (`scripts/test_jobs.py check`); `tests/vm/test_compiled_input_check.py`
tests it and holds the repository to it.

What it refuses
===============

In SeedDesk's own Rust sources (`scanned` says which files), a compile-time
include of a path an environment variable names, for a variable `COMPARED`
does not name. `COMPARED` names each variable whose file a checked test record
compares by what the file is, with the reason.

What to do instead
==================

Compile in a file below the package (`CARGO_MANIFEST_DIR`) or a build
script's output (`OUT_DIR`), whose inputs the build script declares. A file a
wrapper generates for the compilation first gets its own comparison in
`checked_test_reuse` (kind `generated`, compared by what it is generated
from, as the app catalog and the notice inventory are), and then its variable
joins `COMPARED`.

What it cannot see
==================

It reads the include as written: a path built in a `const`, a macro that
expands to an include, or a variable read by `option_env!` passes. A build
that reads a file a build generates below the checkout's `target/` anyway is
never kept (`checked_test_reuse.Classifier`).
"""

from __future__ import annotations

import re
from typing import Iterable

from tree_check_rule import TreeCheckRule

#: Each variable a source may compile a file in through, and why a checked
#: test record compares that file by what it is.
COMPARED = {
    "CARGO_MANIFEST_DIR": "the package's own directory: source every checkout holds",
    "OUT_DIR": "a build script's output, compared by the inputs the build script declares",
    "SEEDDESK_APP_CATALOG_JSON": "the app catalog scripts/cargo.sh generates, compared by what it is generated from",
    "SEEDDESK_APP_NOTICE_INVENTORY": "the notice inventory scripts/app_api.py exports for an app, compared by what "
                                     "it is generated from",
}
RULE = ("a compile-time include of a file an environment variable names, which a checked test build would record "
        "as source another checkout must hold: compile in source or a build script's output, or give the "
        "generated file its own comparison in scripts/checked_test_reuse.py and add its variable to "
        "compiled_input_check.COMPARED")
INCLUDE = re.compile(r"\binclude(?:_str|_bytes)?!\s*\(\s*(?:concat!\s*\(\s*)?env!\s*\(\s*\"([^\"\\]+)\"")
#: Sources that are not SeedDesk's own: vendored crates and the apps of the
#: asset repositories a host names, which SeedDesk records nothing about.
FOREIGN = ("third-party/", "app-repositories/")


def scanned(paths: Iterable[str]) -> list[str]:
    """SeedDesk's own Rust sources: every `.rs` file outside `FOREIGN`."""
    return [path for path in paths if path.endswith(".rs") and not path.startswith(FOREIGN)
            and "/third-party/" not in path]


def rust_findings(path: str, source: str) -> list[tuple[str, str]]:
    """Every include through a variable `COMPARED` does not name, as (finding, rule)."""
    found = []
    for match in INCLUDE.finditer(source):
        if match.group(1) not in COMPARED:
            line = source.count("\n", 0, match.start()) + 1
            found.append((f"{path}:{line}: includes a file named by {match.group(1)}", RULE))
    return found


_DRIVER = TreeCheckRule(
    scanned, analyze=rust_findings, unreadable="its includes cannot be checked", parse_errors=(), namespace=globals(),
)
findings, tree_findings, working_tree_findings = _DRIVER.entry_points()
