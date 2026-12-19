from contextlib import redirect_stderr
import copy
import hashlib
import io
import json
import os
import subprocess
import sys
import tomllib
import unittest
from unittest import mock

from repo_test_support import ROOT, read_json, temp_dir, write_file, write_json

import dependency_security_attempt as attempt  # noqa: E402
import third_party_licenses as licenses  # noqa: E402
import third_party_notices  # noqa: E402

FONT = b"\x00\x01\x00\x00binary font outline"


class ExpressionTests(unittest.TestCase):
    ALLOWED = frozenset({"MIT", "Apache-2.0", "Unicode-3.0"})
    EXCEPTIONS = frozenset({"LLVM-exception"})

    def allows(self, expression):
        return licenses.permitted(licenses.parse(expression), self.ALLOWED, self.EXCEPTIONS)

    def test_a_choice_needs_one_permissive_branch_and_a_combination_needs_every_part(self):
        for expression in (
            "MIT",
            "MIT OR Apache-2.0",
            "MIT/Apache-2.0",
            "Apache-2.0 / MIT",
            "MIT OR Apache-2.0 OR LGPL-2.1-or-later",
            "GPL-3.0-only OR MIT",
            "(MIT OR Apache-2.0) AND Unicode-3.0",
            "Apache-2.0 WITH LLVM-exception OR GPL-2.0-only",
        ):
            with self.subTest(expression=expression):
                self.assertTrue(self.allows(expression))
        for expression in (
            "GPL-3.0-only",
            "MIT AND MPL-2.0",
            "(MIT OR Apache-2.0) AND CC-BY-SA-4.0",
            "GPL-2.0-only OR BUSL-1.1",
            "LicenseRef-Proprietary",
            "UNDECLARED",
            "Apache-2.0 WITH Classpath-exception-2.0",
            "GPL-2.0-only WITH LLVM-exception",
        ):
            with self.subTest(expression=expression):
                self.assertFalse(self.allows(expression))

    def test_a_malformed_expression_is_refused_rather_than_guessed(self):
        for expression in ("", "MIT OR", "(MIT", "MIT)", "MIT AND AND Apache-2.0",
                           "MIT WITH", "MIT Apache-2.0", "MIT, Apache-2.0"):
            with self.subTest(expression=expression):
                with self.assertRaises(licenses.LicensePolicyError):
                    licenses.parse(expression)


class RepositoryPolicyTests(unittest.TestCase):
    def test_the_repository_follows_its_policy(self):
        licenses.check(ROOT)

    def test_the_locked_sqlite_archive_is_under_sqlites_dedication_alone(self):
        # The real amalgamation, read from the archive SeedDesk's lockfile pins:
        # every member states the blessing and makes no other statement of terms.
        policy = licenses.Policy(ROOT)
        locked = [package for package in tomllib.loads((ROOT / "Cargo.lock").read_text())["package"]
                  if package["name"] == third_party_notices.SQLITE_CRATE]
        self.assertEqual(len(locked), 1)
        crate = {"name": locked[0]["name"], "version": locked[0]["version"], "sha256": locked[0]["checksum"]}
        manifest, notices = third_party_notices.crate_evidence(
            ROOT, [crate], third_party_notices.NoticeCache(ROOT))[crate["sha256"]]
        crate["license"] = third_party_notices.declared_license(manifest)
        crate["bundled_material"] = third_party_notices.bundled_material(manifest)
        crate["bundled_version"] = manifest["_bundled_version"]
        self.assertEqual(crate["license"], "MIT")
        self.assertIsNone(licenses._bundled_problem(crate, ".", policy))
        self.assertEqual(sorted(member["path"] for member in crate["bundled_material"]),
                         sorted(third_party_notices.SQLITE_MEMBERS))
        for member in crate["bundled_material"]:
            self.assertEqual((member["license"], member["statements"]),
                             (third_party_notices.SQLITE_LICENSE, []), member["path"])
        self.assertFalse(policy.allows(third_party_notices.SQLITE_LICENSE))
        for member in third_party_notices.SQLITE_MEMBERS:
            blocks = [text for origin, text in notices.items() if origin.startswith(member + " (notice ")]
            self.assertTrue(any("disclaims copyright" in text for text in blocks), member)


