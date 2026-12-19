# SeedDesk

SeedDesk is a Linux desktop you can change by asking. You know that moment
when you open Settings, look for a switch and discover nobody thought to put
it there? In SeedDesk you can ask for the switch.

> [!CAUTION]
> **SeedDesk is alpha software.** A crash can take all your open programs
> with it. You could lose data, run into security holes or find that an
> update can no longer read your settings. **Back up your files and use a
> computer you can afford to reinstall.**

## What is SeedDesk?

The part of Linux that launches your apps, arranges your windows and
locks your screen when you walk away is called a **desktop environment**.
SeedDesk is one, like GNOME or KDE Plasma. You install it alongside the
desktop you already have and choose which to use when you log in. You can
bring your usual programs with you, from Firefox to Steam.

Say you keep missing messages because you forget to switch off
[Do Not Disturb](docs/USING_SEEDDESK.md#notifications). Open the
**Mutator**, SeedDesk's built-in chat window, and ask for a reminder.

> When Do Not Disturb is on, draw a small sleeping cat beside the clock on
> the bar. When I switch it off, the cat should disappear.

An AI coding assistant (an **agent**) reads the code that draws the bar,
changes a private copy and runs automated tests. You can try the result
right on your desktop, with your programs still open.

[![The Mutator in the Sci-Fi theme. The chat asks for a sleeping cat and the preview shows a ginger cat just to the left of the clock.](docs/images/desktop.png)](docs/images/desktop.png)

*This is a preview. The [Sci-Fi theme](docs/LOOK_AND_FEEL.md#the-themes-that-ship)
comes with SeedDesk. The cat was our idea. Here's a closer look in the
Original theme.*

![The bell is crossed out. Between the display icon and the time, a ginger cat is fast asleep.](docs/images/mutator-cat-closeup.png)

Now turn Do Not Disturb off. You asked her to disappear. Would you
rather she stretched and yawned? That's a perfectly good second request.

The cat is only a start. You can ask for a whole new app, design a theme
that looks like an eighties arcade, or spend an evening getting one button
just right. If that last bit sounds like fun, you're in good company:
SeedDesk itself is built from inside that chat window.

Your installation keeps its own copy of the source code. Personal
changes like the cat are saved there, and SeedDesk never sends them to
the [official project](https://github.com/SeedDesk/SeedDesk). [Taking project updates](docs/INSTALLING.md#keeping-it-up-to-date)
alongside your changes takes a little more work, because SeedDesk has to
combine the two and test the result.

[Walk through your first change](docs/MUTATOR.md) or
[install SeedDesk](docs/INSTALLING.md).

## The AI part, honestly

You can use the desktop without AI. To change it by chatting, you
[connect an AI provider](docs/MUTATOR.md#before-your-first-chat) (such as
OpenAI, Anthropic or Google). The provider receives your messages and
whatever context the agent sends, including code and file contents. Keep
private material out of its reach.
[What else connects to the internet?](docs/FILES_AND_DEVICES.md#network-activity-seeddesk-performs)

**You pay through your own account.** SeedDesk sets no spending limit.
A chat can keep working after you close the window, and a failed test while
combining changes can start an [automatic repair chat](docs/MUTATOR.md#automatic-repair-chats)
on another enabled provider. Check your providers' spending controls before
you start, and [see a worked cost example](docs/MUTATOR.md#how-much-could-a-chat-cost).

**Only use agents you trust with your account.** Read
[what the Mutator can and cannot protect](docs/MUTATOR.md#safety-and-trust)
before your first chat.

## How it can change itself without closing your windows

Imagine replacing the bar while you watch a film. One part of SeedDesk,
the **broker**, keeps the video player connected to your screen. Another
decides what goes on the bar. SeedDesk can swap that part for a new version,
called a **desktop generation**, while the film plays on.
[Follow a key press through both parts](docs/ARCHITECTURE.md) to see how
that works and why some changes still need a restart.

## What you need

| Requirement | What to plan for |
| --- | --- |
| **Linux system** | **Linux Mint 22.3** (recommended and supported). See [supported hosts](docs/INSTALLING.md#supported-hosts) for Ubuntu, Fedora or Arch. |
| **Processor & graphics** | A 64-bit Intel or AMD CPU and graphics that let Linux [control your screen](docs/INSTALLING.md#can-linux-see-my-screen). |
| **Memory (RAM)** | Plan on at least **16 GiB**. We recommend **32 GiB** for building and testing. |
| **Disk space** | Allow **80 GiB free** on one partition to get started. That's tight for chats. [The Mutator can already show a red warning](docs/MUTATOR.md#making-room-for-another-chat) at that size. |
| **For the Mutator** | An AI account for coding by chat. The cat's tests and the built-in way to combine official updates with your changes need [KVM](docs/INSTALLING.md#can-i-run-the-virtual-machine-tests). |

## Where to read next

**For a first evening**, read [Installing SeedDesk](docs/INSTALLING.md),
take the [desktop tour](docs/USING_SEEDDESK.md), then try
[the Mutator](docs/MUTATOR.md). The rest can wait.

| I want to… | Start here |
| --- | --- |
| Open a USB drive or connect to a shared folder | [Files and devices](docs/FILES_AND_DEVICES.md) |
| Know what goes online, even when I'm away | [Network activity](docs/FILES_AND_DEVICES.md#network-activity-seeddesk-performs) |
| Try a theme or turn off motion | [Look and feel](docs/LOOK_AND_FEEL.md) |
| Find an app or make my own | [Apps](docs/APPS.md) |
| See what keeps my windows alive | [How SeedDesk is built](docs/ARCHITECTURE.md) |
| Work on the code myself | [Developing SeedDesk](docs/DEVELOPING.md) |
| Find out why a change is waiting | [Testing SeedDesk](docs/TESTING.md#sharing-the-computer) |
| Get help with a problem | [Report a bug](SUPPORT.md) or [report a security issue privately](SECURITY.md) |
| Send a change to the project | [Contributing](CONTRIBUTING.md) |

## A few words you will meet

| Word | Meaning |
| --- | --- |
| **Wayland**, **X11** | Two ways Linux programs put windows on the screen. SeedDesk speaks Wayland and runs older X11 programs through a translator. |
| **Flatpak**, **Snap** | Ways to install Linux programs with controls over what they can access. |
| **Sandbox** | Limits on what a program can reach, such as your files or the network. SeedDesk uses sandboxes for [external apps](docs/FILES_AND_DEVICES.md#two-kinds-of-programs) and to keep [Mutator chats](docs/MUTATOR.md#safety-and-trust) from causing damage by accident. |
| **Home folder**, `~` | Your personal folder on Linux, such as `/home/alex`. In commands and paths, `~` is short for it. |
| **Git**, **repository**, **remote** | Git tracks a project's files and history inside a repository. A **remote** (usually named `origin`) is another copy of it, such as on GitHub. |
| **Commit**, **branch**, **merge** | A commit saves one step in that history. A branch lets you work separately. A merge brings two lines of work together. |
| **Main copy**, **worktree** | Your [main copy](docs/INSTALLING.md#first-installation) holds the changes you keep. A chat opens a [private working folder](docs/MUTATOR.md#your-copy-and-the-agents-copies), or worktree, when it needs to edit code. |
| **Gate** | The [automated checks](docs/TESTING.md#make-check-the-gate) a change has to pass before the Mutator offers it to you. |
| **Preview**, **land**, **publish** | Try a change on screen, save it in your main copy, then make it the version your desktop loads next. [See when to reload your desktop](docs/MUTATOR.md#how-a-change-becomes-permanent). |
| **Merge Manager** | The background queue that combines approved changes, runs checks on them and saves them to your main copy. You can [watch it work](docs/MUTATOR.md#how-a-change-becomes-permanent). |
| **Asset repository** | A [collection of extra apps or themes](docs/APPS.md#asset-repositories) that you can add to SeedDesk. |

## License

SeedDesk's own code, documentation, protocols and original assets are under the
[MIT License](LICENSE). Third-party material keeps its own terms. See
[Third-party licenses](THIRD_PARTY.md).

Codex, Claude, Gemini and the other product and model names mentioned
are trademarks of their respective owners. SeedDesk is an independent project
with no affiliation with or endorsement by OpenAI, Anthropic or Google.
