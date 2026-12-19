r"""No credential, no retired word and no lead to a maintainer's feature in the tree: a `make tree-check` rule.

`make tree-check`, which runs first in every gate, the Flake Gate and the flake hunt, runs this check
(`scripts/test_jobs.py check`) once over the whole tree beside the file-by-file rules, since it reads nearly every
file. `tests/vm/test_forbidden_text_check.py` tests it and holds the repository to it.

What it refuses
===============

In every file it reads:

* Text shaped like a real credential (`CREDENTIALS`), in its provider's real format and length: Anthropic keys
  (`sk-ant-api03-` and 80 or more characters), OpenAI keys (`sk-proj-`, `sk-svcacct-`, `sk-admin-` and 40 or more,
  or `sk-` and exactly 48 letters and digits), GitHub tokens (`ghp_`, `gho_`, `ghs_`, `ghu_`, `ghr_` and 36 or more;
  `github_pat_` and 22, `_`, 59), AWS access key ids (`AKIA` or `ASIA` and 16), Google API keys (`AIza` and 35),
  Google access tokens (`ya29.` and 40 or more), Google refresh tokens (`1//` and 40 or more), Cursor API keys
  (`crsr_` and 64), Slack tokens (`xoxb-`, `xoxp-`, `xoxa-`, `xoxr-`, `xoxs-` and dash-separated parts ending in 20
  or more), Hugging Face tokens (`hf_` and 34), npm tokens (`npm_` and 36), JSON Web Tokens (`eyJ….eyJ….…`, which
  also catches GitHub's `ghs_<id>_<JWT>` and Codex sign-in tokens), private-key headers (`-----BEGIN … PRIVATE
  KEY-----`: RSA, EC, DSA, OPENSSH, ENCRYPTED, PGP), and the opening of an OpenSSH private key's base64 body. The
  word boundary applies only where ordinary words or base64 collide (`_WHOLE_WORDS`: OpenAI keys and Google refresh
  tokens), and a preceding escape (`\n`, `\t`, `\r`, `\xNN`, `\uNNNN`, terminal `[…m`, `%NN`) still ends a word so
  escaped tokens are caught; every other kind counts wherever it occurs. The repository is published, so a committed
  credential is leaked for good. Short placeholders such as `ghp_secret0123456789` are not real-shaped and pass. A
  refusal names the kind of credential and its prefix, never the value, so the gate's log does not repeat it.
* The word canal in any case, alone or as a part of an identifier (`side_canal`, `canalVRuntime`, `CANALS`), but not
  inside another word (Guadalcanal, canalize): the scheduling queues are queues.
* High Prio in any case and spelling (`HighPrio`, `high_prio`, `High-Prio`), but not High Priority: the first class
  of chats is Priority.
* Stand as the name of a saved copy of one complete SeedDesk build, which is a saved build (the one in use is the
  loaded build): after saved, loaded, selected, pinned, recorded, booted or ready (`saved stand`, `loaded_stand`,
  `ready-stand`); the helper and commands (`seeddesk-stand`, `load-stand`, `verify-stand`, `--stand-controller-v1`);
  identifiers and files built on it (`stand_id`, `stand_dir`, `stand.json`, `.stand-meta.json`, `StandRecord`,
  `SavedStands`, `SAVED_STANDS`, `STAND_CLI`, `root/stands`, `host_stands`); and the noun before helper, metadata,
  switch, pin, activation, CLI, controller, load or recording. The verb (a window stands on a screen, a picture as
  it stands, `card_stands`) and stand-in (`stand_in`, `StandIn`) are ordinary English and stay.
* Past decisions about SeedDesk told as "the person's": `person-approved` and `by the person's` followed by
  `decision`, `request`, `rule` or `invitation` (in any case, with any whitespace between words). Tell a past
  decision about SeedDesk as its maintainer's; "the person" is whoever uses this copy.

In `AGENTS.md` and the guides directly in `docs/agents/` (`GENERAL_GUIDES`), the Harness wishlist: only agents started
in Maintainer Mode may be led to it, by instructions that name `docs/agents/wishlist.md`, the one guide about it.

What it leaves alone
====================

Third-party material (any path with a `third-party` folder), which SeedDesk does not write, and files that hold no
text (`BINARY`, by their name's ending; `.footage` files are text and are scanned). The retired words (not
credentials) are not looked for in this rule's own two files, which have to spell them, or below `app-repositories/`
(composed asset repositories, whose words are not SeedDesk's; credentials there are still refused). Canal is not
looked for in the translation catalogs of languages where it is the ordinary word for a channel, or in app manifests
holding translations (`FOREIGN`: Spanish, French, Italian and Brazilian Portuguese catalogs by name, and
`seeddesk-app.toml`).

A few named lines (`TRANSITION`) keep an old name something older still uses: the queue's old field name, which
services, clients and Mutators still running older code read and write ("Renamed queue fields" in
`docs/agents/reference/GATE_RESOURCE_SCHEDULING.md`). That section says when its lines can go. A listed line its file no longer holds must leave the list too, so it only shrinks; a listed file that
is gone must leave it as well, which the rule's own test holds the repository to.

What to do instead
==================

Never commit a credential: remove it, and if it was ever real, revoke it with its provider. A deliberate fake for a
test is built from parts where it is used (`"ghp_" + "x" * 36`), so no file holds a real-shaped value.

Write queue (Main queue, Side queue, `side_queue`, `queue_fairness`), Priority (Priority chat, a Priority Release
Gate run, `StandingClass::Priority`) and saved build (a saved build, the loaded build, `saved_build_id`,
`SavedBuildRecord`, `seeddesk-saved-build`, `make load-build`). Ordinary English such as `high_priority` stays. A waterway is a waterway; a
translation catalog in another language where canal is an ordinary word joins `FOREIGN`.

What it cannot see
==================

A credential in a provider's format not listed here or split across lines, a word in a file that is not UTF-8 text,
a retired word spelled apart (`can` `al`, `Prio` alone), and stand as a saved build's name without one of the
qualifiers above ("the stand", "load a stand"), which reads the same as the verb.
"""

