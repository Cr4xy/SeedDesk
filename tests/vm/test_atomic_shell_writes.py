"""
Tests `scripts/atomic_writes_check.py`'s `shell_writes` check (enforced by `make tree-check`).
Shell redirection `>` creates the target before writing bytes, causing concurrent waiters to read
empty or partial files.
"""

from __future__ import annotations

import os
from pathlib import Path
import sys
import unittest

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, os.fspath(ROOT / "scripts"))
from atomic_writes_check import MARKER, SHELL_RULE, shell_writes, working_tree_findings  # noqa: E402


def _rust(source: str) -> list[str]:
    return [line.split(": ", 1)[1] for line in shell_writes(Path("t.rs"), source)]


def _python(source: str) -> list[str]:
    return [line.split(": ", 1)[1] for line in shell_writes(Path("t.py"), source)]


class TheCheckerReadsShellInsideLiterals(unittest.TestCase):
    def test_it_refuses_the_two_shapes_the_flake_hunts_met(self):
        # Report #0011: the stand-in created `started` before printf filled it.
        self.assertEqual(_rust(r'''let script = "#!/bin/sh\nprintf '%s' \"$1\" > \"$(dirname \"$0\")/started\"\n";'''),
                         ["> $(dirname $0)/started (in `printf %s $1`)"])
        # Two waiters parsed `echo $$ > file` before the digits arrived.
        self.assertEqual(_python(r'''run(["sh", "-c", f"echo $$ > {shlex.quote(pid_file)}"])'''),
                         ["> {shlex.quote_pid_file_} (in `echo $$`)"])

    def test_it_accepts_a_sibling_renamed_over_the_target(self):
        self.assertEqual(_rust(r'''"#!/bin/sh\nd=$(dirname \"$0\")\nprintf '%s' \"$1\" > \"$d/started.new\" && mv -- \"$d/started.new\" \"$d/started\"\n"'''), [])
        self.assertEqual(_python(r'''f"printf %s {text} > {path}.new && command mv -f {path}.new {path}"'''), [])
        self.assertEqual(_python(r'''"echo $$ >> \"$f.tmp\"; mv \"${f}.tmp\" \"$f\""'''), [])
        # A rename from elsewhere can be a copy across file systems, never one step.
        self.assertEqual(_python(r'''"echo $$ > /tmp/pid && mv /tmp/pid \"$out\""'''), ["> /tmp/pid (in `echo $$`)"])
        self.assertEqual(_python(r'''"echo $$ > \"$f.new\" && mv \"$f.new\" \"$g\""'''), ["> $f.new (in `echo $$`)"])

    def test_it_accepts_what_cannot_be_read_half_written(self):
        for line in (
            "run 2>&1", "printf x >&2", "printf x 1>&2 2>&-", "printf x > /dev/null", "printf x &>/dev/null",
            "echo 0 > /proc/self/oom_score_adj", "echo 1 > /sys/fs/cgroup/x/cgroup.kill", "printf x > /dev/stderr",
            "tee >(cat) < in", ": > fence", "> fence", "true > fence", "while :; do : > $1; done",
        ):
            with self.subTest(line=line):
                self.assertEqual(_python(repr(line)), [])
        self.assertEqual(_python('"printf x > /dev/shm/state"'), ["> /dev/shm/state (in `printf x`)"])
        self.assertEqual(_python('"printf x >> log"'), [">> log (in `printf x`)"])
        self.assertEqual(_python('"exec 3> lock"'), ["3> lock (in `exec`)"])

    def test_an_exemption_names_a_reason_on_the_line_of_the_redirection(self):
        self.assertEqual(_python('"printf x >> log"  # atomic-write: exempt read after the writer exited'), [])
        self.assertEqual(_python('"printf x >> log"  # atomic-write: exempt'), [">> log (in `printf x`)"])
        self.assertEqual(_rust('"printf x >> log" // atomic-write: exempt read after the writer exited'), [])
        self.assertEqual(_rust('"printf x >> log"\n// atomic-write: exempt the next line is not this one'),
                         [">> log (in `printf x`)"])
        # Inside a multi-line literal the shell's own comment carries it, line by line.
        source = 'r#"\nprintf a >> log # atomic-write: exempt read after the writer exited\nprintf b > out\n"#'
        self.assertEqual(shell_writes(Path("t.rs"), source), ["t.rs:3: > out (in `printf b`)"])
        # After the closing quote, it covers every redirection that literal spells, and only those.
        source = ('let a = "printf a > one; \\\n         printf b > two"; // atomic-write: exempt read after exit\n'
                  'let b = "printf c > three";\n')
        self.assertEqual(shell_writes(Path("t.rs"), source), ["t.rs:3: > three (in `printf c`)"])
        source = ('script = (\n    "printf a > one\\n"\n    "printf b > two\\n"  # atomic-write: exempt read after exit\n)\n'
                  'other = """printf c > three\n"""  # atomic-write: exempt read after exit\n')
        self.assertEqual(shell_writes(Path("t.py"), source), ["t.py:2: > one (in `printf a`)"])

    def test_a_script_handed_to_another_shell_is_read_as_shell(self):
        self.assertEqual(
            _rust(r'''"setsid env -i /bin/sh -c 'echo $$ > \"$1\"; exec sleep infinity' child \"$1\" &"'''),
            ["> $1 (in `echo $$`)"])
        self.assertEqual(_python('''"sudo -u seedtest bash -ec \\"printf x > $state/status\\""'''),
                         ["> $state/status (in `printf x`)"])
        self.assertEqual(_python('''"trap 'printf %s $? > failed' EXIT"'''), ["> failed (in `printf %s $?`)"])
        self.assertEqual(_python('''"sh -c 'echo $$ > \\"$1.new\\" && mv -- \\"$1.new\\" \\"$1\\"' sh out"'''), [])
        # A quoted word that is not handed to a shell stays opaque.
        self.assertEqual(_python('''"printf '%s' 'a > b' > /dev/null"'''), [])

    def test_rust_literals_are_read_as_rust_spells_them(self):
        source = r'''let a = 'x'; let b = '"'; let c = '\''; fn f<'a>(_: &'a str) {}
/* "printf x > not-a-literal" /* nested */ "printf x > still-a-comment" */
// "printf x > not-a-literal-either"
let d = b"printf x > bytes";
let e = r##"printf "quoted" > "raw"# still raw"##;
let f = "printf \"%s\" x \
         > continued";
let g = "Vec<u8> -> Option<T> => a > b";
'''
        self.assertEqual(shell_writes(Path("t.rs"), source),
                         ["t.rs:4: > bytes (in `printf x`)", "t.rs:5: > raw# (in `printf quoted still raw`)",
                          "t.rs:7: > continued (in `printf %s x`)"])

    def test_python_literals_are_read_as_python_spells_them(self):
        source = r'''command = (
    "printf %s x "  # joined with the next line
    "> joined"
)
script = """#!/usr/bin/env python3
if count > limit:
    print(count)
"""
shell = """#!/bin/sh
mytool > out
"""
prose = "the sum of a > b; assert x > 0"
html = "<b>bold</b> > <i>it</i>"
quoted = 'printf "a > b" \'> c\''
'''
        self.assertEqual(shell_writes(Path("t.py"), source),
                         ["t.py:3: > joined (in `printf %s x`)", "t.py:10: > out (in `mytool`)"])

    def test_text_that_is_not_a_command_line_is_never_one(self):
        for literal in ("a -> b", "x => y", "if value > 4096:", "seeddesk > Rust", "html > body",
                        "<< /Type /Page >> /Contents", "Vec<u8>", "{} > {}", "{:?} > {:?}", "a >= b"):
            with self.subTest(literal=literal):
                self.assertEqual(_rust(f'"{literal}"'), [])
        # A placeholder may name the program, so this one is a command line.
        self.assertEqual(_rust('"{program} --flag > {path}"'), ["> {path} (in `{program} --flag`)"])


class RepositoryShellWritesAreAtomic(unittest.TestCase):
    def test_no_shell_line_in_the_working_tree_writes_a_file_in_place(self):
        found = [finding for _path, finding, rule in working_tree_findings(ROOT) if rule == SHELL_RULE]
        self.assertEqual(found, [], "write to a sibling name and rename it over the target "
                         "(`> \"$f.new\" && mv -- \"$f.new\" \"$f\"`), or, where nothing reads the file "
                         f"while it is written, end the line with `{MARKER} <reason>`")
