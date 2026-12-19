"""
Human Markdown budget: 21,600 words (90 min at 240 wpm), excluding docs/agents/, AGENTS.md,
third-party/license-evidence/fonts/icons/data/fixtures, and asset repos.
Enforced first by `make tree-check` (scripts/test_jobs.py check, tested by
tests/vm/test_human_docs_budget.py); shorten/move docs, never raise the budget to pass a gate.
"""

from __future__ import annotations

from typing import Iterable, Mapping

READING_MINUTES = 90
WORDS_PER_MINUTE = 240
BUDGET_WORDS = READING_MINUTES * WORDS_PER_MINUTE

AGENT_DOCUMENTS = "docs/agents/"
AGENT_INSTRUCTIONS = "AGENTS.md"
REPOSITORY_FILES = "app-repositories/"
MATERIAL_DIRECTORIES = frozenset({"third-party", "license-evidence", "fonts", "icons", "data", "fixtures"})
LARGEST_LISTED = 8

RULE = (f"the human documentation must stay readable in {READING_MINUTES} minutes "
        f"({BUDGET_WORDS:,} words at {WORDS_PER_MINUTE} a minute): shorten or merge human documents, or move "
        "agent-only detail into docs/agents/reference/ (scripts/human_docs_budget.py)")


def counted(path: str) -> bool:

    if not path.endswith(".md") or path == AGENT_INSTRUCTIONS:
        return False
    if path.startswith((AGENT_DOCUMENTS, REPOSITORY_FILES)):
        return False
    directories = path.split("/")[:-1]
    return not any(part in MATERIAL_DIRECTORIES or part.endswith("_fixtures") for part in directories)


def scanned(paths: Iterable[str]) -> list[str]:

    return sorted(path for path in paths if counted(path))


def words(content: bytes) -> int:
    """A document's words as `wc -w` counts them: runs of non-space characters."""

    return len(content.decode("utf-8", "replace").split())


def tree_findings(contents: Mapping[str, bytes]) -> list[tuple[str, str, str]]:
    """The budget's finding over a tree's human documents, as (path, finding,
    rule): none while they fit, otherwise one naming the largest document."""

    sizes = {path: words(contents[path]) for path in scanned(contents)}
    total = sum(sizes.values())
    if total <= BUDGET_WORDS:
        return []
    largest = sorted(sizes, key=lambda path: (-sizes[path], path))
    listed = ", ".join(f"{path} {sizes[path]:,}" for path in largest[:LARGEST_LISTED])
    finding = (f"the human documentation holds {total:,} words, {total - BUDGET_WORDS:,} over its budget of "
               f"{BUDGET_WORDS:,}; the largest documents are {listed}")
    return [(largest[0], finding, RULE)]
