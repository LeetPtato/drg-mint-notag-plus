use std::collections::BTreeSet;
use std::io::BufWriter;
use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use fs_err as fs;
use tracing::{debug, info};
use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::filter;

use mint::mod_lints::{run_lints, LintId};
use mint::providers::ProviderFactory;
use mint::{gui::gui, providers::ModSpecification, state::State};
use mint::{
    resolve_ordered_with_provider_init, resolve_unordered_and_integrate_with_provider_init, Dirs,
};

#[derive(clap::ValueEnum, Clone, Copy, Debug)]
enum CliGameMode {
    Drg,
    #[value(alias = "rc")]
    RogueCore,
}

impl From<CliGameMode> for mint_lib::GameMode {
    fn from(value: CliGameMode) -> Self {
        match value {
            CliGameMode::Drg => Self::Drg,
            CliGameMode::RogueCore => Self::RogueCore,
        }
    }
}

/// Command line integration tool.
#[derive(Parser, Debug)]
struct ActionIntegrate {
    /// Path to FSD-WindowsNoEditor.pak (FSD-WinGDK.pak for Microsoft Store version) or
    /// RogueCore-Windows.pak. Only necessary if it cannot be found automatically.
    #[arg(short, long)]
    fsd_pak: Option<PathBuf>,

    /// Target game mode (defaults to active_game in config.json).
    #[arg(long, value_enum)]
    game: Option<CliGameMode>,

    /// Update mods. By default all mods and metadata are cached offline so this is necessary to
    /// check for updates.
    #[arg(short, long)]
    update: bool,

    /// Paths of mods to integrate
    ///
    /// Can be a file path or URL to a .pak, .zip, .dll, or .lua file or a URL to a mod on https://mod.io/g/drg
    /// Examples:
    ///     ./local/path/test-mod.pak
    ///     https://mod.io/g/drg/m/custom-difficulty
    ///     https://example.org/some-online-mod-repository/public-mod.zip
    #[arg(short, long, num_args=0.., verbatim_doc_comment)]
    mods: Vec<String>,
}

/// Integrate a profile
#[derive(Parser, Debug)]
struct ActionIntegrateProfile {
    /// Path to FSD-WindowsNoEditor.pak (FSD-WinGDK.pak for Microsoft Store version) or
    /// RogueCore-Windows.pak. Only necessary if it cannot be found automatically.
    #[arg(short, long)]
    fsd_pak: Option<PathBuf>,

    /// Target game mode (defaults to active_game in config.json).
    #[arg(long, value_enum)]
    game: Option<CliGameMode>,

    /// Update mods. By default all mods and metadata are cached offline so this is necessary to
    /// check for updates.
    #[arg(short, long)]
    update: bool,

    /// Profile to integrate.
    profile: String,
}

/// Uninstall mods and managed loaders
#[derive(Parser, Debug)]
struct ActionUninstall {
    #[arg(short, long)]
    fsd_pak: Option<PathBuf>,

    #[arg(long, value_enum)]
    game: Option<CliGameMode>,
}

/// Launch via steam
#[derive(Parser, Debug)]
struct ActionLaunch {
    args: Vec<String>,
}

/// Lint the mod bundle that would be created for a profile.
#[derive(Parser, Debug)]
struct ActionLint {
    /// Path to FSD-WindowsNoEditor.pak (FSD-WinGDK.pak for Microsoft Store version) located
    /// inside the "Deep Rock Galactic" installation directory under FSD/Content/Paks. Only
    /// necessary if it cannot be found automatically.
    #[arg(short, long)]
    fsd_pak: Option<PathBuf>,

    /// Profile to lint.
    profile: String,
}

#[derive(Subcommand, Debug)]
enum Action {
    Integrate(ActionIntegrate),
    Profile(ActionIntegrateProfile),
    Uninstall(ActionUninstall),
    Launch(ActionLaunch),
    Lint(ActionLint),
}

#[derive(Parser, Debug)]
#[command(author, version)]
struct Args {
    #[command(subcommand)]
    action: Option<Action>,

    /// Location to store configs and data
    #[arg(long)]
    appdata: Option<PathBuf>,
}

