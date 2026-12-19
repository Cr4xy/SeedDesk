# Contributing to SeedDesk

A **pull request** asks the project to include your change in the version
everyone downloads. If you only want to change your own desktop, you
don't need one. Once you've [kept the change and loaded it](docs/MUTATOR.md#how-a-change-becomes-permanent),
it's yours, and there's nothing to send us.

## What we accept

- **Bug fixes** for parts of SeedDesk that already exist.
- **Feature bridges** that let apps in
  [asset repositories](docs/APPS.md#asset-repositories) do something new.
  Imagine a train timetable app that needs a way to display the next
  departure on the lock screen. The general way to add a card would be
  the bridge. The timetable itself belongs in the app's repository.
  Link to a repository that already uses your bridge so we can try it.

For now, complete new features belong in asset repositories. SeedDesk
changes quickly, so a small, focused contribution will be easier to keep
up to date. If you're unsure whether a change fits, open a pull request
anyway. If we decline it, we'll explain why.

## What every pull request needs

- **A Linux machine with [KVM](docs/INSTALLING.md#can-i-run-the-virtual-machine-tests)** set up for
  [development](docs/DEVELOPING.md).
- **`make check`.** Run it on your final commit before you open the pull
  request, and say in the pull request whether you did. Every pull request
  also passes `make check` before it is merged.
- **A sign-off on every commit** (`git commit -s`). Under the
  [Developer Certificate of Origin](https://developercertificate.org/)
  you certify that you have the right to submit the change. Contributions are accepted under the
  [MIT License](LICENSE), like the rest of SeedDesk.
- **Understanding.** Changes written with AI coding agents are welcome, and
  your sign-off covers them like any other change. You must understand every
  line you submit and be able to explain it in review.

## From the Mutator to a pull request

Suppose you've fixed a bug in the clock and also added a cat to the bar.
You'd like to send us just the fix.

1. On GitHub, fork [SeedDesk](https://github.com/SeedDesk/SeedDesk) to
   create a copy under your account.
2. Start a clean branch from the project's `main` without your personal
   changes. From your [main copy](docs/INSTALLING.md#first-installation),
   fetch the official branch and make a [linked worktree](docs/DEVELOPING.md#the-steps-every-change-goes-through).
   `FETCH_HEAD` means the version you just fetched.

   ```sh
   git fetch https://github.com/SeedDesk/SeedDesk.git main
   git worktree add -b clock-fix ../clock-fix FETCH_HEAD
   cd ../clock-fix
   base=$(git rev-parse HEAD)
   ```

3. Ask the Mutator for the commit ID of the clock fix. Replace
   `FIX_ID` below with that ID. The first command copies just the fix
   and signs it off. The second shows everything you've added since you
   saved the starting point as `base`. If you see whiskers, stop here.

   ```sh
   git cherry-pick -s FIX_ID
   git diff "$base" HEAD
   ```

4. The cherry-pick has already made a signed-off commit, so
   `git status` shows a clean folder. Run `make check`, as in the
   [development checks](docs/DEVELOPING.md#check-the-final-commit).
   Replace `FORK_URL` with your fork's Git address (the green **Code**
   button on your fork's GitHub page shows it) and run
   `git push FORK_URL clock-fix`. GitHub answers with a link for creating
   a pull request. Open it and check the target at the top: the **base
   repository** should be `SeedDesk/SeedDesk` and the **base** branch
   `main`. Then describe how to reproduce the bug and what you tested.

Want to back up your **whole branch**, cat included? That's a different
decision. In your main copy, `git remote set-url origin FORK_URL` points
future pushes at your fork. Check the address with `git remote get-url --push origin`
before enabling [automatic pushes](docs/MUTATOR.md#sharing-your-changes).

## After you open it

We review the change and run `make check` on it. If we ask for changes,
make them in your `clock-fix` worktree and go through the
[development checks](docs/DEVELOPING.md#check-the-final-commit) again.
Then run `git push FORK_URL clock-fix` once more. The pull request picks
up the new commits by itself. An accepted pull request is
merged into `main`, and you appear in its history.

You can also [report a bug](SUPPORT.md) without proposing a fix.
[Report security issues privately](SECURITY.md).
