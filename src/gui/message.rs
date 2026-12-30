use std::collections::BTreeSet;
use std::ops::DerefMut;
use std::panic::AssertUnwindSafe;
use std::time::SystemTime;
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::Arc,
};

use anyhow::{Context, Result};
use eframe::egui;
use futures::FutureExt;
use tokio::{
    sync::mpsc::{self, Sender},
    task::JoinHandle,
};
use tracing::{error, info};

fn panic_payload_message(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic payload".to_string()
    }
}

use crate::error::IntegrationError;
use crate::gui::LastAction;
use crate::integrate::{IntegrateOptions, IntegrationErr, IntegrationErrKind};
use crate::mod_lints::{LintId, LintReport};
use crate::providers::{FetchProgress, ModInfo, ModResolution, ModSpecification, ModStore};
use crate::rogue_core::RcIntegrateOptions;
use crate::runtime_assets::{self, RuntimeAssetKind};
use crate::state::installation_state::{self, InstallGate};
use crate::state::{new_id, ModConfig, ModData_v0_2_0 as ModData, ModOrGroup};
use mint_lib::GameMode;

use super::{
    request_counter::{RequestCounter, RequestID},
    App, GitHubRelease, SpecFetchProgress, WindowProviderParameters,
};

#[derive(Debug)]
pub struct MessageHandle<S> {
    pub rid: RequestID,
    pub handle: JoinHandle<()>,
    pub state: S,
}

#[derive(Debug)]
pub enum Message {
    ResolveMods(ResolveMods),
    Integrate(Integrate),
    FetchModProgress(FetchModProgress),
    UpdateCache(UpdateCache),
    CheckUpdates(CheckUpdates),
    LintMods(LintMods),
    FetchModDetails(FetchModDetails),
}

impl Message {
    pub fn handle(self, app: &mut App) {
        match self {
            Self::ResolveMods(msg) => msg.receive(app),
            Self::Integrate(msg) => msg.receive(app),
            Self::FetchModProgress(msg) => msg.receive(app),
            Self::UpdateCache(msg) => msg.receive(app),
            Self::CheckUpdates(msg) => msg.receive(app),
            Self::LintMods(msg) => msg.receive(app),
            Self::FetchModDetails(msg) => msg.receive(app),
        }
    }
}

#[derive(Debug)]
pub struct ResolveMods {
    rid: RequestID,
    game: GameMode,
    target_group: Option<String>,
    specs: Vec<ModSpecification>,
    result: Result<HashMap<ModSpecification, ModInfo>>,
    is_dependency: bool,
}

impl ResolveMods {
    pub fn send(
        app: &mut App,
        ctx: &egui::Context,
        specs: Vec<ModSpecification>,
        is_dependency: bool,
    ) {
        Self::send_into_group(app, ctx, specs, is_dependency, None);
    }

    pub fn send_into_group(
        app: &mut App,
        ctx: &egui::Context,
        specs: Vec<ModSpecification>,
        is_dependency: bool,
        target_group: Option<String>,
    ) {
        let rid = app.request_counter.next();
        let store = app.state.store.clone();
        let tx = app.tx.clone();
        let ctx = ctx.clone();
        let game = app.state.active_game();
        let handle = tokio::spawn(async move {
            let result = match AssertUnwindSafe(store.resolve_mods(&specs, false))
                .catch_unwind()
                .await
            {
                Ok(res) => res,
                Err(payload) => {
                    let msg = panic_payload_message(payload);
                    error!("mod resolution task panicked: {msg}");
                    Err(anyhow::anyhow!("Mod resolution panicked: {msg}"))
                }
            };
            tx.send(Message::ResolveMods(Self {
                rid,
                game,
                target_group,
                specs,
                result,
                is_dependency,
            }))
            .await
            .ok();
            ctx.request_repaint();
        });
        app.last_action = None;
        app.resolve_mod_rid = Some(MessageHandle {
            rid,
            handle,
            state: (),
        });
    }

