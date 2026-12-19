"""No file names a private detail of the computer it is developed on, and no comment a commit id: a `make tree-check`
step.

SeedDesk's repository is published as it stands, so nothing in it may name the account, home, host name, Git
address, asset repositories, Gate Runner Servers or hardware of the computer that wrote it. Agents copy such values
into fixtures, comments and examples as they meet them; this rule refuses every one of them in every file of the
working tree, binary files included, and in every path. `make tree-check` and the tree check every gate runs first
run it (`python3 -I -B scripts/private_terms_check.py --root ROOT`); `tests/vm/test_private_terms_check.py` tests it.

It refuses commit ids of the repository's history beside them (`commit_id_findings`), in a comment of a source file, a
Python docstring or a Markdown document: an id there makes the reader look up what the text should say. The reader is the dated-comment rule's (`scripts/dated_comment_check.py`), read
with `code=True`: code spans and fenced or literal blocks count, since an id is usually written in backticks. A token
counts when it has 7 to 40 hexadecimal digits and names a commit of the checkout's own repository, abbreviated or
whole; any other hexadecimal value, and an id of another kind of object, is kept. String literals and data files are
not read. This rule needs nothing from the owner's list, only that the list exists: the repository's objects are its
evidence.

Off until the owner turns it on
===============================

The check runs only on a computer whose owner keeps the list `$XDG_CONFIG_HOME/seeddesk/private-terms.json`
(default `~/.config`). Without it the check is off: it reads nothing more, derives no term, refuses nothing, and its
summary line says it is off and how to turn it on. On anyone else's computer the derived terms are ordinary words
the published tree holds (a host named `fedora` or `ubuntu`, an account named `user`), so a contributor, an update
chat or a fresh-install guest would otherwise be refused for files that name nothing of theirs. The commit-id rule is
off with it. A list that exists but cannot be read or used turns the check on and fails it: never silently off.
`{"schema": 1, "terms": []}` is the smallest list that turns it on.

Where the terms come from
=========================

The list of terms never enters the repository: the check reads it anew from outside the tree on every run.

* Derived from this computer's configuration (`terms_of`): the account's home as the system records it (never a
  caller's `$HOME`, which a test or sandbox points elsewhere) and its mount points below
  `/media/<account>` and `/run/media/<account>` (never the bare account name), the host name, the Git user's
  address, the name and address of every configured asset repository (`~/.config/seeddesk/app-repositories.json`)
  and each app directory of its clone whose name holds a `-` or a digit (a single plain word such as `weather` is
  ordinary vocabulary), and every Gate Runner Server alias (`$XDG_CONFIG_HOME/seeddesk/gate-runner-servers.json`)
  with the host name and login `ssh -G <alias>` resolves it to (no connection is made).
* The owner's own list, for what no configuration names. Its format:

      {"schema": 1,
       "terms": [{"terms": ["…", "…"], "reason": "what it is and what to write instead",
                  "allowed_in": ["path/glob", …], "match": "word"}],
       "derived_exceptions": [{"term": "…", "match": "off" | "word", "allowed_in": […], "reason": "…"}]}

  `allowed_in` and `match` are optional; a term matches anywhere, ignoring case, unless `match` is `word`: then
  not inside a longer name of letters, digits and `_`. `derived_exceptions` narrow or switch off a derived term
  that is too common on this computer; every finding of a derived term names the exact entry that switches it off.
  Chat sandboxes and a landing's validation can read this list, so never put a password, token or key in it.

Inside a Mutator chat's sandbox, and in the Merge Manager's validation of a landing, those files are out of reach.
The trusted host (the Mutator, the Merge Manager) reads them as the person and hands what it read, with whether the
list is absent, read or unusable, as one file named by `SEEDDESK_PRIVATE_TERMS`
(`crates/seeddesk-workflow/src/private_terms.rs`, the format `FACTS_SCHEMA` below); outside one, in a terminal, the
check reads the same facts itself (`gather`). Either way one function turns them into the terms, so a gate decides
exactly as a terminal run on the same computer does.

It runs beside the tree check, never inside it (`check`, `main`): the tree check's verdict depends on the tree alone
and its kept passes are shared by every caller (`scripts/tree_check_memo.py`), while these terms belong to the
computer that runs the check. So this rule keeps nothing and reads its terms and every file anew on each run, in a
few seconds; `make tree-check` and every gate's tree check (`scripts/test_job_gate.py`, `TreeCheck`) run both.

Nothing is reported as clean silently: every run says what it checked or that it is off (`summary`), and facts that
could not be read, or an owner's list that cannot be used, fail the check (`term_problems`). So does a checkout whose
repository's objects cannot be read, or whose `HEAD` names no commit (`ObjectsError`): Git calls an id it cannot read
merely missing, which would pass as clean. A chat's sandbox and the Merge Manager's validation both see the
repository's objects, so the rule looks ids up itself there as in a terminal and needs no facts from a host.

What to do instead
==================

In place of a commit id, say what the code does and why, without the id.

In place of a private term, write an invented value: a neutral path, a neutral host name, an address from
`192.0.2.0/24` or at `example.invalid`, an invented model name or size. The advice names an example the run's own
terms do not refuse (`EXAMPLES`). Tests create temporary repositories with invented names. A term that must stay at
one place goes into the owner's list with `allowed_in`, which only the owner edits.

What it cannot see
==================

A commit id that resolves to nothing here (of a history the repository lacks, or of a gate run), one inside a string
literal, a data file or a file the dated-comment rule does not read, one written as part of a longer word (`g` before
it), and one split across lines. A number or word of 7 or more hexadecimal digits that happens to abbreviate a commit
is refused too: write it another way.

A private detail no configuration names and the owner did not list: quoted prose, a time zone, captured
timestamps. A value written differently from its term (split, encoded, spaced). The composed asset repositories'
own files, which are theirs to name (`app-repositories/`), and Notepad's spelling dictionary
(`apps/notepad/third-party/spelling/`), whose ordinary words a repository may be named after. Every other
`third-party/` file is read: SeedDesk's own mappings and patches live beside the vendored material.
"""

