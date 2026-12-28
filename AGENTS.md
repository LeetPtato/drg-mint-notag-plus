# mint-notag-plus agent rules

## Project
- `mint-notag-plus` is a fork of trumank/mint (via Strappazzon/drg-mint-notag). It must stay drop-in compatible with existing `mint` config/cache directories.
- The `[MODDED]` server-name prefix is OFF by default (`enable_modded_tag: false`). Never change the default.

## Git & GitHub CLI
- Commit as `LeetPtato` / `66710227+LeetPtato@users.noreply.github.com`; `gh` must be logged in as `LeetPtato`. Check with `git config user.name`, `git config user.email` and `gh auth status`.
- `origin` is `LeetPtato/drg-mint-notag-plus`, `upstream` is `trumank/mint`. Always pass `-R LeetPtato/drg-mint-notag-plus` to `gh` so it never targets upstream.
- Shell is Windows PowerShell 5.1: chain with `;` and check `$LASTEXITCODE` (no `&&` / `||`). Parse `gh` output with `ConvertFrom-Json`, not `--jq` with inner quotes.

## Toolchain & builds
- Toolchain is `nightly-2023-08-18` (`bindeps = true`). Prepend `$env:USERPROFILE\.cargo\bin` to `PATH` before running `cargo`.
- Always use `--locked`. Add `--ignore-rust-version` to `cargo test` and `cargo clippy`.
- On a version bump, `Cargo.lock` must change only the `mint`, `mint_lib`, `hook` and `hook_resolvers` versions. Check `git diff Cargo.lock`.
- Before linking, check `(Get-Process mint).Path` against `target\release\mint.exe`. Never kill a running `mint.exe`; stop and report instead.

## egui 0.27 UI invariants
- Custom dropdowns and popups get an explicit fixed width so they do not follow the window size.
- A centered modal with variable or Markdown content must derive its `max_size` and scroll height from `ctx.screen_rect()`. Wrap the body in `egui::ScrollArea::vertical().max_height(..)` and keep the action buttons outside the scroll area.
- Add a headless `egui::Context::run` test asserting the window rect stays inside viewports `[900,600]`, `[630,320]` and `[630,180]`.
