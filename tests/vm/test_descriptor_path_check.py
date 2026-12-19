"""
Tests `scripts/descriptor_path_check.py`, enforced over the tree by `make tree-check`.
`/proc/self/fd/N` in a launched child resolves to whatever the spawner placed at N, so only the
spawner may write one.
"""

from __future__ import annotations

import unittest

from tree_check_test_support import ScannedPathsContractMixin, TreeCheckContractMixin
import descriptor_path_check  # noqa: E402
from descriptor_path_check import MARKER, SAME_NUMBER  # noqa: E402


class TheCheckerFindsEveryDescriptorPath(TreeCheckContractMixin, ScannedPathsContractMixin, unittest.TestCase):
    check_module = descriptor_path_check
    default_path = "src/t.rs"
    dedent_source = False
    scanned_cases = [(
        ["crates/seeddesk-core/src/spawner.rs",
         "crates/seeddesk-core/src/spawner/command.rs",
         "crates/seeddesk-core/src/spawner/sys.rs", "third-party/smithay/src/x.rs",
         "root/spawner/spawn.rs", "crates/seeddesk-core/src/launches.rs",
         "crates/seeddesk-core/src/locations/launch_mode.rs", "apps/settings/src/main.rs",
         "scripts/run.py", "src/main.rs"],
        ["crates/seeddesk-core/src/launches.rs",
         "crates/seeddesk-core/src/locations/launch_mode.rs",
         "apps/settings/src/main.rs", "src/main.rs"],
    )]
    repo_failure_message = (
        "start the child through seeddesk_core::spawner::ChildCommand, or mark a "
        f"path this process alone uses with `{MARKER} <reason>` (scripts/descriptor_path_check.py)"
    )

    def test_a_descriptor_path_handed_to_a_child_is_refused(self):
        program = 'let image = format!("/proc/self/fd/{}", file.as_raw_fd());\n'
        self.assertEqual(self.found(program), ["/proc/self/fd/{}"])
        argument = 'command.arg(format!("/proc/self/fd/{}", writer.as_raw_fd()));\n'
        self.assertEqual(self.found(argument), ["/proc/self/fd/{}"])
        below = 'cmd.arg(format!("of=/proc/self/fd/{}/staging/x", root));\n'
        self.assertEqual(self.found(below), ["of=/proc/self/fd/{}/staging/x"])
        device = 'cmd.arg(format!("/dev/fd/{}", fuse.as_raw_fd()));\n'
        self.assertEqual(self.found(device), ["/dev/fd/{}"])
        fixed = 'cmd.arg("/dev/fd/7");\n'
        self.assertEqual(self.found(fixed), ["/dev/fd/7"])

    def test_the_bare_directory_counts_only_with_a_name_joined_onto_it(self):
        self.assertEqual(self.found('let open = fs::read_dir("/proc/self/fd")?;\n'), [])
        self.assertEqual(self.found('let p = PathBuf::from("/proc/self/fd").join(number);\n'),
                         ["/proc/self/fd"])
        self.assertEqual(self.found('let p = Path::new("/dev/fd") .join(n);\n'), ["/dev/fd"])
        # The /proc/self/fdinfo files are not descriptors.
        self.assertEqual(self.found('let info = format!("/proc/self/fdinfo/{}", fd);\n'), [])

    def test_a_program_a_literal_carries_is_read_too(self):
        script = 'cmd.args(["-c", "read -r line </proc/self/fd/$1"]);\n'
        self.assertEqual(self.found(script), ["read -r line </proc/self/fd/$1"])

    def test_a_marked_in_process_use_stays_and_a_reasonless_mark_exempts_nothing(self):
        marked = (f"// {MARKER} reads this process's own held inode\n"
                  'let target = fs::read_link(format!("/proc/self/fd/{}", held))?;\n')
        self.assertEqual(self.found(marked), [])
        same_line = f'let p = format!("/proc/self/fd/{{}}", held); // {MARKER} its own table\n'
        self.assertEqual(self.found(same_line), [])
        reasonless = f'// {MARKER}\nlet p = format!("/proc/self/fd/{{}}", held);\n'
        self.assertEqual(self.found(reasonless), ["/proc/self/fd/{}"])
        separated = f'// {MARKER} a reason\nlet x = 1;\nlet p = format!("/proc/self/fd/{{}}", held);\n'
        self.assertEqual(self.found(separated), ["/proc/self/fd/{}"])
        launched = f'// {SAME_NUMBER} nothing moves a descriptor here\ncmd.arg(format!("/proc/self/fd/{{}}", n));\n'
        self.assertEqual(self.found(launched), [])

    def test_a_mark_covers_every_line_of_its_statement(self):
        wrapped = (f"    // {MARKER} the broker binds below its own held directory\n"
                   "    let socket = PathBuf::from(format!(\n"
                   '        "/proc/self/fd/{}/X{display}",\n'
                   "        directory.as_raw_fd()\n"
                   "    ));\n")
        self.assertEqual(self.found(wrapped), [])
        listed = (f"// {MARKER} the standard links, which every process resolves itself\n"
                  "for (target, link) in [\n"
                  '    (c"/proc/self/fd/0", c"/dev/stdin"),\n'
                  '    (c"/proc/self/fd/1", c"/dev/stdout"),\n'
                  "] {}\n")
        self.assertEqual(self.found(listed), [])
        # A mark on the statement before ends where that statement ends.
        before = (f"// {MARKER} a reason\nlet a = 1;\n"
                  'let b = (\n    format!("/proc/self/fd/{}", fd),\n);\n')
        self.assertEqual(self.found(before), ["/proc/self/fd/{}"])

    def test_text_that_only_mentions_a_descriptor_path_is_none(self):
        self.assertEqual(self.found("// a program named /proc/self/fd/199 once crashed here\nfn f() {}\n"), [])
        self.assertEqual(self.found("/* /dev/fd/3 */ fn f() {}\n"), [])

if __name__ == "__main__":
    unittest.main()
