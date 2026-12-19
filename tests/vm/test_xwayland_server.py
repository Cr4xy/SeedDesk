#!/usr/bin/env python3
"""
Offline checks on the pinned X server's pins, release identity, and host contract.
Prevents drift that only fails later in Meson logs or silently hosts an unvalidated X11 server.
"""

from __future__ import annotations

import json
import dataclasses
import hashlib
import os
from pathlib import Path
import re
import stat
import sys
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
for _path in (ROOT / "scripts", Path(__file__).resolve().parent):
    if os.fspath(_path) not in sys.path:
        sys.path.insert(0, os.fspath(_path))

import xwayland_server  # noqa: E402
import test_job_model  # noqa: E402
import atomic_file  # noqa: E402
import native_archive_cache  # noqa: E402
import repo_test_support as support  # noqa: E402
import third_party_archives  # noqa: E402
import third_party_notices  # noqa: E402

COMPOSITOR = ROOT / "src/compositor.rs"
HARNESS_CONFIGURATION = ROOT / "tests/vm/vm_acceptance/configuration.py"
COMPOSITOR_MODULES = ROOT / "src/compositor"
APPLICATION_ISOLATION = COMPOSITOR_MODULES / "applications/isolation.rs"
CONTROLLER_CONTRACT = ROOT / "src/bin/seeddeskctl/contract.rs"
CONTROLLER_PREFLIGHT_HOST = ROOT / "src/bin/seeddeskctl/preflight/host.rs"
VM_LAYER_RUNNER = ROOT / "scripts/run-vm-layer.sh"
LAUNCHER = ROOT / "scripts/run.sh"
# The complete runtime a launch builds when its commit has no kept build, and
# the same one Mutator's Restart SeedDesk control builds for that situation.
CANONICAL_RUNTIME = ROOT / "scripts/canonical-runtime.sh"
# What `native_input_identity` answers on a fixture host.
NATIVE_INPUTS = {
    "profile": "ubuntu-24.04",
    "packages": {"gcc": "4:13.2.0-7ubuntu1", "libpixman-1-dev": "0.42.2-1build1", "meson": "1.3.2-1ubuntu1"},
}


def rust_string_constant(source: Path, name: str) -> str:
    match = re.search(
        # rustfmt moves a long value onto the next line.
        rf'const {re.escape(name)}: &str =\s*"([^"]*)";', source.read_text()
    )
    assert match is not None, f"{source} declares no {name}"
    return match.group(1)


def compositor_source() -> str:
    return COMPOSITOR.read_text() + "".join(
        source.read_text() for source in sorted(COMPOSITOR_MODULES.rglob("*.rs"))
    )


def rust_pair_list(source: Path, name: str) -> list[tuple[str, str]]:
    text = source.read_text()
    start = text.index(f"const {name}: [(&str, &str); ")
    body = text[text.index("= [", start) + 3 : text.index("];", start)]
    return [
        (first, second)
        for first, second in re.findall(r'\("([^"]*)", "([^"]*)"\)', body)
    ]


def rust_string_list(source: Path, name: str) -> list[str]:
    text = source.read_text()
    start = text.index(f"const {name}: [&str; ")
    body = text[text.index("= [", start) + 3 : text.index("];", start)]
    return re.findall(r'"([^"]*)"', body)


class CompilationWidthTests(unittest.TestCase):
    def run_compile_step(self, environment: dict[str, str]) -> list[str]:
        with mock.patch.object(xwayland_server.subprocess, 'run', return_value=mock.Mock(returncode=0)) as run:
            xwayland_server.run_step(
                ['ninja', '-C', 'build', '-j', '@SEEDDESK_WORKERS@'],
                cwd=Path('.'),
                environment=environment,
                what='compile',
            )
        return run.call_args.args[0]

    def test_the_real_main_compile_recipe_declares_its_worker_width(self):
        root = support.temp_dir(self)
        built = support.write_file(root / 'build/hw/xwayland/Xwayland', b'executable')
        with mock.patch.object(xwayland_server, 'run_step') as step:
            self.assertEqual(xwayland_server.build_xwayland(mock.Mock(version='fixture'), root, root / 'prefix', {}), built)
        self.assertEqual(step.call_args_list[-1].args[0],
                         ['ninja', '-C', 'build', '-j', '@SEEDDESK_WORKERS@'])

    def test_admitted_dispatch_honors_one_and_a_narrower_declared_width(self):
        for width in (1, 3):
            with self.subTest(width=width):
                command = self.run_compile_step(
                    {'SEEDDESK_TEST_WORKER_CPUS': '8', 'SEEDDESK_GATE_CARGO_JOBS': str(width)})
                self.assertEqual(command, ['ninja', '-C', 'build', '-j', str(width)])

    def test_dispatch_clamps_worker_width_to_admitted_cpus(self):
        command = self.run_compile_step({'SEEDDESK_TEST_WORKER_CPUS': '2', 'SEEDDESK_GATE_CARGO_JOBS': '8'})
        self.assertEqual(command, ['ninja', '-C', 'build', '-j', '2'])


