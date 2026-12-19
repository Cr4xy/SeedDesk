from __future__ import annotations

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest import mock


ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, os.fspath(ROOT / "scripts"))
import app_test_plan  # noqa: E402
import atomic_file


class ApplicationGraphTests(unittest.TestCase):
    def applications(self, root: Path, *identifiers: str) -> tuple[SimpleNamespace, ...]:
        return tuple(
            SimpleNamespace(
                identifier=identifier,
                directory=root / "apps" / identifier,
                cargo_manifest=root / "apps" / identifier / "Cargo.toml",
            )
            for identifier in identifiers
        )

    def test_resolved_shared_test_identity_includes_closure_features_profile_lock_and_source(
        self,
    ) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary).resolve()
            app = self.applications(root, "alpha")[0]
            app.directory.mkdir(parents=True)
            shared = root / "crates/apps/seeddesk-app-ui"
            shared.mkdir(parents=True)
            manifest = app.cargo_manifest
            atomic_file.write_text(manifest,
                '[package]\nname = "alpha"\nversion = "0.1.0"\n'
                '[profile.release]\nopt-level = 2\n',
                encoding="utf-8",
            )
            shared_manifest = shared / "Cargo.toml"
            atomic_file.write_text(shared_manifest,
                '[package]\nname = "seeddesk-app-ui"\nversion = "0.1.0"\n',
                encoding="utf-8",
            )
            source = "registry+https://github.com/rust-lang/crates.io-index"
            lockfile = app.directory / "Cargo.lock"

            def write_lock(checksum: str) -> None:
                atomic_file.write_text(lockfile,
                    "version = 3\n"
                    "[[package]]\nname = \"alpha\"\nversion = \"0.1.0\"\n"
                    "[[package]]\nname = \"seeddesk-app-ui\"\nversion = \"0.1.0\"\n"
                    "dependencies = [\"dep\"]\n"
                    "[[package]]\nname = \"dep\"\nversion = \"1.0.0\"\n"
                    f"source = \"{source}\"\nchecksum = \"{checksum}\"\n",
                    encoding="utf-8",
                )

            app_id = f"path+file://{app.directory}#alpha@0.1.0"
            shared_id = f"path+file://{shared}#seeddesk-app-ui@0.1.0"
            dependency_id = f"{source}#dep@1.0.0"
            metadata = {
                "packages": [
                    {
                        "id": app_id,
                        "name": "alpha",
                        "version": "0.1.0",
                        "source": None,
                        "manifest_path": os.fspath(manifest),
                    },
                    {
                        "id": shared_id,
                        "name": "seeddesk-app-ui",
                        "version": "0.1.0",
                        "source": None,
                        "manifest_path": os.fspath(shared_manifest),
                    },
                    {
                        "id": dependency_id,
                        "name": "dep",
                        "version": "1.0.0",
                        "source": source,
                        "manifest_path": "/registry/dep/Cargo.toml",
                    },
                ],
                "workspace_members": [app_id],
                "resolve": {
                    "nodes": [
                        {
                            "id": app_id,
                            "features": [],
                            "deps": [{"name": "ui", "pkg": shared_id, "dep_kinds": []}],
                        },
                        {
                            "id": shared_id,
                            "features": ["first"],
                            "deps": [{"name": "dep", "pkg": dependency_id, "dep_kinds": []}],
                        },
                        {"id": dependency_id, "features": [], "deps": []},
                    ]
                },
            }

            def load() -> tuple[app_test_plan.ApplicationGraph, list[str]]:
                command: list[str] = []
                observed_pass_fds: list[tuple[int, ...]] = []

                def metadata_run(arguments: list[str], **kwargs: object):
                    command.extend(arguments)
                    observed_pass_fds.append(kwargs["pass_fds"])
                    return subprocess.CompletedProcess(
                        arguments, 0, stdout=json.dumps(metadata) + "\n"
                    )

                with (
                    mock.patch.dict(
                        os.environ,
                        {app_test_plan.ATTEMPT_REQUIRED_ENVIRONMENT: "1"},
                    ),
                    mock.patch.object(
                        app_test_plan,
                        "inherited_attempt_descriptors",
                        return_value=(47,),
                    ),
                    mock.patch.object(
                        app_test_plan.subprocess, "run", side_effect=metadata_run
                    ),
                ):
                    graph = app_test_plan.load_application_graph(
                        root,
                        root / "target/alpha",
                        Path("/trusted/cargo.sh"),
                        app,
                        cargo_jobs=2,
                    )
                self.assertEqual(observed_pass_fds, [(47,)])
                return graph, command

            write_lock("1" * 64)
            first, command = load()
            self.assertEqual(
                first.local_input_directories,
                ("apps/alpha", "crates/apps/seeddesk-app-ui"),
            )
            self.assertEqual([item.package for item in first.shared_tests], ["seeddesk-app-ui"])
            self.assertIn("--app-cargo-jobs", command)
            self.assertIn("--locked", command)

            write_lock("2" * 64)
            different_lock, _ = load()
            self.assertNotEqual(
                first.shared_tests[0].fingerprint,
                different_lock.shared_tests[0].fingerprint,
            )

            write_lock("1" * 64)
            metadata["resolve"]["nodes"][1]["features"] = ["second"]
            different_features, _ = load()
            self.assertNotEqual(
                first.shared_tests[0].fingerprint,
                different_features.shared_tests[0].fingerprint,
            )

            metadata["resolve"]["nodes"][1]["features"] = ["first"]
            atomic_file.write_text(manifest,
                '[package]\nname = "alpha"\nversion = "0.1.0"\n'
                '[profile.release]\nopt-level = 3\n',
                encoding="utf-8",
            )
            different_profile, _ = load()
            self.assertNotEqual(
                first.shared_tests[0].fingerprint,
                different_profile.shared_tests[0].fingerprint,
            )

            alternate_shared = root / "crates/apps/alternate-app-ui"
            alternate_shared.mkdir()
            alternate_manifest = alternate_shared / "Cargo.toml"
            atomic_file.write_text(alternate_manifest,
                '[package]\nname = "seeddesk-app-ui"\nversion = "0.1.0"\n',
                encoding="utf-8",
            )
            alternate_shared_id = (
                f"path+file://{alternate_shared}#seeddesk-app-ui@0.1.0"
            )
            metadata["packages"][1]["id"] = alternate_shared_id
            metadata["packages"][1]["manifest_path"] = os.fspath(alternate_manifest)
            metadata["resolve"]["nodes"][0]["deps"][0]["pkg"] = alternate_shared_id
            metadata["resolve"]["nodes"][1]["id"] = alternate_shared_id
            different_source, _ = load()
            self.assertNotEqual(
                different_profile.shared_tests[0].fingerprint,
                different_source.shared_tests[0].fingerprint,
            )

            metadata["resolve"]["nodes"][1]["deps"] = []
            different_closure, _ = load()
            self.assertNotEqual(
                different_source.shared_tests[0].fingerprint,
                different_closure.shared_tests[0].fingerprint,
            )
