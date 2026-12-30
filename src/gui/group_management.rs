use std::collections::BTreeMap;

use eframe::egui::{self, RichText};
use eframe::epaint::Color32;

use crate::packages::{self, ExportFormat};
use crate::state::{new_id, ModData_v0_2_0 as ModData, ModOrGroup};

pub const GROUP_MENU_WIDTH: f32 = 210.0;

pub const GROUP_TINT_PALETTE: &[(&str, Color32)] = &[
    ("Crimson", Color32::from_rgb(200, 60, 60)),
    ("Coral", Color32::from_rgb(225, 105, 85)),
    ("Orange", Color32::from_rgb(225, 140, 50)),
    ("Amber", Color32::from_rgb(220, 175, 45)),
    ("Lime", Color32::from_rgb(130, 190, 60)),
    ("Emerald", Color32::from_rgb(55, 170, 95)),
    ("Teal", Color32::from_rgb(45, 165, 165)),
    ("Cyan", Color32::from_rgb(55, 175, 215)),
    ("Sky", Color32::from_rgb(75, 140, 225)),
    ("Indigo", Color32::from_rgb(95, 100, 215)),
    ("Violet", Color32::from_rgb(145, 85, 215)),
    ("Magenta", Color32::from_rgb(195, 75, 175)),
    ("Rose", Color32::from_rgb(215, 80, 130)),
    ("Slate", Color32::from_rgb(115, 130, 150)),
    ("Bronze", Color32::from_rgb(165, 120, 75)),
    ("Silver", Color32::from_rgb(165, 170, 180)),
];

pub fn tint_color_by_name(name: &str) -> Option<Color32> {
    GROUP_TINT_PALETTE
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(name))
        .map(|(_, c)| *c)
}

#[derive(Default)]
pub struct GroupUiState {
    pub collapsed: BTreeMap<String, bool>,
    pub rename_buffers: BTreeMap<String, String>,
}

impl GroupUiState {
    pub fn is_open(&self, group_name: &str) -> bool {
        !self.collapsed.get(group_name).copied().unwrap_or(false)
    }

    pub fn toggle(&mut self, group_name: &str) {
        let cur = self.is_open(group_name);
        self.collapsed.insert(group_name.to_string(), cur);
    }
}

pub enum GroupMenuAction {
    None,
    Rename { old: String, new_name: String },
    Duplicate(String),
    SetTint { group: String, color: Option<String> },
    Export { group: String, format: ExportFormat },
    Ungroup(usize),
    Detach(usize),
    AddFilesToGroup(String),
}

pub fn show_group_actions_menu(
    ui: &mut egui::Ui,
    row_index: usize,
    group_name: &str,
    current_tint: Option<&str>,
    rename_buf: &mut String,
) -> GroupMenuAction {
    let mut action = GroupMenuAction::None;
    ui.menu_button("\u{22EF}", |ui| {
        ui.set_min_width(GROUP_MENU_WIDTH);
        ui.set_max_width(GROUP_MENU_WIDTH);

        ui.label(RichText::new("Rename group").small().color(Color32::GRAY));
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(rename_buf)
                    .hint_text(group_name)
                    .desired_width(135.0),
            );
            let target = rename_buf.trim().to_string();
            if ui
                .add_enabled(!target.is_empty() && target != group_name, egui::Button::new("Save"))
                .clicked()
            {
                action = GroupMenuAction::Rename {
                    old: group_name.to_string(),
                    new_name: target,
                };
                rename_buf.clear();
                ui.close_menu();
            }
        });

        ui.separator();
        ui.label(RichText::new("Tint color").small().color(Color32::GRAY));
        ui.horizontal_wrapped(|ui| {
            for (name, color) in GROUP_TINT_PALETTE {
                let is_sel = current_tint == Some(*name);
                let (rect, resp) = ui.allocate_exact_size(egui::vec2(16.0, 16.0), egui::Sense::click());
                ui.painter().rect_filled(rect, egui::Rounding::same(3.0), *color);
                if is_sel {
                    ui.painter().rect_stroke(
                        rect,
                        egui::Rounding::same(3.0),
                        egui::Stroke::new(1.5, Color32::WHITE),
                    );
                }
                if resp.on_hover_text(*name).clicked() {
                    action = GroupMenuAction::SetTint {
                        group: group_name.to_string(),
                        color: Some((*name).to_string()),
                    };
                }
            }
            if ui.small_button("Clear").clicked() {
                action = GroupMenuAction::SetTint {
                    group: group_name.to_string(),
                    color: None,
                };
            }
        });

        ui.separator();
        if ui.button("Add local mod files...").clicked() {
            action = GroupMenuAction::AddFilesToGroup(group_name.to_string());
            ui.close_menu();
        }
        if ui.button("Duplicate group").clicked() {
            action = GroupMenuAction::Duplicate(group_name.to_string());
            ui.close_menu();
        }
        ui.menu_button("Export group", |ui| {
            ui.set_min_width(140.0);
            ui.set_max_width(140.0);
            if ui.button("JSON...").clicked() {
                action = GroupMenuAction::Export {
                    group: group_name.to_string(),
                    format: ExportFormat::Json,
                };
                ui.close_menu();
            }
            if ui.button("TXT...").clicked() {
                action = GroupMenuAction::Export {
                    group: group_name.to_string(),
                    format: ExportFormat::Txt,
                };
                ui.close_menu();
            }
            if ui.button("Portable ZIP...").clicked() {
                action = GroupMenuAction::Export {
                    group: group_name.to_string(),
                    format: ExportFormat::PortableZip,
                };
                ui.close_menu();
            }
        });
        ui.separator();
        if ui.button("Ungroup into profile").clicked() {
            action = GroupMenuAction::Ungroup(row_index);
            ui.close_menu();
        }
        if ui.button("Detach from profile").clicked() {
            action = GroupMenuAction::Detach(row_index);
            ui.close_menu();
        }
    });
    action
}

