"""
Tests `atomic_file.py` and `atomic_writes_check.py`'s `python_writes` / `embedded_python_writes`
(enforced by `make tree-check`) so plain writes never expose empty or partial files to waiters.
String literals here are checker `EXAMPLES`, never executed programs.
"""

from __future__ import annotations

import functools
import os
from pathlib import Path
import stat
import sys
import tempfile
import textwrap
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, os.fspath(ROOT / "scripts"))
import atomic_file  # noqa: E402
from atomic_writes_check import (  # noqa: E402
    EMBEDDED_RULE, EXAMPLES, PYTHON_RULE, embedded_python_writes, python_writes, shell_writes,
    findings, tree_findings, working_tree_findings)


@functools.cache
def _working_tree() -> tuple[tuple[str, str, str], ...]:
    return tuple(working_tree_findings(ROOT))


def _refused(path: str, source: str) -> list[str]:
    return [finding.removeprefix(f"{path}:").removesuffix(" (in a Python program)")
            for finding in embedded_python_writes(path, source)]


class RepositoryWritesAreAtomic(unittest.TestCase):
    def test_dynamic_path_modes_use_the_mode_first_signature(self):
        refused = ["p.open(mode)", "Path(p).open(mode)", "p.open('w' if c else 'r')",
                   "p.open(mode, -1)", "p.open(mode, 1)", "p.open(get_mode())",
                   "p.open(*modes)", "p.open(mode=mode)", "p.open('w')"]
        accepted = ["p.open()", "p.open('r')", "p.open(mode, mode='r')",
                    "opener.open(request, timeout=5)", "self.open(child, 10, 2 | 16)",
                    "self.open(child, 9, 1)", "os.open(path, flags)", "Image.open(path)",
                    "p.open(mode) # atomic-write: exempt live FIFO",
                    "with atomic_file.replacing(p) as out: wave.open(out, 'wb')"]
        for source in refused + accepted:
            with self.subTest(source=source):
                expected = int(source in refused)
                self.assertEqual(len(python_writes('sample.py', source)), expected)
                self.assertEqual(len(findings('sample.py', source.encode())), expected)
                self.assertEqual(len(tree_findings({'sample.py': source.encode()})), expected)

    def test_embedded_dynamic_path_write_renames_its_receiver(self):
        for call, receiver in [("p.open(mode)", "p"), ("Path(p).open(mode)", "Path(p)"),
                               ("p.open('w' if c else 'r')", "p"), ("p.open(mode, -1)", "p")]:
            with self.subTest(call=call):
                program = f"{call}; {receiver}.rename(target)"
                self.assertEqual(_refused('sample.py', repr(program)), [])
                wrong = f"{call}; mode.rename(target)"
                self.assertEqual(len(_refused('sample.py', repr(wrong))), 1)

    def test_no_python_in_the_working_tree_writes_a_file_in_place(self):
        found = [finding for _path, finding, rule in _working_tree() if rule == PYTHON_RULE]
        self.assertEqual(found, [], "write these through scripts/atomic_file.py, or mark a line that "
                         "must write in place (a kernel file, a FIFO) with "
                         f"`# {atomic_file.EXEMPTION} <reason>`")

    def test_no_python_program_a_literal_carries_writes_a_file_in_place(self):
        found = [finding for _path, finding, rule in _working_tree() if rule == EMBEDDED_RULE]
        self.assertEqual(found, [], "write a sibling name and rename it over the target in the same program, "
                         "or mark a line that must write in place (a FIFO, a live log) with "
                         f"`{atomic_file.EXEMPTION} <reason>`")

    def test_the_checker_finds_every_plain_write_and_honours_a_reasoned_exemption(self):
        source = "\n".join([
            "path.write_text('x')",
            "path.write_bytes(b'x')",
            "open(path, 'w')",
            "open(path, mode='wb')",
            "Path(p).open('w')",
            "gzip.open(p, 'wt')",
            "open(path, mode)",
            "open(path)",
            "open(path, 'a')",
            "open(path, 'x')",
            "os.open(path, flags)",
            "path.write_text('x')  # atomic-write: exempt cgroup.kill is a kernel file",
            "path.write_text('x')  # atomic-write: exempt",
            "atomic_file.write_text(path, 'x')",
            "with atomic_file.replacing(path) as stream: pass",
            "tarfile.open(p, 'w:gz')",
            "tarfile.open(p, 'r:gz')",
            "tarfile.open(p)",
            "opener.open(request, timeout=5)",
            "self.open(child, 10, 2 | 16)",
            "with atomic_file.replacing(p, 'wb') as out, tarfile.open(p, 'w:gz', fileobj=out): pass",
            "with atomic_file.replacing(p, 'wb') as out, wave.open(out, 'wb'): pass",
            "wave.open(other, 'wb')",
        ])
        self.assertEqual([line.split(": ", 1)[0] for line in python_writes("t.py", source)],
                         [f"t.py:{line}" for line in (1, 2, 3, 4, 5, 6, 7, 13, 16, 23)])


    def test_module_opens_take_the_mode_after_a_literal_filename(self):
        for module in ("gzip", "bz2", "lzma", "tarfile", "wave"):
            mode = "w:gz" if module == "tarfile" else "wb"
            with self.subTest(module=module):
                call = f"{module}.open('artifact.bin', {mode!r})"
                self.assertEqual(python_writes("t.py", call), [f"t.py:1: open(..., {mode!r})"])
                self.assertEqual(python_writes("t.py", call + "  # atomic-write: exempt fixture"), [])
                self.assertEqual(python_writes("t.py", f"{module}.open('artifact.bin', 'rb')"), [])
                self.assertEqual(python_writes("t.py", call[:-1] + ", mode='rb')"), [])
                self.assertEqual(python_writes("t.py", f"{module}.open('artifact.bin', mode={mode!r})"),
                                 [f"t.py:1: open(..., {mode!r})"])
                # The embedded-program check must recognize the same filename
                # as a later rename, rather than treating the module as a Path.
                program = f"import os, {module}; {call}; os.replace('artifact.bin', 'published.bin')"
                self.assertEqual(_refused("t.py", repr(program)), [])
                self.assertEqual(_refused("t.py", repr(program.replace("'artifact.bin', 'published.bin'",
                                                                       "'other.bin', 'published.bin'"))),
                                 [f"1: open(..., {mode!r})"])
        for call in ("tarfile.open('artifact.bin', 'w:gz', fileobj=out)", "wave.open(out, 'wb')"):
            source = "with atomic_file.replacing('artifact.bin', 'wb') as out: " + call
            self.assertEqual(python_writes("t.py", source), [])
            self.assertEqual(_refused("t.py", repr(source)), [])

    def test_atomic_stream_exemptions_belong_to_live_consumer_calls(self):
        accepted = [
            "with atomic_file.replacing(p, 'wb') as out, wave.open(out, 'wb'): pass",
            "with atomic_file.replacing(p, 'wb') as out: tarfile.open(p, 'w:gz', fileobj=out)",
            "with atomic_file.replacing(p, 'wb') as out: wave.open(out, 'wb')",
            "with atomic_file.replacing(p, 'wb') as out: wave.open(f=out, mode='wb')",
        ]
        refused = [
            "def first():\n    with atomic_file.replacing(p) as out: pass\ndef second(out):\n    wave.open(out, 'wb')",
            "with atomic_file.replacing(p) as out:\n    wave.open(out, 'wb')\n    out = other",
            "with atomic_file.replacing(p) as out:\n    del out\n    wave.open(out, 'wb')",
            "with atomic_file.replacing(p) as out: pass\nwave.open(out, 'wb')",
            "with atomic_file.replacing(p) as out:\n    def nested():\n        wave.open(out, 'wb')",
            "with atomic_file.replacing(p) as out: (lambda: wave.open(out, 'wb'))",
            "with atomic_file.replacing(p) as out:\n    class Nested:\n        writer = wave.open(out, 'wb')",
            "with atomic_file.replacing(p) as out: [wave.open(out, 'wb') for _ in items]",
            "with atomic_file.replacing(p) as out: open(out, 'wb')",
            "with atomic_file.replacing(p) as out: tarfile.open(out, 'w:gz')",
        ]
        for source in accepted + refused:
            with self.subTest(source=source):
                count = 0 if source in accepted else 1
                self.assertEqual(len(python_writes('t.py', source)), count)
                self.assertEqual(len(_refused('t.py', repr(source))), count)


