#!/usr/bin/env python3
"""Inventory, validate and maintain explicitly embedded message catalogs.

Discovery recognizes literal Catalog::new(component, include_str!(en),
include_str!(de)) declarations and their literal
.with_translations(&[("tag", include_str!(..)), ..]) lists, where
shared_translation!(include_str!(..)) marks installed catalogs. --pair also
checks an English/German pair supplied explicitly. This checks assets, not
whether every owned UI surface has adopted translation. The owning Rust
Catalog::validate test and real window tests remain required.

English is each catalog's complete source and German its complete reviewed
translation. Another language's catalog may leave messages out; they show in
English. Beside an English catalog, its translation record (the English file
name with the `en` token replaced by `translations`) remembers which English
text each added language's message was translated from, so a message whose
English changed afterwards is outdated:

  --pending TAG       list missing and outdated messages, with their English,
                      German and current translation (--json for a work list)
  --apply TAG FILE    merge FILE's {english path: {key: translation}} into the
                      catalogs and record them as translated from today's English
  --accept TAG        record every present TAG translation as current
  --prune             drop translations that no longer fit their English
                      (removed key, other kind, placeholders or plural forms);
                      they show in English and become pending
"""
from __future__ import annotations

import argparse
from dataclasses import dataclass
import hashlib
import json
import os
from pathlib import Path
import re
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
import atomic_file

ROOT = Path(__file__).resolve().parents[1]
MESSAGE_BYTES = 16384
CATALOG_BYTES = 2 * 1024 * 1024
DECLARATION = re.compile(
    r'Catalog::new\s*\(\s*"([^"\\]+)"\s*,\s*'
    r'include_str!\s*\(\s*"([^"\\]+)"\s*\)\s*,\s*'
    r'include_str!\s*\(\s*"([^"\\]+)"\s*\)\s*,?\s*\)')
TRANSLATIONS = re.compile(r'\s*\.with_translations\s*\(\s*&\s*\[(.*?)\]\s*\)', re.S)
TRANSLATION = re.compile(
    r'\(\s*"([A-Za-z_]+)"\s*,\s*'
    r'(?:(?P<shared>(?:[A-Za-z_][A-Za-z_0-9]*::)*shared_translation)!\s*\(\s*)?'
    r'include_str!\s*\(\s*"([^"\\]+)"\s*\)(?(shared)\s*\))\s*,?\s*\)')
NAME = re.compile(r'[A-Za-z_][A-Za-z_0-9]*\Z')
# The added languages' tags and the exact CLDR plural forms a plural message
# has in each. The catalog tool tests hold this to seeddesk_locale::Language
# in crates/seeddesk-locale/src/lib.rs.
FORMS = {
    "fr": ("one", "many", "other"),
    "es": ("one", "many", "other"),
    "pt_BR": ("one", "many", "other"),
    "it": ("one", "many", "other"),
    "nl": ("one", "other"),
    "pl": ("one", "few", "many", "other"),
    "ru": ("one", "few", "many", "other"),
    "uk": ("one", "few", "many", "other"),
    "tr": ("one", "other"),
    "zh_CN": ("other",),
    "ko": ("other",),
    "ja": ("other",),
}
TOKEN = re.compile(r'(^|[_.-])en(?=\.json\Z)')
SKIP = {".git", "target", ".artifacts", "third-party", "app-repositories"}


class CatalogError(ValueError):
    pass


@dataclass(frozen=True)
class CatalogReference:
    component: str
    source: Path | None
    english: Path
    german: Path
    translations: tuple[tuple[str, Path], ...] = ()
    # Declared with shared_translation!: release builds read these from the
    # runtime's single installed copy rather than embedding them.
    shared: bool = False


def sibling(english: Path, token: str) -> Path:
    name, count = TOKEN.subn(lambda match: match.group(1) + token, english.name)
    if count != 1:
        raise CatalogError(f"{english}: no `en` token in the catalog's file name")
    return english.with_name(name)


