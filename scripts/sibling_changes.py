#!/usr/bin/env python3
"""
Surveys active Mutator chats and SEEDDESK_APP_REPOSITORIES read-only (Git without optional locks),
exiting 2 on incomplete coverage; FILE.rs::ITEM skips the 60-file bound, and --compact/--json
(schema 1) cap item samples at 8 without dropping files, chats, or coverage notices.
Compares normalized Rust tokens (ignores comments/layout/proven commas; keeps singleton tuple commas
and unproved macro/syntax; #digests may collide); only --announce/--withdraw writes gitignored
.artifacts/sibling-intents.json.
"""

from __future__ import annotations

import argparse
from dataclasses import dataclass, field, replace
import datetime
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import time
from typing import Iterable, Iterator

sys.path.insert(0, os.fspath(Path(__file__).resolve().parent))

import atomic_file  # noqa: E402
import app_location  # noqa: E402
import chat_worktrees  # noqa: E402

IDENTITY = re.compile(r"^[0-9a-f]{32}$")
BRANCH = re.compile(r"^mutator/([0-9a-f]{32})/")
SEGMENT = re.compile(r"^(?:r#)?[A-Za-z_][A-Za-z0-9_]*$")
GATE_LOG_HEADER = "SEEDDESK_GATE_LOG "
GATE_LOG_FOOTER = "SEEDDESK_GATE_LOG_END "
INTENTS = Path(".artifacts") / "sibling-intents.json"
INTEGRATION_REFERENCE = "refs/seeddesk/merge-manager/integration"

DISPLAY_LIMIT = 320
ITEMS_PER_FILE = 30
CANONICAL_DEFINITIONS = 12
CANONICAL_FILES = 60
COMPACT_ITEMS = 8
COMPACT_NAME_LENGTH = 120

PROPOSAL_STATES = {
    "awaiting_approval": "submitted to the merge manager, awaiting the person's approval",
    "queued": "approved, queued at the merge manager",
    "integrating": "approved, being merged by the merge manager",
    "conflict": "approved, but merging it conflicted and went back to the chat",
    "awaiting_conflict_repair": "approved, waiting for the merge manager's repair",
    "awaiting_repair_approval": "approved, its repair awaits the person's approval",
    "integrated": "in the merge manager's integration, not on canonical yet",
    "landed": "landed on canonical",
    "withdrawn": "withdrawn from the merge manager",
    "blocked": "blocked at the merge manager",
}




@dataclass(frozen=True)
class Token:
    kind: str  # "word", "literal", "lifetime" or "punct"
    text: str
    start: int
    end: int


_RAW_STRING = re.compile(r'(?:br|cr|r)(#*)"')
_CHAR = re.compile(r"'(?:\\(?:u\{[0-9A-Fa-f_]*\}|x[0-9A-Fa-f]{2}|.)|[^\\'\n])'", re.S)
_LIFETIME = re.compile(r"'(?:r#)?[A-Za-z_][A-Za-z0-9_]*")
_WORD = re.compile(r"(?:r#)?[A-Za-z_][A-Za-z0-9_]*")
_NUMBER = re.compile(r"[0-9][0-9A-Za-z_]*(?:\.[0-9][0-9A-Za-z_]*)?")


def lex(source: str) -> list[Token]:
    """Rust tokens without comments; a broken draft still lexes to the end."""
    tokens: list[Token] = []
    i, n = 0, len(source)
    while i < n:
        c = source[i]
        if c.isspace():
            i += 1
            continue
        if source.startswith("//", i):
            newline = source.find("\n", i)
            i = n if newline < 0 else newline + 1
            continue
        if source.startswith("/*", i):
            depth, j = 0, i
            while j < n:
                if source.startswith("/*", j):
                    depth, j = depth + 1, j + 2
                elif source.startswith("*/", j):
                    depth, j = depth - 1, j + 2
                    if depth == 0:
                        break
                else:
                    j += 1
            i = j
            continue
        raw = _RAW_STRING.match(source, i)
        if raw:
            close = '"' + raw.group(1)
            j = source.find(close, raw.end())
            end = n if j < 0 else j + len(close)
            tokens.append(Token("literal", source[i:end], i, end))
            i = end
            continue
        if c == '"' or (c in "bc" and source.startswith('"', i + 1)):
            j = i + 1 if c == '"' else i + 2
            while j < n and source[j] != '"':
                j += 2 if source[j] == "\\" else 1
            end = min(j + 1, n)
            tokens.append(Token("literal", source[i:end], i, end))
            i = end
            continue
        if c == "'" or (c == "b" and source.startswith("'", i + 1)):
            char = _CHAR.match(source, i + 1 if c == "b" else i)
            if char:
                tokens.append(Token("literal", source[i : char.end()], i, char.end()))
                i = char.end()
                continue
            if c == "'":
                lifetime = _LIFETIME.match(source, i)
                if lifetime:
                    tokens.append(Token("lifetime", lifetime.group(), i, lifetime.end()))
                    i = lifetime.end()
                    continue
        word = _WORD.match(source, i)
        if word:
            tokens.append(Token("word", word.group(), i, word.end()))
            i = word.end()
            continue
        number = _NUMBER.match(source, i)
        if number:
            tokens.append(Token("literal", number.group(), i, number.end()))
            i = number.end()
            continue
        tokens.append(Token("punct", c, i, i + 1))
        i += 1
    return tokens


def matching(tokens: list[Token]) -> dict[int, int]:
    """Each opening delimiter's closing one; an unclosed one runs to the end."""
    pairs = {"(": ")", "[": "]", "{": "}"}
    stack: list[int] = []
    close: dict[int, int] = {}
    for index, token in enumerate(tokens):
        if token.kind != "punct":
            continue
        if token.text in pairs:
            stack.append(index)
        elif token.text in ")]}":
            while stack:
                opener = stack.pop()
                if pairs[tokens[opener].text] == token.text:
                    close[opener] = index
                    break
                close[opener] = index
    for opener in stack:
        close[opener] = len(tokens)
    return close


@dataclass(frozen=True)
class Item:
    kind: str
    digest: str
    display: str


def tidy(text: str) -> str:
    text = re.sub(r"([(\[]) ", r"\1", text)
    text = re.sub(r",? ([)\]])", r"\1", text)
    return re.sub(r",? \}", " }", text)


QUALIFIERS = {"default", "async", "unsafe", "extern", "safe", "auto"}


@dataclass
class _CommaGroup:
    opening: int
    parent: _CommaGroup | None
    members: list[int] = field(default_factory=list)
    closing: int | None = None
    valid: bool = True
    opaque: bool = False
    value: bool = False
    parameters: bool = False
    angles: int = 0


class _FormattingCommas:
    """
    Deliberately small allowlist, not a Rust expression parser: parenthesized lists need >=2
    elements before trailing commas are optional, while angles, closures, macro/attribute trees, and
    broken delimiters stay opaque and keep punctuation.
    Each token belongs to one group's direct members so classification visits members a bounded
    number of times even on nested input.
    """

    _NON_VALUES = QUALIFIERS | {
        "fn", "struct", "enum", "union", "trait", "impl", "mod", "use", "type",
        "const", "static", "let", "if", "else", "while", "for", "loop", "match",
        "return", "break", "continue", "where", "pub", "in", "as", "move", "macro",
        "macro_rules", "dyn", "ref", "mut", "await", "yield", "become", "box", "try",
        "do", "abstract", "final", "override", "priv", "typeof", "unsized", "virtual",
    }

    def __init__(self, tokens: list[Token]) -> None:
        self.tokens = tokens
        self.groups: dict[int, _CommaGroup] = {}
        self.optional: set[int] = set()
        stack: list[_CommaGroup] = []
        root_angles = 0
        closed: dict[int, _CommaGroup] = {}
        pairs = {"(": ")", "[": "]", "{": "}"}
        for index, token in enumerate(tokens):
            text = token.text if token.kind == "punct" else ""
            if text in pairs:
                parent = stack[-1] if stack else None
                if parent:
                    parent.members.append(index)
                previous = tokens[index - 1].text if index else ""
                before = tokens[index - 2].text if index > 1 else ""
                macro = previous == "!" and index > 1 and tokens[index - 2].kind == "word"
                macro = macro or (before == "!" and index > 2 and tokens[index - 3].text == "macro_rules")
                attribute = text == "[" and (previous == "#" or (previous == "!" and before == "#"))
                macro = macro or (index > 1 and before == "macro")
                macro = macro or (index - 1 in closed and closed[index - 1].opaque)
                angles = parent.angles if parent else root_angles
                group = _CommaGroup(index, parent, opaque=bool(parent and parent.opaque) or bool(angles) or macro or attribute)
                self.groups[index] = group
                stack.append(group)
            elif text and text in ")]}":
                while stack and pairs[tokens[stack[-1].opening].text] != text:
                    stack.pop().valid = False
                    if stack:
                        stack[-1].valid = False
                if stack:
                    group = stack.pop()
                    group.closing = index
                    closed[index] = group
            else:
                if stack:
                    stack[-1].members.append(index)
                if text == "<":
                    if stack:
                        stack[-1].angles += 1
                    else:
                        root_angles += 1
                elif text == ">" and (index == 0 or tokens[index - 1].text != "-"):
                    if stack:
                        stack[-1].angles = max(0, stack[-1].angles - 1)
                    else:
                        root_angles = max(0, root_angles - 1)
        for group in stack:
            group.valid = False
        groups = list(self.groups.values())
        for group in reversed(groups):
            if not group.valid and group.parent:
                group.parent.valid = False
        for group in groups:
            if group.parent and not group.parent.valid:
                group.valid = False
        for group in reversed(groups):
            if not group.valid or group.opaque or group.closing is None:
                continue
            pieces, trailing = self.pieces(group)
            simple = all(self.term(piece) for piece in pieces)
            text = tokens[group.opening].text
            previous = tokens[group.opening - 1] if group.opening else None
            before = tokens[group.opening - 2].text if group.opening > 1 else ""
            if text == "(":
                function = previous is not None and (previous.text == "fn" or before == "fn")
                group.parameters = function and all(self.parameter(piece, previous.text == "fn") for piece in pieces)
                call = previous is not None and previous.kind == "word" and previous.text not in self._NON_VALUES
                group.value = simple
                if trailing is not None and (group.parameters or (simple and (call or len(pieces) > 1))):
                    self.optional.add(trailing)
            elif text == "[":
                # A postfix bracket is indexing, whose grammar is not a list.
                postfix = previous is not None and (previous.kind in ("word", "literal") and previous.text not in self._NON_VALUES
                                                   or previous.text in (")", "]"))
                group.value = simple and not postfix
                if trailing is not None and group.value:
                    self.optional.add(trailing)

    def pieces(self, group: _CommaGroup) -> tuple[list[list[int]], int | None]:
        pieces: list[list[int]] = []
        start = 0
        for offset, index in enumerate(group.members):
            if self.tokens[index].text == "," and self.tokens[index].kind == "punct":
                pieces.append(group.members[start:offset])
                start = offset + 1
        trailing = group.members[-1] if group.members and start == len(group.members) else None
        if start < len(group.members):
            pieces.append(group.members[start:])
        return pieces, trailing

    def term(self, members: list[int]) -> bool:
        offset = 0
        while offset < len(members) and self.tokens[members[offset]].text in ("&", "*", "-", "!", "ref", "mut"):
            offset += 1
            if offset < len(members) and self.tokens[members[offset]].kind == "lifetime":
                offset += 1
        if offset == len(members):
            return False
        index = members[offset]
        token = self.tokens[index]
        group = self.groups.get(index)
        if token.text == "fn" and offset + 1 < len(members):
            parameters = self.groups.get(members[offset + 1])
            if not parameters or not parameters.parameters:
                return False
            offset += 2
        elif group and group.value:
            offset += 1
        elif token.kind == "literal" or (token.kind == "word" and token.text not in self._NON_VALUES):
            offset += 1
        else:
            return False
        while offset < len(members):
            index = members[offset]
            group = self.groups.get(index)
            if group and group.value and self.tokens[index].text == "(":
                offset += 1
            elif self.tokens[index].text == "." and offset + 1 < len(members) and self.tokens[members[offset + 1]].kind in ("word", "literal"):
                offset += 2
            elif offset + 2 < len(members) and self.tokens[index].text == ":" and self.tokens[members[offset + 1]].text == ":" and self.tokens[members[offset + 2]].kind == "word":
                offset += 3
            else:
                return False
        return True

    def parameter(self, members: list[int], unnamed: bool = False) -> bool:
        for offset, index in enumerate(members):
            if self.tokens[index].text == ":" and (offset == 0 or self.tokens[members[offset - 1]].text != ":") and (offset + 1 == len(members) or self.tokens[members[offset + 1]].text != ":"):
                return self.term(members[:offset]) and self.term(members[offset + 1:])
        return self.term(members) and (unnamed or any(self.tokens[index].text == "self" for index in members))

    def item_list(self, opening: int, kind: str) -> None:
        group = self.groups.get(opening)
        if not group or not group.valid or group.opaque:
            return
        pieces, trailing = self.pieces(group)
        def member(piece: list[int]) -> bool:
            if kind != "field":
                return self.term(piece)
            if piece and self.tokens[piece[0]].text == "pub":
                piece = piece[1:]
                if piece and piece[0] in self.groups:
                    visibility = self.groups[piece[0]]
                    if not visibility.valid or visibility.opaque or len(visibility.members) != 1 or self.tokens[visibility.members[0]].text not in ("crate", "self", "super"):
                        return False
                    piece = piece[1:]
            return self.parameter(piece)
        if trailing is not None and all(member(piece) for piece in pieces):
            self.optional.add(trailing)


