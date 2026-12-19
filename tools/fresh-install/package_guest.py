"""Guest-side native package diagnostics, never imported by an acceptance case.

The checkout and package manager are real. Only the harmless conflict packages
and repository are fixtures. Configuration is restored on ordinary failure.
"""

import argparse
from contextlib import contextmanager
from dataclasses import replace
import gzip
import hashlib
import http.server
import io
import json
import os
from pathlib import Path
import select
import socket
import stat
import subprocess
import sys
import tarfile

WORK = Path("/var/tmp/seeddesk-package-scenarios")
CONFIG = Path("/etc/pacman.conf")
SYNC_DATABASE = Path("/var/lib/pacman/sync/seeddesk-diagnostic.db")
PROXY_UNIT = Path("/etc/systemd/system/seeddesk-diagnostic-proxy.service")
OLD = "seeddesk-diagnostic-blocker"
NEW = "seeddesk-diagnostic-conflict"
CANCEL = "seeddesk-diagnostic-cancel"
CLAIMS = ("seeddesk-host-install", "seeddesk-host-development")
QUESTION = ":: Proceed with installation? [Y/n]"
SHARED_DIRECTORIES = ("/usr/lib", "/usr/share", "/usr/lib/systemd/system",
                      "/usr/share/polkit-1/rules.d", "/usr/lib/polkit-1/rules.d", "/etc/pam.d",
                      "/usr/lib/sysctl.d", "/usr/lib/udev/rules.d",
                      "/usr/lib/systemd/system/sockets.target.d", "/usr/lib/systemd/system/sysinit.target.d")


def load_product(root):
    sys.path.insert(0, str(root / "scripts"))
    import atomic_file
    import host_requirements
    import host_dependency_packages
    requirements = host_requirements.load(root)
    return atomic_file, host_requirements, host_dependency_packages, requirements


def package(path, name, *, conflicts=(), description=QUESTION):
    payload = (name + "\n").encode()
    leaf = "usr/share/seeddesk-package-diagnostic/" + name
    info = (f"pkgname = {name}\npkgbase = {name}\npkgver = 1-1\n"
            f"pkgdesc = {description}\nurl = https://example.invalid/\n"
            "builddate = 0\npackager = SeedDesk manual diagnostic\n"
            f"size = {len(payload)}\narch = any\nlicense = MIT\n"
            "group = seeddesk-diagnostic-held\n"
            + "".join(f"conflict = {other}\n" for other in conflicts)).encode()
    records = [f"./{leaf} type=file uid=0 gid=0 mode=644 size={len(payload)} time=0.0 sha256digest={hashlib.sha256(payload).hexdigest()}"]
    import atomic_file
    with atomic_file.replacing(path, "wb") as stream, tarfile.open(fileobj=stream, mode="w:xz", format=tarfile.USTAR_FORMAT) as archive:
        for filename, data in ((".PKGINFO", info), (".MTREE", gzip.compress(("#mtree\n" + "\n".join(records) + "\n").encode(), mtime=0)), (leaf, payload)):
            member = tarfile.TarInfo(filename)
            member.size, member.mode = len(data), 0o644
            member.uname = member.gname = "root"
            archive.addfile(member, io.BytesIO(data))


def capture(command):
    result = subprocess.run(command, text=True, capture_output=True, check=False)
    return {"command": command, "status": result.returncode, "stdout": result.stdout, "stderr": result.stderr}


def snapshot(backend):
    return {"reasons": backend.installed_reasons(),
            "packages": capture(["/usr/bin/pacman", "-Q"]),
            "policy": [capture(["/usr/bin/pacman-conf", name]) for name in ("HoldPkg", "IgnorePkg", "IgnoreGroup")],
            "db_lock": Path("/var/lib/pacman/db.lck").exists()}


