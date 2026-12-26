//! Transfer one DRG profile as metadata only. Never resolve or fetch imported specs.
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{Read, Write},
    path::Path,
};

use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};

use crate::state::{
    config::ConfigWrapper, ModData_v0_2_0 as ModData, ModGroup, ModOrGroup,
    ModProfile_v0_2_0 as ModProfile, State, VersionAnnotatedModData,
};

const MAX_BYTES: usize = 4 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProfileFile {
    version: u32,
    name: String,
    profile: ModProfile,
    groups: BTreeMap<String, ModGroup>,
}

impl ProfileFile {
    fn active(data: &ModData) -> Result<Self> {
        let name = data.active_profile.clone();
        let profile = data.profiles.get(&name).context("No active profile")?;
        let mut groups = BTreeMap::new();
        for item in &profile.mods {
            if let ModOrGroup::Group { group_name, .. } = item {
                let group = data
                    .groups
                    .get(group_name)
                    .context("Missing profile group")?;
                groups
                    .entry(group_name.clone())
                    .or_insert_with(|| group.clone());
            }
        }
        Ok(Self {
            version: 1,
            name,
            profile: profile.clone(),
            groups,
        })
    }

    fn validate(&self) -> Result<()> {
        ensure!(self.version == 1, "Unsupported DRG profile version");
        for name in std::iter::once(&self.name).chain(self.groups.keys()) {
            ensure!(
                !name.trim().is_empty() && !name.chars().any(char::is_control),
                "Invalid profile or group name"
            );
        }
        let mut referenced = BTreeSet::new();
        for item in &self.profile.mods {
            match item {
                ModOrGroup::Group { group_name, .. } => {
                    ensure!(
                        self.groups.contains_key(group_name),
                        "Missing profile group"
                    );
                    referenced.insert(group_name);
                }
                ModOrGroup::Individual(m) => validate_spec(&m.spec.url)?,
            }
        }
        ensure!(
            referenced.len() == self.groups.len(),
            "Unreferenced group in profile"
        );
        for group in self.groups.values() {
            for m in &group.mods {
                validate_spec(&m.spec.url)?;
            }
        }
        for dep in &self.profile.ignored_dependencies {
            validate_spec(&dep.url)?;
        }
        Ok(())
    }

    fn insert(mut self, data: &mut ModData) -> Result<String> {
        self.validate()?;
        let name = unique_name(&self.name, |s| data.profiles.contains_key(s));
        // Reserve incoming names too: renaming A must not take the name of an incoming A (2).
        let mut names = BTreeMap::new();
        while let Some((old, group)) = self.groups.pop_first() {
            let new = unique_name(&old, |s| {
                data.groups.contains_key(s) || self.groups.contains_key(s)
            });
            data.groups.insert(new.clone(), group);
            names.insert(old, new);
        }
        for item in &mut self.profile.mods {
            if let ModOrGroup::Group { group_name, .. } = item {
                *group_name = names[group_name.as_str()].clone();
            }
        }
        data.profiles.insert(name.clone(), self.profile);
        data.active_profile = name.clone();
        Ok(name)
    }
}

fn unique_name(base: &str, taken: impl Fn(&str) -> bool) -> String {
    let mut name = base.to_owned();
    let mut n = 2;
    while taken(&name) {
        name = format!("{base} ({n})");
        n += 1;
    }
    name
}

fn is_archive(path: &str) -> bool {
    Path::new(path)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("pak") || ext.eq_ignore_ascii_case("zip"))
}

