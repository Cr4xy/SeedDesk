"""Contract tests for scripts/clippy_early.py (make tree-check), which catches common Clippy
refusals in seconds before builds; CONFIRMED records exact findings from rust-toolchain.toml's
Clippy (// P required, // N forbidden).
"""

from __future__ import annotations

import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, os.fspath(ROOT / "scripts"))
import atomic_file  # noqa: E402
import clippy_early  # noqa: E402
from clippy_early import (  # noqa: E402
    APPS_CONFIGURATION,
    Build,
    Context,
    default_context,
    file_findings,
    packages_of,
    tree_findings,
    working_tree_findings,
)

GIT_ENVIRONMENT = {
    "GIT_CONFIG_NOSYSTEM": "1",
    "GIT_CONFIG_GLOBAL": "/dev/null",
    "GIT_AUTHOR_NAME": "Test",
    "GIT_AUTHOR_EMAIL": "test@example.invalid",
    "GIT_COMMITTER_NAME": "Test",
    "GIT_COMMITTER_EMAIL": "test@example.invalid",
}

# Clippy 1.99's verdict on every case, in seeddesk-sound (rust-version 1.95, edition 2021).
CONFIRMED = r"""#![allow(dead_code, unused_variables, clippy::needless_return, clippy::let_and_return)]

use std::fs;
use std::fs::File;
use std::time::{Instant, SystemTime};

mod fs2 {
    pub fn write() {}
}

fn disallowed() {
    std::fs::write("x", b"y").unwrap(); // P disallowed_methods
    fs::write("x", b"y").unwrap(); // P disallowed_methods
    let _f = File::create("x"); // P disallowed_methods
    let _w = std::fs::write::<&str, &str>; // P disallowed_methods
    let _all: Vec<_> = ["a"].iter().map(File::create).collect(); // P disallowed_methods
    #[allow(clippy::disallowed_methods)]
    std::fs::write("x", b"y").unwrap(); // N
    let _s = "std::fs::write(x)"; // N
    fs2::write(); // N
    let _t = Instant::now(); // P disallowed_methods
    let _u = SystemTime::now(); // P disallowed_methods
    assert!(std::fs::write("x", "y").is_ok()); // P disallowed_methods
}

#[allow(unused_macros)]
macro_rules! never_called {
    () => {
        std::fs::write("x", "y")
    };
}

mod local_write {
    fn write(_a: &str) {}
    fn calls() {
        write("x"); // N
    }
}

// type_complexity
fn tc_over(_x: Vec<Vec<Box<(u32, u32, u32, u32)>>>) {} // P type_complexity 300
fn tc_under(_x: Vec<Vec<(u32, u32)>>) {} // N 140
fn tc_boundary(_x: Vec<Vec<Box<(u32, u32, u32)>>>) {} // N 250
fn tc_sugar_250(_f: Box<dyn Fn(u32, u32, u32) -> Option<Vec<u32>>>) {} // N 250
fn tc_sugar_280(_f: Box<dyn Fn(u32, u32, u32, u32) -> Option<Vec<u32>>>) {} // P type_complexity 280
fn tc_pointer_240(_f: fn(Vec<u32>, Vec<u32>) -> Vec<Vec<u32>>) {} // N 240
fn tc_pointer_290(_f: fn(Vec<u32>, Vec<u32>, Vec<u32>) -> Vec<Vec<u32>>) {} // P type_complexity 290
fn tc_relative<T: Iterator>(_x: Vec<Vec<(T::Item, T::Item, u8)>>) {} // P type_complexity 280
fn tc_argument_impl(_x: impl Fn(Vec<Vec<Box<(u32, u32, u32, u32)>>>)) {} // N 10
fn tc_return_impl() -> impl Iterator<Item = Vec<Vec<Box<(u32, u32, u32, u32)>>>> { // P type_complexity 300
    std::iter::empty()
}
fn tc_binder(_f: &dyn for<'a> Fn(&'a u32) -> Vec<Vec<(u32, u32)>>) {} // P type_complexity 292
fn tc_reference(_x: &Vec<Vec<Box<(u32, u32, u32, u32)>>>) {} // P type_complexity 301
fn tc_array(_x: [Vec<Vec<(u32, u32, u32)>>; 4]) {} // N 250
struct TcField {
    a: Vec<Vec<Box<(u32, u32, u32, u32)>>>, // P type_complexity
}
struct TcTuple(Vec<Vec<Box<(u32, u32, u32, u32)>>>); // P type_complexity
enum TcEnum {
    A(Vec<Vec<Box<(u32, u32, u32, u32)>>>), // P type_complexity
    B { b: Vec<Vec<Box<(u32, u32, u32, u32)>>> }, // P type_complexity
}
trait TcTrait {
    fn required(&self, x: Vec<Vec<Box<(u32, u32, u32, u32)>>>); // P type_complexity
}
struct TcImplementor;
impl TcTrait for TcImplementor {
    fn required(&self, _x: Vec<Vec<Box<(u32, u32, u32, u32)>>>) {} // N trait impl
}
type TcAlias = Vec<Vec<Box<(u32, u32, u32, u32)>>>; // N alias
const TC_CONST: Option<Vec<Vec<Box<(u32, u32, u32, u32)>>>> = None; // P type_complexity 390
fn tc_let() {
    let _v: Vec<Vec<Box<(u32, u32, u32, u32)>>> = Vec::new(); // P type_complexity
}

// items_after_test_module
mod items_a {
    #[cfg(test)]
    mod tests {} // P items_after_test_module
    pub fn after() {}
}
mod items_b {
    #[cfg(test)]
    mod tests {} // N derive after
    #[derive(Debug)]
    pub struct After;
}
mod items_c {
    #[cfg(test)]
    mod tests {} // N module after
    pub mod later {}
}
mod items_d {
    #[cfg(test)]
    mod tests {} // P items_after_test_module
    pub use std::fmt::Debug;
}
mod items_e {
    #[cfg(all(test))]
    mod tests {} // N not exactly cfg(test)
    pub fn after() {}
}

// cloned_ref_to_slice_refs
fn take(_s: &[String]) {}
fn cloned() {
    let a = String::new();
    take(&[a.clone()]); // P cloned_ref_to_slice_refs
    let mut b = String::new();
    b.push('x');
    take(&[b.clone()]); // N mut
    let p = (String::new(), 1);
    take(&[p.0.clone()]); // P cloned_ref_to_slice_refs
    let d = String::new();
    assert_eq!(vec![String::new()], [d.clone()]); // P cloned_ref_to_slice_refs
    let v = vec![String::new()];
    take(&[v[0].clone()]); // N index
    take(&[a.clone(), a.clone()]); // N two
}

// chunks_exact_to_as_chunks
fn chunks(data: &[u8], n: usize, flag: bool) {
    for c in data.chunks_exact(4) { // P chunks_exact_to_as_chunks
        let _ = c;
    }
    let _k = data.chunks_exact(2 * 2).count(); // P chunks_exact_to_as_chunks
    let _m = data.chunks_exact(n).count(); // N variable
    let it = data.chunks_exact(4); // P chunks_exact_to_as_chunks
    let _b = if flag { data.chunks_exact(4) } else { data.chunks_exact(4) }; // N unified
}

// manual_is_multiple_of
fn multiple_len(bytes: &[u8]) -> bool {
    bytes.len() % 4 == 0 // P manual_is_multiple_of
}
fn multiple_cast(x: u32) -> bool {
    (x as u64) % 3 == 0 // P manual_is_multiple_of
}
fn multiple_local() -> bool {
    let w = vec![1u8];
    w.len() % 2 == 0 // N local
}
fn multiple_signed(x: i32) -> bool {
    x % 2 == 0 // N signed
}
struct Holder {
    items: Vec<u8>,
}
impl Holder {
    fn even(&self) -> bool {
        self.items.len() % 2 == 0 // P manual_is_multiple_of
    }
}

// collapsible_if
fn collapsible(a: bool, b: bool, c: bool) -> u32 {
    let mut x = 0;
    // P+1 collapsible_if
    if a {
        if b {
            x += 1;
        }
    }
    if a {
        // a note
        if b {
            x += 1;
        }
    } // N comment
    if a {
        if b {
            x += 1;
        }
    } else {
        x += 2;
    } // N outer else
    if a {
        if b {
            x += 1;
        } else {
            x += 3;
        }
    } // N inner else
    if let Some(y) = Some(x) {
        if b {
            x += y;
        }
    } // N let in 2021
    if a {
        x += 4;
    // P+1 collapsible_if
    } else if b {
        if c {
            x += 5;
        }
    }
    x
}
"""