def option_config(original, values):
    lines = original.splitlines(keepends=True)
    start = next(i for i, line in enumerate(lines) if line.strip() == "[options]")
    end = next((i for i in range(start + 1, len(lines)) if lines[i].lstrip().startswith("[")), len(lines))
    return "".join(lines[:end]) + "\n" + "".join(f"{key} = {value}\n" for key, value in values.items()) + "".join(lines[end:])


@contextmanager
def policy(atomic_file, **values):
    original = CONFIG.read_bytes()
    atomic_file.write_text(CONFIG, option_config(original.decode(), values))
    try:
        yield
    finally:
        atomic_file.write_bytes(CONFIG, original)


def prepare(atomic_file, backend, root, required_proxy):
    if SYNC_DATABASE.exists():
        raise RuntimeError("The diagnostic repository database already exists")
    if required_proxy and PROXY_UNIT.exists():
        raise RuntimeError("The diagnostic proxy unit already exists")
    atomic_file.write_bytes(WORK / "pacman.conf.original", CONFIG.read_bytes())
    atomic_file.write_text(WORK / "before.json", json.dumps(snapshot(backend), indent=2) + "\n")
    foreign = []
    for directory in SHARED_DIRECTORIES[-2:]:
        parent = Path(directory)
        created = not parent.exists()
        parent.mkdir(mode=0o755, exist_ok=True)
        sentinel = parent / "20-seeddesk-diagnostic-foreign.conf"
        if sentinel.exists():
            raise RuntimeError("The foreign-content diagnostic fixture already exists")
        content = "# Unrelated administrator content; native removal must preserve it.\n"
        atomic_file.write_text(sentinel, content)
        foreign.append({"path": str(sentinel), "content": content, "created_parent": created})
        atomic_file.write_text(WORK / "shared-fixtures.json", json.dumps(foreign, indent=2) + "\n")
    old = WORK / (OLD + "-1-1-any.pkg.tar.xz")
    new = WORK / (NEW + "-1-1-any.pkg.tar.xz")
    cancel = WORK / (CANCEL + "-1-1-any.pkg.tar.xz")
    package(old, OLD)
    package(new, NEW, conflicts=(OLD,))
    package(cancel, CANCEL, description="Harmless cancellation fixture")
    subprocess.run(["/usr/bin/repo-add", str(WORK / "seeddesk-diagnostic.db.tar.gz"), str(new), str(cancel)], check=True)
    # Publish our fixture database before native inventory probes. Pacman treats
    # a configured repository without its sync database as incomplete policy.
    atomic_file.write_bytes(SYNC_DATABASE, (WORK / "seeddesk-diagnostic.db.tar.gz").read_bytes())
    # Signature policy changes only for our original, unsigned fixture repo.
    configured = CONFIG.read_text() + "\n[seeddesk-diagnostic]\nSigLevel = Never\nServer = file://" + str(WORK) + "\n"
    if required_proxy:
        argv = ("/usr/bin/python3", "-B", str(Path(__file__).resolve()), "--root", str(root), "proxy")
        unit = ("[Unit]\nDescription=SeedDesk disposable package diagnostic proxy\nAfter=network.target\n"
                "[Service]\nExecStart=" + " ".join(json.dumps(arg, ensure_ascii=False).replace("%", "%%") for arg in argv)
                + "\nStandardOutput=append:" + str(WORK / "proxy.log")
                + "\n[Install]\nWantedBy=multi-user.target\n")
        atomic_file.write_text(WORK / "proxy-service.json", json.dumps({"unit": unit}) + "\n")
        atomic_file.write_text(PROXY_UNIT, unit)
        subprocess.run(["/usr/bin/systemctl", "daemon-reload"], check=True)
        subprocess.run(["/usr/bin/systemctl", "enable", "--now", PROXY_UNIT.name], check=True)
        configured = option_config(configured, {"XferCommand": "/usr/bin/curl --fail --location --proxy http://127.0.0.1:18081 --output %o %u"})
    atomic_file.write_text(CONFIG, configured)
    subprocess.run(["/usr/bin/pacman", "--color", "never", "-U", "--noconfirm", str(old)], check=True)
    atomic_file.write_text(WORK / "prepared.json", json.dumps(snapshot(backend), indent=2) + "\n")


