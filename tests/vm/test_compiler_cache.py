import contextlib
import fcntl
import json
import os
from pathlib import Path
import re
import select
import shutil
import subprocess
import sys
import unittest
from unittest import mock

from repo_test_support import (
    ManagedPipe,
    ROOT,
    capture_streams,
    clean_environ,
    read_json,
    retire_process,
    temp_dir,
    write_file,
    write_files,
    write_json,
    write_script,
)

import atomic_file
import compiler_cache as cache
from compiler_cache_metrics import summarize
import dependency_rustc
import rust_toolchain  # noqa: E402

TOOLCHAIN = rust_toolchain.read_pin(ROOT).release
IDENTITY_PROC_MACRO = (
    'extern crate proc_macro; use proc_macro::TokenStream; '
    '#[proc_macro] pub fn identity(input: TokenStream) -> TokenStream { input }\n'
)


class CompilerCacheTests(unittest.TestCase):
    def setUp(self):
        fixtures = ROOT / '.artifacts/compiler-cache-tests'
        fixtures.mkdir(parents=True, exist_ok=True)
        self.root = temp_dir(self, dir=fixtures)
        self.store = self.root / "shared"
        self.source = self.root / "cargo/registry/src/index/leaf-1.0.0"
        write_files(self.source, {
            "lib.rs": 'pub fn value() -> &\'static str { env!("CARGO_PKG_VERSION") }\n',
            "Cargo.toml": '[package]\nname="leaf"\nversion="1.0.0"\n',
        })
        actual = subprocess.check_output([*rust_toolchain.rustup_command(), "which", "--toolchain", TOOLCHAIN, "rustc"], text=True).strip()
        self.calls = self.root / "compiler-calls"
        self.compiler = write_script(
            self.root / "toolchain/bin/rustc",
            '#!/usr/bin/python3\nimport os,sys\n'
            f'with open({str(self.calls)!r}, "a") as f: f.write("compile\\n")\n'
            'if "CACHE_TEST_FD" in os.environ:\n'
            ' assert os.read(int(os.environ["CACHE_TEST_FD"]), 4) == b"kept"\n'
            'if "CACHE_TEST_READY" in os.environ:\n'
            ' os.write(int(os.environ["CACHE_TEST_READY"]), b"ready")\n'
            ' os.read(int(os.environ["CACHE_TEST_WAIT"]), 1)\n'
            'if "CACHE_TEST_STREAM" in os.environ:\n'
            ' os.write(2, b"compiler-progress\\n")\n'
            ' os.read(int(os.environ["CACHE_TEST_STREAM"]), 1)\n'
            f'os.execv({actual!r}, [{actual!r}, *sys.argv[1:]])\n',
        )
        write_file(
            self.root / "toolchain/lib/rustlib/multirust-channel-manifest.toml",
            "fixed test compiler distribution",
        )
        self.environment = clean_environ(
            drop_names=("OUT_DIR",),
            extra={
                "CARGO_HOME": str(self.root / "cargo"),
                "CARGO_MANIFEST_DIR": str(self.source),
                "CARGO_PKG_VERSION": "1.0.0",
                "SEEDDESK_COMPILER_CACHE": str(self.store),
                "PYTHONDONTWRITEBYTECODE": "1",
            },
        )

    def arguments(
        self,
        target,
        *,
        crate_name="leaf",
        source=None,
        crate_type="rlib",
        emit="dep-info,metadata,link",
        metadata="fixed",
        extra=(),
    ):
        return [
            "--crate-name", crate_name, "--edition=2021", str(source or (self.source / "lib.rs")),
            "--crate-type", crate_type, f"--emit={emit}",
            "-C", f"metadata={metadata}", "-C", "extra-filename=-0123456789abcdef",
            "--out-dir", str(target), *extra,
        ]

    def start(self, target, *, environment=None, pass_fds=(), arguments=None, cwd=None, compiler=None):
        target.mkdir(parents=True, exist_ok=True)
        process = subprocess.Popen(
            [
                sys.executable, "-B", str(ROOT / "scripts/compiler_cache.py"),
                "rustc", str(self.compiler) if compiler is None else str(compiler),
                *(arguments or self.arguments(target)),
            ],
            env=environment or self.environment, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            pass_fds=pass_fds, start_new_session=True, cwd=cwd,
        )
        self.addCleanup(self.stop, process)
        return process

    @staticmethod
    def stop(process):
        retire_process(process, kill_timeout=60, group=True, terminate=False)

    def finish(self, process, *, success=True):
        stdout, stderr = process.communicate(timeout=120)
        if success:
            self.assertEqual(process.returncode, 0, stderr.decode())
        else:
            self.assertNotEqual(process.returncode, 0)
        return stdout, stderr

    def compile(self, target, *, success=True, **kwargs):
        return self.finish(self.start(target, **kwargs), success=success)

    def compile_consumer(self, consumer, target, dependency, *, metadata="consumer", extra=()):
        args = self.arguments(
            target,
            crate_name="consumer",
            source=consumer / "lib.rs",
            metadata=metadata,
            extra=("--extern", f"leaf={dependency}", *extra),
        )
        self.compile(target, environment=dict(self.environment, CARGO_MANIFEST_DIR=str(consumer)), arguments=args)

    def count(self):
        return len(self.calls.read_text().splitlines())

    def application_with_build_script(self, *, replayable=True, generated=False, static_library=False, build_script=True):
        project = self.root / "application"
        write_file(
            self.source / "Cargo.toml",
            '[package]\nname="leaf"\nversion="1.0.0"\nedition="2021"\n[lib]\npath="lib.rs"\n',
        )
        if build_script:
            # Cargo treats files inside its registry as immutable, even for this
            # path fixture. Watch an external input so touching it really reruns
            # the build script without changing the library's source or bytes.
            marker = write_file(self.root / "build-script-input", "unchanged input")
            write_file(
                self.source / "build.rs",
                f'fn main() {{ println!("cargo:rerun-if-changed={{}}", {json.dumps(str(marker))});\n'
                '    let out = std::env::var("OUT_DIR").unwrap();\n'
                '    std::fs::write(format!("{out}/generated.rs"),\n'
                '        "pub fn value() -> &\'static str { \\"1.0.0\\" }\\n").unwrap();\n'
                + ('    std::fs::write(format!("{out}/libprobe.a"), "!<arch>\\n").unwrap();\n'
                   '    println!("cargo:rustc-link-search=native={out}");\n'
                   '    println!("cargo:rustc-link-lib=static=probe"); }\n' if static_library else '}\n'),
            )
        if generated:
            write_file(self.source / "lib.rs", 'include!(concat!(env!("OUT_DIR"), "/generated.rs"));\n')
        if not replayable:
            external = write_file(self.root / "external.rs", 'pub fn value() -> &\'static str { "1.0.0" }\n')
            write_file(self.source / "lib.rs", f'include!({json.dumps(str(external))});\n')
        write_files(project, {
            "Cargo.toml": (
                '[workspace]\n[package]\nname="cache-consumer"\nversion="1.0.0"\nedition="2021"\n'
                f'[dependencies]\nleaf={{path={json.dumps(str(self.source))}}}\n'
            ),
            "src/main.rs": 'fn main() { println!("{}", leaf::value()); }\n',
        })
        return project

    def build_application(self, project, target, *, disabled=False, profile="release", expected="1.0.0"):
        (self.root / "cache-events").touch(exist_ok=True)
        environment = dict(
            self.environment,
            RUSTC_WRAPPER=str(ROOT / "scripts/dependency_rustc.py"),
            CARGO_INCREMENTAL="0",
            SEEDDESK_COMPILER_CACHE_STATS=str(self.root / "cache-events"),
        )
        environment.pop("RUSTC_WORKSPACE_WRAPPER", None)
        if disabled:
            environment["SEEDDESK_COMPILER_CACHE_DISABLED"] = "1"
        command = [*rust_toolchain.rustup_command(), "run", TOOLCHAIN, "cargo", "build"]
        if profile == "release":
            command.append("--release")
        command += ["--offline", "--manifest-path", str(project / "Cargo.toml"), "--target-dir", str(target)]
        result = subprocess.run(command, cwd="/", env=environment, capture_output=True, text=True, timeout=120)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(subprocess.check_output(
            [str(target / profile / "cache-consumer")], text=True).strip(), expected)
        return result.stderr

    def cache_hits(self):
        return summarize((self.root / "cache-events").read_bytes())['counts'].get('hit', 0)

    def shared_package(self, library):
        package = self.root / "account-cargo/registry/src/index/leaf-1.0.0"
        write_files(package, {"lib.rs": library, "Cargo.toml": '[package]\nname="leaf"\nversion="1.0.0"\n'})
        return package

    def checkout(self, name, *, linked, generated="pub fn generated() -> u32 { 7 }\n",
                 profile="release", unit="leaf-0123456789abcdef"):
        """Mirrors scripts/cargo.sh's per-checkout Cargo home: symlinks shared registry packages
        when linked=True, or copies them as Cargo-unpacked packages.
        """
        home = self.root / name / "cargo-home"
        index = home / "registry/src/index"
        index.mkdir(parents=True)
        package = self.root / "account-cargo/registry/src/index/leaf-1.0.0"
        if linked:
            (index / package.name).symlink_to(package)
        else:
            shutil.copytree(package, index / package.name)
        profile_directory = self.root / name / "target" / profile
        generated_directory = profile_directory / "build" / unit / "out"
        write_file(generated_directory / "generated.rs", generated)
        return home, profile_directory, generated_directory

    def compile_in(self, home, profile, generated, *, environment=None, library="lib.rs", extra=()):
        """Compile as Cargo does: through the descriptor naming the private home."""
        if not hasattr(self, "home_descriptor"):
            self.home_descriptor = os.open("/", os.O_RDONLY | os.O_DIRECTORY)
            self.addCleanup(os.close, self.home_descriptor)
        opened = os.open(home, os.O_RDONLY | os.O_DIRECTORY)
        os.dup2(opened, self.home_descriptor)
        os.close(opened)
        logical_home = f"/proc/self/fd/{self.home_descriptor}"
        package = f"{logical_home}/registry/src/index/leaf-1.0.0"
        arguments = self.arguments(
            profile / "deps",
            source=f"{package}/{library}",
            extra=("-C", "debuginfo=1", *extra),
        )
        environment = dict(environment or self.environment, CARGO_HOME=logical_home,
                           CARGO_MANIFEST_DIR=package, OUT_DIR=str(generated))
        return self.compile(profile / "deps", environment=environment, arguments=arguments,
                            pass_fds=(self.home_descriptor,), cwd=package)

    def test_two_checkouts_compile_a_registry_library_once_into_identical_bytes(self):
        self.shared_package('include!(concat!(env!("OUT_DIR"), "/generated.rs"));\n'
                            'pub fn here() -> &\'static str { file!() }\n')
        chat = self.checkout("chat", linked=True)
        integration = self.checkout("integration", linked=False)
        self.compile_in(*chat)
        self.compile_in(*integration)
        self.assertEqual(self.count(), 1)
        library = next((chat[1] / "deps").glob("*.rlib"))
        reused = integration[1] / "deps" / library.name
        self.assertEqual(library.resolve(), reused.resolve())
        for output in (library, library.with_suffix(".rmeta")):
            self.assertNotIn(str(self.root).encode(), output.read_bytes())
        depinfo = next((integration[1] / "deps").glob("*.d")).read_text()
        self.assertIn(f"{integration[2]}/generated.rs", depinfo)
        self.assertIn(f"# env-dep:OUT_DIR={integration[2]}\n", depinfo)
        self.assertNotIn(str(self.root / "chat"), depinfo)
        self.assertNotIn(str(self.root), next((self.store / "units").glob("*.json")).read_text())
        self.compile_in(*integration, environment=dict(
            self.environment, SEEDDESK_COMPILER_CACHE=str(self.root / "another-store")))
        self.assertEqual(self.count(), 2)
        self.assertTrue(reused.resolve().is_relative_to(self.root / "another-store"))
        self.assertEqual(reused.read_bytes(), library.read_bytes())

    def test_every_real_change_to_a_relocated_input_still_misses(self):
        self.shared_package('include!(concat!(env!("OUT_DIR"), "/generated.rs"));\n')
        self.compile_in(*self.checkout("first", linked=True))
        self.compile_in(*self.checkout("same", linked=False))
        self.assertEqual(self.count(), 1)
        for name, change in [("generated", dict(generated="pub fn generated() -> u32 { 8 }\n")),
                             ("build-script", dict(unit="leaf-fedcba9876543210")),
                             ("profile", dict(profile="debug"))]:
            with self.subTest(name):
                before = self.count()
                self.compile_in(*self.checkout(name, linked=True, **change))
                self.assertEqual(self.count(), before + 1)
        before = self.count()
        write_file(self.root / "account-cargo/registry/src/index/leaf-1.0.0/lib.rs",
                   'include!(concat!(env!("OUT_DIR"), "/generated.rs"));\npub fn changed() {}\n')
        self.compile_in(*self.checkout("source", linked=True))
        self.assertEqual(self.count(), before + 1)

    def test_an_output_carrying_a_build_path_as_text_is_never_recorded(self):
        stats = self.root / "stats"
        stats.touch()
        environment = dict(self.environment, SEEDDESK_COMPILER_CACHE_STATS=str(stats))
        # Remapping rewrites paths rustc records as paths, never a string the
        # library itself holds: the other checkout must not be handed this one.
        self.shared_package('pub const GENERATED: &str = env!("OUT_DIR");\n')
        self.compile_in(*self.checkout("chat", linked=True), environment=environment)
        self.compile_in(*self.checkout("integration", linked=True), environment=environment)
        self.assertEqual(self.count(), 2)
        self.assertFalse(list((self.store / "units").glob("*.json")))
        self.assertEqual(summarize(stats.read_bytes())["reasons"].get("output_path"), 2)

    def test_a_package_file_named_through_its_parent_is_still_reused(self):
        # rustc writes this input as src/../README.md.
        package = self.shared_package('#![doc = include_str!("../README.md")]\n')
        write_files(package, {"README.md": "A package description.\n", "src/lib.rs": (package / "lib.rs").read_text()})
        for name in ("chat", "integration"):
            home, profile, generated = self.checkout(name, linked=name == "chat")
            self.compile_in(home, profile, generated, library="src/lib.rs")
        self.assertEqual(self.count(), 1)
        self.assertIn("src/../README.md", next((profile / "deps").glob("*.d")).read_text())

    def test_an_input_beside_the_generated_directory_is_never_recorded(self):
        # Only OUT_DIR's own content is keyed; `..` leaves it.
        self.shared_package('include!(concat!(env!("OUT_DIR"), "/../beside.rs"));\n')
        for name in ("chat", "integration"):
            checkout = self.checkout(name, linked=True)
            write_file(checkout[2].parent / "beside.rs", "pub fn beside() {}\n")
            self.compile_in(*checkout)
        self.assertEqual(self.count(), 2)
        self.assertFalse(list((self.store / "units").glob("*.json")))

    def test_build_script_reruns_and_cache_hits_leave_repeated_builds_fresh(self):
        project = self.application_with_build_script()
        first, second = self.root / "one", self.root / "two"
        self.build_application(project, first)
        self.assertNotIn("Compiling", self.build_application(project, first))
        self.build_application(project, second)
        self.assertGreater(self.cache_hits(), 0)
        self.assertNotIn("Compiling", self.build_application(project, second))
        self.assertNotIn("Compiling", self.build_application(project, first))
        # New build-script output can still produce exactly the same library.
        # Its timestamp must not be lost by restoring the old shared bytes.
        hits = self.cache_hits()
        (self.root / "build-script-input").touch()
        self.assertIn("Compiling", self.build_application(project, first))
        self.assertGreater(self.cache_hits(), hits)
        self.assertNotIn("Compiling", self.build_application(project, first))
        self.build_application(project, second)
        self.assertNotIn("Compiling", self.build_application(project, second))
        self.assertNotIn("Compiling", self.build_application(project, first))

    @staticmethod
    def cargo_artifacts(target, profile, package, pattern):
        return [
            *(target / profile / "deps").glob(pattern),
            *(target / profile / "build" / package).glob(f"*/out/{pattern}"),
        ]

    def test_generated_inputs_are_reused_across_targets_and_stay_fresh(self):
        project = self.application_with_build_script(generated=True)
        first, second = self.root / "one", self.root / "two"
        self.build_application(project, first)
        self.build_application(project, second)
        self.assertGreater(self.cache_hits(), 0)
        for target in (second, first, second):
            self.assertNotIn("Compiling", self.build_application(project, target))
        self.assertEqual(self.cargo_artifacts(first, "release", "leaf", "libleaf-*.rlib")[0].resolve(),
                         self.cargo_artifacts(second, "release", "leaf", "libleaf-*.rlib")[0].resolve())

    def test_ordinary_compilation_of_identical_bytes_keeps_each_target_fresh(self):
        project = self.application_with_build_script(replayable=False)
        first, second = self.root / "one", self.root / "two"
        self.build_application(project, first)
        self.build_application(project, second)
        self.assertNotIn("Compiling", self.build_application(project, second))
        self.assertNotIn("Compiling", self.build_application(project, first))
        self.assertEqual(self.cache_hits(), 0, "external source input must keep ordinary compilation")
        original = self.cargo_artifacts(first, "release", "leaf", "libleaf-*.rlib")[0]
        self.assertTrue(original.is_symlink())
        self.assertEqual(original.resolve(), self.cargo_artifacts(second, "release", "leaf", "libleaf-*.rlib")[0].resolve())

    def test_warm_adoption_preserves_a_build_newer_than_the_shared_object(self):
        project = self.application_with_build_script()
        self.build_application(project, self.root / "one")
        target = self.root / "two"
        self.build_application(project, target, disabled=True)
        metadata = self.cargo_artifacts(target, "release", "leaf", "libleaf-*.rmeta")[0]
        timestamp = metadata.stat().st_mtime_ns
        self.assertGreater(cache.migrate_target(
            self.store, dict(self.environment, CARGO_TARGET_DIR=str(target))), 0)
        self.assertFalse(metadata.is_symlink())
        self.assertEqual(metadata.stat().st_mtime_ns, timestamp)
        self.assertNotIn("Compiling", self.build_application(project, target))

    def test_real_cargo_integration_tests_keep_hyphenated_binary_environment(self):
        project = self.root / "binary-environment"
        write_files(project, {
            "Cargo.toml": '[workspace]\n[package]\nname="cache-probe"\nversion="1.0.0"\nedition="2021"\n',
            "src/main.rs": 'fn main() {}\n',
            "tests/binary.rs": (
                '#[test] fn binary_exists() { assert!(std::path::Path::new('
                'env!("CARGO_BIN_EXE_cache-probe")).is_file()); }\n'
            ),
        })
        # The gate runs other Cargo lanes concurrently. Its inherited target
        # belongs to those builds; even a tiny fixture can otherwise wait on
        # their build lock until its own subprocess deadline expires.
        ambient_target = self.root / "busy-ambient-target"
        (ambient_target / "debug").mkdir(parents=True)
        environment = dict(self.environment,
                           CARGO_TARGET_DIR=str(ambient_target),
                           RUSTC_WRAPPER=str(ROOT / "scripts/dependency_rustc.py"))
        environment.pop("RUSTC_WORKSPACE_WRAPPER", None)
        with (ambient_target / "debug/.cargo-lock").open("wb") as lock:  # atomic-write: exempt a lock file whose content nobody reads
            fcntl.flock(lock, fcntl.LOCK_EX)
            for command in ("clippy", "test"):
                result = subprocess.run([
                    *rust_toolchain.rustup_command(), "run", TOOLCHAIN, "cargo", command, "--offline", "--all-targets",
                    "--manifest-path", str(project / "Cargo.toml"),
                    "--target-dir", str(project / "target"),
                ], cwd=project, env=environment, capture_output=True, text=True, timeout=120)
                self.assertEqual(result.returncode, 0, result.stderr)

    def test_real_compiler_runs_once_for_distinct_targets_and_shares_payloads(self):
        first, second = self.root / "chat", self.root / "integration"
        self.compile(first)
        self.compile(second)
        self.assertEqual(self.count(), 1)
        for original in first.glob("*.rlib"):
            reused = second / original.name
            self.assertTrue(original.is_symlink())
            self.assertEqual(original.resolve(), reused.resolve())
            self.assertEqual(original.stat().st_ino, reused.stat().st_ino)
        self.assertIn(str(second), next(second.glob("*.d")).read_text())
        self.assertNotIn(str(first), next(second.glob("*.d")).read_text())

    def test_bare_compiler_name_on_path_is_resolved_for_keying_and_reuse(self):
        environment = dict(self.environment, PATH=f"{self.compiler.parent}:{os.environ.get('PATH', '')}")
        first, second = self.root / "bare-one", self.root / "bare-two"
        self.assertEqual(
            cache.compilation_key("rustc", self.arguments(first), environment, self.source).key,
            cache.compilation_key(str(self.compiler), self.arguments(first), environment, self.source).key,
        )
        for target in (first, second):
            self.compile(target, environment=environment, compiler="rustc", cwd="/")
        self.assertEqual(self.count(), 1)
        original = next(first.glob("*.rlib"))
        self.assertTrue(original.is_symlink())
        self.assertEqual(original.resolve(), (second / original.name).resolve())

    def test_escaped_target_names_compile_normally_and_still_share_bytes(self):
        first, second = self.root / 'first "quoted"', self.root / "second"
        self.compile(first)
        self.assertFalse((self.store / "units").exists())
        self.compile(second)
        self.assertEqual(self.count(), 2)
        original = next(first.glob("*.rlib"))
        self.assertEqual(original.resolve(), (second / original.name).resolve())

    def test_source_and_environment_changes_then_rollback_preserve_other_consumers(self):
        first, second = self.root / "first", self.root / "second"
        self.compile(first)
        self.compile(second)
        artifact = next(first.glob("*.rlib"))
        metadata = artifact.with_suffix(".rmeta")
        other_metadata = second / metadata.name
        other_time = other_metadata.stat().st_mtime_ns
        shared_time = artifact.stat().st_mtime_ns
        original = artifact.read_bytes()
        self.compile(first, environment=dict(self.environment, CARGO_PKG_VERSION="2.0.0"))
        changed = artifact.read_bytes()
        changed_time = metadata.stat().st_mtime_ns
        self.assertNotEqual(original, changed)
        self.assertEqual((second / artifact.name).read_bytes(), original)
        self.compile(first)
        self.assertEqual(self.count(), 2)
        self.assertEqual(artifact.read_bytes(), original)
        self.assertGreater(metadata.stat().st_mtime_ns, changed_time)
        self.assertFalse(metadata.is_symlink())
        self.assertEqual(artifact.stat().st_mtime_ns, shared_time)
        self.assertEqual(other_metadata.stat().st_mtime_ns, other_time)
        write_file(self.source / "lib.rs", 'pub fn value() -> &\'static str { "new source" }\n')
        self.compile(first)
        self.assertEqual(self.count(), 3)
        self.assertEqual((second / artifact.name).read_bytes(), original)

    def test_concurrent_requests_share_one_compilation_and_publish_complete_results(self):
        processes = [self.start(self.root / f"target-{index}") for index in range(6)]
        for process in processes:
            self.finish(process)
        self.assertEqual(self.count(), 1)
        self.assertEqual(len(list((self.store / "units").glob("*.json"))), 1)
        objects = {path.resolve() for path in self.root.glob("target-*/*.rlib")}
        self.assertEqual(len(objects), 1)

    def test_changed_dependency_macro_contents_invalidate_the_consumer(self):
        leaf = self.root / "leaf-target"
        write_file(self.source / "lib.rs", '#[macro_export] macro_rules! answer { () => { 1u32 } }\n')
        self.compile(leaf)
        dependency = next(leaf.glob("*.rlib"))
        consumer = self.source.parent / "consumer-1.0.0"
        write_file(consumer / "lib.rs", 'pub fn answer() -> u32 { leaf::answer!() }\n')
        def build(target):
            self.compile_consumer(consumer, target, dependency, extra=("-L", f"dependency={leaf}"))
            return next(target.glob("*.rlib")).read_bytes()
        original = build(self.root / "one")
        self.assertEqual(build(self.root / "two"), original)
        self.assertEqual(self.count(), 2)
        write_file(self.source / "lib.rs", '#[macro_export] macro_rules! answer { () => { 2u32 } }\n')
        self.compile(leaf)
        self.assertNotEqual(build(self.root / "three"), original)
        self.assertEqual(self.count(), 4)
        # A byte-identical import with no checked closure may share storage,
        # but cannot establish reusable compilation for a consumer.
        cache.replayable_object(self.store, cache.file_hash(dependency)).unlink()
        build(self.root / "four")
        self.assertEqual(self.count(), 5)

    def test_corrupt_entry_recompiles_and_failed_compiler_never_publishes(self):
        first = self.root / "first"
        self.compile(first)
        record = next((self.store / "units").glob("*.json"))
        write_file(record, '{"schema":1,"objects":{"unrelated":"bad"}}')
        self.compile(self.root / "second")
        self.assertEqual(self.count(), 2)
        write_file(self.source / "lib.rs", "this is not Rust")
        self.compile(self.root / "broken", success=False)
        self.assertEqual(len(list((self.store / "units").glob("*.json"))), 1)

    def test_compiler_receives_inherited_descriptor(self):
        with ManagedPipe() as pipe:
            os.write(pipe.write_fd, b"kept")
            self.compile(
                self.root / "target",
                environment=dict(self.environment, CACHE_TEST_FD=str(pipe.read_fd)),
                pass_fds=(pipe.read_fd,),
            )
            self.assertEqual(self.count(), 1)

    def test_compiler_progress_reaches_cargo_before_compilation_finishes(self):
        with ManagedPipe() as pipe:
            process = self.start(
                self.root / "target",
                environment=dict(self.environment, CACHE_TEST_STREAM=str(pipe.read_fd)),
                pass_fds=(pipe.read_fd,),
            )
            self.assertTrue(select.select([process.stderr], [], [], 60)[0], "compiler progress was buffered until exit")
            self.assertEqual(process.stderr.readline(), b"compiler-progress\n")
            self.assertIsNone(process.poll())
            os.write(pipe.write_fd, b"x")
            self.finish(process)

    def test_unsupported_inputs_stay_private_and_tracked_environment_invalidates(self):
        args = self.arguments(self.root / "target")
        for extra in (["--extern", "macro=/unknown/libmacro.so"], ["-C", "incremental=/unknown"],
                      # A static library is read into the rlib; so is one named
                      # with link modifiers, which exist for static libraries.
                      ["-l", "static=probe"], ["-l", "static:+bundle=probe"], ["-l", "static:-bundle=probe"],
                      ["-l", "dylib:+verbatim=probe"], ["-l", "framework=probe"],
                      # Searched for crates or frameworks, not only native libraries.
                      ["-L", "/unknown"], ["-L", "crate=/unknown"], ["-L", "all=/unknown"],
                      ["-L", "framework=/unknown"]):
            with self.subTest(extra=extra), self.assertRaises(cache.Miss):
                cache.compilation_key(str(self.compiler), args + extra, self.environment, self.source)
        # Writing an rlib only records a dynamic library for the final link.
        key = cache.compilation_key(str(self.compiler), args, self.environment, self.source)
        for extra in (["-l", "probe"], ["-l", "dylib=probe"], ["-L", "native=/unknown"]):
            with self.subTest(extra=extra):
                self.assertNotEqual(key, cache.compilation_key(
                    str(self.compiler), args + extra, self.environment, self.source))
        write_file(self.source / "lib.rs", 'pub fn value() -> &\'static str { env!("UNTRACKED_VALUE") }\n')
        environment = dict(self.environment, UNTRACKED_VALUE="one")
        self.compile(self.root / "one", environment=environment)
        self.compile(self.root / "two", environment=dict(environment, UNTRACKED_VALUE="two"))
        self.assertEqual(self.count(), 2)
        self.compile(self.root / "three", environment=dict(environment, UNTRACKED_VALUE="two"))
        self.assertEqual(self.count(), 2)

    def native_archive(self):
        """An empty static library: enough for rustc to bundle and Cargo to link."""
        directory = self.root / "native"
        write_file(directory / "libprobe.a", b"!<arch>\n")
        return directory

    def compile_twice(self, source, extra=(), *, stats=None):
        write_file(self.source / "lib.rs", source)
        environment = dict(self.environment, SEEDDESK_COMPILER_CACHE_STATS=str(stats)) if stats else None
        for name in ("one", "two"):
            target = self.root / f"{name}-{self.count() if self.calls.exists() else 0}"
            self.compile(target, environment=environment, arguments=self.arguments(target, extra=extra))
        return target

    def test_a_static_library_rustc_would_bundle_is_never_recorded(self):
        stats = self.root / "stats"
        stats.touch()
        native = ["-L", f"native={self.native_archive()}"]
        variants = [
            ("attribute", '#[link(name = "probe", kind = "static")]\nextern "C" { pub fn probe(); }\n', native),
            ("modifier", '#[link(name = "probe", kind = "static", modifiers = "-bundle")]\n'
                         'extern "C" { pub fn probe(); }\n', native),
            ("macro", 'macro_rules! native { ($kind:literal) => {\n'
                      '    #[link(name = "probe", kind = $kind)] extern "C" { pub fn probe(); } } }\n'
                      'native!("static");\n', native),
            ("macro-key", 'macro_rules! native { ($key:ident, $value:literal) => {\n'
                          '    #[link(name = "probe", $key = $value)] extern "C" { pub fn probe(); } } }\n'
                          'native!(kind, "static");\n', native),
            ("argument", 'extern "C" { pub fn probe(); }\n', ["-l", "static=probe", *native]),
            ("bundled", 'extern "C" { pub fn probe(); }\n', ["-l", "static:+bundle=probe", *native]),
            ("unbundled", 'extern "C" { pub fn probe(); }\n', ["-l", "static:-bundle=probe", *native]),
        ]
        for name, source, extra in variants:
            with self.subTest(name):
                before = self.count() if self.calls.exists() else 0
                self.compile_twice(source, extra, stats=stats)
                self.assertEqual(self.count(), before + 2)
                self.assertFalse(list((self.store / "units").glob("*.json")))
        result = summarize(stats.read_bytes())
        self.assertEqual(result["reasons"].get("native_input"), 2 * len(variants))
        self.assertEqual(result["counts"].get("hit", 0), 0)
        # Provenance stays: a consumer of that library compiles every time.
        dependency = next((self.root).glob("two-*/*.rlib"))
        consumer = self.source.parent / "consumer-1.0.0"
        write_file(consumer / "lib.rs", "pub use leaf::probe;\n")
        for name in ("consumer-one", "consumer-two"):
            self.compile_consumer(consumer, self.root / name, dependency, extra=("-L", f"dependency={dependency.parent}"))
        self.assertEqual(self.count(), 2 * len(variants) + 2)

    def test_dynamic_links_and_assembly_are_reused_and_every_change_misses(self):
        write_file(self.source / "probe.s", ".globl seeddesk_probe\nseeddesk_probe:\n ret\n")
        library = ('core::arch::global_asm!(include_str!("probe.s"));\n'
                   'pub fn five() -> u64 { let x: u64; unsafe { core::arch::asm!("mov {}, 5", out(reg) x) }; x }\n'
                   '#[link(name = "c")]\nextern "C" { pub fn abs(x: i32) -> i32; }\n')
        extra = ["-l", "c", "-l", "dylib=m", "-L", f"native={self.root / 'native'}"]
        target = self.compile_twice(library, extra)
        self.assertEqual(self.count(), 1)
        self.assertIn(str(self.source / "probe.s"), next(target.glob("*.d")).read_text())
        # An assembler input rustc read is keyed like any other source.
        write_file(self.source / "probe.s", ".globl seeddesk_probe\nseeddesk_probe:\n nop\n ret\n")
        self.compile_twice(library, extra)
        self.assertEqual(self.count(), 2)
        # So is the library a read file links.
        self.compile_twice(library.replace('name = "c"', 'name = "m"'), extra)
        self.assertEqual(self.count(), 3)
        # Assembly read from beside the package is never recorded.
        outside = write_file(self.root / "outside.s", ".globl seeddesk_outside\nseeddesk_outside:\n ret\n")
        before = len(list((self.store / "units").glob("*.json")))
        self.compile_twice(f'core::arch::global_asm!(include_str!({json.dumps(str(outside))}));\n', extra)
        self.assertEqual(self.count(), 5)
        self.assertEqual(len(list((self.store / "units").glob("*.json"))), before)

    def test_a_static_request_needs_a_native_search_directory_to_refuse(self):
        # libc's read source names static musl libraries in branches this
        # target compiles out; rustc can bundle one only from a -L native
        # directory or its own toolchain, so without one the unit is reused.
        library = ('#[cfg_attr(any(), link(name = "probe", kind = "static", modifiers = "-bundle"))]\n'
                   'extern "C" { pub fn probe(); }\n')
        self.compile_twice(library)
        self.assertEqual(self.count(), 1)
        self.compile_twice(library, ["-L", f"native={self.native_archive()}"])
        self.assertEqual(self.count(), 3)

    def test_ordinary_code_naming_kinds_and_modifiers_is_no_static_request(self):
        self.compile_twice('pub fn names() -> (&\'static str, u8) {\n'
                           '    let kind = "static"; let modifiers = 1; (kind, modifiers) }\n',
                           ["-L", f"native={self.native_archive()}"])
        self.assertEqual(self.count(), 1)

    def test_a_static_link_in_a_file_rustc_never_read_does_not_refuse(self):
        write_file(self.source / "native_tests.rs",
                   '#[link(name = "probe", kind = "static")]\nextern "C" { pub fn probe(); }\n')
        self.compile_twice('#[cfg(test)]\nmod native_tests;\npub fn value() -> u8 { 1 }\n',
                           ["-L", f"native={self.native_archive()}"])
        self.assertEqual(self.count(), 1)

    def test_a_static_library_a_build_script_leaves_in_out_dir_is_reused(self):
        project = self.application_with_build_script(static_library=True)
        for target in (self.root / "one", self.root / "two"):
            self.build_application(project, target)
        result = summarize((self.root / "cache-events").read_bytes())
        self.assertEqual(result["counts"].get("hit", 0), 1)
        self.assertNotIn("native_input", result["reasons"])

    def test_a_static_library_is_keyed_by_the_out_dir_holding_it_and_nothing_else_supplies_one(self):
        self.shared_package('extern "C" { pub fn probe(); }\n')

        def compile_with(name, *, extra_file=None, native=None):
            home, profile, generated = self.checkout(name, linked=True)
            write_file(generated / "libprobe.a", b"!<arch>\n")
            if extra_file:
                write_file(generated / extra_file, "another generated file\n")
            self.compile_in(home, profile, generated,
                            extra=["-l", "static=probe", "-L", f"native={native or generated}"])

        compile_with("one")
        compile_with("two")
        self.assertEqual(self.count(), 1)
        compile_with("three", extra_file="notes.txt")
        self.assertEqual(self.count(), 2)
        elsewhere = self.native_archive()
        compile_with("four", native=elsewhere)
        compile_with("five", native=elsewhere)
        self.assertEqual(self.count(), 4)

    def test_kept_diagnostics_name_no_build_and_errors_are_never_kept(self):
        output = self.root / "target/release/deps"
        relocation = cache.Relocation(["--out-dir", str(output)], {}, self.source, cwd=str(self.source))
        artifact = json.dumps({"$message_type": "artifact", "artifact": f"{output}/libleaf.rmeta", "emit": "metadata"})
        warning = json.dumps({"$message_type": "diagnostic", "level": "warning", "message": "unused variable",
                              "rendered": "warning: unused variable\n --> /seeddesk/src/lib.rs:1:1\n"})
        kept = cache.compiler_messages(f"{artifact}\n{warning}\n".encode(), output, relocation)
        self.assertEqual(kept.replace("@SEEDDESK_OUTPUT@/", str(output) + "/"), f"{artifact}\n{warning}\n")
        named = json.dumps({"$message_type": "diagnostic", "level": "warning",
                            "rendered": f"warning: see {output.parent}/build/leaf/out/x.rs"})
        error = json.dumps({"$message_type": "diagnostic", "level": "error", "rendered": "error"})
        for refused in (named, error, "plain text"):
            with self.subTest(refused), self.assertRaises(cache.Miss):
                cache.compiler_messages(refused.encode() + b"\n", output, relocation)

    def test_foreign_output_link_is_detached_and_shared_import_checks_contents(self):
        target = self.root / "target"
        target.mkdir()
        victim = write_file(self.root / "keep", b"leave alone")
        _, paths, _ = cache.outputs(self.arguments(target))
        paths[0].symlink_to(victim)
        self.compile(target)
        self.assertEqual(victim.read_bytes(), b"leave alone")
        oversized = self.root / "oversized"
        with atomic_file.replacing(oversized, "wb") as stream:
            stream.truncate(cache.LIMIT + 1)
        foreign = target / "foreign.rlib"
        foreign.symlink_to(oversized)
        cache.detach([foreign])
        self.assertFalse(foreign.is_symlink())
        self.assertEqual(oversized.stat().st_size, cache.LIMIT + 1)
        with mock.patch.dict(os.environ, {"SEEDDESK_COMPILER_CACHE": str(self.store)}):
            self.assertGreater(cache.validate_shared_library(paths[0], ROOT).st_size, 0)
            object_file = paths[0].resolve()
            object_file.chmod(0o644)
            write_file(object_file, b"corrupt")
            with self.assertRaises(cache.Miss):
                cache.validate_shared_library(paths[0], ROOT)

    def test_cargo_runner_uses_declared_global_store_and_preserves_other_wrappers(self):
        command = [sys.executable, "-c", 'import json,os; print(json.dumps({k:os.environ.get(k) for k in ("RUSTC_WRAPPER","SEEDDESK_COMPILER_CACHE")}))']
        def run(environment):
            return json.loads(subprocess.check_output([sys.executable, "-B", str(ROOT / "scripts/compiler_cache.py"), "--root", str(ROOT), "--", *command], env=environment, text=True))
        environment = dict(self.environment)
        environment.pop("RUSTC_WRAPPER", None)
        environment.pop("SEEDDESK_APP_DEPENDENCY_CACHE", None)
        result = run(environment)
        self.assertEqual(result["SEEDDESK_COMPILER_CACHE"], str(self.store))
        self.assertEqual(result["RUSTC_WRAPPER"], str(ROOT / "scripts/dependency_rustc.py"))
        self.assertEqual(run(dict(environment, RUSTC_WRAPPER="existing-profiler"))["RUSTC_WRAPPER"], "existing-profiler")
        disabled = run(dict(environment, SEEDDESK_COMPILER_CACHE="disabled"))
        self.assertEqual(disabled["RUSTC_WRAPPER"], str(ROOT / "scripts/dependency_rustc.py"))

    def test_disabled_reuse_detaches_prior_outputs_without_mutating_other_targets(self):
        first, second = self.root / "first", self.root / "second"
        self.compile(first)
        self.compile(second)
        library = next(first.glob("*.rlib"))
        original = library.read_bytes()
        write_file(self.source / "lib.rs", 'pub fn value() -> &\'static str { "disabled" }\n')
        self.compile(first, environment=dict(self.environment, SEEDDESK_COMPILER_CACHE_DISABLED="1"))
        self.assertFalse(library.is_symlink())
        self.assertNotEqual(library.read_bytes(), original)
        self.assertEqual((second / library.name).read_bytes(), original)

    def test_another_filesystem_reads_the_same_physical_library(self):
        other = temp_dir(self, dir="/dev/shm", prefix="seeddesk-cache-test-")
        self.assertNotEqual(other.stat().st_dev, self.root.stat().st_dev,
                            "this contract requires a separate tmpfs target")
        first = self.root / "first"
        self.compile(first)
        self.compile(other)
        library = next(first.glob("*.rlib"))
        self.assertEqual(library.resolve(), (other / library.name).resolve())
        self.assertEqual(self.count(), 1)

    def test_killed_wrapper_keeps_the_unit_locked_until_its_compiler_exits(self):
        with ManagedPipe() as ready, ManagedPipe() as wait:
            first = self.start(self.root / "first", environment=dict(
                self.environment, CACHE_TEST_READY=str(ready.write_fd), CACHE_TEST_WAIT=str(wait.read_fd)),
                pass_fds=(ready.write_fd, wait.read_fd))
            self.assertTrue(select.select([ready.read_fd], [], [], 60)[0], "compiler did not start")
            self.assertEqual(os.read(ready.read_fd, 5), b"ready")
            first.kill()
            first.wait(timeout=60)
            lock = next((self.store / "locks").iterdir())
            self.assertRegex(lock.name, r"^bucket-[0-9a-f]{2}\Z")
            with lock.open("r+b") as stream:
                with self.assertRaises(BlockingIOError):
                    fcntl.flock(stream, fcntl.LOCK_EX | fcntl.LOCK_NB)
            second = self.start(self.root / "second")
            self.assertTrue(select.select([second.stderr], [], [], 60)[0], "contender did not report its wait")
            waiting = second.stderr.readline()
            self.assertIn(b"Requested purpose=dependency_compilation", waiting)
            self.assertIn(b"provenance=fork_inherited_process_tree_origin", waiting)
            os.write(wait.write_fd, b"x")
            first.communicate(timeout=60)
            self.finish(second)
            self.assertEqual(self.count(), 2, "an interrupted wrapper cannot publish acceptance of its compiler")

    def test_warm_adoption_waits_for_cargo_and_leaves_source_artifacts_private(self):
        target = self.root / "target"
        deps = target / "debug/deps"
        self.compile(deps)
        library = next(deps.glob("*.rlib"))
        payload = library.read_bytes()
        library.unlink()
        write_file(library, payload)
        local = write_file(deps / "liblocal-0123.rlib", payload)
        write_file(local.with_name("local-0123.d"), f"{local}: {self.root}/local.rs\n")
        lock = target / "debug/.cargo-lock"
        lock.touch()
        environment = dict(self.environment, CARGO_TARGET_DIR=str(target))
        with lock.open("r+b") as stream:
            fcntl.flock(stream, fcntl.LOCK_EX)
            self.assertEqual(cache.migrate_target(self.store, environment), 0)
            self.assertFalse(library.is_symlink())
        self.assertGreater(cache.migrate_target(self.store, environment), 0)
        self.assertTrue(library.is_symlink())
        self.assertFalse(local.is_symlink())
        # Cargo may unlink an output itself; detaching an absent file is harmless.
        library.unlink()
        cache.detach([library])
        self.assertFalse(library.exists())

    def test_link_only_compilation_keeps_a_private_timestamp_even_with_old_metadata(self):
        first, second = self.root / "first", self.root / "second"
        for root in (first, second):
            target = root / "release/deps"
            # Leftover metadata from an earlier invocation is not evidence
            # that this link-only compiler result has a private Cargo clock.
            write_file(target / "libleaf-0123456789abcdef.rmeta", b"old metadata")
            self.compile(target, arguments=self.arguments(target, emit="dep-info,link"))
            library = next(target.glob("*.rlib"))
            self.assertFalse(library.is_symlink())
            self.assertEqual(library.with_suffix(".rmeta").read_bytes(), b"old metadata")
            (root / "release/.cargo-lock").touch()
            self.assertEqual(cache.migrate_target(
                self.store, dict(self.environment, CARGO_TARGET_DIR=str(root))), 0)
            self.assertFalse(library.is_symlink())
        self.assertEqual(self.count(), 1)
        record = read_json(next((self.store / "units").glob("*.json")))
        self.assertEqual(set(record["objects"]), {library.name})

    def test_missing_cached_metadata_recompiles_instead_of_accepting_partial_output(self):
        self.compile(self.root / "first")
        path = next((self.store / "units").glob("*.json"))
        record = read_json(path)
        record["objects"] = {name: checksum for name, checksum in record["objects"].items()
                             if name.endswith(".rlib")}
        write_json(path, record, indent=None)
        self.compile(self.root / "second")
        self.assertEqual(self.count(), 2)
        self.assertTrue(next((self.root / "second").glob("*.rmeta")).is_file())

    def test_real_cargo_freshness_rebuilds_consumers_and_reuses_other_target(self):
        project = self.application_with_build_script(build_script=False)
        environment = dict(self.environment, RUSTC_WRAPPER=str(ROOT / "scripts/dependency_rustc.py"), CARGO_INCREMENTAL="0")
        environment.pop("RUSTC_WORKSPACE_WRAPPER", None)
        first, second = self.root / "one", self.root / "two"
        self.build_application(project, first, profile="debug")
        self.assertNotIn("Compiling", self.build_application(project, first, profile="debug"))
        self.build_application(project, second, profile="debug")
        initial = self.cargo_artifacts(first, "debug", "leaf", "libleaf-*.rlib")[0]
        self.assertTrue(initial.is_symlink())
        self.assertEqual(initial.resolve(), self.cargo_artifacts(second, "debug", "leaf", "libleaf-*.rlib")[0].resolve())
        def invalidate_registry_fixture():
            # Real registry sources are immutable to Cargo. This test changes
            # that fixture deliberately, so invalidate its Cargo fingerprint.
            result = subprocess.run([*rust_toolchain.rustup_command(), "run", TOOLCHAIN, "cargo", "clean", "--offline",
                                     "--manifest-path", str(project / "Cargo.toml"), "--target-dir", str(first), "-p", "leaf"],
                                    cwd="/", env=environment, capture_output=True, text=True, timeout=120)
            self.assertEqual(result.returncode, 0, result.stderr)
        write_file(self.source / "lib.rs", 'pub fn value() -> &\'static str { "changed" }\n')
        invalidate_registry_fixture()
        self.build_application(project, first, profile="debug", expected="changed")
        write_file(self.source / "lib.rs", 'pub fn value() -> &\'static str { env!("CARGO_PKG_VERSION") }\n')
        invalidate_registry_fixture()
        self.build_application(project, first, profile="debug")
        self.assertNotIn("Compiling", self.build_application(project, first, profile="debug"))

    def test_transient_home_reuses_until_source_actually_reads_it(self):
        first = dict(self.environment, HOME=str(self.root / 'isolated-test-one'))
        second = dict(self.environment, HOME=str(self.root / 'isolated-test-two'))
        self.compile(self.root / 'one', environment=first)
        self.compile(self.root / 'two', environment=second)
        self.assertEqual(self.count(), 1)
        write_file(self.source / 'lib.rs', 'pub fn home() -> &\'static str { env!("HOME") }\n')
        self.compile(self.root / 'three', environment=first)
        self.compile(self.root / 'four', environment=second)
        self.assertEqual(self.count(), 3)
        self.assertNotEqual(next((self.root / 'three').glob('*.rlib')).read_bytes(),
                            next((self.root / 'four').glob('*.rlib')).read_bytes())
        write_file(self.source / 'lib.rs', 'pub fn value() -> Option<&\'static str> { option_env!("CACHE_OPTIONAL") }\n')
        self.compile(self.root / 'unset', environment=first)
        self.compile(self.root / 'set', environment=dict(first, CACHE_OPTIONAL=''))
        self.assertEqual(self.count(), 5)

    def test_profile_feature_toolchain_and_source_path_are_meaningful_inputs(self):
        target = self.root / 'one'
        args = self.arguments(target)
        key = cache.compilation_key(str(self.compiler), args, self.environment, self.source)
        # The checked-test policy and production differ in exactly the LTO and
        # codegen-unit flags below, so a registry library compiled for one code
        # generation is never handed to the other.
        for extra in (['--cfg', 'feature="new"'], ['-C', 'opt-level=3'], ['-C', 'lto=off'],
                      ['-C', 'embed-bitcode=no'], ['-C', 'linker-plugin-lto'], ['-C', 'codegen-units=16']):
            self.assertNotEqual(key, cache.compilation_key(str(self.compiler), args + extra, self.environment, self.source))
        write_file(self.compiler.parents[1] / 'lib/rustlib/multirust-channel-manifest.toml', 'different compiler distribution')
        self.assertNotEqual(key, cache.compilation_key(str(self.compiler), args, self.environment, self.source))
        # No blanket source/cwd stripping: file! and include! can observe paths.
        relocated = self.source.with_name('relocated-1.0.0')
        shutil.copytree(self.source, relocated)
        other = [arg.replace(str(self.source), str(relocated)) for arg in args]
        self.assertNotEqual(cache.compilation_key(str(self.compiler), args, self.environment, self.source),
                            cache.compilation_key(str(self.compiler), other,
                                dict(self.environment, CARGO_MANIFEST_DIR=str(relocated)), relocated))

    def test_proc_macro_bytes_share_but_execution_is_not_replayed_and_links_detach(self):
        write_file(self.source / 'lib.rs', IDENTITY_PROC_MACRO)
        def compile_to(target):
            self.compile(target, arguments=self.arguments(target, crate_type='proc-macro'))
            return next(target.glob('*.so'))
        first = compile_to(self.root / 'one')
        second = compile_to(self.root / 'two')
        self.assertEqual(self.count(), 2)
        self.assertTrue(first.is_symlink())
        self.assertEqual(first.resolve(), second.resolve())
        original = first.read_bytes()
        consumer = self.root / 'macro-consumer'
        write_file(consumer / 'lib.rs', 'leaf::identity! { pub fn answer() -> u8 { 7 } }\n')
        self.compile_consumer(consumer, self.root / 'consumer-output', second, metadata='fixed')
        write_file(self.source / 'lib.rs', 'extern crate proc_macro; use proc_macro::TokenStream; '
                   '#[proc_macro] pub fn changed(_: TokenStream) -> TokenStream { TokenStream::new() }\n')
        compile_to(self.root / 'one')
        self.assertEqual(second.read_bytes(), original)
        self.assertNotEqual(first.read_bytes(), original)

    def test_link_only_macro_detaches_legacy_alias_and_keeps_its_private_clock(self):
        write_file(self.source / 'lib.rs', IDENTITY_PROC_MACRO)
        shared = self.root / 'shared-target'
        self.compile(shared, arguments=self.arguments(shared, crate_type='proc-macro'))
        library = next(shared.glob('*.so'))
        original = library.read_bytes()
        timestamp = library.stat().st_mtime_ns
        objects = set((self.store / 'objects').glob('*/*'))
        target = self.root / 'target/release/deps'
        target.mkdir(parents=True)
        alias = target / library.name
        alias.symlink_to(library.resolve())
        # A stale metadata file from another emission mode must not authorize
        # sharing this link-only output during compilation or warm migration.
        write_file(alias.with_suffix('.rmeta'), b'old metadata')
        self.compile(target, arguments=self.arguments(target, crate_type='proc-macro', emit='dep-info,link'))
        self.assertFalse(alias.is_symlink())
        self.assertGreater(alias.stat().st_mtime_ns, timestamp)
        self.assertEqual(library.stat().st_mtime_ns, timestamp)
        self.assertEqual(library.read_bytes(), original)
        self.assertEqual(set((self.store / 'objects').glob('*/*')), objects)
        (target.parent / '.cargo-lock').touch()
        self.assertEqual(cache.migrate_target(self.store, dict(
            self.environment, CARGO_TARGET_DIR=str(target.parents[1]))), 0)
        self.assertFalse(alias.is_symlink())

    def test_cargo_macro_build_script_reruns_keep_both_targets_fresh(self):
        project = self.application_with_build_script()
        manifest = self.source / 'Cargo.toml'
        write_file(manifest, manifest.read_text() + 'proc-macro=true\n')
        write_file(self.source / 'lib.rs', IDENTITY_PROC_MACRO)
        write_file(project / 'src/main.rs', 'leaf::identity! { fn main() { println!("1.0.0"); } }\n')
        first, second = self.root / 'one', self.root / 'two'
        for target in (first, second):
            self.build_application(project, target)
            library = self.cargo_artifacts(target, "release", "leaf", "libleaf-*.so")[0]
            self.assertFalse(library.is_symlink())
            self.assertFalse(library.with_suffix('.rmeta').exists())
            self.assertEqual(cache.migrate_target(self.store, dict(
                self.environment, CARGO_TARGET_DIR=str(target))), 0)
            self.assertNotIn('Compiling', self.build_application(project, target))
        (self.root / 'build-script-input').touch()
        for target in (first, second):
            self.assertIn('Compiling', self.build_application(project, target))
            self.assertNotIn('Compiling', self.build_application(project, target))
        self.assertNotIn('Compiling', self.build_application(project, first))
        self.assertEqual(self.cache_hits(), 0)
        self.assertFalse(list((self.store / 'objects').glob('*/*')))

    def test_actual_compiler_invalidates_feature_profile_and_distribution(self):
        write_file(self.source / 'lib.rs', 'pub fn answer() -> u8 { '
                   '#[cfg(feature="new")] { 2 } #[cfg(not(feature="new"))] { 1 } }\n')
        for name, extra in [('base', []), ('feature', ['--cfg', 'feature="new"']),
                            ('profile', ['-C', 'opt-level=3']),
                            ('checked-test', ['-C', 'opt-level=3', '-C', 'lto=off', '-C', 'embed-bitcode=no',
                                              '-C', 'codegen-units=16'])]:
            target = self.root / name
            self.compile(target, arguments=self.arguments(target, extra=extra))
        self.assertEqual(self.count(), 4)
        self.compile(self.root / 'repeat')
        self.assertEqual(self.count(), 4)
        write_file(self.compiler.parents[1] / 'lib/rustlib/multirust-channel-manifest.toml', 'new distribution')
        self.compile(self.root / 'new-distribution')
        self.assertEqual(self.count(), 5)

    def test_real_observation_reports_environment_miss_without_paths_or_values(self):
        stats = self.root / 'stats'; stats.touch()
        environment = dict(self.environment, SEEDDESK_COMPILER_CACHE_STATS=str(stats), HOME='private-value-one')
        write_file(self.source / 'lib.rs', 'pub fn home() -> &\'static str { env!("HOME") }\n')
        self.compile(self.root / 'one', environment=environment)
        self.compile(self.root / 'two', environment=environment)
        self.compile(self.root / 'three', environment=dict(environment, HOME='private-value-two'))
        result = summarize(stats.read_bytes())
        self.assertEqual(result['counts'], {'compiled': 2, 'hit': 1})
        self.assertEqual(result['reasons']['environment_changed'], 1)
        for phase in ('hashing', 'lookup', 'publication', 'compiler', 'lock_wait'):
            self.assertGreater(result['seconds'][phase], 0)
        self.assertGreater(result['compiler_cpu_seconds'], 0)
        self.assertNotIn(str(self.root), stats.read_text())
        self.assertNotIn('private-value', stats.read_text())
        self.assertNotIn('HOME', stats.read_text())

    def test_store_size_never_refuses_sharing_and_no_reference_lock_keeps_it_private(self):
        # The removed fixed cap's policy and accounting, as the live store had
        # them: neither refuses publication any more.
        write_files(self.store, {
            'budgets.json': '{"schema":1,"shared_bytes":0}',
            'budget-usage.json': '{"schema":1,"charged_bytes":181679419392}',
        })
        self.compile(self.root / 'one')
        artifact = next((self.root / 'one').glob('*.rlib'))
        self.assertTrue(artifact.is_symlink())
        self.compile(self.root / 'two')
        self.assertEqual(self.count(), 1)
        self.assertEqual(next((self.root / 'two').glob('*.rlib')).resolve(), artifact.resolve())
        (self.store / 'references.lock').unlink()
        (self.store / 'references.lock').mkdir()
        self.compile(self.root / 'unavailable')
        self.assertFalse(next((self.root / 'unavailable').glob('*.rlib')).is_symlink())
        self.assertEqual(self.count(), 2)

    def test_failed_restore_bookkeeping_never_announces_metadata_before_fallback(self):
        import cache_maintenance
        self.compile(self.root / 'one')
        path = next((self.store / 'units').glob('*.json'))
        record = read_json(path)
        record['stderr'] = json.dumps({'$message_type': 'artifact', 'artifact': '@SEEDDESK_OUTPUT@/library.rmeta', 'emit': 'metadata'}) + '\n'
        write_json(path, record, indent=None)
        target = self.root / 'two'; target.mkdir()
        output, paths, depinfo = cache.outputs(self.arguments(target))
        atomic = cache_maintenance.atomic
        def fail_last_use(path, value):
            if path.parent.name == 'units':
                raise OSError('bookkeeping unavailable')
            atomic(path, value)
        with mock.patch.dict(os.environ, self.environment), capture_streams() as (_, stream), \
                mock.patch.object(cache_maintenance, 'atomic', side_effect=fail_last_use):
            with self.assertRaises(OSError):
                cache.restore(self.store, path.stem, paths, depinfo, output)
        self.assertEqual(stream.getvalue(), '')


