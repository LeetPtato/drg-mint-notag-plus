use std::path::PathBuf;

use eframe::egui::{self, Align2, Button, RichText, Vec2};
use eframe::epaint::Color32;

use crate::bitfix;
use crate::gui::toggle_switch::toggle_switch;
use crate::state::State;

#[derive(Default)]
pub struct BitfixWindow {
    pub error: Option<String>,
}

pub fn show(
    window: &mut Option<BitfixWindow>,
    state: &mut State,
    ctx: &egui::Context,
    on_changed: &mut impl FnMut(),
) {
    let Some(win) = window.as_mut() else {
        return;
    };

    let screen = ctx.screen_rect();
    let max_w = (screen.width() - 40.0).clamp(200.0, 560.0);
    let max_h = (screen.height() - 56.0).max(56.0).min(440.0);
    let scroll_h = (screen.height() - 155.0).max(20.0).min(280.0);

    let mut open = true;
    let mut close_clicked = false;
    let mut remove_idx: Option<usize> = None;

    egui::Window::new("Bitfix Lua Scripts (DRG Steam)")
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
                if ui
                    .add(toggle_switch(&mut state.config.bitfix_enabled))
                    .changed()
                {
                    let _ = state.config.save();
                    on_changed();
                }
                ui.label("Enable Bitfix (d3d9.dll)");
                if ui.button("Import .lua...").clicked() {
                    if let Some(files) = rfd::FileDialog::new()
                        .add_filter("Lua scripts", &["lua"])
                        .pick_files()
                    {
                        let mut changed = false;
                        for file in files {
                            match bitfix::import_lua_script(&file, &state.dirs.data_dir) {
                                Ok(stored) => {
                                    let url = stored.to_string_lossy().to_string();
                                    if !state
                                        .mod_data
                                        .bitfix_scripts
                                        .iter()
                                        .any(|s| s.spec.url.eq_ignore_ascii_case(&url))
                                    {
                                        state.mod_data.bitfix_scripts.push(
                                            crate::state::ModConfig::new(
                                                crate::providers::ModSpecification::new(url),
                                                false,
                                            ),
                                        );
                                        changed = true;
                                    }
                                    win.error = None;
                                }
                                Err(e) => {
                                    win.error = Some(e.to_string());
                                }
                            }
                        }
                        if changed {
                            let _ = state.mod_data.save();
                            on_changed();
                        }
                    }
                }
                if ui.button("Open bitfix folder").clicked() {
                    if let Some(pak) = &state.config.drg_pak_path {
                        if let Ok(install) = mint_lib::DRGInstallation::from_pak_path(pak) {
                            let dir = install.binaries_directory().join("bitfix");
                            let _ = fs_err::create_dir_all(&dir);
                            let _ = opener::open(&dir);
                        }
                    }
                }
            });

            if let Some(err) = &win.error {
                ui.colored_label(ui.visuals().error_fg_color, err);
            }

            ui.separator();
            egui::ScrollArea::vertical()
                .id_source("bitfix-scripts-scroll")
                .max_height(scroll_h)
                .show(ui, |ui| {
                    if state.mod_data.bitfix_scripts.is_empty() {
                        ui.label(
                            RichText::new("No Bitfix .lua scripts added yet.")
                                .color(Color32::GRAY),
                        );
                    } else {
                        for (idx, script) in state.mod_data.bitfix_scripts.iter_mut().enumerate() {
                            ui.horizontal(|ui| {
                                if ui.add(toggle_switch(&mut script.enabled)).changed() {
                                    on_changed();
                                }
                                let p = PathBuf::from(&script.spec.url);
                                let name = p
                                    .file_name()
                                    .map(|s| s.to_string_lossy().to_string())
                                    .unwrap_or_else(|| script.spec.url.clone());
                                ui.label(name).on_hover_text(&script.spec.url);
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui.add(Button::new("\u{1F5D1}")).clicked() {
                                            remove_idx = Some(idx);
                                        }
                                    },
                                );
                            });
                        }
                    }
                });

            ui.separator();
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Close").clicked() {
                    close_clicked = true;
                }
            });
        });

    if let Some(idx) = remove_idx {
        state.mod_data.bitfix_scripts.remove(idx);
        let _ = state.mod_data.save();
        on_changed();
    }

    if !open || close_clicked || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        *window = None;
    }
}