    fn receive(self, app: &mut App) {
        if Some(self.rid) == app.resolve_mod_rid.as_ref().map(|r| r.rid) {
            match self.result {
                Ok(resolved_mods) => {
                    app.record_undo_snapshot_for(self.game);
                    let primary_mods = self
                        .specs
                        .into_iter()
                        .collect::<HashSet<ModSpecification>>();
                    let mod_data = app.state.mod_data_for_mut(self.game);
                    for (resolved_spec, info) in resolved_mods {
                        let is_dep = self.is_dependency || !primary_mods.contains(&resolved_spec);
                        let add = if is_dep {
                            let active_profile = mod_data.active_profile.clone();
                            !mod_data.any_mod_mut(
                                &active_profile,
                                |mc, mod_group_enabled| {
                                    if mc.spec.satisfies_dependency(&resolved_spec) {
                                        mc.enabled = true;
                                        if let Some(mod_group_enabled) = mod_group_enabled {
                                            *mod_group_enabled = true;
                                        }
                                        true
                                    } else {
                                        false
                                    }
                                },
                            )
                        } else {
                            true
                        };

                        if add {
                            if self.game == GameMode::Drg
                                && crate::bitfix::is_lua_script(std::path::Path::new(&info.spec.url))
                            {
                                let url = info.spec.url.clone();
                                if !mod_data.bitfix_scripts.iter().any(|s| s.spec.url == url) {
                                    mod_data
                                        .bitfix_scripts
                                        .push(ModConfig::new(info.spec.clone(), false));
                                }
                                continue;
                            }
                            let new_mc = ModConfig {
                                id: new_id(),
                                member_id: self.target_group.as_ref().map(|_| new_id()),
                                spec: info.spec.clone(),
                                required: info.suggested_require,
                                enabled: true,
                                priority: 0,
                            };
                            let ModData {
                                active_profile,
                                profiles,
                                groups,
                                ..
                            } = mod_data.deref_mut().deref_mut();
                            if let Some(group_name) = &self.target_group {
                                if let Some(group) = groups.get_mut(group_name) {
                                    group.mods.push(new_mc);
                                    continue;
                                }
                            }
                            profiles
                                .get_mut(active_profile)
                                .unwrap()
                                .mods
                                .insert(0, ModOrGroup::Individual(new_mc));
                        }
                    }
                    app.resolve_mod.clear();
                    let _ = mod_data.save();
                    app.state.store.clear_local_caches();
                    app.installation_tracker.mark_dirty();
                    app.last_action = Some(LastAction::success(
                        "Mods successfully resolved".to_string(),
                    ));
                }
                Err(e) => match e.downcast::<IntegrationError>() {
                    Ok(IntegrationError::NoProvider { url: _, factory }) => {
                        app.window_provider_parameters =
                            Some(WindowProviderParameters::new(factory, &app.state));
                        app.last_action = Some(LastAction::failure("No provider".to_string()));
                    }
                    Ok(IntegrationError::ModioTokenExpired) => {
                        app.open_modio_token_prompt();
                        app.last_action = Some(LastAction::failure(
                            "mod.io token expired (11005) — please enter a fresh token".to_string(),
                        ));
                    }
                    Err(e) => {
                        error!("{:#?}\n{}", e, e.backtrace());
                        app.last_action = Some(LastAction::failure(e.to_string()));
                    }
                },
            }
            app.resolve_mod_rid = None;
        }
    }
}

#[derive(Debug)]
pub struct Integrate {
    rid: RequestID,
    game: GameMode,
    result: Result<(), IntegrationErr>,
}