def transaction(atomic_file, backend, name):
    before = snapshot(backend)
    atomic_file.write_text(WORK / (name + "-before.json"), json.dumps(before, indent=2) + "\n")
    status = 0
    try:
        if name == "conflict":
            backend.bootstrap_native([NEW])
        else:
            # Change an existing explicit reason inside the real transaction,
            # then Ctrl-C its native upgrade. The product must restore it.
            backend.run_transaction((("/usr/bin/pacman", "-D", "--asdeps", OLD),
                                     ("/usr/bin/pacman", "--color", "never", "-Syu", "--needed", "--", CANCEL)), before["reasons"])
    except KeyboardInterrupt:
        status = 130
    except subprocess.CalledProcessError as error:
        status = error.returncode
    finally:
        atomic_file.write_text(WORK / (name + "-after.json"), json.dumps(snapshot(backend), indent=2) + "\n")
    return status


def verify_transaction(atomic_file, backend, name):
    before = json.loads((WORK / (name + "-before.json")).read_text())
    after = snapshot(backend)
    atomic_file.write_text(WORK / (name + "-verified.json"), json.dumps(after, indent=2) + "\n")
    if before["reasons"] != after["reasons"] or after["db_lock"]:
        raise RuntimeError("Native refusal/cancellation changed reasons or left db.lck")
    if before["packages"] != after["packages"]:
        raise RuntimeError("Native refusal/cancellation changed the installed package set")


def refusals(atomic_file, backend, packages, requirements, root):
    wanted = packages.claims(requirements, "development", root=root, apparmor=packages.apparmor_enabled(root))
    original = snapshot(backend)
    report = []
    for directive in ("HoldPkg", "IgnorePkg"):
        with policy(atomic_file, **{directive: CLAIMS[0]}):
            present = backend.installed_claims(CLAIMS)
            selected = packages.buildable_claims(wanted, present)
            if any(claim.name == CLAIMS[0] for claim in selected):
                raise RuntimeError("A current held claim would be rebuilt")
            stale = replace(wanted[0], files=(*wanted[0].files, ("usr/share/seeddesk/diagnostic-stale", "fixture\n")))
            try:
                packages.buildable_claims((stale,), present)
            except RuntimeError as error:
                report.append({"directive": directive, "refusal": str(error), "state": snapshot(backend)})
                atomic_file.write_text(WORK / "refusals.json", json.dumps(report, indent=2) + "\n")
                if "held and needs updating" not in str(error):
                    raise
            else:
                raise RuntimeError("An outdated held claim was accepted")
    for directive, target in (("IgnorePkg", "bash"), ("IgnorePkg", NEW), ("IgnoreGroup", "seeddesk-diagnostic-held")):
        with policy(atomic_file, **{directive: target}):
            try:
                backend.bootstrap_native([NEW])
            except RuntimeError as error:
                report.append({"directive": directive, "target": target, "refusal": str(error), "state": snapshot(backend)})
                atomic_file.write_text(WORK / "refusals.json", json.dumps(report, indent=2) + "\n")
                if "complete Arch upgrade cannot keep ignored packages" not in str(error):
                    raise
            else:
                raise RuntimeError("An ignored package was accepted by native bootstrap")
    atomic_file.write_text(WORK / "refusals.json", json.dumps(report, indent=2) + "\n")
    after = snapshot(backend)
    if original != after:
        raise RuntimeError("Hold/ignore refusal changed native package state")


def directory_state(path):
    try:
        info = Path(path).stat()
    except FileNotFoundError:
        return None
    return [info.st_uid, info.st_gid, stat.S_IMODE(info.st_mode)]


