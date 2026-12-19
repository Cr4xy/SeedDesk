"""Scratch systemd defaults and ordering graph for the installed host package."""
from pathlib import Path
import re
import atomic_file

# Default target ordering is explicit here; services and sockets receive
# their systemd default edges in ordering_cycle, and systemd verifies the same
# scratch tree independently when the profile provides its verifier.
BASE = {
    "sysinit.target": "[Unit]\nDefaultDependencies=no\nConflicts=shutdown.target\nBefore=shutdown.target\n",
    "sockets.target": "[Unit]\nDefaultDependencies=no\n",
    "basic.target": "[Unit]\nDefaultDependencies=no\nRequires=sysinit.target\nWants=sockets.target\nAfter=sysinit.target sockets.target\n",
    "local-fs.target": "[Unit]\nDefaultDependencies=no\nBefore=sysinit.target\n",
    "shutdown.target": "[Unit]\nDefaultDependencies=no\n",
    "systemd-tmpfiles-setup.service": "[Unit]\nDefaultDependencies=no\nAfter=local-fs.target\nBefore=sysinit.target\n[Service]\nType=oneshot\nExecStart=/fixture/true\n",
}


def values(body, section, key):
    selected = False
    result = []
    for line in body.splitlines():
        if line.startswith("["):
            selected = line == f"[{section}]"
        elif selected and line.startswith(key + "="):
            value = line.split("=", 1)[1]
            if value:
                result.extend(value.split())
            else:
                result.clear()
    return result


def units_for(files):
    units = dict(BASE)
    drop_ins = []
    for path, body in files:
        relative = path.removeprefix("usr/lib/systemd/system/")
        if relative == path:
            continue
        if ".d/" in relative:
            drop_ins.append((relative.split(".d/", 1)[0], body))
        elif relative.endswith((".service", ".socket", ".target")):
            units[relative] = body
    for name, body in drop_ins:
        units[name] = units.get(name, "[Unit]\n[Service]\nExecStart=/fixture/true\n") + body
    # External system services are neutral prerequisites, not host installation
    # dependencies under test. Their early-boot personalities have no defaults.
    references = {dependency for body in units.values() for key in ("After", "Before", "Wants", "Requires")
                  for dependency in values(body, "Unit", key)}
    for name in references - units.keys():
        if "@" in name:
            template = name.split("@", 1)[0] + "@." + name.rsplit(".", 1)[1]
            if template in units:
                # A declared instance has the installed template's settings.
                # An empty external-unit stand-in would hide socket listeners
                # and ask systemd to verify a unit that will never be installed.
                units[name] = units[template]
                continue
        units[name] = "[Unit]\nDefaultDependencies=no\n" + (
            "[Service]\nType=oneshot\nExecStart=/fixture/true\n" if name.endswith(".service") else "")
    return units


def ordering_cycle(units):
    edges = {name: set() for name in units}
    def before(first, second):
        edges.setdefault(first, set()).add(second)
        edges.setdefault(second, set())
    for name, body in units.items():
        defaults = values(body, "Unit", "DefaultDependencies") != ["no"]
        for dependency in values(body, "Unit", "After"):
            before(dependency, name)
        for dependency in values(body, "Unit", "Before"):
            before(name, dependency)
        if defaults and name.endswith(".service"):
            before("sysinit.target", name)
            before("basic.target", name)
            before(name, "shutdown.target")
        if defaults and name.endswith(".socket"):
            before("sysinit.target", name)
            before(name, "sockets.target")
            before(name, "shutdown.target")
        if defaults and name.endswith(".target"):
            for dependency in values(body, "Unit", "Requires") + values(body, "Unit", "Wants"):
                before(dependency, name)
    visiting = []
    finished = set()
    def visit(name):
        if name in visiting:
            return visiting[visiting.index(name):] + [name]
        if name in finished:
            return None
        visiting.append(name)
        for next_name in sorted(edges[name]):
            found = visit(next_name)
            if found:
                return found
        visiting.pop()
        finished.add(name)
        return None
    for name in sorted(edges):
        found = visit(name)
        if found:
            return found
    return None


def stage(root, units):
    directory = root / "usr/lib/systemd/system"
    directory.mkdir(parents=True)
    executable = root / "fixture/true"
    executable.parent.mkdir()
    atomic_file.write_text(executable, "#!/bin/sh\nexit 0\n")
    executable.chmod(0o755)
    for name, body in units.items():
        # Only executable availability is stubbed; all unit ordering,
        # Requires/Wants, default dependencies and resource properties survive.
        body = re.sub(r"(?m)^(Exec(?:Start|Stop|Reload)[^=]*=).*$", r"\1/fixture/true", body)
        atomic_file.write_text(directory / name, body)
    return directory
