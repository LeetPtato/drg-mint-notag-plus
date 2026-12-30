pub mod config;
pub mod installation_state;
pub mod local_mods;

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    ops::{Deref, DerefMut},
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{bail, Context, Result};
use fs_err as fs;
use mint_lib::{DRGInstallation, GameMode, RcInstallation};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    gui::GuiTheme,
    gui::SortBy,
    providers::{ModInfo, ModSpecification, ModStore},
    Dirs,
};

use self::config::ConfigWrapper;

static ID_COUNTER: AtomicU64 = AtomicU64::new(1);

pub fn new_id() -> String {
    let mut hasher = Sha256::new();
    hasher.update(std::process::id().to_le_bytes());
    hasher.update(ID_COUNTER.fetch_add(1, Ordering::Relaxed).to_le_bytes());
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    hasher.update(nanos.to_le_bytes());
    hex::encode(hasher.finalize())[..32].to_string()
}

/// Mod configuration, holds ModSpecification as well as other metadata
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ModConfig {
    #[serde(default = "new_id")]
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member_id: Option<String>,
    pub spec: ModSpecification,
    pub required: bool,

    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub priority: i32,
}

impl ModConfig {
    pub fn new(spec: ModSpecification, required: bool) -> Self {
        Self {
            id: new_id(),
            member_id: None,
            spec,
            required,
            enabled: true,
            priority: 0,
        }
    }

    pub fn effective_member_key(&self) -> &str {
        self.member_id.as_deref().unwrap_or(&self.id)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MemberOverrides(#[serde(default)] pub BTreeMap<String, bool>);

impl MemberOverrides {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn enabled(&self, mc: &ModConfig) -> bool {
        self.0
            .get(mc.effective_member_key())
            .copied()
            .unwrap_or(mc.enabled)
    }

    pub fn set(&mut self, mc: &ModConfig, enabled: bool) {
        self.0.insert(mc.effective_member_key().to_string(), enabled);
    }

    pub fn remove(&mut self, mc: &ModConfig) {
        self.0.remove(mc.effective_member_key());
    }
}

fn default_true() -> bool {
    true
}

fn is_zero(value: &i32) -> bool {
    *value == 0
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ModGroup {
    #[serde(default = "new_id")]
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tint_color: Option<String>,
    pub mods: Vec<ModConfig>,
}

#[obake::versioned]
#[obake(version("0.0.0"))]
#[obake(version("0.1.0"))]
#[obake(version("0.2.0"))]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ModProfile {
    #[obake(cfg("0.0.0"))]
    pub mods: Vec<ModConfig>,

    /// A profile can contain ordered individual mods mixed with mod groups.
    #[obake(cfg("0.1.0"))]
    #[obake(cfg("0.2.0"))]
    pub mods: Vec<ModOrGroup>,

    #[obake(cfg("0.2.0"))]
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub ignored_dependencies: BTreeSet<ModSpecification>,
}

#[derive(Debug, Clone, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ModOrGroup {
    Group {
        group_name: String,
        enabled: bool,
        #[serde(default = "new_id")]
        id: String,
        #[serde(default, skip_serializing_if = "MemberOverrides::is_empty")]
        member_overrides: MemberOverrides,
    },
    Individual(ModConfig),
}

impl ModOrGroup {
    pub fn ui_id(&self) -> &str {
        match self {
            ModOrGroup::Group { id, .. } => id,
            ModOrGroup::Individual(mc) => &mc.id,
        }
    }

    pub fn ensure_ids(&mut self) {
        match self {
            ModOrGroup::Group { id, .. } => {
                if id.is_empty() {
                    *id = new_id();
                }
            }
            ModOrGroup::Individual(mc) => {
                if mc.id.is_empty() {
                    mc.id = new_id();
                }
            }
        }
    }
}

impl From<ModProfile!["0.0.0"]> for ModProfile!["0.1.0"] {
    fn from(_legacy: ModProfile!["0.0.0"]) -> Self {
        // The migration requires `ModData` to handle instead.
        unimplemented!("migration requires handling from `ModData`")
    }
}

impl From<ModProfile!["0.1.0"]> for ModProfile!["0.2.0"] {
    fn from(legacy: ModProfile!["0.1.0"]) -> Self {
        Self {
            mods: legacy.mods,
            ignored_dependencies: BTreeSet::new(),
        }
    }
}

#[obake::versioned]
#[obake(version("0.0.0"))]
#[obake(version("0.1.0"))]
#[obake(version("0.2.0"))]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModData {
    pub active_profile: String,
    #[obake(cfg("0.0.0"))]
    pub profiles: BTreeMap<String, ModProfile!["0.0.0"]>,
    #[obake(cfg("0.1.0"))]
    pub profiles: BTreeMap<String, ModProfile!["0.1.0"]>,
    #[obake(cfg("0.2.0"))]
    pub profiles: BTreeMap<String, ModProfile!["0.2.0"]>,
    #[obake(cfg("0.1.0"))]
    pub groups: BTreeMap<String, ModGroup>,
    #[obake(cfg("0.2.0"))]
    pub groups: BTreeMap<String, ModGroup>,
    #[obake(cfg("0.2.0"))]
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bitfix_scripts: Vec<ModConfig>,
}

impl ModData!["0.2.0"] {
    pub fn ensure_all_ids(&mut self) {
        for group in self.groups.values_mut() {
            if group.id.is_empty() {
                group.id = new_id();
            }
            for mc in &mut group.mods {
                if mc.id.is_empty() {
                    mc.id = new_id();
                }
            }
        }
        for profile in self.profiles.values_mut() {
            for item in &mut profile.mods {
                item.ensure_ids();
            }
        }
        for script in &mut self.bitfix_scripts {
            if script.id.is_empty() {
                script.id = new_id();
            }
        }
    }