class ResourceDirectories(unittest.TestCase):
    def unknown_identity_loader(self):
        release = support.write_file(support.temp_dir(self) / "os-release", "ID=unrecognised\nVERSION_ID=99\n")
        load = xwayland_server.host_requirements.load
        with self.assertRaises(xwayland_server.host_requirements.HostDistributionUnavailable):
            load(ROOT, os_release=release)
        return lambda root: load(root, os_release=release)

    def test_unknown_identity_does_not_prevent_a_satisfied_build_environment(self):
        with mock.patch.object(xwayland_server.shutil, "which", return_value="/fixture/tool"), \
                mock.patch.object(xwayland_server.subprocess, "run", return_value=mock.Mock(returncode=0)), \
                mock.patch.object(xwayland_server.host_requirements, "load", side_effect=self.unknown_identity_loader()) as load:
            xwayland_server.check_build_environment()
            load.assert_not_called()

    def test_unknown_identity_preserves_the_real_missing_tool_and_driver_errors(self):
        with mock.patch.object(xwayland_server.host_requirements, "load", side_effect=self.unknown_identity_loader()), \
                mock.patch.object(xwayland_server.shutil, "which", return_value=None):
            with self.assertRaisesRegex(xwayland_server.BuildError, "needs the command"):
                xwayland_server.check_build_environment()
            with mock.patch.object(xwayland_server, "DRI_DRIVER_DIRECTORIES", ("/fixture/absent-dri",)):
                with self.assertRaisesRegex(xwayland_server.BuildError, "no Mesa DRI driver directory"):
                    xwayland_server.dri_driver_directory()

    def test_unmapped_owners_follow_the_root_library_trust_rule(self):
        initial = "0 0 4294967295\n"
        sandboxed = "1000 1000 1\n"
        mapped_overflow = "0 100000 65536\n"
        for owner, mapping, expected in (
            (0, initial, True), (1000, initial, False), (65534, initial, False),
            (65534, sandboxed, True), (1000, sandboxed, False),
            (65534, mapped_overflow, False), (65534, None, False),
        ):
            with self.subTest(owner=owner, mapping=mapping):
                self.assertEqual(
                    xwayland_server.immutable_root_owner(owner, 65534, mapping), expected
                )

    def test_ordered_font_and_encoding_probes_preserve_the_preferred_path(self):
        for candidates in (xwayland_server.FONT_DIRECTORIES, xwayland_server.ENCODING_DIRECTORIES):
            seen = []
            def probe(path):
                seen.append(str(path))
                return path
            self.assertEqual(xwayland_server.resource_directory(candidates, probe), candidates[0])
            self.assertEqual(seen, [candidates[0]])
            self.assertEqual(xwayland_server.resource_directory(candidates,
                lambda path: path if str(path) == candidates[1] else None), candidates[1])
            self.assertEqual(xwayland_server.resource_directory(candidates, lambda path: None), candidates[0])

    def test_the_recorded_fedora_font_layout_selects_its_x11_directories(self):
        # Fedora 44's xorg-x11-fonts-misc package installs only these two
        # directories; no /usr/share/fonts/X11 path exists there.
        fedora = {"/usr/share/X11/fonts/misc", "/usr/share/X11/fonts/encodings"}
        def probe(path):
            return path if str(path) in fedora else None
        self.assertEqual(xwayland_server.resource_directory(xwayland_server.FONT_DIRECTORIES, probe),
                         "/usr/share/X11/fonts/misc")
        self.assertEqual(xwayland_server.resource_directory(xwayland_server.ENCODING_DIRECTORIES, probe),
                         "/usr/share/X11/fonts/encodings")

    def test_an_unsafe_preferred_directory_never_falls_back(self):
        def unsafe(path):
            raise xwayland_server.BuildError("unsafe resource directory")
        with self.assertRaisesRegex(xwayland_server.BuildError, "unsafe resource"):
            xwayland_server.resource_directory(xwayland_server.FONT_DIRECTORIES, unsafe)

    def test_directory_verification_checks_ownership_modes_and_type(self):
        path = Path("/usr/share/fonts/misc")
        safe = mock.Mock(st_uid=0, st_mode=stat.S_IFDIR | 0o755)
        with mock.patch.object(Path, "lstat", return_value=safe):
            self.assertEqual(xwayland_server.verified_directory(path), path)
        with mock.patch.object(Path, "lstat", side_effect=FileNotFoundError):
            self.assertIsNone(xwayland_server.verified_directory(path))
        for metadata in (mock.Mock(st_uid=1000, st_mode=stat.S_IFDIR | 0o755),
                         mock.Mock(st_uid=0, st_mode=stat.S_IFDIR | 0o775),
                         mock.Mock(st_uid=0, st_mode=stat.S_IFLNK | 0o777)):
            with mock.patch.object(Path, "lstat", return_value=metadata):
                with self.assertRaises(xwayland_server.BuildError):
                    xwayland_server.verified_directory(path)

    def test_a_sandbox_root_owned_by_the_user_is_not_judged(self):
        # A Mutator sandbox's `/` is its own empty root, owned by the invoking
        # user; every component below it is still judged.
        path = Path("/usr/share/fonts/misc")
        root_owned = mock.Mock(st_uid=0, st_mode=stat.S_IFDIR | 0o755)
        user_owned = mock.Mock(st_uid=1000, st_mode=stat.S_IFDIR | 0o755)
        inspected = []

        def metadata(component, below):
            inspected.append(str(component))
            if str(component) == "/":
                return user_owned
            return user_owned if str(component) == below else root_owned

        with mock.patch.object(Path, "lstat", autospec=True,
                               side_effect=lambda component: metadata(component, None)):
            self.assertEqual(xwayland_server.verified_directory(path), path)
        self.assertNotIn("/", inspected)
        with mock.patch.object(Path, "lstat", autospec=True,
                               side_effect=lambda component: metadata(component, "/usr")):
            with self.assertRaisesRegex(xwayland_server.BuildError, "component /usr must"):
                xwayland_server.verified_directory(path)

    def test_font_selection_changes_only_the_font_option(self):
        for selected in xwayland_server.FONT_DIRECTORIES:
            with mock.patch.object(xwayland_server, "resource_directory", return_value=selected):
                expected = tuple(option.replace(xwayland_server.DEFAULT_FONT_PATH, selected)
                    for option in xwayland_server.XWAYLAND_OPTIONS)
                self.assertEqual(xwayland_server.xwayland_options(), expected)
        self.assertEqual(xwayland_server.XWAYLAND_BUILD, "SeedDesk managed Xwayland cursor shapes 1, client handoff 1")

    def test_selected_resource_paths_are_cache_inputs(self):
        with mock.patch.object(xwayland_server, "resource_directory", return_value="/fonts/first"):
            first = xwayland_server.recipe_identity()
        with mock.patch.object(xwayland_server, "resource_directory", return_value="/fonts/second"):
            self.assertNotEqual(first, xwayland_server.recipe_identity())


