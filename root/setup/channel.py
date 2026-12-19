"""Bounded messages on the private account/root setup stream."""
import json

LIMIT = 65536
#: The exit status both dependency prechecks (scripts/dependency_security.py
#: and root/scripts/dependency_security.py) give a refusal only known security
#: advisories caused, which ACCEPT_KNOWN_ADVISORIES=1 would build past.
KNOWN_ADVISORY_STATUS = 3
#: The maintenance error the account half reports for that status. Root setup
#: and root_work_status, reading it back from the pending record, name the
#: override for it instead of the same command that just stopped.
KNOWN_ADVISORY_ERROR = "a dependency has a known security advisory"
#: The same pair for a refusal only crates an unreadable audit set might vouch
#: for caused, which ACCEPT_UNREADABLE_AUDITS=1 would build past.
UNREADABLE_AUDIT_STATUS = 4
UNREADABLE_AUDIT_ERROR = "only an audit set that could not be read might vouch for a dependency"


def read(channel):
    raw = channel.readline(LIMIT + 1)
    if len(raw) > LIMIT or not raw.endswith(b"\n"):
        raise ValueError("account preparation returned an incomplete message")
    value = json.loads(raw)
    if not isinstance(value, dict):
        raise ValueError("account preparation returned an invalid message")
    return value


def write(channel, value):
    raw = json.dumps(value, separators=(",", ":")).encode() + b"\n"
    if len(raw) > LIMIT:
        raise ValueError("setup message exceeds its transfer bound")
    channel.write(raw)
    channel.flush()


def request(channel, operation, **fields):
    write(channel, dict(operation=operation, **fields))
    result = read(channel)
    if set(result) == {"error"}:
        raise ValueError(result["error"])
    return result
