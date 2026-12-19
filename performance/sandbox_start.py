#!/usr/bin/env python3
"""Measure one auxiliary namespace startup and its complete child teardown."""
import ctypes
import os
import subprocess

USER_NAMESPACE_EXEC = "/usr/lib/seeddesk/userns/seeddesk-userns-exec"


def main():
    # Own and reap the whole lineage before reporting a finished command, so a
    # namespace init still exiting when its monitor returns is measured too.
    # This affects only this dedicated workload process, never its supervisor.
    libc = ctypes.CDLL(None, use_errno=True)
    if libc.prctl(36, 1, 0, 0, 0) != 0:  # PR_SET_CHILD_SUBREAPER
        code = ctypes.get_errno()
        raise OSError(code, os.strerror(code))
    # Mirrors isolated_auxiliary_command: setpriv arms pdeathsig KILL then verifies $PPID == parent
    # to close the fork race, enters user+PID namespaces (no mount ns), and runs a shell init to
    # reap orphans while setsid isolates the command's session. The whole chain starts through the
    # user-namespace entry where this account may run it, as seeddesk_core::sandbox decides.
    usable = os.path.isfile(USER_NAMESPACE_EXEC) and os.access(USER_NAMESPACE_EXEC, os.X_OK, effective_ids=True)
    result = subprocess.run([
        *([USER_NAMESPACE_EXEC] if usable else []),
        "/usr/bin/setpriv", "--pdeathsig", "KILL", "--no-new-privs", "--",
        "/bin/sh", "-c", '[ "$PPID" = "$1" ] || exit 1; shift; exec "$@"', "seeddesk-parent-fence",
        str(os.getpid()),
        "/usr/bin/unshare", "--user", "--map-current-user", "--pid", "--kill-child=SIGKILL", "--",
        "/bin/sh", "-c", '"$@"; exit "$?"', "seeddesk-namespace-init",
        "/usr/bin/setsid", "--", "/usr/bin/true",
    ], check=False)
    while True:
        try:
            os.waitpid(-1, 0)
        except ChildProcessError:
            break
    return result.returncode if result.returncode >= 0 else 128 - result.returncode


if __name__ == "__main__":
    raise SystemExit(main())
