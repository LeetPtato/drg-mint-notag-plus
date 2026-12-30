use eframe::egui::{self, Align2, RichText, Vec2};
use eframe::epaint::Color32;

use crate::gui::colors;
use crate::gui::toggle_switch::toggle_switch;
use crate::gui::GuiTheme;
use crate::is_drg_pak;
use crate::rogue_core::is_rogue_core_pak;
use crate::state::local_mods::{self, ConsolidationItem};
use crate::state::State;

pub const DIRECTORIES_POPUP_WIDTH: f32 = 220.0;
pub const DIAGNOSTICS_POPUP_WIDTH: f32 = 220.0;

pub struct SettingsWindow {
    pub drg_pak_path: String,
    pub drg_pak_err: Option<String>,
    pub rc_pak_path: String,
    pub rc_pak_err: Option<String>,
    pub consolidate_modal: Option<ConsolidateLocalModsModal>,
}

impl SettingsWindow {
    pub fn new(state: &State) -> Self {
        Self {
            drg_pak_path: state
                .config
                .drg_pak_path
                .as_ref()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default(),
            drg_pak_err: None,
            rc_pak_path: state
                .config
                .rogue_core_pak_path
                .as_ref()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default(),
            rc_pak_err: None,
            consolidate_modal: None,
        }
    }
}

pub struct ConsolidateLocalModsModal {
    pub items: Vec<ConsolidationItem>,
    pub error: Option<String>,
}

pub enum SettingsAction {
    None,
    OpenModioToken,
    OpenBitfix,
    NotifySuccess(String),
    NotifyFailure(String),
}