class PackageDirectoryTests(unittest.TestCase):
    """The rustc wrapper names each of the checkout's own packages by its
    directory below the checkout, which is the same in every checkout."""

    CHECKOUT = "/build/checkout"

    def directory(self, manifest, **extra):
        environment = {cache.CHECKOUT_ENVIRONMENT: self.CHECKOUT, "CARGO_MANIFEST_DIR": manifest,
                       "CARGO_HOME": "/build/cargo", **extra}
        return dependency_rustc.package_directory(environment, ["--crate-name", "probe"])

    def test_a_package_of_the_checkout_is_named_below_it(self):
        self.assertEqual(self.directory(f"{self.CHECKOUT}/crates/apps/seeddesk-control-ui"),
                         "crates/apps/seeddesk-control-ui")
        self.assertEqual(self.directory(f"{self.CHECKOUT}/apps/calculator"), "apps/calculator")

    def test_a_repository_app_is_named_through_the_checkouts_link(self):
        self.assertEqual(self.directory(f"{self.CHECKOUT}/app-repositories/garden/fixture-app"),
                         "app-repositories/garden/fixture-app")

    def test_a_checked_test_build_names_its_packages_below_the_link_it_compiles_through(self):
        link = f"{self.CHECKOUT}/target/seeddesk-checked-tests/.relocatable/{'r' * 40}"
        self.assertEqual(self.directory(f"{link}/crates/apps/seeddesk-app-commons"),
                         "crates/apps/seeddesk-app-commons")

    def test_a_package_from_anywhere_else_is_named_nothing(self):
        self.assertIsNone(self.directory("/build/cargo/registry/src/index/leaf-1.0.0"))
        self.assertIsNone(self.directory("/somewhere/else/fixture-app"))
        self.assertIsNone(self.directory(self.CHECKOUT), "the checkout's root package lies below nothing")

    def test_without_a_cache_the_checkout_is_the_wrappers_own(self):
        environment = {"CARGO_MANIFEST_DIR": str(ROOT / "crates/apps/seeddesk-app-commons")}
        self.assertEqual(dependency_rustc.package_directory(environment, []),
                         "crates/apps/seeddesk-app-commons")

    def test_relative_source_paths_start_in_the_workspace_not_the_member(self):
        link = f"{self.CHECKOUT}/target/seeddesk-checked-tests/.relocatable/{'r' * 40}"
        for checkout in [self.CHECKOUT, link]:
            environment = {cache.CHECKOUT_ENVIRONMENT: self.CHECKOUT,
                           "CARGO_MANIFEST_DIR": f"{checkout}/apps/settings/crates/input"}
            self.assertEqual(dependency_rustc.package_directory(environment, []),
                             "apps/settings/crates/input")
            self.assertEqual(dependency_rustc.source_directory(environment, [], cwd=f"{checkout}/apps/settings"),
                             "apps/settings")
            self.assertEqual(dependency_rustc.source_directory(environment, [], cwd=checkout), "")
            self.assertIsNone(dependency_rustc.source_directory(environment, [], cwd="/somewhere/else"))

    def run_wrapper(self, environment, compiler, arguments=("--crate-name", "probe"), *, cwd=None):
        with contextlib.ExitStack() as stack:
            stack.enter_context(mock.patch.dict(os.environ, environment))
            if cwd is not None:
                stack.enter_context(mock.patch.object(dependency_rustc.os, "getcwd", return_value=cwd))
            stack.enter_context(mock.patch.object(dependency_rustc, "rustc", compiler))
            stack.enter_context(mock.patch.object(sys, "argv", ["dependency_rustc.py", "rustc", *arguments]))
            self.assertEqual(dependency_rustc.main(), 0)

    def test_the_compiler_receives_both_package_and_source_origins(self):
        seen = []

        def compiler(_compiler, _arguments):
            seen.append((os.environ.get(dependency_rustc.PACKAGE_DIRECTORY),
                         os.environ.get(dependency_rustc.SOURCE_DIRECTORY)))
            return 0

        environment = {cache.CHECKOUT_ENVIRONMENT: self.CHECKOUT,
                       "CARGO_MANIFEST_DIR": f"{self.CHECKOUT}/apps/settings/crates/input"}
        self.run_wrapper(environment, compiler, cwd=f"{self.CHECKOUT}/apps/settings")
        self.assertEqual(seen, [("apps/settings/crates/input", "apps/settings")])

    def test_a_compilation_named_nothing_never_keeps_an_inherited_name(self):
        seen = []

        def compiler(_compiler, _arguments):
            seen.append((os.environ.get(dependency_rustc.PACKAGE_DIRECTORY),
                         os.environ.get(dependency_rustc.SOURCE_DIRECTORY)))
            return 0

        environment = {dependency_rustc.PACKAGE_DIRECTORY: "apps/inherited",
                       dependency_rustc.SOURCE_DIRECTORY: "apps/inherited",
                       "CARGO_MANIFEST_DIR": "/somewhere/else/fixture-app"}
        self.run_wrapper(environment, compiler)
        self.assertEqual(seen, [(None, None)])

    def test_cargo_never_hears_of_the_package_directory(self):
        # Cargo marks a unit stale if dep-info names an env var absent from Cargo's own env;
        # app-commons rebuilt every time until dep-info stopped naming it.
        output = temp_dir(self)
        depinfo = output / "probe-0123abcd.d"
        lines = [f"{output}/libprobe-0123abcd.rlib: src/lib.rs\n", "\n", "src/lib.rs:\n", "\n",
                 "# env-dep:CARGO_PKG_NAME=probe\n",
                 f"# env-dep:{dependency_rustc.PACKAGE_DIRECTORY}=crates/apps/probe\n",
                 f"# env-dep:{dependency_rustc.SOURCE_DIRECTORY}=\n"]

        def compiler(_compiler, _arguments):
            write_file(depinfo, "".join(lines))
            return 0

        arguments = ["--crate-name", "probe", "--emit=dep-info,metadata,link", "-C", "extra-filename=-0123abcd",
                     "--out-dir", str(output), "src/lib.rs"]
        environment = {cache.CHECKOUT_ENVIRONMENT: "/build/checkout",
                       "CARGO_MANIFEST_DIR": "/build/checkout/crates/apps/probe"}
        self.run_wrapper(environment, compiler, arguments)
        self.assertEqual(depinfo.read_text(), "".join(lines[:-2]))


