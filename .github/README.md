<!-- markdownlint-disable MD033 MD041 -->

<div align="center">
  <img width="96" src="../assets/header-logo.png" alt="Logo">
</div>

<div align="center">
  <strong>mint-notag-plus</strong>
</div>

<p align="center">
  <em>Third-party mod integration tool for Deep Rock Galactic.</em>
</p>

## About

`drg-mint-notag-plus` (`mint-notag-plus`) is a fork of [trumank/mint](https://github.com/trumank/mint), building upon the changes from [Strappazzon/drg-mint-notag](https://github.com/Strappazzon/drg-mint-notag) (`v0.3.4`) with additional quality-of-life enhancements.

It focuses on faster mod-list organization, tag filtering, pending mod update workflows, local update timestamps, fixed in-game server-browser mod lists, and optional `[MODDED]` lobby tagging while remaining drop-in compatible with existing `mint-notag` profiles and configuration (using the same `mint` config and cache directories).

## What's New in `mint-notag-plus`

Changes since [`Strappazzon/drg-mint-notag` @ `v0.3.4`](https://github.com/Strappazzon/drg-mint-notag/releases/tag/v0.3.4):

- **Game Libraries: Deep Rock Galactic & DRG: Rogue Core**
  - Added a persisted **DRG / DRG: Rogue Core** selector in the top bar; Rogue Core keeps its own PAK path, local mod list, and managed deployment under `Content/Paks/~mint-rogue-core` with manifest-owned uninstall (experimental; verify in-game before release)
- **Local Mod Storage**
  - Added an optional **Move local mods on import** setting (off by default) that relocates imported local PAKs and ZIPs into a configurable local mods folder (default: `<data dir>/local-mods`, separated per game) using verified copies with no overwrites; folder controls (Browse / Default / Open) live under `Settings -> App Data`
- **Profiles & Groups and Profile Transfer**
  - Added a **Profiles & groups** window for creating, renaming and duplicating DRG profiles and shared mod groups, attaching groups, and moving selected members, plus metadata-only JSON profile export/import
- **DLL Mods (UE4SS)**
  - Added a **DLL mods** window for installing trusted C++ plugins into an existing UE4SS `Mods` folder (explicit trust confirmation, PE header check, no overwrites, `enabled.txt` markers); no runtime is bundled or installed
- **Settings**
  - Added a window-size reset and made settings content scroll in short windows so `Save` stays visible
- **In-Game Server Browser Mod List & Optional `[MODDED]` Prefix**
  - Backported the rebuilt server-browser mod list tooltip widgets and native session mod-list reader from [`trumank/mint`](https://github.com/trumank/mint), fixing `"ERROR"` entries when hovering over modded MINT lobbies in the server browser
  - Added an **Enable MODDED Tag** switch under `Settings -> App Behavior` (off by default) to manually re-enable the `[MODDED]` server name prefix when hosting with gameplay-changing mods
- **Tag Include / Exclude Filter (`Filter` menu)**
  - Filter the mod list by including (`+`) or excluding (`-`) mod.io tags (`Verified`, `Approved`, `Sandbox`, `RequiredByAll`, `Optional`, `QoL`, `Gameplay`, `Audio`, `Visual`, `Framework`)
  - Supports matching `All` or `Any` included tags (with excludes always taking precedence)
  - Quickly reset active filters via the `Clear` button or by right-clicking `Filter`
- **Pending Update Detection & Confirmation**
  - `Update cache` detects mods with newer mod.io files not yet downloaded on your PC
  - Marks mods with pending updates using a green upward arrow beside the mod name
  - Changes `Apply changes` to `Update mods (#)` when enabled mods in the active profile have pending updates, opening a confirmation window listing clickable links to every mod being updated
- **Local "Last Updated" Timestamps & Sorting**
  - Permanently shows how long ago each mod was last downloaded or updated locally (`< 24h` in hours, `>= 24h` in days) to the left of the provider icon
  - Added `Sort by -> Last Updated` to sort mods by local download/update time
- **Unified `⋯` Mod Options Menu**
  - Consolidated Load Priority, View Details, Notes, and Add Missing Dependencies into a single three-dot (`⋯`) button per mod row
  - Highlights the button and dots in orange when enabled mods have missing dependencies
  - Supports **Ignore / Unignore** per specific missing dependency in each profile (useful when one mod intentionally replaces another, such as Unified UI replacing Mod Hub)
- **Integration & UI Fixes**
  - Preserves Load Priority ordering during concurrent mod fetches and linting (backported `4efb24d`, with matching priority sorting in CLI `profile` and `lint` commands)
  - Hardened `mod.io` URL parsing to accept trailing slashes and reject overflowing numeric IDs without panicking
  - Scrollable, viewport-bounded in-app **Update Available** release-notes dialog with pinned `Download` / `Close` controls
- **Updated Branding & Release Checks**
  - Recolored the rock app/window icon and header banner to red (`mint-notag-plus`) and pointed release update checks and About links to `LeetPtato/drg-mint-notag-plus`

## Inherited Features from `mint-notag`

All features from `Strappazzon/drg-mint-notag` over [upstream `trumank/mint`](https://github.com/trumank/mint/tree/940e7aaf960dc4280fc0442a6c7f87afec440c0c) are included:

- Omitted the `[MODDED]` prefix from the public server name by default (can be re-enabled in `Settings -> App Behavior`)
- Load priority for resolving asset conflicts (higher priority takes precedence)
- Note-taking feature with an excerpt shown next to each mod name
- Detailed mod info view (description, changelog, and latest `.pak` download)
- Confirmation dialogs before deleting a mod or profile
- Mod sorting options and an always-visible search bar
- Shorter [Approval labels](https://mod.io/g/drg/r/mod-guidelines-and-status-categories#heading-3) and time since last action indicator
- App [icon](../assets/icon.ico) in the title bar, taskbar, and Windows executable
- Larger, centered main window at launch and <kbd>Ctrl</kbd> + <kbd>Q</kbd> quit shortcut
- Support for new mod.io URL formats and OAuth 2.0 Personal Access Tokens
- Compressed `.pak` mod bundle generation
- Uses `mint` config and cache directories (falling back to legacy `drg-mod-integration` directories if present)

## User Guide

For general mint usage instructions, see the [official User Guide](https://jieyouxu.github.io/drg-modding-docs/mint/getting-started.html).

## Download

The latest release is available on the [Releases page](https://github.com/LeetPtato/drg-mint-notag-plus/releases/latest).

### Compatibility

Tested on Windows 11 with the Steam version of Deep Rock Galactic; it *should* also work with the Microsoft Store version.

Running on macOS is *not* supported.

### Linux Support

To launch the program on Linux distros, use the following commands:

```sh
export LD_LIBRARY_PATH=~/opt/lib:$LD_LIBRARY_PATH
env -u WAYLAND_DISPLAY ./mint

# Credits to https://github.com/trumank/mint/issues/299#issuecomment-3401198284
```

## Contributing

Feel free to open an issue or pull request on GitHub. See [BUILDING.md](../BUILDING.md) for instructions on building from source.

## Licensing & Credits

This project is open source under the terms of the [MIT License](../LICENSE.txt).

- Built upon [trumank/mint](https://github.com/trumank/mint) and [Strappazzon/drg-mint-notag](https://github.com/Strappazzon/drg-mint-notag)
- App icon "Rock" from [Icons8](https://icons8.com/icon/6zZTdWRZoWil/rock)

By contributing to this repository, you agree that the content you contribute may be provided under the terms of the [MIT License](../LICENSE.txt).
