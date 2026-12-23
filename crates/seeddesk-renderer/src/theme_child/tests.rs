//! Tests theme preparation child limits, exit modes, and real content using the test binary via
//! `preparation_child`; all waits use pidfd, never wall-clock timers.

use std::collections::BTreeSet;
use std::fs::File;
use std::io::Write;
use std::os::fd::{FromRawFd, RawFd};
use std::sync::atomic::AtomicU64;

use seeddesk_render::pass3d::MATERIAL_PASS_PRELUDE_WGSL;
use seeddesk_render::theme_bundle::preparation::{
    encode_answer, encode_request, read_answer, AnswerLimits, ContentRequest, MaterialBudget,
    MaterialSource, ThemeContentPreparer, VulkanShaderFacts,
};
use seeddesk_render::theme_bundle::{
    shipped_bundle_source, BundleAssetSource, MAX_MATERIAL_WGSL_BYTES,
};
use seeddesk_render::vector::svg_document::rasterize_svg_document;
use seeddesk_render::vector::AssetDecodeBudgets;
use seeddesk_render::wgsl::{ShaderCompileWorker, ShaderCompileWorkerConfig};
use seeddesk_wait::{Flag, Wake};

use super::{
    prepare_from_stdin, run_child, serve_into, ChildPreparer, ChildWait, TestChild,
    CHILD_ADDRESS_SPACE_BYTES, CHILD_CPU_SECONDS,
};

pub(crate) const MODE_ENV: &str = "SEEDDESK_THEME_PREPARE_TEST_MODE";
pub(crate) const ANSWER_ENV: &str = "SEEDDESK_THEME_PREPARE_TEST_ANSWER_FD";
const REPORT_PREFIX: &str = "seeddesk-theme-prepare-report ";
const PANIC_MESSAGE: &str = "the preparation child panicked on purpose";

/// What a test child is, when the test binary runs as one: it finds its
/// mode and answer in its environment. As an ordinary test it does nothing.
#[test]
fn preparation_child() {
    if let Ok(word) = std::env::var(MODE_ENV) {
        serve_test_child(&word);
    }
}

fn serve_test_child(word: &str) {
    let mode = TestChild::named(word).expect("a known test child");
    let fd: RawFd = std::env::var(ANSWER_ENV).unwrap().parse().unwrap();
    // SAFETY: the test handed this descriptor to this process alone.
    let mut answer = unsafe { File::from_raw_fd(fd) };
    match mode {
        TestChild::Serve => {
            let served = serve_into(&mut answer).unwrap();
            eprintln!(
                "{REPORT_PREFIX}{}",
                serde_json::json!({
                    "spirv_writes": served.spirv_writes,
                    "vm_size_before": served.vm_size_before,
                    "vm_peak_after": served.vm_peak_after,
                })
            );
        }
        TestChild::Block => loop {
            // SAFETY: pause only waits for a signal.
            unsafe {
                libc::pause();
            }
        },
        TestChild::Abort => std::process::abort(),
        TestChild::Panic => {
            // As the work thread panics in a child: the join aborts.
            let worker = std::thread::Builder::new()
                .name("theme-prepare-work".to_owned())
                .spawn(|| panic!("{PANIC_MESSAGE}"))
                .unwrap();
            worker.join().unwrap_or_else(|_| std::process::abort());
        }
        TestChild::KillSelf => loop {
            // SAFETY: sends this process the signal the kernel sends at the
            // processor-time limit.
            unsafe {
                libc::kill(libc::getpid(), libc::SIGKILL);
            }
        },
        TestChild::HugeAllocation => {
            let huge = Vec::<u8>::with_capacity(2 * CHILD_ADDRESS_SPACE_BYTES as usize);
            std::hint::black_box(&huge);
        }
        TestChild::OversizedText => {
            let (mut work, ..) = prepare_from_stdin().unwrap();
            for material in work.answer.materials.iter_mut().flatten() {
                material.compiled.normalized_wgsl = "a".repeat(1024 * 1024 + 1);
            }
            answer
                .write_all(&encode_answer(&work.answer).unwrap())
                .unwrap();
        }
        TestChild::CutOff => {
            let (work, ..) = prepare_from_stdin().unwrap();
            let bytes = encode_answer(&work.answer).unwrap();
            answer.write_all(&bytes[..bytes.len() / 2]).unwrap();
        }
        TestChild::Limits => {
            let limits = std::fs::read_to_string("/proc/self/limits").unwrap();
            let listing = std::fs::read_dir("/proc/self/fd").unwrap();
            let mut held = Vec::new();
            for entry in listing {
                let entry = entry.unwrap();
                // The listing's own descriptor names the folder it lists.
                let target = std::fs::read_link(entry.path()).unwrap_or_default();
                if target.starts_with("/proc") && target.ends_with("fd") {
                    continue;
                }
                held.push(entry.file_name().into_string().unwrap());
            }
            let arena = std::env::var("MALLOC_ARENA_MAX").unwrap_or_default();
            write!(
                answer,
                "{limits}\nfds {}\nanswer {fd}\narena {arena}\n",
                held.join(" ")
            )
            .unwrap();
        }
        TestChild::Spin => loop {
            std::hint::black_box(0_u64);
        },
    }
}