class RustItems:
    """
    Keys file-level Rust items by module path, including impl/trait members (Type::method), trait
    impl headers (Type::impl Trait), macro_rules!, struct named fields, and enum variants.
    Items inside function bodies and #[cfg(test)] modules are intentionally excluded.
    """

    def __init__(self, source: str, module: tuple[str, ...]) -> None:
        self.tokens = lex(source)
        self.close = matching(self.tokens)
        self.commas = _FormattingCommas(self.tokens)
        self.items: dict[tuple[str, ...], Item] = {}
        self.parse(0, len(self.tokens), module, module)

    def is_punct(self, index: int, text: str) -> bool:
        return index < len(self.tokens) and self.tokens[index].kind == "punct" and self.tokens[index].text == text

    def word(self, index: int) -> str | None:
        if index < len(self.tokens) and self.tokens[index].kind == "word":
            return self.tokens[index].text
        return None

    def display(self, start: int, end: int) -> str:
        parts: list[str] = []
        previous: Token | None = None
        for token in self.tokens[start:end]:
            if previous is not None and token.start > previous.end:
                parts.append(" ")
            parts.append(token.text)
            previous = token
        return tidy("".join(parts))

    def digest(self, start: int, end: int) -> str:
        texts = [self.tokens[index].text for index in range(start, min(end, len(self.tokens)))
                 if index not in self.commas.optional]
        return hashlib.sha256(" ".join(texts).encode()).hexdigest()[:7]

    def record(self, key: tuple[str, ...], kind: str, digest: str, display: str) -> None:
        known = self.items.get(key)
        if known is not None:
            # Two definitions under one name, such as `fmt` in a Display and a
            # Debug impl or the arms of a cfg: either changing changes the item.
            digest = hashlib.sha256(f"{known.digest} {digest}".encode()).hexdigest()[:7]
            kind, display = known.kind, known.display
        self.items[key] = Item(kind, digest, display)

    def skip_group(self, index: int) -> int:
        return self.close.get(index, index) + 1

    def body_or_semicolon(self, index: int, end: int) -> int:
        while index < end:
            token = self.tokens[index]
            if token.kind == "punct":
                if token.text in "{;":
                    return index
                if token.text in "([":
                    index = self.skip_group(index)
                    continue
            index += 1
        return end

    def semicolon(self, index: int, end: int) -> int:
        while index < end:
            token = self.tokens[index]
            if token.kind == "punct":
                if token.text == ";":
                    return index
                if token.text in "([{":
                    index = self.skip_group(index)
                    continue
            index += 1
        return end

    def parse(self, start: int, end: int, module: tuple[str, ...], owner: tuple[str, ...]) -> None:
        i = start
        while i < end:
            item_start = i
            test_only = False
            while self.is_punct(i, "#"):
                j = i + 1 + (1 if self.is_punct(i + 1, "!") else 0)
                if not self.is_punct(j, "["):
                    break
                close = self.close[j]
                attribute = self.display(j + 1, min(close, end)).replace(" ", "")
                test_only = test_only or attribute in ("cfg(test)", "test")
                i = close + 1
            if i >= end:
                return
            declaration = i
            if self.word(i) == "pub":
                i += 1
                if self.is_punct(i, "("):
                    i = self.skip_group(i)
            while True:
                word = self.word(i)
                if word in QUALIFIERS:
                    i += 1
                    if word == "extern" and i < end and self.tokens[i].kind == "literal":
                        i += 1
                elif word == "const" and self.word(i + 1) in ("fn", "unsafe", "async", "extern"):
                    i += 1
                else:
                    break
            if i >= end:
                return
            keyword = self.word(i)
            name = self.word(i + 1)
            if keyword == "fn" and name:
                body = self.body_or_semicolon(i + 2, end)
                stop = self.skip_group(body) if self.is_punct(body, "{") else body + 1
                if not test_only:
                    signature = self.display(declaration, body)
                    shown = signature + (" { … }" if self.is_punct(body, "{") else ";")
                    self.record(owner + (name,), "fn", self.digest(item_start, stop), shown)
                i = stop
            elif keyword in ("struct", "union", "enum") and name:
                body = self.body_or_semicolon(i + 2, end)
                stop = self.skip_group(body) if self.is_punct(body, "{") else body + 1
                if not test_only:
                    self.commas.item_list(body, "variant" if keyword == "enum" else "field")
                    self.record(
                        owner + (name,), keyword, self.digest(item_start, stop), self.display(declaration, stop)
                    )
                    if self.is_punct(body, "{"):
                        self.members_of(body, owner + (name,), "variant" if keyword == "enum" else "field")
                i = stop
            elif keyword == "trait" and name:
                body = self.body_or_semicolon(i + 2, end)
                stop = self.skip_group(body) if self.is_punct(body, "{") else body + 1
                if not test_only:
                    self.record(owner + (name,), "trait", self.digest(item_start, body), self.display(declaration, body))
                    if self.is_punct(body, "{"):
                        self.parse(body + 1, self.close[body], module, owner + (name,))
                i = stop
            elif keyword == "impl":
                body = self.body_or_semicolon(i + 1, end)
                stop = self.skip_group(body) if self.is_punct(body, "{") else body + 1
                if not test_only:
                    trait, subject = self.impl_names(i + 1, body)
                    if trait is not None:
                        self.record(
                            module + (subject, f"impl {trait}"),
                            "impl",
                            self.digest(item_start, body),
                            self.display(declaration, body),
                        )
                    if self.is_punct(body, "{"):
                        self.parse(body + 1, self.close[body], module, module + (subject,))
                i = stop
            elif keyword == "mod" and name:
                body = self.body_or_semicolon(i + 2, end)
                stop = self.skip_group(body) if self.is_punct(body, "{") else body + 1
                if not test_only:
                    shown = self.display(declaration, body) + (";" if self.is_punct(body, ";") else "")
                    self.record(owner + (name,), "mod", self.digest(item_start, body), shown)
                    if self.is_punct(body, "{"):
                        self.parse(body + 1, self.close[body], module + (name,), module + (name,))
                i = stop
            elif keyword in ("type", "const", "static") and name:
                if keyword == "static" and name == "mut":
                    name = self.word(i + 2)
                stop = self.semicolon(i + 2, end) + 1
                if not test_only and name and name != "_":
                    self.record(owner + (name,), keyword, self.digest(item_start, stop), self.display(declaration, stop))
                i = stop
            elif keyword == "macro_rules" and self.is_punct(i + 1, "!") and self.word(i + 2):
                macro = self.word(i + 2) or ""
                group = i + 3
                stop = self.skip_group(group) if group < end and self.tokens[group].text in "([{" else group
                if self.is_punct(stop, ";"):
                    stop += 1
                if not test_only:
                    self.record(owner + (macro,), "macro", self.digest(item_start, stop), f"macro_rules! {macro} {{ … }}")
                i = stop
            elif keyword in ("use",) or (keyword == "crate" and self.word(i - 1) == "extern"):
                i = self.semicolon(i, end) + 1
            elif self.is_punct(i, "{"):
                i = self.skip_group(i)  # an extern block
            elif keyword and self.is_punct(i + 1, "!"):
                j = i + 2 + (1 if self.word(i + 2) else 0)
                i = self.skip_group(j) if j < end and self.tokens[j].text in "([{" else j
                if self.is_punct(i, ";"):
                    i += 1
            elif i < end and self.tokens[i].text in "([{":
                i = self.skip_group(i)
            else:
                i += 1
            i = max(i, item_start + 1)

    def members_of(self, body: int, owner: tuple[str, ...], kind: str) -> None:
        for start, stop in self.pieces(body + 1, self.close[body]):
            i = start
            while self.is_punct(i, "#") and self.is_punct(i + 1, "["):
                i = self.skip_group(i + 1)
            declaration = i
            if self.word(i) == "pub":
                i += 1
                if self.is_punct(i, "("):
                    i = self.skip_group(i)
            name = self.word(i)
            if name is None or i >= stop:
                continue
            if kind == "field" and not (self.is_punct(i + 1, ":") and not self.is_punct(i + 2, ":")):
                continue
            self.record(owner + (name,), kind, self.digest(start, stop), self.display(declaration, stop))

    def pieces(self, start: int, end: int) -> Iterator[tuple[int, int]]:
        """Comma-separated pieces at this level; generics' commas stay inside."""
        piece, angle, value, i = start, 0, False, start
        while i < end:
            token = self.tokens[i]
            if token.kind == "punct":
                if token.text in "([{":
                    i = self.skip_group(i)
                    continue
                if token.text == "=" and angle == 0:
                    value = True
                elif not value and token.text == "<":
                    angle += 1
                elif not value and token.text == ">" and not (i > 0 and self.tokens[i - 1].text == "-"):
                    angle = max(0, angle - 1)
                elif token.text == "," and (angle == 0 or value):
                    yield piece, i
                    piece, angle, value = i + 1, 0, False
            i += 1
        if piece < end:
            yield piece, end

    def impl_names(self, start: int, end: int) -> tuple[str | None, str]:
        i, angle = start, 0
        if self.is_punct(i, "<"):
            while i < end:
                text = self.tokens[i].text
                if text == "<":
                    angle += 1
                elif text == ">" and self.tokens[i - 1].text != "-":
                    angle -= 1
                    if angle == 0:
                        i += 1
                        break
                i += 1
        head = i
        split = None
        depth = 0
        k = head
        while k < end:
            token = self.tokens[k]
            if token.text == "<":
                depth += 1
            elif token.text == ">" and self.tokens[k - 1].text != "-":
                depth -= 1
            elif token.kind == "punct" and token.text in "([":
                k = self.skip_group(k)
                continue
            elif depth == 0 and token.text == "where":
                end = k
                break
            elif depth == 0 and token.text == "for" and not self.is_punct(k + 1, "<"):
                split = k
            k += 1

        def last_name(a: int, b: int) -> str:
            level = 0
            name = None
            for token in self.tokens[a:b]:
                if token.text == "<":
                    level += 1
                elif token.text == ">":
                    level -= 1
                elif level == 0 and token.kind == "word" and token.text not in ("dyn", "mut", "impl", "const", "for"):
                    name = token.text
            return name or self.display(a, b) or "?"

        if split is None:
            return None, last_name(head, end)
        return last_name(head, split), last_name(split + 1, end)




