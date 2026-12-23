# Apps

SeedDesk comes with its own apps, runs the Linux programs you already know,
and can install more apps and themes from Git repositories — including ones
you write yourself with the Mutator.

## The built-in apps

Still have that [picture of your shopping list](USING_SEEDDESK.md#screenshots-recording-and-screen-sharing)
on the clipboard? Skip straight to step 2. The same trick works for an
error message you can't select.

1. Press `Print` and [take a screenshot](USING_SEEDDESK.md#screenshots-recording-and-screen-sharing)
   of just the message.
2. Open **Notepad** and press `Ctrl+V`. **Text from Picture**
   recognises the lettering in the image automatically. You can edit
   the words it pastes. Make that "Buy oat milk". For an error message,
   check the result for stray zeroes that should be the letter O.
3. Need to show someone the picture too? Choose **Edit** on the screenshot
   notification to open **Paint**. If the notice has gone, find the
   picture under `Screenshots` in your Pictures folder. Crop out anything
   private and draw an arrow to the problem.

For spoken notes, turn on **Settings → Dictation** and hold `Super+H`
while you speak. After a [one-time download](FILES_AND_DEVICES.md#while-the-desktop-is-running)
it works offline. Notepad remembers your tabs between launches.

### A calculator with a view

Open **Calculator**, press `Esc` to clear the input line in case
something is left from last time, and type `sin(x)`. A blue wave appears as you
type. Drag the graph to follow it or turn the mouse wheel to zoom.
Try `sin(2*x)` at the same zoom and count the waves. Press `Enter`
to keep a line in the list. Close Calculator and open it again: the
list, the line you were typing and the graph come back where you left them.

![Calculator in Conversation Pit draws a blue wave for sin(x) and marks the places it crosses zero](images/calculator.png)

*Shown in [Conversation Pit](LOOK_AND_FEEL.md#the-themes-that-ship).*

### Closing time

Pasta tonight? Open **Stopwatch → Countdown**, click **10 min** to start a
timer and close the window. It still rings.
[Lock the screen](USING_SEEDDESK.md#locking-and-unlocking) while you stir,
and the countdown keeps ticking there.
**Task Manager** keeps measuring with its window closed too, and saves
the last few hours on disk, including the names of the busiest programs.
If the desktop slowed to a crawl a minute ago while you drained the pasta,
press `Ctrl+Shift+Esc`, open **Performance** and point at the spike in a
graph to see which programs were busy at that moment. Choose **3 h** to look
further back, and press the space bar to hold everything still while you read.

If the problem is a piece of hardware that won't work at all, try
**Hardware Inspector** to track down missing drivers and firmware (the
software that runs on devices themselves). For terminal commands, `Super+Q`
opens **SeedTerm**. Alongside **File Explorer**, **Camera** and
**Settings**, that's SeedDesk's built-in set.

## What all SeedDesk apps share

Once you've learnt your way around one SeedDesk app, try these keys
in another: `Ctrl+Shift+P` finds commands, `Ctrl+Shift+?` lists shortcuts
and `Alt+H` opens **Help**. There, **About Notepad…** (named after whichever
app you're in) shows the app's version and leads to its
[third-party notices](../THIRD_PARTY.md#reading-the-full-notices). Colours and fonts follow your
[theme](LOOK_AND_FEEL.md), and you can even use
[`Point at...`](MUTATOR.md#chats-and-models) to show the Mutator an exact
button and say "change *this*".

## Other Linux programs

SeedDesk has no app store of its own. Install programs the way you always do on
your distribution — its software manager or package tool, Flatpak or Snap —
and look for them in **Menu**. Some use SeedDesk's
[file and permission dialogs](FILES_AND_DEVICES.md#two-kinds-of-programs).
Others bring their own.

## Asking the Mutator for a new app

Want a dice roller for board game night? You don't need Git hosting first.
In the Mutator, [set up a provider](MUTATOR.md#before-your-first-chat) and
press **(+) New App**. Give it a **Title** and a **Description** — "a dice
roller for board game night, with a big shake button" — and leave
**Location** on its default, **SeedDesk**. Check the selected model, leave
**Interactive session** on so the agent can ask design questions before
coding, and press **Create app chat**.

SeedDesk prepares a detailed technical opening message containing your
title, location and request. Skim it and
[press `Enter` in the empty box](MUTATOR.md#sending-your-first-message) to
begin. When the checks pass, [review the changes and start the preview](MUTATOR.md#meet-the-cat).
Open **Menu**, launch your dice roller and give it a shake. Like
the result? [Approve it while the preview is running](MUTATOR.md#keep-it-or-leave-it).

## Asset repositories

Suppose you want to share that dice roller with a friend — or install one
they wrote — without trading all your other SeedDesk changes. That's what
an **asset repository** is for: a separate Git repository holding SeedDesk
apps, themes or both.

In **Settings → Asset Repositories**, add the address your friend gave
you, say `https://git.example.org/sam/games.git`. Open the Mutator
(`Super+A`) and leave it open. It runs the updater, even if you've never
started an AI chat. Return to Settings to see what's available.

Each app or theme lives in its own folder with a small description file
saying what it is and what access it wants. When adding a repository, pick
your trust level:

- **External repository** (default for someone else's work): SeedDesk
  checks for new versions and waits for you. Settings lists what each app
  asks for and what changed since your last approval. **Approve and install**
  covers that whole version of the repository, so check every app and theme
  first; the build runs offline.
- **My development repository** (for your own work): SeedDesk automatically
  builds and installs updates, and Mutator chats can edit its apps and offer
  previews just like SeedDesk itself.

By default a repository app runs in a **sandbox** with its own data folder,
the files you open for it, and only its declared abilities (such as network
access or audio recording; any app may play sound). Before a sandboxed app or
Flatpak receives SeedDesk's own folders or files, SeedDesk asks you plainly,
and **Always allow** answers can be forgotten in **Settings → Access to
SeedDesk's files**. The sandbox does not
cap CPU, memory or disk use. An app without network access cannot open links
or hand files to other programs, but what you save or copy from it can still
carry its data. Watch for a **full access** request, which
runs outside the sandbox — if a dice roller asks to read all your files,
ask why before approving.

Installed repository apps appear in **Menu → My Apps**. If a new version
fails to build, the last working one stays. Themes need no building
([themes from asset repositories](LOOK_AND_FEEL.md#themes-from-asset-repositories)).

### Keeping your own app in a separate repository

Sam would like a copy of your dice roller. Before you send it, agree
on a home for it. You'll need a Git server you can write to and Sam
can read from.

1. Create an empty repository called `board-games` on that server.
   In **Settings → Asset Repositories**, add its address as **My
   development repository**.
2. Check [what automatic pushes will send](MUTATOR.md#sharing-your-changes)
   before turning them on. You can leave SeedDesk's own destination
   pointing at the official project. If you're happy with **all** the
   destinations, enable **Push landed work to origin** now.
3. Ask a new chat, "Move my dice roller from SeedDesk into board-games.
   Keep my other changes here." Review, try and approve the move.
   Once it lands, check the server for the app's folder.
4. Sam adds that same address as an **External repository**, reviews it
   and chooses **Approve and install**. Once the build finishes, Sam
   can roll the first die from **Menu → My Apps**.

For your next game, select `board-games` under **Location** when you
choose **(+) New App**. That saves you the move.

<details>
<summary>Can I keep a collection just on my computer?</summary>

Yes. Create an empty Git repository with a terminal command.

```sh
git init --bare "$HOME/board-games.git"
```

Use the path it prints in place of the server address in step 1.
SeedDesk works on a separate copy in a hidden folder,
`~/.local/share/seeddesk/app-repositories/board-games`. With automatic
pushes off, the empty repository can stay empty and your game lives only in
that copy, so make sure your backups include it. The
[Mutator's Backup tab](MUTATOR.md#making-room-for-another-chat) saves
the conversation about the game, but the code lives in the repository.

</details>

---

**Next** · [The Mutator](MUTATOR.md) — changing all of this by asking.
