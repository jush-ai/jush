---
status: accepted
---

# A Windows device lists its drives

## Problem

A paired Windows machine has no single filesystem root `/`: each volume starts
at its own drive letter (`C:\`, `D:\`, `E:\`). Today, opening a Windows device
in Jush's file views fails in two ways:

1.  **Frontend path handling assumes POSIX.** `packages/web-ui/src/files/paths.ts`
    splits only on `/` and prepends `/` to every path. A Windows project at
    `D:\Code\app` becomes `/D:\Code\app`, the address bar draws
    `/ › D:\Code\app`, the file tree asks the runner for `/D:\Code\app`
    and comes back empty, and dialogs reject paths that do not start with `/`.
    That part is a bug fix that lands with this work package.
2.  **There is no way to browse across drives.** A user whose home is
    `C:\Users\alex` and whose code lives on `D:\` or `E:\` opens Select Folder
    or Attach Remote File in `C:\Users\alex`, clicks Up to `C:\`, and stops
    there. Neither the runner nor the API can enumerate logical drives, so the
    user cannot discover or switch drives without knowing the letter ahead of
    time and typing it into the address bar.

## Decision

A paired Windows device exposes its logical drives (`C:\`, `D:\`, `E:\`) on
demand, and the file browser places a virtual **This PC** level above drive
roots, as Windows File Explorer and the Windows Open dialog do.

### What the user sees

#### Folder and file picker at a Windows folder

The address bar starts with **This PC**, followed by the drive root and each
folder. **Quick Access** in the left rail (and the narrow-width Places menu)
shows **Home** and **This PC** together, so neither async loading nor drive
count ever shifts the rail's layout.

```text
+------------------------------------------------------------------------------+
| [workstation v] [<][>][^] | [This PC] > [D:\] > [Code] > [app]     | [+][o]  |
+------------------+-----------------------------------------------------------+
| QUICK ACCESS     | Name                        Date Modified           Size  |
|   Home           | --------------------------------------------------------- |
|   This PC        | [dir]  src                  Today, 14:20              --  |
|                  | [file] Cargo.toml           Yesterday, 19:05      1.2 KB  |
| PROJECTS         |                                                           |
|   app            |                                                           |
|   toolkit        |                                                           |
+------------------+-----------------------------------------------------------+
| Select a folder, or use [dir] app                 [Cancel] [Select Folder]   |
+------------------------------------------------------------------------------+
```

Clicking **Up** (`Alt+Up`, `Backspace`) from `D:\Code` goes to `D:\`, and
clicking **Up** from `D:\` opens **This PC**. Clicking **This PC** in the
address bar or Quick Access goes straight there. Back and Forward move through
**This PC** as any other visited location.

#### Folder and file picker at This PC

**This PC** keeps the exact three-column grid (`1fr / 10rem / 5.5rem`) so
nothing shifts when moving between a folder and the drive list. The middle
column header reads **Free Space**, and **Up** and **New folder** stay in place
disabled.

```text
+------------------------------------------------------------------------------+
| [workstation v] [<][>][^x]| [This PC]                              | [+x][o] |
+------------------+-----------------------------------------------------------+
| QUICK ACCESS     | Name                        Free Space              Size  |
|   Home           | --------------------------------------------------------- |
| > This PC        | [hdd] C:\                   184 GB                512 GB  |
|                  | [hdd] D:\  Work             1.4 TB                2.0 TB  |
| PROJECTS         | [hdd] E:\  Media            420 GB                1.0 TB  |
|   app            | [net] Z:\                   --                        --  |
|   toolkit        |                                                           |
+------------------+-----------------------------------------------------------+
| Select a folder                                  [Cancel] [Select Folder x]  |
+------------------------------------------------------------------------------+
```

-   Drives list in letter order (`C:\`, `D:\`, `E:\`, `Z:\`), with the volume
    label shown in subtle text beside the letter when present, so typing `d`
    jumps straight to `D:\`. Without an active column sort, drives list in
    drive-letter order; an active Date Modified sort carries over as Free Space
    so the middle column keeps its sort state, and drives without known capacity
    always sort last.
-   In folder mode, confirming with nothing selected is disabled (**This PC**
    is not a directory). Selecting a drive row selects that drive root (`D:\`)
    and enables **Select Folder**; double-clicking or pressing Enter opens it.
    In file mode, selecting and confirming or double-clicking a drive opens it.
-   Clicking empty space in the address bar opens text entry (`PathInput`) with
    an empty field and Windows placeholder (`C:\path\to\folder` in the address
    bar; `C:\path\to\project` in New Project). Typing `D:` normalizes to `D:\`,
    and typing a letter completes matching drives from the device's drive list.

#### File view (`?tab=file`) on Windows

```text
+------------------------------------------------------------------------------+
| [<][>] | [This PC] > [D:\] > [Code] > [app] > [main.rs]                      |
+------------------------------------------------------------------------------+
```

-   Clicking **This PC** or the drive crumb (`D:\`) opens a `DirectoryMenu` of
    the device's drives (with the current drive marked); hovering any drive
    unfolds its root directory submenu, so files on other drives are reachable
    from the breadcrumb menu.
-   UNC paths (`\\server\share\docs`) start at `\\server\share\` with no
    **This PC** crumb above them; **Up** stops at the share root.

### Protocol and runner design

Drives have a dedicated read operation rather than overloading `FsReaddir` with
a synthetic path. `FsReaddir`, `AbsolutePath`, `protected_path`, and OS file
watches keep handling only real filesystem paths.

#### Shared protocol types (`crates/runner-protocol/src/files.rs`)

```rust
/// What kind of volume a Windows drive letter refers to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DriveKind {
    Fixed,
    Removable,
    Network,
    Optical,
    Ram,
    Other,
}

