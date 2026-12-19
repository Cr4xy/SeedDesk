"""Source declarations shared by host-package assembly and classification."""
import json
from contextvars import ContextVar
from dataclasses import replace
from functools import wraps
from pathlib import Path
import re

_PAYLOAD_MODES = ContextVar("host_package_payload_modes", default=None)
_PAYLOAD_ACCESS = ContextVar("host_package_payload_access", default=None)
# Read or read-and-execute only: an account never gains write access to an
# installed root file. Each grant needs a mode with no group or other access.
ACCESS_PERMISSIONS = ("r--", "r-x")
GRANT_MODE = 0o700


def collect_payload_modes(assemble):
    """Carry modes and access grants from declarations into claims without a second file list."""
    @wraps(assemble)
    def collect(*args, **kwargs):
        modes, access = {}, {}
        tokens = _PAYLOAD_MODES.set(modes), _PAYLOAD_ACCESS.set(access)
        try:
            claims = assemble(*args, **kwargs)
        finally:
            _PAYLOAD_ACCESS.reset(tokens[1])
            _PAYLOAD_MODES.reset(tokens[0])
        return tuple(replace(claim,
                             file_modes=tuple((path, mode) for path, mode in modes.items() if path in dict(claim.files)),
                             file_access=tuple((path, *grant) for path, grant in access.items() if path in dict(claim.files)))
                     for claim in claims)
    return collect


def collected_access(files) -> tuple[tuple[str, int, str], ...]:
    """The grants read so far for these payload files, for their claim's install hook."""
    access = _PAYLOAD_ACCESS.get()
    if access is None:
        raise ValueError("host package access grants are collected only during claim assembly")
    paths = dict(files)
    return tuple((path, *grant) for path, grant in access.items() if path in paths)


class PythonPackageSources:
    """A repository file, or every Python file beneath a repository directory.

    Keep constructor arguments literal: the standing-source walk reads this
    declaration from the committed recipe without executing checkout code.
    """
    def __init__(self, source: str):
        path = Path(source)
        if path.is_absolute() or ".." in path.parts or not path.parts or path.parts[0] != "root":
            raise ValueError("unsafe Python package source")
        self.source = path

    def read(self, root: Path) -> tuple[tuple[Path, str], ...]:
        source = root / self.source
        paths = (source,) if source.is_file() else tuple(sorted(source.rglob("*.py")))
        if not paths or any(not path.is_file() or path.suffix != ".py" for path in paths):
            raise ValueError("Python package sources are absent or invalid")
        return tuple((path.relative_to(root), path.read_text()) for path in paths)


class HostPackageSources:
    """Installed text and Python, declared once for assembly and the source walk.

    A version-1 manifest contains ordered ``files`` with repository ``source``,
    installed ``path`` and a boolean ``root``. Repeated destinations concatenate
    fragments, which also keeps the maintainer scripts' existing fixture API.
    Only the console entry runs after the account credential drop. Templates
    substitute named, already-encoded account/policy values, never source code.
    An optional ``desktop_account_access`` grants the desktop account, whose
    numeric ``DESKTOP_UID`` the caller supplies, access to a root-only 0700 file.
    Keep the constructor's manifest path literal.
    """
    def __init__(self, source: str):
        self.source = self.relative(source)
        if self.source.parts[0] != "root":
            raise ValueError("privileged package declarations must stay inside root/")

    @staticmethod
    def relative(source: str) -> Path:
        if not isinstance(source, str):
            raise ValueError("unsafe host package source or destination")
        path = Path(source)
        if (not source or path.is_absolute()
                or any(part in ("", ".", "..") for part in source.split("/"))
                or "\\" in source or "\0" in source):
            raise ValueError("unsafe host package source or destination")
        return path

    def declarations(self, root: Path) -> tuple[dict, ...]:
        document = json.loads((root / self.source).read_text())
        if (not isinstance(document, dict) or set(document) != {"version", "files"}
                or type(document["version"]) is not int or document["version"] != 1
                or not isinstance(document["files"], list) or not document["files"]):
            raise ValueError("unsupported host package source manifest")
        for item in document["files"]:
            if (not isinstance(item, dict) or not {"source", "path", "root"} <= set(item)
                    or set(item) - {"source", "path", "root", "template", "mode", "desktop_account_access"}
                    or type(item["root"]) is not bool or type(item.get("template", True)) is not bool):
                raise ValueError("invalid host package source declaration")
            if type(item.get("mode", 0o644)) is not int or item.get("mode", 0o644) not in (0o644, 0o755, GRANT_MODE):
                raise ValueError("host package source mode must be 0644, 0755 or 0700")
            if "desktop_account_access" in item or item.get("mode") == GRANT_MODE:
                if (item.get("mode") != GRANT_MODE or item.get("desktop_account_access") not in ACCESS_PERMISSIONS
                        or not item["root"]):
                    raise ValueError("a desktop account grant needs a root file with mode 0700 and read or "
                                     "read-and-execute access, and mode 0700 needs that grant")
            self.relative(item["source"])
            if not item["source"].startswith("root/"):
                raise ValueError("privileged package sources must stay inside root/")
            self.relative(item["path"])
        return tuple(document["files"])

    def read(self, root: Path, **values: str) -> tuple[tuple[str, str], ...]:
        result: dict[str, str] = {}
        for item in self.declarations(root):
            # Only a validated decimal UID may enter a destination, so the
            # package can extend just the installed account's user manager.
            if "__DESKTOP_UID__" in item["path"] or "desktop_account_access" in item:
                uid = values.get("DESKTOP_UID")
                if not isinstance(uid, str) or not uid.isascii() or not uid.isdigit() or not 0 < int(uid) < 2**32 - 1:
                    raise ValueError("a desktop account installation needs the account's numeric DESKTOP_UID")
                item = {**item, "path": item["path"].replace("__DESKTOP_UID__", str(int(uid)))}
            modes = _PAYLOAD_MODES.get()
            if modes is not None and "mode" in item:
                if item["path"] in modes and modes[item["path"]] != item["mode"]:
                    raise ValueError("host package fragments disagree on their installed mode")
                modes[item["path"]] = item["mode"]
            if "desktop_account_access" in item:
                grant = (int(uid), item["desktop_account_access"])
                access = _PAYLOAD_ACCESS.get()
                if access is not None:
                    if access.setdefault(item["path"], grant) != grant:
                        raise ValueError("host package fragments disagree on their desktop account grant")
            text = (root / item["source"]).read_text()
            for name, value in values.items() if item.get("template", True) else ():
                if not isinstance(value, str):
                    raise ValueError("host package template values must be encoded text")
                text = text.replace("__" + name + "__", value)
            if item.get("template", True) and re.search(r"__[A-Z][A-Z_]+__", text):
                raise ValueError("host package template is missing a value")
            result[item["path"]] = result.get(item["path"], "") + text
        return tuple(result.items())