class SqliteFeatureResolutionTests(unittest.TestCase):
    def setUp(self):
        self.root = ROOT
        self.crate = {"name": "libsqlite3-sys", "version": "0.38.2"}
        self.package = {**self.crate, "id": "registry-sqlite", "source": third_party_notices.REGISTRY}
        self.node = {"id": self.package["id"], "features": ["bundled", "bundled_bindings", "cc"]}
        self.graph = {"packages": [self.package], "resolve": {"nodes": [self.node]}}
        self.run = self.enterContext(mock.patch.object(licenses.subprocess, "run"))
        self.descriptors = self.enterContext(mock.patch.object(
            attempt, "inherited_attempt_descriptors", return_value=(attempt.LOCATOR_FD,)))
        self.enterContext(mock.patch.dict(os.environ, {attempt.ATTEMPT_REQUIRED_ENVIRONMENT: "1"}))

    def resolve(self):
        self.run.return_value = subprocess.CompletedProcess([], 0, stdout=json.dumps(self.graph))
        return licenses._sqlite_features(self.root, self.root, self.crate)

    def test_resolved_features_use_the_checked_whole_workspace_graph_and_inherited_authority(self):
        self.assertEqual(self.resolve(), frozenset(self.node["features"]))
        self.descriptors.assert_called_once_with(required=True)
        command = self.run.call_args.args[0]
        self.assertEqual(command[:3], [str(ROOT / "scripts/cargo.sh"), "--manifest-path", str(ROOT / "Cargo.toml")])
        self.assertEqual(command[3:], ["metadata", "--locked", "--all-features", "--format-version", "1"])
        self.assertEqual(self.run.call_args.kwargs["pass_fds"], (attempt.LOCATOR_FD,))
        self.assertNotIn("--no-deps", command)

    def test_feature_resolution_requires_the_exact_registry_package_and_selected_node(self):
        for field, value in (("version", "0.38.3"), ("source", None), ("name", "other")):
            with self.subTest(field=field):
                original = self.package[field]
                self.package[field] = value
                with self.assertRaisesRegex(licenses.LicensePolicyError, "exact locked registry crate"):
                    self.resolve()
                self.package[field] = original
        for features in (None, "bundled", [1]):
            with self.subTest(features=features):
                self.node["features"] = features
                with self.assertRaisesRegex(licenses.LicensePolicyError, "selected features"):
                    self.resolve()
        self.graph["resolve"]["nodes"] = []
        with self.assertRaisesRegex(licenses.LicensePolicyError, "selected features"):
            self.resolve()

    def test_unreadable_or_failed_resolution_never_approves_native_sources(self):
        self.run.return_value = subprocess.CompletedProcess([], 1, stdout="")
        with self.assertRaisesRegex(licenses.LicensePolicyError, "failed with status 1"):
            licenses._sqlite_features(self.root, self.root, self.crate)
        self.run.return_value = subprocess.CompletedProcess([], 0, stdout="not a graph")
        with self.assertRaisesRegex(licenses.LicensePolicyError, "cannot be resolved"):
            licenses._sqlite_features(self.root, self.root, self.crate)
        self.descriptors.side_effect = attempt.AttemptError("missing authority")
        with self.assertRaisesRegex(licenses.LicensePolicyError, "missing authority"):
            licenses._sqlite_features(self.root, self.root, self.crate)


