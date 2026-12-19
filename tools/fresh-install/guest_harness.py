import base64
from contextlib import suppress
import os
from pathlib import Path
import shlex
import subprocess

import atomic_file


def transfer_git_revisions(f, guest, revisions: tuple[str, ...], *, resume: bool = False, error_message: str) -> None:
    """Transfer exact commit objects into the guest without archive recommits."""
    with subprocess.Popen([f.host_tool("git"), "-C", str(f.ROOT), "pack-objects", "--stdout", "--revs"],
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE) as producer:
        try:
            producer.stdin.write(("".join(revision + "\n" for revision in revisions)).encode())
            producer.stdin.close()
            setup = "cd SeedDesk" if resume else "git init -q -b main SeedDesk && cd SeedDesk"
            unpacked = subprocess.run(guest.argv(setup + " && git unpack-objects -q"),
                                      stdin=producer.stdout, check=False)
            producer.stdout.close()
            if producer.wait() != 0 or unpacked.returncode != 0:
                raise f.Failure(error_message)
        finally:
            if producer.poll() is None:
                producer.kill()
            producer.wait()


def create_overlay(f, backing: Path, overlay: Path, profile, *, require_template: bool = False) -> list[str]:
    subprocess.run([f.host_tool("qemu-img"), "create", "-q", "-f", "qcow2", "-F", "qcow2", "-b",
                    os.fspath(backing), os.fspath(overlay)], check=True)
    if not profile.uefi:
        return []
    template = backing.with_suffix(backing.suffix + ".vars.fd")
    if require_template and not template.is_file():
        raise f.Failure("the installed image has no UEFI variable store; run base --rebuild")
    return f.uefi_drives(overlay.with_suffix(overlay.suffix + ".vars.fd"), template=template)


def upload_guest_helper(guest, source_path: Path, remote_path: str, step_name: str, *,
                        create_directory: bool = False) -> None:
    data = base64.b64encode(source_path.read_bytes()).decode()
    if create_directory:
        target = Path(remote_path)
        script = ("import base64,sys; from pathlib import Path; sys.path.insert(0,'scripts'); import atomic_file; "
                  f"p=Path({str(target.parent)!r}); p.mkdir(mode=0o755); "
                  f"atomic_file.write_bytes(p/{target.name!r},base64.b64decode({data!r}))")
    else:
        script = ("import base64,sys; sys.path.insert(0,'scripts'); import atomic_file; "
                  f"atomic_file.write_bytes({remote_path!r},base64.b64decode({data!r}))")
    guest.run(step_name, "cd SeedDesk && python3 -B -c " + shlex.quote(script), sudo=True)


def click_tablet_point(machine, x, y, *, button: str = "left", use_round: bool = False) -> None:
    def scaled(coord, span):
        return round(coord * 32767 / (span - 1)) if use_round else int(coord) * 32767 // (span - 1)
    press_events = [
        {"type": "abs", "data": {"axis": "x", "value": scaled(x, machine.screen_width)}},
        {"type": "abs", "data": {"axis": "y", "value": scaled(y, machine.screen_height)}},
        {"type": "btn", "data": {"down": True, "button": button}},
    ]
    release_events = [{"type": "btn", "data": {"down": False, "button": button}}]
    # QEMU synchronizes a batch once; down and up in the same batch can collapse
    # into a single released state rather than the two transitions libinput needs.
    pressed = False
    try:
        machine.qmp("input-send-event", {"events": press_events})
        pressed = True
    finally:
        if pressed:
            machine.qmp("input-send-event", {"events": release_events})


def collect_optional_artifacts(f, directory: Path, reads, *, write_unavailable: bool = False,
                               verb: str = "collect", errors=None) -> None:
    """Write best-effort diagnostic artifacts without masking the primary error."""
    caught = errors or (f.Failure, OSError, ValueError, subprocess.SubprocessError)
    for name, read in reads:
        try:
            atomic_file.write_text(directory / name, read())
        except caught as error:
            f.log(f"Could not {verb} {name}: {error}")
            if write_unavailable:
                with suppress(OSError, ValueError):
                    atomic_file.write_text(directory / (name + ".unavailable"), str(error) + "\n")