FINDING = re.compile(r"t\.rs:(\d+): clippy::(\w+): ")


def _annotated(source: str) -> dict[int, set[str]]:
    expected: dict[int, set[str]] = {}
    for number, line in enumerate(source.split("\n"), 1):
        if "// P+1 " in line:
            expected.setdefault(number + 1, set()).add(line.split("// P+1 ")[1].split()[0])
        elif "// P " in line:
            expected.setdefault(number, set()).add(line.split("// P ")[1].split()[0])
    return expected


def _found(source: str, context: Context | None = None) -> dict[int, set[str]]:
    found: dict[int, set[str]] = {}
    for finding, _rule in file_findings("t.rs", source, context or default_context(rust_version=(1, 95))):
        parts = FINDING.match(finding)
        found.setdefault(int(parts.group(1)), set()).add(parts.group(2))
    return found


def _lints(source: str, context: Context | None = None) -> list[str]:
    return sorted(lint for lints in _found(source, context).values() for lint in lints)


class EveryRefusalIsClippys(unittest.TestCase):
    def test_the_reader_finds_what_clippy_found_and_nothing_else(self):
        expected = _annotated(CONFIRMED)
        self.assertEqual(sum(len(lints) for lints in expected.values()), 35)
        self.assertEqual(_found(CONFIRMED), expected)

    def test_a_replacement_newer_than_the_package_is_not_asked_for(self):
        source = ("fn f(data: &[u8]) -> bool {\n    let _k = data.chunks_exact(4).count();\n"
                  "    data.len() % 4 == 0\n}\n")
        self.assertEqual(_lints(source), ["chunks_exact_to_as_chunks", "manual_is_multiple_of"])
        self.assertEqual(_lints(source, default_context(rust_version=(1, 87))), ["manual_is_multiple_of"])
        self.assertEqual(_lints(source, default_context(rust_version=(1, 85))), [])

    def test_let_chains_collapse_only_where_the_edition_has_them(self):
        source = "fn f(a: Option<u8>, b: bool) {\n    if let Some(x) = a {\n        if b {\n            g(x);\n        }\n    }\n}\n"
        self.assertEqual(_lints(source), [])
        self.assertEqual(_lints(source, default_context(rust_version=(1, 88), edition=2024)), ["collapsible_if"])
        self.assertEqual(_lints(source, default_context(rust_version=(1, 87), edition=2024)), [])

    def test_the_apps_configuration_refuses_its_own_calls(self):
        apps = default_context(APPS_CONFIGURATION, rust_version=(1, 95))
        source = ("use std::time::Instant;\nfn f(fd: i32) {\n    let _t = Instant::now();\n"
                  "    let _ = rustix::fs::flock(fd, rustix::fs::FlockOperation::Unlock);\n}\n")
        self.assertEqual(_lints(source, apps), ["disallowed_methods"])
        self.assertEqual(_found(source, apps), {4: {"disallowed_methods"}})
        self.assertEqual(_found(source), {3: {"disallowed_methods"}})

    def test_libc_flock_the_struct_is_not_libc_flock_the_call(self):
        source = ("fn f(fd: i32) {\n    let mut lock: libc::flock = unsafe { std::mem::zeroed() };\n"
                  "    let _request = libc::flock { l_type: 0, ..lock };\n    lock.l_len = 0;\n"
                  "    unsafe { libc::flock(fd, libc::LOCK_UN) };\n}\n")
        self.assertEqual(_found(source), {5: {"disallowed_methods"}})

    def test_imports_decide_what_a_path_names(self):
        self.assertEqual(_lints("use std::fs as disk;\nfn f() { disk::write(\"a\", \"b\").unwrap(); }\n"),
                         ["disallowed_methods"])
        self.assertEqual(_lints("use std::fs::{self, write};\nfn f() { write(\"a\", \"b\").unwrap(); }\n"),
                         ["disallowed_methods"])
        self.assertEqual(_lints("use crate::store::fs;\nfn f() { fs::write(\"a\", \"b\").unwrap(); }\n"), [])
        self.assertEqual(_lints("fn f() { seeddesk_atomic_file::write(\"a\", \"b\").unwrap(); }\n"), [])
        # A `use` names no call, and a method of the same name is another function.
        self.assertEqual(_lints("use std::fs::write;\nfn f(out: &mut Vec<u8>) { out.write(b\"x\"); }\n"), [])


