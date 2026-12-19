#!/usr/bin/env python3
"""Refuse every third-party license that is not permissive.

SeedDesk is MIT, and everything it takes from elsewhere has to be offered
under terms at least as permissive: no copyleft, no source-available or
proprietary terms, nothing undeclared. This is the gate's check of that rule,
over these kinds of third-party material:

* every locked crates.io package of every notice scope, by the SPDX
  expression its published manifest declares, read from its checked archive
  by `third_party_notices.py` (`crate_licenses`);
* the bundled SQLite amalgamation, separately declared and approved by exact
  owner, crate version, archive checksum and member hashes in that same evidence;
* every vendored crate below `third-party/`, by its own manifest;
* every other third-party file the notice collector reads — fonts, data,
  models, fixtures and icons — by the license its scope declares for it in
  `<scope>/third-party-licenses.json`.

An expression passes when some choice it offers uses only licenses on the
allowlist in `third_party_license_policy.json`: `OR` needs one branch, `AND`
needs every part, and `WITH` needs an allowed exception. `MIT OR LGPL-2.1`
passes because MIT may be chosen; `MIT AND MPL-2.0` does not.

A font file may also use the licenses the policy lists for fonts alone
(`allowed_font_licenses`, each with the date and reason the person approved
it). A font file is one with a font file's suffix and signature that lies in a
`fonts` directory of its scope. Anything else under such a license, and every
crate, is judged by the ordinary allowlist.

Crates take no license exceptions. A file may, but only one named by its
exact path, content hash and declared license, so a changed or moved file is
refused again. The policy names those of SeedDesk's own scopes; a repository
app names its own files' in `apps/<id>/third-party-license-exceptions.json`, by paths
inside the app, so the approvals an app needs travel with the app. Only the
person may approve an exception or widen the allowlist, explicitly and naming
the file, in either place; an agent never does so on its own, and the merge
manager's automatic repairs stop for a person whenever they touch the policy
or an app's exceptions, whichever model made them. See AGENTS.md and
THIRD_PARTY.md.

`check --app-directory DIRECTORY` checks one app wherever its directory lies,
as the notice check does: an app of SeedDesk's own as its scope, and an app of
an asset repository by its directory alone. SeedDesk's policy names no file of a
repository, so only the app's own exceptions can except one; a repository whose
`seeddesk-app-repository.toml` says `permissive_licenses = false` is not
checked at all (`scripts/app_checks.py`).
"""

from __future__ import annotations

# fixture-dependency: scripts/third_party_license_policy.json

import argparse
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import re
import subprocess
import sys
import tomllib

# App Makefiles use an isolated interpreter, just like the notice collector.
SCRIPTS = Path(__file__).resolve().parent
if str(SCRIPTS) not in sys.path:
    sys.path.insert(0, str(SCRIPTS))
from app_location import APPS_DIRECTORY  # noqa: E402
import third_party_notices as notices  # noqa: E402

POLICY = PurePosixPath("scripts/third_party_license_policy.json")
DECLARATIONS = "third-party-licenses.json"
APP_EXCEPTIONS = "third-party-license-exceptions.json"
EXCEPTION_FIELDS = frozenset({"path", "sha256", "license", "approved", "reason"})
FONT_LICENSE_FIELDS = frozenset({"license", "approved", "reason"})
BUNDLE_FIELDS = frozenset({"scope", "crate", "license", "approved", "reason"})
# The bundled SQLite build and its ordinary binding/build helpers. Everything else needs review: SQLCipher, the optional WASI VFS,
# linked/loadable and Gecko modes must never inherit the trio's approval.
SQLITE_BUILD_FEATURES = frozenset({"bundled", "bundled_bindings", "cc", "default", "pkg-config", "vcpkg"})
# A crate version's marker for the oldest SQLite it supports. It selects no sources, and
# whatever one switches on is resolved as a feature of its own and checked against the list.
SQLITE_VERSION_MARKER = re.compile(r"min_sqlite_version_\d+_\d+_\d+")
SCHEMA = 1
# What makes a file a font for `allowed_font_licenses`: its suffix, the
# signature its format starts with, and a `fonts` directory around it, so a
# data file can pass for a font by none of them alone.
FONT_SUFFIXES = frozenset({".ttf", ".otf", ".ttc", ".otc", ".woff", ".woff2"})
FONT_SIGNATURES = frozenset({b"\x00\x01\x00\x00", b"OTTO", b"true", b"ttcf", b"wOFF", b"wOF2"})
FONT_DIRECTORY = "fonts"
# A license or notice text kept beside the material it covers, rather than
# material of its own. Only text without NUL bytes counts, so a font or model
# can never pass for one by its name.
NOTICE_NAME = re.compile(r"licen[cs]e|copying|copyright|notice|authors|readme|^ofl\.txt$", re.I)
# A repository app's notice scope, the only kind that keeps its own exceptions.
APP_SCOPE = re.compile(re.escape(APPS_DIRECTORY) + r"/[a-z0-9]+(?:-[a-z0-9]+)*")
TOKEN = re.compile(r"\s*(\(|\)|[A-Za-z0-9.+\-]+)")
OPERATORS = ("AND", "OR", "WITH")