// Apply the same rules in both directions, including disabled mods and ignored dependencies.
// Never include the original spec in an error: a rejected URL may contain credentials.
fn validate_spec(spec: &str) -> Result<()> {
    ensure!(!spec.chars().any(char::is_control), "Invalid mod reference");
    if let Some(id) = spec.strip_prefix("https://mod.io/g/drg/m/") {
        let (slug, pin) = id.split_once('#').unwrap_or((id, ""));
        let slug = slug.strip_suffix('/').unwrap_or(slug);
        ensure!(
            !slug.is_empty()
                && slug
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c)),
            "Use a public DRG mod.io URL without credentials or query parameters"
        );
        ensure!(
            pin.is_empty()
                || pin == "discussion"
                || (pin.split('/').count() <= 2
                    && pin.split('/').all(|n| n.parse::<u32>().is_ok())),
            "Invalid mod.io version reference"
        );
    } else if spec.starts_with("https://") || spec.starts_with("http://") {
        let url = url::Url::parse(spec).context("Invalid mod URL")?;
        ensure!(
            url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
                && is_archive(url.path()),
            "Use a direct .pak or .zip URL without credentials, query parameters or fragments"
        );
    } else {
        // Recognize drive letters even when reading a Windows profile on Linux.
        let normalized = spec.replace('\\', "/");
        let path = normalized.strip_prefix("//?/").unwrap_or(&normalized);
        let drive = matches!(path.as_bytes(), [b'a'..=b'z' | b'A'..=b'Z', b':', b'/', ..]);
        ensure!(
            drive || path == normalized,
            "Unsupported Windows device path"
        );
        let path = if drive { &path[2..] } else { path };
        ensure!(!path.starts_with("//"), "Network paths are not supported");
        ensure!(
            !path.contains([':', '?', '#']) && is_archive(path),
            "Only local .pak and .zip files or supported mod URLs can be shared"
        );
    }
    Ok(())
}

fn check_json(path: &Path) -> Result<()> {
    ensure!(
        path.extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("json")),
        "Choose a .json file"
    );
    Ok(())
}

fn export(path: &Path, data: &ModData) -> Result<String> {
    check_json(path)?;
    let file = ProfileFile::active(data)?;
    file.validate()?;
    let bytes = serde_json::to_vec_pretty(&file)?;
    ensure!(bytes.len() <= MAX_BYTES, "Profile exceeds 4 MiB");
    let mut out = tempfile::NamedTempFile::new_in(path.parent().context("Invalid destination")?)?;
    out.write_all(&bytes)?;
    out.persist(path).context("Could not save profile JSON")?;
    Ok(format!(
        "Exported profile ‘{}’ to {}",
        file.name,
        path.display()
    ))
}

fn import(path: &Path, data: &mut ConfigWrapper<VersionAnnotatedModData>) -> Result<String> {
    check_json(path)?;
    let mut bytes = Vec::new();
    let input = fs_err::File::open(path)?;
    ensure!(input.metadata()?.is_file(), "Choose a regular JSON file");
    input.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= MAX_BYTES, "Profile exceeds 4 MiB");
    let file: ProfileFile = serde_json::from_slice(&bytes).context("Invalid DRG profile JSON")?;
    let old = ModData::clone(data);
    let name = file.insert(data)?;
    if let Err(error) = data.save() {
        **data = VersionAnnotatedModData::V0_2_0(old);
        return Err(error.context("Could not save imported profile"));
    }
    Ok(format!("Imported and selected ‘{name}’. No mods were installed. Review local paths before installing."))
}

