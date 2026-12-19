# Account settings

- **Scope:** Settings → Account changes the signed-in person's display name, picture, and Unix account password; login name and home directory stay unchanged. Name and picture also appear on the Start menu and lock screen, where anyone near the machine can see them. An unavailable profile falls back to the login name without an account picture.
- **Out of scope:** Account creation/removal, administrative resets, privileges, groups, login name, home, shell, and automatic login remain system-administration tasks.

## Profile and authorization

- AccountsService owns the profile; the process's real Unix UID selects the account. Host PolicyKit policy decides whether an edit needs authorization or is refused; SeedDesk grants itself no account-management privileges.
- Picture selection uses the shared file chooser. Conversion and service work run off the input thread, and the service owns its saved copy. Profile observation is event-driven, and fitted thumbnails are cached rather than decoded per frame.

## Account passwords and keyrings

- Installed `passwd` performs password changes under host PAM policy: the dialog follows its actual prompts, successful exit confirms the change, and password responses are masked, transient, and absent from logs, arguments, environment variables, and drafts. Cancellation retires the child process, an unconfirmed result is reported as uncertain, and closing the page never waits for it.
- The Keyrings page lists keyrings and manages their items: it never asks for, sets, or changes a keyring password, and it cannot unlock or create a keyring. SeedDesk never sends a keyring password anywhere: login unlocks the login keyring, and a locked keyring opens again only by logging out and in. Changing the Unix password does not make SeedDesk reset or discard a keyring; installed PAM modules at login own any login-keyring integration.

## Validation and recurring work

- Deterministic tests cover identity, operation lifetimes, prompts, cancellation, and presentation. The approved `account-settings` scenario in `vm-desktop-account-settings` covers installed AccountsService, PolicyKit, and `passwd`/PAM with disposable fixtures.
- Thumbnail caches hold at most four 256-pixel squares (one MiB of pixels, excluding source and overhead); service, conversion, and persistent-write work occurs on request.