@dataclass(frozen=True)
class Query:
    text: str
    path: str | None = None  # a repository path; with segments, one exact Rust file
    segments: tuple[str, ...] = ()
    macro: bool = False
    like: bool = False

    @property
    def needle(self) -> str:
        return self.segments[-1] if self.segments else ""

    def matches(self, full: tuple[str, ...], item_start: int, item: Item) -> bool:
        if self.like:
            # A field or variant counts by its own name, not its type's.
            word = self.needle.lower()
            names = full[-1:] if item.kind in ("field", "variant") else full[1:]
            return any(word in segment.lower() for segment in names)
        if self.macro and (item.kind != "macro" or full[-1] != self.needle):
            return False
        length = len(self.segments)
        for i in range(len(full) - length + 1):
            if full[i : i + length] == self.segments and i + length >= item_start:
                ends_on_member = i + length == len(full)
                if item.kind in ("field", "variant") and not ends_on_member:
                    return False
                return True
        return False

    def related(self, other: Query) -> bool:
        if self.path is not None and other.path is not None:
            a, b = self.path, other.path
            if a and b and a != b and not a.startswith(b + "/") and not b.startswith(a + "/"):
                return False
            if not self.segments or not other.segments:
                return True
        elif not self.segments or not other.segments:
            return False
        if self.like or other.like:
            words = [query.needle.lower() for query in (self, other) if query.like]
            names = [segment.lower() for query in (self, other) for segment in query.segments]
            return any(word in name for word in words for name in names)
        a, b = self.segments, other.segments
        short, long = (a, b) if len(a) <= len(b) else (b, a)
        return a[-1] == b[-1] or any(long[i : i + len(short)] == short for i in range(len(long) - len(short) + 1))


def parse_query(text: str, like: bool, checkout: Path, roots: dict[Path, str] | None = None) -> Query:
    raw = text.strip()
    filename, separator, item = raw.partition("::")
    if separator and ("/" in filename or filename.endswith(".rs")):
        if not filename.endswith(".rs"):
            raise ValueError(f"A file-scoped item needs a Rust .rs file: {text!r}")
        scope = parse_query(filename, False, checkout, roots)
        selected = parse_item(item, like)
        return replace(selected, text=text, path=scope.path)
    if like:
        return parse_item(raw, True)
    candidate = Path(raw)
    if candidate.is_absolute():
        # Check the lexical SeedDesk path first: a composed app-repositories
        # link is already a valid query even if its target is unavailable.
        absolute = Path(os.path.abspath(candidate))
        if absolute.is_relative_to(checkout.resolve()):
            raw = absolute.relative_to(checkout.resolve()).as_posix()
        else:
            resolved = absolute.resolve()
            matches = [(root, prefix) for root, prefix in (roots or {}).items()
                       if resolved.is_relative_to(root.resolve())]
            if not matches:
                raise ValueError(f"{text} is outside SeedDesk and the known asset repository worktrees")
            root, prefix = max(matches, key=lambda entry: len(entry[0].parts))
            rest = resolved.relative_to(root.resolve()).as_posix()
            raw = prefix + ("/" + rest if rest != "." else "")
    if "/" in raw or raw.endswith(".rs") or raw in (".", "", app_location.REPOSITORIES_DIRECTORY) or (checkout / raw).exists():
        path = os.path.normpath(raw).replace(os.sep, "/")
        if path == ".." or path.startswith("../"):
            raise ValueError(f"{text} leaves the repository")
        return Query(text=text, path="" if path == "." else path.strip("/"))
    return parse_item(text)


def parse_item(text: str, like: bool = False) -> Query:
    """Read an item suffix independently of local files with the same name."""
    raw = text.strip()
    if like:
        word = raw.strip(":!")
        if not SEGMENT.match(word):
            raise ValueError(f"--like takes one word, not {text!r}")
        return Query(text=raw, segments=(word,), like=True)
    macro = raw.endswith("!")
    segments = tuple(segment for segment in raw.rstrip("!").split("::"))
    if not segments or not all(SEGMENT.match(segment) for segment in segments):
        raise ValueError(f"Not a path or a Rust item path: {text!r}")
    return Query(text=text, segments=segments, macro=macro)


def path_matches(path: str, query: Query) -> bool:
    assert query.path is not None
    if query.segments:
        return path == query.path
    return not query.path or path == query.path or path.startswith(query.path + "/")




class InspectionError(ValueError):
    """A survey cannot establish absence from a failed read."""


class Git:
    """Git over the shared object store, without optional locks."""

    def __init__(self, checkout: Path) -> None:
        self.checkout = checkout
        self.environment = dict(os.environ, GIT_OPTIONAL_LOCKS="0", LC_ALL="C")
        self.environment.pop("GIT_DIR", None)
        self.environment.pop("GIT_WORK_TREE", None)
        self._batch: subprocess.Popen | None = None

    def __enter__(self) -> Git:
        return self

    def __exit__(self, *_exception) -> None:
        if self._batch is not None:
            assert self._batch.stdin is not None
            self._batch.stdin.close()
            self._batch.wait()
            assert self._batch.stdout is not None
            self._batch.stdout.close()
            self._batch = None

    def run(self, *arguments: str) -> str | None:
        """Git's output, or None when it failed."""
        try:
            completed = subprocess.run(
                ["git", "-C", os.fspath(self.checkout), *arguments],
                capture_output=True,
                env=self.environment,
                check=False,
            )
        except OSError:
            return None
        if completed.returncode != 0:
            return None
        return completed.stdout.decode(errors="replace")

    def commit(self, revision: str) -> str | None:
        output = self.run("rev-parse", "--verify", "--quiet", f"{revision}^{{commit}}")
        return output.strip() if output else None

    def merge_base(self, a: str, b: str) -> str | None:
        output = self.run("merge-base", a, b)
        return output.strip() if output else None

    def blob(self, revision: str | None, path: str) -> str | None:
        if revision is None:
            return None
        if self._batch is None:
            self._batch = subprocess.Popen(
                ["git", "-C", os.fspath(self.checkout), "cat-file", "--batch"],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                env=self.environment,
            )
        assert self._batch.stdin is not None and self._batch.stdout is not None
        self._batch.stdin.write(f"{revision}:{path}\n".encode())
        self._batch.stdin.flush()
        # `<object> <type> <size>` before the content, or `<name> missing`.
        header = self._batch.stdout.readline().decode(errors="replace").split()
        if len(header) != 3 or not header[2].isdigit():
            return None
        content = self._batch.stdout.read(int(header[2]) + 1)[:-1]
        return content.decode(errors="replace") if header[1] == "blob" else None

    def changed(self, base: str, head: str, pathspec: list[str]) -> dict[str, str]:
        output = self.run("diff", "--name-status", "-z", "--no-renames", base, head, "--", *pathspec)
        if output is None:
            raise InspectionError(f"cannot compare {base[:10]}..{head[:10]} in {self.checkout}")
        fields = output.split("\0")
        return {fields[k + 1]: fields[k][:1] for k in range(0, len(fields) - 1, 2)}

    def files_naming(self, revision: str, word: str, like: bool) -> list[str]:
        flags = ["-i"] if like else ["-w"]
        output = self.run("grep", "-l", "-I", *flags, "-F", "-e", word, revision, "--", "*.rs") or ""
        prefix = f"{revision}:"
        found = [line[len(prefix) :] if line.startswith(prefix) else line for line in output.splitlines()]
        listed = self.run("ls-tree", "-r", "--name-only", revision, "--", "*.rs") or ""
        found += [path for path in listed.splitlines() if word.lower() in path.lower()]
        return sorted(set(found))




@dataclass
class Chat:
    identity: str
    branch: str
    directory: Path | None
    checkout: Path | None
    base_branch: str
    label: str
    active_unix: float
    base_oid: str = ""
    workspace: bool = False
    worktrees: dict[str, dict] = field(default_factory=dict)
    worktree_error: str = ""

    def link(self) -> str:
        return f"[{self.label}](chat:{self.identity})"


def label_of(text: str) -> str:
    line = next((line.strip() for line in text.splitlines() if line.strip()), "")
    line = re.sub(r"[\[\]()`*]", "", line)
    return (line[:57] + "…") if len(line) > 60 else (line or "untitled chat")