pub(super) fn controls(ui: &mut egui::Ui, state: &mut State) {
    let dialog = || rfd::FileDialog::new().add_filter("DRG profile JSON", &["json"]);
    let import_clicked = ui
        .button("Import profile")
        .on_hover_text("Add a new profile from JSON without installing mods")
        .clicked();
    let export_clicked = ui
        .button("Export profile")
        .on_hover_text(
            "Save the active profile and its groups as JSON. Includes local mod paths, not files.",
        )
        .clicked();
    let result = if import_clicked {
        dialog()
            .pick_file()
            .map(|path| import(&path, &mut state.mod_data))
    } else if export_clicked {
        dialog()
            .set_file_name("drg-profile.json")
            .save_file()
            .map(|path| export(&path, &state.mod_data))
    } else {
        None
    };

    let id = ui.make_persistent_id("drg_profile_transfer");
    if let Some(result) = result {
        let message = result.unwrap_or_else(|error| format!("Profile transfer failed: {error:#}"));
        ui.ctx().data_mut(|d| d.insert_temp(id, message));
    }
    if let Some(message) = ui.ctx().data(|d| d.get_temp::<String>(id)) {
        let mut open = true;
        egui::Window::new("DRG profile transfer")
            .open(&mut open)
            .collapsible(false)
            .show(ui.ctx(), |ui| {
                ui.label(message);
            });
        if !open {
            ui.ctx().data_mut(|d| d.remove::<String>(id));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{providers::ModSpecification, state::ModConfig};

    fn item(url: &str) -> ModConfig {
        ModConfig {
            spec: ModSpecification::new(url.into()),
            required: true,
            enabled: false,
            priority: -17,
        }
    }

    fn group(name: &str, enabled: bool) -> ModOrGroup {
        ModOrGroup::Group {
            group_name: name.into(),
            enabled,
        }
    }

    #[test]
    fn transfer_preserves_order_flags_and_pins_without_overwriting() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("profile.json");
        let mut source = ModData::default();
        source
            .profiles
            .insert("other profile".into(), ModProfile::default());
        source.groups.insert("unused".into(), ModGroup::default());
        source
            .groups
            .insert("default (2)".into(), ModGroup::default());
        source
            .groups
            .get_mut("default")
            .unwrap()
            .mods
            .push(item(r"C:\Mods\local.PAK"));
        let profile = source.get_active_profile_mut();
        profile.mods = vec![
            group("default", false),
            ModOrGroup::Individual(item("https://mod.io/g/drg/m/example#12/34")),
            group("default (2)", true),
        ];
        profile.ignored_dependencies.insert(ModSpecification::new(
            "https://example.org/extra.zip".into(),
        ));
        export(&path, &source)?;
        let json: serde_json::Value = serde_json::from_slice(&std::fs::read(&path)?)?;
        assert_eq!(json.as_object().unwrap().len(), 4);
        assert_eq!(json["groups"].as_object().unwrap().len(), 2);
        assert!(json["groups"].get("unused").is_none());
        assert!(!json.to_string().contains("other profile"));

        let saved = dir.path().join("mod_data.json");
        let mut target = ConfigWrapper::new(&saved, VersionAnnotatedModData::default());
        import(&path, &mut target)?;
        let restored: VersionAnnotatedModData = serde_json::from_slice(&std::fs::read(saved)?)?;
        assert_eq!(restored.active_profile, "default (2)");
        assert!(restored.profiles["default"].mods.is_empty());
        assert!(restored.groups["default"].mods.is_empty());
        assert_eq!(
            serde_json::to_value(&restored.groups["default (3)"])?,
            json["groups"]["default"]
        );
        let mut expected = json["profile"].clone();
        expected["mods"][0]["group_name"] = "default (3)".into();
        assert_eq!(
            serde_json::to_value(restored.get_active_profile())?,
            expected
        );
        Ok(())
    }

    #[test]
    fn invalid_imports_leave_profiles_and_groups_unchanged() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("bad.json");
        let mut data = ConfigWrapper::memory(VersionAnnotatedModData::default());
        let before = serde_json::to_value(&*data)?;
        let mut file = ProfileFile::active(&data)?;
        file.profile.mods.push(group("default", false));
        // Even a matching group in the destination must not satisfy a missing reference.
        std::fs::write(&path, serde_json::to_vec(&file)?)?;
        assert!(import(&path, &mut data).is_err());
        file.groups.insert(
            "default".into(),
            ModGroup {
                mods: vec![item("setup.EXE")],
            },
        );
        std::fs::write(&path, serde_json::to_vec(&file)?)?;
        assert!(import(&path, &mut data).is_err());
        std::fs::write(&path, "not JSON")?;
        assert!(import(&path, &mut data).is_err());
        assert_eq!(serde_json::to_value(&*data)?, before);
        Ok(())
    }

    #[test]
    fn rejects_unsafe_references_and_private_urls_before_export() -> Result<()> {
        for url in [
            "file:///run.pak",
            "https://example.org/script.ps1",
            r"\\server\mods\a.zip",
            "run.bat",
            "javascript:run.zip",
        ] {
            assert!(validate_spec(url).is_err());
        }
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("profile.json");
        let mut source = ModData::default();
        for url in [
            "https://user@example.org/mod.zip",
            "https://example.org/mod.zip?private=1",
            "https://mod.io/g/drg/m/example#private",
        ] {
            source.get_active_profile_mut().ignored_dependencies =
                [ModSpecification::new(url.into())].into();
            assert!(export(&path, &source).is_err());
            assert!(!path.exists());
        }
        Ok(())
    }

    #[test]
    fn failed_save_rolls_back_new_profile() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("profile.json");
        export(&path, &ModData::default())?;
        let folder = dir.path().join("missing");
        let mut target = ConfigWrapper::new(
            folder.join("mod_data.json"),
            VersionAnnotatedModData::default(),
        );
        let result = import(&path, &mut target);
        // ConfigWrapper saves again on drop.
        std::fs::create_dir(&folder)?;
        assert!(result.is_err());
        assert_eq!(target.active_profile, "default");
        assert_eq!(target.profiles.len(), 1);
        Ok(())
    }
}
