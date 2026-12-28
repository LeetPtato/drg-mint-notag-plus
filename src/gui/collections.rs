use std::collections::{BTreeMap, BTreeSet};

use anyhow::{ensure, Context, Result};
use egui::{Button, ComboBox, ScrollArea, Ui};

use crate::{
    providers::{ModSpecification, ModStore},
    state::{
        config::ConfigWrapper, ModConfig, ModData_v0_2_0 as ModData, ModOrGroup,
        ModProfile_v0_2_0 as ModProfile, State, VersionAnnotatedModData,
    },
};

#[derive(Default)]
pub(super) struct Collections {
    pub(super) open: bool,
    profile: String,
    group: String,
    profile_name: String,
    group_name: String,
    individuals: BTreeSet<ModSpecification>,
    members: BTreeSet<ModSpecification>,
    error: Option<String>,
}

#[derive(Clone, Copy, PartialEq)]
enum Edit {
    Create,
    Rename,
    Duplicate,
}

enum Action {
    Switch(String),
    Profile(Edit),
    Group(Edit),
    Membership(Membership),
}

enum Membership {
    Attach,
    Detach,
    IntoGroup,
    OutOfGroup,
}

fn edit_name<T: Default + Clone>(
    entries: &mut BTreeMap<String, T>,
    current: &str,
    input: &str,
    edit: Edit,
) -> Result<String> {
    let name = input.trim();
    ensure!(!name.is_empty(), "Enter a name first.");
    ensure!(!entries.contains_key(name), "That name is already in use.");
    let value = match edit {
        Edit::Create => T::default(),
        Edit::Rename => entries
            .remove(current)
            .context("Selection no longer exists.")?,
        Edit::Duplicate => entries
            .get(current)
            .context("Selection no longer exists.")?
            .clone(),
    };
    entries.insert(name.to_owned(), value);
    Ok(name.to_owned())
}

fn attached(profile: &ModProfile, group: &str) -> bool {
    profile
        .mods
        .iter()
        .any(|entry| matches!(entry, ModOrGroup::Group { group_name, .. } if group_name == group))
}

// Pinned files of the same mod.io mod share an identity. Local paths (including
// names containing '#') and other provider URLs must match exactly.
fn identity(mc: &ModConfig) -> &str {
    let url = mc.spec.url.as_str();
    if url.starts_with("https://mod.io/g/drg/m/") {
        url.split_once('#')
            .map_or(url, |(base, _)| base)
            .trim_end_matches('/')
    } else {
        url
    }
}

fn validate_profile(data: &ModData, name: &str) -> Result<()> {
    let profile = data
        .profiles
        .get(name)
        .context("Profile no longer exists.")?;
    let mut groups = BTreeSet::new();
    let mut mods = BTreeSet::new();
    for entry in &profile.mods {
        let configs = match entry {
            ModOrGroup::Individual(mc) => std::slice::from_ref(mc),
            ModOrGroup::Group { group_name, .. } => {
                ensure!(
                    groups.insert(group_name),
                    "Group already attached to {name}."
                );
                data.groups
                    .get(group_name)
                    .with_context(|| format!("Missing group: {group_name}"))?
                    .mods
                    .as_slice()
            }
        };
        for mc in configs {
            ensure!(
                mods.insert(identity(mc)),
                "Duplicate mod in {name}: {}",
                identity(mc)
            );
        }
    }
    Ok(())
}