    pub fn for_each_mod_predicate<
        F: FnMut(&ModConfig),
        G: FnMut(bool /* mod group enabled? */) -> bool,
        P: FnMut(&ModConfig) -> bool,
    >(
        &self,
        profile: &str,
        mut f: F,
        mut g: G,
        mut p: P,
    ) {
        let Some(prof) = self.profiles.get(profile) else {
            return;
        };
        for mod_or_group in &prof.mods {
            match mod_or_group {
                ModOrGroup::Group {
                    group_name,
                    enabled,
                    ..
                } => {
                    if g(*enabled) {
                        if let Some(group) = self.groups.get(group_name) {
                            for mc in &group.mods {
                                if p(mc) {
                                    f(mc);
                                }
                            }
                        }
                    }
                }
                ModOrGroup::Individual(mc) => {
                    if p(mc) {
                        f(mc);
                    }
                }
            }
        }
    }

    pub fn for_each_mod_predicate_mut<
        F: FnMut(&mut ModConfig),
        G: FnMut(bool /* mod group enabled? */) -> bool,
        P: FnMut(&mut ModConfig) -> bool,
    >(
        &mut self,
        profile: &str,
        mut f: F,
        mut g: G,
        mut p: P,
    ) {
        let Some(prof) = self.profiles.get_mut(profile) else {
            return;
        };
        for mod_or_group in &mut prof.mods {
            match mod_or_group {
                ModOrGroup::Group {
                    group_name,
                    enabled,
                    ..
                } => {
                    if g(*enabled) {
                        if let Some(group) = self.groups.get_mut(group_name) {
                            for mc in &mut group.mods {
                                if p(mc) {
                                    f(mc);
                                }
                            }
                        }
                    }
                }
                ModOrGroup::Individual(mc) => {
                    if p(mc) {
                        f(mc);
                    }
                }
            }
        }
    }

    pub fn for_each_mod<F: FnMut(&ModConfig)>(&self, profile: &str, f: F) {
        self.for_each_mod_predicate(profile, f, |_| true, |_| true)
    }

    pub fn for_each_enabled_mod<F: FnMut(&ModConfig)>(&self, profile: &str, mut f: F) {
        let Some(prof) = self.profiles.get(profile) else {
            return;
        };
        for mod_or_group in &prof.mods {
            match mod_or_group {
                ModOrGroup::Group {
                    group_name,
                    enabled,
                    member_overrides,
                    ..
                } => {
                    if *enabled {
                        if let Some(group) = self.groups.get(group_name) {
                            for mc in &group.mods {
                                if member_overrides.enabled(mc) {
                                    f(mc);
                                }
                            }
                        }
                    }
                }
                ModOrGroup::Individual(mc) => {
                    if mc.enabled {
                        f(mc);
                    }
                }
            }
        }
    }

    pub fn ordered_enabled_mods(&self, profile: &str) -> Vec<ModConfig> {
        let mut mods = Vec::new();
        self.for_each_enabled_mod(profile, |mc| {
            let mut copy = mc.clone();
            copy.enabled = true;
            mods.push(copy);
        });
        mods.sort_by_key(|mc| -mc.priority);
        mods
    }

    pub fn for_each_mod_mut<F: FnMut(&mut ModConfig)>(&mut self, profile: &str, f: F) {
        self.for_each_mod_predicate_mut(profile, f, |_| true, |_| true)
    }