def metadata(atomic_file, backend):
    records = [capture(["/usr/bin/pacman", "-Qi", *CLAIMS]), capture(["/usr/bin/pacman", "-Qkk", *CLAIMS])]
    inventory = capture(["/usr/bin/pacman", "-Ql", *CLAIMS])
    atomic_file.write_text(WORK / "metadata.json", json.dumps({"checks": records, "inventory": inventory}, indent=2) + "\n")
    private, shared = {}, {}
    for line in inventory["stdout"].splitlines():
        name, path = line.split(maxsplit=1)
        if path.endswith("/") and (path.startswith(("/usr/lib/seeddesk/", "/usr/share/seeddesk/"))
                or path == "/usr/lib/systemd/system/seeddesk.service.d/"):
            private[path] = name
    for path in SHARED_DIRECTORIES:
        shared[path] = directory_state(path)
    services = capture(["/usr/bin/systemctl", "show", "seeddesk-host-kernel-settings.service", "seeddesk-privileged.socket", "seeddesk-network.socket", "seeddesk-login-preparer.socket", "--property=Id,LoadState,ActiveState,Result"])
    state = snapshot(backend)
    initial = json.loads((WORK / "before.json").read_text())
    atomic_file.write_text(WORK / "metadata.json", json.dumps({"checks": records, "inventory": inventory, "private": private, "shared": shared, "services": services, "state": state}, indent=2) + "\n")
    if not private or any(record["status"] != 0 for record in (*records, inventory)):
        raise RuntimeError("SeedDesk native package metadata/integrity is incomplete or altered")
    if any(state["reasons"].get(name) != reason for name, reason in initial["reasons"].items()) or state["db_lock"]:
        raise RuntimeError("Native development installation changed an existing reason or left db.lck")
    units = [dict(line.split("=", 1) for line in block.splitlines())
             for block in services["stdout"].strip().split("\n\n")]
    expected = {"seeddesk-host-kernel-settings.service", "seeddesk-privileged.socket", "seeddesk-network.socket", "seeddesk-login-preparer.socket"}
    if services["status"] != 0 or {unit.get("Id") for unit in units} != expected or any(
            unit.get("LoadState") != "loaded" or unit.get("Result") != "success" for unit in units):
        raise RuntimeError("Native service-hook evidence is missing or failed")
    # The kernel settings service is a completed oneshot, without RemainAfterExit.
    if any(unit.get("ActiveState") != ("inactive" if unit["Id"].endswith(".service") else "active") for unit in units):
        raise RuntimeError("Native service hooks did not leave their declared final states")


def removed(atomic_file):
    before = json.loads((WORK / "metadata.json").read_text())
    remaining = [path for path in before["private"] if Path(path).exists()]
    shared = {}
    for path in before["shared"]:
        shared[path] = directory_state(path)
    fixtures = WORK / "shared-fixtures.json"
    changed = [row["path"] for row in json.loads(fixtures.read_text())
               if not Path(row["path"]).is_file() or Path(row["path"]).read_text() != row["content"]] if fixtures.exists() else []
    atomic_file.write_text(WORK / "removed.json", json.dumps({"remaining_private": remaining, "shared": shared, "changed_foreign": changed}, indent=2) + "\n")
    if remaining or shared != before["shared"] or changed:
        raise RuntimeError("Native removal kept private directories or changed shared ones")


def completed_question():
    subprocess.run(["/usr/bin/pacman", "--color", "never", "-Qi", OLD], check=True)
    # Raw driver receipts independently show whether it sent a package reply.
    # Check already queued input here too; no timeout or sleep is needed.
    if select.select([sys.stdin], [], [], 0)[0] and os.read(sys.stdin.fileno(), 4096):
        raise RuntimeError("Completed pacman output consumed an answer")
    print("Completed question-like package output required no answer.", flush=True)