class LicensePolicyError(ValueError):
    """Third-party material is offered under terms SeedDesk does not accept."""




def parse(expression: str) -> tuple:
    """
    Parse an SPDX license expression into a tuple tree.
    '/' is Cargo's legacy OR; WITH binds tighter than AND, which binds tighter than OR.
    """

    text = expression.replace("/", " OR ")
    tokens: list[str] = []
    position = 0
    while position < len(text):
        if text[position:].strip() == "":
            break
        match = TOKEN.match(text, position)
        if match is None:
            raise LicensePolicyError(f"{expression!r} is not an SPDX license expression")
        tokens.append(match.group(1))
        position = match.end()
    index = 0

    def peek() -> str | None:
        return tokens[index] if index < len(tokens) else None

    def take() -> str:
        nonlocal index
        if index >= len(tokens):
            raise LicensePolicyError(f"{expression!r} ends in the middle of an expression")
        index += 1
        return tokens[index - 1]

    def either() -> tuple:
        branches = [every()]
        while peek() == "OR":
            take()
            branches.append(every())
        return branches[0] if len(branches) == 1 else ("OR", *branches)

    def every() -> tuple:
        parts = [single()]
        while peek() == "AND":
            take()
            parts.append(single())
        return parts[0] if len(parts) == 1 else ("AND", *parts)

    def single() -> tuple:
        token = take()
        if token == "(":
            inner = either()
            if take() != ")":
                raise LicensePolicyError(f"{expression!r} has an unbalanced parenthesis")
            return inner
        if token in OPERATORS or token == ")":
            raise LicensePolicyError(f"{expression!r} has {token!r} where a license belongs")
        if peek() == "WITH":
            take()
            exception = take()
            if exception in OPERATORS or exception in "()":
                raise LicensePolicyError(f"{expression!r} names no exception after WITH")
            return ("WITH", token, exception)
        return ("LICENSE", token)

    tree = either()
    if index != len(tokens):
        raise LicensePolicyError(f"{expression!r} has {tokens[index]!r} after a complete expression")
    return tree


def permitted(tree: tuple, licenses: frozenset[str], exceptions: frozenset[str]) -> bool:
    kind = tree[0]
    if kind == "LICENSE":
        return tree[1] in licenses
    if kind == "WITH":
        return tree[1] in licenses and tree[2] in exceptions
    if kind == "AND":
        return all(permitted(part, licenses, exceptions) for part in tree[1:])
    return any(permitted(part, licenses, exceptions) for part in tree[1:])




def _unique_object(pairs: list[tuple[str, object]]) -> dict:
    result: dict = {}
    for key, value in pairs:
        if key in result:
            raise LicensePolicyError(f"duplicate key {key!r}")
        result[key] = value
    return result


def _json(path: Path) -> dict:
    try:
        document = json.loads(path.read_text(encoding="utf-8"), object_pairs_hook=_unique_object)
    except (OSError, UnicodeError, json.JSONDecodeError, LicensePolicyError) as error:
        raise LicensePolicyError(f"cannot read {path}: {error}") from error
    if not isinstance(document, dict) or document.get("schema") != SCHEMA:
        raise LicensePolicyError(f"{path} must be a schema {SCHEMA} object")
    return document


def _relative(path: object, label: str) -> PurePosixPath:
    if not isinstance(path, str) or not path:
        raise LicensePolicyError(f"{label} must be a non-empty path")
    relative = PurePosixPath(path)
    if relative.is_absolute() or relative.as_posix() != path or any(
            part in ("", ".", "..") for part in relative.parts):
        raise LicensePolicyError(f"{label} {path!r} must be a plain relative path")
    return relative