    pub fn any_mod<F: FnMut(&ModConfig, Option<bool> /* mod group enabled? */) -> bool>(
        &self,
        profile: &str,
        mut f: F,
    ) -> bool {
        let Some(prof) = self.profiles.get(profile) else {
            return false;
        };
        prof.mods.iter().any(|m| {
            let f = &mut f;
            match m {
                ModOrGroup::Individual(mc) => f(mc, None),
                ModOrGroup::Group {
                    group_name,
                    enabled,
                    ..
                } => self
                    .groups
                    .get(group_name)
                    .map(|g| g.mods.iter().any(|mc| f(mc, Some(*enabled))))
                    .unwrap_or(false),
            }
        })
    }

    pub fn any_mod_mut<
        F: FnMut(&mut ModConfig, Option<&mut bool> /* mod group enabled? */) -> bool,
    >(
        &mut self,
        profile: &str,
        mut f: F,
    ) -> bool {
        let Some(prof) = self.profiles.get_mut(profile) else {
            return false;
        };
        prof.mods.iter_mut().any(|m| {
            let f = &mut f;
            match m {
                ModOrGroup::Individual(mc) => f(mc, None),
                ModOrGroup::Group {
                    group_name,
                    enabled,
                    member_overrides,
                    ..
                } => self
                    .groups
                    .get_mut(group_name)
                    .map(|g| {
                        g.mods.iter_mut().any(|mc| {
                            if f(mc, Some(enabled)) {
                                if mc.enabled {
                                    member_overrides.set(mc, true);
                                }
                                true
                            } else {
                                false
                            }
                        })
                    })
                    .unwrap_or(false),
            }
        })
    }

    pub fn all_referenced_urls(&self) -> BTreeSet<String> {
        let mut urls = BTreeSet::new();
        for profile in self.profiles.values() {
            for item in &profile.mods {
                match item {
                    ModOrGroup::Individual(mc) => {
                        urls.insert(mc.spec.url.clone());
                    }
                    ModOrGroup::Group { group_name, .. } => {
                        if let Some(group) = self.groups.get(group_name) {
                            for mc in &group.mods {
                                urls.insert(mc.spec.url.clone());
                            }
                        }
                    }
                }
            }
        }
        for script in &self.bitfix_scripts {
            urls.insert(script.spec.url.clone());
        }
        urls
    }
}

impl Default for ModData!["0.1.0"] {
    fn default() -> Self {
        Self {
            active_profile: "default".to_string(),
            profiles: [("default".to_string(), Default::default())]
                .into_iter()
                .collect(),
            groups: [("default".to_string(), Default::default())]
                .into_iter()
                .collect(),
        }
    }
}

impl From<ModData!["0.0.0"]> for ModData!["0.1.0"] {
    fn from(legacy: ModData!["0.0.0"]) -> Self {
        let mut new_profiles = Vec::new();
        for (name, profile) in legacy.profiles {
            let new_profile = ModProfile_v0_1_0 {
                mods: profile
                    .mods
                    .into_iter()
                    .map(ModOrGroup::Individual)
                    .collect(),
            };
            new_profiles.push((name, new_profile));
        }

        Self {
            active_profile: legacy.active_profile,
            profiles: new_profiles.into_iter().collect(),
            groups: BTreeMap::default(),
        }
    }
}

impl From<ModData!["0.1.0"]> for ModData!["0.2.0"] {
    fn from(legacy: ModData!["0.1.0"]) -> Self {
        Self {
            active_profile: legacy.active_profile,
            profiles: legacy
                .profiles
                .into_iter()
                .map(|(name, profile)| (name, profile.into()))
                .collect(),
            groups: legacy.groups,
            bitfix_scripts: Vec::new(),
        }
    }
}

impl Default for ModData!["0.2.0"] {
    fn default() -> Self {
        Self {
            active_profile: "default".to_string(),
            profiles: [("default".to_string(), Default::default())]
                .into_iter()
                .collect(),
            groups: BTreeMap::new(),
            bitfix_scripts: Vec::new(),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "version")]
pub enum VersionAnnotatedModData {
    #[serde(rename = "0.0.0")]
    V0_0_0(ModData!["0.0.0"]),
    #[serde(rename = "0.1.0")]
    V0_1_0(ModData!["0.1.0"]),
    #[serde(rename = "0.2.0")]
    V0_2_0(ModData!["0.2.0"]),
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum MaybeVersionedModData {
    Versioned(VersionAnnotatedModData),
    Legacy(ModData!["0.0.0"]),
}

impl Default for ModData!["0.0.0"] {
    fn default() -> Self {
        Self {
            active_profile: "default".to_string(),
            profiles: [("default".to_string(), Default::default())]
                .into_iter()
                .collect(),
        }
    }
}

impl Default for MaybeVersionedModData {
    fn default() -> Self {
        MaybeVersionedModData::Versioned(Default::default())
    }
}

impl Default for VersionAnnotatedModData {
    fn default() -> Self {
        VersionAnnotatedModData::V0_2_0(Default::default())
    }
}

impl Deref for VersionAnnotatedModData {
    type Target = ModData!["0.2.0"];