def discover(scope: Path) -> list[CatalogReference]:
    """Recognize embedded literal pairs without guessing from displayed text."""
    scope = scope.resolve(strict=True)
    found = []
    for directory, directories, files in os.walk(scope):
        directories[:] = sorted(name for name in directories
                                if name not in SKIP and not (Path(directory) / name).is_symlink())
        for name in sorted(files):
            source = Path(directory) / name
            if source.suffix != ".rs" or source.is_symlink():
                continue
            text = source.read_text(encoding="utf-8")
            for match in DECLARATION.finditer(text):
                component, english, german = match.groups()
                listed = TRANSLATIONS.match(text, match.end())
                entries = TRANSLATION.findall(listed.group(1)) if listed else []
                added = [(tag, path) for tag, _, path in entries]
                for tag, _ in added:
                    if tag not in FORMS:
                        raise CatalogError(f"{source}: {tag} is not an added interface language")
                paths = [(source.parent / value).resolve(strict=True)
                         for value in (english, german, *(path for _, path in added))]
                if any(not path.is_relative_to(scope) for path in paths):
                    raise CatalogError(f"{source}: catalog leaves the selected scope")
                translations = tuple((tag, path) for (tag, _), path in zip(added, paths[2:]))
                kinds = {bool(macro) for _, macro, _ in entries}
                if len(kinds) > 1:
                    raise CatalogError(f"{source}: {component} mixes shared and embedded translations")
                shared = kinds == {True}
                found.append(CatalogReference(component, source, paths[0], paths[1], translations, shared))
    return found