class PolicyTests(unittest.TestCase):
    def setUp(self):
        self.root = temp_dir(self)
        self.crates = {".": [], "apps/example": []}
        self.exceptions = []
        self.allowed = ["Apache-2.0", "MIT"]
        # No font license unless a test allows one, so the exception tests
        # below can use an OFL font as material that needs an exception.
        self.font_licenses = []
        self.bundles = []
        self.write("Cargo.lock", "version = 4\n")
        self.write("apps/example/Cargo.toml", '[package]\nname = "example"\n')
        self.write("apps/example/Cargo.lock", "version = 4\n")
        self.write("apps/example/fonts/LICENSE", "Font license text\n")
        self.write("apps/example/fonts/Example.ttf", FONT)
        self.declare("apps/example", {"fonts/Example.ttf": "MIT"})
        self.enterContext(mock.patch.object(third_party_notices, "crate_licenses",
                                            side_effect=self.crate_licenses))
        self.sqlite_features = self.enterContext(mock.patch.object(
            licenses, "_sqlite_features", return_value=frozenset({"bundled", "bundled_bindings", "cc"})))
        self.publish()

    def crate_licenses(self, _root, owner, _locks, _cache=None):
        scope = "." if owner.desktop else f"apps/{owner.name}"
        return [dict(crate) for crate in self.crates.get(scope, [])]

    def write(self, relative, content):
        return write_file(self.root / relative, content)

    def declare(self, scope, files):
        write_json(self.root / f"{scope}/{licenses.DECLARATIONS}", {"schema": 1, "files": files}, indent=None)

    def _file_exception(self, path, relative, license, *, sha256=None, approved="2026-10-01"):
        content = path.read_bytes()
        return {
            "path": relative,
            "sha256": sha256 or hashlib.sha256(content).hexdigest(),
            "license": license,
            "approved": approved,
            "reason": "Approved by the maintainer for this test.",
        }

    def except_file(self, relative, license, *, sha256=None):
        self.exceptions.append(self._file_exception(self.root / relative, relative, license, sha256=sha256))

    def publish(self):
        write_json(self.root / str(licenses.POLICY), {
            "schema": 1,
            "allowed_licenses": self.allowed,
            "allowed_font_licenses": self.font_licenses,
            "allowed_license_exceptions": ["LLVM-exception"],
            "file_exceptions": self.exceptions,
            "bundled_material": self.bundles,
        }, indent=None)

    def check_all(self):
        """What the gate checks: SeedDesk's own scopes, and every app's on its
        own, as that app's job does."""
        licenses.check(self.root)
        licenses.check(self.root, "apps/example")

    def refusal(self):
        self.publish()
        refusals = []
        for scope in (None, "apps/example"):
            try:
                licenses.check(self.root, scope)
            except licenses.LicensePolicyError as error:
                refusals.append(str(error))
        self.assertTrue(refusals, "neither SeedDesk's check nor the app's refused")
        return "\n".join(refusals)

    def test_permissive_crates_and_declared_material_pass(self):
        self.crates["."].append({"name": "either", "version": "1.0.0",
                                 "license": "MIT OR Apache-2.0"})
        self.crates["apps/example"].append({"name": "choice", "version": "2.0.0",
                                            "license": "LGPL-2.1-or-later OR MIT"})
        self.publish()
        self.check_all()

    def test_a_crate_without_a_permissive_choice_is_refused_and_takes_no_exception(self):
        for expression in ("GPL-3.0-only", "MIT AND MPL-2.0", "LicenseRef-Proprietary",
                           "UNDECLARED", "LICENSE.txt"):
            with self.subTest(expression=expression):
                self.crates["apps/example"] = [{"name": "closed", "version": "1.2.3",
                                                "license": expression}]
                message = self.refusal()
                self.assertIn("crate closed 1.2.3 (apps/example)", message)
                self.assertIn("a crate takes no exceptions", message)

    def sqlite(self):
        approved = copy.deepcopy(read_json(ROOT / licenses.POLICY)["bundled_material"][0])
        self.bundles = [approved]
        crate = {"name": approved["crate"], "version": "0.40.0", "license": "MIT",
                 "bundled_version": "3.54.1", "sha256": "1" * 64, "bundled_material": [
                     {"path": name, "sha256": hashlib.sha256(name.encode()).hexdigest(),
                      "license": approved["license"], "statements": []}
                     for name in sorted(third_party_notices.SQLITE_MEMBERS)]}
        self.crates["."] = [crate]
        return crate

    def test_bundled_sqlite_passes_at_any_version_while_under_its_dedication_alone(self):
        crate = self.sqlite()
        self.publish()
        self.check_all()
        # A new release, archive or SQLite version needs no new approval.
        crate.update(version="9.1.0", sha256="2" * 64, bundled_version="3.99.0")
        for member in crate["bundled_material"]:
            member["sha256"] = "3" * 64
        self.check_all()

    def test_bundled_sqlite_under_other_terms_or_with_other_files_is_refused(self):
        crate = self.sqlite()
        member = crate["bundled_material"][0]
        member.update(license=third_party_notices.SQLITE_UNRECOGNISED,
                      statements=["Copyright 2031 Example Corp. Licensed under the GPL."])
        message = self.refusal()
        self.assertIn("no longer under SQLite's public-domain dedication alone", message)
        self.assertIn(f"{member['path']}: Copyright 2031 Example Corp. Licensed under the GPL.", message)
        for license in ("MIT", "Unlicense"):
            with self.subTest(license=license):
                member.update(license=license, statements=[])
                self.assertIn("no longer under SQLite's public-domain dedication alone", self.refusal())
        member.update(license=third_party_notices.SQLITE_LICENSE)
        for value in (None, "latest", ""):
            with self.subTest(bundled_version=value):
                crate["bundled_version"] = value
                self.assertIn("names no SQLite version", self.refusal())
        crate["bundled_version"] = "3.54.1"
        trio = crate["bundled_material"]
        for material in ([], trio[1:], [*trio, {**trio[0], "path": "sqlite3/wasm32-wasi-vfs.c"}],
                         [*trio, dict(trio[0])], [{**trio[0], "path": "sqlite3/another.c"}, *trio[1:]]):
            with self.subTest(paths=[each["path"] for each in material]):
                crate["bundled_material"] = material
                self.assertIn("the approval covers exactly", self.refusal())

    def test_sqlite_approval_covers_neither_an_undeclared_bundle_nor_another_owner_or_crate(self):
        self.sqlite()
        self.bundles.clear()
        self.assertIn("no approved declaration", self.refusal())
        document = read_json(self.root / licenses.POLICY)
        del document["bundled_material"]
        write_json(self.root / str(licenses.POLICY), document, indent=None)
        with self.assertRaisesRegex(licenses.LicensePolicyError, "no approved declaration"):
            licenses.check(self.root)
        self.sqlite()
        self.crates["apps/example"] = self.crates["."].copy()
        self.assertIn("(apps/example) has no approved declaration", self.refusal())
        self.crates["apps/example"] = []
        self.crates["."][0]["name"] = "other-bindings"
        self.assertIn("no approved declaration", self.refusal())

    def test_sqlite_material_approval_never_excepts_a_crates_own_spdx_license(self):
        crate = self.sqlite()
        crate["license"] = third_party_notices.SQLITE_LICENSE
        self.assertIn("a crate takes no exceptions", self.refusal())

    def test_sqlite_approval_refuses_unapproved_resolved_native_source_selections(self):
        self.sqlite()
        baseline = frozenset({"bundled", "bundled_bindings", "cc"})
        for feature in ("sqlcipher", "bundled-sqlcipher", "bundled-sqlcipher-vendored-openssl",
                        "wasm32-wasi-vfs", "in_gecko", "loadable_extension", "unknown-selector"):
            with self.subTest(feature=feature):
                self.sqlite_features.return_value = baseline | {feature}
                message = self.refusal()
                self.assertIn("unsupported native sources or build modes", message)
                self.assertIn(feature, message)
        self.sqlite_features.return_value = frozenset({"bundled_bindings", "cc"})
        self.assertIn("unsupported native sources", self.refusal())
        self.sqlite_features.side_effect = licenses.LicensePolicyError("resolution unavailable")
        self.assertIn("resolution unavailable", self.refusal())

    def test_bundled_declarations_refuse_invalid_or_widened_scopes(self):
        self.sqlite()
        original = copy.deepcopy(self.bundles[0])
        for field, value in (("scope", "apps/example"), ("scope", "../outside"),
                             ("crate", "other"), ("license", "Unlicense"),
                             ("license", third_party_notices.SQLITE_UNRECOGNISED),
                             ("approved", ""), ("reason", "")):
            with self.subTest(field=field, value=value):
                self.bundles = [{**original, field: value}]
                self.publish()
                with self.assertRaises(licenses.LicensePolicyError):
                    licenses.check(self.root)
        # An approval names no version, archive or file hashes, so none can narrow or widen it.
        for field, value in (("version", "0.40.0"), ("archive_sha256", "0" * 64),
                             ("files", {"sqlite3/sqlite3.c": "0" * 64})):
            with self.subTest(extra=field):
                self.bundles = [{**original, field: value}]
                self.publish()
                with self.assertRaisesRegex(licenses.LicensePolicyError, "holds exactly"):
                    licenses.check(self.root)
        self.bundles = [original, copy.deepcopy(original)]
        self.assertIn("declared twice", self.refusal())

    def test_material_without_a_declared_license_is_refused(self):
        self.write("apps/example/fixtures/capture.json", "{}\n")
        message = self.refusal()
        self.assertIn("apps/example/fixtures/capture.json is third-party material with no "
                      "declared license", message)

    def test_a_binary_named_like_a_notice_is_still_material(self):
        self.write("apps/example/fonts/LICENSE-glyphs.ttf", FONT)
        self.assertIn("apps/example/fonts/LICENSE-glyphs.ttf is third-party material",
                      self.refusal())

    def test_an_icon_needs_a_license_declaration(self):
        self.write("apps/example/icons/page.argb", b"\x00\x10\x20\xff")
        self.assertIn("apps/example/icons/page.argb is third-party material with no "
                      "declared license", self.refusal())
        self.declare("apps/example", {"fonts/Example.ttf": "MIT", "icons/page.argb": "MIT"})
        self.publish()
        self.check_all()

    def test_copyleft_material_needs_an_exception_naming_its_exact_file(self):
        self.declare("apps/example", {"fonts/Example.ttf": "OFL-1.1"})
        message = self.refusal()
        self.assertIn("apps/example/fonts/Example.ttf is declared 'OFL-1.1', which is not "
                      "permissive", message)
        self.assertIn("Only a person, never an agent, may approve an exception", message)

        self.except_file("apps/example/fonts/Example.ttf", "OFL-1.1")
        self.publish()
        self.check_all()

    def test_an_exception_stops_covering_a_changed_file(self):
        self.declare("apps/example", {"fonts/Example.ttf": "OFL-1.1"})
        self.except_file("apps/example/fonts/Example.ttf", "OFL-1.1")
        self.write("apps/example/fonts/Example.ttf", FONT + b" with a new glyph")
        self.assertIn("no longer has the content its exception", self.refusal())

    def test_an_exception_stops_covering_a_moved_file(self):
        self.declare("apps/example", {"fonts/Moved.ttf": "OFL-1.1"})
        self.except_file("apps/example/fonts/Example.ttf", "OFL-1.1")
        (self.root / "apps/example/fonts/Example.ttf").rename(
            self.root / "apps/example/fonts/Moved.ttf")
        message = self.refusal()
        self.assertIn("apps/example/fonts/Moved.ttf is declared 'OFL-1.1'", message)
        self.assertIn("excepts apps/example/fonts/Example.ttf, which is not declared", message)

    def test_an_exception_covers_only_the_license_it_approved(self):
        self.declare("apps/example", {"fonts/Example.ttf": "GPL-3.0-only"})
        self.except_file("apps/example/fonts/Example.ttf", "OFL-1.1")
        self.assertIn("but its exception in", self.refusal())

    def test_an_unnecessary_or_stale_exception_is_refused(self):
        self.except_file("apps/example/fonts/Example.ttf", "MIT")
        self.assertIn("needs no exception", self.refusal())

        self.exceptions.clear()
        self.except_file("apps/example/fonts/LICENSE", "OFL-1.1")
        self.assertIn("excepts apps/example/fonts/LICENSE, which is not declared", self.refusal())

    def allow_font_license(self, license="OFL-1.1"):
        self.font_licenses.append({"license": license, "approved": "2026-10-12",
                                   "reason": "Approved by the maintainer for this test."})

    def test_a_font_license_covers_a_font_file_in_a_fonts_directory_without_an_exception(self):
        self.declare("apps/example", {"fonts/Example.ttf": "OFL-1.1"})
        self.assertIn("is declared 'OFL-1.1', which is not permissive", self.refusal())

        self.allow_font_license()
        self.publish()
        self.check_all()

        # Every font format's signature counts, in any fonts directory of the scope.
        declared = {"fonts/Example.ttf": "OFL-1.1"}
        for name, signature in (("fonts/Open.otf", b"OTTO"), ("fonts/web/Web.woff2", b"wOF2"),
                                ("assets/fonts/Collection.ttc", b"ttcf")):
            self.write(f"apps/example/{name}", signature + b" outlines")
            declared[name] = "OFL-1.1"
        self.declare("apps/example", declared)
        self.check_all()

    def test_a_font_license_covers_nothing_but_font_files_in_a_fonts_directory(self):
        self.allow_font_license()
        self.write("apps/example/data/Glyphs.ttf", FONT)
        self.write("apps/example/fonts/metrics.json", "{}\n")
        self.write("apps/example/fonts/Disguised.ttf", b"PK\x03\x04 an archive")
        self.declare("apps/example", {
            "fonts/Example.ttf": "OFL-1.1",
            "data/Glyphs.ttf": "OFL-1.1",
            "fonts/metrics.json": "OFL-1.1",
            "fonts/Disguised.ttf": "OFL-1.1",
        })
        message = self.refusal()
        self.assertNotIn("apps/example/fonts/Example.ttf", message)
        self.assertIn("apps/example/data/Glyphs.ttf is declared 'OFL-1.1', which is not "
                      "permissive", message)
        self.assertIn("only as a font file in a fonts directory", message)
        self.assertIn("apps/example/fonts/metrics.json is declared 'OFL-1.1'", message)
        self.assertIn("apps/example/fonts/Disguised.ttf is declared 'OFL-1.1'", message)

    def test_a_font_license_needs_no_exception_and_reaches_no_crate(self):
        self.allow_font_license()
        self.declare("apps/example", {"fonts/Example.ttf": "OFL-1.1"})
        self.except_file("apps/example/fonts/Example.ttf", "OFL-1.1")
        self.assertIn("needs no exception", self.refusal())

        self.exceptions.clear()
        self.crates["apps/example"] = [{"name": "glyphs", "version": "1.0.0", "license": "OFL-1.1"}]
        self.assertIn("crate glyphs 1.0.0 (apps/example)", self.refusal())

    def test_an_allowed_font_license_records_one_license_with_its_approval(self):
        entry = {"license": "OFL-1.1", "approved": "2026-10-12", "reason": "Approved."}
        for fonts, refused in (
            ("OFL-1.1", "allowed_font_licenses must be a list"),
            ([dict(entry, license="OFL-1.1 OR MIT")], "must be one license identifier"),
            ([dict(entry, license=" OFL-1.1")], "must be one license identifier"),
            ([dict(entry, approved="12.10.26")], "needs its approval date"),
            ([dict(entry, reason=" ")], "needs its reason"),
            ([dict(entry, scope="fonts")], "holds exactly"),
            ([entry, entry], "must list distinct licenses"),
        ):
            with self.subTest(fonts=fonts):
                self.font_licenses = fonts
                self.publish()
                with self.assertRaisesRegex(licenses.LicensePolicyError, refused):
                    licenses.check(self.root)

    def app_exceptions(self, scope, entries):
        write_json(self.root / f"{scope}/{licenses.APP_EXCEPTIONS}",
                   {"schema": 1, "file_exceptions": entries}, indent=None)

    def app_exception(self, scope, relative, license):
        return self._file_exception(self.root / scope / relative, relative, license, approved="2026-10-02")

    def test_an_app_keeps_its_own_files_exceptions_inside_the_app(self):
        self.declare("apps/example", {"fonts/Example.ttf": "OFL-1.1"})
        self.app_exceptions("apps/example", [self.app_exception("apps/example", "fonts/Example.ttf", "OFL-1.1")])
        self.publish()
        self.check_all()

        self.write("apps/example/fonts/Example.ttf", FONT + b" with a new glyph")
        self.assertIn("no longer has the content its exception in "
                      f"apps/example/{licenses.APP_EXCEPTIONS} approved", self.refusal())

    def test_an_apps_exceptions_name_only_files_inside_the_app(self):
        self.declare("apps/example", {"fonts/Example.ttf": "OFL-1.1"})
        entry = self.app_exception("apps/example", "fonts/Example.ttf", "OFL-1.1")
        self.app_exceptions("apps/example", [dict(entry, path="../other/fonts/Example.ttf")])
        self.assertIn("must be a plain relative path", self.refusal())

        self.app_exceptions("apps/example", [dict(entry, path="fonts/Gone.ttf")])
        message = self.refusal()
        self.assertIn(f"apps/example/{licenses.APP_EXCEPTIONS} excepts apps/example/fonts/Gone.ttf, "
                      "which is not declared", message)

    def test_a_file_excepted_in_the_policy_and_its_app_is_refused(self):
        self.declare("apps/example", {"fonts/Example.ttf": "OFL-1.1"})
        self.except_file("apps/example/fonts/Example.ttf", "OFL-1.1")
        self.app_exceptions("apps/example", [self.app_exception("apps/example", "fonts/Example.ttf", "OFL-1.1")])
        self.assertIn("apps/example/fonts/Example.ttf is excepted twice", self.refusal())

    def test_only_a_repository_app_keeps_exceptions_of_its_own(self):
        self.app_exceptions(".", [])
        self.assertIn(f"keeps file exceptions outside a repository app", self.refusal())

    def test_a_declaration_for_something_that_is_not_material_is_refused(self):
        self.declare("apps/example", {"fonts/Example.ttf": "MIT", "fonts/Gone.ttf": "MIT"})
        self.assertIn("declares fonts/Gone.ttf, which is not third-party material",
                      self.refusal())

    def test_a_vendored_crate_is_held_to_its_own_manifest(self):
        self.write("third-party/patched/Cargo.toml",
                   '[package]\nname = "patched"\nversion = "0.1.0"\nlicense = "MIT"\n')
        self.write("third-party/patched/src/lib.rs", "pub fn patched() {}\n")
        self.publish()
        self.check_all()

        self.write("third-party/patched/Cargo.toml",
                   '[package]\nname = "patched"\nversion = "0.1.0"\nlicense = "GPL-2.0-only"\n')
        self.assertIn("crate patched 0.1.0 (third-party/patched)", self.refusal())

        self.write("third-party/patched/Cargo.toml",
                   '[package]\nname = "patched"\nversion = "0.1.0"\nlicense-file = "EULA"\n')
        self.assertIn("must declare an SPDX license and no license-file", self.refusal())

    def test_a_malformed_policy_is_refused(self):
        self.publish()
        policy = self.root / licenses.POLICY
        write_file(policy, '{"schema": 1, "schema": 1}')
        with self.assertRaisesRegex(licenses.LicensePolicyError, "duplicate key"):
            licenses.check(self.root)
        write_json(policy, {
            "schema": 1, "allowed_licenses": ["MIT"], "allowed_license_exceptions": [],
            "file_exceptions": [], "crate_exceptions": [],
        }, indent=None)
        with self.assertRaisesRegex(licenses.LicensePolicyError, "must hold exactly"):
            licenses.check(self.root)

    def test_the_command_reports_every_refusal_and_fails(self):
        self.crates["."].append({"name": "closed", "version": "1.0.0",
                                 "license": "LicenseRef-Proprietary"})
        self.crates["apps/example"].append({"name": "sealed", "version": "2.0.0",
                                            "license": "LicenseRef-Proprietary"})
        self.write("apps/example/fixtures/capture.json", "{}\n")
        self.publish()
        own = ["third_party_licenses.py", "check", "--root", str(self.root)]
        app = [*own, "--scope", "apps/example"]
        for arguments, reported in ((own, ("crate closed 1.0.0",)),
                                    (app, ("crate sealed 2.0.0", "capture.json is third-party material"))):
            error = io.StringIO()
            with mock.patch.object(sys, "argv", arguments), redirect_stderr(error):
                self.assertEqual(licenses.main(), 1)
            for text in reported:
                self.assertIn(text, error.getvalue())

        self.crates["."].clear()
        self.crates["apps/example"].clear()
        (self.root / "apps/example/fixtures/capture.json").unlink()
        self.publish()
        for arguments in (own, app):
            with mock.patch.object(sys, "argv", arguments):
                self.assertEqual(licenses.main(), 0)

    def test_crates_whose_licenses_cannot_be_read_are_refused_not_passed(self):
        with mock.patch.object(third_party_notices, "crate_licenses",
                               side_effect=ValueError("the archive of example 1.0.0 could not be fetched")):
            for scope in (None, "apps/example"):
                with self.subTest(scope=scope):
                    with self.assertRaisesRegex(licenses.LicensePolicyError,
                                                "the licenses its locked crates declare cannot be read: "
                                                "the archive of example 1.0.0 could not be fetched"):
                        licenses.check(self.root, scope)

    def test_seeddesk_and_each_app_are_checked_apart(self):
        # The app's job answers for what is in the app, SeedDesk's check for
        # everything else, so neither refuses the other's material.
        self.crates["."].append({"name": "closed", "version": "1.0.0", "license": "GPL-3.0-only"})
        self.write("apps/example/fixtures/capture.json", "{}\n")
        self.publish()
        with self.assertRaises(licenses.LicensePolicyError) as own:
            licenses.check(self.root)
        self.assertIn("crate closed 1.0.0 (.)", str(own.exception))
        self.assertNotIn("capture.json", str(own.exception))
        with self.assertRaises(licenses.LicensePolicyError) as app:
            licenses.check(self.root, "apps/example")
        self.assertIn("capture.json is third-party material", str(app.exception))
        self.assertNotIn("crate closed", str(app.exception))

    def test_an_exception_the_policy_keeps_for_an_apps_file_is_that_apps_to_answer(self):
        self.declare("apps/example", {"fonts/Example.ttf": "OFL-1.1"})
        self.except_file("apps/example/fonts/Example.ttf", "OFL-1.1")
        self.publish()
        self.check_all()
        # Stale within the app: its own job says so, SeedDesk's check does not.
        self.declare("apps/example", {"fonts/Example.ttf": "MIT"})
        self.publish()
        licenses.check(self.root)
        with self.assertRaisesRegex(licenses.LicensePolicyError, "needs no exception"):
            licenses.check(self.root, "apps/example")
        # An exception for an app that no longer exists is nobody's but SeedDesk's.
        self.exceptions[0]["path"] = "apps/removed/fonts/Example.ttf"
        self.publish()
        with self.assertRaisesRegex(licenses.LicensePolicyError, "excepts apps/removed/fonts/Example.ttf"):
            licenses.check(self.root)

    def test_a_scope_that_is_no_app_is_refused(self):
        for scope in (".", "crates/apps/shared", "apps/missing"):
            with self.subTest(scope=scope):
                with self.assertRaisesRegex(licenses.LicensePolicyError, "is not a repository app's notice scope"):
                    licenses.check(self.root, scope)