class PythonProgramsInsideLiterals(unittest.TestCase):
    """`embedded_python_writes`: Python's own writes, inside the programs that
    literals carry, which neither other check reads."""

    def test_it_refuses_the_flake_that_reached_canonical_and_accepts_its_repair(self):
        # The terminal pin test's `python3 -c` child before its repair: the
        # test read "" the moment the PID file existed.
        before = textwrap.dedent('''\
            source = ("import os; from pathlib import Path; "
                      f"Path({str(entered)!r}).touch(); "
                      + (hold if failure != "pin" else "")
                      + f"Path({str(birth)!r}).write_text(str(os.getpid())); "
                      + hold)
            ''')
        self.assertEqual(_refused("t.py", before), ["4: .write_text()"])
        self.assertEqual(python_writes("t.py", before), [])
        self.assertEqual(shell_writes(Path("t.py"), before), [])
        after = before.replace(
            'f"Path({str(birth)!r}).write_text(str(os.getpid())); "',
            'f"t=Path({str(birth)!r}).with_suffix(\'.pending\'); "\n'
            '          "t.write_text(str(os.getpid())); "\n'
            '          f"t.rename({str(birth)!r}); "')
        self.assertEqual(_refused("t.py", after), [])

    def test_a_rust_literal_carries_programs_as_rust_spells_them(self):
        source = r'''let stand_in = r#"#!/usr/bin/python3
import pathlib
pathlib.Path('pid').write_text('1')
"#;
let filter = format!("import json\nopen({path:?}, 'w').write(json.dumps({{}}))\n");
let continued = "import os\n\
                 open(p, 'wb').write(b'x')";
'''
        self.assertEqual(_refused("t.rs", source), ["3: .write_text()", "5: open(..., 'w')", "7: open(..., 'wb')"])
        self.assertEqual(shell_writes(Path("t.rs"), source), [])

    def test_a_python_literal_carries_programs_in_templates_and_chains(self):
        source = textwrap.dedent('''\
            STAND_IN = """#!/usr/bin/env python3
            from pathlib import Path
            Path({logs!r}).write_bytes({{"a": 1}})
            """
            child = ["python3", "-c", "import sys; open(sys.argv[1], 'w').write('ready')"]
            client = ("#!" + sys.executable + "\\nfrom pathlib import Path\\n"
                      + "Path(" + repr(marker) + ").write_text('executed')\\n")
            ''')
        self.assertEqual(_refused("t.py", source), ["3: .write_bytes()", "5: open(..., 'w')", "7: .write_text()"])
        self.assertEqual(python_writes("t.py", source), [])

    def test_shell_text_hands_programs_on(self):
        source = textwrap.dedent('''\
            guest.ssh(f"{catalog} --json | python3 -I -c 'import json, sys; "
                      f"json.dump(json.load(sys.stdin), open(\\"{target}\\", \\"w\\"))'")
            script = """#!/bin/sh
            python3 - "$1" <<'EOF'
            import pathlib, sys
            pathlib.Path(sys.argv[1]).write_text('started')
            EOF
            cat > "$1.new" <<'SCRIPT'
            #!/usr/bin/python3
            import os, pathlib
            pathlib.Path(os.environ['STATE'], 'pid').write_text(str(os.getpid()))
            SCRIPT
            mv -- "$1.new" "$1"
            """
            ''')
        self.assertEqual(_refused("t.py", source), ["2: open(..., 'w')", "6: .write_text()", "11: .write_text()"])
        self.assertEqual(shell_writes(Path("t.py"), source), [])
        nested = r'''let probe = r#"setsid sh -c 'python3 -c "import os; open(os.environ[\"OUT\"], \"w\").write(\"x\")"' &"#;'''
        self.assertEqual(_refused("t.rs", nested), ["1: open(..., 'w')"])
        inner = textwrap.dedent('''\
            PARENT = """
            import subprocess, sys
            subprocess.run([sys.executable, "-c",
                'import os; from pathlib import Path; Path(os.environ["HOME"], "child").write_text("x")'])
            """
            ''')
        self.assertEqual(_refused("t.py", inner), ["4: .write_text()"])

    def test_a_program_that_renames_what_it_wrote_publishes_it_whole(self):
        for program in (
            "import os; open(t, 'w').write(x); os.replace(t, p)",
            "import os; open(p + '.new', 'w').write(x); os.rename(p + '.new', p)",
            "from pathlib import Path; t = Path(p).with_name('.n'); t.write_text(x); t.replace(p)",
            "from pathlib import Path; Path(t).write_bytes(x); Path(t).rename(p)",
            "import atomic_file; atomic_file.write_text(p, x)",
            "open(log, 'a').write(x)",
            "import os; os.close(os.open(p, os.O_WRONLY | os.O_CREAT))",
            "from pathlib import Path; Path(p).touch()",
        ):
            with self.subTest(program=program):
                self.assertEqual(_refused("t.py", repr(program)), [])
        # A string's replace renames nothing, renaming another name publishes
        # nothing, and neither does a rename before the write (it moves the
        # old file away) or one in another function.
        for program in (
            "import os; open(p, 'w').write(x); p.replace('a', 'b')",
            "import os; open(p, 'w').write(x); os.replace(t, p)",
            "import os; os.rename(p, q); open(p, 'w').write(x)",
            "import os\ndef write():\n    open(p, 'w').write(x)\ndef retire():\n    os.rename(p, q)\n",
        ):
            with self.subTest(program=program):
                self.assertEqual(_refused("t.py", repr(program)), ["1: open(..., 'w')"])
        helper = textwrap.dedent('''\
            CHILD = """
            from pathlib import Path
            def publish(path, text):
                staged = path.with_name(path.name + '.partial')
                staged.write_text(text)
                staged.replace(path)
            publish(Path('pid'), '1')
            """
            ''')
        self.assertEqual(_refused("t.py", helper), [])

    def test_text_that_is_not_a_program_is_never_read_as_one(self):
        for source in (
            '"""Python\'s `Path.write_text` and `open(path, "w")` create the file first."""',
            '"let mut file = File::open(path)?; file.write_all(b\'x\')?;"',
            '"#!/bin/sh\\nexec python3 -c \\"$1\\" > /dev/null\\n"',
            # A placeholder can stand for any mode.
            'message = f"open(..., {mode.value!r})"',
            'template = "import os; open(p, {mode!r}).write(x)"',
        ):
            with self.subTest(source=source):
                self.assertEqual(_refused("t.py", source), [])
        self.assertEqual(_refused("t.py", repr("import os; open(p, mode).write(x)")),
                         ["1: an open() whose mode is not a literal"])

    def test_an_exemption_names_a_reason_on_a_line_of_the_write(self):
        source = ('program = """\nimport os\nopen(fifo, "w").write(x)  # atomic-write: exempt a FIFO the test reads\n'
                  'open(out, "w").write(x)\n"""\n')
        self.assertEqual(_refused("t.py", source), ["4: open(..., 'w')"])
        call = 'run(["python3", "-c", "open(fifo, \'w\').write(x)"])'
        self.assertEqual(_refused("t.py", call + "  # atomic-write: exempt a FIFO the test reads\n"), [])
        self.assertEqual(_refused("t.py", call + "  # atomic-write: exempt\n"), ["1: open(..., 'w')"])
        # After the closing quote of the piece the write starts in, for every
        # write that piece spells, and only those.
        source = ('first = """\nimport os\nopen(a, "w").write(x)\nopen(b, "w").write(x)\n"""  '
                  '# atomic-write: exempt FIFOs the test reads\n'
                  'second = "import os; open(c, \'w\').write(x)"\n')
        self.assertEqual(_refused("t.py", source), ["6: open(..., 'w')"])
        self.assertEqual(_refused("t.rs", 'let a = "import os\\nopen(a, \'w\').write(x)"; '
                                          '// atomic-write: exempt a FIFO the test reads\n'), [])

    def test_this_modules_own_literals_are_examples_never_programs(self):
        source = repr("import os; open(p, 'w').write(x)")
        self.assertEqual(embedded_python_writes(EXAMPLES, source), [])
        self.assertEqual(_refused("t.py", source), ["1: open(..., 'w')"])


