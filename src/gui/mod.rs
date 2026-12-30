mod bitfix_window;
mod edit_history;
mod find_string;
mod folder_import;
mod group_management;
mod message;
mod multi_select;
mod named_combobox;
mod profile_management;
mod request_counter;
mod settings_window;
mod toggle_switch;

//#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")] // hide console window on Windows in release

use std::cmp::Ordering;
use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet};
use std::hash::{Hash, Hasher};
use std::ops::RangeInclusive;
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use std::{
    collections::{HashMap, HashSet},
    ops::DerefMut,
    path::PathBuf,
};

use anyhow::{anyhow, Result};
use eframe::egui::{Button, CollapsingHeader, Label, RichText, Visuals};
use eframe::epaint::{Pos2, Vec2};
use eframe::{
    egui::{self, FontSelection, Layout, TextFormat, Ui},
    emath::{Align, Align2},
    epaint::{text::LayoutJob, Color32, Stroke},
};
use egui_commonmark::{CommonMarkCache, CommonMarkViewer};
use itertools::Itertools as _;
use strum::{EnumIter, IntoEnumIterator};
use tokio::{
    sync::mpsc::{self, Receiver, Sender},
    task::JoinHandle,
};
use tracing::{debug, trace};

use crate::mod_lints::{LintId, LintReport, SplitAssetPair};
use crate::state::installation_state::{self, InstallGate, InstallationTracker};
use crate::state::local_mods;
use crate::state::SortingConfig;
use crate::Dirs;
use crate::{
    integrate::uninstall,
    providers::{
        ApprovalStatus, FetchProgress, ModInfo, ModSpecification, ModStore, ModioTags,
        ProviderFactory, RequiredStatus,
    },
    state::{
        new_id, ModConfig, ModData_v0_2_0 as ModData, ModNotes_v0_0_0 as ModNotes, ModOrGroup,
        ModProfile, State,
    },
};
use bitfix_window::BitfixWindow;
use edit_history::ModEditHistory;
use find_string::FindString;
use folder_import::{FolderImportAction, FolderImportModal};
use group_management::{GroupMenuAction, GroupUiState};
use message::MessageHandle;
use mint_lib::GameMode;
use multi_select::MultiSelectState;
use profile_management::{ManagementUiState, ProfileBarAction};
use request_counter::{RequestCounter, RequestID};
use settings_window::{SettingsAction, SettingsWindow};

use self::message::ModDetails;
use self::toggle_switch::toggle_switch;

pub fn gui(dirs: Dirs, args: Option<Vec<String>>) -> Result<()> {
    let options = eframe::NativeOptions {
        centered: true,
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([900.0, 600.0])
            .with_drag_and_drop(true)
            .with_icon(std::sync::Arc::new(egui::IconData {
                rgba: image::load_from_memory(include_bytes!("../../assets/icon-gui.ico"))
                    .unwrap()
                    .to_rgba8()
                    .to_vec(),
                width: 32,
                height: 32,
            })),
        ..Default::default()
    };
    eframe::run_native(
        &format!("mint-notag-plus {}", env!("CARGO_PKG_VERSION")),
        options,
        Box::new(|cc| Box::new(App::new(cc, dirs, args).unwrap())),
    )
    .map_err(|e| anyhow!("{e}"))?;
    Ok(())
}

pub mod colors {
    use eframe::epaint::Color32;

    pub const AMBER: Color32 = Color32::from_rgb(255, 191, 0);

    pub const DARK_GREEN: Color32 = Color32::DARK_GREEN;
    pub const DARKER_GREEN: Color32 = Color32::from_rgb(0, 80, 0);

    pub const DARK_RED: Color32 = Color32::DARK_RED;
    pub const DARKER_RED: Color32 = Color32::from_rgb(110, 0, 0);

    pub const GOLD: Color32 = Color32::from_rgb(200, 170, 100);
    pub const DARK_GOLD: Color32 = Color32::from_rgb(150, 125, 70);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum GuiTheme {
    Light,
    Dark,
}

impl GuiTheme {
    pub(crate) fn visuals(self) -> Visuals {
        match self {
            GuiTheme::Light => Visuals::light(),
            GuiTheme::Dark => Visuals::dark(),
        }
    }
}

#[derive(PartialEq, Eq, Debug, EnumIter, Clone, Copy, serde::Serialize, serde::Deserialize)]
pub enum SortBy {
    Enabled,
    Name,
    Priority,
    Provider,
    RequiredStatus,
    ApprovalCategory,
    LastUpdated,
}

impl SortBy {
    fn as_str(&self) -> &'static str {
        match self {
            SortBy::Enabled => "Enabled",
            SortBy::Name => "Name",
            SortBy::Priority => "Priority",
            SortBy::Provider => "Provider",
            SortBy::RequiredStatus => "RequiredByAll",
            SortBy::ApprovalCategory => "Approval",
            SortBy::LastUpdated => "Last Updated",
        }
    }
}

#[derive(PartialEq, Eq, Hash, Debug, EnumIter, Clone, Copy)]
pub enum ModTag {
    Verified,
    Approved,
    Sandbox,
    RequiredByAll,
    Optional,
    QoL,
    Gameplay,
    Audio,
    Visual,
    Framework,
}