class Policy:
    def __init__(self, root: Path):
        self.root = root
        path = root / POLICY
        document = _json(path)
        expected = {"schema", "allowed_licenses", "allowed_font_licenses",
                    "allowed_license_exceptions", "file_exceptions"}
        if set(document) not in (expected, expected | {"bundled_material"}):
            raise LicensePolicyError(f"{path} must hold exactly {sorted(expected)}, optionally bundled_material")
        lists = (document["allowed_licenses"], document["allowed_license_exceptions"])
        for values in lists:
            if (not isinstance(values, list) or not all(isinstance(v, str) and v for v in values)
                    or len(set(values)) != len(values)):
                raise LicensePolicyError(f"{path} allowlists must list distinct identifiers")
        self.licenses = frozenset(document["allowed_licenses"])
        self.exceptions = frozenset(document["allowed_license_exceptions"])
        self.font_licenses = _font_licenses(document["allowed_font_licenses"], path)
        self.bundles = _bundled_declarations(document.get("bundled_material", []), path)
        self.files: dict[str, dict] = {}
        if not isinstance(document["file_exceptions"], list):
            raise LicensePolicyError(f"{path} file_exceptions must be a list")
        self.sources: dict[str, PurePosixPath] = {}
        for entry in document["file_exceptions"]:
            name = _exception_path(entry, path)
            self._add(name, entry, POLICY)

    def _add(self, name: str, entry: dict, source: PurePosixPath) -> None:
        if name in self.files:
            raise LicensePolicyError(
                f"{name} is excepted twice, in {self.sources[name]} and in {source}; keep one")
        self.files[name] = entry
        self.sources[name] = source

    def add_app_exceptions(self, root: Path, scope: str) -> None:
        """Take one repository app's own file exceptions, which may name only
        files inside the app."""

        relative = PurePosixPath(scope) / APP_EXCEPTIONS
        path = root / relative
        if not path.exists():
            return
        document = _json(path)
        if set(document) != {"schema", "file_exceptions"} or not isinstance(document["file_exceptions"], list):
            raise LicensePolicyError(f"{path} must hold exactly schema and file_exceptions")
        for entry in document["file_exceptions"]:
            name = (PurePosixPath(scope) / _exception_path(entry, path)).as_posix()
            self._add(name, entry, relative)

    def allows(self, expression: str, *, font: bool = False) -> bool:
        licenses = self.licenses | self.font_licenses if font else self.licenses
        return permitted(parse(expression), licenses, self.exceptions)


def _bundled_declarations(entries: object, path: Path) -> dict[tuple[str, str], dict]:
    """
    Approved bundled sources (never a general license exception): only SQLite's amalgamation trio in
    root scope
    while under third_party_notices.sqlite_license; optional native sources and other owners need
    separate policy enforcement.
    """
    if not isinstance(entries, list):
        raise LicensePolicyError(f"{path} bundled_material must be a list")
    found = {}
    for entry in entries:
        if not isinstance(entry, dict) or set(entry) != BUNDLE_FIELDS:
            raise LicensePolicyError(f"every bundled declaration in {path} holds exactly {sorted(BUNDLE_FIELDS)}")
        if entry["scope"] != "." or entry["crate"] != notices.SQLITE_CRATE:
            raise LicensePolicyError("bundled declarations cover only libsqlite3-sys in SeedDesk's root scope")
        if entry["license"] != notices.SQLITE_LICENSE:
            raise LicensePolicyError(f"bundled SQLite must retain {notices.SQLITE_LICENSE}")
        if not re.fullmatch(r"\d{4}-\d{2}-\d{2}", str(entry["approved"])):
            raise LicensePolicyError("bundled SQLite needs its approval date")
        if not isinstance(entry["reason"], str) or not entry["reason"].strip():
            raise LicensePolicyError("bundled SQLite needs its approval reason")
        key = (entry["scope"], entry["crate"])
        if key in found:
            raise LicensePolicyError("bundled SQLite is declared twice for the same scope")
        found[key] = entry
    return found


