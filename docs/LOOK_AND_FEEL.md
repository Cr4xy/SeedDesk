# Look and feel

SeedDesk starts in **Original**, a quiet, dark theme. In **Settings →
Appearance**, choose **Paper** and press **Apply**. Now open Calculator.
Watch it unroll like a sheet of paper. Press `Esc` to clear the input line in
case something is left from last time, type `3*cos(x)` to give it something to draw, then close
the window.

| A sheet of graph paper | A moment after you close it |
| --- | --- |
| [![Calculator showing a curve on a grid in Paper](images/paper-window.png)](images/paper-window.png) | [![The same window burning away from the top right, flames standing on its charred edge](images/paper-closing.png)](images/paper-closing.png) |

[Watch the paper burn in slow motion](images/paper.gif) (animated GIF,
1.3 MB). You might find yourself opening Calculator again just to close it.
If you'd rather skip the flames, [reduce motion](#readability-and-accessibility).

## Choosing a look

Open **Settings → Appearance** to pick a theme, an accent colour (listed as
**Primary color**), text size,
fonts, and the pictures behind the desktop and the lock screen (or right-click
the empty desktop and choose **Change background**). Settings shows you the
result before you apply it.

Your accent colour tints selections, focus rings and highlights. If it would be
hard to read under the current theme, SeedDesk uses a readable shade of it
instead. Of the themes that ship, only Original follows your accent
colour. Paper, Sci-Fi and Conversation Pit keep their own.
SeedDesk keeps its own copy of the pictures you choose, so you can delete or
move the originals.

## The themes that ship

Here's what you see when you click **Menu** in each theme. Open a
picture to see the lettering up close.

| Original | Paper |
| --- | --- |
| [![Dark green menu on a charcoal desktop](images/theme-original.png)](images/theme-original.png) | [![Ink-blue selection on textured paper](images/theme-paper.png)](images/theme-paper.png) |
| **Sci-Fi** | **Conversation Pit** |
| [![A glowing cyan menu against a star field](images/theme-sci-fi.png)](images/theme-sci-fi.png) | [![A rounded cream menu and pools of golden light](images/theme-conversation-pit.png)](images/theme-conversation-pit.png) |

For cyan lettering, cut-off corners and the flicker of an old tube
monitor, try **Sci-Fi**. For a seventies living room, there's
**Conversation Pit**. Think cream, walnut and burnt orange, windows that
bounce, electric piano and the crackle of vinyl. Paper and Conversation Pit
also follow the clock, and their colours shift through dawn, dusk and night.
Paper warms toward lamplight in the evening, and Conversation Pit glows
violet at night.

If you love the look and could do without the soundtrack, turn off
**Event sounds** in **Settings → Sound**. That silences
[Stopwatch](APPS.md#closing-time) alarms too. Stopwatch still sends a
notification when a countdown ends. **Background sounds** and
**Typing sounds** start out off. To return to the quiet desktop, choose
**Original** in Appearance and press **Apply**.

## Readability and accessibility

In **Sci-Fi**, fine lines run across the screen like the rows on
an old TV. Press **`Ctrl+Alt+Shift+E`** to clear those lines
for the rest of the session. This key works even if the desktop stops
responding.

For lasting changes, open **Settings → Accessibility**. These choices
apply to every theme.

- **Reduce motion** makes menus, windows and notifications appear at once,
  keeps a waiting window's button from flashing and holds moving screen
  effects and backgrounds still. Calm static textures such as Paper's stay
  visible.
- Turn **Screen effects** off to lose scan lines, the bright trail behind
  the pointer and flourishes like notifications typing themselves.
- **High contrast** makes text and edges stand out and keeps Paper and
  Conversation Pit in their daytime colours.

A theme can bring its [own drawing program](#making-your-own-theme). It
starts out off and draws only after you allow it in **Settings → Asset
Repositories**. Don't count on Reduce motion or Screen effects to stop it:
take that permission back or turn on High contrast.

SeedDesk checks the colour combinations in its built-in themes against
[WCAG contrast guidelines](https://www.w3.org/WAI/standards-guidelines/wcag/).
Every theme has to pass the high-contrast checks. Other programs still
draw their own windows.

If you're sensitive to flashing, use **Reduce motion**, turn off
**Screen effects** and leave themes' own drawing programs off before
exploring. SeedDesk limits its own repeated
flashes to three per second. Click effects, animations and custom
drawing can still change faster than that.

## Other programs

Your browser may pick up the new colours while your favourite editor
keeps its old look. Apps can ask the desktop for your preferences through
a [portal](FILES_AND_DEVICES.md#two-kinds-of-programs), including light or
dark mode, accent colour, high contrast and reduced motion. What they do
with those answers is up to them.

## Making your own theme

Try giving the [Mutator](MUTATOR.md) a scene and one thing to leave alone.

> Make me a theme like an eighties arcade after closing time. Keep the
> neon signs, skip the flicker and let me hear the coin drop when I log in.

Ask to see pictures before you decide. Once you've
[loaded the change](MUTATOR.md#how-a-change-becomes-permanent), select
the new theme in Appearance. You can always switch back to Original.

A theme is a small description of colours, controls, fonts, sounds and
effects — plus optional pictures and a tiny sandboxed program that draws
custom shapes or textures (you can peek at the
[built-in themes](../crates/seeddesk-appearance/themes/) if you're
curious). Because that drawing program runs in a
[sandbox](FILES_AND_DEVICES.md#two-kinds-of-programs), it can't touch your
personal files.

## Themes from asset repositories

[Asset repositories](APPS.md#asset-repositories) can carry themes as well as
apps. SeedDesk installs them without building anything and holds them to the
same high-contrast and flashing rules. A theme can ask for extra access, such
as running its own drawing program, drawing its own pictures over your windows
or reading what's on the screen. You allow each kind separately in
**Settings → Asset Repositories**, and every one starts out off. A program
from an outside repository also needs your approval of the exact version that
contains it. If something goes wrong with a theme, you fall back to Original
and SeedDesk tells you.

---

**Next** · [Apps](APPS.md) — what comes in the box, and how to get more.
