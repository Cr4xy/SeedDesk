#!/usr/bin/env python3
"""Clean only this worktree's stopped fresh-install guest disks."""

from fresh_install import ROOT, execution

if __name__ == "__main__":
    execution.cleanup_stopped(ROOT)