pub fn show(
    window: &mut Option<SettingsWindow>,
    state: &mut State,
    default_visuals: &egui::Visuals,
    ctx: &egui::Context,
    on_config_changed: &mut impl FnMut(),
) -> SettingsAction {
    let Some(win) = window.as_mut() else {
        return SettingsAction::None;
    };

    let mut action = SettingsAction::None;

    if win.consolidate_modal.is_some() {
        action = show_consolidate_modal(&mut win.consolidate_modal, state, ctx, on_config_changed);
    }

    let screen = ctx.screen_rect();
    let max_w = (screen.width() - 40.0).clamp(200.0, 680.0);
    let max_h = (screen.height() - 56.0).max(56.0).min(520.0);
    let scroll_h = (screen.height() - 140.0).max(20.0).min(430.0);

    let mut open = true;
    let mut close_clicked = false;

    egui::Window::new("Settings")
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .constrain_to(screen)
        .default_width(max_w)
        .max_size([max_w, max_h])
        .show(ctx, |ui| {
            ui.set_max_width(max_w - 16.0);
            egui::ScrollArea::vertical()
                .id_source("settings-scroll")
                .max_height(scroll_h)
                .show(ui, |ui| {
                    let text_col_w = (max_w - 250.0).clamp(120.0, 340.0);
                    egui::Grid::new("settings_striped_grid")
                        .num_columns(2)
                        .striped(true)
                        .spacing([12.0, 8.0])
                        .show(ui, |ui| {
                            // --- Game Data ---
                            ui.strong("Game Data");
                            ui.label("");
                            ui.end_row();

                            let drg_valid = state
                                .config
                                .drg_pak_path
                                .as_ref()
                                .is_some_and(|p| p.is_file());
                            ui.horizontal(|ui| {
                                status_dot(ui, drg_valid);
                                ui.label("DRG pak:");
                            });
                            ui.vertical(|ui| {
                                ui.horizontal_wrapped(|ui| {
                                    let resp = ui.add(
                                        egui::TextEdit::singleline(&mut win.drg_pak_path)
                                            .desired_width(text_col_w),
                                    );
                                    if resp.changed() {
                                        win.drg_pak_err = None;
                                    }
                                    if ui.button("Browse...").clicked() {
                                        if let Some(p) = rfd::FileDialog::new()
                                            .add_filter("DRG pak", &["pak"])
                                            .pick_file()
                                        {
                                            win.drg_pak_path = p.to_string_lossy().to_string();
                                            if let Err(e) = is_drg_pak(&p) {
                                                win.drg_pak_err = Some(format!("Invalid DRG pak: {e}"));
                                            } else {
                                                win.drg_pak_err = None;
                                                state.config.drg_pak_path = Some(p);
                                                let _ = state.config.save();
                                                on_config_changed();
                                            }
                                        }
                                    }
                                    if ui.button("Auto-detect").clicked() {
                                        if let Some(install) = mint_lib::DRGInstallation::find() {
                                            let p = install.main_pak();
                                            win.drg_pak_path = p.to_string_lossy().to_string();
                                            win.drg_pak_err = None;
                                            state.config.drg_pak_path = Some(p);
                                            let _ = state.config.save();
                                            on_config_changed();
                                        } else {
                                            win.drg_pak_err = Some("DRG Steam install not found".to_string());
                                        }
                                    }
                                });
                                if let Some(err) = &win.drg_pak_err {
                                    ui.colored_label(ui.visuals().error_fg_color, err);
                                }
                            });
                            ui.end_row();

                            let rc_valid = state
                                .config
                                .rogue_core_pak_path
                                .as_ref()
                                .is_some_and(|p| p.is_file());
                            ui.horizontal(|ui| {
                                status_dot(ui, rc_valid);
                                ui.label("Rogue Core pak:");
                            });
                            ui.vertical(|ui| {
                                ui.horizontal_wrapped(|ui| {
                                    let resp = ui.add(
                                        egui::TextEdit::singleline(&mut win.rc_pak_path)
                                            .desired_width(text_col_w),
                                    );
                                    if resp.changed() {
                                        win.rc_pak_err = None;
                                    }
                                    if ui.button("Browse...").clicked() {
                                        if let Some(p) = rfd::FileDialog::new()
                                            .add_filter("Rogue Core pak", &["pak"])
                                            .pick_file()
                                        {
                                            win.rc_pak_path = p.to_string_lossy().to_string();
                                            if let Err(e) = is_rogue_core_pak(&p) {
                                                win.rc_pak_err = Some(format!("Invalid Rogue Core pak: {e}"));
                                            } else {
                                                win.rc_pak_err = None;
                                                state.config.rogue_core_pak_path = Some(p);
                                                let _ = state.config.save();
                                                on_config_changed();
                                            }
                                        }
                                    }
                                    if ui.button("Auto-detect").clicked() {
                                        if let Some(install) = mint_lib::RcInstallation::find() {
                                            let p = install.main_pak();
                                            win.rc_pak_path = p.to_string_lossy().to_string();
                                            win.rc_pak_err = None;
                                            state.config.rogue_core_pak_path = Some(p);
                                            let _ = state.config.save();
                                            on_config_changed();
                                        } else {
                                            win.rc_pak_err = Some("Rogue Core Steam install not found".to_string());
                                        }
                                    }
                                });
                                if let Some(err) = &win.rc_pak_err {
                                    ui.colored_label(ui.visuals().error_fg_color, err);
                                }
                            });
                            ui.end_row();

                            // --- Local Mods Storage ---
                            ui.strong("Local Mods Storage");
                            ui.label("");
                            ui.end_row();

                            ui.label("Auto-move local mods:")
                                .on_hover_text("Automatically move local mods dragged or imported from local storage into the local mods folder below");
                            ui.horizontal_wrapped(|ui| {
                                if ui
                                    .add(toggle_switch(&mut state.config.auto_move_local_mods))
                                    .changed()
                                {
                                    let _ = state.config.save();
                                }
                                ui.small("Move dragged/imported local mods automatically");
                            });
                            ui.end_row();

                            let effective_dir = state.effective_local_mods_dir();
                            let is_custom = state.config.local_mods_dir.is_some();
                            ui.label("Local mods folder:");
                            ui.vertical(|ui| {
                                ui.label(
                                    RichText::new(effective_dir.display().to_string())
                                        .small()
                                        .color(if is_custom {
                                            ui.visuals().text_color()
                                        } else {
                                            Color32::GRAY
                                        }),
                                )
                                .on_hover_text(if is_custom {
                                    "Custom local mods folder"
                                } else {
                                    "Default appdata local mods folder"
                                });
                                ui.horizontal_wrapped(|ui| {
                                    if ui.button("Browse...").clicked() {
                                        if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                                            state.config.local_mods_dir = Some(dir);
                                            let _ = state.config.save();
                                        }
                                    }
                                    if ui.button("Open").clicked() {
                                        let _ = fs_err::create_dir_all(&effective_dir);
                                        let _ = opener::open(&effective_dir);
                                    }
                                    if ui
                                        .add_enabled(is_custom, egui::Button::new("Reset"))
                                        .on_hover_text("Reset to default appdata local_mods folder")
                                        .clicked()
                                    {
                                        state.config.local_mods_dir = None;
                                        let _ = state.config.save();
                                    }
                                    if ui.button("Move existing local mods...").clicked() {
                                        let items = local_mods::plan_consolidation(state);
                                        win.consolidate_modal = Some(ConsolidateLocalModsModal {
                                            items,
                                            error: None,
                                        });
                                    }
                                });
                            });
                            ui.end_row();

                            // --- Mod Frameworks ---
                            ui.strong("Mod Frameworks");
                            ui.label("");
                            ui.end_row();

                            ui.label("Enable UE4SS (DLL / JS):")
                                .on_hover_text("Used for native DLL & JS mods such as Anti-Lag. In DRG mode, UE4SS only deploys when a DLL/JS mod is enabled and automatically sets HookUFunctionBind = 0 for Season 7.");
                            ui.horizontal_wrapped(|ui| {
                                if ui
                                    .add(toggle_switch(&mut state.config.ue4ss_enabled))
                                    .changed()
                                {
                                    let _ = state.config.save();
                                    on_config_changed();
                                }
                                ui.small("Auto-configured for DRG Season 7 & Rogue Core");
                            });
                            ui.end_row();

                            ui.label("Enable Bitfix (Steam Lua):")
                                .on_hover_text("Opt-in DRG Steam Lua mod loader (d3d9.dll + bitfix/*.lua). Automatically skipped on WinGDK and Rogue Core.");
                            ui.horizontal_wrapped(|ui| {
                                if ui
                                    .add(toggle_switch(&mut state.config.bitfix_enabled))
                                    .changed()
                                {
                                    let _ = state.config.save();
                                    on_config_changed();
                                }
                                if ui.button("Manage Lua scripts...").clicked() {
                                    action = SettingsAction::OpenBitfix;
                                }
                            });
                            ui.end_row();

                            // --- App Behavior ---
                            ui.strong("App Behavior");
                            ui.label("");
                            ui.end_row();

                            ui.label("Enable MODDED Tag:");
                            ui.horizontal_wrapped(|ui| {
                                if ui
                                    .add(toggle_switch(&mut state.config.enable_modded_tag))
                                    .changed()
                                {
                                    let _ = state.config.save();
                                    on_config_changed();
                                }
                                ui.small("Off by default. Reapply & restart game to apply.");
                            });
                            ui.end_row();

                            ui.label("Confirm delete:");
                            if ui
                                .add(toggle_switch(&mut state.config.confirm_deletion))
                                .changed()
                            {
                                let _ = state.config.save();
                            }
                            ui.end_row();

                            ui.label("Show release notes:");
                            if ui
                                .add(toggle_switch(&mut state.config.show_changelog))
                                .changed()
                            {
                                let _ = state.config.save();
                            }
                            ui.end_row();

                            ui.label("Stop Update cache on errors:")
                                .on_hover_text("When off (default), 404/unavailable/rate-limited mod.io mods keep cached data and cache refresh continues.");
                            if ui
                                .add(toggle_switch(&mut state.config.strict_cache_update))
                                .changed()
                            {
                                let _ = state.config.save();
                            }
                            ui.end_row();

                            ui.label("Archive unused mods on update:")
                                .on_hover_text("Move unreferenced mod.io cache metadata entries into deprecated_mods.json after Update cache.");
                            if ui
                                .add(toggle_switch(&mut state.config.archive_unused_on_update))
                                .changed()
                            {
                                let _ = state.config.save();
                            }
                            ui.end_row();

                            // --- Appearance & Shortcuts ---
                            ui.strong("Appearance & Shortcuts");
                            ui.label("");
                            ui.end_row();

                            ui.label("Color scheme:");
                            ui.horizontal_wrapped(|ui| {
                                egui::ComboBox::from_id_source("settings_theme_combo")
                                    .width(120.0)
                                    .selected_text(match state.config.gui_theme {
                                        Some(GuiTheme::Light) => "Light",
                                        Some(GuiTheme::Dark) => "Dark",
                                        None => "System",
                                    })
                                    .show_ui(ui, |ui| {
                                        let changed = ui
                                            .selectable_value(
                                                &mut state.config.gui_theme,
                                                Some(GuiTheme::Light),
                                                "Light",
                                            )
                                            .changed()
                                            || ui
                                                .selectable_value(
                                                    &mut state.config.gui_theme,
                                                    Some(GuiTheme::Dark),
                                                    "Dark",
                                                )
                                                .changed()
                                            || ui
                                                .selectable_value(
                                                    &mut state.config.gui_theme,
                                                    None,
                                                    "System",
                                                )
                                                .changed();
                                        if changed {
                                            ctx.set_visuals(
                                                state
                                                    .config
                                                    .gui_theme
                                                    .map(GuiTheme::visuals)
                                                    .unwrap_or_else(|| default_visuals.clone()),
                                            );
                                            let _ = state.config.save();
                                        }
                                    });
                                if ui.button("Reset window size").clicked() {
                                    ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(
                                        egui::vec2(900.0, 600.0),
                                    ));
                                }
                            });
                            ui.end_row();

                            ui.label("mod.io Access Token:");
                            if ui.button("Configure mod.io token...").clicked() {
                                action = SettingsAction::OpenModioToken;
                            }
                            ui.end_row();

                            ui.label("Shortcuts:");
                            ui.horizontal_wrapped(|ui| {
                                ui.menu_button("Open directories", |ui| {
                                    ui.set_min_width(DIRECTORIES_POPUP_WIDTH);
                                    ui.set_max_width(DIRECTORIES_POPUP_WIDTH);
                                    if ui.button("Config directory").clicked() {
                                        let _ = opener::open(&state.dirs.config_dir);
                                        ui.close_menu();
                                    }
                                    if ui.button("Cache directory").clicked() {
                                        let _ = opener::open(&state.dirs.cache_dir);
                                        ui.close_menu();
                                    }
                                    if ui.button("Data directory").clicked() {
                                        let _ = opener::open(&state.dirs.data_dir);
                                        ui.close_menu();
                                    }
                                    if ui.button("Local mods directory").clicked() {
                                        let dir = state.effective_local_mods_dir();
                                        let _ = fs_err::create_dir_all(&dir);
                                        let _ = opener::open(&dir);
                                        ui.close_menu();
                                    }
                                    if let Some((paks, bins)) = active_game_dirs(state) {
                                        ui.separator();
                                        if ui.button("Game Paks folder").clicked() {
                                            let _ = opener::open(paks);
                                            ui.close_menu();
                                        }
                                        if ui.button("Game Binaries / UE4SS folder").clicked() {
                                            let _ = opener::open(bins);
                                            ui.close_menu();
                                        }
                                    }
                                });

                                ui.menu_button("Open diagnostics", |ui| {
                                    ui.set_min_width(DIAGNOSTICS_POPUP_WIDTH);
                                    ui.set_max_width(DIAGNOSTICS_POPUP_WIDTH);
                                    if ui.button("mint.log").clicked() {
                                        let _ = opener::open(state.dirs.data_dir.join("mint.log"));
                                        ui.close_menu();
                                    }
                                    if let Some((_paks, bins)) = active_game_dirs(state) {
                                        let ue4ss_log = bins.join("ue4ss").join("UE4SS.log");
                                        if ui
                                            .add_enabled(
                                                ue4ss_log.is_file(),
                                                egui::Button::new("UE4SS.log"),
                                            )
                                            .clicked()
                                        {
                                            let _ = opener::open(&ue4ss_log);
                                            ui.close_menu();
                                        }
                                    }
                                    if let Some(logs_dir) = active_saved_logs_dir(state) {
                                        if ui
                                            .add_enabled(
                                                logs_dir.is_dir(),
                                                egui::Button::new("Game Saved/Logs"),
                                            )
                                            .clicked()
                                        {
                                            let _ = opener::open(&logs_dir);
                                            ui.close_menu();
                                        }
                                    }
                                });
                            });
                            ui.end_row();
                        });
                });

            ui.separator();
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Close").clicked() {
                    close_clicked = true;
                }
            });
        });

    if !open || close_clicked {
        // Validate any manually typed path edits before closing.
        let drg_trimmed = win.drg_pak_path.trim().to_string();
        if !drg_trimmed.is_empty()
            && state
                .config
                .drg_pak_path
                .as_deref()
                .map(|p| p.to_string_lossy().to_string())
                .as_deref()
                != Some(drg_trimmed.as_str())
            && is_drg_pak(&drg_trimmed).is_ok()
        {
            state.config.drg_pak_path = Some(drg_trimmed.into());
            let _ = state.config.save();
            on_config_changed();
        }
        let rc_trimmed = win.rc_pak_path.trim().to_string();
        if !rc_trimmed.is_empty()
            && state
                .config
                .rogue_core_pak_path
                .as_deref()
                .map(|p| p.to_string_lossy().to_string())
                .as_deref()
                != Some(rc_trimmed.as_str())
            && is_rogue_core_pak(&rc_trimmed).is_ok()
        {
            state.config.rogue_core_pak_path = Some(rc_trimmed.into());
            let _ = state.config.save();
            on_config_changed();
        }
        *window = None;
    }

    action
}

