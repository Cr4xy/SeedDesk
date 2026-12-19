#!/usr/bin/env python3
"""Tests for the survey of which chats add or change a file or Rust item."""

from __future__ import annotations

from contextlib import contextmanager
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, os.fspath(ROOT / "scripts"))
if os.fspath(ROOT / "tests" / "vm") not in sys.path:
    sys.path.insert(0, os.fspath(ROOT / "tests" / "vm"))

from repo_test_support import (  # noqa: E402
    patch_attrs,
    temp_dir,
    write_file,
    write_files,
    write_json,
    write_jsonl,
    write_script,
)
import chat_worktrees  # noqa: E402
import sibling_changes  # noqa: E402

A = "a" * 32
B = "b" * 32
ARCHIVED = "c" * 32
COMMONS = "crates/apps/seeddesk-app-commons"
CONTROLS = f"{COMMONS}/src/controls.rs"

SAMPLE = r'''
//! A module whose comments and strings hold braces: } { /* { */
use std::fmt;

/// A style. }
#[derive(Clone, Debug)]
pub struct FieldStyle<'a> {
    pub radius: i32,
    pub(crate) inset: HashMap<u32, Vec<&'a str>>,
    label: &'a str,
}

pub enum Edge {
    Flat,
    Outlined { radius: i32 },
    Shifted = 1 << 2,
    Bevelled(u32, u32),
}

pub const BRACES: &str = "}{";
pub static RAW: &str = r#"}"{"#;
static mut COUNTER: u32 = 0;
pub type Pair = (i32, i32);

impl<'a> FieldStyle<'a> {
    pub const fn new(radius: i32) -> Self {
        let brace = '{';
        fn nested_helper() {}
        todo!()
    }

    fn private(&self) -> char { '}' }
}

impl fmt::Display for FieldStyle<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.radius)
    }
}

pub trait Paint {
    fn paint(&self, canvas: &mut [u32]);
    const SIZE: usize;
}

pub mod inner {
    pub(crate) async unsafe fn deep<T: Fn() -> u32>(value: T) -> u32 where T: Copy { value() }
}

mod declared;

#[macro_export]
macro_rules! reply_inspection {
    ($x:expr) => { { $x } };
}

thread_local! { static LOCAL: u32 = 1; }

#[cfg(test)]
mod tests {
    #[test]
    fn hidden() {}
}
'''


def items(source: str, module: tuple[str, ...] = ("controls",)) -> dict[tuple[str, ...], sibling_changes.Item]:
    return sibling_changes.RustItems(source, module).items


@contextmanager
def intercept_method(target: object, attr: str, when, replacement):
    original = getattr(target, attr)

    def wrapped(*args, **kwargs):
        if when(*args, **kwargs):
            if isinstance(replacement, BaseException):
                raise replacement
            return replacement(*args, **kwargs) if callable(replacement) else replacement
        return original(*args, **kwargs)

    with patch.object(target, attr, wrapped):
        yield


def observe_method(target: object, attr: str, on_call):
    original = getattr(target, attr)

    def wrapped(*args, **kwargs):
        on_call(*args, **kwargs)
        return original(*args, **kwargs)

    return wrapped


def forbid(message: str):
    def fail(*_args, **_kwargs):
        raise AssertionError(message)
    return fail


class RustItemsTest(unittest.TestCase):
    def test_every_item_kind_is_found_and_braces_in_text_change_nothing(self) -> None:
        found = items(SAMPLE)
        expected = {
            ("controls", "FieldStyle"): "struct",
            ("controls", "FieldStyle", "radius"): "field",
            ("controls", "FieldStyle", "inset"): "field",
            ("controls", "FieldStyle", "label"): "field",
            ("controls", "Edge"): "enum",
            ("controls", "Edge", "Flat"): "variant",
            ("controls", "Edge", "Outlined"): "variant",
            ("controls", "Edge", "Shifted"): "variant",
            ("controls", "Edge", "Bevelled"): "variant",
            ("controls", "BRACES"): "const",
            ("controls", "RAW"): "static",
            ("controls", "COUNTER"): "static",
            ("controls", "Pair"): "type",
            ("controls", "FieldStyle", "new"): "fn",
            ("controls", "FieldStyle", "private"): "fn",
            ("controls", "FieldStyle", "impl Display"): "impl",
            ("controls", "FieldStyle", "fmt"): "fn",
            ("controls", "Paint"): "trait",
            ("controls", "Paint", "paint"): "fn",
            ("controls", "Paint", "SIZE"): "const",
            ("controls", "inner"): "mod",
            ("controls", "inner", "deep"): "fn",
            ("controls", "declared"): "mod",
            ("controls", "reply_inspection"): "macro",
        }
        self.assertEqual({key: item.kind for key, item in found.items()}, expected)
        self.assertEqual(
            found[("controls", "FieldStyle", "new")].display, "pub const fn new(radius: i32) -> Self { … }"
        )
        self.assertEqual(
            found[("controls", "inner", "deep")].display,
            "pub(crate) async unsafe fn deep<T: Fn() -> u32>(value: T) -> u32 where T: Copy { … }",
        )
        self.assertEqual(found[("controls", "declared")].display, "mod declared;")
        self.assertEqual(found[("controls", "Paint", "paint")].display, "fn paint(&self, canvas: &mut [u32]);")

    def test_layout_comments_and_trailing_commas_are_not_changes(self) -> None:
        compact = "pub fn field_frame(area: Rect, radius: i32) -> Rect { area.inset(radius) }"
        reflowed = """
/// Frames a field.
pub fn field_frame(
    area: Rect,
    radius: i32, // the corner
) -> Rect {
    area.inset(radius)
}
"""
        a = items(compact)[("controls", "field_frame")]
        b = items(reflowed)[("controls", "field_frame")]
        self.assertEqual(a.digest, b.digest)
        self.assertEqual(a.display, b.display)
        self.assertEqual(b.display, "pub fn field_frame(area: Rect, radius: i32) -> Rect { … }")
        body = items(compact.replace("inset(radius)", "inset(radius * 2)"))[("controls", "field_frame")]
        self.assertNotEqual(a.digest, body.digest)
        self.assertEqual(a.display, body.display)

    def test_an_unclosed_draft_still_reads_its_complete_items(self) -> None:
        found = items("pub fn first() -> u32 { 1 }\npub fn second( {")
        self.assertIn(("controls", "first"), found)

    def assert_tokens_equal(self, before: str, after: str, equal: bool) -> None:
        old, new = items(before), items(after)
        self.assertTrue(old)
        self.assertEqual(old.keys(), new.keys())
        self.assertEqual({key: item.digest for key, item in old.items()} ==
                         {key: item.digest for key, item in new.items()}, equal, (before, after))

    def test_singleton_expression_type_and_pattern_commas_change_the_digest(self) -> None:
        for before, after in (
            ("pub fn value() { (x,) }", "pub fn value() { (x) }"),
            ("pub type Value = (T,);", "pub type Value = (T);"),
            ("pub fn value() { let (x,) = input; }", "pub fn value() { let (x) = input; }"),
            ("pub fn value() { yield (x,) }", "pub fn value() { yield (x) }"),
            ("pub type Value = fn((T,)) -> (U,);", "pub type Value = fn((T)) -> (U,);"),
            ("pub fn value() { (make::<A, B>(),) }", "pub fn value() { (make::<A, B>()) }"),
            ("pub type Value = (Thing<A, B>,);", "pub type Value = (Thing<A, B>);"),
        ):
            with self.subTest(before=before):
                self.assert_tokens_equal(before, after, False)

    def test_known_optional_parameter_call_tuple_and_array_commas_still_normalize(self) -> None:
        for before, after in (
            ("pub fn value(x: T) {}", "pub fn value(x: T,) {}"),
            ("pub fn value() { call(x) }", "pub fn value() { call(x,) }"),
            ("pub fn value() { area.inset(radius) }", "pub fn value() { area.inset(radius,) }"),
            ("pub fn value() { (first, second) }", "pub fn value() { (first, second,) }"),
            ("pub type Value = (T, U);", "pub type Value = (T, U,);"),
            ("pub fn value() { let (first, second) = pair; }", "pub fn value() { let (first, second,) = pair; }"),
            ("pub fn value() { [first, second] }", "pub fn value() { [first, second,] }"),
            ("pub type Value = fn(T);", "pub type Value = fn(T,);"),
            ("pub struct Value { pub field: T }", "pub struct Value { pub field: T, }"),
            ("pub struct Value { pub(crate) field: T }", "pub struct Value { pub(crate) field: T, }"),
            ("pub enum Value { First, Second(T) }", "pub enum Value { First, Second(T,), }"),
            ('pub fn value() { call(r#"a,b,)"#) }', 'pub fn value() { call(r#"a,b,)"#,) }'),
        ):
            with self.subTest(before=before):
                self.assert_tokens_equal(before, after, True)

    def test_entire_arbitrary_macro_and_attribute_token_trees_retain_commas(self) -> None:
        for before, after in (
            ('pub fn value() { format!("{:?}", (x,)) }', 'pub fn value() { format!("{:?}", (x)) }'),
            ("pub fn value() { m!(call(x,)) }", "pub fn value() { m!(call(x)) }"),
            ("pub fn value() { m!{nested([x,])} }", "pub fn value() { m!{nested([x])} }"),
            ("macro_rules! value { () => { call(x,) }; }", "macro_rules! value { () => { call(x) }; }"),
            ("#[custom(call(x,))] pub fn value() {}", "#[custom(call(x))] pub fn value() {}"),
        ):
            with self.subTest(before=before):
                self.assert_tokens_equal(before, after, False)

    def test_unknown_generics_closures_and_broken_drafts_keep_punctuation(self) -> None:
        for before, after in (
            ("pub fn value() { call::<T>(x,) }", "pub fn value() { call::<T>(x) }"),
            ("pub fn value() { call(Thing<A, B>,) }", "pub fn value() { call(Thing<A, B>) }"),
            ("pub fn value() { call::<{ [x,] }>() }", "pub fn value() { call::<{ [x] }>() }"),
            ("pub fn value() { call::<Thing([x,]) }", "pub fn value() { call::<Thing([x]) }"),
            ("pub fn value() { (|x| x)(y,) }", "pub fn value() { (|x| x)(y) }"),
            ("pub fn value() { call(|x| x,) }", "pub fn value() { call(|x| x) }"),
            ("pub fn value() { call(x +,) }", "pub fn value() { call(x +) }"),
            ("pub fn value() { call([x,)) }", "pub fn value() { call([x)) }"),
            ("pub fn value() { call(x,)", "pub fn value() { call(x)"),
            ('pub fn value() { r#"x,y"# }', 'pub fn value() { r#"xy"# }'),
        ):
            with self.subTest(before=before):
                self.assert_tokens_equal(before, after, False)

    def test_nested_annotation_visits_and_storage_grow_with_tokens(self) -> None:
        for depth in (10, 100, 500):
            source = "pub fn value() { " + "(" * depth + "first, second," + ")" * depth + " }"
            tokens = sibling_changes.lex(source)
            visited: list[int] = []
            with patch.object(
                sibling_changes._FormattingCommas, "term",
                observe_method(sibling_changes._FormattingCommas, "term", lambda _n, m: visited.append(len(m))),
            ):
                normalizer = sibling_changes._FormattingCommas(tokens)
            self.assertLessEqual(sum(visited), len(tokens) * 4)
            self.assertLessEqual(sum(len(group.members) for group in normalizer.groups.values()), len(tokens))
            macro = sibling_changes._FormattingCommas(sibling_changes.lex("m!(" + source + ")"))
            self.assertFalse(macro.optional)


