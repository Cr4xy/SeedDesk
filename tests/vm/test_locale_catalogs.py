import json
from pathlib import Path
import re
import unittest

ROOT = Path(__file__).resolve().parents[2]


class LocaleCatalogTests(unittest.TestCase):
    def test_marked_shell_and_control_messages_have_real_translations(self):
        marked = re.compile(r'(?:ui_(?:text|static|format|count)|self\.tr)\(\s*"([^"\\]*)"')
        surfaces = (
            ("crates/seeddesk-desktop/catalogs/{language}.json",
             ("crates/seeddesk-desktop/src/desktop",)),
            ("apps/settings/crates/ui/src/locales/service_{language}.json",
             ("apps/settings/src/pages/time", "apps/settings/src/pages/language")),
        )
        count = 0
        for catalog, roots in surfaces:
            english = json.loads((ROOT / catalog.format(language="en")).read_text())
            german = json.loads((ROOT / catalog.format(language="de")).read_text())
            with self.subTest(catalog=catalog):
                self.assertEqual(english.keys(), german.keys())
            for root in roots:
                for path in (ROOT / root).glob("*.rs"):
                    for key in marked.findall(path.read_text()):
                        with self.subTest(catalog=catalog, file=path.name, message=key):
                            self.assertIn(key, english)
                            self.assertIn(key, german)
                            self.assertTrue(german[key])
                        count += 1
        self.assertGreater(count, 100, "scan must reach the adopted production surfaces")
