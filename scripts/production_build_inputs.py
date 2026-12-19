#!/usr/bin/env python3
"""
Additional compiler-input witnesses checking rustc-reported sources and local build-script
declarations alongside the required mapped output key.
Does not turn compiler inputs into behavioral mappings or claim hermetic macro/native builds;
unavailable evidence forfeits reuse rather than failing ordinary compilation.
"""
from __future__ import annotations

from collections.abc import Collection, Sequence
import hashlib
import json
import os
import sys
from pathlib import Path
import posixpath
import time

import atomic_file
import component_store
import build_inputs as facts
import rust_toolchain


SCHEMA = 1
RECEIPT_DIRECTORY = "runtime-component-inputs"
COMPONENTS = frozenset(("root", "desktop", "renderer", "mutator", "merge-manager"))


def cache_key(mapped_key: str) -> str:
    """Separate verified entries from entries older readers consume."""
    return facts.digest({"production-input-witness": SCHEMA, "mapped_key": mapped_key})


def receipt_path(target: Path, component: str) -> Path:
    if component not in COMPONENTS:
        raise facts.Ineligible("unknown Rust runtime component")
    return target / RECEIPT_DIRECTORY / (component + ".json")


def encode(document: dict) -> bytes:
    """Compatibility hydration; receipts themselves are written as a stream."""
    raw = bytearray()
    try:
        for block in component_store.json_chunks(document, canonical=True):
            component_store.admit_memory(len(raw) + len(block))
            raw.extend(block)
    except component_store.StoreError as error:
        raise facts.Ineligible(str(error)) from error
    return bytes(raw)


def write_receipt(target: Path, component: str, identity: str, inputs: dict, outputs: dict) -> None:
    destination = receipt_path(target, component)
    destination.parent.mkdir(parents=True, exist_ok=True)
    document = {"schema": SCHEMA, "identity": identity, "inputs": inputs, "outputs": outputs}
    try:
        with atomic_file.replacing(destination, "wb") as stream:
            for block in component_store.json_chunks(document, canonical=True):
                stream.write(block)
            stream.flush()
            os.fsync(stream.fileno())
    except component_store.StoreError as error:
        raise facts.Ineligible(str(error)) from error


def read_receipt(target: Path, component: str, identity: str, outputs: dict) -> dict:
    destination = receipt_path(target, component)
    directory = component_store._open_directory(destination.parent)
    try:
        try:
            raw = component_store._read_at(directory, destination.name, expansion=32)
        except component_store.Miss as error:
            raise facts.Ineligible(str(error)) from error
    finally:
        os.close(directory)
    document = json.loads(raw)
    if (not isinstance(document, dict) or document.get("schema") != SCHEMA
            or document.get("identity") != identity or document.get("outputs") != outputs):
        raise facts.Ineligible("production input receipt belongs to another build")
    return document["inputs"]


class Observation:
    """Complete Cargo observations; resource failure explicitly retires reuse."""

    def __init__(self):
        self.records = []
        self.unavailable = None
        self.began = time.time_ns()
        self.bytes = 0
        self.finished = False

    def line(self, line: bytes) -> bytes:
        try:
            component_store.admit_memory(len(line), expansion=32)
        except component_store.StoreError as error:
            self.unavailable = f"compiler input evidence needs available memory: {error}"
            return line
        try:
            record = json.loads(line)
        except (ValueError, UnicodeError):
            return line
        if not isinstance(record, dict) or "reason" not in record:
            return line
        reason = record["reason"]
        if reason == "build-finished":
            self.finished = record.get("success") is True
        if reason in ("compiler-artifact", "build-script-executed"):
            self.bytes += len(line)
            try:
                component_store.admit_memory(self.bytes, expansion=32)
            except component_store.StoreError as error:
                self.unavailable = f"compiler input evidence needs available memory: {error}"
            if self.unavailable is None:
                self.records.append(record)
        if reason == "compiler-message":
            message = record.get("message")
            rendered = message.get("rendered") if isinstance(message, dict) else None
            return rendered.encode() if isinstance(rendered, str) else b""
        return b""


def _encoding_budget(value):
    """Conservative JSON allocation bound before a scalar/key is encoded."""
    if isinstance(value, dict):
        return sys.getsizeof(value) + sum(_encoding_budget(key) + _encoding_budget(child)
                                         for key, child in value.items())
    if isinstance(value, (list, tuple)):
        return sys.getsizeof(value) + sum(_encoding_budget(child) for child in value)
    # JSON escaping emits at most six characters per input character; object
    # storage also bounds scalar numbers/bools/null without formatting copies.
    return sys.getsizeof(value) * 6


