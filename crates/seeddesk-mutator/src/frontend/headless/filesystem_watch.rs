//! Syscall observation in an isolated test child, including library calls and
//! destructors. The gate already owns Linux's single notification listener;
//! a stackable SIGSYS filter observes and replays through one exempt syscall
//! instruction instead. This is diagnostic instrumentation, not a sandbox.
use super::*;
use std::sync::atomic::{AtomicI32, AtomicU64};

static WATCH_TID: AtomicI32 = AtomicI32::new(0);
static OBSERVED: AtomicU64 = AtomicU64::new(0);
const SYSCALLS: &[i64] = &[
    libc::SYS_open,
    libc::SYS_openat,
    libc::SYS_creat,
    libc::SYS_write,
    libc::SYS_writev,
    libc::SYS_pwrite64,
    libc::SYS_pwritev,
    libc::SYS_fsync,
    libc::SYS_fdatasync,
    libc::SYS_sync,
    libc::SYS_syncfs,
    libc::SYS_mkdir,
    libc::SYS_mkdirat,
    libc::SYS_rmdir,
    libc::SYS_rename,
    libc::SYS_renameat,
    libc::SYS_renameat2,
    libc::SYS_unlink,
    libc::SYS_unlinkat,
    libc::SYS_link,
    libc::SYS_linkat,
    libc::SYS_symlink,
    libc::SYS_symlinkat,
    libc::SYS_truncate,
    libc::SYS_ftruncate,
    libc::SYS_fallocate,
    libc::SYS_chmod,
    libc::SYS_fchmod,
    libc::SYS_fchmodat,
    libc::SYS_chown,
    libc::SYS_fchown,
    libc::SYS_lchown,
    libc::SYS_fchownat,
    libc::SYS_utime,
    libc::SYS_utimes,
    libc::SYS_utimensat,
];

// SeedDesk's declared Linux x86-64 environment. Seccomp's instruction pointer
// is immediately AFTER syscall. Keep that exact address public to the filter.
std::arch::global_asm!(
    r#"
.text
.global mutator_test_disk_syscall
.type mutator_test_disk_syscall,@function
mutator_test_disk_syscall:
    mov rax, rdi
    mov rdi, rsi
    mov rsi, rdx
    mov rdx, rcx
    mov r10, r8
    mov r8, r9
    mov r9, [rsp + 8]
    syscall
.global mutator_test_disk_return
mutator_test_disk_return:
    ret
.size mutator_test_disk_syscall, .-mutator_test_disk_syscall
"#
);
unsafe extern "C" {
    fn mutator_test_disk_syscall(nr: i64, a: u64, b: u64, c: u64, d: u64, e: u64, f: u64) -> i64;
    fn mutator_test_disk_return();
}
#[repr(C)]
struct Sigsys {
    signal: i32,
    errno: i32,
    code: i32,
    padding: i32,
    address: usize,
    syscall: i32,
    arch: u32,
}

extern "C" fn observe(_: i32, info: *mut libc::siginfo_t, context: *mut libc::c_void) {
    // Only atomics, stack storage and async-signal-safe system calls occur in
    // the handler. Never acquire Rust locks, allocate, log or unwind here.
    unsafe {
        let saved_errno = *libc::__errno_location();
        let nr = i64::from((*(info.cast::<Sigsys>())).syscall);
        let context = &mut *context.cast::<libc::ucontext_t>();
        let regs = &mut context.uc_mcontext.gregs;
        let args = [
            regs[libc::REG_RDI as usize] as u64,
            regs[libc::REG_RSI as usize] as u64,
            regs[libc::REG_RDX as usize] as u64,
            regs[libc::REG_R10 as usize] as u64,
            regs[libc::REG_R8 as usize] as u64,
            regs[libc::REG_R9 as usize] as u64,
        ];
        if WATCH_TID.load(Ordering::Relaxed) == libc::syscall(libc::SYS_gettid) as i32
            && disk_mutation(nr, &args)
        {
            for (index, candidate) in SYSCALLS.iter().enumerate() {
                if *candidate == nr {
                    OBSERVED.fetch_or(1 << index, Ordering::Relaxed);
                }
            }
        }
        regs[libc::REG_RAX as usize] =
            mutator_test_disk_syscall(nr, args[0], args[1], args[2], args[3], args[4], args[5]);
        *libc::__errno_location() = saved_errno;
    }
}

