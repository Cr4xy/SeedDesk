"""The checkout's own libraries, and libraries a procedural macro runs in,
reused across checkouts by what their traced compilation read -- and every
change to what it read, declared or not, compiling again."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

TESTS = Path(__file__).resolve().parent
if os.fspath(TESTS) not in sys.path:
    sys.path.insert(0, os.fspath(TESTS))
from repo_test_support import ROOT, clean_environ, temp_dir, write_file, write_files  # noqa: E402
import compiler_trace  # noqa: E402
from compiler_cache_metrics import emit, summarize  # noqa: E402
import rust_toolchain  # noqa: E402

TOOLCHAIN = rust_toolchain.read_pin(ROOT).release

# A procedural macro that reads a file of its crate's consumer, as
# wayland-scanner reads protocol XML: rustc's dep-info never names it.
READER = r'''
extern crate proc_macro;
use proc_macro::TokenStream;
fn manifest() -> String { std::env::var("CARGO_MANIFEST_DIR").unwrap() }
#[proc_macro]
pub fn read_len(input: TokenStream) -> TokenStream {
    let name = input.to_string().trim_matches('"').to_owned();
    let text = std::fs::read_to_string(format!("{}/{name}", manifest())).unwrap();
    format!("{}", text.len()).parse().unwrap()
}
#[proc_macro]
pub fn exists(input: TokenStream) -> TokenStream {
    let name = input.to_string().trim_matches('"').to_owned();
    format!("{}", std::path::Path::new(&format!("{}/{name}", manifest())).exists()).parse().unwrap()
}
#[proc_macro]
pub fn count(input: TokenStream) -> TokenStream {
    let name = input.to_string().trim_matches('"').to_owned();
    format!("{}", std::fs::read_dir(format!("{}/{name}", manifest())).unwrap().count()).parse().unwrap()
}
#[proc_macro]
pub fn link_len(input: TokenStream) -> TokenStream {
    let name = input.to_string().trim_matches('"').to_owned();
    let target = std::fs::read_link(format!("{}/{name}", manifest())).unwrap();
    format!("{}", target.as_os_str().len()).parse().unwrap()
}
#[proc_macro]
pub fn child(_: TokenStream) -> TokenStream {
    let status = std::process::Command::new("/bin/true").status().unwrap();
    format!("{}", status.success()).parse().unwrap()
}
#[proc_macro]
pub fn socket(_: TokenStream) -> TokenStream {
    let bound = std::net::UdpSocket::bind("127.0.0.1:0").is_ok();
    format!("{bound}").parse().unwrap()
}
#[proc_macro]
pub fn kernel(input: TokenStream) -> TokenStream {
    let name = input.to_string().trim_matches('"').to_owned();
    format!("{}", std::fs::read(&name).map(|data| data.len() > 0).unwrap_or(false)).parse().unwrap()
}
'''

LIBRARY = '''pub const DATA: usize = reader::read_len!("data.txt");
pub const EXTRA: bool = reader::exists!("extra.txt");
pub const ASSETS: usize = reader::count!("assets");
pub const LINK: usize = reader::link_len!("link");
pub const INCLUDED: &str = include_str!("../../included.txt");
pub const VARIABLE: &str = env!("PROBE_VALUE");
include!(concat!(env!("OUT_DIR"), "/generated.rs"));
mod part;
pub fn report() -> String {
    format!("{DATA} {EXTRA} {ASSETS} {LINK} {} {VARIABLE} {} {}", INCLUDED.trim(), generated(), part::PART)
}
'''

# It also leaves a file naming its own checkout that the library never reads,
# as smithay's leaves the C feature probes it compiled with debug information.
BUILD_SCRIPT = '''fn main() {
    println!("cargo:rerun-if-changed=template.txt");
    let text = std::fs::read_to_string("template.txt").unwrap();
    let out = std::env::var("OUT_DIR").unwrap();
    std::fs::write(format!("{out}/probe.txt"), std::env::var("CARGO_MANIFEST_DIR").unwrap()).unwrap();
    std::fs::write(format!("{out}/generated.rs"),
                   format!("pub fn generated() -> &'static str {{ {:?} }}\\n", text.trim())).unwrap();
}
'''


class TracedReuseTests(unittest.TestCase):
    def setUp(self):
        fixtures = ROOT / '.artifacts/compiler-cache-tests'
        fixtures.mkdir(parents=True, exist_ok=True)
        self.root = temp_dir(self, dir=fixtures)
        self.store = self.root / "store"
        self.home = self.root / "cargo"
        self.tracer = compiler_trace.available()
        self.assertIsNotNone(self.tracer, "this host offers no tracer the compiler cache can use")
        self.reader = self._write_registry_crate("reader", lib=READER, extra_toml="[lib]\nproc-macro=true\n")
        self.runs = 0

    def _write_registry_crate(self, name, *, lib, extra_toml="", build_rs=None):
        package = self.home / f"registry/src/index/{name}-1.0.0"
        files = {
            "Cargo.toml": f'[package]\nname="{name}"\nversion="1.0.0"\nedition="2021"\n{extra_toml}',
            "src/lib.rs": lib,
        }
        if build_rs is not None:
            files["build.rs"] = build_rs
        write_files(package, files)
        return package

    def _checkout_with_dep(self, name, dep_name, dep_path):
        checkout = self.checkout(name)
        manifest = checkout / "local/Cargo.toml"
        write_file(manifest, manifest.read_text() + f'{dep_name}={{path={json.dumps(str(dep_path))}}}\n')
        return checkout

    def _checkout_with_lib(self, name, lib_prefix, *, main=None):
        checkout = self.checkout(name)
        write_file(checkout / "local/src/lib.rs", lib_prefix + LIBRARY)
        if main is not None:
            write_file(checkout / "app/src/main.rs", main)
        return checkout

    def checkout(self, name):
        checkout = self.root / name
        write_files(checkout, {
            "Cargo.toml": '[workspace]\nmembers=["local","app"]\nresolver="2"\n',
            "local/Cargo.toml": (
                '[package]\nname="local"\nversion="0.1.0"\nedition="2021"\n'
                f'[dependencies]\nreader={{path={json.dumps(str(self.reader))}}}\n'
            ),
            "local/build.rs": BUILD_SCRIPT,
            "local/src/lib.rs": LIBRARY,
            "local/src/part.rs": "pub const PART: u8 = 1;\n",
            "local/data.txt": "hello\n",
            "local/template.txt": "generated\n",
            "included.txt": "included\n",
            "local/assets/one": "1",
            "app/Cargo.toml": (
                '[package]\nname="app"\nversion="0.1.0"\nedition="2021"\n[dependencies]\nlocal={path="../local"}\n'
            ),
            "app/src/main.rs": 'fn main() { println!("{}", local::report()); }\n',
        })
        (checkout / "local/link").symlink_to("assets/one")
        return checkout

    def build(self, checkout, *, tracer=None, store=None, value="one", success=True, home=None, target=None,
              path=None):
        """Build checkout in its own target, returning the report, cache evidence, and Cargo output;
        home mirrors scripts/cargo.sh's per-invocation layout with a checked-test HOME underneath.
        """
        self.runs += 1
        stats = self.root / f"stats-{self.runs}"
        stats.touch()
        target = target or self.root / f"target-{self.runs}"
        extra = dict(
            CARGO_HOME=str(self.home), CARGO_INCREMENTAL="0", PYTHONDONTWRITEBYTECODE="1",
            RUSTC_WRAPPER=str(ROOT / "scripts/dependency_rustc.py"),
            SEEDDESK_COMPILER_CACHE=str(store or self.store), SEEDDESK_COMPILER_CACHE_STATS=str(stats),
            SEEDDESK_COMPILER_CACHE_CHECKOUT=str(checkout),
            SEEDDESK_COMPILER_CACHE_TRACER=self.tracer if tracer is None else tracer, PROBE_VALUE=value,
        )
        if path is not None:
            extra["PATH"] = path
        environment = clean_environ(drop_names=("RUSTC_WORKSPACE_WRAPPER", "OUT_DIR", "CARGO_TARGET_DIR"), extra=extra)
        (store or self.store).mkdir(exist_ok=True)
        command = [*rust_toolchain.rustup_command(), "run", TOOLCHAIN, "cargo", "build", "--release", "--offline",
                   "--message-format=json-diagnostic-rendered-ansi",
                   "--manifest-path", str(checkout / "Cargo.toml"), "--target-dir", str(target)]
        if home is not None:
            environment.update(CARGO_HOME="/proc/self/fd/9", HOME=str(home / "test-home"),
                               XDG_CACHE_HOME=str(home / "test-home/.cache"),
                               RUSTUP_HOME=os.environ.get("RUSTUP_HOME") or os.path.expanduser("~/.rustup"))
            command = ["/bin/sh", "-c", 'exec 9<"$0" && exec "$@"', str(home), *command]
        result = subprocess.run(command, cwd="/", env=environment, capture_output=True, text=True, timeout=300)
        if not success:
            self.assertNotEqual(result.returncode, 0)
            return None, summarize(stats.read_bytes()), result
        self.assertEqual(result.returncode, 0, result.stderr + self.messages(result))
        report = subprocess.check_output([str(target / "release/app")], text=True).strip()
        return report, summarize(stats.read_bytes()), result

    @staticmethod
    def messages(result):
        rendered = []
        for line in result.stdout.splitlines():
            try:
                message = json.loads(line)
            except ValueError:
                continue
            if message.get("reason") == "compiler-message":
                rendered.append(message["message"].get("rendered") or "")
        return "\n".join(rendered)

    def path_kinds(self, evidence):
        return evidence["cost_by_scope"].get("path", {})

    def cargo_artifact(self, target_name, package, pattern):
        matches = [
            *self.root.glob(f"{target_name}/release/deps/{pattern}"),
            *self.root.glob(f"{target_name}/release/build/{package}/*/out/{pattern}"),
        ]
        self.assertTrue(matches, (target_name, package, pattern))
        return matches[0]

    def test_a_path_library_compiles_once_for_checkouts_at_different_paths(self):
        first, first_evidence, _ = self.build(self.checkout("a"))
        second, evidence, _ = self.build(self.checkout("a-much-longer-checkout-name"))
        self.assertEqual(first, second)
        self.assertGreater(first_evidence["compiler_peak_bytes"]["largest"], 1 << 20)
        self.assertGreaterEqual(first_evidence["concurrent_compiler_peak_bytes"]["bytes"],
                                first_evidence["compiler_peak_bytes"]["largest"])
        self.assertEqual(self.path_kinds(first_evidence)["compiled"]["count"], 1)
        self.assertNotIn("hit", self.path_kinds(first_evidence))
        self.assertEqual(self.path_kinds(evidence)["hit"]["count"], 1)
        self.assertNotIn("compiled", self.path_kinds(evidence))
        libraries = [self.cargo_artifact(f"target-{run}", "local", "liblocal-*.rlib") for run in (1, 2)]
        self.assertEqual(libraries[0].resolve(), libraries[1].resolve())
        for library in libraries:
            for checkout in ("a", "a-much-longer-checkout-name"):
                self.assertNotIn(str(self.root / checkout).encode(), library.read_bytes())
        depinfo = self.cargo_artifact("target-2", "local", "local-*.d").read_text()
        self.assertIn("local/src/part.rs", depinfo)
        self.assertIn(str(self.root / "target-2/release/build"), depinfo)
        self.assertNotIn(str(self.root / "a") + "/", depinfo)
        self.assertNotIn("target-1", depinfo)

    def test_where_the_store_lies_does_not_part_two_checkouts(self):
        # rustc follows a dependency's link into the store's objects, which
        # are named by the content the key already holds.
        plain = self._write_registry_crate("plain", lib="pub fn plain() -> u8 { 1 }\n")
        first = self._checkout_with_dep("holds-the-store", "plain", plain)
        store = first / ".artifacts/store"
        store.mkdir(parents=True)
        self.build(first, store=store)
        linked = self.cargo_artifact(f"target-{self.runs}", "plain", "libplain-*.rlib")
        self.assertTrue(linked.is_symlink() and linked.resolve().is_relative_to(store / "objects"))
        _, evidence, _ = self.build(self._checkout_with_dep("elsewhere", "plain", plain), store=store)
        self.assertEqual(self.path_kinds(evidence)["hit"]["count"], 1)

    def test_every_input_the_trace_saw_misses_when_it_changes(self):
        base, _, _ = self.build(self.checkout("base"))
        self.assertEqual(base, "6 false 1 10 included one generated 1")

        def relink(path, target):
            path.unlink()
            path.symlink_to(target)

        changes = [
            ("a source file", lambda c: write_file(c / "local/src/part.rs", "pub const PART: u8 = 2;\n"),
             "6 false 1 10 included one generated 2", {}),
            ("an included file", lambda c: write_file(c / "included.txt", "changed\n"),
             "6 false 1 10 changed one generated 1", {}),
            ("a file only the macro read", lambda c: write_file(c / "local/data.txt", "hello, world\n"),
             "13 false 1 10 included one generated 1", {}),
            ("a file the macro asked about", lambda c: write_file(c / "local/extra.txt", ""),
             "6 true 1 10 included one generated 1", {}),
            ("a directory the macro listed", lambda c: write_file(c / "local/assets/two", "2"),
             "6 false 2 10 included one generated 1", {}),
            ("a link the macro read", lambda c: relink(c / "local/link", "assets/../assets/one"),
             "6 false 1 20 included one generated 1", {}),
            ("an environment variable env! read", lambda c: None,
             "6 false 1 10 included two generated 1", {"value": "two"}),
            ("a build script's output", lambda c: write_file(c / "local/template.txt", "regenerated\n"),
             "6 false 1 10 included one regenerated 1", {}),
        ]
        for number, (name, change, expected, options) in enumerate(changes):
            with self.subTest(name):
                checkout = self.checkout(f"changed-{number}")
                change(checkout)
                report, evidence, _ = self.build(checkout, **options)
                self.assertEqual(report, expected)
                self.assertNotIn("hit", self.path_kinds(evidence))
        report, evidence, _ = self.build(self.checkout("unchanged"))
        self.assertEqual(report, base)
        self.assertEqual(self.path_kinds(evidence)["hit"]["count"], 1)

    def test_a_module_file_beside_the_one_rustc_chose_is_never_restored_over(self):
        self.build(self.checkout("base"))
        checkout = self.checkout("ambiguous")
        write_file(checkout / "local/src/part/mod.rs", "pub const PART: u8 = 3;\n")
        # rustc refuses a module found at both places; a restore must not
        # hide that by handing over what the other checkout compiled.
        _, _, result = self.build(checkout, success=False)
        self.assertIn("E0761", result.stdout + result.stderr)

    def test_a_library_naming_its_checkout_is_kept_for_that_checkout_alone(self):
        def naming(name):
            return self._checkout_with_lib(
                name, 'pub const HOME: &str = env!("CARGO_MANIFEST_DIR");\n',
                main='fn main() { println!("{} {}", local::report(), local::HOME); }\n')

        first = naming("named")
        report, _, _ = self.build(first)
        self.assertTrue(report.endswith(" " + str(first / "local")), report)
        report, evidence, _ = self.build(first)
        self.assertTrue(report.endswith(" " + str(first / "local")), report)
        self.assertEqual(self.path_kinds(evidence)["hit"]["count"], 1)
        other = naming("named-elsewhere")
        report, evidence, _ = self.build(other)
        self.assertTrue(report.endswith(" " + str(other / "local")), report)
        self.assertNotIn("hit", self.path_kinds(evidence))

    def test_a_library_naming_its_place_below_the_checkout_is_shared_by_every_checkout(self):
        # seeddesk-app-commons' location macros name a file by its package's
        # directory below the checkout, which the rustc wrapper tells every
        # path package, and never by the checkout itself.
        def placed(name):
            return self._checkout_with_lib(
                name, 'pub const PLACE: &str = env!("SEEDDESK_PACKAGE_DIRECTORY");\n',
                main='fn main() { println!("{} {}", local::report(), local::PLACE); }\n')

        report, evidence, _ = self.build(placed("placed"))
        self.assertTrue(report.endswith(" local"), report)
        self.assertEqual(self.path_kinds(evidence)["compiled"]["count"], 1)
        report, evidence, _ = self.build(placed("placed-in-a-checkout-elsewhere"))
        self.assertTrue(report.endswith(" local"), report)
        self.assertEqual(self.path_kinds(evidence)["hit"]["count"], 1)
        self.assertNotIn("compiled", self.path_kinds(evidence))

    def test_a_library_naming_its_place_below_the_checkout_stays_fresh_to_cargo(self):
        # Only the rustc wrapper sets the package directory, so a dep-info
        # recording it would make Cargo compile the library in every build.
        checkout = self._checkout_with_lib(
            "fresh", 'pub const PLACE: &str = env!("SEEDDESK_PACKAGE_DIRECTORY");\n')
        target = self.root / "kept-target"
        self.build(checkout, target=target)
        _, evidence, result = self.build(checkout, target=target)
        self.assertNotIn("Compiling local", result.stderr)
        self.assertEqual(self.path_kinds(evidence), {})

    def test_the_home_one_invocation_makes_counts_by_its_role(self):
        # Every checked test build of every app ran with a HOME no other
        # build shares, and compiled the shared app crates again.
        def plain(name, library):
            checkout = self.root / name
            write_files(checkout, {
                "Cargo.toml": '[workspace]\nmembers=["local","app"]\nresolver="2"\n',
                "local/Cargo.toml": '[package]\nname="local"\nversion="0.1.0"\nedition="2021"\n',
                "local/src/lib.rs": library,
                "app/Cargo.toml": (
                    '[package]\nname="app"\nversion="0.1.0"\nedition="2021"\n'
                    '[dependencies]\nlocal={path="../local"}\n'
                ),
                "app/src/main.rs": 'fn main() { println!("{}", local::report()); }\n',
            })
            return checkout

        def home(name):
            (self.root / name / "test-home/.cache").mkdir(parents=True)
            return self.root / name

        checkout = plain("plain", "pub fn report() -> u8 { 7 }\n")
        _, evidence, _ = self.build(checkout, home=home("home-1"))
        self.assertEqual(self.path_kinds(evidence)["compiled"]["count"], 1)
        report, evidence, _ = self.build(checkout, home=home("home-2"))
        self.assertEqual(report, "7")
        self.assertEqual(self.path_kinds(evidence)["hit"]["count"], 1)
        naming = plain("naming", 'pub fn report() -> &\'static str { env!("HOME") }\n')
        report, _, _ = self.build(naming, home=home("home-3"))
        self.assertEqual(report, str(self.root / "home-3/test-home"))
        report, evidence, _ = self.build(naming, home=home("home-4"))
        self.assertEqual(report, str(self.root / "home-4/test-home"))
        self.assertNotIn("hit", self.path_kinds(evidence))

    def test_what_a_trace_cannot_account_for_is_never_recorded(self):
        for name, call in [("child process", "reader::child!()"), ("socket", "reader::socket!()"),
                           ("environment block", 'reader::kernel!("/proc/self/environ")'),
                           ("kernel state", 'reader::kernel!("/proc/uptime")')]:
            with self.subTest(name):
                checkouts = [
                    self._checkout_with_lib(f"{name.replace(' ', '-')}-{side}", f"pub const PROBE: bool = {call};\n")
                    for side in ("one", "two")
                ]
                for checkout in checkouts:
                    report, evidence, _ = self.build(checkout)
                    self.assertEqual(report, "6 false 1 10 included one generated 1")
                    self.assertEqual(self.path_kinds(evidence).get("compiled", {}).get("count"), 1)
                    self.assertNotIn("hit", self.path_kinds(evidence))
                    self.assertGreaterEqual(evidence["reasons"].get("trace_refused", 0), 1)

    def test_without_a_tracer_the_checkout_s_libraries_compile_as_before(self):
        for side in ("one", "two"):
            report, evidence, _ = self.build(self.checkout(f"untraced-{side}"), tracer="")
            self.assertEqual(report, "6 false 1 10 included one generated 1")
            self.assertNotIn("hit", self.path_kinds(evidence))
            self.assertGreaterEqual(evidence["reasons"].get("trace_unavailable", 0), 1)
        self.assertFalse((self.store / "inputs").exists())

    def test_a_registry_library_a_macro_runs_in_is_reused_once_traced(self):
        consumer = self._write_registry_crate(
            "consumer",
            extra_toml=f'[dependencies]\nreader={{path={json.dumps(str(self.reader))}}}\n',
            lib='pub const N: usize = reader::read_len!("Cargo.toml");\n',
        )
        evidence = [self.build(self._checkout_with_dep(f"registry-{side}", "consumer", consumer))[1]
                    for side in ("one", "two")]
        self.assertEqual(evidence[1]["cost_by_scope"]["registry"].get("hit", {}).get("count"), 1)

    def test_a_dependency_without_provenance_is_keyed_by_its_bytes(self):
        # Cargo starts a library once its dependency's metadata is out, before
        # that dependency's compilation is recorded, and a dependency the
        # cache refused is never recorded at all: a trace needs neither.
        native = self.root / "native"
        write_file(native / "libprobe.a", b"!<arch>\n")
        package = self._write_registry_crate(
            "native",
            lib="pub fn native() -> u8 { 1 }\n",
            build_rs=(
                'fn main() {\n'
                f'    println!("cargo:rustc-link-search=native={native}");\n'
                '    println!("cargo:rustc-link-lib=static=probe");\n}\n'
            ),
        )
        evidence = [self.build(self._checkout_with_dep(f"native-{side}", "native", package))[1]
                    for side in ("one", "two")]
        self.assertGreaterEqual(evidence[1]["reasons"].get("native_input", 0), 1)
        self.assertEqual(self.path_kinds(evidence[1])["hit"]["count"], 1)

    def test_warnings_are_replayed_exactly_as_a_compilation_here_prints_them(self):
        def warned(name):
            return self._checkout_with_lib(name, "pub fn noisy() { let unused = 1; }\n")

        def warnings(result):
            return [line for line in result.stdout.splitlines()
                    if '"reason":"compiler-message"' in line and '"package_id":"path+' in line]

        self.build(warned("warned-one"))
        restoring = warned("warned-two")
        _, evidence, restored = self.build(restoring)
        self.assertEqual(self.path_kinds(evidence)["hit"]["count"], 1)
        _, fresh_evidence, fresh = self.build(restoring, store=self.root / "another-store")
        self.assertNotIn("hit", self.path_kinds(fresh_evidence))
        self.assertTrue(warnings(fresh))
        self.assertEqual(warnings(restored), warnings(fresh))

    def test_traced_reuse_works_when_toolchain_bin_is_first_on_path(self):
        # When the toolchain's own bin directory precedes any rustup proxy on
        # PATH, Cargo passes bare `rustc` to RUSTC_WRAPPER.
        toolchain_bin = Path(subprocess.check_output(
            [*rust_toolchain.rustup_command(), "which", "--toolchain", TOOLCHAIN, "rustc"],
            text=True).strip()).parent
        path = f"{toolchain_bin}:{os.environ.get('PATH', '')}"
        first, first_evidence, _ = self.build(self.checkout("toolchain-path-a"), path=path)
        second, second_evidence, _ = self.build(self.checkout("toolchain-path-b"), path=path)
        self.assertEqual(first, second)
        self.assertEqual(self.path_kinds(first_evidence)["compiled"]["count"], 1)
        self.assertEqual(self.path_kinds(second_evidence)["hit"]["count"], 1)


class CompilerMemoryTests(unittest.TestCase):
    """What a summary says of the compilers' memory: the most one held, and
    the most the compilers running at one moment held together, each at its
    own height -- which compilations coincide is what a build's peak is."""

    def test_the_summary_names_the_largest_compiler_and_what_ran_at_once(self):
        gib = 1 << 30
        with tempfile.NamedTemporaryFile() as stats:
            with mock.patch.dict(os.environ, {"SEEDDESK_COMPILER_CACHE_STATS": stats.name}):
                emit("compiled", "cold", {"compiler": 10.0}, (), 9.0, "path",
                     compiler_peak=3 * gib, compiler_started=10.0, compiler_ended=20.0)
                emit("compiled", "cold", {"compiler": 15.0}, (), 14.0, "path_test",
                     compiler_peak=4 * gib, compiler_started=15.0, compiler_ended=30.0)
                # Starting the moment the first ends, it ran beside it.
                emit("compiled", "cold", {"compiler": 5.0}, (), 4.0, "registry",
                     compiler_peak=gib, compiler_started=20.0, compiler_ended=25.0)
                emit("compiled", "cold", {"compiler": 1.0}, (), 1.0, "registry",
                     compiler_peak=5 * gib, compiler_started=31.0, compiler_ended=32.0)
                # A reuse runs no compiler, and an impossible interval is no
                # figure at all; both stay counted.
                emit("hit", None, {}, (), 0.0, "registry")
                emit("compiled", "cold", {}, (), 0.0, "path",
                     compiler_peak=gib, compiler_started=5.0, compiler_ended=1.0)
            evidence = summarize(Path(stats.name).read_bytes())
        self.assertEqual(evidence["counts"], {"compiled": 5, "hit": 1})
        self.assertEqual(evidence["compiler_peak_bytes"],
                         {"largest": 5 * gib, "by_scope": {"path": 3 * gib, "path_test": 4 * gib,
                                                           "registry": 5 * gib}})
        self.assertEqual(evidence["concurrent_compiler_peak_bytes"],
                         {"bytes": 8 * gib, "compilations": 3,
                          "by_scope": {"path": 1, "path_test": 1, "registry": 1},
                          "largest": [4 * gib, 3 * gib, gib]})
        self.assertNotIn("compiler_peak_bytes", summarize(b""))
