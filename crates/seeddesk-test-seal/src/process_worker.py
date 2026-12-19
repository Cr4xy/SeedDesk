"""PID-namespace init for a sealed test allocation (socket-owned). START only releases execution
(STARTED or exit does not mean initialized, input-consumed, or painted); COMPLETE follows
kernel-confirmed retirement and reaping of every descendant.
"""
import os
from pathlib import Path
import selectors
import signal
import socket
import subprocess
import sys
import traceback

sys.path.insert(0, sys.argv[1])
from process_scope import (ADOPTED_REAP_POLL_SECONDS, current_children,
                           reap_descendants, reap_exited_children, subreaper)


def birth(pid):
    return int(Path(f"/proc/{pid}/stat").read_text().rpartition(")")[2].split()[19])


def main():
    control = socket.socket(fileno=0)
    control.set_inheritable(False)
    passed, stdin, stdout, stderr, *command = sys.argv[2:]
    descriptors = tuple(int(fd) for fd in passed.split(",") if fd)
    streams = [int(stdin), int(stdout), int(stderr)]
    # Descriptor zero is the owner's private control socket, never the app's
    # stdin. A program with no declared input sees EOF.
    streams = [subprocess.DEVNULL if fd < 0 else fd for fd in streams]
    selector = selectors.DefaultSelector()
    selector.register(control, selectors.EVENT_READ, "control")
    wake_reader, wake_writer = os.pipe2(os.O_NONBLOCK | os.O_CLOEXEC)
    selector.register(wake_reader, selectors.EVENT_READ, "signal")
    signal.set_wakeup_fd(wake_writer)
    cancelled = False

    def cancel(_number, _frame):
        nonlocal cancelled
        cancelled = True

    for number in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
        signal.signal(number, cancel)
    signal.signal(signal.SIGCHLD, lambda *_: None)

    def report(*fields):
        try:
            control.sendall(("\t".join(map(str, fields)) + "\n").encode())
        except (BrokenPipeError, ConnectionResetError):
            cancel(0, None)

    process = None
    status = None
    spawn_failed = False
    worker_failed = False
    with subreaper():
        try:
            report("held", os.getpid(), birth(os.getpid()))
            while not cancelled:
                for key, _ in selector.select(ADOPTED_REAP_POLL_SECONDS):
                    if key.data == "signal":
                        os.read(wake_reader, 4096)
                    else:
                        request = control.recv(16)
                        if request == b"R" and process is None:
                            try:
                                process = subprocess.Popen(
                                    command, stdin=streams[0], stdout=streams[1],
                                    stderr=streams[2], pass_fds=descriptors,
                                    start_new_session=True,
                                )
                            except OSError as error:
                                print(f"owned program spawn failed: errno {error.errno}", file=sys.stderr, flush=True)
                                spawn_failed = True
                                cancelled = True
                                report("spawn_failed", error.errno)
                                break
                            report("started", process.pid, birth(process.pid))
                            # The parent translates this inner PID to its
                            # authenticated outer identity while the child is
                            # still ours and unreaped, even for instant exit.
                            if control.recv(1) != b"A":
                                cancelled = True
                                break
                            # Only the real program and descendants keep these
                            # pipes. The observer cannot accidentally hold EOF.
                            for descriptor in set(descriptors) | {fd for fd in streams if fd > 2}:
                                os.close(descriptor)
                        elif request in (b"", b"K"):
                            cancelled = True
                        elif request == b"P" and process is not None:
                            os.kill(process.pid, signal.SIGSTOP)
                            _, stopped = os.waitpid(process.pid, os.WUNTRACED)
                            if not os.WIFSTOPPED(stopped):
                                raise RuntimeError("program exited before its stop barrier")
                            report("paused")
                        elif request == b"C" and process is not None:
                            os.kill(process.pid, signal.SIGCONT)
                            report("resumed")
                        else:
                            raise RuntimeError("invalid owned-process control request")
                if process is not None:
                    status = process.poll()
                    if status is not None:
                        report("exited", status)
                        break
                    # Reap only exited adoptees, excluding process.pid: a detached child can exit
                    # while the principal is still retiring, and Popen alone must retain the
                    # principal's exact exit status (including concurrent nonzero exit).
                    reap_exited_children({process.pid})
        except BaseException:
            # The broker may own and already have consumed our exit status.
            # Preserve this failure in the protocol independently of wait.
            worker_failed = True
            report("worker_failed")
            traceback.print_exc()
        finally:
            # SIGKILL the entire process group atomically as the broker does: killing children
            # individually lets a parent outlive its child long enough to observe and report that
            # death as the child's own.
            if process is not None and status is None:
                try:
                    os.killpg(process.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
            # Existing pool/gate custody code pins each child with pidfd and
            # validates parenthood before signalling it. It repeats after
            # adoption, so double forks and setsid cannot evade retirement.
            reap_descendants(set())
            if cancelled and not spawn_failed and status is None:
                # reap_descendants may have reaped the principal too. Preserve
                # cancellation distinctly instead of inventing success from
                # Popen's ECHILD compatibility behavior.
                report("cancelled")
            if current_children():
                raise RuntimeError("owned process retained children after reaping")
            try:
                os.waitpid(-1, os.WNOHANG)
            except ChildProcessError:
                pass
            else:
                raise RuntimeError("owned process has not reaped every child")
            selector.close()
            signal.set_wakeup_fd(-1)
            os.close(wake_reader)
            os.close(wake_writer)
    # Descendant/watcher cleanup and subreaper restoration have completed.
    report("complete")
    control.close()
    if worker_failed:
        return 1
    if spawn_failed:
        return 127
    if status is not None and status < 0:
        # Namespace init ignores many default signal actions, including its
        # own SIGKILL. Preserve the original signal in the exact receipt and
        # give the outer wait owner the ordinary shell 128+signal status.
        return 128 - status
    return status or 0


if __name__ == "__main__":
    sys.exit(main())