impl ModTag {
    pub fn label(self) -> &'static str {
        match self {
            ModTag::Verified => "Verified",
            ModTag::Approved => "Approved",
            ModTag::Sandbox => "Sandbox",
            ModTag::RequiredByAll => "RequiredByAll",
            ModTag::Optional => "Optional",
            ModTag::QoL => "QoL",
            ModTag::Gameplay => "Gameplay",
            ModTag::Audio => "Audio",
            ModTag::Visual => "Visual",
            ModTag::Framework => "Framework",
        }
    }

    pub fn badge(self) -> Option<(&'static str, Color32)> {
        match self {
            ModTag::Verified => Some(("V", Color32::LIGHT_GREEN)),
            ModTag::Approved => Some(("A", Color32::LIGHT_BLUE)),
            ModTag::Sandbox => Some(("S", Color32::LIGHT_YELLOW)),
            ModTag::RequiredByAll => Some(("R", Color32::LIGHT_RED)),
            ModTag::Optional
            | ModTag::QoL
            | ModTag::Gameplay
            | ModTag::Audio
            | ModTag::Visual
            | ModTag::Framework => None,
        }
    }

    pub fn matches_mod(self, info: Option<&ModInfo>) -> bool {
        let Some(tags) = info.and_then(|i| i.modio_tags.as_ref()) else {
            return false;
        };
        match self {
            ModTag::Verified => tags.approval_status == ApprovalStatus::Verified,
            ModTag::Approved => tags.approval_status == ApprovalStatus::Approved,
            ModTag::Sandbox => tags.approval_status == ApprovalStatus::Sandbox,
            ModTag::RequiredByAll => tags.required_status == RequiredStatus::RequiredByAll,
            ModTag::Optional => tags.required_status == RequiredStatus::Optional,
            ModTag::QoL => tags.qol,
            ModTag::Gameplay => tags.gameplay,
            ModTag::Audio => tags.audio,
            ModTag::Visual => tags.visual,
            ModTag::Framework => tags.framework,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TagFilterState {
    #[default]
    Off,
    Include,
    Exclude,
}

impl TagFilterState {
    pub fn cycle(self) -> Self {
        match self {
            TagFilterState::Off => TagFilterState::Include,
            TagFilterState::Include => TagFilterState::Exclude,
            TagFilterState::Exclude => TagFilterState::Off,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TagMatchMode {
    #[default]
    All,
    Any,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TagFilter {
    pub states: HashMap<ModTag, TagFilterState>,
    pub match_mode: TagMatchMode,
}

impl TagFilter {
    pub fn state(&self, tag: ModTag) -> TagFilterState {
        self.states.get(&tag).copied().unwrap_or(TagFilterState::Off)
    }

    pub fn set_state(&mut self, tag: ModTag, state: TagFilterState) {
        if state == TagFilterState::Off {
            self.states.remove(&tag);
        } else {
            self.states.insert(tag, state);
        }
    }

    pub fn clear(&mut self) {
        self.states.clear();
    }

    pub fn active_count(&self) -> usize {
        self.states.len()
    }

    pub fn is_active(&self) -> bool {
        !self.states.is_empty()
    }

    pub fn matches(&self, info: Option<&ModInfo>) -> bool {
        if self.states.is_empty() {
            return true;
        }

        let mut has_includes = false;
        let mut all_includes_matched = true;
        let mut any_include_matched = false;

        for (&tag, &state) in &self.states {
            let matched = tag.matches_mod(info);
            match state {
                TagFilterState::Off => {}
                TagFilterState::Exclude => {
                    if matched {
                        return false;
                    }
                }
                TagFilterState::Include => {
                    has_includes = true;
                    if matched {
                        any_include_matched = true;
                    } else {
                        all_includes_matched = false;
                    }
                }
            }
        }

        if !has_includes {
            true
        } else {
            match self.match_mode {
                TagMatchMode::All => all_includes_matched,
                TagMatchMode::Any => any_include_matched,
            }
        }
    }
}

const FOLDER_LOGO_PNG: &[u8] = include_bytes!("../../assets/folder.png");
const HTTP_LOGO_PNG: &[u8] = include_bytes!("../../assets/globe.png");
const MODIO_LOGO_PNG: &[u8] = include_bytes!("../../assets/modio-cog-blue.png");
const HEADER_PNG: &[u8] = include_bytes!("../../assets/header.png");

struct DndModItem<'a, T> {
    id: egui::Id,
    item: &'a mut T,
}

impl<'a, T> egui_dnd::DragDropItem for DndModItem<'a, T> {
    fn id(&self) -> egui::Id {
        self.id
    }
}

#[derive(Clone, PartialEq, Eq)]
struct ProfileCacheKey {
    game: GameMode,
    profile_name: String,
    data_fingerprint: u64,
    store_rev: u64,
    notes_rev: u64,
    pending_updates_fingerprint: u64,
    sorting_config: Option<SortingConfig>,
    tag_filter: TagFilter,
    now_minute: u64,
}

struct CachedModRow {
    info: Option<Arc<ModInfo>>,
    name_lower: String,
    selected_version_text: String,
    local_badge: Option<&'static str>,
    unsatisfied_deps: Vec<(ModSpecification, String, bool)>,
    active_missing_deps: Vec<ModSpecification>,
    has_missing_deps: bool,
    has_dep_entries: bool,
    actions_hover: String,
    missing_deps_msg: Option<String>,
    is_duplicate: bool,
    age_label: String,
    age_hover: String,
    has_pending_update: bool,
    note: Option<String>,
    matches_tag_filter: bool,
}

struct CachedGroupUi {
    enabled_count: usize,
    total_count: usize,
    rows: Vec<CachedModRow>,
    sorted_order: Option<Vec<usize>>,
    matches_tag_filter: bool,
}

enum CachedTopEntry {
    Individual(CachedModRow),
    Group(CachedGroupUi),
}

struct ProfileUiCache {
    key: ProfileCacheKey,
    active_mods_count: usize,
    total_mods_count: usize,
    group_names_snapshot: Vec<String>,
    top_entries: Vec<CachedTopEntry>,
    sorted_visible_indices: Option<Vec<usize>>,
}

impl ProfileUiCache {
    fn any_search_match(&self, lower_query: &str) -> bool {
        for entry in &self.top_entries {
            match entry {
                CachedTopEntry::Individual(row) => {
                    if row.matches_tag_filter && row.name_lower.contains(lower_query) {
                        return true;
                    }
                }
                CachedTopEntry::Group(grp) => {
                    for row in &grp.rows {
                        if row.matches_tag_filter && row.name_lower.contains(lower_query) {
                            return true;
                        }
                    }
                }
            }
        }
        false
    }
}

#[derive(Default)]
struct ProfileRenderState {
    dnd_was_active: bool,
    hovered_any_handle: bool,
    mod_row_height: Option<f32>,
}

pub struct App {
    default_visuals: Visuals,
    args: Option<Vec<String>>,
    tx: Sender<message::Message>,
    rx: Receiver<message::Message>,
    state: State,
    resolve_mod: String,
    resolve_mod_rid: Option<MessageHandle<()>>,
    integrate_rid: Option<MessageHandle<HashMap<ModSpecification, SpecFetchProgress>>>,
    update_rid: Option<MessageHandle<()>>,
    check_updates_rid: Option<MessageHandle<()>>,
    has_run_init: bool,
    request_counter: RequestCounter,
    window_provider_parameters: Option<WindowProviderParameters>,
    search_string: String,
    scroll_to_match: bool,
    focus_search: bool,
    settings_window: Option<SettingsWindow>,
    bitfix_window: Option<BitfixWindow>,
    folder_import_modal: Option<FolderImportModal>,
    management_ui: ManagementUiState,
    group_ui: GroupUiState,
    edit_history: ModEditHistory,
    multi_select: MultiSelectState,
    installation_tracker: InstallationTracker,
    install_gate: Option<InstallGate>,
    pending_launch_after_apply: Option<String>,
    confirm_launch_modal: Option<String>,
    status_details_modal: bool,
    about_window: Option<WindowAbout>,
    notes_window: HashMap<String, WindowNotes>,
    folder_texture_handle: Option<egui::TextureHandle>,
    http_texture_handle: Option<egui::TextureHandle>,
    modio_texture_handle: Option<egui::TextureHandle>,
    header_texture_handle: Option<egui::TextureHandle>,
    last_action: Option<LastAction>,
    available_update: Option<GitHubRelease>,
    show_update_time: Option<SystemTime>,
    open_profiles: HashSet<String>,
    lint_rid: Option<MessageHandle<()>>,
    lint_report_window: Option<WindowLintReport>,
    lint_report: Option<LintReport>,
    lints_toggle_window: Option<WindowLintsToggle>,
    lint_options: LintOptions,
    update_cmark_cache: CommonMarkCache,
    pending_delete: Option<usize>,
    detailed_mod_info_windows: HashMap<u32, WindowDetailedModInfo>,
    mod_details: HashMap<u32, ModDetails>,
    fetch_mod_details_rid: HashMap<u32, MessageHandle<()>>,
    mod_details_thumbnail_texture_handle: HashMap<u32, egui::TextureHandle>,
    pub(crate) pending_update_mods: HashSet<u32>,
    confirm_update_mods_window: bool,
    tag_filter: TagFilter,
    profile_ui_cache: Option<Box<ProfileUiCache>>,
    profile_render_state: ProfileRenderState,
}

#[derive(Default)]
struct LintOptions {
    archive_with_multiple_paks: bool,
    archive_with_only_non_pak_files: bool,
    asset_register_bin: bool,
    conflicting: bool,
    empty_archive: bool,
    outdated_pak_version: bool,
    shader_files: bool,
    non_asset_files: bool,
    split_asset_pairs: bool,
    unmodified_game_assets: bool,
}

struct LastAction {
    timestamp: Instant,
    status: LastActionStatus,
}

impl LastAction {
    fn success(msg: String) -> Self {
        Self {
            timestamp: Instant::now(),
            status: LastActionStatus::Success(msg),
        }
    }

    fn failure(msg: String) -> Self {
        Self {
            timestamp: Instant::now(),
            status: LastActionStatus::Failure(msg),
        }
    }

    fn timeago(&self) -> String {
        let duration = Instant::now().duration_since(self.timestamp);
        let seconds = duration.as_secs();
        if seconds < 60 {
            format!("{}s ago", seconds)
        } else if seconds < 3600 {
            format!("{}m ago", seconds / 60)
        } else {
            ">1h ago".into()
        }
    }

    fn next_repaint_delay(&self) -> Option<std::time::Duration> {
        let elapsed = Instant::now().duration_since(self.timestamp);
        let secs = elapsed.as_secs();
        if secs < 60 {
            let rem_nanos = 1_000_000_000u64.saturating_sub(u64::from(elapsed.subsec_nanos()));
            Some(
                std::time::Duration::from_nanos(rem_nanos)
                    .max(std::time::Duration::from_millis(100)),
            )
        } else if secs < 3600 {
            Some(std::time::Duration::from_secs(60 - (secs % 60)))
        } else {
            None
        }
    }
}

enum LastActionStatus {
    Success(String),
    Failure(String),
}

impl App {
    fn new(cc: &eframe::CreationContext, dirs: Dirs, args: Option<Vec<String>>) -> Result<Self> {
        Self::set_custom_fonts(&cc.egui_ctx);

        cc.egui_ctx.style_mut(|style| {
            style.interaction.selectable_labels = false;
        });

        let (tx, rx) = mpsc::channel(10);
        let state = State::init(dirs)?;

        Ok(Self {
            default_visuals: cc
                .integration_info
                .system_theme
                .map(|t| t.egui_visuals())
                .unwrap_or_default(),
            args,
            tx,
            rx,
            request_counter: Default::default(),
            state,
            resolve_mod: Default::default(),
            resolve_mod_rid: None,
            integrate_rid: None,
            update_rid: None,
            check_updates_rid: None,
            has_run_init: false,
            window_provider_parameters: None,
            search_string: Default::default(),
            scroll_to_match: false,
            focus_search: false,
            settings_window: None,
            bitfix_window: None,
            folder_import_modal: None,
            management_ui: ManagementUiState::default(),
            group_ui: GroupUiState::default(),
            edit_history: ModEditHistory::default(),
            multi_select: MultiSelectState::default(),
            installation_tracker: InstallationTracker::default(),
            install_gate: None,
            pending_launch_after_apply: None,
            confirm_launch_modal: None,
            status_details_modal: false,
            about_window: None,
            notes_window: HashMap::default(),
            folder_texture_handle: None,
            http_texture_handle: None,
            modio_texture_handle: None,
            header_texture_handle: None,
            last_action: None,
            available_update: None,
            show_update_time: None,
            open_profiles: Default::default(),
            lint_rid: None,
            lint_report_window: None,
            lint_report: None,
            lints_toggle_window: None,
            lint_options: LintOptions::default(),
            update_cmark_cache: Default::default(),
            pending_delete: None,
            detailed_mod_info_windows: HashMap::default(),
            mod_details: HashMap::default(),
            fetch_mod_details_rid: HashMap::default(),
            mod_details_thumbnail_texture_handle: HashMap::default(),
            pending_update_mods: HashSet::default(),
            confirm_update_mods_window: false,
            tag_filter: TagFilter::default(),
            profile_ui_cache: None,
            profile_render_state: ProfileRenderState::default(),
        })
    }

    pub(crate) fn poll_messages_and_reap_tasks(&mut self) {
        // Snapshot pre-finished task IDs BEFORE draining rx to avoid racing with a
        // task that sent its completion message and finished right after try_recv.
        let fin_integrate = self
            .integrate_rid
            .as_ref()
            .filter(|h| h.handle.is_finished())
            .map(|h| h.rid);
        let fin_resolve = self
            .resolve_mod_rid
            .as_ref()
            .filter(|h| h.handle.is_finished())
            .map(|h| h.rid);
        let fin_update = self
            .update_rid
            .as_ref()
            .filter(|h| h.handle.is_finished())
            .map(|h| h.rid);
        let fin_check = self
            .check_updates_rid
            .as_ref()
            .filter(|h| h.handle.is_finished())
            .map(|h| h.rid);
        let fin_lint = self
            .lint_rid
            .as_ref()
            .filter(|h| self.lint_report.is_none() && h.handle.is_finished())
            .map(|h| h.rid);
        let fin_details: Vec<(u32, RequestID)> = self
            .fetch_mod_details_rid
            .iter()
            .filter(|(_, h)| h.handle.is_finished())
            .map(|(id, h)| (*id, h.rid))
            .collect();

        while let Ok(msg) = self.rx.try_recv() {
            msg.handle(self);
        }

        if fin_integrate.is_some()
            && self.integrate_rid.as_ref().map(|h| h.rid) == fin_integrate
        {
            self.integrate_rid = None;
            self.install_gate = None;
            self.pending_launch_after_apply = None;
            self.last_action = Some(LastAction::failure(
                "Mod integration task terminated unexpectedly — check mint.log for details"
                    .to_string(),
            ));
        }
        if fin_resolve.is_some() && self.resolve_mod_rid.as_ref().map(|h| h.rid) == fin_resolve {
            self.resolve_mod_rid = None;
            self.last_action = Some(LastAction::failure(
                "Mod resolution task terminated unexpectedly — check mint.log for details"
                    .to_string(),
            ));
        }
        if fin_update.is_some() && self.update_rid.as_ref().map(|h| h.rid) == fin_update {
            self.update_rid = None;
            self.last_action = Some(LastAction::failure(
                "Cache update task terminated unexpectedly — check mint.log for details"
                    .to_string(),
            ));
        }
        if fin_lint.is_some() && self.lint_rid.as_ref().map(|h| h.rid) == fin_lint {
            self.lint_rid = None;
            if self.lint_report.is_none() {
                self.lint_report_window = None;
            }
            self.last_action = Some(LastAction::failure(
                "Lint task terminated unexpectedly — check mint.log for details".to_string(),
            ));
        }
        if fin_check.is_some() && self.check_updates_rid.as_ref().map(|h| h.rid) == fin_check {
            self.check_updates_rid = None;
        }
        for (id, rid) in fin_details {
            if self.fetch_mod_details_rid.get(&id).map(|h| h.rid) == Some(rid) {
                self.fetch_mod_details_rid.remove(&id);
            }
        }
    }

    pub(crate) fn record_undo_snapshot_for(&mut self, game: GameMode) {
        let snap: ModData = (**self.state.mod_data_for(game)).clone();
        self.edit_history.record_snapshot(game, &snap);
    }

    pub(crate) fn open_modio_token_prompt(&mut self) {
        if let Some(factory) = ModStore::get_provider_factories().find(|f| f.id == "modio") {
            self.window_provider_parameters = Some(WindowProviderParameters::new(factory, &self.state));
        }
    }

    pub(crate) fn count_active_profile_pending_updates(&self) -> usize {
        if self.pending_update_mods.is_empty() {
            return 0;
        }
        let mod_data = self.state.active_mod_data();
        let active_profile = &mod_data.active_profile;
        let mut count = 0;
        mod_data.for_each_mod(active_profile, |mc| {
            if self
                .state
                .store
                .has_pending_update(&mc.spec, &self.pending_update_mods)
            {
                count += 1;
            }
        });
        count
    }

    fn enabled_pending_update_mods(&self) -> Vec<(String, String)> {
        if self.pending_update_mods.is_empty() {
            return Vec::new();
        }
        let mod_data = self.state.active_mod_data();
        let active_profile = &mod_data.active_profile;
        let mut mods = Vec::new();
        let mut seen_urls = HashSet::new();
        mod_data.for_each_enabled_mod(active_profile, |mc| {
            if self
                .state
                .store
                .has_pending_update(&mc.spec, &self.pending_update_mods)
                && seen_urls.insert(mc.spec.url.clone())
            {
                let name = self
                    .state
                    .store
                    .get_mod_info(&mc.spec)
                    .map(|i| i.name)
                    .unwrap_or_else(|| mc.spec.url.clone());
                mods.push((name, mc.spec.url.clone()));
            }
        });
        mods
    }

    fn start_integration(&mut self, ctx: &egui::Context) {
        let game = self.state.active_game();
        let Some(pak_path) = self.state.active_pak_path() else {
            return;
        };
        let mod_data = self.state.mod_data_for(game);
        let active_profile = mod_data.active_profile.clone();
        let mods: Vec<ModSpecification> = mod_data
            .ordered_enabled_mods(&active_profile)
            .into_iter()
            .map(|mc| mc.spec)
            .collect();

        let bitfix_scripts: Vec<(String, PathBuf)> = if game == GameMode::Drg {
            self.state
                .mod_data
                .bitfix_scripts
                .iter()
                .filter(|m| m.enabled)
                .map(|m| {
                    let p = PathBuf::from(&m.spec.url);
                    let name = p
                        .file_name()
                        .map(|s| s.to_string_lossy().to_string())
                        .unwrap_or_else(|| m.spec.url.clone());
                    (name, p)
                })
                .collect()
        } else {
            Vec::new()
        };

        let gate = InstallGate::new();
        self.install_gate = Some(gate.clone());
        self.last_action = None;
        self.integrate_rid = Some(message::Integrate::send(
            &mut self.request_counter,
            game,
            self.state.store.clone(),
            self.state.dirs.cache_dir.clone(),
            mods,
            pak_path,
            self.state.config.enable_modded_tag,
            self.state.config.ue4ss_enabled,
            self.state.config.ue4ss_zip_override.clone(),
            self.state.config.rc_zip_override.clone(),
            self.state.config.bitfix_enabled,
            bitfix_scripts,
            gate,
            self.tx.clone(),
            ctx.clone(),
        ));
    }

    fn active_game_launch_url(&self) -> String {
        let game = self.state.active_game();
        let rc_app_id = self
            .state
            .config
            .rogue_core_pak_path
            .as_ref()
            .and_then(|_| mint_lib::RcInstallation::find().and_then(|i| i.steam_app_id));
        game.steam_launch_url(rc_app_id)
    }

    fn maybe_relocate_paths(&mut self, paths: Vec<PathBuf>) -> Vec<PathBuf> {
        if !self.state.config.auto_move_local_mods {
            return paths;
        }
        let target = self.state.effective_local_mods_dir();
        match local_mods::relocate_dropped_paths(&paths, &target) {
            Ok(moved) => {
                self.state.store.clear_local_caches();
                moved
            }
            Err(e) => {
                self.last_action = Some(LastAction::failure(format!(
                    "Failed to auto-move local mods: {e}"
                )));
                paths
            }
        }
    }

    fn set_custom_fonts(ctx: &egui::Context) {
        let mut fonts = egui::FontDefinitions::default();

        fonts.font_data.insert(
            "my_font".to_owned(),
            egui::FontData::from_static(include_bytes!(
                "../../assets/NotoSansSC-Light.ttf"
            )),
        );

        fonts
            .families
            .entry(egui::FontFamily::Proportional)
            .or_default()
            .insert(0, "my_font".to_owned());

        fonts
            .families
            .entry(egui::FontFamily::Monospace)
            .or_default()
            .insert(0, "my_font".to_owned());

        ctx.set_fonts(fonts);
    }

    fn ensure_profile_ui_cache(
        &mut self,
        egui_ctx: &egui::Context,
        profile_name: &str,
        now_secs: u64,
    ) {
        let active_game = self.state.active_game();
        let sorting_config = self.get_sorting_config();
        let tag_filter = self.tag_filter.clone();
        let mod_data = self.state.mod_data_for(active_game);

        let mut hasher = DefaultHasher::new();
        if let Some(prof) = mod_data.profiles.get(profile_name) {
            prof.mods.hash(&mut hasher);
            prof.ignored_dependencies.hash(&mut hasher);
        }
        for (gname, grp) in &mod_data.groups {
            gname.hash(&mut hasher);
            grp.id.hash(&mut hasher);
            grp.tint_color.hash(&mut hasher);
            grp.mods.hash(&mut hasher);
        }
        let data_fingerprint = hasher.finish();

        let pending_updates_fingerprint = if self.pending_update_mods.is_empty() {
            0
        } else {
            let mut acc = self.pending_update_mods.len() as u64;
            for &id in &self.pending_update_mods {
                acc = acc.wrapping_add((id as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15));
            }
            acc
        };

        let key = ProfileCacheKey {
            game: active_game,
            profile_name: profile_name.to_string(),
            data_fingerprint,
            store_rev: self.state.store.metadata_revision(),
            notes_rev: self.state.mod_notes.revision(),
            pending_updates_fingerprint,
            sorting_config: sorting_config.clone(),
            tag_filter: tag_filter.clone(),
            now_minute: now_secs / 60,
        };

        if self
            .profile_ui_cache
            .as_ref()
            .is_some_and(|cached| cached.key == key)
        {
            return;
        }

        let group_names_snapshot: Vec<String> = mod_data.groups.keys().cloned().collect();
        let Some(prof) = mod_data.profiles.get(profile_name) else {
            self.profile_ui_cache = Some(Box::new(ProfileUiCache {
                key,
                active_mods_count: 0,
                total_mods_count: 0,
                group_names_snapshot,
                top_entries: Vec::new(),
                sorted_visible_indices: None,
            }));
            return;
        };

        let ignored_deps: Vec<ModSpecification> =
            prof.ignored_dependencies.iter().cloned().collect();
        let mut enabled_specs: Vec<(Option<usize>, ModSpecification)> = Vec::new();
        for (i, item) in prof.mods.iter().enumerate() {
            match item {
                ModOrGroup::Individual(mc) => {
                    if mc.enabled {
                        enabled_specs.push((Some(i), mc.spec.clone()));
                    }
                }
                ModOrGroup::Group {
                    group_name,
                    enabled,
                    member_overrides,
                    ..
                } => {
                    if *enabled {
                        if let Some(grp) = mod_data.groups.get(group_name) {
                            for m in &grp.mods {
                                if member_overrides.enabled(m) {
                                    enabled_specs.push((None, m.spec.clone()));
                                }
                            }
                        }
                    }
                }
            }
        }
        let active_mods_count = enabled_specs.len();
        let total_mods_count = prof.mods.len();

        let mut local_paths_to_probe: Vec<PathBuf> = Vec::new();
        let mut dep_name_cache: HashMap<String, String> = HashMap::new();
        let store = &self.state.store;
        let mod_notes = &self.state.mod_notes.notes;
        let pending_update_mods = &self.pending_update_mods;

        let mut build_cached_row = |mc: &ModConfig,
                                    is_enabled: bool,
                                    top_row_index: Option<usize>|
         -> CachedModRow {
            let (info_opt, probe_path) = store.get_mod_info_nonblocking(&mc.spec);
            if let Some(p) = probe_path {
                local_paths_to_probe.push(p);
            }
            let matches_tag_filter = tag_filter.matches(info_opt.as_ref());
            if let Some(info) = info_opt {
                let name_lower = info.name.to_lowercase();
                let selected_version_text = if info.provider == "file" {
                    String::new()
                } else {
                    store.get_version_name(&mc.spec).unwrap_or_default()
                };
                let local_badge = if info.provider == "file" {
                    store
                        .peek_local_mod_kind(std::path::Path::new(&mc.spec.url))
                        .and_then(|k| k.badge())
                } else {
                    None
                };

                let unsatisfied_deps = if is_enabled && !info.suggested_dependencies.is_empty() {
                    info.suggested_dependencies
                        .iter()
                        .filter(|d| !enabled_specs.iter().any(|(_, s)| s.satisfies_dependency(d)))
                        .map(|d| {
                            let is_ignored =
                                ignored_deps.iter().any(|ig| ig.satisfies_dependency(d));
                            let display_name = dep_name_cache
                                .entry(d.url.clone())
                                .or_insert_with(|| dep_display_name(store, d))
                                .clone();
                            (d.clone(), display_name, is_ignored)
                        })
                        .collect::<Vec<_>>()
                } else {
                    Vec::new()
                };
                let active_missing_deps = unsatisfied_deps
                    .iter()
                    .filter(|(_, _, is_ignored)| !*is_ignored)
                    .map(|(d, _, _)| d.clone())
                    .collect::<Vec<_>>();
                let has_missing_deps = !active_missing_deps.is_empty();
                let has_dep_entries = !unsatisfied_deps.is_empty();

                let mut actions_hover = if mc.priority != 0 {
                    format!("More options (Load Priority: {})", mc.priority)
                } else {
                    "More options".to_string()
                };
                let missing_deps_msg = if has_missing_deps {
                    let mut msg = "Add missing dependencies:".to_string();
                    for dep in &active_missing_deps {
                        msg.push('\n');
                        msg.push_str(&dep.url);
                    }
                    actions_hover.push_str("\n\u{26A0} Missing dependencies");
                    Some(msg)
                } else if has_dep_entries {
                    let n = unsatisfied_deps.len();
                    actions_hover.push_str(&format!(
                        "\n({n} ignored missing {})",
                        if n == 1 { "dependency" } else { "dependencies" }
                    ));
                    None
                } else {
                    None
                };

                let is_duplicate = is_enabled
                    && top_row_index.is_some()
                    && enabled_specs
                        .iter()
                        .any(|(i, spec)| top_row_index != *i && info.spec.satisfies_dependency(spec));

                let (age_label, age_hover) = if let Some(last_updated) = info.last_updated {
                    format_last_updated_age(now_secs, last_updated)
                } else {
                    (
                        "-".to_string(),
                        "Not downloaded on this PC yet".to_string(),
                    )
                };

                let has_pending_update = store.has_pending_update(&mc.spec, pending_update_mods);
                let note_key = ModNotes::get_note_key(&info);
                let note = mod_notes.get(&note_key).cloned();

                CachedModRow {
                    info: Some(Arc::new(info)),
                    name_lower,
                    selected_version_text,
                    local_badge,
                    unsatisfied_deps,
                    active_missing_deps,
                    has_missing_deps,
                    has_dep_entries,
                    actions_hover,
                    missing_deps_msg,
                    is_duplicate,
                    age_label,
                    age_hover,
                    has_pending_update,
                    note,
                    matches_tag_filter,
                }
            } else {
                CachedModRow {
                    info: None,
                    name_lower: mc.spec.url.to_lowercase(),
                    selected_version_text: String::new(),
                    local_badge: None,
                    unsatisfied_deps: Vec::new(),
                    active_missing_deps: Vec::new(),
                    has_missing_deps: false,
                    has_dep_entries: false,
                    actions_hover: String::new(),
                    missing_deps_msg: None,
                    is_duplicate: false,
                    age_label: String::new(),
                    age_hover: String::new(),
                    has_pending_update: false,
                    note: None,
                    matches_tag_filter,
                }
            }
        };

        let mut top_entries = Vec::with_capacity(prof.mods.len());
        for (store_idx, item) in prof.mods.iter().enumerate() {
            match item {
                ModOrGroup::Individual(mc) => {
                    top_entries.push(CachedTopEntry::Individual(build_cached_row(
                        mc,
                        mc.enabled,
                        Some(store_idx),
                    )));
                }
                ModOrGroup::Group {
                    group_name,
                    member_overrides,
                    ..
                } => {
                    if let Some(group_data) = mod_data.groups.get(group_name) {
                        let mut enabled_count = 0usize;
                        let mut rows = Vec::with_capacity(group_data.mods.len());
                        for m in &group_data.mods {
                            let member_en = member_overrides.enabled(m);
                            if member_en {
                                enabled_count += 1;
                            }
                            rows.push(build_cached_row(m, member_en, None));
                        }
                        let matches_group_filter = !tag_filter.is_active()
                            || rows.iter().any(|r| r.matches_tag_filter);
                        let sorted_order = sorting_config.as_ref().map(|sc| {
                            let comp = sort_mods(sc.clone());
                            let wrapped: Vec<ModOrGroup> = group_data
                                .mods
                                .iter()
                                .map(|m| {
                                    let mut copy = m.clone();
                                    copy.enabled = member_overrides.enabled(m);
                                    ModOrGroup::Individual(copy)
                                })
                                .collect();
                            let mut order: Vec<usize> = (0..group_data.mods.len()).collect();
                            order.sort_by(|&ia, &ib| {
                                comp(
                                    (&wrapped[ia], rows[ia].info.as_deref()),
                                    (&wrapped[ib], rows[ib].info.as_deref()),
                                )
                            });
                            order
                        });
                        top_entries.push(CachedTopEntry::Group(CachedGroupUi {
                            enabled_count,
                            total_count: group_data.mods.len(),
                            rows,
                            sorted_order,
                            matches_tag_filter: matches_group_filter,
                        }));
                    } else {
                        top_entries.push(CachedTopEntry::Group(CachedGroupUi {
                            enabled_count: 0,
                            total_count: 0,
                            rows: Vec::new(),
                            sorted_order: None,
                            matches_tag_filter: !tag_filter.is_active(),
                        }));
                    }
                }
            }
        }

        let sorted_visible_indices = sorting_config.as_ref().map(|sc| {
            let comp = sort_mods_with_groups(sc.clone());
            let items_meta: Vec<_> = prof
                .mods
                .iter()
                .enumerate()
                .map(|(idx, m)| match (m, &top_entries[idx]) {
                    (ModOrGroup::Individual(mc), CachedTopEntry::Individual(row)) => {
                        let info = row.info.as_deref();
                        let prio = Some(mc.priority);
                        let ts = info.and_then(|i| i.last_updated);
                        (idx, info, prio, ts, row.matches_tag_filter)
                    }
                    (ModOrGroup::Group { group_name, .. }, CachedTopEntry::Group(grp_ui)) => {
                        let max_prio = mod_data
                            .groups
                            .get(group_name)
                            .and_then(|g| g.mods.iter().map(|mc| mc.priority).max());
                        let max_ts = grp_ui
                            .rows
                            .iter()
                            .filter_map(|r| r.info.as_deref().and_then(|i| i.last_updated))
                            .max();
                        (idx, None, max_prio, max_ts, grp_ui.matches_tag_filter)
                    }
                    _ => unreachable!(),
                })
                .collect();

            let mut indices: Vec<usize> = items_meta
                .iter()
                .filter(|(_, _, _, _, passes_filter)| *passes_filter)
                .map(|(idx, _, _, _, _)| *idx)
                .collect();

            indices.sort_by(|&ia, &ib| {
                let ma = &items_meta[ia];
                let mb = &items_meta[ib];
                comp(
                    (&prof.mods[ia], ma.1, ma.2, ma.3),
                    (&prof.mods[ib], mb.1, mb.2, mb.3),
                )
            });
            indices
        });

        self.profile_ui_cache = Some(Box::new(ProfileUiCache {
            key,
            active_mods_count,
            total_mods_count,
            group_names_snapshot,
            top_entries,
            sorted_visible_indices,
        }));

        if !local_paths_to_probe.is_empty() {
            let ctx_clone = egui_ctx.clone();
            self.state
                .store
                .prefetch_local_paths_async(local_paths_to_probe, move || {
                    ctx_clone.request_repaint();
                });
        }
    }

    fn ui_profile(&mut self, ui: &mut Ui, profile: &str) {
        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        self.ensure_profile_ui_cache(ui.ctx(), profile, now_secs);
        let cache = self.profile_ui_cache.take().unwrap();
        let tag_filter_active = self.tag_filter.is_active();
        let has_sorting = self.state.config.sorting_config.is_some();

        let active_game = self.state.active_game();
        let local_mods_dir = self.state.effective_local_mods_dir();
        let (
            need_visible_ids,
            has_file_drop_hover,
            pointer_down,
            pointer_pressed,
            pointer_released,
            press_near_handle_col,
        ) = ui.input(|i| {
            let need_vis =
                self.multi_select.active || (i.modifiers.ctrl && i.key_pressed(egui::Key::A));
            let file_hover = !i.raw.hovered_files.is_empty() || !i.raw.dropped_files.is_empty();
            let near_handle = i
                .pointer
                .press_origin()
                .or_else(|| i.pointer.interact_pos())
                .is_some_and(|p| p.x <= 56.0);
            (
                need_vis,
                file_hover,
                i.pointer.any_down(),
                i.pointer.any_pressed(),
                i.pointer.any_released(),
                near_handle,
            )
        });
        let start_dnd = pointer_pressed
            && (self.profile_render_state.hovered_any_handle || press_near_handle_col);
        let continue_dnd = self.profile_render_state.dnd_was_active && (pointer_down || pointer_released);
        let settle_dnd = self.profile_render_state.dnd_was_active && !pointer_down && !pointer_released;
        let use_live_dnd = start_dnd || continue_dnd || settle_dnd;
        self.profile_render_state.dnd_was_active = start_dnd || continue_dnd;
        let hovered_handle_this_frame = std::cell::Cell::new(false);
        let dnd_anim_time = if pointer_down { 0.12 } else { 0.0 };
        let any_popup_open = ui.memory(|m| m.any_popup_open());
        let can_virtualize_rows = !use_live_dnd && !self.scroll_to_match && !any_popup_open;
        let measured_row_height = std::cell::Cell::new(self.profile_render_state.mod_row_height);

        let mod_data_wrapper = match active_game {
            GameMode::Drg => &mut self.state.mod_data,
            GameMode::RogueCore => &mut self.state.rc_mod_data,
        };
        let ModData {
            profiles, groups, ..
        } = mod_data_wrapper.deref_mut().deref_mut();

        struct Ctx {
            needs_save: bool,
            scroll_to_match: bool,
            btn_remove: Option<usize>,
            add_deps: Option<Vec<ModSpecification>>,
            ignore_dep: Option<ModSpecification>,
            unignore_dep: Option<ModSpecification>,
            group_action: GroupMenuAction,
            move_to_group: Option<(usize, String)>,
            move_out_of_group: Option<(String, usize)>,
            top_dnd_update: Option<egui_dnd::DragDropResponse>,
            group_dnd_updates: Vec<(String, egui_dnd::DragDropResponse)>,
        }
        let mut ctx = Ctx {
            needs_save: false,
            scroll_to_match: self.scroll_to_match,
            btn_remove: None,
            add_deps: None,
            ignore_dep: None,
            unignore_dep: None,
            group_action: GroupMenuAction::None,
            move_to_group: None,
            move_out_of_group: None,
            top_dnd_update: None,
            group_dnd_updates: Vec::new(),
        };

        let multi_active = self.multi_select.active;
        let visible_ids_collected = std::cell::RefCell::new(Vec::<String>::new());
        let hovered_drop_group_cell = std::cell::RefCell::new(None::<String>);

        let mut ui_profile = |ui: &mut Ui, profile_name: &str, profile: &mut ModProfile| {
            let ui_mod_tags = |ctx: &mut Ctx, ui: &mut Ui, info: &ModInfo| {
                if let Some(ModioTags {
                    qol,
                    gameplay,
                    audio,
                    visual,
                    framework,
                    required_status,
                    approval_status,
                    versions: _,
                }) = info.modio_tags.as_ref()
                {
                    let mut mk_searchable_modio_tag =
                        |tag_str: &str,
                         ui: &mut Ui,
                         color: Option<egui::Color32>,
                         hover_str: Option<&str>| {
                            let text_color = if color.is_some() {
                                Color32::BLACK
                            } else {
                                Color32::GRAY
                            };
                            let mut job = LayoutJob::default();
                            let mut is_match = false;
                            if !self.search_string.is_empty() {
                                for (m, chunk) in
                                    find_string::FindString::new(tag_str, &self.search_string)
                                {
                                    let background = if m {
                                        is_match = true;
                                        TextFormat {
                                            background: Color32::YELLOW,
                                            color: text_color,
                                            ..Default::default()
                                        }
                                    } else {
                                        TextFormat {
                                            color: text_color,
                                            ..Default::default()
                                        }
                                    };
                                    job.append(chunk, 0.0, background);
                                }
                            } else {
                                job.append(
                                    tag_str,
                                    0.0,
                                    TextFormat {
                                        color: text_color,
                                        ..Default::default()
                                    },
                                );
                            }

                            let button = if let Some(color) = color {
                                egui::Button::new(job)
                                    .small()
                                    .fill(color)
                                    .stroke(egui::Stroke::NONE)
                            } else {
                                egui::Button::new(job).small().stroke(egui::Stroke::NONE)
                            };

                            let res = if let Some(hover_str) = hover_str {
                                ui.add_enabled(false, button)
                                    .on_disabled_hover_text(hover_str)
                            } else {
                                ui.add_enabled(false, button)
                            };

                            if is_match && self.scroll_to_match {
                                res.scroll_to_me(None);
                                ctx.scroll_to_match = false;
                            }
                        };

                    match approval_status {
                        ApprovalStatus::Verified => {
                            mk_searchable_modio_tag(
                                "V",
                                ui,
                                Some(egui::Color32::LIGHT_GREEN),
                                Some("Does not change gameplay elements"),
                            );
                        }
                        ApprovalStatus::Approved => {
                            mk_searchable_modio_tag(
                                "A",
                                ui,
                                Some(egui::Color32::LIGHT_BLUE),
                                Some("Changes gameplay elements"),
                            );
                        }
                        ApprovalStatus::Sandbox => {
                            mk_searchable_modio_tag(
                                "S",
                                ui,
                                Some(egui::Color32::LIGHT_YELLOW),
                                Some("Dramatically changes gameplay elements, awaiting approval or manually added"),
                            );
                        }
                    }

                    match required_status {
                        RequiredStatus::RequiredByAll => {
                            mk_searchable_modio_tag(
                                "R",
                                ui,
                                Some(egui::Color32::LIGHT_RED),
                                Some("All lobby members must use this mod for it to work correctly"),
                            );
                        }
                        RequiredStatus::Optional => {}
                    }

                    if *qol {
                        mk_searchable_modio_tag("QoL", ui, None, None);
                    }
                    if *gameplay {
                        mk_searchable_modio_tag("Gameplay", ui, None, None);
                    }
                    if *audio {
                        mk_searchable_modio_tag("Audio", ui, None, None);
                    }
                    if *visual {
                        mk_searchable_modio_tag("Visual", ui, None, None);
                    }
                    if *framework {
                        mk_searchable_modio_tag("Framework", ui, None, None);
                    }
                }
            };

            let mut ui_mod = |ctx: &mut Ctx,
                              ui: &mut Ui,
                              group: Option<&str>,
                              row_index: usize,
                              row_cache: Option<&CachedModRow>,
                              mc: &mut ModConfig,
                              enabled_slot: &mut bool| {
                let is_enabled = *enabled_slot;
                if !is_enabled {
                    let vis = ui.visuals_mut();
                    vis.override_text_color = Some(vis.text_color());
                    vis.hyperlink_color = vis.text_color();
                }

                if multi_active {
                    let mut checked = self.multi_select.is_selected(&mc.id);
                    let resp = ui.checkbox(&mut checked, "");
                    if resp.clicked() {
                        let mods_key = ui.input(|i| i.modifiers);
                        if mods_key.shift {
                            let vis_ids = visible_ids_collected.borrow();
                            self.multi_select.select_range(&vis_ids, &mc.id);
                        } else {
                            self.multi_select.toggle_one(&mc.id);
                        }
                    }
                }
                if need_visible_ids {
                    visible_ids_collected.borrow_mut().push(mc.id.clone());
                }

                if ui
                    .add(toggle_switch(enabled_slot))
                    .on_hover_text_at_pointer("Enabled?")
                    .changed()
                {
                    ctx.needs_save = true;
                }

                if is_enabled {
                    if let Some(req) = &self.integrate_rid {
                        match req.state.get(&mc.spec) {
                            Some(SpecFetchProgress::Progress { progress, size }) => {
                                ui.add(
                                    egui::ProgressBar::new(*progress as f32 / *size as f32)
                                        .show_percentage()
                                        .desired_width(100.0),
                                );
                            }
                            Some(SpecFetchProgress::Complete) => {
                                ui.add(egui::ProgressBar::new(1.0).desired_width(100.0));
                            }
                            None => {
                                ui.spinner();
                            }
                        }
                    }
                }

                if let Some((rc, info)) = row_cache.and_then(|rc| rc.info.as_deref().map(|i| (rc, i))) {
                    if info.provider == "file" {
                        paint_disabled_local_version_box(ui);
                    } else {
                        egui::ComboBox::from_id_source(("ver", group, row_index))
                            .selected_text(&rc.selected_version_text)
                            .show_ui(ui, |ui| {
                                let prev_url = mc.spec.url.clone();
                                ui.selectable_value(
                                    &mut mc.spec.url,
                                    info.spec.url.to_string(),
                                    self.state
                                        .store
                                        .get_version_name(&info.spec)
                                        .unwrap_or_default(),
                                );
                                for version in info.versions.iter().rev() {
                                    ui.selectable_value(
                                        &mut mc.spec.url,
                                        version.url.to_string(),
                                        self.state
                                            .store
                                            .get_version_name(version)
                                            .unwrap_or_default(),
                                    );
                                }
                                if mc.spec.url != prev_url {
                                    ctx.needs_save = true;
                                }
                            });
                    }

                    mod_actions_menu(
                        ui,
                        ("mod_actions", group, row_index),
                        rc.has_missing_deps,
                        rc.has_dep_entries,
                        &rc.actions_hover,
                        |ui| {
                            ui.horizontal(|ui| {
                                ui.label("Load Priority:");
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.style_mut().spacing.interact_size.x = 36.;
                                    let dark = ui.visuals().dark_mode;
                                    match mc.priority.cmp(&0) {
                                        std::cmp::Ordering::Less => {
                                            ui.visuals_mut().override_text_color = Some(if dark {
                                                Color32::LIGHT_RED
                                            } else {
                                                Color32::DARK_RED
                                            });
                                        }
                                        std::cmp::Ordering::Greater => {
                                            ui.visuals_mut().override_text_color = Some(if dark {
                                                Color32::LIGHT_GREEN
                                            } else {
                                                Color32::DARK_GREEN
                                            });
                                        }
                                        _ => {}
                                    }
                                    if ui
                                        .add(
                                            egui::DragValue::new(&mut mc.priority)
                                                .custom_formatter(|n, _| {
                                                    if n == 0. {
                                                        "-".to_string()
                                                    } else {
                                                        format!("{n}")
                                                    }
                                                })
                                                .speed(0.05)
                                                .clamp_range(RangeInclusive::new(-999, 999)),
                                        )
                                        .on_hover_text_at_pointer(
                                            "Load Priority\nIn case of asset conflict, mods with higher priority take precedence.\nCan have duplicate values.",
                                        )
                                        .changed()
                                    {
                                        ctx.needs_save = true;
                                    }
                                });
                            });

                            ui.separator();

                            ui.scope(|ui| {
                                ui.visuals_mut().widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
                                ui.visuals_mut().widgets.inactive.bg_stroke = Stroke::NONE;
                                ui.with_layout(Layout::top_down_justified(Align::LEFT), |ui| {
                                    if let Some(modio_id) = info.modio_id
                                        && let Some(modio_provider_params) =
                                            self.state.config.provider_parameters.get("modio")
                                        && let Some(oauth_token) = modio_provider_params.get("oauth")
                                        && ui.button("\u{2139} View details").clicked()
                                    {
                                        self.detailed_mod_info_windows.insert(
                                            modio_id,
                                            WindowDetailedModInfo { info: info.clone() },
                                        );
                                        self.fetch_mod_details_rid.insert(
                                            modio_id,
                                            message::FetchModDetails::send(
                                                &mut self.request_counter,
                                                ui.ctx(),
                                                self.tx.clone(),
                                                oauth_token,
                                                modio_id,
                                            ),
                                        );
                                        ui.memory_mut(|mem| mem.close_popup());
                                    }

                                    if ui.button("\u{1F4DD} Notes").clicked() {
                                        let note_key = ModNotes::get_note_key(info);
                                        let current_note = self
                                            .state
                                            .mod_notes
                                            .notes
                                            .get(&note_key)
                                            .cloned()
                                            .unwrap_or_default();

                                        self.notes_window.insert(
                                            note_key.clone(),
                                            WindowNotes {
                                                mod_url: mc.spec.url.clone(),
                                                note_key,
                                                note_text: current_note,
                                            },
                                        );
                                        ui.memory_mut(|mem| mem.close_popup());
                                    }

                                    if let Some(msg) = &rc.missing_deps_msg {
                                        let warn_color = ui.visuals().warn_fg_color;
                                        if ui
                                            .button(
                                                egui::RichText::new("\u{26A0} Add missing dependencies")
                                                    .color(warn_color),
                                            )
                                            .on_hover_text(msg)
                                            .clicked()
                                        {
                                            ctx.add_deps = Some(rc.active_missing_deps.clone());
                                            ui.memory_mut(|mem| mem.close_popup());
                                        }
                                    }

                                    if let Some(gname) = group {
                                        if ui.button("Move out of group").clicked() {
                                            ctx.move_out_of_group = Some((gname.to_string(), row_index));
                                            ui.memory_mut(|mem| mem.close_popup());
                                        }
                                    } else if !cache.group_names_snapshot.is_empty() {
                                        ui.menu_button("Move to group", |ui| {
                                            ui.set_min_width(150.0);
                                            ui.set_max_width(150.0);
                                            for gname in &cache.group_names_snapshot {
                                                if ui.button(gname).clicked() {
                                                    ctx.move_to_group = Some((row_index, gname.clone()));
                                                    ui.close_menu();
                                                }
                                            }
                                        });
                                    }
                                });
                            });

                            if rc.has_dep_entries {
                                ui.separator();
                                ui.label(
                                    RichText::new("Missing dependencies:")
                                        .small()
                                        .color(Color32::GRAY),
                                );
                                let warn_color = ui.visuals().warn_fg_color;
                                for (dep, dep_name, is_ignored) in &rc.unsatisfied_deps {
                                    ui.horizontal(|ui| {
                                        let short_name = truncate_chars(dep_name, 22);
                                        let label_text = if *is_ignored {
                                            RichText::new(short_name)
                                                .small()
                                                .color(Color32::GRAY)
                                                .strikethrough()
                                        } else {
                                            RichText::new(format!("\u{26A0} {short_name}"))
                                                .small()
                                                .color(warn_color)
                                        };
                                        ui.label(label_text)
                                            .on_hover_text(format!("{dep_name}\n{}", dep.url));

                                        ui.with_layout(
                                            Layout::right_to_left(Align::Center),
                                            |ui| {
                                                if *is_ignored {
                                                    if ui
                                                        .small_button("Unignore")
                                                        .on_hover_text(
                                                            "Restore missing-dependency warning for this dependency",
                                                        )
                                                        .clicked()
                                                    {
                                                        ctx.unignore_dep = Some(dep.clone());
                                                    }
                                                } else if ui
                                                    .small_button("Ignore")
                                                    .on_hover_text(
                                                        "Suppress missing-dependency warning for this dependency in the active profile",
                                                    )
                                                    .clicked()
                                                {
                                                    ctx.ignore_dep = Some(dep.clone());
                                                }
                                            },
                                        );
                                    });
                                }
                            }
                        },
                    );

                    if rc.is_duplicate
                        && ui
                            .button(
                                egui::RichText::new("\u{26A0}")
                                    .color(ui.visuals().warn_fg_color),
                            )
                            .on_hover_text_at_pointer("Remove duplicate")
                            .clicked()
                    {
                        ctx.btn_remove = Some(row_index);
                    }

                    let vis = ui.visuals();
                    let mut job = LayoutJob::default();
                    let mut is_match = false;
                    let default = TextFormat {
                        color: vis.hyperlink_color,
                        ..Default::default()
                    };
                    if !self.search_string.is_empty() {
                        for (m, chunk) in FindString::new(&info.name, &self.search_string) {
                            let background = if m {
                                is_match = true;
                                TextFormat {
                                    background: Color32::YELLOW,
                                    ..default.clone()
                                }
                            } else {
                                default.clone()
                            };
                            job.append(chunk, 0.0, background);
                        }
                    } else {
                        job.append(&info.name, 0.0, default);
                    }

                    ui.allocate_ui_with_layout(
                        Vec2::new(62.0, ui.spacing().interact_size.y),
                        Layout::right_to_left(Align::Center),
                        |ui| {
                            ui.style_mut().wrap = Some(false);
                            ui.set_min_width(62.0);
                            ui.label(egui::RichText::new(&rc.age_label).color(Color32::GRAY))
                                .on_hover_text(&rc.age_hover);
                        },
                    );

                    match info.provider {
                        "modio" => {
                            let texture: &egui::TextureHandle =
                                self.modio_texture_handle.get_or_insert_with(|| {
                                    let image = image::load_from_memory(MODIO_LOGO_PNG).unwrap();
                                    let size = [image.width() as _, image.height() as _];
                                    let image_buffer = image.to_rgba8();
                                    let pixels = image_buffer.as_flat_samples();
                                    let image = egui::ColorImage::from_rgba_unmultiplied(
                                        size,
                                        pixels.as_slice(),
                                    );

                                    ui.ctx().load_texture("modio-logo", image, Default::default())
                                });
                            let mut img = egui::Image::new(texture).fit_to_exact_size([16.0, 16.0].into());
                            if !is_enabled {
                                img = img.tint(Color32::LIGHT_RED);
                            }
                            ui.add(img);
                        }
                        "http" => {
                            let texture: &egui::TextureHandle =
                                self.http_texture_handle.get_or_insert_with(|| {
                                    let image = image::load_from_memory(HTTP_LOGO_PNG).unwrap();
                                    let size = [image.width() as _, image.height() as _];
                                    let image_buffer = image.to_rgba8();
                                    let pixels = image_buffer.as_flat_samples();
                                    let image = egui::ColorImage::from_rgba_unmultiplied(
                                        size,
                                        pixels.as_slice(),
                                    );

                                    ui.ctx().load_texture("http-logo", image, Default::default())
                                });
                            let mut img = egui::Image::new(texture).fit_to_exact_size([16.0, 16.0].into());
                            if !is_enabled {
                                img = img.tint(Color32::LIGHT_RED);
                            }
                            ui.add(img);
                        }
                        "file" => {
                            let texture: &egui::TextureHandle =
                                self.folder_texture_handle.get_or_insert_with(|| {
                                    let image = image::load_from_memory(FOLDER_LOGO_PNG).unwrap();
                                    let size = [image.width() as _, image.height() as _];
                                    let image_buffer = image.to_rgba8();
                                    let pixels = image_buffer.as_flat_samples();
                                    let image = egui::ColorImage::from_rgba_unmultiplied(
                                        size,
                                        pixels.as_slice(),
                                    );

                                    ui.ctx().load_texture("folder-logo", image, Default::default())
                                });
                            let mut img = egui::Image::new(texture).fit_to_exact_size([16.0, 16.0].into());
                            if !is_enabled {
                                img = img.tint(Color32::LIGHT_RED);
                            }
                            ui.add(img);
                            if let Some(badge) = rc.local_badge {
                                let badge_color = if badge == "MISSING" {
                                    ui.visuals().error_fg_color
                                } else {
                                    Color32::LIGHT_BLUE
                                };
                                ui.label(RichText::new(format!("[{badge}]")).small().color(badge_color));
                            }
                        }
                        _ => unimplemented!("unimplemented provider kind"),
                    }

                    if rc.has_pending_update {
                        paint_pending_update_icon(ui, is_enabled);
                    }

                    let is_local_file = info.provider == "file";
                    let res = if is_local_file {
                        let (mut link, was_truncated) = add_truncated_mod_link(ui, job);
                        if was_truncated || ui.style().url_in_tooltip {
                            link = link.on_hover_text(&info.name);
                        }
                        if link.clicked() {
                            if let Err(e) = opener::open(std::path::Path::new(&mc.spec.url)) {
                                self.last_action = Some(LastAction::failure(format!(
                                    "Failed to open {}: {e}",
                                    mc.spec.url
                                )));
                            }
                        }
                        link
                    } else {
                        ui.hyperlink_to(job, &mc.spec.url)
                    };
                    res.context_menu(|ui| {
                        let copy_label = if is_local_file {
                            "Copy path"
                        } else {
                            "Copy URL"
                        };
                        if ui.button(copy_label).clicked() {
                            ui.output_mut(|o| o.copied_text = mc.spec.url.to_owned());
                            ui.close_menu();
                        }
                        if is_local_file {
                            if let Some(parent) = std::path::Path::new(&mc.spec.url).parent() {
                                if !parent.as_os_str().is_empty()
                                    && ui.button("Open containing folder").clicked()
                                {
                                    let _ = opener::open(parent);
                                    ui.close_menu();
                                }
                            }
                        }
                    });

                    if is_match && self.scroll_to_match {
                        res.scroll_to_me(None);
                        ctx.scroll_to_match = false;
                    }

                    if let Some(note) = &rc.note {
                        let max_chars = ((ui.available_width() / (ui.text_style_height(&egui::TextStyle::Body) * 0.6)) as usize).saturating_sub(3).max(5);
                        let note_sum = note.chars().take(max_chars).collect::<String>();
                        let note_str = if note.len() > max_chars {
                            format!("{}...", note_sum)
                        } else {
                            note_sum
                        };

                        ui.label(
                            egui::RichText::new(note_str)
                                .color(Color32::GRAY),
                        )
                        .on_hover_text(note);
                    }

                    if info.modio_tags.is_some() {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui_mod_tags(ctx, ui, info);
                        });
                    }
                } else {
                    let is_local_path = !mc.spec.url.contains("://");
                    let res = if is_local_path {
                        let mut job = LayoutJob::default();
                        job.append(
                            &mc.spec.url,
                            0.0,
                            TextFormat {
                                color: ui.visuals().hyperlink_color,
                                ..Default::default()
                            },
                        );
                        let (mut link, was_truncated) = add_truncated_mod_link(ui, job);
                        if was_truncated || ui.style().url_in_tooltip {
                            link = link.on_hover_text(&mc.spec.url);
                        }
                        if link.clicked() {
                            if let Err(e) = opener::open(std::path::Path::new(&mc.spec.url)) {
                                self.last_action = Some(LastAction::failure(format!(
                                    "Failed to open {}: {e}",
                                    mc.spec.url
                                )));
                            }
                        }
                        link
                    } else {
                        ui.hyperlink(&mc.spec.url)
                    };
                    res.context_menu(|ui| {
                        let copy_label = if is_local_path {
                            "Copy path"
                        } else {
                            "Copy URL"
                        };
                        if ui.button(copy_label).clicked() {
                            ui.output_mut(|o| o.copied_text = mc.spec.url.to_owned());
                            ui.close_menu();
                        }
                        if is_local_path {
                            if let Some(parent) = std::path::Path::new(&mc.spec.url).parent() {
                                if !parent.as_os_str().is_empty()
                                    && ui.button("Open containing folder").clicked()
                                {
                                    let _ = opener::open(parent);
                                    ui.close_menu();
                                }
                            }
                        }
                    });
                }
            };

            let search_lower = self.search_string.to_lowercase();

            let mut ui_item =
                |ctx: &mut Ctx, ui: &mut Ui, mc: &mut ModOrGroup, row_index: usize| {
                    ui.scope(|ui| {
                        ui.visuals_mut().widgets.hovered.weak_bg_fill = colors::DARK_RED;
                        ui.visuals_mut().widgets.hovered.fg_stroke.color = Color32::WHITE;
                        ui.visuals_mut().widgets.active.weak_bg_fill = colors::DARKER_RED;
                        ui.visuals_mut().widgets.active.fg_stroke.color = Color32::WHITE;
                        if ui
                            .add(Button::new("\u{1F5D1}"))
                            .on_hover_text_at_pointer(match mc {
                                ModOrGroup::Individual(_) => "Delete mod",
                                ModOrGroup::Group { .. } => "Detach group from profile",
                            })
                            .clicked()
                        {
                            ctx.btn_remove = Some(row_index);
                        };
                    });

                    match mc {
                        ModOrGroup::Individual(mc) => {
                            let row_cache = match cache.top_entries.get(row_index) {
                                Some(CachedTopEntry::Individual(r)) => Some(r),
                                _ => None,
                            };
                            let mut enabled_val = mc.enabled;
                            ui_mod(ctx, ui, None, row_index, row_cache, mc, &mut enabled_val);
                            if enabled_val != mc.enabled {
                                mc.enabled = enabled_val;
                                ctx.needs_save = true;
                            }
                        }
                        ModOrGroup::Group {
                            ref group_name,
                            enabled,
                            ref mut member_overrides,
                            ..
                        } => {
                            let gname = group_name.clone();
                            let is_open = self.group_ui.is_open(&gname);
                            let tint = groups
                                .get(&gname)
                                .and_then(|g| g.tint_color.as_deref())
                                .and_then(group_management::tint_color_by_name);
                            let grp_cache = match cache.top_entries.get(row_index) {
                                Some(CachedTopEntry::Group(g)) => Some(g),
                                _ => None,
                            };

                            ui.vertical(|ui| {
                                let header_resp = ui.horizontal(|ui| {
                                    if let Some(color) = tint {
                                        let (rect, _) = ui.allocate_exact_size(
                                            Vec2::new(4.0, 18.0),
                                            egui::Sense::hover(),
                                        );
                                        ui.painter().rect_filled(
                                            rect,
                                            egui::Rounding::same(2.0),
                                            color,
                                        );
                                    }
                                    if ui
                                        .small_button(if is_open { "\u{25BE}" } else { "\u{25B8}" })
                                        .clicked()
                                    {
                                        self.group_ui.toggle(&gname);
                                    }
                                    if ui
                                        .add(toggle_switch(enabled))
                                        .on_hover_text_at_pointer("Enable group?")
                                        .changed()
                                    {
                                        ctx.needs_save = true;
                                    }

                                    let (enabled_count, total_count, has_search_hit) =
                                        if let Some(gc) = grp_cache {
                                            let hit = !search_lower.is_empty()
                                                && gc
                                                    .rows
                                                    .iter()
                                                    .any(|r| r.name_lower.contains(&search_lower));
                                            (gc.enabled_count, gc.total_count, hit)
                                        } else {
                                            (0, 0, false)
                                        };

                                    ui.label(RichText::new(&gname).strong());
                                    ui.label(
                                        RichText::new(format!("({enabled_count}/{total_count})"))
                                            .small()
                                            .color(Color32::GRAY),
                                    );
                                    if !is_open && has_search_hit {
                                        ui.label(
                                            RichText::new("match")
                                                .small()
                                                .color(Color32::BLACK)
                                                .background_color(Color32::YELLOW),
                                        );
                                    }

                                    let rename_buf = self
                                        .group_ui
                                        .rename_buffers
                                        .entry(gname.clone())
                                        .or_default();
                                    let current_tint = groups
                                        .get(&gname)
                                        .and_then(|g| g.tint_color.as_deref());
                                    let menu_action = group_management::show_group_actions_menu(
                                        ui,
                                        row_index,
                                        &gname,
                                        current_tint,
                                        rename_buf,
                                    );
                                    if !matches!(menu_action, GroupMenuAction::None) {
                                        ctx.group_action = menu_action;
                                    }
                                });

                                if has_file_drop_hover
                                    && ui.rect_contains_pointer(header_resp.response.rect)
                                {
                                    *hovered_drop_group_cell.borrow_mut() = Some(gname.clone());
                                }

                                if is_open {
                                    let body_resp = ui.indent(("group_body", active_game, &gname), |ui| {
                                        if let Some(group_data) = groups.get_mut(&gname) {
                                            if has_sorting {
                                                let fallback_order: Vec<usize>;
                                                let order: &[usize] =
                                                    if let Some(ord) = grp_cache.and_then(|gc| gc.sorted_order.as_deref()) {
                                                        ord
                                                    } else {
                                                        fallback_order = (0..group_data.mods.len()).collect();
                                                        &fallback_order
                                                    };
                                                for &index in order {
                                                    let Some(m) = group_data.mods.get_mut(index) else {
                                                        continue;
                                                    };
                                                    let member_cache = grp_cache.and_then(|gc| gc.rows.get(index));
                                                    if tag_filter_active
                                                        && !member_cache.is_some_and(|mc| mc.matches_tag_filter)
                                                    {
                                                        continue;
                                                    }
                                                    let mut member_en = member_overrides.enabled(m);
                                                    ui.horizontal(|ui| {
                                                        if let Some(color) = tint {
                                                            let (rect, _) = ui.allocate_exact_size(
                                                                Vec2::new(3.0, 16.0),
                                                                egui::Sense::hover(),
                                                            );
                                                            ui.painter().rect_filled(
                                                                rect,
                                                                egui::Rounding::same(1.0),
                                                                color.linear_multiply(0.75),
                                                            );
                                                        }
                                                        ui_mod(
                                                            ctx,
                                                            ui,
                                                            Some(&gname),
                                                            index,
                                                            member_cache,
                                                            m,
                                                            &mut member_en,
                                                        );
                                                    });
                                                    if member_en != member_overrides.enabled(m) {
                                                        member_overrides.set(m, member_en);
                                                        ctx.needs_save = true;
                                                    }
                                                }
                                            } else if tag_filter_active {
                                                for (index, m) in group_data.mods.iter_mut().enumerate() {
                                                    let member_cache = grp_cache.and_then(|gc| gc.rows.get(index));
                                                    if !member_cache.is_some_and(|mc| mc.matches_tag_filter) {
                                                        continue;
                                                    }
                                                    let mut member_en = member_overrides.enabled(m);
                                                    ui.horizontal(|ui| {
                                                        if let Some(color) = tint {
                                                            let (rect, _) = ui.allocate_exact_size(
                                                                Vec2::new(3.0, 16.0),
                                                                egui::Sense::hover(),
                                                            );
                                                            ui.painter().rect_filled(
                                                                rect,
                                                                egui::Rounding::same(1.0),
                                                                color.linear_multiply(0.75),
                                                            );
                                                        }
                                                        ui_mod(
                                                            ctx,
                                                            ui,
                                                            Some(&gname),
                                                            index,
                                                            member_cache,
                                                            m,
                                                            &mut member_en,
                                                        );
                                                    });
                                                    if member_en != member_overrides.enabled(m) {
                                                        member_overrides.set(m, member_en);
                                                        ctx.needs_save = true;
                                                    }
                                                }
                                            } else if use_live_dnd {
                                                let dnd_res = egui_dnd::dnd(
                                                    ui,
                                                    ui.make_persistent_id(("group_dnd", active_game, &gname)),
                                                )
                                                .with_mouse_config(egui_dnd::DragDropConfig::mouse())
                                                .with_swap_animation_time(dnd_anim_time)
                                                .with_return_animation_time(0.0)
                                                .show(
                                                    group_data.mods.iter_mut().map(|m| DndModItem {
                                                        id: egui::Id::new((
                                                            "grp_mod",
                                                            active_game,
                                                            &gname,
                                                            m.effective_member_key(),
                                                        )),
                                                        item: m,
                                                    }),
                                                    |ui, entry, handle, state| {
                                                        let row_id = entry.id;
                                                        let m = entry.item;
                                                        let member_cache = grp_cache
                                                            .and_then(|gc| gc.rows.get(state.index));
                                                        let mut member_en =
                                                            member_overrides.enabled(m);
                                                        run_row_ui(ui, row_id, |ui| {
                                                            ui.horizontal(|ui| {
                                                                if let Some(color) = tint {
                                                                    let (rect, _) =
                                                                        ui.allocate_exact_size(
                                                                            Vec2::new(3.0, 16.0),
                                                                            egui::Sense::hover(),
                                                                        );
                                                                    ui.painter().rect_filled(
                                                                        rect,
                                                                        egui::Rounding::same(1.0),
                                                                        color.linear_multiply(0.75),
                                                                    );
                                                                }
                                                                handle.ui(ui, |ui| {
                                                                    ui.label("\u{2630}");
                                                                });
                                                                ui_mod(
                                                                    ctx,
                                                                    ui,
                                                                    Some(&gname),
                                                                    state.index,
                                                                    member_cache,
                                                                    m,
                                                                    &mut member_en,
                                                                );
                                                            });
                                                        });
                                                        if member_en != member_overrides.enabled(m) {
                                                            member_overrides.set(m, member_en);
                                                            ctx.needs_save = true;
                                                        }
                                                    },
                                                );
                                                if dnd_res.final_update().is_some() {
                                                    ctx.group_dnd_updates
                                                        .push((gname.clone(), dnd_res));
                                                }
                                            } else {
                                                for (index, m) in group_data.mods.iter_mut().enumerate() {
                                                    let row_id = egui::Id::new((
                                                        "grp_mod",
                                                        active_game,
                                                        &gname,
                                                        m.effective_member_key(),
                                                    ));
                                                    let member_cache =
                                                        grp_cache.and_then(|gc| gc.rows.get(index));
                                                    let mut member_en = member_overrides.enabled(m);
                                                    run_row_ui(ui, row_id, |ui| {
                                                        ui.horizontal(|ui| {
                                                            if let Some(color) = tint {
                                                                let (rect, _) =
                                                                    ui.allocate_exact_size(
                                                                        Vec2::new(3.0, 16.0),
                                                                        egui::Sense::hover(),
                                                                    );
                                                                ui.painter().rect_filled(
                                                                    rect,
                                                                    egui::Rounding::same(1.0),
                                                                    color.linear_multiply(0.75),
                                                                );
                                                            }
                                                            let h_resp = ui
                                                                .push_id(
                                                                    row_id.with("handle_ui"),
                                                                    |ui| ui.label("\u{2630}"),
                                                                )
                                                                .inner;
                                                            if h_resp.contains_pointer() {
                                                                hovered_handle_this_frame.set(true);
                                                                ui.output_mut(|o| {
                                                                    o.cursor_icon =
                                                                        egui::CursorIcon::Grab
                                                                });
                                                            }
                                                            ui_mod(
                                                                ctx,
                                                                ui,
                                                                Some(&gname),
                                                                index,
                                                                member_cache,
                                                                m,
                                                                &mut member_en,
                                                            );
                                                        });
                                                    });
                                                    if member_en != member_overrides.enabled(m) {
                                                        member_overrides.set(m, member_en);
                                                        ctx.needs_save = true;
                                                    }
                                                }
                                            }
                                            if group_data.mods.is_empty() {
                                                ui.label(
                                                    RichText::new("Empty group — drag or move mods here")
                                                        .small()
                                                        .color(Color32::GRAY),
                                                );
                                            }
                                        }
                                    });
                                    if has_file_drop_hover
                                        && ui.rect_contains_pointer(body_resp.response.rect)
                                    {
                                        *hovered_drop_group_cell.borrow_mut() = Some(gname.clone());
                                    }
                                }
                            });
                        }
                    }
                };

            if let Some(visible_indices) = &cache.sorted_visible_indices {
                let mut shown_any = false;
                let clip = ui.clip_rect();
                for (visual_index, &store_index) in visible_indices.iter().enumerate() {
                    let Some(item) = profile.mods.get_mut(store_index) else {
                        continue;
                    };
                    shown_any = true;
                    if can_virtualize_rows {
                        if let (ModOrGroup::Individual(mc), Some(row_h)) =
                            (&*item, measured_row_height.get())
                        {
                            let next_y = ui.cursor().top();
                            if next_y + row_h + 8.0 < clip.top() || next_y - 8.0 > clip.bottom() {
                                if need_visible_ids {
                                    visible_ids_collected.borrow_mut().push(mc.id.clone());
                                }
                                ui.allocate_exact_size(
                                    Vec2::new(1.0, row_h),
                                    egui::Sense::hover(),
                                );
                                continue;
                            }
                        }
                    }
                    let row_id = egui::Id::new(("top_mod", active_game, item.ui_id()));
                    let is_individual = matches!(item, ModOrGroup::Individual(_));
                    let mut frame = egui::Frame::none();
                    if visual_index % 2 == 1 {
                        frame.fill = ui.visuals().faint_bg_color;
                    }
                    let frame_resp = run_row_ui(ui, row_id, |ui| {
                        frame.show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui_item(&mut ctx, ui, item, store_index);
                            });
                        })
                    })
                    .inner;
                    if is_individual && measured_row_height.get().is_none() {
                        measured_row_height.set(Some(frame_resp.response.rect.height()));
                    }
                }
                if tag_filter_active && !shown_any {
                    ui.label(
                        egui::RichText::new("No mods match the active tag filters.")
                            .color(Color32::GRAY),
                    );
                }
            } else if tag_filter_active {
                let mut visual_index = 0usize;
                let clip = ui.clip_rect();
                for (store_index, item) in profile.mods.iter_mut().enumerate() {
                    let is_match = match cache.top_entries.get(store_index) {
                        Some(CachedTopEntry::Individual(r)) => r.matches_tag_filter,
                        Some(CachedTopEntry::Group(g)) => g.matches_tag_filter,
                        None => false,
                    };
                    if !is_match {
                        continue;
                    }
                    let cur_visual = visual_index;
                    visual_index += 1;
                    if can_virtualize_rows {
                        if let (ModOrGroup::Individual(mc), Some(row_h)) =
                            (&*item, measured_row_height.get())
                        {
                            let next_y = ui.cursor().top();
                            if next_y + row_h + 8.0 < clip.top() || next_y - 8.0 > clip.bottom() {
                                if need_visible_ids {
                                    visible_ids_collected.borrow_mut().push(mc.id.clone());
                                }
                                ui.allocate_exact_size(
                                    Vec2::new(1.0, row_h),
                                    egui::Sense::hover(),
                                );
                                continue;
                            }
                        }
                    }
                    let row_id = egui::Id::new(("top_mod", active_game, item.ui_id()));
                    let is_individual = matches!(item, ModOrGroup::Individual(_));
                    let mut frame = egui::Frame::none();
                    if cur_visual % 2 == 1 {
                        frame.fill = ui.visuals().faint_bg_color;
                    }
                    let frame_resp = run_row_ui(ui, row_id, |ui| {
                        frame.show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui_item(&mut ctx, ui, item, store_index);
                            });
                        })
                    })
                    .inner;
                    if is_individual && measured_row_height.get().is_none() {
                        measured_row_height.set(Some(frame_resp.response.rect.height()));
                    }
                }
                if visual_index == 0 {
                    ui.label(
                        egui::RichText::new("No mods match the active tag filters.")
                            .color(Color32::GRAY),
                    );
                }
            } else if use_live_dnd {
                let res = egui_dnd::dnd(
                    ui,
                    ui.make_persistent_id(("profile_mods_dnd", active_game, profile_name)),
                )
                .with_mouse_config(egui_dnd::DragDropConfig::mouse())
                .with_swap_animation_time(dnd_anim_time)
                .with_return_animation_time(0.0)
                .show(
                    profile.mods.iter_mut().map(|item| DndModItem {
                        id: egui::Id::new(("top_mod", active_game, item.ui_id())),
                        item,
                    }),
                    |ui, entry, handle, state| {
                        let row_id = entry.id;
                        let is_individual = matches!(entry.item, ModOrGroup::Individual(_));
                        let mut frame = egui::Frame::none();
                        if state.dragged {
                            frame.fill = ui.visuals().extreme_bg_color;
                        } else if state.index % 2 == 1 {
                            frame.fill = ui.visuals().faint_bg_color;
                        }
                        let frame_resp = run_row_ui(ui, row_id, |ui| {
                            frame.show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    handle.ui(ui, |ui| {
                                        ui.label("\u{2630}");
                                    });

                                    ui_item(&mut ctx, ui, entry.item, state.index);
                                });
                            })
                        })
                        .inner;
                        if is_individual && measured_row_height.get().is_none() {
                            measured_row_height.set(Some(frame_resp.response.rect.height()));
                        }
                    },
                );

                if res.final_update().is_some() {
                    ctx.top_dnd_update = Some(res);
                }
            } else {
                let clip = ui.clip_rect();
                for (store_index, item) in profile.mods.iter_mut().enumerate() {
                    if can_virtualize_rows {
                        if let (ModOrGroup::Individual(mc), Some(row_h)) =
                            (&*item, measured_row_height.get())
                        {
                            let next_y = ui.cursor().top();
                            if next_y + row_h + 8.0 < clip.top() || next_y - 8.0 > clip.bottom() {
                                if need_visible_ids {
                                    visible_ids_collected.borrow_mut().push(mc.id.clone());
                                }
                                ui.allocate_exact_size(
                                    Vec2::new(1.0, row_h),
                                    egui::Sense::hover(),
                                );
                                continue;
                            }
                        }
                    }
                    let row_id = egui::Id::new(("top_mod", active_game, item.ui_id()));
                    let is_individual = matches!(item, ModOrGroup::Individual(_));
                    let mut frame = egui::Frame::none();
                    if store_index % 2 == 1 {
                        frame.fill = ui.visuals().faint_bg_color;
                    }
                    let frame_resp = run_row_ui(ui, row_id, |ui| {
                        frame.show(ui, |ui| {
                            ui.horizontal(|ui| {
                                let h_resp = ui
                                    .push_id(row_id.with("handle_ui"), |ui| {
                                        ui.label("\u{2630}")
                                    })
                                    .inner;
                                if h_resp.contains_pointer() {
                                    hovered_handle_this_frame.set(true);
                                    ui.output_mut(|o| o.cursor_icon = egui::CursorIcon::Grab);
                                }

                                ui_item(&mut ctx, ui, item, store_index);
                            });
                        })
                    })
                    .inner;
                    if is_individual && measured_row_height.get().is_none() {
                        measured_row_height.set(Some(frame_resp.response.rect.height()));
                    }
                }
            }

            if let Some(index) = self.pending_delete {
                if self.state.config.confirm_deletion {
                    egui::Window::new("Delete Mod")
                        .collapsible(false)
                        .resizable(false)
                        .show(ui.ctx(), |ui| {
                            ui.add_space(10.);
                            ui.label("Are you sure you want to delete this mod from the current profile? This cannot be undone.");
                            ui.add_space(10.);

                            ui.with_layout(egui::Layout::right_to_left(Align::TOP), |ui| {
                                if ui
                                    .add(egui::Button::new(RichText::new("Delete").color(Color32::WHITE)).fill(Color32::DARK_RED))
                                    .clicked()
                                {
                                    profile.mods.remove(index);
                                    ctx.needs_save = true;
                                    self.pending_delete = None;
                                }

                                if ui.button("Cancel").clicked() {
                                    self.pending_delete = None;
                                }
                            });
                        });
                } else {
                    profile.mods.remove(index);
                    ctx.needs_save = true;
                    self.pending_delete = None;
                }
            }

            if let Some(dep) = ctx.ignore_dep.take() {
                if !profile
                    .ignored_dependencies
                    .iter()
                    .any(|ig| ig.satisfies_dependency(&dep))
                {
                    profile.ignored_dependencies.insert(dep);
                    ctx.needs_save = true;
                }
            }

            if let Some(dep) = ctx.unignore_dep.take() {
                let prev_len = profile.ignored_dependencies.len();
                profile
                    .ignored_dependencies
                    .retain(|ig| !ig.satisfies_dependency(&dep));
                if profile.ignored_dependencies.len() != prev_len {
                    ctx.needs_save = true;
                }
            }
        };

        egui::ScrollArea::vertical()
            .id_source(("profile_mods_scroll", active_game, profile))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if let Some(prof) = profiles.get_mut(profile) {
                    ui_profile(ui, profile, prof);
                } else {
                    ui.label("No such profile");
                }
            });

        self.profile_render_state.hovered_any_handle = hovered_handle_this_frame.get();
        self.profile_render_state.mod_row_height = measured_row_height.get();
        self.profile_ui_cache = Some(cache);

        if has_file_drop_hover || need_visible_ids {
            ui.ctx().data_mut(|d| {
                if has_file_drop_hover {
                    d.insert_temp(
                        egui::Id::new("hovered_drop_group"),
                        hovered_drop_group_cell.into_inner(),
                    );
                }
                if need_visible_ids {
                    d.insert_temp(
                        egui::Id::new("visible_mod_ids"),
                        visible_ids_collected.into_inner(),
                    );
                }
            });
        }

        if ctx.top_dnd_update.is_some() || !ctx.group_dnd_updates.is_empty() {
            self.record_undo_snapshot_for(active_game);
            let md = self.state.mod_data_for_mut(active_game);
            if let Some(res) = ctx.top_dnd_update {
                if let Some(prof) = md.profiles.get_mut(profile) {
                    res.update_vec(&mut prof.mods);
                }
            }
            for (gname, dnd_res) in ctx.group_dnd_updates {
                if let Some(grp) = md.groups.get_mut(&gname) {
                    dnd_res.update_vec(&mut grp.mods);
                }
            }
            ctx.needs_save = true;
        }

        if let Some(index) = ctx.btn_remove {
            self.pending_delete = Some(index);
        }

        if let Some((row_idx, target_group)) = ctx.move_to_group {
            self.record_undo_snapshot_for(active_game);
            let md = self.state.mod_data_for_mut(active_game);
            let active = md.active_profile.clone();
            if let Some(prof) = md.profiles.get_mut(&active) {
                if row_idx < prof.mods.len() {
                    if let ModOrGroup::Individual(mut mc) = prof.mods.remove(row_idx) {
                        mc.member_id = Some(new_id());
                        if let Some(group) = md.groups.get_mut(&target_group) {
                            group.mods.push(mc);
                        }
                    }
                }
            }
            ctx.needs_save = true;
        }

        if let Some((group_name, member_idx)) = ctx.move_out_of_group {
            self.record_undo_snapshot_for(active_game);
            let md = self.state.mod_data_for_mut(active_game);
            let active = md.active_profile.clone();
            if let Some(group) = md.groups.get_mut(&group_name) {
                if member_idx < group.mods.len() {
                    let mut mc = group.mods.remove(member_idx);
                    mc.id = new_id();
                    mc.member_id = None;
                    if let Some(prof) = md.profiles.get_mut(&active) {
                        prof.mods.insert(0, ModOrGroup::Individual(mc));
                    }
                }
            }
            ctx.needs_save = true;
        }

        match ctx.group_action {
            GroupMenuAction::None => {}
            GroupMenuAction::AddFilesToGroup(gname) => {
                if let Some(files) = rfd::FileDialog::new()
                    .add_filter("Mods", &["pak", "zip", "dll", "lua"])
                    .pick_files()
                {
                    let relocated = self.maybe_relocate_paths(files);
                    let specs = relocated
                        .into_iter()
                        .map(|p| ModSpecification::new(p.to_string_lossy().to_string()))
                        .collect();
                    message::ResolveMods::send_into_group(self, ui.ctx(), specs, false, Some(gname));
                }
            }
            other => {
                self.record_undo_snapshot_for(active_game);
                let md = self.state.mod_data_for_mut(active_game);
                if let Some(res) = group_management::apply_group_action(md, other, &local_mods_dir) {
                    match res {
                        Ok(msg) => {
                            self.last_action = Some(LastAction::success(msg));
                            ctx.needs_save = true;
                        }
                        Err(e) => {
                            self.last_action = Some(LastAction::failure(e));
                        }
                    }
                }
            }
        }

        if let Some(add_deps) = ctx.add_deps {
            message::ResolveMods::send(self, ui.ctx(), add_deps, true);
        }

        self.scroll_to_match = ctx.scroll_to_match;

        if ctx.needs_save {
            let _ = self.state.mod_data_for_mut(active_game).save();
            self.installation_tracker.mark_dirty();
        }
    }

    fn parse_mods(&self) -> Vec<ModSpecification> {
        self.resolve_mod
            .lines()
            .map(|l| l.trim())
            .filter(|l| !l.is_empty())
            .map(|l| ModSpecification::new(l.to_string()))
            .collect()
    }

    fn build_mod_string(mods: &Vec<ModConfig>) -> String {
        let mut string = String::new();
        for m in mods {
            if m.enabled {
                string.push_str(&m.spec.url);
                string.push('\n');
            }
        }
        string
    }

    fn show_update_window(&mut self, ctx: &egui::Context) {
        if !self.state.config.show_changelog {
            return;
        }

        if let (Some(update), Some(_)) = (self.available_update.as_ref(), self.show_update_time) {
            let (dismiss, _) = render_update_modal(
                ctx,
                &update.tag_name,
                &update.body,
                &update.html_url,
                &mut self.update_cmark_cache,
            );
            if dismiss {
                self.show_update_time = None;
            }
        }
    }

    fn show_provider_parameters(&mut self, ctx: &egui::Context) {
        let Some(window) = &mut self.window_provider_parameters else {
            return;
        };

        while let Ok((rid, res)) = window.rx.try_recv() {
            if window.check_rid.as_ref().map_or(false, |r| rid == r.0) {
                match res {
                    Ok(()) => {
                        let window = self.window_provider_parameters.take().unwrap();
                        self.state
                            .config
                            .provider_parameters
                            .insert(window.factory.id.to_string(), window.parameters);
                        self.state.config.save().unwrap();
                        return;
                    }
                    Err(e) => {
                        window.check_error = Some(e.to_string());
                    }
                }
                window.check_rid = None;
            }
        }

        let mut open = true;
        let mut check = false;
        egui::Window::new(format!("Configure {} provider", window.factory.id))
            .open(&mut open)
            .resizable(false)
            .show(ctx, |ui| {
                ui.add_enabled_ui(window.check_rid.is_none(), |ui| {
                    egui::Grid::new("grid").num_columns(2).show(ui, |ui| {
                        for p in window.factory.parameters {
                            if let Some(link) = p.link {
                                ui.hyperlink_to(p.name, link).on_hover_text(p.description);
                            } else {
                                ui.label(p.name).on_hover_text(p.description);
                            }
                            let res = ui.add(
                                egui::TextEdit::singleline(
                                    window.parameters.entry(p.id.to_string()).or_default(),
                                )
                                .password(true)
                                .desired_width(200.0),
                            );
                            if is_committed(&res) {
                                check = true;
                            }
                            ui.end_row();
                        }
                    });

                    ui.with_layout(Layout::right_to_left(Align::TOP), |ui| {
                        if ui.button("Save").clicked() {
                            check = true;
                        }
                        if window.check_rid.is_some() {
                            ui.spinner();
                        }
                        if let Some(error) = &window.check_error {
                            ui.colored_label(ui.visuals().error_fg_color, error);
                        }
                    });
                });
            });
        if !open {
            self.window_provider_parameters = None;
        } else if check {
            window.check_error = None;
            let tx = window.tx.clone();
            let ctx = ctx.clone();
            let rid = self.request_counter.next();
            let store = self.state.store.clone();
            let params = window.parameters.clone();
            let factory = window.factory;
            let handle = tokio::task::spawn(async move {
                let res = store.add_provider_checked(factory, &params).await;
                tx.send((rid, res)).await.unwrap();
                ctx.request_repaint();
            });
            window.check_rid = Some((rid, handle));
        }
    }

    fn show_profile_windows(&mut self, ctx: &egui::Context) {
        let mut to_remove = vec![];
        for profile in &self.open_profiles.clone() {
            let mut open = true;
            egui::Window::new(format!("Profile \"{profile}\""))
                .open(&mut open)
                .show(ctx, |ui| {
                    self.ui_profile(ui, profile);
                });
            if !open {
                to_remove.push(profile.clone());
            }
        }
        for r in to_remove {
            self.open_profiles.remove(&r);
        }
    }

    fn show_settings(&mut self, ctx: &egui::Context) {
        let mut mark_dirty = false;
        let action = settings_window::show(
            &mut self.settings_window,
            &mut self.state,
            &self.default_visuals,
            ctx,
            &mut || {
                mark_dirty = true;
            },
        );
        if mark_dirty {
            self.installation_tracker.mark_dirty();
        }
        match action {
            SettingsAction::None => {}
            SettingsAction::OpenModioToken => self.open_modio_token_prompt(),
            SettingsAction::OpenBitfix => {
                if let Some(pak) = &self.state.config.drg_pak_path {
                    if let Ok(install) = mint_lib::DRGInstallation::from_pak_path(pak) {
                        if crate::bitfix::discover_external_bitfix_scripts(
                            &install,
                            &mut self.state.mod_data,
                        ) > 0
                        {
                            let _ = self.state.mod_data.save();
                        }
                    }
                }
                self.bitfix_window = Some(BitfixWindow::default());
            }
            SettingsAction::NotifySuccess(msg) => {
                self.state.store.clear_local_caches();
                self.last_action = Some(LastAction::success(msg));
            }
            SettingsAction::NotifyFailure(msg) => {
                self.last_action = Some(LastAction::failure(msg));
            }
        }
    }

    fn show_confirm_launch_modal(&mut self, ctx: &egui::Context) {
        let Some(url) = self.confirm_launch_modal.clone() else {
            return;
        };
        let reasons = self
            .installation_tracker
            .status(&self.state)
            .reasons()
            .to_vec();
        let mut apply_and_launch = false;
        let mut launch_anyway = false;
        let mut cancel = false;

        let game_label = self.state.active_game().short_label();
        render_unapplied_launch_modal(
            ctx,
            game_label,
            &reasons,
            &mut apply_and_launch,
            &mut launch_anyway,
            &mut cancel,
        );

        if apply_and_launch {
            self.confirm_launch_modal = None;
            self.pending_launch_after_apply = Some(url);
            self.start_integration(ctx);
        } else if launch_anyway {
            self.confirm_launch_modal = None;
            let _ = opener::open(&url);
        } else if cancel {
            self.confirm_launch_modal = None;
        }
    }

    fn show_status_details_modal(&mut self, ctx: &egui::Context) {
        if !self.status_details_modal {
            return;
        }
        let Some(last_action) = &self.last_action else {
            self.status_details_modal = false;
            return;
        };
        let (is_err, msg) = match &last_action.status {
            LastActionStatus::Success(m) => (false, m.as_str()),
            LastActionStatus::Failure(m) => (true, m.as_str()),
        };
        if render_status_details_modal(ctx, is_err, msg) {
            self.status_details_modal = false;
        }
    }

    fn show_lints_toggle(&mut self, ctx: &egui::Context) {
        if let Some(_lints_toggle) = &self.lints_toggle_window {
            let mut open = true;

            egui::Window::new("Toggle Lints")
                .open(&mut open)
                .resizable(false)
                .show(ctx, |ui| {
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        egui::Grid::new("lints-toggle-grid").show(ui, |ui| {
                            ui.heading("Lint");
                            ui.heading("Enabled?");
                            ui.end_row();

                            ui.label("Archive with multiple paks");
                            ui.add(toggle_switch(
                                &mut self.lint_options.archive_with_multiple_paks,
                            ));
                            ui.end_row();

                            ui.label("Archive with only non-pak files");
                            ui.add(toggle_switch(
                                &mut self.lint_options.archive_with_only_non_pak_files,
                            ));
                            ui.end_row();

                            ui.label("Mods containing AssetRegister.bin");
                            ui.add(toggle_switch(&mut self.lint_options.asset_register_bin));
                            ui.end_row();

                            ui.label("Mods containing conflicting files");
                            ui.add(toggle_switch(&mut self.lint_options.conflicting));
                            ui.end_row();

                            ui.label("Mods containing empty archives");
                            ui.add(toggle_switch(&mut self.lint_options.empty_archive));
                            ui.end_row();

                            ui.label("Mods containing oudated pak version");
                            ui.add(toggle_switch(&mut self.lint_options.outdated_pak_version));
                            ui.end_row();

                            ui.label("Mods containing shader files");
                            ui.add(toggle_switch(&mut self.lint_options.shader_files));
                            ui.end_row();

                            ui.label("Mods containing non-asset files");
                            ui.add(toggle_switch(&mut self.lint_options.non_asset_files));
                            ui.end_row();

                            ui.label("Mods containing split {uexp, uasset} pairs");
                            ui.add(toggle_switch(&mut self.lint_options.split_asset_pairs));
                            ui.end_row();

                            ui.label("Mods containing unmodified game assets");
                            ui.add_enabled(
                                self.state.config.drg_pak_path.is_some(),
                                toggle_switch(&mut self.lint_options.unmodified_game_assets),
                            )
                            .on_disabled_hover_text(
                                "This lint requires DRG pak path to be specified",
                            );
                            ui.end_row();
                        });
                    });

                    ui.horizontal(|ui| {
                        if ui.button("Cancel").clicked() {
                            self.lints_toggle_window = None;
                        }

                        if ui
                            .add_enabled(
                                self.check_updates_rid.is_none()
                                    && self.integrate_rid.is_none()
                                    && self.lint_rid.is_none(),
                                egui::Button::new("Generate report"),
                            )
                            .clicked()
                        {
                            let lint_options = BTreeMap::from([
                                (
                                    LintId::ARCHIVE_WITH_MULTIPLE_PAKS,
                                    self.lint_options.archive_with_multiple_paks,
                                ),
                                (
                                    LintId::ARCHIVE_WITH_ONLY_NON_PAK_FILES,
                                    self.lint_options.archive_with_only_non_pak_files,
                                ),
                                (
                                    LintId::ASSET_REGISTRY_BIN,
                                    self.lint_options.asset_register_bin,
                                ),
                                (LintId::CONFLICTING, self.lint_options.conflicting),
                                (LintId::EMPTY_ARCHIVE, self.lint_options.empty_archive),
                                (
                                    LintId::OUTDATED_PAK_VERSION,
                                    self.lint_options.outdated_pak_version,
                                ),
                                (LintId::SHADER_FILES, self.lint_options.shader_files),
                                (LintId::NON_ASSET_FILES, self.lint_options.non_asset_files),
                                (
                                    LintId::SPLIT_ASSET_PAIRS,
                                    self.lint_options.split_asset_pairs,
                                ),
                                (
                                    LintId::UNMODIFIED_GAME_ASSETS,
                                    self.lint_options.unmodified_game_assets,
                                ),
                            ]);

                            trace!(?lint_options);

                            let mut mods = Vec::new();
                            self.state.mod_data.for_each_enabled_mod(
                                &self.state.mod_data.active_profile,
                                |mc| {
                                    mods.push(mc.spec.clone());
                                },
                            );

                            self.lint_report = None;
                            self.lint_rid = Some(message::LintMods::send(
                                &mut self.request_counter,
                                self.state.store.clone(),
                                mods,
                                BTreeSet::from_iter(
                                    lint_options
                                        .into_iter()
                                        .filter_map(|(lint, enabled)| enabled.then_some(lint)),
                                ),
                                self.state.config.drg_pak_path.clone(),
                                self.tx.clone(),
                                ctx.clone(),
                            ));

                            self.lint_report_window = Some(WindowLintReport);
                        }
                    });
                });

            if !open {
                self.lints_toggle_window = None;
            }
        }
    }

    fn show_lint_report(&mut self, ctx: &egui::Context) {
        if self.lint_report_window.is_some() {
            let mut open = true;

            egui::Window::new("Lint Results")
                .open(&mut open)
                .resizable(true)
                .show(ctx, |ui| {
                    if let Some(report) = &self.lint_report {
                        let scroll_height =
                            (ui.available_height() - 30.0).clamp(0.0, f32::INFINITY);
                        egui::ScrollArea::vertical()
                            .max_height(scroll_height)
                            .show(ui, |ui| {
                                if let Some(conflicting_mods) = &report.conflicting_mods {
                                    if !conflicting_mods.is_empty() {
                                        CollapsingHeader::new(
                                            RichText::new("\u{26A0} Mods(s) with conflicting asset modifications detected")
                                                .color(colors::AMBER),
                                        )
                                        .default_open(true)
                                        .show(ui, |ui| {
                                            conflicting_mods.iter().for_each(|(path, mods)| {
                                                CollapsingHeader::new(
                                                    RichText::new(format!(
                                                        "\u{26A0} Conflicting modification of asset `{}`",
                                                        path
                                                    ))
                                                    .color(colors::AMBER),
                                                )
                                                .show(
                                                    ui,
                                                    |ui| {
                                                        mods.iter().for_each(|mod_spec| {
                                                            ui.label(&mod_spec.url);
                                                        });
                                                    },
                                                );
                                            });
                                        });
                                    }
                                }

                                if let Some(asset_register_bin_mods) = &report.asset_register_bin_mods {
                                    if !asset_register_bin_mods.is_empty() {
                                        CollapsingHeader::new(
                                            RichText::new("\u{2139} Mod(s) with `AssetRegistry.bin` included detected")
                                                .color(Color32::LIGHT_BLUE),
                                        )
                                        .default_open(true)
                                        .show(ui, |ui| {
                                            asset_register_bin_mods.iter().for_each(
                                                |(r#mod, paths)| {
                                                    CollapsingHeader::new(
                                                        RichText::new(format!(
                                                        "\u{2139} {} includes one or more `AssetRegistry.bin`",
                                                        r#mod.url
                                                    ))
                                                        .color(Color32::LIGHT_BLUE),
                                                    )
                                                    .show(ui, |ui| {
                                                        paths.iter().for_each(|path| {
                                                            ui.label(path);
                                                        });
                                                    });
                                                },
                                            );
                                        });
                                    }
                                }

                                if let Some(shader_file_mods) = &report.shader_file_mods {
                                    if !shader_file_mods.is_empty() {
                                        CollapsingHeader::new(
                                            RichText::new(
                                                "\u{26A0} Mods(s) with shader files included detected",
                                            )
                                            .color(colors::AMBER),
                                        )
                                        .default_open(true)
                                        .show(ui, |ui| {
                                            shader_file_mods.iter().for_each(
                                                |(r#mod, shader_files)| {
                                                    CollapsingHeader::new(
                                                        RichText::new(format!(
                                                            "\u{26A0} {} includes one or more shader files",
                                                            r#mod.url
                                                        ))
                                                        .color(colors::AMBER),
                                                    )
                                                    .show(ui, |ui| {
                                                        shader_files.iter().for_each(|shader_file| {
                                                            ui.label(shader_file);
                                                        });
                                                    });
                                                },
                                            );
                                        });
                                    }
                                }

                                if let Some(outdated_pak_version_mods) = &report.outdated_pak_version_mods {
                                    if !outdated_pak_version_mods.is_empty() {
                                        CollapsingHeader::new(
                                            RichText::new(
                                                "\u{26A0} Mod(s) with outdated pak version detected",
                                            )
                                            .color(colors::AMBER),
                                        )
                                        .default_open(true)
                                        .show(ui, |ui| {
                                            outdated_pak_version_mods.iter().for_each(
                                                |(r#mod, version)| {
                                                    ui.label(
                                                        RichText::new(format!(
                                                            "\u{26A0} {} includes outdated pak version {}",
                                                            r#mod.url, version
                                                        ))
                                                        .color(colors::AMBER),
                                                    );
                                                },
                                            );
                                        });
                                    }
                                }

                                if let Some(empty_archive_mods) = &report.empty_archive_mods {
                                    if !empty_archive_mods.is_empty() {
                                        CollapsingHeader::new(
                                            RichText::new(
                                                "\u{26A0} Mod(s) with empty archives detected",
                                            )
                                            .color(colors::AMBER),
                                        )
                                        .default_open(true)
                                        .show(ui, |ui| {
                                            empty_archive_mods.iter().for_each(|r#mod| {
                                                ui.label(
                                                    RichText::new(format!(
                                                        "\u{26A0} {} contains an empty archive",
                                                        r#mod.url
                                                    ))
                                                    .color(colors::AMBER),
                                                );
                                            });
                                        });
                                    }
                                }

                                if let Some(archive_with_only_non_pak_files_mods) = &report.archive_with_only_non_pak_files_mods {
                                    if !archive_with_only_non_pak_files_mods.is_empty() {
                                        CollapsingHeader::new(
                                            RichText::new(
                                                "\u{26A0} Mod(s) with only non-`.pak` files detected",
                                            )
                                            .color(colors::AMBER),
                                        )
                                        .default_open(true)
                                        .show(ui, |ui| {
                                            archive_with_only_non_pak_files_mods.iter().for_each(|r#mod| {
                                                ui.label(
                                                    RichText::new(format!(
                                                        "\u{26A0} {} contains only non-`.pak` files, perhaps the author forgot to pack it?",
                                                        r#mod.url
                                                    ))
                                                    .color(colors::AMBER),
                                                );
                                            });
                                        });
                                    }
                                }

                                if let Some(archive_with_multiple_paks_mods) = &report.archive_with_multiple_paks_mods {
                                    if !archive_with_multiple_paks_mods.is_empty() {
                                        CollapsingHeader::new(
                                            RichText::new(
                                                "\u{26A0} Mod(s) with multiple `.pak`s detected",
                                            )
                                            .color(colors::AMBER),
                                        )
                                        .default_open(true)
                                        .show(ui, |ui| {
                                            archive_with_multiple_paks_mods.iter().for_each(|r#mod| {
                                                ui.label(RichText::new(format!(
                                                    "\u{26A0} {} contains multiple `.pak`s, only the first encountered `.pak` will be loaded",
                                                    r#mod.url
                                                ))
                                                .color(colors::AMBER));
                                            });
                                        });
                                    }
                                }

                                if let Some(non_asset_file_mods) = &report.non_asset_file_mods {
                                    if !non_asset_file_mods.is_empty() {
                                        CollapsingHeader::new(
                                            RichText::new(
                                                "\u{26A0} Mod(s) with non-asset files detected",
                                            )
                                            .color(colors::AMBER),
                                        )
                                        .default_open(true)
                                        .show(ui, |ui| {
                                            non_asset_file_mods.iter().for_each(|(r#mod, files)| {
                                                CollapsingHeader::new(
                                                    RichText::new(format!(
                                                        "\u{26A0} {} includes non-asset files",
                                                        r#mod.url
                                                    ))
                                                    .color(colors::AMBER),
                                                )
                                                .show(ui, |ui| {
                                                    files.iter().for_each(|file| {
                                                        ui.label(file);
                                                    });
                                                });
                                            });
                                        });
                                    }
                                }

                                if let Some(split_asset_pairs_mods) = &report.split_asset_pairs_mods {
                                    if !split_asset_pairs_mods.is_empty() {
                                        CollapsingHeader::new(
                                            RichText::new(
                                                "\u{26A0} Mod(s) with split {uexp, uasset} pairs detected",
                                            )
                                            .color(colors::AMBER),
                                        )
                                        .default_open(true)
                                        .show(ui, |ui| {
                                            split_asset_pairs_mods.iter().for_each(|(r#mod, files)| {
                                                CollapsingHeader::new(
                                                    RichText::new(format!(
                                                        "\u{26A0} {} includes split {{uexp, uasset}} pairs",
                                                        r#mod.url
                                                    ))
                                                    .color(colors::AMBER),
                                                )
                                                .show(ui, |ui| {
                                                    files.iter().for_each(|(file, kind)| {
                                                        match kind {
                                                            SplitAssetPair::MissingUasset => {
                                                                ui.label(format!("`{file}` missing matching .uasset file"));
                                                            },
                                                            SplitAssetPair::MissingUexp => {
                                                                ui.label(format!("`{file}` missing matching .uexp file"));
                                                            }
                                                        }
                                                    });
                                                });
                                            });
                                        });
                                    }
                                }

                                if let Some(unmodified_game_assets_mods) = &report.unmodified_game_assets_mods {
                                    if !unmodified_game_assets_mods.is_empty() {
                                        CollapsingHeader::new(
                                            RichText::new(
                                                "\u{26A0} Mod(s) with unmodified game assets detected",
                                            )
                                            .color(colors::AMBER),
                                        )
                                        .default_open(true)
                                        .show(ui, |ui| {
                                            unmodified_game_assets_mods.iter().for_each(|(r#mod, files)| {
                                                CollapsingHeader::new(
                                                    RichText::new(format!(
                                                        "\u{26A0} {} includes unmodified game assets",
                                                        r#mod.url
                                                    ))
                                                    .color(colors::AMBER),
                                                )
                                                .show(ui, |ui| {
                                                    files.iter().for_each(|file| {
                                                        ui.label(file);
                                                    });
                                                });
                                            });
                                        });
                                    }
                                }
                            });
                    } else {
                        ui.spinner();
                        ui.label("Lint report generating...");
                    }
                });

            if !open {
                self.lint_report_window = None;
                self.lint_rid = None;
            }
        }
    }

    fn show_confirm_update_mods_window(&mut self, ctx: &egui::Context) {
        if !self.confirm_update_mods_window {
            return;
        }

        let updating_mods = self.enabled_pending_update_mods();
        if updating_mods.is_empty() {
            self.confirm_update_mods_window = false;
            return;
        }

        let mut confirm = false;
        let mut cancel = false;

        egui::Window::new("Update Mods")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.set_min_width(280.0);
                ui.label(if updating_mods.len() == 1 {
                    "The following mod will be updated:"
                } else {
                    "The following mods will be updated:"
                });
                ui.add_space(6.0);

                egui::ScrollArea::vertical()
                    .max_height(250.0)
                    .show(ui, |ui| {
                        for (name, url) in &updating_mods {
                            let res = ui.hyperlink_to(name, url);
                            res.context_menu(|ui| {
                                if ui.button("Copy URL").clicked() {
                                    ui.output_mut(|o| o.copied_text = url.clone());
                                    ui.close_menu();
                                }
                            });
                        }
                    });

                ui.add_space(8.0);
                ui.separator();
                ui.with_layout(egui::Layout::right_to_left(Align::TOP), |ui| {
                    if ui.button("Update").clicked() {
                        confirm = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });

        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            cancel = true;
        }

        if confirm {
            self.confirm_update_mods_window = false;
            self.start_integration(ctx);
        } else if cancel {
            self.confirm_update_mods_window = false;
        }
    }

    fn show_about(&mut self, ctx: &egui::Context) {
        if self.about_window.is_some() {
            let mut open = true;

            egui::Window::new("About")
                .open(&mut open)
                .resizable(false)
                .show(ctx, |ui| {
                    ui.add_space(10.);
                    ui.vertical_centered(|ui| {
                        let texture: &egui::TextureHandle =
                            self.header_texture_handle.get_or_insert_with(|| {
                                let image = image::load_from_memory(HEADER_PNG).unwrap();
                                let size = [image.width() as _, image.height() as _];
                                let image_buffer = image.to_rgba8();
                                let pixels = image_buffer.as_flat_samples();
                                let color_image = egui::ColorImage::from_rgba_unmultiplied(
                                    size,
                                    pixels.as_slice(),
                                );

                                ui.ctx().load_texture("header", color_image, Default::default())
                            });

                        ui.add(egui::Image::new(texture));
                    });
                    ui.add_space(10.);

                    ui.label("Third-party mod integration tool for Deep Rock Galactic.");
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        ui.label("For more information about this fork, see the ");
                        ui.hyperlink_to("README", "https://github.com/LeetPtato/drg-mint-notag-plus/blob/master/.github/README.md");
                        ui.label(".");
                    });
                    ui.add_space(10.);

                    ui.hyperlink_to("Changelog", "https://github.com/LeetPtato/drg-mint-notag-plus/blob/master/CHANGELOG.md");
                    ui.hyperlink_to("License", "https://github.com/LeetPtato/drg-mint-notag-plus/blob/master/LICENSE.txt");
                    ui.hyperlink_to("GitHub", "https://github.com/LeetPtato/drg-mint-notag-plus");
                    ui.add_space(10.);

                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        ui.label("Forked from ");
                        ui.hyperlink_to("mint", "https://github.com/trumank/mint");
                        ui.label(" (incorporating ");
                        ui.hyperlink_to("mint-notag", "https://github.com/Strappazzon/drg-mint-notag");
                        ui.label(").");
                    });
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        ui.label("App icon \"Rock\" from ");
                        ui.hyperlink_to("Icons8", "https://icons8.com/icon/6zZTdWRZoWil/rock");
                        ui.label(".");
                    });
                    ui.add_space(10.);

                    ui.with_layout(egui::Layout::right_to_left(Align::TOP), |ui| {
                        if ui.button("Close").clicked() {
                            self.about_window = None;
                        }
                    });
                });
            if !open {
                self.about_window = None;
            }
        }
    }

    fn show_notes(&mut self, ctx: &egui::Context) {
        let mut to_remove = Vec::new();

        for (note_key, editor) in &mut self.notes_window {
            let mut open = true;
            let mod_spec = ModSpecification::new(editor.mod_url.clone());
            let mod_name = self.state.store.get_mod_info(&mod_spec)
                .map(|info| info.name.clone())
                .unwrap_or_else(|| editor.mod_url.clone());

            egui::Window::new(format!("Notes: {}", mod_name))
                .open(&mut open)
                .collapsible(true)
                .default_height(300.)
                .resizable(false)
                .show(ctx, |ui| {
                    let char_count = editor.note_text.chars().count();
                    let char_limit = 128;

                    ui.add_space(6.);
                    ui.add(
                        egui::TextEdit::singleline(&mut editor.note_text)
                            .cursor_at_end(false)
                            .desired_width(f32::INFINITY)
                            .char_limit(char_limit)
                    );
                    ui.add_space(6.);

                    ui.with_layout(egui::Layout::right_to_left(Align::TOP), |ui| {
                        if ui.button("Save").clicked() {
                            if editor.note_text.is_empty() {
                                self.state.mod_notes.notes.remove(&editor.note_key);
                            } else {
                                self.state.mod_notes.notes.insert(editor.note_key.clone(), editor.note_text.clone());
                            }
                            self.state.mod_notes.save().unwrap();
                            to_remove.push(note_key.clone());
                        }
                        ui.with_layout(egui::Layout::left_to_right(Align::TOP), |ui| {
                            ui.label(format!("{}/{} characters", char_count, char_limit));
                        });
                    });
                });

            if !open {
                to_remove.push(note_key.clone());
            }
        }

        for key in to_remove {
            self.notes_window.remove(&key);
        }
    }

    fn show_detailed_mod_info(&mut self, ctx: &egui::Context, modio_id: u32) {
        let mut to_remove = Vec::new();

        if let Some(WindowDetailedModInfo { info }) = self.detailed_mod_info_windows.get(&modio_id) {
            let mut open = true;

            egui::Window::new(&info.name)
                .open(&mut open)
                .collapsible(false)
                .movable(true)
                // https://github.com/trumank/mint/pull/84#issuecomment-1688124034
                .resizable(false)
                .show(ctx, |ui| self.show_detailed_mod_info_inner(ui, modio_id));

            if !open {
                to_remove.push(modio_id);
            }
        }

        for id in to_remove {
            self.detailed_mod_info_windows.remove(&id);
            self.mod_details.remove(&id);
            self.fetch_mod_details_rid.remove(&id);
            self.mod_details_thumbnail_texture_handle.remove(&id);
        }
    }

    fn show_detailed_mod_info_inner(&mut self, ui: &mut egui::Ui, modio_id: u32) {
        if let Some(mod_details) = &self.mod_details.get(&modio_id) {
            let scroll_area_height = (ui.available_height() - 60.0).clamp(0.0, f32::INFINITY);

            egui::ScrollArea::vertical()
                .max_height(scroll_area_height)
                .max_width(f32::INFINITY)
                .auto_shrink([false, false])
                .stick_to_right(true)
                .show(ui, |ui| {
                    let texture: &egui::TextureHandle = self
                        .mod_details_thumbnail_texture_handle
                        .entry(modio_id)
                        .or_insert_with(|| {
                            ui.ctx().load_texture(
                                format!("{} image", mod_details.r#mod.name),
                                {
                                    let image =
                                        image::load_from_memory(&mod_details.thumbnail).unwrap();
                                    let size = [image.width() as _, image.height() as _];
                                    let image_buffer = image.to_rgb8();
                                    let pixels = image_buffer.as_flat_samples();
                                    egui::ColorImage::from_rgb(size, pixels.as_slice())
                                },
                                Default::default(),
                            )
                        });
                    ui.vertical_centered(|ui| {
                        ui.add(egui::Image::new(texture));
                    });

                    ui.heading("Uploader");
                    ui.label(&mod_details.r#mod.submitted_by.username);
                    ui.add_space(10.0);

                    ui.heading("Description");
                    if let Some(desc) = &mod_details.r#mod.description_plaintext {
                        ui.label(desc);
                    } else {
                        ui.label("No description provided.");
                    }
                    ui.add_space(10.0);

                    ui.heading("Versions and Changelog");
                    ui.label(
                        RichText::new("Only the 10 most recent versions are shown.")
                            .color(Color32::GRAY),
                    );
                    egui::Grid::new("mod-details-available-versions")
                        .spacing(Vec2::new(3.0, 10.0))
                        .striped(true)
                        .num_columns(2)
                        .show(ui, |ui| {
                            mod_details.versions.iter().for_each(|file| {
                                if let Some(version) = &file.version {
                                    ui.label(version);
                                } else {
                                    ui.label("Unknown version");
                                }
                                if let Some(changelog) = &file.changelog {
                                    ui.add(Label::new(changelog).wrap(true));
                                } else {
                                    ui.label("N/A");
                                }
                                ui.end_row();
                            });
                        });
                    ui.add_space(10.0);

                    ui.heading("Files");
                    if let Some(file) = &mod_details.r#mod.modfile {
                        ui.horizontal(|ui| {
                            if let Some(version) = &file.version {
                                ui.label(version);
                            } else {
                                ui.label("Unknown version");
                            }
                            ui.hyperlink(&file.download.binary_url);
                        });
                    } else {
                        ui.label("No files provided.");
                    }
                });
        } else {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Fetching mod details from mod.io...");
            });
        }
    }

    fn get_sorting_config(&self) -> Option<SortingConfig> {
        self.state.config.sorting_config.clone()
    }

    fn update_sorting_config(&mut self, sort_category: Option<SortBy>, is_ascending: bool) {
        self.state.config.sorting_config = sort_category.map(|sort_category| SortingConfig {
            sort_category,
            is_ascending,
        });
        self.state.config.save().unwrap();
    }
}


