#!/usr/bin/env python3
"""Read-only guest collector, copied by the host harness outside measured roots.

Run as root inside the disposable guest, never against the host. All writes
(snapshots and the hash cache) go to an explicit output outside measured roots.
"""

from __future__ import annotations

import argparse
from contextlib import closing
import datetime
import gzip
import hashlib
import io
import json
import os
from pathlib import Path
import pwd
import re
import shlex
import sqlite3
import stat
import struct
import subprocess
import sys
import tempfile

import footprint
import runtime_probe

# In the repository the helper lives under scripts; in the guest the host
# copies it beside this standalone collector, independently of the checkout.
sys.path.insert(0, os.fspath(Path(__file__).resolve().parents[2] / "scripts"))
import atomic_file  # noqa: E402

KERNEL_FILES = ("/sys/fs/cgroup/io.cost.qos", "/proc/sys/kernel/task_delayacct",
                "/proc/sys/fs/inotify/max_user_instances")
HASH_ATTEMPTS = 3
PROTECTED_SOURCE_ROOTS = ("/etc", "/usr", "/var/lib")


def fwupd_rows(path: Path) -> dict | None:
    try:
        with closing(sqlite3.connect(f"file:{path}?mode=ro", uri=True)) as database:
            return {table: database.execute(f"SELECT count(*) FROM {table}").fetchone()[0]
                    for table in footprint.FWUPD_PENDING_TABLES}
    except sqlite3.Error:
        return None


class FileChanged(RuntimeError):
    """Retry the complete entry so its metadata and digest describe one version."""


def hash_hint(info: os.stat_result) -> list[int]:
    return [info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns, info.st_ctime_ns]


def parse_units(output: str) -> dict:
    result = {}
    for line in output.splitlines():
        fields = line.split()
        if len(fields) not in (2, 3):
            raise ValueError(f"unexpected unit-file row: {line!r}")
        result[fields[0]] = {"state": fields[1], "preset": fields[2] if len(fields) == 3 else None}
    return result


def parse_packages(output: str) -> dict:
    result = {}
    for line in output.splitlines():
        name, version, state, wanted, error = line.split("\t")
        result[name] = {"version": version, "state": state, "wanted": wanted, "error": error}
    return result


def parse_pacman_packages(output: str) -> dict:
    result = {}
    for line in output.splitlines():
        fields = line.split()
        if len(fields) != 2 or not re.fullmatch(r"[A-Za-z0-9@._+:-]+", fields[0]) or fields[0] in result:
            raise ValueError(f"unexpected pacman package row: {line!r}")
        result[fields[0]] = {"version": fields[1], "state": "installed"}
    return result


def parse_pacman_file_list(output: str, packages: dict) -> dict:
    result = {}
    for line in output.splitlines():
        name, separator, path = line.partition(" ")
        if not separator or name not in packages or not path.startswith("/") or "\0" in path:
            raise ValueError(f"unexpected pacman file-list row: {line!r}")
        path = path.rstrip("/") or "/"
        owners = result.setdefault(path, [])
        if name in owners:
            raise ValueError(f"duplicate pacman file-list row: {line!r}")
        owners.append(name)
    # Metapackages (including Arch base) own zero paths and emit no rows.
    # The caller checks pacman's exit status; a row cannot prove package coverage.
    return {path: sorted(owners) for path, owners in result.items()}


def parse_rpm_packages(output: str) -> dict:
    """Index rpm NAME<TAB>EPOCH:VERSION-RELEASE.ARCH rows by name. Install-only
    names (kernels, gpg-pubkey) keep every installed instance, sorted."""
    instances: dict[str, list[str]] = {}
    for line in output.splitlines():
        fields = line.split("\t")
        if (len(fields) != 2 or not re.fullmatch(r"[A-Za-z0-9@._+-]+", fields[0])
                or not re.fullmatch(r"[0-9]+:[^\s:]+", fields[1]) or fields[1] in instances.get(fields[0], [])):
            raise ValueError(f"unexpected rpm package row: {line!r}")
        instances.setdefault(fields[0], []).append(fields[1])
    return {name: {"version": " ".join(sorted(versions)), "state": "installed"} for name, versions in instances.items()}


def parse_dnf_reasons(output: str, packages: dict) -> dict:
    result = {}
    for line in output.splitlines():
        name, separator, reason = line.partition(" ")
        if (not separator or name not in packages or not re.fullmatch(r"[A-Z][A-Za-z]*(?: [A-Za-z]+)*", reason)
                or result.get(name, reason) != reason):
            raise ValueError(f"unexpected dnf install-reason row: {line!r}")
        result[name] = reason
    return result


def parse_rpm_file_list(output: str, packages: dict) -> dict:
    result: dict[str, list[str]] = {}
    for line in output.splitlines():
        name, separator, path = line.partition("\t")
        if not separator or name not in packages or not path.startswith("/") or "\0" in path:
            raise ValueError(f"unexpected rpm file-list row: {line!r}")
        owners = result.setdefault(path.rstrip("/") or "/", [])
        if name not in owners:  # Install-only instances repeat shared paths.
            owners.append(name)
    return {path: sorted(owners) for path, owners in result.items()}


RPM_DEPENDENCY_KINDS = {"P": "provides", "R": "requires", "W": "recommends", "S": "supplements"}
# One row per capability: NAME, kind letter, capability. rpm prints a rich
# dependency's whole expression as its name and a plain one's version apart.
RPM_DEPENDENCY_QUERY = "".join(f"[%{{=NAME}}\t{kind}\t%{{{tag}}}\n]" for kind, tag in (
    ("P", "PROVIDENAME"), ("R", "REQUIRENAME"), ("W", "RECOMMENDNAME"), ("S", "SUPPLEMENTNAME")))
RPM_RICH_OPERATORS = ("and", "or", "if", "else", "unless", "with", "without")
RPM_COMPARISONS = ("<", "<=", "=", "==", ">=", ">")


def parse_rpm_dependencies(output: str, packages: dict) -> dict:
    result: dict[str, dict[str, set[str]]] = {}
    for line in output.splitlines():
        fields = line.split("\t")
        if (len(fields) != 3 or fields[0] not in packages or fields[1] not in RPM_DEPENDENCY_KINDS
                or not fields[2].strip() or "\0" in fields[2]):
            raise ValueError(f"unexpected rpm dependency row: {line!r}")
        record = result.setdefault(fields[0], {kind: set() for kind in RPM_DEPENDENCY_KINDS.values()})
        record[RPM_DEPENDENCY_KINDS[fields[1]]].add(fields[2])
    return result


def parse_rpm_dependency(text: str):
    """Parse an rpm dependency AST (plain capability or rich and/or/with/if/unless/without);
    versions are dropped because closure follows names, matching the native solver.
    """
    if not text.startswith("("):
        return ("capability", text)
    position = 0

    def fail():
        raise ValueError(f"unexpected rpm rich dependency: {text!r}")

    def skip():
        nonlocal position
        while position < len(text) and text[position].isspace():
            position += 1

    def word():
        # Capability names keep balanced parentheses, as in perl(Foo) or
        # libc.so.6()(64bit); an unmatched ")" ends the enclosing expression.
        nonlocal position
        start, depth = position, 0
        while position < len(text) and not (depth == 0 and (text[position].isspace() or text[position] == ")")):
            depth += {"(": 1, ")": -1}.get(text[position], 0)
            position += 1
        if position == start or depth:
            fail()
        return text[start:position]

    def term():
        skip()
        if text.startswith("(", position):
            return expression()
        name = word()
        if name in RPM_RICH_OPERATORS or name in RPM_COMPARISONS:
            fail()
        skip()
        if text.startswith(("<", ">", "="), position):
            if word() not in RPM_COMPARISONS:
                fail()
            skip()
            word()
        return ("capability", name)

    def expression():
        nonlocal position
        position += 1
        operands, operators = [term()], []
        while True:
            skip()
            if position >= len(text):
                fail()
            if text[position] == ")":
                position += 1
                break
            operator = word()
            if operator not in RPM_RICH_OPERATORS:
                fail()
            operators.append(operator)
            operands.append(term())
        if operators and len(set(operators)) == 1 and operators[0] in ("and", "or", "with"):
            return (operators[0], operands)
        if operators in (["if"], ["unless"]):
            return (operators[0], operands[0], operands[1], None)
        if operators in (["if", "else"], ["unless", "else"]):
            return (operators[0], operands[0], operands[1], operands[2])
        if operators == ["without"]:
            return ("without", operands)
        fail()

    parsed = term()
    skip()
    if position != len(text):
        fail()
    return parsed


def rpm_dependency_packages(dependency, providers) -> tuple[bool, set[str]]:
    """Whether the installed set satisfies a parsed dependency, and which
    installed packages satisfy it. providers(NAME) answers the same pair."""
    kind = dependency[0]
    if kind == "capability":
        return providers(dependency[1])
    if kind in ("if", "unless"):
        _, then, condition, otherwise = dependency
        if rpm_dependency_packages(condition, providers)[0] == (kind == "if"):
            return rpm_dependency_packages(then, providers)
        return rpm_dependency_packages(otherwise, providers) if otherwise else (True, set())
    results = [rpm_dependency_packages(operand, providers) for operand in dependency[1]]
    if kind == "without":
        return results[0]
    if kind == "or":
        results = [result for result in results if result[0]]
        return bool(results), set().union(*(found for _, found in results))
    return all(satisfied for satisfied, _ in results), set().union(*(found for _, found in results))


def parse_dpkg_file_index(output: str, packages: dict) -> dict:
    result, package = {}, None
    for line in output.splitlines():
        if line.startswith("@package\t"):
            package = line.split("\t", 1)[1]
            if package not in packages:
                raise ValueError("file index names an unknown package")
        elif line.strip():
            path = line.strip()
            if package is None or not path.startswith("/") or "\0" in path or ".." in Path(path).parts:
                raise ValueError("invalid package file-index row")
            # The database may use /lib while the measured usr-merged tree
            # uses /usr/lib. Resolve parents only; preserve symlink leaves.
            path = str(Path(os.path.realpath(str(Path(path).parent))) / Path(path).name)
            owners = result.setdefault(path, [])
            if package not in owners:
                owners.append(package)
    return result