def cleanup(atomic_file):
    if (WORK / "pacman.conf.original").is_file():
        atomic_file.write_bytes(CONFIG, (WORK / "pacman.conf.original").read_bytes())
    for name in (OLD, NEW, CANCEL):
        if capture(["/usr/bin/pacman", "-Q", name])["status"] == 0:
            subprocess.run(["/usr/bin/pacman", "-R", "--noconfirm", name], check=True)
    if (WORK / "pacman.conf.original").is_file():
        for path in (SYNC_DATABASE, SYNC_DATABASE.with_suffix(".db.sig")):
            path.unlink(missing_ok=True)
    fixtures = WORK / "shared-fixtures.json"
    if fixtures.is_file():
        for row in json.loads(fixtures.read_text()):
            path = Path(row["path"])
            if path.is_file() and path.read_text() == row["content"]:
                path.unlink()
            if row["created_parent"] and path.parent.is_dir() and not any(path.parent.iterdir()):
                path.parent.rmdir()
    if (WORK / "proxy-service.json").is_file():
        expected = json.loads((WORK / "proxy-service.json").read_text())["unit"]
        if PROXY_UNIT.read_text() != expected:
            raise RuntimeError("The diagnostic proxy unit changed; refusing to remove it")
        subprocess.run(["/usr/bin/systemctl", "disable", "--now", PROXY_UNIT.name], check=True)
        PROXY_UNIT.unlink()
        subprocess.run(["/usr/bin/systemctl", "daemon-reload"], check=True)


class Proxy(http.server.BaseHTTPRequestHandler):
    def do_CONNECT(self):
        hostname, separator, port = self.path.rpartition(":")
        if not separator or port != "443":
            self.send_error(400)
            return
        print(json.dumps({"connect": hostname, "port": 443,
                          "boot_id": Path("/proc/sys/kernel/random/boot_id").read_text().strip()}), flush=True)
        with socket.create_connection((hostname, 443), timeout=60) as upstream:
            self.send_response(200, "Connection established")
            self.end_headers()
            sockets = [self.connection, upstream]
            while True:
                ready, _, _ = select.select(sockets, [], [], 60)
                if not ready:
                    return
                for source in ready:
                    data = source.recv(65536)
                    if not data:
                        return
                    (upstream if source is self.connection else self.connection).sendall(data)

    def log_message(self, *unused):
        pass


def proxy():
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 18081), Proxy)
    server.daemon_threads = True
    server.serve_forever()


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, required=True)
    parser.add_argument("--required-proxy", action="store_true")
    parser.add_argument("command", choices=("prepare", "conflict", "cancel", "verify-conflict", "verify-cancel", "refusals", "metadata", "removed", "completed", "cleanup", "proxy", "upgrade"))
    arguments = parser.parse_args(argv)
    atomic_file, product, packages, requirements = load_product(arguments.root)
    backend = product.BACKENDS[requirements.backend]
    if backend.id != "pacman":
        raise RuntimeError("This native transaction driver requires the declared pacman backend")
    if arguments.command in ("conflict", "cancel"):
        return transaction(atomic_file, backend, arguments.command)
    if arguments.command.startswith("verify-"):
        verify_transaction(atomic_file, backend, arguments.command.removeprefix("verify-"))
    elif arguments.command == "prepare":
        prepare(atomic_file, backend, arguments.root, arguments.required_proxy)
    elif arguments.command == "refusals":
        refusals(atomic_file, backend, packages, requirements, arguments.root)
    elif arguments.command == "metadata":
        metadata(atomic_file, backend)
    elif arguments.command == "removed":
        removed(atomic_file)
    elif arguments.command == "completed":
        completed_question()
    elif arguments.command == "proxy":
        proxy()
    elif arguments.command == "upgrade":
        before = snapshot(backend)
        backend.run_transaction((("/usr/bin/pacman", "--color", "never", "-Syu"),), before["reasons"])
        after = snapshot(backend)
        atomic_file.write_text(WORK / "recovery-upgrade.json", json.dumps(after, indent=2) + "\n")
        if before["reasons"] != after["reasons"] or after["db_lock"]:
            raise RuntimeError("Complete recovery upgrade changed reasons or left db.lck")
    else:
        cleanup(atomic_file)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
