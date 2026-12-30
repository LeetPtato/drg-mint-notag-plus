---
name: egui-perf-and-ui-debugging
description: >-
  Use when diagnosing GUI lag, high idle or active CPU usage, repaint storms,
  scroll/hover/resize jitter, or row/modal layout overflow in mint-notag-plus
  using headless egui::Context::run benchmarks and regression tests.
---

# egui 0.27 Performance & UI Diagnostics (`mint-notag-plus`)

## 1. Measure before guessing
1. Never compare `target\debug\mint.exe` CPU/FPS against a published release binary:
   `[profile.dev]` sets `opt-level = 3` while keeping `debug-assertions = true`, which enables
   per-draw-call `glGetError()` flushes in `egui_glow` and `egui` debug painting. Always validate
   live performance on `target\release\mint.exe` (`cargo build --release --locked`).
2. Reproduce in a headless `egui::Context::run` harness measuring:
   - `App::update_ctx` duration (`us`), `ctx.run` duration (`us`), and `ctx.tessellate` duration (`us`).
   - `out.shapes.len()`, tessellated `prims.len()`, `out.textures_delta.set.len()`.
   - `out.viewport_output[&egui::ViewportId::ROOT].repaint_delay` and `ctx.repaint_causes()`.
3. Drive all four interactive scenarios in both `GameMode::Drg` and `GameMode::RogueCore`:
   - Cold warmup (frames `0..4`) — catches synchronous disk/`.zip` stalls on the UI thread.
   - Idle settle — asserts `repaint_delay >= 100ms` once one-shot background prefetches complete.
   - Hover sweep + scroll events — checks `ctx.repaint_causes()` for `egui_animation` or tooltip storms.
   - Viewport resize (`[900,600]`, `[760,500]`, `[630,320]`, `[630,180]`) — inspects `Shape::Text`
     galleys to verify `rows.len() == 1` and `pos.x + size.x <= width` on mod rows, and modal bounds.

## 2. Known `egui 0.27` / `egui_dnd 0.8` hotspots in this repo
- **Per-frame `ModStore` / disk I/O**: Cache row view-models in `ProfileUiCache` keyed by revision
  counters + data fingerprint; inspect local `.zip`/file kinds off-thread via
  `ModStore::prefetch_local_paths_async` and bump `metadata_revision` once done.
- **`egui_dnd` + `egui_animation` scroll storms**: `egui_dnd` calls `animate_position` for every row
  even when not dragging and even with `animation_time == 0.0`. Gate `egui_dnd` to drag-handle
  interactions, and wrap each row in `run_row_ui` (`Ui::new` keyed by `row_id`) so widget IDs stay
  identical across virtualized and DnD frames.
- **Hover tooltips & disabled ComboBoxes**: Avoid attaching long unwrapped path tooltips to every row
  (triggers `egui::Area::constrain` two-frame repositioning); only show hover text when `galley.elided`.
  Paint non-interactive `"Local"` boxes directly instead of spawning disabled `ComboBox` sub-UIs.

## 3. Clean up into deterministic regression tests
- Never leave diagnostic tests that read `Dirs::default_xdg()` (user's live `%APPDATA%` config/cache)
  or print secrets (`provider_parameters`).
- Replace any temporary probe with a self-contained `tempfile::tempdir()` test that also verifies
  click handling (hover -> press -> release using rendered widget shape coordinates) and passes under
  `cargo test --ignore-rust-version --workspace --locked`.