class OnlyTheCodeClippyLintsIsRead(unittest.TestCase):
    def test_an_allow_or_expect_covers_its_item_its_group_and_its_file(self):
        write = "std::fs::write(\"a\", \"b\").unwrap();"
        self.assertEqual(_lints(f"fn f() {{ {write} }}\n"), ["disallowed_methods"])
        self.assertEqual(_lints(f"#![allow(clippy::style)]\nfn f() {{ {write} }}\n"), [])
        self.assertEqual(_lints(f"#[expect(clippy::disallowed_methods)]\nfn f() {{ {write} }}\nfn g() {{ {write} }}\n"),
                         ["disallowed_methods"])
        self.assertEqual(_lints(f"fn f() {{\n    #[cfg_attr(test, allow(clippy::disallowed_methods))]\n    {write}\n}}\n"), [])
        complex_type = "fn f(_x: Vec<Vec<Box<(u32, u32, u32, u32)>>>) {}\n"
        self.assertEqual(_lints(complex_type), ["type_complexity"])
        self.assertEqual(_lints("#[allow(clippy::complexity)]\n" + complex_type), [])
        self.assertEqual(_lints("#[allow(clippy::all)]\n" + complex_type), [])

    def test_code_no_build_compiles_is_not_read(self):
        write = "std::fs::write(\"a\", \"b\").unwrap();"
        self.assertEqual(_lints(f"#[cfg(windows)]\nfn f() {{ {write} }}\n"), [])
        self.assertEqual(_lints(f"#[cfg(target_arch = \"aarch64\")]\nfn f() {{ {write} }}\n"), [])
        self.assertEqual(_lints(f"#[cfg(all(unix, not(windows)))]\nfn f() {{ {write} }}\n"), ["disallowed_methods"])
        test_only = f"#[cfg(test)]\nmod tests {{\n    fn f() {{ {write} }}\n}}\n"
        self.assertEqual(_lints(test_only), ["disallowed_methods"])
        library_only = Context(default_context().package, frozenset({Build(False)}))
        self.assertEqual(_lints(test_only, library_only), [])

    def test_macro_bodies_are_the_macros_to_read(self):
        self.assertEqual(_lints("macro_rules! m { () => { if a { if b { c() } } } }\n"), [])
        self.assertEqual(_lints("fn f() { quote! { std::fs::write(a, b) }; }\n"), [])
        self.assertEqual(_lints("fn f() { assert!(std::fs::write(\"a\", \"b\").is_ok()); }\n"), ["disallowed_methods"])

    def test_text_the_reader_cannot_take_apart_is_left_to_clippy(self):
        self.assertEqual(_lints("fn f() { let s = r#\"unterminated; std::fs::write(a, b); }\n"), [])
        self.assertEqual(_lints("fn f() { ( }\nfn g() { std::fs::write(a, b); }\n"), [])