from __future__ import annotations

import fnmatch
import json
import os
from pathlib import Path
import pwd
import re
import socket
import subprocess
import sys
import tokenize
from typing import Iterable, Mapping

sys.path.insert(0, os.fspath(Path(__file__).resolve().parent))

from chat_worktrees import CLONES_DIRECTORY  # noqa: E402
import dated_comment_check  # noqa: E402

#: The variable naming the facts file a trusted host hands the check.
ENVIRONMENT = "SEEDDESK_PRIVATE_TERMS"
#: The format of the facts a host hands (`crates/seeddesk-mutator-backend/src/workspace/private_terms.rs`).
FACTS_SCHEMA = 1
#: The format of the owner's list.
LIST_SCHEMA = 1
#: The owner's list, below the configuration directory.
LIST_FILE = "seeddesk/private-terms.json"
#: The Gate Runner Servers, below the configuration directory.
SERVERS_FILE = "seeddesk/gate-runner-servers.json"
#: The asset repositories, below the home, and their clones (`CLONES_DIRECTORY` in `chat_worktrees.py`).
REPOSITORIES_FILE = ".config/seeddesk/app-repositories.json"
#: What marks an app directory of a clone.
APP_MANIFEST = "seeddesk-app.toml"
#: The largest facts file or list the check reads.
MAX_BYTES = 1024 * 1024
#: The shortest term: a shorter one would match almost everywhere.
MIN_TERM = 3
#: How the owner's list is named when the facts give no path for it.
LIST_PLACE = "~/.config/seeddesk/private-terms.json"
#: Whether the owner's list exists, as the facts record it (`list`): the check is on unless it is absent.
LIST_ABSENT, LIST_READ, LIST_UNUSABLE = "absent", "read", "unusable"
LIST_STATES = (LIST_ABSENT, LIST_READ, LIST_UNUSABLE)
#: The smallest list, which turns the check on.
SMALLEST_LIST = '{"schema": 1, "terms": []}'
#: Composed asset repositories' files, which are theirs to name.
COMPOSED = "app-repositories/"
#: Notepad's spelling dictionary: upstream word lists, which hold ordinary words a repository may be named after.
DICTIONARY = "apps/notepad/third-party/spelling/"
#: Host names every machine may have.
COMMON_HOSTS = frozenset({"localhost", "localhost.localdomain", "127.0.0.1", "::1"})
#: The ways a term matches.
MATCHES = ("text", "word")
#: The most places one file's finding lists for one term.
MAX_PLACES = 8

_RULE = ("SeedDesk's repository is published, so it never names a private detail of the computer it is developed on "
         "(scripts/private_terms_check.py): write an invented value instead (a neutral path such as {home}, a host "
         "such as {server}, an address at {domain} or in {network}, an invented model name or size)")

_REASONS = {
    "home": "the home directory of this computer's account; write a neutral path such as {home}",
    "mount": "a mount point below this computer's account; write a neutral path such as {mount}",
    "host": "this computer's host name; write a neutral name such as {host}",
    "email": "the Git address of this computer's owner; write an address at {domain}",
    "repository": "the name of an asset repository configured on this computer; tests create temporary "
                  "repositories with invented names",
    "url": "the address of an asset repository configured on this computer; write an invented address",
    "app": "an app of an asset repository configured on this computer; write an invented name",
    "server": "a Gate Runner Server configured on this computer; write an invented host such as {server} or an "
              "address in {network}",
}

