"""Install manual-test probe consumers after installer verification: requests only missing targets
so existing install reasons stay intact, and cleanup removes only unchanged automatic additions
proven by this probe after product uninstall.
"""

import json
import re
import shlex

import atomic_file
import guest_profiles
from footprint_collect import (parse_autoremove, parse_dnf_reasons, parse_packages, parse_pacman_packages,
                                parse_rpm_packages, RpmFootprintBackend)


class DpkgProbeBackend:
    def inventory(self, guest):
        return parse_packages(guest.output(
            "dpkg-query -W -f='${binary:Package}\\t${Version}\\t${db:Status-Status}\\t${db:Status-Want}\\t${db:Status-Eflag}\\n'"))

    def installed(self, guest):
        packages = self.inventory(guest)
        return {name.split(":", 1)[0] for name, record in packages.items() if record["state"] == "installed"}

    def install(self, guest, targets):
        guest.run("portal-prerequisites", guest_profiles.apt_install_retrying_stale_index(
            *targets, options="-o DPkg::Lock::Timeout=600 -o Acquire::Retries=5"), sudo=True)
        guest.run("portal-prerequisites-marks", "apt-mark auto " + shlex.join(targets), sudo=True)

    def reasons(self, guest, packages):
        return (resolve_names(guest.output("apt-mark showauto"), packages),
                resolve_names(guest.output("apt-mark showhold"), packages))

    def simulate(self, guest, targets, packages):
        output = guest.privileged_output("LC_ALL=C apt-get -s -o DPkg::Lock::Timeout=600 "
                                         "--no-auto-remove purge -- " + shlex.join(targets), timeout=600)
        if any(line.startswith(("Inst ", "Conf ")) for line in output.splitlines()):
            raise ValueError("probe cleanup simulation would install or configure packages")
        return set(parse_autoremove(output, packages)), output

    def remove(self, guest, targets):
        guest.run("probe-prerequisites-purge", "DEBIAN_FRONTEND=noninteractive apt-get "
                  "-o DPkg::Lock::Timeout=600 --yes --no-auto-remove purge -- " + shlex.join(targets), sudo=True)


class PacmanProbeBackend:
    def inventory(self, guest):
        return parse_pacman_packages(guest.output("LC_ALL=C pacman --color never -Q"))

    def installed(self, guest):
        return set(self.inventory(guest))

    def install(self, guest, targets):
        guest.run("portal-prerequisites", "LC_ALL=C pacman --color never -Syu --needed --noconfirm "
                  + shlex.join(targets), sudo=True)
        guest.run("portal-prerequisites-marks", "LC_ALL=C pacman --color never -D --asdeps -- "
                  + shlex.join(targets), sudo=True)

    def reasons(self, guest, packages):
        automatic = resolve_names(guest.output("LC_ALL=C pacman --color never -Qqd"), packages)
        held = set(guest.output("LC_ALL=C pacman-conf HoldPkg").split())
        return automatic, held

    def simulate(self, guest, targets, packages):
        output = guest.privileged_output("LC_ALL=C pacman --color never -R --print --print-format '%n' "
                                         "--noconfirm -- " + shlex.join(targets), timeout=600)
        return resolve_names(output, packages), output

    def remove(self, guest, targets):
        guest.run("probe-prerequisites-purge", "LC_ALL=C pacman --color never -Rn --noconfirm -- "
                  + shlex.join(targets), sudo=True)