PACKAGE = '[package]\nname = "demo"\nversion = "0.1.0"\nedition = "2021"\nrust-version = "1.95"\n'
CLIPPY_COMMAND = "./scripts/cargo.sh clippy --release -p demo --all-targets --all-features --locked -- -D warnings"


def _package(files: dict[str, str]) -> dict[str, str]:
    return {"Cargo.toml": PACKAGE, **files}


def _tree(files: dict[str, str], changed: list[str], commands: list[str] | None = None,
          all_features: bool = True) -> list[str]:
    """`path:line: lint` for every finding in a tree of one or more packages."""
    manifests = {path: clippy_early.tomllib.loads(text) for path, text in files.items()
                 if path.endswith("Cargo.toml")}
    families = {path: "shared" if path.startswith("crates/apps/") else "root" for path in manifests}
    command = CLIPPY_COMMAND if all_features else CLIPPY_COMMAND.replace(" --all-features", "")
    packages = packages_of(manifests, families, [command] if commands is None else commands)
    found = tree_findings(changed, list(files), lambda path: files[path].encode() if path in files else None,
                          packages)
    return [finding.split(": ", 1)[0] + ": " + finding.split(": ")[1] for _path, finding, _rule in found]


class TheTreeSaysWhatClippyLints(unittest.TestCase):
    """A file is read in the builds of the package a Clippy job names, found
    from the file up through the modules that declare it."""

    PACKAGE = PACKAGE
    CLIPPY = [CLIPPY_COMMAND]

    def test_a_test_module_file_reads_its_parents_imports(self):
        files = _package({
            "src/lib.rs": "use std::fs;\nmod store;\n#[cfg(test)]\n#[path = \"lib_tests.rs\"]\nmod tests;\n",
            "src/store.rs": "pub fn keep() {}\n",
            "src/lib_tests.rs": "use super::*;\n#[test]\nfn writes() {\n    fs::write(\"a\", \"b\").unwrap();\n}\n",
        })
        self.assertEqual(_tree(files, ["src/lib_tests.rs", "src/store.rs"]),
                         ["src/lib_tests.rs:4: clippy::disallowed_methods"])

    def test_a_module_under_a_cfg_no_build_has_is_not_read(self):
        files = _package({
            "src/lib.rs": "#[cfg(windows)]\nmod windows;\nmod linux;\n",
            "src/windows.rs": "pub fn f() { std::fs::write(\"a\", \"b\").unwrap(); }\n",
            "src/linux.rs": "pub fn f() { std::fs::write(\"a\", \"b\").unwrap(); }\n",
            "src/orphan.rs": "pub fn f() { std::fs::write(\"a\", \"b\").unwrap(); }\n",
        })
        self.assertEqual(_tree(files, ["src/windows.rs", "src/linux.rs", "src/orphan.rs"]),
                         ["src/linux.rs:1: clippy::disallowed_methods"])

    def test_a_package_no_clippy_job_names_is_not_read(self):
        write = "pub fn f() { std::fs::write(\"a\", \"b\").unwrap(); }\n"
        files = {
            "Cargo.toml": PACKAGE + '\n[workspace]\nmembers = ["crates/helper"]\n',
            "src/lib.rs": write,
            "crates/helper/Cargo.toml": PACKAGE.replace("demo", "helper"),
            "crates/helper/src/lib.rs": write,
            "crates/apps/shared/Cargo.toml": PACKAGE.replace("demo", "shared"),
            "crates/apps/shared/src/lib.rs": write,
        }
        changed = ["src/lib.rs", "crates/helper/src/lib.rs", "crates/apps/shared/src/lib.rs"]
        self.assertEqual(_tree(files, changed), ["src/lib.rs:1: clippy::disallowed_methods"])
        self.assertEqual(_tree(files, changed, commands=[]), [])

    def test_only_the_changed_files_are_read(self):
        files = _package({
            "src/lib.rs": "mod a;\nmod b;\n",
            "src/a.rs": "pub fn f() { std::fs::write(\"a\", \"b\").unwrap(); }\n",
            "src/b.rs": "pub fn g() { std::fs::write(\"a\", \"b\").unwrap(); }\n",
        })
        self.assertEqual(_tree(files, ["src/b.rs"]), ["src/b.rs:1: clippy::disallowed_methods"])