#: The invented values the advice offers, each in order of preference: it names the first one none of the run's own
#: terms refuses, so the advice never recommends what the check refuses on this computer (an account named `user`
#: refuses `/home/user`, a host named `workstation` refuses `workstation`).
EXAMPLES = {
    "home": ("/home/user", "/home/someone", "/home/example-account"),
    "mount": ("/media/user/data", "/media/someone/data", "/media/example-account/data"),
    "host": ("workstation", "devbox", "example-host"),
    "server": ("buildhost", "gate-runner", "example-runner"),
    "domain": ("example.invalid", "example.test", "invalid.example"),
    "network": ("192.0.2.0/24", "198.51.100.0/24", "203.0.113.0/24"),
}


#: A token of 7 to 40 hexadecimal digits, not inside a longer word. Underscores may touch it: Markdown emphasis does.
_HEX_TOKEN = re.compile(r"(?<![0-9A-Za-z])[0-9A-Fa-f]{7,40}(?![0-9A-Za-z])")
#: The same, over bytes, to find a token in a file cheaply before its comments are read.
_HEX_TOKEN_BYTES = re.compile(_HEX_TOKEN.pattern.encode("ascii"))
#: What Git says of a token that abbreviates several objects.
_AMBIGUOUS = re.compile("short object ID ([0-9a-f]+) is ambiguous")

COMMIT_ID_RULE = ("comments and documents say what the code does and why, without commit ids: an id makes the "
                  "reader look up what the text should say (scripts/private_terms_check.py)")


class FactsError(RuntimeError):
    """The facts named by `ENVIRONMENT` cannot be read."""


class ObjectsError(RuntimeError):
    """The repository's objects cannot be read, so no commit id can be looked up."""


def _config_home(environment: Mapping[str, str]) -> Path | None:
    value = environment.get("XDG_CONFIG_HOME", "")
    if value and os.path.isabs(value):
        return Path(value)
    home = environment.get("HOME", "")
    return Path(home) / ".config" if home and os.path.isabs(home) else None


def _read_json(path: Path, what: str, problems: list[str]) -> object | None:
    """`path`'s JSON value, None when it does not exist; a file that cannot be used adds a problem."""
    try:
        with open(path, "rb") as file:
            data = file.read(MAX_BYTES + 1)
    except FileNotFoundError:
        return None
    except OSError as error:
        problems.append(f"{what} ({path}) cannot be read: {error.strerror or error}")
        return None
    if len(data) > MAX_BYTES:
        problems.append(f"{what} ({path}) is larger than {MAX_BYTES} bytes")
        return None
    try:
        return json.loads(data.decode("utf-8"))
    except (UnicodeDecodeError, ValueError) as error:
        problems.append(f"{what} ({path}) is no JSON: {error}")
        return None


def _resolved(alias: str, problems: list[str], run_in: Mapping[str, str] | None = None) -> dict:
    """What `ssh -G` resolves `alias` to: its host name and login. It reads the SSH configuration and connects
    nowhere."""
    try:
        completed = subprocess.run(["ssh", "-G", "--", alias], stdin=subprocess.DEVNULL, capture_output=True,
                                   timeout=30, check=False, env=run_in)
    except (OSError, subprocess.TimeoutExpired) as error:
        problems.append(f"ssh -G {alias} did not answer, so the server's host name is unknown: {error}")
        return {"alias": alias}
    if completed.returncode != 0:
        problems.append(f"ssh -G {alias} failed, so the server's host name is unknown: "
                        f"{completed.stderr.decode('utf-8', 'replace').strip()[:300]}")
        return {"alias": alias}
    found = {"alias": alias}
    for line in completed.stdout.decode("utf-8", "replace").splitlines():
        word, _, value = line.partition(" ")
        if word == "hostname" and value:
            found["host_name"] = value.strip()
        elif word == "user" and value:
            found["user"] = value.strip()
    return found


def read_list(config: Path | None, problems: list[str]) -> tuple[str, str | None, object | None]:
    """Whether the owner's list below `config` is absent, read or unusable, its path, and its JSON value; a list
    that exists but cannot be read adds a problem."""
    if config is None:
        return LIST_ABSENT, None, None
    path = config / LIST_FILE
    before = len(problems)
    hand_list = _read_json(path, "the owner's list", problems)
    if len(problems) > before:
        return LIST_UNUSABLE, os.fspath(path), None
    # A list holding JSON `null` exists and is read: `terms_of` refuses it as no list of the schema.
    state = LIST_READ if hand_list is not None or os.path.lexists(path) else LIST_ABSENT
    return state, os.fspath(path), hand_list