fn main() -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        // Try to enable ANSI code support on Windows 10 for console. If it fails, then whatever
        // *shrugs*.
        let _res = ansi_term::enable_ansi_support();
    }

    let args = Args::parse();

    let dirs = args
        .appdata
        .as_ref()
        .map(Dirs::from_path)
        .unwrap_or_else(Dirs::default_xdg)?;

    std::env::set_var("RUST_BACKTRACE", "1");
    let _guard = setup_logging(&dirs)?;
    debug!("logging setup complete");

    info!("config dir = {}", dirs.config_dir.display());
    info!("cache dir = {}", dirs.cache_dir.display());
    info!("data dir = {}", dirs.data_dir.display());

    let rt = tokio::runtime::Runtime::new().expect("Unable to create Runtime");
    debug!("tokio runtime created");
    let _enter = rt.enter();

    debug!(?args);

    match args.action {
        Some(Action::Integrate(action)) => rt.block_on(async {
            action_integrate(dirs, action).await?;
            Ok(())
        }),
        Some(Action::Profile(action)) => rt.block_on(async {
            action_integrate_profile(dirs, action).await?;
            Ok(())
        }),
        Some(Action::Uninstall(action)) => rt.block_on(async {
            action_uninstall(dirs, action).await?;
            Ok(())
        }),
        Some(Action::Launch(action)) => {
            std::thread::spawn(move || {
                rt.block_on(std::future::pending::<()>());
            });
            gui(dirs, Some(action.args))?;
            Ok(())
        }
        Some(Action::Lint(action)) => rt.block_on(async {
            action_lint(dirs, action).await?;
            Ok(())
        }),
        None => {
            std::thread::spawn(move || {
                rt.block_on(std::future::pending::<()>());
            });
            gui(dirs, None)?;
            Ok(())
        }
    }
}

fn setup_logging(dirs: &Dirs) -> Result<WorkerGuard> {
    use tracing::metadata::LevelFilter;
    use tracing::Level;
    use tracing_subscriber::prelude::*;
    use tracing_subscriber::{
        field::RecordFields,
        fmt::{
            self,
            format::{Pretty, Writer},
            FormatFields,
        },
        EnvFilter,
    };

    /// Workaround for <https://github.com/tokio-rs/tracing/issues/1817>.
    struct NewType(Pretty);

    impl<'writer> FormatFields<'writer> for NewType {
        fn format_fields<R: RecordFields>(
            &self,
            writer: Writer<'writer>,
            fields: R,
        ) -> core::fmt::Result {
            self.0.format_fields(writer, fields)
        }
    }

    let log_path = dirs.data_dir.join("mint.log");
    let f = fs::File::create(&log_path)?;
    let writer = BufWriter::new(f);
    let (log_file_appender, guard) = tracing_appender::non_blocking(writer);
    let debug_file_log = fmt::layer()
        .with_writer(log_file_appender)
        .fmt_fields(NewType(Pretty::default()))
        .with_ansi(false)
        .with_filter(filter::Targets::new().with_target("mint", Level::DEBUG));
    let stderr_log = fmt::layer()
        .with_writer(std::io::stderr)
        .compact()
        .with_level(true)
        .with_target(true)
        .without_time()
        .with_filter(
            EnvFilter::builder()
                .with_default_directive(LevelFilter::INFO.into())
                .from_env_lossy(),
        );
    let subscriber = tracing_subscriber::registry()
        .with(stderr_log)
        .with(debug_file_log);

    tracing::subscriber::set_global_default(subscriber)?;

    debug!("tracing subscriber setup");
    info!("writing logs to {:?}", log_path.display());

    Ok(guard)
}

#[tracing::instrument(skip(state))]
fn init_provider(state: &mut State, url: String, factory: &ProviderFactory) -> Result<()> {
    info!("initializing provider for {:?}", url);

    let params = state
        .config
        .provider_parameters
        .entry(factory.id.to_owned())
        .or_default();
    for p in factory.parameters {
        if !params.contains_key(p.name) {
            // this blocks but since we're calling it on the main thread it'll be fine
            let value =
                dialoguer::Password::with_theme(&dialoguer::theme::ColorfulTheme::default())
                    .with_prompt(p.description)
                    .interact()
                    .unwrap();
            params.insert(p.id.to_owned(), value);
        }
    }
    state.store.add_provider(factory, params)
}