fn sort_mods_with_groups(
    config: SortingConfig,
) -> impl Fn(
    (&ModOrGroup, Option<&ModInfo>, Option<i32>, Option<u64>),
    (&ModOrGroup, Option<&ModInfo>, Option<i32>, Option<u64>),
) -> Ordering {
    move |(a, info_a, prio_a, ts_a), (b, info_b, prio_b, ts_b)| {
        let enabled_a = match a {
            ModOrGroup::Individual(mc) => mc.enabled,
            ModOrGroup::Group { enabled, .. } => *enabled,
        };
        let enabled_b = match b {
            ModOrGroup::Individual(mc) => mc.enabled,
            ModOrGroup::Group { enabled, .. } => *enabled,
        };
        let name_a = match a {
            ModOrGroup::Individual(mc) => info_a
                .map(|i| i.name.to_lowercase())
                .unwrap_or_else(|| mc.spec.url.to_lowercase()),
            ModOrGroup::Group { group_name, .. } => group_name.to_lowercase(),
        };
        let name_b = match b {
            ModOrGroup::Individual(mc) => info_b
                .map(|i| i.name.to_lowercase())
                .unwrap_or_else(|| mc.spec.url.to_lowercase()),
            ModOrGroup::Group { group_name, .. } => group_name.to_lowercase(),
        };
        let name_order = name_a.cmp(&name_b);
        let provider_order = info_a.map(|i| i.provider).cmp(&info_b.map(|i| i.provider));
        let approval_order = info_a
            .and_then(|i| i.modio_tags.as_ref())
            .map(|t| t.approval_status)
            .cmp(
                &info_b
                    .and_then(|i| i.modio_tags.as_ref())
                    .map(|t| t.approval_status),
            );
        let required_order = info_a
            .and_then(|i| i.modio_tags.as_ref())
            .map(|t| std::cmp::Reverse(t.required_status))
            .cmp(
                &info_b
                    .and_then(|i| i.modio_tags.as_ref())
                    .map(|t| std::cmp::Reverse(t.required_status)),
            );

        if config.sort_category == SortBy::LastUpdated {
            let order = match (ts_a, ts_b) {
                (Some(a), Some(b)) => {
                    if config.is_ascending {
                        a.cmp(&b)
                    } else {
                        b.cmp(&a)
                    }
                }
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => Ordering::Equal,
            };
            return order.then(name_order);
        }

        let mut order = match config.sort_category {
            SortBy::Enabled => enabled_b.cmp(&enabled_a),
            SortBy::Name => name_order,
            SortBy::Priority => prio_a.unwrap_or(0).cmp(&prio_b.unwrap_or(0)),
            SortBy::Provider => provider_order,
            SortBy::RequiredStatus => required_order,
            SortBy::ApprovalCategory => approval_order,
            SortBy::LastUpdated => unreachable!(),
        };

        if config.is_ascending {
            order = order.reverse();
        }
        if config.sort_category != SortBy::Name {
            order = order.then(name_order);
        }
        order
    }
}

