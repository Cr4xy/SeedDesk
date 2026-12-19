# Third-party licenses

Press `Super+.` to open the emoji picker and search for a cat.
The [names and translations](crates/seeddesk-text/data/emoji/) come
from the Unicode project. The little face comes from the
[Noto Color Emoji font](crates/seeddesk-text/fonts/). Even a
one-character note has quite a few contributors.

SeedDesk's own work uses the [MIT License](LICENSE). Fonts, libraries
and other work from outside the project keep their own terms.

## Reading the full notices

To read an app's own notices, open a SeedDesk app such as Notepad, press
`Alt+H` to open **Help**, choose **About Notepad…** and then
**Third-party notices**.
To read the desktop's credits and license texts, run your account's
[`seeddeskctl`](docs/INSTALLING.md#stopping-and-uninstalling) in a terminal.

The texts run to many pages, so `less` shows them one screen at a time.
Press the space bar for the next page and `q` to leave.

```sh
~/.local/share/seeddesk/runtime/artifact/seeddeskctl licenses | less
```

To collect every credit and license across the whole source tree (including
build and test tools), run `make third-party-notices` in your
[main copy](docs/INSTALLING.md#first-installation). It writes the notices
into `.artifacts/third-party/` and may download missing files.
[Extra apps](docs/APPS.md#asset-repositories) keep their own credits.

<details>
<summary>Sharing a build with someone else?</summary>

Before distributing binaries, run `make third-party-notices` and ship
`LICENSE`, this page, the generated `NOTICES.txt` and `inventory.json`
from `.artifacts/third-party/`, and the credits for any extras. Check any
entry marked `review`, where only a license name turned up. Copyleft
licenses such as the LGPL can require you to offer the source code, or to
let people swap in their own build of a library. Check what applies to the
parts you ship.
Remember to check the terms for [modified libraries](third-party/),
[Xwayland](docs/ARCHITECTURE.md#the-big-idea) and
[text recognition models](apps/text-from-picture/third-party/ocrs-models/NOTICE.md).

</details>

## For contributors

SeedDesk accepts permissive licenses such as MIT, Apache 2.0, ISC and the
two- and three-clause BSD licenses, plus the SIL Open Font License
(`OFL-1.1`) for bundled fonts. For example, a
[Rust crate](docs/DEVELOPING.md#outside-libraries-and-licenses) (an outside
library) offered under MIT or GPL works because we can choose MIT; one offered only under GPL doesn't.
Only the maintainer can approve a one-off exception for a specific file
(the exact allowlist lives in
[the license policy](scripts/third_party_license_policy.json)).
