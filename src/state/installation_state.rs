use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use anyhow::Result;
use fs_err as fs;
use mint_lib::{DRGInstallation, GameMode, RcInstallation};
use serde::{Deserialize, Serialize};

use super::State;

#[derive(Debug, Clone, Default)]
pub struct InstallGate(Arc<AtomicBool>);

impl InstallGate {
    pub fn new() -> Self {
        Self(Arc::new(AtomicBool::new(false)))
    }

    pub fn enter_commit_phase(&self) {
        self.0.store(true, Ordering::Release);
    }

    pub fn is_committing(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }

    pub fn can_cancel(&self) -> bool {
        !self.is_committing()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AppliedSnapshot {
    pub profile_name: String,
    pub ordered_specs: Vec<(String, i32)>,
    pub enable_modded_tag: bool,
    pub ue4ss_enabled: bool,
    pub bitfix_enabled: bool,
    #[serde(default)]
    pub bitfix_specs: Vec<String>,
    pub output_pak_len: Option<u64>,
    pub output_pak_mtime: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallSyncStatus {
    Unconfigured,
    InSync,
    PendingChanges(Vec<String>),
}

impl InstallSyncStatus {
    pub fn is_pending(&self) -> bool {
        matches!(self, Self::PendingChanges(_))
    }

    pub fn reasons(&self) -> &[String] {
        match self {
            Self::PendingChanges(r) => r.as_slice(),
            _ => &[],
        }
    }
}

pub fn state_file_path(data_dir: &Path, game: GameMode) -> PathBuf {
    match game {
        GameMode::Drg => data_dir.join("installation_state.json"),
        GameMode::RogueCore => data_dir.join("installation_state_rc.json"),
    }
}

pub fn expected_output_pak(state: &State, game: GameMode) -> Option<PathBuf> {
    match game {
        GameMode::Drg => state
            .config
            .drg_pak_path
            .as_ref()
            .and_then(|p| DRGInstallation::from_pak_path(p).ok())
            .map(|i| i.paks_path().join("mods_P.pak")),
        GameMode::RogueCore => state
            .config
            .rogue_core_pak_path
            .as_ref()
            .and_then(|p| RcInstallation::from_pak_path(p).ok())
            .map(|i| i.mod_pak()),
    }
}

fn file_stamp(path: &Path) -> (Option<u64>, Option<u64>) {
    let Ok(meta) = fs::metadata(path) else {
        return (None, None);
    };
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs());
    (Some(meta.len()), mtime)
}

pub fn build_current_snapshot(state: &State, game: GameMode) -> AppliedSnapshot {
    let mod_data = state.mod_data_for(game);
    let profile_name = mod_data.active_profile.clone();
    let ordered_specs = mod_data
        .ordered_enabled_mods(&profile_name)
        .into_iter()
        .map(|mc| (mc.spec.url, mc.priority))
        .collect();
    let (output_pak_len, output_pak_mtime) = expected_output_pak(state, game)
        .map(|p| file_stamp(&p))
        .unwrap_or((None, None));
    let bitfix_specs = if game == GameMode::Drg {
        let mut s: Vec<String> = mod_data
            .bitfix_scripts
            .iter()
            .filter(|m| m.enabled)
            .map(|m| m.spec.url.clone())
            .collect();
        s.sort();
        s
    } else {
        Vec::new()
    };

    AppliedSnapshot {
        profile_name,
        ordered_specs,
        enable_modded_tag: if game == GameMode::Drg {
            state.config.enable_modded_tag
        } else {
            false
        },
        ue4ss_enabled: if game == GameMode::Drg {
            state.config.ue4ss_enabled
        } else {
            true
        },
        bitfix_enabled: if game == GameMode::Drg {
            state.config.bitfix_enabled
        } else {
            false
        },
        bitfix_specs,
        output_pak_len,
        output_pak_mtime,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum PersistedInstallState {
    Installed(AppliedSnapshot),
    Uninstalled {
        baseline_profile: String,
        baseline_specs: Vec<(String, i32)>,
        #[serde(default)]
        baseline_bitfix_specs: Vec<String>,
    },
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum MaybeTaggedInstallState {
    Tagged(PersistedInstallState),
    LegacyInstalled(AppliedSnapshot),
}

fn write_persisted_state(
    data_dir: &Path,
    game: GameMode,
    persisted: &PersistedInstallState,
) -> Result<()> {
    let path = state_file_path(data_dir, game);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = tempfile::NamedTempFile::new_in(data_dir)?;
    serde_json::to_writer_pretty(tmp.as_file(), persisted)?;
    tmp.as_file().sync_all()?;
    tmp.persist(&path)?;
    Ok(())
}

pub fn save_applied_snapshot(state: &State, game: GameMode) -> Result<()> {
    let snapshot = build_current_snapshot(state, game);
    write_persisted_state(
        &state.dirs.data_dir,
        game,
        &PersistedInstallState::Installed(snapshot),
    )
}

pub fn save_uninstalled_snapshot(state: &State, game: GameMode) -> Result<()> {
    let current = build_current_snapshot(state, game);
    write_persisted_state(
        &state.dirs.data_dir,
        game,
        &PersistedInstallState::Uninstalled {
            baseline_profile: current.profile_name,
            baseline_specs: current.ordered_specs,
            baseline_bitfix_specs: current.bitfix_specs,
        },
    )
}

#[allow(dead_code)]
pub fn clear_applied_snapshot(data_dir: &Path, game: GameMode) {
    let path = state_file_path(data_dir, game);
    let _ = fs::remove_file(path);
}

pub fn load_persisted_state(data_dir: &Path, game: GameMode) -> Option<PersistedInstallState> {
    let path = state_file_path(data_dir, game);
    let bytes = fs::read(path).ok()?;
    match serde_json::from_slice::<MaybeTaggedInstallState>(&bytes).ok()? {
        MaybeTaggedInstallState::Tagged(state) => Some(state),
        MaybeTaggedInstallState::LegacyInstalled(snapshot) => {
            Some(PersistedInstallState::Installed(snapshot))
        }
    }
}

#[allow(dead_code)]
pub fn load_applied_snapshot(data_dir: &Path, game: GameMode) -> Option<AppliedSnapshot> {
    match load_persisted_state(data_dir, game)? {
        PersistedInstallState::Installed(snapshot) => Some(snapshot),
        PersistedInstallState::Uninstalled { .. } => None,
    }
}

pub fn evaluate_sync_status(state: &State, game: GameMode) -> InstallSyncStatus {
    let Some(pak_path) = expected_output_pak(state, game) else {
        return InstallSyncStatus::Unconfigured;
    };
    let current = build_current_snapshot(state, game);
    let persisted = match load_persisted_state(&state.dirs.data_dir, game) {
        Some(p) => p,
        None => {
            let baseline = if pak_path.is_file() {
                PersistedInstallState::Installed(current)
            } else {
                PersistedInstallState::Uninstalled {
                    baseline_profile: current.profile_name,
                    baseline_specs: current.ordered_specs,
                    baseline_bitfix_specs: current.bitfix_specs,
                }
            };
            let _ = write_persisted_state(&state.dirs.data_dir, game, &baseline);
            return InstallSyncStatus::InSync;
        }
    };

    let applied = match persisted {
        PersistedInstallState::Installed(snapshot) => snapshot,
        PersistedInstallState::Uninstalled {
            baseline_profile,
            baseline_specs,
            baseline_bitfix_specs,
        } => {
            if current.output_pak_len.is_some() {
                return InstallSyncStatus::PendingChanges(vec![
                    "Mod bundle exists on disk without recorded apply — click Apply changes"
                        .to_string(),
                ]);
            }
            let changed = current.profile_name != baseline_profile
                || current.ordered_specs != baseline_specs
                || (game == GameMode::Drg && current.bitfix_specs != baseline_bitfix_specs);
            let has_anything_to_install = !current.ordered_specs.is_empty()
                || (game == GameMode::Drg && current.bitfix_enabled && !current.bitfix_specs.is_empty());
            if changed && has_anything_to_install {
                return InstallSyncStatus::PendingChanges(vec![
                    "Mod selection changed — click Apply changes to install".to_string(),
                ]);
            }
            return InstallSyncStatus::InSync;
        }
    };

    let mut reasons = Vec::new();
    if current.output_pak_len.is_none() {
        reasons.push(format!("{} is missing on disk", pak_path.display()));
    } else if current.output_pak_len != applied.output_pak_len
        || current.output_pak_mtime != applied.output_pak_mtime
    {
        reasons.push("Installed mod bundle was modified outside mint-notag-plus".to_string());
    }
    if current.profile_name != applied.profile_name {
        reasons.push(format!(
            "Active profile changed ({} -> {})",
            applied.profile_name, current.profile_name
        ));
    }
    if current.ordered_specs != applied.ordered_specs {
        reasons.push("Enabled mods or load priorities changed".to_string());
    }
    if game == GameMode::Drg {
        if current.enable_modded_tag != applied.enable_modded_tag {
            reasons.push("[MODDED] tag setting changed".to_string());
        }
        if current.ue4ss_enabled != applied.ue4ss_enabled {
            reasons.push("UE4SS setting changed".to_string());
        }
        if current.bitfix_enabled != applied.bitfix_enabled {
            reasons.push("Bitfix setting changed".to_string());
        }
        if current.bitfix_specs != applied.bitfix_specs {
            reasons.push("Enabled Bitfix scripts changed".to_string());
        }
    }

    if reasons.is_empty() {
        InstallSyncStatus::InSync
    } else {
        InstallSyncStatus::PendingChanges(reasons)
    }
}

pub struct InstallationTracker {
    last_game: Option<GameMode>,
    last_config_rev: u64,
    last_mod_data_rev: u64,
    last_store_rev: u64,
    dirty: bool,
    status: InstallSyncStatus,
}

impl Default for InstallationTracker {
    fn default() -> Self {
        Self {
            last_game: None,
            last_config_rev: 0,
            last_mod_data_rev: 0,
            last_store_rev: 0,
            dirty: true,
            status: InstallSyncStatus::Unconfigured,
        }
    }
}

impl InstallationTracker {
    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    pub fn status(&mut self, state: &State) -> &InstallSyncStatus {
        let game = state.active_game();
        let config_rev = state.config.revision();
        let mod_data_rev = state.active_mod_data().revision();
        let store_rev = state.store.metadata_revision();

        if self.dirty
            || self.last_game != Some(game)
            || self.last_config_rev != config_rev
            || self.last_mod_data_rev != mod_data_rev
            || self.last_store_rev != store_rev
        {
            self.last_game = Some(game);
            self.last_config_rev = config_rev;
            self.last_mod_data_rev = mod_data_rev;
            self.last_store_rev = store_rev;
            self.dirty = false;
            self.status = evaluate_sync_status(state, game);
        }

        &self.status
    }
}
