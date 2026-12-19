import os
from pathlib import Path
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
import atomic_file  # noqa: E402
import compiler_trace as trace  # noqa: E402

COMPILER = "/toolchain/bin/rustc"


def h(text):
    """A string as `strace -xx` prints it."""
    return '"' + "".join(f"\\x{byte:02x}" for byte in text.encode()) + '"'


def at(path):
    """A descriptor as `strace -y -xx` annotates it."""
    return "<" + "".join(f"\\x{byte:02x}" for byte in path.encode()) + ">"


START = f'execve({h(COMPILER)}, [{h("rustc")}], 0x7ffd /* 9 vars */) = 0'
END = "+++ exited with 0 +++"


class TraceTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.directory = Path(self.temporary.name)

    def write(self, *threads):
        for number, lines in enumerate(threads, start=100):
            atomic_file.write_text(self.directory / f"t.{number}", "\n".join(lines) + "\n")

    def read(self, *threads):
        self.write(*threads)
        return trace.read(self.directory, compiler=COMPILER, cwd="/work")

    def refuses(self, line, why):
        with self.assertRaisesRegex(trace.Refused, why):
            self.read([START, line, END])

    def test_reads_probes_links_listings_and_writes_are_told_apart(self):
        accesses = self.read([
            START,
            f'openat(AT_FDCWD{at("/work")}, {h("src/lib.rs")}, O_RDONLY|O_CLOEXEC) = 3{at("/work/src/lib.rs")}',
            f'openat(AT_FDCWD{at("/work")}, {h("/work/data.txt")}, O_RDONLY|O_CLOEXEC) = 3{at("/real/data.txt")}',
            f'openat(AT_FDCWD{at("/work")}, {h("src/m/mod.rs")}, O_RDONLY) = -1 ENOENT (No such file or directory)',
            f'statx(AT_FDCWD{at("/work")}, {h("src/m.rs")}, AT_STATX_SYNC_AS_STAT, STATX_ALL, '
            '{stx_mask=STATX_BASIC_STATS, stx_mode=S_IFREG|0644}) = 0',
            f'newfstatat(AT_FDCWD{at("/work")}, {h("gone")}, 0x7ff, 0) = -1 ENOENT (No such file or directory)',
            f'newfstatat(3{at("/work/src/lib.rs")}, "", {{st_mode=S_IFREG|0644}}, AT_EMPTY_PATH) = 0',
            f'readlink({h("/work/link")}, {h("target")}, 4095) = 6',
            f'readlink({h("/work")}, 0x7ff, 4095) = -1 EINVAL (Invalid argument)',
            f'getdents64(4{at("/work/assets")}, 0x5555 /* 3 entries */, 32768) = 80',
            f'openat(AT_FDCWD{at("/work")}, {h("out/lib.rlib")}, O_WRONLY|O_CREAT|O_TRUNC, 0666) = 5'
            f'{at("/work/out/lib.rlib")}',
            f'rename({h("out/tmp")}, {h("out/lib.rlib")}) = 0',
            f'clone3({{flags=CLONE_VM|CLONE_FS|CLONE_FILES|CLONE_SIGHAND|CLONE_THREAD, exit_signal=0}} '
            '=> {parent_tid=[101]}, 88) = 101',
            'exit_group(0)                           = ?',
            END,
        ], [f'openat(AT_FDCWD{at("/work")}, {h("other.rs")}, O_RDONLY) = 3{at("/work/other.rs")}', END])
        found = {(access.kind, access.path, access.found, access.resolved, access.target) for access in accesses}
        self.assertEqual(found, {
            ("read", "/work/src/lib.rs", True, "/work/src/lib.rs", None),
            ("read", "/work/data.txt", True, "/real/data.txt", None),
            ("read", "/work/src/m/mod.rs", False, None, None),
            ("probe", "/work/src/m.rs", True, None, None),
            ("probe", "/work/gone", False, None, None),
            ("link", "/work/link", True, None, "target"),
            ("probe", "/work", True, None, None),
            ("listing", "/work/assets", True, None, None),
            ("write", "/work/out/lib.rlib", True, "/work/out/lib.rlib", None),
            ("write", "/work/out/tmp", True, None, None),
            ("write", "/work/out/lib.rlib", True, None, None),
            ("read", "/work/other.rs", True, "/work/other.rs", None),
        })

    def test_a_device_with_nothing_behind_it_is_absent_and_nothing_else_may_fail_so(self):
        accesses = self.read([START, f'openat(AT_FDCWD{at("/work")}, {h("/dev/tty")}, O_RDONLY|O_NONBLOCK) = -1 '
                                     'ENXIO (No such device or address)', END])
        self.assertEqual([(access.kind, access.path, access.found) for access in accesses],
                         [("read", "/dev/tty", False)])
        self.refuses(f'openat(AT_FDCWD{at("/work")}, {h("/work/x")}, O_RDONLY) = -1 ENXIO (No such device or address)',
                     "ENXIO")

    def test_a_path_relative_to_a_descriptor_names_the_descriptor_s_place(self):
        accesses = self.read([START, f'unlinkat(5{at("/work/out/rustc1")}, {h("lib.rmeta")}, 0) = 0',
                              f'openat2(3{at("/work/assets")}, {h("a.txt")}, {{flags=O_RDONLY, resolve=0}}, 24) = 4'
                              f'{at("/work/assets/a.txt")}', END])
        self.assertEqual([(access.kind, access.path) for access in accesses],
                         [("write", "/work/out/rustc1/lib.rmeta"), ("read", "/work/assets/a.txt")])

    def test_what_no_key_accounts_for_is_refused(self):
        for line, why in [
            ("fork() = 101", "child process"),
            ("vfork() = 101", "child process"),
            ("clone(child_stack=NULL, flags=CLONE_CHILD_CLEARTID|SIGCHLD) = 101", "child process"),
            ("clone3({flags=CLONE_VM|CLONE_VFORK, exit_signal=SIGCHLD} => {parent_tid=[101]}, 88) = 101",
             "child process"),
            ("socket(AF_INET, SOCK_STREAM, IPPROTO_TCP) = 3", "network"),
            ("connect(3, {sa_family=AF_UNIX}, 110) = 0", "network"),
            ("recvmsg(3, {msg_name=NULL}, 0) = 1", "descriptor"),
            ("pidfd_getfd(3, 4, 0) = 5", "descriptor"),
            (f"open_by_handle_at(3{at('/')}, {{handle_bytes=8}}, O_RDONLY) = 4", "handle"),
            ("io_uring_setup(8, {flags=0}) = 3", "no trace sees"),
            (f"chdir({h('/elsewhere')}) = 0", "working directory"),
            (f"fchdir(3{at('/elsewhere')}) = 0", "working directory"),
            (f"inotify_add_watch(3, {h('/work')}, IN_MODIFY) = 1", "watched"),
            (f"memfd_secret(0) = 3", "does not know"),
            (f'openat(AT_FDCWD{at("/work")}, {h("x")}, O_RDONLY) = ? <unavailable>', "without a result"),
            (f'openat(AT_FDCWD{at("/work")}, {h("x")}, O_RDONLY) = -1 EACCES (Permission denied)', "EACCES"),
            (f'openat(3, {h("x")}, O_RDONLY) = 4', "names no path"),
            (f'openat(AT_FDCWD{at("/work")}, {h("x")}..., O_RDONLY) = 4', "cut short"),
            ('openat(AT_FDCWD, "plain", O_RDONLY) = 4', "cannot be read"),
            (f'openat(AT_FDCWD{at("/work")}, 0x7ffd1234, O_RDONLY) = 4', "cannot be read"),
            ("this is not a call", "cannot be read"),
        ]:
            with self.subTest(line):
                self.refuses(line, why)

    def test_a_second_program_start_is_a_child_process_even_when_it_failed(self):
        for result in ("0", "-1 ENOENT (No such file or directory)"):
            with self.subTest(result), self.assertRaisesRegex(trace.Refused, "child process"):
                self.read([START, END], [f'execve({h("/bin/sh")}, [{h("sh")}], 0x1 /* 1 vars */) = {result}', END])

    def test_a_trace_that_ended_early_vouches_for_nothing(self):
        with self.assertRaisesRegex(trace.Refused, "ended before"):
            self.read([START, END], [f'openat(AT_FDCWD{at("/work")}, {h("x")}, O_RDONLY) = 3{at("/work/x")}'])
        with self.assertRaisesRegex(trace.Refused, "killed"):
            self.read([START, "+++ killed by SIGKILL +++"])
        for name in self.directory.iterdir():
            name.unlink()
        with self.assertRaisesRegex(trace.Refused, "wrote nothing"):
            trace.read(self.directory, compiler=COMPILER, cwd="/work")

    def test_the_trace_must_begin_with_the_compiler(self):
        with self.assertRaisesRegex(trace.Refused, "begin with the compiler"):
            self.read([f'execve({h("/other/rustc")}, [{h("rustc")}], 0x1 /* 1 vars */) = 0', END])

    def test_a_tracer_that_never_started_the_compiler_is_told_apart(self):
        self.write([START, END])
        self.assertTrue(trace.launched(self.directory, COMPILER))
        for name in self.directory.iterdir():
            name.unlink()
        self.write(["+++ exited with 1 +++"])
        self.assertFalse(trace.launched(self.directory, COMPILER))

    def test_the_command_writes_every_string_in_hex_one_file_per_thread(self):
        command = trace.command("/usr/bin/strace", "/trace")
        self.assertEqual(command[-1], "--")
        for option in ("-f", "--seccomp-bpf", "-y", "-xx", "-ff"):
            self.assertIn(option, command)
        self.assertEqual(command[command.index("-o") + 1], os.path.join("/trace", "t"))
        traced = command[command.index("-e", command.index("signal=none")) + 1].removeprefix("trace=").split(",")
        for kind in ("%file", "%process", "%network", "getdents64", "recvmsg", "pidfd_getfd"):
            self.assertIn(kind, traced)
