import contextlib
import io
import json
from pathlib import Path
import re
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
import localization_catalogs as catalogs
import atomic_file


class LocalizationCatalogToolTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.scope = Path(self.temporary.name)
        self.english = self.scope / "en.json"
        self.german = self.scope / "de.json"
        self.reference = catalogs.CatalogReference("fixture", None, self.english, self.german)

    def write_pair(self, english, german=None):
        atomic_file.write_text(self.english, json.dumps(english, ensure_ascii=False), encoding="utf-8")
        atomic_file.write_text(self.german, json.dumps(english if german is None else german, ensure_ascii=False),
                               encoding="utf-8")

    def test_inventory_distinguishes_plain_templates_and_per_form_arguments(self):
        self.write_pair({"close": "Close", "saved": "Saved {path}",
                         "items": {"one": "One item", "other": "{count} items"}},
                        {"close": "Schließen", "saved": "{path} gespeichert",
                         "items": {"one": "Ein Element", "other": "{count} Elemente"}})
        report = catalogs.inspect(self.reference)
        self.assertEqual(report["counts"], {"text": 1, "template": 1, "plural": 1})
        self.assertEqual(report["messages"][1]["arguments"], {"one": [], "other": ["count"]})
        self.assertEqual(report["messages"][2]["arguments"], ["path"])

    def test_duplicate_keys_and_forms_do_not_silently_replace_messages(self):
        for source in ('{"key":"one","key":"two"}',
                       '{"key":{"one":"one","other":"two","other":"three"}}'):
            with self.subTest(source=source):
                atomic_file.write_text(self.english, source, encoding="utf-8")
                atomic_file.write_text(self.german, source, encoding="utf-8")
                with self.assertRaisesRegex(catalogs.CatalogError, "duplicate key"):
                    catalogs.inspect(self.reference)

    def test_invalid_coverage_kinds_placeholders_and_plural_forms_are_errors(self):
        for english, german in [({"a": "A"}, {"b": "B"}),
                                ({"a": "A {path}"}, {"a": "A {name}"}),
                                ({"a": "A"}, {"a": {"one": "A", "other": "A"}}),
                                ({"a": {"one": "A"}}, {"a": {"one": "A"}}),
                                ({"a": "{"}, {"a": "{"}),
                                ({"a": "}"}, {"a": "}"}),
                                ({"a": "{1}"}, {"a": "{1}"}),
                                ({"a": " "}, {"a": " "})]:
            with self.subTest(english=english, german=german):
                self.write_pair(english, german)
                with self.assertRaises(catalogs.CatalogError):
                    catalogs.inspect(self.reference)

    def test_utf8_message_limit_is_in_bytes_and_exact_boundary_is_valid(self):
        self.write_pair({"a": "ö" * (catalogs.MESSAGE_BYTES // 2)})
        self.assertEqual(catalogs.inspect(self.reference)["counts"]["text"], 1)
        self.write_pair({"a": "ö" * (catalogs.MESSAGE_BYTES // 2 + 1)})
        with self.assertRaises(catalogs.CatalogError):
            catalogs.inspect(self.reference)

    def test_discovery_reaches_component_paths_and_ignores_generated_outputs(self):
        self.write_pair({"a": "A"})
        declaration = 'static WORDS: Catalog = Catalog::new("fixture", include_str!("en.json"), include_str!("de.json"));'
        atomic_file.write_text(self.scope / "locale.rs", declaration, encoding="utf-8")
        (self.scope / "target").mkdir()
        atomic_file.write_text(self.scope / "target/generated.rs", declaration, encoding="utf-8")
        references = catalogs.discover(self.scope)
        self.assertEqual(len(references), 1)
        self.assertEqual(references[0].english, self.english)
        self.assertEqual(references[0].component, "fixture")

    def test_cli_reports_asset_only_scope_and_nonzero_for_absent_or_invalid_pairs(self):
        self.write_pair({"a": "A"})
        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            code = catalogs.main(["--pair", str(self.english), str(self.german), "--json"])
        self.assertEqual(code, 0)
        self.assertEqual(json.loads(output.getvalue())["coverage"], "declared assets only")
        errors = io.StringIO()
        with contextlib.redirect_stderr(errors):
            code = catalogs.main(["--scope", str(self.scope)])
        self.assertEqual(code, 1)
        self.assertIn("supply --pair", errors.getvalue())

    def declare(self, translations):
        listed = "".join(f'("{tag}", include_str!("{path}")),' for tag, path in translations)
        declaration = ('static WORDS: Catalog = Catalog::new("fixture", include_str!("en.json"), '
                       f'include_str!("de.json")).with_translations(&[{listed}]);')
        atomic_file.write_text(self.scope / "locale.rs", declaration, encoding="utf-8")

    def write(self, name, value):
        atomic_file.write_text(self.scope / name, json.dumps(value, ensure_ascii=False), encoding="utf-8")

    def test_added_languages_are_discovered_and_held_to_their_english(self):
        self.write_pair({"a": "Open {path}", "n": {"one": "One file", "other": "{count} files"}},
                        {"a": "{path} öffnen", "n": {"one": "Eine Datei", "other": "{count} Dateien"}})
        self.write("pl.json", {"n": {"one": "Jeden plik", "few": "{count} pliki", "many": "{count} plików",
                                     "other": "{count} pliku"}})
        self.declare([("pl", "pl.json")])
        [reference] = catalogs.discover(self.scope)
        self.assertEqual(reference.translations, (("pl", self.scope / "pl.json"),))
        self.assertEqual(catalogs.inspect(reference)["translations"]["pl"]["messages"], 1)
        for value in [{"n": {"one": "Jeden plik", "other": "{count} pliku"}},
                      {"a": "Otwórz {name}"},
                      {"a": {"other": "Otwórz {path}"}},
                      {"gone": "Nie ma"}]:
            with self.subTest(value=value):
                self.write("pl.json", value)
                with self.assertRaises(catalogs.CatalogError):
                    catalogs.inspect(reference)
        self.declare([("xx", "pl.json")])
        with self.assertRaisesRegex(catalogs.CatalogError, "not an added interface language"):
            catalogs.discover(self.scope)

    def test_shared_declarations_keep_literal_includes_and_reject_mixed_storage(self):
        self.write_pair({"a": "Open"}, {"a": "Öffnen"})
        self.write("fr.json", {"a": "Ouvrir"})
        self.write("ja.json", {"a": "開く"})
        for prefix in ("", "seeddesk_locale::", "seeddesk_app_commons::regional::"):
            with self.subTest(prefix=prefix):
                self.declare([("fr", "fr.json")])
                source = self.scope / "locale.rs"
                declaration = source.read_text(encoding="utf-8")
                [embedded] = catalogs.discover(self.scope)
                self.assertFalse(embedded.shared)
                atomic_file.write_text(source, declaration.replace(
                    'include_str!("fr.json")',
                    f'{prefix}shared_translation!(include_str!("fr.json"))'), encoding="utf-8")
                [shared] = catalogs.discover(self.scope)
                self.assertTrue(shared.shared)
                self.assertEqual(shared.translations, embedded.translations)
                self.assertEqual(catalogs.inspect(shared)["translations"]["fr"]["messages"], 1)
        self.declare([("fr", "fr.json"), ("ja", "ja.json")])
        source = self.scope / "locale.rs"
        atomic_file.write_text(source, source.read_text(encoding="utf-8").replace(
            'include_str!("fr.json")', 'shared_translation!(include_str!("fr.json"))'), encoding="utf-8")
        with self.assertRaisesRegex(catalogs.CatalogError, "mixes shared and embedded"):
            catalogs.discover(self.scope)

    def test_pending_apply_accept_and_prune_follow_the_english_each_translation_came_from(self):
        self.write_pair({"a": "Open", "b": "Close {name}"}, {"a": "Öffnen", "b": "{name} schließen"})
        self.write("fr.json", {"a": "Ouvrir", "b": "Fermer {name}"})
        self.declare([("fr", "fr.json")])
        [reference] = catalogs.discover(self.scope)
        record = self.scope / "translations.json"
        # Without a record, nothing says which English a translation came from.
        self.assertEqual([item["reason"] for item in catalogs.pending(reference, "fr")], ["outdated"] * 2)
        self.assertEqual(catalogs.accept(reference, "fr"), 2)
        self.assertTrue(record.exists())
        self.assertEqual(catalogs.pending(reference, "fr"), [])
        self.write_pair({"a": "Open now", "b": "Close {name}", "c": "Help"},
                        {"a": "Jetzt öffnen", "b": "{name} schließen", "c": "Hilfe"})
        items = catalogs.pending(reference, "fr")
        self.assertEqual([(item["key"], item["reason"]) for item in items], [("a", "outdated"), ("c", "missing")])
        self.assertEqual(items[0]["translation"], "Ouvrir")
        self.assertEqual(items[1]["german"], "Hilfe")
        notes = catalogs.apply([reference], "fr", {str(self.english): {"a": "Ouvrir maintenant", "c": "Aide"}})
        self.assertEqual(notes, [])
        self.assertEqual(catalogs.read_catalog(self.scope / "fr.json"),
                         {"a": "Ouvrir maintenant", "b": "Fermer {name}", "c": "Aide"})
        self.assertEqual(catalogs.pending(reference, "fr"), [])
        with self.assertRaisesRegex(catalogs.CatalogError, "placeholders"):
            catalogs.apply([reference], "fr", {str(self.english): {"b": "Fermer {nom}"}})
        # Changed placeholders invalidate a translation: prune drops it, and
        # the message shows in English and becomes pending again.
        self.write_pair({"a": "Open now", "b": "Close {window}", "c": "Help"},
                        {"a": "Jetzt öffnen", "b": "{window} schließen", "c": "Hilfe"})
        with self.assertRaises(catalogs.CatalogError):
            catalogs.inspect(reference)
        self.assertEqual(catalogs.prune(reference), ["fixture (fr): b"])
        catalogs.inspect(reference)
        self.assertEqual([(item["key"], item["reason"]) for item in catalogs.pending(reference, "fr")],
                         [("b", "missing")])
        self.assertNotIn("b", json.loads(record.read_text(encoding="utf-8"))["fr"])

    def test_added_language_tags_and_plural_forms_agree_with_the_locale_crate(self):
        source = (ROOT / "crates/seeddesk-locale/src/lib.rs").read_text(encoding="utf-8")
        tags = dict(re.findall(r'Self::(\w+) => "([A-Za-z_]+)",',
                               source.split("pub fn tag(self)", 1)[1].split("pub fn from_tag", 1)[0]))
        forms = {}
        for variants, listed in re.findall(r'((?:Self::\w+\s*\|?\s*)+)=>\s*\{?\s*&\[([^\]]*)\]',
                                           source.split("pub fn plural_forms(self)", 1)[1].split("pub fn complete", 1)[0]):
            for variant in re.findall(r"Self::(\w+)", variants):
                forms[tags[variant]] = tuple(re.findall(r'"(\w+)"', listed))
        added = {tag: value for tag, value in forms.items() if tag not in ("en", "de")}
        self.assertEqual(added, catalogs.FORMS)
        self.assertEqual(set(tags.values()) - {"en", "de"}, set(catalogs.FORMS))


if __name__ == "__main__":
    unittest.main()