fn sort_mods(
    config: SortingConfig,
) -> impl Fn((&ModOrGroup, Option<&ModInfo>), (&ModOrGroup, Option<&ModInfo>)) -> Ordering {
    let inner = sort_mods_with_groups(config);
    move |(a, info_a), (b, info_b)| {
        let prio_a = match a {
            ModOrGroup::Individual(mc) => Some(mc.priority),
            ModOrGroup::Group { .. } => None,
        };
        let prio_b = match b {
            ModOrGroup::Individual(mc) => Some(mc.priority),
            ModOrGroup::Group { .. } => None,
        };
        let ts_a = info_a.and_then(|i| i.last_updated);
        let ts_b = info_b.and_then(|i| i.last_updated);
        inner((a, info_a, prio_a, ts_a), (b, info_b, prio_b, ts_b))
    }
}

fn render_status_details_modal(ctx: &egui::Context, is_error: bool, message: &str) -> bool {
    let screen = ctx.screen_rect();
    let max_w = (screen.width() - 40.0).clamp(200.0, 560.0);
    let max_h = (screen.height() - 56.0).max(56.0).min(400.0);
    let scroll_h = (screen.height() - 140.0).max(20.0).min(260.0);
    let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape));

    let title = if is_error {
        "Error Details"
    } else {
        "Status Details"
    };
    egui::Window::new(title)
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .constrain_to(screen)
        .default_width(max_w)
        .max_size([max_w, max_h])
        .show(ctx, |ui| {
            ui.set_max_width(max_w - 16.0);
            egui::ScrollArea::vertical()
                .id_source("status-details-scroll")
                .max_height(scroll_h)
                .show(ui, |ui| {
                    let color = if is_error {
                        ui.visuals().error_fg_color
                    } else {
                        ui.visuals().text_color()
                    };
                    ui.add(Label::new(RichText::new(message).color(color)).wrap(true));
                });
            ui.separator();
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("Close").clicked() {
                    close = true;
                }
                if ui.button("Copy").clicked() {
                    ui.output_mut(|o| o.copied_text = message.to_string());
                }
            });
        });

    close
}

