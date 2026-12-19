"""
Share one ast.parse and ast.walk per file across tree-check rules (scripts/test_jobs.py check)
inside shared(); rules must treat the AST as read-only.
Caches only the last parsed tree matched by exact source text equality and never caches SyntaxError,
so each rule raises its own error and never sees another file's or stale version's AST.
"""
from __future__ import annotations

import ast
from contextlib import contextmanager
from typing import Iterable, Iterator

_sharing = 0
_last: tuple[str, ast.Module] | None = None
_walked: tuple[ast.Module, tuple[ast.AST, ...]] | None = None


def parse(source: str, filename: str = "<unknown>") -> ast.Module:

    global _last
    if not _sharing or not isinstance(source, str):
        return ast.parse(source, filename=filename)
    if _last is not None and (_last[0] is source or _last[0] == source):
        return _last[1]
    tree = ast.parse(source, filename=filename)
    _last = (source, tree)
    return tree


def walk(tree: ast.AST) -> Iterable[ast.AST]:

    global _walked
    if not _sharing or _last is None or _last[1] is not tree:
        return ast.walk(tree)
    if _walked is None or _walked[0] is not tree:
        _walked = (tree, tuple(ast.walk(tree)))
    return _walked[1]


@contextmanager
def shared() -> Iterator[None]:

    global _sharing, _last, _walked
    _sharing += 1
    try:
        yield
    finally:
        _sharing -= 1
        if not _sharing:
            _last = _walked = None
