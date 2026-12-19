# Testing SeedDesk

The sleeping cat in the [first Mutator chat](MUTATOR.md#your-first-change)
fits beside the clock on your big monitor. What happens on a small laptop
with large text? What if the bar runs down the side?

You don't need a cupboard full of laptops to find out.

## Two kinds of tests

A **headless test** can give SeedDesk an imaginary screen of exactly the
right size. It can turn on large text, click the bell and check whether
the clock and the cat overlap. It can even move the clock forward to
watch a notification expire without waiting around for it. The desktop
code making these decisions is the same code you run.

A picture of a login screen can't tell you whether a password will unlock
it. For checks that need a whole system, a **virtual-machine test** boots
a fresh copy of Linux inside your computer, installs SeedDesk and tries it
there. The guest matches your distribution, with Ubuntu 24.04 standing in
for Mint 22. These tests cost more time and memory. An agent needs your
approval to add one.

## `make check`, the gate

The checks a change has to pass are called the **gate**. SeedDesk
groups the work into **Test Jobs**, each with one purpose. Changing
[the code that draws the bar](DEVELOPING.md#find-one-thing-on-the-screen)
calls for a desktop build and tests, including one in a virtual machine.
Fixing a typo in a guide may need no jobs at all.

Sometimes a second check finishes before you can make tea. Has it
skipped something? If a job already passed for the same files under
the same conditions, SeedDesk can reuse the result. That's still true
if another chat ran it.

The [Merge Manager](MUTATOR.md#how-a-change-becomes-permanent) checks
the combined result too. Imagine one chat makes the clock larger while
another adds the cat. Each fits by itself. Together they could hide the
last digit of the time. The combined layout deserves its own check.

The gate can only catch problems someone has thought to test for.
That's why [trying a change](MUTATOR.md#trying-a-change) still matters.

## Sharing the computer

Open **Test Jobs** in the Mutator to see what's **Running** and what's in
the **Queue** — the queue tells you whether a job is waiting for room on
your machine, waiting for an earlier job it needs, or needing a machine
feature such as [KVM](INSTALLING.md#can-i-run-the-virtual-machine-tests). The **Test Worker Pool** shares the computer between
chats. It starts jobs at low priority so you can carry on using the
desktop. A busy disk or tight memory can still slow things down.

If you're waiting for the cat while another chat tests a whole new
app, right-click the cat chat and choose **Priority chat**. Its waiting
jobs move ahead of ordinary chats in the same queue. Jobs already
running can finish.

If you want both to make progress, right-click the app chat and choose
**Move to side queue** — when both queues have work, SeedDesk splits the
computer's test capacity roughly half and half so a big build doesn't
starve your quick bar tweak.

<details>
<summary>Can my spare Linux computer help?</summary>

Pick a machine set up like yours, with matching Linux and build tools.
**Use a dedicated account on that server with no desktop login**, since
test jobs there can reach its local services and network. Give that
account and machine a short name in `~/.ssh/config` and set up SSH key
login for it, so no password is needed:

```
Host studio
    HostName studio.local
    User seeddesk-tests
```

Then try `ssh studio true && echo Connected` in a terminal. You want to see
`Connected` without a password prompt.

Add that name under **Servers** in
[Mutator settings](MUTATOR.md#before-your-first-chat). Trust the server
as you would your own computer. It receives the code and its test results
count toward the gate. Your own computer still builds what you install.

</details>

## When a check fails

In the Mutator, the agent reads the failure, fixes it and checks the new
commit. When working by hand, `make gate-info` shows what needs to run and
`make check` starts the checks. Open the log path printed after
`The complete log of …` and look for the first failure — a dozen later
errors are often just fallout from that one.

## Flaky tests

A test fails today and passes tomorrow on the exact same code — which
answer do you trust? SeedDesk treats that uncertainty as a bug. A classic
culprit is a test that sleeps for a fixed time instead of waiting for a
window itself: it passes on an idle machine and fails during a big build.

When you change a marked test file, like
[the one with our clock test](DEVELOPING.md#connect-new-files-to-the-checks),
SeedDesk wants five passing runs of its tests in each
[Test Job](#make-check-the-gate) the file belongs to. Tests in virtual
machines are left out. Passes already recorded for this exact version of
the file under the same conditions count, even from another chat.
In a [linked worktree](DEVELOPING.md#the-steps-every-change-goes-through)
you create yourself, `make check` runs the repeats
for you. In a Mutator chat the agent runs `make flake-gate` first.

Five good runs can still miss a rare failure. Keep the log and
[report it](../SUPPORT.md) if you can't fix it. A passing rerun alone
leaves the bug for the next person.

## Speed

Every test passed, yet scrolling through **Menu** feels jerky. From your
[main copy](INSTALLING.md#first-installation), time it before and after
your change on the same quiet computer:

```sh
make perf PERF_SELECT=desktop.menu-scroll
```

You'll get separate results for HD and 4K. Both measure drawing in
software. Compare HD with HD and 4K with 4K. The **median** gives
you a typical time. At least 95% of the samples were as fast as
**p95** or faster. A single bad hitch can hide in the figures, so
give the real menu a spin too.

To time something else, run `make perf-list`. Its first lines each name
one measurement, such as `text.wrap`. Put that name after `PERF_SELECT=`.

---

**Next** · [Contributing](../CONTRIBUTING.md)
