# Developing SeedDesk

Curious where a feature lives? The first two sections let you find a
piece of the desktop and run one of its tests. You can follow along in
a terminal or ask a [Mutator](MUTATOR.md) agent to show you.

The [second half](#the-steps-every-change-goes-through) is for
contributors. To make the change by hand you'll need a little Git and Rust.

## Find one thing on the screen

Take the [sleeping cat](MUTATOR.md#your-first-change) we wanted beside
the clock when Do Not Disturb is on. Start with what's already there.
The bell knows whether notifications are quiet. The clock knows where
the end of the bar is. Where do those two things meet?

Run this search from the top of your [main copy](INSTALLING.md#first-installation).

```sh
git grep -n -F 'readings.do_not_disturb' -- crates/seeddesk-desktop/src/desktop/scene_shell.rs
```

Look for `readings.do_not_disturb` in
[`scene_shell.rs`](../crates/seeddesk-desktop/src/desktop/scene_shell.rs).
That's inside `push_bar`, the function that draws the bar. A little further
down you'll find the clock. Now you have a place to start and a design
question. If the bar runs down the side of a narrow screen, where will
the cat fit?

## Run a test you can read

Before changing anything, try one of the
[existing bar tests](../crates/seeddesk-desktop/src/tests/bar_edges.rs).
Once you've [installed SeedDesk](INSTALLING.md#first-installation), run
this as your ordinary user from the same folder as the search above.
The first run can take a while to build the test program.

```sh
make focused CMD='./scripts/cargo.sh test -p seeddesk-desktop --bin seeddesk-desktop -- --exact desktop::tests::a_column_keeps_its_readings_inside_itself_at_every_text_size_and_clock'
```

Look for **one passing test**. If you see zero tests, check the name.
The long name doubles as a description of the promise we're making.
That test sets up a bar on the left edge, tries times and dates in
different formats at several text sizes, and measures each line. Even
`11:59:59 PM` has to fit.

The two layers of the command have different jobs. `make focused` sends
the work through the [Test Worker Pool](TESTING.md#sharing-the-computer)
so your build can share the computer with running chats.
[`scripts/cargo.sh`](../scripts/cargo.sh) selects SeedDesk's Rust compiler
and checks outside libraries before running Cargo, Rust's build tool.
For an app, use its Makefile inside the same wrapper, for example
`make focused CMD='make -C apps/calculator test'`.

## Where things are

SeedDesk uses [Smithay](https://github.com/Smithay/smithay), a Rust
library for writing Wayland desktops. The [division of work you see on
screen](ARCHITECTURE.md) is a useful guide to the source.

| If you're changing… | Look in… |
| --- | --- |
| Window layout, shortcuts, the bar or menus | [The desktop generation](../crates/seeddesk-desktop/) |
| Screens, drawing or how applications connect | [The broker](../src/compositor/) and [shared code](../crates/seeddesk-core/) |
| One application | [Built-in apps](../apps/), each with its own Makefile |
| A control that appears in several apps | [The shared app toolkit](../crates/apps/) |
| Chats or how work gets merged | [Mutator](../crates/seeddesk-mutator/), [Merge Manager](../crates/seeddesk-merge-manager/) and their [shared workflow](../crates/seeddesk-workflow/) |
| How SeedDesk builds and tests itself | [Scripts](../scripts/), [virtual-machine tests](../tests/vm/) and the [Test Worker Pool](../sdscheduler/) |
| System setup or a service with administrator rights | [Administrator code](../root/) and [why it's separate](ARCHITECTURE.md#who-runs-as-what) |

## The steps every change goes through

Make a place to work without disturbing the desktop you're using.
From your main copy, run these commands as your ordinary user.

```sh
git worktree add -b my-fix ../my-fix
cd ../my-fix
```

This second folder is a **linked worktree**. It has its own branch,
`my-fix`, but shares Git history with your main copy. Edit and test here.
SeedDesk can look back to where the two branches parted and choose
[test jobs](TESTING.md#make-check-the-gate) for the changes since then.

### Write the test alongside the change

The clock test measures text; our new question is about the space *between*
things. In [`bar_edges.rs`](../crates/seeddesk-desktop/src/tests/bar_edges.rs),
look for `desk_with_bar` (which sets up two screens) and
[`press_in`](../crates/seeddesk-desktop/src/tests/tray_and_settings.rs) for
clicking on the bar.

Add a Rust `#[test]` named `cat_leaves_room_for_the_clock` in
`bar_edges.rs`: put the bar on the left, turn on
Do Not Disturb and check that the cat and clock don't overlap. Click the
bell to verify the notification panel opens, then turn Do Not Disturb off
and check that the space is free again (so a vanished cat never leaves a
cat-shaped hole). Run the `make focused` command above with
`desktop::tests::cat_leaves_room_for_the_clock` in place of the clock
test's name. Watch it fail before the fix and pass afterwards.

### Connect new files to the checks

Add the new test's full name alongside the other bar tests in the
[desktop test list](../crates/seeddesk-desktop/test-lists/normal.toml).

```toml
"desktop::tests::cat_leaves_room_for_the_clock",
```

If you added a file, give it an entry in its folder's **test job map**,
`tjm.json`. For instance, [the entry for `bar_edges.rs`](../crates/seeddesk-desktop/src/tests/tjm.json)
lists the checks that file needs. Its `"flake": true` flag calls for
[extra runs](TESTING.md#flaky-tests). Run `make tree-check` to spot
missing entries.

### Check the final commit

Run `make fmt` to format the code, review `git diff` and stage the files
you meant to change with `git add`. Use `git commit -s` to
[sign off](../CONTRIBUTING.md#what-every-pull-request-needs).
Once `git status` shows a clean folder, run `make check`.
If a check fails, fix the cause, commit the fix and check again.

## See your changes

Sending just a [pull request](../CONTRIBUTING.md)? You can stop here.
To keep the cat yourself, bring `my-fix` back to your main copy.

In the main copy, `make check` checks the whole project. It runs
every job without a reusable result. Allow hours the first time
and check [KVM access](INSTALLING.md#can-i-run-the-virtual-machine-tests)
for the virtual machines.

```sh
cd ~/SeedDesk
git merge my-fix && make check
```

A successful check here also prepares a desktop you can load. Press
`Super+W` to load it. Your open windows stay open while the
[new generation](ARCHITECTURE.md#the-big-idea) takes over the bar.
Click the [bell](USING_SEEDDESK.md#notifications) and turn on Do Not
Disturb. Can you see the cat?
[Some changes need a restart](ARCHITECTURE.md#from-a-change-to-your-screen).
Keep your main copy clean so the [Merge Manager](MUTATOR.md#how-a-change-becomes-permanent)
can save changes there too.

<details>
<summary>Can I try something before committing?</summary>

From a terminal on your other graphical desktop, `make run-fast` in
the main copy can launch SeedDesk with unfinished edits. From inside
SeedDesk, that command restarts the session and requires a clean
commit. Save your work before a restart. For compilation alone,
use `make build`.

</details>

## Outside libraries and licenses

Why does SeedDesk care how popular a Rust library is? Imagine an agent
recommends a package with a perfectly plausible name. The name is made
up. Someone else has anticipated the mistake and published harmful code
under that very name.

SeedDesk checks the age, downloads, use by established libraries and
independent reviews of outside packages, called *crates*. If you add a
new one, write what SeedDesk uses it for in a comment beside its entry in
the `Cargo.toml` of the part that needs it. In the
[desktop's `Cargo.toml`](../crates/seeddesk-desktop/Cargo.toml), look
for the line above `rustix`. Check the crate's [license](../THIRD_PARTY.md#for-contributors) too.

After changing dependencies, run `make lockfiles` to record exact
versions in the `Cargo.lock` files. SeedDesk keeps several, including
one for each app. For a crate new to SeedDesk, it stops and
prints a command ending in `--adopt-exact=CRATE@VERSION`. Replace
`VERSION` with an exact release from the crate's page on
[crates.io](https://crates.io/) that fits the version in your `Cargo.toml`.
For `"1.4"`, 1.5.2 fits but 2.0.0 doesn't. For `"0.4"`, only 0.4.x
releases fit. SeedDesk normally refuses releases less than 30 days old. Run that
command, then run
`make lockfiles` again so every other `Cargo.lock` that needs the crate
gets the same version. If it stops for another crate, do the same for
that one. Use `make help` to find the other commands.

---

**Next** · [Testing SeedDesk](TESTING.md)