def unit_install_links(unit: str, text: str) -> list[tuple[str, str]]:
    in_install = False
    links: list[tuple[str, str]] = []
    seen: set[str] = set()
    for raw in text.splitlines():
        line = raw.strip()
        if not line or line.startswith(("#", ";")):
            continue
        if line.startswith("[") and line.endswith("]"):
            in_install = line == "[Install]"
            continue
        if not in_install or "=" not in line:
            continue
        key, value = (part.strip() for part in line.split("=", 1))
        suffix = {"WantedBy": ".wants", "RequiredBy": ".requires"}.get(key)
        if suffix is None:
            continue
        for token in value.split():
            target = token.strip("\"'")
            if not re.fullmatch(r"[A-Za-z0-9_.@:-]+", target) or ".." in target:
                continue
            relative = f"{target}{suffix}/{unit}"
            if relative not in seen:
                seen.add(relative)
                links.append((f"/etc/systemd/system/{relative}",
                              f"/var/lib/systemd/deb-systemd-helper-enabled/{relative}"))
    return links


def derived_dpkg_maintainer_files(files: dict, owners: dict, verify) -> tuple[dict, list[str]]:
    """Mechanical provenance for dh_apparmor and deb-systemd-helper postinst effects,
    and postrm scripts that invoke rmdir /etc/apparmor.d/disable on purge."""
    derived: dict = {}
    disable_purgers: set[str] = set()
    for path, owner in sorted(owners.items()):
        if not isinstance(owner, dict) or not isinstance(owner.get("package"), str):
            continue
        if path not in files or files[path].get("type") != "file":
            continue
        if re.fullmatch(r"/var/lib/dpkg/info/.+\.postrm", path):
            if (files[path].get("size") or 0) > 262144:
                continue
            text = verify(path)
            if re.search(r"(?m)^\s*rmdir\s+/etc/apparmor\.d/disable(?:\s|$)", text):
                disable_purgers.add(owner["package"])
            continue
        if not re.fullmatch(r"/var/lib/dpkg/info/.+\.postinst", path):
            continue
        if (files[path].get("size") or 0) > 262144:
            continue
        text = verify(path)
        for match in re.finditer(
            r'APP_PROFILE="(/etc/apparmor\.d/([A-Za-z0-9._-]+))"\s*'
            r'if\s+\[\s+-f\s+"\$APP_PROFILE"\s+\];\s+then\s*'
            r'(?:#[^\n]*\n\s*)*'
            r'LOCAL_APP_PROFILE="(/etc/apparmor\.d/local/\2)"',
            text,
        ):
            profile_path, local_path = match[1], match[3]
            if owners.get(profile_path) != owner:
                continue
            local_record = files.get(local_path, {})
            if (local_record.get("type") == "file" and local_record.get("uid") == 0
                    and local_record.get("gid") == 0 and local_record.get("mode") == "0644"
                    and (local_record.get("size") or 0) <= 65536 and not local_record.get("error")):
                local_text = verify(local_path)
                if all(not line.strip() or line.lstrip().startswith("#") for line in local_text.splitlines()):
                    derived[local_path] = {**owner, "source": profile_path, "kind": "apparmor-local-include"}
        units = sorted(set(re.findall(
            r"(?:deb-systemd-helper|systemctl)\s+enable\s+['\"]?([A-Za-z0-9_.@:-]+\.(?:service|socket|timer|mount|target|path))['\"]?",
            text,
        )))
        for unit in units:
            usr_unit = f"/usr/lib/systemd/system/{unit}"
            lib_unit = f"/lib/systemd/system/{unit}"
            unit_path = (usr_unit if owners.get(usr_unit) == owner
                         else lib_unit if owners.get(lib_unit) == owner else None)
            if (unit_path is None or usr_unit not in files
                    or files[usr_unit].get("type") != "file" or (files[usr_unit].get("size") or 0) > 65536):
                continue
            unit_links = unit_install_links(unit, verify(usr_unit))
            if not unit_links:
                continue
            valid_targets = (f"/usr/lib/systemd/system/{unit}", f"/lib/systemd/system/{unit}")
            expected_link_paths = set()
            for link_path, state_path in unit_links:
                expected_link_paths.add(link_path)
                link_record = files.get(link_path, {})
                if (link_record.get("type") == "symlink" and link_record.get("uid") == 0
                        and link_record.get("gid") == 0 and link_record.get("target") in valid_targets
                        and not link_record.get("error")):
                    derived[link_path] = {**owner, "source": unit_path, "kind": "systemd-enable-link"}
                state_record = files.get(state_path, {})
                if (state_record.get("type") == "file" and state_record.get("uid") == 0
                        and state_record.get("gid") == 0 and state_record.get("mode") == "0644"
                        and state_record.get("size") == 0 and not state_record.get("error")):
                    derived[state_path] = {**owner, "source": unit_path, "kind": "deb-systemd-helper-state"}
            dsh_also = f"/var/lib/systemd/deb-systemd-helper-enabled/{unit}.dsh-also"
            also_record = files.get(dsh_also, {})
            if (also_record.get("type") == "file" and also_record.get("uid") == 0
                    and also_record.get("gid") == 0 and also_record.get("mode") == "0644"
                    and (also_record.get("size") or 0) <= 65536 and not also_record.get("error")):
                entries = [line.strip() for line in verify(dsh_also).splitlines() if line.strip()]
                if entries and set(entries) <= expected_link_paths:
                    derived[dsh_also] = {**owner, "source": unit_path, "kind": "deb-systemd-helper-state"}
    return derived, sorted(disable_purgers)


def derived_bytecode(files: dict, owners: dict) -> dict:
    result = {}
    for path, record in files.items():
        match = re.fullmatch(r"(.+)/__pycache__/([A-Za-z0-9_]+)\.cpython-[0-9]+(?:\.opt-[0-9]+)?\.pyc", path)
        source = match[1] + "/" + match[2] + ".py" if match else path[:-1] if path.endswith(".pyc") else None
        original = files.get(source, {})
        if (source in owners and original.get("type") == "file" and record.get("type") == "file"
                and record.get("mode") in ("0600", "0644")
                and all(record.get(field) == original.get(field) for field in ("uid", "gid"))):
            result[path] = {**owners[source], "source": source, "kind": "python-bytecode"}
            if match:
                parent = str(Path(path).parent)
                directory = files.get(parent, {})
                if (directory.get("type") == "directory" and directory.get("mode") == "0755"
                        and all(directory.get(field) == original.get(field) for field in ("uid", "gid"))):
                    result[parent] = {**owners[source], "source": source, "kind": "python-bytecode-directory"}
    return result


def linker_cache(output: str) -> dict:
    result = {}
    for line in output.splitlines():
        if not line.startswith((" ", "\t")):
            continue  # Native count/banner lines are not cache entries.
        match = re.fullmatch(r"\s*(\S+) \(([^\n]*)\) => (/\S+)", line)
        if not match or ".." in Path(match[3]).parts:
            raise ValueError("invalid native linker-cache entry")
        result[line.strip()] = str(Path(os.path.realpath(str(Path(match[3]).parent))) / Path(match[3]).name)
    return result


def alternative_fields(block: str) -> dict:
    fields, field = {}, None
    for line in block.splitlines():
        if line.startswith(" "):
            if field != "Slaves":
                raise ValueError("invalid alternative continuation")
            name, path = line.strip().split(None, 1)
            fields[field][name] = path
        else:
            field, value = line.split(":", 1)
            fields[field] = {} if field == "Slaves" else value.strip()
    return fields


def derived_alternative(output: str, admin: str, content: str, files: dict, owners: dict) -> dict:
    blocks = [alternative_fields(block) for block in output.strip().split("\n\n") if block.strip()]
    if not blocks:
        raise ValueError("native alternatives query returned no record")
    common = blocks[0]
    name, target = common["Name"], common["Value"]
    if admin != "/var/lib/dpkg/alternatives/" + name or not re.fullmatch(r"[A-Za-z0-9_.+:-]+", name):
        raise ValueError("native alternative has an invalid name")
    selected = next((row for row in blocks[1:] if row.get("Alternative") == target), None)
    if target not in owners or target not in content.splitlines() or selected is None:
        return {}
    result = {admin: {**owners[target], "source": target, "kind": "alternative-database"}}
    links = [(common["Link"], "/etc/alternatives/" + name, target)]
    for slave, path in common.get("Slaves", {}).items():
        value = selected.get("Slaves", {}).get(slave)
        if value in owners and value in content.splitlines() and re.fullmatch(r"[A-Za-z0-9_.+:-]+", slave):
            links.append((path, "/etc/alternatives/" + slave, value))
    for link, alias, source in links:
        for path, wanted in ((link, alias), (alias, source)):
            record = files.get(path, {})
            if record.get("type") == "symlink" and record.get("target") == wanted and record.get("uid") == 0:
                result[path] = {**owners[source], "source": source, "kind": "alternative-link", "admin": admin}
    return result


def declared_live_values(output: str, policy: str, files: dict, owners: dict, verify) -> dict:
    """Native cat-config order includes overrides; never revive an earlier value."""
    values, source, owner, seen = {}, None, None, set()
    for line in output.splitlines():
        if line.startswith("# /"):
            source = line[2:].strip()
            owner = owners.get(source)
            if owner is not None:
                verify(source)
            continue
        stripped = line.strip()
        if not stripped or stripped.startswith(("#", ";")):
            continue
        if policy == "sysctl.d":
            if "=" not in stripped:
                continue
            key, value = (part.strip() for part in stripped.split("=", 1))
            key = key.removeprefix("-")
            if not re.fullmatch(r"[A-Za-z0-9_.-]+", key):
                continue
        else:
            fields = shlex.split(stripped)
            if len(fields) < 7 or fields[0] not in ("w", "w+") or not fields[1].startswith("/proc/sys/"):
                continue
            relative = fields[1][len("/proc/sys/"):]
            if not re.fullmatch(r"[A-Za-z0-9_/-]+", relative) or ".." in relative.split("/"):
                continue
            key, value = relative.replace("/", "."), " ".join(fields[6:])
            # Ambiguous duplicate tmpfiles writes grant no expectation.
            if key in seen:
                values.pop(key, None)
                continue
            seen.add(key)
        if source is not None and owner is not None:
            values[key] = {**owner, "source": source, "kind": policy, "value": value}
        else:
            values.pop(key, None)
    return values


def orphan_names(output: str, packages: dict, status: int, errors: str) -> list[str]:
    # pacman returns 1 for an empty filtered query; any diagnostic is a failure.
    if errors.strip() or status not in (0, 1) or (status == 1 and output.strip()):
        raise ValueError(f"pacman orphan query failed: status {status}: {errors}")
    names = output.splitlines()
    if len(set(names)) != len(names) or any(name not in packages for name in names):
        raise ValueError("pacman orphan query returned unknown or repeated packages")
    return sorted(names)


