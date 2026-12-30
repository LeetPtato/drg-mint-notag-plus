use eframe::egui::{self, Align2, RichText, Vec2};
use eframe::epaint::Color32;

use crate::gui::colors;
use crate::packages::{self, ExportFormat};
use crate::state::{new_id, ModData_v0_2_0 as ModData, ModGroup, ModOrGroup};

pub const PROFILE_POPUP_WIDTH: f32 = 290.0;
pub const GROUP_POPUP_WIDTH: f32 = 300.0;

#[derive(Default)]
pub struct ManagementUiState {
    pub profile_name_input: String,
    pub group_name_input: String,
    pub confirm_delete_profile: Option<String>,
    pub confirm_delete_group: Option<String>,
    pub paste_import_modal: Option<PasteImportModal>,
}

pub struct PasteImportModal {
    pub name_hint: String,
    pub text: String,
    pub error: Option<String>,
}

pub enum ProfileBarAction {
    None,
    Mutated { status: String },
    Error(String),
    CopyEnabledUrls(String),
}

pub fn show_profile_management_popup(
    ui: &mut egui::Ui,
    mod_data: &mut ModData,
    local_mods_dir: &std::path::Path,
    mgmt: &mut ManagementUiState,
    on_before_mutate: &mut impl FnMut(&ModData),
) -> ProfileBarAction {
    let mut action = ProfileBarAction::None;
    ui.menu_button("Profiles", |ui| {
        ui.set_min_width(PROFILE_POPUP_WIDTH);
        ui.set_max_width(PROFILE_POPUP_WIDTH);

        ui.strong(format!("Active: {}", mod_data.active_profile));
        ui.add_space(4.0);

        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut mgmt.profile_name_input)
                    .hint_text("Profile name...")
                    .desired_width(165.0),
            );
            let trimmed = mgmt.profile_name_input.trim().to_string();
            let can_create = !trimmed.is_empty() && !mod_data.profiles.contains_key(&trimmed);
            if ui.add_enabled(can_create, egui::Button::new("Create")).clicked() {
                on_before_mutate(mod_data);
                mod_data.profiles.insert(trimmed.clone(), Default::default());
                mod_data.active_profile = trimmed.clone();
                mgmt.profile_name_input.clear();
                action = ProfileBarAction::Mutated {
                    status: format!("Created profile `{trimmed}`"),
                };
                ui.close_menu();
            }
        });

        ui.horizontal(|ui| {
            let trimmed = mgmt.profile_name_input.trim().to_string();
            let can_rename = !trimmed.is_empty() && !mod_data.profiles.contains_key(&trimmed);
            if ui.add_enabled(can_rename, egui::Button::new("Rename active")).clicked() {
                on_before_mutate(mod_data);
                let old = mod_data.active_profile.clone();
                if let Some(prof) = mod_data.profiles.remove(&old) {
                    mod_data.profiles.insert(trimmed.clone(), prof);
                    mod_data.active_profile = trimmed.clone();
                    mgmt.profile_name_input.clear();
                    action = ProfileBarAction::Mutated {
                        status: format!("Renamed profile `{old}` -> `{trimmed}`"),
                    };
                }
                ui.close_menu();
            }
            if ui.button("Duplicate active").clicked() {
                on_before_mutate(mod_data);
                let base = if trimmed.is_empty() {
                    format!("{} - Copy", mod_data.active_profile)
                } else {
                    trimmed.clone()
                };
                let mut candidate = base.clone();
                let mut n = 2usize;
                while mod_data.profiles.contains_key(&candidate) {
                    candidate = format!("{base} ({n})");
                    n += 1;
                }
                if let Some(prof) = mod_data.profiles.get(&mod_data.active_profile).cloned() {
                    mod_data.profiles.insert(candidate.clone(), prof);
                    mod_data.active_profile = candidate.clone();
                    mgmt.profile_name_input.clear();
                    action = ProfileBarAction::Mutated {
                        status: format!("Duplicated profile as `{candidate}`"),
                    };
                }
                ui.close_menu();
            }
        });

        ui.separator();
        ui.label(RichText::new("Export active profile").small().color(Color32::GRAY));
        ui.horizontal(|ui| {
            if ui.button("JSON...").clicked() {
                let active = mod_data.active_profile.clone();
                if let Some(path) = rfd::FileDialog::new()
                    .set_file_name(format!("{active}.json"))
                    .add_filter("JSON", &["json"])
                    .save_file()
                {
                    match packages::export_profile_to_file(mod_data, &active, ExportFormat::Json, &path) {
                        Ok(()) => action = ProfileBarAction::Mutated { status: format!("Exported profile JSON to {}", path.display()) },
                        Err(e) => action = ProfileBarAction::Error(format!("Export failed: {e}")),
                    }
                }
                ui.close_menu();
            }
            if ui.button("TXT...").clicked() {
                let active = mod_data.active_profile.clone();
                if let Some(path) = rfd::FileDialog::new()
                    .set_file_name(format!("{active}.txt"))
                    .add_filter("Text", &["txt"])
                    .save_file()
                {
                    match packages::export_profile_to_file(mod_data, &active, ExportFormat::Txt, &path) {
                        Ok(()) => action = ProfileBarAction::Mutated { status: format!("Exported profile TXT to {}", path.display()) },
                        Err(e) => action = ProfileBarAction::Error(format!("Export failed: {e}")),
                    }
                }
                ui.close_menu();
            }
            if ui.button("Portable ZIP...").clicked() {
                let active = mod_data.active_profile.clone();
                if let Some(path) = rfd::FileDialog::new()
                    .set_file_name(format!("{active}.zip"))
                    .add_filter("Portable ZIP", &["zip"])
                    .save_file()
                {
                    match packages::export_profile_to_file(mod_data, &active, ExportFormat::PortableZip, &path) {
                        Ok(()) => action = ProfileBarAction::Mutated { status: format!("Exported portable ZIP to {}", path.display()) },
                        Err(e) => action = ProfileBarAction::Error(format!("Export failed: {e}")),
                    }
                }
                ui.close_menu();
            }
        });
        if ui.button("Copy enabled mod URLs").clicked() {
            let txt = packages::export_profile_txt(mod_data, &mod_data.active_profile, true);
            action = ProfileBarAction::CopyEnabledUrls(txt);
            ui.close_menu();
        }

        ui.separator();
        ui.label(RichText::new("Import profile").small().color(Color32::GRAY));
        ui.horizontal(|ui| {
            if ui.button("File (JSON/TXT/ZIP)...").clicked() {
                if let Some(path) = rfd::FileDialog::new()
                    .add_filter("Profile package", &["json", "txt", "zip"])
                    .pick_file()
                {
                    on_before_mutate(mod_data);
                    match packages::import_profile_from_file(mod_data, &path, local_mods_dir) {
                        Ok(name) => {
                            action = ProfileBarAction::Mutated {
                                status: format!("Imported profile `{name}`"),
                            };
                        }
                        Err(e) => action = ProfileBarAction::Error(format!("Import failed: {e}")),
                    }
                }
                ui.close_menu();
            }
            if ui.button("Paste...").clicked() {
                mgmt.paste_import_modal = Some(PasteImportModal {
                    name_hint: "imported".to_string(),
                    text: String::new(),
                    error: None,
                });
                ui.close_menu();
            }
        });

        ui.separator();
        let active = mod_data.active_profile.clone();
        if mgmt.confirm_delete_profile.as_deref() == Some(active.as_str()) {
            ui.colored_label(ui.visuals().warn_fg_color, format!("Delete `{active}`?"));
            ui.horizontal(|ui| {
                if ui
                    .add(egui::Button::new(RichText::new("Confirm Delete").color(Color32::WHITE)).fill(colors::DARK_RED))
                    .clicked()
                {
                    on_before_mutate(mod_data);
                    mod_data.remove_active_profile();
                    mgmt.confirm_delete_profile = None;
                    action = ProfileBarAction::Mutated {
                        status: format!("Deleted profile `{active}`"),
                    };
                    ui.close_menu();
                }
                if ui.button("Cancel").clicked() {
                    mgmt.confirm_delete_profile = None;
                }
            });
        } else if ui
            .add_enabled(
                mod_data.profiles.len() > 1,
                egui::Button::new(RichText::new("Delete active profile").color(colors::DARK_RED)),
            )
            .clicked()
        {
            mgmt.confirm_delete_profile = Some(active);
        }
    });
    action
}