class PinnedSources(unittest.TestCase):
    def setUp(self) -> None:
        # Recipe-document checks use explicit preferred-path fixtures. The
        # ordered resource probes and trust decisions are exercised above.
        self.enterContext(mock.patch.object(
            xwayland_server, "resource_directory", side_effect=lambda paths: paths[0]
        ))

    @staticmethod
    def write_cached_server(cache: Path, identity: str, body: bytes, *, native_inputs: dict | None = None) -> Path:
        built = cache / "build" / identity
        server = support.write_file(built / "Xwayland", body)
        receipt: dict = {"recipe": identity, "sha256": xwayland_server.sha256_file(server)}
        if native_inputs is not None:
            receipt["native_inputs"] = native_inputs
        support.write_json(built / "receipt.json", receipt)
        return server

    def assert_receipt(self, server: Path, identity: str, native_inputs: dict) -> None:
        receipt = support.read_json(server.parent / "receipt.json")
        self.assertEqual(receipt["recipe"], identity)
        self.assertEqual(receipt["native_inputs"], native_inputs)
        self.assertEqual(receipt["sha256"], xwayland_server.sha256_file(server))

    @staticmethod
    def flag_value(command: list[str], flag: str) -> str:
        return command[command.index(flag) + 1]

    def test_every_source_is_pinned_by_digest(self) -> None:
        for source in xwayland_server.SOURCES:
            with self.subTest(source.name):
                self.assertRegex(source.sha256, r"^[0-9a-f]{64}$")
                self.assertIn(source.version, source.url)
                self.assertTrue(source.purpose.strip())
                self.assertIn(source.recipe, {*xwayland_server.RECIPES, "xwayland"})

    def test_sources_are_distinct_and_unpack_into_their_own_directory(self) -> None:
        names = [source.name for source in xwayland_server.SOURCES]
        digests = [source.sha256 for source in xwayland_server.SOURCES]
        directories = [source.directory for source in xwayland_server.SOURCES]
        self.assertEqual(len(names), len(set(names)))
        self.assertEqual(len(digests), len(set(digests)))
        self.assertEqual(len(directories), len(set(directories)))

    def test_the_x_server_is_the_last_source_built(self) -> None:
        # Every other pinned source is something the server links or includes,
        # so the server has to be built after all of them.
        recipes = [source.recipe for source in xwayland_server.SOURCES]
        self.assertEqual(recipes.count("xwayland"), 1)
        self.assertEqual(recipes[-1], "xwayland")

    def test_a_verified_cached_server_is_used_without_building(self) -> None:
        cache = support.temp_dir(self)
        identity = xwayland_server.recipe_identity()
        server = self.write_cached_server(cache, identity, b"cached pinned server", native_inputs=NATIVE_INPUTS)
        with mock.patch.object(xwayland_server, "check_build_environment") as check, \
                mock.patch.object(xwayland_server, "native_input_identity", return_value=NATIVE_INPUTS):
            self.assertEqual(xwayland_server.build_server(cache), server)
        check.assert_not_called()
        self.assertEqual(server.read_bytes(), b"cached pinned server")

    def build_with(self, cache: Path, identity: str, native_inputs: dict, produced: Path):
        source = xwayland_server.SOURCES[-1]
        with (
            mock.patch.object(
                xwayland_server, "recipe_identity", return_value=identity
            ),
            mock.patch.object(
                xwayland_server, "native_input_identity", return_value=native_inputs
            ),
            mock.patch.object(xwayland_server, "SOURCES", (source,)),
            mock.patch.object(xwayland_server, "check_build_environment") as check,
            mock.patch.object(
                xwayland_server, "download", return_value=Path("archive")
            ),
            mock.patch.object(
                xwayland_server, "unpack", return_value=Path("unpacked")
            ),
            mock.patch.object(
                xwayland_server, "build_xwayland", return_value=produced
            ) as build,
            mock.patch.object(
                xwayland_server, "manifest", return_value={"recipe": identity}
            ),
        ):
            server = xwayland_server.build_server(cache)
        return server, build.call_count, check.call_count

    def test_a_new_server_is_built_and_its_receipt_names_it(self) -> None:
        root = support.temp_dir(self)
        identity = "d" * 64
        produced = support.write_file(root / "produced-Xwayland", b"new pinned server")
        server, built, _checked = self.build_with(root / "cache", identity, NATIVE_INPUTS, produced)
        self.assertEqual(built, 1)
        self.assertEqual(server.read_bytes(), b"new pinned server")
        self.assert_receipt(server, identity, NATIVE_INPUTS)

    def test_a_toolchain_change_rebuilds_the_cached_server_in_its_place(self) -> None:
        # The entry is named by the recipe alone, so after a compiler or
        # library update the same pin finds the same entry: its receipt is
        # what says it was built with what the host no longer has.
        root = support.temp_dir(self)
        cache = root / "cache"
        identity = "e" * 64
        first = support.write_file(root / "first-Xwayland", b"server built with the old toolchain")
        server, built, _checked = self.build_with(cache, identity, NATIVE_INPUTS, first)
        self.assertEqual(built, 1)
        again, built, checked = self.build_with(cache, identity, NATIVE_INPUTS, first)
        self.assertEqual((again, built, checked), (server, 0, 0))
        updated = json.loads(json.dumps(NATIVE_INPUTS))
        updated["packages"]["libpixman-1-dev"] = "0.42.2-1build1.1"
        second = support.write_file(root / "second-Xwayland", b"server built with the new toolchain")
        rebuilt, built, checked = self.build_with(cache, identity, updated, second)
        self.assertEqual((rebuilt, built, checked), (server, 1, 1))
        self.assertEqual(rebuilt.read_bytes(), b"server built with the new toolchain")
        self.assert_receipt(rebuilt, identity, updated)
        # A package removed since is a change too, never a dropped input.
        removed = json.loads(json.dumps(updated))
        removed["packages"]["libpixman-1-dev"] = None
        _server, built, _checked = self.build_with(cache, identity, removed, second)
        self.assertEqual(built, 1)

    def test_a_server_cached_before_its_toolchain_was_recorded_is_rebuilt(self) -> None:
        root = support.temp_dir(self)
        cache = root / "cache"
        identity = "f" * 64
        self.write_cached_server(cache, identity, b"server of unknown toolchain")
        produced = support.write_file(root / "produced-Xwayland", b"server of a known toolchain")
        server, built, checked = self.build_with(cache, identity, NATIVE_INPUTS, produced)
        self.assertEqual((built, checked), (1, 1))
        self.assertEqual(server.read_bytes(), b"server of a known toolchain")

    def test_the_native_inputs_are_the_installed_packages_the_host_profile_names(self) -> None:
        import host_requirements

        for profile in ("ubuntu-24.04", "arch"):
            with self.subTest(profile):
                requirements = host_requirements.load(ROOT, profile=profile)
                backend = host_requirements.BACKENDS[requirements.backend]
                asked: list[list[str]] = []

                def versions(names, asked=asked):
                    asked.append(list(names))
                    return tuple(sorted((name, None if index == 0 else f"{index}.0")
                                        for index, name in enumerate(names)))

                with mock.patch.object(host_requirements, "load", return_value=requirements), \
                        mock.patch.object(backend, "environment_versions", side_effect=versions):
                    identity = xwayland_server.native_input_identity()
                expected = {name for package in requirements.packages
                            if package.need_id in xwayland_server.NATIVE_INPUT_NEEDS
                            and package.not_applicable is None
                            for name in (package.name, *package.alternatives)}
                self.assertEqual(set(asked[0]), expected)
                self.assertEqual(identity["profile"], profile)
                self.assertEqual(set(identity["packages"]), expected)
                self.assertIn(None, identity["packages"].values())
                with mock.patch.object(host_requirements, "load", return_value=requirements), \
                        mock.patch.object(backend, "environment_versions",
                                          side_effect=host_requirements.RequirementsError("unreadable")):
                    with self.assertRaises(xwayland_server.BuildError):
                        xwayland_server.native_input_identity()

    def test_the_build_job_is_keyed_on_every_native_input_the_cache_is_bound_to(self) -> None:
        # The component store reuses the server under build-xserver's key and
        # the local cache under its receipt; both must answer to the same
        # host packages, or one would reuse what the other rebuilds.
        definitions, problems = test_job_model.parse_tree_definitions(ROOT)
        self.assertEqual(problems, [])
        self.assertEqual(set(definitions.by_id["build-xserver"].host_needs),
                         set(xwayland_server.NATIVE_INPUT_NEEDS))
        self.assertLessEqual(set(xwayland_server.NATIVE_INPUT_NEEDS),
                             set(definitions.by_id["tests-root-headless-session"].host_needs))
        self.assertLessEqual({need for _library, need in xwayland_server.BUILD_LIBRARIES},
                             set(xwayland_server.NATIVE_INPUT_NEEDS))

    def test_the_server_release_is_the_pinned_one(self) -> None:
        server = xwayland_server.SOURCES[-1]
        self.assertEqual(server.version, xwayland_server.XWAYLAND_VERSION)
        self.assertEqual(
            server.url,
            "https://xorg.freedesktop.org/archive/individual/xserver/"
            f"xwayland-{xwayland_server.XWAYLAND_VERSION}.tar.xz",
        )

    def test_the_build_keeps_the_two_options_that_carry_explicit_sync(self) -> None:
        # Glamor and DRI3 form the explicit-sync path; without both, the server hands the compositor
        # buffers it cannot wait on, defeating why SeedDesk owns the X server.
        self.assertIn("-Dglamor=true", xwayland_server.XWAYLAND_OPTIONS)
        self.assertIn("-Ddri3=true", xwayland_server.XWAYLAND_OPTIONS)

    def test_the_server_is_hardened_and_built_without_xvideo(self) -> None:
        # The recipe's CFLAGS replace whatever hardening a distribution's own
        # build flags would add, so the recipe states it, and the XVideo
        # extension nothing in SeedDesk uses is left out of the server.
        environment = xwayland_server.build_environment(Path("/prefix"))
        for flag in ("-fstack-protector-strong", "-fstack-clash-protection",
                     "-fcf-protection", "-D_FORTIFY_SOURCE=3", "-O2"):
            self.assertIn(flag, environment["CFLAGS"].split())
        self.assertEqual(environment["LDFLAGS"].split(), ["-Wl,-z,relro", "-Wl,-z,now"])
        self.assertIn("-Dxv=false", xwayland_server.XWAYLAND_OPTIONS)
        self.assertNotIn("-Dxv=true", xwayland_server.XWAYLAND_OPTIONS)

    def test_the_cursor_translation_is_a_manifested_part_of_the_recipe(self) -> None:
        patch = xwayland_server.XWAYLAND_CURSOR_SHAPES_PATCH
        self.assertTrue(patch.is_file())
        manifest = xwayland_server.manifest()
        self.assertEqual(
            manifest["cursor_shapes_patch"]["sha256"],
            xwayland_server.sha256_file(patch),
        )
        self.assertIn(
            f"-Dbuilder_string={xwayland_server.XWAYLAND_BUILD}",
            xwayland_server.XWAYLAND_OPTIONS,
        )

    def test_every_patch_is_a_manifested_part_of_the_recipe_in_build_order(self) -> None:
        manifest = xwayland_server.manifest()
        self.assertEqual(
            [patch.path.name for patch in xwayland_server.XWAYLAND_PATCHES],
            ["xwayland-cursor-shapes.patch", "xwayland-client-handoff.patch"],
        )
        for patch in xwayland_server.XWAYLAND_PATCHES:
            self.assertTrue(patch.path.is_file())
            self.assertEqual(manifest[patch.name]["sha256"], xwayland_server.sha256_file(patch.path))

    def test_the_handoff_patch_adopts_one_socket_per_message_with_ordinary_authorization(self) -> None:
        patch = xwayland_server.XWAYLAND_CLIENT_HANDOFF_PATCH.read_text()
        added = [line[1:] for line in patch.splitlines() if line.startswith("+") and not line.startswith("+++")]
        adoption = "\n".join(added)
        self.assertIn('strcmp(argv[i], "-handofffd")', adoption)
        self.assertIn("AddClientOnHandedOverFD(int fd)", adoption)
        # Upstream's AddClientOnOpenFD marks its client TRANS_NOXAUTH. The
        # handed-over client must instead meet the server's access control.
        self.assertNotIn("TRANS_NOXAUTH", adoption)
        self.assertIn("received_count != 1", adoption)
        self.assertIn("S_ISSOCK", adoption)
        self.assertIn("MSG_CMSG_CLOEXEC", adoption)
        # Handed-over clients wait for the window manager like listened ones.
        self.assertIn("SetNotifyFd(handoff_fd, handoff_ready, X_NOTIFY_READ, NULL);", adoption)

    def test_the_cursor_patch_uses_names_and_keeps_a_generic_surface_fallback(self) -> None:
        patch = xwayland_server.XWAYLAND_CURSOR_SHAPES_PATCH.read_text()
        self.assertIn("NameForAtom(cursor->name)", patch)
        self.assertIn('NAMED_CURSOR("hand2", POINTER)', patch)
        self.assertIn("wp_cursor_shape_device_v1_set_shape", patch)
        self.assertIn("xwl_shm_create_pixmap", patch)

    def test_the_manifest_is_a_stable_document(self) -> None:
        manifest = xwayland_server.manifest()
        self.assertEqual(json.loads(json.dumps(manifest)), manifest)
        self.assertEqual(manifest["version"], xwayland_server.XWAYLAND_VERSION)
        self.assertRegex(str(manifest["recipe"]), r"^[0-9a-f]{64}$")
        self.assertEqual(
            [entry["name"] for entry in manifest["sources"]],
            [source.name for source in xwayland_server.SOURCES],
        )

    def test_archive_fetches_retry_dropped_connections_within_a_bound(self) -> None:
        destination = Path("/tmp/pinned-archive.part")
        command = xwayland_server.archive_download_command(
            xwayland_server.SOURCES[0], destination
        )

        self.assertEqual(command[0], "curl")
        for flag in ("--fail", "--location", "--retry-all-errors"):
            self.assertIn(flag, command)
        for flag, expected in (("--retry", "11"), ("--retry-delay", "3"),
                               ("--retry-max-time", "300"), ("--connect-timeout", "20"),
                               ("--output", str(destination))):
            self.assertEqual(self.flag_value(command, flag), expected)

    def test_only_a_stalled_transfer_is_bounded(self) -> None:
        command = xwayland_server.archive_download_command(xwayland_server.SOURCES[0], Path('archive'))
        self.assertEqual(self.flag_value(command, '--speed-limit'), '1')
        self.assertEqual(self.flag_value(command, '--speed-time'), '60')
        self.assertNotIn('--max-time', command)

    def test_downloads_use_the_upstream_compatible_http_transport(self) -> None:
        failed = mock.Mock(returncode=1, stderr="network unavailable")
        temporary = support.temp_dir(self)
        with mock.patch.object(xwayland_server.subprocess, "run", return_value=failed) as run, \
                mock.patch.object(native_archive_cache, "session") as session:
            session.return_value.__enter__.return_value = None
            with self.assertRaises(xwayland_server.BuildError):
                xwayland_server.download(xwayland_server.SOURCES[0], temporary / "archives")

        command = run.call_args.args[0]
        for flag in ("--http1.1", "--fail", "--location", "--retry-all-errors"):
            self.assertIn(flag, command)
        self.assertEqual(self.flag_value(command, "--retry"), "11")
        self.assertEqual(self.flag_value(command, "--retry-delay"), "3")
        self.assertEqual(command[-1], xwayland_server.SOURCES[0].url)


