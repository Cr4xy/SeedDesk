# Installing SeedDesk

You can try SeedDesk without saying goodbye to your current desktop.
Start it from there and Linux switches you to a separate screen. Your
old desktop will be right where you left it when you log out of SeedDesk.

The installation does make [changes to your system](#what-seeddesk-installs-on-the-host).
Use a spare computer and back up your files first. Allow an hour or more
for the first build, when your computer turns the source code into
programs you can run. Check [space and hardware](../README.md#what-you-need)
before you start.

## Supported hosts

The *host* is the Linux system you're installing SeedDesk on. If you
have a choice, use **Linux Mint 22.3**. It's the one system the project
supports and uses day to day.

If you're on another version of Linux, check both columns. You can
sometimes run the desktop even when SeedDesk can't run the [tests](TESTING.md#two-kinds-of-tests)
it needs before adding a Mutator change to your copy.

| Linux system | Trying the desktop | Testing Mutator changes |
| --- | --- | --- |
| **Mint 22.3** | Supported | Yes |
| Other Mint 22 releases and Ubuntu 24.04 | Installer accepts them | Yes |
| Fedora 44 Workstation | Yes, tried in virtual machines only | Yes |
| Arch Linux | Installation, reboot and removal have worked | Experimental |
| Other versions of Mint, Ubuntu or Fedora | May install | No |
| Zorin OS, Pop!_OS and other distributions | Installer stops | No |

### Can Linux see my screen?

SeedDesk needs a graphics driver that lets Linux set the screen resolution
directly, called **kernel mode setting** (KMS). Built-in laptop graphics
usually support it alongside dedicated cards. Open a terminal to check:

```sh
grep -l '^connected$' /sys/class/drm/card*-*/status
```

One path per connected screen is a good sign. If you get no paths or
"No such file", check that a screen is connected and your graphics driver
is loaded. At launch SeedDesk also checks that it has permission to open
the graphics device.

### Can I run the virtual machine tests?

You can [install SeedDesk](#first-installation), use the desktop and chat
without **KVM**. It's the Linux feature that lets a test boot another
computer inside yours. That gives SeedDesk a fresh desktop to experiment
with while you carry on using your own.

Which changes need it? That depends on the files the agent edits.
The [sleeping cat](MUTATOR.md#your-first-change) changes the bar, so a
test starts a whole Linux session to check it. If no computer running
your tests has KVM, the check can't finish and you won't get a preview.
[Combining an official update with your own changes](#keeping-it-up-to-date)
needs KVM on **this** computer.

Check access as your ordinary user.

```sh
if [ -r /dev/kvm ] && [ -w /dev/kvm ]; then
    echo "You have access to KVM"
else
    ls -l /dev/kvm
fi
```

**No such file?** Look for the virtualization switch in your computer's
firmware settings. It may be called Intel VT-x or AMD-V.

**A line with `root kvm`?** Run `id -nG` to list your groups. If `kvm`
is missing, ask the computer's administrator to add your account to
that group. If you administer the machine yourself, run
`sudo usermod -aG kvm "$USER"`. Sign out of all sessions, sign back in and check again.

## First installation

Open a terminal on your current desktop. Start in your
[home folder](../README.md#a-few-words-you-will-meet) (`~`) on a local disk. Stick to letters, digits, `/`, `_`, `-` and `.` throughout
the path and avoid spaces.

**1. Get the tools.** Run only the line for your system. `sudo` asks for
administrator rights to install packages.

| System | Command |
| --- | --- |
| Mint or Ubuntu | `sudo apt update && sudo apt install git make` |
| Fedora | `sudo dnf install git make` |
| Arch | `sudo pacman -Syu --needed git make python` |

**2. Get the code.** Git downloads a copy of the project with its history,
called a *clone*. SeedDesk needs that history to combine future updates
with your work. A downloaded zip file won't do.

```sh
cd ~
git clone https://github.com/SeedDesk/SeedDesk.git SeedDesk
cd SeedDesk
```

This folder is your **main copy** of SeedDesk. It's where updates and
changes you approve in the Mutator come together. Leave it in place
and run the `make` commands in this guide from here. In a new terminal,
`cd ~/SeedDesk` brings you back.

**3. Install and launch.** Read [what setup will change](#what-seeddesk-installs-on-the-host)
before giving it administrator rights. Then run

```sh
sudo make run-fast
```

Once the system work is done, setup normally hands the rest of the job
back to your ordinary account and starts building SeedDesk. The "fast"
in `run-fast` means you skip the tests that `make run` would do first.
That still leaves time for lunch, especially on a slow connection.
[Here's what the first build downloads.](FILES_AND_DEVICES.md#during-installation-and-builds)

**If setup asks for a reboot**, restart the computer, sign back into your
usual desktop and finish from a terminal.

```sh
cd ~/SeedDesk
make run-fast
```

### If something fails

If the build reports a known security problem in something it needs to
download, stop and check for a newer version of SeedDesk. If it reports
a network failure, check your connection and retry the command it names.
The [network guide](FILES_AND_DEVICES.md#network-activity-seeddesk-performs)
explains why even a build needs internet access.

If you're stuck, `make install-report` collects diagnostic information.
[Reporting a bug](../SUPPORT.md) explains how to share it safely.

## Launching and logging in

At the end of the build your screen switches to SeedDesk. Look for
the bar at the bottom. Click **Menu** or tap the Windows key (`Super`).
You're ready for the [desktop tour](USING_SEEDDESK.md#first-steps).

Linux can keep several desktops and text screens running at once, each on
its own *virtual terminal*. Hold `Ctrl+Alt` and press a function key to
switch between them: `F3` picks the third, and so on. When you start
SeedDesk from another desktop, it takes the ninth, so `Ctrl+Alt+F9` brings
you to SeedDesk. To get back to your old desktop, choose **Log out** in
SeedDesk, or leave SeedDesk running and switch: your old desktop is usually
on one of `Ctrl+Alt+F1` through `Ctrl+Alt+F7`.

**Black screen?** Try `Ctrl+Alt+F3` for a text console. Log in with your
usual account, type `cd ~/SeedDesk` and follow the
[stop instructions](#stopping-and-uninstalling). If a recent change broke
a working installation, you can also
[load an earlier build](#going-back-to-an-earlier-build).

On your next visit you won't need a terminal. Choose **SeedDesk** on
the login screen instead of your usual desktop. It looks
for a build of the current version in your main copy and can fall back
to the installed version. A [recovery build](#going-back-to-an-earlier-build)
you selected takes priority.

## Keeping it up to date

You changed the bar last week, and the project fixed a bug this week.
How do you take the fix *and* keep your bar?

Open **Settings → Network → Network activity** and choose **Check
official SeedDesk updates now**. Checking can download code from GitHub.
You decide when to run it. Automatic checks start out off.

Click the warning triangle on the bar and find **Official SeedDesk
updates available**. Read the line underneath.

- **Press to open a terminal** means you can take the update as it is.
  Click the notice. Press `Enter` to run the waiting `make update`
  command and see what's new. Save your work before confirming. The
  restart closes open programs.
- **Press to read the incoming changes** means SeedDesk needs to
  combine two versions. Click the notice and follow the steps below.
- **Merging it with your changes needs SeedDesk's checks** means
  nothing opens yet. The notice tells you what's missing. Check
  [KVM access](#can-i-run-the-virtual-machine-tests) and your
  [Linux version](#supported-hosts). For missing packages, follow the
  setup instructions on the notice. Once you've fixed the problem,
  check for updates again.

### Keeping your changes through an update

Nobody else has your exact combination of the new fix and your bar.
SeedDesk gives it a private folder and tests it there. You'll see a
Mutator chat, but a local script does the work. No AI account is needed.
If you edit code by hand, [commit unfinished edits](DEVELOPING.md#check-the-final-commit)
in your main copy first so they don't hold up the merge.

1. Open **Changes** above the conversation and review the incoming
   code. Nothing from the update has run yet.
2. If you trust it, press `Enter` in the empty input box. The update's
   own scripts and tests run with the chat's permissions, including
   internet access and the ability to read other chats. This can take
   hours. If the changes clash, the script stops and shows you where.
3. Once the checks pass, [try the result](MUTATOR.md#meet-the-cat).
   Is your bar still there? If so, approve the update. If you see
   **Merge untested** instead, there's no live preview. After merging,
   save your work and choose **Restart SeedDesk** in the Mutator.

If the new version needs extra system packages, follow SeedDesk's
prompt to run `sudo make run-fast` in your main copy. After any requested
reboot, run `make run-fast` as your usual user.

### Going back to an earlier build

SeedDesk keeps up to ten builds that started successfully. If the desktop
still works, open **Settings → System → Installations** and choose a build
from before the problem started. Save your work first. Loading usually
restarts SeedDesk and closes your programs. If it needs to switch system
packages too, it asks for an administrator password.

If you can't get in, use a [text console](#launching-and-logging-in).
From your main copy, run `make load-build` and find the number of
a working build. Save what you can first. SeedDesk can switch immediately
if it's still running, or at your next login. To choose build 2, run

```sh
make load-build ARGS="load 2"
```

Your source code, settings, chats and personal files stay as they are.
The earlier build stays selected across logins. Once you've fixed the
problem in your main copy, `make run-fast` returns you to that copy.

## What SeedDesk installs on the host

Setup installs the packages needed to build and run SeedDesk, adds a login
choice, lets the lock screen check your password, sets up
[small system services](ARCHITECTURE.md#who-runs-as-what), grants your
account lasting access to graphics and sound devices (including the
microphone) and enables app [sandboxes](FILES_AND_DEVICES.md#two-kinds-of-programs).
On Mint or Ubuntu, setup may ask to replace the existing crash recorder
with `systemd-coredump` so SeedDesk can collect crash reports. The switch
affects every program on the computer. Declining stops setup.

## Stopping and uninstalling

Done for the evening? Just log out — your old desktop is right where you
left it if you started SeedDesk from there. If SeedDesk stops responding,
switch to [a text console](#launching-and-logging-in) or your old desktop,
save anything you can, and stop it (this closes open programs in SeedDesk):

```sh
sudo /var/lib/seeddesk/maintenance/seeddeskctl stop
```

Two tools share the name `seeddeskctl`. The one above handles
administrator tasks like stopping and removing SeedDesk. The one in
your home folder answers questions about [your installed build](../SUPPORT.md#which-version)
and [its licenses](../THIRD_PARTY.md#reading-the-full-notices) without `sudo`.

**Removing SeedDesk?** Decide first whether to keep SeedDesk's crash
reports, performance history and desktop state, such as your clipboard
history. They stay by default. To remove them too, add `--purge` right
after `uninstall` in both lines below. Once SeedDesk is stopped, preview what removal will touch,
then run the second line if you're ready to go ahead (it waits for you to
type `yes`):

```sh
sudo /var/lib/seeddesk/maintenance/seeddeskctl uninstall --dry-run   # preview only
sudo /var/lib/seeddesk/maintenance/seeddeskctl uninstall
```

Removal uninstalls SeedDesk's programs, saved builds and packages nothing
else needs, and lists anything it couldn't safely touch (such as a system
file you edited). It leaves your Git clones intact.

<details>
<summary>Crashed session cleanup or removing local data and settings</summary>

If a crashed session prevents a fresh start, run
`sudo /var/lib/seeddesk/maintenance/seeddeskctl cleanup`.

To see what remains in your home folder, run `make uninstall-report`. As
your ordinary user, `python3 scripts/user_footprint.py purge` previews a
plan and asks before cleaning SeedDesk's local data (add
`--include-settings` to remove SeedDesk settings too). Your documents,
recordings, Git clones, chats and sent attachments stay untouched.

</details>

---

**Next** · [Using SeedDesk](USING_SEEDDESK.md) — the desktop itself.