FAULTING_MAIN = '''#[inline(never)]
fn fail() -> u32 {
    panic!("{}", local::LABEL)
}

fn main() {
    println!("{}", fail());
}
'''
FAILING_LINE = 3


class RemappingTests(unittest.TestCase):
    """What every compilation of the checkout adds to Cargo's arguments,
    with the cache or without it."""

    CHECKOUT = "/build/checkout"
    LINK = f"{CHECKOUT}/target/seeddesk-checked-tests/.relocatable/{'r' * 40}"

    def remapping(self, manifest, *arguments, compiler="/toolchain/bin/rustc", out_dir=None, name="probe"):
        environment = {cache.CHECKOUT_ENVIRONMENT: self.CHECKOUT, "CARGO_MANIFEST_DIR": manifest,
                       "CARGO_HOME": "/build/cargo"}
        out_dir = out_dir or f"{manifest.split('/crates/')[0]}/target/release/deps"
        arguments = ["--crate-name", name, "--out-dir", out_dir, *arguments]
        with mock.patch.dict(os.environ, environment, clear=True):
            package = cache.package_of(os.environ, arguments)
            return cache.remapping(compiler, arguments, package)

    def targets(self, remapped):
        return {argument.removeprefix("--remap-path-prefix=") for argument in remapped}

    def test_every_library_is_remapped_however_it_compiles(self):
        library = self.targets(self.remapping(f"{self.CHECKOUT}/crates/probe", "--crate-type", "lib"))
        self.assertIn(f"{self.CHECKOUT}=/seeddesk", library)
        macro = self.targets(self.remapping(f"{self.CHECKOUT}/crates/probe", "--crate-type", "proc-macro"))
        self.assertIn(f"{self.CHECKOUT}=/seeddesk", macro, "a procedural macro of the checkout's own too")
        registry = self.remapping("/build/cargo/registry/src/index/leaf-1.0.0", "--crate-type", "lib",
                                  out_dir=f"{self.CHECKOUT}/target/release/deps")
        self.assertIn(f"{self.CHECKOUT}/target/release=/seeddesk-target/release", self.targets(registry))

    def test_an_executable_through_the_checked_test_link_names_only_the_link(self):
        for kind in (("--test",), ("--crate-type", "bin")):
            remapped = self.remapping(f"{self.LINK}/crates/probe", *kind, out_dir=f"{self.LINK}/target/release/deps")
            self.assertEqual(remapped, [f"--remap-path-prefix={self.CHECKOUT}={self.LINK}",
                                        f"--remap-path-prefix={self.LINK}={self.LINK}"], kind)

    def test_other_executables_build_scripts_and_lints_compile_as_cargo_asked(self):
        self.assertEqual(self.remapping(f"{self.CHECKOUT}/crates/probe", "--crate-type", "bin"), [],
                         "a production executable is left as it was")
        self.assertEqual(self.remapping(f"{self.CHECKOUT}/crates/probe", "--test"), [])
        self.assertEqual(self.remapping(f"{self.LINK}/crates/probe", "--crate-type", "bin", name="build_script_build",
                                        out_dir=f"{self.LINK}/target/release/build/x"), [])
        self.assertEqual(self.remapping(f"{self.CHECKOUT}/crates/probe", "--crate-type", "lib",
                                        compiler="/toolchain/bin/clippy-driver"), [])

    def test_a_command_the_wrapper_does_not_compile_claims_no_remapping_scheme(self):
        encoded = cache.FLAG_SEPARATOR.join(["-Cinstrument-coverage", *cache.REMAP_FLAGS, "-Clink-dead-code"])
        self.assertEqual(cache.unmarked({"CARGO_ENCODED_RUSTFLAGS": encoded})["CARGO_ENCODED_RUSTFLAGS"],
                         "-Cinstrument-coverage\x1f-Clink-dead-code")
        only = {"CARGO_ENCODED_RUSTFLAGS": cache.FLAG_SEPARATOR.join(cache.REMAP_FLAGS), "OTHER": "kept"}
        self.assertEqual(cache.unmarked(only), {"OTHER": "kept"})
        self.assertEqual(cache.unmarked({"OTHER": "kept"}), {"OTHER": "kept"})
        environment = dict(os.environ, SEEDDESK_APP_DEPENDENCY_CACHE="/somewhere/isolated",
                           CARGO_ENCODED_RUSTFLAGS=cache.FLAG_SEPARATOR.join(cache.REMAP_FLAGS))
        shown = subprocess.run([sys.executable, "-B", str(ROOT / "scripts/compiler_cache.py"), "--root", str(ROOT),
                                "--", "/usr/bin/printenv", "CARGO_ENCODED_RUSTFLAGS"],
                               env=environment, capture_output=True, text=True, timeout=60)
        self.assertEqual((shown.returncode, shown.stdout), (1, ""), "the flag leaves with the only one it had")

    def test_the_wrapper_and_scripts_cargo_sh_name_one_scheme(self):
        flags = re.search(r'^PATH_REMAP_RUSTFLAGS="--cfg\$\{FLAG_SEPARATOR\}seeddesk_path_remap=\\"([0-9]+)\\""$',
                          (ROOT / "scripts/cargo.sh").read_text(), re.MULTILINE)
        self.assertIsNotNone(flags, "scripts/cargo.sh hands Cargo the remapping scheme's flag")
        self.assertEqual(flags.group(1), cache.REMAP_SCHEME)
        self.assertEqual(cache.REMAP_FLAGS, ("--cfg", f'seeddesk_path_remap="{flags.group(1)}"'))