def own_facts(environment: Mapping[str, str] | None = None) -> dict:
    """The facts read from this process's own account and configuration: what a host would hand. Without the
    owner's list nothing else is read: the check is off."""
    values = os.environ if environment is None else environment
    # The programs run in the environment the facts are read for: this process's own unless another is named.
    run_in = None if environment is None else dict(environment)
    problems: list[str] = []
    config = _config_home(values)
    state, list_path, hand_list = read_list(config, problems)
    if state == LIST_ABSENT:
        return {"schema": FACTS_SCHEMA, "list": state, "list_path": list_path, "account": None, "home": None,
                "host": None, "emails": [], "repositories": [], "servers": [], "hand_list": None, "problems": []}
    # The account and its home as the system records them: a caller's own $HOME (a test's, a sandbox's) is where
    # the configuration is read, never a term.
    try:
        entry = pwd.getpwuid(os.getuid())
        account, account_home = entry.pw_name, entry.pw_dir
    except KeyError:
        account = account_home = None
    home = values.get("HOME", "") or None
    emails: list[str] = []
    try:
        completed = subprocess.run(["git", "config", "--global", "--get-all", "user.email"],
                                   stdin=subprocess.DEVNULL, capture_output=True, timeout=30, check=False, env=run_in)
        if completed.returncode == 0:
            emails = [line.strip() for line in completed.stdout.decode("utf-8", "replace").splitlines()
                      if line.strip()]
        elif completed.returncode != 1:  # 1: no address is set
            problems.append("git config --global user.email failed: "
                            f"{completed.stderr.decode('utf-8', 'replace').strip()[:300]}")
    except (OSError, subprocess.TimeoutExpired) as error:
        problems.append(f"git config --global user.email did not answer: {error}")
    repositories = []
    if home and os.path.isabs(home):
        listed = _read_json(Path(home) / REPOSITORIES_FILE, "the asset repository list", problems)
        entries = listed.get("repositories") if isinstance(listed, dict) else None
        if listed is not None and not isinstance(entries, list):
            problems.append("the asset repository list names no repositories list")
            entries = []
        for entry in entries or []:
            if not isinstance(entry, dict) or not isinstance(entry.get("name"), str):
                continue
            clone = Path(home) / CLONES_DIRECTORY / entry["name"]
            try:
                apps = sorted(child.name for child in clone.iterdir() if (child / APP_MANIFEST).is_file())
            except OSError:
                apps = []
            repositories.append({"name": entry["name"], "url": entry.get("url") if isinstance(entry.get("url"), str)
                                 else None, "apps": apps})
    servers = []
    if config is not None:
        listed = _read_json(config / SERVERS_FILE, "the Gate Runner Server list", problems)
        for entry in (listed.get("servers") if isinstance(listed, dict) else None) or []:
            if isinstance(entry, dict) and isinstance(entry.get("alias"), str) and entry["alias"]:
                servers.append(_resolved(entry["alias"], problems, run_in))
    return {"schema": FACTS_SCHEMA, "list": state, "list_path": list_path, "account": account, "home": account_home,
            "host": socket.gethostname(), "emails": emails, "repositories": repositories, "servers": servers,
            "hand_list": hand_list, "problems": problems}


def handed_facts(path: str) -> dict:
    """The facts a host handed in the file at `path`."""
    problems: list[str] = []
    document = _read_json(Path(path), "the facts the host handed", problems)
    if problems:
        raise FactsError(problems[0])
    if document is None:
        raise FactsError(f"the facts the host handed ({path}) do not exist")
    if not isinstance(document, dict) or document.get("schema") != FACTS_SCHEMA:
        raise FactsError(f"the facts the host handed ({path}) are not of schema {FACTS_SCHEMA}")
    return document


def gather(environment: Mapping[str, str] | None = None) -> dict:
    """The facts this check decides by, with where they came from (`source`)."""
    values = os.environ if environment is None else environment
    handed = values.get(ENVIRONMENT, "")
    if handed:
        try:
            facts = handed_facts(handed)
        except FactsError as error:
            # Whether the owner keeps a list is unknown, so the check stays on and fails rather than go off.
            return {"schema": FACTS_SCHEMA, "source": "handed", "list": LIST_UNUSABLE, "problems": [str(error)]}
        return {**facts, "source": "handed"}
    return {**own_facts(values), "source": "own"}


def _strings(value: object) -> list[str]:
    return [item for item in value if isinstance(item, str) and item] if isinstance(value, list) else []


def list_state(facts: Mapping[str, object]) -> str:
    """Whether the owner's list is absent, read or unusable, as `facts` record it. Facts of a host that records
    no state tell by what it read: a list, or any problem, keeps the check on."""
    state = facts.get("list")
    if state in LIST_STATES:
        return str(state)
    if facts.get("hand_list") is not None:
        return LIST_READ
    return LIST_UNUSABLE if _strings(facts.get("problems")) or state is not None else LIST_ABSENT


