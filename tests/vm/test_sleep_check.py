"""Tests scripts/sleep_check.py and enforces it via make tree-check: Clippy blocks compiled Rust
pauses, while sleep_check.py rejects Python sleeps, shell sleep N in scripts/literals, and
uncompiled Rust pauses.
"""

from __future__ import annotations

import unittest

from tree_check_test_support import ScannedPathsContractMixin, TreeCheckContractMixin
import sleep_check  # noqa: E402
from sleep_check import EXAMPLES, MARKER, findings  # noqa: E402


def _found(path: str, source: str) -> list[str]:
    return [finding.split(": ", 1)[1] for finding, _rule in findings(path, source.encode())]


class TheCheckerFindsEveryPause(TreeCheckContractMixin, ScannedPathsContractMixin, unittest.TestCase):
    check_module = sleep_check
    scanned_cases = [(
        ["tests/vm/vm_acceptance/keyboard.py", "tests/vm/vm_transport.py",
         "tests/vm/portal_client.py", "tests/vm/interactive_input.py",
         "tests/vm/vm_test.py", "tests/vm/test_vm_harness.py",
         "tests/vm/vm_acceptance_notes.py"],
        ["tests/vm/vm_test.py", "tests/vm/test_vm_harness.py",
         "tests/vm/vm_acceptance_notes.py"],
    )]
    repo_failure_message = (
        f"wait for the event itself, or mark a genuine exception with `{MARKER} <reason>` where it stands "
        "(scripts/sleep_check.py)"
    )

    def test_rust_pauses_are_refused_unless_marked_directly_above(self):
        self.assertEqual(_found("t.rs", "fn f() { std::thread::sleep(Duration::from_millis(5)); }\n"),
                         ["thread::sleep"])
        self.assertEqual(_found("t.rs", "fn f() { let _ = seeddesk_wait::pause(&bound); thread::park_timeout(d); }\n"),
                         ["seeddesk_wait::pause", "thread::park_timeout"])
        marked = ("fn f() {\n    #[allow(clippy::disallowed_methods)]\n"
                  f"    // {MARKER} the peer announces nothing\n    // when it is ready\n"
                  "    thread::sleep(Duration::from_millis(5));\n}\n")
        self.assertEqual(_found("t.rs", marked), [])
        # A marker without a reason, or one separated from the call by code, exempts nothing.
        self.assertEqual(_found("t.rs", f"// {MARKER}\nthread::sleep(d);\n"), ["thread::sleep"])
        self.assertEqual(_found("t.rs", f"// {MARKER} a reason\nlet x = 1;\nthread::sleep(d);\n"),
                         ["thread::sleep"])

    def test_a_marked_statement_covers_a_call_wrapped_onto_its_next_line(self):
        wrapped = ("fn f() {\n    #[allow(clippy::disallowed_methods)]\n"
                   f"    // {MARKER} the peer announces nothing\n    let _ =\n"
                   "        seeddesk_wait::pause(&bound);\n}\n")
        self.assertEqual(_found("t.rs", wrapped), [])
        # The statement before it ended, so the mark above that one covers nothing here.
        separate = (f"// {MARKER} a reason\nlet x = 1;\nlet _ =\n    seeddesk_wait::pause(&bound);\n")
        self.assertEqual(_found("t.rs", separate), ["seeddesk_wait::pause"])

    def test_a_pause_handed_on_or_imported_is_a_pause(self):
        self.assertEqual(_found("t.rs", "fn f() { follow(request, Instant::now, std::thread::sleep) }\n"),
                         ["thread::sleep"])
        self.assertEqual(_found("t.rs", "use std::thread::sleep;\n"), ["thread::sleep"])
        handed = ("fn f() {\n    #[allow(clippy::disallowed_methods)]\n"
                  f"    // {MARKER} the peer is asked again\n    let pause = std::thread::sleep;\n}}\n")
        self.assertEqual(_found("t.rs", handed), [])

    def test_rust_text_that_only_names_a_pause_is_none(self):
        self.assertEqual(_found("t.rs", '// thread::sleep(d) once stood here\nlet s = "thread::sleep(d)";\n'), [])
        self.assertEqual(_found("t.rs", "/* thread::sleep(d) */ fn sleepy() {}\n"), [])

    def test_shell_sleeps_in_rust_literals_are_refused_and_infinity_is_not(self):
        self.assertEqual(_found("t.rs", 'let s = "#!/bin/sh\\nwhile [ ! -e f ]; do sleep 0.05; done\\n";\n'),
                         ["sleep 0.05"])
        self.assertEqual(_found("t.rs", 'cmd.args(["-c", "echo ready; sleep 600"]);\n'), ["sleep 600"])
        self.assertEqual(_found("t.rs", 'cmd.args(["-c", "echo ready; exec sleep infinity"]);\n'), [])
        self.assertEqual(_found("t.rs", 'Command::new("/bin/sleep").arg("30");\n'), ["/bin/sleep 30"])
        self.assertEqual(_found("t.rs", 'Command::new("/bin/sleep").arg("infinity");\n'), [])
        self.assertEqual(_found("t.rs", f'let s = "sleep 1 # {MARKER} the guest offers no event";\n'), [])
        self.assertEqual(_found("t.rs", f'// {MARKER} the guest offers no event\nlet s = "sleep 1";\n'), [])
        # A Python program a Rust literal carries sleeps as Python does.
        self.assertEqual(_found("t.rs", 'let fake = "#!/usr/bin/python3\\nimport time\\ntime.sleep(0.1)\\n";\n'),
                         ["time.sleep"])

    def test_python_sleeps_are_refused_unless_marked(self):
        self.assertEqual(_found("t.py", "import time\ntime.sleep(0.1)\n"), ["time.sleep"])
        self.assertEqual(_found("t.py", "from time import sleep as nap\nnap(1)\n"), ["nap"])
        self.assertEqual(_found("t.py", "import asyncio\nasync def f():\n    await asyncio.sleep(1)\n"),
                         ["asyncio.sleep"])
        self.assertEqual(_found("t.py", "import time as t\nt.sleep(1)\n"), ["t.sleep"])
        self.assertEqual(_found("t.py", "import asyncio as aio\nasync def f():\n    await aio.sleep(1)\n"),
                         ["aio.sleep"])
        self.assertEqual(_found("t.py", f"import time as t\n# {MARKER} the guest announces nothing\nt.sleep(1)\n"),
                         [])
        self.assertEqual(_found("t.py", f"import asyncio as aio\nasync def f():\n"
                                      f"    await aio.sleep(1)  # {MARKER} the guest announces nothing\n"),
                         [])
        self.assertEqual(_found("t.py", f"import time\n# {MARKER} the guest announces nothing\ntime.sleep(1)\n"),
                         [])
        self.assertEqual(_found("t.py", f"import time\ntime.sleep(1)  # {MARKER} the guest announces nothing\n"),
                         [])
        self.assertEqual(_found("t.py", f"import time\n# {MARKER} a reason\nx = 1\ntime.sleep(1)\n"),
                         ["time.sleep"])
        # Naming it in prose or as an attribute of something else is no pause.
        self.assertEqual(_found("t.py", '"""time.sleep(1) once stood here."""\nevent.wait(1)\n'), [])

    def test_shell_sleeps_in_python_literals_and_scripts_are_refused(self):
        self.assertEqual(_found("t.py", 'run(["sh", "-c", "touch f; sleep 3"])\n'), ["sleep 3"])
        self.assertEqual(_found("t.py", 'run(["sleep", "5"])\n'), ["sleep 5"])
        self.assertEqual(_found("t.py", 'run(["sleep", "infinity"])\n'), [])
        self.assertEqual(_found("t.sh", "#!/bin/sh\nwhile :; do\n    sleep 0.01\ndone\n"), ["sleep 0.01"])
        self.assertEqual(_found("t.sh", f"#!/bin/sh\n# {MARKER} nothing announces it\nsleep 1\n"), [])
        self.assertEqual(_found("t.sh", "#!/bin/sh\n# sleep 1 is what this once did\nexec sleep infinity\n"), [])

    def test_only_the_checks_own_examples_go_unread(self):
        example = 'run(["sh", "-c", "touch f; sleep 3"])\n'
        self.assertEqual(_found("tests/vm/test_other.py", example), ["sleep 3"])
        self.assertEqual(_found(EXAMPLES, example), [])
        self.assertEqual(_found(EXAMPLES, "import time\ntime.sleep(1)\n"), ["time.sleep"])

    def test_vendored_sources_are_not_ours_to_mark(self):
        self.assertEqual(sleep_check.scanned(["third-party/x/src/lib.rs", "apps/a/third-party/y.py", "src/lib.rs",
                                              "scripts/run.sh", "sdscheduler/src/host.cpp", "README.md"]),
                         ["src/lib.rs", "scripts/run.sh", "sdscheduler/src/host.cpp"])

    def test_zero_fd_select_and_poll_are_refused_unless_marked(self):
        self.assertEqual(_found("t.py", "import select\nselect.select([], [], [], 0.2)\n"),
                         ["select.select([], [], [], ...)"])
        self.assertEqual(_found("t.py", "import select as s\ns.select((), (), (), 1)\n"),
                         ["s.select([], [], [], ...)"])
        self.assertEqual(_found("t.py", "from select import select as wait\nwait([], [], [], 0.1)\n"),
                         ["wait([], [], [], ...)"])
        # Blocking forever (3 args or None timeout) or watching a real fd is not a sleep.
        self.assertEqual(_found("t.py", "import select\nselect.select([], [], [])\n"), [])
        self.assertEqual(_found("t.py", "import select\nselect.select([], [], [], None)\n"), [])
        self.assertEqual(_found("t.py", "import select\nselect.select([sock], [], [], 0.2)\n"), [])
        self.assertEqual(_found("t.py", f"import select\n# {MARKER} external cadence\nselect.select([], [], [], 0.2)\n"),
                         [])
        self.assertEqual(_found("t.rs", "fn f() { unsafe { libc::poll(std::ptr::null_mut(), 0, 50); } }\n"),
                         ["libc::poll(0 fds)"])
        self.assertEqual(_found("t.rs", "fn f() { let _ = rustix::event::poll(&mut [], Some(&ts)); }\n"),
                         ["rustix::event::poll(0 fds)"])
        self.assertEqual(_found("t.rs", f"fn f() {{\n    // {MARKER} backoff\n    libc::poll(ptr::null_mut(), 0, 50);\n}}\n"),
                         [])
        self.assertEqual(_found("t.cpp", "void f() { poll(nullptr, 0, 50); }\n"), ["poll(0 fds)"])
        self.assertEqual(_found("t.cpp", "void f() { poll(NULL, 0, 100); }\n"), ["poll(0 fds)"])
        self.assertEqual(_found("t.cpp", "void f() { poll(nullptr, 0, -1); }\n"), [])
        self.assertEqual(_found("t.cpp", "void f() { poll(&pfd, 1, 50); }\n"), [])
        self.assertEqual(_found("t.cpp", f"void f() {{\n    // {MARKER} ssh poll\n    poll(nullptr, 0, 1000);\n}}\n"), [])