fn show_consolidate_modal(
    modal: &mut Option<ConsolidateLocalModsModal>,
    state: &mut State,
    ctx: &egui::Context,
    on_config_changed: &mut impl FnMut(),
) -> SettingsAction {
    let Some(win) = modal.as_mut() else {
        return SettingsAction::None;
    };

    let screen = ctx.screen_rect();
    let max_w = (screen.width() - 40.0).clamp(200.0, 560.0);
    let max_h = (screen.height() - 56.0).max(56.0).min(400.0);
    let scroll_h = (screen.height() - 155.0).max(20.0).min(260.0);

    let mut close = false;
    let mut run_move = false;
    let target = state.effective_local_mods_dir();

    egui::Window::new("Move Existing Local Mods")
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .constrain_to(screen)
        .default_width(max_w)
        .max_size([max_w, max_h])
        .show(ctx, |ui| {
            ui.set_max_width(max_w - 16.0);
            ui.label(format!(
                "Destination: {}",
                target.display()
            ));
            if let Some(err) = &win.error {
                ui.colored_label(ui.visuals().error_fg_color, err);
            }
            ui.separator();
            egui::ScrollArea::vertical()
                .id_source("consolidate-local-mods-scroll")
                .max_height(scroll_h)
                .show(ui, |ui| {
                    if win.items.is_empty() {
                        ui.label(
                            RichText::new("All local mods are already inside the destination folder.")
                                .color(Color32::GRAY),
                        );
                    } else {
                        for item in &win.items {
                            ui.horizontal(|ui| {
                                ui.label(&item.file_name)
                                    .on_hover_text(item.from.display().to_string());
                                ui.label(
                                    RichText::new(format!("({} KB)", item.size_bytes / 1024))
                                        .small()
                                        .color(Color32::GRAY),
                                );
                            });
                        }
                    }
                });
            ui.separator();
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if !win.items.is_empty() && ui.button(format!("Move All ({})", win.items.len())).clicked() {
                    run_move = true;
                }
                if ui.button("Close").clicked() {
                    close = true;
                }
            });
        });

    if run_move {
        match local_mods::execute_consolidation(state) {
            Ok(moved) => {
                on_config_changed();
                *modal = None;
                return SettingsAction::NotifySuccess(format!(
                    "Moved {moved} local mod(s) into {}",
                    target.display()
                ));
            }
            Err(e) => {
                win.error = Some(e.to_string());
                return SettingsAction::NotifyFailure(format!("Failed to move local mods: {e}"));
            }
        }
    }
    if close {
        *modal = None;
    }
    SettingsAction::None
}