class TheGateReadsWhatItsChangeTouches(unittest.TestCase):
    """`scripts/test_jobs.py check` against a checkout's base."""

    def setUp(self) -> None:
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory(prefix="clippy-early-")))
        self._git("init", "-q", "-b", "main")
        self.base = self._commit(_package({
            "src/lib.rs": "mod old;\nmod new;\n",
            "src/old.rs": "pub fn f() { std::fs::write(\"a\", \"b\").unwrap(); }\n",
            "src/new.rs": "pub fn g() {}\n",
        }))

    def _git(self, *arguments: str) -> str:
        completed = subprocess.run(["git", "-C", os.fspath(self.root), *arguments], capture_output=True, text=True,
                                   env={**os.environ, **GIT_ENVIRONMENT}, check=False)
        if completed.returncode != 0:
            raise AssertionError(f"git {arguments}: {completed.stderr}")
        return completed.stdout.strip()

    def _write_new_violation(self) -> None:
        atomic_file.write_text(self.root / "src/new.rs",
                               "pub fn g() { std::fs::write(\"a\", \"b\").unwrap(); }\n", encoding="utf-8")

    def _commit(self, files: dict[str, str]) -> str:
        for path, text in files.items():
            target = self.root / path
            target.parent.mkdir(parents=True, exist_ok=True)
            atomic_file.write_text(target, text, encoding="utf-8")
        self._git("add", "-A")
        self._git("commit", "-q", "-m", "change")
        return self._git("rev-parse", "HEAD")

    def _problems(self, environment: dict[str, str]) -> list[str]:
        import test_jobs
        from test_job_model import Job, WorkingTree

        job = Job("clippy-demo", "check", CLIPPY_COMMAND, "Clippy over demo")
        snapshot = SimpleNamespace(tree=WorkingTree(self.root), definitions=SimpleNamespace(jobs=(job,)))
        kept = {key: value for key, value in os.environ.items()
                if not key.startswith(("SEEDDESK_MUTATOR_", "SEEDDESK_GATE_", "SEEDDESK_APP_REPOSITORIES"))}
        with mock.patch.dict(os.environ, {**kept, **environment}, clear=True):
            return [str(problem) for problem in test_jobs.early_clippy_problems(self.root, snapshot)]

    def test_a_changed_file_is_read_and_an_unchanged_one_is_not(self):
        self._write_new_violation()
        problems = self._problems({"SEEDDESK_GATE_BASE_OID": self.base})
        self.assertEqual(len(problems), 1, problems)
        self.assertIn("src/new.rs:1: clippy::disallowed_methods", problems[0])

    def test_a_checkout_without_a_base_leaves_it_to_clippy(self):
        self._write_new_violation()
        self.assertEqual(self._problems({}), [])


# rustc's verdict on every case, through the Clippy job of seeddesk-sound
# (rust-version 1.95, edition 2021), as `src/probe.rs` below its `lib.rs`.
CONFIRMED_RUSTC = r"""#![allow(clippy::all)]

#[allow(dead_code)]
mod helper {
    pub fn one() -> u8 { 1 }
    pub fn two() -> u8 { 2 }
    pub fn three() -> u8 { 3 }
    pub fn four() -> u8 { 4 }
    pub const LIMIT: u8 = 4;
    pub struct Thing;
    pub trait Speak { fn speak(&self) -> u8 { 5 } }
    impl Speak for Thing {}
}

macro_rules! call_four {
    () => {
        four()
    };
}

#[allow(dead_code)]
mod imports {
    mod unused_plain {
        use crate::probe::helper::one; // P unused_imports
        pub(crate) fn keep() {}
    }
    mod unused_type {
        use crate::probe::helper::Thing; // P unused_imports
        pub(crate) fn keep() {}
    }
    mod used_in_format {
        use crate::probe::helper::LIMIT; // N
        pub(crate) fn show() -> String { format!("{LIMIT}") }
    }
    mod used_by_trait_method {
        use crate::probe::helper::{Speak, Thing}; // N
        pub(crate) fn talk() -> u8 { Thing.speak() }
    }
    mod used_by_a_macro {
        use crate::probe::helper::four; // N
        pub(crate) fn expand() -> u8 { call_four!() }
    }
    mod used_only_by_tests {
        use crate::probe::helper::two; // P unused_imports
        #[cfg(test)]
        mod tests {
            use super::*;
            #[test]
            fn t() { assert_eq!(two(), 2); }
        }
    }
    mod named_in_a_comment {
        use crate::probe::helper::three; // P unused_imports
        // three
        pub(crate) fn keep() {}
    }
    mod glob_exported {
        use crate::probe::helper::one; // P unused_imports
        pub(crate) fn marker() {}
    }
    pub(crate) use glob_exported::*; // N
    use crate::probe::helper::one; // N
    pub(crate) fn root_uses_one() -> u8 {
        marker();
        one()
    }
    mod used_by_itself {
        use crate::probe::helper::two; // N
        pub(crate) fn keep() -> u8 { two() }
    }
}

mod dead {
    pub(crate) fn only_tests() -> u8 { 1 } // P dead_code
    fn private_only_tests() -> u8 { 2 } // P dead_code
    pub(crate) fn used() -> u8 { 3 } // N
    pub(crate) fn chain_a() -> u8 { chain_b() } // P dead_code
    fn chain_b() -> u8 { 4 } // P dead_code
    pub(super) fn after_test_macro() -> u8 { 5 } // N
    pub(crate) struct Holder;
    impl Holder {
        pub(crate) fn method_only_tests(&self) -> u8 { 6 } // P dead_code
        fn private_method_used(&self) -> u8 { 7 } // N
        pub(crate) fn uses_private(&self) -> u8 { self.private_method_used() } // N
    }
    pub(crate) fn field_named() -> u8 { 8 } // P dead_code
    pub(crate) struct Fielded {
        pub(crate) field_named: u8,
    }
    pub(crate) fn named_in_string() -> u8 { 9 } // P dead_code
    pub(crate) fn named_by_path_string() -> u8 { 10 } // N
    #[cfg(test)]
    thread_local! { static X: u8 = 0; }
    pub(crate) fn caller() -> u8 {
        let _message = "named_in_string is only text";
        let by_path: fn() -> u8 = named_by_path_string;
        used() + after_test_macro() + Fielded { field_named: 1 }.field_named + Holder.uses_private() + by_path()
    }
    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn t() {
            let total = only_tests() + private_only_tests() + chain_a() + Holder.method_only_tests()
                + field_named() + named_in_string();
            assert!(total > 0);
        }
    }
}

pub fn probe_entry() -> u8 {
    dead::caller() + imports::root_uses_one()
}
"""