def kernel_warnings(log: str) -> list[str]:
    """The first lines that name why the kernel is tainted, bounded for the snapshot."""
    return [line[:300] for line in log.splitlines()
            if re.search(r"\b(?:WARNING|BUG|Oops|Tainted|taint(?:s|ing)?)\b", line)][:20]


def parse_runtime_units(output: str) -> dict:
    result = {}
    for line in output.splitlines():
        fields = line.split(maxsplit=4)
        if len(fields) < 4:
            raise ValueError(f"unexpected runtime-unit row: {line!r}")
        name, load, active, sub = fields[:4]
        # Description is localized human text, not manager state.
        result[name] = {"load": load, "active": active, "sub": sub}
    return result


def parse_accounts(output: str, *, groups: bool = False) -> dict:
    result = {}
    for line in output.splitlines():
        fields = line.split(":")
        if groups:
            name, _, gid, members = fields
            result[name] = {"gid": int(gid), "members": sorted(filter(None, members.split(",")))}
        else:
            name, _, uid, gid, description, home, shell = fields
            result[name] = {"uid": int(uid), "gid": int(gid), "description": description,
                            "home": home, "shell": shell}
    return result


def parse_dpkg_relations(output: str, columns: int) -> dict:
    """Read installed packages' provided names and dependency groups; each group lists alternatives."""
    def groups(text):
        return [[re.split(r"[\s(\[:<]", word.strip(), maxsplit=1)[0] for word in group.split("|")]
                for group in text.split(",") if group.strip()]

    result = {}
    for line in output.splitlines():
        fields = line.split("\t")
        if len(fields) != columns or not fields[0]:
            raise ValueError(f"unexpected dpkg relation row: {line!r}")
        if fields[1] == "installed":
            result[fields[0]] = {"provides": {name for group in groups(fields[2]) for name in group},
                                 "groups": [group for field in fields[3:] for group in groups(field)]}
    return result


def dpkg_closure(relations: dict, roots: set[str]) -> set[str]:
    """Follow dependencies to installed packages. A name no installed package bears leads to its providers,
    which `apt-cache depends --installed --recurse` leaves out."""
    real, providers = {}, {}
    for package, record in relations.items():
        real.setdefault(package.split(":")[0], set()).add(package)
        for name in record["provides"]:
            providers.setdefault(name, set()).add(package)
    closure, pending = set(), [name.split(":")[0] for name in roots]
    while pending:
        name = pending.pop()
        for package in real.get(name) or providers.get(name, ()):
            if package not in closure:
                closure.add(package)
                pending.extend(choice for group in relations[package]["groups"] for choice in group)
    return closure


def crash_provider_alternatives(relations: dict) -> set[str]:
    """Installed packages that stand in for the replaced crash handler in another package's dependency."""
    names = {package.split(":")[0] for package in relations}
    if footprint.OLD_CRASH_PROVIDER in names:
        return set()
    return {choice for record in relations.values() for group in record["groups"]
            if footprint.OLD_CRASH_PROVIDER in group for choice in group if choice in names}


def parse_autoremove(output: str, packages: dict) -> dict:
    candidates = {}
    for line in output.splitlines():
        if not line.startswith(("Remv ", "Purg ")):
            continue
        fields = line.split()
        if len(fields) < 2:
            raise ValueError(f"unexpected autoremove row: {line!r}")
        name = fields[1]
        matches = [name] if name in packages else [key for key in packages if key.split(":")[0] == name]
        if len(matches) != 1:
            raise ValueError(f"autoremove package {name!r} has no unique dpkg record")
        candidates[matches[0]] = packages[matches[0]]
    return candidates


def gvfs_journal_entries(content: bytes, tag: str) -> list[str] | None:
    """Hash each entry of a GVfs metadata journal, or None for anything but a valid one named by `tag`.

    gvfsd-metadata preallocates the file and appends entries behind a header of magic, version, tag, size and count,
    big-endian: metadata/metatree.c of GVfs 1.54.
    """
    if len(content) != footprint.GVFS_JOURNAL_SIZE or content[:8] != b"\xda\x1ajour\x01\x00":
        return None
    stored_tag, size, count = struct.unpack(">III", content[8:20])
    if f"{stored_tag:08x}" != tag or size != len(content):
        return None
    entries, offset = [], 20
    for _ in range(count):
        if offset + 4 > size:
            return None
        length = int.from_bytes(content[offset:offset + 4], "big")
        # Size, checksum, time, type, an empty path and the size again.
        if length < 22 or offset + length > size or content[offset + length - 4:offset + length] != content[offset:offset + 4]:
            return None
        entries.append(hashlib.sha256(content[offset:offset + length]).hexdigest())
        offset += length
    return entries


def parse_anacron_jobs(text: str) -> list[str]:
    jobs = set()
    for line in text.splitlines():
        line = line.split("#", 1)[0].strip()
        if not line or re.match(r"[A-Za-z_][A-Za-z0-9_]*\s*=", line):
            continue
        fields = line.split(maxsplit=3)
        if (len(fields) != 4 or not re.fullmatch(r"(?:[0-9]+|@monthly)", fields[0])
                or not fields[1].isdecimal() or not re.fullmatch(r"[A-Za-z0-9_.-]+", fields[2])):
            raise ValueError(f"unexpected anacrontab row: {line!r}")
        jobs.add(fields[2])
    return sorted(jobs)


def _index_leaf_owners(collector, packages: dict, index: dict, *, allow_shared: bool) -> dict:
    collector.package_file_index = index
    result = {}
    for path, record in collector.files.items():
        if record.get("type") not in ("file", "symlink"):
            continue
        owners = index.get(path, [])
        if len(owners) > 1:
            if not allow_shared:
                raise ValueError(f"multiple packages claim measured leaf {path!r}")
            # rpm lets packages share identical files; a shared leaf proves no single owner.
            result[path] = {"packages": owners}
        elif owners:
            result[path] = {"package": owners[0], "version": packages[owners[0]]["version"]}
    return result


GVFS_JOURNAL = re.compile(r"/home/seedtest/\.local/share/gvfs-metadata/(?:root|home)-([0-9a-f]{8})\.log")
DPKG_INFO_SUFFIXES = r"\.(?:list|md5sums|conffiles|preinst|postinst|prerm|postrm|triggers|shlibs|symbols)"


class DpkgFootprintBackend:
    def readers(self, collector, snapshot):
        return {
            "packages": lambda: parse_packages(collector.command("dpkg-query", "-W", "-f=${binary:Package}\t${Version}\t${db:Status-Status}\t${db:Status-Want}\t${db:Status-Eflag}\n")),
            "apt_manual": lambda: {name: True for name in collector.command("apt-mark", "showmanual").splitlines()},
            "apt_auto": lambda: {name: True for name in collector.command("apt-mark", "showauto").splitlines()},
            "apt_holds": lambda: {name: True for name in collector.command("apt-mark", "showhold").splitlines()},
        }

    def installation(self, collector, snapshot):
        claims = [name for name, record in snapshot["packages"].items()
                  if name.split(":")[0] in footprint.HOST_CLAIMS and record.get("state") == "installed"]
        if not claims:
            return {"packages": [], "owners": {}}
        policy_output = collector.command("apt-config", "shell", "RECOMMENDS", "APT::Install-Recommends",
                                          "SUGGESTS", "APT::Install-Suggests")
        policy = {}
        for line in policy_output.splitlines():
            match = re.fullmatch(r"(RECOMMENDS|SUGGESTS)='(true|false|1|0|yes|no)'", line)
            if not match or match[1] in policy:
                raise ValueError("APT did not report a complete boolean dependency policy")
            policy[match[1]] = match[2] in ("true", "1", "yes")
        if set(policy) != {"RECOMMENDS", "SUGGESTS"}:
            raise ValueError("APT did not report a complete boolean dependency policy")
        fields = ["binary:Package", "db:Status-Status", "Provides", "Pre-Depends", "Depends"]
        fields.extend(name for name, followed in (("Recommends", policy["RECOMMENDS"]), ("Suggests", policy["SUGGESTS"])) if followed)
        relations = parse_dpkg_relations(collector.command(
            "dpkg-query", "-W", "-f=" + "\t".join("${" + field + "}" for field in fields) + "\n"), len(fields))
        # Replacing the crash handler makes apt satisfy a stock package's other
        # alternative, such as apport's "apport-core-dump-handler | python3-zstandard".
        alternatives = (crash_provider_alternatives(relations)
                        if footprint.PROVIDER_RECORD in collector.files else set())
        names = dpkg_closure(relations, {*claims, *alternatives})
        installed = {name for name, record in snapshot["packages"].items()
                     if record.get("state") == "installed" and name in names}
        if not set(claims).issubset(installed):
            raise ValueError("package database did not report the installed claims' dependency closure")
        return {**self.ownership(collector, snapshot, installed), "apt_policy": policy,
                "crash_provider_alternatives": sorted(alternatives)}

    def ownership(self, collector, snapshot, names):
        requested = set(names)
        installed = {name for name, record in snapshot["packages"].items()
                     if record.get("state") == "installed" and (name in requested or name.split(":")[0] in requested)}
        if not installed:
            return {"packages": [], "owners": {}}
        index = parse_dpkg_file_index(collector.command(
            "dpkg-query", "-W", "-f=@package\t${binary:Package}\n${db-fsys:Files}\n", *sorted(installed)), snapshot["packages"])
        owners = {path: {"package": names[0], "version": snapshot["packages"][names[0]]["version"]}
                  for path, names in index.items() if len(names) == 1 and path in collector.files}
        for path in collector.files:
            match = re.fullmatch(r"/var/lib/dpkg/info/(.+)" + DPKG_INFO_SUFFIXES, path)
            if match and match[1] in installed:
                owners[path] = {"package": match[1], "version": snapshot["packages"][match[1]]["version"]}
        return {"packages": sorted(installed), "owners": owners}

    def baseline(self, collector, snapshot):
        return collector.autoremove_baseline(snapshot)

    def uninstall_hints(self, collector, snapshot):
        return collector.autoremove_hints_kept(snapshot)

    def owned_paths(self, collector, packages) -> set[str]:
        paths = set()
        for name in packages:
            paths.update(path for path in collector.command("dpkg-query", "--listfiles", name).splitlines()
                         if path.startswith("/") and path in collector.files)
            # dpkg's private per-package database files are not in --listfiles.
            paths.update(path for path in collector.files if re.fullmatch(
                r"/var/lib/dpkg/info/" + re.escape(name) + DPKG_INFO_SUFFIXES, path))
        return paths

    def autoremove_baseline(self, collector, snapshot: dict) -> dict:
        output = collector.command("apt-get", "-s", "-o", "DPkg::Lock::Timeout=600", "autoremove", "--purge")
        packages = parse_autoremove(output, snapshot["packages"])
        paths = collector.owned_paths(packages)
        apt_names = [name for name in snapshot["apt_auto"]
                     if name in packages or any(key.split(":")[0] == name for key in packages)]
        return {"packages": packages, "apt_auto": sorted(apt_names), "files": sorted(paths), "simulation": output}

    def autoremove_hints_kept(self, collector, snapshot: dict) -> dict:
        simulate = ("apt-get", "-s", "-o", "DPkg::Lock::Timeout=600")
        plain = parse_autoremove(collector.command(*simulate, "autoremove", "--purge"), snapshot["packages"])
        ignoring = parse_autoremove(collector.command(
            *simulate, "-o", "APT::AutoRemove::RecommendsImportant=false",
            "-o", "APT::AutoRemove::SuggestsImportant=false", "autoremove", "--purge"), snapshot["packages"])
        packages = sorted(set(ignoring) - set(plain))
        return {"packages": packages, "files": sorted(collector.owned_paths(packages))}