    fn deref(&self) -> &Self::Target {
        match self {
            VersionAnnotatedModData::V0_0_0(_) => unreachable!(),
            VersionAnnotatedModData::V0_1_0(_) => unreachable!(),
            VersionAnnotatedModData::V0_2_0(md) => md,
        }
    }
}

impl DerefMut for VersionAnnotatedModData {
    fn deref_mut(&mut self) -> &mut Self::Target {
        match self {
            VersionAnnotatedModData::V0_0_0(_) => unreachable!(),
            VersionAnnotatedModData::V0_1_0(_) => unreachable!(),
            VersionAnnotatedModData::V0_2_0(md) => md,
        }
    }
}

impl ModData!["0.2.0"] {
    pub fn get_active_profile(&self) -> &ModProfile!["0.2.0"] {
        &self.profiles[&self.active_profile]
    }

    pub fn get_active_profile_mut(&mut self) -> &mut ModProfile!["0.2.0"] {
        self.profiles.get_mut(&self.active_profile).unwrap()
    }

    pub fn remove_active_profile(&mut self) {
        self.profiles.remove(&self.active_profile);
        if self.profiles.is_empty() {
            self.profiles
                .insert("default".to_string(), Default::default());
        }
        self.active_profile = self.profiles.keys().next().unwrap().to_string();
    }
}

#[obake::versioned]
#[obake(version("0.0.0"))]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ModNotes {
    pub notes: HashMap<String, String>,
}

impl ModNotes!["0.0.0"] {
    pub fn get_note_key(info: &ModInfo) -> String {
        if let Some(modio_id) = info.modio_id {
            format!("modio:{}", modio_id)
        } else {
            info.spec.url.clone()
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "version")]
pub enum VersionAnnotatedModNotes {
    #[serde(rename = "0.0.0")]
    V0_0_0(ModNotes!["0.0.0"]),
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum MaybeVersionedModNotes {
    Versioned(VersionAnnotatedModNotes),
    Legacy(ModNotes!["0.0.0"]),
}

impl Default for MaybeVersionedModNotes {
    fn default() -> Self {
        MaybeVersionedModNotes::Versioned(Default::default())
    }
}

impl Default for VersionAnnotatedModNotes {
    fn default() -> Self {
        VersionAnnotatedModNotes::V0_0_0(Default::default())
    }
}

impl Deref for VersionAnnotatedModNotes {
    type Target = ModNotes!["0.0.0"];

    fn deref(&self) -> &Self::Target {
        match self {
            VersionAnnotatedModNotes::V0_0_0(notes) => notes,
        }
    }
}

impl DerefMut for VersionAnnotatedModNotes {
    fn deref_mut(&mut self) -> &mut Self::Target {
        match self {
            VersionAnnotatedModNotes::V0_0_0(notes) => notes,
        }
    }
}

#[obake::versioned]
#[obake(version("0.0.0"))]
#[obake(version("0.1.0"))]
#[derive(Debug, Serialize, Deserialize)]
pub struct Config {
    pub provider_parameters: HashMap<String, HashMap<String, String>>,
    pub drg_pak_path: Option<PathBuf>,
    pub gui_theme: Option<GuiTheme>,
    pub sorting_config: Option<SortingConfig>,
    #[serde(default = "default_true")]
    pub confirm_deletion: bool,
    #[serde(default = "default_true")]
    pub show_changelog: bool,
    #[serde(default)]
    pub enable_modded_tag: bool,
    #[obake(cfg("0.1.0"))]
    #[serde(default)]
    pub active_game: GameMode,
    #[obake(cfg("0.1.0"))]
    #[serde(default)]
    pub rogue_core_pak_path: Option<PathBuf>,
    #[obake(cfg("0.1.0"))]
    #[serde(default)]
    pub auto_move_local_mods: bool,
    #[obake(cfg("0.1.0"))]
    #[serde(default)]
    pub local_mods_dir: Option<PathBuf>,
    #[obake(cfg("0.1.0"))]
    #[serde(default = "default_true")]
    pub ue4ss_enabled: bool,
    #[obake(cfg("0.1.0"))]
    #[serde(default)]
    pub bitfix_enabled: bool,
    #[obake(cfg("0.1.0"))]
    #[serde(default)]
    pub strict_cache_update: bool,
    #[obake(cfg("0.1.0"))]
    #[serde(default)]
    pub archive_unused_on_update: bool,
    #[obake(cfg("0.1.0"))]
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub excluded_import_paths: BTreeSet<PathBuf>,
    #[obake(cfg("0.1.0"))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ue4ss_zip_override: Option<PathBuf>,
    #[obake(cfg("0.1.0"))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rc_zip_override: Option<PathBuf>,
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
pub struct SortingConfig {
    pub sort_category: SortBy,
    pub is_ascending: bool,
}

impl Default for SortingConfig {
    fn default() -> Self {
        Self {
            sort_category: SortBy::Enabled,
            is_ascending: true,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "version")]
pub enum VersionAnnotatedConfig {
    #[serde(rename = "0.0.0")]
    V0_0_0(Config!["0.0.0"]),
    #[serde(rename = "0.1.0")]
    V0_1_0(Config!["0.1.0"]),
    #[serde(other)]
    Unsupported,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum MaybeVersionedConfig {
    Versioned(VersionAnnotatedConfig),
    Legacy(Config!["0.0.0"]),
}

impl Default for MaybeVersionedConfig {
    fn default() -> Self {
        MaybeVersionedConfig::Versioned(Default::default())
    }
}

impl Default for VersionAnnotatedConfig {
    fn default() -> Self {
        VersionAnnotatedConfig::V0_1_0(Default::default())
    }
}

impl Deref for VersionAnnotatedConfig {
    type Target = Config!["0.1.0"];