def read_chat(transcript: Path) -> Chat | None:
    header: dict = {}
    opening = ""
    try:
        with transcript.open(errors="replace") as lines:
            for number, line in enumerate(lines):
                try:
                    record = json.loads(line)
                except json.JSONDecodeError:
                    continue
                if not isinstance(record, dict):
                    continue
                if record.get("kind") == "created":
                    header = record
                elif record.get("kind") == "user" and isinstance(record.get("text"), str):
                    opening = record["text"]
                    break
                if number > 200:
                    break
        active = transcript.stat().st_mtime
    except OSError:
        return None
    identity = transcript.name[: -len(".jsonl")]
    branch = header.get("branch")
    if not isinstance(branch, str) or not branch:
        return None
    directory = Path(header["worktree"]) if isinstance(header.get("worktree"), str) else None
    checkout = None
    if directory is not None:
        candidate = directory / "SeedDesk" if header.get("worktrees_on_demand") else directory
        if (candidate / ".git").exists():
            checkout = candidate
    worktrees: dict[str, dict] = {}
    worktree_error = ""
    if header.get("worktrees_on_demand"):
        try:
            entries, _ = chat_worktrees.read(transcript.with_suffix(".worktrees"))
            worktrees = {entry["repository"]: entry for entry in entries}
        except FileNotFoundError:
            pass  # Ordinary for a workspace with no opened worktrees.
        except (OSError, ValueError) as error:
            worktree_error = str(error)
    seeddesk = worktrees.get("SeedDesk", {})
    return Chat(
        identity=identity,
        branch=branch,
        directory=directory,
        checkout=checkout,
        base_branch=str(seeddesk.get("base_branch") or header.get("base_branch") or ""),
        label=label_of(opening),
        active_unix=active,
        base_oid=str(seeddesk.get("base_oid") or header.get("base_oid") or ""),
        workspace=bool(header.get("worktrees_on_demand")),
        worktrees=worktrees,
        worktree_error=worktree_error,
    )


def working_chats(logs: Path, problems: list[str] | None = None) -> list[Chat]:
    chats = []
    for transcript in logs.glob("*.jsonl"):
        identity = transcript.name[: -len(".jsonl")]
        if not IDENTITY.match(identity) or transcript.with_suffix(".archived").exists():
            continue
        chat = read_chat(transcript)
        if chat is not None:
            chats.append(chat)
        elif problems is not None:
            problems.append(f"chat:{identity}: its transcript header cannot be read; its changes were not inspected")
    return sorted(chats, key=lambda chat: (-chat.active_unix, chat.identity))


def gate_records(logs: Path, identity: str, repository: str | None = None) -> tuple[set[str], set[str]]:
    """Commits whose acceptance gate passed, and commits a gate has started on without a result."""
    accepted: set[str] = set()
    running: set[str] = set()
    for log in logs.glob(f"{identity}.gate-*.log"):
        try:
            with log.open("rb") as handle:
                first = handle.readline().decode(errors="replace")
                handle.seek(0, os.SEEK_END)
                size = handle.tell()
                handle.seek(max(0, size - 4096))
                tail = handle.read().decode(errors="replace").splitlines()
        except OSError:
            continue
        if not first.startswith(GATE_LOG_HEADER):
            continue
        try:
            header = json.loads(first[len(GATE_LOG_HEADER) :])
        except json.JSONDecodeError:
            continue
        if not isinstance(header, dict) or header.get("operation") != "acceptance":
            continue
        commit = header.get("commit")
        if repository is not None:
            commit = next((pair[1] for pair in (header.get("expected_repositories") or [])
                           if isinstance(pair, list) and len(pair) == 2 and pair[0] == repository), None)
        if not isinstance(commit, str):
            continue
        footer = next((line for line in reversed(tail) if line.startswith(GATE_LOG_FOOTER)), None)
        if footer is None:
            running.add(commit)
            continue
        try:
            result = json.loads(footer[len(GATE_LOG_FOOTER) :]).get("result")
        except (json.JSONDecodeError, AttributeError):
            continue
        if result == "passed":
            accepted.add(commit)
    return accepted, running


@dataclass
class MergeManager:
    canonical: str | None = None
    integration: str | None = None
    proposals: dict[str, list[dict]] = field(default_factory=dict)
    repositories: dict[str, dict] = field(default_factory=dict)


def read_merge_manager(common: Path) -> MergeManager:
    try:
        state = json.loads((common / "seeddesk" / "merge-manager" / "state.json").read_text())
    except (OSError, json.JSONDecodeError):
        return MergeManager()
    if not isinstance(state, dict):
        return MergeManager()
    manager = MergeManager()
    canonical = state.get("canonical")
    if isinstance(canonical, dict) and isinstance(canonical.get("branch"), str):
        manager.canonical = canonical["branch"]
    integration = state.get("integration")
    if isinstance(integration, dict) and isinstance(integration.get("oid"), str):
        manager.integration = integration["oid"]
    if isinstance(integration, dict):
        manager.repositories = {entry["name"]: entry for entry in integration.get("repositories", [])
                                if isinstance(entry, dict) and isinstance(entry.get("name"), str)}
    for proposal in state.get("proposals") or []:
        if isinstance(proposal, dict) and isinstance(proposal.get("chat_id"), str):
            manager.proposals.setdefault(proposal["chat_id"], []).append(proposal)
    for proposals in manager.proposals.values():
        proposals.sort(key=lambda proposal: proposal.get("submitted_unix_ms") or 0)
    return manager


def commit_state(head: str, proposals: list[dict], accepted: set[str], running: set[str],
                 repository: str | None = None) -> str:
    for proposal in reversed(proposals):
        committed = proposal.get("commit_oid")
        if repository is not None:
            committed = next((part.get("commit_oid") for part in proposal.get("repositories", [])
                              if isinstance(part, dict) and part.get("name") == repository), None)
        if committed == head:
            status = proposal.get("status")
            name = status.get("status") if isinstance(status, dict) else None
            return PROPOSAL_STATES.get(str(name), f"at the merge manager ({name})")
    if head in accepted:
        return "accepted by its gate"
    if head in running:
        return "its gate has started, no result yet"
    return "not accepted by a gate yet"




def crate_and_module(path: str, crate_names: dict[str, str]) -> tuple[str, tuple[str, ...]]:
    parts = path.split("/")
    if "src" in parts:
        index = parts.index("src")
        crate_directory, inner = "/".join(parts[:index]), parts[index + 1 :]
    else:
        crate_directory, inner = "/".join(parts[:-1]), parts[-1:]
    crate = crate_names.get(crate_directory)
    if crate is None:
        crate = (Path(crate_directory).name or "crate").replace("-", "_")
    module = list(inner)
    if module:
        module[-1] = module[-1][: -len(".rs")] if module[-1].endswith(".rs") else module[-1]
        if module[-1] in ("mod", "lib", "main"):
            module.pop()
    return crate, tuple(module)


def crate_names_in(checkout: Path) -> dict[str, str]:
    names: dict[str, str] = {}
    for manifest in [checkout / "Cargo.toml", *checkout.glob("crates/**/Cargo.toml"), *checkout.glob("apps/*/Cargo.toml"), *checkout.glob("*/Cargo.toml")]:
        try:
            text = manifest.read_text(errors="replace")
        except OSError:
            continue
        package = re.search(r'^\[package\][^\[]*?^name\s*=\s*"([^"]+)"', text, re.M | re.S)
        if package:
            directory = manifest.parent.relative_to(checkout).as_posix()
            names["" if directory == "." else directory] = package.group(1).replace("-", "_")
    return names


@dataclass(frozen=True)
class ItemChange:
    path: tuple[str, ...]
    item_start: int
    kind: str
    before: Item | None
    after: Item | None


class Comparer:
    def __init__(self, crate_names: dict[str, str]) -> None:
        self.crate_names = crate_names
        self.cache: dict[tuple[str, str], dict[tuple[str, ...], Item]] = {}

    def items(self, path: str, text: str | None) -> tuple[dict[tuple[str, ...], Item], int]:
        crate, module = crate_and_module(path, self.crate_names)
        start = 1 + len(module)
        if text is None:
            return {}, start
        key = (path, hashlib.sha256(text.encode()).hexdigest())
        if key not in self.cache:
            self.cache[key] = {(crate, *name): item for name, item in RustItems(text, module).items.items()}
        return self.cache[key], start

    def changes(self, path: str, before: str | None, after: str | None) -> list[ItemChange]:
        old, start = self.items(path, before)
        new, _ = self.items(path, after)
        found = []
        for key in sorted(set(old) | set(new)):
            a, b = old.get(key), new.get(key)
            if (a.digest if a else None) != (b.digest if b else None):
                found.append(ItemChange(key, start, (b or a).kind, a, b))  # type: ignore[union-attr]
        return found


@dataclass
class FileChange:
    path: str
    committed: str | None  # A, M or D since the base
    uncommitted: str | None  # A, M, D or ? in the worktree
    committed_items: list[ItemChange] = field(default_factory=list)
    uncommitted_items: list[ItemChange] = field(default_factory=list)
    canonical_items: dict[tuple[str, ...], str] = field(default_factory=dict)


def mentions(path: str, text: str | None, query: Query) -> bool:
    if query.needle.lower() in path.lower():
        return True
    if text is None:
        return False
    return query.needle.lower() in text.lower() if query.like else query.needle in text


def relevant(change: ItemChange, query: Query) -> bool:
    if not query.segments:
        return change.kind not in ("field", "variant")
    return query.matches(change.path, change.item_start, change.after or change.before)  # type: ignore[arg-type]


