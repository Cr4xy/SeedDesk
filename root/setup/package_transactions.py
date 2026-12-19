"""Fixed privileged native transactions; archive assembly runs as the account."""
from __future__ import annotations
import fnmatch
import os
from pathlib import Path
import re
import signal
import subprocess
import sys
import tarfile
from contextlib import contextmanager
from typing import Sequence

class RequirementsError(ValueError): pass
PROBE_TIMEOUT_SECONDS = 60
CLAIMS = {"install":"seeddesk-host-install", "development":"seeddesk-host-development"}
PACKAGE_NAME = re.compile(r"[a-z0-9][a-z0-9+.-]*\Z")
PACKAGE_VERSION = re.compile(r"[0-9][a-zA-Z0-9.+:~\-]*\Z")
PACMAN_VERSION = re.compile(r"[a-zA-Z0-9][a-zA-Z0-9.+:_~^\-]*\Z")
PACMAN_NAME = re.compile(r"[a-zA-Z0-9_@+][a-zA-Z0-9+._@-]*\Z")
RPM_NAME = re.compile(r"[A-Za-z0-9_][A-Za-z0-9._+-]*\Z")
RPM_VERSION = re.compile(r"(?:[0-9]+:)?[A-Za-z0-9][A-Za-z0-9._+~^]*(?:-[A-Za-z0-9][A-Za-z0-9._+~^]*)?\Z")
# pacman downloads through libcurl, which reads only these proxy settings
# (never an upper-case HTTP_PROXY). They are the one part of the invoking
# environment a package transaction needs; nothing else reaches it.
DOWNLOAD_PROXY_VARIABLES = ("http_proxy", "https_proxy", "HTTPS_PROXY", "ftp_proxy", "FTP_PROXY",
                            "all_proxy", "ALL_PROXY", "no_proxy", "NO_PROXY")

class PackageTransaction:
    interrupted: bool = False

    def interrupt(self, _signal, _frame):
        self.interrupted = True

    def run(self, command, **kwargs):
        if self.interrupted:
            raise KeyboardInterrupt
        try:
            kwargs.setdefault("env", {"PATH": "/usr/bin:/bin", "LC_ALL": "C"})
            kwargs.setdefault("cwd", "/")
            kwargs["close_fds"] = True
            return subprocess.run(command, **kwargs)
        finally:
            # Let the active child handle the signal and finish its cleanup,
            # then stop before starting another transaction step.
            if self.interrupted:
                raise KeyboardInterrupt

@contextmanager
def package_transaction():
    """Let the native child finish or handle Ctrl-C without Python killing it.

    A caught handler is reset on exec. SIG_IGN would instead be inherited
    by the package manager, preventing its own interrupt handling.
    """
    transaction = PackageTransaction()
    previous = signal.signal(signal.SIGINT, transaction.interrupt)
    try:
        yield transaction
    finally:
        signal.signal(signal.SIGINT, previous)

class DpkgBackend:
    query_tool = "/usr/bin/dpkg-query"
    def valid_name(self, name):
        return PACKAGE_NAME.fullmatch(name) is not None
    def valid_version(self, version):
        return PACKAGE_VERSION.fullmatch(version) is not None
    id = "dpkg"
    def package_snapshot(self):
        versions = subprocess.run(
            [self.query_tool, "-W", "-f=${Package}\t${db:Status-Abbrev}\t${Version}\n"],
            check=True, capture_output=True, text=True, timeout=PROBE_TIMEOUT_SECONDS, env=self.comparison_environment, cwd="/")
        marks = subprocess.run(["apt-mark", "showauto"], check=True, capture_output=True,
                               text=True, timeout=PROBE_TIMEOUT_SECONDS, env=self.comparison_environment, cwd="/")
        automatic = set(marks.stdout.splitlines())
        # Ambiguous architecture-qualified marks and duplicate multiarch names
        # remain installed; a bare name must identify exactly one package.
        qualified = {name.split(":", 1)[0] for name in automatic if ":" in name}
        result, duplicates = {}, set()
        for line in versions.stdout.splitlines():
            fields = line.split("\t")
            if len(fields) != 3 or not self.valid_name(fields[0]) or len(fields[1]) != 3:
                raise RequirementsError("dpkg-query returned an invalid dependency snapshot")
            name, status, version = fields
            if status[1] == "n":
                continue
            if not self.valid_version(version):
                raise RequirementsError("dpkg-query returned an invalid dependency version")
            if name in result:
                duplicates.add(name)
            result[name] = (version, status[1:] == "i " and name in automatic and name not in qualified)
        for name in duplicates:
            result[name] = (result[name][0], False)
        return result

    native_package_format = ".deb"
    comparison_environment = {"PATH":"/usr/bin:/bin", "LC_ALL":"C"}
    def owner_command(self, path: str) -> list[str]:
        return ["/usr/bin/dpkg-query", "-S", path]
    def owners(self, output: str, path: str) -> set[str]:
        return {line.partition(": ")[0].partition(":")[0] for line in output.splitlines()
                if line.partition(": ")[2] == path}
    def install_sequence(self, archives: Sequence[str]) -> tuple[tuple[str, ...], ...]:
        if not archives:
            return ()
        return (("apt-get", "-o", "DPkg::Lock::Timeout=600", "update"),
                ("apt-get", "-o", "DPkg::Lock::Timeout=600", "install", "--yes", "--no-remove", "--allow-downgrades", "--reinstall", *archives))

    def install_directory(self, directory: Path, *, upgrade_completed: bool = False) -> None:
        archives = ["./" + name + self.native_package_format for name in CLAIMS.values() if (directory / (name + self.native_package_format)).is_file()]
        if archives:
            print("Installing SeedDesk's apt package claims…", flush=True)
        with package_transaction() as transaction:
            for command in self.install_sequence(archives):
                transaction.run(command, check=True, cwd=directory)

    def bootstrap_native(self, names: Sequence[str]) -> bool:
        missing = []
        for package in names:
            probe = subprocess.run(["dpkg-query", "-W", "-f=${Status}", package],
                                   capture_output=True, text=True, check=False,
                                   env=self.comparison_environment)
            if probe.returncode != 0 or probe.stdout.strip() != "install ok installed":
                missing.append(package)
        if missing:
            with package_transaction() as transaction:
                transaction.run(["apt-get", "-o", "DPkg::Lock::Timeout=600", "update"], check=True)
                transaction.run(["apt-get", "-o", "DPkg::Lock::Timeout=600", "install", "--yes",
                                "--no-remove", "--mark-auto", *missing], check=True)
        return False