fn render_unapplied_launch_modal(
    ctx: &egui::Context,
    game_label: &str,
    reasons: &[String],
    apply_and_launch: &mut bool,
    launch_anyway: &mut bool,
    cancel: &mut bool,
) {
    let screen = ctx.screen_rect();
    let max_w = (screen.width() - 40.0).clamp(200.0, 520.0);
    let max_h = (screen.height() - 56.0).max(56.0).min(340.0);
    let scroll_h = (screen.height() - 155.0).max(20.0).min(180.0);

    egui::Window::new("Unapplied Mod Changes")
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .constrain_to(screen)
        .default_width(max_w)
        .max_size([max_w, max_h])
        .show(ctx, |ui| {
            ui.set_max_width(max_w - 16.0);
            ui.label(format!(
                "There are unapplied changes for {game_label}:"
            ));
            egui::ScrollArea::vertical()
                .id_source("unapplied-launch-scroll")
                .max_height(scroll_h)
                .show(ui, |ui| {
                    for r in reasons {
                        ui.add(Label::new(format!("\u{2022} {r}")).wrap(true));
                    }
                });
            ui.separator();
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("Apply & Launch").clicked() {
                    *apply_and_launch = true;
                }
                if ui.button("Launch Anyway").clicked() {
                    *launch_anyway = true;
                }
                if ui.button("Cancel").clicked() {
                    *cancel = true;
                }
            });
        });
    if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        *cancel = true;
    }
}

struct WindowProviderParameters {
    tx: Sender<(RequestID, Result<()>)>,
    rx: Receiver<(RequestID, Result<()>)>,
    check_rid: Option<(RequestID, JoinHandle<()>)>,
    check_error: Option<String>,
    factory: &'static ProviderFactory,
    parameters: HashMap<String, String>,
}

impl WindowProviderParameters {
    fn new(factory: &'static ProviderFactory, state: &State) -> Self {
        let (tx, rx) = mpsc::channel(10);
        Self {
            tx,
            rx,
            check_rid: None,
            check_error: None,
            parameters: state
                .config
                .provider_parameters
                .get(factory.id)
                .cloned()
                .unwrap_or_default(),
            factory,
        }
    }
}

struct WindowLintReport;

struct WindowLintsToggle;

struct WindowAbout;

struct WindowNotes {
    mod_url: String,
    note_key: String,
    note_text: String,
}

struct WindowDetailedModInfo {
    info: ModInfo,
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.update_ctx(ctx);
    }
}