impl Integrate {
    #[allow(clippy::too_many_arguments)]
    pub fn send(
        rc: &mut RequestCounter,
        game: GameMode,
        store: Arc<ModStore>,
        cache_dir: PathBuf,
        mods: Vec<ModSpecification>,
        game_pak: PathBuf,
        enable_modded_tag: bool,
        ue4ss_enabled: bool,
        ue4ss_zip_override: Option<PathBuf>,
        rc_zip_override: Option<PathBuf>,
        bitfix_enabled: bool,
        bitfix_scripts: Vec<(String, PathBuf)>,
        commit_gate: InstallGate,
        tx: Sender<Message>,
        ctx: egui::Context,
    ) -> MessageHandle<HashMap<ModSpecification, SpecFetchProgress>> {
        let rid = rc.next();
        MessageHandle {
            rid,
            handle: tokio::task::spawn(async move {
                let res = match AssertUnwindSafe(integrate_async(
                    game,
                    store,
                    cache_dir,
                    ctx.clone(),
                    mods,
                    game_pak,
                    enable_modded_tag,
                    ue4ss_enabled,
                    ue4ss_zip_override,
                    rc_zip_override,
                    bitfix_enabled,
                    bitfix_scripts,
                    commit_gate,
                    rid,
                    tx.clone(),
                ))
                .catch_unwind()
                .await
                {
                    Ok(res) => res,
                    Err(payload) => {
                        let msg = panic_payload_message(payload);
                        error!("integration task panicked: {msg}");
                        Err(IntegrationErr {
                            mod_ctxt: None,
                            kind: IntegrationErrKind::Generic(anyhow::anyhow!(
                                "Integration failed due to an internal panic: {msg}"
                            )),
                        })
                    }
                };
                tx.send(Message::Integrate(Integrate {
                    rid,
                    game,
                    result: res,
                }))
                .await
                .ok();
                ctx.request_repaint();
            }),
            state: Default::default(),
        }
    }
    fn receive(self, app: &mut App) {
        if Some(self.rid) == app.integrate_rid.as_ref().map(|r| r.rid) {
            app.install_gate = None;
            match self.result {
                Ok(()) => {
                    info!("integration complete ({:?})", self.game);
                    if let Err(e) = installation_state::save_applied_snapshot(&app.state, self.game) {
                        error!("failed to save installation state: {e:#}");
                    }
                    app.installation_tracker.mark_dirty();
                    let msg = match self.game {
                        GameMode::Drg => "DRG hook and mod bundle installed",
                        GameMode::RogueCore => "Rogue Core mod bundle & UE4SS installed",
                    };
                    app.last_action = Some(LastAction::success(msg.to_string()));
                }
                Err(IntegrationErr { mod_ctxt, kind }) => match kind {
                    IntegrationErrKind::Generic(e) => match e.downcast::<IntegrationError>() {
                        Ok(IntegrationError::NoProvider { url: _, factory }) => {
                            app.window_provider_parameters =
                                Some(WindowProviderParameters::new(factory, &app.state));
                            app.last_action = Some(LastAction::failure("No provider".to_string()));
                        }
                        Ok(IntegrationError::ModioTokenExpired) => {
                            app.open_modio_token_prompt();
                            app.last_action = Some(LastAction::failure(
                                "mod.io token expired (11005) — please enter a fresh token"
                                    .to_string(),
                            ));
                        }
                        Err(e) => {
                            match mod_ctxt {
                                Some(mod_ctxt) => error!("error encountered during integration while working with mod `{:?}`\n{:#?}\n{}", mod_ctxt, e, e.backtrace()),
                                None => error!("{:#?}\n{}", e, e.backtrace()),
                            };
                            app.last_action = Some(LastAction::failure(format!("{e:#}")));
                        }
                    },
                    IntegrationErrKind::Repak(e) => {
                        match mod_ctxt {
                            Some(mod_ctxt) => error!("`repak` error encountered during integration while working with mod `{:?}`\n{:#?}", mod_ctxt, e),
                            None => error!("`repak` error encountered during integration: {:#?}", e),
                        };
                        #[cfg(feature = "oodle")]
                        let msg = if matches!(e, repak::Error::OodleFailed) {
                            crate::oodle::last_error().unwrap_or_else(|| e.to_string())
                        } else {
                            e.to_string()
                        };
                        #[cfg(not(feature = "oodle"))]
                        let msg = e.to_string();
                        app.last_action = Some(LastAction::failure(msg));
                    }
                    IntegrationErrKind::UnrealAsset(e) => {
                        match mod_ctxt {
                            Some(mod_ctxt) => error!("`unreal_asset` error encountered during integration while working with mod `{:?}`\n{:#?}", mod_ctxt, e),
                            None => error!("`unreal_asset` error encountered during integration: {:#?}", e),
                        };
                        app.last_action = Some(LastAction::failure(e.to_string()));
                    }
                },
            }
            app.state
                .store
                .retain_pending_updates(&mut app.pending_update_mods);
            app.integrate_rid = None;
            if let Some(launch_url) = app.pending_launch_after_apply.take() {
                if matches!(
                    app.last_action.as_ref().map(|a| &a.status),
                    Some(crate::gui::LastActionStatus::Success(_))
                ) {
                    let _ = opener::open(launch_url);
                }
            }
        }
    }
}

#[derive(Debug)]
pub struct FetchModProgress {
    rid: RequestID,
    spec: ModSpecification,
    progress: SpecFetchProgress,
}