class EveryRustcRefusalIsRustcs(unittest.TestCase):

    def test_the_reader_finds_what_rustc_found_and_nothing_else(self):
        expected = {f"src/probe.rs:{line}: {lints.pop()}" for line, lints in _annotated(CONFIRMED_RUSTC).items()}
        self.assertEqual(len(expected), 12)
        found = _tree(_package({"src/lib.rs": "pub mod probe;\n", "src/probe.rs": CONFIRMED_RUSTC}),
                      ["src/probe.rs"])
        self.assertEqual(set(found), expected)
        self.assertEqual(len(found), len(expected))

    def test_an_import_a_module_below_uses_outside_its_tests_is_used(self):
        files = _package({
            "src/lib.rs": "use std::path::PathBuf;\nmod child;\n#[cfg(test)]\nmod tests;\npub fn f() {}\n",
            "src/child.rs": "use super::*;\npub fn g() -> PathBuf { PathBuf::new() }\n",
            "src/tests.rs": "",
        })
        self.assertEqual(_tree(files, ["src/lib.rs"]), [])
        files["src/child.rs"] = "pub fn g() {}\n"
        files["src/tests.rs"] = "use super::*;\n#[test]\nfn t() { let _ = PathBuf::new(); }\n"
        self.assertEqual(_tree(files, ["src/lib.rs"]), ["src/lib.rs:1: unused_imports"])

    def test_an_import_a_macro_may_name_is_left_to_rustc(self):
        files = _package({
            "src/lib.rs": "#[macro_use]\nmod macros;\nmod user;\npub fn f() {}\n",
            "src/macros.rs": "macro_rules! stamp { () => { identity() }; }\n",
            "src/user.rs": "use crate::stamp::identity;\npub fn g() { stamp!(); }\n",
        })
        self.assertEqual(_tree(files, ["src/user.rs"]), [])
        files["src/user.rs"] = "use crate::stamp::identity;\npub fn g() { other!(); }\n"
        self.assertEqual(_tree(files, ["src/user.rs"]), [])
        files["src/user.rs"] = "use crate::stamp::identity;\npub fn g() { println!(); }\n"
        self.assertEqual(_tree(files, ["src/user.rs"]), ["src/user.rs:1: unused_imports"])

    def test_an_import_that_may_be_a_trait_or_a_reexport_is_left_to_rustc(self):
        files = _package({"src/lib.rs": ("mod user;\npub struct Local;\npub trait Shared {}\n"
                                         "pub use external_dep::reexported;\n"),
                          "src/user.rs": ""})
        for import_, expected in (("use anyhow::Context;", []), ("use crate::Shared;", []),
                                  ("use crate::reexported::Local;", []),
                                  ("pub(crate) use std::path::Path;", []),
                                  ("use crate::Local;", ["src/user.rs:1: unused_imports"]),
                                  ("use std::collections::HashMap;", ["src/user.rs:1: unused_imports"])):
            files["src/user.rs"] = import_ + "\npub fn g() {}\n"
            self.assertEqual(_tree(files, ["src/user.rs"]), expected, import_)

    def test_an_import_inside_a_test_function_belongs_only_to_the_test_build(self):
        files = _package({
            "src/lib.rs": ("#[test]\nfn t() {\n    use std::path::PathBuf;\n"
                           "    let _ = PathBuf::new();\n}\n"),
        })
        self.assertEqual(_tree(files, ["src/lib.rs"]), [])
        files["src/lib.rs"] = "#[test]\nfn t() {\n    use std::path::PathBuf;\n}\n"
        self.assertEqual(_tree(files, ["src/lib.rs"]), ["src/lib.rs:3: unused_imports"])

    def test_a_function_a_shared_or_included_file_calls_is_used(self):
        files = _package({
            "src/lib.rs": "mod a;\n#[path = \"../shared/b.rs\"]\nmod b;\npub fn f() { b::g(); }\n",
            "src/a.rs": "pub(crate) fn helper() {}\n",
            "shared/b.rs": "pub(crate) fn g() { crate::a::helper(); }\n",
        })
        self.assertEqual(_tree(files, ["src/a.rs"]), [])
        del files["shared/b.rs"]
        files["src/lib.rs"] = "mod a;\nmod b {\n    include!(\"b_body.rs\");\n}\npub fn f() { b::g(); }\n"
        files["src/b_body.rs"] = "pub(crate) fn g() { crate::a::helper(); }\n"
        self.assertEqual(_tree(files, ["src/a.rs"]), [])
        files["src/lib.rs"] = "mod a;\n#[cfg(test)]\nmod b {\n    include!(\"b_body.rs\");\n}\npub fn f() {}\n"
        self.assertEqual(_tree(files, ["src/a.rs"]), ["src/a.rs:1: dead_code"])

    def test_dead_code_is_left_to_rustc_where_this_reader_cannot_see_every_call(self):
        dead = {"src/lib.rs": "mod a;\npub fn f() {}\n", "src/a.rs": "pub(crate) fn helper() {}\n"}
        self.assertEqual(_tree(_package(dead), ["src/a.rs"]), ["src/a.rs:1: dead_code"])
        generated = {**dead, "src/lib.rs": dead["src/lib.rs"] + 'include!(concat!(env!("OUT_DIR"), "/x.rs"));\n'}
        self.assertEqual(_tree(_package(generated), ["src/a.rs"]), [])
        self.assertEqual(_tree(_package(dead), ["src/a.rs"], all_features=False), [])
        for allowed in ("#[allow(dead_code)]\n", "#[allow(unused)]\n", "#[expect(dead_code)]\n"):
            files = _package({**dead, "src/a.rs": allowed + dead["src/a.rs"]})
            self.assertEqual(_tree(files, ["src/a.rs"]), [], allowed)

    def test_a_trait_s_methods_and_an_exported_function_are_never_dead(self):
        files = _package({
            "src/lib.rs": "mod a;\npub fn f() {}\n",
            "src/a.rs": ("pub(crate) struct S;\npub(crate) trait T { fn m(&self) {} }\n"
                         "impl T for S { fn m(&self) {} }\nimpl std::fmt::Debug for S {\n"
                         "    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result { Ok(()) }\n}\n"
                         "pub fn exported() {}\npub(crate) fn uses() -> S { S }\n"),
        })
        self.assertEqual(_tree(files, ["src/a.rs"]), ["src/a.rs:8: dead_code"])

    def test_serde_with_adapter_in_production_marks_serialize_and_deserialize_used(self):
        adapter = ("mod weave {\n"
                   "    fn helper() {}\n"
                   "    pub(super) fn serialize() { helper(); }\n"
                   "    pub(super) fn deserialize() {}\n"
                   "}\n")
        for label, consumer, expected in (
            ("struct_with_unrelated_dead",
             "#[derive(Serialize, Deserialize)]\npub struct Layer {\n"
             "    #[serde(with = \"weave\")]\n    pub x: u8,\n}\n"
             "pub(super) fn unrelated_only_tests() {}\n",
             ["src/a.rs:11: dead_code"]),
            ("combined_and_nested_serde_args",
             "#[derive(Serialize, Deserialize)]\npub struct Layer {\n"
             "    #[serde(default, rename(serialize = \"a\", deserialize = \"b\"), with = \"weave\")]\n"
             "    pub x: u8,\n}\n",
             []),
            ("enum_tuple_variant",
             "#[derive(Serialize, Deserialize)]\npub enum Layer {\n"
             "    Tuple(#[serde(with = \"weave\")] u8),\n}\n",
             []),
            ("enum_struct_variant",
             "#[derive(Serialize, Deserialize)]\npub enum Layer {\n"
             "    Named {\n        #[serde(default, with = \"weave\")]\n        x: u8,\n    },\n}\n",
             []),
            ("cfg_attr_feature_serde_with",
             "#[derive(Serialize, Deserialize)]\npub struct Layer {\n"
             "    #[cfg_attr(feature = \"extra\", serde(default, with = \"weave\"))]\n    pub x: u8,\n}\n",
             []),
        ):
            files = _package({
                "src/lib.rs": "mod a;\npub fn f() {}\n",
                "src/a.rs": adapter + consumer,
            })
            self.assertEqual(_tree(files, ["src/a.rs"]), expected, label)
        # Cross-file use where the consumer file never writes lowercase `serialize` or `deserialize`.
        cross_file = _package({
            "src/lib.rs": "mod weave;\nmod layer;\npub fn f() {}\n",
            "src/weave.rs": ("fn helper() {}\n"
                             "pub(crate) fn serialize() { helper(); }\n"
                             "pub(crate) fn deserialize() {}\n"),
            "src/layer.rs": ("#[derive(Serialize, Deserialize)]\n"
                             "pub struct Layer {\n"
                             "    #[serde(with = \"crate::weave\")]\n"
                             "    pub x: u8,\n"
                             "}\n"),
        })
        self.assertEqual(_tree(cross_file, ["src/weave.rs"]), [])

    def test_serde_with_adapter_only_in_tests_is_still_dead(self):
        adapter = ("mod weave {\n"
                   "    pub(super) fn serialize() {}\n"
                   "    pub(super) fn deserialize() {}\n"
                   "}\n")
        expected = ["src/a.rs:2: dead_code", "src/a.rs:3: dead_code"]
        for label, body in (
            ("cfg_test_mod",
             "#[cfg(test)]\nmod tests {\n    #[derive(Serialize, Deserialize)]\n"
             "    struct T {\n        #[serde(with = \"super::weave\")]\n        x: u8,\n    }\n}\n"),
            ("cfg_test_struct",
             "#[cfg(test)]\n#[derive(Serialize, Deserialize)]\n"
             "struct T {\n    #[serde(with = \"weave\")]\n    x: u8,\n}\n"),
            ("test_fn_local_struct",
             "#[test]\nfn roundtrip() {\n    #[derive(Serialize, Deserialize)]\n"
             "    struct T {\n        #[serde(with = \"weave\")]\n        x: u8,\n    }\n}\n"),
            ("cfg_attr_test_serde_with",
             "#[derive(Serialize, Deserialize)]\npub struct Layer {\n"
             "    #[cfg_attr(test, serde(with = \"weave\"))]\n    pub x: u8,\n}\n"),
            ("comment_and_string_not_attributes",
             "// #[serde(with = \"weave\")]\n"
             "pub const DOC: &str = \"#[serde(with = \\\"weave\\\")]\";\n"),
        ):
            files = _package({
                "src/lib.rs": "mod a;\npub fn f() {}\n",
                "src/a.rs": adapter + body,
            })
            self.assertEqual(_tree(files, ["src/a.rs"]), expected, label)
        separate_test_file = _package({
            "src/lib.rs": "mod weave;\n#[cfg(test)]\nmod tests;\npub fn f() {}\n",
            "src/weave.rs": "pub(crate) fn serialize() {}\npub(crate) fn deserialize() {}\n",
            "src/tests.rs": ("#[derive(Serialize, Deserialize)]\n"
                             "struct T {\n    #[serde(with = \"crate::weave\")]\n    x: u8,\n}\n"),
        })
        self.assertEqual(_tree(separate_test_file, ["src/weave.rs"]),
                         ["src/weave.rs:1: dead_code", "src/weave.rs:2: dead_code"])

    def test_explicit_serde_serialize_with_and_deserialize_with_adapters(self):
        adapter = ("mod weave {\n"
                   "    pub(super) fn ser() {}\n"
                   "    pub(super) fn de() {}\n"
                   "    pub(super) fn serialize() {}\n"
                   "    pub(super) fn deserialize() {}\n"
                   "}\n")
        prod_explicit = _package({
            "src/lib.rs": "mod a;\npub fn f() {}\n",
            "src/a.rs": adapter + (
                "#[derive(Serialize, Deserialize)]\n"
                "pub struct Layer {\n"
                "    #[serde(serialize_with = \"weave::ser\", deserialize_with = \"weave::de\")]\n"
                "    pub x: u8,\n"
                "    #[serde(serialize_with = \"::demo::a::weave::serialize\")]\n"
                "    pub y: u8,\n"
                "}\n"
                "pub(super) fn unrelated_dead() {}\n"
            ),
        })
        # `deserialize` is never referenced and `unrelated_dead` is untouched by serde handling.
        self.assertEqual(_tree(prod_explicit, ["src/a.rs"]),
                         ["src/a.rs:5: dead_code", "src/a.rs:14: dead_code"])
        prod_raw = _package({
            "src/lib.rs": "mod a;\npub fn f() {}\n",
            "src/a.rs": ("mod weave {\n    pub(super) fn ser() {}\n    pub(super) fn de() {}\n}\n"
                         "#[derive(Serialize, Deserialize)]\n"
                         "pub struct Layer {\n"
                         "    #[serde(serialize_with = r\"weave::ser\", deserialize_with = r#\"weave::de\"#)]\n"
                         "    pub x: u8,\n}\n"),
        })
        self.assertEqual(_tree(prod_raw, ["src/a.rs"]), [])
        test_only_explicit = _package({
            "src/lib.rs": "mod a;\npub fn f() {}\n",
            "src/a.rs": ("mod weave {\n    pub(super) fn ser() {}\n    pub(super) fn de() {}\n}\n"
                         "#[cfg(test)]\nmod tests {\n    #[derive(Serialize, Deserialize)]\n"
                         "    struct T {\n"
                         "        #[serde(serialize_with = \"super::weave::ser\", deserialize_with = \"super::weave::de\")]\n"
                         "        x: u8,\n    }\n}\n"),
        })
        self.assertEqual(_tree(test_only_explicit, ["src/a.rs"]),
                         ["src/a.rs:2: dead_code", "src/a.rs:3: dead_code"])


class RepositoryRustMeetsTheEarlyRules(unittest.TestCase):
    def test_no_rust_file_in_the_working_tree_breaks_one(self):
        found = [finding for _path, finding, _rule in working_tree_findings(ROOT)]
        self.assertEqual(found, [], "every finding is one Clippy makes too: repair it as its rule says, or, if "
                         "Clippy accepts the code, the early rule is wrong (scripts/clippy_early.py)")


if __name__ == "__main__":
    unittest.main()
