//! Focused app commands use the writable checkout, not the agent's scratch target.

use super::lifecycle_tests::helpers::{opened_workspace_chat, workspace_chat, write_file};
use super::*;
use crate::test_git::commit_all;
use crate::tests_prelude::*;

#[test]
fn focused_app_unit_reaches_dependency_verification_and_cargo_in_its_writable_checkout() {
    let (_temporary, repository) = test_repository();
    // Use the actual app recipe, wrapper and dependency verification. The
    // fixture has no registry dependencies or app catalog, so it compiles
    // offline and never needs a public service. Copy scripts by their closure.
    let mut setup = Command::new("/usr/bin/python3");
    setup
        .arg("-c")
        .arg(r#"
import json, pathlib, sys
sys.path.insert(0, sys.argv[1])
from gate_script_fixture import copy_gate_scripts
import atomic_file
root = pathlib.Path(sys.argv[2])
copy_gate_scripts(root, 'cargo.sh', 'app.mk', stand_ins=('app_catalog.py',))
atomic_file.write_text(root / 'scripts/app_catalog.py', 'class CatalogError(Exception): pass\n')
atomic_file.write_text(root / 'Cargo.toml', '[workspace]\nexclude = ["apps/probe"]\n')
atomic_file.write_text(root / '.gitignore', 'target/\n.artifacts/\n')
app = root / 'apps/probe'
(app / 'src').mkdir(parents=True)
atomic_file.write_text(app / 'Cargo.toml', '[package]\nname = "focused-probe"\nversion = "0.1.0"\nedition = "2021"\n[workspace]\n')
atomic_file.write_text(app / 'Cargo.lock', 'version = 4\n\n[[package]]\nname = "focused-probe"\nversion = "0.1.0"\n')
atomic_file.write_text(app / 'src/lib.rs', '#[test] fn compiled_and_ran() { assert_eq!(2 + 2, 4); }\n')
atomic_file.write_text(app / 'TestJobDefinitions.json', json.dumps({'standard_jobs': {'unit': ['--all-targets']}}))
atomic_file.write_text(app / 'Makefile', 'SEEDDESK_ROOT := $(shell git rev-parse --show-toplevel)\ninclude $(SEEDDESK_ROOT)/scripts/app.mk\n')
"#)
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/vm"))
        .arg(&repository);
    let output = bounded_command_output(
        &mut setup,
        "prepare focused app fixture",
        test_budget(TEST_LOADED_PROCESS_DEADLINE),
        MAX_AUXILIARY_COMMAND_STDOUT_BYTES,
    )
    .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let head = commit_all(&repository, "focused app fixture");
    let opened = opened_workspace_chat(&repository, 85);
    let inherited = opened.directory.join("target");
    write_file(inherited.join("scratch-canary"), b"agent scratch");

    let run = |checkout: &ChatWorkspace, line: &str| {
        let mut command = checkout
            .sandboxed_build_helper_command_inner(
                Path::new("/bin/sh"),
                &[
                    "-c".to_owned(),
                    format!("exec 2>&1\n{line}\nstatus=$?\nprintf '\\nFOCUSED_APP_EXIT=%s\\n' \"$status\"\n"),
                ],
                85,
                BuildSandboxResources::FOCUSED_COMMAND,
                None,
                None,
            )
            .unwrap();
        // This fixture compiles inside the test job already admitted by the
        // pool. Keep its real worker budget; never enqueue a nested job.
        command.env(
            "SEEDDESK_TEST_WORKER_CPUS",
            std::env::var_os("SEEDDESK_TEST_WORKER_CPUS").expect("admitted test job"),
        );
        // The auxiliary supervisor reconstructs a Command without its
        // env_clear flag. Carry the broker's exact cleared environment
        // explicitly so this Rust test's ambient Cargo overrides cannot
        // replace app.mk's wrapper or refer to a compiler outside the fixture.
        let mut cleared = Command::new("/usr/bin/env");
        cleared.arg("-i");
        for (name, value) in command.get_envs() {
            if let Some(value) = value {
                let mut assignment = name.to_os_string();
                assignment.push("=");
                assignment.push(value);
                cleared.arg(assignment);
            }
        }
        // The launch's arguments with every descriptor bind named at the
        // slot its descriptor is handed at.
        let (arguments, bound) = command.arguments_at_slots().unwrap();
        cleared.arg(command.get_program()).args(&arguments);
        if let Some(directory) = command.get_current_dir() {
            cleared.current_dir(directory);
        }
        // Bubblewrap creates PID namespaces and reads bound descriptor slots, so its supervisor
        // needs its own /proc view (command_stdout_with_own_proc).
        // Output is merged inside the sandbox to keep both Cargo diagnostics and the test result.
        let output = command_stdout_with_own_proc(
            &mut cleared,
            "focused app unit fixture",
            test_budget(TEST_LOADED_PROCESS_DEADLINE),
            AuxiliaryDescriptors::opened(&bound),
        )
        .unwrap();
        let (text, status) = output
            .rsplit_once("\nFOCUSED_APP_EXIT=")
            .expect("the app command answered");
        (status.trim().parse::<i32>().unwrap(), text.to_owned())
    };
    // Deliberately selecting the old scratch target reproduces the reported
    // failure and proves explicit selections are not silently redirected.
    let (status, failed) = run(
        &opened,
        &format!(
            "make -C apps/probe unit CARGO_TARGET_DIR='{}'",
            inherited.display()
        ),
    );
    assert_ne!(status, 0, "{failed}");
    assert!(failed.contains("Read-only file system"), "{}", failed);
    assert!(!failed.contains("Compiling focused-probe"));
    for (line, target) in [
        ("make -C apps/probe unit", "target"),
        (
            "CARGO_TARGET_DIR=\"$PWD/target/environment\" make -C apps/probe unit",
            "target/environment",
        ),
        (
            "make -C apps/probe unit CARGO_TARGET_DIR=\"$PWD/target/make\"",
            "target/make",
        ),
        (
            "./scripts/cargo.sh --manifest-path \"$PWD/apps/probe/Cargo.toml\" --target-dir \"$PWD/target/flag\" test --release --all-targets",
            "target/flag",
        ),
        (
            "env -u CARGO_TARGET_DIR make -C apps/probe unit",
            "target/seeddesk-app-diagnostics/probe",
        ),
    ] {
        let (status, output) = run(&opened, line);
        assert_eq!(status, 0, "{line}: {output}");
        assert!(output.contains("Dependency supply-chain precheck passed"), "{output}");
        assert!(output.contains("Compiling focused-probe"), "{output}");
        assert!(output.contains("1 passed; 0 failed"), "{output}");
        assert!(
            opened.path.join(target).join("seeddesk-dependency-security/success-v3.json").is_file()
        );
        assert!(
            opened.path.join(target).join("release/build").is_dir()
                || opened.path.join(target).join("release/deps").is_dir()
        );
    }
    // The app recipe also redirects an ambient target outside its checkout,
    // even with an older focused broker that still supplies the scratch one.
    let (status, output) = run(
        &opened,
        &format!(
            "CARGO_TARGET_DIR='{}' make -C apps/probe unit",
            inherited.display()
        ),
    );
    assert_eq!(status, 0, "{output}");
    assert!(
        output.contains("Dependency supply-chain precheck passed"),
        "{output}"
    );
    assert!(output.contains("test compiled_and_ran ... ok"), "{output}");
    assert_eq!(
        fs::read(inherited.join("scratch-canary")).unwrap(),
        b"agent scratch"
    );
    assert_eq!(fs::read_dir(&inherited).unwrap().count(), 1);

    // Asset-repository-only chats run in the broker's checkout. The default
    // names that actual checkout, not a SeedDesk worktree nobody opened.
    let unopened = workspace_chat(&repository, 86);
    let gate_checkout = unopened.prepare_gate_checkout(&head).unwrap();
    let (status, output) = run(&gate_checkout, "make -C apps/probe unit");
    assert_eq!(status, 0, "{output}");
    assert!(
        gate_checkout.path.join("target/release/build").is_dir()
            || gate_checkout.path.join("target/release/deps").is_dir()
    );
    assert!(!unopened.path.exists(), "the future worktree was created");
}