impl FetchModProgress {
    fn receive(self, app: &mut App) {
        if let Some(MessageHandle { rid, state, .. }) = &mut app.integrate_rid {
            if *rid == self.rid {
                state.insert(self.spec, self.progress);
            }
        }
    }
}

#[derive(Debug)]
pub struct UpdateCache {
    rid: RequestID,
    result: Result<HashSet<u32>>,
}

impl UpdateCache {
    pub fn send(app: &mut App, ctx: &egui::Context) {
        let rid = app.request_counter.next();
        let tx = app.tx.clone();
        let store = app.state.store.clone();
        let strict = app.state.config.strict_cache_update;
        let ctx = ctx.clone();
        let handle = tokio::spawn(async move {
            let res = match AssertUnwindSafe(store.update_cache_with_options(strict))
                .catch_unwind()
                .await
            {
                Ok(res) => res,
                Err(payload) => {
                    let msg = panic_payload_message(payload);
                    error!("cache update task panicked: {msg}");
                    Err(anyhow::anyhow!("Cache update panicked: {msg}"))
                }
            };
            tx.send(Message::UpdateCache(UpdateCache { rid, result: res }))
                .await
                .ok();
            ctx.request_repaint();
        });
        app.last_action = None;
        app.update_rid = Some(MessageHandle {
            rid,
            handle,
            state: (),
        });
    }

    fn receive(self, app: &mut App) {
        if Some(self.rid) == app.update_rid.as_ref().map(|r| r.rid) {
            match self.result {
                Ok(pending_updates) => {
                    info!("cache update complete");
                    if app.state.config.archive_unused_on_update {
                        let urls = app.state.all_referenced_urls();
                        if let Ok(n) = app
                            .state
                            .store
                            .archive_unused_mods(&urls, &app.state.dirs.data_dir)
                        {
                            if n > 0 {
                                info!("archived {n} unused mod.io cache entries");
                            }
                        }
                    }
                    app.pending_update_mods = pending_updates;
                    app.installation_tracker.mark_dirty();
                    let count = app.count_active_profile_pending_updates();
                    let msg = match count {
                        0 => "Cache updated (no pending updates)".to_string(),
                        1 => "Cache updated (1 pending update)".to_string(),
                        _ => format!("Cache updated ({count} pending updates)"),
                    };
                    app.last_action = Some(LastAction::success(msg));
                }
                Err(e) => match e.downcast::<IntegrationError>() {
                    Ok(IntegrationError::NoProvider { url: _, factory }) => {
                        app.window_provider_parameters =
                            Some(WindowProviderParameters::new(factory, &app.state));
                        app.last_action = Some(LastAction::failure("No provider".to_string()));
                    }
                    Ok(IntegrationError::ModioTokenExpired) => {
                        app.open_modio_token_prompt();
                        app.last_action = Some(LastAction::failure(
                            "mod.io token expired (11005) — please enter a fresh token".to_string(),
                        ));
                    }
                    Err(e) => {
                        error!("{:#?}\n{}", e, e.backtrace());
                        app.last_action = Some(LastAction::failure(e.to_string()));
                    }
                },
            }
            app.update_rid = None;
        }
    }
}

#[derive(Debug)]
pub struct CheckUpdates {
    rid: RequestID,
    result: Result<GitHubRelease>,
}

