#!/usr/bin/env python3

from __future__ import annotations

import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, os.fspath(ROOT / "scripts"))

import atomic_file  # noqa: E402
import theme_ratchet  # noqa: E402

PACKAGE = '[package]\nname = "{name}"\nversion = "0.1.0"\n'


class Checkout:

    def __init__(self, directory: Path) -> None:
        self.root = directory
        (self.root / "config").mkdir()
        self.write("Cargo.toml", PACKAGE.format(name="root"))
        self.write("crates/shell/Cargo.toml", PACKAGE.format(name="shell"))
        self.baseline({}, excluded=["crates/shell/src/theme/"])

    def write(self, relative: str, text: str) -> None:
        path = self.root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        atomic_file.write_text(path, text, encoding="utf-8")

    def baseline(self, packages: dict, excluded: list[str] | None = None) -> None:
        current = {"excluded": excluded if excluded is not None else self.recorded()["excluded"],
                   "packages": packages}
        self.write("config/theme-ratchet.json", json.dumps(current))

    def recorded(self) -> dict:
        return json.loads((self.root / "config/theme-ratchet.json").read_text(encoding="utf-8"))

    def check(self) -> tuple[list[str], str]:
        notes = io.StringIO()
        return theme_ratchet.check(self.root, out=notes), notes.getvalue()