def list_path(facts: Mapping[str, object]) -> str:
    """The owner's list as the facts name it, or its usual place."""
    path = facts.get("list_path")
    return path if isinstance(path, str) and path else LIST_PLACE


def _listed(hand_list: object, where_list: str, problems: list[str]) -> tuple[list[dict], dict[str, dict]]:
    """The owner's terms and derived exceptions; whatever cannot be used adds a problem naming `where_list`."""
    if not isinstance(hand_list, dict) or hand_list.get("schema") != LIST_SCHEMA:
        problems.append(f"{where_list} is not of schema {LIST_SCHEMA}")
        return [], {}
    unknown = sorted(set(hand_list) - {"schema", "terms", "derived_exceptions"})
    if unknown:
        problems.append(f"{where_list} holds unknown keys: {', '.join(unknown)}")
    terms: list[dict] = []
    for number, entry in enumerate(hand_list.get("terms") or [], 1):
        where = f"{where_list}, entry {number} of terms"
        if not isinstance(entry, dict):
            problems.append(f"{where} is no object")
            continue
        unknown = sorted(set(entry) - {"terms", "reason", "allowed_in", "match"})
        reason, match = entry.get("reason"), entry.get("match", "text")
        named = _strings(entry.get("terms"))
        if unknown:
            problems.append(f"{where} holds unknown keys: {', '.join(unknown)}")
        if not named or len(named) != len(entry.get("terms") or []):
            problems.append(f"{where} names no terms, or one that is no text")
        if not isinstance(reason, str) or not reason.strip():
            problems.append(f"{where} gives no reason")
        if match not in MATCHES:
            problems.append(f"{where} matches by {match!r}, not one of {', '.join(MATCHES)}")
        allowed = entry.get("allowed_in", [])
        if not isinstance(allowed, list) or len(_strings(allowed)) != len(allowed):
            problems.append(f"{where} has an allowed_in that is no list of paths")
            allowed = []
        for term in named:
            if len(term) < MIN_TERM:
                problems.append(f"{where}: {term!r} is shorter than {MIN_TERM} characters and would match almost "
                                "everywhere")
                continue
            terms.append({"term": term, "match": match if match in MATCHES else "text",
                          "reason": reason if isinstance(reason, str) else "", "allowed_in": allowed,
                          "origin": "listed"})
    exceptions: dict[str, dict] = {}
    for number, entry in enumerate(hand_list.get("derived_exceptions") or [], 1):
        where = f"{where_list}, entry {number} of derived_exceptions"
        if not isinstance(entry, dict) or not isinstance(entry.get("term"), str) or not entry["term"]:
            problems.append(f"{where} names no term")
            continue
        unknown = sorted(set(entry) - {"term", "match", "allowed_in", "reason"})
        if unknown:
            problems.append(f"{where} holds unknown keys: {', '.join(unknown)}")
        if entry.get("match", "text") not in (*MATCHES, "off"):
            problems.append(f"{where} matches by {entry.get('match')!r}, not one of {', '.join(MATCHES)} or off")
            continue
        allowed = entry.get("allowed_in", [])
        if not isinstance(allowed, list) or len(_strings(allowed)) != len(allowed):
            problems.append(f"{where} has an allowed_in that is no list of paths")
            continue
        exceptions[entry["term"].lower()] = entry
    return terms, exceptions


def _refused(value: str, terms: Iterable[Mapping[str, object]]) -> bool:
    """Whether any of `terms` finds `value`."""
    text = value.encode("utf-8").lower()
    return any(next(iter(_positions(text, str(term["term"]).encode("utf-8").lower(), term["match"] == "word")),
                    None) is not None for term in terms)


def examples(terms: Iterable[Mapping[str, object]]) -> dict[str, str]:
    """The invented value the advice offers of each kind: the first that none of `terms` refuses."""
    terms = list(terms)
    return {kind: next((value for value in values if not _refused(value, terms)), values[-1])
            for kind, values in EXAMPLES.items()}


def rule_of(terms: Iterable[Mapping[str, object]]) -> str:
    """The rule every finding ends with, its examples ones `terms` do not refuse."""
    return _RULE.format(**examples(terms))


def way_out(term: str, path: str) -> str:
    """How the owner switches off a derived term that names nothing private: the exact entry to add."""
    entry = json.dumps({"term": term, "match": "off", "reason": "not a private detail of this computer"},
                       ensure_ascii=False)
    return f"; if {term!r} is no private detail of yours, add {entry} to \"derived_exceptions\" in {path}"


