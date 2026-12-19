# Files, devices and network activity

[Copy a photo](#a-photo-from-a-friend) · [Connect to another computer](#network-locations) · [See what goes online](#network-activity-seeddesk-performs)

## A photo from a friend

A friend hands you a USB stick with a hundred photos. You want to open
one in an editor, send a copy to your phone and put the stick back in
their hand. Press `Super+E` to open File Explorer.

Plug the stick in. By default SeedDesk makes the files available without
running anything on the stick. Click **Open** on the arrival notice or
look under **Devices**. You may see the drive and the volume containing
your photos on separate rows. Choose **Open** on the volume.
For an encrypted drive, choose **Unlock** and enter its password in File
Explorer. SeedDesk doesn't save it.

Press `Ctrl+F` to search the folder and its subfolders. Found the right
photo? Select it, press `Ctrl+C`, open your Pictures folder and press
`Ctrl+V`. Now you have a copy of your own.

Choose **Safely Remove** on the drive in **Devices**. If an app still
has a file open, close it and try again. Wait for removal to finish
before unplugging. Then open the copy in Pictures with **Paint**.
Ready to [put it on your phone](#phones-printers-and-cameras)?

## A folder on the desktop

Making a birthday card with that photo? Keep your drafts within reach.
Right-click a blank spot on the desktop, choose **New Folder** and give
it a name. Now right-click another empty spot and choose **Open Desktop
Folder**. There's the folder you just made, this time in File Explorer.
You can open the same files from either place.

![The desktop menu offers New Folder and Open Desktop Folder. The Pictures folder and Shopping.txt are on the left.](images/desktop-folder.png)

*The warm colours here come from [Conversation Pit](LOOK_AND_FEEL.md#the-themes-that-ship).*

## File Explorer and Trash

Moved the whole album by mistake? `Ctrl+Z` undoes recent moves,
renames and trips to the Trash without overwriting an existing file.
A move to another local disk first copies the files, checks the copy
and only then puts the originals in the Trash.

`Delete` sends files to the Trash. If that's impossible, File Explorer
tells you and leaves them alone. **`Shift+Delete` deletes permanently.**
Take particular care with [network folders](#network-locations), which
have no Trash.

To make photos open in your favourite editor, use **Settings → Default
Applications**. You can set a program per file type there, as well as
your browser, mail program and file manager. These choices can carry
over to other Linux desktops on the same account.

## Two kinds of programs

When you open one photo straight from the stick, can your editor
see the other 99? The file dialog alone won't tell you.

- An **ordinary program**, including SeedDesk's built-in apps, can usually
  read any file you can read.
- A **sandboxed program** has limits. For example, an editor with no
  access to your Pictures folder can ask you to choose a file. You can
  give it that photo without giving it the album. Check the app's
  permissions, since some apps already have wider access.

The standard way an app makes that request is called a **portal**.
SeedDesk shows you the same file browser you've just used in File
Explorer, then hands the selection back to the app. This is why you
recognise **Devices** even inside another program's Open dialog.
Ordinary apps can use the portal too, or show a dialog of their own.

You'll meet these choices in [apps from asset repositories](APPS.md#asset-repositories)
and in Linux packages such as Flatpaks.

## Phones, printers and cameras

To take your copy with you, plug in your phone, unlock it and allow
file transfers. Select your copy in Pictures and press `Ctrl+C`. Under
**Phones and cameras**, choose **Connect** on the phone if it offers that,
then **Open**. Open a folder on the phone and press `Ctrl+V`. Be careful when
making room for it. Files deleted from a phone have no Trash.

If you see only **Import**, you can bring pictures onto the computer
but can't copy them back that way. Cameras work like this too.

No cable? If the phone accepts files over Bluetooth, pair it in
**Settings → Bluetooth**, select it and open **File transfers**.
You can send a photo from there or choose a folder to receive one.

For a paper copy, open **Settings → Printers → Add printer**, press
**Discover driverless printers** and click yours to fill in its address.
*Driverless* means SeedDesk sets the printer up without a driver from its
manufacturer.
If it doesn't show up, enter the address yourself, for example
`ipp://192.168.1.20/ipp/print`. Either way, give it a **Queue name** such
as `office`, the name print dialogs will show, then choose **Add system
printer**. The print dialog in
SeedDesk apps can also save a PDF.

Before a call, open **Camera** for a little mirror on your desktop.
You'll meet the same app if you put yourself in the corner of a
[screen recording](USING_SEEDDESK.md#screenshots-recording-and-screen-sharing).

**Settings → Camera** shows which apps have access through the camera portal and lets you
take it away. Locking the screen ends those connections. Programs with
direct access to the webcam can bypass the portal, so this list can't
tell you about every possible use.

## Network locations

If the photos live on another computer, choose **Network Locations →
Add network location…** in File Explorer. Try **Find on this network**
if you don't know the address. Otherwise use the address the owner
gave you. Here's how to recognise it.

| Example | What you're connecting to |
| --- | --- |
| `smb://nas.example/photos` | A Windows-style shared folder, common on home storage boxes. |
| `https://files.example/dav/team` | A WebDAV folder on a web server that supports file transfers. |
| `nfs://nas.example/volume1/media` | A folder shared between machines using the Network File System. |
| `alex@studio` | A computer you can sign in to over SSH, the secure remote login service. A short name from your `~/.ssh/config` works too. |

Give it a **Saved name**, such as `Photos`. To have SeedDesk try to
connect at every login, also tick **Connect when this SeedDesk session
starts**. Then choose
**Connect** to use the folder. Next time, click that name under **Network
Locations** in File Explorer's sidebar to connect again. SeedDesk can use
existing SSH keys but won't save a password you type, so a folder that
needs one waits until you connect it yourself.
Use **Disconnect** when you're finished. Network folders have no Trash,
so `Delete` leaves files where they are. Removing them takes **Delete
Permanently…**, and there's no undo.

## Network activity SeedDesk performs

If you're sharing your phone's last gigabyte of mobile data with your
laptop, **save the build for an unmetered connection**. Even with
automatic updates off, building the version you already have can
download more than that.

### During installation and builds

The first build downloads tools and libraries. It also checks them
for known problems, sending package names and versions to public
security databases.

One download alone can be about **2 GB**. It's a snapshot of
[crates.io](https://crates.io/), a directory of Rust libraries.
SeedDesk uses it to check [how well established a library is](DEVELOPING.md#outside-libraries-and-licenses).
Your chats share the results. A refresh can download the snapshot again
about once a week, even if you haven't started another chat.

<details>
<summary>Which services might I see in my network log?</summary>

Setup uses your distribution's package servers. The Rust project and
crates.io supply the compiler and Rust libraries; X.Org, Mesa and GNOME host
code for running older Linux apps. Security checks query
[OSV](https://osv.dev/), [NVD](https://nvd.nist.gov/) and X.Org's
security notices, and fetch independent library security reviews from teams
such as Mozilla and Google via GitHub. You'll also see
separate checks for system updates against your distribution's package servers.

</details>

### While the desktop is running

You sign in at the café. What might go online? If you saved a
[network folder](#network-locations) to reopen at login, SeedDesk can
contact that file server. Turning on **Dictation** for the first time
downloads a speech model from [Hugging Face](https://huggingface.co/).

Every few minutes SeedDesk also looks for system updates to show among
your [warnings](USING_SEEDDESK.md#the-bar-and-its-menu). That look can reach your
distribution's package servers to refresh its own private copy of the package
lists. It sends no code or chats.

To hear about [new versions of SeedDesk](INSTALLING.md#keeping-it-up-to-date),
open **Settings → Network → Network activity**. You can also check for
updates and security issues in the libraries your
[extra apps](APPS.md#asset-repositories) rely on. Turning on
[Maintainer Mode](MUTATOR.md#maintainer-mode) unlocks additional checks
here for SeedDesk's own dependencies, Rust compiler releases and X server
sources.

These checks start out off. Library checks send package names and
version numbers. Checking for SeedDesk itself can download new code
from GitHub. Neither sends your own code or chats.

### While the Mutator is open

Even with no chat running, the Mutator asks enabled providers about your
remaining allowance. You can turn off **Usage polling** for each provider
under **Providers** in [Mutator settings](MUTATOR.md#before-your-first-chat).
Sending a message still [shares context with that provider](../README.md#the-ai-part-honestly).
If you've set up [a second computer to run tests](TESTING.md#sharing-the-computer),
your code can travel there too.

If you've [added an app repository](APPS.md#asset-repositories),
SeedDesk normally looks for new code every ten minutes. It can fetch
files and libraries in advance so it can build an external app offline.
You still choose which versions of an external app to approve.
[Sending your commits to a Git server](MUTATOR.md#sharing-your-changes)
is off by default.

Programs you install and services supplied by your Linux distribution
have network settings of their own.

---

**Next** · [Look and feel](LOOK_AND_FEEL.md)