class PacmanBackend:
    id = "pacman"
    def package_snapshot(self):
        versions = self.query_result(self.probe([self.query_tool, "-Q"]), [], False)
        reasons = self.installed_reasons()
        if set(versions) != set(reasons):
            raise RequirementsError("pacman's dependency snapshot changed during inspection")
        return {name: (version, not reasons[name]) for name, version in versions.items()}

    query_tool = "/usr/bin/pacman"
    native_package_format = ".pkg.tar.xz"
    comparison_environment = {"PATH":"/usr/bin:/bin", "LC_ALL":"C"}
    def owner_command(self, path: str) -> list[str]:
        return [self.query_tool, "-Qqo", "--", path]
    def owners(self, output: str, path: str) -> set[str]:
        return set(output.splitlines())
    def valid_name(self, name: str) -> bool:
        return PACMAN_NAME.fullmatch(name) is not None

    def valid_version(self, version):
        return PACMAN_VERSION.fullmatch(version) is not None

    def diagnostics(self, stderr: str) -> list[str]:
        # Only the documented parser's unknown-directive warning is harmless.
        warning = r"warning: config file .+, line [0-9]+: directive '[^']+' in section '[^']+' not recognized\."
        return [line for line in stderr.splitlines() if re.fullmatch(warning, line) is None]

    def install_sequence(self, archives: Sequence[str]) -> tuple[tuple[str, ...], ...]:
        if not archives:
            return ()
        return ((self.query_tool, "-Syu"), (self.query_tool, "-U", "--", *archives))

    def probe(self, command, *, absent_ok=False):
        result = subprocess.run(command, capture_output=True, text=True, check=False,
                                timeout=PROBE_TIMEOUT_SECONDS, env=self.comparison_environment, cwd="/")
        errors = self.diagnostics(result.stderr or "")
        targets = command[command.index("--") + 1:] if "--" in command else []
        expected = {f"error: package '{name}' was not found" for name in targets}
        if (result.returncode not in ((0, 1) if absent_ok else (0,))
                or (result.returncode == 0 and errors)
                or (result.returncode == 1 and (any(line not in expected for line in errors) or (targets and not errors)))):
            raise RequirementsError(f"{command[0]} could not read package policy: {result.stderr.strip()}")
        return result

    def ignored_packages(self, names, *, include_hold=False):
        """Ask pacman's parser so includes, repeated directives and globs agree."""
        patterns = self.probe(["/usr/bin/pacman-conf", "IgnorePkg"]).stdout.split()
        if include_hold:
            patterns += self.probe(["/usr/bin/pacman-conf", "HoldPkg"]).stdout.split()
        groups = self.probe(["/usr/bin/pacman-conf", "IgnoreGroup"]).stdout.split()
        ignored = {name for name in names if any(fnmatch.fnmatchcase(name, pattern) for pattern in patterns)}
        if groups:
            membership = self.probe([self.query_tool, "-Qg"], absent_ok=True).stdout
            for line in membership.splitlines():
                fields = line.split()
                if len(fields) != 2:
                    raise RequirementsError("pacman returned malformed group membership")
                group, name = fields
                if name in names and any(fnmatch.fnmatchcase(group, pattern) for pattern in groups):
                    ignored.add(name)
        return ignored

    def query_result(self, result: subprocess.CompletedProcess, names: Sequence[str], key_order: bool) -> dict[str, str]:
        errors = self.diagnostics(result.stderr or "")
        if result.returncode == 1:
            # LC_ALL=C is part of the command contract. Unknown packages are
            # the only status-1 reply that may establish package absence.
            expected = {f"error: package '{name}' was not found" for name in names}
            if not errors or any(line not in expected for line in errors):
                raise self.query_failure(result)
        elif result.returncode != 0 or errors:
            raise self.query_failure(result)
        found = {}
        for line in result.stdout.splitlines():
            fields = line.split()
            if len(fields) != 2 or not self.valid_name(fields[0]) or not self.valid_version(fields[1]):
                raise RequirementsError(f"{self.query_tool} returned an invalid installed-package line: {line!r}")
            name, version = fields
            if f"error: package '{name}' was not found" in errors:
                raise RequirementsError(f"{self.query_tool} reported package {name!r} both installed and absent")
            if name in found and found[name] != version:
                raise RequirementsError(f"{self.query_tool} contradicted installed package {name!r}")
            found[name] = version
        return found


    def query_failure(self, result):
        return RequirementsError(f"pacman could not inspect packages: {result.stderr}")

    def installed_reasons(self):
        reasons = {}
        for option, explicit in (("-Qqe", True), ("-Qqd", False)):
            for name in self.probe([self.query_tool, option], absent_ok=True).stdout.splitlines():
                if not self.valid_name(name) or name in reasons:
                    raise RequirementsError("pacman returned malformed install reasons")
                reasons[name] = explicit
        return reasons

    def restore_reasons(self, before, after):
        with package_transaction() as transaction:
            for explicit, option in ((False, "--asdeps"), (True, "--asexplicit")):
                changed = [name for name, was_explicit in before.items()
                           if was_explicit == explicit and name in after and after[name] != explicit]
                for offset in range(0, len(changed), 128):
                    transaction.run([self.query_tool, "-D", option, "--", *changed[offset:offset + 128]],
                                   check=True, env=self.comparison_environment, cwd="/")

    def transaction_environment(self):
        environment = dict(self.comparison_environment)
        environment.update({name: os.environ[name] for name in DOWNLOAD_PROXY_VARIABLES if name in os.environ})
        return environment

    def run_transaction(self, commands, before):
        try:
            with package_transaction() as transaction:
                for command in commands:
                    transaction.run(command, check=True, env=self.transaction_environment(), cwd="/")
        except BaseException as original:
            try:
                self.restore_reasons(before, self.installed_reasons())
            except BaseException as restoration:
                print(f"SeedDesk warning: package reasons could not be restored after the failed transaction: {restoration}", file=sys.stderr)
                original.add_note(f"Package reason restoration also failed: {restoration}")
            raise
        else:
            self.restore_reasons(before, self.installed_reasons())

    def repository_packages(self):
        repository = set(self.probe([self.query_tool, "-Qqn"], absent_ok=True).stdout.splitlines())
        if not all(self.valid_name(name) for name in repository):
            raise RequirementsError("pacman returned malformed repository package names")
        return repository

    def refuse_ignored_upgrade(self, blocked):
        if blocked:
            raise RequirementsError(
                "A complete Arch upgrade cannot keep ignored packages: " + ", ".join(sorted(blocked))
                + ". Review IgnorePkg/IgnoreGroup in pacman's configuration, complete sudo pacman -Syu, "
                "then run the dependency installer again. SeedDesk never overrides these holds.")

    def bootstrap_native(self, names: Sequence[str]) -> bool:
        before = self.installed_reasons()
        missing = [name for name in names if name not in before]
        if not missing:
            return False
        repository = self.repository_packages()
        blocked = self.ignored_packages(list(before)).intersection(repository).difference(CLAIMS.values())
        blocked.update(self.ignored_packages(missing, include_hold=True))
        self.refuse_ignored_upgrade(blocked)
        self.run_transaction(([self.query_tool, "-Syu", "--asdeps", "--needed", "--", *missing],), before)
        return True

    def install_directory(self, directory: Path, *, upgrade_completed: bool = False) -> None:
        CLAIM_NAMES = tuple(CLAIMS.values())
        archives = [os.fspath(directory / (name + self.native_package_format)) for name in CLAIM_NAMES
                    if (directory / (name + self.native_package_format)).is_file()]
        if not archives:
            return
        before = self.installed_reasons()
        ignored = self.ignored_packages(list(before))
        # Skipping a repository package during -Syu would still be a partial
        # upgrade. Current local claims may be ignored; they have no repository
        # update, and the builder omitted them. All other installed holds require
        # the person to resolve their upgrade policy first.
        repository = self.repository_packages()
        blocked = ignored.intersection(repository).difference(CLAIM_NAMES)
        targets = {Path(archive).name.removesuffix(self.native_package_format) for archive in archives}
        dependencies = set()
        for archive in archives:
            with tarfile.open(archive, "r:xz") as package:
                metadata = package.extractfile(".PKGINFO")
                if metadata is None:
                    raise RequirementsError(f"missing package metadata in {archive}")
                for line in metadata.read().decode().splitlines():
                    if line.startswith("depend = "):
                        dependencies.add(re.split(r"[<>=]", line.removeprefix("depend = "), maxsplit=1)[0])
        blocked.update(self.ignored_packages(list(dependencies)).difference(set(before).difference(repository)))
        blocked.update(self.ignored_packages(list(targets), include_hold=True))
        self.refuse_ignored_upgrade(blocked)
        print("Arch needs a complete system upgrade before local claims; pacman will ask for confirmation.", flush=True)
        commands = self.install_sequence(archives)
        if upgrade_completed:
            commands = commands[1:]
        self.run_transaction(commands, before)

