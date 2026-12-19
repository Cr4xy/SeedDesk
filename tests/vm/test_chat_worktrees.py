#!/usr/bin/env python3
"""Tests for scripts/chat_worktrees.py strict checkout reading."""

from __future__ import annotations

import hashlib
import os
from pathlib import Path
import shutil
import subprocess
import sys
import unittest

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, os.fspath(ROOT / "scripts"))
if os.fspath(ROOT / "tests" / "vm") not in sys.path:
    sys.path.insert(0, os.fspath(ROOT / "tests" / "vm"))

import atomic_file  # noqa: E402
import chat_worktrees  # noqa: E402
from repo_test_support import temp_dir, write_file, write_script  # noqa: E402


def _git(directory: Path, *arguments: str) -> str:
    command = [
        "git",
        "-C",
        os.fspath(directory),
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "-c",
        "commit.gpgsign=false",
        *arguments,
    ]
    return subprocess.run(command, check=True, capture_output=True, text=True).stdout


def _make_marker(root: Path, name: str) -> tuple[Path, Path]:
    marker = root / f"{name}.ran"
    script = root / f"{name}.sh"
    write_script(script, f'#!/bin/sh\necho ran > "{marker}.new" && mv -- "{marker}.new" "{marker}"\nexit 0\n')
    return script, marker


def _lfs_pointer(content: bytes) -> str:
    digest = hashlib.sha256(content).hexdigest()
    # not downloaded: Git LFS pointer specification identifier
    return (
        "version https://git-lfs.github.com/spec/v1\n"
        f"oid sha256:{digest}\n"
        f"size {len(content)}\n"
    )


