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

    def test_runtime_theme_name_leak_is_caught_against_the_base(self) -> None:
        self.checkout.write("crates/seeddesk-appearance/themes/original.json", "{}\n")
        self.checkout.write("crates/seeddesk-appearance/themes/vitrail/theme.json", "{}\n")
        self.git("add", "-A")
        self.git("commit", "-q", "-m", "themes")
        base = self.git("rev-parse", "HEAD")

        self.checkout.write("apps/settings/src/pages/appearance.rs", 'const BAD: &str = "vitrail";\n')
        problems = self.problems({"SEEDDESK_GATE_BASE_OID": base})
        self.assertEqual(len(problems), 1, problems)
        self.assertIn("apps/settings/src/pages/appearance.rs", problems[0])
        self.assertIn("'vitrail'", problems[0])


class BaselineHygieneTest(unittest.TestCase):
    """Zero legacy exceptions or retired crates in `config/theme-ratchet.json`."""

    def setUp(self) -> None:
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.checkout = Checkout(Path(self.directory.name))
        self.checkout.write("src/main.rs", "fn main() {}\n")
        self.checkout.write("crates/shell/src/lib.rs", "pub fn ok() {}\n")
        self.checkout.baseline({".": {"colours": 0, "radii": 0}, "crates/shell": {"colours": 0, "radii": 0}})

    def test_legacy_exclusion_tokens_are_refused(self) -> None:
        for bad in ("crates/seeddesk-render/src/effects/", "crates/seeddesk-reactive/src/"):
            self.checkout.baseline(
                {".": {"colours": 0, "radii": 0}, "crates/shell": {"colours": 0, "radii": 0}},
                excluded=["crates/shell/src/theme/", bad],
            )
            problems, _ = self.checkout.check()
            self.assertTrue(any("legacy exclusion" in p for p in problems), (bad, problems))

    def test_retired_packages_and_nonzero_engine_baselines_are_refused(self) -> None:
        self.checkout.baseline({
            ".": {"colours": 0, "radii": 0},
            "crates/shell": {"colours": 0, "radii": 0},
            "crates/seeddesk-reactive-background": {"colours": 0, "radii": 0},
        })
        problems, _ = self.checkout.check()
        self.assertTrue(any("retired package" in p for p in problems), problems)

        self.checkout.baseline({
            ".": {"colours": 0, "radii": 0},
            "crates/shell": {"colours": 0, "radii": 0},
            "crates/seeddesk-render": {"colours": 1, "radii": 0},
        })
        problems, _ = self.checkout.check()
        self.assertTrue(any("crates/seeddesk-render" in p and "must stay at 0" in p for p in problems), problems)

    def test_full_appearance_checkout_locks_exact_exclusions_and_engine_packages(self) -> None:
        packages = {".": {"colours": 0, "radii": 0}, "crates/shell": {"colours": 0, "radii": 0}}
        self.checkout.write("crates/seeddesk-appearance/Cargo.toml", PACKAGE.format(name="seeddesk-appearance"))
        packages["crates/seeddesk-appearance"] = {"colours": 0, "radii": 0}
        for pkg in theme_ratchet.ZERO_LITERAL_ENGINE_PACKAGES:
            self.checkout.write(f"{pkg}/Cargo.toml", PACKAGE.format(name=Path(pkg).name))
            self.checkout.write(f"{pkg}/src/lib.rs", "pub fn ok() {}\n")
            packages[pkg] = {"colours": 0, "radii": 0}
        for entry in sorted(theme_ratchet.ALLOWED_APPEARANCE_EXCLUDED):
            if entry.endswith("/"):
                self.checkout.write(f"{entry}mod_item.rs", "const X: u32 = 0xff112233;\n")
            else:
                self.checkout.write(entry, "const X: u32 = 0xff112233;\n")

        self.checkout.baseline(packages, excluded=sorted(theme_ratchet.ALLOWED_APPEARANCE_EXCLUDED))
        self.assertEqual(self.checkout.check()[0], [])

        # Any extra exclusion is refused immediately.
        self.checkout.baseline(
            packages,
            excluded=sorted(theme_ratchet.ALLOWED_APPEARANCE_EXCLUDED) + ["crates/shell/src/extra.rs"],
        )
        self.checkout.write("crates/shell/src/extra.rs", "pub fn extra() {}\n")
        problems, _ = self.checkout.check()
        self.assertTrue(any("unexpected excluded entries" in p for p in problems), problems)


