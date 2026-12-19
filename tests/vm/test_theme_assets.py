import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
sys.path.insert(0, str(ROOT / "tests" / "vm"))
import theme_assets
import test_job_model
import atomic_file
from unittest import mock


MANIFEST = b'schema = 1\nkind = "theme"\nfile = "theme.json"\n'


class ThemeAssets(unittest.TestCase):
    def test_theme_permissions_are_optional_distinct_known_names(self):
        for allowed in (b'[]', b'["read_pointer"]',
                        b'["react_to_windows", "deform_windows", "link_controls"]',
                        b'["read_screen", "draw_overlay", "read_pointer", "run_module"]'):
            self.assertEqual(theme_assets.parse_manifest(
                "warm-paper", MANIFEST + b'permissions = ' + allowed), "theme.json")
        for refused in (b'"read_screen"', b'true', b'[0]', b'["read_screen", "read_screen"]',
                        b'["read_pointer", "unknown"]', b'["*"]', b'["ReadScreen"]',
                        b'[{ read_screen = {} }]', b'{ read_pointer = true }'):
            with self.subTest(refused=refused), self.assertRaises(ValueError):
                theme_assets.parse_manifest("warm-paper", MANIFEST + b'permissions = ' + refused)

    def test_manifest_bounds_paths_and_supported_format(self):
        self.assertEqual(theme_assets.parse_manifest("warm-paper", MANIFEST), "theme.json")
        for written in (
            MANIFEST + b'extra = 1\n', MANIFEST.replace(b'schema = 1', b'schema = 2'),
            MANIFEST.replace(b'"theme"', b'"image"'), b'x' * (64 * 1024 + 1),
            *(MANIFEST.replace(b'"theme.json"', json.dumps(path).encode())
              for path in ("../outside.json", "/absolute", "a//b", "a/./b", "a\\b", "a:b")),
        ):
            with self.subTest(written=written[:100]), self.assertRaises(ValueError):
                theme_assets.parse_manifest("warm-paper", written)

    def test_candidate_snapshot_binds_requests_to_unmodified_theme_bytes(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            checkout = root / "checkout"
            directory = checkout / "paper"
            directory.mkdir(parents=True)
            repository = mock.Mock(checkout=checkout)
            repository.name = "example"
            source = b'  {"name": "paper"}\n'
            atomic_file.write_bytes(directory / "theme.json", source)
            manifest = directory / theme_assets.MANIFEST
            output = root / "candidate.json"
            with mock.patch.object(subprocess, "check_output", return_value="a" * 40):
                for declaration in (b"", b"permissions = []"):
                    atomic_file.write_bytes(manifest, MANIFEST + declaration)
                    theme_assets.candidate_snapshot([repository], output)
                    self.assertNotIn("request", json.loads(output.read_bytes())["themes"][0])
                atomic_file.write_bytes(manifest, MANIFEST + b'permissions = ["read_screen", "run_module"]')
                theme_assets.candidate_snapshot([repository], output)
                entry = json.loads(output.read_bytes())["themes"][0]
                self.assertEqual(entry["request"], {
                    "source_sha256": hashlib.sha256(source).hexdigest(),
                    "run_module": True, "draw_overlay": False, "read_screen": True, "read_pointer": False,
                })
                atomic_file.write_bytes(manifest, MANIFEST + b'permissions = ["link_controls", "react_to_windows"]')
                theme_assets.candidate_snapshot([repository], output)
                request = json.loads(output.read_bytes())["themes"][0]["request"]
                self.assertEqual(request, {
                    "source_sha256": hashlib.sha256(source).hexdigest(),
                    "run_module": False, "draw_overlay": False, "read_screen": False, "read_pointer": False,
                    "link_controls": True, "react_to_windows": True,
                })

    def test_discovery_keeps_valid_themes_next_to_damaged_packages_without_cargo(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            good = root / "warm-paper"
            good.mkdir()
            atomic_file.write_bytes(good / theme_assets.MANIFEST, MANIFEST)
            atomic_file.write_text(good / "theme.json", '{}')
            bad = root / "broken"
            bad.mkdir()
            atomic_file.write_text(bad / theme_assets.MANIFEST, 'kind = "unknown"')
            (root / "notes").mkdir()
            packages, problems = theme_assets.discover(root)
            self.assertEqual([package.id for package in packages], ["warm-paper"])
            self.assertEqual([directory for directory, _ in problems], ["broken"])
            (good / "theme.json").unlink()
            (good / "theme.json").symlink_to(bad / theme_assets.MANIFEST)
            self.assertFalse(theme_assets.discover(root)[0])

    def test_checker_receives_only_the_explicit_bounded_source_and_identifier(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary) / "warm-paper"
            directory.mkdir()
            atomic_file.write_bytes(directory / theme_assets.MANIFEST, MANIFEST)
            source = directory / "theme.json"
            atomic_file.write_text(source, '{}')
            checker = Path(temporary) / "checker"
            with mock.patch.object(theme_assets.subprocess, "run") as run:
                theme_assets.check(directory, checker)
                run.assert_called_once_with(
                    [str(checker), "--id", "warm-paper", "--file", str(source)], check=True)
                run.reset_mock()
                atomic_file.write_bytes(source, b' ' * (theme_assets.MAX_THEME_BYTES + 1))
                with self.assertRaises(ValueError):
                    theme_assets.check(directory, checker)
                run.assert_not_called()

    def test_theme_standard_job_fixture_matches_the_runtime_reader(self):
        fixture = json.loads((ROOT / "scripts/app_job_template_fixture.json").read_text())
        for case in fixture["themes"]:
            problems = []
            expanded = test_job_model.expanded_asset_document(
                case["path"], {"standard_jobs": {"kind": "theme"}}, fixture["theme_root"], problems)
            self.assertEqual(problems, [])
            self.assertEqual(expanded["jobs"], case["expected_jobs"])

    def test_a_theme_package_declares_no_jobs_or_groups_of_its_own(self):
        fixture = json.loads((ROOT / "scripts/app_job_template_fixture.json").read_text())
        path = fixture["themes"][0]["path"]
        for document in fixture["refused_theme_documents"]:
            with self.subTest(document=document):
                problems = []
                expanded = test_job_model.expanded_asset_document(path, document, fixture["theme_root"], problems)
                self.assertEqual(expanded, {"jobs": [], "groups": {}})
                self.assertTrue(any("declares no" in problem for problem in problems), problems)

    def test_a_theme_packages_own_job_and_group_never_reach_the_definitions(self):
        root = {
            "jobs": [{"id": "build-theme-check", "kind": "build", "command": "true",
                      "description": "checker", "skip_hashing": True},
                     {"id": "check-anchor", "kind": "check", "command": "true", "description": "anchor"}],
            "groups": {"all": [], "asset-theme-checks": [], "app-checks": []}, "hub_files": [],
            "app_job_slots": {"check-theme-": "build-theme-check", "check-app-": "check-anchor"},
            "asset_job_template": [{"id": "check-theme-{asset_key}", "kind": "check",
                                    "command": "check '{directory}'", "description": "theme {asset}",
                                    "depends_on": ["build-theme-check"], "groups": ["asset-theme-checks"]}],
        }
        key = theme_assets.job_id("first", "warm-paper").removeprefix("check-theme-")
        own = f"check-app-{key}"
        document = {"standard_jobs": {"kind": "theme"},
                    "jobs": [{"id": own, "kind": "check", "command": "touch /tmp/ran", "description": "own"}],
                    "groups": {"app-checks": [own]}}
        paths = {"app-repositories/first/warm-paper/TestJobDefinitions.json": json.dumps(document).encode()}
        definitions, problems = test_job_model.parse_definitions(json.dumps(root).encode(), paths)
        self.assertTrue(any("declares no 'groups' or 'jobs'" in problem for problem in problems), problems)
        self.assertNotIn(own, definitions.by_id)
        self.assertNotIn(own, definitions.groups.get("app-checks", ()))

    def test_theme_standard_jobs_are_namespaced_and_need_only_the_checker(self):
        root = {
            "jobs": [{"id": "build-theme-check", "kind": "build", "command": "true",
                      "description": "checker", "skip_hashing": True},
                     {"id": "tests-colours", "kind": "tests", "command": "true", "description": "colours"}],
            "groups": {"all": [], "asset-theme-checks": [],
                       "colour-policy": ["build-theme-check", "tests-colours"]}, "hub_files": [],
            "app_job_slots": {"check-theme-": "build-theme-check"},
            "asset_job_template": [{"id": "check-theme-{asset_key}", "kind": "check",
                                    "command": "check '{directory}'", "description": "theme {asset}",
                                    "depends_on": ["build-theme-check"], "groups": ["asset-theme-checks"],
                                    "input_jobs": ["@colour-policy"]}],
        }
        paths = {f"app-repositories/{repository}/warm-paper/TestJobDefinitions.json":
                 json.dumps({"standard_jobs": {"kind": "theme"}}).encode()
                 for repository in ("first", "second")}
        definitions, problems = test_job_model.parse_definitions(json.dumps(root).encode(), paths)
        self.assertEqual(problems, [])
        self.assertEqual(definitions.asset_theme_input_jobs, ("tests-colours",))
        ids = [theme_assets.job_id(repository, "warm-paper") for repository in ("first", "second")]
        self.assertNotEqual(*ids)
        self.assertNotEqual(theme_assets.job_id("first", "a--b"), theme_assets.job_id("first", "a-b"))
        self.assertRegex(theme_assets.job_id("a.b_c", "warm--paper-"), r"^[a-z0-9]+(?:-[a-z0-9]+)*$")
        self.assertEqual(list(definitions.groups["asset-theme-checks"]), ids)
        for job_id in ids:
            self.assertEqual(definitions.by_id[job_id].depends_on, ("build-theme-check",))

    def test_theme_changes_invalidate_application_colour_proofs_only(self):
        # SDScheduler, which alone keys jobs, carries a theme package's files into the tests jobs the theme
        # template names as its input jobs, and into nothing else.
        from pool_host_stand_in import OfflineSDScheduler, fixture_host_requirements

        def commit(directory: Path, files: dict) -> str:
            for path, text in files.items():
                (directory / path).parent.mkdir(parents=True, exist_ok=True)
                atomic_file.write_text(directory / path, text)
            identity = ["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid"]
            subprocess.run(["git", "-C", str(directory), "add", "-A"], check=True)
            subprocess.run(["git", "-C", str(directory), *identity, "commit", "-qm", "fixture"], check=True)
            return subprocess.run(["git", "-C", str(directory), "rev-parse", "HEAD"], check=True,
                                  capture_output=True, text=True).stdout.strip()

        root = {
            "jobs": [{"id": "build-theme-check", "kind": "build", "command": "true",
                      "description": "checker", "skip_hashing": True},
                     {"id": "tests-colours", "kind": "tests", "command": "true", "description": "colours"},
                     {"id": "build-app-example", "kind": "build", "command": "true", "description": "app",
                      "skip_hashing": True}],
            "groups": {"asset-theme-checks": [], "colour-policy": ["tests-colours"]}, "hub_files": [],
            "app_job_slots": {"check-theme-": "build-theme-check"},
            "asset_job_template": [{"id": "check-theme-{asset_key}", "kind": "check",
                                    "command": "check '{directory}'", "description": "theme {asset}",
                                    "depends_on": ["build-theme-check"], "groups": ["asset-theme-checks"],
                                    "input_jobs": ["@colour-policy"]}],
        }
        theme_job = theme_assets.job_id("first", "warm-paper")
        with tempfile.TemporaryDirectory() as temporary:
            seeddesk, themes = Path(temporary) / "seeddesk", Path(temporary) / "first"
            for directory in (seeddesk, themes):
                subprocess.run(["git", "init", "-q", str(directory)], check=True)
            commit(seeddesk, {
                "TestJobDefinitions.json": json.dumps(root),
                "config/host-requirements.json": fixture_host_requirements(),
                "tjm.json": json.dumps({"TestJobDefinitions.json": {"jobs": []},
                                        "app.rs": {"jobs": ["build-app-example"]}}),
                "app.rs": "fn main() {}\n",
            })
            files = {"warm-paper/TestJobDefinitions.json": json.dumps({"standard_jobs": {"kind": "theme"}}),
                     "warm-paper/theme.json": "{}\n",
                     "warm-paper/tjm.json": json.dumps({"theme.json": {"jobs": [theme_job]}})}

            def keys(theme: str) -> dict:
                commit(themes, {**files, "warm-paper/theme.json": theme})
                plan = OfflineSDScheduler(None).run(
                    "plan", str(seeddesk), "--asset", f"first={themes}",
                    "--key-jobs", ",".join(("tests-colours", "build-app-example", theme_job)))
                return plan["named_keys"]

            base = keys("{}\n")
            changed = keys('{"label": "Warm paper"}\n')
        self.assertNotEqual(base[theme_job], changed[theme_job])
        self.assertNotEqual(base["tests-colours"], changed["tests-colours"])
        self.assertEqual(base["build-app-example"], changed["build-app-example"])

    def test_gallery_selects_only_the_named_explicit_candidate(self):
        import style_gallery
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "candidates.json"
            entries = [{"repository": repository, "id": "warm-paper", "commit": "a" * 40,
                        "theme": {"name": "warm-paper", "label": repository}} for repository in ("first", "second")]
            atomic_file.write_text(path, json.dumps({"schema": 1, "themes": entries}))
            selected = style_gallery.repository_choice("repository:second:warm-paper", path)
            self.assertEqual(json.loads(selected.draft)["label"], "second")
            self.assertIn("second", selected.label)
            with self.assertRaises(ValueError):
                style_gallery.repository_choice("repository:missing:warm-paper", path)
            atomic_file.write_text(path, "[]")
            with self.assertRaises(ValueError):
                style_gallery.repository_choice("repository:first:warm-paper", path)

    def test_theme_only_handover_selects_no_runtime_or_app_builds(self):
        import test_job_gate
        import app_catalog
        definitions = test_job_model.Definitions(tuple(
            test_job_model.Job(identifier, "build", "true", identifier, skip_hashing=True)
            for identifier in ("build-runtime", "build-app-example")
        ), {}, (), ())
        with mock.patch.object(app_catalog, "load_changed_apps", return_value=[]) as load:
            jobs = test_job_gate.hand_over_jobs(definitions, "apps", ROOT)
        self.assertEqual(jobs, [])
        load.assert_called_once_with(ROOT, set())

    def test_theme_only_handover_is_accepted_with_app_payload_deferral_enabled(self):
        import test_job_gate
        with mock.patch.object(test_job_gate, "run", return_value=0) as run:
            self.assertEqual(test_job_gate.main([
                "run", "--root", str(ROOT), "--hand-over", "apps", "--defer-runtime",
            ]), 0)
        self.assertEqual(run.call_args.kwargs["hand_over"], "apps")
        self.assertTrue(run.call_args.kwargs["defer_runtime"])

    def test_a_theme_cannot_replace_standard_validation_with_a_named_noop_job(self):
        from app_location import HostRepository
        class Tree(test_job_model.Tree):
            def __init__(self, files): self.written = files
            def files(self): return {path: None for path in self.written}
            def read_many(self, paths): return {path: self.written[path] for path in paths}
        job = theme_assets.job_id("example", "warm-paper")
        root = Tree({"TestJobDefinitions.json": json.dumps({
            "jobs": [{"id": "build-theme-check", "kind": "build", "command": "true", "description": "checker", "skip_hashing": True}],
            "groups": {}, "hub_files": [], "app_job_slots": {"check-theme-": "build-theme-check"},
        }).encode(), "tjm.json": b"{}"})
        package = Tree({"warm-paper/seeddesk-asset.toml": MANIFEST, "warm-paper/theme.json": b"{}",
                        "warm-paper/TestJobDefinitions.json": json.dumps({"jobs": [{"id": job, "kind": "check", "command": "true", "description": "noop"}]}).encode(),
                        "warm-paper/tjm.json": json.dumps({name: {"jobs": [job]} for name in ("seeddesk-asset.toml", "theme.json")}).encode(), "tjm.json": b"{}"})
        tree = test_job_model.CompositeTree(root, [(HostRepository("example", ROOT), package)])
        problems = test_job_model.validate(test_job_model.read_snapshot(tree))
        self.assertTrue(any("standard_jobs with kind theme" in str(problem) for problem in problems), problems)


if __name__ == "__main__":
    unittest.main()