fn get_pak_path(state: &State, game: mint_lib::GameMode, arg: &Option<PathBuf>) -> Result<PathBuf> {
    match game {
        mint_lib::GameMode::Drg => arg
            .as_ref()
            .or_else(|| state.config.drg_pak_path.as_ref())
            .cloned()
            .context("Could not find DRG pak file, please specify manually with the --fsd-pak flag"),
        mint_lib::GameMode::RogueCore => arg
            .as_ref()
            .or_else(|| state.config.rogue_core_pak_path.as_ref())
            .cloned()
            .context("Could not find Rogue Core pak file, please specify manually with the --fsd-pak flag"),
    }
}

async fn run_cli_integrate(
    state: &mut State,
    game: mint_lib::GameMode,
    game_pak_path: PathBuf,
    mod_specs: &[ModSpecification],
    update: bool,
) -> Result<()> {
    match game {
        mint_lib::GameMode::Drg => {
            let resolved = resolve_ordered_with_provider_init(state, mod_specs, init_provider).await?;
            let infos = state.store.resolve_mods(mod_specs, update).await?;
            let mod_pairs: Vec<_> = mod_specs
                .iter()
                .zip(resolved.clone())
                .map(|(spec, path)| (infos[spec].clone(), path))
                .collect();
            let needs_ue4ss = state.config.ue4ss_enabled
                && mod_pairs
                    .iter()
                    .any(|(info, p)| mint::ue4ss::inspect_mod_for_ue4ss(&info.name, p).ok().flatten().is_some());
            let ue4ss_zip_path = if needs_ue4ss {
                Some(
                    mint::runtime_assets::ensure_runtime_asset(
                        mint::runtime_assets::RuntimeAssetKind::Ue4sslZip,
                        &state.dirs.cache_dir,
                        state.config.ue4ss_zip_override.as_deref(),
                    )
                    .await?,
                )
            } else {
                None
            };
            let bitfix_scripts: Vec<_> = state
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
                .collect();
            mint::integrate::integrate_with_options(
                game_pak_path,
                mod_pairs,
                mint::integrate::IntegrateOptions {
                    enable_modded_tag: state.config.enable_modded_tag,
                    ue4ss_enabled: state.config.ue4ss_enabled,
                    ue4ss_zip_path,
                    bitfix_enabled: state.config.bitfix_enabled,
                    bitfix_scripts,
                    commit_gate: None,
                },
            )
            .map_err(|e| anyhow::anyhow!("DRG integration failed: {:?}", e.kind))?;
        }
        mint_lib::GameMode::RogueCore => {
            let resolved = resolve_ordered_with_provider_init(state, mod_specs, init_provider).await?;
            let infos = state.store.resolve_mods(mod_specs, update).await?;
            let mod_pairs: Vec<_> = mod_specs
                .iter()
                .zip(resolved)
                .map(|(spec, path)| (infos[spec].clone(), path))
                .collect();
            let rc_zip_path = mint::runtime_assets::ensure_runtime_asset(
                mint::runtime_assets::RuntimeAssetKind::RcZip,
                &state.dirs.cache_dir,
                state.config.rc_zip_override.as_deref(),
            )
            .await?;
            let ue4ss_zip_path = mint::runtime_assets::ensure_runtime_asset(
                mint::runtime_assets::RuntimeAssetKind::Ue4sslZip,
                &state.dirs.cache_dir,
                state.config.ue4ss_zip_override.as_deref(),
            )
            .await?;
            mint::rogue_core::integrate_rogue_core(
                game_pak_path,
                mod_pairs,
                mint::rogue_core::RcIntegrateOptions {
                    rc_zip_path,
                    ue4ss_zip_path,
                    commit_gate: None,
                },
            )
            .map_err(|e| anyhow::anyhow!("Rogue Core integration failed: {:?}", e.kind))?;
        }
    }
    Ok(())
}