/// One logical drive of a Windows device (`C:\`, `D:\`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[garde(allow_unvalidated)]
pub struct Drive {
    /// Drive root path: uppercase ASCII letter, colon, and backslash (`C:\`).
    pub path: String,
    /// Nonempty volume label when reported by the system, such as `Work`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub kind: DriveKind,
    /// Total capacity in bytes, when reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub size: Option<u64>,
    /// Free bytes available to the user, when reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub available: Option<u64>,
}
```

#### Runner wire and direct channel (`crates/runner-protocol`)

-   **Wire** (`crates/runner-protocol/src/wire/messages.rs`): add
    `Inbound::FsDrives { id: String }` and `FsResult::Drives(Vec<Drive>)`.
    Increment `wire::VERSION` from `70` to `71`.
-   **Direct channel** (`crates/runner-protocol/src/direct.rs`,
    `crates/runner/src/direct.rs`): add
    `ChannelHeader::Drives { conversation: String, cwd: String }` and
    `DrivesListed { drives: Vec<Drive>, read_at: ReadAt }`, handled by
    `DeviceOperations::drives`.

#### Windows enumeration (`crates/runner-device/src/fs.rs`)

-   On Unix, `drives()` returns an empty `Vec`.
-   On Windows, `drives()` runs on `spawn_blocking` using `windows-sys`:
    1.  Sets `SetThreadErrorMode(SEM_FAILCRITICALERRORS, &mut previous)` with a
        drop guard that restores `previous`, so empty optical or removable
        drives never open a modal "Insert disk" dialog on the remote desktop.
    2.  Calls `GetLogicalDrives()` (returning `io::Error::last_os_error()` when
        the returned mask is `0`) and iterates bits `0..26` (`A:\` .. `Z:\`),
        giving deterministic drive-letter order.
    3.  Calls `GetDriveTypeW` for each present letter, skipping
        `DRIVE_NO_ROOT_DIR`.
    4.  For `DriveKind::Network` (`DRIVE_REMOTE`), returns immediately with
        `label: None, size: None, available: None` without calling
        `GetVolumeInformationW` or `GetDiskFreeSpaceExW`, so an unreachable
        mapped SMB share never stalls enumeration for tens of seconds.
    5.  For `Fixed`, `Ram`, `Removable`, and `Optical`, reads the volume label
        (`GetVolumeInformationW`) and space (`GetDiskFreeSpaceExW`). When a
        `Removable` or `Optical` drive fails `GetVolumeInformationW` with
        `ERROR_NOT_READY` (no media inserted), it is omitted, matching File
        Explorer's default "Hide empty drives". Any other error (such as
        `ERROR_ACCESS_DENIED` on a BitLocker-locked fixed drive) keeps the
        drive with `label: None, size: None, available: None`.

#### Backend HTTP (`crates/web-api-protocol`, `crates/backend-http`, `crates/runner-client`)

-   `RemoteDevice::list_drives(&self) -> Result<(Vec<Drive>, ReadAt), DeviceError>`
-   Web API routes returning `DeviceDrives { drives: Vec<Drive> }` with the
    `X-Jush-Read-At` header:
    -   `GET /devices/{id}/fs/drives`
    -   `GET /conversations/{id}/fs/drives`
    -   `GET /conversations/{id}/devices/{device}/fs/drives`

#### Frontend (`packages/web`, `packages/web-ui`, `packages/web-gallery`)

```ts
export type FileBrowserDriveKind = 'fixed' | 'removable' | 'network' | 'optical' | 'ram' | 'other'

