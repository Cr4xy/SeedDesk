use super::*;

#[test]
fn cleanup_schedule_shutdown_does_not_call_the_runner() {
    let fixture = TestManagerFixture::builder().unused_scratch().build();
    fixture.shared.request_shutdown().unwrap();
    crate::diagnostic_cleanup::maintenance_loop_with_runner(&fixture.shared, |_| {
        panic!("a pre-requested shutdown launched cleanup");
    });
}

#[test]
fn cleanup_shutdown_during_a_pass_prevents_a_second_runner_call() {
    let fixture = TestManagerFixture::builder().unused_scratch().build();
    let mut calls = 0;
    crate::diagnostic_cleanup::maintenance_loop_with_runner(&fixture.shared, |shared| {
        calls += 1;
        assert_eq!(calls, 1, "shutdown allowed a second cleanup pass");
        shared.request_shutdown().unwrap();
        Ok(succeeded_git_output())
    });
    assert_eq!(calls, 1);
}

#[test]
fn scheduled_tick_uses_the_configured_repository_and_persists_due_times() {
    let builder = TestManagerFixture::builder();
    let copied = Command::new("/usr/bin/python3")
        .args(["-I", "-B", "-c", r#"
import sys
from pathlib import Path
sys.path.insert(0, str(Path(sys.argv[1]) / "tests" / "vm"))
from gate_script_fixture import copy_gate_scripts
copy_gate_scripts(Path(sys.argv[2]), "scripts/background_maintenance.py",
                  source_root=Path(sys.argv[1]),
                  fixture="seeddesk-merge-manager diagnostic_cleanup scheduled_tick_uses_the_configured_repository_and_persists_due_times")
"#])
        .arg(repository_root())
        .arg(builder.repo())
        .output()
        .unwrap();
    assert!(
        copied.status.success(),
        "{}",
        String::from_utf8_lossy(&copied.stderr)
    );
    let fixture = builder.unused_scratch().build();
    let common = fixture.paths().git_common_directory.clone();
    let output = crate::diagnostic_cleanup::run_cleanup_pass(&fixture.shared).unwrap();
    assert!(
        output.status.success(),
        "{} {}",
        output.stdout,
        output.stderr
    );
    let result: serde_json::Value = serde_json::from_str(&output.stdout).unwrap();
    assert_eq!(result, serde_json::json!({}));
    for name in ["runtime", "targets", "objects", "diagnostics", "bundles"] {
        let path = common
            .join("seeddesk/maintenance")
            .join(format!("{name}.json"));
        let schedule: serde_json::Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert_eq!(schedule["schema"], 1);
        assert!(schedule["due"].as_f64().unwrap() > 0.0);
        assert!(schedule.get("running").is_none());
    }
}