def terms_of(facts: Mapping[str, object]) -> tuple[list[dict], list[str]]:
    """The terms `facts` give, longest first, and the problems with the facts themselves. Without the owner's list
    the check is off: no term and no problem."""
    state = list_state(facts)
    if state == LIST_ABSENT:
        return [], []
    path = list_path(facts)
    problems = list(_strings(facts.get("problems")))
    if facts.get("list") not in (None, *LIST_STATES):
        problems.append(f"the facts name the owner's list {facts.get('list')!r}, not one of {', '.join(LIST_STATES)}")
    elif state == LIST_UNUSABLE and not problems:
        problems.append(f"the owner's list ({path}) cannot be used")
    derived: list[tuple[str, str, str]] = []  # (term, match, kind)
    account, home = facts.get("account"), facts.get("home")
    if isinstance(home, str) and len(Path(home).parts) > 2:
        derived.append((home.rstrip("/"), "word", "home"))
    if isinstance(account, str) and account:
        derived.extend((f"{top}/{account}", "word", "mount") for top in ("/home", "/media", "/run/media"))
    host = facts.get("host")
    if isinstance(host, str) and host.lower() not in COMMON_HOSTS:
        derived.append((host, "word", "host"))
    derived.extend((email, "text", "email") for email in _strings(facts.get("emails")))
    for repository in facts.get("repositories") or []:
        if not isinstance(repository, dict):
            continue
        if isinstance(repository.get("name"), str):
            derived.append((repository["name"], "word", "repository"))
        if isinstance(repository.get("url"), str):
            derived.append((repository["url"].rstrip("/").removesuffix(".git"), "text", "url"))
        derived.extend((app, "word", "app") for app in _strings(repository.get("apps"))
                       if "-" in app or any(character.isdigit() for character in app))
    for server in facts.get("servers") or []:
        if not isinstance(server, dict) or not isinstance(server.get("alias"), str):
            continue
        alias, host_name, user = server["alias"], server.get("host_name"), server.get("user")
        derived.append((alias, "word", "server"))
        if isinstance(host_name, str) and host_name.lower() not in COMMON_HOSTS:
            derived.append((host_name, "word", "server"))
        if isinstance(user, str) and user:
            derived.append((f"{user}@{alias}", "text", "server"))
            if isinstance(host_name, str) and host_name:
                derived.append((f"{user}@{host_name}", "text", "server"))
    # An unusable list's problem is in the facts already; its terms are unknown.
    listed, exceptions = ((([], {}) if state == LIST_UNUSABLE else
                           _listed(facts.get("hand_list"), f"the owner's list ({path})", problems)))
    terms: dict[str, dict] = {}
    kinds: dict[str, str] = {}
    for term, match, kind in derived:
        if len(term) < MIN_TERM:
            continue
        exception = exceptions.get(term.lower(), {})
        match = exception.get("match", match)
        if match == "off":
            continue
        if term.lower() not in terms:
            kinds[term.lower()] = kind
            terms[term.lower()] = {"term": term, "match": match, "reason": "",
                                   "allowed_in": list(exception.get("allowed_in", [])), "origin": "derived"}
    for entry in listed:
        known = terms.get(entry["term"].lower())
        if known is None or (known["match"] == "word" and entry["match"] == "text"):
            terms[entry["term"].lower()] = entry
    # The advice of a derived term names examples none of the terms refuses, and the way to switch it off.
    offered = examples(terms.values())
    for key, entry in terms.items():
        if entry["origin"] == "derived":
            entry["reason"] = _REASONS[kinds[key]].format(**offered) + way_out(entry["term"], path)
    return sorted(terms.values(), key=lambda entry: (-len(entry["term"]), entry["term"].lower())), problems


def summary(terms: list[dict], problems: list[str], facts: Mapping[str, object], commit_ids: str = "") -> str:
    """The line every run prints about what it checked, or that it is off and how to turn it on. `commit_ids` says
    what the commit-id rule did."""
    whence = ("handed by the Mutator or the Merge Manager" if facts.get("source") == "handed"
              else "read from this account's configuration")
    if list_state(facts) == LIST_ABSENT:
        return (f"Private terms: off, since the list {list_path(facts)} does not exist ({whence}); to check "
                f"this tree for this computer's private details and for commit ids, create it holding {SMALLEST_LIST} "
                "(scripts/private_terms_check.py).")
    listed = sum(1 for term in terms if term["origin"] == "listed")
    trouble = f"; {len(problems)} problem(s) with the terms themselves" if problems else ""
    return (f"Private terms: {len(terms)} checked, {len(terms) - listed} derived and {listed} from the list, "
            f"{whence}{trouble}.{' ' if commit_ids else ''}{commit_ids}")


def scanned(paths: Iterable[str]) -> list[str]:
    """Every file of the working tree, vendored `third-party/` material included, but the composed asset
    repositories' and Notepad's spelling dictionary, whose ordinary words a repository may be named after."""
    return [path for path in paths if not path.startswith((COMPOSED, DICTIONARY))]


def _allowed(path: str, globs: Iterable[str]) -> bool:
    return any(fnmatch.fnmatchcase(path, glob) for glob in globs)