class SharedNativeArchives(unittest.TestCase):

    def setUp(self):
        self.root = support.temp_dir(self)
        self.shared = self.root / "shared"
        self.enterContext(mock.patch.object(native_archive_cache, "default_directory",
                                            return_value=self.shared))
        self.source = xwayland_server.SOURCES[0]
        self.set_payload(b"exact pinned native source archive")
        self.run = self.enterContext(mock.patch.object(xwayland_server.subprocess, "run",
                                                       side_effect=self.fetch))

    def set_payload(self, data: bytes) -> None:
        self.payload = data
        self.source = dataclasses.replace(self.source, sha256=hashlib.sha256(data).hexdigest())

    def assert_no_published_archives(self) -> None:
        self.assertEqual(list((self.root / "one/archives").iterdir()), [])
        self.assertEqual(list((self.shared / "objects").iterdir()), [])

    def fetch(self, command, **_kwargs):
        # curl writes only its private stage. No public name exists yet.
        self.assertFalse((self.shared / "objects" / self.source.sha256).exists())
        atomic_file.write_bytes(Path(command[command.index("--output") + 1]), self.payload)
        return mock.Mock(returncode=0)

    def download(self, worktree="one", source=None):
        return xwayland_server.download(source or self.source, self.root / worktree / "archives")

    def test_two_worktrees_share_a_checked_download_by_content(self):
        first = self.download()
        renamed = dataclasses.replace(self.source, url="https://example.invalid/another-name.tar.xz")
        second = self.download("two", renamed)
        self.assertEqual(self.run.call_count, 1)
        self.assertNotEqual(first.name, second.name)
        self.assertEqual(second.read_bytes(), self.payload)
        self.assertEqual([path.name for path in (self.shared / "objects").iterdir()],
                         [self.source.sha256])
        # Local writes, removal and eviction cannot damage the other copies.
        with first.open("r+b") as stream:  # atomic-write: exempt simulate a consumer modifying its own inode
            stream.write(b"bad")
        self.assertEqual(second.read_bytes(), self.payload)
        self.assertEqual((self.shared / "objects" / self.source.sha256).read_bytes(), self.payload)

    def test_a_warm_local_cache_seeds_the_shared_store_without_fetching(self):
        local = support.write_file(
            self.root / "one/archives" / f"{self.source.sha256}-{self.source.archive}", self.payload)
        self.assertEqual(self.download(), local)
        shared = self.shared / "objects" / self.source.sha256
        inode = shared.stat().st_ino
        self.download()
        self.assertEqual(shared.stat().st_ino, inode)
        self.assertEqual(self.download("two").read_bytes(), self.payload)
        self.run.assert_not_called()

    def test_corrupt_shared_and_local_bytes_are_never_reused(self):
        for corrupt_shared in (True, False):
            with self.subTest(corrupt_shared=corrupt_shared):
                first = self.download()
                support.write_file(self.root / "two/archives" / first.name, b"corrupt local bytes")
                if corrupt_shared:
                    atomic_file.write_bytes(self.shared / "objects" / self.source.sha256,
                                            b"corrupt shared bytes under the right name")
                before = self.run.call_count
                self.assertEqual(self.download("two").read_bytes(), self.payload)
                self.assertEqual(self.run.call_count - before, int(corrupt_shared))

    def test_a_changed_pin_does_not_reuse_a_previous_archive(self):
        self.download()
        self.set_payload(b"a different upstream release")
        self.assertEqual(self.download("two").read_bytes(), self.payload)
        self.assertEqual(self.run.call_count, 2)

    def test_shared_symlinks_are_rejected_without_touching_their_targets(self):
        cache = native_archive_cache.ArchiveCache(self.shared)
        outside = support.write_file(self.root / "outside", self.payload)
        (cache.objects / self.source.sha256).symlink_to(outside)
        self.assertEqual(self.download().read_bytes(), self.payload)
        self.run.assert_called_once()
        self.assertEqual(outside.read_bytes(), self.payload)

    def test_failed_or_cancelled_downloads_publish_nothing(self):
        for outcome in (mock.Mock(returncode=1, stderr="network unavailable"), KeyboardInterrupt()):
            with self.subTest(outcome=outcome):
                def interrupted(command, **kwargs):
                    self.fetch(command, **kwargs)
                    if isinstance(outcome, BaseException):
                        raise outcome
                    return outcome
                self.run.side_effect = interrupted
                expected = KeyboardInterrupt if isinstance(outcome, BaseException) else xwayland_server.BuildError
                with self.assertRaises(expected):
                    self.download()
                self.assert_no_published_archives()
        self.run.side_effect = self.fetch
        self.assertEqual(self.download("two").read_bytes(), self.payload)

    def test_an_upstream_checksum_mismatch_is_still_a_build_failure(self):
        self.source = dataclasses.replace(self.source, sha256="0" * 64)
        with self.assertRaisesRegex(xwayland_server.BuildError, "not to the pinned"):
            self.download()
        self.assert_no_published_archives()

    def test_an_unavailable_shared_cache_keeps_the_checked_local_fallback(self):
        with mock.patch.object(native_archive_cache, "ArchiveCache", side_effect=OSError("read-only")):
            self.assertEqual(self.download().read_bytes(), self.payload)
            self.download()
        self.run.assert_called_once()

    def test_a_local_write_failure_keeps_the_shared_archive_for_other_worktrees(self):
        self.download()
        cache = native_archive_cache.ArchiveCache(self.shared)
        with mock.patch.object(atomic_file, "replacing", side_effect=OSError("local disk full")):
            self.assertFalse(cache.restore(self.source.sha256, self.root / "destination"))
        self.assertEqual((cache.objects / self.source.sha256).read_bytes(), self.payload)
        self.assertEqual(self.download("two").read_bytes(), self.payload)
        self.run.assert_called_once()

    def test_publication_is_atomic_on_a_mismatch_or_cancellation(self):
        target = support.write_file(self.root / "destination", b"previous complete copy")
        source = support.write_file(self.root / "source", self.payload)
        with self.assertRaises(ValueError):
            native_archive_cache.ArchiveCache.copy_checked(source, target, "0" * 64)
        digest = mock.Mock()
        digest.update.side_effect = KeyboardInterrupt
        with mock.patch.object(native_archive_cache.hashlib, "sha256", return_value=digest):
            with self.assertRaises(KeyboardInterrupt):
                native_archive_cache.ArchiveCache.copy_checked(source, target, self.source.sha256)
        self.assertEqual(target.read_bytes(), b"previous complete copy")
        self.assertEqual(sorted(path.name for path in self.root.iterdir()), ["destination", "source"])

    def test_byte_and_entry_limits_evict_old_copies_without_harming_worktrees(self):
        for name, entries, capacity in (("bytes", 128, 2 * len(self.payload)),
                                        ("entries", 2, 512 * 1024 * 1024)):
            with self.subTest(limit=name), \
                    mock.patch.object(native_archive_cache, "MAX_CACHE_BYTES", capacity), \
                    mock.patch.object(native_archive_cache, "MAX_ENTRIES", entries):
                self.shared = self.root / name
                # setUp's default_directory patch must follow this subtest's store.
                with mock.patch.object(native_archive_cache, "default_directory", return_value=self.shared):
                    self.set_payload(self.payload[:-1] + b"1")
                    local = self.download(name + "one")
                    old_checksum = self.source.sha256
                    os.utime(self.shared / "objects" / old_checksum, ns=(1, 1))
                    for suffix in (b"2", b"3"):
                        self.set_payload(self.payload[:-1] + suffix)
                        self.download(name + suffix.decode())
                    objects = list((self.shared / "objects").iterdir())
                    self.assertEqual(len(objects), 2)
                    self.assertLessEqual(sum(path.stat().st_size for path in objects), capacity)
                    self.assertFalse((self.shared / "objects" / old_checksum).exists())
                    self.assertTrue(local.is_file())

    def test_oversized_archives_remain_usable_locally_without_shared_retention(self):
        with mock.patch.object(native_archive_cache, "MAX_ARCHIVE_BYTES", len(self.payload) - 1):
            self.assertEqual(self.download().read_bytes(), self.payload)
        self.assertEqual(list((self.shared / "objects").iterdir()), [])

    def test_abandoned_publication_stages_are_reclaimed(self):
        cache = native_archive_cache.ArchiveCache(self.shared)
        atomic_file.write_bytes(cache.objects / f".{self.source.sha256}.abcdef.partial", b"interrupted")
        self.download()
        self.assertEqual([path.name for path in cache.objects.iterdir()], [self.source.sha256])

    def test_notice_reading_reuses_the_builds_checked_archive_without_fetching(self):
        self.set_payload(support.tar_bytes({"COPYING": b"Fixture permissive license\n"}, prefix="upstream/"))
        checkout = self.root / "checkout"
        # The X server build keeps its checked archive where notices look.
        built = xwayland_server.download(self.source, checkout / third_party_archives.NATIVE_ARCHIVES)
        expected = third_party_notices.archive_notices(built, self.source.sha256)[1]
        self.assertEqual(expected, {"COPYING": "Fixture permissive license\n"})
        with mock.patch.object(third_party_notices, "pinned_sources", return_value=(self.source,)):
            def read(root: Path, notices: str) -> dict:
                cache = third_party_notices.NoticeCache(root, self.root / notices)
                [(source, found)] = third_party_notices.native_evidence(root, cache)
                self.assertIs(source, self.source)
                return found

            self.assertEqual(read(checkout, "notices"), expected)
            self.assertEqual(read(self.root / "other", "other-notices"), expected)
            self.run.assert_called_once()
            # Once read, the evidence needs no archive at all.
            built.unlink()
            (self.shared / "objects" / self.source.sha256).unlink()
            self.assertEqual(read(checkout, "notices"), expected)
        self.run.assert_called_once()