def _font_licenses(entries: object, path: Path) -> frozenset[str]:

    if not isinstance(entries, list):
        raise LicensePolicyError(f"{path} allowed_font_licenses must be a list")
    found: list[str] = []
    for entry in entries:
        if not isinstance(entry, dict) or set(entry) != FONT_LICENSE_FIELDS:
            raise LicensePolicyError(
                f"every allowed font license in {path} holds exactly {sorted(FONT_LICENSE_FIELDS)}")
        license = entry["license"]
        if not isinstance(license, str) or parse(license) != ("LICENSE", license):
            raise LicensePolicyError(
                f"an allowed font license in {path} must be one license identifier, not {license!r}")
        if not re.fullmatch(r"\d{4}-\d{2}-\d{2}", str(entry["approved"])):
            raise LicensePolicyError(f"the allowed font license {license} needs its approval date")
        if not isinstance(entry["reason"], str) or not entry["reason"].strip():
            raise LicensePolicyError(f"the allowed font license {license} needs its reason")
        found.append(license)
    if len(set(found)) != len(found):
        raise LicensePolicyError(f"{path} allowed_font_licenses must list distinct licenses")
    return frozenset(found)


def is_font_file(path: Path, name: str) -> bool:

    relative = PurePosixPath(name)
    if relative.suffix.lower() not in FONT_SUFFIXES or FONT_DIRECTORY not in relative.parts[:-1]:
        return False
    try:
        with path.open("rb") as font:
            signature = font.read(4)
    except OSError:
        return False
    return signature in FONT_SIGNATURES


def _exception_path(entry: object, path: Path) -> str:
    """The checked path one file exception names, relative to where it is kept."""

    if not isinstance(entry, dict) or set(entry) != EXCEPTION_FIELDS:
        raise LicensePolicyError(f"every file exception in {path} holds exactly {sorted(EXCEPTION_FIELDS)}")
    name = _relative(entry["path"], "a file exception's path").as_posix()
    if not re.fullmatch(r"[0-9a-f]{64}", str(entry["sha256"])):
        raise LicensePolicyError(f"the file exception for {name} needs its SHA-256")
    if not re.fullmatch(r"\d{4}-\d{2}-\d{2}", str(entry["approved"])):
        raise LicensePolicyError(f"the file exception for {name} needs its approval date")
    if not isinstance(entry["reason"], str) or not entry["reason"].strip():
        raise LicensePolicyError(f"the file exception for {name} needs its reason")
    parse(str(entry["license"]))
    return name




def vendored_crates(root: Path) -> list[Path]:
    return sorted(manifest.parent for manifest in (root / "third-party").glob("*/Cargo.toml"))


def is_notice_text(path: Path) -> bool:
    name = path.name
    if not (NOTICE_NAME.search(name) or notices.SPDX_LICENSE_TEXT.fullmatch(name)):
        return False
    try:
        content = path.read_bytes()
        content.decode("utf-8")
    except (OSError, UnicodeError):
        return False
    # A NUL byte is valid UTF-8 but never part of a license text, while every
    # font and model holds them.
    return b"\x00" not in content


def material(root: Path, scope: str) -> list[Path]:
    vendored = vendored_crates(root)
    found = []
    for path in notices.local_inputs(root, scope):
        relative = path.relative_to(root)
        if path.name == "Cargo.lock" or relative.parts[0] == "scripts":
            continue
        if "license-evidence" in relative.parts:
            continue  # Retained upstream notice texts and their retrieval record.
        if any(path.is_relative_to(crate) for crate in vendored):
            continue  # Judged by its own manifest.
        if is_notice_text(path):
            continue
        found.append(path)
    return found




def _crate_problem(name: str, version: str, where: str, expression: str, policy: Policy) -> str | None:
    try:
        if policy.allows(expression):
            return None
    except LicensePolicyError:
        pass
    return (f"crate {name} {version} ({where}) declares {expression!r}, which offers no "
            f"choice made only of the permissive licenses in {POLICY}. Choose a different "
            f"crate; a crate takes no exceptions.")