    fn deref(&self) -> &Self::Target {
        match self {
            VersionAnnotatedConfig::V0_0_0(_) => unreachable!(),
            VersionAnnotatedConfig::V0_1_0(cfg) => cfg,
            VersionAnnotatedConfig::Unsupported => unreachable!(),
        }
    }
}

impl DerefMut for VersionAnnotatedConfig {
    fn deref_mut(&mut self) -> &mut Self::Target {
        match self {
            VersionAnnotatedConfig::V0_0_0(_) => unreachable!(),
            VersionAnnotatedConfig::V0_1_0(cfg) => cfg,
            VersionAnnotatedConfig::Unsupported => unreachable!(),
        }
    }
}

impl Default for Config!["0.0.0"] {
    fn default() -> Self {
        Self {
            provider_parameters: Default::default(),
            drg_pak_path: DRGInstallation::find()
                .as_ref()
                .map(DRGInstallation::main_pak),
            gui_theme: None,
            sorting_config: None,
            confirm_deletion: true,
            show_changelog: true,
            enable_modded_tag: false,
        }
    }
}

impl Default for Config!["0.1.0"] {
    fn default() -> Self {
        Self {
            provider_parameters: Default::default(),
            drg_pak_path: DRGInstallation::find()
                .as_ref()
                .map(DRGInstallation::main_pak),
            gui_theme: None,
            sorting_config: None,
            confirm_deletion: true,
            show_changelog: true,
            enable_modded_tag: false,
            active_game: GameMode::Drg,
            rogue_core_pak_path: RcInstallation::find()
                .as_ref()
                .map(RcInstallation::main_pak),
            auto_move_local_mods: false,
            local_mods_dir: None,
            ue4ss_enabled: true,
            bitfix_enabled: false,
            strict_cache_update: false,
            archive_unused_on_update: false,
            excluded_import_paths: BTreeSet::new(),
            ue4ss_zip_override: None,
            rc_zip_override: None,
        }
    }
}

impl From<Config!["0.0.0"]> for Config!["0.1.0"] {
    fn from(legacy: Config!["0.0.0"]) -> Self {
        Self {
            provider_parameters: legacy.provider_parameters,
            drg_pak_path: legacy.drg_pak_path,
            gui_theme: legacy.gui_theme,
            sorting_config: legacy.sorting_config,
            confirm_deletion: legacy.confirm_deletion,
            show_changelog: legacy.show_changelog,
            enable_modded_tag: legacy.enable_modded_tag,
            ..Default::default()
        }
    }
}

pub struct State {
    pub dirs: Dirs,
    pub config: ConfigWrapper<VersionAnnotatedConfig>,
    pub mod_data: ConfigWrapper<VersionAnnotatedModData>,
    pub rc_mod_data: ConfigWrapper<VersionAnnotatedModData>,
    pub mod_notes: ConfigWrapper<VersionAnnotatedModNotes>,
    pub store: Arc<ModStore>,
}

impl State {
    pub fn init(dirs: Dirs) -> Result<Self> {
        let config_path = dirs.config_dir.join("config.json");

        let config = read_config_or_default(&config_path)?;
        let config = ConfigWrapper::<VersionAnnotatedConfig>::new(&config_path, config);
        config.save()?;

        let legacy_mod_profiles_path = dirs.config_dir.join("profiles.json");
        let mod_data_path = dirs.config_dir.join("mod_data.json");
        let mut mod_data = read_mod_data_or_default(&mod_data_path, Some(legacy_mod_profiles_path))?;
        mod_data.ensure_all_ids();
        let mod_data = ConfigWrapper::<VersionAnnotatedModData>::new(mod_data_path, mod_data);
        mod_data.save()?;

        let rc_mod_data_path = dirs.config_dir.join("mod_data_rogue_core.json");
        let mut rc_mod_data = read_mod_data_or_default(&rc_mod_data_path, None)?;
        rc_mod_data.ensure_all_ids();
        let rc_mod_data =
            ConfigWrapper::<VersionAnnotatedModData>::new(rc_mod_data_path, rc_mod_data);
        rc_mod_data.save()?;

        let mod_notes_path = dirs.config_dir.join("mod_notes.json");
        let mod_notes = read_mod_notes_or_default(&mod_notes_path)?;
        let mod_notes = ConfigWrapper::<VersionAnnotatedModNotes>::new(mod_notes_path, mod_notes);
        mod_notes.save()?;

        let store = ModStore::new(&dirs.cache_dir, &config.provider_parameters)?.into();

        Ok(Self {
            dirs,
            config,
            mod_data,
            rc_mod_data,
            mod_notes,
            store,
        })
    }

