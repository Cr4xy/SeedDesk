import contextlib
import importlib.util
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch
import wave

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
import atomic_file  # noqa: E402
spec = importlib.util.spec_from_file_location("footage", ROOT / "scripts/footage.py")
footage = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = footage
spec.loader.exec_module(footage)


VIDEO = {"file": "footage.mkv", "codec": "ffv1", "width": 640, "height": 480,
         "rate": {"numerator": 60000, "denominator": 1000}, "frames": 120}
#: As long as VIDEO: two seconds.
AUDIO = {"file": "footage.wav", "codec": "pcm_s16le", "rate": 48000, "channels": 2, "samples": 96000, "sha256": "…"}


def write_sound(directory: Path, samples: int = 96000) -> None:
    held = io.BytesIO()
    with wave.Wave_write(held) as sound:
        sound.setnchannels(2)
        sound.setsampwidth(2)
        sound.setframerate(48000)
        sound.writeframes(bytes(4 * samples))
    atomic_file.write_bytes(directory / "footage.wav", held.getvalue())


def recorded_by(output: Path):
    ran = []

    def run(command, added):
        ran.append(command)
        if "--frame-directory" in command and added.get("SEEDDESK_TEST_JOB_ONLY") != footage.CHECK_TEST:
            directory = Path(command[command.index("--frame-directory") + 1])
            atomic_file.write_text(directory / "footage.json",
                                   json.dumps({"video": VIDEO, "audio": AUDIO, "marks": [], "layouts": [],
                                               "frames": []}),
                                   encoding="utf-8")
            atomic_file.write_bytes(directory / "footage.mkv", b"v" * 2_500_000)
            write_sound(directory)
        return 0

    return ran, run