def _bundled_problem(crate: dict, scope: str, policy: Policy) -> str | None:
    material = crate.get("bundled_material", [])
    if crate["name"] != notices.SQLITE_CRATE and not material:
        return None
    label = f"bundled material of {crate['name']} {crate['version']} ({scope})"
    declaration = policy.bundles.get((scope, crate["name"]))
    if declaration is None:
        return f"{label} has no approved declaration in {POLICY}; its crate's license does not cover it"
    paths = [member.get("path") for member in material]
    if sorted(paths) != sorted(notices.SQLITE_MEMBERS):
        return (f"{label} holds {', '.join(map(str, paths)) or 'none'} of SQLite's source files; "
                f"the approval covers exactly {', '.join(sorted(notices.SQLITE_MEMBERS))}")
    if not re.fullmatch(r"\d+\.\d+\.\d+", str(crate.get("bundled_version"))):
        return f"{label} names no SQLite version in sqlite3/sqlite3.h"
    problems = [f"{member['path']}: " + "; ".join(member.get("statements") or ["no license read"])
                for member in material if member.get("license") != declaration["license"]]
    if problems:
        return (f"{label} is no longer under SQLite's public-domain dedication alone, which is all "
                f"its approval covers. Only the person can approve the new terms. What it states:\n  "
                + "\n  ".join(problems))
    return None


def _sqlite_features(root: Path, directory: Path, crate: dict) -> frozenset[str]:
    """
    Resolve the owner's full feature union with all workspace features and targets enabled so
    optional source
    selectors cannot hide; compiles nothing, retains prechecks, and must never be cached by archive
    checksum.
    """
    from app_test_plan import MAX_METADATA_BYTES, PlanError, _metadata_document
    from dependency_security_attempt import (
        ATTEMPT_REQUIRED_ENVIRONMENT, AttemptError, inherited_attempt_descriptors,
    )

    try:
        required = os.environ.get(ATTEMPT_REQUIRED_ENVIRONMENT)
        if required not in (None, "1"):
            raise LicensePolicyError("the dependency-security attempt requirement is malformed")
        descriptors = inherited_attempt_descriptors(required=required == "1")
        result = subprocess.run(
            [str(root / "scripts/cargo.sh"), "--manifest-path", str(directory / "Cargo.toml"),
             "metadata", "--locked", "--all-features", "--format-version", "1"],
            cwd=directory, stdout=subprocess.PIPE, text=True, encoding="utf-8", errors="strict",
            check=False, pass_fds=descriptors,
        )
        if result.returncode:
            raise LicensePolicyError(f"SQLite feature resolution failed with status {result.returncode}")
        if len(result.stdout.encode("utf-8")) > MAX_METADATA_BYTES:
            raise LicensePolicyError("SQLite feature resolution exceeds the metadata size limit")
        graph = _metadata_document(result.stdout)
        packages = [package for package in graph["packages"]
                    if package.get("name") == crate["name"] and package.get("version") == crate["version"]
                    and package.get("source") == notices.REGISTRY]
        if len(packages) != 1:
            raise LicensePolicyError("SQLite feature resolution does not identify the exact locked registry crate")
        nodes = [node for node in graph["resolve"]["nodes"] if node.get("id") == packages[0]["id"]]
        if len(nodes) != 1 or not isinstance(nodes[0].get("features"), list) or any(
                not isinstance(feature, str) or not feature for feature in nodes[0]["features"]):
            raise LicensePolicyError("SQLite feature resolution has no unambiguous selected features")
        return frozenset(nodes[0]["features"])
    except (OSError, UnicodeError, KeyError, TypeError, AttributeError, PlanError, AttemptError) as error:
        raise LicensePolicyError(f"SQLite source selection cannot be resolved: {error}") from error


def _sqlite_build_problem(root: Path, directory: Path, crate: dict) -> str | None:
    try:
        features = _sqlite_features(root, directory, crate)
    except LicensePolicyError as error:
        return str(error)
    unsupported = {feature for feature in features - SQLITE_BUILD_FEATURES if SQLITE_VERSION_MARKER.fullmatch(feature) is None}
    if unsupported or "bundled" not in features:
        return (f"bundled material of {crate['name']} {crate['version']} selects unsupported native sources "
                f"or build modes (features: {', '.join(sorted(features)) or 'none'}); only the approved "
                "bundled SQLite build is covered, never SQLCipher, WASI VFS or linked replacements")
    return None


def _under(path: str, scope: str) -> bool:
    return path == scope or path.startswith(scope + "/")