class CountingTest(unittest.TestCase):
    def counts(self, source: str, name: str = "src/lib.rs") -> theme_ratchet.Counts:
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / name
            path.parent.mkdir(parents=True, exist_ok=True)
            atomic_file.write_text(path, source, encoding="utf-8")
            return theme_ratchet.count_directory(Path(directory))

    def test_every_written_form_of_a_colour_is_counted(self) -> None:
        counts = self.counts(
            "const PANEL: [u8; 4] = [26, 26, 26, 255];\n"
            "const TEXT: u32 = 0xffe8_ecf4;\n"
            "const EDGE: u32 = 0xFF2F4266;\n"
            "let ink = Color(0x1b, 0x1f, 0x26);\n"
            "let mark = Color::rgb(116, 178, 102);\n"
            'let css = "color: #1a1a1a; background: #00000070";\n'
        )
        self.assertEqual(counts.colours, 7, counts.found)
        self.assertEqual(counts.radii, 0)

    def test_what_only_looks_like_a_colour_is_left_alone(self) -> None:
        counts = self.counts(
            "let sizes = [300, 360, 480, 720];\n"
            "let triple = [1, 2, 3];\n"
            "const HASH: u32 = 0x811c_9dc5;\n"
            "let colour = rgba_of(palette);\n"
            "#[derive(Debug)]\nstruct Kept;\n"
        )
        self.assertEqual(counts.colours, 0, counts.found)

    def test_corner_radii_given_by_name_are_counted(self) -> None:
        counts = self.counts(
            "const RADIUS: i32 = 4;\n"
            "let shape = TabShape::Rounded { radius: 6 };\n"
            "let handle = Handle { handle_radius: 3, width: 2 };\n"
            "pub(super) const NODE_CORNER: f32 = 0.55;\n"
            "let corner = 2.0;\n"
            "fn a_rounded_box_is_drawn() {}\n"
            "let radius = metric(theme.radius);\n"
        )
        self.assertEqual(counts.radii, 5, counts.found)

    def test_comments_tests_and_content_are_not_counted(self) -> None:
        counts = self.counts(
            "/// The panel is [26, 26, 26, 255].\n"
            "const PANEL: [u8; 4] = shell_rgba(); // was [26, 26, 26, 255]\n"
            "const SERIES: [u8; 4] = [200, 40, 40, 255]; // theme-ratchet: content\n"
            "const KEPT: [u8; 4] = [1, 2, 3, 4];\n"
            "\n#[cfg(test)]\n\nmod tests {\n    const RADIUS: i32 = 4;\n    const X: u32 = 0xff00_0000;\n}\n"
        )
        self.assertEqual((counts.colours, counts.radii), (1, 0), counts.found)
        for name in ("src/tests.rs", "src/desktop/scene_tests.rs", "tests/fixture.rs", "src/tests/bar.rs"):
            self.assertEqual(self.counts("const X: u32 = 0xff00_0000;\n", name).colours, 0, name)

    def test_an_out_of_line_test_module_leaves_the_code_after_it_counted(self) -> None:
        counts = self.counts("#[cfg(test)]\nmod tests;\nconst X: u32 = 0xff00_0000;\n")
        self.assertEqual(counts.colours, 1)

    def test_individual_tests_in_a_helper_file_leave_production_code_counted(self) -> None:
        counts = self.counts(
            "const BEFORE: u32 = 0xff112233;\n"
            "#[test]\n"
            "fn draws_without_runtime_assets() {\n"
            '    assert!(text.draw(&mut canvas, 5, 40, "Password 中文", 22.0, 0xffffffff) > 0);\n'
            "    if ready { let radius = 3; }\n"
            "}\n"
            "const AFTER: u32 = 0xff445566;\n",
            "src/test_support.rs",
        )
        self.assertEqual((counts.colours, counts.radii), (2, 0), counts.found)
        self.assertEqual([(found.line, found.text) for found in counts.found],
                         [(1, "0xff112233"), (7, "0xff445566")])

    def test_test_function_boundaries_ignore_braces_in_literals_and_comments(self) -> None:
        counts = self.counts(
            "#[test]\n#[should_panic(expected = \"}\")]\n"
            'fn rejects_input() -> Result<(), Error> {\n'
            '    let strings = ("{", r##"}"##, b"{", c"}");\n'
            "    let character = '}'; /* } /* { */ } */ // }\n"
            "    let colour = 0xffffffff;\n"
            "    Ok(())\n"
            "} const AFTER: u32 = 0xff112233;\n"
            "#[test] fn another() { let radius = 4; }\n"
            "const RADIUS: u8 = 6;\n",
        )
        self.assertEqual((counts.colours, counts.radii), (1, 1), counts.found)
        self.assertEqual([found.line for found in counts.found], [8, 10])

    def test_an_attribute_in_a_literal_or_comment_does_not_hide_production_code(self) -> None:
        counts = self.counts(
            'let example = r#"#[test] fn fake() {"#;\n'
            "// #[test] fn fake() {\n"
            "fn draw() { let colour = 0xffffffff; }\n"
        )
        self.assertEqual(counts.colours, 1, counts.found)

    def test_one_directory_is_counted_wherever_it_lies_for_an_app_s_own_check(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            app = Path(directory) / "elsewhere" / "calculator"
            (app / "src").mkdir(parents=True)
            atomic_file.write_text(app / "src/theme.rs", "pub const KEY: u32 = 0xff2f_4266;\n", encoding="utf-8")
            (app / "target/debug").mkdir(parents=True)
            atomic_file.write_text(app / "target/debug/build.rs", "const X: u32 = 0xff00_0000;\n", encoding="utf-8")
            self.assertEqual(theme_ratchet.count_directory(app).as_record(), {"colours": 1, "radii": 0})
            out = io.StringIO()
            sys.stdout, saved = out, sys.stdout
            try:
                self.assertEqual(theme_ratchet.main(["count", os.fspath(app)]), 0)
            finally:
                sys.stdout = saved
            self.assertEqual(json.loads(out.getvalue()), {"colours": 1, "radii": 0})


class BaselineTest(unittest.TestCase):
    def setUp(self) -> None:
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.checkout = Checkout(Path(self.directory.name))
        self.checkout.write("crates/shell/src/lib.rs", "const PANEL: [u8; 4] = [26, 26, 26, 255];\n")
        self.checkout.write("src/main.rs", "fn main() {}\n")

    def test_each_file_counts_for_the_nearest_package_and_the_theme_is_left_out(self) -> None:
        self.checkout.write("crates/shell/src/theme/original.rs", "const PANEL: u32 = 0xff1a_1a1a;\n")
        self.checkout.write("apps/paint/src/palette.rs", "const RED: u32 = 0xffff_0000;\n")
        self.checkout.write("third-party/vendored/src/lib.rs", "const RED: u32 = 0xffff_0000;\n")
        self.checkout.write("apps/paint/Cargo.toml", PACKAGE.format(name="paint"))
        counts = theme_ratchet.count_packages(self.checkout.root, ("crates/shell/src/theme/",))
        self.assertEqual({package: found.as_record() for package, found in counts.items()},
                         {".": {"colours": 0, "radii": 0}, "crates/shell": {"colours": 1, "radii": 0}})

    def test_check_passes_at_the_baseline_and_names_a_package_that_dropped_below_it(self) -> None:
        self.checkout.baseline({".": {"colours": 0, "radii": 0}, "crates/shell": {"colours": 1, "radii": 0}})
        self.assertEqual(self.checkout.check(), ([], ""))
        self.checkout.baseline({".": {"colours": 0, "radii": 0}, "crates/shell": {"colours": 3, "radii": 0}})
        problems, notes = self.checkout.check()
        self.assertEqual(problems, [])
        self.assertIn("crates/shell: 1 literal colours, fewer than the 3 recorded", notes)

    def test_a_new_literal_fails_and_is_shown_where_it_stands(self) -> None:
        self.checkout.baseline({".": {"colours": 0, "radii": 0}, "crates/shell": {"colours": 1, "radii": 0}})
        self.checkout.write("crates/shell/src/menu.rs", "\nconst MENU: u32 = 0xff1a_201a;\n")
        problems, _ = self.checkout.check()
        self.assertEqual(len(problems), 1, problems)
        self.assertIn("crates/shell writes 2 literal colours, more than the 1 recorded", problems[0])
        self.assertIn("crates/shell/src/menu.rs:2: 0xff1a_201a", problems[0])
        self.assertIn(theme_ratchet.CONTENT_MARKER, problems[0])
        self.assertEqual(theme_ratchet.main(["--root", os.fspath(self.checkout.root), "check"]), 1)

    def test_a_package_without_a_recorded_count_fails_until_it_is_recorded(self) -> None:
        self.checkout.baseline({"crates/shell": {"colours": 1, "radii": 0}})
        problems, _ = self.checkout.check()
        self.assertEqual(len(problems), 1)
        self.assertIn(". has no recorded counts", problems[0])

    def test_record_lowers_adds_and_drops_but_never_raises(self) -> None:
        self.checkout.baseline({"crates/shell": {"colours": 4, "radii": 2}, "crates/gone": {"colours": 9, "radii": 0}})
        theme_ratchet.record(self.checkout.root)
        self.assertEqual(self.checkout.recorded(), {
            "excluded": ["crates/shell/src/theme/"],
            "packages": {".": {"colours": 0, "radii": 0}, "crates/shell": {"colours": 1, "radii": 0}},
        })
        self.checkout.write("crates/shell/src/menu.rs", "const RADIUS: i32 = 4;\n")
        with self.assertRaisesRegex(theme_ratchet.RatchetError, r"crates/shell: radii rose from 0 to 1"):
            theme_ratchet.record(self.checkout.root)
        self.assertEqual(self.checkout.recorded()["packages"]["crates/shell"], {"colours": 1, "radii": 0})

    def test_a_damaged_baseline_is_refused(self) -> None:
        self.checkout.write("config/theme-ratchet.json", json.dumps({"packages": {}}))
        with self.assertRaisesRegex(theme_ratchet.RatchetError, "excluded"):
            self.checkout.check()
        self.checkout.baseline({"crates/shell": {"colours": -1, "radii": 0}}, excluded=[])
        with self.assertRaisesRegex(theme_ratchet.RatchetError, "crates/shell"):
            self.checkout.check()


class ChangedFilesTest(unittest.TestCase):
    """`changed_problems`, which `make tree-check` runs on what a change touches."""

    def setUp(self) -> None:
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.checkout = Checkout(Path(self.directory.name))
        self.checkout.write("crates/shell/src/lib.rs", "const PANEL: [u8; 4] = [26, 26, 26, 255];\n")
        self.checkout.write("src/main.rs", "fn main() {}\n")
        self.checkout.baseline({".": {"colours": 0, "radii": 0}, "crates/shell": {"colours": 1, "radii": 0}},
                               excluded=["crates/shell/src/theme/"])
        self.files = ["Cargo.toml", "crates/shell/Cargo.toml", "crates/shell/src/lib.rs", "src/main.rs",
                      "config/theme-ratchet.json"]

    def problems(self, changes: dict[str, tuple[str | None, str | None]]) -> list[str]:
        encoded = {path: tuple(None if text is None else text.encode() for text in pair)
                   for path, pair in changes.items()}
        files = sorted(set(self.files) | {path for path, (_before, after) in changes.items() if after is not None})
        return theme_ratchet.changed_problems(self.checkout.root, files, encoded)

    def test_a_change_adding_no_literal_reads_nothing_more(self) -> None:
        # The package already stands above its baseline on disk; a change that adds
        # nothing cannot be what raised it, so the whole ratchet is not asked.
        self.checkout.write("crates/shell/src/menu.rs", "const MENU: u32 = 0xff1a_201a;\n")
        self.assertEqual(self.problems({"src/main.rs": ("fn main() {}\n", "fn main() { run(); }\n")}), [])
        moved = "const PANEL: [u8; 4] = [26, 26, 26, 255];\n"
        self.assertEqual(self.problems({"crates/shell/src/lib.rs": (moved, "fn f() {}\n"),
                                        "crates/shell/src/panel.rs": (None, moved)}), [])

    def test_a_change_adding_a_literal_has_the_ratchet_decide(self) -> None:
        added = "const MENU: u32 = 0xff1a_201a;\n"
        self.checkout.write("crates/shell/src/menu.rs", added)
        problems = self.problems({"crates/shell/src/menu.rs": (None, added)})
        self.assertEqual(len(problems), 1, problems)
        self.assertIn("crates/shell writes 2 literal colours, more than the 1 recorded", problems[0])
        for path, text in (("crates/shell/src/tests.rs", added),
                           ("crates/shell/src/theme/original.rs", added),
                           ("crates/shell/src/art.rs", "const RED: u32 = 0xffff_0000; // theme-ratchet: content\n")):
            self.assertEqual(self.problems({path: (None, text)}), [], path)

    def test_a_manifest_or_the_baseline_has_the_ratchet_decide(self) -> None:
        self.checkout.write("crates/extra/Cargo.toml", PACKAGE.format(name="extra"))
        problems = self.problems({"crates/extra/Cargo.toml": (None, PACKAGE.format(name="extra"))})
        self.assertEqual(len(problems), 1, problems)
        self.assertIn("crates/extra has no recorded counts", problems[0])
        self.checkout.baseline({".": {"colours": 0, "radii": 0}, "crates/shell": {"colours": 0, "radii": 0},
                                "crates/extra": {"colours": 0, "radii": 0}})
        problems = self.problems({"config/theme-ratchet.json": ("{}", "{}")})
        self.assertEqual(len(problems), 1, problems)
        self.assertIn("more than the 0 recorded", problems[0])

    def test_only_the_files_of_the_tree_count(self) -> None:
        # The tree check keeps a pass by what its tree lists (scripts/tree_check_memo.py): a file the tree does not
        # list, ignored output or a stray copy, changes nothing the ratchet says there.
        self.checkout.write("crates/shell/src/stray.rs", "const MENU: u32 = 0xff1a_201a;\n")
        self.checkout.write("crates/stray/Cargo.toml", PACKAGE.format(name="stray"))
        manifest = (self.checkout.root / "crates/shell/Cargo.toml").read_text()
        touched = {"crates/shell/Cargo.toml": (manifest, manifest)}
        self.assertEqual(self.problems(touched), [])
        self.files += ["crates/shell/src/stray.rs", "crates/stray/Cargo.toml"]
        with mock.patch("os.walk", side_effect=AssertionError("os.walk must not run when listed is provided")):
            problems = self.problems(touched)
        self.assertEqual(len(problems), 2, problems)
        self.assertIn("crates/shell writes 2 literal colours, more than the 1 recorded", " ".join(problems))
        self.assertIn("crates/stray has no recorded counts", " ".join(problems))


class TheTreeCheckRunsTheRatchetOnTheChange(unittest.TestCase):

    GIT_ENVIRONMENT = {
        "GIT_CONFIG_NOSYSTEM": "1",
        "GIT_CONFIG_GLOBAL": "/dev/null",
        "GIT_AUTHOR_NAME": "Test",
        "GIT_AUTHOR_EMAIL": "test@example.invalid",
        "GIT_COMMITTER_NAME": "Test",
        "GIT_COMMITTER_EMAIL": "test@example.invalid",
    }

    def setUp(self) -> None:
        self.directory = tempfile.TemporaryDirectory(prefix="theme-ratchet-")
        self.addCleanup(self.directory.cleanup)
        self.checkout = Checkout(Path(self.directory.name))
        self.checkout.write("crates/shell/src/lib.rs", "const PANEL: [u8; 4] = [26, 26, 26, 255];\n")
        self.checkout.baseline({".": {"colours": 0, "radii": 0}, "crates/shell": {"colours": 1, "radii": 0}})
        self.git("init", "-q", "-b", "main")
        self.git("add", "-A")
        self.git("commit", "-q", "-m", "base")
        self.base = self.git("rev-parse", "HEAD")

    def git(self, *arguments: str) -> str:
        completed = subprocess.run(["git", "-C", os.fspath(self.checkout.root), *arguments], capture_output=True,
                                   text=True, env={**os.environ, **self.GIT_ENVIRONMENT}, check=False)
        if completed.returncode != 0:
            raise AssertionError(f"git {arguments}: {completed.stderr}")
        return completed.stdout.strip()

    def problems(self, environment: dict[str, str]) -> list[str]:
        import test_jobs
        from test_job_model import WorkingTree

        snapshot = SimpleNamespace(tree=WorkingTree(self.checkout.root), definitions=SimpleNamespace(jobs=()))
        kept = {key: value for key, value in os.environ.items()
                if not key.startswith(("SEEDDESK_MUTATOR_", "SEEDDESK_GATE_", "SEEDDESK_APP_REPOSITORIES"))}
        with mock.patch.dict(os.environ, {**kept, **environment}, clear=True):
            return [str(problem) for problem in test_jobs.early_theme_problems(self.checkout.root, snapshot)]

    def test_a_rise_the_change_makes_is_found_against_the_base(self) -> None:
        self.checkout.write("crates/shell/src/menu.rs", "const MENU: u32 = 0xff1a_201a;\n")
        problems = self.problems({"SEEDDESK_GATE_BASE_OID": self.base})
        self.assertEqual(len(problems), 1, problems)
        self.assertIn("theme ratchet: crates/shell writes 2 literal colours", problems[0])

    def test_a_checkout_without_a_base_leaves_it_to_the_job(self) -> None:
        self.checkout.write("crates/shell/src/menu.rs", "const MENU: u32 = 0xff1a_201a;\n")
        self.assertEqual(self.problems({}), [])