class QueryTest(unittest.TestCase):
    def setUp(self) -> None:
        self.checkout = temp_dir(self)
        (self.checkout / "crates").mkdir()

    def query(self, text: str, like: bool = False) -> sibling_changes.Query:
        return sibling_changes.parse_query(text, like, self.checkout)

    def test_paths_items_and_macros_are_told_apart(self) -> None:
        self.assertEqual(self.query("crates/apps/").path, "crates/apps")
        self.assertEqual(self.query("crates").path, "crates")
        self.assertEqual(self.query(".").path, "")
        self.assertEqual(self.query(os.fspath(self.checkout / "crates")).path, "crates")
        self.assertEqual(self.query("keys::Key::from_keysym").segments, ("keys", "Key", "from_keysym"))
        macro = self.query("reply_inspection!")
        self.assertTrue(macro.macro)
        self.assertEqual(macro.segments, ("reply_inspection",))
        with self.assertRaises(ValueError):
            self.query("controls::not an item")

    def test_an_item_query_names_the_end_of_an_item_path_and_its_members(self) -> None:
        struct = sibling_changes.Item("struct", "0", "")
        method = sibling_changes.Item("fn", "0", "")
        field = sibling_changes.Item("field", "0", "")
        macro = sibling_changes.Item("macro", "0", "")
        crate = "seeddesk_app_commons"
        style = (crate, "controls", "ButtonStyle")
        for text in ("ButtonStyle", "controls::ButtonStyle", f"{crate}::controls::ButtonStyle", "controls"):
            self.assertTrue(self.query(text).matches(style, 2, struct), text)
        self.assertFalse(self.query("paint::ButtonStyle").matches(style, 2, struct))
        self.assertTrue(self.query("ButtonStyle").matches(style + ("new",), 2, method))
        self.assertFalse(self.query("ButtonStyle").matches(style + ("radius",), 2, field))
        self.assertTrue(self.query("ButtonStyle::radius").matches(style + ("radius",), 2, field))
        self.assertFalse(self.query(crate).matches((crate, "controls"), 2, struct))
        self.assertTrue(self.query("reply_inspection!").matches((crate, "inventory", "reply_inspection"), 2, macro))
        self.assertFalse(self.query("reply_inspection!").matches((crate, "inventory", "reply_inspection"), 2, method))
        like = self.query("button", like=True)
        self.assertTrue(like.matches(style, 2, struct))
        self.assertTrue(like.matches((crate, "button", "Style"), 2, struct))
        self.assertFalse(like.matches(style + ("radius",), 2, field))

    def test_announcements_relate_to_overlapping_queries(self) -> None:
        self.assertTrue(self.query("ButtonStyle").related(self.query("controls::ButtonStyle")))
        self.assertTrue(self.query("controls::ButtonStyle::ink").related(self.query("ButtonStyle")))
        self.assertFalse(self.query("ButtonStyle").related(self.query("FieldStyle")))
        self.assertTrue(self.query("crates").related(self.query("crates/apps")))
        self.assertFalse(self.query("crates").related(self.query("ButtonStyle")))
        self.assertTrue(self.query("button", like=True).related(self.query("ButtonStyle")))

    def test_file_item_selectors_preserve_scope_suffix_and_macro(self) -> None:
        for filename in ("crates/controls.rs", "new.rs", os.fspath(self.checkout / "crates/controls.rs")):
            query = self.query(filename + "::controls::ButtonStyle::new")
            self.assertEqual(query.path, "new.rs" if filename == "new.rs" else "crates/controls.rs")
            self.assertEqual(query.segments, ("controls", "ButtonStyle", "new"))
            self.assertTrue(sibling_changes.path_matches(query.path, query))
            self.assertFalse(sibling_changes.path_matches(query.path + "/nested.rs", query))
        self.assertTrue(self.query("crates/controls.rs::reply!").macro)
        self.assertTrue(self.query("crates/controls.rs::button", like=True).like)
        for invalid in ("../other.rs::ButtonStyle", "crates/controls.rs::", "crates/controls::ButtonStyle"):
            with self.subTest(invalid=invalid), self.assertRaises(ValueError):
                self.query(invalid)

    def test_scoped_announcements_intersect_paths_and_items(self) -> None:
        scoped = self.query("crates/controls.rs::ButtonStyle")
        for text in ("crates", "crates/controls.rs", "ButtonStyle", "controls::ButtonStyle", "crates/controls.rs::ButtonStyle::new"):
            self.assertTrue(scoped.related(self.query(text)), text)
            self.assertTrue(self.query(text).related(scoped), text)
        for text in ("crates/other.rs::ButtonStyle", "crates/controls.rs::FieldStyle", "FieldStyle"):
            self.assertFalse(scoped.related(self.query(text)), text)
        self.assertTrue(scoped.related(self.query("button", like=True)))


class Fixture:
    """A repository with a canonical branch and chats in worktrees beside it."""

    def __init__(self, root: Path) -> None:
        self.root = root
        self.repository = root / "SeedDesk"
        self.logs = root / "chats"
        self.logs.mkdir()
        self.git("init", "-q", "-b", "canonical", where=root, target=self.repository)
        write_files(self.repository, {
            ".gitignore": "/.artifacts/\n",
            f"{COMMONS}/Cargo.toml": '[package]\nname = "seeddesk-app-commons"\n',
            f"{COMMONS}/src/lib.rs": "pub mod controls;\n",
            CONTROLS: "pub struct Rect;\n\npub fn existing() -> u32 { 1 }\n",
        })
        self.commit(self.repository, "canonical")
        self.worktrees: dict[str, Path] = {}

    def git(self, *arguments: str, where: Path | None = None, target: Path | None = None) -> str:
        command = [
            "git", "-C", os.fspath(where or self.repository),
            "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
            "-c", "commit.gpgsign=false", *arguments,
        ]
        if target is not None:
            command.append(os.fspath(target))
        return subprocess.run(command, check=True, capture_output=True, text=True).stdout

    def rev_parse(self, rev: str = "HEAD", *, where: Path | None = None) -> str:
        return self.git("rev-parse", rev, where=where).strip()

    def write(self, checkout: Path, path: str, text: str) -> None:
        write_file(checkout / path, text)

    def commit(self, checkout: Path, message: str) -> str:
        self.git("add", "-A", where=checkout)
        self.git("commit", "-q", "-m", message, where=checkout)
        return self.rev_parse(where=checkout)

    def chat(
        self, identity: str, number: int, opening: str, archived: bool = False, workspace: str | None = None
    ) -> Path:
        """A chat; with `workspace`, a workspace chat that opened `SeedDesk/` ("opened") or not yet."""
        directory = self.root / f"chat-{number}-{identity}"
        worktree = directory / "SeedDesk" if workspace else directory
        branch = f"mutator/{identity}/chat-{number}"
        if workspace in (None, "opened"):
            self.git("worktree", "add", "-q", "-b", branch, os.fspath(worktree), "canonical")
        else:
            directory.mkdir()
        header = {
            "kind": "created", "schema": 2, "uuid": identity, "chat": number, "branch": branch,
            "worktree": os.fspath(directory), "base_branch": "canonical",
            "base_oid": self.rev_parse("canonical"),
        }
        if workspace:
            header["worktrees_on_demand"] = True
        write_jsonl(self.logs / f"{identity}.jsonl", [header, {"kind": "user", "item": "opening", "text": opening}])
        if archived:
            write_file(self.logs / f"{identity}.archived", "")
        self.worktrees[identity] = worktree if workspace in (None, "opened") else directory
        return self.worktrees[identity]

    def worktree_record(
        self,
        repository: str = "SeedDesk",
        *,
        base_branch: str = "canonical",
        base_oid: str | None = None,
        opened: bool = True,
    ) -> dict:
        oid = self.rev_parse(base_branch) if base_oid is None else base_oid
        return {"repository": repository, "start_oid": oid, "base_oid": oid,
                "base_branch": base_branch, "opened": opened}

    def write_worktrees(self, identity: str, records: list[dict]) -> None:
        write_json(self.logs / f"{identity}.worktrees", {"schema": 1, "worktrees": records})

    def gate(self, identity: str, attempt: str, commit: str, result: str | None, operation: str = "acceptance",
             repositories: list[list[str]] | None = None) -> None:
        header = {"attempt": attempt, "chat": identity, "commit": commit, "operation": operation, "schema": 1}
        if repositories is not None:
            header["expected_repositories"] = repositories
        lines = [f"SEEDDESK_GATE_LOG {json.dumps(header)}", "Gate output."]
        if result is not None:
            lines.append(f"SEEDDESK_GATE_LOG_END {json.dumps({'result': result, 'schema': 1})}")
        write_file(self.logs / f"{identity}.gate-{attempt}.log", "\n".join(lines) + "\n")

    def manager(self, proposals: list[dict] | None = None, *, integration: dict | None = None) -> None:
        document: dict = {"canonical": {"branch": "canonical"}}
        if proposals is not None:
            document["proposals"] = proposals
        if integration is not None:
            document["integration"] = integration
        write_json(self.repository / ".git" / "seeddesk" / "merge-manager" / "state.json", document)

    def survey(self, identity: str, *arguments: str, environment: dict[str, str] | None = None) -> tuple[int, str]:
        # Tests create all host repositories themselves; never inherit a real
        # chat's configuration, canonical path or branch.
        with patch.dict(os.environ, dict(environment or {}, SEEDDESK_CANONICAL_PROJECT_ROOT=os.fspath(self.repository)), clear=True):
            return self._survey(identity, *arguments)

    def _survey(self, identity: str, *arguments: str) -> tuple[int, str]:
        out = io.StringIO()
        status = sibling_changes.main(
            [*arguments, "--logs", os.fspath(self.logs), "--checkout", os.fspath(self.worktrees[identity]),
             "--chat", identity, "--canonical", "canonical"],
            out=out, now=lambda: 1_790_000_000.0,
        )
        return status, out.getvalue()


