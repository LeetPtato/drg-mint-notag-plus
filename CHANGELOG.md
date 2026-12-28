# Change Log

<!-- next-header -->

## [Unreleased] - ReleaseDate

### Added

- Game selector for **Deep Rock Galactic** and **Deep Rock Galactic: Rogue Core** (`DRG: Rogue Core`), persisted in `config.json`, with separate local mod lists, PAK path, and managed deployment (`Content/Paks/~mint-rogue-core`) for Rogue Core
- **Local mod storage**: optional **Move local mods on import** setting (off by default) that relocates imported local PAKs and ZIPs into a configurable local mods folder (default: `<data dir>/local-mods`), with verified two-phase copies, collision/duplicate handling, and source files kept until the new reference is saved
- **Profiles & groups** window for DRG profiles and shared mod groups (create, rename, duplicate, attach/detach, move members) plus JSON profile export/import
- **DLL mods** window for standalone UE4SS C++ plugins: explicit trust confirmation, PE header check, no overwrites, and `enabled.txt` markers
- Settings: local mods folder picker with default/open actions, window size reset, and scrolling for small window heights

### Changed

- Local mod imports (file picker and drag-and-drop of `.pak`/`.zip`) now add local mods directly and can be moved into the local mod library; other dropped paths keep the existing resolve flow
- Mod sorting and tag filtering now handle shared mod groups without panicking

## [1.0.2] - 2026-12-24

### Fixed

- Fixed the in-app **Update Available** modal clipping off the top and bottom of the window on longer release notes by adding a viewport-bounded vertical scroll area, pinned `Download` / `Close` footer, title-bar close (`✕`) button, and `Escape` key dismissal

### Documentation

- Updated `README.md`, `BUILDING.md`, and `CHANGELOG.md` compare links for `mint-notag-plus`

## [1.0.1] - 2026-12-23

### Added

- Added an **Enable MODDED Tag** toggle under `Settings -> App Behavior` (defaults to off) to manually re-enable the `[MODDED]` public lobby name prefix when desired

### Fixed

- Fixed the in-game server browser mod list tooltip showing `"ERROR"` entries when hovering over modded lobbies (backported rebuilt tooltip widgets and native session mod-list reader from `trumank/mint`)
- Fixed mods occasionally integrating or linting out of Load Priority order when concurrent fetches completed out of order (`4efb24d`), and aligned CLI `profile` and `lint` commands to sort by mod load priority
- Hardened `mod.io` URL parsing to accept trailing slashes and reject overflowing numeric IDs without panicking
- Aligned workspace binary version (`1.0.1`) with GitHub release tags so `CheckUpdates` and server-list metadata report the accurate version

## [1.0.0] - 2026-12-23

### Added

- Toolbar `Filter` dropdown (fixed width) to include (`+`) or exclude (`-`) mods by mod.io tag (`Verified`, `Approved`, `Sandbox`, `RequiredByAll`, `Optional`, `QoL`, `Gameplay`, `Audio`, `Visual`, `Framework`) with `All` / `Any` include matching and quick reset (`Clear` or right-click)
- Per-profile **Ignore / Unignore** controls for individual missing dependencies inside each mod's `...` menu (for replacement mods like Unified UI replacing Mod Hub)
- Permanent local last-updated timestamp column (`< 24h` shown in hours, `>= 24h` shown in days) to the left of the provider icon, plus `Last Updated` sorting option
- Pending mod update detection after `Update cache` with a green upward arrow indicator beside affected mods
- `Update mods (#)` action button and confirmation dialog listing clickable links to all enabled mods being updated

### Changed

- Merged Load Priority, View Details, Notes, and missing-dependency actions into a unified three-dot (`...`) mod options button that turns orange when enabled mods have non-ignored missing dependencies
- Recolored the rock application icon and About banner to red (`mint-notag-plus`) and updated in-app references, About links, and GitHub release checks to `LeetPtato/drg-mint-notag-plus` (while keeping `mint` config/cache directories for compatibility)

### Fixed

- Fixed a crash when fetching the Oodle decompression library on first run, with non-panicking error reporting and Linux/macOS support

## [0.3.4] - 2026-08-10

- Removed self-update functionality

## [0.3.3] - 2026-07-27

- Fixed HTTP 403 error when using OAuth 2.0 Personal Access Token
- Replaced mods order radio buttons with dropdowns

## [0.3.2] - 2026-05-29

- Fixed HTTP 403 error when fetching new mods

## [0.3.1] - 2026-05-29

### General

- Fixed disable modding pattern

### User Interface

- "Copy URL" is now accessible via context menu
- "Clone" button is now dark yellow when hovering over it
- Dark buttons now have white text when hovering over them

## [0.3.0] - 2026-04-14

### General

- Added load priority
  - In case of asset conflict, mods with higher priority take precedence
- Added note taking feature
  - An excerpt of the note will be shown next to the mod name
- Added a setting to control confirmation dialogs
- Added a setting to toggle release notes when a new version of mint-notag is available to download

### User Interface

- Added active mods count to the profile toolbar
- Reorganized profile toolbar
- Added confirmation dialog before deleting a profile
- Replaced color scheme radio buttons with a dropdown

### Breaking changes

Upstream mint and other forks will **no longer be compatible with mint-notag config**.