from __future__ import annotations

from pathlib import Path
import re
from typing import Iterable, Mapping

from tree_check_rule import TreeCheckRule

#: Text shaped like a real credential, each as (what it looks like, its pattern). Each pattern's `prefix` group is
#: the part a refusal may show; the rest of the match is never repeated. Kinds in `_WHOLE_WORDS` count only where no
#: letter, digit or underscore comes before them (`_continues_a_word`, treating preceding escapes as word boundaries);
#: all other kinds count wherever they occur. The patterns start with their literal prefix rather than a lookbehind,
#: so the regular expression engine skips ahead to it.
CREDENTIALS = tuple((kind, re.compile(pattern)) for kind, pattern in (
    ("an Anthropic API key", rb"(?P<prefix>sk-ant-[a-z]{3,5}[0-9]{2}-)[A-Za-z0-9_-]{80,}"),
    ("an OpenAI API key", rb"(?P<prefix>sk-(?:proj|svcacct|admin|None)-)[A-Za-z0-9_-]{40,}"),
    ("an OpenAI API key", rb"(?P<prefix>sk-)[A-Za-z0-9]{48}(?![A-Za-z0-9_-])"),
    ("a GitHub token", rb"(?P<prefix>gh[pousr]_)[A-Za-z0-9]{36,255}(?![A-Za-z0-9_])"),
    ("a GitHub token", rb"(?P<prefix>github_pat_)[A-Za-z0-9]{22}_[A-Za-z0-9]{59}(?![A-Za-z0-9_])"),
    ("an AWS access key id", rb"(?P<prefix>A[KS]IA)[A-Z0-9]{16}(?![A-Za-z0-9])"),
    ("a Google API key", rb"(?P<prefix>AIza)[A-Za-z0-9_-]{35}(?![A-Za-z0-9_-])"),
    ("a Google access token", rb"(?P<prefix>ya29\.)[A-Za-z0-9_-]{40,}"),
    ("a Google refresh token", rb"(?P<prefix>1//)[A-Za-z0-9_-]{40,}"),
    ("a Cursor API key", rb"(?P<prefix>crsr_)[A-Za-z0-9]{64}(?![A-Za-z0-9_])"),
    ("a Slack token", rb"(?P<prefix>xox[abprs]-)(?:[A-Za-z0-9]+-)+[A-Za-z0-9]{20,}"),
    ("a Hugging Face token", rb"(?P<prefix>hf_)[A-Za-z0-9]{34}(?![A-Za-z0-9_])"),
    ("an npm token", rb"(?P<prefix>npm_)[A-Za-z0-9]{36}(?![A-Za-z0-9_])"),
    ("a JSON Web Token", rb"(?P<prefix>eyJ)[A-Za-z0-9_-]{17,}\.eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{20,}"),
    ("a private key", rb"(?P<prefix>-----BEGIN (?:[A-Z0-9]+ )*PRIVATE KEY(?: BLOCK)?-----)"),
    ("a private key", rb"(?P<prefix>b3BlbnNzaC1r[Z]XktdjE)"),
))