class _SurveyTestCase(unittest.TestCase):
    fixture: Fixture

    def survey(self, *arguments: str, identity: str = A, **kwargs) -> tuple[int, str]:
        return self.fixture.survey(identity, *arguments, **kwargs)

    def survey_ok(self, *arguments: str, **kwargs) -> str:
        status, out = self.survey(*arguments, **kwargs)
        self.assertEqual(status, 0, out)
        return out

    def survey_json(self, *arguments: str, expected_status: int = 0, **kwargs) -> dict:
        status, out = self.survey("--json", *arguments, **kwargs)
        self.assertEqual(status, expected_status, out)
        return json.loads(out)

    def assert_incomplete(self, status: int, out: str) -> None:
        self.assertEqual(status, 2, out)
        self.assertIn("Coverage incomplete", out)
        self.assertNotIn("No other working chat changes it.", out)

    def survey_incomplete(self, *arguments: str, **kwargs) -> str:
        status, out = self.survey(*arguments, **kwargs)
        self.assert_incomplete(status, out)
        return out


A_DRAFT = "\npub fn framed_field(area: Rect) -> Rect { area }\n"
B_DRAFT = "\npub fn framed_field(area: Rect, radius: i32) -> Rect {\n    let _ = radius;\n    area\n}\n"


class CompactSurveyTest(_SurveyTestCase):
    def setUp(self) -> None:
        self.fixture = Fixture(temp_dir(self))
        self.a = self.fixture.chat(A, 1, "Reader")
        self.b = self.fixture.chat(B, 2, "Writer")

    def test_scoped_followup_matches_unscoped_in_file_without_discovery_or_cap(self) -> None:
        base = (self.b / CONTROLS).read_text()
        self.fixture.write(self.b, CONTROLS, base.replace("{ 1 }", "{ 2 }") + "pub fn unrelated() {}\n")
        head = self.fixture.commit(self.b, "committed item")
        self.fixture.gate(B, "accepted", head, "passed")
        self.fixture.write(self.b, CONTROLS, (self.b / CONTROLS).read_text().replace("{ 2 }", "{ 3 }"))
        other = f"{COMMONS}/src/other.rs"
        self.fixture.write(self.b, other, "pub fn existing() {}")
        broad = self.survey_json("existing")
        expected = [dict(row, queries=[]) for row in broad["records"] if row["path"] == CONTROLS]
        inspected: set[str] = set()
        selections: list[list[str]] = []
        query = CONTROLS + "::existing"
        with patch_attrs(
            sibling_changes.Git,
            files_naming=forbid("broad discovery"),
            changed=observe_method(sibling_changes.Git, "changed", lambda _g, _b, _h, ps: selections.append(ps)),
        ), patch.object(
            chat_worktrees.CheckoutReader, "uncommitted",
            observe_method(chat_worktrees.CheckoutReader, "uncommitted",
                           lambda _r, _u, *_opts, paths=(): selections.append(list(paths))),
        ), patch.object(
            sibling_changes.Comparer, "items",
            observe_method(sibling_changes.Comparer, "items", lambda _c, path, _t: inspected.add(path)),
        ), patch.object(sibling_changes, "CANONICAL_FILES", 0):
            data = self.survey_json(query)
        self.assertEqual([dict(row, queries=[]) for row in data["records"]], expected)
        self.assertEqual(inspected, {CONTROLS})
        self.assertTrue(selections)
        self.assertTrue(all(paths == [f":(literal){CONTROLS}"] for paths in selections))
        row = next(row for row in data["records"] if row["source"] == "chat")
        self.assertEqual(row["revision"], head)
        self.assertEqual(row["version_state"], "accepted by its gate")
        self.assertTrue(row["committed"] and row["uncommitted"])
        for mode in ((), ("--full",)):
            detail = self.survey_ok(*mode, query, CONTROLS + "::unrelated")
            section = detail.split("== " + CONTROLS + "::unrelated", 1)[0]
            self.assertIn("pub fn existing() -> u32", section)
            self.assertNotIn("unrelated", section)
            self.assertNotIn(other, detail)

    def test_scoped_definitions_include_private_items_and_every_type_member(self) -> None:
        source = "pub struct Widget;\nimpl Widget {\n" + "\n".join(f"fn method_{i}() {{}}" for i in range(20)) + "\n}"
        self.fixture.write(self.fixture.repository, CONTROLS, source)
        self.fixture.commit(self.fixture.repository, "canonical members")
        for mode in ((), ("--full",)):
            out = self.survey_ok(*mode, CONTROLS + "::Widget")
            self.assertIn("fn method_19()", out)
            self.assertNotIn("more definitions", out)
        out = self.survey_ok(CONTROLS + "::Widget::method_19")
        self.assertIn("fn method_19()", out)
        self.assertNotIn("fn method_18()", out)

    def test_scoped_queries_keep_coverage_and_committed_rows_when_drafts_fail(self) -> None:
        self.fixture.write(self.b, CONTROLS, "pub fn existing() -> u32 { 2 }")
        head = self.fixture.commit(self.b, "committed change")
        write_file(self.fixture.logs / f"{'e' * 32}.jsonl", "unreadable header\n")
        for mode in ((), ("--full",), ("--compact",), ("--json",)):
            with intercept_method(
                chat_worktrees.CheckoutReader, "uncommitted",
                lambda reader, *_args, **_kwargs: reader.checkout == self.b,
                sibling_changes.InspectionError("unreadable scoped draft fixture"),
            ):
                status, out = self.survey(*mode, CONTROLS + "::existing", CONTROLS + "::missing")
            self.assertEqual(status, 2, out)
            self.assertIn("unreadable scoped draft fixture", out)
            self.assertIn("transcript header cannot be read", out)
            self.assertNotIn("No other working chat changes it", out)
            if mode == ("--json",):
                data = json.loads(out)
                row = next(row for row in data["records"] if row["source"] == "chat")
                self.assertEqual(row["revision"], head)
                self.assertIsNone(row["uncommitted"])
                self.assertEqual(row["queries"], [CONTROLS + "::existing"])
                self.assertTrue(all(len(gap["queries"]) == 2 for gap in data["coverage_incomplete"]))

    def test_scoped_canonical_and_integration_changes_match_broad_followup(self) -> None:
        self.fixture.write(self.b, CONTROLS, "pub fn existing() -> u32 { 2 }\npub fn unrelated() {}")
        landed = self.fixture.commit(self.b, "landed")
        self.fixture.git("merge", "--ff-only", landed)
        self.fixture.write(self.b, CONTROLS, "pub fn existing() -> u32 { 3 }\npub fn unrelated() {}")
        pending = self.fixture.commit(self.b, "pending")
        self.fixture.manager(integration={"oid": pending})
        broad = self.survey_json("existing")
        rows = self.survey_json(CONTROLS + "::existing")["records"]
        self.assertEqual([dict(row, queries=[]) for row in rows],
                         [dict(row, queries=[]) for row in broad["records"]])
        self.assertEqual({row["source"] for row in rows}, {"chat", "canonical", "integration", "definition"})
        _, detail = self.survey(CONTROLS + "::existing", CONTROLS)
        self.assertNotIn("unrelated", detail.split("== " + CONTROLS + " (path)", 1)[0])

    def test_scoped_untracked_deleted_and_literal_paths_keep_their_items(self) -> None:
        (self.b / CONTROLS).unlink()
        path = f"{COMMONS}/src/new[1].rs"
        self.fixture.write(self.b, path, "pub fn fresh() {}\npub fn unrelated() {}")
        self.fixture.write(self.b, f"{COMMONS}/src/new1.rs", "pub fn fresh() {}")
        rows = [row for row in self.survey_json(CONTROLS + "::existing", path + "::fresh")["records"]
                if row["source"] == "chat"]
        self.assertEqual({row["path"] for row in rows}, {CONTROLS, path})
        self.assertEqual({row["uncommitted"]["status"] for row in rows}, {"D", "?"})
        self.assertTrue(all(row["uncommitted"]["item_count"] == 1 for row in rows))

    def test_scoped_announcements_round_trip_and_reach_path_and_item_surveys(self) -> None:
        query = CONTROLS + "::existing"
        self.survey_ok(query, "--announce", "working on this item", identity=B)
        queries = [query, "existing", COMMONS, CONTROLS + "::different"]
        self.assertEqual(self.survey_json(*queries)["announcements"][0]["queries"], sorted(queries[:-1]))
        self.survey(query, "--withdraw", identity=B)
        self.assertEqual(self.survey_json(query)["announcements"], [])

    def test_scoped_field_variant_macro_and_like_queries_keep_suffix_semantics(self) -> None:
        self.fixture.write(self.b, CONTROLS, """
pub struct Widget { pub count: u32 }
pub enum Choice { First, Second }
macro_rules! reply { () => { 1 }; }
""")
        self.fixture.commit(self.b, "scoped item kinds")
        for item, expected in (("Widget::count", "field added"), ("Choice::First", "variant added"), ("reply!", "macro added")):
            out = self.survey_ok(CONTROLS + "::" + item)
            self.assertIn(expected, out)
            self.assertNotIn("::Choice::Second", out)
        out = self.survey_ok("--like", CONTROLS + "::widget")
        self.assertIn("pub struct Widget", out)
        self.assertNotIn("pub enum Choice", out)

    def test_large_overlapping_survey_is_bounded_deterministic_and_keeps_every_positive(self) -> None:
        paths = [f"{COMMONS}/src/shared_{index:02}.rs" for index in range(12)]
        source = "\n".join(f"pub fn item_{index:03}() -> u32 {{ {index} }}" for index in range(180))
        for path in paths:
            self.fixture.write(self.b, path, source)
        head = self.fixture.commit(self.b, "many shared items")
        self.fixture.gate(B, "accepted", head, "passed")
        self.fixture.write(self.b, paths[-1], source + "\npub fn draft_only() {}")
        queries = [COMMONS, COMMONS + "/src", *paths, COMMONS, paths[-1]]
        pathspecs: list[list[str]] = []
        with patch.object(
            sibling_changes.Git, "changed",
            observe_method(sibling_changes.Git, "changed", lambda _g, _b, _t, ps: pathspecs.append(ps)),
        ):
            status, out = self.survey("--json", *queries)
        self.assertEqual(status, 0, out)
        self.assertEqual(pathspecs, [[COMMONS]])
        data = json.loads(out)
        records = data["records"]
        self.assertEqual(len(records), len(paths))
        self.assertEqual({row["path"] for row in records}, set(paths))
        self.assertEqual(len(data["queries"]), len(set(queries)))
        self.assertEqual(data["coverage_incomplete"], [])
        for row in records:
            self.assertEqual(row["queries"], sorted([COMMONS, COMMONS + "/src", row["path"]]))
            self.assertEqual(row["chat"], B)
            self.assertEqual(row["revision"], head)
            self.assertEqual(row["worktree"], os.fspath(self.b))
            self.assertEqual(row["version_state"], "accepted by its gate")
            self.assertEqual(row["committed"]["item_count"], 180)
            self.assertEqual(len(row["committed"]["item_names"]), sibling_changes.COMPACT_ITEMS)
            self.assertEqual(row["committed"]["omitted_item_count"], 180 - sibling_changes.COMPACT_ITEMS)
        self.assertEqual(records[-1]["uncommitted"]["item_count"], 1)
        self.assertEqual(records[-1]["uncommitted"]["item_names"], ["seeddesk_app_commons::shared_11::draft_only"])
        self.assertTrue(all(query["other_chat_count"] == 1 for query in data["queries"]))
        self.assertEqual(self.survey("--json", *queries), (status, out))
        compact = self.survey_ok("--compact", *queries)
        self.assertEqual(self.survey("--compact", *queries), (0, compact))
        self.assertEqual(compact.count(f"(chat:{B})"), len(paths))
        self.assertNotIn("pub fn", compact)
        self.assertIn("172 names omitted", compact)
        _, detailed = self.survey(*queries)
        self.assertLess(len(compact), len(detailed) // 4)
        self.assertLess(len(out), len(paths) * 2500 + len(set(queries)) * 500)
        # A targeted detailed follow-up retains names beyond the sample.
        _, detail = self.survey("--full", "shared_00::item_179")
        self.assertIn("item_179", detail)
        self.assertIn("pub fn item_179", detail)
        write_file(self.fixture.logs / f"{'e' * 32}.jsonl", "unreadable header\n")
        partial = self.survey_json(*queries, expected_status=2)
        self.assertEqual(partial["records"], records)
        self.assertEqual(len(partial["coverage_incomplete"]), 1)
        self.assertEqual(partial["coverage_incomplete"][0]["queries"], sorted(set(queries)))
        self.assertTrue(all(query["coverage"] == "incomplete" for query in partial["queries"]))

    def test_failed_draft_preserves_committed_positives_and_deduplicates_coverage(self) -> None:
        self.fixture.write(self.b, CONTROLS, "pub fn committed() {}")
        head = self.fixture.commit(self.b, "committed")
        for mode in ("--json", "--compact"):
            with self.subTest(mode=mode), intercept_method(
                chat_worktrees.CheckoutReader, "uncommitted",
                lambda reader, *_args, **_kwargs: reader.checkout == self.b,
                sibling_changes.InspectionError("unreadable draft fixture"),
            ):
                status, out = self.survey(mode, COMMONS, CONTROLS)
            self.assertEqual(status, 2, out)
            self.assertNotIn("No other working chat changes it", out)
            self.assertEqual(out.count("unreadable draft fixture"), 1)
            if mode == "--json":
                data = json.loads(out)
                self.assertEqual(len(data["records"]), 1)
                self.assertEqual(data["records"][0]["revision"], head)
                self.assertEqual(set(data["records"][0]["committed"]["item_names"]),
                                 {"seeddesk_app_commons::controls::committed", "seeddesk_app_commons::controls::existing",
                                  "seeddesk_app_commons::controls::Rect"})
                self.assertIn("seeddesk_app_commons::controls::committed", data["records"][0]["committed"]["item_names"])
                self.assertEqual(data["coverage_incomplete"][0]["queries"], sorted([COMMONS, CONTROLS]))
                self.assertTrue(all(row["coverage"] == "incomplete" for row in data["queries"]))

    def test_unreadable_transcript_and_missing_branch_cannot_establish_absence(self) -> None:
        write_file(self.fixture.logs / f"{ARCHIVED}.jsonl", "broken header\n")
        self.fixture.git("update-ref", "-d", f"refs/heads/mutator/{B}/chat-2")
        data = self.survey_json(CONTROLS, expected_status=2)
        self.assertEqual(data["queries"][0]["coverage"], "incomplete")
        reasons = " ".join(gap["reason"] for gap in data["coverage_incomplete"])
        self.assertIn(ARCHIVED, reasons)
        self.assertIn("transcript header cannot be read", reasons)
        self.assertIn("recorded branch has no readable commit", reasons)

    def test_non_rust_untracked_deleted_and_long_names_have_explicit_counts(self) -> None:
        self.fixture.write(self.b, "docs/example.md", "A draft")
        self.fixture.write(self.b, f"{COMMONS}/src/new.rs", "pub fn " + "long_" * 40 + "() {}")
        (self.b / CONTROLS).unlink()
        rows = {row["path"]: row for row in self.survey_json(".")["records"]}
        self.assertEqual(rows[CONTROLS]["uncommitted"]["status"], "D")
        self.assertEqual(rows["docs/example.md"]["uncommitted"]["status"], "?")
        self.assertIsNone(rows["docs/example.md"]["uncommitted"]["item_count"])
        version = rows[f"{COMMONS}/src/new.rs"]["uncommitted"]
        self.assertEqual(version["item_count"], 1)
        self.assertEqual(version["truncated_name_count"], 1)
        self.assertEqual(len(version["item_names"][0]), sibling_changes.COMPACT_NAME_LENGTH)

    def test_definitions_union_matches_and_announcements_survive_compaction(self) -> None:
        self.survey(COMMONS, "--announce", "shared guidance", identity=B)
        data = self.survey_json("Rect", "existing", COMMONS, CONTROLS)
        definitions = [row for row in data["records"] if row["source"] == "definition"]
        self.assertEqual(len(definitions), 1)
        self.assertEqual(definitions[0]["queries"], ["Rect", "existing"])
        self.assertEqual(definitions[0]["committed"]["item_count"], 2)
        self.assertEqual(len(data["announcements"]), 1)
        self.assertEqual(data["announcements"][0]["queries"], sorted([COMMONS, CONTROLS]))

    def test_canonical_and_integration_changes_keep_distinct_exact_revisions(self) -> None:
        self.fixture.write(self.b, CONTROLS, "pub fn landed() {}")
        landed = self.fixture.commit(self.b, "landed")
        self.fixture.git("merge", "--ff-only", landed)
        self.fixture.write(self.b, CONTROLS, "pub fn landed() {}\npub fn pending() {}")
        pending = self.fixture.commit(self.b, "pending")
        self.fixture.manager(integration={"oid": pending})
        rows = self.survey_json(COMMONS, CONTROLS)["records"]
        self.assertEqual([(row["source"], row["revision"]) for row in rows if row["source"] != "chat"],
                         [("canonical", landed), ("integration", pending)])

    def test_definition_search_bound_is_explicit_and_json_remains_valid(self) -> None:
        self.fixture.write(self.fixture.repository, f"{COMMONS}/src/another.rs", "pub fn existing() {}")
        self.fixture.commit(self.fixture.repository, "more canonical definitions")
        with patch.object(sibling_changes, "CANONICAL_FILES", 1):
            data = self.survey_json("existing", expected_status=2)
        self.assertIn("definition lookup limited to 1 files", data["coverage_incomplete"][0]["reason"])
        self.assertTrue(any(row["source"] == "definition" for row in data["records"]))

    def test_unreadable_integration_keeps_readable_sibling_matches(self) -> None:
        self.fixture.write(self.b, CONTROLS, "pub fn writer() {}")
        head = self.fixture.commit(self.b, "writer")
        self.fixture.manager(integration={"oid": "0" * 40})
        data = self.survey_json(COMMONS, CONTROLS, expected_status=2)
        self.assertEqual(len(data["records"]), 1)
        self.assertEqual(data["records"][0]["revision"], head)
        self.assertIn("integration commit cannot be read", data["coverage_incomplete"][0]["reason"])

    def test_draft_only_and_archived_siblings_keep_distinct_ownership(self) -> None:
        other = "d" * 32
        d = self.fixture.chat(other, 4, "Another writer")
        archived = self.fixture.chat(ARCHIVED, 3, "Archived writer", archived=True)
        for checkout in (self.b, d, archived):
            self.fixture.write(checkout, CONTROLS, "pub fn draft() {}")
        out = self.survey_ok("--json", COMMONS, CONTROLS)
        data = json.loads(out)
        self.assertEqual({row["chat"] for row in data["records"]}, {B, other})
        self.assertTrue(all(row["other_chat_count"] == 2 for row in data["queries"]))
        self.assertTrue(all(row["committed"] is None and row["uncommitted"] for row in data["records"]))
        self.assertNotIn(ARCHIVED, out)

    def test_equal_canonical_versions_keep_every_sibling_and_ignore_activity_order(self) -> None:
        other = "d" * 32
        d = self.fixture.chat(other, 4, "Another writer")
        for checkout in (self.b, d, self.fixture.repository):
            self.fixture.write(checkout, CONTROLS, "pub struct Rect;\npub fn existing() -> u32 { 2 }")
            self.fixture.commit(checkout, checkout.name)
        status, out = self.survey("--json", COMMONS, CONTROLS)
        self.assertEqual(status, 0, out)
        rows = [row for row in json.loads(out)["records"] if row["source"] == "chat"]
        self.assertEqual({row["chat"] for row in rows}, {B, other})
        self.assertTrue(all(row["committed"]["same_as_canonical_count"] == 1 for row in rows))
        original = sibling_changes.working_chats
        with patch.object(sibling_changes, "working_chats", lambda *args: list(reversed(original(*args)))):
            self.assertEqual(self.survey("--json", COMMONS, CONTROLS), (status, out))


class SurveyTest(_SurveyTestCase):
    def setUp(self) -> None:
        self.fixture = Fixture(temp_dir(self))
        self.a = self.fixture.chat(A, 1, "Fixture A: commons cleanup")
        self.b = self.fixture.chat(B, 2, "Fixture B: commons cleanup")
        self.archived = self.fixture.chat(ARCHIVED, 3, "An archived chat", archived=True)
        base = (self.a / CONTROLS).read_text()
        self.fixture.write(self.a, CONTROLS, base + A_DRAFT)
        self.fixture.write(self.b, CONTROLS, base + B_DRAFT)
        self.fixture.write(self.archived, CONTROLS, base + "\npub fn framed_field() {}\n")

    def test_each_chat_sees_the_others_uncommitted_draft_and_its_signature(self) -> None:
        out = self.survey_ok("controls::framed_field")
        self.assertIn(f"[Fixture B: commons cleanup](chat:{B})", out)
        self.assertIn(f"[Fixture A: commons cleanup](chat:{A}) (this chat)", out)
        self.assertIn("pub fn framed_field(area: Rect, radius: i32) -> Rect { … }", out)
        self.assertIn("pub fn framed_field(area: Rect) -> Rect { … }", out)
        self.assertIn(f"{CONTROLS}  (changed, uncommitted)", out)
        self.assertIn("1 other working chat changes it.", out)
        self.assertNotIn(ARCHIVED, out)
        self.assertIn("defines nothing public matching it outside apps/", out)

        out = self.survey_ok("framed_field", identity=B)
        self.assertIn(f"(chat:{A})", out)
        self.assertIn(f"(chat:{B}) (this chat)", out)
        self.assertIn("pub fn framed_field(area: Rect) -> Rect { … }", out)

    def test_a_reflowed_copy_carries_the_same_digest(self) -> None:
        base = (self.fixture.repository / CONTROLS).read_text()
        self.fixture.write(self.a, CONTROLS, base + B_DRAFT.replace("\n    ", " ").replace("{\n", "{ "))
        _, out = self.survey("framed_field")
        digests = [line.split("#")[-1] for line in out.splitlines() if "framed_field  fn added" in line]
        self.assertEqual(len(digests), 2, out)
        self.assertEqual(digests[0], digests[1])

    def test_a_commit_is_shown_with_its_gate_and_merge_manager_state(self) -> None:
        head = self.fixture.commit(self.b, "framed field")
        _, out = self.survey("framed_field")
        self.assertIn(f"committed up to {head[:10]}: not accepted by a gate yet", out)
        self.assertIn(f"{CONTROLS}  (changed, committed)", out)

        self.fixture.gate(B, "1", head, None)
        _, out = self.survey("framed_field")
        self.assertIn(f"committed up to {head[:10]}: its gate has started, no result yet", out)

        self.fixture.gate(B, "2", head, "passed", operation="flake_gate")
        self.fixture.gate(B, "3", "0" * 40, "passed")
        _, out = self.survey("framed_field")
        self.assertNotIn("accepted by its gate", out)

        self.fixture.gate(B, "4", head, "passed")
        _, out = self.survey("framed_field")
        self.assertIn(f"committed up to {head[:10]}: accepted by its gate", out)

        branch = f"mutator/{B}/chat-2"
        self.fixture.manager([{"chat_id": branch, "commit_oid": head, "status": {"status": "queued"}}])
        _, out = self.survey("framed_field")
        self.assertIn(f"committed up to {head[:10]}: approved, queued at the merge manager", out)

    def test_canonical_landing_is_reported_against_this_chats_base(self) -> None:
        head = self.fixture.commit(self.b, "framed field")
        self.fixture.git("merge", "-q", "--ff-only", head)
        _, out = self.survey("framed_field")
        self.assertIn("Canonical changed it since this checkout's base", out)
        self.assertIn("framed field", out)
        self.assertIn("pub fn framed_field(area: Rect, radius: i32) -> Rect { … }", out)
        self.assertIn("defines it in shared code:", out)
        self.assertNotIn(f"(chat:{B})", out)
        self.assertIn("No other working chat changes it.", out)

    def test_a_path_survey_lists_new_untracked_modules_and_their_items(self) -> None:
        self.fixture.write(self.b, f"{COMMONS}/src/button.rs", "pub struct Style { pub face: u32 }\n")
        _, out = self.survey(COMMONS)
        self.assertIn(f"{COMMONS}/src/button.rs  (added, untracked, uncommitted)", out)
        self.assertIn("+ seeddesk_app_commons::button::Style  struct added", out)
        self.assertIn("+ seeddesk_app_commons::controls::framed_field  fn added", out)
        self.assertNotIn("Style::face", out)
        _, out = self.survey("button", "--like")
        self.assertIn("seeddesk_app_commons::button::Style", out)
        _, out = self.survey("src/elsewhere.rs")
        self.assertIn("No other working chat changes it.", out)

    def test_workspace_chats_are_seen_and_can_ask_before_opening_a_worktree(self) -> None:
        opened = self.fixture.chat("d" * 32, 4, "Settings: commons cleanup", workspace="opened")
        self.assertEqual(opened.name, "SeedDesk")
        base = (opened / CONTROLS).read_text()
        self.fixture.write(opened, CONTROLS, base + "\npub fn framed_field(area: Rect, inset: i32) -> Rect { area }\n")
        _, out = self.survey("framed_field")
        self.assertIn(f"(chat:{'d' * 32})", out)
        self.assertIn("pub fn framed_field(area: Rect, inset: i32) -> Rect { … }", out)
        self.assertIn("2 other working chats change it.", out)

        self.fixture.chat("e" * 32, 5, "A chat that has only read so far", workspace="unopened")
        out = self.survey_ok("framed_field", identity="e" * 32)
        self.assertIn("This chat has no worktree yet; reading Git through", out)
        self.assertIn(f"(chat:{A})", out)
        self.assertNotIn("(this chat)", out)

    def test_an_announcement_reaches_the_other_chat_until_withdrawn(self) -> None:
        self.survey_ok("controls::ButtonStyle", "--announce", "adding a bevelled style")
        self.assertTrue((self.a / sibling_changes.INTENTS).exists())
        self.assertEqual(self.fixture.git("status", "--porcelain", where=self.a).count(".artifacts"), 0)
        _, out = self.survey("ButtonStyle", identity=B)
        self.assertIn("Announced:", out)
        self.assertIn(f"(chat:{A}) on controls::ButtonStyle: adding a bevelled style", out)
        _, out = self.survey("FieldStyle", identity=B)
        self.assertNotIn("Announced:", out)
        self.survey_ok("--withdraw")
        _, out = self.survey("ButtonStyle", identity=B)
        self.assertNotIn("Announced:", out)

    def test_committed_and_draft_tuple_body_edits_survive_item_only_filtering(self) -> None:
        for committed in (False, True):
            with self.subTest(committed=committed):
                fixture = Fixture(temp_dir(self))
                before = 'pub fn show(value: u32) -> String { format!("{:?}", (value,)) }\n'
                fixture.write(fixture.repository, CONTROLS, before)
                fixture.commit(fixture.repository, "tuple baseline")
                fixture.chat(A, 1, "Surveying tuple bodies")
                sibling = fixture.chat(B, 2, "Changing a tuple body")
                fixture.write(sibling, CONTROLS, before.replace("(value,)", "(value)"))
                if committed:
                    fixture.commit(sibling, "tuple body edit")
                status, out = fixture.survey(A, "show")
                self.assertEqual(status, 0, out)
                self.assertIn(f"(chat:{B})", out)
                self.assertIn("show  fn changed", out)
                self.assertIn("pub fn show(value: u32) -> String { … }  (changed beyond what this line shows)", out)
                self.assertIn(f"changed, {'committed' if committed else 'uncommitted'}", out)
                self.assertNotIn("No other working chat changes it.", out)
                self.assertIn("Equal #digests mean matching normalized tokens", out)
                self.assertIn("possible short-hash collision", out)


class SeedDeskCoverageTest(_SurveyTestCase):
    """Unavailable required SeedDesk reads must not establish absence."""

    def setUp(self) -> None:
        self.fixture = Fixture(temp_dir(self))
        self.a = self.fixture.chat(A, 1, "Surveying SeedDesk")
        self.b = self.fixture.chat(B, 2, "SeedDesk sibling", workspace="opened")
        self.record = self.fixture.worktree_record()
        self.write_record()

    def write_record(self) -> None:
        self.fixture.write_worktrees(B, [self.record])

    def change(self, *, committed: bool = False) -> str:
        before = (self.b / CONTROLS).read_text()
        self.fixture.write(self.b, CONTROLS, before.replace("{ 1 }", "{ 2 }"))
        return self.fixture.commit(self.b, "existing repair") if committed else ""

    def assert_incomplete(self, status: int, out: str) -> None:
        super().assert_incomplete(status, out)
        self.assertIn(f"repository SeedDesk: [SeedDesk sibling](chat:{B}):", out)

    def test_missing_directory_preserves_committed_rows_and_missing_git_cannot_prove_absence(self) -> None:
        head = self.change(committed=True)
        self.fixture.git("worktree", "remove", "--force", os.fspath(self.b))
        out = self.survey_incomplete("existing")
        self.assertIn("opened worktree", out)
        self.assertIn("only its committed branch was inspected", out)
        self.assertIn("existing  fn changed", out)
        self.assertIn(head[:10], out)

    def test_missing_git_without_committed_changes_is_incomplete(self) -> None:
        (self.b / ".git").unlink()
        self.assertIn("opened worktree", self.survey_incomplete("existing"))

    def test_unreadable_worktree_head_retains_readable_committed_branch(self) -> None:
        self.change(committed=True)
        with intercept_method(chat_worktrees.CheckoutReader, "head",
                              lambda reader: reader.checkout == self.b, None):
            out = self.survey_incomplete("existing")
        self.assertIn("worktree HEAD cannot be read", out)
        self.assertIn("existing  fn changed", out)

    def test_missing_branch_and_head_are_reported_before_chat_skip(self) -> None:
        self.fixture.git("worktree", "remove", "--force", os.fspath(self.b))
        self.fixture.git("branch", "-D", f"mutator/{B}/chat-2")
        self.assertIn("recorded branch has no readable commit", self.survey_incomplete("existing"))

    def test_unreadable_branch_preserves_valid_checkout_evidence_with_warning(self) -> None:
        self.change(committed=True)
        with intercept_method(sibling_changes.Git, "commit",
                              lambda _g, rev: rev == f"refs/heads/mutator/{B}/chat-2", None):
            out = self.survey_incomplete("existing")
        self.assertIn("recorded branch has no readable commit", out)
        self.assertIn("existing  fn changed", out)

    def test_failed_merge_base_and_live_base_commit_read_never_use_saved_base(self) -> None:
        self.change(committed=True)
        head = self.fixture.rev_parse(where=self.b)
        with intercept_method(sibling_changes.Git, "merge_base", lambda _g, first, _s: first == head, None):
            self.assertIn("recorded base cannot be read", self.survey_incomplete("existing"))
        self.fixture.git("branch", "live-base", "canonical")
        self.record["base_branch"] = "live-base"
        self.write_record()
        with intercept_method(sibling_changes.Git, "commit",
                              lambda _g, rev: rev == "refs/heads/live-base", None):
            self.assertIn("recorded base cannot be read", self.survey_incomplete("existing"))

    def test_removed_base_uses_saved_commit_but_invalid_saved_commit_is_incomplete(self) -> None:
        self.change(committed=True)
        self.record["base_branch"] = "removed-base"
        self.fixture.git("branch", "removed-base/child", "canonical")
        self.write_record()
        self.assertIn("existing  fn changed", self.survey_ok("existing"))
        self.record["base_oid"] = "0" * 40
        self.write_record()
        self.assertIn("recorded base cannot be read", self.survey_incomplete("existing"))

    def test_wrong_top_level_common_directory_or_branch_keeps_only_committed_rows(self) -> None:
        self.change(committed=True)
        cases = (
            ("open", chat_worktrees, "open_checkout",
             lambda _common, checkout, *_a, **_kw: Path(checkout) == self.b,
             ValueError("fixture checkout refused")),
            ("branch", chat_worktrees.CheckoutReader, "branch",
             lambda reader: reader.checkout == self.b, "another-branch"),
            ("head", chat_worktrees.CheckoutReader, "head",
             lambda reader: reader.checkout == self.b, self.record["base_oid"]),
        )
        for failed, target, attr, when, reply in cases:
            with self.subTest(failed=failed):
                with intercept_method(target, attr, when, reply):
                    out = self.survey_incomplete("existing")
                self.assertIn("only its committed branch was inspected", out)
                self.assertIn("existing  fn changed", out)

    def test_failed_status_or_draft_read_keeps_committed_evidence(self) -> None:
        self.change(committed=True)
        self.fixture.write(self.b, CONTROLS, (self.b / CONTROLS).read_text().replace("{ 2 }", "{ 3 }"))
        with intercept_method(chat_worktrees.CheckoutReader, "uncommitted",
                              lambda reader, *_a, **_kw: reader.checkout == self.b,
                              OSError("fixture status failed")):
            out = self.survey_incomplete("existing")
        self.assertIn("cannot inspect uncommitted drafts", out)
        self.assertIn("existing  fn changed", out)
        with intercept_method(Path, "read_text", lambda path, *_a, **_kw: path == self.b / CONTROLS,
                              PermissionError("fixture draft unreadable")):
            out = self.survey_incomplete("existing")
        self.assertIn("cannot read draft", out)
        self.assertIn("existing  fn changed", out)

    def test_unopened_prepared_archived_and_clean_chats_do_not_warn(self) -> None:
        self.record["opened"] = False
        self.write_record()
        deferred = "d" * 32
        self.fixture.chat(deferred, 4, "Deferred chat", workspace="unopened")
        self.fixture.git("branch", f"mutator/{deferred}/chat-4", "canonical")
        archived = "e" * 32
        checkout = self.fixture.chat(archived, 5, "Archived unavailable checkout", archived=True, workspace="opened")
        self.fixture.git("worktree", "remove", "--force", os.fspath(checkout))
        out = self.survey_ok("existing")
        self.assertIn("No other working chat changes it.", out)
        self.assertNotIn("Coverage incomplete", out)
        self.record["opened"] = True
        self.write_record()
        self.assertNotIn("Coverage incomplete", self.survey_ok("existing"))

    def test_checkout_identity_is_probed_once_for_multiple_queries(self) -> None:
        self.change()
        opened: list[Path] = []
        heads: list[Path] = []
        branches: list[Path] = []
        for queries in (("existing",), ("existing", "Rect", CONTROLS)):
            with self.subTest(queries=queries):
                opened.clear()
                heads.clear()
                branches.clear()
                with patch.object(
                    chat_worktrees, "open_checkout",
                    observe_method(chat_worktrees, "open_checkout",
                                   lambda _common, checkout, *_a, **_kw: opened.append(Path(checkout)) if Path(checkout) == self.b else None),
                ), patch.object(
                    chat_worktrees.CheckoutReader, "head",
                    observe_method(chat_worktrees.CheckoutReader, "head",
                                   lambda reader: heads.append(reader.checkout) if reader.checkout == self.b else None),
                ), patch.object(
                    chat_worktrees.CheckoutReader, "branch",
                    observe_method(chat_worktrees.CheckoutReader, "branch",
                                   lambda reader: branches.append(reader.checkout) if reader.checkout == self.b else None),
                ):
                    self.survey_ok(*queries)
                self.assertEqual(len(opened), 1)
                self.assertEqual(len(heads), 1)
                self.assertEqual(len(branches), 1)

    def test_nested_repository_with_fsmonitor_in_sibling_worktree_starts_no_marker(self) -> None:
        self.change()
        marker = self.fixture.root / "fsmonitor.ran"
        hook = self.fixture.root / "fsmonitor.sh"
        write_script(hook, f'#!/bin/sh\necho ran > "{marker}.new" && mv -- "{marker}.new" "{marker}"\nexit 0\n')
        nested = self.b / COMMONS / "nested"
        nested.mkdir(parents=True)
        self.fixture.git("init", "-q", "-b", "main", where=nested)
        self.fixture.write(nested, "item.rs", "pub fn hidden() {}\n")
        self.fixture.commit(nested, "nested commit")
        self.fixture.git("config", "core.fsmonitor", os.fspath(hook), where=nested)
        self.fixture.git("add", f"{COMMONS}/nested", where=self.b)

        out = self.survey_ok(COMMONS)
        self.assertIn("existing  fn changed", out)
        self.assertFalse(marker.exists(), "sibling survey must not start nested fsmonitor")

    def test_missing_legacy_checkout_and_missing_location_are_incomplete(self) -> None:
        self.change(committed=True)
        (self.fixture.logs / f"{B}.worktrees").unlink()
        original = sibling_changes.read_chat
        def no_location(transcript):
            chat = original(transcript)
            if chat and chat.identity == B:
                chat.directory = None
                chat.checkout = None
            return chat
        with patch.object(sibling_changes, "read_chat", no_location):
            out = self.survey_incomplete("existing")
        self.assertIn("no recorded workspace location", out)
        self.assertIn("existing  fn changed", out)
        (self.b / ".git").unlink()  # Its Git registration still proves it was opened.
        self.assertIn("opened worktree", self.survey_incomplete("existing"))


APP_FILE = "editor/src/app.rs"
APP_PATH = f"app-repositories/our-apps/{APP_FILE}"


class RepositorySurveyTest(_SurveyTestCase):
    """Real temporary repositories, with app-only chats and mixed drafts."""

    def setUp(self) -> None:
        self.root = temp_dir(self)
        self.fixture = Fixture(self.root)
        self.a = self.fixture.chat(A, 1, "App-only author", workspace="unopened")
        self.b = self.fixture.chat(B, 2, "App-only sibling", workspace="unopened")
        self.repositories: dict[str, Path] = {}
        self.records: dict[str, list[dict]] = {A: [], B: []}
        self.app = self.repository("our-apps")
        self.a_app = self.opened(A, "our-apps", 1)
        self.b_app = self.opened(B, "our-apps", 2)
        self.fixture.write(self.b_app, APP_FILE, "pub fn save(value: u32) -> u32 { value + 1 }\n")
        self.head = self.fixture.commit(self.b_app, "committed save repair")
        self.fixture.write(self.b_app, APP_FILE, "pub fn save(value: u32, checked: bool) -> u32 { value + 2 }\n")
        self.fixture.write(self.b_app, "editor/src/export.rs", "pub struct MovieExport;\n")
        self.input = self.root / "host-repositories.json"

    def repository(self, name: str) -> Path:
        checkout = self.root / f"clone-{name}"
        self.fixture.git("init", "-q", "-b", "canonical-app", where=self.root, target=checkout)
        write_files(checkout, {
            "editor/Cargo.toml": '[package]\nname = "fixture-editor"\n',
            "editor/seeddesk-app.toml": 'id = "editor"\n',
            APP_FILE: "pub fn save(value: u32) -> u32 { value }\n",
        })
        self.fixture.commit(checkout, "app baseline")
        self.repositories[name] = checkout
        return checkout

    def write_records(self, identity: str) -> None:
        self.fixture.write_worktrees(identity, self.records[identity])

    def opened(self, identity: str, name: str, number: int, *, base_branch: str = "canonical-app") -> Path:
        checkout = self.fixture.worktrees[identity] / name
        clone = self.repositories[name]
        base = self.fixture.rev_parse(base_branch, where=clone)
        self.fixture.git("worktree", "add", "-q", "-b", f"mutator/{identity}/chat-{number}", os.fspath(checkout), base_branch, where=clone)
        self.records[identity].append(self.fixture.worktree_record(name, base_branch=base_branch, base_oid=base))
        self.write_records(identity)
        return checkout

    def survey(self, *arguments: str, entries: list[dict] | None = None) -> tuple[int, str]:
        if entries is None:
            entries = [{"name": name, "checkout": os.fspath(checkout),
                        "base": self.fixture.rev_parse(where=checkout)}
                       for name, checkout in self.repositories.items()]
        write_json(self.input, {"schema": 1, "repositories": entries})
        return self.fixture.survey(A, *arguments, environment={"SEEDDESK_APP_REPOSITORIES": os.fspath(self.input)})

    def test_compact_app_only_survey_merges_alias_queries_and_retains_missing_draft_coverage(self) -> None:
        queries = [APP_PATH, "app-repositories/our-apps/editor", os.fspath(self.b_app / APP_FILE)]
        for missing in (False, True):
            with self.subTest(missing=missing):
                if missing:
                    (self.b_app / ".git").unlink()
                data = self.survey_json(*queries, expected_status=2 if missing else 0)
                self.assertEqual({row["path"] for row in data["records"]},
                                 {APP_PATH} if missing else {APP_PATH, "app-repositories/our-apps/editor/src/export.rs"})
                row = next(row for row in data["records"] if row["path"] == APP_PATH)
                self.assertEqual(row["chat"], B)
                self.assertEqual(row["repository"], "our-apps")
                self.assertEqual(row["revision"], self.head)
                self.assertEqual(row["worktree"], os.fspath(self.b_app))
                self.assertEqual(row["queries"], sorted(queries))
                self.assertEqual(row["committed"]["item_names"], ["fixture_editor::app::save"])
                if missing:
                    self.assertIsNone(row["uncommitted"])
                    self.assertEqual(len(data["coverage_incomplete"]), 1)
                    self.assertEqual(data["coverage_incomplete"][0]["queries"], sorted(queries))
                else:
                    self.assertEqual(row["uncommitted"]["item_names"], ["fixture_editor::app::save"])
                    export = next(row for row in data["records"] if row["path"].endswith("/export.rs"))
                    self.assertEqual(export["queries"], ["app-repositories/our-apps/editor"])

    def test_json_unknown_repository_reports_gap_without_false_absence(self) -> None:
        data = self.survey_json("app-repositories/unknown-apps/file.rs", entries=[], expected_status=2)
        self.assertEqual(data["queries"][0]["coverage"], "incomplete")
        self.assertTrue(data["coverage_incomplete"])
        self.assertEqual(data["records"], [])

    def test_json_unreadable_app_integration_keeps_its_committed_branch(self) -> None:
        self.fixture.manager(integration={"repositories": [{"name": "our-apps", "oid": "0" * 40}]})
        data = self.survey_json(APP_PATH, expected_status=2)
        self.assertEqual(len(data["records"]), 1)
        self.assertEqual(data["records"][0]["revision"], self.head)
        self.assertIn("integration commit cannot be read", data["coverage_incomplete"][0]["reason"])

    def test_scoped_app_aliases_match_unscoped_records_without_other_repositories(self) -> None:
        broad = self.survey_json("save")
        expected = [dict(row, queries=[]) for row in broad["records"] if row["path"] == APP_PATH]
        queries = [APP_PATH + "::save", os.fspath(self.app / APP_FILE) + "::fixture_editor::app::save",
                   os.fspath(self.b_app / APP_FILE) + "::save"]
        with patch.object(sibling_changes.Git, "files_naming", forbid("broad app discovery")), \
             patch.object(sibling_changes, "CANONICAL_FILES", 0):
            rows = self.survey_json(*queries)["records"]
        self.assertEqual([dict(row, queries=[]) for row in rows], expected)
        self.assertTrue(all(row["queries"] == sorted(queries) for row in rows))
        for mode in ((), ("--full",)):
            out = self.survey_ok(*mode, queries[0])
            self.assertIn("pub fn save(value: u32, checked: bool)", out)
            self.assertNotIn("MovieExport", out)
        (self.b_app / ".git").unlink()
        data = self.survey_json(queries[0], expected_status=2)
        row = next(row for row in data["records"] if row["source"] == "chat")
        self.assertEqual(row["revision"], self.head)
        self.assertIsNone(row["uncommitted"])
        self.assertTrue(data["coverage_incomplete"])

    def test_scoped_unknown_app_keeps_coverage_notice(self) -> None:
        data = self.survey_json("app-repositories/unknown-apps/src/app.rs::save", entries=[], expected_status=2)
        self.assertEqual(data["records"], [])
        self.assertIn("not in the trusted host list", str(data["coverage_incomplete"]))

    def test_app_only_chats_show_committed_and_dirty_versions_with_signatures(self) -> None:
        out = self.survey_ok(APP_PATH)
        self.assertFalse((self.a / "SeedDesk").exists())
        self.assertFalse((self.b / "SeedDesk").exists())
        self.assertIn("This chat has no worktree yet; reading Git through", out)
        self.assertIn(f"[App-only sibling](chat:{B})", out)
        self.assertIn(os.fspath(self.b_app), out)
        self.assertIn("repository our-apps", out)
        self.assertIn("changed, committed; then changed, uncommitted", out)
        self.assertIn("pub fn save(value: u32, checked: bool) -> u32", out)
        self.assertIn("1 other working chat changes it.", out)
        self.assertIn(f"committed up to {self.head[:10]}: not accepted by a gate yet", out)
        self.assertGreaterEqual(out.count("#"), 2)

    def test_absolute_clone_and_sibling_paths_and_composed_link_are_equivalent(self) -> None:
        for path in (self.app / APP_FILE, self.a_app / APP_FILE, self.b_app / APP_FILE):
            out = self.survey_ok(os.fspath(path))
            self.assertIn(APP_PATH, out)
            self.assertIn(f"(chat:{B})", out)
        linked = self.fixture.repository / "app-repositories/our-apps"
        linked.parent.mkdir()
        linked.symlink_to(self.app, target_is_directory=True)
        self.assertIn(APP_PATH, self.survey_ok(os.fspath(linked / APP_FILE)))

    def test_items_words_and_untracked_modules_include_external_apps(self) -> None:
        for arguments in (("save",), ("fixture_editor::app::save",), ("export", "--like"), ("app-repositories",)):
            out = self.survey_ok(*arguments)
            self.assertIn(f"(chat:{B})", out)
            self.assertIn("1 other working chat changes it.", out)
        _, out = self.survey("MovieExport")
        self.assertIn("fixture_editor::export::MovieExport", out)
        self.assertIn("added, untracked, uncommitted", out)

    def test_multiple_repositories_use_separate_objects_and_count_each_chat_once(self) -> None:
        self.repository("more-apps")
        other = self.opened(B, "more-apps", 2)
        self.fixture.write(other, APP_FILE, "pub fn save(value: u32, remote: bool) -> u32 { value }\n")
        _, out = self.survey("save")
        self.assertIn("app-repositories/more-apps/", out)
        self.assertIn("checked: bool", out)
        self.assertIn("remote: bool", out)
        self.assertIn("1 other working chat changes it.", out)
        self.assertNotIn("2 other working chats", out)
        _, out = self.survey(APP_PATH)
        self.assertNotIn("more-apps", out)

    def test_host_entry_may_be_own_worktree_and_canonical_remains_the_clone(self) -> None:
        own_head = self.fixture.rev_parse(where=self.a_app)
        out = self.survey_ok(APP_PATH, entries=[{"name": "our-apps", "checkout": os.fspath(self.a_app), "base": own_head}])
        self.assertIn(f"canonical canonical-app at {own_head[:10]}", out)
        self.assertIn("checked: bool", out)

    def test_progress_matches_app_commit_in_acceptance_logs_and_proposals(self) -> None:
        seed_head = self.fixture.rev_parse()
        self.fixture.gate(B, "old", seed_head, "passed", repositories=[["our-apps", "0" * 40]])
        _, out = self.survey(APP_PATH)
        self.assertNotIn("accepted by its gate", out)
        self.fixture.gate(B, "flake", seed_head, "passed", operation="flake_gate", repositories=[["our-apps", self.head]])
        _, out = self.survey(APP_PATH)
        self.assertNotIn("accepted by its gate", out)
        self.fixture.gate(B, "pending", seed_head, None, repositories=[["our-apps", self.head]])
        _, out = self.survey(APP_PATH)
        self.assertIn("its gate has started, no result yet", out)
        self.fixture.gate(B, "passed", seed_head, "passed", repositories=[["our-apps", self.head]])
        _, out = self.survey(APP_PATH)
        self.assertIn("accepted by its gate", out)
        self.fixture.manager([{"chat_id": f"mutator/{B}/chat-2", "commit_oid": seed_head,
                              "repositories": [{"name": "our-apps", "commit_oid": self.head}],
                              "status": {"status": "queued"}}])
        _, out = self.survey(APP_PATH)
        self.assertIn("approved, queued at the merge manager", out)

    def test_landed_repair_and_app_integration_are_visible_from_own_base(self) -> None:
        self.fixture.git("merge", "-q", "--ff-only", self.head, where=self.app)
        out = self.survey_ok(APP_PATH)
        self.assertIn("Canonical in our-apps changed it since this chat's base", out)
        self.assertIn("committed save repair", out)
        self.assertNotIn("changed, committed; then", out)  # B's commit is now canonical, its draft remains.
        self.assertIn("changed, uncommitted", out)
        self.fixture.git("worktree", "add", "-q", "-b", "integration-app", os.fspath(self.root / "integration-app"), where=self.app)
        self.fixture.write(self.root / "integration-app", APP_FILE, "pub fn save(value: u32, approved: bool) -> u32 { value }\n")
        integrated = self.fixture.commit(self.root / "integration-app", "integration")
        self.fixture.manager(integration={"repositories": [{"name": "our-apps", "oid": integrated}]})
        _, out = self.survey(APP_PATH)
        self.assertIn("The merge manager's integration in our-apps changes it", out)
        self.assertIn("approved: bool", out)

    def test_recorded_parent_branch_and_deleted_base_branch_are_respected(self) -> None:
        parent = f"mutator/{B}/chat-2"
        self.records[A][0].update(base_branch=parent, base_oid=self.head)
        self.write_records(A)
        self.fixture.git("merge", "-q", "--ff-only", self.head, where=self.a_app)
        self.fixture.write(self.a_app, APP_FILE, "pub fn save(value: u32, own: bool) -> u32 { value }\n")
        own = self.survey_ok(APP_PATH).split("(this chat)", 1)[1]
        self.assertNotIn("changed, committed", own)
        self.records[B][0]["base_branch"] = "removed-base-branch"
        self.write_records(B)
        self.assertIn("changed, committed", self.survey_ok(APP_PATH))

    def test_missing_opened_worktree_keeps_branch_from_becoming_false_absence(self) -> None:
        self.fixture.git("worktree", "remove", "--force", os.fspath(self.b_app), where=self.app)
        out = self.survey_incomplete(APP_PATH)
        self.assertIn("opened worktree", out)
        self.assertIn("only its committed branch was inspected", out)
        self.assertIn("save  fn changed", out)
        self.assertIn(B, out)

    def test_seeddesk_failure_only_marks_queries_that_select_seeddesk(self) -> None:
        self.records[B].append(self.fixture.worktree_record())
        self.write_records(B)
        self.assertNotIn("repository SeedDesk:", self.survey_ok(APP_PATH))
        status, out = self.survey(APP_PATH, CONTROLS)
        self.assertEqual(status, 2, out)
        app_section, seeddesk_section = out.split(f"== {CONTROLS} (path) ==", 1)
        self.assertNotIn("Coverage incomplete", app_section)
        self.assertIn("repository SeedDesk:", seeddesk_section)
        self.assertNotIn("No other working chat changes it.", seeddesk_section)

    def test_unreadable_repository_preserves_other_results(self) -> None:
        entries = [{"name": "our-apps", "checkout": os.fspath(self.app)},
                   {"name": "missing-apps", "checkout": os.fspath(self.root / "missing")}]
        out = self.survey_incomplete("save", entries=entries)
        self.assertIn("missing-apps", out)
        self.assertIn("checked: bool", out)
        self.assertIn("1 other working chat changes it.", out)

    def test_unknown_unconfigured_or_damaged_records_are_explicit(self) -> None:
        self.assertIn("not in the trusted host list", self.survey_incomplete("app-repositories/unknown-apps/editor"))
        self.survey_incomplete(APP_PATH, entries=[])
        write_file(self.fixture.logs / f"{B}.worktrees", '{"schema":99,"worktrees":[]}')
        self.assertIn("unknown format", self.survey_incomplete(APP_PATH))
        (self.fixture.logs / f"{B}.worktrees").unlink()
        self.assertIn("no readable recorded base", self.survey_incomplete(APP_PATH))

    def test_invalid_host_input_and_failed_git_reads_cannot_report_absence(self) -> None:
        write_file(self.input, "{")
        status, out = self.fixture.survey(A, APP_PATH, environment={"SEEDDESK_APP_REPOSITORIES": os.fspath(self.input)})
        self.assert_incomplete(status, out)
        with intercept_method(chat_worktrees.CheckoutReader, "uncommitted",
                              lambda reader, *_a, **_kw: reader.checkout == self.b_app,
                              OSError("fixture status failed")):
            self.assertIn("cannot inspect uncommitted drafts", self.survey_incomplete(APP_PATH))
        with intercept_method(sibling_changes.Git, "run",
                              lambda g, *args: args[0] == "diff" and g.checkout == self.app, None):
            self.assertIn("cannot compare", self.survey_incomplete(APP_PATH))

    def test_unopened_and_archived_chats_are_excluded_and_clean_coverage_can_prove_absence(self) -> None:
        write_file(self.fixture.logs / f"{B}.archived", "")
        # A prepared worktree does not exist yet, and is no missing draft.
        self.repository("prepared-apps")
        base = self.fixture.rev_parse(where=self.repositories["prepared-apps"])
        self.records[A].append(
            self.fixture.worktree_record("prepared-apps", base_branch="canonical-app", base_oid=base, opened=False)
        )
        self.write_records(A)
        out = self.survey_ok(APP_PATH)
        self.assertNotIn(B, out)
        self.assertIn("No other working chat changes it.", out)

    def test_non_rust_metadata_and_deleted_rust_files_are_surveyed(self) -> None:
        self.fixture.write(self.b_app, "editor/TestJobDefinitions.json", '{"standard_jobs":[]}')
        _, out = self.survey("app-repositories/our-apps/editor/TestJobDefinitions.json")
        self.assertIn("added, untracked, uncommitted", out)
        self.assertIn(f"(chat:{B})", out)
        (self.b_app / APP_FILE).unlink()
        out = self.survey_ok(APP_PATH)
        self.assertIn("deleted, uncommitted", out)
        self.assertIn("fn removed", out)

    def test_external_absolute_announcement_reaches_composed_path_query(self) -> None:
        self.survey_ok(os.fspath(self.a_app / APP_FILE), "--announce", "adding checked saving")
        self.assertIn("adding checked saving", self.survey_ok(APP_PATH))
