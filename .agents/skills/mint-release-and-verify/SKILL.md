---
name: mint-release-and-verify
description: >-
  Use when preparing, verifying or publishing a mint-notag-plus release (version bump,
  docs, clippy/tests, optional hook pattern check against an installed DRG binary,
  release zip, GitHub release), or when syncing the fork with upstream trumank/mint.
---

# mint-notag-plus release & verify

## 1. Pre-flight
1. Verify `git config user.name`, `git config user.email`, and `gh auth status` match the intended account for `origin`.
2. Check `git status --short` and fetch remotes (`git fetch origin` and `git fetch upstream` if configured).
3. On Windows, if a running `mint` process has `Path` equal to `target\release\mint.exe`, stop and report. Never kill it.

## 2. Version bump
1. Set `[workspace.package] version` in `Cargo.toml` to `X.Y.Z`; it must match the release tag `vX.Y.Z`.
2. Run `cargo check --ignore-rust-version` once without `--locked`.
3. `git diff Cargo.lock` must show only the `hook`, `hook_resolvers`, `mint`, and `mint_lib` version lines.

## 3. Docs checklist
- `CHANGELOG.md`: add the new top section **and** the reference links under `<!-- next-url -->` using intra-repository compare URLs (`https://github.com/<owner>/<repo>/compare/...`, matching `origin` rather than cross-fork URLs).
- `.github/README.md` "What's New", `BUILDING.md` commands, and `dist/RELEASE_NOTES.md` (untracked).

## 4. Verify
```powershell
# Do not pass `-D warnings`: `hook` is an artifact bindep with a pre-existing
# `clippy::upper_case_acronyms` warning in `hook\src\server_list.rs`. Verify 0 warnings in `mint` and `mint_lib`.
cargo clippy --ignore-rust-version --workspace --all-targets --locked
cargo test --ignore-rust-version --workspace --locked
# when hook/ or hook_resolvers/ changed and a local DRG install is available:
cargo test --ignore-rust-version -p hook_resolvers --locked -- --ignored --nocapture
cargo build --release --locked
.\target\release\mint.exe --version   # must print mint X.Y.Z
```

## 5. Package & publish
1. Package `target/release/mint.exe` into `dist/mint-notag-plus-windows-x86_64.zip` (e.g. `Compress-Archive -Path target\release\mint.exe -DestinationPath dist\mint-notag-plus-windows-x86_64.zip -Force`).
2. Inspect the zip archive (on PowerShell, `[System.IO.Compression.ZipFile]::OpenRead`, verify `mint.exe` is the sole entry, then `Dispose()` the archive).
3. Commit, push to `origin`, then publish targeting `origin`'s `<owner>/<repo>`:
   `gh release create vX.Y.Z dist/mint-notag-plus-windows-x86_64.zip -R <owner>/<repo> --target master --title "vX.Y.Z" --notes-file dist/RELEASE_NOTES.md`

## 6. Upstream sync
- Backport only fixes that fit the fork's purpose (cherry-pick or port by hand).
- To clear the "N commits behind" banner against `upstream/master`: `git merge -s ours upstream/master -m "..."`, then confirm `git diff HEAD~1 HEAD` is empty before pushing.