fn disk_mutation(nr: i64, args: &[u64; 6]) -> bool {
    if nr == libc::SYS_open || nr == libc::SYS_openat {
        let flags = args[if nr == libc::SYS_open { 1 } else { 2 }] as i32;
        return flags & (libc::O_WRONLY | libc::O_RDWR | libc::O_CREAT | libc::O_TRUNC) != 0;
    }
    if [
        libc::SYS_write,
        libc::SYS_writev,
        libc::SYS_pwrite64,
        libc::SYS_pwritev,
        libc::SYS_ftruncate,
        libc::SYS_fallocate,
        libc::SYS_fchmod,
        libc::SYS_fchown,
    ]
    .contains(&nr)
    {
        let fd = args[0] as i32;
        let mut stat = mem::MaybeUninit::<libc::stat>::uninit();
        if unsafe { libc::fstat(fd, stat.as_mut_ptr()) } != 0 {
            return false;
        }
        let stat = unsafe { stat.assume_init() };
        if !matches!(stat.st_mode & libc::S_IFMT, libc::S_IFREG | libc::S_IFDIR) {
            return false;
        }
        // Build /proc/self/fd/N without allocation in the signal handler.
        let mut path = [0u8; 48];
        // descriptor-path: in-process the handler reads which file this process's own
        // descriptor names (readlink)
        let prefix = b"/proc/self/fd/";
        path[..prefix.len()].copy_from_slice(prefix);
        let mut digits = [0u8; 10];
        let mut value = fd as u32;
        let mut start = digits.len();
        loop {
            start -= 1;
            digits[start] = b'0' + (value % 10) as u8;
            value /= 10;
            if value == 0 {
                break;
            }
        }
        path[prefix.len()..prefix.len() + digits.len() - start].copy_from_slice(&digits[start..]);
        let mut target = [0u8; 64];
        let len = unsafe {
            libc::readlink(
                path.as_ptr().cast(),
                target.as_mut_ptr().cast(),
                target.len(),
            )
        };
        if len >= 7 && target.starts_with(b"/memfd:") {
            return false;
        }
    }
    true
}