pub fn apply_group_action(
    mod_data: &mut ModData,
    action: GroupMenuAction,
    local_mods_dir: &std::path::Path,
) -> Option<Result<String, String>> {
    match action {
        GroupMenuAction::None => None,
        GroupMenuAction::Rename { old, new_name } => {
            if mod_data.groups.contains_key(&new_name) {
                return Some(Err(format!("Group `{new_name}` already exists")));
            }
            if let Some(group) = mod_data.groups.remove(&old) {
                mod_data.groups.insert(new_name.clone(), group);
                for prof in mod_data.profiles.values_mut() {
                    for item in &mut prof.mods {
                        if let ModOrGroup::Group { group_name, .. } = item {
                            if *group_name == old {
                                *group_name = new_name.clone();
                            }
                        }
                    }
                }
                return Some(Ok(format!("Renamed group `{old}` -> `{new_name}`")));
            }
            None
        }
        GroupMenuAction::Duplicate(group_name) => {
            let Some(mut group) = mod_data.groups.get(&group_name).cloned() else {
                return None;
            };
            group.id = new_id();
            for mc in &mut group.mods {
                let fresh = new_id();
                mc.id = fresh.clone();
                mc.member_id = Some(fresh);
            }
            let base = format!("{group_name} - Copy");
            let mut candidate = base.clone();
            let mut n = 2usize;
            while mod_data.groups.contains_key(&candidate) {
                candidate = format!("{base} ({n})");
                n += 1;
            }
            mod_data.groups.insert(candidate.clone(), group);
            let active = mod_data.active_profile.clone();
            if let Some(prof) = mod_data.profiles.get_mut(&active) {
                prof.mods.insert(
                    0,
                    ModOrGroup::Group {
                        group_name: candidate.clone(),
                        enabled: true,
                        id: new_id(),
                        member_overrides: Default::default(),
                    },
                );
            }
            Some(Ok(format!("Duplicated group as `{candidate}`")))
        }
        GroupMenuAction::SetTint { group, color } => {
            if let Some(g) = mod_data.groups.get_mut(&group) {
                g.tint_color = color;
                return Some(Ok("Updated group tint color".to_string()));
            }
            None
        }
        GroupMenuAction::Export { group, format } => {
            let ext = match format {
                ExportFormat::Json => ("JSON", "json"),
                ExportFormat::Txt => ("Text", "txt"),
                ExportFormat::PortableZip => ("Portable ZIP", "zip"),
            };
            let Some(path) = rfd::FileDialog::new()
                .set_file_name(format!("{group}.{}", ext.1))
                .add_filter(ext.0, &[ext.1])
                .save_file()
            else {
                return None;
            };
            match packages::export_group_to_file(mod_data, &group, format, &path) {
                Ok(()) => Some(Ok(format!("Exported group to {}", path.display()))),
                Err(e) => Some(Err(format!("Group export failed: {e}"))),
            }
        }
        GroupMenuAction::Ungroup(row_index) => {
            let active = mod_data.active_profile.clone();
            let Some(prof) = mod_data.profiles.get_mut(&active) else {
                return None;
            };
            if row_index >= prof.mods.len() {
                return None;
            }
            let item = prof.mods.remove(row_index);
            if let ModOrGroup::Group {
                group_name,
                member_overrides,
                ..
            } = item
            {
                if let Some(group) = mod_data.groups.get(&group_name) {
                    let mut insert_at = row_index;
                    for mc in &group.mods {
                        let mut copy = mc.clone();
                        copy.id = new_id();
                        copy.member_id = None;
                        copy.enabled = member_overrides.enabled(mc);
                        prof.mods.insert(insert_at, ModOrGroup::Individual(copy));
                        insert_at += 1;
                    }
                    return Some(Ok(format!("Ungrouped `{group_name}` into profile")));
                }
            }
            None
        }
        GroupMenuAction::Detach(row_index) => {
            let active = mod_data.active_profile.clone();
            if let Some(prof) = mod_data.profiles.get_mut(&active) {
                if row_index < prof.mods.len() {
                    prof.mods.remove(row_index);
                    return Some(Ok("Detached group from profile".to_string()));
                }
            }
            None
        }
        GroupMenuAction::AddFilesToGroup(group_name) => {
            let _ = local_mods_dir;
            let _ = group_name;
            None
        }
    }
}
