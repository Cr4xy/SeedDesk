#!/usr/bin/python3 -B
"""Enter the compiler cache without a shell filtering Cargo's environment, and
tell each of the checkout's own packages where it lies in the checkout."""
import os
from pathlib import Path
import sys

import atomic_file
from compiler_cache import CHECKOUT_ENVIRONMENT, Miss, option, outputs, package_of, rustc

#: Where the package being compiled lies below the checkout that builds it --
#: `crates/apps/seeddesk-control-ui`, `apps/calculator` or
#: `app-repositories/<name>/<id>` -- by whichever name the build gives the
#: checkout, the fixed-length link a checked test build compiles through
#: included. seeddesk-app-commons' location macros name a file by it
#: (`crates/apps/seeddesk-app-drawing/src/source_location.rs`). It is the same
#: in every checkout, so a crate reading it compiles to the same bytes wherever
#: it is compiled, which its absolute `CARGO_MANIFEST_DIR` would not. Only a
#: package below the checkout is told it; any other compilation is never left
#: an inherited one.
PACKAGE_DIRECTORY = "SEEDDESK_PACKAGE_DIRECTORY"
#: Where relative compiler source paths start. Cargo runs a workspace member's
#: compiler in the workspace directory, which need not be its package directory.
#: An empty value means the checkout root. Like PACKAGE_DIRECTORY, this keeps
#: source locations independent of the build machine's checkout name.
SOURCE_DIRECTORY = "SEEDDESK_SOURCE_DIRECTORY"


def local_package(environment, arguments):
    """The checkout's package, or None for a package from anywhere else.
    The compiler cache names the checkout it builds; without
    one, the checkout is the one this wrapper belongs to, which is the one
    `scripts/cargo.sh` names it from."""
    environment = dict(environment)
    environment.setdefault(CHECKOUT_ENVIRONMENT, str(Path(__file__).absolute().parent.parent))
    try:
        package = package_of(environment, arguments)
    except Miss:
        return None
    return package if package.local else None


def package_directory(environment, arguments):
    """The package's directory below the checkout, or None."""
    package = local_package(environment, arguments)
    if package is None:
        return None
    directory = package.relative(environment.get("CARGO_MANIFEST_DIR") or "")
    if not directory or any(part in ("", ".", "..") for part in directory.split("/")):
        return None
    return directory


def source_directory(environment, arguments, *, cwd=None):
    """The compiler's working directory below the checkout, or None."""
    package = local_package(environment, arguments)
    if package is None:
        return None
    directory = package.relative(os.getcwd() if cwd is None else cwd)
    if directory is None or (directory and any(part in ("", ".", "..") for part in directory.split("/"))):
        return None
    return directory


def names_location_directory(line):
    """Whether `line` of rustc's dep-info records a source-location directory."""
    line = line.rstrip("\n")
    return any(line == f"# env-dep:{name}" or line.startswith(f"# env-dep:{name}=")
               for name in (PACKAGE_DIRECTORY, SOURCE_DIRECTORY))


def forget_location_directories(arguments):
    """Take source-location directories out of the dep-info rustc wrote for Cargo.

    Cargo calls a unit stale when a variable its dep-info records holds
    another value in Cargo's own environment, and only this wrapper sets
    these, per compilation: every unit reading them would compile again in
    every build. Their values follow from the package and workspace positions,
    which Cargo already tells its units apart by, so Cargo loses nothing by not
    hearing of them. The compiler cache has recorded the dep-info whole by now."""
    emitted = (option(arguments, "--emit") or "").split(",")
    if not any(emission.partition("=")[0] == "dep-info" for emission in emitted):
        return
    try:
        _, _, depinfo = outputs(arguments)
        text = depinfo.read_text()
    except (Miss, OSError, UnicodeError):
        return
    lines = text.splitlines(keepends=True)
    kept = [line for line in lines if not names_location_directory(line)]
    if len(kept) != len(lines):
        atomic_file.write_text(depinfo, "".join(kept))


def main():
    # Cargo supplies names such as CARGO_BIN_EXE_seeddesk-desktop. A shell
    # may discard them because a hyphen is invalid in a shell variable name.
    arguments = sys.argv[2:]
    directory = package_directory(os.environ, arguments)
    source = source_directory(os.environ, arguments) if directory is not None else None
    for name, value in ((PACKAGE_DIRECTORY, directory), (SOURCE_DIRECTORY, source)):
        if value is None:
            os.environ.pop(name, None)
        else:
            os.environ[name] = value
    status = rustc(sys.argv[1], arguments)
    if directory is not None and status == 0:
        forget_location_directories(arguments)
    return status


if __name__ == "__main__":
    raise SystemExit(main())