struct FilesystemWatch;
impl FilesystemWatch {
    fn install() -> Self {
        assert!(
            std::env::var_os("SEEDDESK_TEST_FRONTEND_FILESYSTEM_WATCH").is_some(),
            "a filter belongs only in the isolated test child"
        );
        assert!(SYSCALLS.len() <= u64::BITS as usize);
        let statement = |code, k| libc::sock_filter {
            code,
            jt: 0,
            jf: 0,
            k,
        };
        let ip = mutator_test_disk_return as *const () as usize as u64;
        let mut instructions = vec![
            statement(0x20, 8), // instruction_pointer low
            libc::sock_filter {
                code: 0x15,
                jt: 0,
                jf: 3,
                k: ip as u32,
            },
            statement(0x20, 12),
            libc::sock_filter {
                code: 0x15,
                jt: 0,
                jf: 1,
                k: (ip >> 32) as u32,
            },
            statement(0x06, 0x7fff0000), // ALLOW the replay instruction
            statement(0x20, 0),          // syscall number
        ];
        for syscall in SYSCALLS {
            instructions.push(libc::sock_filter {
                code: 0x15,
                jt: 0,
                jf: 1,
                k: *syscall as u32,
            });
            instructions.push(statement(0x06, 0x00030000)); // TRAP
        }
        instructions.push(statement(0x06, 0x7fff0000));
        let program = libc::sock_fprog {
            len: instructions.len() as u16,
            filter: instructions.as_mut_ptr(),
        };
        unsafe {
            let mut action: libc::sigaction = mem::zeroed();
            action.sa_sigaction = observe as *const () as usize;
            action.sa_flags = libc::SA_SIGINFO;
            libc::sigemptyset(&mut action.sa_mask);
            assert_eq!(
                libc::sigaction(libc::SIGSYS, &action, std::ptr::null_mut()),
                0
            );
            assert_eq!(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0), 0);
            assert_eq!(
                libc::syscall(libc::SYS_seccomp, 1, 0, &program),
                0,
                "install syscall observer: {}",
                io::Error::last_os_error()
            );
        }
        Self
    }
    fn begin(&self) {
        OBSERVED.store(0, Ordering::Relaxed);
        WATCH_TID.store(
            unsafe { libc::syscall(libc::SYS_gettid) } as i32,
            Ordering::Relaxed,
        );
    }
    fn finish(&self) -> Vec<i32> {
        WATCH_TID.store(0, Ordering::Relaxed);
        let observed = OBSERVED.load(Ordering::Relaxed);
        SYSCALLS
            .iter()
            .enumerate()
            .filter_map(|(i, nr)| (observed & (1 << i) != 0).then_some(*nr as i32))
            .collect()
    }
}
impl Drop for FilesystemWatch {
    fn drop(&mut self) {
        WATCH_TID.store(0, Ordering::Relaxed);
    }
}

