# mint-notag-plus agent rules

## Project
- `mint-notag-plus` is a fork of `trumank/mint` (via `Strappazzon/drg-mint-notag`). It must stay drop-in compatible with existing `mint` config/cache directories.
- The `[MODDED]` server-name prefix is OFF by default (`enable_modded_tag: false`). Never change the default.

## Git & GitHub CLI
- Before committing or running `gh` commands, verify that `git config user.name`, `git config user.email`, and `gh auth status` match the intended account for `origin`.
- When `upstream` (`trumank/mint`) is configured, always pass `-R <owner>/<repo>` (matching `origin`) to `gh` commands so they never target `upstream` by default.
- In Windows PowerShell 5.1, chain commands with `;` and check `$LASTEXITCODE` (no `&&` / `||`), and parse `gh` JSON output with `ConvertFrom-Json` rather than `--jq` with nested quotes.

## Toolchain & builds
- Toolchain is `nightly-2023-08-18` (`bindeps = true`). Ensure `~/.cargo/bin` (or `$env:USERPROFILE\.cargo\bin` on Windows) is on `PATH` before running `cargo`.
- Always use `--locked`. Add `--ignore-rust-version` to `cargo test` and `cargo clippy`.
- On a version bump, `Cargo.lock` must change only the `mint`, `mint_lib`, `hook`, and `hook_resolvers` versions. Check `git diff Cargo.lock`.
- On Windows, before linking a release build, check whether any running `mint` process points to `target\release\mint.exe`. Never terminate a running `mint` process; stop and report instead.

## egui 0.27 UI invariants
- Custom dropdowns and popups get an explicit fixed width so they do not follow the window size.
- A centered modal with variable or Markdown content must derive its `max_size` and scroll height from `ctx.screen_rect()`. Wrap the body in `egui::ScrollArea::vertical().max_height(..)` and keep the action buttons outside the scroll area.
- Add a headless `egui::Context::run` test asserting the window rect stays inside viewports `[900,600]`, `[630,320]`, and `[630,180]`.
