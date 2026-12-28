mod collections;
mod transfer;
mod library;
mod plugins;
mod find_string;
mod message;
mod named_combobox;
mod request_counter;
mod toggle_switch;

//#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")] // hide console window on Windows in release

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::RangeInclusive;
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use std::{
    collections::{HashMap, HashSet},
    ops::DerefMut,
    path::PathBuf,
};

use anyhow::{anyhow, Context, Result};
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
use crate::state::SortingConfig;
use crate::Dirs;
use crate::{
    integrate::uninstall,
    is_drg_pak,
    providers::{
        ApprovalStatus, FetchProgress, ModInfo, ModSpecification, ModStore, ModioTags,
        ProviderFactory, RequiredStatus,
    },
    state::{ModConfig, ModData_v0_2_0 as ModData, ModNotes_v0_0_0 as ModNotes, ModOrGroup, ModProfile, State},
};
use find_string::FindString;
use message::MessageHandle;
use request_counter::{RequestCounter, RequestID};

use self::message::ModDetails;
use self::toggle_switch::toggle_switch;

const DEFAULT_WINDOW_SIZE: [f32; 2] = [900.0, 600.0];

pub fn gui(dirs: Dirs, args: Option<Vec<String>>) -> Result<()> {
    let options = eframe::NativeOptions {
        centered: true,
        viewport: egui::ViewportBuilder::default()
            .with_inner_size(DEFAULT_WINDOW_SIZE)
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
    fn visuals(self) -> Visuals {
        match self {
            GuiTheme::Light => Visuals::light(),
            GuiTheme::Dark => Visuals::dark(),
        }
    }
}

#[derive(PartialEq, Debug, EnumIter, Clone, Copy, serde::Serialize, serde::Deserialize)]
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

#[derive(Debug, Clone, Default)]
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

pub struct App {
    collections: collections::Collections,
    library: library::Library,
    plugins: plugins::Plugins,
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
    settings_window: Option<WindowSettings>,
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
            collections: Default::default(),
            library: Default::default(),
            plugins: Default::default(),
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
        })
    }

    pub(crate) fn count_active_profile_pending_updates(&self) -> usize {
        let active_profile = &self.state.mod_data.active_profile;
        let mut count = 0;
        self.state.mod_data.for_each_mod(active_profile, |mc| {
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
        let active_profile = &self.state.mod_data.active_profile;
        let mut mods = Vec::new();
        let mut seen_urls = HashSet::new();
        self.state
            .mod_data
            .for_each_enabled_mod(active_profile, |mc| {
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
        let Some(pak_path) = self.state.config.drg_pak_path.clone() else {
            return;
        };
        let mut mod_configs = Vec::new();
        let mut mods = Vec::new();
        let active_profile = self.state.mod_data.active_profile.clone();

        self.state
            .mod_data
            .for_each_enabled_mod(&active_profile, |mc| {
                mod_configs.push(mc.clone());
            });

        mod_configs.sort_by_key(|k| std::cmp::Reverse(k.priority));

        for config in mod_configs {
            mods.push(config.spec.clone());
        }

        self.last_action = None;
        self.integrate_rid = Some(message::Integrate::send(
            &mut self.request_counter,
            self.state.store.clone(),
            mods,
            pak_path,
            self.state.config.enable_modded_tag,
            self.tx.clone(),
            ctx.clone(),
        ));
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

    fn ui_profile(&mut self, ui: &mut Ui, profile: &str) {
        let sorting_config = self.get_sorting_config();
        let tag_filter = self.tag_filter.clone();
        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();

        let ModData {
            profiles, groups, ..
        } = self.state.mod_data.deref_mut().deref_mut();

        struct Ctx {
            needs_save: bool,
            scroll_to_match: bool,
            btn_remove: Option<usize>,
            add_deps: Option<Vec<ModSpecification>>,
            ignore_dep: Option<ModSpecification>,
            unignore_dep: Option<ModSpecification>,
        }
        let mut ctx = Ctx {
            needs_save: false,
            scroll_to_match: self.scroll_to_match,
            btn_remove: None,
            add_deps: None,
            ignore_dep: None,
            unignore_dep: None,
        };

        let ui_profile = |ui: &mut Ui, profile: &mut ModProfile| {
            let ignored_deps = profile
                .ignored_dependencies
                .iter()
                .cloned()
                .collect::<Vec<_>>();
            let enabled_specs = profile
                .mods
                .iter()
                .enumerate()
                .flat_map(|(i, m)| -> Box<dyn Iterator<Item = _>> {
                    match m {
                        ModOrGroup::Individual(mc) => {
                            Box::new(mc.enabled.then_some((Some(i), mc.spec.clone())).into_iter())
                        }
                        ModOrGroup::Group {
                            group_name,
                            enabled,
                        } => Box::new(
                            enabled
                                .then(|| groups.get(group_name))
                                .flatten()
                                .into_iter()
                                .flat_map(|g| {
                                    g.mods
                                        .iter()
                                        .filter_map(|m| m.enabled.then_some((None, m.spec.clone())))
                                }),
                        ),
                    }
                })
                .collect::<Vec<_>>();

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
                              mc: &mut ModConfig| {
                if !mc.enabled {
                    let vis = ui.visuals_mut();
                    vis.override_text_color = Some(vis.text_color());
                    vis.hyperlink_color = vis.text_color();
                }

                if ui
                    .add(toggle_switch(&mut mc.enabled))
                    .on_hover_text_at_pointer("Enabled?")
                    .changed()
                {
                    ctx.needs_save = true;
                }

                /*
                if ui
                    .add(egui::Checkbox::without_text(&mut mc.required))
                    .changed()
                {
                    needs_save = true;
                }
                */

                let info = self.state.store.get_mod_info(&mc.spec);

                if mc.enabled {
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

                if let Some(info) = &info {
                    if info.provider != "file" {
                    egui::ComboBox::from_id_source((group, row_index))
                        .selected_text(
                            self.state
                                .store
                                .get_version_name(&mc.spec)
                                .unwrap_or_default(),
                        )
                        .show_ui(ui, |ui| {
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
                        });

                    }
                    let unsatisfied_deps = if mc.enabled {
                        info.suggested_dependencies
                            .iter()
                            .filter(|d| !enabled_specs.iter().any(|(_, s)| s.satisfies_dependency(d)))
                            .map(|d| {
                                let is_ignored =
                                    ignored_deps.iter().any(|ig| ig.satisfies_dependency(d));
                                let display_name = dep_display_name(&self.state.store, d);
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

                    mod_actions_menu(
                        ui,
                        ("mod_actions", group, row_index),
                        has_missing_deps,
                        has_dep_entries,
                        &actions_hover,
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

                                    if let Some(msg) = &missing_deps_msg {
                                        let warn_color = ui.visuals().warn_fg_color;
                                        if ui
                                            .button(
                                                egui::RichText::new("\u{26A0} Add missing dependencies")
                                                    .color(warn_color),
                                            )
                                            .on_hover_text(msg)
                                            .clicked()
                                        {
                                            ctx.add_deps = Some(active_missing_deps);
                                            ui.memory_mut(|mem| mem.close_popup());
                                        }
                                    }
                                });
                            });

                            if has_dep_entries {
                                ui.separator();
                                ui.label(
                                    RichText::new("Missing dependencies:")
                                        .small()
                                        .color(Color32::GRAY),
                                );
                                let warn_color = ui.visuals().warn_fg_color;
                                for (dep, dep_name, is_ignored) in &unsatisfied_deps {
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

                    if mc.enabled && group.is_none() {
                        let is_duplicate = enabled_specs.iter().any(|(i, spec)| {
                            Some(row_index) != *i && info.spec.satisfies_dependency(spec)
                        });
                        if is_duplicate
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
                            if let Some(last_updated) = info.last_updated {
                                let (label, hover_text) =
                                    format_last_updated_age(now_secs, last_updated);
                                ui.label(egui::RichText::new(label).color(Color32::GRAY))
                                    .on_hover_text(hover_text);
                            } else {
                                ui.label(egui::RichText::new("-").color(Color32::GRAY))
                                    .on_hover_text("Not downloaded on this PC yet");
                            }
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
                            if !mc.enabled {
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
                            if !mc.enabled {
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
                            if !mc.enabled {
                                img = img.tint(Color32::LIGHT_RED);
                            }
                            ui.add(img);
                        }
                        _ => unimplemented!("unimplemented provider kind"),
                    }

                    if self
                        .state
                        .store
                        .has_pending_update(&mc.spec, &self.pending_update_mods)
                    {
                        paint_pending_update_icon(ui, mc.enabled);
                    }

                    let res = ui.hyperlink_to(job, &mc.spec.url);
                    res.context_menu(|ui| {
                        if ui.button("Copy URL").clicked() {
                            ui.output_mut(|o| o.copied_text = mc.spec.url.to_owned());
                            ui.close_menu();
                        }
                    });

                    if is_match && self.scroll_to_match {
                        res.scroll_to_me(None);
                        ctx.scroll_to_match = false;
                    }

                    let note_key = ModNotes::get_note_key(info);
                    if let Some(note) = self.state.mod_notes.notes.get(&note_key) {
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

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui_mod_tags(ctx, ui, info);
                    });
                } else {
                    let res = ui.hyperlink(&mc.spec.url);
                    res.context_menu(|ui| {
                        if ui.button("Copy URL").clicked() {
                            ui.output_mut(|o| o.copied_text = mc.spec.url.to_owned());
                            ui.close_menu();
                        }
                    });
                }
            };

            let groups_matching_filter = if tag_filter.is_active() {
                groups
                    .iter()
                    .filter(|(_, g)| {
                        g.mods.iter().any(|m| {
                            let info = self.state.store.get_mod_info(&m.spec);
                            tag_filter.matches(info.as_ref())
                        })
                    })
                    .map(|(name, _)| name.clone())
                    .collect::<HashSet<_>>()
            } else {
                HashSet::new()
            };

            let mut ui_item =
                |ctx: &mut Ctx, ui: &mut Ui, mc: &mut ModOrGroup, row_index: usize| {
                    ui.scope(|ui| {
                        ui.visuals_mut().widgets.hovered.weak_bg_fill = colors::DARK_RED;
                        ui.visuals_mut().widgets.hovered.fg_stroke.color = Color32::WHITE;
                        ui.visuals_mut().widgets.active.weak_bg_fill = colors::DARKER_RED;
                        ui.visuals_mut().widgets.active.fg_stroke.color = Color32::WHITE;
                        if ui
                            .add(Button::new("\u{1F5D1}"))
                            .on_hover_text_at_pointer("Delete mod")
                            .clicked()
                        {
                            ctx.btn_remove = Some(row_index);
                        };
                    });

                    match mc {
                        ModOrGroup::Individual(mc) => {
                            ui_mod(ctx, ui, None, row_index, mc);
                        }
                        ModOrGroup::Group {
                            ref group_name,
                            enabled,
                        } => {
                            if ui
                                .add(toggle_switch(enabled))
                                .on_hover_text_at_pointer("Enabled?")
                                .changed()
                            {
                                ctx.needs_save = true;
                            }
                            ui.collapsing(group_name, |ui| {
                                for (index, m) in groups
                                    .get_mut(group_name)
                                    .unwrap()
                                    .mods
                                    .iter_mut()
                                    .enumerate()
                                {
                                    if tag_filter.is_active() {
                                        let info = self.state.store.get_mod_info(&m.spec);
                                        if !tag_filter.matches(info.as_ref()) {
                                            continue;
                                        }
                                    }
                                    ui.horizontal(|ui| ui_mod(ctx, ui, Some(group_name), index, m));
                                }
                            });
                        }
                    }
                };

            if let Some(sorting_config) = sorting_config {
                let comp = sort_mods(sorting_config);
                let mut shown_any = false;
                profile
                    .mods
                    .iter_mut()
                    .map(|m| {
                        // fetch ModInfo up front because doing it in the comparator is slow
                        let info = match m {
                            ModOrGroup::Individual(mc) => self.state.store.get_mod_info(&mc.spec),
                            ModOrGroup::Group { .. } => None,
                        };
                        (m, info)
                    })
                    .enumerate()
                    .filter(|(_, (item, info))| match item {
                        ModOrGroup::Individual(_) => tag_filter.matches(info.as_ref()),
                        ModOrGroup::Group { group_name, .. } => {
                            !tag_filter.is_active() || groups_matching_filter.contains(group_name)
                        }
                    })
                    .sorted_by(|a, b| comp((a.1 .0, a.1 .1.as_ref()), (b.1 .0, b.1 .1.as_ref())))
                    .enumerate()
                    .for_each(|(visual_index, (store_index, item))| {
                        shown_any = true;
                        let mut frame = egui::Frame::none();
                        if visual_index % 2 == 1 {
                            frame.fill = ui.visuals().faint_bg_color
                        }
                        frame.show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui_item(&mut ctx, ui, item.0, store_index);
                            });
                        });
                    });
                if tag_filter.is_active() && !shown_any {
                    ui.label(
                        egui::RichText::new("No mods match the active tag filters.")
                            .color(Color32::GRAY),
                    );
                }
            } else if tag_filter.is_active() {
                let mut visual_index = 0usize;
                for (store_index, item) in profile.mods.iter_mut().enumerate() {
                    let is_match = match item {
                        ModOrGroup::Individual(mc) => {
                            let info = self.state.store.get_mod_info(&mc.spec);
                            tag_filter.matches(info.as_ref())
                        }
                        ModOrGroup::Group { group_name, .. } => {
                            groups_matching_filter.contains(group_name)
                        }
                    };
                    if !is_match {
                        continue;
                    }
                    let mut frame = egui::Frame::none();
                    if visual_index % 2 == 1 {
                        frame.fill = ui.visuals().faint_bg_color;
                    }
                    visual_index += 1;
                    frame.show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui_item(&mut ctx, ui, item, store_index);
                        });
                    });
                }
                if visual_index == 0 {
                    ui.label(
                        egui::RichText::new("No mods match the active tag filters.")
                            .color(Color32::GRAY),
                    );
                }
            } else {
                let res = egui_dnd::dnd(ui, ui.id())
                    .with_mouse_config(egui_dnd::DragDropConfig::mouse())
                    .show(
                        profile.mods.iter_mut().enumerate(),
                        |ui, (_index, item), handle, state| {
                            let mut frame = egui::Frame::none();
                            if state.dragged {
                                frame.fill = ui.visuals().extreme_bg_color
                            } else if state.index % 2 == 1 {
                                frame.fill = ui.visuals().faint_bg_color
                            }
                            frame.show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    handle.ui(ui, |ui| {
                                        ui.label("\u{2630}");
                                    });

                                    ui_item(&mut ctx, ui, item, state.index);
                                });
                            });
                        },
                    );

                if res.final_update().is_some() {
                    res.update_vec(&mut profile.mods);
                    ctx.needs_save = true;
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

        egui::ScrollArea::vertical().show(ui, |ui| {
            if let Some(profile) = profiles.get_mut(profile) {
                ui_profile(ui, profile);
            } else {
                ui.label("No such profile");
            }
        });

        if let Some(index) = ctx.btn_remove {
            self.pending_delete = Some(index);
        }

        if let Some(add_deps) = ctx.add_deps {
            message::ResolveMods::send(self, ui.ctx(), add_deps, true);
        }

        self.scroll_to_match = ctx.scroll_to_match;

        if ctx.needs_save {
            self.state.mod_data.save().unwrap();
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
        if check {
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
        } else if !open {
            self.window_provider_parameters = None;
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
        if let Some(window) = &mut self.settings_window {
            let mut open = true;
            let mut try_save = false;
            let mut try_save_local_folder = false;
            let local_mods_folder = self
                .state
                .config
                .libraries
                .folder
                .clone()
                .unwrap_or_else(|| self.state.dirs.data_dir.join("local-mods"));

            egui::Window::new("Settings")
                .open(&mut open)
                .resizable(false)
                .show(ctx, |ui| {
                    let scroll_height = (ctx.available_rect().height() - 110.0).max(200.0);
                    egui::ScrollArea::vertical()
                        .max_height(scroll_height)
                        .show(ui, |ui| {
                    egui::Grid::new("grid").num_columns(2).show(ui, |ui| {
                        ui.heading("Game Data");
                        ui.end_row();

                        let mut job = LayoutJob::default();
                        job.append(
                            "pak directory:",
                            0.0,
                            TextFormat {
                                color: ui.visuals().text_color(),
                                underline: Stroke::new(1.0, ui.visuals().text_color()),
                                ..Default::default()
                            },
                        );
                        ui.label(job)
                            .on_hover_cursor(egui::CursorIcon::Help)
                            .on_hover_text("Path to \"FSD-WindowsNoEditor.pak\" or \"FSD-WinGDK.pak\" located inside the Deep Rock Galactic installation directory under \"/FSD/Content/Paks\"");
                        ui.horizontal(|ui| {
                            let res = ui.add(
                                egui::TextEdit::singleline(&mut window.drg_pak_path)
                                    .desired_width(300.0),
                            );
                            if res.changed() {
                                window.drg_pak_path_err = None;
                            }
                            if is_committed(&res) {
                                try_save = true;
                            }
                            if ui.button("Browse...").clicked() {
                                if let Some(fsd_pak) = rfd::FileDialog::new()
                                    .add_filter("DRG pak", &["pak"])
                                    .pick_file()
                                {
                                    window.drg_pak_path =
                                        fsd_pak.to_string_lossy().to_string();
                                    window.drg_pak_path_err = None;
                                }
                            }
                        });
                        ui.end_row();

                        ui.add_space(1.);
                        ui.end_row();

                        ui.heading("App Data");
                        ui.end_row();

                        let config_dir = &self.state.dirs.config_dir;
                        ui.label("Config directory:");
                        if ui.link(config_dir.display().to_string()).clicked() {
                            opener::open(config_dir).ok();
                        }
                        ui.end_row();

                        let cache_dir = &self.state.dirs.cache_dir;
                        ui.label("Cache directory:");
                        if ui.link(cache_dir.display().to_string()).clicked() {
                            opener::open(cache_dir).ok();
                        }
                        ui.end_row();

                        let data_dir = &self.state.dirs.data_dir;
                        ui.label("Data directory:");
                        if ui.link(data_dir.display().to_string()).clicked() {
                            opener::open(data_dir).ok();
                        }
                        ui.end_row();

                        ui.label("Local mods folder:")
                            .on_hover_text("Where imported local mods are moved when moving on import is enabled.");
                        ui.horizontal(|ui| {
                            let res = ui.add(
                                egui::TextEdit::singleline(&mut window.local_mods_folder)
                                    .desired_width(240.0)
                                    .hint_text("Default (data directory/local-mods)"),
                            );
                            if res.changed() {
                                window.local_mods_folder_err = None;
                            }
                            if is_committed(&res) {
                                try_save_local_folder = true;
                            }
                            if ui.button("Browse...").clicked() {
                                if let Some(folder) = rfd::FileDialog::new().pick_folder() {
                                    window.local_mods_folder = folder.display().to_string();
                                    window.local_mods_folder_err = None;
                                    try_save_local_folder = true;
                                }
                            }
                            if ui.button("Default").clicked() {
                                window.local_mods_folder.clear();
                                window.local_mods_folder_err = None;
                                try_save_local_folder = true;
                            }
                            if ui
                                .button("Open")
                                .on_hover_text(local_mods_folder.display().to_string())
                                .clicked()
                            {
                                if let Err(error) = library::open_directory(&local_mods_folder) {
                                    window.local_mods_folder_err = Some(error.to_string());
                                }
                            }
                            if let Some(error) = &window.local_mods_folder_err {
                                ui.colored_label(ui.visuals().error_fg_color, error);
                            }
                        });
                        ui.end_row();

                        ui.add_space(1.);
                        ui.end_row();

                        ui.heading("App Behavior");
                        ui.end_row();

                        ui.label("Enable MODDED Tag:");
                        ui.horizontal(|ui| {
                            let config = &mut self.state.config;
                            if ui
                                .add(toggle_switch(&mut config.enable_modded_tag))
                                .changed()
                            {
                                config.save().unwrap();
                            }
                            ui.small("Reintegrate mods and restart the game to apply.");
                        });
                        ui.end_row();

                        ui.label("Move local mods on import:");
                        ui.horizontal(|ui| {
                            let config = &mut self.state.config;
                            if ui
                                .add(toggle_switch(&mut config.libraries.move_local))
                                .on_hover_text("Move imported local PAKs and ZIPs into the local mods folder. The original file is removed after the new location is saved.")
                                .changed()
                            {
                                config.save().unwrap();
                            }
                            ui.small("Only new imports are moved.");
                        });
                        ui.end_row();

                        ui.label("Confirm delete:");
                        ui.horizontal(|ui| {
                            let config = &mut self.state.config;
                            if ui
                                .add(toggle_switch(&mut config.confirm_deletion))
                                .changed()
                            {
                                config.save().unwrap();
                            }
                        });
                        ui.end_row();

                        let mut job = LayoutJob::default();
                        job.append(
                            "Show release notes:",
                            0.0,
                            TextFormat {
                                color: ui.visuals().text_color(),
                                underline: Stroke::new(1.0, ui.visuals().text_color()),
                                ..Default::default()
                            },
                        );
                        ui.label(job)
                            .on_hover_cursor(egui::CursorIcon::Help)
                            .on_hover_text("Show changelog and update notification when a new version of mint-notag-plus is available");
                        ui.horizontal(|ui| {
                            let config = &mut self.state.config;
                            if ui
                                .add(toggle_switch(&mut config.show_changelog))
                                .changed()
                            {
                                self.show_update_time = None;
                                config.save().unwrap();
                            }
                        });
                        ui.end_row();

                        ui.add_space(1.);
                        ui.end_row();

                        ui.heading("UI Theme");
                        ui.end_row();

                        ui.label("Color scheme:");
                        ui.horizontal(|ui| {
                            ui.horizontal(|ui| {
                                let config = &mut self.state.config;

                                egui::ComboBox::from_label("")
                                    .selected_text(
                                        {
                                            match config.gui_theme {
                                                Some(GuiTheme::Light) => "Light",
                                                Some(GuiTheme::Dark) => "Dark",
                                                None => "System",
                                            }
                                        }
                                        .to_string(),
                                    )
                                    .show_ui(ui, |ui| {
                                        let changed =
                                            ui.selectable_value(&mut config.gui_theme, Some(GuiTheme::Light), "Light").changed() ||
                                            ui.selectable_value(&mut config.gui_theme, Some(GuiTheme::Dark), "Dark").changed() ||
                                            ui.selectable_value(&mut config.gui_theme, None, "System").changed();
                                        if changed {
                                            ctx.set_visuals(config.gui_theme.map(GuiTheme::visuals).unwrap_or_else(|| self.default_visuals.clone()));
                                            config.save().unwrap();
                                        }
                                    });
                            });
                        });
                        ui.end_row();

                        ui.label("Window size:");
                        if ui
                            .add(egui::Button::new("Reset window size"))
                            .on_hover_text("Restore the default window size.")
                            .clicked()
                        {
                            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
                            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(false));
                            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(
                                DEFAULT_WINDOW_SIZE.into(),
                            ));
                        }
                        ui.end_row();

                        ui.add_space(1.);
                        ui.end_row();

                        ui.heading("Mod Providers");
                        ui.end_row();

                        for provider_factory in ModStore::get_provider_factories() {
                            ui.label(provider_factory.id);
                            if ui.add_enabled(!provider_factory.parameters.is_empty(), egui::Button::new("\u{2699}"))
                                    .on_hover_text(format!("Open \"{}\" settings", provider_factory.id))
                                    .clicked() {
                                self.window_provider_parameters = Some(
                                    WindowProviderParameters::new(provider_factory, &self.state),
                                );
                            }
                            ui.end_row();
                        }
                    });
                        });

                    ui.with_layout(egui::Layout::right_to_left(Align::TOP), |ui| {
                        if ui.add_enabled(window.drg_pak_path_err.is_none(), egui::Button::new("Save")).clicked() {
                            try_save = true;
                        }
                        if let Some(error) = &window.drg_pak_path_err {
                            ui.colored_label(ui.visuals().error_fg_color, error);
                        }
                    });

                });
            if try_save_local_folder {
                let trimmed = window.local_mods_folder.trim().to_owned();
                let folder = if trimmed.is_empty() {
                    Ok(None)
                } else {
                    std::fs::canonicalize(&trimmed)
                        .and_then(|path| {
                            if path.is_dir() {
                                Ok(Some(path))
                            } else {
                                Err(std::io::Error::new(
                                    std::io::ErrorKind::Other,
                                    "Local mods path is not a folder",
                                ))
                            }
                        })
                };
                match folder {
                    Ok(folder) => {
                        if self.state.config.libraries.folder != folder {
                            let previous = self.state.config.libraries.folder.clone();
                            self.state.config.libraries.folder = folder;
                            if let Err(error) = self.state.config.save() {
                                self.state.config.libraries.folder = previous;
                                window.local_mods_folder_err = Some(error.to_string());
                            }
                        }
                    }
                    Err(error) => window.local_mods_folder_err = Some(error.to_string()),
                }
            }
            if try_save {
                if let Err(e) = is_drg_pak(&window.drg_pak_path).context("Selected pak path is not valid") {
                    window.drg_pak_path_err = Some(e.to_string());
                } else {
                    self.state.config.drg_pak_path = Some(PathBuf::from(
                        self.settings_window.take().unwrap().drg_pak_path,
                    ));
                    self.state.config.save().unwrap();
                }
            } else if !open {
                self.settings_window = None;
            }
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


fn sort_mods(
    config: SortingConfig,
) -> impl Fn((&ModOrGroup, Option<&ModInfo>), (&ModOrGroup, Option<&ModInfo>)) -> Ordering {
    move |(a, info_a), (b, info_b)| {
        // Keep shared groups together and their members in manual order.
        match (a, b) {
            (ModOrGroup::Group { group_name: x, .. }, ModOrGroup::Group { group_name: y, .. }) => return x.cmp(y),
            (ModOrGroup::Group { .. }, _) => return Ordering::Less,
            (_, ModOrGroup::Group { .. }) => return Ordering::Greater,
            _ => {}
        }

        let ModOrGroup::Individual(mc_a) = a else {
            debug!("Item is not Individual \n{:?}", a);
            return Ordering::Equal;
        };
        let ModOrGroup::Individual(mc_b) = b else {
            debug!("Item is not Individual \n{:?}", b);
            return Ordering::Equal;
        };

    fn map_cmp<V, M, F>(a: &V, b: &V, map: F) -> Ordering
        where
            M: Ord,
            F: Fn(&V) -> M,
        {
            map(a).cmp(&map(b))
        }

        let name_order = map_cmp(&(mc_a, info_a), &(mc_b, info_b), |(mc, info)| {
            (info.map(|i| i.name.to_lowercase()), &mc.spec.url)
        });
        let provider_order = map_cmp(&info_a, &info_b, |info| info.map(|i| i.provider));
        let approval_order = map_cmp(&info_a, &info_b, |info| {
            info.and_then(|i| i.modio_tags.as_ref())
                .map(|t| t.approval_status)
        });
        let required_order = map_cmp(&info_a, &info_b, |info| {
            info.and_then(|i| i.modio_tags.as_ref())
                .map(|t| std::cmp::Reverse(t.required_status))
        });

        if config.sort_category == SortBy::LastUpdated {
            let ts_a = info_a.and_then(|i| i.last_updated);
            let ts_b = info_b.and_then(|i| i.last_updated);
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
            SortBy::Enabled => mc_b.enabled.cmp(&mc_a.enabled),
            SortBy::Name => name_order,
            SortBy::Priority => mc_a.priority.cmp(&mc_b.priority),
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

struct WindowSettings {
    drg_pak_path: String,
    drg_pak_path_err: Option<String>,
    local_mods_folder: String,
    local_mods_folder_err: Option<String>,
}

impl WindowSettings {
    fn new(state: &State) -> Self {
        let path = state
            .config
            .drg_pak_path
            .as_ref()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();
        let folder = state
            .config
            .libraries
            .folder
            .as_ref()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();
        Self {
            drg_pak_path: path,
            drg_pak_path_err: None,
            local_mods_folder: folder,
            local_mods_folder_err: None,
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
        while let Ok(msg) = self.rx.try_recv() {
            msg.handle(self);
        }

        let idle = self.integrate_rid.is_none()
            && self.update_rid.is_none()
            && self.resolve_mod_rid.is_none()
            && self.lint_rid.is_none()
            && !self.confirm_update_mods_window
            && self.pending_delete.is_none();
        self.library.toolbar(ctx, &mut self.state, &mut self.collections, &mut self.plugins, idle);
        if idle {
            self.plugins.show(ctx, &self.state);
        }
        if self.state.config.libraries.rogue_core {
            self.library.rogue_panel(ctx, &mut self.state);
            return;
        }
        if idle && self.integrate_rid.is_none() && self.update_rid.is_none() {
            // Dropped archives are imported as local mods by the library toolbar; other
            // dropped paths keep the existing resolve flow (unpacked mods, folders).
            let other_drops = ctx.input(|i| {
                i.raw
                    .dropped_files
                    .iter()
                    .filter_map(|f| f.path.as_ref())
                    .filter(|p| !library::is_archive(p))
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
            });
            if !other_drops.is_empty() {
                self.resolve_mod = other_drops.join("\n");
                message::ResolveMods::send(self, ctx, self.parse_mods(), false);
            }
        }
        if idle {
            self.collections.show(ctx, &mut self.state);
        }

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

        let modio_ids = self
            .detailed_mod_info_windows
            .keys()
            .copied()
            .collect::<Vec<_>>();

        for modio_id in modio_ids {
            self.show_detailed_mod_info(ctx, modio_id);
        }

        egui::TopBottomPanel::bottom("bottom_panel").show(ctx, |ui| {
            ui.with_layout(egui::Layout::right_to_left(Align::TOP), |ui| {
                ui.add_enabled_ui(
                    self.integrate_rid.is_none()
                        && self.update_rid.is_none()
                        && self.lint_rid.is_none()
                        && self.detailed_mod_info_windows.is_empty()
                        && self.fetch_mod_details_rid.is_empty()
                        && !self.confirm_update_mods_window
                        && self.state.config.drg_pak_path.is_some(),
                    |ui| {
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

                        ui.add_enabled_ui(self.state.config.drg_pak_path.is_some(), |ui| {
                            let pending_enabled_updates = self.enabled_pending_update_mods().len();
                            let (button_label, hover_text) = if pending_enabled_updates > 0 {
                                (
                                    format!("Update mods ({pending_enabled_updates})"),
                                    "Review pending mod updates, install the DLL hook, and regenerate mod bundle",
                                )
                            } else {
                                (
                                    "Apply changes".to_string(),
                                    "Install the DLL hook inside the game folder and regenerate mod bundle",
                                )
                            };
                            let mut button = ui.button(button_label).on_hover_text(hover_text);
                            if self.state.config.drg_pak_path.is_none() {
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

                        ui.add_enabled_ui(self.state.config.drg_pak_path.is_some(), |ui| {
                            let mut button = ui
                                .button("Uninstall hook and mods")
                                .on_hover_text("Remove the DLL hook and mod bundle from the game folder");
                            if self.state.config.drg_pak_path.is_none() {
                                button = button
                                    .on_disabled_hover_text("Game not found. Configure it in the settings menu.");
                            }
                            if button.clicked() {
                                self.last_action = None;
                                if let Some(pak_path) = &self.state.config.drg_pak_path {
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

                                    debug!("uninstalling mods: pak_path = {}", pak_path.display());
                                    self.last_action = Some(match uninstall(pak_path, mods) {
                                        Ok(()) => LastAction::success(
                                            "DLL hook and mods removed".to_string(),
                                        ),
                                        Err(e) => LastAction::failure(format!(
                                            "Failed to uninstall mods: {e}"
                                        )),
                                    })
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
                    if ui.button("Cancel").clicked() {
                        self.integrate_rid.take().unwrap().handle.abort();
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
                    self.settings_window = Some(WindowSettings::new(&self.state));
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
                        let msg = match &last_action.status {
                            LastActionStatus::Success(msg) => {
                                ui.label(
                                    egui::RichText::new(" STATUS ")
                                        .color(Color32::BLACK)
                                        .background_color(Color32::LIGHT_GREEN),
                                );
                                msg
                            }
                            LastActionStatus::Failure(msg) => {
                                ui.label(
                                    egui::RichText::new(" STATUS ")
                                        .color(Color32::BLACK)
                                        .background_color(Color32::LIGHT_RED),
                                );
                                msg
                            }
                        };

                        ui.ctx().request_repaint(); // for continuously updating time
                        ui.label(format!("({}): {}", last_action.timeago(), msg));
                    }
                });
            });
        });
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.set_enabled(
                self.integrate_rid.is_none()
                    && self.update_rid.is_none()
                    && self.lint_rid.is_none()
                    && !self.confirm_update_mods_window,
            );
            // profile selection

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
                // TODO find better icon, flesh out multiple-view usage, fix GUI locking
                /*
                if ui
                    .button("pop out")
                    .on_hover_text_at_pointer("Pop out")
                    .clicked()
                {
                    self.open_profiles.insert(mod_data.active_profile.clone());
                }
                */
            };

            let active_profile = self.state.mod_data.active_profile.clone();
            let active_mods = {
                let mut count = 0;
                self.state.mod_data.for_each_enabled_mod(&active_profile, |_| {
                    count += 1;
                });
                count
            };
            let mut total_mods = 0;
            self.state.mod_data.for_each_mod(&active_profile, |_| total_mods += 1);

            if named_combobox::ui(
                ui,
                "profile",
                self.state.mod_data.deref_mut().deref_mut(),
                Some(buttons),
                Some((active_mods, total_mods)),
                self.state.config.confirm_deletion,
            ) {
                self.pending_delete = None;
                self.state.mod_data.save().unwrap();
            }

            ui.separator();

            ui.with_layout(egui::Layout::right_to_left(Align::TOP), |ui| {
                if self.resolve_mod_rid.is_some() {
                    ui.spinner();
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

            let profile = self.state.mod_data.active_profile.clone();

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

                ui.add_space(16.);
                // TODO: actually implement mod groups.
                let search_string = &mut self.search_string;
                let lower = search_string.to_lowercase();
                let any_matches = search_string.is_empty()
                    || self.state.mod_data.any_mod(&profile, |mc, _| {
                        let info = self.state.store.get_mod_info(&mc.spec);
                        self.tag_filter.matches(info.as_ref())
                            && info
                                .map(|i| i.name.to_lowercase().contains(&lower))
                                .unwrap_or(false)
                    });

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
            ui.add_space(4.);

            self.ui_profile(ui, &profile);

            // must access memory outside of input lock to prevent deadlock
            let is_anything_focused = ctx.memory(|m| m.focused().is_some());
            ctx.input(|i| {
                for e in &i.events {
                    match e {
                        egui::Event::Paste(s) => {
                            if self.integrate_rid.is_none()
                                && self.update_rid.is_none()
                                && self.lint_rid.is_none()
                                && !is_anything_focused
                            {
                                self.resolve_mod = s.trim().to_string();
                                message::ResolveMods::send(self, ctx, self.parse_mods(), false);
                            }
                        }
                        egui::Event::Text(text) => {
                            if !is_anything_focused {
                                self.search_string = text.to_string();
                                self.scroll_to_match = true;
                                self.focus_search = true;
                            }
                        }
                        egui::Event::Key { key, modifiers, pressed, .. } => {
                            if key == &egui::Key::Q && *pressed && modifiers.ctrl {
                                std::process::exit(0);
                            }
                        }
                        _ => {}
                    }
                }
            });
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
    fn groups_sort_without_mixing_member_indices() {
        let entry = ModOrGroup::Group {group_name: "Tools".into(), enabled: true};
        let (item,info) = mk_mod("A", "a.pak", None);
        let cmp = sort_mods(SortingConfig::default());
        assert_eq!(cmp((&entry,None),(&item,info.as_ref())), Ordering::Less);
        assert_eq!(cmp((&item,info.as_ref()),(&entry,None)), Ordering::Greater);
        assert_eq!(cmp((&entry,None),(&entry,None)), Ordering::Equal);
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
}