struct Waiting {
    superseded: Wake,
    stop: Flag,
    latest: AtomicU64,
}

impl Waiting {
    fn new() -> Self {
        Self {
            superseded: Wake::new().unwrap(),
            stop: Flag::new().unwrap(),
            latest: AtomicU64::new(1),
        }
    }

    fn wait(&self) -> ChildWait<'_> {
        ChildWait {
            superseded: &self.superseded,
            stop: &self.stop,
            latest: &self.latest,
            seq: 1,
            ends: None,
        }
    }

    fn preparer(&self, mode: TestChild, cpu_seconds: u64) -> ChildPreparer<'_> {
        ChildPreparer {
            wait: self.wait(),
            vulkan: None,
            cpu_seconds,
            mode,
        }
    }
}

fn material_wgsl() -> String {
    format!(
        "{MATERIAL_PASS_PRELUDE_WGSL}
@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {{
    return load_input0(v.position.xy) + mp.params[0] * mp.time;
}}
"
    )
}

const EMBLEM: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10" width="10" height="10"><path fill="#00ff00" d="M0 0 L10 0 L10 10 Z"/></svg>"##;

fn request(materials: Vec<String>) -> ContentRequest {
    let budgets = AssetDecodeBudgets::default();
    let planned = rasterize_svg_document(EMBLEM, &budgets).unwrap().unwrap();
    ContentRequest {
        budgets,
        materials: materials
            .into_iter()
            .map(|wgsl| MaterialSource {
                wgsl,
                budget: MaterialBudget::Standard,
            })
            .collect(),
        emblems: vec![EMBLEM.to_vec()],
        planned: vec![(planned.width, planned.height)],
        vulkan: None,
    }
}

fn served(
    request: &ContentRequest,
) -> (
    seeddesk_render::theme_bundle::preparation::ContentAnswer,
    serde_json::Value,
) {
    let waiting = Waiting::new();
    let limits = AnswerLimits::new(request);
    let ran = run_child(
        &encode_request(request).unwrap(),
        limits.max_answer_bytes(),
        CHILD_CPU_SECONDS,
        &waiting.wait(),
        TestChild::Serve,
    )
    .unwrap();
    let written = ran.stderr_excerpt();
    assert!(ran.status.success(), "{:?}: {written}", ran.status);
    let answer = read_answer(&ran.answer(limits.max_answer_bytes()).unwrap(), &limits).unwrap();
    let report = written
        .lines()
        .find_map(|line| line.strip_prefix(REPORT_PREFIX))
        .unwrap_or_else(|| panic!("no report in {written:?}"));
    (answer, serde_json::from_str(report).unwrap())
}