    pub fn active_game(&self) -> GameMode {
        self.config.active_game
    }

    pub fn mod_data_for(&self, game: GameMode) -> &ConfigWrapper<VersionAnnotatedModData> {
        match game {
            GameMode::Drg => &self.mod_data,
            GameMode::RogueCore => &self.rc_mod_data,
        }
    }

    pub fn mod_data_for_mut(
        &mut self,
        game: GameMode,
    ) -> &mut ConfigWrapper<VersionAnnotatedModData> {
        match game {
            GameMode::Drg => &mut self.mod_data,
            GameMode::RogueCore => &mut self.rc_mod_data,
        }
    }

    pub fn active_mod_data(&self) -> &ConfigWrapper<VersionAnnotatedModData> {
        self.mod_data_for(self.config.active_game)
    }

    pub fn active_mod_data_mut(&mut self) -> &mut ConfigWrapper<VersionAnnotatedModData> {
        let game = self.config.active_game;
        self.mod_data_for_mut(game)
    }

    pub fn default_local_mods_dir(&self) -> PathBuf {
        self.dirs.data_dir.join("local_mods")
    }

    pub fn effective_local_mods_dir(&self) -> PathBuf {
        self.config
            .local_mods_dir
            .clone()
            .unwrap_or_else(|| self.default_local_mods_dir())
    }

    pub fn active_pak_path(&self) -> Option<PathBuf> {
        match self.config.active_game {
            GameMode::Drg => self.config.drg_pak_path.clone(),
            GameMode::RogueCore => self.config.rogue_core_pak_path.clone(),
        }
    }

