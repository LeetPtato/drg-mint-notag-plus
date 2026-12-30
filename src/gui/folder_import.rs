use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use eframe::egui::{self, Align2, RichText, Vec2};
use eframe::epaint::Color32;
use fs_err as fs;

use crate::state::local_mods;
use crate::state::State;

#[derive(Debug, Clone)]
pub struct ScannedModCandidate {
    pub path: PathBuf,
    pub display_name: String,
    pub badge: Option<&'static str>,
    pub selected: bool,
    pub already_present: bool,
}

pub struct FolderImportModal {
    pub folder: PathBuf,
    pub candidates: Vec<ScannedModCandidate>,
    pub filter_text: String,
    pub show_excluded: bool,
}

pub fn scan_folder_for_mods(
    root: &Path,
    existing_urls: &BTreeSet<String>,
    excluded_paths: &BTreeSet<PathBuf>,
) -> Vec<ScannedModCandidate> {
    let mut results = Vec::new();
    let existing_lower: BTreeSet<String> = existing_urls
        .iter()
        .map(|s| s.to_ascii_lowercase())
        .collect();
    let excluded_lower: BTreeSet<String> = excluded_paths
        .iter()
        .map(|p| p.to_string_lossy().to_ascii_lowercase())
        .collect();

    scan_recursive(root, 0, &existing_lower, &excluded_lower, &mut results);
    results.sort_by(|a, b| a.display_name.to_lowercase().cmp(&b.display_name.to_lowercase()));
    results
}

fn scan_recursive(
    dir: &Path,
    depth: usize,
    existing_lower: &BTreeSet<String>,
    excluded_lower: &BTreeSet<String>,
    out: &mut Vec<ScannedModCandidate>,
) {
    if depth > 6 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let path = entry.path();
        let lower_path = path.to_string_lossy().to_ascii_lowercase();
        if excluded_lower.contains(&lower_path) {
            continue;
        }
        if ft.is_dir() {
            if local_mods::is_unpacked_mod_dir(&path) {
                let already_present = existing_lower.contains(&lower_path);
                let kind = crate::providers::file::classify_local_mod(&path);
                out.push(ScannedModCandidate {
                    display_name: path
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_else(|| path.display().to_string()),
                    badge: kind.badge(),
                    selected: !already_present,
                    already_present,
                    path,
                });
            } else {
                scan_recursive(&path, depth + 1, existing_lower, excluded_lower, out);
            }
        } else if local_mods::has_supported_mod_extension(&path) {
            let already_present = existing_lower.contains(&lower_path);
            let kind = crate::providers::file::classify_local_mod(&path);
            out.push(ScannedModCandidate {
                display_name: path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| path.display().to_string()),
                badge: kind.badge(),
                selected: !already_present,
                already_present,
                path,
            });
        }
    }
}

pub enum FolderImportAction {
    None,
    Import(Vec<PathBuf>),
}