/// The soft and hard limit `/proc/self/limits` gives `name`.
fn limit(limits: &str, name: &str) -> (u64, u64) {
    let line = limits
        .lines()
        .find(|line| line.starts_with(name))
        .unwrap_or_else(|| panic!("no {name} in {limits}"));
    let mut values = line[name.len()..]
        .split_whitespace()
        .map(|value| value.parse::<u64>().unwrap_or(u64::MAX));
    (values.next().unwrap(), values.next().unwrap())
}

#[test]
fn a_child_runs_under_its_limits_holding_nothing_but_its_descriptors() {
    let waiting = Waiting::new();
    let ran = run_child(
        &[],
        1 << 20,
        CHILD_CPU_SECONDS,
        &waiting.wait(),
        TestChild::Limits,
    )
    .unwrap();
    assert!(ran.status.success(), "{}", ran.stderr_excerpt());
    let text = String::from_utf8(ran.answer(1 << 20).unwrap()).unwrap();
    for (name, most) in [
        ("Max address space", CHILD_ADDRESS_SPACE_BYTES),
        ("Max cpu time", CHILD_CPU_SECONDS),
        ("Max file size", 1 << 20),
        ("Max core file size", 0),
    ] {
        let (soft, hard) = limit(&text, name);
        assert!(
            soft <= most && hard <= most,
            "{name}: {soft} {hard} in {text}"
        );
    }
    let field = |key: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(key))
            .unwrap_or_else(|| panic!("no {key} in {text}"))
            .to_owned()
    };
    let answer = field("answer ");
    let held: BTreeSet<_> = field("fds ")
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    let expected: BTreeSet<_> = ["0", "1", "2", answer.as_str()]
        .into_iter()
        .map(str::to_owned)
        .collect();
    assert_eq!(held, expected);
    // Every thread allocates from glibc's main heap, as in the daemon.
    assert_eq!(field("arena "), "1");
}

#[test]
fn every_way_a_child_ends_early_refuses_its_preparation() {
    let request = request(vec![material_wgsl()]);
    for (mode, expected) in [
        (TestChild::Abort, "ended by signal 6"),
        (TestChild::Panic, PANIC_MESSAGE),
        (TestChild::KillSelf, "ended by signal 9"),
        (TestChild::HugeAllocation, "ended by signal 6"),
        (
            TestChild::OversizedText,
            "a material's shader written out for the GPU exceeds 1 MiB",
        ),
        (TestChild::CutOff, "the answer ends early"),
    ] {
        let waiting = Waiting::new();
        let error = waiting
            .preparer(mode, CHILD_CPU_SECONDS)
            .prepare_content(&request)
            .expect_err("the preparation should be refused");
        let error = format!("{error:#}");
        assert!(error.contains(expected), "{mode:?}: {error}");
    }
    // The panic's own refusal also says how the child ended.
    let error = Waiting::new()
        .preparer(TestChild::Panic, CHILD_CPU_SECONDS)
        .prepare_content(&request)
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("ended by signal 6"),
        "{error:#}"
    );
}

#[test]
fn the_kernel_ends_a_spinning_child_at_its_processor_time_limit() {
    let error = Waiting::new()
        .preparer(TestChild::Spin, 1)
        .prepare_content(&request(Vec::new()))
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("ended by signal 9"),
        "{error:#}"
    );
}