class HelperPromises(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)

    def test_a_new_file_gets_the_plain_writes_mode_and_no_leftovers(self):
        plain, published = self.root / "plain", self.root / "published"
        plain.write_text("x")  # atomic-write: exempt the reference a plain write sets
        atomic_file.write_text(published, "x")
        self.assertEqual(stat.S_IMODE(published.stat().st_mode), stat.S_IMODE(plain.stat().st_mode))
        self.assertEqual(sorted(path.name for path in self.root.iterdir()), ["plain", "published"])

    def test_an_existing_file_keeps_its_mode_and_is_replaced_in_one_step(self):
        target = self.root / "script"
        atomic_file.write_text(target, "old")
        target.chmod(0o750)
        before = target.stat().st_ino
        self.assertEqual(atomic_file.write_bytes(target, b"new!"), 4)
        self.assertEqual(target.read_bytes(), b"new!")
        self.assertEqual(stat.S_IMODE(target.stat().st_mode), 0o750)
        self.assertNotEqual(target.stat().st_ino, before, "the content arrived by rename")

    def test_an_existing_targets_mode_caps_the_stage_before_content_is_written(self):
        target = self.root / "document"
        atomic_file.write_text(target, "old content")
        plain_mode = stat.S_IMODE(target.stat().st_mode) & 0o666
        for mode in (0o600, 0o644, 0o750):
            with self.subTest(mode=mode):
                target.chmod(mode)
                old_content = target.read_text()
                with atomic_file.replacing(target) as stream:
                    staged_mode = stat.S_IMODE(os.fstat(stream.fileno()).st_mode)
                    self.assertEqual(staged_mode, mode & plain_mode)
                    stream.write("new content")
                    stream.flush()
                    self.assertEqual(target.read_text(), old_content)
                    self.assertEqual(stat.S_IMODE(os.fstat(stream.fileno()).st_mode), staged_mode)
                self.assertEqual(target.read_text(), "new content")
                self.assertEqual(stat.S_IMODE(target.stat().st_mode), mode)
                self.assertEqual([path.name for path in self.root.iterdir()], ["document"])

    def test_a_symbolic_link_keeps_naming_the_file_it_named(self):
        real = self.root / "real"
        atomic_file.write_text(real, "old")
        link = self.root / "link"
        link.symlink_to(real)
        atomic_file.write_text(link, "new")
        self.assertTrue(link.is_symlink())
        self.assertEqual(real.read_text(), "new")

    def test_a_failed_stream_leaves_the_old_content_and_nothing_else(self):
        target = self.root / "document"
        atomic_file.write_text(target, "old")
        with self.assertRaises(RuntimeError):
            with atomic_file.replacing(target) as stream:
                stream.write("half")
                raise RuntimeError("writer failed")
        self.assertEqual(target.read_text(), "old")
        self.assertEqual([path.name for path in self.root.iterdir()], ["document"])

    def test_text_is_written_as_path_write_text_writes_it(self):
        target = self.root / "text"
        atomic_file.write_text(target, "a\nb", encoding="utf-16", newline="\r\n")
        self.assertEqual(target.read_bytes(), "a\r\nb".encode("utf-16"))
        with self.assertRaises(TypeError):
            atomic_file.write_text(target, b"bytes")

    def test_explicit_permissions_stage_and_fchmod_before_writing_or_renaming(self):
        for mask in (0o000, 0o022, 0o077):
            with self.subTest(umask=oct(mask)):
                previous = os.umask(mask)
                try:
                    target = self.root / f"private-{mask:o}.bin"
                    events: list[tuple[str, int]] = []
                    real_open = atomic_file.os.open
                    real_fchmod = atomic_file.os.fchmod
                    real_replace = atomic_file.os.replace

                    def traced_open(path, flags, mode=0o777, *args, **kwargs):
                        events.append(("open", mode))
                        return real_open(path, flags, mode, *args, **kwargs)

                    def traced_fchmod(fd, mode):
                        events.append(("fchmod", mode))
                        return real_fchmod(fd, mode)

                    def traced_replace(src, dst):
                        events.append(("replace", stat.S_IMODE(os.stat(src).st_mode)))
                        return real_replace(src, dst)

                    with patch.object(atomic_file.os, "open", side_effect=traced_open), \
                            patch.object(atomic_file.os, "fchmod", side_effect=traced_fchmod), \
                            patch.object(atomic_file.os, "replace", side_effect=traced_replace):
                        with atomic_file.replacing(target, "wb", permissions=0o600) as stream:
                            self.assertEqual(stat.S_IMODE(os.fstat(stream.fileno()).st_mode), 0o600)
                            self.assertEqual(events, [("open", 0o600), ("fchmod", 0o600)])
                            stream.write(b"secret")
                            events.append(("write", 6))
                    self.assertEqual(events, [("open", 0o600), ("fchmod", 0o600), ("write", 6), ("replace", 0o600)])
                    self.assertEqual(stat.S_IMODE(target.stat().st_mode), 0o600)
                    self.assertEqual(target.read_bytes(), b"secret")
                finally:
                    os.umask(previous)

    def test_explicit_permissions_override_existing_target_mode_and_clean_up_fchmod_errors(self):
        target = self.root / "existing.bin"
        atomic_file.write_bytes(target, b"public")
        target.chmod(0o644)
        atomic_file.write_bytes(target, b"private", permissions=0o600)
        self.assertEqual(stat.S_IMODE(target.stat().st_mode), 0o600)
        self.assertEqual(target.read_bytes(), b"private")

        text_target = self.root / "text-private.txt"
        atomic_file.write_text(text_target, "secret", permissions=0o600)
        self.assertEqual(stat.S_IMODE(text_target.stat().st_mode), 0o600)

        once_target = self.root / "once-private.bin"
        with atomic_file.replacing(once_target, "wb", replace=False, permissions=0o600) as stream:
            self.assertEqual(stat.S_IMODE(os.fstat(stream.fileno()).st_mode), 0o600)
            stream.write(b"once")
        self.assertEqual(stat.S_IMODE(once_target.stat().st_mode), 0o600)

        failed = self.root / "failed.bin"
        with patch.object(atomic_file.os, "fchmod", side_effect=OSError("fchmod failed")):
            with self.assertRaises(OSError):
                atomic_file.write_bytes(failed, b"never", permissions=0o600)
        self.assertFalse(failed.exists())
        self.assertFalse(any(path.name.startswith(".failed.bin.") for path in self.root.iterdir()))