def check(root: Path, scope: str | None = None) -> None:
    """
    Check SeedDesk's own scopes (root, shared app crates, vendored crates, non-app POLICY
    exceptions) or one app scope.
    App material is checked only by its own check-app-<id> job (scripts/app_checks.py), never a root
    job.
    """

    root = root.resolve()
    policy = Policy(root)
    problems: list[str] = []
    used_exceptions: set[str] = set()
    selected = scope

    every_scope = notices.scopes(root, repositories=False)
    app_scopes = [owner for owner in every_scope if APP_SCOPE.fullmatch(owner)]
    if scope is None:
        scopes = [owner for owner in every_scope if owner not in app_scopes]
        for owner in scopes:
            if (notices.scope_directory(root, owner) / APP_EXCEPTIONS).exists():
                raise LicensePolicyError(
                    f"{owner}/{APP_EXCEPTIONS} keeps file exceptions outside a repository app; "
                    f"{POLICY} holds those of SeedDesk's own scopes")
    elif scope in app_scopes:
        scopes = [scope]
        policy.add_app_exceptions(root, scope)
    else:
        raise LicensePolicyError(f"{scope} is not a repository app's notice scope")

    def concerned(name: str) -> bool:
        if selected is not None:
            return _under(name, selected)
        return not any(_under(name, owner) for owner in app_scopes)

    cache = notices.NoticeCache(root)
    for scope in scopes:
        directory = notices.scope_directory(root, scope)
        crates = _crate_licenses(lambda: notices.crate_licenses(
            root, notices.owner_of(root, scope), notices.lockfiles(root, scope), cache))
        _check_scope(policy, scope, directory, crates, material(root, scope),
                     f"{POLICY} or {scope}/{APP_EXCEPTIONS}" if APP_SCOPE.fullmatch(scope) else str(POLICY),
                     lambda path: path.relative_to(root).as_posix(), problems, used_exceptions)

    for crate in vendored_crates(root) if selected is None else ():
        manifest = crate / "Cargo.toml"
        package = tomllib.loads(manifest.read_text(encoding="utf-8")).get("package", {})
        expression = package.get("license")
        if not isinstance(expression, str) or "license-file" in package:
            problems.append(f"vendored crate {manifest.relative_to(root)} must declare an SPDX "
                            f"license and no license-file")
            continue
        problem = _crate_problem(str(package.get("name")), str(package.get("version")),
                                 crate.relative_to(root).as_posix(), expression, policy)
        if problem:
            problems.append(problem)

    for name in sorted(name for name in set(policy.files) - used_exceptions if concerned(name)):
        problems.append(f"{policy.sources[name]} excepts {name}, which is not declared third-party "
                        f"material; remove the stale exception")
    if problems:
        raise LicensePolicyError("\n".join(problems))


def _crate_licenses(read) -> list[dict]:
    try:
        return read()
    except (OSError, ValueError, KeyError, TypeError) as error:
        raise LicensePolicyError(f"the licenses its locked crates declare cannot be read: {error}") from error


def _check_scope(policy: Policy, scope: str, directory: Path, crates: list[dict],
                 shipped_paths: list[Path], where: str,
                 name_of, problems: list[str], used_exceptions: set[str]) -> None:
    """
    Check one scope's locked crates (archive-declared via third_party_notices.crate_licenses) and
    material.
    name_of formats file paths for messages and policy exceptions; where names valid exception
    locations.
    """

    for crate in crates:
        problem = _crate_problem(crate["name"], crate["version"], scope, str(crate["license"]), policy)
        if problem:
            problems.append(problem)
        problem = _bundled_problem(crate, scope, policy)
        if problem:
            problems.append(problem)
        elif crate["name"] == notices.SQLITE_CRATE:
            problem = _sqlite_build_problem(policy.root, directory, crate)
            if problem:
                problems.append(problem)

    declarations_path = directory / DECLARATIONS
    declarations_name = name_of(declarations_path)
    declared: dict[str, object] = {}
    if declarations_path.exists():
        document = _json(declarations_path)
        if set(document) != {"schema", "files"} or not isinstance(document["files"], dict):
            raise LicensePolicyError(f"{declarations_path} must hold exactly schema and files")
        declared = document["files"]
    shipped = {path.relative_to(directory).as_posix(): path for path in shipped_paths}
    for name in sorted(set(declared) - set(shipped)):
        _relative(name, f"a declaration in {declarations_path}")
        problems.append(f"{declarations_name} declares {name}, which is not "
                        f"third-party material of {scope}; remove the declaration")
    for name, path in sorted(shipped.items()):
        relative = name_of(path)
        expression = declared.get(name)
        if not isinstance(expression, str) or not expression.strip():
            problems.append(f"{relative} is third-party material with no declared license: "
                            f"add it to {declarations_name} with the SPDX "
                            f"expression its upstream grants")
            continue
        try:
            allowed = policy.allows(expression, font=is_font_file(path, name))
        except LicensePolicyError as error:
            problems.append(f"{relative}: {error}")
            continue
        exception = policy.files.get(relative)
        source = policy.sources.get(relative)
        if allowed:
            if exception is not None:
                used_exceptions.add(relative)
                problems.append(f"{source} excepts {relative}, whose declared license "
                                f"{expression!r} needs no exception; remove the exception")
            continue
        if exception is None:
            hint = ""
            if policy.allows(expression, font=True):
                hint = (f" Fonts may use {expression!r} only as a font file in a "
                        f"{FONT_DIRECTORY} directory.")
            problems.append(f"{relative} is declared {expression!r}, which is not permissive, "
                            f"and no exception in {where} names it.{hint} Use permissively "
                            f"licensed material instead. Only a person, never an agent, may "
                            f"approve an exception, explicitly and naming this file.")
            continue
        used_exceptions.add(relative)
        content = notices.digest(path.read_bytes())
        if exception["sha256"] != content:
            problems.append(f"{relative} no longer has the content its exception in {source} "
                            f"approved (SHA-256 {content}); the exception covers only the "
                            f"exact approved file")
        if exception["license"] != expression:
            problems.append(f"{relative} is declared {expression!r}, but its exception in "
                            f"{source} approved {exception['license']!r}")