impl Collections {
    // Work on a candidate only when a button is pressed. A conflict in another
    // profile using this group must not partially move the selected mods.
    fn apply(&self, data: &mut ModData, action: Action) -> Result<String> {
        let mut group = self.group.clone();
        match action {
            Action::Switch(name) => {
                ensure!(data.profiles.contains_key(&name), "Unknown profile.");
                data.active_profile = name;
            }
            Action::Profile(edit) => {
                data.active_profile = edit_name(
                    &mut data.profiles,
                    &data.active_profile,
                    &self.profile_name,
                    edit,
                )?;
                if edit == Edit::Duplicate {
                    validate_profile(data, &data.active_profile)?;
                }
            }
            Action::Group(edit) => {
                group = edit_name(&mut data.groups, &self.group, &self.group_name, edit)?;
                if edit == Edit::Rename {
                    for profile in data.profiles.values_mut() {
                        for entry in &mut profile.mods {
                            if let ModOrGroup::Group { group_name, .. } = entry {
                                if *group_name == self.group {
                                    *group_name = group.clone();
                                }
                            }
                        }
                    }
                }
            }
            Action::Membership(change) => {
                let profile = data
                    .profiles
                    .get_mut(&data.active_profile)
                    .context("Unknown profile.")?;
                let members = &mut data.groups.get_mut(&group).context("Unknown group.")?.mods;
                if !matches!(change, Membership::Attach) {
                    ensure!(attached(profile, &group), "Attach this group first.");
                }
                match change {
                    Membership::Attach => {
                        profile.mods.push(ModOrGroup::Group {
                            group_name: group.clone(),
                            enabled: true,
                        });
                    }
                    Membership::Detach => {
                        profile.mods.retain(|entry| {
                            !matches!(entry, ModOrGroup::Group { group_name, .. } if group_name == &group)
                        });
                        return Ok(group);
                    }
                    Membership::IntoGroup => {
                        let before = members.len();
                        profile.mods.retain(|entry| match entry {
                            ModOrGroup::Individual(mc) if self.individuals.contains(&mc.spec) => {
                                members.push(mc.clone());
                                false
                            }
                            _ => true,
                        });
                        ensure!(
                            before < members.len()
                                && members.len() - before == self.individuals.len(),
                            "Select unique individual mods again."
                        );
                    }
                    Membership::OutOfGroup => {
                        let before = profile.mods.len();
                        members.retain(|mc| {
                            if self.members.contains(&mc.spec) {
                                profile.mods.push(ModOrGroup::Individual(mc.clone()));
                                false
                            } else {
                                true
                            }
                        });
                        ensure!(
                            before < profile.mods.len()
                                && profile.mods.len() - before == self.members.len(),
                            "Select unique group members again."
                        );
                    }
                }
                for (name, profile) in &data.profiles {
                    if attached(profile, &group) {
                        validate_profile(data, name)?;
                    }
                }
            }
        }
        Ok(group)
    }

    fn save_change(
        &mut self,
        data: &mut ConfigWrapper<VersionAnnotatedModData>,
        action: Action,
    ) -> Result<()> {
        let mut candidate = ModData::clone(data);
        let group = self.apply(&mut candidate, action)?;
        std::mem::swap::<ModData>(data, &mut candidate);
        if let Err(err) = data.save() {
            std::mem::swap::<ModData>(data, &mut candidate);
            return Err(err).context("Could not save collections");
        }
        self.group = group;
        self.profile = data.active_profile.clone();
        self.clear_selection();
        Ok(())
    }

    fn clear_selection(&mut self) {
        self.individuals.clear();
        self.members.clear();
        self.error = None;
    }

    pub(super) fn show(&mut self, ctx: &egui::Context, state: &mut State) {
        if !self.open {
            return;
        }
        let mut open = self.open;
        egui::Window::new("DRG profiles and shared groups")
            .open(&mut open)
            .default_width(580.0)
            .show(ctx, |ui| {
                if let Some(action) = self.controls(ui, &state.mod_data, &state.store) {
                    let profile_edit = matches!(action, Action::Profile(_));
                    let group_edit = matches!(action, Action::Group(_));
                    if let Err(error) = self.save_change(&mut state.mod_data, action) {
                        self.error = Some(format!("{error:#}"));
                    } else if profile_edit {
                        self.profile_name.clear();
                    } else if group_edit {
                        self.group_name.clear();
                    }
                }
                if let Some(error) = &self.error {
                    ui.colored_label(ui.visuals().error_fg_color, error.as_str());
                }
            });
        self.open = open;
        if !open {
            self.clear_selection();
        }
    }

    fn controls(&mut self, ui: &mut Ui, data: &ModData, store: &ModStore) -> Option<Action> {
        if self.profile != data.active_profile
            || (!data.groups.contains_key(&self.group)
                && (!data.groups.is_empty() || !self.group.is_empty()))
        {
            self.profile = data.active_profile.clone();
            if !data.groups.contains_key(&self.group) {
                self.group = data.groups.keys().next().cloned().unwrap_or_default();
            }
            self.clear_selection();
        }
        let mut action = None;
        let mut profile_name = data.active_profile.clone();
        if let Some(edit) = name_controls(
            ui,
            "Active profile",
            &data.profiles,
            &mut profile_name,
            &mut self.profile_name,
        ) {
            action = Some(Action::Profile(edit));
        }
        if profile_name != data.active_profile {
            action = Some(Action::Switch(profile_name));
        }
        ui.separator();
        let previous = self.group.clone();
        if let Some(edit) = name_controls(
            ui,
            "Shared group",
            &data.groups,
            &mut self.group,
            &mut self.group_name,
        ) {
            action = Some(Action::Group(edit));
        }
        if self.group != previous {
            self.clear_selection();
        }
        let (Some(profile), Some(group)) = (
            data.profiles.get(&data.active_profile),
            data.groups.get(&self.group),
        ) else {
            ui.label("Create a profile and a shared group to manage mods.");
            return action;
        };
        let linked = attached(profile, &self.group);
        let count = data
            .profiles
            .values()
            .filter(|p| attached(p, &self.group))
            .count();
        ui.horizontal_wrapped(|ui| {
            if linked {
                if ui.button("Detach from profile").clicked() {
                    action = Some(Action::Membership(Membership::Detach));
                }
            } else if ui.button("Attach to profile").clicked() {
                action = Some(Action::Membership(Membership::Attach));
            }
            ui.label(format!(
                "Used by {count} profile(s). Moving mods changes the group for all of them."
            ));
        });
        ui.separator();
        ui.columns(2, |columns| {
            let individuals = profile.mods.iter().filter_map(|entry| match entry {
                ModOrGroup::Individual(mc) => Some(mc),
                _ => None,
            });
            if member_list(
                &mut columns[0],
                store,
                "Individual mods",
                individuals,
                &mut self.individuals,
                linked,
                "Move into group",
            ) {
                action = Some(Action::Membership(Membership::IntoGroup));
            }
            if member_list(
                &mut columns[1],
                store,
                "Group members",
                group.mods.iter(),
                &mut self.members,
                linked,
                "Move out to profile",
            ) {
                action = Some(Action::Membership(Membership::OutOfGroup));
            }
        });
        action
    }
}