def _word(byte: int) -> bool:
    return chr(byte).isascii() and (chr(byte).isalnum() or byte == ord("_"))


def _positions(text: bytes, term: bytes, word: bool) -> Iterable[int]:
    """Where `term` stands in `text`, both lowered alike; a `word` term not inside a longer name."""
    start = text.find(term)
    while start >= 0:
        end = start + len(term)
        if not word or ((start == 0 or not _word(text[start - 1])) and (end == len(text) or not _word(text[end]))):
            yield start
        start = text.find(term, start + 1)


def findings(path: str, content: bytes, terms: list, rule: str) -> list[tuple[str, str]]:
    """Each term of `terms` ([term, match, reason, allowed_in] each) that `path` or its content names, with the
    places it names it, and `rule`. ASCII letters match whatever their case; `bytes.find` over the lowered content
    keeps a scan of the whole tree to seconds."""
    lowered_path = path.encode("utf-8", "surrogateescape").lower()
    lowered = content.lower()
    binary = b"\0" in content
    results = []
    for term, match, reason, allowed in terms:
        if _allowed(path, allowed):
            continue
        needle = term.encode("utf-8").lower()
        where = ["its path"] if next(iter(_positions(lowered_path, needle, match == "word")), None) is not None else []
        for position in _positions(lowered, needle, match == "word"):
            if len(where) > MAX_PLACES:
                break
            where.append(f"byte {position}" if binary else f"line {content.count(b'\n', 0, position) + 1}")
        if where:
            shown = ", ".join(where[:MAX_PLACES]) + (", …" if len(where) > MAX_PLACES else "")
            results.append((f"{path} ({shown}) names {term!r}: {reason}", rule))
    return results


def term_problems(problems: Iterable[str]) -> list[str]:
    """The problems with the terms themselves, as the check reports them: facts that could not be read, an owner's
    list that cannot be used. Each names its own source (only the list's name the list's path). The check fails
    rather than pass on fewer terms than the owner set."""
    return [f"{problem} — the private terms could not all be read, so the tree was not checked against all of them; "
            "repair the file or configuration named (scripts/private_terms_check.py)" for problem in problems]


def listed_files(root: Path) -> list[str]:
    """The working tree's files as the tree check reads them: tracked and untracked, but not ignored."""
    completed = subprocess.run(["git", "-C", os.fspath(root), "ls-files", "-z", "--cached", "--others",
                                "--exclude-standard"], stdin=subprocess.DEVNULL, capture_output=True, check=True)
    return sorted(set(path for path in completed.stdout.decode("utf-8", "surrogateescape").split("\0") if path))


def _content(root: Path, path: str) -> bytes | None:
    """A file's bytes, a link's own target, or None for what is neither (gone, a directory)."""
    full = root / path
    try:
        if full.is_symlink():
            return os.readlink(full).encode("utf-8", "surrogateescape")
        if not full.is_file():
            return None
        return full.read_bytes()
    except OSError:
        return None


def _git(root: Path, arguments: list[str], request: str, environment: Mapping[str, str] | None) -> tuple[str, str]:
    """What a Git command that looks up objects wrote to its standard output and error. It fetches nothing and reads
    no replacement objects."""
    values = {**(os.environ if environment is None else environment), "GIT_NO_LAZY_FETCH": "1",
              "GIT_NO_REPLACE_OBJECTS": "1", "LC_ALL": "C"}
    try:
        completed = subprocess.run(["git", "-C", os.fspath(root), *arguments], input=request.encode("ascii"),
                                   capture_output=True, timeout=120, check=False, env=values)
    except (OSError, subprocess.TimeoutExpired) as error:
        raise ObjectsError(f"git {arguments[0]} did not answer: {error}") from error
    said = completed.stderr.decode("utf-8", "replace")
    if completed.returncode != 0:
        raise ObjectsError(f"git {arguments[0]} failed: {said.strip()[:300] or f'exit {completed.returncode}'}")
    return completed.stdout.decode("utf-8", "replace"), said