def check_app_directory(root: Path, directory: Path) -> None:
    """
    Check one app directory: apps/ apps use their checkout scope, while external repository apps
    may only except files via their own APP_EXCEPTIONS (app-relative paths) since POLICY names no
    repo files.
    """

    root = root.resolve()
    directory = directory.resolve()
    if directory.parent == root / APPS_DIRECTORY:
        check(root, directory.relative_to(root).as_posix())
        return
    owner = notices.app_owner(directory)
    policy = Policy(root)
    relative_exceptions = PurePosixPath(APP_EXCEPTIONS)
    path = directory / APP_EXCEPTIONS
    if path.exists():
        document = _json(path)
        if set(document) != {"schema", "file_exceptions"} or not isinstance(document["file_exceptions"], list):
            raise LicensePolicyError(f"{path} must hold exactly schema and file_exceptions")
        for entry in document["file_exceptions"]:
            name = (PurePosixPath(owner.name) / _exception_path(entry, path)).as_posix()
            policy._add(name, entry, PurePosixPath(owner.name) / relative_exceptions)
    locks = notices._owned_lockfiles(owner)
    shipped = []
    for item in notices._owned_inputs(owner, locks):
        relative = item.relative_to(directory)
        if item.name == "Cargo.lock" or "license-evidence" in relative.parts or is_notice_text(item):
            continue
        shipped.append(item)
    problems: list[str] = []
    used_exceptions: set[str] = set()
    crates = _crate_licenses(lambda: notices.crate_licenses(root, owner, locks))
    _check_scope(policy, owner.name, directory, crates, shipped, f"{owner.name}/{APP_EXCEPTIONS}",
                 lambda item: (PurePosixPath(owner.name) / item.relative_to(directory).as_posix()).as_posix(),
                 problems, used_exceptions)
    for name in sorted(name for name in set(policy.files) - used_exceptions if _under(name, owner.name)):
        problems.append(f"{policy.sources[name]} excepts {name}, which is not declared third-party "
                        f"material; remove the stale exception")
    if problems:
        raise LicensePolicyError("\n".join(problems))


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("command", choices=("check",))
    parser.add_argument("--root", type=Path, default=notices.ROOT)
    parser.add_argument("--scope", help="one repository app's directory, apps/<id>; default: SeedDesk's own")
    parser.add_argument("--app-directory", type=Path,
                        help="one app's directory, wherever it lies; an asset repository's apps are checked so")
    arguments = parser.parse_args()
    if arguments.app_directory is not None and arguments.scope is not None:
        parser.error("--app-directory and --scope name the same thing twice; give one")
    try:
        if arguments.app_directory is not None:
            check_app_directory(arguments.root, arguments.app_directory)
        else:
            check(arguments.root, arguments.scope)
    except LicensePolicyError as error:
        print(f"Third-party license policy:\n{error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