export interface FileBrowserDrive {
  path: string
  label?: string
  kind: FileBrowserDriveKind
  size?: number
  available?: number
}

export interface FileBrowserSource {
  // ...existing members...
  listDrives?(): Promise<FileBrowserDrive[]>
  showDrives?(): Showing<FileBrowserDrive[]>
}
```

-   **Cache without OS watches:** `DeviceFiles` (`packages/web-ui/src/files/file-cache.ts`)
    adds `kind: 'drives'` with no watch subscriptions (`subjects() => []`).
    Reopening **This PC** renders the cached drives immediately (no flash or
    layout shift) and re-reads quietly on show so newly attached USB or network
    drives appear without background polling.
-   **UI location representation:** `FileBrowser.vue` tracks
    `location: string | null`, where a string is a real normalized device path
    and `null` is **This PC** (only entered when `source.showDrives` exists).
    `FileBrowserAddressBar.vue` takes `path: string | null`, and
    `DirectoryMenu.vue` lists drives when `path === null`. No synthetic path
    string ever crosses `FileBrowserSource.list` or enters a real path API.
-   **Windows path arithmetic:** `packages/web-ui/src/files/paths.ts` aligns
    with `crates/device-paths/src/lib.rs` (drive roots `C:\`, UNC roots
    `\\server\share\`, `\` separator, uppercase drive letters, case-preserving
    segments, case-insensitive comparison, `~\` home shorthand, `isValidEntryName`
    rejecting `\`). `packages/web-ui/src/files/memory-source.ts` and
    `packages/web-gallery` gain a live online multi-drive Windows specimen.

### Ownership and compatibility

-   Nothing is stored on disk or in the database; drive lists live only in
    memory in `DeviceFiles`.
-   Runners match the backend's release before opening the socket
    (`wire::VERSION` `70 -> 71`).
-   An older web page never requests `/fs/drives` and behaves as before. A
    source without `showDrives` (all POSIX devices, read-only attachment
    sources) shows no **This PC** crumb or Quick Access item.

## Spike

Probed Win32 `GetLogicalDrives()`, `GetDriveTypeW()`, `GetVolumeInformationW()`,
and `GetDiskFreeSpaceExW()` with `SetThreadErrorMode(SEM_FAILCRITICALERRORS)`
on Windows:

-   Enumerating multiple local volumes (including labeled, non-ASCII-labeled,
    and unlabeled drives) completed in under 1 ms total.
-   Directory enumeration of `C:\` (including kernel-locked system files such as
    `pagefile.sys` and NTFS junctions) succeeds via `FindFirstFileW`-backed
    `std::fs::read_dir` / `DirEntry::metadata()`, whereas `GetFileAttributesW`
    fails with `ERROR_SHARING_VIOLATION` on swap/page files.
-   Under Windows' UAC split-token model, an elevated runner sees drives mapped
    in its own logon session; network drives mapped only in a separate
    unelevated logon session are not visible to it.

## Prior art

-   **Windows File Explorer and Common Item Dialog**: Places a virtual
    **This PC** container above drive letters, reachable via Up from a drive
    root, the leading breadcrumb, and Quick Access in the navigation pane, with
    Size and Free Space columns. We follow this interaction directly.
-   **[Yazi](https://github.com/sxyazi/yazi/blob/main/yazi-fs/src/mounts/windows.rs)**
    (PR [#4412](https://github.com/sxyazi/yazi/pull/4412), Windows drives
    view): Uses `SetThreadErrorMode(SEM_FAILCRITICALERRORS)`,
    `GetLogicalDrives()`, `GetDriveTypeW()`, `GetVolumeInformationW()`, and
    `GetDiskFreeSpaceExW()`, and lets users step up from `C:\` into a drives
    view. We follow the same Win32 calls, departing by skipping volume/space
    probes on `DRIVE_REMOTE` so offline network drives never stall listing, and
    by omitting `FindFirstVolumeW` partition scanning because users browse by
    drive letter.
-   **[RustDesk](https://github.com/rustdesk/rustdesk/blob/master/libs/base/src/fs.rs)**:
    Overloads `read_dir("/")` on Windows with `GetLogicalDrives()` and returns
    `DirDrive` entries. We depart by adding a dedicated `FsDrives` RPC instead
    of overloading `/`, because `/` means "root of the current drive" on
    Windows and overloading it conflicts with `FsReaddir`, `AbsolutePath`, and
    OS file watches.
-   **[Eclipse Theia](https://github.com/eclipse-theia/theia/blob/master/packages/core/src/node/env-variables/env-variables-server.ts)**
    ([`LocationListRenderer`](https://github.com/eclipse-theia/theia/blob/master/packages/filesystem/src/browser/location/location-renderer.tsx)):
    Uses a separate `getDrives()` RPC backed by `drivelist` (which spawns OS
    utilities and misses mapped network drives) and appends drives to a
    `<select>` dropdown. We depart by calling Win32 directly in-process and
    rendering drives in the main list and breadcrumbs.
-   **[VS Code](https://github.com/microsoft/vscode/blob/main/src/vs/workbench/services/dialogs/browser/simpleFileDialog.ts)**:
    Remote QuickPick file dialog has no drives view (`..` stops at `C:\`,
    requiring manual entry of `D:\`). We depart so users can discover and
    switch drives without memorizing letters.

## Alternatives

-   **Overload `FsReaddir` with `path = "/"` or `path = ""`**: `/` is a valid
    Windows path resolving to the current drive's root; `""` violates
    `AbsolutePath` and `command-sdk::paths::resolve`; `DirectoryEntry` cannot
    express drive kind or free/total capacity cleanly; and virtual paths would
    leak into file-watch subscriptions.
-   **Report drives in `Hello` or on the periodic `Usage` timer**: `Hello` goes
    stale when USB or mapped drives appear after connect; polling on a timer
    wakes sleeping hard drives and breaks Jush's rule that nothing filesystem-
    related is read on a timer.
-   **List every drive directly in the left sidebar rail**: Async loading of
    drives would push **Projects** downward after open (breaking the no-layout-
    shift rule), and machines with many drives would crowd projects off the
    narrow rail.
-   **Use `sysinfo::Disks` (`FindFirstVolumeW`)**: Misses mapped network drives
    (`Z:\`), `subst` drives, and virtual filesystems (WinFsp, Dokan).

## Open questions

None.
