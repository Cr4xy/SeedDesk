# Sourced by canonical gates and gate-info to query configured asset repos via Mutator CLI (each
# clone held at its commit as checkout and base so shared-crate edits test downstream apps).
# Exports SEEDDESK_APP_REPOSITORIES (even empty) so nested commands ask once, and uses per-PID files
# ($$.json) so concurrent `make gate-info` never rewrites a running gate's file.

canonical_asset_repositories() {
    # A chat's broker, a merge-manager validation and the app builder name the
    # repositories for their gates themselves, and a caller that already
    # decided decided for every command it runs.
    if [ -n "${SEEDDESK_MUTATOR_WORKTREE:-}" ] || [ -n "${SEEDDESK_GATE_BASE_OID:-}" ] ||
        [ "${SEEDDESK_ISOLATED_VALIDATION:-}" = 1 ] || [ -n "${SEEDDESK_APP_REPOSITORIES+x}" ]; then
        return 0
    fi
    SEEDDESK_APP_REPOSITORIES=
    export SEEDDESK_APP_REPOSITORIES
    CANONICAL_ASSET_REPOSITORIES_STATE=$(git -C "$1" rev-parse --path-format=absolute --git-common-dir)/seeddesk
    CANONICAL_ASSET_REPOSITORIES_CLI="$CANONICAL_ASSET_REPOSITORIES_STATE/mutator-cli"
    if [ ! -x "$CANONICAL_ASSET_REPOSITORIES_CLI" ]; then
        echo "This gate tests SeedDesk alone: no Mutator here could name any configured asset repositories." >&2
        return 0
    fi
    CANONICAL_ASSET_REPOSITORIES_DIRECTORY="$CANONICAL_ASSET_REPOSITORIES_STATE/canonical-app-repositories"
    mkdir -p "$CANONICAL_ASSET_REPOSITORIES_DIRECTORY"
    for CANONICAL_ASSET_REPOSITORIES_STALE in "$CANONICAL_ASSET_REPOSITORIES_DIRECTORY"/*.json; do
        [ -f "$CANONICAL_ASSET_REPOSITORIES_STALE" ] || continue
        CANONICAL_ASSET_REPOSITORIES_OWNER=${CANONICAL_ASSET_REPOSITORIES_STALE##*/}
        CANONICAL_ASSET_REPOSITORIES_OWNER=${CANONICAL_ASSET_REPOSITORIES_OWNER%.json}
        case "$CANONICAL_ASSET_REPOSITORIES_OWNER" in
            '' | *[!0-9]*) continue ;;
        esac
        [ -d "/proc/$CANONICAL_ASSET_REPOSITORIES_OWNER" ] || rm -f "$CANONICAL_ASSET_REPOSITORIES_STALE"
    done
    CANONICAL_ASSET_REPOSITORIES_FILE="$CANONICAL_ASSET_REPOSITORIES_DIRECTORY/$$.json"
    rm -f "$CANONICAL_ASSET_REPOSITORIES_FILE"
    # Its lines say which repositories it left out and why. They go to
    # standard error, beside this command's own notes, because standard output
    # may be a document: `make gate-info GATE_INFO_FORMAT=json` prints one.
    if "$CANONICAL_ASSET_REPOSITORIES_CLI" --seeddesk-app-repositories-host-input \
        "$CANONICAL_ASSET_REPOSITORIES_FILE" >&2; then
        if [ -f "$CANONICAL_ASSET_REPOSITORIES_FILE" ]; then
            SEEDDESK_APP_REPOSITORIES=$CANONICAL_ASSET_REPOSITORIES_FILE
        fi
    else
        echo "This gate tests SeedDesk alone: no Mutator here could name any configured asset repositories." >&2
    fi
}
