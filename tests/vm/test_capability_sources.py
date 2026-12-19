"""Skip-shaped exits, syntax boundaries and source ownership over fixtures."""
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
import atomic_file
import test_capabilities as caps
from capability_source_check import owned_source


class SourceTests(unittest.TestCase):
    def test_rust_early_exits_include_rustfmt_match_option_and_result_forms(self):
        bodies = [
            "let Some(gpu) = probe() else { return }; assert!(gpu.ready());",
            "let Ok(gpu) = probe() else { return; }; assert!(gpu.ready());",
            "match probe() { Ok(gpu) => assert!(gpu.ready()), Err(_) => return }",
            "if probe().is_none() { return; } assert!(ready());",
            "if !probe() { return Ok(()); } assert!(ready()); Ok(())",
            "if !probe() { return } assert!(ready());",
        ]
        for body in bodies:
            with self.subTest(body=body):
                self.assertTrue(caps.source_findings("src/lib.rs", ("#[test] fn case() {" + body + "}").encode()))

    def test_rust_helpers_are_audited_and_returning_fixture_values_is_allowed(self):
        source = b"#[cfg(test)] mod tests { fn with_a_card(f: impl Fn()) { let Ok(card) = probe() else { return }; f(); } #[test] fn draws() { with_a_card(|| assert!(ready())); } }"
        self.assertTrue(caps.source_findings("src/gpu.rs", source))
        source = b"fn helper() { if missing() { return; } } #[test] fn draws() { helper(); assert!(ready()); }"
        self.assertTrue(caps.source_findings("src/gpu.rs", source))
        source = b"fn helper(device: Option<Device>) { if device.is_none() { return; } } #[test] fn draws() { helper(probe()); assert!(ready()); }"
        self.assertTrue(caps.source_findings("src/gpu.rs", source))
        source = b"fn helper(path: &Path) { let Ok(device) = probe(path) else { return }; } #[test] fn draws() { helper(path()); assert!(ready()); }"
        self.assertTrue(caps.source_findings("src/gpu.rs", source))
        self.assertEqual(caps.source_findings("src/gpu.rs", b"#[test] fn draws() { fn value() -> Option<u8> { if missing() { return None; } Some(1) } assert!(value().is_none()); }"), [])

    def test_closure_and_production_returns_and_diagnostics_are_not_test_skips(self):
        sources = [
            b'#[test] fn case() { call(|| { let Some(x) = event() else { return; }; use_event(x); }); assert!(ready()); }',
            b'#[test] fn case() { call(move |x| { if x.is_none() { return Ok(()); } Ok(()) }); assert!(ready()); }',
            b'#[test] fn case() { call(|| if missing() { return; }); assert!(ready()); }',
            b'#[test] fn case() { call(|x| match x { None => return, Some(x) => use_event(x) }); assert!(ready()); }',
            b'#[test] fn case() { let future = async move { if missing() { return; } }; assert!(ready()); }',
            b'fn main() { eprintln!("skipped a stale input"); }',
            b'#[test] fn case() { assert!(ready()); } fn main() { eprintln!("skipped a stale input"); }',
            b'const S: &str = r#"#[test] fn case() { if !probe() { return; } }"#;',
            b'impl App { fn record(&mut self) { if unchanged() { return; } } } #[test] fn case() { let mut app = App::new(); app.record(); assert!(ready()); }',
            b'fn record() { if unchanged() { return; } } pub fn process() { record(); } #[test] fn case() { record(); assert!(ready()); }',
            b'#[cfg(test)] fn settle(done: impl Fn() -> bool) { loop { if done() { return; } assert!(before_deadline()); } }',
            b'#[cfg(test)] fn draw(rect: Rect) { if rect.is_empty() { return; } paint(rect); }',
            b'#[test] fn case() { if !is_sealed() { run_sealed("case"); return; } assert!(ready()); }',
            b'proptest! { #[test] fn case(x in 0..10, y in 0..10) { let rect = Rect::new(x, y); let Some(overlap) = rect.intersection(other()) else { return Ok(()); }; prop_assert!(overlap.valid()); } }',
        ]
        for source in sources:
            with self.subTest(source=source):
                self.assertEqual(caps.source_findings("src/lib.rs", source), [])
        self.assertTrue(caps.source_findings("src/lib.rs", b'#[test] fn case() { eprintln!("skipping: no device"); }'))

    def test_python_none_and_nested_control_flow_are_audited_without_nested_functions(self):
        for body in ("if missing(): return None", "with fixture():\n  if missing(): return",
                     "for item in items:\n  if missing(): return None", "try:\n  if missing(): return\n except Error: pass"):
            with self.subTest(body=body):
                self.assertTrue(caps.source_findings("test_case.py", ("def test_case():\n " + body + "\n assert ready()\n").encode()))
        self.assertEqual(caps.source_findings("test_case.py", b"def test_case():\n def fixture():\n  if missing(): return None\n assert fixture() is None\n"), [])
        self.assertTrue(caps.source_findings("test_case.py", b"class First:\n def testCase(self):\n  if missing(): return None\nclass Second:\n def testCase(self):\n  assert ready()\n"))

    def test_root_inventory_excludes_both_languages_for_other_owners(self):
        for path in ("third-party/vendor/src/lib.rs", "apps/demo/third-party/vendor/test_data.py",
                     "app-repositories/repo/demo/src/main.rs", "app-repositories/repo/demo/test_case.py"):
            self.assertFalse(owned_source(path), path)
        self.assertTrue(owned_source("crates/shared/src/lib.rs"))

    def test_python_identity_reader_refusal_is_inherited_by_a_real_subprocess(self):
        prelude = "import sys; sys.path.insert(0,sys.argv[1]); "
        readers = ("import host_requirements as h; h.read_os_release()",
                   "from pathlib import Path; import install_report as r; r.read(Path('/etc/os-release'))")
        for reader in readers:
            with self.subTest(reader=reader), caps.fixture_identities_only():
                result = subprocess.run([sys.executable, "-I", "-c", prelude + reader, str(ROOT / "scripts")],
                                        capture_output=True, text=True, check=False)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("tests must inject", result.stderr)
        with tempfile.TemporaryDirectory() as temporary:
            identity = Path(temporary) / "os-release"
            atomic_file.write_text(identity, "ID=fixture\n")
            program = prelude + "import host_requirements as h; from pathlib import Path; print(h.read_os_release(Path(sys.argv[2])))"
            with caps.fixture_identities_only():
                result = subprocess.run([sys.executable, "-I", "-c", program, str(ROOT / "scripts"), str(identity)],
                                        capture_output=True, text=True, check=False)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("fixture", result.stdout)