class Footage(unittest.TestCase):
    def setUp(self):
        # A recording outside make focused, unless a test says otherwise: `make focused` itself sets the variable
        # for every command it runs, this test job among them.
        environment = patch.dict(os.environ)
        environment.start()
        self.addCleanup(environment.stop)
        os.environ.pop(footage.FOCUSED_EXPORT, None)

    def test_a_script_declares_its_apps_once_each_in_order(self):
        text = (
            "display 1920x1080@60\n"
            "app notepad calculator  # the two windows\n"
            "  app calculator settings\n"
            'type "app paint"\n'
        )
        self.assertEqual(footage.declared_apps(text), ["notepad", "calculator", "settings"])

    def test_an_app_without_an_adapter_is_refused_before_anything_builds(self):
        with self.assertRaisesRegex(footage.FootageError, "no adapter starts spreadsheet"):
            footage.declared_apps("app spreadsheet\n")

    def test_the_recorders_apps_are_one_list(self):
        # script.rs embeds the same file, so a listed app is one the recorder reads.
        self.assertEqual(list(footage.ADAPTERS), json.loads((ROOT / "footage/apps.json").read_text(encoding="utf-8")))
        self.assertIn('include_str!("../../../footage/apps.json")',
                      (ROOT / "src/compositor/footage/script.rs").read_text(encoding="utf-8"))
        for app in footage.ADAPTERS:
            if app != footage.MUTATOR:
                footage.footage_feature(ROOT / "apps" / app / "Cargo.toml")

    def repository(self, directory: Path) -> Path:
        app = directory / "checkout" / "demo-notes"
        app.mkdir(parents=True)
        atomic_file.write_text(app / "seeddesk-app.toml",
                               'schema = 1\nid = "demo-notes"\ntitle = "Demo notes"\n'
                               'description = "A demo of notes"\nkeywords = ["notes"]\nbinary = "demo-notes"\n'
                               "width = 640\nheight = 480\n", encoding="utf-8")
        atomic_file.write_text(app / "Cargo.toml",
                               '[package]\nname = "demo-notes"\nversion = "0.1.0"\nedition = "2021"\n[workspace]\n'
                               '[dependencies]\nseeddesk-app-window = "*"\n', encoding="utf-8")
        atomic_file.write_text(app / "Cargo.lock", "version = 4\n", encoding="utf-8")
        atomic_file.write_text(app / "Makefile", "include $(SEEDDESK_ROOT)/scripts/app.mk\n", encoding="utf-8")
        for command in (["init", "-q"], ["add", "-A"],
                        ["-c", "user.name=t", "-c", "user.email=t@example.invalid", "commit", "-qm", "apps"]):
            subprocess.run(["git", "-C", str(directory / "checkout"), *command], check=True)
        listed = directory / "repositories.json"
        atomic_file.write_text(listed, json.dumps({"schema": 1, "repositories": [
            {"name": "demo", "checkout": str(directory / "checkout")}]}), encoding="utf-8")
        os.environ["SEEDDESK_APP_REPOSITORIES"] = str(listed)
        return app

    def test_a_repositorys_app_is_built_through_its_own_makefile_and_named_to_the_recorder(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary).resolve()
            app = self.repository(directory)
            named = "repository:demo:demo-notes"
            self.assertEqual(footage.declared_apps(f"app {named} calculator\n"), [named, "calculator"])
            command, added = footage.commands(ROOT, [named], ROOT / ".artifacts/footage/demo")[3]
            self.assertEqual(added, {})
            target = ROOT / "target/seeddesk-app-targets/repository-demo-demo-notes-footage"
            self.assertEqual(command, ["./scripts/cargo.sh", "--app-directory", str(app), "--target-dir", str(target),
                                       "footage"])
            printed = io.StringIO()
            with contextlib.redirect_stdout(printed):
                self.assertEqual(footage.main(["--feature-of", str(app / "Cargo.toml")]), 0)
            self.assertEqual(printed.getvalue(), "seeddesk-app-window/footage\n")
            drawing = directory / "drawing.toml"
            atomic_file.write_text(drawing, '[dependencies]\nseeddesk-app-window = "*"\nseeddesk-app-gpu = "*"\n',
                                   encoding="utf-8")
            self.assertEqual(footage.footage_feature(drawing),
                             "seeddesk-app-window/footage,seeddesk-app-gpu/footage")
            driver = directory / "driver.toml"
            atomic_file.write_text(driver, '[features]\nfootage = []\n[dependencies]\nrustix = "1"\n',
                                   encoding="utf-8")
            self.assertEqual(footage.footage_feature(driver), "footage")
            atomic_file.write_text(drawing, '[features]\nfootage = []\n[dependencies]\nseeddesk-app-window = "*"\n',
                                   encoding="utf-8")
            self.assertEqual(footage.footage_feature(drawing), "seeddesk-app-window/footage,footage")
            atomic_file.write_text(driver, '[dependencies]\nrustix = "1"\n', encoding="utf-8")
            with self.assertRaisesRegex(footage.FootageError, "declares no footage feature of its own"):
                footage.footage_feature(driver)
            recipe = (ROOT / "scripts/app.mk").read_text(encoding="utf-8")
            self.assertIn('footage.py" --feature-of "$(APP_DIRECTORY)/Cargo.toml"', recipe)
            self.assertIn('build --release --locked --features "$$feature"', recipe)
            output = directory / "take"
            output.mkdir()
            footage.write_repository_apps(ROOT, ["calculator", named], output)
            written = json.loads((output / footage.REPOSITORY_APPS_FILE).read_text(encoding="utf-8"))
            self.assertEqual([(entry["id"], entry["repository"]) for entry in written["applications"]],
                             [("demo-notes", "demo")])
            self.assertEqual(written["executables"], {"demo-notes": str(target / "release/demo-notes")})
            # The name is the recipe's own file, replaced by every recording.
            self.assertIn(footage.REPOSITORY_APPS_FILE, footage.RECORDED)

    def test_a_repository_or_app_that_is_not_configured_is_refused(self):
        with tempfile.TemporaryDirectory() as temporary:
            self.repository(Path(temporary).resolve())
            for word, said in (("repository:other:demo-notes", "no asset repository called other"),
                               ("repository:demo:absent", "repository demo has no app absent")):
                with self.subTest(word=word), self.assertRaisesRegex(footage.FootageError, said):
                    footage.commands(ROOT, [word], ROOT / ".artifacts/footage/demo")
            with self.assertRaisesRegex(footage.FootageError, "repository:NAME:ID"):
                footage.declared_apps("app repository:demo\n")

    def test_the_browser_is_fetched_not_built_and_named_to_the_recorder(self):
        output = ROOT / ".artifacts/footage/demo"
        self.assertEqual(footage.declared_apps("app browser mutator\n"), ["browser", "mutator"])
        steps = footage.commands(ROOT, ["browser"], output)
        self.assertEqual([command[0] for command, _ in steps[:-1]],
                         ["/usr/bin/python3", "python3", "/usr/bin/python3"])
        self.assertEqual(steps[1][1], {"SEEDDESK_TEST_JOB_ONLY": footage.CHECK_TEST})
        browser = {"executable": "/kept/chrome-linux64/chrome", "icon": "/kept/chrome-linux64/product_logo_48.png",
                   "version": "145.0.7632.117"}
        with tempfile.TemporaryDirectory() as temporary:
            footage.write_repository_apps(ROOT, ["browser"], Path(temporary), browser)
            written = json.loads((Path(temporary) / footage.REPOSITORY_APPS_FILE).read_text(encoding="utf-8"))
        self.assertEqual(written, {"applications": [], "executables": {}, "browser": browser})
        self.assertEqual(footage.memory_mib(ROOT, ["browser"], compiling=False),
                         footage.RECORDING_MIB + footage.BROWSER_MIB)

    def test_a_script_no_two_recordings_of_can_match_is_not_verified(self):
        self.assertIsNone(footage.inexact("display 640x480@30\napp calculator\n", ["calculator"]))
        self.assertIn("real time", footage.inexact("app browser\n", ["browser"]))
        self.assertIn("internet", footage.inexact("display 640x480@30\n  internet  # YouTube\n", []))
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            script = root / "demo.footage"
            atomic_file.write_text(script, "display 640x480@30\napp browser\ninternet\n", encoding="utf-8")
            error = io.StringIO()
            with patch.object(footage, "ROOT", root), contextlib.redirect_stderr(error):
                self.assertEqual(footage.main(["--script", str(script), "--verify", "--recording"]), 2)
            self.assertIn("no two recordings of this script are the same", error.getvalue())
            self.assertFalse((root / ".artifacts").exists())

    def test_a_recording_without_repository_apps_names_none_to_the_recorder(self):
        with tempfile.TemporaryDirectory() as temporary:
            footage.write_repository_apps(ROOT, ["calculator"], Path(temporary))
            self.assertEqual(list(Path(temporary).iterdir()), [])

    def test_recordings_stay_below_the_checkouts_artifacts(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            script = root / "demos" / "Merge button!.footage"
            self.assertEqual(
                footage.output_directory(root, script, None),
                (root / ".artifacts/footage/Merge-button").resolve(),
            )
            self.assertEqual(
                footage.output_directory(root, script, ".artifacts/footage/take-2"),
                (root / ".artifacts/footage/take-2").resolve(),
            )
            for outside in ("/tmp/take", "footage/take", ".artifacts", ".artifacts/../take"):
                with self.subTest(outside=outside), self.assertRaisesRegex(
                        footage.FootageError, "not below this checkout's .artifacts"):
                    footage.output_directory(root, script, outside)

    def test_the_rust_job_runner_selects_only_the_recorder(self):
        import test_job_rust as runner

        recorder = "compositor::footage::record_script"
        checker = "compositor::footage::check_script"
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary).resolve()
            output = root / ".artifacts/footage/demo"
            # Give the real runner a build record and a listing with other tests
            # in the same module. Stop at the handoff to the Rust test runtime.
            executable = root / "seeddesk-tests"
            executable.touch()
            runner.write_record(root, "root-all-features", {
                "schema": runner.RECORD_SCHEMA, "target_directory": str(root / "target"),
                "executables": [{"package": "seeddesk", "kind": "lib", "name": "seeddesk",
                                 "manifest_path": str(root / "Cargo.toml"), "executable": str(executable)}],
            })
            listed = [checker, recorder, "compositor::footage::tests::recorded_desktop_helper"]
            steps = footage.commands(root, [], output)
            for test_name, (command, added) in ((checker, steps[1]), (recorder, steps[-1])):
                with self.subTest(test=test_name):
                    self.assertEqual(command[:3], ["python3", "-B", "scripts/test_job_rust.py"])
                    with patch.dict(os.environ, added, clear=True), \
                            patch.object(runner, "checkout_build_id", return_value="fixture"), \
                            patch.object(runner, "listed_tests", return_value=listed), \
                            patch.object(runner, "supervise") as launch:
                        launch.return_value.exit_code = 0
                        self.assertEqual(runner.main(["--root", str(root), *command[3:]]), 0)
                    launch.assert_called_once()
                    args = launch.call_args.args[0]
                    self.assertEqual(args[args.index(str(executable)) + 1:],
                                     ["--exact", test_name, "--include-ignored", "--nocapture"])
                    self.assertEqual(launch.call_args.kwargs["environment"]["SEEDDESK_APP_FRAME_DIR"], str(output))

    def test_a_recording_restores_its_builds_then_builds_each_app_for_footage_then_records(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            for app, manifest in (
                ("calculator", '[dependencies]\nseeddesk-app-window = "*"\nseeddesk-app-gpu = "*"\n'),
                ("settings", '[dependencies]\nseeddesk-app-window = "*"\n'),
            ):
                (root / "apps" / app).mkdir(parents=True)
                atomic_file.write_text(root / "apps" / app / "Cargo.toml", manifest, encoding="utf-8")
            output = root / ".artifacts/footage/demo"
            steps = footage.commands(root, ["calculator", "settings"], output, restore=True)
            restore = {"SEEDDESK_CHECKED_TEST_ADMISSION": "restore"}
            jobs = ["/usr/bin/python3", "-I", "-B", "scripts/test_jobs.py", "--root", str(root), "job"]
            # Root build comes first, followed immediately by script syntax validation,
            # before the desktop generation and app builds.
            self.assertEqual(steps[0], ([*jobs, "build-rust-root-all-features"], restore))
            check_command, check_added = steps[1]
            self.assertEqual(check_added, {"SEEDDESK_TEST_JOB_ONLY": footage.CHECK_TEST})
            self.assertEqual(check_command[:check_command.index("--frame-directory")], list(footage.RECORD))
            self.assertEqual(check_command[check_command.index("--frame-directory") + 1], str(output))
            self.assertEqual(check_command[check_command.index("--") + 1:], ["--include-ignored", "--nocapture"])
            self.assertEqual(steps[2], ([*jobs, "build-rust-desktop-all-features"], restore))
            for (command, added), app in zip(steps[3:5], ["calculator", "settings"]):
                self.assertEqual(added, {})
                self.assertIn(str(root / "apps" / app / "Cargo.toml"), command)
                self.assertEqual(
                    command[command.index("--target-dir") + 1],
                    str(root / f"target/seeddesk-app-targets/{app}-footage"))
                # An app using the shared GPU presenter enables its footage feature
                # too, so a recording without a graphics card draws on software Vulkan.
                self.assertEqual(command[command.index("--features") + 1],
                                 {"calculator": "seeddesk-app-window/footage,seeddesk-app-gpu/footage",
                                  "settings": "seeddesk-app-window/footage"}[app])
                self.assertIn("--release", command)
            command, added = steps[5]
            self.assertEqual(added, {"SEEDDESK_TEST_JOB_ONLY": footage.TEST})
            # As the gate job tests-root-footage runs the recorder's module, from
            # the root build's record, with the recording's directory named.
            self.assertEqual(command[:command.index("--frame-directory")], list(footage.RECORD))
            self.assertEqual(command[command.index("--frame-directory") + 1], str(output))
            self.assertEqual(command[command.index("--") + 1:], ["--include-ignored", "--nocapture"])
            self.assertEqual(len(steps), 6)
            # Without builds submitted before it, the recording compiles them.
            compiling_steps = footage.commands(root, [], output)
            self.assertEqual([compiling_steps[0][1], compiling_steps[2][1]], [{}, {}])

    def test_a_blocks_lines_are_no_lines_of_the_script(self):
        text = (
            "display 1920x1080@60\n"
            "app calculator mutator\n"
            'chat "Plans" <<END\n'
            "you: app paint, please\n"
            "END\n"
            'file "notes.txt" <<END\n'
            "app notepad\n"
            "END\n"
            'reply "Plans" <<END cadence 40ms\n'
            "app settings\n"
            "END\n"
        )
        self.assertEqual(footage.declared_apps(text), ["calculator", "mutator"])

    def test_a_shell_commands_output_file_is_written_into_the_script(self):
        with tempfile.TemporaryDirectory() as folder:
            folder = Path(folder)
            # Real output: colour, a progress line's carriage return, and a
            # line that reads as the block's usual end.
            atomic_file.write_bytes(folder / "run fast.txt",
                                    b"\x1b[1m[sudo]\x1b[0m ok\r\nBuilding 3/7\rBuilding 7/7\nEND\n")
            text = (
                "display 1920x1080@60\r\n"
                "app seedterm\n"
                'shell "sudo make run-fast" from "run fast.txt" cadence 1s  # spoken slowly\n'
                'file "notes.txt" <<END\n'
                'shell "ls" from "missing.txt"\n'
                "END\n"
                "wait 1s"
            )
            self.assertEqual(footage.inline_shell_outputs(text, folder), (
                "display 1920x1080@60\r\n"
                "app seedterm\n"
                'shell "sudo make run-fast" <<END2 cadence 1s  # spoken slowly\n'
                "\x1b[1m[sudo]\x1b[0m ok\n"
                "Building 3/7\rBuilding 7/7\n"
                "END\n"
                "END2\n"
                'file "notes.txt" <<END\n'
                'shell "ls" from "missing.txt"\n'
                "END\n"
                "wait 1s"
            ))
            self.assertEqual(footage.declared_apps(footage.inline_shell_outputs(
                'display 1x1@30\napp seedterm\nshell "cat" <<END\napp paint\nEND\n', folder)), ["seedterm"])
            with self.assertRaisesRegex(footage.FootageError, "line 2: the output file .*missing.txt"):
                footage.inline_shell_outputs('app seedterm\nshell "ls" from "missing.txt"\n', folder)

    def test_a_script_given_by_its_path_is_recorded_with_its_shell_output_files(self):
        with tempfile.TemporaryDirectory() as scene:
            atomic_file.write_text(Path(scene) / "precheck.txt", "Dependency supply-chain precheck passed\n",
                                   encoding="utf-8")
            script = Path(scene) / "build.footage"
            atomic_file.write_text(script, 'display 640x480@30\napp seedterm\nshell "make build" from "precheck.txt"\n',
                                   encoding="utf-8")
            carried = []
            with patch.object(footage, "carried_script", carried.append), \
                    patch.object(footage, "prepare", side_effect=footage.FootageError("stop here")), \
                    contextlib.redirect_stderr(io.StringIO()):
                self.assertEqual(footage.main(["--script", str(script)]), 2)
            self.assertEqual(carried, [b'display 640x480@30\napp seedterm\nshell "make build" <<END\n'
                                       b"Dependency supply-chain precheck passed\nEND\n"])

    def test_a_chats_change_of_an_app_is_read_with_its_diff_in_order(self):
        diff = "--- a/src/paint.rs\n+++ b/src/paint.rs\n@@ -1 +1 @@\n-app grey\n+app green\n"
        text = (
            "display 1920x1080@60\n"
            "app calculator notepad mutator\n"
            'new-chat "Green" model claude-opus55\n'
            f'change "Green" calculator <<END\n{diff}END\n'
            f'change "Green" notepad <<DIFF\n{diff}DIFF\n'
        )
        apps = footage.declared_apps(text)
        self.assertEqual(apps, ["calculator", "notepad", "mutator"])
        self.assertEqual(footage.declared_changes(text, apps), [("calculator", diff), ("notepad", diff)])
        for app in ("mutator", "paint"):
            with self.subTest(app=app), self.assertRaisesRegex(footage.FootageError, f"{app} is none"):
                footage.declared_changes(f'app mutator\nchange "Green" {app} <<END\n{diff}END\n', ["mutator"])

    def test_a_change_is_built_from_a_patched_copy_of_its_app_after_the_apps(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / "apps/calculator").mkdir(parents=True)
            atomic_file.write_text(
                root / "apps/calculator/Cargo.toml",
                '[dependencies]\nseeddesk-app-window = "*"\nseeddesk-app-gpu = "*"\n',
                encoding="utf-8",
            )
            output = root / ".artifacts/footage/demo"
            changes = [("calculator", "diff")]
            steps = footage.commands(root, ["calculator", "mutator"], output, changes=changes)
            command, added = steps[-2]
            self.assertEqual(added, {})
            self.assertEqual(command[command.index("--manifest-path") + 1],
                             str(root / "target/footage-changes/1-calculator/Cargo.toml"))
            # Where the recorder starts it from (player.rs, changed_footage_executable).
            self.assertEqual(command[command.index("--target-dir") + 1],
                             str(root / "target/seeddesk-app-targets/calculator-footage-change-1"))
            self.assertEqual(command[command.index("--features") + 1],
                             "seeddesk-app-window/footage,seeddesk-app-gpu/footage")
            self.assertEqual(steps[-1][0][:len(footage.RECORD)], list(footage.RECORD))

    def test_a_changes_diff_applies_to_a_copy_of_the_app_only(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            app = root / "apps/calculator"
            (app / "src").mkdir(parents=True)
            (app / "target/release").mkdir(parents=True)
            for name in ("Cargo.toml", "Cargo.lock"):
                atomic_file.write_text(app / name, f"# {name}\n", encoding="utf-8")
            atomic_file.write_text(app / "src/paint.rs", "fn key() {}\nlet colour = grey;\n", encoding="utf-8")
            atomic_file.write_text(app / "target/release/calculator", "built", encoding="utf-8")
            diff = ("--- a/src/paint.rs\n+++ b/src/paint.rs\n@@ -1,2 +1,2 @@\n fn key() {}\n"
                    "-let colour = grey;\n+let colour = green;\n")
            footage.prepare_changes(root, [("calculator", diff)])
            copy = root / "target/footage-changes/1-calculator"
            self.assertEqual((copy / "src/paint.rs").read_text(encoding="utf-8"), "fn key() {}\nlet colour = green;\n")
            self.assertEqual((app / "src/paint.rs").read_text(encoding="utf-8"), "fn key() {}\nlet colour = grey;\n")
            self.assertFalse((copy / "target").exists(), "the app's own builds stay behind")
            footage.remove_changes(root, [("calculator", diff)])
            self.assertFalse(copy.exists())
            with self.assertRaisesRegex(footage.FootageError, "change 1 of calculator does not apply"):
                footage.prepare_changes(root, [("calculator", diff.replace("grey", "blue"))])
            self.assertFalse(copy.exists(), "a change that does not apply leaves no copy")
            dependency = "--- a/Cargo.lock\n+++ b/Cargo.lock\n@@ -1 +1 @@\n-# Cargo.lock\n+# other\n"
            with self.assertRaisesRegex(footage.FootageError, "changes its Cargo.lock"):
                footage.prepare_changes(root, [("calculator", dependency)])
            self.assertFalse(copy.exists())

    def test_the_copies_are_gone_before_the_recorder_runs_and_after_a_failure(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            script = root / "demo.footage"
            diff = "--- a/src/main.rs\n+++ b/src/main.rs\n@@ -1 +1 @@\n-grey\n+green\n"
            atomic_file.write_text(script, "display 640x480@30\napp calculator mutator\n"
                                   f'new-chat "Green" model claude-opus55\nchange "Green" calculator <<END\n'
                                   f"{diff}END\n", encoding="utf-8")
            (root / "apps/calculator/src").mkdir(parents=True)
            atomic_file.write_text(root / "apps/calculator/Cargo.toml",
                                   '[dependencies]\nseeddesk-app-window = "*"\n', encoding="utf-8")
            atomic_file.write_text(root / "apps/calculator/src/main.rs", "grey\n", encoding="utf-8")
            atomic_file.write_text(root / "apps/calculator/Cargo.lock", "# lock\n", encoding="utf-8")
            copy = root / "target/footage-changes/1-calculator"
            # Root build, syntax check, desktop and Mutator builds, Calculator's, the change's, then the recorder.
            for failing in (None, 2, 6, 7):
                seen = []

                def run(command, added):
                    seen.append((command, added, copy.exists()))
                    return 3 if len(seen) == failing else 0

                with self.subTest(failing=failing), patch.object(footage, "ROOT", root), \
                        patch.object(footage, "run_step", run), patch.object(footage, "count_packets", lambda _: 0), \
                        contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
                    footage.main(["--script", str(script), "--recording"])
                    built = [present for command, _added, present in seen if str(copy / "Cargo.toml") in command]
                    self.assertEqual(built, [] if failing == 2 else [True],
                                     "the copy is prepared only after syntax validation and stays while built")
                    recorded = [present for command, added, present in seen
                                if "--frame-directory" in command and added.get("SEEDDESK_TEST_JOB_ONLY") == footage.TEST]
                    self.assertEqual(recorded, [] if failing in (2, 6) else [False])
                    self.assertFalse(copy.exists())

    def test_the_mutator_is_recorded_from_its_test_executable(self):
        root = ROOT
        steps = footage.commands(root, ["notepad", "mutator"], root / ".artifacts/footage/demo")
        self.assertEqual(steps[3], (["/usr/bin/python3", "-I", "-B", "scripts/test_jobs.py", "--root", str(root),
                                     "job", "build-rust-mutator"], {}))
        self.assertNotIn("apps/mutator", " ".join(arg for command, _ in steps for arg in command))
        self.assertEqual(footage.build_jobs(["calculator"]),
                         ["build-rust-root-all-features", "build-rust-desktop-all-features"])

    def test_the_recording_declares_what_its_largest_step_holds(self):
        definitions = {"jobs": [
            {"id": "build-rust-desktop-all-features", "estimated_ram_mib": 15793},
            {"id": "build-rust-root-all-features", "estimated_ram_mib": 13553},
            {"id": "build-rust-mutator", "estimated_ram_mib": 15280},
            {"id": "build-calculator-footage", "estimated_ram_mib": 4100},
        ]}
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            atomic_file.write_text(root / "TestJobDefinitions.json", json.dumps(definitions), encoding="utf-8")
            # Its builds restored, a recording holds only itself, or an app's footage build.
            self.assertEqual(footage.memory_mib(root, ["mutator"], compiling=False), footage.RECORDING_MIB)
            self.assertEqual(footage.memory_mib(root, ["calculator"], compiling=False),
                             max(footage.RECORDING_MIB, 4100))
            self.assertEqual(footage.memory_mib(root, ["paint"], compiling=False),
                             max(footage.RECORDING_MIB, footage.APP_BUILD_MIB))
            self.assertEqual(footage.memory_mib(root, ["mutator"], compiling=True), 15793)
            self.assertLess(footage.RECORDING_MIB, footage.CEILING_MIB)
        with tempfile.TemporaryDirectory() as temporary:
            self.assertEqual(footage.memory_mib(Path(temporary), [], compiling=True), footage.CEILING_MIB)

    ENVIRONMENTS = {job: {"compiler": job} for job in (
        "build-rust-desktop-all-features", "build-rust-root-all-features", "build-rust-mutator")}

    def _submitted(self, *, clean, statuses=(), environments=ENVIRONMENTS,
                   text="display 640x480@30\napp mutator\n"):
        ran = []
        replies = list(statuses)

        def run(command, added):
            ran.append((command, added))
            return replies.pop(0) if replies else 0

        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            script = root / "demo.footage"
            atomic_file.write_text(script, text, encoding="utf-8")
            with patch.object(footage, "ROOT", root), patch.object(footage, "run_step", run), \
                    patch.object(footage, "inside_pool_job", lambda: False), \
                    patch.object(footage, "sources_are_clean", lambda _root: clean), \
                    patch.object(footage, "build_environments", lambda _root, _jobs: environments), \
                    patch.object(footage, "results_come_back_whole", lambda _root: True):
                status = footage.main(["--script", str(script), "--verify"])
        return status, ran

    def test_outside_the_pool_each_build_is_its_own_request_before_the_recording(self):
        status, ran = self._submitted(clean=True)
        self.assertEqual(status, 0)
        self.assertEqual(len(ran), 5)
        # First: root build, then a fast script-only syntax check before desktop and Mutator builds.
        self.assertEqual(ran[0][0], ["/usr/bin/python3", "-I", "-B", "scripts/test_jobs.py", "--root", ran[0][0][5],
                                     "job", "build-rust-root-all-features", "--local-only"])
        check_command, _ = ran[1]
        self.assertEqual(Path(check_command[2]).name, "sdscheduler_client.py")
        self.assertEqual(check_command[check_command.index("--label") + 1], "footage-check")
        self.assertEqual(check_command[check_command.index("--memory-mib") + 1], str(footage.CHECK_MIB))
        check_outer = check_command[:check_command.index("--")]
        check_inner = check_command[check_command.index("--") + 1:]
        self.assertIn("--local-only", check_outer)
        self.assertNotIn("--export-result", check_outer)
        self.assertEqual(check_inner[:5], ["python3", "-B", "scripts/footage.py", "--check-only", "--restore-builds"])
        check_env = dict(check_outer[index + 1].split("=", 1) for index, word in enumerate(check_outer) if word == "--env")
        self.assertEqual(json.loads(check_env[footage.ENVIRONMENTS_VARIABLE]),
                         {"build-rust-root-all-features": self.ENVIRONMENTS["build-rust-root-all-features"]})
        self.assertEqual([command for command, _ in ran[2:4]],
                         [["/usr/bin/python3", "-I", "-B", "scripts/test_jobs.py", "--root", command[5],
                           "job", job, "--local-only"] for (command, _), job in zip(ran[2:4], (
                             "build-rust-desktop-all-features", "build-rust-mutator"))])
        command, _ = ran[4]
        self.assertEqual(Path(command[2]).name, "sdscheduler_client.py")
        self.assertEqual(command[3], "run")
        self.assertEqual(command[command.index("--memory-mib") + 1], str(footage.RECORDING_MIB))
        self.assertIn("--export-evidence", command)
        inner = command[command.index("--") + 1:]
        self.assertEqual(inner[:4], ["python3", "-B", "scripts/footage.py", "--recording"])
        self.assertEqual(inner[inner.index("--script") + 1], "demo.footage")
        self.assertEqual(inner[inner.index("--output") + 1], ".artifacts/footage/demo")
        self.assertIn("--verify", inner)
        self.assertIn("--restore-builds", inner)
        # On this machine, whose store keeps the builds and whose environment
        # SDScheduler described, which the recording is told.
        outer = command[:command.index("--")]
        self.assertIn("--local-only", outer)
        given = dict(outer[index + 1].split("=", 1) for index, word in enumerate(outer) if word == "--env")
        self.assertEqual(json.loads(given[footage.ENVIRONMENTS_VARIABLE]), self.ENVIRONMENTS)
        self.assertEqual(outer[outer.index("--export-result") + 1], ".artifacts/footage/demo")
        self.assertEqual(given[footage.FOCUSED_EXPORT], ".artifacts/footage/demo")
        # Progress lines stream live from the pool job while the recording runs.
        self.assertEqual(outer[outer.index("--stream-progress-prefix") + 1], footage.PROGRESS_PREFIX)
        self.assertEqual(footage.PROGRESS_PREFIX, "footage: frame ")
        self.assertIsNotNone(footage.PROGRESS_LINE.match(f"{footage.PROGRESS_PREFIX}100 kept, at script line 3 of 9"))

    def test_syntax_check_failure_stops_before_building_desktop_mutator_or_apps(self):
        # Outside the pool: a failed syntax check stops after build-rust-root-all-features,
        # without submitting desktop, Mutator or recording requests.
        error = io.StringIO()
        with contextlib.redirect_stderr(error):
            status, ran = self._submitted(clean=True, statuses=[0, 101])
        self.assertEqual(status, 101)
        self.assertEqual(len(ran), 2)
        self.assertIn("build-rust-root-all-features", ran[0][0])
        self.assertIn("--check-only", ran[1][0])
        self.assertNotIn("build-rust-desktop-all-features", " ".join(arg for cmd, _ in ran for arg in cmd))
        self.assertNotIn("build-rust-mutator", " ".join(arg for cmd, _ in ran for arg in cmd))
        self.assertIn("failed syntax validation with status 101", error.getvalue())

        # If the check request hits a restore miss, submission continues to the remaining builds and recording.
        status, ran = self._submitted(clean=True, statuses=[0, footage.RESTORE_MISSED_STATUS, 0, 0, 0])
        self.assertEqual(status, 0)
        self.assertEqual(len(ran), 5)

        # Standalone --check-only runs only the root build restore and CHECK_TEST.
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            script = root / "demo.footage"
            atomic_file.write_text(script, "display 640x480@30\napp calculator mutator\nwait 3600001ms\n",
                                   encoding="utf-8")
            ran_steps = []

            def failing_check(command, added):
                ran_steps.append((command, added))
                return 101 if added.get("SEEDDESK_TEST_JOB_ONLY") == footage.CHECK_TEST else 0

            stderr = io.StringIO()
            with patch.object(footage, "ROOT", root), patch.object(footage, "run_step", failing_check), \
                    contextlib.redirect_stderr(stderr):
                self.assertEqual(footage.main(["--script", str(script), "--check-only", "--restore-builds"]), 101)
            self.assertEqual(len(ran_steps), 2)
            self.assertIn("build-rust-root-all-features", ran_steps[0][0])
            self.assertEqual(ran_steps[0][1], {footage.ADMISSION_ENVIRONMENT: "restore"})
            self.assertEqual(ran_steps[1][1], {"SEEDDESK_TEST_JOB_ONLY": footage.CHECK_TEST})

        # Inside --recording (e.g. dirty checkout): syntax failure stops before desktop, Mutator or app builds.
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            script = root / "demo.footage"
            atomic_file.write_text(script, "display 640x480@30\napp calculator mutator\nwait 3600001ms\n",
                                   encoding="utf-8")
            (root / "apps/calculator").mkdir(parents=True)
            atomic_file.write_text(root / "apps/calculator/Cargo.toml",
                                   '[dependencies]\nseeddesk-app-window = "*"\n', encoding="utf-8")
            ran_steps = []

            def failing_recording_check(command, added):
                ran_steps.append((command, added))
                return 101 if added.get("SEEDDESK_TEST_JOB_ONLY") == footage.CHECK_TEST else 0

            with patch.object(footage, "ROOT", root), patch.object(footage, "run_step", failing_recording_check), \
                    contextlib.redirect_stderr(io.StringIO()):
                self.assertEqual(footage.main(["--script", str(script), "--recording"]), 101)
            self.assertEqual(len(ran_steps), 2)
            self.assertIn("build-rust-root-all-features", ran_steps[0][0])
            self.assertEqual(ran_steps[1][1], {"SEEDDESK_TEST_JOB_ONLY": footage.CHECK_TEST})

    def test_a_time_limit_line_asks_the_pool_for_that_much_real_time(self):
        status, ran = self._submitted(clean=True)
        self.assertEqual(status, 0)
        self.assertNotIn("--time-limit-seconds", ran[4][0], "the pool's usual limit")
        for line, seconds in (("time-limit 3h", 10_800), ("time-limit 90min  # long", 5_400),
                              ("time-limit 24h", 86_400)):
            status, ran = self._submitted(clean=True, text=f"display 640x480@30\n{line}\napp mutator\n")
            self.assertEqual(status, 0)
            command = ran[4][0]
            outer = command[:command.index("--")]
            self.assertEqual(outer[outer.index("--time-limit-seconds") + 1], str(seconds), line)
        # Refused before anything builds, as the recorder would refuse it.
        for line in ("time-limit 25h", "time-limit 0h", "time-limit 1.5h", "time-limit 90s", "time-limit"):
            with contextlib.redirect_stderr(io.StringIO()) as error:
                status, ran = self._submitted(clean=True, text=f"display 640x480@30\n{line}\n")
            self.assertEqual((status, ran), (2, []), line)
            self.assertIn("time-limit 3h", error.getvalue())

    def test_a_script_kept_outside_the_checkout_reaches_the_recording_request(self):
        # As a chat's INPUTS name one: an absolute path the request's own workspace does not have.
        text = "display 640x480@30\r\n# größer\nwait 1s\n"
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary) / "checkout"
            inputs = Path(temporary) / "inputs"
            inputs.mkdir()
            root.mkdir()
            script = inputs / "script.footage"
            atomic_file.write_bytes(script, text.encode("utf-8"))
            ran = []
            said = io.StringIO()

            def run(command, **_keywords):
                ran.append(command)

                class Finished:
                    returncode = 0
                return Finished()

            take = ".artifacts/footage/scene/take-1"
            with patch.object(footage, "ROOT", root), patch.object(footage.subprocess, "run", run), \
                    patch.object(footage, "inside_pool_job", lambda: False), \
                    patch.object(footage, "sources_are_clean", lambda _root: True), \
                    patch.object(footage, "build_environments", lambda _root, _jobs: self.ENVIRONMENTS), \
                    patch.object(footage, "results_come_back_whole", lambda _root: True), \
                    patch.dict(os.environ, {footage.FOCUSED_EXPORT: take}), contextlib.redirect_stdout(said):
                self.assertEqual(footage.main(["--script", str(script), "--output", take]), 0)
            request = ran[-1]
            outer, inner = request[:request.index("--")], request[request.index("--") + 1:]
            given = dict(outer[index + 1].split("=", 1) for index, word in enumerate(outer) if word == "--env")
            carried = given[footage.SCRIPT_VARIABLE]
            # The request's log names the request, not the script's bytes.
            self.assertNotIn(carried, said.getvalue())
            self.assertEqual(outer[outer.index("--export-result") + 1], take)
            # The request's workspace: another checkout, with neither the inputs nor the prepared folder.
            workspace = Path(temporary) / "workspace"
            workspace.mkdir()
            script.unlink()
            _recorded, step = recorded_by(workspace / take)
            with patch.object(footage, "ROOT", workspace), patch.object(footage, "run_step", step), \
                    patch.object(footage, "count_packets", lambda _video: 120), \
                    patch.dict(os.environ, {footage.SCRIPT_VARIABLE: carried, footage.FOCUSED_EXPORT: take}), \
                    contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(footage.main(inner[3:]), 0)
                self.assertNotIn(footage.SCRIPT_VARIABLE, os.environ, "no build step inherits it")
            self.assertEqual((workspace / take / "script.footage").read_bytes(), text.encode("utf-8"))

    def test_a_script_no_request_could_carry_is_refused_before_anything_builds(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            script = root / "long.footage"
            atomic_file.write_bytes(script, b"display 640x480@30\n#" + os.urandom(100_000).hex().encode())
            error = io.StringIO()
            with patch.object(footage, "ROOT", root), contextlib.redirect_stderr(error):
                self.assertEqual(footage.main(["--script", str(script)]), 2)
            self.assertIn("too long to record", error.getvalue())

    def test_without_the_builds_environments_the_recording_compiles_them(self):
        status, ran = self._submitted(clean=True, environments=None)
        self.assertEqual(status, 0)
        command = ran[3][0]
        self.assertNotIn("--restore-builds", command)
        self.assertFalse(any(word.startswith(footage.ENVIRONMENTS_VARIABLE + "=") for word in command))
        self.assertNotIn("--local-only", command)
        self.assertGreater(int(command[command.index("--memory-mib") + 1]), footage.RECORDING_MIB)

    def test_a_recording_placed_where_its_builds_are_not_kept_is_submitted_again_to_compile(self):
        status, ran = self._submitted(clean=True, statuses=[0, 0, 0, 0, footage.RESTORE_MISSED_STATUS])
        self.assertEqual(status, 0)
        self.assertEqual(len(ran), 6)
        again = ran[5][0]
        self.assertNotIn("--restore-builds", again)
        self.assertNotIn("--local-only", again)
        # The fixture checkout has no job definitions: the builds count at the ceiling.
        self.assertEqual(int(again[again.index("--memory-mib") + 1]), footage.CEILING_MIB)

    def test_uncommitted_changes_record_in_one_request_compiling_its_builds(self):
        status, ran = self._submitted(clean=False)
        self.assertEqual(status, 0)
        self.assertEqual(len(ran), 1, "no build request keeps anything for others")
        command = ran[0][0]
        self.assertNotIn("--restore-builds", command)
        self.assertGreater(int(command[command.index("--memory-mib") + 1]), footage.RECORDING_MIB)

    def test_a_failed_build_request_submits_no_recording(self):
        status, ran = self._submitted(clean=True, statuses=[0, 0, 5])
        self.assertEqual(status, 5)
        self.assertEqual(len(ran), 3)

    def test_a_new_recording_replaces_only_the_recordings_own_files(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            script = root / "demo.footage"
            atomic_file.write_text(script, "display 640x480@30\n", encoding="utf-8")
            output = root / ".artifacts/footage/demo"
            (output / "marks").mkdir(parents=True)
            atomic_file.write_bytes(output / "marks" / "old.png", b"old")
            atomic_file.write_bytes(output / "footage.mkv", b"old")
            atomic_file.write_bytes(output / "footage.wav", b"old")
            atomic_file.write_text(output / "notes.txt", "the person's", encoding="utf-8")
            footage.prepare(script.read_bytes(), output)
            self.assertFalse((output / "marks").exists())
            self.assertFalse((output / "footage.mkv").exists())
            self.assertFalse((output / "footage.wav").exists())
            self.assertEqual((output / "notes.txt").read_text(encoding="utf-8"), "the person's")
            self.assertEqual((output / "script.footage").read_text(encoding="utf-8"), "display 640x480@30\n")

    def test_verification_names_the_first_frame_two_recordings_part_at(self):
        def recording(digests, layouts=({"windows": [], "controls": []},)):
            return {
                "marks": [{"name": "start", "frame": 0}, {"name": "typed", "frame": 2}],
                "layouts": list(layouts),
                "frames": [{"time": index / 30, "sha256": digest, "layout": 0}
                           for index, digest in enumerate(digests)],
            }

        self.assertIsNone(footage.first_difference(recording("abcd"), recording("abcd")))
        self.assertEqual(footage.first_difference(recording("abcd"), recording("abxd")),
                         "frame 2 (0.067 s, after mark typed) differs")
        self.assertEqual(footage.first_difference(recording("abc"), recording("abcd")),
                         "one recording has 3 frames and the other 4")
        self.assertIn("windows and controls", footage.first_difference(
            recording("ab"), recording("ab", ({"windows": [{"id": 1}], "controls": []},))))
        self.assertIn("sounds or keys", footage.first_difference(
            recording("ab"), {**recording("ab"), "sounds": [{"event": "window_minimise", "time": 0.5}]}))
        self.assertEqual(footage.first_difference({**recording("ab"), "audio": AUDIO},
                                                  {**recording("ab"), "audio": AUDIO | {"sha256": "other"}}),
                         "the frames match but the sound differs")

    def test_verify_records_a_second_time_beside_the_first(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            script = root / "demo.footage"
            atomic_file.write_text(script, "display 640x480@30\n", encoding="utf-8")
            output = root / ".artifacts/footage/demo"
            frames = {"marks": [], "layouts": [], "frames": [{"time": 0.0, "sha256": "a", "layout": 0}],
                      "video": VIDEO}
            ran = []

            def run(command, added):
                directory = (command[command.index("--frame-directory") + 1]
                             if "--frame-directory" in command else None)
                ran.append((command, added, directory))
                if directory and added.get("SEEDDESK_TEST_JOB_ONLY") == footage.TEST:
                    atomic_file.write_text(Path(directory) / "footage.json", json.dumps(frames),
                                           encoding="utf-8")
                    atomic_file.write_bytes(Path(directory) / "footage.mkv", b"v" * 1000)
                return 0

            with patch.object(footage, "ROOT", root), patch.object(footage, "run_step", run), \
                    patch.object(footage, "count_packets", lambda _video: 120), \
                    contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(footage.main(["--script", str(script), "--verify", "--recording"]), 0)
            checked = [directory for _, added, directory in ran
                       if directory and added.get("SEEDDESK_TEST_JOB_ONLY") == footage.CHECK_TEST]
            self.assertEqual(checked, [str(output.resolve())])
            recorded = [directory for _, added, directory in ran
                        if directory and added.get("SEEDDESK_TEST_JOB_ONLY") == footage.TEST]
            self.assertEqual(recorded, [str(output.resolve()), str(output.resolve() / "verify")])
            self.assertEqual((output / "verify" / "script.footage").read_text(encoding="utf-8"),
                             "display 640x480@30\n")

    def test_a_failed_step_stops_the_recording_with_its_status(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            script = root / "demo.footage"
            atomic_file.write_text(script, "display 640x480@30\napp calculator\n", encoding="utf-8")
            (root / "apps/calculator").mkdir(parents=True)
            atomic_file.write_text(root / "apps/calculator/Cargo.toml",
                                   '[dependencies]\nseeddesk-app-window = "*"\n', encoding="utf-8")
            ran = []

            def run(command, added):
                ran.append(command)
                return 3 if len(ran) == 4 else 0

            with patch.object(footage, "ROOT", root), patch.object(footage, "run_step", run):
                self.assertEqual(footage.main(["--script", str(script), "--recording"]), 3)
            self.assertEqual(len(ran), 4, "nothing runs after the failed app build")

    def test_a_build_not_kept_where_the_recording_runs_stops_it_with_that_status(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            script = root / "demo.footage"
            atomic_file.write_text(script, "display 640x480@30\n", encoding="utf-8")
            ran = []

            def run(command, added):
                ran.append(command)
                return footage.RESTORE_MISSED_STATUS

            with patch.object(footage, "ROOT", root), patch.object(footage, "run_step", run):
                self.assertEqual(footage.main(["--script", str(script), "--recording", "--restore-builds"]),
                                 footage.RESTORE_MISSED_STATUS)
            self.assertEqual(len(ran), 1)

    def test_the_recorders_progress_gets_the_rate_this_process_measures(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            printer = root / "printer.py"
            atomic_file.write_text(printer, "print('footage: frame 100 kept, at script line 3 of 9')\n"
                                   "print('other')\n", encoding="utf-8")
            with patch.object(footage, "RECORD", (sys.executable, str(printer))), \
                    patch("builtins.print") as printed:
                self.assertEqual(footage.run_step([sys.executable, str(printer)], {}), 0)
            lines = [call.args[0] for call in printed.call_args_list]
            self.assertTrue(lines[1].startswith("footage: frame 100 kept, at script line 3 of 9, "), lines)
            self.assertTrue(lines[1].rstrip().endswith("frames/s"), lines)
            self.assertEqual(lines[2], "other\n")


    def test_under_make_focused_the_recording_goes_into_the_folder_export_brings_back(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary).resolve()
            script = root / "demo.footage"
            atomic_file.write_text(script, "display 640x480@30\n", encoding="utf-8")
            take = ".artifacts/footage/take-1"
            for export, out in (("", take), (".artifacts/footage/take-2", take), (take, None)):
                with self.subTest(export=export, out=out):
                    ran, run = recorded_by(root / take)
                    error = io.StringIO()
                    arguments = ["--script", str(script)] + (["--output", out] if out else [])
                    with patch.object(footage, "ROOT", root), patch.object(footage, "run_step", run), \
                            patch.dict(os.environ, {footage.FOCUSED_EXPORT: export}), \
                            contextlib.redirect_stderr(error):
                        self.assertEqual(footage.main(arguments), 2)
                    self.assertEqual(ran, [], "nothing builds for a recording that would not come back")
                    self.assertIn("OUT must equal EXPORT", error.getvalue())
                    named = out or ".artifacts/footage/demo"
                    self.assertIn(f"OUT={named}' EXPORT={named}", error.getvalue())
                    self.assertFalse((root / named / "script.footage").exists())
            ran, run = recorded_by(root / take)
            output = io.StringIO()
            with patch.object(footage, "ROOT", root), patch.object(footage, "run_step", run), \
                    patch.object(footage, "count_packets", lambda _video: 120), \
                    patch.dict(os.environ, {footage.FOCUSED_EXPORT: take}), contextlib.redirect_stdout(output):
                self.assertEqual(footage.main(["--script", str(script), "--output", take, "--recording"]), 0)
            self.assertIn("footage: take-1: 2.000 s at 60 frames per second, 120 frames, 2.50 MB of video",
                          output.getvalue())
            # Outside make focused, OUT goes wherever below .artifacts/ it names.
            ran, run = recorded_by(root / take)
            with patch.object(footage, "ROOT", root), patch.object(footage, "run_step", run), \
                    patch.object(footage, "count_packets", lambda _video: 120), \
                    contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(footage.main(["--script", str(script), "--output", ".artifacts/elsewhere",
                                                "--recording"]), 0)

    def _take(self, scene: Path, name: str, made: int, *, incomplete: bool = False, frames: int = 120) -> Path:
        take = scene / name
        (take / "marks").mkdir(parents=True)
        atomic_file.write_text(take / "script.footage", "display 640x480@30\n", encoding="utf-8")
        sidecar = {"video": VIDEO | {"frames": frames}, "marks": [], "layouts": [], "frames": []}
        atomic_file.write_text(take / "footage.json", json.dumps(sidecar | ({"incomplete": True} if incomplete
                                                                           else {})), encoding="utf-8")
        atomic_file.write_bytes(take / "footage.mkv", b"v" * 1000)
        os.utime(take / "footage.json", ns=(made, made))
        return take

    def _recorded_outside_the_pool(self, root: Path, take: str, *, status: int = 0, arrives: bool = True) -> str:
        script = root / "demo.footage"
        atomic_file.write_text(script, "display 640x480@30\n", encoding="utf-8")
        output = root / take

        def submit(*_arguments, **_keywords):
            if arrives:
                footage.shutil.rmtree(output)
                self._take(output.parent, output.name, 10 ** 18)
            return status

        said = io.StringIO()
        with patch.object(footage, "ROOT", root), patch.object(footage, "submit", submit), \
                patch.object(footage, "inside_pool_job", lambda: False), \
                patch.object(footage, "count_packets", lambda _video: 120), \
                contextlib.redirect_stdout(said), contextlib.redirect_stderr(io.StringIO()):
            self.assertEqual(footage.main(["--script", str(script), "--output", take]), status)
        return said.getvalue()

    def test_a_whole_take_leaves_the_two_newest_of_its_scene_and_nothing_else_changes(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary).resolve()
            scene = root / ".artifacts/footage/welcome"
            self._take(scene, "take-1", 1)
            self._take(scene, "take-2", 4)
            self._take(scene, "by-hand", 3)
            self._take(scene, "failed", 2, incomplete=True)
            self._take(scene, "arriving", 2, frames=240)
            (scene / "recording").mkdir()
            atomic_file.write_text(scene / "recording/script.footage", "display 640x480@30\n", encoding="utf-8")
            elsewhere = self._take(root / "elsewhere", "take", 1)
            (scene / "linked").symlink_to(elsewhere)
            atomic_file.write_text(scene / "notes.txt", "the person's", encoding="utf-8")
            for made in (1, 2, 3):
                self._take(root / ".artifacts/footage/other", f"take-{made}", made)
            self._take(root / ".artifacts/footage", "single", 1)

            said = self._recorded_outside_the_pool(root, ".artifacts/footage/welcome/take-3")
            self.assertEqual(sorted(path.name for path in scene.iterdir()),
                             ["arriving", "failed", "linked", "notes.txt", "recording", "take-2", "take-3"])
            self.assertIn("removed the scene's older takes by-hand, take-1 (2.00 kB of video)", said)
            self.assertTrue((elsewhere / "footage.mkv").is_file())
            self.assertEqual(len(list((root / ".artifacts/footage/other").iterdir())), 3)
            self.assertTrue((root / ".artifacts/footage/single/footage.mkv").is_file())

    def test_a_take_that_failed_or_did_not_arrive_removes_nothing(self):
        for case in ({"status": 1}, {"arrives": False}):
            with self.subTest(case=case), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary).resolve()
                scene = root / ".artifacts/footage/welcome"
                for made in (1, 2, 3):
                    self._take(scene, f"take-{made}", made)
                self._recorded_outside_the_pool(root, ".artifacts/footage/welcome/take-4", **case)
                self.assertEqual(len(list(scene.iterdir())), 4)

    def test_a_recording_that_is_no_take_of_a_scene_removes_nothing(self):
        for out in (".artifacts/footage/take-4", ".artifacts/footage/a/b/take-4", ".artifacts/other/take-4"):
            with self.subTest(out=out), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary).resolve()
                beside = (root / out).parent
                for made in (1, 2, 3):
                    self._take(beside, f"take-{made}", made)
                self._recorded_outside_the_pool(root, out)
                self.assertEqual(len(list(beside.iterdir())), 4)

    def test_a_video_missing_frames_the_sidecar_names_fails_the_recording(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary).resolve()
            script = root / "demo.footage"
            atomic_file.write_text(script, "display 640x480@30\n", encoding="utf-8")
            _ran, run = recorded_by(root / ".artifacts/footage/demo")
            error = io.StringIO()
            with patch.object(footage, "ROOT", root), patch.object(footage, "run_step", run), \
                    patch.object(footage, "count_packets", lambda _video: 119), \
                    contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(error):
                self.assertEqual(footage.main(["--script", str(script), "--recording"]), 1)
            self.assertIn("holds 119 frames, but its sidecar names 120", error.getvalue())

    def test_a_sound_file_that_is_not_as_long_as_the_video_fails_the_recording(self):
        with tempfile.TemporaryDirectory() as temporary, \
                patch.object(footage, "count_packets", lambda _video: 120):
            take = self._take(Path(temporary), "take-1", 1)
            self.assertTrue(footage.arrived_whole(take), "a take from before recordings had sound")
            sidecar = {"video": VIDEO, "audio": AUDIO, "marks": [], "layouts": [], "frames": []}
            atomic_file.write_text(take / "footage.json", json.dumps(sidecar), encoding="utf-8")
            with self.assertRaisesRegex(footage.FootageError, "sound of the recording .* cannot be read"):
                footage.check_recording(take)
            write_sound(take, 95_999)
            with self.assertRaisesRegex(footage.FootageError, "holds 95999 samples, but its video is 96000 long"):
                footage.check_recording(take)
            write_sound(take)
            self.assertIn("2.000 s", footage.check_recording(take))
            self.assertTrue(footage.arrived_whole(take))

    def test_the_frames_are_counted_by_ffprobe_without_decoding(self):
        calls = []

        class Finished:
            returncode = 0
            stdout = "120\n"
            stderr = ""

        def run(command, **keywords):
            calls.append((command, keywords))
            return Finished()

        with patch.object(footage.subprocess, "run", run):
            self.assertEqual(footage.count_packets(Path("/take/footage.mkv")), 120)
        command, _keywords = calls[0]
        self.assertEqual(command[0], "/usr/bin/ffprobe")
        self.assertIn("-count_packets", command)
        self.assertNotIn("-count_frames", command)
        self.assertEqual(command[-1], "/take/footage.mkv")


spec = importlib.util.spec_from_file_location("footage_browser", ROOT / "scripts/footage_browser.py")
footage_browser = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = footage_browser
spec.loader.exec_module(footage_browser)


class FootageBrowser(unittest.TestCase):
    """Chrome for Testing's current Stable: the version the feed names, kept by version once fetched."""

    def archive(self, directory: Path, version: str = "145.0.7632.117", *, members=None) -> Path:
        import zipfile
        path = directory / version / "chrome-linux64.zip"
        path.parent.mkdir(parents=True, exist_ok=True)
        with zipfile.ZipFile(path, "w") as packed:
            if members is None:
                executable = zipfile.ZipInfo("chrome-linux64/chrome")
                executable.external_attr = 0o100755 << 16
                # A program ldd reads: a copy of this machine's own `true`.
                packed.writestr(executable, Path("/usr/bin/true").read_bytes())
                packed.writestr("chrome-linux64/product_logo_48.png", b"\x89PNG")
            else:
                for name, content in members.items():
                    packed.writestr(name, content)
        return path

    def feed(self, directory: Path, answer: bytes | str, name: str = "feed.json") -> str:
        path = directory / name
        if isinstance(answer, str):
            answer = answer.encode()
        atomic_file.write_bytes(path, answer)
        return path.as_uri()

    def naming(self, directory: Path, version: str, name: str = "feed.json") -> str:
        return self.feed(directory, json.dumps(
            {"timestamp": "2026-12-01T00:00:00.000Z",
             "channels": {"Stable": {"channel": "Stable", "version": version, "revision": "1"},
                          "Beta": {"channel": "Beta", "version": "146.0.1.2", "revision": "2"}}}), name)

    @staticmethod
    def stand_in(directory: Path):
        return lambda version: (directory / version / "chrome-linux64.zip").as_uri()

    @staticmethod
    def unreachable(version: str) -> str:
        raise AssertionError(f"downloaded {version}, which should have been kept or refused")

    def test_the_version_the_feed_names_is_fetched_and_then_kept(self):
        with tempfile.TemporaryDirectory() as scratch:
            root, served = Path(scratch) / "checkout", Path(scratch) / "served"
            self.archive(served, "145.0.7632.117")
            feed = self.naming(Path(scratch), "145.0.7632.117")
            first = footage_browser.fetch(root, feed, self.stand_in(served))
            folder = root / "target/footage-browser/145.0.7632.117"
            self.assertEqual(first, {"executable": str(folder / "chrome-linux64/chrome"),
                                     "icon": str(folder / "chrome-linux64/product_logo_48.png"),
                                     "version": "145.0.7632.117"})
            self.assertTrue(os.access(first["executable"], os.X_OK))
            self.assertEqual(footage_browser.fetch(root, feed, self.unreachable), first)

    def test_a_newer_stable_build_gets_its_own_folder_and_the_older_stays(self):
        with tempfile.TemporaryDirectory() as scratch:
            root, served = Path(scratch) / "checkout", Path(scratch) / "served"
            self.archive(served, "145.0.7632.117")
            self.archive(served, "145.0.7632.160")
            older = footage_browser.fetch(root, self.naming(Path(scratch), "145.0.7632.117"), self.stand_in(served))
            newer = footage_browser.fetch(root, self.naming(Path(scratch), "145.0.7632.160", "newer.json"),
                                          self.stand_in(served))
            self.assertEqual(newer["version"], "145.0.7632.160")
            self.assertTrue(newer["executable"].startswith(str(root / "target/footage-browser/145.0.7632.160") + "/"))
            self.assertTrue(Path(older["executable"]).is_file())
            self.assertEqual(sorted(path.name for path in (root / footage_browser.CACHE).iterdir()),
                             ["145.0.7632.117", "145.0.7632.160"])

    def test_a_feed_answer_without_a_plain_stable_version_is_refused_before_any_download(self):
        answers = {
            "not json": "<html>moved</html>",
            "no stable version": json.dumps({"channels": {"Beta": {"version": "146.0.1.2"}}}),
            "not an object": json.dumps(["145.0.7632.117"]),
            "a number": json.dumps({"channels": {"Stable": {"version": 145}}}),
            "a path": json.dumps({"channels": {"Stable": {"version": "../x"}}}),
            "two parts": json.dumps({"channels": {"Stable": {"version": "145.0"}}}),
            "a path behind a version": json.dumps({"channels": {"Stable": {"version": "145.0.7632.117/../x"}}}),
            "a trailing line break": json.dumps({"channels": {"Stable": {"version": "145.0.7632.117\n"}}}),
            "over 64 KiB": json.dumps({"channels": {"Stable": {"version": "145.0.7632.117"}},
                                       "padding": "x" * (64 << 10)}),
        }
        for case, answer in answers.items():
            with self.subTest(case), tempfile.TemporaryDirectory() as scratch:
                root = Path(scratch) / "checkout"
                feed = self.feed(Path(scratch), answer)
                with self.assertRaises(footage_browser.BrowserError) as refused:
                    footage_browser.fetch(root, feed, self.unreachable)
                self.assertIn(feed, str(refused.exception))
                self.assertFalse((root / footage_browser.CACHE).exists() and
                                 any((root / footage_browser.CACHE).iterdir()))

    def test_a_feed_that_cannot_be_read_is_refused_naming_it(self):
        with tempfile.TemporaryDirectory() as scratch:
            feed = (Path(scratch) / "absent.json").as_uri()
            with self.assertRaises(footage_browser.BrowserError) as refused:
                footage_browser.fetch(Path(scratch), feed, self.unreachable)
            self.assertIn(feed, str(refused.exception))

    def test_an_archive_member_outside_the_archive_is_refused_and_leaves_nothing(self):
        with tempfile.TemporaryDirectory() as scratch:
            root, served = Path(scratch) / "checkout", Path(scratch) / "served"
            self.archive(served, members={"chrome-linux64/chrome": b"x", "../../escaped": b"x"})
            with self.assertRaisesRegex(footage_browser.BrowserError, "outside itself"):
                footage_browser.fetch(root, self.naming(Path(scratch), "145.0.7632.117"), self.stand_in(served))
            self.assertEqual(list((root / footage_browser.CACHE).iterdir()), [])

    def test_an_archive_without_the_executable_is_refused(self):
        with tempfile.TemporaryDirectory() as scratch:
            root, served = Path(scratch) / "checkout", Path(scratch) / "served"
            self.archive(served, members={"chrome-linux64/product_logo_48.png": b"\x89PNG"})
            with self.assertRaisesRegex(footage_browser.BrowserError, "has no chrome-linux64/chrome"):
                footage_browser.fetch(root, self.naming(Path(scratch), "145.0.7632.117"), self.stand_in(served))

    def test_an_archive_that_cannot_be_downloaded_is_refused_naming_its_address(self):
        with tempfile.TemporaryDirectory() as scratch:
            root, served = Path(scratch) / "checkout", Path(scratch) / "served"
            address = self.stand_in(served)
            with self.assertRaises(footage_browser.BrowserError) as refused:
                footage_browser.fetch(root, self.naming(Path(scratch), "145.0.7632.117"), address)
            self.assertIn(address("145.0.7632.117"), str(refused.exception))
            self.assertEqual(list((root / footage_browser.CACHE).iterdir()), [])

    def test_the_archive_address_is_on_googles_chrome_for_testing_storage(self):
        self.assertEqual(footage_browser.archive_url("145.0.7632.117"),
                         "https://storage.googleapis.com/chrome-for-testing-public/145.0.7632.117/linux64/"
                         "chrome-linux64.zip")

if __name__ == "__main__":
    unittest.main()