fn name_controls<T>(
    ui: &mut Ui,
    label: &str,
    entries: &BTreeMap<String, T>,
    selected: &mut String,
    input: &mut String,
) -> Option<Edit> {
    let mut edit = None;
    ui.push_id(label, |ui| {
        ui.horizontal(|ui| {
            ui.strong(label);
            ComboBox::from_id_source("select")
                .width(220.0)
                .selected_text(selected.as_str())
                .show_ui(ui, |ui| {
                    for name in entries.keys() {
                        ui.selectable_value(selected, name.clone(), name.as_str());
                    }
                });
        });
        ui.horizontal_wrapped(|ui| {
            ui.add(
                egui::TextEdit::singleline(input)
                    .desired_width(220.0)
                    .hint_text("New name"),
            );
            if ui.button("Create").clicked() {
                edit = Some(Edit::Create);
            }
            ui.add_enabled_ui(entries.contains_key(selected), |ui| {
                if ui.button("Rename").clicked() {
                    edit = Some(Edit::Rename);
                }
                if ui.button("Duplicate").clicked() {
                    edit = Some(Edit::Duplicate);
                }
            });
        });
    });
    edit
}

fn member_list<'a>(
    ui: &mut Ui,
    store: &ModStore,
    title: &str,
    mods: impl Iterator<Item = &'a ModConfig>,
    selected: &mut BTreeSet<ModSpecification>,
    linked: bool,
    button: &str,
) -> bool {
    ui.strong(title);
    ScrollArea::vertical()
        .id_source(title)
        .max_height(200.0)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            for mc in mods {
                let mut checked = selected.contains(&mc.spec);
                let name = store
                    .get_mod_info(&mc.spec)
                    .map(|info| info.name)
                    .unwrap_or_else(|| mc.spec.url.clone());
                if ui
                    .checkbox(&mut checked, name)
                    .on_hover_text(&mc.spec.url)
                    .changed()
                {
                    if checked {
                        selected.insert(mc.spec.clone());
                    } else {
                        selected.remove(&mc.spec);
                    }
                }
            }
        });
    ui.add_enabled(
        linked && !selected.is_empty(),
        Button::new(format!("{button} ({})", selected.len())),
    )
    .on_disabled_hover_text("Attach the group and select mods first.")
    .clicked()
}

#[cfg(test)]
mod tests {
    use super::Membership::*;
    use super::*;

    fn setup() -> (Collections, ConfigWrapper<VersionAnnotatedModData>) {
        let data = ConfigWrapper::memory(VersionAnnotatedModData::default());
        let editor = Collections {
            group: "default".into(),
            ..Default::default()
        };
        (editor, data)
    }

    fn config(url: &str) -> ModConfig {
        ModConfig {
            spec: ModSpecification::new(url.into()),
            priority: -7,
            enabled: false,
            required: true,
        }
    }