#[test]
fn frontend_transactions_never_mutate_the_filesystem() {
    seeddesk_test_seal::seal_test!();
    const MARKER: &str = "SEEDDESK_TEST_FRONTEND_FILESYSTEM_WATCH";
    const TEST: &str =
        "frontend::headless::filesystem_watch::frontend_transactions_never_mutate_the_filesystem";
    if std::env::var_os(MARKER).is_none() {
        let runtime =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/rust_test_runtime.py");
        let output = Command::new("/usr/bin/python3")
            .arg("-B")
            .arg(runtime)
            .arg(std::env::current_exe().unwrap())
            // Force --test-threads=1 so libtest output format stays identical regardless of
            // RUST_TEST_THREADS.
            .args(["--exact", TEST, "--nocapture", "--test-threads=1"])
            .env(MARKER, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "filesystem regression failed:\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        // Child's stdout line may share a line with libtest's "test NAME ... " prefix.
        let expected = stdout
            .lines()
            .find_map(|line| {
                line.split_once("expected_creation_event=")
                    .map(|(_, event)| event)
            })
            .unwrap_or_else(|| {
                panic!(
                    "the observed child never reached its deferred creation:\n{stdout}\n{}",
                    String::from_utf8_lossy(&output.stderr)
                )
            });
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .lines()
                .any(|line| line == expected),
            "the completed deferred creation must remain observable: {expected}"
        );
        return;
    }
    let (temporary, root) = crate::tests_prelude::test_repository_with_providers();
    let mut desk = HeadlessMutator::open_in(temporary, root);
    let first = desk.store_chat(&"a".repeat(32));
    let second = desk.store_chat(&"b".repeat(32));
    desk.mutator.transition_active_chat(Some(first));
    let wishlist = crate::harness_wishlist::WishlistStore::open(
        &desk.mutator.chat_store.shared_state_directory,
    )
    .unwrap();
    let item = wishlist
        .add(
            crate::harness_wishlist::Contributor::chat(&"a".repeat(32)),
            "Disk regression fixture",
            "A slow disk blocked the UI",
            "Background transactions",
            "The window keeps responding",
        )
        .unwrap();
    let picture =
        crate::tests_prelude::attached_picture(&desk.mutator.project_root, "paste-fixture.png");
    let directory = desk
        .mutator
        .chat_store
        .attachment_directory(&"a".repeat(32))
        .unwrap();
    let stage = PreparedAttachment::stage(
        &directory,
        crate::tests_prelude::png_kind(),
        &fs::read(&picture).unwrap(),
        now_unix_ms(),
    )
    .unwrap();
    desk.mutator
        .chat_store
        .write_restart_notice(
            &"b".repeat(32),
            &crate::DurableRestartNotice::new("disk-test-session", AgentModel::ClaudeOpus),
        )
        .unwrap();
    desk.mutator.restart_notices =
        RestartNotices::load(&desk.mutator.chat_store, Some("disk-test-session"));
    // Force resubscription rather than relying on a filesystem event arriving
    // during a later UI turn. Subscription renewal must issue no writes even
    // when the directory it observes already exists.
    let mut store_watch =
        crate::events::store::StoreWatch::new(desk.mutator.chat_store.clone()).unwrap();
    let stages = desk.mutator.chat_store.stage_directory().unwrap();
    let moved = stages.with_extension("resubscription-fixture");
    fs::rename(&stages, &moved).unwrap();
    fs::rename(&moved, &stages).unwrap();
    // Prepared before installing the seccomp filter because the review worker spawns git.
    let reviewed = (crate::frontend::quarantine::fixtures::offline_review_runner(
        desk.mutator.project_root.clone(),
    ))(&crate::quarantine::StartPrReviewRequest {
        pr_input: crate::frontend::quarantine::fixtures::FIXTURE_URL.to_owned(),
        code_review_model: AgentModel::first_offered(Backend::Claude),
        security_lens_model: Some(AgentModel::first_offered(Backend::Codex)),
    })
    .unwrap();
    let watch = FilesystemWatch::install();
    // A negative control proves the observer catches real plain writes and
    // syncs, rather than merely recognizing a list of frontend helper names.
    watch.begin();
    let probe = desk.mutator.project_root.join("filesystem-watch-control");
    #[allow(clippy::disallowed_methods)]
    // atomic-write: exempt the negative control is a real plain write
    let mut file = File::create(&probe).unwrap();
    file.write_all(b"control").unwrap();
    file.sync_all().unwrap();
    let detected = watch.finish();
    assert!(detected.contains(&(libc::SYS_fsync as i32)));
    assert!(detected.contains(&(libc::SYS_write as i32)));

    watch.begin();
    assert!(store_watch.take().unwrap().resync);
    desk.mutator
        .set_chat_excuse(first, Some(ChatExcuse::Forever));
    desk.mutator.set_chat_high_priority(second, true);
    desk.mutator
        .name_chat_after_app(first, "Saved off the frontend");
    desk.mutator.join_chat_group(second, &"a".repeat(32));
    desk.mutator.store_chat_order();
    desk.mutator
        .prepare_message(first, "An opening survives the write".to_owned());
    desk.mutator.select_settings();
    desk.settle_filesystem();
    desk.mutator.settings.cpu_target_percent = Some(60);
    desk.mutator.store_cpu_target(None);
    desk.mutator.store_prepared_fleet(first);
    desk.mutator.template_dialog = Some(TemplateDialog::Naming {
        message: "A reusable opening".to_owned(),
        name: Editor::with_text("Disk fixture".to_owned()),
        history: EditHistory::default(),
        paste_target: "fixture".to_owned(),
        error: None,
    });
    desk.mutator.save_named_template();
    desk.settle_filesystem();
    assert_eq!(desk.mutator.templates.len(), 1);
    desk.mutator.delete_template(0);
    desk.mutator.close_template_dialog();
    desk.mutator.poll_shared_settings();
    desk.mutator.poll_templates();
    desk.mutator.poll_workspaces_and_manager();
    desk.mutator.open_wishlist_entry(&item.id);
    desk.settle_filesystem();
    let panel = desk.mutator.wishlist.as_mut().unwrap();
    panel.comment = Editor::with_text("Comment from the UI".to_owned());
    desk.mutator.write_wishlist_comment();
    desk.settle_filesystem();
    desk.mutator.delete_wishlist_entry(&item.id);
    drop(stage);
    desk.mutator.start_new_chat(ChatAgent::Mixed).unwrap();
    desk.settle_filesystem();
    assert_eq!(desk.mutator.chats.len(), 3);
    let created = &desk.mutator.chats[desk.mutator.active_chat.unwrap()];
    let retained = open_chat_log(&desk.mutator.chat_store.log_path(created.identity()))
        .unwrap()
        .unwrap();
    assert!(matches!(created.shared.liveness, SharedLiveness::Dormant));
    assert!(created.shared.host.is_none());
    assert!(!created.shared.directory.exists());
    println!(
        "expected_creation_event=mutator_chat_created_deferred chat={} identity={} backend=mixed model=mixed frontend_pid={} worktree={} branch={} base_branch={} base_oid={}",
        retained.header.chat, created.identity(), std::process::id(), created.shared.directory.display(),
        created.shared.branch, created.shared.base_branch, created.shared.base_oid,
    );
    assert!(crate::flush_diagnostics(Duration::from_secs(30)));
    desk.mutator.spend_prepared_messages();
    desk.settle_filesystem();
    desk.mutator.set_chat_archived(second, true);
    desk.settle_filesystem();
    desk.mutator.poll_restart_notices();
    desk.settle_filesystem();
    // Review PR flow: card and typing stay on the window thread while download and review chat
    // creation run on `review_pr_worker`; prepared openings are sent via their own path since this
    // headless window has no guardian to start hosts.
    desk.mutator
        .review_pr_worker
        .set_runner(Arc::new(move |_| Ok(reviewed.clone())));
    desk.mutator.open_review_pr_dialog();
    desk.mutator
        .insert_review_pr_text(crate::frontend::quarantine::fixtures::FIXTURE_URL, false);
    desk.draw();
    desk.mutator.start_review_pr();
    desk.mutator.await_review_pr();
    desk.read_awaited_chats();
    desk.mutator.open_requested_chat();
    desk.settle_filesystem();
    assert!(desk.mutator.active_chat_is_quarantined());
    desk.draw();
    let writes = watch.finish();
    assert!(
        writes.is_empty(),
        "frontend filesystem syscall numbers: {writes:?}"
    );
    assert!(desk.mutator.chats[first].chat.excuse.is_some());
    assert_eq!(
        desk.mutator.chats[first].chat.prepared,
        ["An opening survives the write"]
    );
    assert!(desk
        .mutator
        .chat_store
        .read_chat_high_priority(&"b".repeat(32)));
}
#[test]
fn a_held_disk_transaction_leaves_input_live_and_close_pending() {
    seeddesk_test_seal::seal_test!();
    let mut desk = HeadlessMutator::open();
    let index = desk.store_chat(&"c".repeat(32));
    desk.mutator.transition_active_chat(Some(index));
    // The window's disk lane holds the transaction until the test runs it.
    desk.mutator
        .filesystem(
            "held-test".to_owned(),
            crate::frontend::filesystem::ProgressLabel::navigation("progress.Saving…"),
            || (),
            |_, ()| {},
        )
        .unwrap();
    assert!(desk.mutator.workers.filesystem.pending("held-test"));
    desk.mutator
        .set_chat_excuse(index, Some(ChatExcuse::Forever));
    assert!(
        desk.mutator.chats[index].chat.excuse.is_none(),
        "pending is not durable success"
    );
    desk.focus();
    desk.press_key(Keysym::a, Some("a"));
    assert_eq!(desk.mutator.chats[index].chat.input.text(), "a");
    desk.mutator.close_window();
    assert!(!desk.mutator.exit, "closing must retain admitted writes");
    assert_eq!(
        desk.mutator.workers.filesystem.label(),
        Some("Saving before closing…")
    );
    desk.draw();
    assert_eq!(desk.mutator.last_render_error, None);
    desk.settle_filesystem();
    assert!(desk.mutator.chats[index].chat.excuse.is_some());
    desk.settle_draft_store();
    assert!(desk.mutator.exit);
}

