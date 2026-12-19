# Reporting a bug

Can you make it happen twice? If so, tell us how. A report like this gives
someone else a good chance of seeing what you saw.

> I opened Notepad and File Explorer side by side, then unplugged my
> second monitor. I expected both windows on the laptop. Only Notepad
> was visible. It happens every time.

If the bug could expose private information or let someone gain access,
[report it privately](SECURITY.md) instead. Otherwise, check whether
someone has already reported it in the *issue tracker*, the public list of
bug reports where you got SeedDesk. For the official project, use
[GitHub Issues](https://github.com/SeedDesk/SeedDesk/issues). If nobody
has reported it yet, press **New issue** there.

## Which version?

Run these commands in a terminal in your [main copy](docs/INSTALLING.md#first-installation).
Git identifies your source code. Your account's
[`seeddeskctl`](docs/INSTALLING.md#stopping-and-uninstalling) identifies
the installed build, if you have one. They can differ, for example after
you [go back to an earlier build](docs/INSTALLING.md#going-back-to-an-earlier-build).

```sh
git rev-parse HEAD
~/.local/share/seeddesk/runtime/artifact/seeddeskctl --seeddesk-build-id
```

Include both results if available, the app involved and whether you were
[trying a change](docs/MUTATOR.md#trying-a-change). Tell us your Linux
distribution, kernel version, graphics card and driver, and how your screens
are arranged. [Hardware Inspector](docs/APPS.md#closing-time) shows most of
this: its **Overview** lists the **Operating system** and **Kernel**. Under
**Graphics**, copy each card's **Vendor**, **Device ID** and **Driver**. If
the card or driver is missing, try **Drivers and firmware**. If SeedDesk
won't start at all, the [install report](#what-evidence-helps) records the
distribution, kernel and graphics cards for you. If you know whether the app uses
[Wayland or X11](README.md#a-few-words-you-will-meet), include that too.

## What evidence helps?

- **Setup or launch failed.** In your main copy, `make install-report` writes an archive
  under `.artifacts/install-reports/`. Most file managers hide folders
  whose names start with a dot, so press `Ctrl+H` to show `.artifacts`.
  Unpack the archive there and start with its `README.txt`. It lists what stands out and which personal
  details to check before you attach the report.
- **The picture is garbled or flickers.** Tell us if it changes when
  the processor draws the desktop instead of the graphics card. To try
  this, note what `~/.config/seeddesk/render-mode` says if it exists, then
  run `echo cpu > ~/.config/seeddesk/render-mode` and wait a few seconds.
  Drawing will be slower. Afterwards put the old word back, or remove the
  file if you created it.
- **An error or crash.** Include the exact error. If you can safely make
  it happen again, first start `make logs` in your main copy. It prints new
  log lines as they arrive until you press `Ctrl+C`. Copy the lines around
  the failure. After a crash,
  `sudo /var/lib/seeddesk/maintenance/seeddeskctl crash-report` collects
  the logs and crash details from the last hour.

You can collect this information while SeedDesk runs. **Review anything
you share.** Screenshots, logs, crash dumps and transcripts can contain
personal information.