impl App {
    pub(crate) fn update_ctx(&mut self, ctx: &egui::Context) {
        // do some init things that depend on ctx so cannot be done earlier
        if !self.has_run_init {
            self.has_run_init = true;

            ctx.set_visuals(
                self.state
                    .config
                    .gui_theme
                    .map(GuiTheme::visuals)
                    .unwrap_or_else(|| self.default_visuals.clone()),
            );

            message::CheckUpdates::send(self, ctx);
        }

        // message handling
        self.poll_messages_and_reap_tasks();

        // begin draw

        self.show_update_window(ctx);
        self.show_provider_parameters(ctx);
        self.show_profile_windows(ctx);
        self.show_about(ctx);
        self.show_settings(ctx);
        self.show_notes(ctx);
        self.show_lints_toggle(ctx);
        self.show_lint_report(ctx);
        self.show_confirm_update_mods_window(ctx);
        self.show_confirm_launch_modal(ctx);
        self.show_status_details_modal(ctx);

        let mut bitfix_dirty = false;
        bitfix_window::show(
            &mut self.bitfix_window,
            &mut self.state,
            ctx,
            &mut || {
                bitfix_dirty = true;
            },
        );
        if bitfix_dirty {
            self.installation_tracker.mark_dirty();
        }

        if let FolderImportAction::Import(paths) =
            folder_import::show(&mut self.folder_import_modal, &mut self.state, ctx)
        {
            let relocated = self.maybe_relocate_paths(paths);
            let specs = relocated
                .into_iter()
                .map(|p| ModSpecification::new(p.to_string_lossy().to_string()))
                .collect();
            message::ResolveMods::send(self, ctx, specs, false);
        }

        let active_game_for_paste = self.state.active_game();
        let mut snap_for_paste: Option<ModData> = None;
        if let Some(imported_name) = profile_management::show_paste_import_modal(
            &mut self.management_ui.paste_import_modal,
            self.state.mod_data_for_mut(active_game_for_paste),
            ctx,
            &mut |md| snap_for_paste = Some(md.clone()),
        ) {
            if let Some(snap) = snap_for_paste {
                self.edit_history
                    .record_snapshot(active_game_for_paste, &snap);
            }
            let _ = self.state.mod_data_for_mut(active_game_for_paste).save();
            self.installation_tracker.mark_dirty();
            self.last_action = Some(LastAction::success(format!(
                "Imported profile `{imported_name}`"
            )));
        }

        let modio_ids = self
            .detailed_mod_info_windows
            .keys()
            .copied()
            .collect::<Vec<_>>();

        for modio_id in modio_ids {
            self.show_detailed_mod_info(ctx, modio_id);
        }

        let active_game = self.state.active_game();
        let has_active_pak = self.state.active_pak_path().is_some();
        let sync_status = self.installation_tracker.status(&self.state).clone();

        egui::TopBottomPanel::bottom("bottom_panel").show(ctx, |ui| {
            ui.with_layout(egui::Layout::right_to_left(Align::TOP), |ui| {
                ui.add_enabled_ui(
                    self.integrate_rid.is_none()
                        && self.update_rid.is_none()
                        && self.lint_rid.is_none()
                        && self.detailed_mod_info_windows.is_empty()
                        && self.fetch_mod_details_rid.is_empty()
                        && !self.confirm_update_mods_window
                        && self.confirm_launch_modal.is_none(),
                    |ui| {
                        let start_label = format!("Start {}", active_game.short_label());
                        if ui
                            .button(&start_label)
                            .on_hover_text(format!("Launch {} via Steam", active_game.display_name()))
                            .clicked()
                        {
                            let url = self.active_game_launch_url();
                            if sync_status.is_pending() {
                                self.confirm_launch_modal = Some(url);
                            } else if let Err(e) = opener::open(&url) {
                                self.last_action = Some(LastAction::failure(format!(
                                    "Failed to launch {}: {e}",
                                    active_game.short_label()
                                )));
                            }
                        }

                        if let Some(args) = &self.args {
                            if ui
                                .button("Launch game")
                                .on_hover_ui(|ui| {
                                    for arg in args {
                                        ui.label(arg);
                                    }
                                })
                                .clicked()
                            {
                                let args = args.clone();
                                tokio::task::spawn_blocking(move || {
                                    let mut iter = args.iter();
                                    std::process::Command::new(iter.next().unwrap())
                                        .args(iter)
                                        .spawn()
                                        .unwrap();
                                });
                            }
                        }

                        ui.add_enabled_ui(has_active_pak, |ui| {
                            let pending_enabled_updates = self.enabled_pending_update_mods().len();
                            let (button_label, mut hover_text) = if pending_enabled_updates > 0 {
                                (
                                    format!("Update mods ({pending_enabled_updates})"),
                                    "Review pending mod updates and regenerate mod bundle".to_string(),
                                )
                            } else {
                                (
                                    "Apply changes".to_string(),
                                    format!("Install mods and loader for {}", active_game.display_name()),
                                )
                            };
                            if sync_status.is_pending() {
                                hover_text.push_str("\n\nPending changes:");
                                for reason in sync_status.reasons() {
                                    hover_text.push_str("\n\u{2022} ");
                                    hover_text.push_str(reason);
                                }
                            }
                            let mut btn_widget = egui::Button::new(button_label);
                            if sync_status.is_pending() {
                                btn_widget = btn_widget.stroke(Stroke::new(1.5, colors::AMBER));
                            }
                            let mut button = ui.add(btn_widget).on_hover_text(hover_text);
                            if !has_active_pak {
                                button = button
                                    .on_disabled_hover_text("Game not found. Configure it in the settings menu.");
                            }

                            if button.clicked() {
                                if pending_enabled_updates > 0 {
                                    self.confirm_update_mods_window = true;
                                } else {
                                    self.start_integration(ctx);
                                }
                            }
                        });

                        ui.add_enabled_ui(has_active_pak, |ui| {
                            let mut button = ui
                                .button("Uninstall")
                                .on_hover_text(format!("Remove Mint-managed mods and loaders for {}", active_game.display_name()));
                            if !has_active_pak {
                                button = button
                                    .on_disabled_hover_text("Game not found. Configure it in the settings menu.");
                            }
                            if button.clicked() {
                                self.last_action = None;
                                if let Some(pak_path) = self.state.active_pak_path() {
                                    let res = match active_game {
                                        GameMode::Drg => {
                                            let mut mods = HashSet::default();
                                            let active_profile = self.state.mod_data.active_profile.clone();
                                            self.state.mod_data.for_each_enabled_mod(
                                                &active_profile,
                                                |mc| {
                                                    if let Some(modio_id) = self
                                                        .state
                                                        .store
                                                        .get_mod_info(&mc.spec)
                                                        .and_then(|i| i.modio_id)
                                                    {
                                                        mods.insert(modio_id);
                                                    }
                                                },
                                            );
                                            debug!("uninstalling DRG mods: pak_path = {}", pak_path.display());
                                            uninstall(pak_path, mods)
                                        }
                                        GameMode::RogueCore => {
                                            debug!("uninstalling Rogue Core mods: pak_path = {}", pak_path.display());
                                            crate::rogue_core::uninstall_rogue_core(pak_path)
                                        }
                                    };
                                    self.last_action = Some(match res {
                                        Ok(()) => {
                                            let _ = installation_state::save_uninstalled_snapshot(&self.state, active_game);
                                            self.installation_tracker.mark_dirty();
                                            LastAction::success(format!("{} mods and loaders removed", active_game.short_label()))
                                        }
                                        Err(e) => LastAction::failure(format!(
                                            "Failed to uninstall mods: {e}"
                                        )),
                                    });
                                }
                            }
                        });

                        if ui
                            .button("Update cache")
                            .on_hover_text("Check all mods for updates and update the local cache")
                            .clicked()
                        {
                            message::UpdateCache::send(self, ctx);
                        }
                    },
                );
                if self.integrate_rid.is_some() {
                    let can_cancel = self.install_gate.as_ref().map_or(true, |g| g.can_cancel());
                    let label = if can_cancel { "Cancel" } else { "Committing..." };
                    if ui
                        .add_enabled(can_cancel, egui::Button::new(label))
                        .clicked()
                    {
                        self.integrate_rid.take().unwrap().handle.abort();
                        self.install_gate = None;
                    }
                    ui.spinner();
                }
                if self.update_rid.is_some() {
                    if ui.button("Cancel").clicked() {
                        self.update_rid.take().unwrap().handle.abort();
                    }
                    ui.spinner();
                }
                if ui
                    .button("Lint mods")
                    .on_hover_text("Lint mods in the current profile")
                    .clicked()
                {
                    self.lints_toggle_window = Some(WindowLintsToggle);
                }
                if ui
                    .button("\u{2699}")
                    .on_hover_text("Open settings")
                    .clicked()
                {
                    self.settings_window = Some(SettingsWindow::new(&self.state));
                }
                if ui
                    .button("\u{2139}")
                    .on_hover_text("About the app")
                    .clicked()
                {
                    self.about_window = Some(WindowAbout);
                }
                if let Some(available_update) = &self.available_update {
                    if ui
                        .button(
                            egui::RichText::new("\u{21BB}").color(Color32::from_rgb(0, 143, 255))
                        )
                        .on_hover_text(format!(
                            "Update available: {}\n{}",
                            available_update.tag_name, available_update.html_url
                        ))
                        .clicked()
                    {
                        ui.ctx().output_mut(|o| {
                            o.open_url = Some(egui::output::OpenUrl {
                                url: available_update.html_url.clone(),
                                new_tab: true,
                            });
                        });
                    }
                }
                ui.with_layout(egui::Layout::left_to_right(Align::TOP), |ui| {
                    if let Some(last_action) = &self.last_action {
                        let (badge_bg, msg) = match &last_action.status {
                            LastActionStatus::Success(msg) => (Color32::LIGHT_GREEN, msg),
                            LastActionStatus::Failure(msg) => (Color32::LIGHT_RED, msg),
                        };
                        ui.label(
                            egui::RichText::new(" STATUS ")
                                .color(Color32::BLACK)
                                .background_color(badge_bg),
                        );

                        if let Some(delay) = last_action.next_repaint_delay() {
                            ui.ctx().request_repaint_after(delay);
                        }
                        if ui
                            .add(
                                Label::new(format!("({}): {}", last_action.timeago(), msg))
                                    .sense(egui::Sense::click())
                                    .truncate(true),
                            )
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .on_hover_text("Click to view full status details")
                            .clicked()
                        {
                            self.status_details_modal = true;
                        }
                    }
                });
            });
        });
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.set_enabled(
                self.integrate_rid.is_none()
                    && self.update_rid.is_none()
                    && self.lint_rid.is_none()
                    && !self.confirm_update_mods_window
                    && self.confirm_launch_modal.is_none(),
            );
            // Game switcher + Profile & Group Management bar
            let local_mods_dir = self.state.effective_local_mods_dir();
            let mut switched_game = false;
            ui.horizontal(|ui| {
                let switch_text = format!("Game: {}", active_game.short_label());
                if ui
                    .button(RichText::new(switch_text).strong())
                    .on_hover_text(format!(
                        "Active game: {}. Click to switch between DRG and DRG: Rogue Core (separate profiles & loaders).",
                        active_game.display_name()
                    ))
                    .clicked()
                {
                    let next = active_game.toggle();
                    self.state.config.active_game = next;
                    let _ = self.state.config.save();
                    self.multi_select.clear();
                    self.pending_delete = None;
                    self.installation_tracker.mark_dirty();
                    if next == GameMode::Drg {
                        if let Some(pak) = &self.state.config.drg_pak_path {
                            if let Ok(install) = mint_lib::DRGInstallation::from_pak_path(pak) {
                                if crate::bitfix::discover_external_bitfix_scripts(
                                    &install,
                                    &mut self.state.mod_data,
                                ) > 0
                                {
                                    let _ = self.state.mod_data.save();
                                }
                            }
                        }
                    }
                    self.last_action = Some(LastAction::success(format!(
                        "Switched to {}",
                        next.display_name()
                    )));
                    switched_game = true;
                }

                if !switched_game {
                    let mut snap_prof: Option<ModData> = None;
                    let prof_action = profile_management::show_profile_management_popup(
                        ui,
                        self.state.mod_data_for_mut(active_game),
                        &local_mods_dir,
                        &mut self.management_ui,
                        &mut |md| snap_prof = Some(md.clone()),
                    );
                    if let Some(snap) = snap_prof {
                        self.edit_history.record_snapshot(active_game, &snap);
                    }
                    match prof_action {
                        ProfileBarAction::None => {}
                        ProfileBarAction::Mutated { status } => {
                            let _ = self.state.mod_data_for_mut(active_game).save();
                            self.installation_tracker.mark_dirty();
                            self.last_action = Some(LastAction::success(status));
                        }
                        ProfileBarAction::Error(e) => {
                            self.last_action = Some(LastAction::failure(e));
                        }
                        ProfileBarAction::CopyEnabledUrls(txt) => {
                            ui.output_mut(|o| o.copied_text = txt);
                            self.last_action = Some(LastAction::success("Copied enabled mod URLs".to_string()));
                        }
                    }

                    let mut snap_grp: Option<ModData> = None;
                    let grp_action = profile_management::show_group_management_popup(
                        ui,
                        self.state.mod_data_for_mut(active_game),
                        &local_mods_dir,
                        &mut self.management_ui,
                        &mut |md| snap_grp = Some(md.clone()),
                    );
                    if let Some(snap) = snap_grp {
                        self.edit_history.record_snapshot(active_game, &snap);
                    }
                    match grp_action {
                        ProfileBarAction::None => {}
                        ProfileBarAction::Mutated { status } => {
                            let _ = self.state.mod_data_for_mut(active_game).save();
                            self.installation_tracker.mark_dirty();
                            self.last_action = Some(LastAction::success(status));
                        }
                        ProfileBarAction::Error(e) => {
                            self.last_action = Some(LastAction::failure(e));
                        }
                        ProfileBarAction::CopyEnabledUrls(txt) => {
                            ui.output_mut(|o| o.copied_text = txt);
                        }
                    }

                    if active_game == GameMode::Drg
                        && ui
                            .button("Bitfix")
                            .on_hover_text("Manage DRG Steam Bitfix .lua scripts")
                            .clicked()
                    {
                        self.bitfix_window = Some(BitfixWindow::default());
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let can_redo = self.edit_history.can_redo(active_game);
                        if ui
                            .add_enabled(can_redo, Button::new("Redo"))
                            .on_hover_text("Redo (Ctrl+Y)")
                            .clicked()
                        {
                            self.edit_history
                                .redo(active_game, self.state.mod_data_for_mut(active_game));
                            self.installation_tracker.mark_dirty();
                        }
                        let can_undo = self.edit_history.can_undo(active_game);
                        if ui
                            .add_enabled(can_undo, Button::new("Undo"))
                            .on_hover_text("Undo (Ctrl+Z)")
                            .clicked()
                        {
                            self.edit_history
                                .undo(active_game, self.state.mod_data_for_mut(active_game));
                            self.installation_tracker.mark_dirty();
                        }
                    });
                }
            });

            let active_game = self.state.active_game();
            let now_secs = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            let buttons = |ui: &mut Ui, mod_data: &mut ModData| {
                if ui
                    .button("\u{1F4CB}")
                    .on_hover_text_at_pointer("Copy profile mods")
                    .clicked()
                {
                    let mut mods = Vec::new();
                    let active_profile = mod_data.active_profile.clone();
                    mod_data.for_each_enabled_mod(&active_profile, |mc| {
                        mods.push(mc.clone());
                    });
                    let mods = Self::build_mod_string(&mods);
                    ui.output_mut(|o| o.copied_text = mods);
                }
            };

            let active_profile = self.state.mod_data_for(active_game).active_profile.clone();
            self.ensure_profile_ui_cache(ctx, &active_profile, now_secs);
            let (active_mods, total_mods) = self
                .profile_ui_cache
                .as_ref()
                .map(|c| (c.active_mods_count, c.total_mods_count))
                .unwrap_or((0, 0));

            let confirm_del = self.state.config.confirm_deletion;
            if named_combobox::ui(
                ui,
                "profile",
                self.state.mod_data_for_mut(active_game).deref_mut().deref_mut(),
                Some(buttons),
                Some((active_mods, total_mods)),
                confirm_del,
            ) {
                let _ = self.state.mod_data_for_mut(active_game).save();
                self.installation_tracker.mark_dirty();
            }

            ui.separator();

            ui.with_layout(egui::Layout::right_to_left(Align::TOP), |ui| {
                if self.resolve_mod_rid.is_some() {
                    ui.spinner();
                }
                if ui
                    .button("Import .pak/.zip")
                    .on_hover_text("Scan a folder for local .pak, .zip, .dll, .lua, or unpacked mods")
                    .clicked()
                {
                    if let Some(folder) = rfd::FileDialog::new().pick_folder() {
                        let existing = self.state.all_referenced_urls();
                        let candidates = folder_import::scan_folder_for_mods(
                            &folder,
                            &existing,
                            &self.state.config.excluded_import_paths,
                        );
                        self.folder_import_modal = Some(FolderImportModal {
                            folder,
                            candidates,
                            filter_text: String::new(),
                            show_excluded: false,
                        });
                    }
                }
                ui.with_layout(ui.layout().with_main_justify(true), |ui| {
                    // define multiline layouter to be able to show multiple lines in a single line widget
                    let font_id = FontSelection::default().resolve(ui.style());
                    let text_color = ui.visuals().widgets.inactive.text_color();
                    let mut multiline_layouter = move |ui: &Ui, text: &str, wrap_width: f32| {
                        let layout_job = LayoutJob::simple(
                            text.to_string(),
                            font_id.clone(),
                            text_color,
                            wrap_width,
                        );
                        ui.fonts(|f| f.layout_job(layout_job))
                    };

                    let resolve = ui.add_enabled(
                        self.resolve_mod_rid.is_none(),
                        egui::TextEdit::singleline(&mut self.resolve_mod)
                            .layouter(&mut multiline_layouter)
                            .hint_text("Add mod..."),
                    );
                    if is_committed(&resolve) {
                        message::ResolveMods::send(self, ctx, self.parse_mods(), false);
                    }
                });
            });
            ui.add_space(6.);

            let profile = self.state.mod_data_for(active_game).active_profile.clone();

            ui.horizontal(|ui| {
                ui.label("Sort by: ");

                let (mut sort_category, mut is_ascending) = self
                    .get_sorting_config()
                    .map(|c| (Some(c.sort_category), c.is_ascending))
                    .unwrap_or_default();

                egui::ComboBox::from_id_source("sort_cat")
                    .selected_text(
                        {
                            match sort_category {
                                None => "Manual",
                                Some(category) => category.as_str(),
                            }
                        }
                        .to_string(),
                    )
                    .show_ui(ui, |ui| {
                        if ui
                            .selectable_value(&mut sort_category, None, "Manual")
                            .clicked()
                        {
                            self.update_sorting_config(sort_category, is_ascending);
                        };
                        for category in SortBy::iter() {
                            let combo_label = category.as_str().to_owned();
                            if ui
                                .selectable_value(&mut sort_category, Some(category), combo_label)
                                .clicked()
                            {
                                self.update_sorting_config(sort_category, is_ascending);
                            };
                        }
                    });

                ui.label("Order: ");
                ui.add_enabled_ui(sort_category.is_some(), |ui| {
                    egui::ComboBox::from_id_source("order")
                        .selected_text(match is_ascending {
                            true => "Ascending",
                            false => "Descending",
                        })
                        .show_ui(ui, |ui| {
                            if ui
                                .selectable_value(&mut is_ascending, true, "Ascending")
                                .clicked()
                            {
                                self.update_sorting_config(sort_category, is_ascending);
                            }
                            if ui
                                .selectable_value(&mut is_ascending, false, "Descending")
                                .clicked()
                            {
                                self.update_sorting_config(sort_category, is_ascending);
                            }
                        });
                });

                tag_filter_dropdown(ui, "tag_filter_dropdown", &mut self.tag_filter);

                let select_label = if self.multi_select.active {
                    format!("Select ({})", self.multi_select.count())
                } else {
                    "Select".to_string()
                };
                if ui.selectable_label(self.multi_select.active, select_label).clicked() {
                    self.multi_select.toggle_mode();
                }

                ui.add_space(16.);
                let any_matches = if self.search_string.is_empty() {
                    true
                } else {
                    let lower = self.search_string.to_lowercase();
                    self.ensure_profile_ui_cache(ctx, &profile, now_secs);
                    self.profile_ui_cache
                        .as_ref()
                        .is_some_and(|c| c.any_search_match(&lower))
                };
                let search_string = &mut self.search_string;

                let mut text_edit = egui::TextEdit::singleline(search_string).hint_text("Search");
                if !any_matches {
                    text_edit = text_edit.text_color(ui.visuals().error_fg_color);
                }
                let res = ui
                    .child_ui(ui.max_rect(), egui::Layout::bottom_up(Align::RIGHT))
                    .add(text_edit);
                if res.changed() {
                    self.scroll_to_match = true;
                }
                if res.lost_focus()
                    && ui.input(|i| {
                        i.key_pressed(egui::Key::Enter) || i.key_pressed(egui::Key::Escape)
                    })
                {
                    *search_string = String::new();
                    self.scroll_to_match = false;
                } else if self.focus_search {
                    res.request_focus();
                    self.focus_search = false;
                }
            });

            if self.multi_select.active {
                let count = self.multi_select.count();
                ui.horizontal(|ui| {
                    ui.label(RichText::new(format!("{count} selected")).small().strong());
                    if ui.add_enabled(count > 0, Button::new("Enable").small()).clicked() {
                        self.record_undo_snapshot_for(active_game);
                        let sel = self.multi_select.selected_ids.clone();
                        let md = self.state.mod_data_for_mut(active_game);
                        let ap = md.active_profile.clone();
                        md.for_each_mod_mut(&ap, |mc| {
                            if sel.contains(&mc.id) {
                                mc.enabled = true;
                            }
                        });
                        let _ = md.save();
                        self.installation_tracker.mark_dirty();
                    }
                    if ui.add_enabled(count > 0, Button::new("Disable").small()).clicked() {
                        self.record_undo_snapshot_for(active_game);
                        let sel = self.multi_select.selected_ids.clone();
                        let md = self.state.mod_data_for_mut(active_game);
                        let ap = md.active_profile.clone();
                        md.for_each_mod_mut(&ap, |mc| {
                            if sel.contains(&mc.id) {
                                mc.enabled = false;
                            }
                        });
                        let _ = md.save();
                        self.installation_tracker.mark_dirty();
                    }
                    if ui.add_enabled(count > 0, Button::new("Remove").small()).clicked() {
                        self.record_undo_snapshot_for(active_game);
                        let sel = self.multi_select.selected_ids.clone();
                        let md = self.state.mod_data_for_mut(active_game);
                        let ap = md.active_profile.clone();
                        if let Some(prof) = md.profiles.get_mut(&ap) {
                            prof.mods.retain(|m| match m {
                                ModOrGroup::Individual(mc) => !sel.contains(&mc.id),
                                ModOrGroup::Group { .. } => true,
                            });
                        }
                        for g in md.groups.values_mut() {
                            g.mods.retain(|mc| !sel.contains(&mc.id));
                        }
                        let _ = md.save();
                        self.multi_select.clear();
                        self.installation_tracker.mark_dirty();
                    }
                    if ui.small_button("Clear").clicked() {
                        self.multi_select.clear();
                    }
                });
            }

            ui.add_space(4.);

            self.ui_profile(ui, &profile);

            // must access memory outside of input lock to prevent deadlock
            let is_anything_focused = ctx.memory(|m| m.focused().is_some());

            let mut dropped_paths = Vec::new();
            let mut paste_text: Option<String> = None;
            let mut search_char: Option<String> = None;
            let mut do_undo = false;
            let mut do_redo = false;
            let mut do_select_all = false;

            ctx.input(|i| {
                if !i.raw.dropped_files.is_empty()
                    && self.integrate_rid.is_none()
                    && self.update_rid.is_none()
                {
                    dropped_paths = i
                        .raw
                        .dropped_files
                        .iter()
                        .filter_map(|f| f.path.clone())
                        .collect();
                }
                for e in &i.events {
                    match e {
                        egui::Event::Paste(s) => {
                            if self.integrate_rid.is_none()
                                && self.update_rid.is_none()
                                && self.lint_rid.is_none()
                                && !is_anything_focused
                            {
                                paste_text = Some(s.trim().to_string());
                            }
                        }
                        egui::Event::Text(text) => {
                            if !is_anything_focused && !i.modifiers.ctrl && !i.modifiers.command {
                                search_char = Some(text.to_string());
                            }
                        }
                        egui::Event::Key { key, modifiers, pressed: true, .. } => {
                            if *key == egui::Key::Q && modifiers.ctrl {
                                std::process::exit(0);
                            } else if !is_anything_focused && modifiers.ctrl && *key == egui::Key::Z {
                                if modifiers.shift {
                                    do_redo = true;
                                } else {
                                    do_undo = true;
                                }
                            } else if !is_anything_focused && modifiers.ctrl && *key == egui::Key::Y {
                                do_redo = true;
                            } else if !is_anything_focused && modifiers.ctrl && *key == egui::Key::A {
                                do_select_all = true;
                            }
                        }
                        _ => {}
                    }
                }
            });

            if !dropped_paths.is_empty() {
                let hovered_drop_group: Option<String> = ctx.data_mut(|d| {
                    let id = egui::Id::new("hovered_drop_group");
                    let val = d.get_temp::<Option<String>>(id).flatten();
                    d.remove::<Option<String>>(id);
                    val
                });
                let relocated = self.maybe_relocate_paths(dropped_paths);
                let specs: Vec<ModSpecification> = relocated
                    .into_iter()
                    .map(|p| ModSpecification::new(p.to_string_lossy().to_string()))
                    .collect();
                self.resolve_mod = specs.iter().map(|s| s.url.as_str()).join("\n");
                message::ResolveMods::send_into_group(self, ctx, specs, false, hovered_drop_group);
            } else if let Some(s) = paste_text {
                self.resolve_mod = s;
                message::ResolveMods::send(self, ctx, self.parse_mods(), false);
            }
            if let Some(text) = search_char {
                self.search_string = text;
                self.scroll_to_match = true;
                self.focus_search = true;
            }
            if do_undo {
                self.edit_history
                    .undo(active_game, self.state.mod_data_for_mut(active_game));
                self.installation_tracker.mark_dirty();
            }
            if do_redo {
                self.edit_history
                    .redo(active_game, self.state.mod_data_for_mut(active_game));
                self.installation_tracker.mark_dirty();
            }
            if do_select_all {
                let visible_mod_ids: Vec<String> = ctx
                    .data(|d| d.get_temp::<Vec<String>>(egui::Id::new("visible_mod_ids")))
                    .unwrap_or_default();
                self.multi_select.select_all(&visible_mod_ids);
            }
        });
    }
}

fn is_committed(res: &egui::Response) -> bool {
    res.lost_focus() && res.ctx.input(|i| i.key_pressed(egui::Key::Enter))
}

fn tag_filter_dropdown(ui: &mut Ui, id_source: impl std::hash::Hash, filter: &mut TagFilter) {
    let button_id = ui.make_persistent_id(id_source);
    let popup_id = button_id.with("popup");
    let is_popup_open = ui.memory(|mem| mem.is_popup_open(popup_id));

    let label = if filter.is_active() {
        format!("Filter ({})", filter.active_count())
    } else {
        "Filter".to_string()
    };

    let button_padding = ui.spacing().button_padding;
    let icon_width = ui.spacing().icon_width;
    let icon_spacing = ui.spacing().icon_spacing;
    let minimum_height = ui.spacing().interact_size.y;

    let galley = egui::WidgetText::from(label).into_galley(
        ui,
        Some(false),
        f32::INFINITY,
        egui::TextStyle::Button,
    );

    let inner_width = galley.size().x + icon_spacing + icon_width;
    let inner_height = galley.size().y.max(icon_width);
    let desired_size = Vec2::new(
        inner_width + 2.0 * button_padding.x,
        (inner_height + 2.0 * button_padding.y).max(minimum_height),
    );

    let (_, rect) = ui.allocate_space(desired_size);
    let button_response = ui.interact(rect, button_id, egui::Sense::click());

    if ui.is_rect_visible(rect) {
        let visuals = if is_popup_open {
            &ui.visuals().widgets.open
        } else {
            ui.style().interact(&button_response)
        };

        let stroke = if filter.is_active() {
            Stroke::new(1.0, ui.visuals().hyperlink_color)
        } else {
            visuals.bg_stroke
        };

        ui.painter().rect(
            rect.expand(visuals.expansion),
            visuals.rounding,
            visuals.weak_bg_fill,
            stroke,
        );

        let inner_rect = rect.shrink2(button_padding);
        let text_pos = Pos2::new(
            inner_rect.left(),
            inner_rect.center().y - 0.5 * galley.size().y,
        );
        ui.painter()
            .galley(text_pos, galley, visuals.text_color());

        let icon_rect = egui::Rect::from_center_size(
            Pos2::new(
                inner_rect.right() - icon_width * 0.5,
                inner_rect.center().y,
            ),
            Vec2::new(icon_width * 0.7, icon_width * 0.45),
        )
        .expand(visuals.expansion);

        ui.painter().add(egui::Shape::convex_polygon(
            vec![
                icon_rect.left_top(),
                icon_rect.right_top(),
                icon_rect.center_bottom(),
            ],
            visuals.fg_stroke.color,
            Stroke::NONE,
        ));
    }

    let hover = if filter.is_active() {
        "Filter mods by including (+) or excluding (-) tags\nRight-click to clear filters"
    } else {
        "Filter mods by including (+) or excluding (-) tags"
    };
    let button_response = button_response.on_hover_text_at_pointer(hover);

    if button_response.secondary_clicked() && filter.is_active() {
        filter.clear();
    }

    if button_response.clicked() {
        ui.memory_mut(|mem| mem.toggle_popup(popup_id));
    }

    if ui.memory(|mem| mem.is_popup_open(popup_id)) {
        let dark = ui.visuals().dark_mode;
        let include_fg = if dark {
            Color32::LIGHT_GREEN
        } else {
            Color32::DARK_GREEN
        };
        let exclude_fg = if dark {
            Color32::LIGHT_RED
        } else {
            Color32::DARK_RED
        };

        let area_response = egui::Area::new(popup_id)
            .order(egui::Order::Foreground)
            .constrain(true)
            .fixed_pos(button_response.rect.left_bottom())
            .pivot(Align2::LEFT_TOP)
            .show(ui.ctx(), |ui| {
                let frame = egui::Frame::popup(ui.style());
                frame.show(ui, |ui| {
                    ui.vertical(|ui| {
                        ui.style_mut().wrap = Some(false);
                        ui.set_width(195.0);

                        ui.horizontal(|ui| {
                            ui.label("Include:");
                            ui.selectable_value(&mut filter.match_mode, TagMatchMode::All, "All")
                                .on_hover_text("Mod must have ALL included (+) tags");
                            ui.selectable_value(&mut filter.match_mode, TagMatchMode::Any, "Any")
                                .on_hover_text("Mod must have ANY included (+) tag");
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui
                                    .add_enabled(filter.is_active(), Button::new("Clear").small())
                                    .clicked()
                                {
                                    filter.clear();
                                }
                            });
                        });

                        let sections: [&[ModTag]; 3] = [
                            &[ModTag::Verified, ModTag::Approved, ModTag::Sandbox],
                            &[ModTag::RequiredByAll, ModTag::Optional],
                            &[
                                ModTag::QoL,
                                ModTag::Gameplay,
                                ModTag::Audio,
                                ModTag::Visual,
                                ModTag::Framework,
                            ],
                        ];

                        for section in sections {
                            ui.separator();
                            for &tag in section {
                                ui.horizontal(|ui| {
                                    let state = filter.state(tag);

                                    let plus_btn = if state == TagFilterState::Include {
                                        Button::new(RichText::new("+").color(Color32::WHITE))
                                            .fill(colors::DARK_GREEN)
                                    } else {
                                        Button::new("+")
                                    };
                                    if ui
                                        .add_sized([20.0, 18.0], plus_btn)
                                        .on_hover_text("Include mods with this tag")
                                        .clicked()
                                    {
                                        let next = if state == TagFilterState::Include {
                                            TagFilterState::Off
                                        } else {
                                            TagFilterState::Include
                                        };
                                        filter.set_state(tag, next);
                                    }

                                    let minus_btn = if state == TagFilterState::Exclude {
                                        Button::new(RichText::new("-").color(Color32::WHITE))
                                            .fill(colors::DARK_RED)
                                    } else {
                                        Button::new("-")
                                    };
                                    if ui
                                        .add_sized([20.0, 18.0], minus_btn)
                                        .on_hover_text("Exclude mods with this tag")
                                        .clicked()
                                    {
                                        let next = if state == TagFilterState::Exclude {
                                            TagFilterState::Off
                                        } else {
                                            TagFilterState::Exclude
                                        };
                                        filter.set_state(tag, next);
                                    }

                                    if let Some((short, color)) = tag.badge() {
                                        egui::Frame::none()
                                            .fill(color)
                                            .rounding(2.0)
                                            .inner_margin(egui::Margin::symmetric(4.0, 1.0))
                                            .show(ui, |ui| {
                                                ui.label(
                                                    RichText::new(short)
                                                        .small()
                                                        .color(Color32::BLACK),
                                                );
                                            });
                                    }

                                    let text = match state {
                                        TagFilterState::Include => {
                                            RichText::new(tag.label()).color(include_fg).strong()
                                        }
                                        TagFilterState::Exclude => RichText::new(tag.label())
                                            .color(exclude_fg)
                                            .strikethrough(),
                                        TagFilterState::Off => RichText::new(tag.label()),
                                    };

                                    if ui
                                        .add(Label::new(text).sense(egui::Sense::click()))
                                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                                        .on_hover_text("Click to cycle: Off -> Include -> Exclude")
                                        .clicked()
                                    {
                                        filter.set_state(tag, state.cycle());
                                    }
                                });
                            }
                        }
                    });
                });
            });

        if ui.input(|i| i.key_pressed(egui::Key::Escape))
            || (button_response.clicked_elsewhere()
                && area_response.response.clicked_elsewhere())
        {
            ui.memory_mut(|mem| mem.close_popup());
        }
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut truncated: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        truncated.push('\u{2026}');
        truncated
    }
}