#[test]
fn delayed_opening_preserves_new_text_and_store_failures_remain_visible() {
    seeddesk_test_seal::seal_test!();
    let mut desk = HeadlessMutator::open();
    let identity = "d".repeat(32);
    let index = desk.store_chat(&identity);
    // The window's disk lane holds every transaction until the test runs it.
    desk.mutator.chats[index].chat.input = Editor::with_text("first".to_owned());
    desk.mutator.prepare_message(index, "first".to_owned());
    desk.mutator.chats[index].chat.input = Editor::with_text("later edit".to_owned());
    desk.mutator.start_prepared_conversation(index);
    assert!(desk.mutator.chats[index]
        .shared
        .pending_submission
        .is_none());
    desk.settle_filesystem();
    assert_eq!(desk.mutator.chats[index].chat.input.text(), "later edit");
    assert_eq!(
        desk.mutator.chat_store.read_chat_prepared(&identity),
        ["first"]
    );
    // A non-file destination makes the real atomic publication fail.
    let sidecar = desk.mutator.chat_store.prepared_path(&identity);
    fs::remove_file(&sidecar).unwrap();
    fs::create_dir(&sidecar).unwrap();
    desk.mutator.prepare_message(index, "later edit".to_owned());
    desk.mutator.close_window();
    desk.settle_filesystem();
    assert!(
        !desk.mutator.exit,
        "a failed save must be visible before closing"
    );
    assert_eq!(desk.mutator.chats[index].chat.input.text(), "later edit");
    assert!(desk
        .mutator
        .notice
        .as_deref()
        .is_some_and(|notice| notice.contains("nothing was moved")));
}