pub fn show_group_management_popup(
    ui: &mut egui::Ui,
    mod_data: &mut ModData,
    local_mods_dir: &std::path::Path,
    mgmt: &mut ManagementUiState,
    on_before_mutate: &mut impl FnMut(&ModData),
) -> ProfileBarAction {
    let mut action = ProfileBarAction::None;
    ui.menu_button("Groups", |ui| {
        ui.set_min_width(GROUP_POPUP_WIDTH);
        ui.set_max_width(GROUP_POPUP_WIDTH);

        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut mgmt.group_name_input)
                    .hint_text("New group name...")
                    .desired_width(150.0),
            );
            let trimmed = mgmt.group_name_input.trim().to_string();
            let can_create = !trimmed.is_empty() && !mod_data.groups.contains_key(&trimmed);
            if ui
                .add_enabled(can_create, egui::Button::new("Create & Attach"))
                .clicked()
            {
                on_before_mutate(mod_data);
                mod_data.groups.insert(
                    trimmed.clone(),
                    ModGroup {
                        id: new_id(),
                        tint_color: None,
                        mods: Vec::new(),
                    },
                );
                let active = mod_data.active_profile.clone();
                if let Some(prof) = mod_data.profiles.get_mut(&active) {
                    prof.mods.insert(
                        0,
                        ModOrGroup::Group {
                            group_name: trimmed.clone(),
                            enabled: true,
                            id: new_id(),
                            member_overrides: Default::default(),
                        },
                    );
                }
                mgmt.group_name_input.clear();
                action = ProfileBarAction::Mutated {
                    status: format!("Created and attached group `{trimmed}`"),
                };
                ui.close_menu();
            }
        });

        ui.horizontal(|ui| {
            if ui.button("Import group (JSON/TXT/ZIP)...").clicked() {
                if let Some(path) = rfd::FileDialog::new()
                    .add_filter("Group package", &["json", "txt", "zip"])
                    .pick_file()
                {
                    on_before_mutate(mod_data);
                    match packages::import_group_from_file(mod_data, &path, local_mods_dir) {
                        Ok(name) => {
                            let active = mod_data.active_profile.clone();
                            if let Some(prof) = mod_data.profiles.get_mut(&active) {
                                prof.mods.insert(
                                    0,
                                    ModOrGroup::Group {
                                        group_name: name.clone(),
                                        enabled: true,
                                        id: new_id(),
                                        member_overrides: Default::default(),
                                    },
                                );
                            }
                            action = ProfileBarAction::Mutated {
                                status: format!("Imported and attached group `{name}`"),
                            };
                        }
                        Err(e) => action = ProfileBarAction::Error(format!("Group import failed: {e}")),
                    }
                }
                ui.close_menu();
            }
        });

        ui.separator();
        let active = mod_data.active_profile.clone();
        let attached: std::collections::HashSet<String> = mod_data
            .profiles
            .get(&active)
            .map(|p| {
                p.mods
                    .iter()
                    .filter_map(|m| match m {
                        ModOrGroup::Group { group_name, .. } => Some(group_name.clone()),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default();

        let group_names: Vec<String> = mod_data.groups.keys().cloned().collect();
        if group_names.is_empty() {
            ui.label(RichText::new("No shared groups yet.").small().color(Color32::GRAY));
        } else {
            egui::ScrollArea::vertical()
                .id_source("group-mgmt-list")
                .max_height(240.0)
                .show(ui, |ui| {
                    for gname in group_names {
                        let count = mod_data.groups.get(&gname).map(|g| g.mods.len()).unwrap_or(0);
                        let is_attached = attached.contains(&gname);
                        ui.horizontal(|ui| {
                            ui.label(format!("{gname} ({count})"));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if mgmt.confirm_delete_group.as_deref() == Some(gname.as_str()) {
                                    if ui
                                        .add(egui::Button::new(RichText::new("Yes").color(Color32::WHITE)).fill(colors::DARK_RED).small())
                                        .clicked()
                                    {
                                        on_before_mutate(mod_data);
                                        mod_data.groups.remove(&gname);
                                        for prof in mod_data.profiles.values_mut() {
                                            prof.mods.retain(|m| !matches!(m, ModOrGroup::Group { group_name, .. } if group_name == &gname));
                                        }
                                        mgmt.confirm_delete_group = None;
                                        action = ProfileBarAction::Mutated {
                                            status: format!("Deleted group `{gname}`"),
                                        };
                                    }
                                    if ui.small_button("No").clicked() {
                                        mgmt.confirm_delete_group = None;
                                    }
                                } else {
                                    if ui.small_button("Del").clicked() {
                                        mgmt.confirm_delete_group = Some(gname.clone());
                                    }
                                    if !is_attached && ui.small_button("Attach").clicked() {
                                        on_before_mutate(mod_data);
                                        if let Some(prof) = mod_data.profiles.get_mut(&active) {
                                            prof.mods.insert(
                                                0,
                                                ModOrGroup::Group {
                                                    group_name: gname.clone(),
                                                    enabled: true,
                                                    id: new_id(),
                                                    member_overrides: Default::default(),
                                                },
                                            );
                                        }
                                        action = ProfileBarAction::Mutated {
                                            status: format!("Attached group `{gname}`"),
                                        };
                                    }
                                }
                            });
                        });
                    }
                });
        }
    });
    action
}

