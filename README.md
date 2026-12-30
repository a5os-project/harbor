<h1 align="center">
  <img src="https://raw.githubusercontent.com/a5os-project/.github/main/profile/assets/banners/harbor.webp" width="100%" alt="Files">
</h1>

<p align="center">
  <a href="#open-files-and-folders">Open files</a> ·
  <a href="#open-a-downloaded-archive">Archives</a> ·
  <a href="#preview-a-selection">Preview</a> ·
  <a href="#everyday-workflows">Workflows</a> ·
  <a href="#build-and-installation">Build</a>
</p>

Files is the default file manager for A5OS. It is an independent Rust application built on GTK 4, libadwaita and GIO. It contains no Nautilus source code and runs without linking to Nautilus. Desktop services, toolkits, system artwork and Rust dependencies retain their own licenses.

![Files showing the Pictures folder with the preview pane open](https://raw.githubusercontent.com/a5os-project/a5os/main/artwork/previews/files.png)

The launcher, dock, windows and search results use **Files**. The project keeps the command `harbor`, desktop ID `io.github.andershfranzen.Harbor`, package `a5os-harbor` and existing configuration paths so upgrades preserve settings, bookmarks and desktop associations.

## Open files and folders

Launch **Files** from the app grid or run `harbor ~/Documents`. An open tab for that folder is reused. Multiple locations open as tabs in a new window. A local regular file is selected in its parent folder. Recognized archives have a dedicated opening dialog.

| Task | Shortcut |
| --- | --- |
| Edit location and complete a path | Ctrl+L, then Tab |
| New tab or window | Ctrl+T or Ctrl+N |
| Close or reopen tab | Ctrl+W or Ctrl+Shift+T |
| Split or merge panes | F3 |
| Switch pane | F6 |
| Compare folders | Ctrl+Shift+F3 |
| Transfers | Ctrl+Shift+Y |
| Save workspace | Ctrl+Shift+S |
| Workspaces, saved searches and tags | Ctrl+Alt+W |
| Project | Ctrl+Shift+P |
| Parent, back or forward | Alt+Up, Alt+Left or Alt+Right |
| Search this folder | Start typing or press Ctrl+F |
| Search Home in a new tab | Ctrl+Shift+F |
| Show a selected result in its folder | Ctrl+Shift+R |
| Grid or list | Ctrl+1 or Ctrl+2 |
| Show hidden files | Ctrl+H |
| Select by pattern | Ctrl+S |
| New folder | Ctrl+Shift+N |
| Rename selection | F2 |
| New folder with selection | Ctrl+G |
| Toggle the preview pane | F8 |
| Larger preview or properties | Space or Alt+Enter |
| Previous or next preview | Left or Right |
| Full-screen preview | F or F11 |
| Bookmark | Ctrl+D |
| Copy location | Ctrl+Shift+C |
| Undo or redo | Ctrl+Z or Ctrl+Shift+Z |
| Keyboard shortcuts | F1 |

Use the up arrow beside Back and Forward to visit the parent folder. Click the current folder name or press **Ctrl+L** to edit the path. Click a parent folder in the path to go there. The default list hides less important columns as the pane narrows and brings them back when there’s room. Custom column choices stay in place.

In the [Home grid](docs/grid.png), the marks on special folders match the sidebar. On A5OS, `~/Projects` gets a code symbol when it has the default folder icon. [File icons](docs/file-types.png) distinguish common formats even when thumbnails are off. To choose a custom icon for a local folder, open **Properties** and click its icon.

An [empty folder](docs/empty-folder.png) and [empty Trash](docs/empty-trash.png) have distinct illustrations. If [a search returns no results](docs/no-results.png), try a shorter name or clear the filters.

Use `harbor --select PATH...` to reveal items grouped by parent folder, `harbor --new-window PATH` for another window, and `harbor --quit` to close browser windows. The `--file-manager` option requests the freedesktop FileManager1 name when available. Adding `--no-default-window` starts the service without opening Home. Together these flags keep the desktop interface available between windows until you quit Files.

## Work with two folders

Press **F3** to open the selected folder in a second pane. With no folder selected, the new pane opens at the current location. Each pane has its own tabs, selection and navigation history. Click a pane or press **F6** to switch. Use the arrow above a pane to copy its selection across, or open its menu for **Move to Other Pane** and **Link Scrolling**. Press **F3** again to merge the tabs.

**Compare Folders** starts with the active pane as the source. It includes hidden items and checks names, sizes and modification times. For equal-size files, timestamps with limited precision or from remote folders can differ by up to two seconds and still match. Choose **Verify file contents** for a byte-level comparison using BLAKE3. This also reads matching files, which can take time on a remote share. Review the differences and select missing items to copy. You can reverse the direction. Existing items stay in place. Unreadable subfolders appear as unavailable. One **Copy Missing** selection runs as a single transfer and shares an Undo entry where supported. The comparison stops after 50,000 entries or 96 levels of matching folders.

## Transfers

Press **Ctrl+Shift+Y** to see current operations and the last 32 results across windows. Pause and resume local copies and downloads, or cancel individual transfers. A paused copy retains its slot and file reservations. Resume or cancel it before starting Undo, Redo, Restore or Empty Trash. Speed and remaining time describe the current file when the backend reports progress. **Retry** starts at the first unfinished top-level item of a failed or cancelled copy. It asks again about conflicts.

Use **Start Next** to move a waiting copy to the front of the queue. Open **Copy settings** in Transfers to limit parallel copies, set an approximate speed limit for local copies and downloads, or compare the contents of local copies before publishing them. These options apply for this session. Uploads and server-side transfers use the backend’s own speed. Verification compares file contents and does not check the physical storage medium.

**Recover local copies** stays enabled until you turn it off. Files keeps private requests for ordinary local copies under `$XDG_STATE_HOME/harbor/transfers`. After an interruption, open Transfers to review or forget them. If a partial copy remains in the destination, you can open its hidden staging folder to inspect the data. Forgetting the request leaves partial files in place. Recovery skips changed top-level items and existing outputs. It never automatically retries an operation or replays a move. Run Compare Folders again to retry a comparison.

## Workspaces and A5OS tools

- **Tools → Save Workspace** remembers this window’s panes, tabs, pinned tabs, active locations and searches. Restore a named workspace in a new window from **Tools → Workspaces**. Restoring a workspace opens its remote folders. Select a disconnected tab to sign in if prompted.
- **Save Search** remembers the folder, search terms and filters. Choose a saved search in **Workspaces** to run it again. For a hand-picked collection, select local items, choose **More Actions → Tags** and pick one or more colors. Tagged items appear in **Workspaces**. Searches, tags and layouts are stored in the user's private Files settings.
- **Tools → Project** shows the Git branch and local changes on demand. Open the project in a terminal, reveal a changed file or open its README with A5OS Editor when installed. This read-only status check ignores system and user Git configuration. Files declines to run status when the repository configures external clean or process filters.
- **Tools → Storage Analysis** shows logical sizes by type, large files and folders, and empty folders. It includes hidden files and skips symlinks and other mounts. **Find Duplicates** reads same-size candidates on request, up to 32 GiB. Nothing is deleted. **Disks** opens A5OS Disks for drive details.
- **Tools → Cloud Folders** shows folders and sync status from running clients that implement the freedesktop CloudProviders interface. Reopen the view to refresh status.
- **More Actions → Previous Versions** looks for a selected local file in readable Snapper and ZFS snapshots and for an editor backup ending in `~`. Choose a version and a destination to copy it. Files checks up to 512 snapshots per location and displays up to 100 versions.
- **More Actions → Send to Device** offers Bluetooth Transfer when installed, Bluetooth pairing through A5OS Settings, and confirmed Taildrop sends to compatible online Tailscale devices.

## Open a downloaded archive

Open a ZIP, 7z, RAR or TAR from another app, or run `harbor ~/Downloads/Project.zip`. Files opens the containing folder and offers **Extract Here**, **Extract to…** and **Close**. The preview shows up to five entries when available. It skips remote content and encrypted headers. Opening or dismissing the dialog extracts nothing. Password and conflict prompts appear only after you choose to extract.

Choose **Browse…** or right-click a supported local archive and choose **Browse Archive…**. Open a folder, search by name, preview up to 256 KiB of text or extract a single file to a local folder. Individual extraction saves a private copy without replacing existing files and supports Undo. Links and special files are listed but cannot be opened or saved. **Test** reads regular files and reports skipped links. Browsing supports ordinary unencrypted ZIP, 7z, RAR and common TAR variants, up to 50,000 entries and 8 GiB of data. Use the full extraction workflow for password-protected or multipart archives.

Several archives in one folder share a single prompt. Mixed files and folders retain the usual tab behavior. **Show in Folder** and `harbor --select` always reveal the selection without an extraction prompt. The **Extract archives when opened** preference applies to opening items inside Files.

The desktop entry advertises these MIME types alongside `inode/directory`. The standalone installer leaves your current defaults in place.

| Archives | MIME types |
| --- | --- |
| ZIP, 7z and RAR | `application/zip`, `application/x-7z-compressed`, `application/vnd.rar` |
| TAR, gzip and bzip2 TAR | `application/x-tar`, `application/x-compressed-tar`, `application/x-bzip2-compressed-tar` |
| XZ and Zstandard TAR | `application/x-xz-compressed-tar`, `application/x-zstd-compressed-tar` |
| Lzip, LZ4, LZMA and Unix compress TAR | `application/x-lzip-compressed-tar`, `application/x-lz4-compressed-tar`, `application/x-lzma-compressed-tar`, `application/x-tarz` |

Files uses the filename suffix to select an archive reader. Packages, comics, Java archives and disk images keep their normal opening behavior. Unsupported compression methods can prevent extraction.

## Preview a selection

The [thumbnail grid](docs/thumbnails.png) can crop the edges of photos and videos to align them. Document thumbnails show the whole page. If a thumbnail is unavailable, Files shows the file type icon.

Select a file in the [grid](docs/grid.png) or [list](docs/list.png) and press **Space** for a quick preview. Select several items to see the count and combined size when available.

The [preview pane](docs/preview.png) starts hidden. Press **F8** or choose **Show Preview Pane** from the main menu to have it follow single selections. The setting applies across windows and persists between sessions. Use the arrows in the pane to step through the folder. In a narrow window, the pane overlays the file view.

- Use the three-dot menu beside the file name to open the file, view its properties or copy a photo color as a hex value. The pane shows image dimensions. **Properties** includes camera information when available.
- Page through PDFs, read text and code, or inspect extracted text from OpenDocument and Office Open XML files. Office previews omit layout and images. Audio and video wait for you to start playback.
- A folder shows an item count up to 100. Supported archives show up to five entries without extracting anything. A partial listing is labeled. Encrypted headers stay private.
- Remote locations show basic file information on selection to avoid downloading each file you pass. Press Space to request a larger preview. Available formats depend on the backend, file size and installed tools.

## Inspect properties

Right-click a file or folder and choose **Properties**, or press Alt+Enter. The [properties pane](docs/properties.png) works even with automatic previews switched off. Press Escape to return to the preview or file list.

Folder size includes nested files on the same filesystem. Hover over the size for exact bytes. Select several items for their combined size. Changing the selection or closing the pane stops the calculation. Storage, ownership, permissions and available actions depend on the location and access rights.

## Machines and drives

Select **Browse Network** to discover servers and shared folders. Discovery runs asynchronously so you can leave the view while it loads. Choose **Connect to Server…** for a one-time connection, or **Add Server…** to save a name, icon and address. The [sidebar menu](docs/network.png) also opens the connection dialog. **Network Settings** opens the corresponding A5OS Settings panel when available.

Files shows connection progress and lets you cancel or retry. A lost connection can trigger one automatic retry while connecting. Authentication stays with GVfs. Saved addresses exclude passwords and query parameters. If you enable **Keep a listing for offline viewing**, Files stores up to 100 visible names from the last successful listing in `$XDG_CONFIG_HOME/harbor/servers.json`. File contents stay on the server. Edit the server to disable the listing or forget the profile.

If the local Tailscale client is connected, its machines appear below **Browse Network**. Online machines have green dots. Expand **Offline** to see the rest. The screenshot uses fictional names. Select a machine to open its filesystem over SFTP or middle-click to open a tab. Right-click or press Shift+F10 for SMB, **Connect As…** or **Copy IP Address**.

Files reads the local `tailscale status --json` about every ten seconds while windows are open. Discovery never probes remote ports or mounts shares. The chosen machine needs a reachable SFTP service or SMB share and permission for your account. GVfs handles authentication. Set `HARBOR_DISABLE_TAILSCALE=1` before starting the application to turn discovery off.

Empty card readers stay hidden until a card is inserted, unless the drive needs to be started or checked for media manually. Right-click a storage device for the controls its driver supports, including mount, unmount, unlock, lock, check for media, start, stop and eject.

## Everyday workflows

- **Views**. New profiles start in List. Open [View Options](docs/layout.png) in the toolbar to switch between List and Grid, sort or zoom. Existing settings are preserved. Choose **Remember View for This Folder** to keep a local folder’s layout, zoom, list columns and sort order separate. **Use Shared View Settings** clears its override. Configure thumbnails, captions, item counts and expandable lists in Preferences. Folder and layout transitions follow the desktop animation preference.
- **Search**. Start typing in a folder or choose **Search This Folder** from the main menu. Press **Esc** to return to the folder. Search words in any order. Files highlights matching words in names and shows the result count and folder above the list. Press **Down** to select the first result. With a result selected, type to start a new search, press **Ctrl+F** to edit the query or choose **Show in Folder** to reveal the selection. [Filter by general category](docs/search.png) or search the list of registered MIME types. Select a relative period or calendar day using modified, created or accessed dates. Filters work without a filename query. Turn on **File contents** for indexed and local document text.
- **Transfers**. Within the same filesystem a drag normally moves items. A different filesystem normally gets a copy. Use Ctrl to copy, Shift to move, Ctrl+Shift to link or Alt to choose. Holding over an unselected folder opens it when enabled. Independent transfers can run together. The progress menu shows the current file and item count for each operation and lets you cancel one at a time. On desktops supporting LauncherEntry, the Files icon shows average progress for active jobs with known sizes. Windows share undo history. Wait for active transfers to finish before undoing or restoring items. Closing the browser lets an active operation finish in a separate progress window.
- **Organization**. Drag items onto **Favorites** or choose **Add to Favorites**. Right-click Favorites for a one-time **Import GNOME Favorites…** or choose **Follow GNOME Favorites…** for ongoing one-way updates. Removing a followed favorite only hides it here. Stopping updates keeps favorites you added in Files. Bookmark edits update the shared GTK list. Drag bookmarks to reorder them.
- **Rename**. Select multiple files and press F2. Use a pattern such as `Trip ###` or replace text. Number by selection, filename or available dates. The Add menu offers shared tags such as artist and photo capture date. Check the preview before applying.
- **Archives**. Inside Files, open a ZIP, TAR, 7z or RAR to extract it next to the original. This can be disabled in Preferences. Use **Open With** to choose an archive viewer. Choose **Extract to…** or **Compress to…** for another folder, including remote destinations. Remote output needs local temporary space and a server that supports renaming without overwriting an existing item. ZIP and 7z support password protection. To extract multipart files, keep all parts together and select the first RAR volume, a `.001` part, or the `.z01` or final `.zip` of a spanned ZIP set.
- **Scripts**. The Scripts menu discovers executables under `$XDG_DATA_HOME/harbor/scripts` and `$XDG_DATA_HOME/nautilus/scripts`. Run only scripts you trust. Files runs them as your user with local selections as arguments. It supplies `NAUTILUS_SCRIPT_SELECTED_FILE_PATHS`, `NAUTILUS_SCRIPT_SELECTED_URIS` and `NAUTILUS_SCRIPT_CURRENT_URI`.

![Files with the preview pane enabled](docs/preview.png)

## Optional native extensions

Place a **trusted** GNOME 4.1 file manager provider (`.so`) in `$XDG_DATA_HOME/harbor/extensions-4/` (normally `~/.local/share/harbor/extensions-4/`) and restart Files. Remove it and restart to disable it. System extension directories are never scanned automatically.

A separate Rust helper implements the provider interfaces for actions, properties, metadata, emblems and list columns. Each query runs in a new process. Providers run with your user permissions and can access your files. The process boundary is **not a sandbox**. Plugins that require persistent state, a language runtime or direct access to Nautilus internals may not work.

## Build and installation

Use Rust 2024 edition tooling and the checked-in lockfile. On Debian 14, install `cargo`, `rustc`, `pkg-config`, `libgtk-4-dev`, `libadwaita-1-dev`, `libarchive13t64` and `desktop-file-utils`. Files targets GTK 4.16 or later, libadwaita 1.6 or later and Linux libarchive.so.13.

GVfs and its backends provide network browsing, Recent, mounts and Trash. The GNOME desktop thumbnail factory uses installed thumbnailers and the desktop cache. Optional tools include Poppler utilities for PDF text, metadata and previews, ffprobe for media tags, GTK media backends and codecs for playback, TinySPARQL and LocalSearch for indexed content, and the Tailscale CLI for device discovery.

```sh
cargo build --locked --release
./install.sh
```

The standalone installer writes `~/.local/bin/harbor` and its private helper in `~/.local/lib/harbor/` and registers its launcher, icon, GNOME Shell search provider and D-Bus service under the user data directory. It leaves the existing default folder handler in place. Files settings, favorites and tracking records live in `$XDG_CONFIG_HOME/harbor`, normally `~/.config/harbor`. Explicit bookmark edits write `$XDG_CONFIG_HOME/gtk-3.0/bookmarks`. Importing favorites reads a disposable copy of the GNOME database.

For distribution, run `./a5os build` from the [A5OS root](https://github.com/a5os-project/a5os/blob/main/README.md). The [Debian builder](https://github.com/a5os-project/a5os/blob/main/packages/a5os-harbor/build-deb) stages `/usr/bin/harbor`, `/usr/lib/harbor/harbor-extension-host` and the desktop files. `a5os-desktop` depends on `a5os-harbor` and supplies the A5OS session's folder association, dock pin, search defaults and FileManager1 activation. A folder named Desktop remains accessible from Home and can be bookmarked like any other folder. A user’s explicit preferences override system defaults.

### Graphics driver updates

After an NVIDIA update, the loaded kernel module and installed graphics libraries can have different versions until you reboot. On A5OS with GTK 4.24 and Wayland, Files uses software rendering for new windows and file dialogs when it detects this mismatch. An explicit `GSK_RENDERER` setting takes precedence. The fallback stays local to Files. Reboot after the update completes to load the matching driver.

## Portal file dialogs

The Debian package registers the `harbor` backend for `org.freedesktop.impl.portal.FileChooser`. When the session selects it, D-Bus starts `/usr/bin/harbor --portal` separately from Files. The standalone installer leaves the session's portal configuration alone.

[Open](docs/open.png), Attach and [Save](docs/save.png) reuse the Files list, breadcrumbs, local bookmarks and appearance. Use **Alt+Left** and **Alt+Right** to go back and forward, **Alt+Up** to visit the parent folder and **Ctrl+L** to enter a path. Press **Ctrl+H** to show hidden files and **Ctrl+Enter** to accept.

When an app allows multiple selections, use **Ctrl** or **Shift** while selecting. Save asks before replacing an existing file. Saving several attachments at once chooses a destination and adds a number to conflicting names.

Only the desktop portal can request a dialog or close its request. Files returns local file URIs to the broker, including paths on mounted storage. The broker handles sandbox permissions and document exports. The chooser does not load file manager plugins, launch files or write the selected documents.

## Verification

Run the following from the `harbor/` directory. On workstations with `agent-job`, prefix the build and suite commands with it.

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
dbus-run-session -- cargo test --locked
cargo test --locked isolated_trash_round_trip -- --ignored
cargo test --locked gvfs_archive_round_trip -- --ignored
cargo build --locked --release
shellcheck -x install.sh tests/*.sh
tests/cut.sh
tests/places.sh
tests/jobs.sh
for mode in basic groups filters content archive folder-view remote remote-auth remote-archive hover preview; do
    tests/desktop.sh target/release/harbor "$mode"
done
for test in defaults integration network split tools bus-loss portal portal-wayland drops wayland wayland-drop inspector properties layout tailscale tailscale-sftp extensions extension-ui archive-open archive-password gnome-stars; do
    tests/"$test".sh target/release/harbor
done
(cd .. && ./a5os build && bash tests/harbor-default.sh)
```

The Trash, GVfs, clipboard, sidebar and jobs commands exercise the opt-in Rust tests. They cover reduced motion, large collections, bounded thumbnail decoding, network navigation during delayed mounts, queued transfers, first paint and live bookmark changes.

Run `tests/startup.sh target/release/harbor` to measure a fresh profile and five warm launches. Use `WARM_RUNS` to change the sample count. The test records window mapping, the first frame matching the settled filename column, reopening with FileManager1 running, keyboard selection and copy latency, proportional memory and idle CPU. It uses seven local entries, private Xvfb, Cairo at 1× and a GTK 3 Python observer. It excludes drive discovery through GVfs and leaves the system disk cache intact.

Run `tests/cut.sh --release` for five timings with 8,000 empty ZIP files. The collection test measures list loading, the extraction eligibility check for 500 selected rows, one preview selection step and a filename search. It excludes window rendering, preview decoding and extraction.

Desktop tests create temporary homes and private D-Bus sessions. The X11 suite requires Xvfb, xauth, Openbox, xdotool, xprop, xmessage, PyGObject, Python Cairo, Poppler and ImageMagick. Extension fixtures require a C compiler, binutils and GIO development files. The sidebar test uses a stub Tailscale CLI and local VFS. The SFTP test runs an isolated loopback server and requires rootless Podman, OpenSSH client, GVfs backends and `python3-asyncssh`. The UI tests also require AT-SPI. For screenshots set `HARBOR_SCREENSHOTS` to an absolute output directory. Network tests use a disposable loopback WebDAV server. The tools test uses Git, a private CloudProviders service and stand-ins for A5OS apps and Taildrop. The Wayland tests run headless GNOME Shell with private Mutter input and AT-SPI. The defaults tests expect the surrounding A5OS project.

## GNOME Files 51 compatibility

The tests cover the workflows below. Complete feature parity has not been established.

| Area | Implemented workflows | Known limits or further verification |
| --- | --- | --- |
| Navigation | Windows, tabs, folder reuse, paths, history, bookmarks, grid and expandable lists, per-folder views | Manual screen-reader review and uncommon keyboard layouts remain outstanding. |
| Search | Multiword names, recursion policy, date and type filters, indexed text, local text, PDF and Office text | Local scans bound text prefixes, PDF inputs and extracted PDF text to 128 MiB each, with time limits. Office documents have a 32 MiB input and 8 MiB XML limit. Index coverage varies. |
| Shell search | Ranked recursive matches, GIO names and icons, cancellation, launch and reveal | At most 24 results within a 450 ms walk plus up to 150 ms for optional index lookup. Direct Shell content fallback covers text up to 2 MiB. |
| Organization | Shared GTK bookmarks, Favorites, Recent, Trash, templates, batch rename, date and media tokens | GNOME favorites import and following are one-way. Offline move recovery searches a limited area and needs an unambiguous file identity. |
| Operations | Copy, move, cut feedback, links, conflicts, folder merge, progress, cancellation, undo and redo | Overlapping writes are protected. History and Trash operations require idle workers. Undo depends on backend identity and Trash support. Permanent deletion is irreversible. Cancellation can leave completed items. |
| Archives | Password-protected ZIP and 7z, TAR variants, encrypted RAR extraction, multipart sets, standalone streams and other libarchive readers | No RAR or multipart creation. Links and special entries are refused during extraction. Remote output requires local staging and server rename support. |
| Properties and preview | Recursive folder sizes, permissions, ownership, filesystem capacity, media and document metadata, app selection, custom icons, single-click pane, multipage PDF preview and copyable colors | Capabilities depend on permissions, codecs, backend and file type. |
| Networking and devices | GVfs browsing and authentication, WebDAV transfers, Tailscale device discovery and drive controls | Physical drives, encrypted volumes and live Tailscale SFTP or SMB connections need hardware or service tests. |
| Desktop integration | FileManager1, SearchProvider2, a names-only `FileNames` search for other programs, executable scripts, X11 and native GTK Wayland file drops in both directions | Native 4.1 providers are opt-in. Persistent notifications, live property models and other third-party extensions need individual verification. |

![Batch rename preview](docs/rename.png)

![Expanded folder in list view](docs/tree.png)

---

Part of [A5OS](https://github.com/a5os-project/a5os), a keyboard-first GNOME desktop on Debian 14. [Report a bug](https://github.com/a5os-project/a5os/issues/new/choose) or read [how to contribute](https://github.com/a5os-project/.github/blob/main/CONTRIBUTING.md).
