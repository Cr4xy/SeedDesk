"""Root setup reads only the selected declarative bootstrap policy."""
import json
from pathlib import Path
import re
import shlex


def identity(text):
    result = {}
    for line in text.splitlines():
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        key, separator, raw = line.partition("=")
        if not separator or key not in {"ID", "ID_LIKE", "VERSION_ID", "UBUNTU_CODENAME"}:
            continue
        if key in result:
            raise ValueError("the host distribution record is unreadable")
        values = shlex.split(raw, comments=True)
        if len(values) > 1:
            raise ValueError("the host distribution record has an invalid value")
        result[key] = values[0] if values else ""
    return result


def matches(rule, host):
    return (host.get("ID") == rule["id"]
            and ("version_id" not in rule or host.get("VERSION_ID") == rule["version_id"])
            and ("version_id_prefix" not in rule or host.get("VERSION_ID", "").split(".")[0] == rule["version_id_prefix"])
            and ("id_like" not in rule or rule["id_like"] in host.get("ID_LIKE", "").split())
            and ("ubuntu_codename" not in rule or host.get("UBUNTU_CODENAME") == rule["ubuntu_codename"]))


def member(rule, host):
    return host.get("ID") == rule["id"] and ("id_like" not in rule or rule["id_like"] in host.get("ID_LIKE", "").split())


RELEASE_FROM = {"version_id": "VERSION_ID", "ubuntu_codename": "UBUNTU_CODENAME"}


def select(document, host):
    if document.get("schema") != 3:
        raise ValueError("root setup needs the declared host profiles")
    # Family membership is exact; a release the family does not declare is
    # accepted only when the family can name it. The account side has already
    # asked that release's repositories for every needed package.
    families = [(profile, rule) for profile in document["profiles"] for rule in profile["family"] if member(rule, host)]
    if len(families) != 1 or families[0][0]["backend"] not in ("dpkg", "pacman", "dnf"):
        raise ValueError("the host needs exactly one supported package profile")
    profile, rule = families[0]
    releases = [release for release in profile["releases"] if any(matches(match, host) for match in release["matches"])]
    if len(releases) > 1 or (not releases and not host.get(RELEASE_FROM.get(rule.get("release_from"), ""), "")):
        raise ValueError("the host needs exactly one supported package profile")
    mappings = {**profile["packages"], **(releases[0].get("packages", {}) if releases else {})}
    names = []
    # The account setup-controller build runs before the host package claims are
    # installed; its third-party notice export (and toolchain lookup) uses curl.
    for need in ("rust-toolchain", "native-build-tools", "source-downloads"):
        mapping = mappings[need]
        if isinstance(mapping.get("not_applicable"), str) and mapping["not_applicable"]:
            continue
        if isinstance(mapping.get("gap"), str):
            raise ValueError(f"the host profile cannot provide {need}: {mapping['gap']}")
        name = mapping.get("name")
        if not isinstance(name, str) or re.fullmatch(r"[a-zA-Z0-9_@+][a-zA-Z0-9+._@-]*", name) is None:
            raise ValueError("the native bootstrap policy is unavailable")
        names.append(name)
    return profile["backend"], sorted(set(names))


def load(directory):
    path = Path("/etc/os-release")
    if not path.exists() and not path.is_symlink():
        path = Path("/usr/lib/os-release")
    return select(json.loads((directory / "requirements.json").read_bytes()), identity(path.read_text()))