def unique_object(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise CatalogError(f"duplicate key: {key}")
        result[key] = value
    return result


def read_catalog(path: Path) -> dict:
    with path.open("rb") as source:
        data = source.read(CATALOG_BYTES + 1)
    if len(data) > CATALOG_BYTES:
        raise CatalogError(f"{path}: catalog exceeds the inspection bound")
    value = json.loads(data.decode("utf-8"), object_pairs_hook=unique_object)
    if not isinstance(value, dict) or not value:
        raise CatalogError(f"{path}: expected a nonempty message object")
    return value


def placeholders(text: str) -> set[str]:
    if not isinstance(text, str) or not text.strip() or len(text.encode("utf-8")) > MESSAGE_BYTES:
        raise CatalogError("message must be nonempty text of at most 16384 UTF-8 bytes")
    result = set()
    rest = text
    while True:
        positions = [index for brace in ("{", "}") if (index := rest.find(brace)) >= 0]
        if not positions:
            return result
        start = min(positions)
        if rest[start] == "}":
            raise CatalogError("unmatched message brace")
        end = rest.find("}", start + 1)
        if end < 0:
            raise CatalogError("unclosed message placeholder")
        name = rest[start + 1:end]
        if not NAME.fullmatch(name):
            raise CatalogError("invalid named message placeholder")
        result.add(name)
        rest = rest[end + 1:]


def inspect(reference: CatalogReference) -> dict:
    if not reference.component.strip():
        raise CatalogError("empty component name")
    english, german = (read_catalog(path) for path in (reference.english, reference.german))
    if english.keys() != german.keys():
        raise CatalogError(f"{reference.component}: English/German key coverage differs")
    messages = []
    for key in sorted(english):
        if not key.strip():
            raise CatalogError(f"{reference.component}: empty message key")
        first, second = english[key], german[key]
        try:
            if isinstance(first, str) and isinstance(second, str):
                if placeholders(first) != placeholders(second):
                    raise CatalogError("message placeholders differ")
                messages.append({"key": key, "kind": "template" if "{" in first else "text",
                                 "arguments": sorted(placeholders(first))})
            elif isinstance(first, dict) and isinstance(second, dict):
                if first.keys() != {"one", "other"} or first.keys() != second.keys():
                    raise CatalogError("plural forms must be one and other in both languages")
                arguments = {}
                for form in ("one", "other"):
                    if placeholders(first[form]) != placeholders(second[form]):
                        raise CatalogError(f"plural placeholders differ: {form}")
                    arguments[form] = sorted(placeholders(first[form]))
                messages.append({"key": key, "kind": "plural", "arguments": arguments})
            else:
                raise CatalogError("message kind differs or is unsupported")
        except CatalogError as error:
            raise CatalogError(f"{reference.component}: {key}: {error}") from error
    translations = {}
    for tag, path in reference.translations:
        if tag in translations:
            raise CatalogError(f"{reference.component}: {tag} is declared twice")
        translated = read_catalog(path)
        for key, message in translated.items():
            problem = unfit(english, key, message, tag)
            if problem:
                raise CatalogError(f"{reference.component} ({tag}): {key}: {problem}")
        translations[tag] = {"path": str(path), "messages": len(translated)}
    return {"component": reference.component,
            "source": str(reference.source) if reference.source else None,
            "english": str(reference.english), "german": str(reference.german),
            "translations": translations,
            "counts": {kind: sum(message["kind"] == kind for message in messages)
                       for kind in ("text", "template", "plural")}, "messages": messages}


def unfit(english: dict, key: str, message, tag: str) -> str | None:
    if key not in english:
        return "message key is not in the English catalog"
    source = english[key]
    try:
        if isinstance(source, str):
            if not isinstance(message, str):
                return "message kind differs"
            if placeholders(message) != placeholders(source):
                return "message placeholders differ"
            return None
        if not isinstance(message, dict):
            return "message kind differs"
        if sorted(message) != sorted(FORMS[tag]):
            return f"plural forms must be {', '.join(FORMS[tag])}"
        allowed = set().union(*(placeholders(text) for text in source.values()))
        for form, text in message.items():
            if not placeholders(text) <= allowed:
                return f"plural placeholders differ: {form}"
        if placeholders(message["other"]) != placeholders(source["other"]):
            return "plural placeholders differ: other"
    except CatalogError as error:
        return str(error)
    return None


def fingerprint(message) -> str:
    """Identifies the English text a translation was made from."""
    canonical = json.dumps(message, ensure_ascii=False, sort_keys=True)
    return hashlib.sha256(canonical.encode("utf-8")).hexdigest()[:16]


def write_catalog(path: Path, value: dict) -> None:
    atomic_file.write_text(path, json.dumps(value, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")


def read_record(english: Path) -> dict:
    path = sibling(english, "translations")
    if not path.exists():
        return {}
    record = json.loads(path.read_text(encoding="utf-8"), object_pairs_hook=unique_object)
    if not isinstance(record, dict) or any(tag not in FORMS or not isinstance(keys, dict)
                                           for tag, keys in record.items()):
        raise CatalogError(f"{path}: expected {{tag: {{key: fingerprint}}}} for added languages")
    return record


def write_record(english: Path, record: dict) -> None:
    record = {tag: dict(sorted(keys.items())) for tag, keys in sorted(record.items()) if keys}
    path = sibling(english, "translations")
    if record:
        write_catalog(path, record)
    elif path.exists():
        path.unlink()


def translation_path(reference: CatalogReference, tag: str) -> tuple[Path, bool]:
    """The tag's catalog and whether the Rust declaration embeds it."""
    for declared, path in reference.translations:
        if declared == tag:
            return path, True
    return sibling(reference.english, tag), False


def pending(reference: CatalogReference, tag: str) -> list[dict]:
    english = read_catalog(reference.english)
    german = read_catalog(reference.german)
    path, _ = translation_path(reference, tag)
    translated = read_catalog(path) if path.exists() else {}
    recorded = read_record(reference.english).get(tag, {})
    items = []
    for key, message in english.items():
        if key not in translated:
            reason = "missing"
        elif recorded.get(key) != fingerprint(message):
            reason = "outdated"
        else:
            continue
        items.append({"key": key, "reason": reason, "english": message, "german": german[key],
                      "translation": translated.get(key)})
    return items


def apply(references: list[CatalogReference], tag: str, work: dict) -> list[str]:
    by_path = {str(reference.english.relative_to(ROOT)) if reference.english.is_relative_to(ROOT)
               else str(reference.english): reference for reference in references}
    notes = []
    for english_path, messages in work.items():
        reference = by_path.get(english_path)
        if reference is None:
            raise CatalogError(f"{english_path}: no declared catalog in scope")
        english = read_catalog(reference.english)
        for key, message in messages.items():
            problem = unfit(english, key, message, tag)
            if problem:
                raise CatalogError(f"{english_path} ({tag}): {key}: {problem}")
        path, declared = translation_path(reference, tag)
        translated = read_catalog(path) if path.exists() else {}
        translated.update(messages)
        write_catalog(path, {key: translated[key] for key in english if key in translated})
        record = read_record(reference.english)
        record.setdefault(tag, {}).update({key: fingerprint(english[key]) for key in messages})
        write_record(reference.english, record)
        if not declared:
            notes.append(f"{path}: add it to {reference.component}'s Catalog::with_translations")
    return notes


def accept(reference: CatalogReference, tag: str) -> int:
    path, _ = translation_path(reference, tag)
    if not path.exists():
        return 0
    english = read_catalog(reference.english)
    translated = read_catalog(path)
    record = read_record(reference.english)
    record[tag] = {key: fingerprint(english[key]) for key in translated if key in english}
    write_record(reference.english, record)
    return len(record[tag])


def prune(reference: CatalogReference) -> list[str]:
    english = read_catalog(reference.english)
    record = read_record(reference.english)
    dropped = []
    for tag, path in reference.translations:
        translated = read_catalog(path)
        unfitting = [key for key, message in translated.items() if unfit(english, key, message, tag)]
        if not unfitting:
            continue
        kept = {key: message for key, message in translated.items() if key not in unfitting}
        if not kept:
            raise CatalogError(f"{path}: pruning would empty it; remove its declaration instead")
        write_catalog(path, kept)
        for key in unfitting:
            record.get(tag, {}).pop(key, None)
        dropped.extend(f"{reference.component} ({tag}): {key}" for key in unfitting)
    record = {tag: {key: value for key, value in keys.items() if key in english}
              for tag, keys in record.items()}
    write_record(reference.english, record)
    return dropped


# Installed shared-catalogs layout: format line, {tag: [offset, length]} index line, then one
# {component: catalog source} JSON section per language.
# Programs read only the index and their own language's section so other languages are not loaded.
SHARED_FORMAT = b"SeedDesk shared catalogs 2\n"
SHARED_INDEX_BYTES = 64 * 1024
SHARED_SECTION_BYTES = 16 * 1024 * 1024
SHARED_BYTES = 256 * 1024 * 1024


def shared_bundle(root: Path = ROOT) -> bytes:
    """The runtime file of every shared added-language catalog, checked first,
    deterministic for one source tree."""
    references = [reference for scope in (root / "crates", root / "apps") if scope.is_dir()
                  for reference in discover(scope)]
    sections: dict[str, dict[str, str]] = {}
    components: set[str] = set()
    for reference in dict.fromkeys(references):
        if not reference.shared:
            continue
        inspect(reference)
        if reference.component in components:
            raise CatalogError(f"{reference.component}: shared catalogs are declared twice")
        components.add(reference.component)
        for tag, path in reference.translations:
            sections.setdefault(tag, {})[reference.component] = path.read_text(encoding="utf-8")
    return shared_image(sections)


def shared_image(sections: dict[str, dict[str, str]]) -> bytes:
    index: dict[str, list[int]] = {}
    body = bytearray()
    for tag in sorted(sections):
        section = json.dumps(sections[tag], ensure_ascii=False, sort_keys=True,
                             separators=(",", ":")).encode("utf-8")
        if len(section) > SHARED_SECTION_BYTES:
            raise CatalogError(f"{tag}: the shared catalogs of one language exceed {SHARED_SECTION_BYTES} bytes")
        index[tag] = [len(body), len(section)]
        body += section
    header = json.dumps(index, sort_keys=True, separators=(",", ":")).encode("utf-8") + b"\n"
    if len(header) > SHARED_INDEX_BYTES or len(SHARED_FORMAT) + len(header) + len(body) > SHARED_BYTES:
        raise CatalogError("the shared catalogs exceed their installed bounds")
    return SHARED_FORMAT + header + bytes(body)


def shared_sections(image: bytes) -> dict[str, dict[str, str]]:
    """Parse and check an installed image: its index must cover its sections
    exactly, in order, and each section must be an object of catalog sources."""
    if len(image) > SHARED_BYTES or not image.startswith(SHARED_FORMAT):
        raise CatalogError("not a bounded file of shared catalogs")
    rest = image[len(SHARED_FORMAT):]
    end = rest.find(b"\n", 0, SHARED_INDEX_BYTES)
    if end < 0:
        raise CatalogError("shared catalogs have no bounded index")
    try:
        index = json.loads(rest[:end].decode("utf-8"))
    except ValueError as error:
        raise CatalogError(f"shared catalogs have an unreadable index: {error}") from error
    body = rest[end + 1:]
    if not isinstance(index, dict):
        raise CatalogError("shared catalogs have an unreadable index")
    sections: dict[str, dict[str, str]] = {}
    expected = 0
    for tag, span in sorted(index.items(), key=lambda item: item[1] if isinstance(item[1], list) else []):
        if (tag not in FORMS or not isinstance(span, list) or len(span) != 2
                or not all(type(value) is int for value in span) or span[0] != expected
                or not 0 < span[1] <= SHARED_SECTION_BYTES):
            raise CatalogError(f"shared catalogs index {tag!r} wrongly")
        expected += span[1]
        try:
            section = json.loads(body[span[0]:expected].decode("utf-8"))
        except ValueError as error:
            raise CatalogError(f"shared catalogs of {tag} are not JSON: {error}") from error
        if not isinstance(section, dict) or not all(isinstance(text, str) for text in section.values()):
            raise CatalogError(f"shared catalogs of {tag} must be an object of catalog sources")
        sections[tag] = section
    if expected != len(body):
        raise CatalogError("shared catalogs hold bytes their index does not name")
    return sections


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--scope", action="append", type=Path,
                        help="component directory; may be repeated (default: crates and apps)")
    parser.add_argument("--pair", action="append", nargs=2, type=Path, metavar=("EN", "DE"))
    parser.add_argument("--json", action="store_true", help="include per-key kinds and argument names")
    action = parser.add_mutually_exclusive_group()
    action.add_argument("--pending", metavar="TAG", choices=sorted(FORMS),
                        help="list the TAG messages missing or translated from older English")
    action.add_argument("--apply", nargs=2, metavar=("TAG", "FILE"),
                        help="merge FILE's {english path: {key: translation}} and record them")
    action.add_argument("--accept", metavar="TAG", choices=sorted(FORMS),
                        help="record every present TAG translation as translated from today's English")
    action.add_argument("--prune", action="store_true",
                        help="drop translations that no longer fit their English")
    arguments = parser.parse_args(argv)
    try:
        scopes = arguments.scope or ([] if arguments.pair else [ROOT / "crates", ROOT / "apps"])
        references = [reference for scope in scopes for reference in discover(scope)]
        references.extend(CatalogReference(str(english.parent), None, english, german)
                          for english, german in arguments.pair or [])
        # One pair may be shared by several consumers; report its declaration once.
        references = list(dict.fromkeys(references))
        # Several components may share one catalog file; maintain it once.
        files = list({reference.english: reference for reference in references}.values())
        if arguments.apply:
            tag, work = arguments.apply
            if tag not in FORMS:
                raise CatalogError(f"{tag} is not an added interface language")
            for note in apply(files, tag, json.loads(Path(work).read_text(encoding="utf-8"))):
                print(note)
            arguments.pending = None
        if arguments.accept:
            for reference in files:
                if count := accept(reference, arguments.accept):
                    print(f"{reference.component}: {count} {arguments.accept} messages recorded as current")
            return 0
        if arguments.prune:
            for line in [line for reference in files for line in prune(reference)]:
                print(f"dropped {line}")
        if arguments.pending:
            work = [{"component": reference.component, "english": str(reference.english),
                     "translation": str(translation_path(reference, arguments.pending)[0]),
                     "items": items}
                    for reference in files if reference.translations
                    if (items := pending(reference, arguments.pending))]
            if arguments.json:
                print(json.dumps({"language": arguments.pending, "catalogs": work}, ensure_ascii=False, indent=2))
            else:
                for catalog in work:
                    reasons = [item["reason"] for item in catalog["items"]]
                    print(f'{catalog["component"]}: {reasons.count("missing")} missing, '
                          f'{reasons.count("outdated")} outdated {arguments.pending} messages')
                print(f"{sum(len(catalog['items']) for catalog in work)} {arguments.pending} messages pending "
                      "in catalogs that translate into it.")
            return 0
        reports = [inspect(reference) for reference in references]
        if not reports:
            raise CatalogError("no embedded literal catalog pairs found; supply --pair for another declaration shape")
        if arguments.json:
            print(json.dumps({"coverage": "declared assets only", "catalogs": reports},
                             ensure_ascii=False, indent=2))
        else:
            for report in reports:
                counts = report["counts"]
                added = "".join(f', {tag} {translation["messages"]}'
                                for tag, translation in report["translations"].items())
                print(f'{report["component"]}: {sum(counts.values())} messages '
                      f'({counts["text"]} plain, {counts["template"]} templates, {counts["plural"]} plurals{added})')
            print("Catalog assets are valid. UI adoption and live window behavior require the owning Rust tests.")
        return 0
    except (OSError, UnicodeError, ValueError) as error:
        print(f"Localization catalog check failed: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