pub fn show_paste_import_modal(
    modal: &mut Option<PasteImportModal>,
    mod_data: &mut ModData,
    ctx: &egui::Context,
    on_before_mutate: &mut impl FnMut(&ModData),
) -> Option<String> {
    let win = modal.as_mut()?;

    let screen = ctx.screen_rect();
    let max_w = (screen.width() - 40.0).clamp(200.0, 560.0);
    let max_h = (screen.height() - 56.0).max(56.0).min(420.0);
    let scroll_h = (screen.height() - 155.0).max(20.0).min(260.0);

    let mut close = false;
    let mut imported_name = None;

    egui::Window::new("Import Profile from Text / JSON")
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .constrain_to(screen)
        .default_width(max_w)
        .max_size([max_w, max_h])
        .show(ctx, |ui| {
            ui.set_max_width(max_w - 16.0);
            ui.horizontal(|ui| {
                ui.label("Name:");
                ui.add(egui::TextEdit::singleline(&mut win.name_hint).desired_width(220.0));
            });
            if let Some(err) = &win.error {
                ui.colored_label(ui.visuals().error_fg_color, err);
            }
            ui.separator();
            egui::ScrollArea::vertical()
                .id_source("paste-import-scroll")
                .max_height(scroll_h)
                .show(ui, |ui| {
                    ui.add(
                        egui::TextEdit::multiline(&mut win.text)
                            .desired_width(f32::INFINITY)
                            .desired_rows(12)
                            .hint_text("Paste Profile JSON or mod URLs (one per line)..."),
                    );
                });
            ui.separator();
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Import").clicked() {
                    on_before_mutate(mod_data);
                    match packages::import_profile_from_text(
                        mod_data,
                        &win.text,
                        Some(win.name_hint.trim()).filter(|s| !s.is_empty()),
                    ) {
                        Ok(name) => {
                            imported_name = Some(name);
                            close = true;
                        }
                        Err(e) => {
                            win.error = Some(e.to_string());
                        }
                    }
                }
                if ui.button("Cancel").clicked() {
                    close = true;
                }
            });
        });

    if close || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        *modal = None;
    }

    imported_name
}