pub fn show(
    modal: &mut Option<FolderImportModal>,
    state: &mut State,
    ctx: &egui::Context,
) -> FolderImportAction {
    let Some(win) = modal.as_mut() else {
        return FolderImportAction::None;
    };

    let screen = ctx.screen_rect();
    let max_w = (screen.width() - 40.0).clamp(200.0, 620.0);
    let max_h = (screen.height() - 56.0).max(56.0).min(480.0);
    let scroll_h = (screen.height() - 155.0).max(20.0).min(320.0);

    let mut open = true;
    let mut action = FolderImportAction::None;
    let mut close_clicked = false;
    let mut exclude_now: Option<PathBuf> = None;
    let mut unexclude_now: Option<PathBuf> = None;

    let title = if win.show_excluded {
        "Excluded Import Paths"
    } else {
        "Import Local Mods (.pak / .zip / .dll / .lua)"
    };

    egui::Window::new(title)
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .constrain_to(screen)
        .default_width(max_w)
        .max_size([max_w, max_h])
        .show(ctx, |ui| {
            ui.set_max_width(max_w - 16.0);
            ui.horizontal_wrapped(|ui| {
                if !win.show_excluded {
                    ui.add(
                        egui::TextEdit::singleline(&mut win.filter_text)
                            .hint_text("Filter scanned mods...")
                            .desired_width(180.0),
                    );
                    if ui.button("Select All").clicked() {
                        for c in &mut win.candidates {
                            c.selected = true;
                        }
                    }
                    if ui.button("Select None").clicked() {
                        for c in &mut win.candidates {
                            c.selected = false;
                        }
                    }
                }
                let excl_label = if win.show_excluded {
                    "Back to Scan Results"
                } else {
                    "Excluded mods..."
                };
                if ui.button(excl_label).clicked() {
                    win.show_excluded = !win.show_excluded;
                }
            });

            ui.separator();
            egui::ScrollArea::vertical()
                .id_source("folder-import-scroll")
                .max_height(scroll_h)
                .show(ui, |ui| {
                    if win.show_excluded {
                        if state.config.excluded_import_paths.is_empty() {
                            ui.label(
                                RichText::new("No excluded paths.").color(Color32::GRAY),
                            );
                        } else {
                            let paths: Vec<PathBuf> = state
                                .config
                                .excluded_import_paths
                                .iter()
                                .cloned()
                                .collect();
                            for p in paths {
                                ui.horizontal(|ui| {
                                    ui.label(p.display().to_string());
                                    if ui.small_button("Remove").clicked() {
                                        unexclude_now = Some(p);
                                    }
                                });
                            }
                        }
                    } else {
                        let filter_lower = win.filter_text.to_lowercase();
                        let mut shown = 0usize;
                        for c in &mut win.candidates {
                            if !filter_lower.is_empty()
                                && !c.display_name.to_lowercase().contains(&filter_lower)
                            {
                                continue;
                            }
                            shown += 1;
                            ui.horizontal(|ui| {
                                ui.checkbox(&mut c.selected, &c.display_name)
                                    .on_hover_text(c.path.display().to_string());
                                if let Some(badge) = c.badge {
                                    ui.label(
                                        RichText::new(format!("[{badge}]"))
                                            .small()
                                            .color(Color32::LIGHT_BLUE),
                                    );
                                }
                                if c.already_present {
                                    ui.label(
                                        RichText::new("(already added)")
                                            .small()
                                            .color(Color32::GRAY),
                                    );
                                }
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui
                                            .small_button("Exclude")
                                            .on_hover_text("Always skip this file when scanning folders")
                                            .clicked()
                                        {
                                            exclude_now = Some(c.path.clone());
                                        }
                                    },
                                );
                            });
                        }
                        if shown == 0 {
                            ui.label(
                                RichText::new(format!(
                                    "No matching mod files found in {}",
                                    win.folder.display()
                                ))
                                .color(Color32::GRAY),
                            );
                        }
                    }
                });

            ui.separator();
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let selected_count = win.candidates.iter().filter(|c| c.selected).count();
                if !win.show_excluded
                    && ui
                        .add_enabled(
                            selected_count > 0,
                            egui::Button::new(format!("Import Selected ({selected_count})")),
                        )
                        .clicked()
                {
                    let paths = win
                        .candidates
                        .iter()
                        .filter(|c| c.selected)
                        .map(|c| c.path.clone())
                        .collect();
                    action = FolderImportAction::Import(paths);
                    close_clicked = true;
                }
                if ui.button("Close").clicked() {
                    close_clicked = true;
                }
            });
        });

    if let Some(p) = exclude_now {
        state.config.excluded_import_paths.insert(p.clone());
        let _ = state.config.save();
        win.candidates.retain(|c| c.path != p);
    }
    if let Some(p) = unexclude_now {
        state.config.excluded_import_paths.remove(&p);
        let _ = state.config.save();
    }

    if !open || close_clicked || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        *modal = None;
    }

    action
}