#[test]
fn real_content_prepares_in_a_child_as_in_process_without_spir_v() {
    let request = request(vec![material_wgsl()]);
    let (answer, report) = served(&request);
    let worker = ShaderCompileWorker::new(ShaderCompileWorkerConfig::default()).unwrap();
    let mut in_process = worker.prepare_content(&request).unwrap();
    for material in in_process.materials.iter_mut().flatten() {
        assert!(!material.compiled.spirv.is_empty());
        material.compiled.spirv = Vec::new();
    }
    assert_eq!(answer, in_process);
    let material = answer.materials[0].as_ref().unwrap();
    assert!(material.uses_time && !material.uses_pointer);
    assert!(answer.pictures[0].is_ok());
    // What the work took of the address space, a quarter of the limit at
    // most: address space depends on neither load nor free memory.
    let before = report["vm_size_before"].as_u64().unwrap();
    let peak = report["vm_peak_after"].as_u64().unwrap();
    assert!(
        peak.saturating_sub(before) * 1024 <= CHILD_ADDRESS_SPACE_BYTES / 4,
        "{report}"
    );
}

#[test]
fn wgpus_passes_run_in_the_child_only_for_a_vulkan_tier() {
    let mut request = request(vec![material_wgsl()]);
    let (_, report) = served(&request);
    assert_eq!(report["spirv_writes"], 0);
    request.vulkan = Some(VulkanShaderFacts {
        features: wgpu::Features::empty(),
        downlevel: wgpu::DownlevelFlags::all(),
        vendor: 0,
        instance_flags: wgpu::InstanceFlags::empty(),
    });
    let (answer, report) = served(&request);
    // Two stages, each written with both bounds-check choices.
    assert_eq!(report["spirv_writes"], 4);
    assert!(answer.materials[0].is_ok());
}

fn chained_material(terms: usize) -> String {
    let chain = vec!["a"; terms].join(" + ");
    format!(
        "{MATERIAL_PASS_PRELUDE_WGSL}
@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {{
    let a = load_input0(v.position.xy);
    return {chain};
}}
"
    )
}

fn doubling_material() -> String {
    let mut constants = String::from("const c0 = 1.0;\n");
    for k in 1..=29 {
        constants.push_str(&format!("const c{k} = array(c{j}, c{j});\n", j = k - 1));
    }
    format!(
        "{MATERIAL_PASS_PRELUDE_WGSL}
{constants}
fn pick() {{
    let picked = c29[0];
}}
@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {{
    return load_input0(v.position.xy);
}}
"
    )
}

#[test]
fn content_that_would_end_the_daemon_ends_only_its_child() {
    for material in [chained_material(120_000), doubling_material()] {
        let outcome = Waiting::new()
            .preparer(TestChild::Serve, CHILD_CPU_SECONDS)
            .prepare_content(&request(vec![material]));
        let refused = match outcome {
            Err(_) => true,
            Ok(answer) => answer.materials[0].is_err(),
        };
        assert!(refused, "the material should be refused");
    }
}

#[test]
fn the_renderer_binary_runs_as_a_preparation_child_by_its_argument() {
    let args = |list: &[&str]| {
        list.iter()
            .map(std::ffi::OsString::from)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        crate::parse_cli_args(args(&[super::PREPARE_THEME_ARGUMENT, "7"])).unwrap(),
        crate::CliAction::PrepareTheme { answer_fd: 7 }
    );
    assert!(crate::parse_cli_args(args(&[super::PREPARE_THEME_ARGUMENT, "2"])).is_err());
}

/// A repository theme's window effect is compiled under its role's own budget in the child too,
/// and the same shader under any other role is refused.
#[test]
fn the_child_holds_each_material_to_the_budget_of_its_role() {
    let costly = String::from_utf8(
        shipped_bundle_source("paper")
            .unwrap()
            .read_asset("materials/paper-burn.wgsl", MAX_MATERIAL_WGSL_BYTES)
            .unwrap(),
    )
    .unwrap();
    let mut asked = request(vec![costly.clone(), costly]);
    asked.materials[1].budget = MaterialBudget::WindowEffect;
    let (answer, _) = served(&asked);
    let refusal = answer.materials[0].as_ref().unwrap_err();
    assert!(refusal.contains("exceeding limit 2048"), "{refusal}");
    assert!(answer.materials[1].is_ok(), "{:?}", answer.materials[1]);
}