def commits_named(root: Path, tokens: Iterable[str], environment: Mapping[str, str] | None = None) -> set[str]:
    """Which of `tokens` (lower case) name a commit of `root`'s repository, all looked up in one call. `ObjectsError`
    when its objects cannot be read: `HEAD` goes first as the proof that they can, since Git calls every token of a
    repository it cannot read merely missing. A token that abbreviates several objects Git also calls missing and
    names on its standard error; those few (`--disambiguate`) are decided by the objects they abbreviate."""
    ordered = sorted(tokens)
    request = "".join(f"{token}^{{commit}}\n" for token in ("HEAD", *ordered))
    written, said = _git(root, ["cat-file", "--buffer", "--batch-check=%(objectname) %(objecttype)"], request,
                         environment)
    answers = written.splitlines()
    if len(answers) != len(ordered) + 1:
        raise ObjectsError(f"git cat-file answered {len(answers)} of {len(ordered) + 1} lookups")
    if not answers[0].endswith(" commit"):
        raise ObjectsError("HEAD names no commit that can be read")
    # What Git says of a token that abbreviates several objects, or one of another kind, is no trouble reading.
    trouble = [line for line in said.splitlines() if line.startswith(("error:", "fatal:"))
               and "is ambiguous" not in line and "expected commit type" not in line]
    if trouble:
        raise ObjectsError(f"git cat-file: {trouble[0][:300]}")
    # A tag's id resolves to the commit it names, which the token then does not abbreviate.
    found = {token for token, answer in zip(ordered, answers[1:])
             if answer.endswith(" commit") and answer.startswith(token)}
    ambiguous = set(_AMBIGUOUS.findall(said)) & set(ordered)
    abbreviated = {token: _git(root, ["rev-parse", f"--disambiguate={token}"], "", environment)[0].split()
                   for token in sorted(ambiguous)}
    if abbreviated:
        commits = commits_named(root, set().union(*abbreviated.values()), environment)
        found |= {token for token, named in abbreviated.items() if not commits.isdisjoint(named)}
    return found


def commit_id_findings(root: Path, paths: Iterable[str],
                       environment: Mapping[str, str] | None = None) -> tuple[list[str], str]:
    """Every commit id a comment, docstring or Markdown document of `paths` names, and what the summary says of the
    rule. Tokens are first looked up whatever they stand in, so only files that hold a commit id need parsing."""
    held: dict[str, tuple[bytes, set[str]]] = {}
    for path in dated_comment_check.scanned(paths):
        content = _content(root, path)
        tokens = {token.decode("ascii").lower() for token in _HEX_TOKEN_BYTES.findall(content or b"")}
        if tokens:
            held[path] = (content, tokens)
    looked_up = set().union(*(tokens for _, tokens in held.values()))
    try:
        commits = commits_named(root, looked_up, environment)
    except ObjectsError as error:
        return ([f"the repository's objects cannot be read, so no comment or document was checked for commit ids: "
                 f"{error}; make the repository of this checkout readable where the check runs "
                 "(scripts/private_terms_check.py)"],
                "Commit ids: not checked, since the repository's objects cannot be read.")
    found, refused = [], 0
    for path, (content, tokens) in held.items():
        if not tokens & commits:
            continue
        try:
            read = dated_comment_check.comments(path, content.decode("utf-8"), code=True)
        except (SyntaxError, ValueError, tokenize.TokenError) as error:
            found.append(f"{path}: cannot be read, so its comments were not checked for commit ids: {error}")
            continue
        for number, text in read:
            for token in dict.fromkeys(_HEX_TOKEN.findall(text)):
                if token.lower() in commits:
                    refused += 1
                    found.append(f"{path}:{number}: `{token}` is a commit id of this repository; say what the code "
                                 f"does and why, without the id — {COMMIT_ID_RULE}")
    noun = "token" if len(looked_up) == 1 else "tokens"
    return found, (f"Commit ids: {len(looked_up)} hexadecimal {noun} of the source files and documents looked up, "
                   f"{len(commits)} resolved to commits, {refused} refused in comments or prose.")


def check(root: Path, environment: Mapping[str, str] | None = None,
          files: Iterable[str] | None = None) -> tuple[list[str], str]:
    """Every problem of the working tree at `root` and the summary line: the terms its files and paths name, then
    the problems with the terms themselves."""
    facts = gather(environment)
    terms, problems = terms_of(facts)
    found, commit_ids = [], ""
    paths = [] if list_state(facts) == LIST_ABSENT else listed_files(root) if files is None else list(files)
    if list_state(facts) != LIST_ABSENT:
        found, commit_ids = commit_id_findings(root, paths, environment)
    if terms:
        settled = [[term["term"], term["match"], term["reason"], term["allowed_in"]] for term in terms]
        rule = rule_of(terms)
        for path in scanned(paths):
            content = _content(root, path)
            if content is not None:
                found.extend(f"{finding} — {said}" for finding, said in findings(path, content, settled, rule))
    return found + term_problems(problems), summary(terms, problems, facts, commit_ids)


def main(arguments: list[str] | None = None) -> int:
    import argparse
    parser = argparse.ArgumentParser(description="Refuse private details of this computer in the working tree.")
    parser.add_argument("--root", type=Path, default=Path.cwd())
    options = parser.parse_args(arguments)
    problems, line = check(options.root)
    print(line, flush=True)
    if not problems:
        return 0
    print(f"Private terms: {len(problems)} problem(s) in the working tree:")
    for problem in problems:
        print(f"  - {problem}")
    return 1


if __name__ == "__main__":
    raise SystemExit(main())
