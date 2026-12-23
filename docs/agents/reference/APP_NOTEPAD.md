# Notepad windows

- An ordinary launch restores persistent tabs. `--owner=LABEL` opens a temporary window for that owner (any string, including an empty string); later launches with the same owner open there, and different owners get separate windows.
- Owner windows are read-only viewers whose tabs, recent files, and preferences stay in memory and are discarded on close or restart. Copy, Find, printing, and navigation remain available; editing, New, Open, Save, and Save as are absent. Closing the last tab closes that window and no other once items already handed to it have opened; an unopenable item keeps the window open to say why, and a window started without an item stays open (an ordinary window gets a new scratch note in place of its last tab). Owner windows never open the ordinary Notepad store or take ordinary file-open activation requests; captured comparisons without an owner use the same read-only viewer behavior.
- An ordinary window saved to start automatically (`startup_state.rs`) keeps its shown files in tab order, which tab is in front, and each caret byte offset as `{"v":1,"files":[{"path":"/abs/path","caret":120}],"front":0}` (non-UTF-8 paths are kept as byte arrays, matching the store; Notepad's own notes, text, and unsaved edits are never kept and are restored by the store as at any start; trailing files are left out past 3072 bytes, the one in front last). Starting again opens existing files as a drop does, puts the saved one in front, and moves each caret the person has not moved yet; anything missing or malformed is skipped without a message. Temporary windows keep nothing.
- `--diff-stdin` reads one JSON payload from standard input:
  - A captured comparison (`{"path":"src/example.rs","against":"Against main","diff":"@@ -1 +1 @@\n-old\n+new\n"}`) opens as one read-only tab in Notepad's comparison view with hunk headers and patch metadata visible and line numbers referring to the source ranges. It uses temporary storage even without an owner; `--owner=Mutator` groups Mutator's changes in its own temporary window.
  - Captured text (`{"name":"example.rs","subtitle":"/work/src/example.rs","text":"fn main() {}\n","line":1}`) opens as an ordinary tab nothing can be typed into, saved, or reloaded; `name` titles the tab and chooses its highlighting, and the optional 1-based `line` is selected and scrolled to.
- Mutator launches the registered Notepad through the desktop's application command service, and its short-lived delivery helper carries captured bytes over a runtime socket. Followed text source links, retained messages, and frozen diagnostics open read-only in the `Mutator` window this way; Changes diffs use the paged handoff below.
- In the `Mutator` window, `Escape` closes the active Changes comparison tab (Find, dialogs, tab dragging, and keyboard adjustment of the divider take `Escape` first; other tabs, including inline repair comparisons and captured text, keep their usual `Escape` behavior). Opening a Changes comparison in the `Mutator` window starts it maximized and switches an already-open `Mutator` window into maximized mode; other items leave its maximization state unchanged.
- SeedDesk declares `app/seeddesk-notepad` as a cooperation subtree shared across otherwise private launch runtimes. Both comparison deliveries and per-owner rendezvous sockets live there, while the rest of each launch's runtime stays private. Ordinary captured text stays in memory; paged comparisons own their temporary capture descriptor until the tab closes.

## Find and Replace

- The search bar is the shared `find_bar` with its Replace row (`offering_replace`), which folds onto more rows in a narrow window. `search.rs` asks its questions. Text up to 64 KiB is searched before the key is answered; longer text goes as a copy to one worker per open bar, which wakes the window through `App::wake`. An answer is used only if the tab, document version, side (text, left side of a comparison, or words of a rendered page), selection limit, query and options are all still the ones asked about; a newer question calls the running search off, and only one runs at a time.
- While a search runs, old matches are gone and the bar reads "Searching…". Stepping and Replace pressed meanwhile are carried out in order on the fresh answer, unless the person has moved the caret since.
- In a comparison, Find searches the side that has the keyboard, the read-only left side included.
- **Ctrl+H** (Replace in this file) opens the Replace row, also with nothing to find yet. **Enter** in its box or **Replace** replaces the selected match and goes on to the next; a match the caret has left is shown first instead. **Replace all** (also **Ctrl+Alt+Enter** from either box) runs on the `tools.rs` worker. Each is one Undo. **Tab** and **Shift+Tab** move between the boxes, and both keep their text while the window is open.
- **Replace in selection** limits finding and replacing to what was selected, shown by the lit **In selection** button. `Document::kept_range` moves that part with every edit, Undo included. If its text is replaced together with text around it, or the file is reloaded, nothing matches until the limit is lifted: it never silently becomes the whole file.
- Replace is unavailable in viewers, captured comparisons, rendered Markdown, unreadable or damaged notes, and on the left side of a comparison.

## Reload and comparing text

- **Ctrl+R** reads the file again on a worker. Replacing unsaved edits is one Undo step that also restores the carets, line endings and encoding. Only when there is not enough free memory to keep the edits for Undo does it ask first (Cancel, Compare, or reload without a way back); edits made while the question stands need a new answer.
- In a text comparison, **F7** and **Shift+F7** go to the next and previous change, coming round at either end, and the status line says which of how many it is.

## Large files

Notepad has no fixed file size. Opening a file (including Reload, a comparison, and tabs restored at start), Show differences, turning word wrap on, and Render are refused—with a sentence naming what they needed and what was free—only when the memory the kernel reports as available cannot hold what that step builds: the text, its line index, the layout of the long lines one window holds, the wrap index, the rendered page, or the comparison (`editor::layout_bytes`, `wrap::index_bytes`, `markdown::page_bytes`, `document::document_bytes`). Nothing is checked after those steps: what typing, pasting, or Replace builds later is not refused, and a long printable-ASCII line drawn in pieces is laid out whole once a tab or a non-ASCII character is typed into it. The store never writes a tab's copy or a comparison snapshot the disk cannot hold; such a tab stays without crash protection until space is free.

## Paged Changes comparisons

- Changes requests carry `path`, `against`, and `diff_socket` (relative to `app/seeddesk-notepad`) instead of `diff`. The worker streams Git output into one unnamed file on the worktree filesystem, in commit review order, without concatenating history. Beside it, the worker writes the same comparison with `--unified=100000000` (same sections in the same order, each one hunk holding both complete versions). The one-use socket transfers the shown capture's read-only descriptor, then the whole-file capture's, each with close-on-exec through the shared safe descriptor helper. A reader taking only the first closes the connection, and a sender with no whole-file capture closes it after the first; either way the comparison still opens without more context offered. Notepad checks regular-file and read access before preparing its first page, and indexes the whole-file capture's sections (byte range, line counts, heading line before each) in one sequential read.
- Notepad retains one displayed part, reading at most 128 KiB per preparation on a worker. Newlines and UTF-8 boundaries define parts; a longer source line continues in the next part with the same source line number and an explicit continuation caption. Previous part and Next part navigate every byte, with the caption naming remaining content or the end; Find, Copy, and Print operate on the displayed part. Loading and failures leave the current part visible, and navigation controls retry the same frozen capture after a read failure. The index remembers byte offsets and hunk state, not earlier page text.
- With the whole-file capture, each hunk header with unchanged lines above it and a note line after a file's last hunk open the gap they stand for: the right-side gutter mark shows 20 more lines at each end (**Shift** shows all of the gap), and **Show more lines**, **Show the whole file**, and **Open this version** act on the caret's line. Showing more rewrites the displayed part's patch text on a worker as Git would with more context from the section's version after the change (hunks whose gap closes become one), and the part keeps that text when moving to another part and back. The k-th `diff --git` of the shown capture pairs with the k-th section of the whole-file capture; a section that is not a single hunk or is larger than 64 MiB is not offered. **Open this version** opens the section's version after the change (before it, from the left side) as a read-only tab at the caret's line, named by the commit or change heading that preceded the section.
- There is no total content limit; temporary disk use scales with the captured diff (about twice over with the whole-file capture), and real allocation/I/O failures remain errors. Once delivered, the file outlives Mutator exit without a page server. Closing the tab abandons its pending read and releases its descriptor so the kernel removes the unnamed file when its last reader finishes. An undelivered capture closes after its handoff watchdog.

## Comparing pictures

For a binary image in Changes, Mutator keeps the ordinary Git patch as the
first descriptor. It sends the image pairs in the second. The eight bytes
`SDPIC001` precede a sequence of records, each holding a UTF-8 heading,
the old file and the new file, in that order. Each field starts with its
byte length as a little-endian u64. The largest u64 marks an absent side.
Git's full object ids identify committed versions. The worker copies a
worktree version while capturing the comparison. The tab keeps the descriptor
and decodes only the selected pair. Previous part and Next part step through
the records. The ordinary text comparison remains available as a fallback
when Git supplies text hunks or the image capture cannot be made.

File Explorer passes `--compare-images=` followed by a URI list of exactly
two local files in one command argument. This opens its own temporary viewer.
The shared decoder reads PNG, JPEG, BMP, GIF, WebP and ICO. The comparison
uses one still image from each file, including the first frame of an animation.

Both pictures share the origin, scale and pan. Side by side, Wipe and Blend
show their original colours over a selectable background. Difference dims
matching pixels and marks changes pink, additions green and removals orange.
A missing pixel differs even from a transparent pixel. For overlapping pixels
the largest absolute difference of the four RGBA channels must exceed the
tolerance, initially zero. The percentage uses the union of the two images.
F7 and Shift+F7 fit successive eight-connected regions. The wheel zooms,
dragging pans, 0 shows actual pixels and 9 fits the pictures. Space shows
the earlier version while held and the later one on release. The readout
under the pointer uses zero-based coordinates and `#RRGGBBAA`.

## Syntax highlighting

The status line names what a tab is read as. Pressing it, or **Choose syntax…**, lists every syntax; the choice belongs to the open tab, decides its colours and line comments and whether Markdown can be rendered, and **Automatic** takes it back. Without a choice, `highlight.rs` picks a tab's kind from its file name, then a `#!` line when the name does not say, then the first telling line for `.conf` and `.rules` formats (`.txt` is always plain). JSON, Rust, and Python have dedicated readers in `highlight.rs`; `reel.rs` reads Reel (the language of Video Editor's films, named by an exception the maintainer made). `css.rs` reads CSS and SCSS. `grammar.rs` holds one table per other language (TypeScript, Go and SQL among them) and the single-pass scanner that reads them all, with small readers beside it for XML/HTML, Makefiles, Markdown source, and patches; a new language is normally one `Syntax` variant, its names, and one table. Speed comes before completeness: every reader takes one pass over its line, never reads another, and passes open state to the next line only through `Carry`.