def collect(
    root: Path,
    target: Path,
    observation: Observation,
    expected_executables=(),
    *,
    manifest_files: Sequence[str] = ("Cargo.toml", "Cargo.lock"),
    allow_varying_environment: Collection[str] = (),
) -> dict:
    if observation.unavailable:
        raise facts.Ineligible(observation.unavailable)
    if not observation.records:
        raise facts.Ineligible("Cargo reported no compiler inputs")
    if not observation.finished:
        raise facts.Ineligible("Cargo reported no successful completion")
    root = root.resolve()
    target = target.resolve()
    items = set()
    packages = {}
    units = []
    owned_bytes = 0
    sort_key_bytes = 0
    pointer_bytes = sys.getsizeof([None]) - sys.getsizeof([])
    toolchain = rust_toolchain.selected_rustup_home().resolve()

    def admit(extra=0):
        # Include possible container growth before insertion and later sorted
        # key materialization. Already retained compiler observations are not
        # copied, and physical headroom is remeasured at each growing fact.
        size = (owned_bytes + sort_key_bytes + extra + sys.getsizeof(items) * 4
                + sys.getsizeof(packages) * 4 + sys.getsizeof(units) * 2)
        try:
            component_store.admit_memory(size)
        except component_store.StoreError as error:
            raise facts.Ineligible(f"compiler witness bookkeeping needs available memory: {error}") from error

    def remember(item):
        nonlocal owned_bytes
        if item in items:
            return
        size = sys.getsizeof(item) + sum(sys.getsizeof(value) for value in item)
        admit(size)
        items.add(item)
        owned_bytes += size

    def path(value: str, *, directory=False):
        full = Path(posixpath.normpath(value if value.startswith("/") else str(root / value)))
        if full.is_relative_to(target):
            # Generated outputs are recreated by the same build script recipe
            # and declared inputs. The app catalog has an independent source
            # projection, checked below when an executable compiles it in.
            if full.name == "catalog.json" and full.parent.name == "seeddesk-app-catalog":
                import app_catalog
                expected = app_catalog._catalog_document(app_catalog.load_catalog(root), None, root=root).encode()
                if full.read_bytes() != expected:
                    raise facts.Ineligible("the compiled app catalog differs from this tree")
                remember(("catalog", "", hashlib.sha256(expected).hexdigest()))
            return
        if facts.cargo_home_source(str(full)) or full.is_relative_to(toolchain):
            return
        local = full.is_relative_to(root)
        name = full.relative_to(root).as_posix() if local else str(full)
        prefix = "" if local else "external-"
        if directory or full.is_dir():
            remember((prefix + "tree", name, facts.tree_digest(full, began=observation.began)))
        elif full.is_file():
            remember((prefix + "file", name, facts.file_digest(full, began=observation.began)))
        else:
            facts.absent_since(full, observation.began)
            remember((prefix + "absent", name, ""))

    missing = set()
    for name in expected_executables:
        admit(sys.getsizeof(name) + 4 * sys.getsizeof(missing))
        missing.add(name)
    have_artifacts = False
    for record in observation.records:
        if record["reason"] == "compiler-artifact":
            have_artifacts = True
            if record.get("executable"):
                missing.discard(Path(record["executable"]).name)
    if not have_artifacts:
        raise facts.Ineligible("Cargo reported no artifacts")
    if missing:
        raise facts.Ineligible("Cargo did not report every selected executable")
    allowed_varying = frozenset(allow_varying_environment)
    for record in observation.records:
        if record["reason"] != "compiler-artifact":
            continue
        package = record.get("package_id")
        manifest = record.get("manifest_path")
        if not isinstance(package, str) or not isinstance(manifest, str):
            raise facts.Ineligible("Cargo reported an incomplete artifact")
        if package.startswith("path+"):
            admit(sys.getsizeof(package) + sys.getsizeof(manifest))
            packages[package] = manifest
            path(manifest)
        files = record.get("filenames")
        if not isinstance(files, list) or not all(isinstance(name, str) for name in files):
            raise facts.Ineligible("Cargo reported invalid output paths")
        depinfos = facts.depinfo_paths(files)
        if not depinfos:
            raise facts.Ineligible("a reported compiler unit has no dep-info")
        for depinfo in depinfos:
            # The wrapper fixes compiler environment and the mapped key keeps
            # its recipe. Per-run dependencies cannot travel between builds.
            from compiler_cache import VARYING_ENVIRONMENT
            with depinfo.open(encoding="utf-8") as stream:
                for kind, fact in facts.depinfo_facts(stream):
                    if kind == "path":
                        path(fact)
                    elif fact[0] in VARYING_ENVIRONMENT and fact[0] not in allowed_varying:
                        raise facts.Ineligible("a compiler unit depends on a per-run environment value")
        target_record = record.get("target")
        if not isinstance(target_record, dict):
            raise facts.Ineligible("Cargo reported no target identity")
        unit = {"package": package.split("#")[-1], "features": record.get("features"),
                "profile": record.get("profile"), "target": target_record.get("name")}
        # Count the exact existing sorting representation in bounded pieces,
        # before sorted() would retain all those strings simultaneously.
        admit(_encoding_budget(unit))
        key_bytes = sum(len(piece) for piece in json.JSONEncoder(sort_keys=True).iterencode(unit))
        size = sys.getsizeof(unit) + sys.getsizeof(unit["package"])
        admit(size + key_bytes)
        units.append(unit)
        owned_bytes += size
        sort_key_bytes += key_bytes
    for record in observation.records:
        if record["reason"] != "build-script-executed" or record.get("package_id") not in packages:
            continue
        changed, environment = facts.build_script_declarations(facts.build_script_output(record["out_dir"]))
        from compiler_cache import VARYING_ENVIRONMENT
        if (set(environment) & set(VARYING_ENVIRONMENT)) - allowed_varying:
            raise facts.Ineligible("a local build script depends on a per-run environment value")
        directory = Path(packages[record["package_id"]]).parent
        if not changed:
            path(str(directory), directory=True)
        for value in changed:
            path(str(directory / value))
    for manifest_file in manifest_files:
        path(str(root / manifest_file))
    admit(len(items) * (sys.getsizeof([None, None, None]) + 3 * pointer_bytes)
          + len(units) * 3 * pointer_bytes)
    document = {"schema": SCHEMA, "coverage": "depinfo-and-declared-build-inputs",
                "inputs": [list(item) for item in sorted(items)],
                "units": sorted(units, key=lambda unit: json.dumps(unit, sort_keys=True))}
    # Validate serialization without allocating another complete witness.
    for _block in component_store.json_chunks(document, canonical=True):
        pass
    return document


