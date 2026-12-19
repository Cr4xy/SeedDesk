# How SeedDesk is built

You're halfway through a film. You try a new version of the desktop.
The bar changes under the player, the film carries on and you catch
the punchline. A lot has to go right for you to notice so little.

## The big idea

A Linux program using **Wayland** sends the contents of its windows to
a program called a **compositor**. The compositor puts all those windows
together into the picture you see. If it quits, the programs can lose
their connection to the screen.

SeedDesk splits that job in two. The **broker** keeps the connections,
controls the screens and reads your keyboard and mouse. The **desktop
generation** — each fresh version of the desktop rules — decides where
windows belong and what the bar, menus and lock screen should look like.
Replace the generation and the video player is still talking to the very
same broker.

![Before and after a preview, the same video player stays connected to the same broker while the bar moves from the bottom to the left.](images/desktop-parts.svg)

Older applications speak X11, the system that preceded Wayland.
**Xwayland** translates for them, so an old video player can share
the screen with a new one.

Take the shadow under a menu. The generation decides where the menu
goes and what kind of shadow it casts. A **renderer** works out how dark
each pixel should be so the shadow fades away at the edges. The broker
can do the drawing itself or hand it to a separate program. That lets you try new drawing code halfway
through the film while the broker keeps hold of the screen.

## Follow one key press

Press `Super+E`. File Explorer opens. In the time it takes for the
window to appear, the broker has already asked the generation for two
decisions. What do these keys mean? Where should this window go?

```mermaid
sequenceDiagram
    participant You
    participant Broker
    participant Generation as Desktop generation
    participant Files as File Explorer
    You->>Broker: Super + E
    Broker->>Generation: Which action goes with these keys?
    Generation->>Broker: Launch File Explorer
    Broker->>Files: Start
    Files->>Broker: Here's my window
    Broker->>Generation: Where does it go?
    Generation->>Broker: On this screen, at this size
    Broker->>You: Show the window
```

Now imagine changing the shortcut so it opens your Pictures folder.
Which part needs to change? The broker already knows how to read the
keys and start a program. Only the decision in the middle is new.
That's why so many changes fit in a fresh generation.

When you try that change, the broker gives the new generation a picture
of the desktop, including your open windows, their screens and which one
has the keyboard. The new generation takes over. File Explorer is still
open. The next `Super+E` can do something different.

## What if the new code breaks?

Suppose the new layout puts File Explorer on two screens at once and
loses your video player. The generation proposes a layout, but the broker
checks it against the windows it actually has. It can reject a plan that
duplicates a window, invents one or loses one.

If the new generation fails before it takes over, the old one keeps
running. If the active one stops answering, the broker tries to start a
replacement after about ten seconds. Some typing may arrive late or go
missing. If replacements keep failing, the broker stops trying. Your
programs stay open, and `Super+W` reloads the desktop by hand. The lock
screen stays locked throughout.

This is also why the broker keeps a few
[shortcuts of its own](USING_SEEDDESK.md#keyboard-shortcuts). A desktop
that's stopped listening to your keyboard can't be responsible for the
key you press to recover it.

## From a change to your screen

The answer to "Can I try this live?" depends on which program would
have to give up its job.

- **Move the clock.** The generation can hand over everything it needs
  to its successor. The running broker first checks that it understands
  the new generation's messages.
- **Change how a shadow is drawn.** If the change fits in the
  renderer, you can try it live too. The broker gets the new renderer
  ready to draw your open windows before handing it the next frame.
- **Change a tool in Paint.** A running copy of Paint may be halfway
  through a brush stroke. You choose when to close it and start a fresh
  instance with the new tool.
- **Change how the broker talks to your graphics card.** It's the
  broker itself that would have to let go of the screen, which takes a
  session restart.
- **Change the background services.** The launcher that starts the desktop,
  the [Merge Manager](MUTATOR.md#how-a-change-becomes-permanent) that
  combines approved changes, and the [Test Worker Pool](TESTING.md#sharing-the-computer)
  that shares the computer between jobs also wait for a restart.

The [Mutator guide](MUTATOR.md#trying-a-change) explains the buttons
you'll see in each case.

## Who runs as what

Before the first window appears, a system helper prepares your login
and starts a supervisor under your account. The supervisor starts the
broker and can start it again after a crash. The broker starts the
desktop generation and your applications.

<details>
<summary>Which one am I looking at in Task Manager?</summary>

Switch Task Manager's process list to **Tree** and find `seeddesk`, the
broker. Just above it sits `seeddesk-session`, the supervisor. If you
started SeedDesk from a terminal on another desktop, you'll also see
`seeddesk-spawner`, the system helper, above `seeddesk-session`. Side by
side under the broker you'll find `seeddesk-desktop` (the generation)
and, normally, `seeddesk-renderer`, the program that does the drawing.

</details>

**The desktop, the Mutator and the code they build run as you.** Some
jobs need administrator rights, called *root* on Linux. For example,
Task Manager can show you how much network traffic each app generates.
A small system service does the counting. Task Manager can ask for those
figures without getting the power to run arbitrary commands as root.

You can see the division in the source tree. The code that needs those
rights lives in [`root/`](../root/). The top-level [Makefile](../Makefile)
directs administrator commands there. The two sides talk by sending
messages, so a review of the privileged side has a clear starting point.

## Why a chat survives its window

Close the Mutator while the agent is drawing the
[sleeping cat](MUTATOR.md#your-first-change). By the time you
open it again, there may be a new version to try. Each active chat has
its own program that talks to the AI provider and keeps a record of the
work. A new window can find that program and pick up the conversation.
Even if the window crashes, the agent can keep working.

That's a useful question to ask when designing a change of your own.
If this window disappeared right now, what would you want to keep?

---

**Next** · [Developing SeedDesk](DEVELOPING.md)