#: Credential kinds that need a word boundary because their prefix can end ordinary names (`task-`, `disk-`) or
#: appear inside base64 (`1//`).
_WHOLE_WORDS = frozenset({"an OpenAI API key", "a Google refresh token"})

#: The bytes a whole-word credential's match may not follow unless they end an escape.
_WORD_BYTES = frozenset(b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789_")

#: Escapes that end a word even though their last byte is a letter or digit (`\n`, `\t`, `\r`, `\x0a`, `\u000a`,
#: terminal colour codes `[31m`/`[0m`, URL percent escapes `%0A`).
_ESCAPE = re.compile(rb"(?:\\(?:[nrt]|x[0-9A-Fa-f]{2}|u[0-9A-Fa-f]{4})|\[[0-9;]*m|%[0-9A-Fa-f]{2})\Z")

#: What a refusal of a credential says.
CREDENTIAL_RULE = ("this looks like a real credential, and a credential must never be committed: remove it, and "
                   "revoke it with its provider if it ever was real; for a deliberate fake, build the value from "
                   "parts where it is used (\"ghp_\" + \"x\" * 36), so no file holds a real-shaped value")

#: Translation catalogs in languages where canal is the ordinary word for a channel (`locale.es.json`,
#: `service_fr.json`, `camera-it.json`, `pt_BR.json`), and app manifests holding translations (`seeddesk-app.toml`).
FOREIGN = re.compile(r"(^|[/._-])(es|fr|it|pt_BR)\.json$|(^|/)seeddesk-app\.toml$")

#: The retired words, each as (pattern, what replaces it, the paths where it is an ordinary word).
WORDS = (
    (re.compile(r"(?<![A-Za-z])canals?(?![a-z])|Canals?(?![a-z])|(?<![A-Z])CANALS?(?![A-Z])"),
     "the scheduling queues are queues: write queue (Main queue, Side queue, side_queue, queue_fairness); "
     "write waterway for a real one; a translation catalog in a language where canal is an ordinary word is read "
     "without it when named for its language (locale.es.json, service_fr.json, camera-it.json, pt_BR.json), and "
     "another such language joins FOREIGN in scripts/forbidden_text_check.py; where it is an ordinary English word, "
     "add the file's path to FOREIGN",
     FOREIGN),
    (re.compile(r"high[\s_-]*prio(?!rit)", re.IGNORECASE),
     "the first class is Priority: write Priority (a Priority chat, StandingClass::Priority)",
     None),
    (re.compile(
        r"(?<![A-Za-z])(?i:saved|loaded|selected|pinned|recorded|booted|ready)[ _-]stands?(?![a-z]|[-_ ]?ins?(?![a-z]))"
        r"|(?i:seeddesk-stand|load-stand|verify-stand|stand-controller|stand-meta)(?![a-z])"
        r"|(?<![A-Za-z])(?i:stands?)[_-](?:id|ids|dir|dirs|meta|record|json|cli|controller|entry|recorder|artifact|root)"
        r"(?![a-z])"
        r"|(?<![A-Za-z])stands?\.(?:json|rs)\b"
        r"|(?<![A-Za-z])Stands?(?:Record|Meta|Entry|Controller|Cli)"
        r"|(?:Saved|Loaded)Stands?(?![a-z])"
        r"|(?<![A-Z])(?:SAVED|LOADED|ACCOUNT)_STANDS?(?![A-Z])|(?<![A-Z])STANDS?_(?:CLI|JSON|META|RECORDER|ID)(?![A-Z])"
        r"|(?<![A-Za-z])stand (?:helper|metadata|switch|pins?|activation|CLI|controller|loads?|recording|recorder)\b"
        r"|root/stands\b|host_stands|test_root_stands"),
     "a saved copy of a SeedDesk build is a saved build, and the one in use the loaded build: write saved build "
     "(saved_build_id, SavedBuildRecord, seeddesk-saved-build, make load-build) or loaded build; where stand is an "
     "ordinary word (a monitor's stand_id), name the file's path in place of None in this entry of WORDS in "
     "scripts/forbidden_text_check.py",
     None),
    (re.compile(r"\bperson-approved\b|\bby\s+the\s+person's\s+(?:decision|request|rule|invitation)\b", re.IGNORECASE),
     "tell a past decision about SeedDesk as its maintainer's (\"SeedDesk's maintainer\" or \"the maintainer\"); "
     "\"the person\" is whoever uses this copy",
     None),
)

#: What every agent reads or is routed to, whatever mode it was started in: all but the wishlist's own guide.
GENERAL_GUIDES = re.compile(r"^(AGENTS\.md|docs/agents/(?!wishlist\.md$)[^/]+\.md)$")

#: A feature only Maintainer Mode has, and what a general guide that mentions it is told.
WISHLIST = re.compile(r"wish[\s_-]?list", re.IGNORECASE)
WISHLIST_RULE = ("agents outside Maintainer Mode must not be led to the Harness wishlist: write it in "
                 "docs/agents/wishlist.md, which only agents started in that mode are told to read")

#: A quick look for the abbreviated class in a file's lowercase bytes, before its text is read.
_ABBREVIATED = re.compile(rb"high[\s_-]*prio(?!rit)")

#: Paths the rule does not read at all: third-party material.
LEFT_ALONE = (
    re.compile(r"(^|/)third-party/"),
)

#: Paths where the retired words (not credentials) are not looked for: the rule's own files and composed asset
#: repositories, whose words are not SeedDesk's.
WORDS_LEFT_ALONE = (
    re.compile(r"^scripts/forbidden_text_check\.py$"),
    re.compile(r"^tests/vm/test_forbidden_text_check\.py$"),
    re.compile(r"^app-repositories/"),
)

#: Files that hold no text, by their name's ending: images, fonts, sounds, archives, keys, models and other data.
BINARY = re.compile(r"\.(argb|bin|bmp|der|flac|gif|gz|ico|img|iso|jpe?g|mp3|mp4|o|ogg|otf|p12|pdf|png|pyc|"
                    r"qcow2|rten|so|tar|ttf|wav|webm|webp|woff2?|xz|zip|zst)$", re.IGNORECASE)

#: The lines that still spell an old name something older uses, by file, each as its text without the indentation:
#: the queue field of a service, client or Mutator running older code ("Renamed queue fields" in
#: docs/agents/reference/GATE_RESOURCE_SCHEDULING.md). That section says when they can go; the list only shrinks.
TRANSITION: dict[str, tuple[str, ...]] = {
    "crates/seeddesk-workflow/src/sdscheduler_ipc.rs": (
        'pub const LEGACY_QUEUE_FIELD: &str = "canal";',
    ),
    "docs/agents/reference/GATE_RESOURCE_SCHEDULING.md": (
        "Before the rename the queues were called canals: requests, replies and",
        "standing files named a request's queue `canal` (status: `canals`,",
        "`canalCpu`). Until nothing older is left, both names travel, so no request,",
    ),
    "scripts/sdscheduler_client.py": (
        'LEGACY_QUEUE_FIELD = "canal"',
    ),
    "sdscheduler/src/service.hpp": (
        'inline constexpr const char* kLegacyQueueField = "canal";',
    ),
}

__all__ = ["BINARY", "CREDENTIALS", "CREDENTIAL_RULE", "FOREIGN", "GENERAL_GUIDES", "LEFT_ALONE", "TRANSITION",
           "WISHLIST", "WISHLIST_RULE", "WORDS", "WORDS_LEFT_ALONE", "credential_findings", "findings", "gone", "scanned", "stale_findings",
           "tree_findings", "wishlist_findings", "word_findings",
           "working_tree_findings"]


def scanned(paths: Iterable[str]) -> list[str]:
    """Every path the rule reads: all but third-party material and files that hold no text."""
    return [path for path in paths
            if not any(pattern.search(path) for pattern in (*LEFT_ALONE, BINARY))]


def _continues_a_word(content: bytes, start: int) -> bool:
    """Whether `start` continues a word: preceded by a word byte that does not end an escape."""
    return (start > 0 and content[start - 1] in _WORD_BYTES
            and _ESCAPE.search(content[max(0, start - 16):start]) is None)


def credential_findings(path: str, content: bytes) -> list[tuple[str, str]]:
    """Every real-shaped credential in one file, as (finding, what to do), naming its kind and prefix only."""
    found = []
    for kind, pattern in CREDENTIALS:
        whole_word = kind in _WHOLE_WORDS
        for match in pattern.finditer(content):
            if whole_word and _continues_a_word(content, match.start()):
                continue
            number = content.count(b"\n", 0, match.start()) + 1
            prefix = match.group("prefix").decode("ascii")
            shown = prefix if match.end("prefix") == match.end() else f"{prefix}…"
            found.append((f"{path}:{number}: looks like {kind} ({shown})", CREDENTIAL_RULE))
    return found


def word_findings(path: str, content: bytes) -> list[tuple[str, str]]:
    """Every retired word in one file outside its listed transition lines, as (finding, what replaces it)."""
    if any(pattern.search(path) for pattern in WORDS_LEFT_ALONE):
        return []
    lowered = content.lower()
    if (b"canal" not in lowered and b"stand" not in lowered and b"person" not in lowered
            and _ABBREVIATED.search(lowered) is None):
        return []
    try:
        text = content.decode("utf-8")
    except UnicodeDecodeError:
        return []
    listed = TRANSITION.get(path, ())
    found = []
    for pattern, replacement, ordinary_in in WORDS:
        if ordinary_in is not None and ordinary_in.search(path):
            continue
        for match in pattern.finditer(text):
            start = text.rfind("\n", 0, match.start()) + 1
            end = text.find("\n", match.start())
            if text[start:len(text) if end < 0 else end].strip() in listed:
                continue
            number = text.count("\n", 0, match.start()) + 1
            found.append((f"{path}:{number}: {match.group(0)!r}", replacement))
    return found


def wishlist_findings(path: str, content: bytes) -> list[tuple[str, str]]:
    """Every mention of the Harness wishlist in a guide every agent may read, as (finding, where it belongs)."""
    if GENERAL_GUIDES.search(path) is None:
        return []
    text = content.decode("utf-8", "replace")
    return [(f"{path}:{text.count(chr(10), 0, match.start()) + 1}: {match.group(0)!r}", WISHLIST_RULE)
            for match in WISHLIST.finditer(text)]


def findings(path: str, content: bytes) -> list[tuple[str, str]]:
    """Every credential, retired word and misplaced mention in one file, as (finding, what to do instead)."""
    return credential_findings(path, content) + word_findings(path, content) + wishlist_findings(path, content)


def stale_findings(contents: Mapping[str, bytes]) -> list[tuple[str, str, str]]:
    """Every listed transition line its file no longer holds, as (path, finding, rule). A listed file the tree does
    not hold at all says nothing here (a test's own small checkout holds none of them); `gone` names it."""
    stale = []
    for path, lines in sorted(TRANSITION.items()):
        if path not in contents:
            continue
        try:
            held = {line.strip() for line in contents[path].decode("utf-8").splitlines()}
        except UnicodeDecodeError:
            held = set()
        for line in lines:
            if line not in held:
                stale.append((path, f"{path}: no longer holds the transition line {line!r}",
                              "remove it from TRANSITION in scripts/forbidden_text_check.py, so the list only shrinks"))
    return stale


def gone(root: Path) -> list[str]:
    """Every file listed in TRANSITION that the checkout at `root` no longer has: it must leave the list too."""
    return [path for path in sorted(TRANSITION) if not (root / path).is_file()]


_DRIVER = TreeCheckRule(
    scanned, findings=findings, stale_findings=stale_findings, extra_working_paths=lambda path: path in TRANSITION,
    namespace=globals(),
)
tree_findings, working_tree_findings = _DRIVER.tree_entry_points()