    #[test]
    fn duplicate_profile_shares_group_and_rename_updates_disabled_links() -> Result<()> {
        let (mut editor, mut data) = setup();
        editor.group_name = " Core ".into();
        editor.save_change(&mut data, Action::Group(Edit::Create))?;
        editor.save_change(&mut data, Action::Membership(Attach))?;
        let profile = data.get_active_profile_mut();
        profile.ignored_dependencies.insert(config("ignored").spec);
        if let ModOrGroup::Group { enabled, .. } = &mut profile.mods[0] {
            *enabled = false;
        }
        editor.profile_name = "copy".into();
        editor.save_change(&mut data, Action::Profile(Edit::Duplicate))?;
        editor.profile_name = "renamed".into();
        editor.save_change(&mut data, Action::Profile(Edit::Rename))?;
        assert_eq!(data.active_profile, "renamed");
        assert!(!data.profiles.contains_key("copy"));
        editor.group_name = "Shared".into();
        editor.save_change(&mut data, Action::Group(Edit::Rename))?;
        assert!(!data.groups.contains_key("Core"));
        for profile in data.profiles.values() {
            assert!(
                matches!(profile.mods.as_slice(), [ModOrGroup::Group { group_name, enabled: false }] if group_name == "Shared")
            );
            assert!(profile
                .ignored_dependencies
                .contains(&config("ignored").spec));
        }
        editor.save_change(&mut data, Action::Membership(Detach))?;
        assert!(data.get_active_profile().mods.is_empty());
        assert!(attached(&data.profiles["default"], "Shared"));
        assert!(data.groups.contains_key("Shared"));
        Ok(())
    }

    #[test]
    fn moves_only_checked_mods_in_source_order_and_preserves_flags() -> Result<()> {
        let (mut editor, mut data) = setup();
        for name in ["z", "leave", "a"] {
            data.get_active_profile_mut()
                .mods
                .push(ModOrGroup::Individual(config(name)));
        }
        editor.save_change(&mut data, Action::Membership(Attach))?;
        editor
            .individuals
            .extend([config("a").spec, config("z").spec]);
        editor.save_change(&mut data, Action::Membership(IntoGroup))?;
        let group = &data.groups["default"];
        assert_eq!(group.mods.len(), 2);
        assert_eq!(group.mods[0].spec.url, "z");
        assert_eq!(group.mods[1].spec.url, "a");
        editor.members.insert(config("a").spec);
        editor.save_change(&mut data, Action::Membership(OutOfGroup))?;
        assert_eq!(data.groups["default"].mods.len(), 1);
        assert!(matches!(data.get_active_profile().mods.as_slice(),
            [ModOrGroup::Individual(first), ModOrGroup::Group { .. }, ModOrGroup::Individual(last)]
                if first.spec.url == "leave" && last.spec.url == "a" && last.priority == -7 && last.required && !last.enabled));
        Ok(())
    }

    #[test]
    fn conflict_in_another_profile_rejects_entire_move() -> Result<()> {
        let (mut editor, mut data) = setup();
        editor.save_change(&mut data, Action::Membership(Attach))?;
        data.get_active_profile_mut()
            .mods
            .push(ModOrGroup::Individual(config(
                "https://mod.io/g/drg/m/test#12/34",
            )));
        editor.profile_name = "other".into();
        editor.save_change(&mut data, Action::Profile(Edit::Create))?;
        editor.save_change(&mut data, Action::Membership(Attach))?;
        for url in ["local.pak", "https://mod.io/g/drg/m/test#12"] {
            editor.individuals.insert(config(url).spec);
            data.get_active_profile_mut()
                .mods
                .push(ModOrGroup::Individual(config(url)));
        }
        let before = serde_json::to_value(&*data)?;
        assert!(editor
            .save_change(&mut data, Action::Membership(IntoGroup))
            .is_err());
        assert_eq!(serde_json::to_value(&*data)?, before);
        Ok(())
    }

    #[test]
    fn duplicate_group_is_independent_and_cannot_attach_overlapping_mods() -> Result<()> {
        let (mut editor, mut data) = setup();
        data.groups
            .get_mut("default")
            .unwrap()
            .mods
            .push(config("a"));
        editor.save_change(&mut data, Action::Membership(Attach))?;
        assert!(editor
            .save_change(&mut data, Action::Membership(Attach))
            .is_err());
        editor.group_name = "copy".into();
        editor.save_change(&mut data, Action::Group(Edit::Duplicate))?;
        assert!(editor
            .save_change(&mut data, Action::Membership(Attach))
            .is_err());
        assert_eq!(data.get_active_profile().mods.len(), 1);
        data.groups.get_mut("copy").unwrap().mods.clear();
        assert_eq!(data.groups["default"].mods.len(), 1);
        Ok(())
    }

    #[test]
    fn invalid_names_and_dangling_references_do_not_create_profiles() {
        let (mut editor, mut data) = setup();
        for name in ["  ", " default "] {
            editor.profile_name = name.into();
            assert!(editor
                .save_change(&mut data, Action::Profile(Edit::Create))
                .is_err());
        }
        data.get_active_profile_mut().mods.push(ModOrGroup::Group {
            group_name: "missing".into(),
            enabled: true,
        });
        editor.profile_name = "copy".into();
        assert!(editor
            .save_change(&mut data, Action::Profile(Edit::Duplicate))
            .is_err());
        assert_eq!(data.active_profile, "default");
        assert_eq!(data.profiles.len(), 1);
    }
}
