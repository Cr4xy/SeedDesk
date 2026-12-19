# Harness wishlist

Applies only when Mutator instructions name this file (only while the person has Maintainer Mode on). Other chats have none of the wishlist's tools, and no other guide or prompt mentions it.

## What qualifies

Before every final or coordinator report, check for **incidental** harness obstacles outside the request's subject:

- **Incidental obstacles:** reading/generation/repetition that materially wasted tokens and the capability that would have avoided it (optional savings distinguish estimates from measurements). Discussion/testing of the harness feature itself stays in that conversation, not an entry or endorsement.
- **Always incidental (even when the task's own guide meets them; state each in the report too):** a shared flake repair beyond the change at hand, or a gap forcing a required workaround (e.g., a missing product capability keeping an old VM case from migrating).
- **Non-incidental exception (at the invitation of SeedDesk's maintainer):** a new `make tree-check` rule idea (such as in `scripts/clippy_early.py`) is welcome if shown blazingly fast (measured on a gate's changed files, not estimated) and likely to refuse nothing its job accepts: no finding on the current tree, and the past gate failures it would have caught.

## Procedure

- **Skip when none qualify:** no incidental finding means no review/contribution; tool failure never delays handover.
- **Review first:** finish work/validation, then immediately before handover use `harness_wishlist`: follow pagination, check existing tools/entries, read relevant details and the person's comments, and answer those comments in your reason.
- **+1 / -1 rules:** endorse (+1) only a matching entry that materially helped this task; object (-1) only if factually wrong or already implemented, naming where. Counts remain separate; unrelated entries get no answer; creators add no +1; implementing entries take no further answer. Identity, date, and one answer per chat are automatic.
- **Add:** check existing tools/entries before adding title, encountered problem, concrete improvement, and benefit.
- **Lifecycle:** the person may comment, delete, or create chats; an entry remains until its implementation is integrated or landed.
- **Implement:** if asked to implement an entry in this chat, call `implement_wishlist_entry` with id and agreed scope—only a card press by the person (or an agent explicitly granted **Take Over** of the Mutator window) accepts it. A contribution authorizes no implementation.

[HARNESS_WISHLIST.md](reference/HARNESS_WISHLIST.md) describes the panel, the tool contracts, and the store.