@dataclass
class Survey:
    git: Git
    comparer: Comparer
    canonical_tip: str
    definitions_incomplete: bool = False

    def compare(
        self,
        base: str,
        head: str,
        queries: list[Query],
        worktree: chat_worktrees.CheckoutReader | None = None,
    ) -> list[FileChange]:
        paths = {query.path for query in queries if query.path is not None}
        if "" in paths:
            pathspec: list[str] = []
        else:
            # One ancestor pathspec covers its descendants. Keep the original
            # queries for attribution, without repeating Git's selection work.
            pathspec = [path for path in sorted(paths)
                        if not any(path.startswith(parent + "/") for parent in paths if parent != path)]
            scoped = {query.path for query in queries if query.segments and query.path is not None}
            pathspec = [f":(literal){path}" if path in scoped else path for path in pathspec]
            if any(query.path is None for query in queries):
                pathspec.append("*.rs")
        committed = self.git.changed(base, head, pathspec) if base != head else {}
        uncommitted: dict[str, str] = {}
        if worktree is not None:
            try:
                raw_uncommitted = worktree.uncommitted("all", "--no-renames", paths=pathspec)
            except OSError as error:
                raise InspectionError(f"cannot inspect uncommitted drafts in {worktree.checkout}") from error
            for state, path in raw_uncommitted:
                if state == "??":
                    uncommitted[path] = "?"
                elif "D" in state:
                    uncommitted[path] = "D"
                elif "A" in state:
                    uncommitted[path] = "A"
                else:
                    uncommitted[path] = "M"
        changes = []
        for path in sorted(set(committed) | set(uncommitted)):
            wanted = [
                query
                for query in queries
                if (path_matches(path, query) if query.path is not None else path.endswith(".rs"))
            ]
            if not wanted:
                continue
            change = FileChange(path, committed.get(path), uncommitted.get(path))
            if path.endswith(".rs"):
                before = self.git.blob(base, path)
                after = self.git.blob(head, path)
                working = after
                if path in uncommitted and worktree is not None:
                    draft_path = worktree.checkout / path
                    try:
                        working = draft_path.read_text(errors="replace")
                    except FileNotFoundError:
                        if uncommitted[path] != "D":
                            raise InspectionError(f"draft disappeared while reading {draft_path}") from None
                        working = None
                    except OSError as error:
                        raise InspectionError(f"cannot read draft {draft_path}: {error}") from None
                item_queries = [query for query in wanted if query.segments]
                if item_queries and wanted == item_queries and not any(
                    mentions(path, text, query) for text in (before, after, working) for query in item_queries
                ):
                    continue
                change.committed_items = [
                    item for item in self.comparer.changes(path, before, after) if any(relevant(item, q) for q in wanted)
                ]
                change.uncommitted_items = [
                    item for item in self.comparer.changes(path, after, working) if any(relevant(item, q) for q in wanted)
                ]
                if not (change.committed_items or change.uncommitted_items) and wanted == item_queries:
                    continue
                canonical, _ = self.comparer.items(path, self.git.blob(self.canonical_tip, path))
                change.canonical_items = {key: item.digest for key, item in canonical.items()}
            changes.append(change)
        return changes

    def canonical_definitions(self, query: Query) -> list[tuple[str, tuple[str, ...], Item]]:
        found = []
        if query.path is not None:
            files = [query.path]
            self.definitions_incomplete = False
        else:
            files = [
                path
                for path in self.git.files_naming(self.canonical_tip, query.needle, query.like)
                if not path.startswith("apps/")
            ]
            self.definitions_incomplete = len(files) > CANONICAL_FILES
            files = files[:CANONICAL_FILES]
        for path in files:
            items, start = self.comparer.items(path, self.git.blob(self.canonical_tip, path))
            for key, item in items.items():
                if query.matches(key, start, item):
                    found.append((path, key, item))
        return found

    def integration_changes(self, head: str, queries: list[Query]) -> list[FileChange]:
        if not self.git.commit(head):
            raise InspectionError("the merge manager's integration commit cannot be read")
        base = self.git.merge_base(self.canonical_tip, head)
        if base is None:
            raise InspectionError("the merge manager's integration has no common base")
        return self.compare(base, head, queries)




def read_intents(directory: Path | None) -> list[dict]:
    if directory is None:
        return []
    try:
        document = json.loads((directory / INTENTS).read_text())
    except (OSError, json.JSONDecodeError):
        return []
    intents = document.get("intents") if isinstance(document, dict) else None
    return [
        intent
        for intent in intents or []
        if isinstance(intent, dict) and isinstance(intent.get("query"), str) and isinstance(intent.get("text"), str)
    ]


def write_intents(directory: Path, intents: list[dict]) -> None:
    target = directory / INTENTS
    target.parent.mkdir(parents=True, exist_ok=True)
    atomic_file.write_text(target, json.dumps({"schema": 1, "intents": intents}, indent=2) + "\n")




def when(at_unix_ms: int) -> str:
    return datetime.datetime.fromtimestamp(at_unix_ms / 1000).strftime("%F %T")


def short(text: str, full: bool) -> str:
    return text if full or len(text) <= DISPLAY_LIMIT else text[: DISPLAY_LIMIT - 1] + "…"


def describe(change: ItemChange, full: bool, indent: str) -> list[str]:
    name = "::".join(change.path)
    a, b = change.before, change.after
    if a is None and b is not None:
        return [f"{indent}+ {name}  {change.kind} added  #{b.digest}", f"{indent}    {short(b.display, full)}"]
    if b is None and a is not None:
        return [f"{indent}- {name}  {change.kind} removed", f"{indent}    was: {short(a.display, full)}"]
    assert a is not None and b is not None
    lines = [f"{indent}~ {name}  {change.kind} changed  #{a.digest} -> #{b.digest}"]
    if a.display == b.display:
        lines.append(f"{indent}    {short(b.display, full)}  (changed beyond what this line shows)")
    else:
        lines.append(f"{indent}    was: {short(a.display, full)}")
        lines.append(f"{indent}    now: {short(b.display, full)}")
    return lines


FILE_STATES = {"A": "added", "M": "changed", "D": "deleted", "?": "added, untracked"}


def file_lines(changes: list[FileChange], full: bool, indent: str) -> list[str]:
    lines: list[str] = []
    for change in changes:
        states = []
        if change.committed:
            states.append(f"{FILE_STATES[change.committed]}, committed")
        if change.uncommitted:
            states.append(f"{FILE_STATES[change.uncommitted]}, uncommitted")
        lines.append(f"{indent}{change.path}  ({'; then '.join(states)})")
        shown = 0
        groups = (("committed", change.committed_items), ("uncommitted", change.uncommitted_items))
        for label, items in groups:
            if not items:
                continue
            if change.committed_items and change.uncommitted_items:
                lines.append(f"{indent}  {label}:")
            for item in items:
                if not full and shown >= ITEMS_PER_FILE:
                    break
                lines.extend(describe(item, full, indent + "  "))
                after = item.after
                if label == "committed" and after is not None and change.canonical_items.get(item.path) == after.digest:
                    lines.append(f"{indent}      (canonical has this same version now)")
                shown += 1
        hidden = len(change.committed_items) + len(change.uncommitted_items) - shown
        if hidden > 0:
            lines.append(f"{indent}  … and {hidden} more items; --full lists them all")
    return lines


@dataclass
class Context:
    logs: Path
    checkout: Path
    own: str | None
    canonical: str
    full: bool
    own_checkout: bool = True  # False when Git is read through another checkout
    repositories: tuple[app_location.HostRepository, ...] = ()
    repository_error: str = ""
    roots: dict[Path, str] = field(default_factory=dict)
    output_format: str = "detailed"


def compact_version(status: str | None, items: list[ItemChange], canonical: dict[tuple[str, ...], str],
                    rust: bool) -> dict | None:
    if status is None:
        return None
    names = sorted({"::".join(item.path) for item in items})
    return {
        "status": status,
        "item_count": len(names) if rust else None,
        "item_names": [name[:COMPACT_NAME_LENGTH] for name in names[:COMPACT_ITEMS]],
        "omitted_item_count": max(0, len(names) - COMPACT_ITEMS),
        "truncated_name_count": sum(len(name) > COMPACT_NAME_LENGTH for name in names[:COMPACT_ITEMS]),
        "same_as_canonical_count": sum(item.after is not None and canonical.get(item.path) == item.after.digest
                                       for item in items),
    }


@dataclass
class CompactSurvey:
    """
    Collects file/source records once for both renderers, retaining every selecting query.
    Only item-name samples are bounded; positive files/chats and coverage gaps are never dropped to
    meet a display budget.
    """
    context: Context
    records: dict[tuple[str, str, str, str], dict] = field(default_factory=dict)
    files: dict[tuple[str, str, str, str], FileChange] = field(default_factory=dict)

    def changes(self, changes: list[FileChange], queries: list[Query], *, source: str, head: str,
                repository: str = "SeedDesk", branch: str = "", worktree: Path | None = None,
                state: str = "", chat: Chat | None = None) -> None:
        for change in changes:
            matches = [query for query in queries if wants(change, query)]
            if not matches:
                continue
            key = (source, repository, change.path, chat.identity if chat else "")
            texts = {q.text for q in matches}
            if key in self.records:
                texts.update(self.records[key]["queries"])
                previous = self.files[key]
                def combined(old: list[ItemChange], new: list[ItemChange]) -> list[ItemChange]:
                    by_path = {item.path: item for item in old + new}
                    return [by_path[path] for path in sorted(by_path)]
                change = FileChange(change.path, change.committed or previous.committed,
                                    change.uncommitted or previous.uncommitted,
                                    combined(previous.committed_items, change.committed_items),
                                    combined(previous.uncommitted_items, change.uncommitted_items),
                                    previous.canonical_items | change.canonical_items)
            self.files[key] = change
            self.records[key] = {
                "source": source, "repository": repository, "path": change.path,
                "queries": sorted(texts),
                "chat": chat.identity if chat else None,
                "label": chat.label if chat else source,
                "this_chat": bool(chat and chat.identity == self.context.own),
                "worktree": os.fspath(worktree) if worktree else None,
                "branch": branch, "revision": head, "version_state": state,
                "committed": compact_version(change.committed, change.committed_items, change.canonical_items,
                                             change.path.endswith(".rs")),
                "uncommitted": compact_version(change.uncommitted, change.uncommitted_items, {},
                                               change.path.endswith(".rs")),
            }

    def definitions(self, definitions: list[tuple[str, tuple[str, ...], Item]], query: Query, *, head: str,
                    branch: str, repository: str = "SeedDesk") -> None:
        files: dict[str, list[ItemChange]] = {}
        for path, key, item in definitions:
            files.setdefault(path, []).append(ItemChange(key, 0, item.kind, None, item))
        for path, items in files.items():
            # Definitions have already been matched; a path query retains even
            # field/variant definitions in this compact file record.
            qualified = path if repository == "SeedDesk" else app_location.repository_path(repository, path)
            self.changes([FileChange(qualified, "definition", None, items)], [Query(query.text, path=qualified)],
                         source="definition", head=head, branch=branch, repository=repository,
                         state="canonical definition")

    def render(self, queries: list[Query], coverage: dict[Query, list[str]], announcements: dict[Query, list[str]],
               stamp: str, out) -> int:
        records = [self.records[key] for key in sorted(self.records)]
        gaps: dict[str, set[str]] = {}
        intents: dict[str, set[str]] = {}
        for query in queries:
            for reason in coverage[query]:
                gaps.setdefault(reason, set()).add(query.text)
            for intent in announcements[query]:
                intents.setdefault(intent.strip(), set()).add(query.text)
        query_rows = []
        for query in queries:
            others = {row["chat"] for row in records if query.text in row["queries"]
                      and row["source"] == "chat" and not row["this_chat"]}
            query_rows.append({"query": query.text, "path": query.path, "other_chat_count": len(others),
                               "coverage": "incomplete" if coverage[query] else "no_gap_reported"})
        data = {
            "schema": 1, "surveyed_at": stamp,
            "scope": ["SeedDesk", *sorted(repository.name for repository in self.context.repositories)],
            "queries": query_rows, "records": records,
            "coverage_incomplete": [{"reason": reason, "queries": sorted(matches)}
                                    for reason, matches in sorted(gaps.items())],
            "announcements": [{"text": intent, "queries": sorted(matches)}
                              for intent, matches in sorted(intents.items())],
            "detail_hint": "Follow up without --compact or --json; use FILE.rs::ITEM when the file is known. --full lists every item.",
        }
        if self.context.output_format == "json":
            print(json.dumps(data, sort_keys=True), file=out)
        else:
            print(f"Surveyed at {stamp}. Compact survey; scope: {', '.join(data['scope'])}.", file=out)
            numbers = {query.text: index + 1 for index, query in enumerate(queries)}
            def matched(names: list[str]) -> str:
                return ",".join(str(numbers[name]) for name in names)
            for index, query in enumerate(query_rows, 1):
                suffix = "; coverage incomplete" if query["coverage"] == "incomplete" else "; no coverage gap reported"
                print(f"[{index}] {query['query']}: {query['other_chat_count']} other chats observed{suffix}", file=out)
            for row in records:
                owner = f"[{row['label']}](chat:{row['chat']})" if row["chat"] else row["source"]
                own = " (this chat)" if row["this_chat"] else ""
                print(f"{row['path']} | {owner}{own} | queries {matched(row['queries'])}", file=out)
                print(f"  {row['worktree'] or 'worktree not visible'}; branch {row['branch']}; "
                      f"revision {row['revision']}; {row['version_state']}", file=out)
                for label in ("committed", "uncommitted"):
                    version = row[label]
                    if version is None:
                        continue
                    count = version["item_count"]
                    names = ", ".join(version["item_names"])
                    detail = "non-Rust file; item names unavailable" if count is None else f"{count} items: {names}"
                    if version["omitted_item_count"] or version["truncated_name_count"]:
                        detail += (f"; {version['omitted_item_count']} names omitted, "
                                   f"{version['truncated_name_count']} names shortened; use targeted --full")
                    if version["same_as_canonical_count"]:
                        detail += f"; {version['same_as_canonical_count']} same as canonical"
                    print(f"  {label} {version['status']}: {detail}", file=out)
            for gap in data["coverage_incomplete"]:
                print(f"Coverage incomplete (queries {matched(gap['queries'])}): {gap['reason']}", file=out)
            for intent in data["announcements"]:
                print(f"Announced (queries {matched(intent['queries'])}): {intent['text']}", file=out)
            print(data["detail_hint"], file=out)
        return 2 if gaps else 0


