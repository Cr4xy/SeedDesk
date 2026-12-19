# Harness improvement wishlist

Exists only in Maintainer Mode (**Settings → General**, off by default). Outside it, the sidebar hides the button, wishlist links and **Open in wishlist** lead nowhere, pasted references stay plain text, and agents lack both tools; stored entries remain and in-flight work still retires on landing.

## UI, paste & comments

- **Harness wishlist** lists shared suggestions as cards: green tile (+1 count), marks for objections, carrying/asking chat and removal, plus age and comment count. Cards open the request, sections, and reply cards linking each chat; transcript references open the named entry.
- Toolbar sorts oldest / most endorsements / newest +1 side by side (window retains choice). Refresh/reopen reads new contributions; refresh preserves the top entry.
- Entry text supports selection, Ctrl+A, and Ctrl+C with original lines; Ctrl+C without selection copies the reference. Rows offer **✕** deletion and secondary-menu **Copy** (`seeddesk-wishlist:<id>`).
- Pasting a reference produces a badge expanded to the entry, answers, and comments when sent. Direct clipboard paste uses Copy's private snapshot even after edits/deletion; plain-text paste looks up the live reference (leaving missing entries literal). Context truncates at 24 KiB on a character boundary and labels that fact. Copy writes no store.
- Person's comments are dated replies, included in pasted/prepared context and read by judging agents.

## Chat lifecycle & implementation requests

- **Delete** removes no chat. **Create chat…** picks a model and saves a dormant chat with the full entry, explanations, and comments (opening reviewable; no provider started). Failed save returns to the entry; **Retry creation** reuses the same identity/model/base (unfinished creations retain **Retry creation**).
- Carried entries stay marked until their proposal reaches Merged or Landed, then retire; meanwhile they remain readable/commentable/deletable with **Open its chat**. **Release** returns any carried entry to the request list, including after archive/deletion without landing.
- An existing chat asked to implement an entry calls `implement_wishlist_entry` with entry ID and agreed plan, raising a durable person-only card (**Open in wishlist**, **Accept**, **Decline**; chat words answer neither). The entry also shows the request, with controls for the first requesting chat.
- **Accept** locks the record to that chat/plan and blocks further +1/-1; the host informs the agent whether it succeeded or another chat/deletion prevented it. Accepted conversation agreements supersede entry text. Person's words can authorize implementation while this card only decides the wishlist record. Only proposals submitted at/after the request retire it.

## Tool & contribution rules

- Authenticated `harness_wishlist` supports `list` (20-entry pages, `next_offset`), `read`, `add` (title, problem, improvement, concrete benefit), `endorse`, and `object` (existing ID, concrete reason); host supplies identity and timestamps. No VM grant required; agents cannot comment, delete, or create chats via this tool.
- A chat votes once despite retries/model changes (creators are initial supporters, not extra endorsements). Same normalized title reuses an entry, though agents should check semantic duplicates first.
- +1 and -1 stay separate counts. Object only to factual error or an already-existing capability (citing where); not encountering a problem is neither objection nor endorsement. Repeats are idempotent; contradiction refuses and requires telling the person. `chat_underway` blocks further answers. Read and answer the person's comments in the reason.
- Before contributing, read the [eligibility and contribution procedure](../wishlist.md), including its measured tree-check rule exception. Endorsements establish recurrence, not measured implementation value. Manager repair chats follow the same rules; older manager-owned repairs keep their operation identity and separate counts.

## Storage & consistency

- Store at `<git-common-dir>/seeddesk/mutator-harness-wishlist-v1/` (outside proposals), using atomic snapshots and a nonblocking kernel mutation lock. Separate provenance records only typed purpose, process identity, and timing. Preparation records retry intent before idempotent chat creation. Corrupt storage is reported, never treated as empty.