fn status_dot(ui: &mut egui::Ui, ok: bool) {
    let color = if ok {
        colors::DARK_GREEN
    } else {
        colors::AMBER
    };
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(10.0), egui::Sense::hover());
    ui.painter().circle_filled(rect.center(), 4.0, color);
}

fn active_game_dirs(state: &State) -> Option<(std::path::PathBuf, std::path::PathBuf)> {
    match state.active_game() {
        mint_lib::GameMode::Drg => state
            .config
            .drg_pak_path
            .as_ref()
            .and_then(|p| mint_lib::DRGInstallation::from_pak_path(p).ok())
            .map(|i| (i.paks_path(), i.binaries_directory())),
        mint_lib::GameMode::RogueCore => state
            .config
            .rogue_core_pak_path
            .as_ref()
            .and_then(|p| mint_lib::RcInstallation::from_pak_path(p).ok())
            .map(|i| (i.paks_path(), i.binaries_directory())),
    }
}

fn active_saved_logs_dir(state: &State) -> Option<std::path::PathBuf> {
    match state.active_game() {
        mint_lib::GameMode::Drg => state
            .config
            .drg_pak_path
            .as_ref()
            .and_then(|p| mint_lib::DRGInstallation::from_pak_path(p).ok())
            .map(|i| i.root.join("Saved").join("Logs")),
        mint_lib::GameMode::RogueCore => state
            .config
            .rogue_core_pak_path
            .as_ref()
            .and_then(|p| mint_lib::RcInstallation::from_pak_path(p).ok())
            .map(|i| i.root.join("Saved").join("Logs")),
    }
}