PACMAN_LOCAL_DB_FILES = frozenset({"desc", "files", "mtree", "install", "changelog"})
SYSUSERS_NAME_RE = re.compile(r"[a-z_][a-z0-9_-]{0,31}")


def parse_sysusers_config(text: str) -> dict:
    users: set[str] = set()
    groups: set[str] = set()
    memberships: list[tuple[str, str]] = []
    for raw in text.splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        try:
            fields = shlex.split(line)
        except ValueError:
            return {"users": set(), "groups": set(), "memberships": []}
        if len(fields) < 2:
            continue
        kind, name = fields[0], fields[1]
        if not SYSUSERS_NAME_RE.fullmatch(name) or name in ("root", "seedtest") or "seeddesk" in name:
            continue
        if kind in ("u", "u!"):
            users.add(name)
            spec = fields[2] if len(fields) >= 3 else "-"
            if ":" not in spec:
                groups.add(name)
            else:
                uid_part, gid_part = spec.split(":", 1)
                if gid_part in ("", "-") or (uid_part.isdecimal() and gid_part == uid_part):
                    groups.add(name)
        elif kind == "g":
            groups.add(name)
        elif kind == "m" and len(fields) >= 3:
            target_group = fields[2]
            if (SYSUSERS_NAME_RE.fullmatch(target_group)
                    and target_group not in footprint.PRIVILEGED_ADMIN_GROUPS
                    and "seeddesk" not in target_group):
                memberships.append((name, target_group))
    return {"users": users, "groups": groups, "memberships": memberships}


class PacmanFootprintBackend:
    def readers(self, collector, snapshot):
        return {
            "packages": lambda: parse_pacman_packages(collector.command("pacman", "--color", "never", "-Q")),
            "pacman_explicit": lambda: {name: True for name in collector.command("pacman", "--color", "never", "-Qqe").splitlines()},
            "pacman_dependencies": lambda: {name: True for name in collector.command("pacman", "--color", "never", "-Qqd").splitlines()},
            "package_owners": lambda: collector.pacman_owners(snapshot["packages"]),
        }

    def installation(self, collector, snapshot):
        claims = [name for name in footprint.HOST_CLAIMS if name in snapshot["packages"]]
        if not claims:
            return {"packages": [], "owners": {}}
        output = collector.command("pacman", "--color", "never", "-Qi")
        records, record, field = {}, {}, None
        for line in output.splitlines() + [""]:
            if not line.strip():
                if record:
                    records[record["Name"]] = record
                    record, field = {}, None
            elif " : " in line:
                field, value = line.split(" : ", 1)
                field = field.strip()
                record[field] = value.strip()
            elif field:
                record[field] += " " + line.strip()
        providers = {}
        for name, record in records.items():
            providers.setdefault(name, set()).add(name)
            for provided in record.get("Provides", "None").split():
                if provided != "None":
                    providers.setdefault(re.split(r"[<>=]", provided)[0], set()).add(name)
        names, pending = set(), list(claims)
        while pending:
            name = pending.pop()
            if name in names:
                continue
            names.add(name)
            for dependency in records[name].get("Depends On", "None").split():
                if dependency != "None":
                    target = re.split(r"[<>=]", dependency)[0]
                    if target not in providers:
                        raise ValueError("an installed claim dependency has no installed provider")
                    pending.extend(providers[target])
        return self.ownership(collector, snapshot, names)

    def ownership(self, collector, snapshot, names):
        packages = snapshot["packages"]
        installed = {name for name in names if packages.get(name, {}).get("state") == "installed"}
        if not installed:
            return {"packages": [], "owners": {}}
        index = getattr(collector, "package_file_index", None)
        if index is None:
            raise ValueError("claim ownership needs the pacman file index")
        owners = {}
        for path, listed in index.items():
            if path not in collector.files or not listed or not set(listed) <= installed:
                continue
            owners[path] = ({"package": listed[0], "version": packages[listed[0]]["version"]} if len(listed) == 1
                            else {"packages": listed})
        # Pacman's per-package local database entries are not listed in -Ql.
        db_owners = {f"{name}-{packages[name]['version']}": {"package": name, "version": packages[name]["version"]}
                     for name in installed}
        prefix = "/var/lib/pacman/local/"
        for path in collector.files:
            if not path.startswith(prefix):
                continue
            entry_dir, separator, leaf = path[len(prefix):].partition("/")
            owner = db_owners.get(entry_dir)
            if owner is not None and (not separator or leaf in PACMAN_LOCAL_DB_FILES):
                owners[path] = owner
        return {"packages": sorted(installed), "owners": owners}

    def baseline(self, collector, snapshot):
        return collector.pacman_orphans(snapshot)

    def uninstall_hints(self, collector, snapshot):
        return {}

    def pacman_owners(self, collector, packages: dict) -> dict:
        index = parse_pacman_file_list(collector.command("pacman", "--color", "never", "-Ql"), packages)
        return _index_leaf_owners(collector, packages, index, allow_shared=False)

    def pacman_orphans(self, collector, snapshot: dict) -> dict:
        result = subprocess.run(["pacman", "--color", "never", "-Qdtq"], capture_output=True, text=True,
                                env={**os.environ, "LC_ALL": "C", "LANG": "C"}, timeout=300)
        names = orphan_names(result.stdout, snapshot["packages"], result.returncode, result.stderr)
        if any(name not in snapshot["pacman_dependencies"] for name in names):
            raise ValueError("pacman reported an explicit package as an orphan")
        paths = {path for path, owners in collector.package_file_index.items()
                 if owners and set(owners).issubset(names) and path in collector.files}
        database_directories = {f"/var/lib/pacman/local/{name}-{snapshot['packages'][name]['version']}"
                                for name in names}
        paths.update(path for path in collector.files
                     if path in database_directories or any(path.startswith(directory + "/")
                                                            for directory in database_directories))
        return {"packages": {name: snapshot["packages"][name] for name in names},
                "pacman_dependencies": names, "files": sorted(paths)}


class RpmFootprintBackend:
    # dnf5 records why each package is installed. Cache-only queries read the
    # installed system without refreshing repository metadata.
    AUTOMATIC_REASONS = ("Dependency", "Weak Dependency")

    def readers(self, collector, snapshot):
        return {
            "packages": lambda: parse_rpm_packages(collector.command(
                "rpm", "-qa", "--qf", "%{NAME}\t%{EPOCHNUM}:%{VERSION}-%{RELEASE}.%{ARCH}\n")),
            "dnf_reasons": lambda: parse_dnf_reasons(collector.command(
                "dnf", "-q", "-C", "repoquery", "--installed", "--qf", "%{name} %{reason}\n"), snapshot["packages"]),
            "package_owners": lambda: self.rpm_owners(collector, snapshot["packages"]),
        }

    @staticmethod
    def _require_index(collector, purpose: str) -> dict:
        index = getattr(collector, "package_file_index", None)
        if index is None:
            raise ValueError(f"{purpose} needs the rpm file index")
        return index

    def installation(self, collector, snapshot):
        packages = snapshot["packages"]
        claims = [name for name in footprint.HOST_CLAIMS if packages.get(name, {}).get("state") == "installed"]
        if not claims:
            return {"packages": [], "owners": {}}
        dependencies = parse_rpm_dependencies(collector.command("rpm", "-qa", "--qf", RPM_DEPENDENCY_QUERY), packages)
        index = self._require_index(collector, "claim dependency closure")
        provided: dict[str, set[str]] = {}
        for name, record in dependencies.items():
            for capability in record["provides"]:
                provided.setdefault(capability, set()).add(name)

        def providers(capability: str) -> tuple[bool, set[str]]:
            # rpm itself provides its rpmlib() features; a path is provided by
            # every package listing it as well as by explicit Provides.
            if capability.startswith("rpmlib("):
                return True, set()
            found = set(provided.get(capability, ()))
            if capability.startswith("/"):
                found.update(index.get(capability, ()))
            return bool(found), found

        empty = {kind: set() for kind in RPM_DEPENDENCY_KINDS.values()}
        names: set[str] = set()
        pending = list(claims)
        while pending:
            while pending:
                name = pending.pop()
                if name in names:
                    continue
                names.add(name)
                record = dependencies.get(name, empty)
                for requirement in sorted(record["requires"]):
                    satisfied, found = rpm_dependency_packages(parse_rpm_dependency(requirement), providers)
                    if not satisfied:
                        raise ValueError(f"installed package {name} has no installed provider for {requirement!r}")
                    pending.extend(found)
                # dnf installs weak dependencies unless install_weak_deps is
                # off; then none of these were added and the closure only
                # names packages the comparison finds unchanged.
                for recommendation in sorted(record["recommends"]):
                    satisfied, found = rpm_dependency_packages(parse_rpm_dependency(recommendation), providers)
                    if satisfied:
                        pending.extend(found)
            # A weak reverse dependency joins when the closure satisfies the
            # package's Supplements, as dnf's solver adds it.
            for other, record in sorted(dependencies.items()):
                if other in names:
                    continue
                for supplement in sorted(record["supplements"]):
                    satisfied, found = rpm_dependency_packages(parse_rpm_dependency(supplement), providers)
                    if satisfied and found & names:
                        pending.append(other)
                        break
        return self.ownership(collector, snapshot, names)

    def ownership(self, collector, snapshot, names):
        # Like dpkg's file lists, rpm's names the directories a package owns,
        # which package_owners leaves out. A path rpm lets several packages
        # share is the closure's only when every package sharing it is.
        packages = snapshot["packages"]
        installed = {name for name in names if packages.get(name, {}).get("state") == "installed"}
        index = self._require_index(collector, "claim ownership")
        owners = {}
        for path, listed in index.items():
            if path not in collector.files or not set(listed) <= installed:
                continue
            owners[path] = ({"package": listed[0], "version": packages[listed[0]]["version"]} if len(listed) == 1
                            else {"packages": listed})
        return {"packages": sorted(installed), "owners": owners}

    def baseline(self, collector, snapshot):
        names = sorted(collector.command("dnf", "-q", "-C", "repoquery", "--unneeded", "--qf", "%{name}\n").split())
        if len(set(names)) != len(names) or any(name not in snapshot["packages"] for name in names):
            raise ValueError("dnf returned unknown or repeated unneeded packages")
        if any(snapshot["dnf_reasons"].get(name) not in self.AUTOMATIC_REASONS for name in names):
            raise ValueError("dnf reported a package installed for another reason as unneeded")
        index = self._require_index(collector, "unneeded-package ownership")
        paths = {path for path, owners in index.items()
                 if owners and set(owners).issubset(names) and path in collector.files}
        return {"packages": {name: snapshot["packages"][name] for name in names},
                "dnf_reasons": names, "files": sorted(paths)}

    def uninstall_hints(self, collector, snapshot):
        return {}

    def rpm_owners(self, collector, packages: dict) -> dict:
        index = parse_rpm_file_list(collector.command("rpm", "-qa", "--qf", "[%{=NAME}\t%{FILENAMES}\n]"), packages)
        return _index_leaf_owners(collector, packages, index, allow_shared=True)