class OneStatedRelease(unittest.TestCase):
    """
    The pinned release and build must match across broker, controller compatibility token, and
    harness;
    any drift either breaks every X11 app or accepts an unvalidated server.
    """

    def test_the_broker_requires_the_pinned_release(self) -> None:
        self.assertEqual(
            rust_string_constant(APPLICATION_ISOLATION, "MANAGED_X_SERVER_VERSION"),
            xwayland_server.XWAYLAND_VERSION,
        )

    def test_the_controller_states_the_pinned_release(self) -> None:
        self.assertEqual(
            rust_string_constant(CONTROLLER_CONTRACT, "X_SERVER_VERSION"),
            xwayland_server.XWAYLAND_VERSION,
        )

    @staticmethod
    def harness_constant(name: str) -> str:
        match = re.search(rf'^{re.escape(name)} = "([^"]*)"$', HARNESS_CONFIGURATION.read_text(), re.M)
        assert match is not None
        return match.group(1)

    def test_the_harness_asserts_the_pinned_release(self) -> None:
        self.assertEqual(self.harness_constant("X_SERVER_VERSION"), xwayland_server.XWAYLAND_VERSION)

    def test_every_copy_the_upgrade_rewrites_states_the_pinned_release(self) -> None:
        # The dependency upgrade moves a pin together with every copy
        # scripts/native_sources.py declares for it, so each declared copy
        # must state exactly the pinned release, in the one form it rewrites.
        import native_sources

        pins = {source.name: source.version for source in xwayland_server.SOURCES}
        for (name, path), stated in native_sources.stated_versions(ROOT).items():
            with self.subTest(source=name, path=path):
                self.assertEqual(stated, pins[name])
        copies = {copy.path for source in native_sources.UPSTREAMS for copy in source.stated}
        for path in (APPLICATION_ISOLATION, CONTROLLER_CONTRACT, HARNESS_CONFIGURATION):
            self.assertIn(path.relative_to(ROOT).as_posix(), copies)

    def test_the_broker_requires_the_seeddesk_build(self) -> None:
        self.assertEqual(
            rust_string_constant(APPLICATION_ISOLATION, "MANAGED_X_SERVER_BUILD"),
            xwayland_server.XWAYLAND_BUILD,
        )

    def test_the_controller_states_the_seeddesk_build(self) -> None:
        self.assertEqual(
            rust_string_constant(CONTROLLER_CONTRACT, "X_SERVER_BUILD"),
            xwayland_server.XWAYLAND_BUILD,
        )

    def test_the_harness_asserts_the_seeddesk_build(self) -> None:
        self.assertEqual(self.harness_constant("X_SERVER_BUILD"), xwayland_server.XWAYLAND_BUILD)