class OpenCheckoutTests(unittest.TestCase):
    def setUp(self) -> None:
        self.root = temp_dir(self)
        self.repo = self.root / "SeedDesk"
        self.repo.mkdir()
        _git(self.repo, "init", "-q", "-b", "main")
        write_file(self.repo / "README.md", "base\n")
        _git(self.repo, "add", "README.md")
        _git(self.repo, "commit", "-q", "-m", "base")
        self.base = _git(self.repo, "rev-parse", "HEAD").strip()
        self.common = self.repo / ".git"

    def _add_worktree(self, name: str, branch: str) -> Path:
        worktree = self.root / name
        _git(self.repo, "worktree", "add", "-q", "-b", branch, os.fspath(worktree), "main")
        return worktree

    def test_linked_worktree_and_main_checkout_read_head_branch_and_uncommitted(self) -> None:
        wt = self._add_worktree("wt", "mutator/chat/1")
        write_file(wt / "committed.txt", "done\n")
        _git(wt, "add", "committed.txt")
        _git(wt, "commit", "-q", "-m", "work")
        wt_head = _git(wt, "rev-parse", "HEAD").strip()
        write_file(wt / "committed.txt", "draft\n")
        write_file(wt / "untracked.txt", "new\n")

        reader = chat_worktrees.open_checkout(self.common, wt)
        self.assertEqual(reader.head(), wt_head)
        self.assertEqual(reader.branch(), "mutator/chat/1")
        self.assertEqual(
            reader.uncommitted("all"),
            [(" M", "committed.txt"), ("??", "untracked.txt")],
        )

        # Main checkout itself is also accepted when its .git is common.
        write_file(self.repo / "README.md", "edited\n")
        main_reader = chat_worktrees.open_checkout(self.common, self.repo)
        self.assertEqual(main_reader.head(), self.base)
        self.assertEqual(main_reader.branch(), "main")
        self.assertEqual(main_reader.uncommitted("normal"), [(" M", "README.md")])

        # Detached HEAD answers None for branch().
        detached = self.root / "detached"
        _git(self.repo, "worktree", "add", "-q", "--detach", os.fspath(detached), self.base)
        detached_reader = chat_worktrees.open_checkout(self.common, detached)
        self.assertEqual(detached_reader.head(), self.base)
        self.assertIsNone(detached_reader.branch())

    def test_staged_nested_repository_with_fsmonitor_starts_no_marker(self) -> None:
        wt = self._add_worktree("wt-nested", "mutator/chat/nested")
        script, marker = _make_marker(self.root, "nested-fsmonitor")
        nested = wt / "nested"
        nested.mkdir()
        _git(nested, "init", "-q", "-b", "main")
        write_file(nested / "item.txt", "inside\n")
        _git(nested, "add", "item.txt")
        _git(nested, "commit", "-q", "-m", "nested commit")
        _git(nested, "config", "core.fsmonitor", os.fspath(script))
        _git(wt, "add", "nested")

        reader = chat_worktrees.open_checkout(self.common, wt)
        self.assertEqual(reader.head(), self.base)
        self.assertEqual(reader.branch(), "mutator/chat/nested")
        self.assertEqual(reader.uncommitted("all"), [("A ", "nested")])
        self.assertFalse(marker.exists(), "nested repository fsmonitor must never start")

    def test_refuses_tampered_worktree_layouts_without_starting_markers(self) -> None:
        script, marker = _make_marker(self.root, "tampered-fsmonitor")
        other = self.root / "other-repo"
        other.mkdir()
        _git(other, "init", "-q", "-b", "main")
        write_file(other / "a.txt", "other\n")
        _git(other, "add", "a.txt")
        _git(other, "commit", "-q", "-m", "other")
        _git(other, "config", "core.fsmonitor", os.fspath(script))

        # 1. Folder replaced by a complete repository.
        replaced = self._add_worktree("wt-replaced", "mutator/chat/replaced")
        shutil.rmtree(replaced)
        shutil.copytree(other, replaced)
        with self.assertRaises(ValueError):
            chat_worktrees.open_checkout(self.common, replaced)

        # 2. .git naming another worktree's private directory.
        wt_a = self._add_worktree("wt-a", "mutator/chat/a")
        wt_b = self._add_worktree("wt-b", "mutator/chat/b")
        atomic_file.write_text(wt_a / ".git", (wt_b / ".git").read_text(encoding="utf-8"))
        with self.assertRaises(ValueError):
            chat_worktrees.open_checkout(self.common, wt_a)

        # 3. .git that is a symbolic link.
        wt_link = self._add_worktree("wt-link", "mutator/chat/link")
        saved_pointer = (wt_link / ".git").read_text(encoding="utf-8")
        target = self.root / "pointer-file"
        atomic_file.write_text(target, saved_pointer)
        (wt_link / ".git").unlink()
        (wt_link / ".git").symlink_to(target)
        with self.assertRaises(ValueError):
            chat_worktrees.open_checkout(self.common, wt_link)

        # 4. .git that is a FIFO (pipe).
        wt_pipe = self._add_worktree("wt-pipe", "mutator/chat/pipe")
        (wt_pipe / ".git").unlink()
        os.mkfifo(wt_pipe / ".git")
        with self.assertRaises(ValueError):
            chat_worktrees.open_checkout(self.common, wt_pipe)

        # 5. Private gitdir naming another folder.
        wt_gitdir = self._add_worktree("wt-gitdir", "mutator/chat/gitdir")
        private_gitdir = Path((wt_gitdir / ".git").read_text(encoding="utf-8").split(": ", 1)[1].strip())
        other_folder = self.root / "elsewhere"
        other_folder.mkdir()
        atomic_file.write_text(other_folder / ".git", (wt_gitdir / ".git").read_text(encoding="utf-8"))
        atomic_file.write_text(private_gitdir / "gitdir", os.fspath(other_folder / ".git") + "\n")
        with self.assertRaises(ValueError):
            chat_worktrees.open_checkout(self.common, wt_gitdir)

        # 6. Private commondir naming another repository.
        wt_commondir = self._add_worktree("wt-commondir", "mutator/chat/commondir")
        private_common = Path((wt_commondir / ".git").read_text(encoding="utf-8").split(": ", 1)[1].strip())
        atomic_file.write_text(private_common / "commondir", os.fspath(other / ".git") + "\n")
        with self.assertRaises(ValueError):
            chat_worktrees.open_checkout(self.common, wt_commondir)

        # 7. Repository with extensions.worktreeConfig = true.
        wt_cfg = self._add_worktree("wt-cfg", "mutator/chat/cfg")
        _git(self.repo, "config", "extensions.worktreeConfig", "true")
        with self.assertRaises(ValueError):
            chat_worktrees.open_checkout(self.common, wt_cfg)

        self.assertFalse(marker.exists(), "refused layouts must never start any marker")

    def test_lfs_unchanged_edited_and_newly_staged_files(self) -> None:
        wt = self._add_worktree("wt-lfs", "mutator/chat/lfs")
        unchanged_bytes = b"binary payload for unchanged asset\n"
        special_name = "dir with space/bild \u00f6.bin"
        special_bytes = b"umlaut asset bytes\n"
        empty_bytes = b""
        edited_initial = b"initial asset content\n"
        staged_edit_v1 = b"staged v1\n"
        staged_edit_v2 = b"staged v2\n"
        newly_staged_bytes = b"brand new lfs file\n"

        # Commit LFS pointers in the repository (without requiring git-lfs).
        write_file(wt / "unchanged.bin", _lfs_pointer(unchanged_bytes))
        write_file(wt / special_name, _lfs_pointer(special_bytes))
        write_file(wt / "empty.bin", _lfs_pointer(empty_bytes))
        write_file(wt / "edited.bin", _lfs_pointer(edited_initial))
        write_file(wt / "staged-mod.bin", _lfs_pointer(staged_edit_v1))
        _git(wt, "add", "-A")
        _git(wt, "commit", "-q", "-m", "add lfs pointers")

        # Replace working-tree files with the real smudged content so plain Git
        # without the LFS filter sees every one of them as modified (` M`).
        write_file(wt / "unchanged.bin", unchanged_bytes)
        write_file(wt / special_name, special_bytes)
        write_file(wt / "empty.bin", empty_bytes)
        # Same size as edited_initial, different bytes: must still report modified.
        write_file(wt / "edited.bin", b"CHANGED asset content\n")

        # Staged modification whose working-tree content matches the staged pointer:
        # Git sees `MM`, reader must keep `M ` (clear the second letter only).
        write_file(wt / "staged-mod.bin", _lfs_pointer(staged_edit_v2))
        _git(wt, "add", "staged-mod.bin")
        write_file(wt / "staged-mod.bin", staged_edit_v2)

        # Newly staged LFS file whose working-tree content matches the staged pointer:
        # Git sees `AM`, reader must keep `A `.
        write_file(wt / "new-staged.bin", _lfs_pointer(newly_staged_bytes))
        _git(wt, "add", "new-staged.bin")
        write_file(wt / "new-staged.bin", newly_staged_bytes)

        reader = chat_worktrees.open_checkout(self.common, wt)
        entries = reader.uncommitted("all")
        self.assertEqual(
            entries,
            [
                (" M", "edited.bin"),
                ("A ", "new-staged.bin"),
                ("M ", "staged-mod.bin"),
            ],
        )


if __name__ == "__main__":
    unittest.main()
