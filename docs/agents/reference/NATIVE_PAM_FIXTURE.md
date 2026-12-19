# Native PAM fixture

`crates/seeddesk-core/src/authentication/native.rs` tests the production helper transaction with real Linux-PAM, injecting only the credential handoff. It is a test module, separate from `HeadlessSession`'s scripted credentials, and adds no production helper mode.

Start `PamFixture::new()` inside `seeddesk_test_seal::seal_test!()` (the outer seal retains pool isolation). `stack(auth, account)` starts a fresh attempt; `start_configured` also varies service existence, permissions, symlinks and supplied account. Accounts and NSS data are synthetic:

```rust
seeddesk_test_seal::seal_test!();
let fixture = PamFixture::new();
let mut attempt = fixture.stack("steps", "deny");
attempt.factors();
for stage in b"CKD" {
    attempt.pass(*stage);
}
attempt.finish(super::helper::fault(Fault::AccountRefused));
```

- **Isolation & checks:** Nested Bubblewrap maps only the test account to UID 0 and exposes individual read-only dynamic-library files, synthetic NSS, owned policies and test modules. Includes use individual `pam_permit`/`pam_deny` files and synthetic conflicting stacks. No host PAM policy, shadow, home, socket, writable checkout or process tree enters. Entry checks namespace isolation and dropped capabilities; production UID, NSS, policy-permission and memory protections still run. The module checks service, user, TTY/RUSER, null-token flags and dump/core protection.
- **Processes & FD 0:** `OwnedProcess` owns compiler, library inspection and direct attempts. Supervisor tests pass the actual Bubblewrap child to the production supervisor loop and check its status. Each attempt's PID namespace also owns detached module children. The socket connects inside that namespace onto FD 0; outer Bubblewrap processes must not retain it and prevent EOF-before-exit evidence.
- **Host profiles & compilation:** Host profiles declare Bubblewrap, GCC/Binutils, libc loader/headers/tools, Linux-PAM 1.4+ and test PAM modules; keep concrete compiler-driver package owners aligned with each profile's compiler. Compilation uses an explicit environment; inspection supplies individual libraries, never host library directories or inherited `LD_*` paths.

| Barrier | Evidence before release |
| --- | --- |
| `L` | Private launcher/filesystem ready; release enters the helper transaction. |
| `A`, `B`, `V` | Authentication entered; masked/information/error callback returned; visible callback returned. |
| `C`, `K`, `D` | Account check entered; account result prepared before return; `pam_end` cleanup entered. |
| `F`, `E` | Helper returned its exact status with a duplicate holding EOF; duplicate closed with exit still held. |
| `T` | Detached module child under lifetime-test ownership. |

- **Supervised schedule:** Acknowledges consumed wire fragments before releasing more. Delayed success releases `D`, `F`, `E` separately after a later waiting turn. Expiry advances only `authentication.pam_helper` after the required phase; cancellation checks conversation unwind or rejection after a final frame.
- **Watchdog & manual clock:** The `Watched` adapter uses `authentication.pam_transport` and 120-second kernel read/write bounds; kernel timeouts wake it, and the named watchdog decides expiry. Choose manual-clock opt-ins before launch; only its owned read-only clock and allowlist enter the root. The fixture freezes transport time and selects the helper watchdog for supervisor expiry (this neither wakes blocked syscalls nor controls libpam internals). External stall and cleanup bounds do not judge auth.
- **Completion & coverage:** Normal completion requires the expected single final frame, no trailing output, EOF and exact exit status. Credential-leak checks include a non-printing negative control; they claim neither complete RAM erasure nor absence of compiled fixture constants. Source contains the rejection, identity, policy/include, conversation, cancellation and crash schedules.

Run focused diagnostics through the pool:

```sh
make focused CMD='./scripts/cargo.sh test --release -p seeddesk-core --lib authentication::native -- --nocapture'
```

`tests-core` owns acceptance; `native.rs` is Flake Gate flagged. The installed helper executable, protected distribution policy, ordinary Unix-password acceptance/rejection and installed launcher remain VM witnesses; this fixture alone does not authorize removing them.