class WorkspaceThemeNameTest(unittest.TestCase):
    """Workspace-wide runtime zero-theme-name check across crates/, src/, and apps/settings/."""

    def setUp(self) -> None:
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.checkout = Checkout(Path(self.directory.name))
        self.checkout.write("src/main.rs", 'const DEFAULT: &str = "original";\n')
        self.checkout.write("crates/shell/src/lib.rs", "pub fn ok() {}\n")
        self.checkout.write("crates/seeddesk-appearance/themes/original.json", "{}\n")
        self.checkout.write("crates/seeddesk-appearance/themes/vitrail/theme.json", "{}\n")
        self.checkout.write("crates/seeddesk-appearance/themes/paper/theme.json", "{}\n")
        self.checkout.write("crates/seeddesk-appearance/themes/sci-fi/theme.json", "{}\n")
        self.checkout.baseline({".": {"colours": 0, "radii": 0}, "crates/shell": {"colours": 0, "radii": 0}})

    def test_runtime_string_literals_skip_comments_and_tests_and_keep_runtime_strings(self) -> None:
        source = (
            '//! "module doc"\n'
            'const A: &str = "a \\" quote"; // "line comment"\n'
            '/* "block" /* "nested" */ "still" */\n'
            'fn first<\'a>(x: &\'a str) -> char { let _ = (\'"\', \'\\\'\', \'\\u{22}\', "b"); \'"\' }\n'
            '#[cfg(test)]\n'
            '#[path = "elsewhere.rs"]\n'
            'mod outside;\n'
            'struct S { #[cfg(test)] work: [&\'static str; 2], shown: &\'static str }\n'
            '#[cfg(test)]\n'
            'fn helper(one: u8, two: u8) -> [u8; 2] { let _ = "test {"; [one, two] }\n'
            'const C: &str = r#"c "raw" text"#;\n'
            'const D: &[u8] = b"d";\n'
            '#[cfg(test)]\n'
            'mod tests { const T: &str = "in tests"; fn f() { g("}"); } }\n'
            '#[test]\n'
            'fn solo() { let _ = "vitrail"; }\n'
            'const E: &str = r"e\\";\n'
        )
        texts = [text for _line, text in theme_ratchet.runtime_string_literals(source)]
        self.assertEqual(texts, ['a \\" quote', "b", 'c "raw" text', "d", "e\\"])

    def test_catches_shipped_theme_names_in_crates_src_and_settings(self) -> None:
        self.assertEqual(self.checkout.check()[0], [])

        for rel, snippet, expected in (
            ("crates/shell/src/bad.rs", 'const T: &str = "vitrail";\n', "'vitrail'"),
            ("src/compositor/bad.rs", 'const P: &str = "themes/sci-fi/theme.json";\n', "'sci-fi'"),
            ("apps/settings/src/pages/appearance.rs", 'const S: &str = "use paper theme";\n', "'paper'"),
        ):
            self.checkout.write(rel, snippet)
            problems, _ = self.checkout.check()
            self.assertEqual(len(problems), 1, (rel, problems))
            self.assertIn(rel, problems[0])
            self.assertIn(expected, problems[0])
            (self.checkout.root / rel).unlink()

    def test_ignores_themes_converter_tests_headless_and_physical_printer_paper_prose(self) -> None:
        self.checkout.write("crates/seeddesk-appearance/themes/vitrail/wasm-src/lib.rs", 'const X: &str = "vitrail";\n')
        self.checkout.write("crates/seeddesk-appearance/src/theme_convert.rs", 'const X: &str = "vitrail";\n')
        self.checkout.write("crates/seeddesk-appearance/src/theme_convert/map.rs", 'const X: &str = "sci-fi";\n')
        self.checkout.write("src/compositor/headless/scene.rs", 'const X: &str = "vitrail";\n')
        self.checkout.write("crates/shell/src/foo_tests.rs", 'const X: &str = "vitrail";\n')
        self.checkout.write(
            "crates/seeddesk-desktop/src/desktop/printing.rs",
            'const MSG: &str = "Print submits to CUPS; it does not confirm paper completion.";\n',
        )
        self.checkout.write(
            "apps/settings/src/pages/printers/app.rs",
            'const MSG: &str = "Choose paper size";\n',
        )
        self.assertEqual(self.checkout.check()[0], [])

        # Bare theme slug or another theme name in printing files is still refused.
        self.checkout.write("crates/seeddesk-desktop/src/desktop/printing.rs", 'const BAD: &str = "paper";\n')
        problems, _ = self.checkout.check()
        self.assertEqual(len(problems), 1, problems)
        self.assertIn("'paper'", problems[0])

    def test_incremental_changed_problems_scans_settings_and_new_manifests_without_os_walk(self) -> None:
        self.assertTrue(theme_ratchet.watched("apps/settings/src/pages/appearance.rs"))
        self.assertTrue(theme_ratchet.watched("crates/seeddesk-appearance/themes/cobalt/theme.json"))
        self.assertFalse(theme_ratchet.watched("apps/calculator/src/main.rs"))

        files = [
            "Cargo.toml",
            "crates/shell/Cargo.toml",
            "crates/shell/src/lib.rs",
            "src/main.rs",
            "config/theme-ratchet.json",
            "crates/seeddesk-appearance/themes/original.json",
            "crates/seeddesk-appearance/themes/vitrail/theme.json",
            "apps/settings/src/pages/appearance.rs",
        ]
        # Colour literals in apps/settings must NOT bleed into root `.` colour counts.
        clean_settings = b'const BTN: u32 = 0xff112233;\nconst OK: &str = "original";\n'
        self.checkout.write("apps/settings/src/pages/appearance.rs", clean_settings.decode())
        with mock.patch("os.walk", side_effect=AssertionError("os.walk must not run with listed")):
            self.assertEqual(
                theme_ratchet.changed_problems(
                    self.checkout.root,
                    files,
                    {"apps/settings/src/pages/appearance.rs": (None, clean_settings)},
                ),
                [],
            )

        bad_settings = b'const BAD: &str = "vitrail";\n'
        self.checkout.write("apps/settings/src/pages/appearance.rs", bad_settings.decode())
        with mock.patch("os.walk", side_effect=AssertionError("os.walk must not run with listed")):
            problems = theme_ratchet.changed_problems(
                self.checkout.root,
                files,
                {"apps/settings/src/pages/appearance.rs": (clean_settings, bad_settings)},
            )
        self.assertEqual(len(problems), 1, problems)
        self.assertIn("'vitrail'", problems[0])

        # Adding a brand-new theme manifest triggers a full workspace name check under `listed`.
        self.checkout.write("apps/settings/src/pages/appearance.rs", 'const OK: &str = "cobalt";\n')
        self.checkout.write("crates/seeddesk-appearance/themes/cobalt/theme.json", "{}\n")
        files_with_cobalt = files + ["crates/seeddesk-appearance/themes/cobalt/theme.json"]
        with mock.patch("os.walk", side_effect=AssertionError("os.walk must not run with listed")):
            problems = theme_ratchet.changed_problems(
                self.checkout.root,
                files_with_cobalt,
                {"crates/seeddesk-appearance/themes/cobalt/theme.json": (None, b"{}\n")},
            )
        self.assertEqual(len(problems), 1, problems)
        self.assertIn("'cobalt'", problems[0])

    def test_shipped_theme_manifests_refuse_legacy_motion_effect_blocks(self) -> None:
        clean = json.dumps({
            "motion": {
                "window_open": {"duration_ms": 200, "effect_material": {"id": "wipe"}},
                "window_close": None,
            }
        })
        self.checkout.write("crates/seeddesk-appearance/themes/paper/theme.json", clean + "\n")
        self.assertEqual(self.checkout.check()[0], [])

        legacy = json.dumps({
            "motion": {
                "window_close": {"duration_ms": 200, "effect": {"name": "burn"}},
            }
        })
        self.checkout.write("crates/seeddesk-appearance/themes/paper/theme.json", legacy + "\n")
        problems, _ = self.checkout.check()
        self.assertEqual(len(problems), 1, problems)
        self.assertIn("motion.window_close", problems[0])
        self.assertIn("legacy 'effect'", problems[0])

        files = [
            "Cargo.toml",
            "crates/shell/Cargo.toml",
            "crates/shell/src/lib.rs",
            "src/main.rs",
            "config/theme-ratchet.json",
            "crates/seeddesk-appearance/themes/original.json",
            "crates/seeddesk-appearance/themes/paper/theme.json",
        ]
        with mock.patch("os.walk", side_effect=AssertionError("os.walk must not run with listed")):
            inc_problems = theme_ratchet.changed_problems(
                self.checkout.root,
                files,
                {"crates/seeddesk-appearance/themes/paper/theme.json": (clean.encode(), legacy.encode())},
            )
        self.assertEqual(len(inc_problems), 1, inc_problems)
        self.assertIn("motion.window_close", inc_problems[0])

    def test_shipped_theme_manifests_refuse_retired_flourish_fields_anywhere(self) -> None:
        clean = json.dumps({
            "motion": {"window_open": {"duration_ms": 200, "effect_material": {"id": "wipe"}}},
            "particles": {"window_open": [{"from": "button", "toward": "middle"}]},
        })
        self.checkout.write("crates/seeddesk-appearance/themes/paper/theme.json", clean + "\n")
        self.assertEqual(self.checkout.check()[0], [])

        retired = json.dumps({
            "motion": {
                "window_minimise": {"duration_ms": 200, "flourish": "beam"},
                "window_maximise": {"duration_ms": 200, "flourish": "cathedral"},
            },
            "particles": {"window_open": [{"from": "front", "flourish": "embers"}]},
        })
        self.checkout.write("crates/seeddesk-appearance/themes/paper/theme.json", retired + "\n")
        problems, _ = self.checkout.check()
        self.assertEqual(len(problems), 3, problems)
        for place in (
            "motion.window_minimise.flourish",
            "motion.window_maximise.flourish",
            "particles.window_open[0].flourish",
        ):
            self.assertTrue(any(place in problem for problem in problems), (place, problems))
        self.assertTrue(all("retired shell flourish" in problem for problem in problems), problems)

        files = [
            "Cargo.toml",
            "crates/shell/Cargo.toml",
            "crates/shell/src/lib.rs",
            "src/main.rs",
            "config/theme-ratchet.json",
            "crates/seeddesk-appearance/themes/original.json",
            "crates/seeddesk-appearance/themes/paper/theme.json",
        ]
        with mock.patch("os.walk", side_effect=AssertionError("os.walk must not run with listed")):
            inc_problems = theme_ratchet.changed_problems(
                self.checkout.root,
                files,
                {"crates/seeddesk-appearance/themes/paper/theme.json": (clean.encode(), retired.encode())},
            )
        self.assertEqual(len(inc_problems), 3, inc_problems)