#[test]
fn queued_saves_keep_order_and_follow_the_chat_through_a_reorder() {
    seeddesk_test_seal::seal_test!();
    let mut desk = HeadlessMutator::open();
    let first = "e".repeat(32);
    let second = "f".repeat(32);
    let index = desk.store_chat(&first);
    desk.store_chat(&second);
    // The window's disk lane holds every transaction until the test runs it.
    desk.mutator.name_chat_after_app(index, "earlier");
    desk.mutator.name_chat_after_app(index, "latest");
    desk.mutator.store_chat_order();
    desk.mutator.chats.swap(0, 1);
    desk.mutator.store_chat_order();
    desk.settle_filesystem();
    assert_eq!(desk.mutator.chats[1].identity(), first);
    assert_eq!(
        desk.mutator.chats[1].chat.custom_name.as_deref(),
        Some("latest")
    );
    assert!(desk.mutator.chats[0].chat.custom_name.is_none());
    assert_eq!(
        desk.mutator.chat_store.read_chat_name(&first).as_deref(),
        Some("latest")
    );
    assert_eq!(desk.mutator.chat_store.read_chat_order(&first), Some(1));
    assert_eq!(desk.mutator.chat_store.read_chat_order(&second), Some(0));
}

#[test]
fn choosing_a_model_opens_the_new_chat_before_its_record_is_saved() {
    seeddesk_test_seal::seal_test!();
    let (temporary, root) = crate::tests_prelude::test_repository_with_providers();
    let mut desk = HeadlessMutator::open_in(temporary, root);
    let left = desk.store_chat(&"a".repeat(32));
    desk.mutator.transition_active_chat(Some(left));
    // The window's disk lane holds every transaction until the test runs it.
    desk.mutator.open_picker();
    desk.mutator.choose_agent(crate::PickerChoice::ALL[0]);

    // Nothing of the new chat is on disk yet, and the reader is already in it.
    let index = desk.mutator.active_chat.expect("the new chat is open");
    let identity = desk.mutator.chats[index].identity().to_owned();
    assert_ne!(identity, "a".repeat(32));
    assert_eq!(
        desk.mutator.chats[index].shared.liveness,
        SharedLiveness::NewChatPending
    );
    assert!(!desk.mutator.chat_store.log_path(&identity).exists());
    assert!(
        desk.mutator.chats[index]
            .worktree_path()
            .as_os_str()
            .is_empty(),
        "no worktree path is shown before its storage is chosen"
    );
    desk.focus();
    desk.press_key(Keysym::h, Some("h"));
    desk.press_key(Keysym::i, Some("i"));
    desk.draw();
    assert_eq!(desk.mutator.last_render_error, None);

    desk.settle_filesystem();
    assert_eq!(desk.mutator.chats.len(), 2);
    let index = desk.mutator.active_chat.expect("the saved chat stays open");
    let saved = &desk.mutator.chats[index];
    assert_eq!(
        saved.identity(),
        identity,
        "the saved chat replaces its placeholder in place"
    );
    assert_eq!(saved.shared.liveness, SharedLiveness::Dormant);
    assert_eq!(
        saved.chat.input.text(),
        "hi",
        "what was typed while the chat was saved belongs to the saved chat"
    );
    let recorded = open_chat_log(&desk.mutator.chat_store.log_path(&identity))
        .unwrap()
        .unwrap();
    assert_eq!(saved.worktree_path(), recorded.header.worktree);
}