class HostContract(unittest.TestCase):
    """
    Preflight runs long before the build and is the only place users are told which packages to
    install,
    so its list must match what the recipe actually consumes.
    """

    def test_build_commands_match(self) -> None:
        self.assertEqual(
            rust_pair_list(CONTROLLER_PREFLIGHT_HOST, "X_SERVER_BUILD_COMMANDS"),
            [tuple(entry) for entry in xwayland_server.BUILD_COMMANDS],
        )

    def test_build_libraries_match(self) -> None:
        self.assertEqual(
            rust_pair_list(CONTROLLER_PREFLIGHT_HOST, "X_SERVER_BUILD_LIBRARIES"),
            [tuple(entry) for entry in xwayland_server.BUILD_LIBRARIES],
        )

    def test_dri_driver_directories_match(self) -> None:
        self.assertEqual(
            rust_string_list(CONTROLLER_PREFLIGHT_HOST, "DRI_DRIVER_DIRECTORIES"),
            list(xwayland_server.DRI_DRIVER_DIRECTORIES),
        )

    def test_the_runtime_keyboard_contract_matches_the_build(self) -> None:
        # Xwayland compiles keymaps via compiled-in paths to xkbcomp and XKB data;
        # preflight drift passes on hosts where X11 keyboards fail to start.
        self.assertEqual(
            rust_string_constant(CONTROLLER_PREFLIGHT_HOST, "XKBCOMP_PATH"),
            f"{xwayland_server.XKB_BIN_DIRECTORY}/xkbcomp",
        )
        self.assertEqual(
            rust_string_constant(CONTROLLER_PREFLIGHT_HOST, "XKB_DATA_DIRECTORY"),
            xwayland_server.XKB_DIRECTORY,
        )
        for option in (
            f"-Dxkb_dir={xwayland_server.XKB_DIRECTORY}",
            f"-Dxkb_bin_dir={xwayland_server.XKB_BIN_DIRECTORY}",
        ):
            self.assertIn(option, xwayland_server.XWAYLAND_OPTIONS)


