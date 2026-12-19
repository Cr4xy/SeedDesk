# Source this file from a SeedDesk transaction that must prove the checkout did
# not change while a long acceptance gate was running.

seeddesk_hash_nul_paths() {
    seeddesk_path_list=$1
    seeddesk_hash_output=$2
    # POSIX shell cannot safely read NUL-delimited paths, and check-then-sha256sum has a
    # symlink/FIFO TOCTOU race; open with O_NOFOLLOW|O_NONBLOCK, fstat for regular files, and hash
    # via the open fd.
    python3 - "$seeddesk_path_list" "$seeddesk_hash_output" <<'PY'
import hashlib
import os
import stat
import sys

path_list, output_path = os.fsencode(sys.argv[1]), os.fsencode(sys.argv[2])
data = open(path_list, "rb").read()
if data and not data.endswith(b"\0"):
    raise SystemExit("SeedDesk path list is not NUL-terminated")
paths = data.split(b"\0")[:-1] if data else []
# Git lists an untracked nested repository as a bare directory and never
# descends into it: its files are that repository's, not this checkout's, and
# its coming and going is not a change of this source. A pathspec exclude does
# not filter such an entry out of the listing, so it leaves the list here,
# before the list itself is hashed as a component.
nested = [path for path in paths if path.endswith(b"/")]
if nested:
    paths = [path for path in paths if not path.endswith(b"/")]
    with open(path_list, "wb") as listing:
        listing.write(b"".join(path + b"\0" for path in paths))
with open(output_path, "wb") as output:
    for path in paths:
        flags = os.O_RDONLY | os.O_NONBLOCK
        flags |= getattr(os, "O_CLOEXEC", 0) | getattr(os, "O_NOFOLLOW", 0)
        try:
            descriptor = os.open(path, flags)
        except OSError as error:
            raise SystemExit(f"SeedDesk refuses unsafe fingerprint input {os.fsdecode(path)!r}: {error}")
        try:
            metadata = os.fstat(descriptor)
            if not stat.S_ISREG(metadata.st_mode):
                raise SystemExit(
                    f"SeedDesk refuses non-regular fingerprint input {os.fsdecode(path)!r}"
                )
            digest = hashlib.sha256()
            while True:
                block = os.read(descriptor, 64 * 1024)
                if not block:
                    break
                digest.update(block)
            output.write(digest.hexdigest().encode("ascii"))
            output.write(b" ")
            output.write(path)
            output.write(b"\0")
        finally:
            os.close(descriptor)
PY
}

seeddesk_source_fingerprint() {
    fingerprint_tmp=$(mktemp -d "${TMPDIR:-/tmp}/seeddesk-source-fingerprint.XXXXXX") || return 1
    fingerprint_cleanup() {
        rm -f \
            "$fingerprint_tmp/head" \
            "$fingerprint_tmp/status" \
            "$fingerprint_tmp/diff" \
            "$fingerprint_tmp/untracked" \
            "$fingerprint_tmp/untracked-hashes" \
            "$fingerprint_tmp/components"
        rmdir "$fingerprint_tmp"
    }
    fingerprint_failed() {
        fingerprint_cleanup >/dev/null 2>&1 || true
        return 1
    }

    git rev-parse --verify HEAD >"$fingerprint_tmp/head" || fingerprint_failed || return 1
    git status --porcelain=v1 -z --untracked-files=all >"$fingerprint_tmp/status" ||
        fingerprint_failed || return 1
    git --no-pager diff --no-ext-diff --binary HEAD -- >"$fingerprint_tmp/diff" ||
        fingerprint_failed || return 1
    git ls-files --others --exclude-standard -z -- \
        . \
        ':(exclude)target' \
        ':(exclude)target/**' \
        ':(exclude,glob)apps/*/target' \
        ':(exclude,glob)apps/*/target/**' \
        ':(exclude,glob)crates/apps/*/target' \
        ':(exclude,glob)crates/apps/*/target/**' \
        ':(exclude,glob)**/.*.seeddesk-app-cargo.lock' \
        ':(exclude).artifacts' \
        ':(exclude).artifacts/**' \
        ':(exclude)tests/vm/cache' \
        ':(exclude)tests/vm/cache/**' \
        ':(exclude)tests/vm/artifacts' \
        ':(exclude)tests/vm/artifacts/**' \
        ':(exclude)**/__pycache__/**' \
        ':(exclude)**/*.pyc' \
        ':(exclude).claude/settings.local.json' \
        ':(exclude).claude/scheduled_tasks.lock' \
        ':(exclude).claude/scheduled_tasks.json' \
        ':(exclude)CLAUDE.local.md' \
        ':(exclude).claude/checkpoints' \
        ':(exclude).claude/checkpoints/**' \
        ':(exclude).claude/agent-memory-local' \
        ':(exclude).claude/agent-memory-local/**' \
        ':(exclude).claude/worktrees' \
        ':(exclude).claude/worktrees/**' >"$fingerprint_tmp/untracked" || fingerprint_failed || return 1
    seeddesk_hash_nul_paths \
        "$fingerprint_tmp/untracked" "$fingerprint_tmp/untracked-hashes" ||
        fingerprint_failed || return 1

    printf '%s\n' 'seeddesk-source-fingerprint-v2' >"$fingerprint_tmp/components" ||
        fingerprint_failed || return 1
    for component in head status diff untracked untracked-hashes; do
        component_hash=$(sha256sum <"$fingerprint_tmp/$component") ||
            fingerprint_failed || return 1
        printf '%s %s\n' "$component" "$component_hash" >>"$fingerprint_tmp/components" ||
            fingerprint_failed || return 1
    done
    fingerprint_line=$(sha256sum <"$fingerprint_tmp/components") ||
        fingerprint_failed || return 1
    fingerprint=${fingerprint_line%% *}
    fingerprint_cleanup || return 1
    printf '%s\n' "$fingerprint"
}

# Modern Git rejects root inspecting another user's repo, so --print lets sudo make run invoke the
# exact same fingerprint logic via as_user in run.sh while ordinary callers source it.
if [ "${1:-}" = --print ]; then
    seeddesk_source_fingerprint
fi
