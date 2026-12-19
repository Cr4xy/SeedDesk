"""Jobs whose sandbox scratch uses an in-memory filesystem
(test_job_runner.private_scratch_launcher; unlisted jobs stay on disk). Values are measured peak MiB
rounded up (>=1) added to the job's memory charge because tmpfs pages count as its memory; jobs join
only after measurement.
"""

PRIVATE_SCRATCH_MIB = {
    "py-apps-catalog": 516, "py-audio": 1, "py-audio-actor": 1, "py-audio-source": 1, "py-bounded-scheduler": 1,
    "py-build-caches": 804, "py-cargo-lockfile": 55, "py-check-identity": 1, "py-compiler-cache": 6,
    "py-dependency-record-cache": 1, "py-dependency-security": 81, "py-dependency-updates": 29, "py-dependency-what-if": 1,
    "py-desktop-network": 1, "py-desktop-network-shares": 1, "py-desktop-printing": 1, "py-desktop-removable": 1,
    "py-desktop-scenarios": 1, "py-desktop-shortcuts": 1, "py-desktop-sshfs": 1, "py-desktop-terminal": 1,
    "py-desktop-test-registration": 1, "py-diagnostic-cleanup": 169, "py-flake-gate": 107, "py-footage": 1,
    "py-full-scenarios": 12, "py-gate-lanes": 1093, "py-gate-lanes-2": 79, "py-gate-lanes-3": 51,
    "py-gate-lanes-4": 31, "py-gate-records": 29,
    "py-mutator-lane": 262, "py-mutator-scenarios": 15, "py-mutator-vm-mode": 1, "py-process-scope": 63,
    "py-release-builds": 57, "py-removable-diagnostics": 9, "py-removable-reader": 1,
    "py-root-boundary": 1, "py-root-components": 2, "py-runtime-components": 32, "py-scenario-runtime": 1,
    "py-style-gallery": 1,
    "py-terminal-command": 1, "py-test-job-coverage": 1, "py-test-job-gate": 86, "py-test-jobs": 47,
    "py-theme-ratchet": 1,
    "py-transfer-devices": 1, "py-vm-harness": 33, "py-vm-input": 8, "py-vm-repetition": 1,
    "tests-sdscheduler": 134, "tests-workflow": 202,
}

#: The listed jobs whose memory filesystem is larger than the runner's default (`SCRATCH_MEMORY_BYTES` in
#: `test_job_runner.py`), in MiB, each with why. The filesystem takes memory only for what is written; its size is
#: the most it may take, so the job's charge stays its measured figure above.
SCRATCH_SIZE_MIB = {
    # Its fold tests run the product's journal fold, which makes no safety copy unless 4 GiB plus the copy are free
    # beside it (`MIN_FREE_BYTES` in crates/seeddesk-workflow/src/worktree_storage/journal_fold.rs); in a 4 GiB
    # filesystem they all failed. Twice that leaves the fold its free space beside what the tests write.
    "tests-workflow": 8 * 1024,
}