class RpmProbeBackend:
    def inventory(self, guest):
        return parse_rpm_packages(guest.output(
            "LC_ALL=C rpm -qa --qf '%{NAME}\\t%{EPOCHNUM}:%{VERSION}-%{RELEASE}.%{ARCH}\\n'"))

    def installed(self, guest):
        return set(self.inventory(guest))

    def install(self, guest, targets):
        guest.run("portal-prerequisites", "LC_ALL=C dnf --assumeyes install " + shlex.join(targets), sudo=True)
        guest.run("portal-prerequisites-marks", "LC_ALL=C dnf --assumeyes mark dependency " + shlex.join(targets), sudo=True)

    def reasons(self, guest, packages):
        # As root dnf logs to /var/log; as the account it would leave its
        # own ~/.local/state/dnf5.log in the measured home.
        reasons = parse_dnf_reasons(guest.privileged_output("LC_ALL=C dnf -q -C repoquery --installed --qf '%{name} %{reason}\\n'"), packages)
        automatic = {name for name, reason in reasons.items() if reason in RpmFootprintBackend.AUTOMATIC_REASONS}
        # dnf5's built-in versionlock is the native hold; a locked name is held.
        locks = guest.privileged_output("LC_ALL=C dnf -q -C versionlock list")
        held = {name for name in packages if re.search(r"(?m)^Package name:[ \t]*" + re.escape(name) + r"[ \t]*$", locks)}
        return automatic, held

    def simulate(self, guest, targets, packages):
        output = guest.privileged_output("LC_ALL=C dnf -C --assumeno remove --setopt=clean_requirements_on_remove=False "
                                         + shlex.join(targets) + " || test $? -eq 1", timeout=600)
        return set(parse_dnf_removals(output, packages)), output

    def remove(self, guest, targets):
        guest.run("probe-prerequisites-purge", "LC_ALL=C dnf -C --assumeyes remove --setopt=clean_requirements_on_remove=False "
                  + shlex.join(targets), sudo=True)


def parse_dnf_removals(output, packages):
    """Names under dnf's Removing heading in a refused (--assumeno) transaction."""
    names, removing = [], False
    for line in output.splitlines():
        if re.match(r"^\S", line):
            removing = line.strip().rstrip(":") in ("Removing", "Removing dependent packages", "Removing unused dependencies")
            continue
        fields = line.split()
        if removing and fields:
            if fields[0] not in packages:
                raise ValueError("dnf proposed removing an unknown package: " + repr(fields[0]))
            names.append(fields[0])
    return names


BACKENDS = {"dpkg": DpkgProbeBackend(), "pacman": PacmanProbeBackend(), "rpm": RpmProbeBackend()}
AUTOMATIC_MARKS = {"dpkg": "apt_auto", "pacman": "pacman_dependencies", "rpm": "dnf_reasons"}


def automatic_marks(snapshot, backend):
    marks = snapshot.get(AUTOMATIC_MARKS[backend]) or {}
    if backend == "rpm":
        return {name: reason in RpmFootprintBackend.AUTOMATIC_REASONS for name, reason in marks.items()}
    return marks


def resolve_names(output, packages):
    names = set()
    for name in output.splitlines():
        matches = [key for key in packages if key == name or key.split(":", 1)[0] == name]
        if len(matches) != 1 or not re.fullmatch(r"[A-Za-z0-9@._+:-]+", name):
            raise ValueError("probe package name has no unique native record: " + repr(name))
        names.add(matches[0])
    return names


def package_snapshot(snapshot):
    return {key: snapshot.get(key) for key in
            ("label", "complete", "errors", "guest_profile", "coverage", "packages",
             "apt_auto", "pacman_dependencies", "dnf_reasons")}