fn dep_display_name(store: &ModStore, dep: &ModSpecification) -> String {
    store
        .get_mod_info(dep)
        .map(|i| i.name)
        .unwrap_or_else(|| {
            dep.url
                .rsplit('/')
                .next()
                .and_then(|s| s.split('#').next())
                .filter(|s| !s.is_empty())
                .unwrap_or(&dep.url)
                .to_string()
        })
}

fn mod_actions_menu(
    ui: &mut Ui,
    id_source: impl std::hash::Hash,
    has_missing_deps: bool,
    has_dep_entries: bool,
    hover_text: &str,
    add_contents: impl FnOnce(&mut Ui),
) {
    let button_id = ui.make_persistent_id(id_source);
    let popup_id = button_id.with("popup");
    let is_popup_open = ui.memory(|mem| mem.is_popup_open(popup_id));

    let height = ui.spacing().interact_size.y;
    let desired_size = Vec2::new(height + 6.0, height);

    let (_, rect) = ui.allocate_space(desired_size);
    let button_response = ui.interact(rect, button_id, egui::Sense::click());

    if ui.is_rect_visible(rect) {
        let warn_color = ui.visuals().warn_fg_color;
        let visuals = if is_popup_open {
            &ui.visuals().widgets.open
        } else {
            ui.style().interact(&button_response)
        };

        let stroke = if has_missing_deps {
            Stroke::new(1.0, warn_color)
        } else {
            visuals.bg_stroke
        };
        let dot_color = if has_missing_deps {
            warn_color
        } else {
            visuals.fg_stroke.color
        };

        ui.painter().rect(
            rect.expand(visuals.expansion),
            visuals.rounding,
            visuals.weak_bg_fill,
            stroke,
        );

        let center = rect.center();
        let dot_radius = 1.5;
        let dot_spacing = 5.0;
        for offset in [-dot_spacing, 0.0, dot_spacing] {
            ui.painter().circle_filled(
                Pos2::new(center.x + offset, center.y),
                dot_radius,
                dot_color,
            );
        }
    }

    let button_response = button_response.on_hover_text_at_pointer(hover_text);

    if button_response.clicked() {
        ui.memory_mut(|mem| mem.toggle_popup(popup_id));
    }

    if ui.memory(|mem| mem.is_popup_open(popup_id)) {
        let menu_width = if has_dep_entries { 245.0 } else { 155.0 };
        let area_response = egui::Area::new(popup_id)
            .order(egui::Order::Foreground)
            .constrain(true)
            .fixed_pos(button_response.rect.left_bottom())
            .pivot(Align2::LEFT_TOP)
            .show(ui.ctx(), |ui| {
                let frame = egui::Frame::popup(ui.style());
                frame.show(ui, |ui| {
                    ui.vertical(|ui| {
                        ui.style_mut().wrap = Some(false);
                        ui.set_width(menu_width);
                        add_contents(ui);
                    });
                });
            });

        if ui.input(|i| i.key_pressed(egui::Key::Escape))
            || (button_response.clicked_elsewhere()
                && area_response.response.clicked_elsewhere())
        {
            ui.memory_mut(|mem| mem.close_popup());
        }
    }
}

fn format_last_updated_age(now_secs: u64, last_updated: u64) -> (String, String) {
    let elapsed_secs = now_secs.saturating_sub(last_updated);
    if elapsed_secs < 86_400 {
        let hours = elapsed_secs / 3_600;
        let label = format!("{hours}h ago");
        let hover = match hours {
            0 => "Last updated on PC: <1 hour ago".to_string(),
            1 => "Last updated on PC: 1 hour ago".to_string(),
            _ => format!("Last updated on PC: {hours} hours ago"),
        };
        (label, hover)
    } else {
        let days = elapsed_secs / 86_400;
        let label = format!("{days}d ago");
        let hover = match days {
            1 => "Last updated on PC: 1 day ago".to_string(),
            _ => format!("Last updated on PC: {days} days ago"),
        };
        (label, hover)
    }
}

fn paint_pending_update_icon(ui: &mut Ui, mod_enabled: bool) {
    let desired_size = Vec2::new(14.0, 16.0);
    let (rect, response) = ui.allocate_exact_size(desired_size, egui::Sense::hover());

    if ui.is_rect_visible(rect) {
        let color = if ui.visuals().dark_mode {
            Color32::from_rgb(80, 220, 100)
        } else {
            Color32::from_rgb(30, 150, 50)
        };
        let center = rect.center();

        let head_top = Pos2::new(center.x, center.y - 5.5);
        let head_left = Pos2::new(center.x - 4.5, center.y - 0.5);
        let head_right = Pos2::new(center.x + 4.5, center.y - 0.5);
        ui.painter().add(egui::Shape::convex_polygon(
            vec![head_left, head_right, head_top],
            color,
            Stroke::NONE,
        ));

        let shaft = egui::Rect::from_min_max(
            Pos2::new(center.x - 1.7, center.y - 1.0),
            Pos2::new(center.x + 1.7, center.y + 5.5),
        );
        ui.painter().rect_filled(shaft, 0.5, color);
    }

    let hover = if mod_enabled {
        "Pending update — click \"Update mods\" to download and install"
    } else {
        "Pending update — enable mod to include in update"
    };
    response.on_hover_text(hover);
}

fn run_row_ui<R>(
    parent_ui: &mut Ui,
    row_id: egui::Id,
    add_contents: impl FnOnce(&mut Ui) -> R,
) -> egui::InnerResponse<R> {
    let child_rect = parent_ui.available_rect_before_wrap();
    let mut row_ui = Ui::new(
        parent_ui.ctx().clone(),
        parent_ui.layer_id(),
        row_id,
        child_rect,
        parent_ui.clip_rect(),
    );
    row_ui.set_style(parent_ui.style().clone());
    if !parent_ui.is_enabled() {
        row_ui.set_enabled(false);
    }
    let ret = add_contents(&mut row_ui);
    let response = parent_ui.allocate_rect(row_ui.min_rect(), egui::Sense::hover());
    egui::InnerResponse::new(ret, response)
}

fn paint_disabled_local_version_box(ui: &mut Ui) {
    let desired_size = Vec2::new(64.0, ui.spacing().interact_size.y);
    let (rect, _) = ui.allocate_exact_size(desired_size, egui::Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }

    let vis = ui.visuals();
    let wv = &vis.widgets.inactive;
    let bg_fill = vis.gray_out(wv.weak_bg_fill);
    let fg_color = vis.gray_out(wv.fg_stroke.color);
    let stroke = Stroke::new(wv.bg_stroke.width, vis.gray_out(wv.bg_stroke.color));

    ui.painter().rect(rect, wv.rounding, bg_fill, stroke);

    let button_padding = ui.spacing().button_padding;
    let icon_width = ui.spacing().icon_width;
    let inner_rect = rect.shrink2(button_padding);

    let galley = egui::WidgetText::from("Local").into_galley(
        ui,
        Some(false),
        f32::INFINITY,
        egui::TextStyle::Button,
    );
    let text_pos = Pos2::new(
        inner_rect.left(),
        inner_rect.center().y - 0.5 * galley.size().y,
    );
    ui.painter().galley(text_pos, galley, fg_color);

    let icon_rect = egui::Rect::from_center_size(
        Pos2::new(
            inner_rect.right() - icon_width * 0.5,
            inner_rect.center().y,
        ),
        Vec2::new(icon_width * 0.7, icon_width * 0.45),
    );
    ui.painter().add(egui::Shape::convex_polygon(
        vec![
            icon_rect.left_top(),
            icon_rect.right_top(),
            icon_rect.center_bottom(),
        ],
        fg_color,
        Stroke::NONE,
    ));
}

fn add_truncated_mod_link(ui: &mut Ui, job: LayoutJob) -> (egui::Response, bool) {
    let label = Label::new(job).truncate(true).sense(egui::Sense::click());
    let (galley_pos, galley, response) = label.layout_in_ui(ui);
    let was_truncated = galley.elided;
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Link, galley.text()));

    if ui.is_rect_visible(response.rect) {
        let color = ui.visuals().hyperlink_color;
        let visuals = ui.style().interact(&response);
        let underline = if response.hovered() || response.has_focus() {
            Stroke::new(visuals.fg_stroke.width, color)
        } else {
            Stroke::NONE
        };
        ui.painter().add(
            egui::epaint::TextShape::new(galley_pos, galley, color).with_underline(underline),
        );
        if response.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
    }

    (response, was_truncated)
}

fn render_update_modal(
    ctx: &egui::Context,
    tag_name: &str,
    body: &str,
    html_url: &str,
    cmark_cache: &mut CommonMarkCache,
) -> (bool, Option<egui::Rect>) {
    egui::Area::new("available-update-overlay".into())
        .movable(false)
        .fixed_pos(Pos2::ZERO)
        .order(egui::Order::Background)
        .show(ctx, |ui| {
            egui::Frame::none()
                .fill(Color32::from_rgba_unmultiplied(0, 0, 0, 127))
                .show(ui, |ui| {
                    ui.allocate_space(ui.available_size());
                })
        });

    let screen_rect = ctx.screen_rect();
    let max_window_width = (screen_rect.width() - 64.0).clamp(240.0, 620.0);
    let max_window_height = (screen_rect.height() - 40.0).max(96.0);
    let max_scroll_height = (screen_rect.height() - 140.0).max(32.0);

    let mut open = true;
    let mut dismiss = ctx.input(|i| i.key_pressed(egui::Key::Escape));

    let window_resp = egui::Window::new(format!("Update Available: {tag_name}"))
        .open(&mut open)
        .collapsible(false)
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .resizable(false)
        .default_width(max_window_width)
        .max_size([max_window_width, max_window_height])
        .show(ctx, |ui| {
            ui.set_max_width(max_window_width);
            egui::ScrollArea::vertical()
                .id_source("available-update-scroll")
                .max_height(max_scroll_height)
                .show(ui, |ui| {
                    let inner_width = (ui.available_width() - 14.0).max(120.0);
                    ui.set_max_width(inner_width);
                    CommonMarkViewer::new("available-update")
                        .max_image_width(Some(inner_width as usize))
                        .show(ui, cmark_cache, body);
                });
            ui.add_space(6.0);
            ui.separator();
            ui.add_space(4.0);
            ui.with_layout(egui::Layout::right_to_left(Align::TOP), |ui| {
                if ui.button("Close").clicked() {
                    dismiss = true;
                }
                if ui.button("Download").clicked() {
                    ui.ctx().output_mut(|o| {
                        o.open_url = Some(egui::output::OpenUrl {
                            url: html_url.to_owned(),
                            new_tab: true,
                        });
                    });
                    dismiss = true;
                }
            });
        });

    let rect = window_resp.map(|r| r.response.rect);
    (!open || dismiss, rect)
}

/// A custom popup which does not automatically close when clicked.
fn custom_popup_above_or_below_widget<R>(
    ui: &Ui,
    popup_id: egui::Id,
    widget_response: &egui::Response,
    above_or_below: egui::AboveOrBelow,
    add_contents: impl FnOnce(&mut Ui) -> R,
) -> Option<R> {
    if ui.memory(|mem| mem.is_popup_open(popup_id)) {
        let (pos, pivot) = match above_or_below {
            egui::AboveOrBelow::Above => (widget_response.rect.left_top(), Align2::LEFT_BOTTOM),
            egui::AboveOrBelow::Below => (widget_response.rect.left_bottom(), Align2::LEFT_TOP),
        };

        let inner = egui::Area::new(popup_id)
            .order(egui::Order::Foreground)
            .constrain(true)
            .fixed_pos(pos)
            .pivot(pivot)
            .show(ui.ctx(), |ui| {
                // Note: we use a separate clip-rect for this area, so the popup can be outside the parent.
                // See https://github.com/emilk/egui/issues/825
                let frame = egui::Frame::popup(ui.style());
                let frame_margin = frame.total_margin();
                frame
                    .show(ui, |ui| {
                        ui.with_layout(Layout::top_down_justified(Align::LEFT), |ui| {
                            ui.set_width(widget_response.rect.width() - frame_margin.sum().x);
                            add_contents(ui)
                        })
                        .inner
                    })
                    .inner
            })
            .inner;

        if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            ui.memory_mut(|mem| mem.close_popup());
        }
        Some(inner)
    } else {
        None
    }
}

#[derive(Debug, serde::Deserialize)]
pub struct GitHubRelease {
    html_url: String,
    tag_name: String,
    body: String,
}

#[derive(Debug)]
pub enum SpecFetchProgress {
    Progress { progress: u64, size: u64 },
    Complete,
}

impl From<FetchProgress> for SpecFetchProgress {
    fn from(value: FetchProgress) -> Self {
        match value {
            FetchProgress::Progress { progress, size, .. } => Self::Progress { progress, size },
            FetchProgress::Complete { .. } => Self::Complete,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::{ModResolution, ResolvableStatus};

    fn mk_mod(name: &str, url: &str, last_updated: Option<u64>) -> (ModOrGroup, Option<ModInfo>) {
        let spec = ModSpecification::new(url.to_string());
        (
            ModOrGroup::Individual(ModConfig {
                id: new_id(),
                member_id: None,
                spec: spec.clone(),
                required: false,
                enabled: true,
                priority: 0,
            }),
            Some(ModInfo {
                provider: "modio",
                name: name.to_string(),
                spec,
                versions: vec![],
                resolution: ModResolution {
                    url: url.to_string(),
                    status: ResolvableStatus::Resolvable,
                },
                suggested_require: false,
                suggested_dependencies: vec![],
                modio_tags: None,
                modio_id: None,
                last_updated,
            }),
        )
    }

    #[test]
    fn test_sort_by_last_updated_descending() {
        let mods = vec![
            mk_mod("Old", "https://mod.io/g/drg/m/old#1/1", Some(100)),
            mk_mod("Undated", "C:/mods/local.pak", None),
            mk_mod("New", "https://mod.io/g/drg/m/new#2/2", Some(300)),
            mk_mod("MidB", "https://mod.io/g/drg/m/mid-b#3/3", Some(200)),
            mk_mod("MidA", "https://mod.io/g/drg/m/mid-a#4/4", Some(200)),
        ];

        let comp = sort_mods(SortingConfig {
            sort_category: SortBy::LastUpdated,
            is_ascending: false,
        });

        let sorted_names: Vec<&str> = mods
            .iter()
            .sorted_by(|a, b| comp((&a.0, a.1.as_ref()), (&b.0, b.1.as_ref())))
            .map(|(_, info)| info.as_ref().unwrap().name.as_str())
            .collect();

        assert_eq!(sorted_names, vec!["New", "MidA", "MidB", "Old", "Undated"]);
    }

    #[test]
    fn test_sort_by_last_updated_ascending() {
        let mods = vec![
            mk_mod("New", "https://mod.io/g/drg/m/new#2/2", Some(300)),
            mk_mod("Undated", "C:/mods/local.pak", None),
            mk_mod("Old", "https://mod.io/g/drg/m/old#1/1", Some(100)),
            mk_mod("Mid", "https://mod.io/g/drg/m/mid#3/3", Some(200)),
        ];

        let comp = sort_mods(SortingConfig {
            sort_category: SortBy::LastUpdated,
            is_ascending: true,
        });

        let sorted_names: Vec<&str> = mods
            .iter()
            .sorted_by(|a, b| comp((&a.0, a.1.as_ref()), (&b.0, b.1.as_ref())))
            .map(|(_, info)| info.as_ref().unwrap().name.as_str())
            .collect();

        assert_eq!(sorted_names, vec!["Old", "Mid", "New", "Undated"]);
    }

    #[test]
    fn test_format_last_updated_age_hours_and_days() {
        let now = 1_000_000u64;

        assert_eq!(
            format_last_updated_age(now, now - 120),
            ("0h ago".to_string(), "Last updated on PC: <1 hour ago".to_string())
        );
        assert_eq!(
            format_last_updated_age(now, now - 3_600),
            ("1h ago".to_string(), "Last updated on PC: 1 hour ago".to_string())
        );
        assert_eq!(
            format_last_updated_age(now, now - (23 * 3_600 + 3_599)),
            ("23h ago".to_string(), "Last updated on PC: 23 hours ago".to_string())
        );
        assert_eq!(
            format_last_updated_age(now, now - 86_400),
            ("1d ago".to_string(), "Last updated on PC: 1 day ago".to_string())
        );
        assert_eq!(
            format_last_updated_age(now, now - (5 * 86_400 + 1_200)),
            ("5d ago".to_string(), "Last updated on PC: 5 days ago".to_string())
        );
    }

    fn mk_tagged_info(
        approval_status: ApprovalStatus,
        required_status: RequiredStatus,
        visual: bool,
        audio: bool,
        qol: bool,
    ) -> ModInfo {
        let mut info = mk_mod("Tagged", "https://mod.io/g/drg/m/tagged#1/1", None)
            .1
            .unwrap();
        info.modio_tags = Some(ModioTags {
            qol,
            gameplay: false,
            audio,
            visual,
            framework: false,
            versions: BTreeSet::new(),
            required_status,
            approval_status,
        });
        info
    }

    #[test]
    fn test_tag_filter_include_all_and_any() {
        let verified_visual_audio = mk_tagged_info(
            ApprovalStatus::Verified,
            RequiredStatus::Optional,
            true,
            true,
            false,
        );
        let verified_audio_only = mk_tagged_info(
            ApprovalStatus::Verified,
            RequiredStatus::Optional,
            false,
            true,
            false,
        );
        let sandbox_visual = mk_tagged_info(
            ApprovalStatus::Sandbox,
            RequiredStatus::RequiredByAll,
            true,
            false,
            false,
        );
        let untagged = mk_mod("Local", "C:/mods/local.pak", None).1.unwrap();

        let mut filter = TagFilter::default();
        assert!(!filter.is_active());
        assert!(filter.matches(Some(&untagged)));
        assert!(filter.matches(None));

        filter.set_state(ModTag::Verified, TagFilterState::Include);
        filter.set_state(ModTag::Visual, TagFilterState::Include);
        assert!(filter.is_active());
        assert_eq!(filter.active_count(), 2);

        // MatchMode::All (default): requires both Verified AND Visual
        assert!(filter.matches(Some(&verified_visual_audio)));
        assert!(!filter.matches(Some(&verified_audio_only)));
        assert!(!filter.matches(Some(&sandbox_visual)));
        assert!(!filter.matches(Some(&untagged)));
        assert!(!filter.matches(None));

        // MatchMode::Any: requires Verified OR Visual
        filter.match_mode = TagMatchMode::Any;
        assert!(filter.matches(Some(&verified_visual_audio)));
        assert!(filter.matches(Some(&verified_audio_only)));
        assert!(filter.matches(Some(&sandbox_visual)));
        assert!(!filter.matches(Some(&untagged)));
    }

    #[test]
    fn test_tag_filter_exclude_and_overrides() {
        let sandbox_visual = mk_tagged_info(
            ApprovalStatus::Sandbox,
            RequiredStatus::Optional,
            true,
            false,
            false,
        );
        let verified_visual = mk_tagged_info(
            ApprovalStatus::Verified,
            RequiredStatus::Optional,
            true,
            false,
            false,
        );
        let untagged = mk_mod("Local", "C:/mods/local.pak", None).1.unwrap();

        // Exclude-only filter: hides excluded mods, keeps everything else (including untagged)
        let mut filter = TagFilter::default();
        filter.set_state(ModTag::Sandbox, TagFilterState::Exclude);
        assert!(!filter.matches(Some(&sandbox_visual)));
        assert!(filter.matches(Some(&verified_visual)));
        assert!(filter.matches(Some(&untagged)));
        assert!(filter.matches(None));

        // Combined Include(Visual) + Exclude(Sandbox): exclude overrides include
        filter.set_state(ModTag::Visual, TagFilterState::Include);
        assert!(!filter.matches(Some(&sandbox_visual)));
        assert!(filter.matches(Some(&verified_visual)));
        assert!(!filter.matches(Some(&untagged)));

        filter.clear();
        assert!(!filter.is_active());
        assert_eq!(filter.state(ModTag::Sandbox), TagFilterState::Off);
    }

    #[test]
    fn test_tag_filter_state_cycle() {
        assert_eq!(TagFilterState::Off.cycle(), TagFilterState::Include);
        assert_eq!(TagFilterState::Include.cycle(), TagFilterState::Exclude);
        assert_eq!(TagFilterState::Exclude.cycle(), TagFilterState::Off);
    }

    #[test]
    fn test_update_modal_fits_within_viewport() {
        let mut body = String::from("## What's New in `v1.0.1`\n\n### Added\n");
        for i in 1..=25 {
            body.push_str(&format!(
                "- **Feature {i}**: Longer release note line explaining behavior and details for testing scrollable update modal layout.\n"
            ));
        }
        body.push_str("\n### Fixed\n");
        for i in 1..=20 {
            body.push_str(&format!(
                "- **Fix {i}**: Another detailed bullet describing a bug fix with `inline_code` and a [link](https://github.com/LeetPtato/drg-mint-notag-plus).\n"
            ));
        }

        for size in [[900.0, 600.0], [630.0, 320.0], [630.0, 180.0]] {
            let ctx = egui::Context::default();
            let mut cache = CommonMarkCache::default();
            for frame in 0..3 {
                let raw_input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(Pos2::ZERO, Vec2::from(size))),
                    ..Default::default()
                };
                let mut modal_rect = None;
                let _ = ctx.run(raw_input, |ctx| {
                    let (_, rect) = render_update_modal(
                        ctx,
                        "v1.0.1",
                        &body,
                        "https://github.com/LeetPtato/drg-mint-notag-plus/releases/tag/v1.0.1",
                        &mut cache,
                    );
                    modal_rect = rect;
                });
                let rect = modal_rect.expect("window rect");
                assert!(
                    rect.left() >= 0.0
                        && rect.right() <= size[0]
                        && rect.top() >= 0.0
                        && rect.bottom() <= size[1],
                    "modal rect {rect:?} exceeded viewport {size:?} on frame {frame}"
                );
            }
        }
    }

    #[test]
    fn test_new_modals_fit_within_viewports() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = Dirs::from_path(tmp.path()).unwrap();
        let mut state = State::init(dirs).unwrap();
        let long_msg = (0..40)
            .map(|i| format!("Detail line {i}: long status diagnostic text explaining mod loader state."))
            .collect::<Vec<_>>()
            .join("\n");
        let reasons: Vec<String> = (0..25)
            .map(|i| format!("Reason {i}: pending change description"))
            .collect();

