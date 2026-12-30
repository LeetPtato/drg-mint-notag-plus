# mint-notag-plus agent rules

## Project
- `mint-notag-plus` is a fork of `trumank/mint` (via `Strappazzon/drg-mint-notag`). It must stay drop-in compatible with existing `mint` config/cache directories.
- Keep defaults conservative: `enable_modded_tag: false`, `auto_move_local_mods: false`, `bitfix_enabled: false`. Never change them.
- Preserve `mint-notag-plus`'s visual style and `src/gui/toggle_switch.rs` when porting features from forks (`mintfixed`, `mintcat`, `mint`).
- Keep `config.json` and `installation_state*.json` resilient to upgrades and older-version round-trips (auto-detect missing pak paths when `None`; seed first-launch sync baselines without false-positive pending warnings).
- Never slice mod names, URLs, or INI lines by raw byte indices — mod metadata frequently contains multi-byte UTF-8 (e.g., CJK). Always use char-boundary-safe operations.
- Wrap spawned background GUI Tokio tasks in `AssertUnwindSafe(...).catch_unwind().await` and reap finished `MessageHandle` tasks in `poll_messages_and_reap_tasks` so panics never leave the UI stuck loading.

## Git & GitHub CLI
- Before committing or running `gh` commands, verify that `git config user.name`, `git config user.email`, and `gh auth status` match the intended account for `origin`.
- When `upstream` (`trumank/mint`) is configured, always pass `-R <owner>/<repo>` (matching `origin`) to `gh` commands so they never target `upstream` by default.
- In Windows PowerShell 5.1, chain commands with `;` and check `$LASTEXITCODE` (no `&&` / `||`), and parse `gh` JSON output with `ConvertFrom-Json` rather than `--jq` with nested quotes.

## Toolchain & builds
- Toolchain is `nightly-2023-08-18` (`bindeps = true`). Ensure `~/.cargo/bin` (or `$env:USERPROFILE\.cargo\bin` on Windows) is on `PATH` before running `cargo`.
- Always use `--locked`. Add `--ignore-rust-version` to `cargo test` and `cargo clippy`. Because `hook` is an artifact bindep with a pre-existing `clippy::upper_case_acronyms` warning in `hook\src\server_list.rs`, run workspace Clippy without `-D warnings` and enforce 0 warnings in `mint` and `mint_lib`.
- On a version bump, `Cargo.lock` must change only the `mint`, `mint_lib`, `hook`, and `hook_resolvers` versions. Check `git diff Cargo.lock`.
- On Windows, before linking a release build, check whether any running `mint` process points to `target\release\mint.exe`. Never terminate a running `mint` process; stop and report instead.
- For CPU/FPS benchmarking or user-facing performance comparisons against released binaries, build and test `target\release\mint.exe` (`cargo build --release --locked`); `target\debug\mint.exe` keeps `debug-assertions = true`, which triggers per-frame `egui_glow` `glGetError()` stalls.

## egui 0.27 UI invariants
- Custom dropdowns and popups get an explicit fixed width so they do not follow the window size.
- A centered modal with variable or Markdown content must derive its `max_size` and scroll height from `ctx.screen_rect()`. Wrap the body in `egui::ScrollArea::vertical().max_height(..)` and keep the action buttons outside the scroll area.
- Add a headless `egui::Context::run` test asserting the window rect stays inside viewports `[900,600]`, `[630,320]`, and `[630,180]`.
- Never perform synchronous disk/archive I/O (`ZipArchive`, `fs::metadata`, `Path::exists`) or uncached per-row `ModStore` queries on the UI thread; use `ProfileUiCache` and async background prefetching (`ModStore::prefetch_local_paths_async`).
- Never call unconditional `ctx.request_repaint()` for periodic UI updates (e.g., relative timestamps); use `ctx.request_repaint_after(...)` and verify idle frames settle (`repaint_delay >= 100ms`).
- Open local filesystem paths via `opener::open` with a single-line truncated `Link` (`add_truncated_mod_link`, tooltip only when `galley.elided`), never `ui.hyperlink_to` / `open_url`.
- Isolate `ScrollArea` and `egui_dnd` IDs by `(active_game, profile)`, gate `egui_dnd` to drag-handle interactions (avoiding idle `egui_animation` repaint storms), and wrap rows in deterministic `Ui::new` (`run_row_ui`) IDs so widget clicks survive virtualization/DnD transitions.