class CarriedThroughTheGate(unittest.TestCase):

    def test_the_job_gate_builds_it_and_hands_it_to_every_vm_job(self) -> None:
        # Tracks the X server through all layers: `build-xserver` -> release runtime -> VM runtime
        # (with fault executables), plus the standalone runtime build.
        definitions = test_job_model.definitions_document(ROOT)
        jobs = {job["id"]: job for job in definitions["jobs"]}
        self.assertIn("scripts/xwayland_server.py build", jobs["build-xserver"]["command"])
        self.assertIn('--output "$PWD/target/release/Xwayland"', jobs["build-xserver"]["command"])
        self.assertIn("build-xserver", jobs["build-runtime"]["depends_on"])
        self.assertIn("build-runtime", jobs["build-runtime-fault"]["depends_on"])
        runtime = (ROOT / "scripts/build-vm-runtime.sh").read_text()
        self.assertIn("python3 scripts/xwayland_server.py build", runtime)
        self.assertIn('--output "$TARGET_DIRECTORY/release/Xwayland"', runtime)
        vm_jobs = [job for job in jobs.values() if job["kind"] == "vm"]
        parsed, problems = test_job_model.parse_tree_definitions(ROOT)
        self.assertEqual(problems, [])
        self.assertTrue(vm_jobs)
        for job in vm_jobs:
            with self.subTest(job=job["id"]):
                self.assertIn("build-runtime-fault", parsed.dependency_closure(job["id"]))
                self.assertIn('--production-release-directory "$PWD/target/release"', job["command"])
        runner = VM_LAYER_RUNNER.read_text()
        self.assertIn(
            '--xwayland "$PRODUCTION_RELEASE_DIRECTORY/Xwayland"', runner
        )

    def test_every_launch_installs_it(self) -> None:
        launcher = LAUNCHER.read_text()
        runtime = CANONICAL_RUNTIME.read_text()
        # Self-built launches use `canonical-runtime.sh` (`build-runtime`), while kept-build
        # launches
        # take `Xwayland` from the retained launch dir; both hand one to the controller.
        self.assertIn("scripts/canonical-runtime.sh", launcher)
        self.assertIn('"build-runtime"', runtime)
        self.assertIn("sdscheduler-ensure.sh", runtime)
        self.assertIn('LAUNCH_X_SERVER="$RETAINED_LAUNCH_DIRECTORY/Xwayland"', launcher)
        self.assertIn('--xwayland "$LAUNCH_X_SERVER"', launcher)

    def test_the_broker_names_no_machine_supplied_x_server(self) -> None:
        # The broker must start the pinned Xwayland by absolute path with no distro fallback;
        # checks for the quoted literal so prose mentioning `/usr/bin/Xwayland` remains allowed.
        self.assertNotIn('"/usr/bin/Xwayland"', compositor_source())
