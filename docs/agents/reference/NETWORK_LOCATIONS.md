# Network locations

File Explorer and app choosers share saved SSHFS, SMB, HTTPS WebDAV, and NFS locations. All are editable: [SSHFS](SSHFS.md) through its own mount, and the others through the common writable `session-gvfs-service` (`gvfsd-fuse`) bridge so every app can save there.

## Addresses and connection workflow

Choose **Add network location…** (dialog **Add / edit network location**):

| Address | Optional remote folder | Root |
| --- | --- | --- |
| `my-ssh-alias` | `/work` | SSHFS using the original OpenSSH target |
| `smb://nas.example/photos` | `holidays` | Inside the explicit `photos` share |
| `https://files.example/dav/team` | `/reports` | Inside the selected WebDAV root |
| `nfs://nas.example/volume1/media` | `photos` | Inside the exported folder |

- Native folder input appends inside that root even with a leading `/`. SMB needs an explicit share, NFS an exported folder, and WebDAV HTTPS. Refuse address credentials, queries/fragments, traversal, and ambiguous encoded separators. Unicode paths work; hosts must be ASCII DNS/IPv4/bracketed IPv6 (international names pre-converted to ASCII). No protocol guessing.
- HTTPS is required for the saved WebDAV address only. GVfs follows server redirects with no SeedDesk limit (as GNOME's file manager does through the same GVfs): a file read follows redirects to any `http` or `https` address (another host, local network, this computer itself, or plain HTTP), and that response becomes the file's content. From GVfs 1.60, listings and file info also follow cross-host redirects; libsoup (>=3.6.5 and Ubuntu's patched 3.4.4) drops share sign-in when a redirect leaves the origin, whereas GVfs >=1.60 answers a sign-in request from a listing's redirect target with the share's username and password, and libsoup offers a held Kerberos ticket to any asking `https` target.
- Native shares follow server permissions (`read_only` is false; loading a bookmark saved while shares were read-only clears its flag). Bare requests get the older shape (native shares read-only, NFS omitted) because older windows refuse anything else; current clients (`call` does) wrap requests in `Current` and receive every location.

## Finding servers and shares

- **Find on this network** sends one bounded DNS-SD search (`Servers`) for `_smb._tcp`, `_webdavs._tcp`, `_nfs._tcp` (`path` text), and `_sftp-ssh._tcp` on port 22 via the printing crate's daemonless client: ephemeral sockets, unicast replies, nothing bound to 5353. Results become the locations they would be saved as: system-resolved host names stay; otherwise the advertised address is used and HTTPS (whose certificate names the host) is omitted. Plain-HTTP WebDAV is never offered.
- Choosing an SMB server queries `Shares`: a non-interactive `SmbServer` mount of `smb://host/` through a reserved attempt, one native listing, then Unmount. It never asks for credentials; a server requiring sign-in to list shares says so, and the person types the share name.
- Saving records preferences without connecting. Backend challenges can request username/domain/password or explicit anonymous access; answers are transient (not bookmark data, diagnostic inventory, or credential-store entries), and a native connection can retain auth until its final lease closes. Credential-free addresses keep typed sign-in out of exported folder names in the reviewed GVfs backends ([SMB](https://github.com/GNOME/gvfs/blob/1.54.4/daemon/gvfsbackendsmb.c#L455), [WebDAV](https://github.com/GNOME/gvfs/blob/1.54.4/daemon/gvfsbackenddav.c#L2064)).
- Session-start attempts are non-interactive and never open SeedDesk login dialogs. Unconfirmed interactive dispatch/reply after a helper crash stays unavailable until explicit Connect/Disconnect resolves it. A matching title/path cannot adopt a connection. WebDAV uses distribution TLS/trust and refuses certificate failures without an ignore action. SMB uses system GVfs/libsmbclient negotiation; SeedDesk adds no downgrade or independently enforced minimum dialect.

## Changes and writes

- The bridge serves third-party apps' reads and writes directly within `gvfsd-fuse` limits: no flush, and close errors are dropped, so an in-place write to WebDAV (which uploads at close) or a phone can fail unseen. Although `gvfsd-fuse` closes a still-open stream on rename, temp-file-then-rename saves surface a failed upload as a failed rename only when the failed close left no temp file behind (or the stream remained open at rename); if a backend leaves a 0-byte, truncated, or reused temp file (common on MTP phones, SMB, or reused temp names), `rename` can succeed and silently overwrite the destination. Only SeedDesk's native `share_write` path waits for and reports the backend's close error.
- SeedDesk never writes file contents through the bridge. Service `Change` (`MakeDirectory`, `Delete`, `Move` with/without replacement) and `Write` requests act on the exact mount endpoint and return the backend's result in a dedicated `ChangeReply`. `Write` creates a new object (`OpenForWrite` `CREATE`) from exact promised bytes read from the caller's pipe in bounded chunks, confirmed only by the close reply; a short or long source is refused and the created object removed, and stall bounds detect a silent backend or source, never judge size.
- File Explorer copies into a share or opened phone via `share_write` (temp name, then move without replacing, taking ordinary copy names on conflict; folders made first) and uses `Write` for new empty files. Notepad's in-place save writes a temp file and moves it over the original. Folder creation, rename, same-share move, and delete use ordinary file code on the bridge, where `gvfsd-fuse` answers synchronously.

## Browsing, import and disconnect

- Bounded listings distinguish complete, partial, failed, and unavailable; failure or limits never prove an empty directory. A connected writable share is browsed and copied from as an ordinary folder, though File Explorer still lists it through the service's bounded native listing rather than reading the bridge folder.
- Native Import remains for sources without one and callers holding an exact object: it takes one selected regular file, appends its original filename, and never replaces an existing destination (folders are not recursively imported; originals are never removed). It uses the [phone/camera custody and publication route](REMOVABLE_MEDIA.md#phones-and-cameras): exact native connection/object, caller-held destination-directory FD, native terminal result, and checked no-replace local publication. Without whole-object Pull, read that backend's exact `OpenForRead` FD through EOF and confirmed `Close` using 64 KiB buffering/bounded packets (never substitute the FUSE pathname). Cancellation/failure can retain named partial output; published durability-unconfirmed output is reported separately; full staging plus the destination copy temporarily consumes disk, rereads staging, and syncs output.
- Actual exported paths open and save in old and new apps. A connected writable share is an ordinary folder in File Explorer while connected and fenced again once gone. Trash is unavailable (Delete Permanently is explicit), and cross-filesystem moves and archive work into it are refused. A pathname cannot retain logical connection identity; `remote://…` display addresses are not chooser-returnable paths.
- **Disconnect** releases one exact logical lease. Duplicate bookmarks are separate leases; releasing one never unmounts another share or the common bridge. Busy/uncertain release stays visible until confirmed.

## Ownership, dependencies and running cost

- The network-location service owns saved metadata, immutable attempts, transient challenges, and leases. One `session-gvfs-service` owns the private bus, GVfs, backends, and the writable bridge shared with phones and cameras; there is no second owner. Persisted `Location` fields remain separate from runtime evidence.
- Both services listen only on `/run/user/<uid>/seeddesk-network-locations` and `/run/user/<uid>/seeddesk-session-gvfs`, never on abstract names ([user_service_socket.rs](../../../crates/seeddesk-service-wire/src/user_service_socket.rs)): no other account can take a name there first, and `/run`-isolated sandboxes (agent/job sandboxes, Flatpak) cannot reach them. Each admits only its own UID, each client refuses a service of another account, starting beside a live one is refused, and a leftover socket file from an ended service is replaced.
- GVfs and its backends are external host components that SeedDesk neither ships nor vendors; [`config/host-requirements.json`](../../../config/host-requirements.json) records that boundary as distribution package mappings. Protected backend executables are checked before connections.
- Owner/bus/bridge live for the session; connected shares add processes, sockets, and caches. Refresh reconciles one bounded common snapshot without per-bookmark discovery or recursive download. Scans/imports use bounded worker requests; other apps can still wait on remote I/O. Lease recovery journals only changes, retaining one bounded serialized comparison copy. These are architectural costs, not measured CPU/memory/latency guarantees.

## Validation boundary

- Rust tests cover parsing, metadata, connection policy, UI state, the write channel against a scripted backend, and turning advertisements into locations.
- Approved `vm-desktop-network-shares` (`make test-vm VM_MODE=desktop VM_CASE=network-shares`) uses owned disposable Samba and HTTPS DAV/TLS servers (masking distribution Samba before installation and refusing ambient listeners; servers and trust belong only to that run) for authentication cancellation/success, complete listings, binary/zero-length/Unicode imports, certificate refusal before trusting the run CA, the writable bridge, exact bytes in old/new app namespaces, and independent share disconnect.
- This proves neither physical NAS compatibility nor every authentication scheme, writes, NFS, discovery, share lists, or phones/cameras.