def compare(root: Path, document: object, *, repositories=None) -> str | None:
    """None for a matching witness; explicit absence/failure never matches.
    With `repositories` an asset repository's inputs are read in the clone it
    names (`checked_test_store.located`)."""
    if (not isinstance(document, dict) or document.get("schema") != SCHEMA
            or document.get("coverage") != "depinfo-and-declared-build-inputs"
            or not isinstance(document.get("inputs"), list) or not document["inputs"]
            or not isinstance(document.get("units"), list) or not document["units"]):
        return "the production input witness is unavailable or unsupported"
    difference = None
    for item in document["inputs"]:
        if not isinstance(item, list) or len(item) != 3 or not all(isinstance(v, str) for v in item):
            return "the production input witness is malformed"
        kind, name, expected = item
        try:
            if kind == "catalog":
                import app_catalog
                actual = hashlib.sha256(app_catalog._catalog_document(app_catalog.load_catalog(root), None, root=root).encode()).hexdigest()
            else:
                if kind.startswith("external-"):
                    if not name.startswith("/"):
                        return "an external compiler input is not absolute"
                    full = Path(name)
                    kind = kind.removeprefix("external-")
                else:
                    from checked_test_store import located
                    full = located(root, name, repositories)
                if kind not in ("file", "tree", "absent"):
                    return "the production input witness has an unknown input kind"
                if full is None and kind != "absent":
                    raise FileNotFoundError(f"this source holds no asset repository of that name: {name}")
                if kind == "file":
                    actual = facts.file_digest(full)
                elif kind == "tree":
                    actual = facts.tree_digest(full)
                else:
                    actual = "present" if full is not None and (full.exists() or full.is_symlink()) else ""
            if actual != expected and difference is None:
                difference = facts.ChangedInput(f"compiler input {name or 'app catalog'} differs")
        except FileNotFoundError as error:
            if difference is None:
                difference = facts.ChangedInput(f"compiler input {name} cannot be compared: {error}")
        except (OSError, ValueError, RuntimeError) as error:
            return f"compiler input {name} cannot be compared: {error}"
    return difference