- Config version has been upgraded to `0.1.0`
  - This has been done to avoid losing new settings added in this release when switching to other mint versions
- Mod data version has been upgraded to `0.2.0`
  - This has been done to avoid losing mod priority when switching to other mint versions

## [0.2.16] - 2026-03-30

- Added detailed mod info view
  - Click the info button beside the mod name to see the its description, changelog and download the latest pak
- Support displaying Chinese characters
- Added more mod sorting options
- Show time since last action
- Added manual dark/light/auto color scheme toggle
- Restored possibility to type anywhere on the mods list to search
- Renamed config and cache directories from `drg-mod-integration` to `mint`
  - Will default to legacy directories if they exist
- Renamed release archive and executable
- Implemented self update
- pak bundle will be compressed

## [0.2.15] - 2026-03-18

- Made search bar always visible
  - Search functionality was available before by typing anywhere on the UI
- Added a sort button
  - This will sort mods by Enabled status, Provider, then by Name

## [0.2.14] - 2025-07-07

- Optimize cache updates
  - Existing caches will not have the last updated timestamp and **must do a full update once**
- Add confirmation dialog before deleting a mod from the load order

## [0.2.13] - 2025-04-16

- Fix error when pasting mod.io URL with text fragment
  - mod.io recently adds a fragment to the mod page URL for Description, Comments and Dependencies tabs

## [0.2.12] - 2025-03-05

- Improve labels and messages
- Improve delete button
- Remove "Optional" label
- Add icon to taskbar and title bar
- Center main window on screen
- Set min window size
  - 630 x 175
- Improve updater
- Add about window
- Change description of mod toggle switch
- Reduce release size by removing debug symbols
- Indicate which mod causes integration error when possible (merge from upstream)
- Detour DoesSaveGameExist (merge from upstream)

## [0.2.11] - 2025-03-04

- Remove `[MODDED]` prefix from public lobby name
- Rename program to `mint-notag` from `DRG Mod Integration`
  - Logs and config paths will still use the old name
- Add CTRL + Q keyboard shortcut to quit the program
- Better buttons description
- Add program icon
- Update modal will show without delays
- Increase initial window size
- Shorten approval labels

## [0.2.10] - 2023-08-18

- Many small improvements to the GUI
- Add simple in game UI to show local and remote integration version and active mods
- Add experimental mod linting to assist with common mod issues such as conflicts ([#55](https://github.com/trumank/drg-mod-integration/pull/55))
- Microsoft Store: Fix mods being unable to write custom save files ([#58](https://github.com/trumank/drg-mod-integration/issues/58))
- Fix `profile` CLI command not respecting mod's `enable` flag

## [0.2.9] - 2023-08-11

- Update `egui_dnd` which makes dragging and re-ordering mods significantly smoother
- Restore modding subsystem config upon uninstalling to prevent all mods getting enabled and kicking the user to sandbox
- Fix regression introduced by case sensitive path fix ([#36](https://github.com/trumank/drg-mod-integration/issues/36))

## [0.2.8] - 2023-08-05

- Fix `*.ushaderbytecode` files not being filtered out and causing crash on load
- Fix including same asset paths with different casings causing Unreal Engine to load neither ([#29](https://github.com/trumank/drg-mod-integration/issues/29))

<!-- next-url -->
[Unreleased]: https://github.com/LeetPtato/drg-mint-notag-plus/compare/v1.0.2...HEAD
[1.0.2]: https://github.com/LeetPtato/drg-mint-notag-plus/compare/v1.0.1...v1.0.2
[1.0.1]: https://github.com/LeetPtato/drg-mint-notag-plus/compare/v1.0.0...v1.0.1
[1.0.0]: https://github.com/LeetPtato/drg-mint-notag-plus/compare/aa00e4e...v1.0.0
[0.3.4]: https://github.com/Strappazzon/drg-mint-notag/compare/v0.3.3...v0.3.4
[0.3.3]: https://github.com/Strappazzon/drg-mint-notag/compare/v0.3.2...v0.3.3
[0.3.2]: https://github.com/Strappazzon/drg-mint-notag/compare/v0.3.1...v0.3.2
[0.3.1]: https://github.com/Strappazzon/drg-mint-notag/compare/v0.3.0...v0.3.1
[0.3.0]: https://github.com/Strappazzon/drg-mint-notag/compare/v0.2.16...v0.3.0
[0.2.16]: https://github.com/Strappazzon/drg-mint-notag/compare/v0.2.15...v0.2.16
[0.2.15]: https://github.com/Strappazzon/drg-mint-notag/compare/v0.2.14...v0.2.15
[0.2.14]: https://github.com/Strappazzon/drg-mint-notag/compare/v0.2.13...v0.2.14
[0.2.13]: https://github.com/Strappazzon/drg-mint-notag/compare/v0.2.12...v0.2.13
[0.2.12]: https://github.com/Strappazzon/drg-mint-notag/compare/v0.2.11...v0.2.12
[0.2.11]: https://github.com/Strappazzon/drg-mint-notag/compare/832f7db...v0.2.11
[0.2.10]: https://github.com/trumank/drg-mod-integration/compare/v0.2.9...v0.2.10
[0.2.9]: https://github.com/trumank/drg-mod-integration/compare/v0.2.8...v0.2.9
[0.2.8]: https://github.com/trumank/drg-mod-integration/compare/v0.2.7...v0.2.8