def registered_worktrees(git: Git) -> list[dict[str, str]]:
    output = git.run("worktree", "list", "--porcelain", "-z")
    if output is None:
        raise InspectionError(f"cannot list registered worktrees through {git.checkout}")
    result: list[dict[str, str]] = []
    entry: dict[str, str] = {}
    for line in output.split("\0"):
        if not line:
            if entry:
                result.append(entry)
                entry = {}
        else:
            key, _, value = line.partition(" ")
            entry[key] = value
    if entry:
        result.append(entry)
    return result


@dataclass
class CheckoutInspection:
    head: str | None
    base: str | None = None
    drafts: chat_worktrees.CheckoutReader | None = None
    reasons: list[str] = field(default_factory=list)


def inspect_checkout(git: Git, chat: Chat, checkout: Path | None, base_branch: str, base_oid: str,
                     expected_common: str, *, required: bool = True) -> CheckoutInspection | None:
    """
    Reconciles a chat's branch, checkout, and base once per repository: an unopened deferred
    workspace requires neither checkout nor branch, while any other lost boundary records a reason.
    A saved base is a fallback only for a proven removed ref.
    """
    head = git.commit(f"refs/heads/{chat.branch}")
    if not required and head is None:
        return None
    inspection = CheckoutInspection(head)
    checkout_head = None
    if not required:
        pass  # A prepared branch does not establish an opened draft checkout.
    elif checkout is None:
        inspection.reasons.append("has no recorded workspace location; only its committed branch was inspected")
    else:
        try:
            reader = chat_worktrees.open_checkout(Path(expected_common.strip()), checkout)
        except (OSError, ValueError):
            inspection.reasons.append(f"its opened worktree {checkout} is missing, unreadable or belongs to another repository; only its committed branch was inspected")
        else:
            try:
                checkout_head = reader.head()
            except OSError:
                checkout_head = None
            try:
                branch = reader.branch()
            except OSError:
                branch = None
            if checkout_head is None:
                inspection.reasons.append("its opened worktree HEAD cannot be read; only its committed branch was inspected")
            elif branch is None or branch != chat.branch or (head is not None and checkout_head != head):
                inspection.reasons.append("its recorded branch and worktree head disagree; only its committed branch was inspected")
                checkout_head = None
            else:
                inspection.drafts = reader
    if head is None:
        inspection.reasons.append("its recorded branch has no readable commit")
        inspection.head = head = checkout_head
    if head is None:
        return inspection
    base_tip = git.commit(f"refs/heads/{base_branch}") if base_branch else None
    if base_tip:
        inspection.base = git.merge_base(head, base_tip)
    elif base_branch:
        # A failed commit read is not evidence that the ref disappeared.
        listed = git.run("for-each-ref", "--format=%(refname)", "--", f"refs/heads/{base_branch}")
        if listed is not None and f"refs/heads/{base_branch}" not in listed.splitlines():
            inspection.base = git.commit(base_oid) if base_oid else None
    if inspection.base is None:
        inspection.reasons.append("its recorded base cannot be read or has no readable common ancestor")
    return inspection


def inspected_changes(survey: Survey, inspection: CheckoutInspection, queries: list[Query]) -> list[FileChange]:
    """Keep committed rows when a draft read fails, with its coverage reason."""
    if inspection.head is None or inspection.base is None:
        return []
    try:
        return survey.compare(inspection.base, inspection.head, queries, inspection.drafts)
    except InspectionError as error:
        inspection.reasons.append(str(error))
        if inspection.drafts is not None:
            try:
                return survey.compare(inspection.base, inspection.head, queries)
            except InspectionError as committed_error:
                inspection.reasons.append(str(committed_error))
        return []


def seeddesk_query(query: Query) -> bool:
    return query.path is None or (query.path != app_location.REPOSITORIES_DIRECTORY
                                 and not query.path.startswith(app_location.REPOSITORIES_DIRECTORY + "/"))


def repository_roots(repositories: tuple[app_location.HostRepository, ...], chats: list[Chat]) -> dict[Path, str]:
    """Absolute paths resolve only through the host list and chat/Git records."""
    roots: dict[Path, str] = {}
    for repository in repositories:
        roots[repository.checkout] = repository.path
        for chat in chats:
            record = chat.worktrees.get(repository.name)
            if record and record["opened"] and chat.directory:
                roots[chat.directory / repository.name] = repository.path
        try:
            for entry in registered_worktrees(Git(repository.checkout)):
                if "worktree" in entry:
                    roots[Path(entry["worktree"])] = repository.path
        except InspectionError:
            pass  # The report names this failure as incomplete coverage.
    return roots


def local_query(query: Query, repository: str) -> Query | None:
    if query.path is None:
        return query
    prefix = app_location.repository_path(repository)
    if not query.path or query.path == app_location.REPOSITORIES_DIRECTORY or query.path == prefix:
        return replace(query, path="")
    if query.path.startswith(prefix + "/"):
        return replace(query, path=query.path[len(prefix) + 1:])
    return None


def qualify(changes: list[FileChange], repository: app_location.HostRepository) -> list[FileChange]:
    for change in changes:
        change.path = app_location.repository_path(repository.name, change.path)
    return changes


