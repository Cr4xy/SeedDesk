# Upgrade diagnostic

The `upgrade` command of `tools/fresh-install/fresh_install.py` installs a
baseline in a fresh Mint guest and moves to the candidate revision via
**Restart SeedDesk**, reusing the ordinary cached base and its locks:

```sh
make fresh-install-test ARGS='base'
make fresh-install-test ARGS='upgrade --revision HEAD'
make fresh-install-test ARGS='upgrade --revision HEAD --baseline-revision BASELINE_COMMIT'
```

- Without `--baseline-revision`, uses candidate's first-parent predecessor;
  missing baseline fails without substitution. Guest `summary.json` records
  chosen commits.
- Guest receives both exact commits and history, installs baseline via its own
  dependencies and `run-fast`, checks running broker/desktop identities,
  changes background and writes Notepad text with real keyboard/pointer input,
  and puts a local synthetic message fixture in a dormant Mutator chat read via
  `chat_transcript.py` (no AI provider starts).
- Candidate `make build` retains runtime under
  `seeddesk/canonical-builds/<commit>/` in the checkout's Git common directory.
- Candidate's `root/scripts/root_work_status.py` checks if root work is due
  (e.g., `root/` changed). If due, it runs `sudo make run-fast` first for the
  documented host update and records that step in `summary.json`, then calls
  the installed controller's `account-restart` as the account (naming exact
  candidate/checkout) and retains its user-service journal; otherwise it goes
  straight to `account-restart`.
- Non-account mode, failed root-work check/update, failed restart, or
  rollback/refusal fails even if the old desktop survives; never falls back
  or stages/installs the candidate itself.
- Post-restart requires candidate broker/generation identities, changed session
  identity, saved background, recoverable chat message, and Notepad text whose
  Find locates the marker. Logs retain root-work check, root-update status
  (when run), and restart status.
- Base and upgrade use separate Test Worker Pool admissions; lease cleanup
  removes disposable disks unless `--keep` is passed. Retains logs, frames,
  exact inputs, command receipts, identities, and state.
- Shared driver requires verified virtio keyboard capabilities before explicit
  press/release input; missing support fails without a USB fallback.