        for i in 0..30 {
            state.mod_data.bitfix_scripts.push(ModConfig::new(
                ModSpecification::new(format!("C:/mods/script_{i}.lua")),
                false,
            ));
        }

        let assert_in_bounds = |name: &str, frame: usize, size: [f32; 2], rect: egui::Rect| {
            let eps = 1.5;
            if frame >= 1 {
                assert!(
                    rect.left() >= -eps
                        && rect.right() <= size[0] + eps
                        && rect.top() >= -eps
                        && rect.bottom() <= size[1] + eps,
                    "{name} rect {rect:?} exceeded viewport {size:?} on frame {frame}"
                );
            }
        };

        for size in [[900.0, 600.0], [630.0, 320.0], [630.0, 180.0]] {
            let raw = || egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(Pos2::ZERO, Vec2::from(size))),
                ..Default::default()
            };

            // SettingsWindow
            let ctx = egui::Context::default();
            let mut settings_win = Some(SettingsWindow::new(&state));
            let visuals = egui::Visuals::dark();
            for frame in 0..3 {
                let mut found = None;
                let out = ctx.run(raw(), |ctx| {
                    settings_window::show(&mut settings_win, &mut state, &visuals, ctx, &mut || {});
                    found = ctx.memory(|m| m.area_rect(egui::Id::new("Settings")));
                });
                let _ = out;
                if let Some(rect) = found {
                    assert_in_bounds("Settings", frame, size, rect);
                }
            }

            // Move Existing Local Mods
            let ctx = egui::Context::default();
            let mut settings_consolidate = Some(SettingsWindow::new(&state));
            settings_consolidate.as_mut().unwrap().consolidate_modal = Some(
                settings_window::ConsolidateLocalModsModal {
                    items: (0..20)
                        .map(|i| crate::state::local_mods::ConsolidationItem {
                            from: tmp.path().join(format!("ext_{i}.pak")),
                            file_name: format!("ext_{i}.pak"),
                            size_bytes: 4096,
                        })
                        .collect(),
                    error: None,
                },
            );
            for frame in 0..3 {
                let mut found = None;
                let _ = ctx.run(raw(), |ctx| {
                    settings_window::show(
                        &mut settings_consolidate,
                        &mut state,
                        &visuals,
                        ctx,
                        &mut || {},
                    );
                    found = ctx.memory(|m| m.area_rect(egui::Id::new("Move Existing Local Mods")));
                });
                if let Some(rect) = found {
                    assert_in_bounds("Move Existing Local Mods", frame, size, rect);
                }
            }

            // BitfixWindow
            let ctx = egui::Context::default();
            let mut bf = Some(BitfixWindow::default());
            for frame in 0..3 {
                let mut found = None;
                let _ = ctx.run(raw(), |ctx| {
                    bitfix_window::show(&mut bf, &mut state, ctx, &mut || {});
                    found = ctx.memory(|m| m.area_rect(egui::Id::new("Bitfix Lua Scripts (DRG Steam)")));
                });
                if let Some(rect) = found {
                    assert_in_bounds("BitfixWindow", frame, size, rect);
                }
            }

            // FolderImportModal
            let ctx = egui::Context::default();
            let mut fim = Some(FolderImportModal {
                folder: tmp.path().to_path_buf(),
                candidates: (0..30)
                    .map(|i| folder_import::ScannedModCandidate {
                        path: tmp.path().join(format!("mod_{i}.pak")),
                        display_name: format!("Mod {i}"),
                        badge: Some("PAK+DLL"),
                        selected: true,
                        already_present: false,
                    })
                    .collect(),
                filter_text: String::new(),
                show_excluded: false,
            });
            for frame in 0..3 {
                let mut found = None;
                let _ = ctx.run(raw(), |ctx| {
                    folder_import::show(&mut fim, &mut state, ctx);
                    found = ctx.memory(|m| m.area_rect(egui::Id::new("Import Local Mods (.pak / .zip / .dll / .lua)")));
                });
                if let Some(rect) = found {
                    assert_in_bounds("FolderImportModal", frame, size, rect);
                }
            }

            // Excluded Import Paths
            let prev_excluded = state.config.excluded_import_paths.clone();
            state.config.excluded_import_paths = (0..20)
                .map(|i| tmp.path().join(format!("excluded_{i}.pak")))
                .collect();
            let ctx = egui::Context::default();
            let mut fim_excl = Some(FolderImportModal {
                folder: tmp.path().to_path_buf(),
                candidates: Vec::new(),
                filter_text: String::new(),
                show_excluded: true,
            });
            for frame in 0..3 {
                let mut found = None;
                let _ = ctx.run(raw(), |ctx| {
                    folder_import::show(&mut fim_excl, &mut state, ctx);
                    found = ctx.memory(|m| m.area_rect(egui::Id::new("Excluded Import Paths")));
                });
                if let Some(rect) = found {
                    assert_in_bounds("Excluded Import Paths", frame, size, rect);
                }
            }
            state.config.excluded_import_paths = prev_excluded;

            // PasteImportModal
            let ctx = egui::Context::default();
            let mut paste = Some(profile_management::PasteImportModal {
                name_hint: "imported".to_string(),
                text: long_msg.clone(),
                error: None,
            });
            for frame in 0..3 {
                let mut found = None;
                let _ = ctx.run(raw(), |ctx| {
                    profile_management::show_paste_import_modal(&mut paste, &mut state.mod_data, ctx, &mut |_| {});
                    found = ctx.memory(|m| m.area_rect(egui::Id::new("Import Profile from Text / JSON")));
                });
                if let Some(rect) = found {
                    assert_in_bounds("PasteImportModal", frame, size, rect);
                }
            }

            // StatusDetailsModal
            let ctx = egui::Context::default();
            for frame in 0..3 {
                let mut found = None;
                let _ = ctx.run(raw(), |ctx| {
                    render_status_details_modal(ctx, true, &long_msg);
                    found = ctx.memory(|m| m.area_rect(egui::Id::new("Error Details")));
                });
                if let Some(rect) = found {
                    assert_in_bounds("StatusDetailsModal", frame, size, rect);
                }
            }

            // UnappliedLaunchModal
            let ctx = egui::Context::default();
            for frame in 0..3 {
                let mut found = None;
                let _ = ctx.run(raw(), |ctx| {
                    let (mut a, mut b, mut c) = (false, false, false);
                    render_unapplied_launch_modal(ctx, "DRG", &reasons, &mut a, &mut b, &mut c);
                    found = ctx.memory(|m| m.area_rect(egui::Id::new("Unapplied Mod Changes")));
                });
                if let Some(rect) = found {
                    assert_in_bounds("UnappliedLaunchModal", frame, size, rect);
                }
            }
        }
    }

    #[test]
    fn test_sort_mods_with_groups_does_not_panic() {
        let group = ModOrGroup::Group {
            group_name: "AlphaGroup".to_string(),
            enabled: true,
            id: new_id(),
            member_overrides: Default::default(),
        };
        let (ind, info) = mk_mod("ZetaMod", "C:/mods/zeta.pak", Some(100));
        let comp = sort_mods_with_groups(SortingConfig {
            sort_category: SortBy::Name,
            is_ascending: false,
        });
        assert_eq!(
            comp((&group, None, Some(0), Some(200)), (&ind, info.as_ref(), Some(0), Some(100))),
            Ordering::Less
        );
    }

    #[test]
    fn test_edit_history_undo_redo() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("mod_data.json");
        let mut wrapper = crate::state::config::ConfigWrapper::new(
            path,
            crate::state::VersionAnnotatedModData::default(),
        );
        let mut history = ModEditHistory::default();

        let snap0: ModData = (*wrapper).clone();
        history.record_snapshot(GameMode::Drg, &snap0);
        wrapper
            .profiles
            .get_mut("default")
            .unwrap()
            .mods
            .push(ModOrGroup::Individual(ModConfig::new(
                ModSpecification::new("C:/mods/one.pak".to_string()),
                false,
            )));
        assert_eq!(wrapper.profiles["default"].mods.len(), 1);
        assert!(history.undo(GameMode::Drg, &mut wrapper));
        assert_eq!(wrapper.profiles["default"].mods.len(), 0);
        assert!(history.redo(GameMode::Drg, &mut wrapper));
        assert_eq!(wrapper.profiles["default"].mods.len(), 1);
    }

    #[test]
    fn test_orphaned_panicked_integrate_task_is_reaped_and_unlocks_ui() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let tmp = tempfile::tempdir().unwrap();
        let state = State::init(crate::Dirs::from_path(tmp.path()).unwrap()).unwrap();
        let (tx, rx) = mpsc::channel(4);
        let mut request_counter = RequestCounter::default();
        let rid = request_counter.next();
        let handle = rt.spawn(async move {
            panic!("simulated integration panic");
        });
        // Wait for the panicked task to finish without sending a message on tx.
        rt.block_on(async {
            while !handle.is_finished() {
                tokio::task::yield_now().await;
            }
        });

        let mut app = App {
            default_visuals: Visuals::dark(),
            args: None,
            tx,
            rx,
            state,
            resolve_mod: String::new(),
            resolve_mod_rid: None,
            integrate_rid: Some(MessageHandle {
                rid,
                handle,
                state: Default::default(),
            }),
            update_rid: None,
            check_updates_rid: None,
            has_run_init: true,
            request_counter,
            window_provider_parameters: None,
            search_string: String::new(),
            scroll_to_match: false,
            focus_search: false,
            settings_window: None,
            bitfix_window: None,
            folder_import_modal: None,
            management_ui: ManagementUiState::default(),
            group_ui: GroupUiState::default(),
            edit_history: ModEditHistory::default(),
            multi_select: MultiSelectState::default(),
            installation_tracker: InstallationTracker::default(),
            install_gate: Some(InstallGate::new()),
            pending_launch_after_apply: Some("steam://rungameid/548430".to_string()),
            confirm_launch_modal: None,
            status_details_modal: false,
            about_window: None,
            notes_window: HashMap::default(),
            folder_texture_handle: None,
            http_texture_handle: None,
            modio_texture_handle: None,
            header_texture_handle: None,
            last_action: None,
            available_update: None,
            show_update_time: None,
            open_profiles: Default::default(),
            lint_rid: None,
            lint_report_window: None,
            lint_report: None,
            lints_toggle_window: None,
            lint_options: LintOptions::default(),
            update_cmark_cache: Default::default(),
            pending_delete: None,
            detailed_mod_info_windows: HashMap::default(),
            mod_details: HashMap::default(),
            fetch_mod_details_rid: HashMap::default(),
            mod_details_thumbnail_texture_handle: HashMap::default(),
            pending_update_mods: HashSet::default(),
            confirm_update_mods_window: false,
            tag_filter: TagFilter::default(),
            profile_ui_cache: None,
            profile_render_state: ProfileRenderState::default(),
        };

        app.poll_messages_and_reap_tasks();
        assert!(app.integrate_rid.is_none());
        assert!(app.install_gate.is_none());
        assert!(app.pending_launch_after_apply.is_none());
        assert!(matches!(
            app.last_action.as_ref().map(|a| &a.status),
            Some(LastActionStatus::Failure(_))
        ));
    }

    #[test]
    fn test_local_mod_kind_cache_and_invalidation() {
        use crate::providers::file::LocalModKind;
        use std::io::Write;

        let tmp = tempfile::tempdir().unwrap();
        let state = State::init(crate::Dirs::from_path(tmp.path()).unwrap()).unwrap();
        let zip_path = tmp.path().join("SampleRcMod.zip");
        {
            let file = std::fs::File::create(&zip_path).unwrap();
            let mut zw = zip::ZipWriter::new(file);
            zw.start_file("SampleRcMod.pak", zip::write::FileOptions::default())
                .unwrap();
            zw.write_all(b"dummy-pak-bytes").unwrap();
            zw.finish().unwrap();
        }

        assert_eq!(
            state.store.get_local_mod_kind(&zip_path),
            LocalModKind::Zip {
                has_pak: true,
                has_dll: false,
                has_js: false,
            }
        );

        // Removing the file must still hit the in-memory cache without re-reading disk.
        std::fs::remove_file(&zip_path).unwrap();
        assert_eq!(
            state.store.get_local_mod_kind(&zip_path),
            LocalModKind::Zip {
                has_pak: true,
                has_dll: false,
                has_js: false,
            }
        );

        // Invalidating the local caches must re-probe disk and observe Missing.
        state.store.clear_local_caches();
        assert_eq!(
            state.store.get_local_mod_kind(&zip_path),
            LocalModKind::Missing
        );
    }

    #[test]
    fn test_idle_frames_do_not_spin_continuous_repaint_in_drg_or_rc_mode() {
        use std::io::Write;
        use std::time::Duration;

        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let tmp = tempfile::tempdir().unwrap();
        let mut state = State::init(crate::Dirs::from_path(tmp.path()).unwrap()).unwrap();
        let zip_path = tmp.path().join("RogueCoreMod.zip");
        {
            let file = std::fs::File::create(&zip_path).unwrap();
            let mut zw = zip::ZipWriter::new(file);
            zw.start_file("RogueCoreMod.pak", zip::write::FileOptions::default())
                .unwrap();
            zw.write_all(b"dummy-pak-bytes").unwrap();
            zw.finish().unwrap();
        }
        state
            .rc_mod_data
            .profiles
            .get_mut("default")
            .unwrap()
            .mods
            .push(ModOrGroup::Individual(ModConfig::new(
                ModSpecification::new(zip_path.to_string_lossy().to_string()),
                false,
            )));
        let (tx, rx) = mpsc::channel(4);

        let mut app = App {
            default_visuals: Visuals::dark(),
            args: None,
            tx,
            rx,
            state,
            resolve_mod: String::new(),
            resolve_mod_rid: None,
            integrate_rid: None,
            update_rid: None,
            check_updates_rid: None,
            has_run_init: true,
            request_counter: RequestCounter::default(),
            window_provider_parameters: None,
            search_string: String::new(),
            scroll_to_match: false,
            focus_search: false,
            settings_window: None,
            bitfix_window: None,
            folder_import_modal: None,
            management_ui: ManagementUiState::default(),
            group_ui: GroupUiState::default(),
            edit_history: ModEditHistory::default(),
            multi_select: MultiSelectState::default(),
            installation_tracker: InstallationTracker::default(),
            install_gate: None,
            pending_launch_after_apply: None,
            confirm_launch_modal: None,
            status_details_modal: false,
            about_window: None,
            notes_window: HashMap::default(),
            folder_texture_handle: None,
            http_texture_handle: None,
            modio_texture_handle: None,
            header_texture_handle: None,
            last_action: Some(LastAction::success("Switched to DRG: Rogue Core".to_string())),
            available_update: None,
            show_update_time: None,
            open_profiles: Default::default(),
            lint_rid: None,
            lint_report_window: None,
            lint_report: None,
            lints_toggle_window: None,
            lint_options: LintOptions::default(),
            update_cmark_cache: Default::default(),
            pending_delete: None,
            detailed_mod_info_windows: HashMap::default(),
            mod_details: HashMap::default(),
            fetch_mod_details_rid: HashMap::default(),
            mod_details_thumbnail_texture_handle: HashMap::default(),
            pending_update_mods: HashSet::default(),
            confirm_update_mods_window: false,
            tag_filter: TagFilter::default(),
            profile_ui_cache: None,
            profile_render_state: ProfileRenderState::default(),
        };

        for mode in [GameMode::RogueCore, GameMode::Drg] {
            app.state.config.active_game = mode;
            app.installation_tracker.mark_dirty();
            let ctx = egui::Context::default();
            // Run initial frame (which kicks off any one-shot async local-mod prefetch).
            let raw0 = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    Pos2::ZERO,
                    Vec2::new(900.0, 600.0),
                )),
                ..Default::default()
            };
            let _ = ctx.run(raw0, |ctx| {
                app.update_ctx(ctx);
            });
            if mode == GameMode::RogueCore {
                let deadline = Instant::now() + Duration::from_secs(2);
                while app.state.store.peek_local_mod_kind(&zip_path).is_none()
                    && Instant::now() < deadline
                {
                    std::thread::sleep(Duration::from_millis(5));
                }
                assert!(
                    app.state.store.peek_local_mod_kind(&zip_path).is_some(),
                    "async local mod prefetch should populate BlobCache"
                );
            }
            let mut delays = Vec::new();
            for _frame in 0..5 {
                let raw = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        Pos2::ZERO,
                        Vec2::new(900.0, 600.0),
                    )),
                    ..Default::default()
                };
                let out = ctx.run(raw, |ctx| {
                    app.update_ctx(ctx);
                });
                delays.push(out.viewport_output[&egui::ViewportId::ROOT].repaint_delay);
            }
            for (frame, &repaint_after) in delays.iter().enumerate().skip(2) {
                assert!(
                    repaint_after >= Duration::from_millis(100),
                    "mode={mode:?} frame={frame} requested continuous repaint; all delays={delays:?}"
                );
            }
        }
    }

    #[test]
    fn test_rogue_core_long_zip_rows_and_virtualized_scroll_resize_click() {
        use std::io::Write;
        use std::time::Duration;

        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let tmp = tempfile::tempdir().unwrap();
        let mut state = State::init(crate::Dirs::from_path(tmp.path()).unwrap()).unwrap();

        let mut rc_zips = Vec::new();
        for idx in 0..22 {
            let zip_path = tmp.path().join(format!(
                "RogueCore Cosmetic Restriction Remover 1.0 165 1 2026-11-22T18-53Z_{idx:02}.zip"
            ));
            let file = std::fs::File::create(&zip_path).unwrap();
            let mut zw = zip::ZipWriter::new(file);
            zw.start_file("ModContent_P.pak", zip::write::FileOptions::default())
                .unwrap();
            zw.write_all(b"dummy-pak").unwrap();
            zw.finish().unwrap();
            state
                .rc_mod_data
                .profiles
                .get_mut("default")
                .unwrap()
                .mods
                .push(ModOrGroup::Individual(ModConfig::new(
                    ModSpecification::new(zip_path.to_string_lossy().to_string()),
                    false,
                )));
            rc_zips.push(zip_path);
        }

        for idx in 0..120 {
            let pak_path = tmp.path().join(format!("DrgSampleMod_{idx:03}.pak"));
            std::fs::write(&pak_path, b"dummy-drg-pak").unwrap();
            state
                .mod_data
                .profiles
                .get_mut("default")
                .unwrap()
                .mods
                .push(ModOrGroup::Individual(ModConfig::new(
                    ModSpecification::new(pak_path.to_string_lossy().to_string()),
                    false,
                )));
        }

        let (tx, rx) = mpsc::channel(4);
        let mut app = App {
            default_visuals: Visuals::dark(),
            args: None,
            tx,
            rx,
            state,
            resolve_mod: String::new(),
            resolve_mod_rid: None,
            integrate_rid: None,
            update_rid: None,
            check_updates_rid: None,
            has_run_init: true,
            request_counter: RequestCounter::default(),
            window_provider_parameters: None,
            search_string: String::new(),
            scroll_to_match: false,
            focus_search: false,
            settings_window: None,
            bitfix_window: None,
            folder_import_modal: None,
            management_ui: ManagementUiState::default(),
            group_ui: GroupUiState::default(),
            edit_history: ModEditHistory::default(),
            multi_select: MultiSelectState::default(),
            installation_tracker: InstallationTracker::default(),
            install_gate: None,
            pending_launch_after_apply: None,
            confirm_launch_modal: None,
            status_details_modal: false,
            about_window: None,
            notes_window: HashMap::default(),
            folder_texture_handle: None,
            http_texture_handle: None,
            modio_texture_handle: None,
            header_texture_handle: None,
            last_action: Some(LastAction::success("Switched".to_string())),
            available_update: None,
            show_update_time: None,
            open_profiles: Default::default(),
            lint_rid: None,
            lint_report_window: None,
            lint_report: None,
            lints_toggle_window: None,
            lint_options: LintOptions::default(),
            update_cmark_cache: Default::default(),
            pending_delete: None,
            detailed_mod_info_windows: HashMap::default(),
            mod_details: HashMap::default(),
            fetch_mod_details_rid: HashMap::default(),
            mod_details_thumbnail_texture_handle: HashMap::default(),
            pending_update_mods: HashSet::default(),
            confirm_update_mods_window: false,
            tag_filter: TagFilter::default(),
            profile_ui_cache: None,
            profile_render_state: ProfileRenderState::default(),
        };

        let ctx = egui::Context::default();
        App::set_custom_fonts(&ctx);
        ctx.set_visuals(Visuals::dark());

        // 1. RogueCore mode: async prefetch resolves [ZIP] badges and truncates long links cleanly across viewports.
        app.state.config.active_game = GameMode::RogueCore;
        app.installation_tracker.mark_dirty();
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    Pos2::ZERO,
                    Vec2::new(900.0, 600.0),
                )),
                ..Default::default()
            },
            |ctx| app.update_ctx(ctx),
        );
        let deadline = Instant::now() + Duration::from_secs(3);
        while rc_zips
            .iter()
            .any(|p| app.state.store.peek_local_mod_kind(p).is_none())
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            rc_zips
                .iter()
                .all(|p| app.state.store.peek_local_mod_kind(p).is_some()),
            "all Rogue Core .zip badges should be prefetched asynchronously"
        );

        for [width, height] in [[900.0f32, 600.0], [760.0, 500.0], [630.0, 320.0]] {
            let mut out = None;
            for sub in 0..3 {
                out = Some(ctx.run(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            Pos2::ZERO,
                            Vec2::new(width, height),
                        )),
                        time: Some(1.0 + width as f64 * 0.01 + sub as f64 * 0.016),
                        ..Default::default()
                    },
                    |ctx| app.update_ctx(ctx),
                ));
            }
            let out = out.unwrap();
            let mut seen_zip_rows = 0usize;
            for cs in &out.shapes {
                if let egui::epaint::Shape::Text(ts) = &cs.shape {
                    let txt = ts.galley.text();
                    if txt.contains("RogueCore Cosmetic Restriction Remover") {
                        seen_zip_rows += 1;
                        assert_eq!(
                            ts.galley.rows.len(),
                            1,
                            "mod link wrapped onto multiple rows at [{width}, {height}]: {txt}"
                        );
                        assert!(
                            ts.pos.x + ts.galley.size().x <= width + 1.0,
                            "mod link overflowed viewport width {width} (right={}): {txt}",
                            ts.pos.x + ts.galley.size().x
                        );
                    }
                }
            }
            assert!(
                seen_zip_rows >= 4,
                "expected visible Rogue Core .zip rows at [{width}, {height}], got {seen_zip_rows}"
            );
        }

        // 2. Clicking a row's toggle switch across (!use_live_dnd -> use_live_dnd -> release) preserves widget IDs and toggles enabled state.
        let out_before = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    Pos2::ZERO,
                    Vec2::new(900.0, 600.0),
                )),
                time: Some(10.0),
                ..Default::default()
            },
            |ctx| app.update_ctx(ctx),
        );
        let first_row_y = out_before
            .shapes
            .iter()
            .find_map(|cs| match &cs.shape {
                egui::epaint::Shape::Text(ts)
                    if ts.galley.text().contains("RogueCore Cosmetic Restriction Remover") =>
                {
                    Some(ts.pos.y + ts.galley.size().y * 0.5)
                }
                _ => None,
            })
            .expect("first Rogue Core row y");
        let toggle_pos = out_before
            .shapes
            .iter()
            .find_map(|cs| match &cs.shape {
                egui::epaint::Shape::Circle(c)
                    if (c.center.y - first_row_y).abs() < 10.0 && c.center.x < 120.0 =>
                {
                    Some(c.center)
                }
                _ => None,
            })
            .expect("first Rogue Core row toggle switch circle");
        let was_enabled = match &app.state.rc_mod_data.profiles["default"].mods[0] {
            ModOrGroup::Individual(mc) => mc.enabled,
            _ => unreachable!(),
        };
        // Hover -> press -> release
        for (step, events) in [
            (0, vec![egui::Event::PointerMoved(toggle_pos)]),
            (
                1,
                vec![
                    egui::Event::PointerMoved(toggle_pos),
                    egui::Event::PointerButton {
                        pos: toggle_pos,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            ),
            (
                2,
                vec![
                    egui::Event::PointerMoved(toggle_pos),
                    egui::Event::PointerButton {
                        pos: toggle_pos,
                        button: egui::PointerButton::Primary,
                        pressed: false,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            ),
        ] {
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        Pos2::ZERO,
                        Vec2::new(900.0, 600.0),
                    )),
                    time: Some(11.0 + step as f64 * 0.016),
                    events,
                    ..Default::default()
                },
                |ctx| app.update_ctx(ctx),
            );
        }
        let now_enabled = match &app.state.rc_mod_data.profiles["default"].mods[0] {
            ModOrGroup::Individual(mc) => mc.enabled,
            _ => unreachable!(),
        };
        assert_ne!(
            was_enabled, now_enabled,
            "clicking row toggle switch should toggle enabled state seamlessly"
        );

        // 3. DRG mode with 120 rows: scrolling virtualizes off-screen rows without egui_animation repaint storms.
        app.state.config.active_game = GameMode::Drg;
        app.installation_tracker.mark_dirty();
        for f in 0..8 {
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        Pos2::ZERO,
                        Vec2::new(900.0, 600.0),
                    )),
                    time: Some(20.0 + f as f64 * 0.016),
                    events: if (1..=4).contains(&f) {
                        vec![
                            egui::Event::PointerMoved(Pos2::new(400.0, 300.0)),
                            egui::Event::Scroll(Vec2::new(0.0, -60.0)),
                        ]
                    } else {
                        vec![]
                    },
                    ..Default::default()
                },
                |ctx| app.update_ctx(ctx),
            );
            let causes = ctx.repaint_causes();
            assert!(
                !causes
                    .iter()
                    .any(|c| format!("{c:?}").contains("egui_animation")),
                "scrolling triggered unexpected egui_animation repaint cause at frame {f}: {causes:?}"
            );
        }
    }
}