impl CheckUpdates {
    pub fn send(app: &mut App, ctx: &egui::Context) {
        let rid = app.request_counter.next();
        let tx = app.tx.clone();
        let ctx = ctx.clone();

        async fn req() -> Result<GitHubRelease> {
            Ok(reqwest::Client::builder()
                .user_agent("LeetPtato/drg-mint-notag-plus")
                .build()?
                .get("https://api.github.com/repos/LeetPtato/drg-mint-notag-plus/releases/latest")
                .send()
                .await?
                .json::<GitHubRelease>()
                .await?)
        }

        let handle = tokio::spawn(async move {
            let result = match AssertUnwindSafe(req()).catch_unwind().await {
                Ok(res) => res,
                Err(payload) => {
                    let msg = panic_payload_message(payload);
                    error!("update check task panicked: {msg}");
                    Err(anyhow::anyhow!("Update check panicked: {msg}"))
                }
            };
            tx.send(Message::CheckUpdates(Self { rid, result }))
                .await
                .ok();
            ctx.request_repaint();
        });
        app.check_updates_rid = Some(MessageHandle {
            rid,
            handle,
            state: (),
        });
    }
    fn receive(self, app: &mut App) {
        if Some(self.rid) == app.check_updates_rid.as_ref().map(|r| r.rid) {
            app.check_updates_rid = None;
            if let Ok(release) = self.result {
                if let (Ok(version), Some(Ok(release_version))) = (
                    semver::Version::parse(env!("CARGO_PKG_VERSION")),
                    release
                        .tag_name
                        .strip_prefix('v')
                        .map(semver::Version::parse),
                ) {
                    if release_version > version {
                        app.available_update = Some(release);
                        app.show_update_time = Some(SystemTime::now());
                    }
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn integrate_async(
    game: GameMode,
    store: Arc<ModStore>,
    cache_dir: PathBuf,
    ctx: egui::Context,
    mod_specs: Vec<ModSpecification>,
    game_pak: PathBuf,
    enable_modded_tag: bool,
    ue4ss_enabled: bool,
    ue4ss_zip_override: Option<PathBuf>,
    rc_zip_override: Option<PathBuf>,
    bitfix_enabled: bool,
    bitfix_scripts: Vec<(String, PathBuf)>,
    commit_gate: InstallGate,
    rid: RequestID,
    message_tx: Sender<Message>,
) -> Result<(), IntegrationErr> {
    let update = false;

    let mods = store
        .resolve_mods(&mod_specs, update)
        .await
        .map_err(|e| IntegrationErr {
            mod_ctxt: None,
            kind: IntegrationErrKind::Generic(e),
        })?;

    let to_integrate = mod_specs
        .iter()
        .map(|u| mods[u].clone())
        .collect::<Vec<_>>();
    let res_map: HashMap<ModResolution, ModSpecification> = mods
        .iter()
        .map(|(spec, info)| (info.resolution.clone(), spec.clone()))
        .collect();
    let urls = to_integrate
        .iter()
        .map(|m| &m.resolution)
        .collect::<Vec<&ModResolution>>();

    let (tx, mut rx) = mpsc::channel::<FetchProgress>(10);

    tokio::spawn(async move {
        while let Some(progress) = rx.recv().await {
            if let Some(spec) = res_map.get(progress.resolution()) {
                let _ = message_tx
                    .send(Message::FetchModProgress(FetchModProgress {
                        rid,
                        spec: spec.clone(),
                        progress: progress.into(),
                    }))
                    .await;
                ctx.request_repaint();
            }
        }
    });

    let paths = store
        .fetch_mods_ordered(&urls, update, Some(tx))
        .await
        .map_err(|e| IntegrationErr {
            mod_ctxt: None,
            kind: IntegrationErrKind::Generic(e),
        })?;

    let mod_pairs: Vec<(ModInfo, PathBuf)> = to_integrate.into_iter().zip(paths).collect();

    match game {
        GameMode::Drg => {
            let needs_ue4ss = ue4ss_enabled
                && mod_pairs.iter().any(|(info, p)| {
                    crate::ue4ss::inspect_mod_for_ue4ss(&info.name, p)
                        .ok()
                        .flatten()
                        .is_some()
                });
            let ue4ss_zip_path = if needs_ue4ss {
                Some(
                    runtime_assets::ensure_runtime_asset(
                        RuntimeAssetKind::Ue4sslZip,
                        &cache_dir,
                        ue4ss_zip_override.as_deref(),
                    )
                    .await
                    .map_err(|e| IntegrationErr {
                        mod_ctxt: None,
                        kind: IntegrationErrKind::Generic(e),
                    })?,
                )
            } else {
                None
            };
            tokio::task::spawn_blocking(move || {
                crate::integrate::integrate_with_options(
                    game_pak,
                    mod_pairs,
                    IntegrateOptions {
                        enable_modded_tag,
                        ue4ss_enabled,
                        ue4ss_zip_path,
                        bitfix_enabled,
                        bitfix_scripts,
                        commit_gate: Some(commit_gate),
                    },
                )
            })
            .await
            .map_err(|e| IntegrationErr {
                mod_ctxt: None,
                kind: IntegrationErrKind::Generic(e.into()),
            })??;
        }
        GameMode::RogueCore => {
            let rc_zip_path = runtime_assets::ensure_runtime_asset(
                RuntimeAssetKind::RcZip,
                &cache_dir,
                rc_zip_override.as_deref(),
            )
            .await
            .map_err(|e| IntegrationErr {
                mod_ctxt: None,
                kind: IntegrationErrKind::Generic(e),
            })?;
            let ue4ss_zip_path = runtime_assets::ensure_runtime_asset(
                RuntimeAssetKind::Ue4sslZip,
                &cache_dir,
                ue4ss_zip_override.as_deref(),
            )
            .await
            .map_err(|e| IntegrationErr {
                mod_ctxt: None,
                kind: IntegrationErrKind::Generic(e),
            })?;
            tokio::task::spawn_blocking(move || {
                crate::rogue_core::integrate_rogue_core(
                    game_pak,
                    mod_pairs,
                    RcIntegrateOptions {
                        rc_zip_path,
                        ue4ss_zip_path,
                        commit_gate: Some(commit_gate),
                    },
                )
            })
            .await
            .map_err(|e| IntegrationErr {
                mod_ctxt: None,
                kind: IntegrationErrKind::Generic(e.into()),
            })??;
        }
    }

    Ok(())
}

#[derive(Debug)]
pub struct LintMods {
    rid: RequestID,
    result: Result<LintReport>,
}

impl LintMods {
    pub fn send(
        rc: &mut RequestCounter,
        store: Arc<ModStore>,
        mods: Vec<ModSpecification>,
        enabled_lints: BTreeSet<LintId>,
        game_pak_path: Option<PathBuf>,
        tx: Sender<Message>,
        ctx: egui::Context,
    ) -> MessageHandle<()> {
        let rid = rc.next();

        let handle = tokio::task::spawn(async move {
            let report_res = match AssertUnwindSafe(async {
                let paths_res =
                    resolve_async_ordered(store, ctx.clone(), mods.clone(), rid, tx.clone()).await;
                let mod_path_pairs_res =
                    paths_res.map(|paths| mods.into_iter().zip(paths).collect::<Vec<_>>());

                match mod_path_pairs_res {
                    Ok(pairs) => tokio::task::spawn_blocking(move || {
                        crate::mod_lints::run_lints(
                            &enabled_lints,
                            pairs.into_iter().collect(),
                            game_pak_path,
                        )
                    })
                    .await
                    .map_err(|e| anyhow::anyhow!("lint worker panicked: {e}"))
                    .and_then(|r| r),
                    Err(e) => Err(e),
                }
            })
            .catch_unwind()
            .await
            {
                Ok(res) => res,
                Err(payload) => {
                    let msg = panic_payload_message(payload);
                    error!("lint task panicked: {msg}");
                    Err(anyhow::anyhow!("Lint task panicked: {msg}"))
                }
            };

            tx.send(Message::LintMods(LintMods {
                rid,
                result: report_res,
            }))
            .await
            .ok();
            ctx.request_repaint();
        });

        MessageHandle {
            rid,
            handle,
            state: Default::default(),
        }
    }
    fn receive(self, app: &mut App) {
        if Some(self.rid) == app.lint_rid.as_ref().map(|r| r.rid) {
            match self.result {
                Ok(report) => {
                    info!("lint mod report complete");
                    app.lint_report = Some(report);
                    app.last_action =
                        Some(LastAction::success("Mod lint report complete".to_string()));
                }
                Err(e) => {
                    app.lint_report_window = None;
                    match e.downcast::<IntegrationError>() {
                        Ok(IntegrationError::NoProvider { url: _, factory }) => {
                            app.window_provider_parameters =
                                Some(WindowProviderParameters::new(factory, &app.state));
                            app.last_action = Some(LastAction::failure("No provider".to_string()));
                        }
                        Ok(IntegrationError::ModioTokenExpired) => {
                            app.open_modio_token_prompt();
                            app.last_action = Some(LastAction::failure(
                                "mod.io token expired (11005) — please enter a fresh token"
                                    .to_string(),
                            ));
                        }
                        Err(e) => {
                            error!("{:#?}\n{}", e, e.backtrace());
                            app.last_action = Some(LastAction::failure(e.to_string()));
                        }
                    }
                }
            }
            app.state
                .store
                .retain_pending_updates(&mut app.pending_update_mods);
            app.lint_rid = None;
        }
    }
}

async fn resolve_async_ordered(
    store: Arc<ModStore>,
    ctx: egui::Context,
    mod_specs: Vec<ModSpecification>,
    rid: RequestID,
    message_tx: Sender<Message>,
) -> Result<Vec<PathBuf>> {
    let update = false;

    let mods = store.resolve_mods(&mod_specs, update).await?;

    let to_integrate = mod_specs
        .iter()
        .map(|u| mods[u].clone())
        .collect::<Vec<_>>();
    let res_map: HashMap<ModResolution, ModSpecification> = mods
        .iter()
        .map(|(spec, info)| (info.resolution.clone(), spec.clone()))
        .collect();
    let urls = to_integrate
        .iter()
        .map(|m| &m.resolution)
        .collect::<Vec<&ModResolution>>();

    let (tx, mut rx) = mpsc::channel::<FetchProgress>(10);

    tokio::spawn(async move {
        while let Some(progress) = rx.recv().await {
            if let Some(spec) = res_map.get(progress.resolution()) {
                let _ = message_tx
                    .send(Message::FetchModProgress(FetchModProgress {
                        rid,
                        spec: spec.clone(),
                        progress: progress.into(),
                    }))
                    .await;
                ctx.request_repaint();
            }
        }
    });

    store.fetch_mods_ordered(&urls, update, Some(tx)).await
}

#[derive(Debug)]
pub struct FetchModDetails {
    rid: RequestID,
    modio_id: u32,
    result: Result<ModDetails>,
}

#[derive(Debug)]
pub struct ModDetails {
    pub r#mod: modio::mods::Mod,
    pub versions: Vec<modio::files::File>,
    pub thumbnail: Vec<u8>,
}

impl FetchModDetails {
    pub fn send(
        rc: &mut RequestCounter,
        ctx: &egui::Context,
        tx: Sender<Message>,
        oauth_token: &str,
        modio_id: u32,
    ) -> MessageHandle<()> {
        let rid = rc.next();
        let ctx = ctx.clone();
        let oauth_token = oauth_token.to_string();

        MessageHandle {
            rid,
            handle: tokio::task::spawn(async move {
                let result =
                    match AssertUnwindSafe(fetch_modio_mod_details(oauth_token, modio_id))
                        .catch_unwind()
                        .await
                    {
                        Ok(res) => res,
                        Err(payload) => {
                            let msg = panic_payload_message(payload);
                            error!("fetch mod details task panicked: {msg}");
                            Err(anyhow::anyhow!("Fetch mod details panicked: {msg}"))
                        }
                    };
                tx.send(Message::FetchModDetails(FetchModDetails {
                    rid,
                    result,
                    modio_id,
                }))
                .await
                .ok();
                ctx.request_repaint();
            }),
            state: (),
        }
    }

    fn receive(self, app: &mut App) {
        if let Some(req) = app.fetch_mod_details_rid.get(&self.modio_id)
            && req.rid == self.rid
        {
            match self.result {
                Ok(mod_details) => {
                    info!("fetch mod details successful");
                    app.mod_details.insert(mod_details.r#mod.id, mod_details);
                    app.last_action = Some(LastAction::success("Fetched mod details".to_string()));
                }
                Err(e) => {
                    error!("fetch mod details failed");
                    error!("{:#?}", e);
                    app.last_action = Some(LastAction::failure("Failed to fetch mod details".to_string()));
                }
            }
            app.fetch_mod_details_rid.remove(&self.modio_id);
        }
    }
}

async fn fetch_modio_mod_details(oauth_token: String, modio_id: u32) -> Result<ModDetails> {
    use crate::providers::modio::{LoggingMiddleware, MODIO_DRG_ID};
    use modio::{filter::prelude::*, Credentials, Modio};

    let credentials = Credentials::with_token("", oauth_token);
    let client = reqwest_middleware::ClientBuilder::new(reqwest::Client::new())
        .with::<LoggingMiddleware>(Default::default())
        .build();
    let modio = Modio::new(credentials, client.clone())?;

    let r#mod = modio
        .game(MODIO_DRG_ID)
        .mods()
        .search(Id::eq(modio_id))
        .first()
        .await?
        .with_context(|| format!("mod {modio_id} not found"))?;

    let mod_ref = modio.mod_(MODIO_DRG_ID, modio_id);
    let filter = with_limit(10).order_by(modio::user::filters::files::Version::desc());
    let versions = mod_ref.clone().files().search(filter).first_page().await?;

    let thumbnail = client
        .get(r#mod.logo.thumb_320x180.clone())
        .send()
        .await?
        .bytes()
        .await?
        .to_vec();

    Ok(ModDetails {
        r#mod,
        versions,
        thumbnail,
    })
}