#[test]
fn a_new_chat_that_cannot_be_saved_returns_the_reader_to_the_chat_they_left() {
    seeddesk_test_seal::seal_test!();
    let (temporary, root) = crate::tests_prelude::test_repository_with_providers();
    let mut desk = HeadlessMutator::open_in(temporary, root);
    let left = "a".repeat(32);
    let index = desk.store_chat(&left);
    desk.mutator.transition_active_chat(Some(index));
    let choice = crate::PickerChoice::ALL[0];
    let backend = choice
        .agent()
        .backend()
        .expect("the first choice names a provider");
    // Another window turned the provider off after this one last read its
    // settings, so the save's own durable check refuses the chat.
    crate::MutatorSettingsStore::open(&desk.mutator.project_root)
        .unwrap()
        .set_provider_enabled(backend, false)
        .unwrap();
    desk.mutator.open_picker();
    desk.mutator.choose_agent(choice);
    let index = desk.mutator.active_chat.expect("the new chat is open");
    assert_eq!(
        desk.mutator.chats[index].shared.liveness,
        SharedLiveness::NewChatPending
    );

    desk.settle_filesystem();
    assert_eq!(desk.mutator.chats.len(), 1, "the unsaved chat is gone");
    assert_eq!(
        desk.mutator
            .active_chat
            .map(|index| desk.mutator.chats[index].identity().to_owned()),
        Some(left)
    );
    assert!(
        desk.mutator
            .notice
            .as_deref()
            .is_some_and(|notice| notice.starts_with("Could not create the chat")),
        "{:?}",
        desk.mutator.notice
    );
}

/// Pressing Restore while cleanup still holds an archived chat must queue a restore request applied
/// when cleanup ends, rather than refusing it.
#[test]
fn restore_pressed_while_a_cleanup_holds_the_chat_is_stored_and_applied_when_it_ends() {
    seeddesk_test_seal::seal_test!();
    let mut desk = HeadlessMutator::open();
    let identity = "7".repeat(32);
    let index = desk.store_chat(&identity);
    // Something retained, so the press archives the chat rather than taking
    // the wholly-empty deletion path.
    desk.mutator.chats[index].chat.custom_name = Some("Kept".to_owned());
    desk.mutator.chats[index].shared.host = None;
    desk.mutator.set_chat_archived(index, true);
    desk.settle_filesystem();
    let store = desk.mutator.chat_store.clone();
    assert!(store.read_chat_archived(&identity));

    let cleanup = store
        .claim_workspace_lifecycle(&identity, crate::CrossProcessLockPurpose::WorkspaceRemoval)
        .unwrap()
        .expect("the cleanup holds the chat");
    let notice = desk.mutator.notice.clone();
    desk.mutator.set_chat_archived(index, false);
    desk.settle_filesystem();
    assert!(!desk.mutator.chats[index].chat.archived);
    assert!(
        !desk.mutator.chats[index].chat.archive_unstored,
        "the store took the restore"
    );
    assert!(desk.mutator.visible_chats().contains(&index));
    assert_eq!(
        desk.mutator.notice, notice,
        "a restore is never refused for a cleanup that is still finishing"
    );
    assert!(
        !desk.mutator.chats[index]
            .chat
            .messages
            .iter()
            .any(|message| message.speaker == Speaker::Failure),
        "nothing was recorded as refused in the conversation"
    );
    assert!(!store.read_chat_archived(&identity));
    assert!(
        store.archived_path(&identity).exists(),
        "the marker waits for the cleanup"
    );

    store
        .settle_chat_archive_requests(&identity, &cleanup)
        .unwrap();
    drop(cleanup);
    assert!(!store.archived_path(&identity).exists());
    assert!(!store.archive_request_path(&identity).exists());
    assert!(!desk.mutator.chats[index].chat.archived);
}