class DnfBackend:
    """Fedora's dnf over the rpm database. dnf owns the transactions and the
    install reasons; rpm answers which package owns a path."""
    id = "dnf"
    query_tool = "/usr/bin/rpm"
    dnf_tool = "/usr/bin/dnf"
    native_package_format = ".rpm"
    comparison_environment = {"PATH":"/usr/bin:/bin", "LC_ALL":"C"}
    def valid_name(self, name):
        return RPM_NAME.fullmatch(name) is not None
    def valid_version(self, version):
        return RPM_VERSION.fullmatch(version) is not None
    def owner_command(self, path: str) -> list[str]:
        return [self.query_tool, "-qf", "--queryformat=%{NAME}\n", path]
    def owners(self, output: str, path: str) -> set[str]:
        return set(output.splitlines())

    def package_snapshot(self):
        result = subprocess.run(
            [self.dnf_tool, "--quiet", "repoquery", "--installed", "--queryformat=%{name}\t%{evr}\t%{reason}\n"],
            check=True, capture_output=True, text=True, timeout=PROBE_TIMEOUT_SECONDS,
            env=self.comparison_environment, cwd="/")
        rows = {}
        for line in result.stdout.splitlines():
            if not line:
                continue
            fields = line.split("\t")
            if len(fields) != 3 or not self.valid_name(fields[0]) or not self.valid_version(fields[1]):
                raise RequirementsError("dnf returned an invalid dependency snapshot")
            name, version, reason = fields
            automatic = reason in ("Dependency", "Weak Dependency")
            # Multilib names whose architectures disagree are never automatic.
            if rows.setdefault(name, (version, automatic)) != (version, automatic):
                rows[name] = (version, False)
        return rows

    def install_sequence(self, archives: Sequence[str]) -> tuple[tuple[str, ...], ...]:
        # dnf takes no "--"; every archive path begins with ./ and so cannot
        # read as an option. A local package replaces the installed claim
        # whichever way its content version sorts.
        if not archives:
            return ()
        return ((self.dnf_tool, "install", "--assumeyes", *archives),)

    def install_directory(self, directory: Path, *, upgrade_completed: bool = False) -> None:
        archives = ["./" + name + self.native_package_format for name in CLAIMS.values()
                    if (directory / (name + self.native_package_format)).is_file()]
        if archives:
            print("Installing SeedDesk's dnf package claims…", flush=True)
        with package_transaction() as transaction:
            for command in self.install_sequence(archives):
                transaction.run(command, check=True, cwd=directory, env=self.comparison_environment)

    def bootstrap_native(self, names: Sequence[str]) -> bool:
        missing = []
        for package in names:
            probe = subprocess.run([self.query_tool, "-q", "--queryformat=%{NAME}\n", package],
                                   capture_output=True, text=True, check=False,
                                   env=self.comparison_environment, cwd="/")
            installed = probe.stdout.splitlines()
            if probe.returncode != 0 or not installed or any(line != package for line in installed):
                missing.append(package)
        if missing:
            with package_transaction() as transaction:
                transaction.run([self.dnf_tool, "install", "--assumeyes", *missing], check=True)
                # Like apt's --mark-auto: the claims keep them installed.
                # dnf5 confirms reason changes too; without an answer it aborts.
                transaction.run([self.dnf_tool, "mark", "--assumeyes", "dependency", *missing], check=True)
        return False

BACKENDS = {"dpkg":DpkgBackend(), "pacman":PacmanBackend(), "dnf":DnfBackend()}