def cleanup_targets(profile, baseline, before, installed, record, current, automatic, held):
    for data, label in ((baseline, "before-dependencies"), (before, "after-dependencies"),
                        (installed, "after-probe-prerequisites")):
        if (data.get("complete") is not True or data.get("errors") or data.get("label") != label
                or data.get("guest_profile") != profile.name
                or not isinstance(data.get("coverage"), dict)
                or (data.get("coverage") or {}).get("package_backend", "dpkg") != profile.package_backend
                or not isinstance(data.get("packages"), dict)):
            raise ValueError("probe cleanup requires complete matching transaction snapshots")
    if not baseline["coverage"] == before["coverage"] == installed["coverage"]:
        raise ValueError("probe transaction snapshots use different collection policies")
    added = set(record["added"])
    if added != set(record["installed_after"]) - set(record["installed_before"]):
        raise ValueError("probe additions disagree with the recorded transaction")
    # Unqualified probe requests must identify one architecture, and must not
    # have existed in either the stock baseline or the installer inventory.
    targets = []
    marks = automatic_marks(installed, profile.package_backend)
    for name in sorted(added):
        if not re.fullmatch(r"[A-Za-z0-9@._+:-]+", name):
            raise ValueError("invalid recorded probe package name")
        if any(key.split(":", 1)[0] == name for data in (baseline, before) for key in data["packages"]):
            raise ValueError("recorded probe package existed before its transaction: " + name)
        matches = [key for key in installed["packages"] if key.split(":", 1)[0] == name]
        if len(matches) != 1:
            raise ValueError("probe addition has no unique captured package: " + name)
        key = matches[0]
        captured = installed["packages"][key]
        if (captured.get("state") != "installed" or marks.get(key, marks.get(name)) is not True
                or (profile.package_backend == "dpkg" and
                    (captured.get("wanted") != "install" or captured.get("error") != "ok"))):
            raise ValueError("probe addition was not captured as an automatic installed package: " + key)
        if key not in current:
            continue  # Product uninstall may already have removed a probe dependency.
        if (current[key] != captured or key not in automatic or key in held or name in held
                or any(other != key and other.split(":", 1)[0] == name for other in current)):
            raise ValueError("probe addition changed version, state, mark or hold: " + key)
        targets.append(key)
    return targets


def cleanup(guest, profile, baseline, before, installed):
    backend = BACKENDS[profile.package_backend]
    record = json.loads((guest.machine.artifacts / "probe-prerequisites.json").read_text())
    current = backend.inventory(guest)
    automatic, held = backend.reasons(guest, current)
    targets = cleanup_targets(profile, baseline, before, installed, record, current, automatic, held)
    result = {"targets": targets, "packages": {key: current[key] for key in targets}, "removed": []}
    path = guest.machine.artifacts / "probe-prerequisites-cleanup.json"
    atomic_file.write_text(path, json.dumps(result, indent=2) + "\n")
    if not targets:
        return
    selected, simulation = backend.simulate(guest, targets, current)
    atomic_file.write_text(guest.machine.artifacts / "probe-prerequisites-purge-simulation.log", simulation)
    if selected != set(targets):
        raise ValueError("probe cleanup simulation selected packages outside the exact recorded targets")
    latest = backend.inventory(guest)
    automatic, held = backend.reasons(guest, latest)
    if latest != current or cleanup_targets(profile, baseline, before, installed, record, latest, automatic, held) != targets:
        raise ValueError("guest packages changed during probe cleanup simulation")
    backend.remove(guest, targets)
    remaining = backend.inventory(guest)
    if remaining != {key: value for key, value in current.items() if key not in targets}:
        raise ValueError("probe cleanup did not remove exactly its recorded additions")
    remaining_auto, remaining_held = backend.reasons(guest, remaining)
    if remaining_auto != automatic - set(targets) or remaining_held != held:
        raise ValueError("probe cleanup changed other packages' automatic marks or holds")
    result["removed"] = targets
    atomic_file.write_text(path, json.dumps(result, indent=2) + "\n")


def prepare(guest, profile):
    try:
        backend = BACKENDS[profile.package_backend]
    except KeyError:
        raise ValueError(f"unsupported probe package backend: {profile.package_backend!r}") from None
    before = backend.installed(guest)
    targets = sorted(set(profile.probe_packages) - before)
    if targets:
        backend.install(guest, targets)
    after = backend.installed(guest)
    atomic_file.write_text(guest.machine.artifacts / "probe-prerequisites.json", json.dumps({
        "installed_before": sorted(before), "requested": targets,
        "added": sorted(after - before), "installed_after": sorted(after),
    }, indent=2) + "\n")
    missing = set(profile.probe_packages) - after
    if missing:
        raise ValueError("probe prerequisites remain absent: " + ", ".join(sorted(missing)))