class CheckedExecutableTests(unittest.TestCase):
    """Checked-test fault executables compiled via one checkout's link are stored checkout-neutral
    and restored into another so compressed line-table backtraces name the runner checkout's
    sources.
    """

    def setUp(self):
        # Checkouts only relocate when their path leaves room for the link within RELOCATION_LENGTH;
        # gate runner worktree paths exceed it, whereas temp_dir is always short.
        self.root = temp_dir(self)
        self.store = self.root / "store"
        self.store.mkdir()

    def checkout(self, name):
        checkout = self.root / name
        write_files(checkout, {
            "Cargo.toml": '[workspace]\nmembers=["local","app"]\nresolver="2"\n',
            "local/Cargo.toml": '[package]\nname="local"\nversion="0.1.0"\nedition="2021"\n',
            "local/src/lib.rs": 'pub const LABEL: &str = "fault";\n',
            "app/Cargo.toml": (
                '[package]\nname="app"\nversion="0.1.0"\nedition="2021"\n'
                '[dependencies]\nlocal={path="../local"}\n'
            ),
            "app/src/main.rs": FAULTING_MAIN,
        })
        return checkout

    def compile(self, checkout, *, through_link=True, disabled=False):
        """Compile the workspace's executable as a build of fault executables
        does (line tables, panic=abort), through the checkout's checked-test
        link unless told otherwise; the bytes Cargo left."""
        import checked_test_reuse as reuse
        relocation = reuse.relocation_for(checkout)
        self.assertIsNotNone(relocation)
        target = checkout / "target/seeddesk-checked-tests/fault"
        manifest = checkout / "Cargo.toml"
        if through_link:
            relocation.ensure()
            target, manifest = relocation.cargo_path(target), relocation.cargo_path(manifest)
        extra = {
            "RUSTC_WRAPPER": str(ROOT / "scripts/dependency_rustc.py"),
            "SEEDDESK_COMPILER_CACHE": str(self.store),
            "CARGO_INCREMENTAL": "0",
            "PYTHONDONTWRITEBYTECODE": "1",
            "SEEDDESK_COMPILER_CACHE_TRACER": "",
            cache.CHECKOUT_ENVIRONMENT: str(checkout),
        }
        if disabled:
            extra["SEEDDESK_COMPILER_CACHE_DISABLED"] = "1"
        environment = clean_environ(
            drop_names=("RUSTC_WORKSPACE_WRAPPER", "OUT_DIR", "CARGO_TARGET_DIR", "SEEDDESK_COMPILER_CACHE_STATS"),
            extra=extra,
        )
        command = [*rust_toolchain.rustup_command(), "run", TOOLCHAIN, "cargo", "build", "--release", "--offline",
                   "--manifest-path", str(manifest), "--target-dir", str(target),
                   "--config", 'profile.release.debug="line-tables-only"', "--config", 'profile.release.strip="none"',
                   "--config", 'profile.release.lto="off"', "--config", "profile.release.codegen-units=16",
                   "--config", 'profile.release.panic="abort"']
        result = subprocess.run(command, cwd="/", env=environment, capture_output=True, text=True, timeout=300)
        self.assertEqual(result.returncode, 0, result.stderr)
        return relocation, (checkout / "target/seeddesk-checked-tests/fault/release/app").read_bytes()

    def backtrace(self, executable):
        result = subprocess.run([str(executable)], cwd="/", env=dict(os.environ, RUST_BACKTRACE="full"),
                                capture_output=True, text=True, timeout=60)
        self.assertNotEqual(result.returncode, 0)
        lines = result.stderr.splitlines()
        for index, line in enumerate(lines):
            # Line tables alone name a frame without its module, `fail`; fuller
            # debug information names it `app[...]::fail`.
            if re.search(r" - (?:app(?:\[[0-9a-f]+\])?::)?fail$", line):
                for following in lines[index + 1:index + 3]:
                    if location := re.match(r"\s+at (.+):([0-9]+):[0-9]+$", following):
                        return location.group(1), int(location.group(2)), result.stderr
        self.fail(f"the backtrace names no frame of fail:\n{result.stderr}")

    def test_a_restored_fault_executable_names_the_checkout_it_was_restored_to(self):
        import build_identity
        import checked_test_reuse as reuse
        producer, receiver = self.checkout("a"), self.checkout("receiving-checkout-with-a-longer-name")
        relocation, compiled = self.compile(producer)
        # As a compiled build keeps it: localized, then neutral. Before the
        # link named the checkout in every unit, its resolved name stayed in
        # their line tables and nothing was kept.
        kept = relocation.neutral(relocation.from_compiler(compiled), "app")
        for name in (producer, producer.resolve()):
            self.assertFalse(os.fsencode(name) in kept, f"the kept executable names {name}")
        restored = write_file(
            receiver / "target/seeddesk-checked-tests/fault/release/app",
            reuse.relocation_for(receiver).localize(kept),
            executable=True,
        )
        subprocess.run([build_identity.OBJCOPY, "--compress-debug-sections=zlib", str(restored)], check=True)
        self.assertFalse(os.fsencode(producer) in restored.read_bytes(), "the restored executable names its producer")
        path, line, text = self.backtrace(restored)
        self.assertEqual(os.path.normpath(path), str(receiver / "app/src/main.rs"), text)
        self.assertEqual(line, FAILING_LINE, text)
        self.assertTrue(Path(path).is_file(), "the frame resolves to the receiving checkout's source")
        self.assertNotIn(str(producer) + "/", text)

    def test_a_compilation_without_the_cache_is_remapped_all_the_same(self):
        checkout = self.checkout("a")
        relocation, compiled = self.compile(checkout, disabled=True)
        relocation.neutral(relocation.from_compiler(compiled), "app")
        release = checkout / "target/seeddesk-checked-tests/fault/release"
        libraries = [*(release / "deps").glob("liblocal-*.r*"), *(release / "build/local").glob("*/out/liblocal-*.r*")]
        self.assertTrue(libraries)
        for library in libraries:
            self.assertFalse(os.fsencode(checkout) in library.read_bytes(), f"{library.name} names its checkout")

    def test_an_executable_outside_the_link_compiles_as_cargo_asked(self):
        checkout = self.checkout("a")
        _, compiled = self.compile(checkout, through_link=False)
        self.assertTrue(os.fsencode(checkout.resolve()) in compiled,
                        "a production executable's line tables name the directory it compiled in, as before")
        release = checkout / "target/seeddesk-checked-tests/fault/release"
        library = [*(release / "deps").glob("liblocal-*.rlib"), *(release / "build/local").glob("*/out/liblocal-*.rlib")][0]
        self.assertFalse(os.fsencode(checkout) in library.read_bytes(), "its libraries are remapped")
