"""Enforces MIT on SeedDesk-owned material while keeping third-party license notices intact outside
the validator. Both app_catalog.py and per-app check-app-<id> jobs (scripts/app_checks.py) run this
validator so no job subset can bypass the policy.
"""

import contextlib
import io
from pathlib import Path
import sys
import tempfile
import unittest
from unittest import mock


ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
import app_catalog  # noqa: E402
import license_policy  # noqa: E402
import atomic_file


class LicensePolicyTests(unittest.TestCase):
    def fixture(self, temporary: str) -> Path:
        root = Path(temporary)
        (root / "apps/example").mkdir(parents=True)
        (root / "protocols").mkdir()
        atomic_file.write_text(root / "LICENSE",
            license_policy.MIT_LICENSE, encoding="utf-8"
        )
        atomic_file.write_text(root / "Cargo.toml",
            '[package]\nname = "seeddesk"\nversion = "0.1.0"\n'
            'license = "MIT"\n',
            encoding="utf-8",
        )
        atomic_file.write_text(root / "apps/example/Cargo.toml",
            '[package]\nname = "example"\nversion = "0.1.0"\n'
            'license = "MIT"\n',
            encoding="utf-8",
        )
        atomic_file.write_text(root / "protocols/seeddesk-example-v1.xml",
            "<protocol name=\"seeddesk_example_v1\">\n"
            f"{license_policy.PROTOCOL_NOTICE}\n"
            "  <interface name=\"seeddesk_example_v1\" version=\"1\"/>\n"
            "</protocol>\n",
            encoding="utf-8",
        )
        return root

    def test_repository_obeys_the_mit_policy(self) -> None:
        license_policy.validate_license_policy(ROOT)

    def test_a_legacy_license_file_declaration_is_refused(self) -> None:
        for manifest, validate in (
            ("Cargo.toml", license_policy.validate_license_policy),
            ("apps/example/Cargo.toml", lambda root: license_policy.validate_app_license(root / "apps/example")),
        ):
            with self.subTest(manifest=manifest), tempfile.TemporaryDirectory() as temporary:
                root = self.fixture(temporary)
                path = root / manifest
                atomic_file.write_text(path,
                    path.read_text(encoding="utf-8").replace(
                        'license = "MIT"', 'license-file = "../../LICENSE"'
                    ),
                    encoding="utf-8",
                )
                with self.assertRaisesRegex(
                    license_policy.LicensePolicyError, "must declare only license"
                ):
                    validate(root)

    def test_an_apps_own_packages_and_protocol_copies_are_its_own_jobs(self) -> None:
        # SeedDesk's check reads nothing of an app, so it passes over what the
        # app's own check refuses: the app's manifest and protocol copy.
        with tempfile.TemporaryDirectory() as temporary:
            root = self.fixture(temporary)
            app = root / "apps/example"
            atomic_file.write_text(app / "Cargo.toml",
                '[package]\nname = "example"\nversion = "0.1.0"\nlicense = "GPL-3.0-only"\n')
            license_policy.validate_license_policy(root)
            with self.assertRaisesRegex(license_policy.LicensePolicyError, "must declare only license"):
                license_policy.validate_app_license(app)
            atomic_file.write_text(app / "Cargo.toml",
                '[package]\nname = "example"\nversion = "0.1.0"\nlicense = "MIT"\n')
            license_policy.validate_app_license(app)
            atomic_file.write_text(app / "seeddesk-example-v1.xml",
                "<protocol name=\"seeddesk_example_v1\"><copyright>Mine.</copyright></protocol>\n")
            license_policy.validate_license_policy(root)
            with self.assertRaisesRegex(license_policy.LicensePolicyError, "lacks the Brotcrunsher MIT license"):
                license_policy.validate_app_license(app)

    def test_a_restrictive_protocol_notice_is_refused(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = self.fixture(temporary)
            protocol = root / "protocols/seeddesk-example-v1.xml"
            atomic_file.write_text(protocol,
                protocol.read_text(encoding="utf-8").replace(
                    license_policy.PROTOCOL_NOTICE,
                    "  <copyright>All rights reserved; no permission granted.</copyright>",
                ),
                encoding="utf-8",
            )
            with self.assertRaisesRegex(
                license_policy.LicensePolicyError, "lacks the Brotcrunsher MIT license"
            ):
                license_policy.validate_license_policy(root)

    def test_app_catalog_enforces_the_policy_on_the_app_only_route(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = self.fixture(temporary)
            manifest = root / "Cargo.toml"
            atomic_file.write_text(manifest,
                manifest.read_text(encoding="utf-8").replace(
                    'license = "MIT"', 'license-file = "../../LICENSE"'
                ),
                encoding="utf-8",
            )
            arguments = mock.Mock(
                root=root,
                target_directory=root / "target",
                command="validate",
                wrapper=None,
                build_id=None,
                user_app=[],
            )
            errors = io.StringIO()
            with mock.patch.object(app_catalog, "_arguments", return_value=arguments):
                with contextlib.redirect_stderr(errors):
                    self.assertEqual(app_catalog.main(), 1)
            self.assertIn("must declare only license", errors.getvalue())

    def test_vendored_mit_license_is_preserved(self) -> None:
        backend_manifest = ROOT / "third-party/wayland-backend/Cargo.toml"
        backend_notice = ROOT / "third-party/wayland-backend/LICENSE.txt"
        self.assertIn('license = "MIT"', backend_manifest.read_text(encoding="utf-8"))
        self.assertIn(
            "Permission is hereby granted",
            backend_notice.read_text(encoding="utf-8"),
        )