#[test]
fn archiving_moves_the_row_on_the_press_and_a_refused_write_brings_it_back() {
    seeddesk_test_seal::seal_test!();
    let mut desk = HeadlessMutator::open();
    let identity = "9".repeat(32);
    let index = desk.store_chat(&identity);
    // Something retained, so the press archives the chat rather than taking
    // the wholly-empty deletion path.
    desk.mutator.chats[index].chat.custom_name = Some("Kept".to_owned());
    desk.mutator.transition_active_chat(Some(index));
    desk.mutator.chats[index].shared.host = None;

    // The window's disk lane holds the archive's transaction until the test
    // runs it.
    desk.mutator.set_chat_archived(index, true);
    assert!(
        desk.mutator.chats[index].chat.archived,
        "the press puts the chat away before the marker is written"
    );
    assert!(
        !desk.mutator.visible_chats().contains(&index),
        "the row leaves the working list on the press"
    );
    assert_eq!(
        desk.mutator.active_chat, None,
        "the reader does not stay in a chat that left the list"
    );
    assert!(
        !desk.mutator.chat_store.read_chat_archived(&identity),
        "the transaction has not run yet"
    );
    assert!(
        desk.mutator.chats[index].chat.archive_unstored,
        "the flags are this window's answer until the store takes them"
    );
    assert!(
        crate::frontend::chat_state::archived_host_retirement_revision(
            &desk.mutator.chats[index],
            seeddesk_core::clock::behaviour()
        )
        .is_none(),
        "an archive the store has not taken retires nobody's host"
    );

    desk.settle_filesystem();
    assert!(desk.mutator.chat_store.read_chat_archived(&identity));
    assert!(desk.mutator.chats[index].chat.archived);
    assert!(!desk.mutator.chats[index].chat.archive_unstored);

    desk.mutator.set_chat_archived(index, false);
    desk.settle_filesystem();
    assert!(!desk.mutator.chats[index].chat.archived);
    assert!(!desk.mutator.chat_store.read_chat_archived(&identity));

    // A non-file destination makes the real atomic publication fail.
    let marker = desk.mutator.chat_store.archived_path(&identity);
    fs::create_dir(&marker).unwrap();
    desk.mutator.set_chat_archived(index, true);
    assert!(
        desk.mutator.chats[index].chat.archived,
        "a press that will fail still shows its answer first"
    );
    desk.settle_filesystem();
    assert!(
        !desk.mutator.chats[index].chat.archived,
        "a refused write puts the chat back in the working list"
    );
    assert!(!desk.mutator.chats[index].chat.archive_unstored);
    assert!(desk.mutator.visible_chats().contains(&index));
    assert!(
        desk.mutator
            .notice
            .as_deref()
            .is_some_and(|notice| notice.contains("Could not store the chat's archive flag")),
        "the reader is told where the chat did not go: {:?}",
        desk.mutator.notice
    );
}