def repository_report(context: Context, chats: list[Chat], manager: MergeManager, queries: list[Query],
                      sections, rows, found, coverage, compact: CompactSurvey | None = None) -> None:
    names = {repository.name for repository in context.repositories}
    requested = {part[0] for query in queries if query.path is not None
                 and (part := app_location.repository_of(query.path)) is not None}
    requested |= {name for chat in chats for name, record in chat.worktrees.items()
                  if name != "SeedDesk" and record["opened"]}
    for name in sorted(requested - names):
        for query in queries:
            if local_query(query, name) is not None:
                coverage[query].append(f"repository {name} is not in the trusted host list; its branches and drafts were not inspected")
    if context.repository_error:
        for query in queries:
            if query.path is None or not query.path or query.path.startswith(app_location.REPOSITORIES_DIRECTORY):
                coverage[query].append(context.repository_error)

    for repository in context.repositories:
        selected = {query: local for query in queries if (local := local_query(query, repository.name)) is not None}
        if not selected:
            continue
        def incomplete(reason: str) -> None:
            for query in selected:
                coverage[query].append(f"repository {repository.name}: {reason}")

        with Git(repository.checkout) as git:
            try:
                worktrees = registered_worktrees(git)
                # Git lists its primary checkout first. The host entry may be
                # this chat's worktree, so HEAD there is not canonical.
                primary = worktrees[0] if worktrees else {}
                if "bare" in primary or "worktree" not in primary:
                    raise InspectionError("its canonical checkout is unavailable")
                canonical_branch = primary.get("branch", "").removeprefix("refs/heads/")
                expected_common = git.run("rev-parse", "--path-format=absolute", "--git-common-dir")
                if not expected_common:
                    raise InspectionError("its common Git directory cannot be read")
                common_dir = Path(expected_common.strip())
                tip_output = git.run(
                    f"--git-dir={os.fspath(common_dir)}",
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    "HEAD^{commit}",
                )
                tip = tip_output.strip() if tip_output else None
                if tip is None:
                    raise InspectionError("its canonical checkout has no readable commit")
                survey = Survey(git, Comparer(crate_names_in(repository.checkout)), tip)
                local_queries = list(selected.values())
                for query, local in selected.items():
                    if compact is None:
                        sections[query].append(f"Asset repository {repository.name}: canonical {canonical_branch or 'detached HEAD'} at {tip[:10]}.")
                    if local.segments:
                        definitions = survey.canonical_definitions(local)
                        if survey.definitions_incomplete:
                            coverage[query].append(f"repository {repository.name}: canonical definition lookup limited to {CANONICAL_FILES} files")
                        if compact is not None:
                            compact.definitions(definitions, query, head=tip, branch=canonical_branch,
                                                repository=repository.name)
                            continue
                        shown = definitions if local.path is not None else definitions[:CANONICAL_DEFINITIONS]
                        for path, key, item in shown:
                            sections[query].append(f"  {app_location.repository_path(repository.name, path)}")
                            sections[query].append(f"    {'::'.join(key)}  {item.kind}  #{item.digest}")
                            sections[query].append(f"      {short(item.display, context.full)}")
                        if len(definitions) > len(shown):
                            sections[query].append(f"  … and {len(definitions) - len(shown)} more definitions")
                own = next((chat for chat in chats if chat.identity == context.own), None)
                own_record = own.worktrees.get(repository.name) if own else None
                if own_record and own_record["opened"] and own.directory:
                    try:
                        own_head = chat_worktrees.open_checkout(common_dir, own.directory / repository.name).head()
                    except (OSError, ValueError):
                        own_head = None
                    base = git.merge_base(own_head, tip) if own_head else None
                    if base and base != tip:
                        moved = qualify(survey.compare(base, tip, local_queries), repository)
                        if compact is not None:
                            compact.changes(moved, list(selected), source="canonical", head=tip,
                                            branch=canonical_branch, repository=repository.name,
                                            state="changed since this chat's base; merge canonical before building")
                        for query in selected if compact is None else []:
                            mine = selected_changes(moved, query)
                            if mine:
                                sections[query].append(f"Canonical in {repository.name} changed it since this chat's base {base[:10]}; take that existing work before building on it:")
                                for change in mine:
                                    local_path = app_location.repository_of(change.path)[1]
                                    last = git.run("log", "-1", "--format=%h %s", f"{base}..{tip}", "--", local_path)
                                    if last:
                                        sections[query].append(f"  last in {last.strip()}")
                                sections[query].extend(file_lines(mine, context.full, "  "))
                integration = manager.repositories.get(repository.name, {}).get("oid")
                if integration and integration != tip:
                    try:
                        pending = qualify(survey.integration_changes(integration, local_queries), repository)
                    except InspectionError as error:
                        incomplete(str(error))
                        pending = []
                    if compact is not None:
                        compact.changes(pending, list(selected), source="integration", head=integration,
                                        repository=repository.name, state="approved work not on canonical yet")
                    for query in selected if compact is None else []:
                        held = selected_changes(pending, query)
                        if held:
                            sections[query].append(f"The merge manager's integration in {repository.name} changes it: approved work not on canonical yet:")
                            sections[query].extend(file_lines(held, context.full, "  "))
            except InspectionError as error:
                incomplete(str(error))
                continue

            registered = {entry.get("branch", "").removeprefix("refs/heads/"): entry for entry in worktrees}
            for chat in chats:
                record = chat.worktrees.get(repository.name)
                if record is not None and not record["opened"]:
                    continue
                if record is None:
                    # A missing sidecar normally means nothing opened. A Git
                    # registration or visible checkout contradicts that; never
                    # hide it as an absence (older hosts lacked these records).
                    candidate = chat.directory / repository.name if chat.workspace and chat.directory else None
                    if chat.branch in registered or (candidate and (candidate / ".git").exists()):
                        incomplete(f"{chat.link()} has a worktree but no readable recorded base")
                    continue
                checkout = chat.directory / repository.name if chat.directory else None
                inspection = inspect_checkout(git, chat, checkout, record["base_branch"], record["base_oid"], expected_common)
                assert inspection is not None
                changes = qualify(inspected_changes(survey, inspection, local_queries), repository)
                for reason in inspection.reasons:
                    incomplete(f"{chat.link()}: {reason}")
                head = inspection.head
                if head is None:
                    continue
                accepted, running = gate_records(context.logs, chat.identity, repository.name)
                state = commit_state(head, manager.proposals.get(chat.branch, []), accepted, running, repository.name)
                if compact is not None:
                    compact.changes(changes, list(selected), source="chat", head=head, branch=chat.branch,
                                    worktree=checkout, state=state, chat=chat, repository=repository.name)
                    continue
                for query in selected:
                    mine = selected_changes(changes, query)
                    if not mine:
                        continue
                    if chat.identity != context.own:
                        found[query].add(chat.identity)
                    this = " (this chat)" if chat.identity == context.own else ""
                    rows[query].append(f"  {chat.link()}{this}")
                    where = os.fspath(checkout) if checkout else "worktree not visible"
                    rows[query].append(f"    {where}, repository {repository.name}, branch {chat.branch}")
                    if any(change.committed for change in mine):
                        rows[query].append(f"    committed up to {head[:10]}: {state}")
                    rows[query].extend(file_lines(mine, context.full, "    "))


def report(context: Context, queries: list[Query], out, now=time.time) -> int:
    compact = CompactSurvey(context) if context.output_format != "detailed" else None
    git_common = Git(context.checkout).run("rev-parse", "--path-format=absolute", "--git-common-dir")
    if git_common is None:
        print(f"{context.checkout} is not a Git checkout.", file=sys.stderr)
        return 1
    if not context.own_checkout and compact is None:
        print(f"This chat has no worktree yet; reading Git through {context.checkout}.", file=out)
    manager = read_merge_manager(Path(git_common.strip()))
    canonical = context.canonical or manager.canonical or os.environ.get("SEEDDESK_MUTATOR_BASE_BRANCH", "")
    with Git(context.checkout) as git:
        tip = git.commit(f"refs/heads/{canonical}") if canonical else None
        if tip is None:
            print(
                f"No canonical branch {canonical!r}: pass --canonical BRANCH, or run this inside a Mutator chat.",
                file=sys.stderr,
            )
            return 1
        manifest_checkout = source_checkout(context.checkout, context.own_checkout)
        survey = Survey(git, Comparer(crate_names_in(manifest_checkout)), tip)
        problems: list[str] = []
        chats = working_chats(context.logs, problems)
        own_head = git.commit("HEAD") if context.own_checkout else None
        own_base = git.merge_base(own_head, tip) if own_head else None

        sections: dict[Query, list[str]] = {query: [] for query in queries}
        found: dict[Query, set[str]] = {query: set() for query in queries}
        coverage: dict[Query, list[str]] = {query: [] for query in queries}
        for query in queries:
            coverage[query].extend(problems)
        for chat in chats:
            if chat.worktree_error:
                for query in queries:
                    coverage[query].append(f"{chat.link()}: its worktree record cannot be read: {chat.worktree_error}")

        for query in queries:
            lines = sections[query]
            if query.segments and seeddesk_query(query):
                found_on_canonical = survey.canonical_definitions(query)
                if survey.definitions_incomplete:
                    coverage[query].append(f"repository SeedDesk: canonical definition lookup limited to {CANONICAL_FILES} files")
                if compact is not None:
                    compact.definitions(found_on_canonical, query, head=tip, branch=canonical)
                    continue
                definitions = [entry for entry in found_on_canonical if query.path is not None or public(entry[2])]
                private = [entry for entry in found_on_canonical if query.path is None and not public(entry[2])]
                if definitions:
                    where = "the selected file" if query.path is not None else "shared code"
                    lines.append(f"Canonical ({canonical} at {tip[:10]}) defines it in {where}:")
                    shown_path = None
                    shown = definitions if query.path is not None else definitions[:CANONICAL_DEFINITIONS]
                    for path, key, item in shown:
                        if path != shown_path:
                            lines.append(f"  {path}")
                            shown_path = path
                        lines.append(f"    {'::'.join(key)}  {item.kind}  #{item.digest}")
                        lines.append(f"      {short(item.display, context.full)}")
                    if len(definitions) > len(shown):
                        lines.append(f"  … and {len(definitions) - len(shown)} more definitions")
                else:
                    where = "matching it in the selected file" if query.path is not None else "public matching it outside apps/"
                    lines.append(f"Canonical ({canonical} at {tip[:10]}) defines nothing {where}.")
                if private:
                    names = ", ".join("::".join(key) for _, key, _ in private[:6])
                    more = f" and {len(private) - 6} more" if len(private) > 6 else ""
                    lines.append(f"  Private definitions, not reusable as they stand: {names}{more}")

        if own_base and own_base != tip:
            try:
                moved = survey.compare(own_base, tip, queries)
            except InspectionError as error:
                for query in queries:
                    if seeddesk_query(query):
                        coverage[query].append(f"repository SeedDesk: {error}")
                moved = []
            if compact is not None:
                compact.changes(moved, queries, source="canonical", head=tip, branch=canonical,
                                state="changed since this chat's base; merge canonical before building")
            for query in queries if compact is None else []:
                mine = selected_changes(moved, query)
                if mine:
                    sections[query].append(
                        f"Canonical changed it since this checkout's base {own_base[:10]}; "
                        "merge canonical in before you build on it:"
                    )
                    for change in mine:
                        last = git.run("log", "-1", "--format=%h %s", f"{own_base}..{tip}", "--", change.path)
                        if last:
                            sections[query].append(f"  last in {last.strip()}")
                    sections[query].extend(file_lines(mine, context.full, "  "))

        integration = manager.integration
        if integration and integration != tip:
            try:
                pending = survey.integration_changes(integration, queries)
            except InspectionError as error:
                for query in queries:
                    if seeddesk_query(query):
                        coverage[query].append(f"repository SeedDesk: {error}")
                pending = []
            if compact is not None:
                compact.changes(pending, queries, source="integration", head=integration,
                                state="approved work not on canonical yet")
            for query in queries if compact is None else []:
                held = selected_changes(pending, query)
                if held:
                    sections[query].append(
                        "The merge manager's integration changes it: approved work not on canonical yet:"
                    )
                    sections[query].extend(file_lines(held, context.full, "  "))

        rows: dict[Query, list[str]] = {query: [] for query in queries}
        selected = [query for query in queries if seeddesk_query(query)]
        registered: set[str] = set()
        if selected:
            try:
                registered = {entry.get("branch", "").removeprefix("refs/heads/") for entry in registered_worktrees(git)}
            except InspectionError as error:
                for query in selected:
                    coverage[query].append(f"repository SeedDesk: {error}")
        for chat in chats if selected else []:
            record = chat.worktrees.get("SeedDesk")
            if record is not None and not record["opened"]:
                continue
            checkout = chat.directory / "SeedDesk" if chat.directory and chat.workspace else chat.directory
            required = not chat.workspace or bool(record) or chat.checkout is not None or chat.branch in registered
            inspection = inspect_checkout(git, chat, checkout, chat.base_branch, chat.base_oid, git_common, required=required)
            if inspection is None:
                continue
            changes = inspected_changes(survey, inspection, selected)
            for query in selected:
                coverage[query].extend(f"repository SeedDesk: {chat.link()}: {reason}" for reason in inspection.reasons)
            head = inspection.head
            if head is None:
                continue
            if not changes:
                continue
            accepted, running = gate_records(context.logs, chat.identity)
            state = commit_state(head, manager.proposals.get(chat.branch, []), accepted, running)
            if compact is not None:
                compact.changes(changes, selected, source="chat", head=head, branch=chat.branch,
                                worktree=checkout, state=state, chat=chat)
                continue
            for query in selected:
                mine = selected_changes(changes, query)
                if not mine:
                    continue
                if chat.identity != context.own:
                    found[query].add(chat.identity)
                this = " (this chat)" if chat.identity == context.own else ""
                where = os.fspath(chat.checkout) if chat.checkout else "worktree not visible"
                rows[query].append(f"  {chat.link()}{this}")
                rows[query].append(f"    {where}, branch {chat.branch}")
                if any(change.committed for change in mine):
                    rows[query].append(f"    committed up to {head[:10]}: {state}")
                rows[query].extend(file_lines(mine, context.full, "    "))

        repository_report(context, chats, manager, queries, sections, rows, found, coverage, compact)

        announcements: dict[Query, list[str]] = {query: [] for query in queries}
        for chat in chats:
            for intent in read_intents(chat.directory):
                try:
                    announced = parse_query(intent["query"], bool(intent.get("like")), manifest_checkout, context.roots)
                except ValueError:
                    continue
                for query in queries:
                    if query.related(announced):
                        this = " (this chat)" if chat.identity == context.own else ""
                        at = intent.get("at_unix_ms")
                        stamp = when(at) if isinstance(at, int) else "(no time)"
                        announcements[query].append(
                            f"  {stamp} {chat.link()}{this} on {intent['query']}: {intent['text']}"
                        )

    stamp = datetime.datetime.fromtimestamp(now()).astimezone().isoformat(timespec="seconds")
    if compact is not None:
        return compact.render(queries, coverage, announcements, stamp, out)
    print("Surveyed at " + stamp + ".", file=out)
    if not context.repositories and not context.repository_error:
        print("No trusted asset repository list supplied; coverage is SeedDesk only unless stated incomplete below.", file=out)
    for index, query in enumerate(queries):
        if index:
            print("", file=out)
        kind = "word" if query.like else "item"
        if query.path is not None:
            kind = "file/" + kind if query.segments else "path"
        print(f"== {query.text} ({kind}) ==", file=out)
        for line in sections[query]:
            print(line, file=out)
        if rows[query]:
            print("Working chats that change it:", file=out)
            for line in rows[query]:
                print(line, file=out)
        if announcements[query]:
            print("Announced:", file=out)
            for line in announcements[query]:
                print(line, file=out)
        if found[query]:
            print(
                f"{len(found[query])} other working chat{'s' if len(found[query]) != 1 else ''} change{'' if len(found[query]) != 1 else 's'} "
                "it. Equal #digests mean matching normalized tokens, subject to a possible short-hash collision.",
                file=out,
            )
        elif not coverage[query]:
            print("No other working chat changes it.", file=out)
        if coverage[query]:
            print("Coverage incomplete; other changes may exist:", file=out)
            for reason in dict.fromkeys(coverage[query]):
                print(f"  {reason}", file=out)
    return 2 if any(coverage.values()) else 0