PACKAGE_BACKENDS = {"dpkg": DpkgFootprintBackend(), "pacman": PacmanFootprintBackend(), "rpm": RpmFootprintBackend()}


def package_backend(name: str):
    try:
        return PACKAGE_BACKENDS[name]
    except KeyError:
        raise ValueError(f"unsupported collector package backend: {name!r}") from None


class Collector:
    def __init__(self, previous: dict | None = None, backend: str = "dpkg", profile: str = "mint",
                 harness_packages: tuple[str, ...] = ()):
        self.backend = backend
        self.packages = package_backend(backend)
        self.profile = profile
        self.harness_packages = tuple(harness_packages)
        if previous and previous.get("guest_profile", "mint") != profile:
            raise ValueError("previous snapshot uses a different guest profile")
        self.rules = footprint.noise_filters(backend)
        self.previous = previous or {}
        if previous and "coverage" in previous and previous["coverage"] != footprint.coverage(backend, profile):
            raise ValueError("previous snapshot uses a different collection policy")
        self.errors: list[dict] = []
        self.counts = [0] * len(self.rules)
        self.hashes = {"read": 0, "reused": 0, "bytes_read": 0}
        self.seen: set[str] = set()
        self.files: dict = {}
        self.filtered_entries: dict = {}
        self.cgroup_entries: dict = {}
        self.account_hashes: dict[str, str] = {}
        self.membership_hashes: dict[str, str] = {}
        self.account_membership_hashes: dict[str, str] = {}
        self.stock_group_hashes: dict[str, dict] = {}

    def error(self, operation: str, key: str, error: object) -> None:
        self.errors.append({"operation": operation, "key": key, "error": str(error)})

    def command(self, *argv: str) -> str:
        completed = subprocess.run(argv, capture_output=True, text=True,
                                   env={**os.environ, "LC_ALL": "C", "LANG": "C"}, timeout=300)
        if completed.returncode:
            raise RuntimeError(f"status {completed.returncode}: {completed.stderr.strip()}")
        return completed.stdout

    def dconf_dump(self) -> str:
        """Read the account's dconf keys using a temporary XDG_RUNTIME_DIR that is removed
        afterwards, avoiding GLib's fallback of writing a change marker to ~/.cache/dconf.
        """
        account = pwd.getpwnam("seedtest")
        with tempfile.TemporaryDirectory(prefix="seeddesk-footprint-dconf-") as runtime:
            os.chown(runtime, account.pw_uid, account.pw_gid)
            return self.command("runuser", "--user", "seedtest", "--", "env", "HOME=/home/seedtest",
                                f"XDG_RUNTIME_DIR={runtime}", "dconf", "dump", "/")

    def user_runtime_units(self, arguments: tuple[str, ...]) -> dict:
        uid = pwd.getpwnam("seedtest").pw_uid
        prefix = (
            "runuser", "-u", "seedtest", "--", "env", f"XDG_RUNTIME_DIR=/run/user/{uid}",
            f"DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/{uid}/bus", "systemctl", "--user")
        return self.runtime_units(prefix, arguments)

    def runtime_units(self, prefix: tuple[str, ...], arguments: tuple[str, ...]) -> dict:
        units = parse_runtime_units(self.command(*prefix, *arguments))
        failed = sorted(name for name, state in units.items() if state["active"] == "failed" and name.endswith(".service"))
        # Bound each query rather than dropping evidence when many units failed.
        for start in range(0, len(failed), 64):
            names = failed[start:start + 64]
            output = self.command(*prefix, "show", "--no-pager", "-p", "Id", "-p", "Result", "--", *names)
            results = {}
            for record in output.strip().split("\n\n"):
                fields = dict(line.split("=", 1) for line in record.splitlines() if "=" in line)
                name, result = fields.get("Id"), fields.get("Result")
                if name not in names or name in results or not result:
                    raise ValueError("incomplete or foreign failed-unit Result evidence")
                results[name] = result
            if set(results) != set(names):
                raise ValueError("missing failed-unit Result evidence")
            for name, result in results.items():
                units[name]["result"] = result
        return units

    def device_aliases(self) -> dict:
        # These aliases prove which regenerated UUID belongs to RAM swap;
        # a physical disk's UUID must never qualify merely by its spelling.
        return {str(path): os.path.realpath(path) for directory in ("/dev/disk/by-uuid", "/dev/disk/by-label")
                for path in Path(directory).glob("*") if path.is_symlink()}

    def digest(self, path: Path, info: os.stat_result) -> str:
        previous = self.previous.get("files", {}).get(os.fspath(path))
        reused = footprint.reusable_hash(previous, hash_hint(info))
        if os.fspath(path) in footprint.GROUP_DATABASES and footprint.STOCK_SYSUSERS_GROUPS.get(self.profile):
            # Re-read these small databases to retain exact rows and a neutral
            # hash, including when the preceding capture had no source package.
            reused = None
        if reused is not None:
            if hash_hint(path.lstat()) != hash_hint(info):
                raise FileChanged("file changed before hash reuse")
            if os.fspath(path) in footprint.ACCOUNT_DATABASES:
                neutral = previous.get("without_coredump_sha256")
                if neutral is None:
                    # Older/incomplete hints cannot prove the identity exception.
                    reused = None
                else:
                    self.account_hashes[os.fspath(path)] = neutral
            if reused is not None and os.fspath(path) in footprint.GROUP_BACKUPS:
                membership = previous.get("without_test_membership_sha256")
                composed = previous.get("without_coredump_and_test_membership_sha256")
                if membership is None or composed is None:
                    reused = None
                else:
                    self.membership_hashes[os.fspath(path)] = membership
                    self.account_membership_hashes[os.fspath(path)] = composed
            if reused is not None:
                self.hashes["reused"] += 1
                return reused
        digest = hashlib.sha256()
        neutral = hashlib.sha256() if os.fspath(path) in footprint.ACCOUNT_DATABASES else None
        membership: list[bytes] | None = [] if os.fspath(path) in footprint.GROUP_BACKUPS else None
        neutral_membership: list[bytes] | None = [] if os.fspath(path) in footprint.GROUP_BACKUPS else None
        group_rules = footprint.STOCK_SYSUSERS_GROUPS.get(self.profile, {}) if os.fspath(path) in footprint.GROUP_DATABASES else {}
        group_digests = {name: hashlib.sha256() for name in group_rules}
        group_rows = {name: [] for name in group_rules}
        group_backup_rows = {name: [] for name in group_rules} if os.fspath(path) in footprint.GROUP_BACKUPS else {}
        # A regular file replaced with a symlink or FIFO between stat and open
        # must neither escape the measured tree nor block the collector.
        descriptor = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
        with os.fdopen(descriptor, "rb") as source:
            if not stat.S_ISREG(os.fstat(source.fileno()).st_mode):
                raise FileChanged("file type changed during capture")
            if hash_hint(os.fstat(source.fileno())) != hash_hint(info):
                raise FileChanged("file changed before hashing")
            blocks = source if neutral is not None or membership is not None or group_rules else iter(lambda: source.read(1024 * 1024), b"")
            for block in blocks:
                digest.update(block)
                if neutral is not None and not block.startswith(footprint.RETAINED_IDENTITY_ROWS):
                    neutral.update(block)
                if membership is not None:
                    membership.append(block)
                    if not block.startswith(footprint.RETAINED_IDENTITY_ROWS):
                        neutral_membership.append(block)
                for name, hashed in group_digests.items():
                    if block.startswith(name.encode() + b":"):
                        if len(block) > 256 or len(group_rows[name]) >= 2:
                            raise ValueError("stock group row evidence exceeds its bound")
                        group_rows[name].append(block.decode("ascii"))
                    else:
                        hashed.update(block)
                        if name in group_backup_rows:
                            group_backup_rows[name].append(block)
                self.hashes["bytes_read"] += len(block)
            if hash_hint(os.fstat(source.fileno())) != hash_hint(info):
                raise FileChanged("file changed while hashing")
        if hash_hint(path.lstat()) != hash_hint(info):
            raise FileChanged("file was replaced while hashing")
        self.hashes["read"] += 1
        if neutral is not None:
            self.account_hashes[os.fspath(path)] = neutral.hexdigest()
        if membership is not None:
            self.membership_hashes[os.fspath(path)] = hashlib.sha256(
                footprint.without_test_membership(b"".join(membership))).hexdigest()
            self.account_membership_hashes[os.fspath(path)] = hashlib.sha256(
                footprint.without_test_membership(b"".join(neutral_membership))).hexdigest()
        if group_rules:
            self.stock_group_hashes[os.fspath(path)] = {
                name: {"sha256": hashed.hexdigest(), "rows": group_rows[name]}
                for name, hashed in group_digests.items()}
            for name, rows in group_backup_rows.items():
                self.stock_group_hashes[os.fspath(path)][name]["without_test_membership_sha256"] = hashlib.sha256(
                    footprint.without_test_membership(b"".join(rows))).hexdigest()
        return digest.hexdigest()

    def _drop_vanished(self, key: str) -> None:
        self.files.pop(key, None)
        self.cgroup_entries.pop(key, None)
        if key in self.filtered_entries:
            self.filtered_entries.pop(key)
            self.counts[footprint.filter_index("files", key, self.backend)] -= 1

    def walk(self, path: Path, *, cgroup: bool = False) -> None:
        key = os.fspath(path)
        if key in self.seen:
            return
        self.seen.add(key)
        for attempt in range(HASH_ATTEMPTS):
            try:
                info = path.lstat()
                self.record(path, info, cgroup=cgroup)
                break
            except FileNotFoundError:
                # Listing and reads are not atomic: a vanished entry is absent.
                self._drop_vanished(key)
                return
            except FileChanged as error:
                if attempt + 1 < HASH_ATTEMPTS:
                    continue
                self.files[key]["error"] = f"unstable after {HASH_ATTEMPTS} attempts: {error}"
                self.error("read", key, self.files[key]["error"])
                break
            except (OSError, RuntimeError, ValueError) as error:
                if key in self.files:
                    self.files[key]["error"] = str(error)
                self.error("read entry", key, error)
                return
        if stat.S_ISDIR(info.st_mode):
            try:
                # Enumerate excluded subtrees too, retaining every hidden name.
                with os.scandir(path) as entries:
                    children = sorted(entry.name for entry in entries)
                for name in children:
                    self.walk(path / name, cgroup=cgroup)
            except FileNotFoundError:
                self._drop_vanished(key)
            except OSError as error:
                self.error("list directory", key, error)

    def record(self, path: Path, info: os.stat_result, *, cgroup: bool) -> None:
        key = os.fspath(path)
        excluded = footprint.filter_index("files", key, self.backend)
        if excluded is not None:
            self.counts[excluded] += 1
            self.filtered_entries[key] = {"filter": self.rules[excluded].pattern}
        else:
            kinds = ((stat.S_ISREG, "file"), (stat.S_ISDIR, "directory"), (stat.S_ISLNK, "symlink"),
                     (stat.S_ISFIFO, "fifo"), (stat.S_ISSOCK, "socket"),
                     (stat.S_ISCHR, "character-device"), (stat.S_ISBLK, "block-device"))
            record = {"type": next((name for predicate, name in kinds if predicate(info.st_mode)), "unknown"),
                      "mode": f"{stat.S_IMODE(info.st_mode):04o}", "uid": info.st_uid, "gid": info.st_gid,
                      "sha256": None}
            if not stat.S_ISDIR(info.st_mode):
                record["size"] = info.st_size
            if cgroup:
                # Presence and ownership prove cgroup removal without reading
                # volatile counters or write-only cgroup control files.
                self.cgroup_entries[key] = {field: value for field, value in record.items()
                                            if field not in ("size", "sha256")}
            else:
                self.files[key] = record
            if cgroup:
                pass
            elif stat.S_ISREG(info.st_mode):
                reason = footprint.METADATA_ONLY_CONTENT.get(self.profile, {}).get(key)
                if reason is None:
                    record["hash_hint"] = hash_hint(info)
                    record["sha256"] = self.digest(path, info)
                else:
                    record["content_policy"] = "metadata-only"
                    record["content_reason"] = reason
                if key in self.account_hashes:
                    record["without_coredump_sha256"] = self.account_hashes[key]
                if key in self.membership_hashes:
                    record["without_test_membership_sha256"] = self.membership_hashes[key]
                if key in self.account_membership_hashes:
                    record["without_coredump_and_test_membership_sha256"] = self.account_membership_hashes[key]
                if key in self.stock_group_hashes:
                    record["stock_group_content"] = self.stock_group_hashes[key]
                limit = 65536 if key == footprint.PROVIDER_RECORD else footprint.BOUNDED_FILE_EVIDENCE.get(self.profile, {}).get(key)
                if limit is not None:
                    record["content_evidence"] = self.bounded_file(path, info, limit)
                journal = GVFS_JOURNAL.fullmatch(key)
                if journal is not None and info.st_size == footprint.GVFS_JOURNAL_SIZE:
                    content = path.read_bytes()
                    if hashlib.sha256(content).hexdigest() == record["sha256"]:
                        record["gvfs_journal"] = gvfs_journal_entries(content, journal[1])
                if key == footprint.FWUPD_PENDING:
                    record["fwupd_rows"] = fwupd_rows(path)
            elif stat.S_ISLNK(info.st_mode):
                record["hash_hint"] = hash_hint(info)
                record["target"] = os.readlink(path)
                record["sha256"] = hashlib.sha256(os.fsencode(record["target"])).hexdigest()
            elif stat.S_ISCHR(info.st_mode) or stat.S_ISBLK(info.st_mode):
                record["device"] = [os.major(info.st_rdev), os.minor(info.st_rdev)]

    def bounded_file(self, path: Path, info: os.stat_result, limit: int) -> str:
        descriptor = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
        with os.fdopen(descriptor, "rb") as source:
            if not stat.S_ISREG(os.fstat(source.fileno()).st_mode) or hash_hint(os.fstat(source.fileno())) != hash_hint(info):
                raise FileChanged("file changed before bounded evidence capture")
            content = source.read(limit + 1)
            if len(content) > limit:
                raise ValueError("file evidence exceeds its declared byte bound")
            if hash_hint(os.fstat(source.fileno())) != hash_hint(info) or hash_hint(path.lstat()) != hash_hint(info):
                raise FileChanged("file changed during bounded evidence capture")
        return content.decode("utf-8")

    def stock_group_origins(self, snapshot: dict) -> dict:
        origins = dict(self.previous.get("stock_group_origins", {}))
        for name, rule in footprint.STOCK_SYSUSERS_GROUPS.get(self.profile, {}).items():
            source = snapshot["files"].get(rule["path"], {})
            group = snapshot["groups"].get(name, {})
            if (self.previous.get("label") == "before-dependencies" and self.previous.get("complete") is True
                    and not self.previous.get("errors") and name not in self.previous["groups"]
                    and rule["package"] not in self.previous["packages"] and rule["path"] not in self.previous["files"]
                    and source.get("type") == "file" and source.get("sha256") == rule["sha256"]
                    and source.get("uid") == 0 and source.get("mode") == "0644"
                    and snapshot["package_owners"].get(rule["path"]) == {"package": rule["package"], "version": rule["version"]}
                    and group.get("members") == [] and 0 < group.get("gid", -1) < 1000):
                origins[name] = {"source": rule, "group": group}
        return origins

    def stock_sysusers_origins(self, snapshot: dict) -> dict:
        previous_origins = self.previous.get("stock_sysusers_origins") or {}
        origins = {
            "users": dict(previous_origins.get("users", {})),
            "groups": dict(previous_origins.get("groups", {})),
            "memberships": {group: dict(members) for group, members in previous_origins.get("memberships", {}).items()},
        }
        if not (self.previous.get("label") == "before-dependencies" and self.previous.get("complete") is True
                and not self.previous.get("errors")):
            return origins
        provenance = snapshot.get("installation_provenance") or {}
        claimed_packages = set(provenance.get("packages") or ())
        owner_map = snapshot.get("package_owners") or provenance.get("owners") or {}
        parsed_files: list[tuple[dict, dict]] = []
        for path in sorted(snapshot["files"].keys() - self.previous.get("files", {}).keys()):
            if not re.fullmatch(r"/usr/lib/sysusers\.d/[A-Za-z0-9_.-]+\.conf", path):
                continue
            source = snapshot["files"].get(path, {})
            if (source.get("type") != "file" or source.get("uid") != 0 or source.get("gid") != 0
                    or source.get("mode") != "0644" or (source.get("size") or 0) > 65536 or source.get("error")):
                continue
            owner = owner_map.get(path)
            if not isinstance(owner, dict) or not isinstance(owner.get("package"), str) or not isinstance(owner.get("version"), str):
                continue
            package = owner["package"]
            if (package in self.previous.get("packages", {}) or package.split(":")[0] in footprint.HOST_CLAIMS
                    or "seeddesk" in package.lower() or (claimed_packages and package not in claimed_packages)):
                continue
            try:
                text = self.verified_text(path, 65536)
            except (OSError, ValueError, FileChanged):
                continue
            parsed_files.append(
                ({"package": package, "version": owner["version"], "path": path, "sha256": source["sha256"]},
                 parse_sysusers_config(text))
            )
        for source_record, parsed in parsed_files:
            for name in sorted(parsed["users"]):
                if name in self.previous.get("users", {}) or name not in snapshot["users"]:
                    continue
                user = snapshot["users"][name]
                if (0 < user.get("uid", -1) < 1000 and 0 < user.get("gid", -1) < 1000
                        and user.get("shell") in footprint.SYSUSERS_NOLOGIN_SHELLS):
                    origins["users"][name] = {"source": source_record, "user": user}
        for source_record, parsed in parsed_files:
            for name in sorted(parsed["groups"]):
                if name in self.previous.get("groups", {}) or name not in snapshot["groups"]:
                    continue
                group = snapshot["groups"][name]
                if (0 < group.get("gid", -1) < 1000
                        and all(member in origins["users"] for member in group.get("members", []))):
                    origins["groups"][name] = {"source": source_record, "group": group}
        for source_record, parsed in parsed_files:
            for user_name, group_name in parsed["memberships"]:
                if user_name not in origins["users"]:
                    continue
                before_group = self.previous.get("groups", {}).get(group_name)
                after_group = snapshot["groups"].get(group_name)
                if (before_group is not None and after_group is not None
                        and before_group.get("gid") == after_group.get("gid")
                        and user_name not in before_group.get("members", [])
                        and user_name in after_group.get("members", [])):
                    origins["memberships"].setdefault(group_name, {})[user_name] = {"source": source_record}
        return origins

    def sysusers_database_hashes(self, origins: dict) -> dict:
        if not (origins.get("users") or origins.get("groups") or origins.get("memberships")):
            return {}
        hashes = {}
        for path in footprint.ACCOUNT_DATABASES:
            if path not in self.files:
                continue
            content = self.verified_text(path, 65536).encode()
            entry = {
                "without_sysusers_sha256": hashlib.sha256(
                    footprint.without_sysusers_and_retained(content, path, origins, strip_test_membership=False)
                ).hexdigest(),
            }
            if path in footprint.GROUP_DATABASES:
                entry["without_sysusers_and_test_membership_sha256"] = hashlib.sha256(
                    footprint.without_sysusers_and_retained(content, path, origins, strip_test_membership=True)
                ).hexdigest()
            hashes[path] = entry
        return hashes

    def sysctls(self) -> dict:
        values = {}
        # Read each proc entry directly: write-only keys are reported as
        # unavailable, rather than lost in sysctl -a's stderr.
        def walk_error(error):
            if not isinstance(error, FileNotFoundError):
                self.error("sysctl directory", error.filename, error)

        for directory, children, names in os.walk("/proc/sys", onerror=walk_error):
            # Prune by name before stat/scandir can trigger an automount.
            children[:] = [name for name in children if str((Path(directory) / name).relative_to("/proc/sys"))
                           not in footprint.EXCLUDED_SYSCTL_TREES]
            for name in sorted(names):
                path = Path(directory) / name
                key = str(path.relative_to("/proc/sys")).replace("/", ".")
                excluded = footprint.filter_index("sysctl", key, self.backend)
                if excluded is not None:
                    self.counts[excluded] += 1
                    continue
                unavailable = next((rule for rule in footprint.UNAVAILABLE_SYSCTLS
                                    if footprint.fnmatchcase(key, rule.pattern)), None)
                if unavailable is not None and unavailable.error_number is None:
                    values[key] = {"unavailable_by_design": unavailable.reason}
                    continue
                try:
                    values[key] = {"value": path.read_text().rstrip("\n")}
                except FileNotFoundError:
                    continue
                except OSError as error:
                    if unavailable is not None and error.errno == unavailable.error_number:
                        values[key] = {"unavailable_by_design": unavailable.reason}
                        continue
                    values[key] = {"unavailable": str(error)}
                    self.error("sysctl", key, error)
        return values

    def owned_paths(self, packages) -> set[str]:
        return self.packages.owned_paths(self, packages)

    def autoremove_baseline(self, snapshot: dict) -> dict:
        return self.packages.autoremove_baseline(self, snapshot)

    def pacman_owners(self, packages: dict) -> dict:
        return self.packages.pacman_owners(self, packages)

    def pacman_orphans(self, snapshot: dict) -> dict:
        return self.packages.pacman_orphans(self, snapshot)

    def autoremove_hints_kept(self, snapshot: dict) -> dict:
        return self.packages.autoremove_hints_kept(self, snapshot)

    def verified_text(self, name: str, limit: int = 262144) -> str:
        """Read a measured file through only measured, protected system links."""
        roots = tuple(Path(root) for root in PROTECTED_SOURCE_ROOTS)
        pending = Path(name)
        observed, links = {}, set()
        while True:
            if (not pending.is_absolute()
                    or not any(pending.is_relative_to(root) for root in roots)):
                raise ValueError("provenance source leaves protected system paths: " + name)
            path = Path("/")
            for position, component in enumerate(pending.parts[1:], 1):
                if component == "..":
                    path = path.parent
                    if not any(path.is_relative_to(root) for root in roots):
                        raise ValueError("provenance source leaves protected system paths: " + name)
                    continue
                path /= component
                metadata = path.lstat()
                is_link = stat.S_ISLNK(metadata.st_mode)
                if metadata.st_uid != 0 or (not is_link and stat.S_IMODE(metadata.st_mode) & 0o022):
                    raise ValueError("provenance source is not protected and root-owned: " + str(path))
                prior = observed.setdefault(path, metadata)
                if hash_hint(prior) != hash_hint(metadata):
                    raise FileChanged("provenance source chain changed during capture: " + str(path))
                if is_link:
                    if path in links or len(links) >= 40:
                        raise ValueError("provenance source has a symlink loop: " + name)
                    links.add(path)
                    record = self.files.get(str(path), {})
                    target = os.readlink(path)
                    if (record.get("type") != "symlink" or record.get("uid") != 0
                            or record.get("target") != target
                            or record.get("sha256") != hashlib.sha256(os.fsencode(target)).hexdigest()
                            or (record.get("hash_hint") is not None and record["hash_hint"] != hash_hint(metadata))):
                        raise FileChanged("provenance symlink changed or was not captured: " + str(path))
                    destination = Path(target) if os.path.isabs(target) else path.parent / target
                    pending = destination.joinpath(*pending.parts[position + 1:])
                    break
                if position < len(pending.parts) - 1 and not stat.S_ISDIR(metadata.st_mode):
                    raise ValueError("provenance source parent is not a directory: " + str(path))
            else:
                record = self.files.get(str(path), {})
                if (record.get("type") != "file" or record.get("uid") != 0
                        or int(record.get("mode", "022"), 8) & 0o022 or not stat.S_ISREG(metadata.st_mode)):
                    raise ValueError("provenance source is not a protected root-owned file: " + str(path))
                if record.get("hash_hint") is not None and record["hash_hint"] != hash_hint(metadata):
                    raise FileChanged("provenance source metadata changed after capture: " + str(path))
                content = self.bounded_file(path, metadata, limit)
                if hashlib.sha256(content.encode()).hexdigest() != record.get("sha256"):
                    raise FileChanged("provenance source changed after capture: " + str(path))
                break
        for path, metadata in observed.items():
            current = path.lstat()
            if (hash_hint(current) != hash_hint(metadata) or current.st_mode != metadata.st_mode
                    or current.st_uid != metadata.st_uid):
                raise FileChanged("provenance source chain changed during capture: " + str(path))
        return content

    def installation_derivations(self, result: dict) -> None:
        owners = result["owners"]
        derived = derived_bytecode(self.files, owners)
        if self.backend == "dpkg":
            maintainer_derived, disable_purgers = derived_dpkg_maintainer_files(self.files, owners, self.verified_text)
            derived.update(maintainer_derived)
            result["apparmor_disable_purgers"] = disable_purgers
        for path in self.files:
            match = re.fullmatch(r"/var/lib/dpkg/alternatives/([A-Za-z0-9_.+:-]+)", path)
            if match and self.files[path].get("type") == "file":
                content = self.verified_text(path)
                output = self.command("update-alternatives", "--query", match[1])
                derived.update(derived_alternative(output, path, content, self.files, owners))
        result["derived_files"] = derived
        result["live_values"] = {}
        for policy in ("sysctl.d", "tmpfiles.d"):
            output = self.command("systemd-analyze", "cat-config", policy)
            result["live_values"].update(declared_live_values(
                output, policy, self.files, owners, self.verified_text))

    def installation_provenance(self, snapshot):
        result = self.packages.installation(self, snapshot)
        harness = (self.packages.ownership(self, snapshot, self.harness_packages)
                   if self.harness_packages else {"packages": [], "owners": {}})
        result["harness_packages"] = harness["packages"]
        result["harness_owners"] = harness["owners"]
        result["harness_derived_files"] = derived_bytecode(self.files, harness["owners"])
        # Both the guest revision's location helper and its installed account
        # controller run as that account, including during this root capture.
        controller = json.loads(self.command("runuser", "--user", "seedtest", "--", "python3", "-B", "-c",
                                             runtime_probe.discovery_program()))
        result["controller_source"] = controller
        result["controller"] = None
        result["unavailable"] = None
        if controller is not None:
            try:
                table = json.loads(self.command(*runtime_probe.command(controller, "installation-footprint", privileged=True)))
                if type(table.get("schema")) is not int or table["schema"] != 1 or not isinstance(table.get("entries"), list):
                    raise ValueError("unsupported controller footprint export")
                result["controller"] = table
            except (RuntimeError, ValueError) as error:
                result["unavailable"] = "The installed controller cannot report its footprint: " + str(error)
        else:
            result["unavailable"] = "The installed controller is absent; its footprint declarations are unavailable at this stage."
        if result["controller"] is None:
            result["user"] = []
            if self.backend == "dpkg":
                _, disable_purgers = derived_dpkg_maintainer_files(self.files, result["owners"], self.verified_text)
                result["apparmor_disable_purgers"] = disable_purgers
            return result
        program = ("import json,os,sys; sys.path.insert(0,'/home/seedtest/SeedDesk/scripts'); "
                   "import user_footprint,device_group_footprint; roots=user_footprint.roots(os.environ); "
                   "print(json.dumps({'files':[{'path':str(base / entry.pattern), 'directory_descendants':not entry.file and not getattr(entry, 'socket', False) and not entry.empty_only, "
                   "'description':entry.description} for entry in user_footprint.FOOTPRINT for base in roots[entry.root]], "
                   "'groups':device_group_footprint.FOOTPRINT}))")
        declarations = json.loads(self.command("runuser", "--user", "seedtest", "--", "env", "HOME=/home/seedtest",
                                               "python3", "-B", "-c", program))
        result["user"] = declarations["files"]
        group = declarations["groups"]
        if (group.get("schema") != 1 or not isinstance(group.get("groups"), list)
                or not all(isinstance(name, str) and re.fullmatch(r"[A-Za-z0-9_-]+", name) for name in group["groups"])
                or not isinstance(group.get("record"), str) or not group["record"].startswith("/var/lib/seeddesk/")):
            raise ValueError("unsupported installer group declaration")
        result["group_declaration"] = group
        result["group_records"] = []
        if group["record"] in self.files:
            record = json.loads(self.verified_text(group["record"], 65536))
            if record.get("version") != 1 or not isinstance(record.get("entries"), list):
                raise ValueError("unsupported installer group record")
            for entry in record["entries"]:
                if (not isinstance(entry, dict) or set(entry) != {"user", "uid", "group", "gid", "state", "boot_id"}
                        or entry["group"] not in group["groups"] or entry["state"] not in ("pending", "complete")
                        or any(type(entry[key]) is not int for key in ("uid", "gid"))
                        or not isinstance(entry["user"], str) or not isinstance(entry["boot_id"], str)):
                    raise ValueError("invalid installer group record")
            result["group_records"] = record["entries"]
        result["group_database_hashes"] = self.group_database_hashes()
        self.installation_derivations(result)
        return result

    def group_database_hashes(self) -> dict:
        hashes = {}
        for path in footprint.GROUP_DATABASES:
            if path in self.files:
                content = self.verified_text(path, 65536).encode()
                neutral = b"".join(line for line in content.splitlines(keepends=True)
                                   if not line.startswith(footprint.RETAINED_IDENTITY_ROWS))
                hashes[path] = hashlib.sha256(
                    footprint.without_test_membership(neutral)).hexdigest()
        return hashes

    def snapshot(self, label: str) -> dict:
        snapshot = {"schema": footprint.SCHEMA_VERSION, "label": label,
                    "captured_at": datetime.datetime.now(datetime.timezone.utc).isoformat(),
                    "coverage": footprint.coverage(self.backend, self.profile), "guest_profile": self.profile}
        snapshot["boot_id"] = None
        try:
            identity = Path("/proc/sys/kernel/random/boot_id").read_text().strip()
            if not re.fullmatch(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}", identity):
                raise ValueError("invalid kernel boot identity")
            snapshot["boot_id"] = identity
        except (OSError, ValueError) as error:
            self.error("read", "boot identity", error)
        for root in footprint.roots(self.backend):
            self.walk(Path(root))
        for patterns, cgroup in ((footprint.RUNTIME_ROOTS, False), (footprint.CGROUP_ROOTS, True)):
            for pattern in patterns:
                parent = Path(pattern).parent
                try:
                    for child in sorted(parent.iterdir()):
                        if footprint.fnmatchcase(child.name, Path(pattern).name):
                            self.walk(child, cgroup=cgroup)
                except OSError as error:
                    self.error("runtime directory", str(parent), error)
        snapshot["files"] = self.files
        snapshot["filtered_entries"] = self.filtered_entries
        snapshot["cgroup_entries"] = self.cgroup_entries
        runtime_arguments = ("list-units", "--all", "--plain", "--full", "--no-legend", "--no-pager")
        readers = {
            "system_units": lambda: parse_units(self.command("systemctl", "--system", "list-unit-files", "--full", "--no-legend", "--no-pager")),
            "global_user_units": lambda: parse_units(self.command("systemctl", "--global", "list-unit-files", "--full", "--no-legend", "--no-pager")),
            "runtime_system_units": lambda: self.runtime_units(("systemctl", "--system"), runtime_arguments),
            "runtime_user_units": lambda: self.user_runtime_units(runtime_arguments),
        }
        readers.update(self.packages.readers(self, snapshot))
        readers.update({
            "users": lambda: parse_accounts(self.command("getent", "passwd")),
            "groups": lambda: parse_accounts(self.command("getent", "group"), groups=True),
            "device_aliases": self.device_aliases,
        })
        for section, reader in readers.items():
            try:
                snapshot[section] = reader()
                for key in list(snapshot[section]):
                    excluded = footprint.filter_index(section, key, self.backend)
                    if excluded is not None:
                        self.counts[excluded] += 1
                        del snapshot[section][key]
            except (OSError, RuntimeError, ValueError, KeyError, subprocess.TimeoutExpired) as error:
                snapshot[section] = {}
                self.error("command", section, error)
        snapshot["installation_provenance"] = None
        if label in footprint.INSTALL_LABELS:
            try:
                snapshot["installation_provenance"] = self.installation_provenance(snapshot)
            except (OSError, RuntimeError, ValueError, subprocess.TimeoutExpired) as error:
                self.error("command", "installation provenance", error)
        snapshot["uninstall_provenance"] = None
        if label in footprint.UNINSTALL_LABELS:
            historical = self.previous.get("installation_provenance") or self.previous.get("uninstall_provenance") or {}
            try:
                proof = self.packages.ownership(self, snapshot, historical.get("packages", []))
                self.installation_derivations(proof)
                proof["group_database_hashes"] = self.group_database_hashes()
                snapshot["uninstall_provenance"] = proof
            except (OSError, RuntimeError, ValueError, subprocess.TimeoutExpired) as error:
                self.error("command", "retained package provenance", error)
        # The account's dconf keys, so a changed database names what changed.
        snapshot["dconf_user"] = None
        if self.profile in footprint.DCONF_EVIDENCE_PROFILES and "/home/seedtest/.config/dconf/user" in self.files:
            try:
                dump = self.dconf_dump()
                snapshot["dconf_user"] = dump if len(dump.encode()) <= 262144 else None
            except (OSError, RuntimeError, ValueError, subprocess.TimeoutExpired) as error:
                self.error("command", "dconf key evidence", error)
        snapshot["linker_cache"] = {}
        # Installation comparisons explain the cache by its new libraries too.
        if label == "before-dependencies" or label in footprint.UNINSTALL_LABELS or label in footprint.INSTALL_LABELS:
            try:
                cache = self.files.get("/etc/ld.so.cache", {})
                if cache.get("hash_hint") is not None:
                    before_hint = hash_hint(Path("/etc/ld.so.cache").lstat())
                    entries = linker_cache(self.command("ldconfig", "-p"))
                    if before_hint != cache["hash_hint"] or before_hint != hash_hint(Path("/etc/ld.so.cache").lstat()):
                        raise FileChanged("linker cache changed after capture")
                    snapshot["linker_cache"] = entries
            except (OSError, RuntimeError, ValueError, subprocess.TimeoutExpired) as error:
                self.error("command", "linker-cache provenance", error)
        snapshot["autoremove_candidates"] = {}
        snapshot["stock_group_origins"] = self.stock_group_origins(snapshot)
        snapshot["stock_sysusers_origins"] = self.stock_sysusers_origins(snapshot)
        try:
            snapshot["sysusers_database_hashes"] = self.sysusers_database_hashes(snapshot["stock_sysusers_origins"])
        except (OSError, ValueError, FileChanged) as error:
            snapshot["sysusers_database_hashes"] = {}
            self.error("read", "sysusers database hashes", error)
        snapshot["anacron_jobs"] = []
        snapshot["autoremove_hints_kept"] = {}
        # The stock crash handler's own files, which its agreed replacement removes.
        snapshot["crash_provider_paths"] = []
        if label in footprint.UNINSTALL_LABELS:
            try:
                snapshot["autoremove_hints_kept"] = self.packages.uninstall_hints(self, snapshot)
            except (OSError, RuntimeError, ValueError, subprocess.TimeoutExpired) as error:
                self.error("command", "autoremove hints", error)
        if label == "before-dependencies":
            try:
                snapshot["autoremove_candidates"] = self.packages.baseline(self, snapshot)
            except (OSError, RuntimeError, ValueError, subprocess.TimeoutExpired) as error:
                self.error("command", "baseline autoremove", error)
            if self.backend == "dpkg" and footprint.installed_package(snapshot, footprint.OLD_CRASH_PROVIDER) is not None:
                try:
                    snapshot["crash_provider_paths"] = sorted(self.owned_paths([footprint.OLD_CRASH_PROVIDER]))
                except (OSError, RuntimeError, ValueError, subprocess.TimeoutExpired) as error:
                    self.error("command", "crash handler files", error)
            try:
                snapshot["anacron_jobs"] = parse_anacron_jobs(Path("/etc/anacrontab").read_text())
            except FileNotFoundError:
                pass
            except (OSError, ValueError) as error:
                self.error("read", "baseline anacrontab", error)
        snapshot["sysctl"] = self.sysctls()
        # A tainted kernel names its reason only in this boot's log.
        snapshot["kernel_warnings"] = []
        if snapshot["sysctl"].get("kernel.tainted", {}).get("value", "0") != "0":
            try:
                snapshot["kernel_warnings"] = kernel_warnings(self.command(
                    "journalctl", "--dmesg", "--boot", "--no-pager", "--output=short-monotonic"))
            except (OSError, RuntimeError, ValueError, subprocess.TimeoutExpired) as error:
                self.error("command", "kernel warnings", error)
        snapshot["kernel_files"] = {}
        for name in KERNEL_FILES:
            try:
                snapshot["kernel_files"][name] = {"value": "\n".join(sorted(Path(name).read_text().splitlines()))}
            except FileNotFoundError:
                # io.cost.qos can be absent when the guest kernel lacks it.
                snapshot["kernel_files"][name] = {"unavailable": "not present"}
            except OSError as error:
                snapshot["kernel_files"][name] = {"unavailable": str(error)}
                self.error("kernel setting", name, error)
        snapshot.update(complete=not self.errors, errors=self.errors,
                        filters=footprint.filter_report(self.counts, self.backend), hashes=self.hashes)
        return snapshot


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--label", required=True)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--previous", type=Path)
    parser.add_argument("--guest-profile", required=True, choices=footprint.EXPECTED_BY_PROFILE)
    parser.add_argument("--package-backend", choices=PACKAGE_BACKENDS, default="dpkg")
    parser.add_argument("--harness-package", action="append", default=[])
    arguments = parser.parse_args()
    if os.geteuid() != 0:
        parser.error("capture requires root inside the disposable guest")
    output = arguments.output.resolve()
    if any(output == Path(root) or Path(root) in output.parents for root in footprint.roots(arguments.package_backend)):
        parser.error("snapshot output must be outside the measured roots")
    previous = None
    if arguments.previous:
        with gzip.open(arguments.previous, "rt") as source:
            previous = json.load(source)
        if previous["schema"] != footprint.SCHEMA_VERSION:
            parser.error("previous snapshot uses an unsupported schema")
    if previous and previous.get("coverage") != footprint.coverage(arguments.package_backend, arguments.guest_profile):
        parser.error("previous snapshot uses a different collection policy")
    snapshot = Collector(previous, arguments.package_backend, arguments.guest_profile,
                         tuple(arguments.harness_package)).snapshot(arguments.label)
    with atomic_file.replacing(output, "wb") as published:
        with gzip.GzipFile(filename="", fileobj=published, mode="wb", mtime=0) as compressed:
            with io.TextIOWrapper(compressed, encoding="utf-8") as target:
                json.dump(snapshot, target, sort_keys=True, separators=(",", ":"))
    print(f"{arguments.label}: {len(snapshot['files'])} file entries; "
          f"hashes {snapshot['hashes']}; read failures {len(snapshot['errors'])}")
    for rule in snapshot["filters"]:
        print(f"  hidden {rule['hidden_entries']}: {rule['section']} {rule['pattern']}; {rule['reason']}")
    # Keep the evidence even when reads failed. The host records this as an
    # incomplete measurement and refuses to call the footprint run a pass.
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
