"""
Git 2.53 deletes AUTO_MERGE via a ref transaction that locks packed-refs in the read-only common
dir, failing with EROFS while exiting 0 and leaving AUTO_MERGE behind.
The stand-in native Git reproduces 2.53's post-commit behavior on older host Git so
scripts/mutator_git.py is tested everywhere.
"""

from __future__ import annotations

import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

import atomic_file

ROOT = Path(__file__).resolve().parents[2]
ADAPTER = ROOT / "scripts/mutator_git.py"
NATIVE_PIN = Path("/run/seeddesk-native-git")
IDENTITY = ["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid"]
STAND_IN = """#!/bin/sh
# Git 2.53 around a commit: keep AUTO_MERGE and report the refused deletion.
kept=
case " $* " in *" commit "*) test -f "$PRIVATE/AUTO_MERGE" && kept=$(cat "$PRIVATE/AUTO_MERGE");; esac
"$REAL_GIT" "$@"
status=$?
case " $* " in *" commit "*)
    if test "$status" -eq 0; then
        test -n "$kept" && printf '%s\\n' "$kept" > "$PRIVATE/AUTO_MERGE.new" && mv -- "$PRIVATE/AUTO_MERGE.new" "$PRIVATE/AUTO_MERGE"
        printf "error: Unable to create '%s/packed-refs.lock': Read-only file system\\n" "$COMMON" >&2
    fi;;
esac
exit "$status"
"""


def real_git() -> str:
    # Inside a chat sandbox /usr/bin/git is this adapter; the native pin is Git.
    if NATIVE_PIN.is_file() and os.access(NATIVE_PIN, os.X_OK):
        return str(NATIVE_PIN)
    return shutil.which("git") or "/usr/bin/git"


class GitTwoFiftyThreeCleanupTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name).resolve()
        self.git = real_git()
        self.repository = self.root / "repository"
        self.worktree = self.root / "worktree"
        self.native(self.root, "init", "-q", "-b", "main", str(self.repository))
        self.native(self.repository, *IDENTITY, "commit", "-q", "--allow-empty", "-m", "base")
        self.native(self.repository, "worktree", "add", "-q", "-b", "chat", str(self.worktree))
        self.common = self.repository / ".git"
        self.private = self.common / "worktrees/worktree"
        stand_in = self.root / "native-git"
        atomic_file.write_text(stand_in, STAND_IN)
        stand_in.chmod(0o755)
        self.environment = dict(os.environ, REAL_GIT=self.git, PRIVATE=str(self.private),
                                COMMON=str(self.common),
                                SEEDDESK_PRIVATE_GIT_DIRECTORIES=f'["{self.private}"]')
        self.stand_in = stand_in

    def native(self, directory, *arguments):
        return subprocess.run([self.git, *arguments], cwd=directory, check=True,
                              capture_output=True, text=True).stdout.strip()

    def adapter(self, *arguments):
        """Run the adapter with the stand-in as its native Git, outside a terminal."""
        runner = ("import sys; sys.path.insert(0, sys.argv[1]); import mutator_git; "
                  "mutator_git.NATIVE = sys.argv[2]; sys.exit(mutator_git.main(sys.argv[3:]))")
        return subprocess.run([sys.executable, "-B", "-c", runner, str(ADAPTER.parent), str(self.stand_in),
                               *IDENTITY, *arguments], cwd=self.worktree, env=self.environment,
                              stdin=subprocess.DEVNULL, capture_output=True, text=True)

    def commit_file(self, directory, name, content):
        atomic_file.write_text(directory / name, content)
        self.native(directory, "add", name)
        self.native(directory, *IDENTITY, "commit", "-q", "-m", name)
        return self.native(directory, "rev-parse", "HEAD")

    def test_a_plain_commit_with_no_operation_ref_left_succeeds_silently(self):
        atomic_file.write_text(self.worktree / "PLAIN.md", "plain\n")
        self.native(self.worktree, "add", "PLAIN.md")
        result = self.adapter("commit", "-q", "-m", "plain")
        self.assertEqual((result.returncode, result.stderr), (0, ""))
        self.assertEqual(self.native(self.worktree, "log", "-1", "--format=%s"), "plain")

    def test_a_commit_finishing_a_no_commit_pick_succeeds_after_the_picks_own_cleanup(self):
        # The adapter already removes the pick's AUTO_MERGE, so the commit's
        # refused deletion finds no operation ref left, as in a Fedora 44 guest.
        incoming = self.commit_file(self.repository, "INCOMING.md", "incoming\n")
        pick = self.adapter("cherry-pick", "--no-commit", incoming)
        self.assertEqual(pick.returncode, 0, pick.stderr)
        self.assertFalse((self.private / "AUTO_MERGE").exists())
        result = self.adapter("commit", "-q", "-m", "finish pending import")
        self.assertEqual((result.returncode, result.stderr), (0, ""))
        self.assertEqual(self.native(self.worktree, "log", "-1", "--format=%s"), "finish pending import")

    def test_a_commit_leaving_auto_merge_behind_is_finished_by_the_adapter(self):
        # A conflicted pick concluded with git commit: Git 2.53 keeps AUTO_MERGE.
        atomic_file.write_text(self.worktree / "RESOLVED.md", "resolved\n")
        self.native(self.worktree, "add", "RESOLVED.md")
        atomic_file.write_text(self.private / "AUTO_MERGE", self.native(self.worktree, "write-tree") + "\n")
        result = self.adapter("commit", "-q", "-m", "resolved")
        self.assertEqual((result.returncode, result.stderr), (0, ""))
        self.assertFalse((self.private / "AUTO_MERGE").exists())

    def test_an_unfinished_operation_keeps_the_refused_cleanup_visible(self):
        atomic_file.write_text(self.private / "BISECT_START", "main\n")
        atomic_file.write_text(self.worktree / "DURING.md", "during\n")
        self.native(self.worktree, "add", "DURING.md")
        result = self.adapter("commit", "-q", "-m", "during bisect")
        self.assertEqual(result.returncode, 1)
        self.assertIn("packed-refs.lock': Read-only file system", result.stderr)


if __name__ == "__main__":
    unittest.main()