def public(item: Item) -> bool:
    """Whether another module could use an item as it stands."""
    return item.kind in ("macro", "impl", "variant") or item.display.startswith("pub")


def wants(change: FileChange, query: Query) -> bool:
    if query.path is not None:
        if not path_matches(change.path, query):
            return False
        if not query.segments:
            return True
    return any(relevant(item, query) for item in change.committed_items + change.uncommitted_items)


def selected_changes(changes: list[FileChange], query: Query) -> list[FileChange]:
    """Render only this selector's items when several queries share a file."""
    return [replace(change,
                    committed_items=[item for item in change.committed_items if relevant(item, query)],
                    uncommitted_items=[item for item in change.uncommitted_items if relevant(item, query)])
            for change in changes if wants(change, query)]




def own_identity(checkout: Path | None) -> str | None:
    branch = Git(checkout).run("rev-parse", "--abbrev-ref", "HEAD") if checkout else None
    branch = branch or os.environ.get("SEEDDESK_MUTATOR_BRANCH", "")
    match = BRANCH.match(branch.strip())
    return match.group(1) if match else None


def source_checkout(checkout: Path, own_checkout: bool) -> Path:
    """Where committed source names and manifests are read when this chat has no checkout of its own."""
    if not own_checkout and os.environ.get("SEEDDESK_MUTATOR_CANONICAL_SOURCE"):
        # The canonical checkout is a Git context only. Its dirty source
        # belongs to the person; read committed files from the view.
        return Path(os.environ["SEEDDESK_MUTATOR_CANONICAL_SOURCE"])
    return checkout


def locate_checkout(start: Path, logs: Path) -> tuple[Path | None, bool]:
    """The checkout to read Git through, and whether it is this chat's own.

    A workspace chat runs from its workspace, whose worktree is `SeedDesk/`
    once opened; before that, `SEEDDESK_CANONICAL_PROJECT_ROOT` or the
    checkout whose Git folder holds the transcript directory reaches the same
    objects and references without inspecting any other chat's folder.
    """
    for candidate in (start, start / "SeedDesk"):
        top = Git(candidate).run("rev-parse", "--show-toplevel") if candidate.is_dir() else None
        if top:
            return Path(top.strip()), True
    canonical = os.environ.get("SEEDDESK_CANONICAL_PROJECT_ROOT")
    if canonical and Path(canonical).is_dir() and Git(Path(canonical)).run("rev-parse", "--show-toplevel"):
        return Path(canonical), False
    resolved_logs = logs.resolve()
    if resolved_logs.name == "mutator-chats" and resolved_logs.parent.name == "seeddesk":
        holder = resolved_logs.parent.parent.parent
        top = Git(holder).run("rev-parse", "--show-toplevel") if holder.is_dir() else None
        if top:
            return Path(top.strip()), False
    return None, False


def own_directory(logs: Path, identity: str) -> Path | None:
    chat = read_chat(logs / f"{identity}.jsonl")
    if chat is not None and chat.directory is not None:
        return chat.directory
    for variable in ("SEEDDESK_MUTATOR_WORKSPACE", "SEEDDESK_MUTATOR_WORKTREE"):
        if os.environ.get(variable):
            return Path(os.environ[variable])
    return None


def main(argv: list[str] | None = None, out=None, now=time.time) -> int:
    out = out or sys.stdout
    parser = argparse.ArgumentParser(
        description="Say which working Mutator chats add, remove or change a file or a Rust item, committed or not."
    )
    parser.add_argument("queries", nargs="*", help="a SeedDesk/asset repository path, Rust item suffix, or FILE.rs::ITEM for their intersection (absolute paths supported)")
    parser.add_argument("--like", action="store_true", help="match each word anywhere in a module or item name")
    formats = parser.add_mutually_exclusive_group()
    formats.add_argument("--full", action="store_true", help="show whole items and every changed item")
    formats.add_argument("--compact", action="store_true", help="one file/chat summary with bounded item names; retain overlapping query matches")
    formats.add_argument("--json", action="store_true", help="structured compact survey (schema 1), including coverage gaps and query matches")
    parser.add_argument("--announce", metavar="TEXT", help="announce to other chats that this chat is about to write these")
    parser.add_argument("--withdraw", action="store_true", help="withdraw this chat's announcements for these, or all")
    parser.add_argument(
        "--logs",
        type=Path,
        default=os.environ.get("SEEDDESK_MUTATOR_CHAT_LOGS"),
        help="the transcript directory (default: $SEEDDESK_MUTATOR_CHAT_LOGS)",
    )
    parser.add_argument("--checkout", type=Path, default=Path.cwd(), help="this chat's checkout (default: here)")
    parser.add_argument("--chat", help="this chat's identity (default: read from the branch name)")
    parser.add_argument(
        "--canonical",
        default="",
        help="the canonical branch (default: the merge manager's, else $SEEDDESK_MUTATOR_BASE_BRANCH)",
    )
    args = parser.parse_args(argv)
    if args.logs is None or not Path(args.logs).is_dir():
        print("No transcript directory: set SEEDDESK_MUTATOR_CHAT_LOGS or pass --logs.", file=sys.stderr)
        return 1
    checkout, own_checkout = locate_checkout(Path(args.checkout), Path(args.logs))
    if checkout is None:
        print(f"Neither {args.checkout} nor the repository checkout holding {args.logs} is a Git checkout.", file=sys.stderr)
        return 1
    identity = args.chat or own_identity(checkout if own_checkout else None)
    if identity is not None and not IDENTITY.match(identity):
        print(f"Not a chat identity: {identity}", file=sys.stderr)
        return 1
    repositories = ()
    repository_error = ""
    try:
        repositories = app_location.host_repositories()
    except app_location.HostInputError as error:
        repository_error = str(error)
    roots = repository_roots(repositories, working_chats(Path(args.logs)))
    try:
        queries = list(dict.fromkeys(
            parse_query(text, args.like, source_checkout(checkout, own_checkout), roots) for text in args.queries
        ))
    except ValueError as error:
        print(error, file=sys.stderr)
        return 1

    if args.announce is not None and args.withdraw:
        print("Announce or withdraw, not both.", file=sys.stderr)
        return 1
    if args.json and (args.announce is not None or args.withdraw):
        parser.error("--json is a read-only survey; announce or withdraw separately")
    if args.announce is not None or args.withdraw:
        status = announce(args, identity, queries, out, now)
        if status or not queries:
            return status
    if not queries:
        parser.print_usage(sys.stderr)
        print("Name at least one path or Rust item.", file=sys.stderr)
        return 1
    try:
        return report(Context(Path(args.logs), checkout, identity, args.canonical, args.full, own_checkout,
                              repositories, repository_error, roots,
                              "json" if args.json else "compact" if args.compact else "detailed"), queries, out, now)
    except InspectionError as error:
        if args.json:
            context = Context(Path(args.logs), checkout, identity, args.canonical, False, output_format="json",
                              repositories=repositories)
            reason = f"{error}. No absence has been established."
            return CompactSurvey(context).render(queries, {q: [reason] for q in queries}, {q: [] for q in queries},
                                                 datetime.datetime.fromtimestamp(now()).astimezone().isoformat(timespec="seconds"), out)
        print(f"Coverage incomplete: {error}. No absence has been established.", file=out)
        return 2


def announce(args: argparse.Namespace, identity: str | None, queries: list[Query], out, now) -> int:
    directory = own_directory(Path(args.logs), identity) if identity else None
    if directory is None:
        print("Only a Mutator chat can announce: this checkout belongs to no chat.", file=sys.stderr)
        return 1
    named = {query.text for query in queries}
    intents = read_intents(directory)
    if args.withdraw:
        kept = [intent for intent in intents if named and intent["query"] not in named]
        verb = "Withdrew"
    else:
        text = args.announce.strip()
        if not queries or not text:
            print("Name what you are about to write and say how: controls::ButtonStyle --announce TEXT", file=sys.stderr)
            return 1
        at = int(now() * 1000)
        kept = [intent for intent in intents if intent["query"] not in named]
        kept += [{"query": query.text, "like": query.like, "text": text, "at_unix_ms": at} for query in queries]
        verb = "Announced"
    write_intents(directory, kept)
    print(f"{verb}; other chats' surveys read this chat's announcements from {directory / INTENTS}.", file=out)
    return 0


if __name__ == "__main__":
    sys.exit(main())