async fn action_integrate(dirs: Dirs, action: ActionIntegrate) -> Result<()> {
    let mut state = State::init(dirs)?;
    let game = action.game.map(Into::into).unwrap_or_else(|| state.active_game());
    let game_pak_path = get_pak_path(&state, game, &action.fsd_pak)?;
    debug!(?game, ?game_pak_path);

    let mod_specs = action
        .mods
        .into_iter()
        .map(ModSpecification::new)
        .collect::<Vec<_>>();

    if game == mint_lib::GameMode::Drg && !state.config.ue4ss_enabled && !state.config.bitfix_enabled {
        resolve_unordered_and_integrate_with_provider_init(
            game_pak_path,
            &mut state,
            &mod_specs,
            action.update,
            init_provider,
        )
        .await
    } else {
        run_cli_integrate(&mut state, game, game_pak_path, &mod_specs, action.update).await
    }
}

async fn action_integrate_profile(dirs: Dirs, action: ActionIntegrateProfile) -> Result<()> {
    let mut state = State::init(dirs)?;
    let game = action.game.map(Into::into).unwrap_or_else(|| state.active_game());
    let game_pak_path = get_pak_path(&state, game, &action.fsd_pak)?;
    debug!(?game, ?game_pak_path);

    let mods = state
        .mod_data_for(game)
        .ordered_enabled_mods(&action.profile)
        .into_iter()
        .map(|mc| mc.spec)
        .collect::<Vec<_>>();

    run_cli_integrate(&mut state, game, game_pak_path, &mods, action.update).await?;
    if action.profile == state.mod_data_for(game).active_profile {
        let _ = mint::state::installation_state::save_applied_snapshot(&state, game);
    }
    Ok(())
}

async fn action_uninstall(dirs: Dirs, action: ActionUninstall) -> Result<()> {
    let state = State::init(dirs)?;
    let game = action.game.map(Into::into).unwrap_or_else(|| state.active_game());
    let game_pak_path = get_pak_path(&state, game, &action.fsd_pak)?;
    match game {
        mint_lib::GameMode::Drg => {
            let mut modio_ids = std::collections::HashSet::new();
            let active = state.mod_data.active_profile.clone();
            state.mod_data.for_each_enabled_mod(&active, |mc| {
                if let Some(id) = state.store.get_mod_info(&mc.spec).and_then(|i| i.modio_id) {
                    modio_ids.insert(id);
                }
            });
            mint::integrate::uninstall(game_pak_path, modio_ids)?;
        }
        mint_lib::GameMode::RogueCore => {
            mint::rogue_core::uninstall_rogue_core(game_pak_path)?;
        }
    }
    let _ = mint::state::installation_state::save_uninstalled_snapshot(&state, game);
    Ok(())
}

async fn action_lint(dirs: Dirs, action: ActionLint) -> Result<()> {
    let mut state = State::init(dirs)?;
    let game_pak_path = get_pak_path(&state, mint_lib::GameMode::Drg, &action.fsd_pak)?;
    debug!(?game_pak_path);

    let mut mod_configs = Vec::new();
    state.mod_data.for_each_mod(&action.profile, |mc| {
        mod_configs.push(mc.clone());
    });
    mod_configs.sort_by_key(|mc| -mc.priority);
    let mods = mod_configs.into_iter().map(|mc| mc.spec).collect::<Vec<_>>();

    let mod_paths = resolve_ordered_with_provider_init(&mut state, &mods, init_provider).await?;

    let report = tokio::task::spawn_blocking(move || {
        run_lints(
            &BTreeSet::from([
                LintId::ARCHIVE_WITH_ONLY_NON_PAK_FILES,
                LintId::ASSET_REGISTRY_BIN,
                LintId::CONFLICTING,
                LintId::EMPTY_ARCHIVE,
                LintId::OUTDATED_PAK_VERSION,
                LintId::SHADER_FILES,
                LintId::ARCHIVE_WITH_MULTIPLE_PAKS,
                LintId::NON_ASSET_FILES,
                LintId::SPLIT_ASSET_PAIRS,
            ]),
            mods.into_iter().zip(mod_paths).collect(),
            Some(game_pak_path),
        )
    })
    .await??;
    println!("{:#?}", report);
    Ok(())
}