    pub fn all_referenced_urls(&self) -> BTreeSet<String> {
        let mut urls = self.mod_data.all_referenced_urls();
        urls.extend(self.rc_mod_data.all_referenced_urls());
        urls
    }
}

fn read_config_or_default(
    config_path: &PathBuf
) -> Result<VersionAnnotatedConfig> {
    let mut cfg = match fs::read(config_path) {
        Ok(buf) => {
            let config = serde_json::from_slice::<MaybeVersionedConfig>(&buf)
                .context("failed to deserialize user config into maybe versioned config")?;
            match config {
                MaybeVersionedConfig::Versioned(v) => match v {
                    VersionAnnotatedConfig::V0_0_0(v) => VersionAnnotatedConfig::V0_1_0(v.into()),
                    VersionAnnotatedConfig::V0_1_0(v) => VersionAnnotatedConfig::V0_1_0(v),
                    VersionAnnotatedConfig::Unsupported => bail!("unsupported config version"),
                },
                MaybeVersionedConfig::Legacy(legacy) => {
                    VersionAnnotatedConfig::V0_1_0(Config_v0_1_0 {
                        provider_parameters: legacy.provider_parameters,
                        drg_pak_path: legacy.drg_pak_path,
                        ..Default::default()
                    })
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => VersionAnnotatedConfig::default(),
        Err(e) => Err(e).context("failed to read `config.json`")?,
    };
    if cfg.drg_pak_path.is_none() {
        cfg.drg_pak_path = DRGInstallation::find()
            .as_ref()
            .map(DRGInstallation::main_pak);
    }
    if cfg.rogue_core_pak_path.is_none() {
        cfg.rogue_core_pak_path = RcInstallation::find()
            .as_ref()
            .map(RcInstallation::main_pak);
    }
    Ok(cfg)
}

fn read_mod_data_or_default(
    mod_data_path: &PathBuf,
    legacy_mod_profiles_path: Option<PathBuf>,
) -> Result<VersionAnnotatedModData> {
    let mod_data = match fs::read(mod_data_path) {
        Ok(buf) => serde_json::from_slice::<MaybeVersionedModData>(&buf)
            .context("failed to deserialize existing `mod_data.json`")?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if let Some(legacy_mod_profiles_path) = legacy_mod_profiles_path {
                match fs::read(&legacy_mod_profiles_path) {
                    Ok(buf) => {
                        let mod_data = serde_json::from_slice::<MaybeVersionedModData>(&buf)
                            .context("failed to deserialize legacy `profiles.json`")?;
                        fs::remove_file(&legacy_mod_profiles_path)
                            .context("failed to remove legacy `profiles.json` while migrating")?;
                        mod_data
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        MaybeVersionedModData::default()
                    }
                    Err(e) => Err(e).context("failed to read legacy `profiles`.json")?,
                }
            } else {
                MaybeVersionedModData::default()
            }
        }
        Err(e) => Err(e).context("failed to read `mod_data`.json")?,
    };

    let mod_data = match mod_data {
        MaybeVersionedModData::Legacy(legacy) => VersionAnnotatedModData::V0_2_0(
            ModData_v0_1_0::from(legacy).into(),
        ),
        MaybeVersionedModData::Versioned(v) => match v {
            VersionAnnotatedModData::V0_0_0(md) => {
                VersionAnnotatedModData::V0_2_0(ModData_v0_1_0::from(md).into())
            }
            VersionAnnotatedModData::V0_1_0(md) => VersionAnnotatedModData::V0_2_0(md.into()),
            VersionAnnotatedModData::V0_2_0(md) => VersionAnnotatedModData::V0_2_0(md),
        },
    };

    Ok(mod_data)
}

fn read_mod_notes_or_default(
    mod_notes_path: &PathBuf
) -> Result<VersionAnnotatedModNotes> {
    Ok(match std::fs::read(mod_notes_path) {
        Ok(buf) => {
            let notes = serde_json::from_slice::<MaybeVersionedModNotes>(&buf)
                .context("failed to deserialize existing `mod_notes.json`")?;
            match notes {
                MaybeVersionedModNotes::Legacy(legacy) => {
                    VersionAnnotatedModNotes::V0_0_0(legacy)
                }
                MaybeVersionedModNotes::Versioned(v) => v,
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            VersionAnnotatedModNotes::default()
        }
        Err(e) => Err(e).context("failed to read `mod_notes.json`")?,
    })
}

#[cfg(test)]
mod mod_data_tests {
    use std::collections::BTreeSet;

    use super::{
        MemberOverrides, ModConfig, ModData_v0_2_0 as ModData, ModGroup, ModOrGroup,
        ModProfile_v0_2_0 as ModProfile,
    };
    use crate::providers::ModSpecification;

    fn mk_cfg(url: &str, required: bool, enabled: bool, priority: i32) -> ModConfig {
        ModConfig {
            id: super::new_id(),
            member_id: None,
            spec: ModSpecification::new(url.to_string()),
            required,
            enabled,
            priority,
        }
    }

    #[test]
    fn test_for_each_mod() {
        let mod_1 = mk_cfg("a", false, false, 50);
        let mod_2 = mk_cfg("b", true, false, 50);
        let mod_3 = mk_cfg("c", false, true, 50);

        let mod_data = ModData {
            active_profile: "default".to_string(),
            profiles: [(
                "default".to_string(),
                ModProfile {
                    mods: vec![
                        ModOrGroup::Individual(mod_1),
                        ModOrGroup::Group {
                            group_name: "mg1".to_string(),
                            enabled: false,
                            id: super::new_id(),
                            member_overrides: MemberOverrides::default(),
                        },
                    ],
                    ignored_dependencies: BTreeSet::new(),
                },
            )]
            .into(),
            groups: [(
                "mg1".to_string(),
                ModGroup {
                    id: super::new_id(),
                    tint_color: None,
                    mods: vec![mod_2, mod_3],
                },
            )]
            .into(),
            bitfix_scripts: Vec::new(),
        };

        let mut counter = 0;
        mod_data.for_each_mod("default", |_| {
            counter += 1;
        });
        assert_eq!(counter, 3);
    }

    #[test]
    fn test_for_each_enabled_mod() {
        let mod_1 = mk_cfg("a", false, false, 50);
        let mod_2 = mk_cfg("b", true, false, 50);
        let mod_3 = mk_cfg("c", false, true, 50);

        let mod_data = ModData {
            active_profile: "default".to_string(),
            profiles: [(
                "default".to_string(),
                ModProfile {
                    mods: vec![
                        ModOrGroup::Individual(mod_1),
                        ModOrGroup::Group {
                            group_name: "mg1".to_string(),
                            enabled: true,
                            id: super::new_id(),
                            member_overrides: MemberOverrides::default(),
                        },
                    ],
                    ignored_dependencies: BTreeSet::new(),
                },
            )]
            .into(),
            groups: [(
                "mg1".to_string(),
                ModGroup {
                    id: super::new_id(),
                    tint_color: None,
                    mods: vec![mod_2, mod_3],
                },
            )]
            .into(),
            bitfix_scripts: Vec::new(),
        };

        let mut counter = 0;
        mod_data.for_each_enabled_mod("default", |_| {
            counter += 1;
        });
        assert_eq!(counter, 1);
    }

    #[test]
    fn test_any_mod() {
        let mod_1 = mk_cfg("a", false, false, 50);
        let mod_2 = mk_cfg("b", true, false, 50);
        let mod_3 = mk_cfg("c", false, true, 50);

        let mod_data = ModData {
            active_profile: "default".to_string(),
            profiles: [(
                "default".to_string(),
                ModProfile {
                    mods: vec![
                        ModOrGroup::Individual(mod_1),
                        ModOrGroup::Group {
                            group_name: "mg1".to_string(),
                            enabled: true,
                            id: super::new_id(),
                            member_overrides: MemberOverrides::default(),
                        },
                    ],
                    ignored_dependencies: BTreeSet::new(),
                },
            )]
            .into(),
            groups: [(
                "mg1".to_string(),
                ModGroup {
                    id: super::new_id(),
                    tint_color: None,
                    mods: vec![mod_2, mod_3],
                },
            )]
            .into(),
            bitfix_scripts: Vec::new(),
        };

        let any_required = mod_data.any_mod("default", |mc, _| mc.required);
        assert!(any_required);
    }

    #[test]
    fn modded_tag_defaults_off_when_missing() {
        let json = r#"{"version":"0.1.0","provider_parameters":{}}"#;
        let config: super::VersionAnnotatedConfig = serde_json::from_str(json).unwrap();
        assert!(!config.enable_modded_tag);
    }

    #[test]
    fn modded_tag_roundtrips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let mut config = super::ConfigWrapper::new(&path, super::VersionAnnotatedConfig::default());
        assert!(!config.enable_modded_tag);
        for enabled in [true, false] {
            config.enable_modded_tag = enabled;
            config.save().unwrap();
            let saved: super::VersionAnnotatedConfig =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            assert_eq!(saved.enable_modded_tag, enabled);
        }
    }

    #[test]
    fn test_mod_profile_ignored_dependencies_serde_compat() {
        let json_without_field = r#"{"mods":[]}"#;
        let parsed: ModProfile = serde_json::from_str(json_without_field).unwrap();
        assert!(parsed.ignored_dependencies.is_empty());

        let mut profile = ModProfile::default();
        let dep = ModSpecification::new("https://mod.io/g/drg/m/mod-hub#1".to_string());
        profile.ignored_dependencies.insert(dep.clone());

        let serialized = serde_json::to_string(&profile).unwrap();
        let roundtrip: ModProfile = serde_json::from_str(&serialized).unwrap();
        assert!(roundtrip.ignored_dependencies.contains(&dep));
    }

    #[test]
    fn read_config_preserves_explicit_pak_paths_and_handles_null_paths() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let explicit_drg = std::path::PathBuf::from("C:/Custom/DRG/FSD/Content/Paks/FSD-WindowsNoEditor.pak");
        let explicit_rc = std::path::PathBuf::from("C:/Custom/RogueCore/RogueCore/Content/Paks/RogueCore-Windows.pak");
        let json = serde_json::json!({
            "version": "0.1.0",
            "provider_parameters": {},
            "drg_pak_path": explicit_drg,
            "rogue_core_pak_path": explicit_rc,
        });
        std::fs::write(&path, serde_json::to_vec(&json).unwrap()).unwrap();

        let loaded = super::read_config_or_default(&path).unwrap();
        assert_eq!(loaded.drg_pak_path.as_ref(), Some(&explicit_drg));
        assert_eq!(loaded.rogue_core_pak_path.as_ref(), Some(&explicit_rc));
        assert!(!loaded.enable_modded_tag);

        // Config saved by an older v1.0.2 build without rogue_core_pak_path deserializes cleanly.
        let v102_json = r#"{"version":"0.1.0","provider_parameters":{},"drg_pak_path":"C:/Custom/DRG/FSD/Content/Paks/FSD-WindowsNoEditor.pak"}"#;
        std::fs::write(&path, v102_json).unwrap();
        let upgraded = super::read_config_or_default(&path).unwrap();
        assert_eq!(upgraded.drg_pak_path.as_ref(), Some(&explicit_drg));
        assert!(!upgraded.enable_modded_tag);
    }
}
