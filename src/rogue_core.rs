use std::collections::HashSet;
use std::io::{BufReader, BufWriter, Cursor, ErrorKind, Read, Seek, Write};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use fs_err as fs;
use mint_lib::RcInstallation;
use serde::{Deserialize, Serialize};
use zip::ZipArchive;

use crate::asset_registry::validate_rogue_core_cooked_asset_registry;
use crate::integrate::{IntegrationErr, IntegrationErrKind};
use crate::providers::ModInfo;
use crate::state::installation_state::InstallGate;
use crate::ue4ss::{self, Ue4ssModPayload};

const RC_STATE_FILE: &str = "mint_rc_state.json";
const AUDIO_PAK_INFIX: &str = "_audio_";
const AUDIO_PAK_SUFFIX: &str = "_P.pak";

#[derive(Debug, Default, Serialize, Deserialize)]
struct ManagedRcState {
    audio_paks: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct RcIntegrateOptions {
    pub rc_zip_path: PathBuf,
    pub ue4ss_zip_path: PathBuf,
    pub commit_gate: Option<InstallGate>,
}

pub fn is_rogue_core_pak<P: AsRef<Path>>(path: P) -> Result<()> {
    let file = fs::File::open(path.as_ref())?;
    let mut reader = BufReader::new(file);
    let pak = crate::pak_builder().reader(&mut reader)?;
    let ar = pak
        .get("RogueCore/AssetRegistry.bin", &mut reader)
        .context("missing RogueCore/AssetRegistry.bin in pak")?;
    validate_rogue_core_cooked_asset_registry(&ar)?;
    Ok(())
}

pub fn sanitize_audio_mod_name(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = s.trim_matches('_');
    if trimmed.is_empty() {
        "mod".to_string()
    } else {
        trimmed.to_string()
    }
}

pub fn audio_pak_filename(game_pak_stem: &str, mod_name: &str) -> String {
    format!(
        "{game_pak_stem}{AUDIO_PAK_INFIX}{}{AUDIO_PAK_SUFFIX}",
        sanitize_audio_mod_name(mod_name)
    )
}

pub fn is_audio_only_pak(files: &[String]) -> bool {
    if files.is_empty() {
        return false;
    }
    let mut saw_audio = false;
    for path in files {
        let lower = path.replace('\\', "/").to_ascii_lowercase();
        if lower.ends_with("initspacerig.uasset")
            || lower.ends_with("initcave.uasset")
            || lower.ends_with("assetregistry.bin")
            || lower.ends_with(".ushaderbytecode")
            || lower.ends_with(".umap")
        {
            return false;
        }
        if lower.ends_with(".bnk")
            || lower.ends_with(".wem")
            || lower.ends_with(".ogg")
            || lower.ends_with(".wav")
            || lower.contains("/audio/")
            || lower.contains("/wwiseaudio/")
        {
            saw_audio = true;
        } else {
            return false;
        }
    }
    saw_audio
}

fn load_rc_state(paks_dir: &Path) -> ManagedRcState {
    fs::read(paks_dir.join(RC_STATE_FILE))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save_rc_state(paks_dir: &Path, state: &ManagedRcState) -> Result<()> {
    fs::write(
        paks_dir.join(RC_STATE_FILE),
        serde_json::to_vec_pretty(state)?,
    )?;
    Ok(())
}

fn write_atomic(dir: &Path, file_name: &str, data: &[u8]) -> Result<PathBuf> {
    fs::create_dir_all(dir)?;
    let target = dir.join(file_name);
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(data)?;
    tmp.as_file().sync_all()?;
    tmp.persist(&target)?;
    Ok(target)
}

fn collect_unpacked_content(
    base: &Path,
    dir: &Path,
    out: &mut Vec<(String, PathBuf)>,
) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let ft = entry.file_type()?;
        if ft.is_symlink() {
            continue;
        }
        let path = entry.path();
        if ft.is_dir() {
            collect_unpacked_content(base, &path, out)?;
        } else {
            let rel = path
                .strip_prefix(base)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            out.push((format!("RogueCore/Content/{rel}"), path));
        }
    }
    Ok(())
}

fn map_rc_entry_path(mount_point: &str, entry: &str) -> Result<String> {
    let joined = Path::new(mount_point).join(entry);
    let stripped = joined
        .strip_prefix("../../../")
        .map(Path::to_path_buf)
        .unwrap_or_else(|_| {
            let s = entry.replace('\\', "/");
            PathBuf::from(s.trim_start_matches("../").trim_start_matches('/'))
        });
    let norm = stripped.to_string_lossy().replace('\\', "/");
    if norm.is_empty() {
        bail!("invalid empty pak entry path from {entry}");
    }
    Ok(norm)
}

pub fn integrate_rogue_core<P: AsRef<Path>>(
    path_pak: P,
    mods: Vec<(ModInfo, PathBuf)>,
    options: RcIntegrateOptions,
) -> Result<(), IntegrationErr> {
    let err_generic = |mod_ctxt: Option<ModInfo>, e: anyhow::Error| IntegrationErr {
        mod_ctxt,
        kind: IntegrationErrKind::Generic(e),
    };

    let installation =
        RcInstallation::from_pak_path(&path_pak).map_err(|e| err_generic(None, e))?;
    is_rogue_core_pak(&path_pak).map_err(|e| err_generic(None, e))?;

    let paks_dir = installation.paks_path();
    fs::create_dir_all(&paks_dir).map_err(|e| err_generic(None, e.into()))?;
    let mod_pak_target = installation.mod_pak();
    let game_pak_stem = path_pak
        .as_ref()
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("RogueCore-Windows");

    let temp_pak = tempfile::NamedTempFile::new_in(&paks_dir)
        .map_err(|e| err_generic(None, e.into()))?;
    let mut mod_pak = crate::pak_builder()
        .compression([repak::Compression::Zlib])
        .writer(
            BufWriter::new(
                temp_pak
                    .as_file()
                    .try_clone()
                    .map_err(|e| err_generic(None, e.into()))?,
            ),
            repak::Version::V11,
            "../../../".to_string(),
            None,
        );

    let mut added_paths: HashSet<String> = HashSet::new();
    let mut audio_paks_written: Vec<String> = Vec::new();
    let mut ue4ss_payloads: Vec<Ue4ssModPayload> = Vec::new();

    for (mod_info, path) in &mods {
        if let Some(payload) = ue4ss::inspect_mod_for_ue4ss(&mod_info.name, path)
            .map_err(|e| err_generic(Some(mod_info.clone()), e))?
        {
            ue4ss_payloads.push(payload);
        }

        if path.is_dir() {
            let content_dir = if path.join("Content").is_dir() {
                Some(path.join("Content"))
            } else if path.join("content").is_dir() {
                Some(path.join("content"))
            } else {
                None
            };
            if let Some(cd) = content_dir {
                let mut entries = Vec::new();
                collect_unpacked_content(&cd, &cd, &mut entries)
                    .map_err(|e| err_generic(Some(mod_info.clone()), e))?;
                entries.sort_by(|a, b| a.0.cmp(&b.0));
                for (pak_rel, full_path) in entries {
                    let lower = pak_rel.to_ascii_lowercase();
                    if added_paths.contains(&lower)
                        || lower.ends_with("assetregistry.bin")
                        || lower.ends_with(".ushaderbytecode")
                    {
                        continue;
                    }
                    let data = fs::read(&full_path)
                        .map_err(|e| err_generic(Some(mod_info.clone()), e.into()))?;
                    mod_pak
                        .write_file(&pak_rel, &data)
                        .map_err(|e| IntegrationErr {
                            mod_ctxt: Some(mod_info.clone()),
                            kind: IntegrationErrKind::Repak(e),
                        })?;
                    added_paths.insert(lower);
                }
            }

            let pak_dir = path.join("pak");
            if pak_dir.is_dir() {
                let mut paks: Vec<PathBuf> = fs::read_dir(&pak_dir)
                    .map_err(|e| err_generic(Some(mod_info.clone()), e.into()))?
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| {
                        p.is_file()
                            && p.extension()
                                .and_then(|e| e.to_str())
                                .is_some_and(|e| e.eq_ignore_ascii_case("pak"))
                    })
                    .collect();
                paks.sort();
                for p in paks {
                    let bytes = fs::read(&p)
                        .map_err(|e| err_generic(Some(mod_info.clone()), e.into()))?;
                    merge_single_rc_pak(
                        &mod_info.name,
                        game_pak_stem,
                        &paks_dir,
                        &bytes,
                        &mut mod_pak,
                        &mut added_paths,
                        &mut audio_paks_written,
                    )
                    .map_err(|e| err_generic(Some(mod_info.clone()), e))?;
                }
            }
            continue;
        }

        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        if ext == "dll" || ext == "lua" {
            continue;
        }

        let raw_bytes = fs::read(path).map_err(|e| err_generic(Some(mod_info.clone()), e.into()))?;
        if let Ok(mut archive) = ZipArchive::new(Cursor::new(&raw_bytes)) {
            let mut pak_indices = Vec::new();
            for i in 0..archive.len() {
                let entry = archive
                    .by_index(i)
                    .map_err(|e| err_generic(Some(mod_info.clone()), e.into()))?;
                if entry.is_file()
                    && entry
                        .enclosed_name()
                        .and_then(|p| p.extension().map(|x| x.to_string_lossy().to_ascii_lowercase()))
                        .as_deref()
                        == Some("pak")
                {
                    pak_indices.push(i);
                }
            }
            for idx in pak_indices {
                let mut entry = archive
                    .by_index(idx)
                    .map_err(|e| err_generic(Some(mod_info.clone()), e.into()))?;
                let mut pak_bytes = Vec::new();
                entry
                    .read_to_end(&mut pak_bytes)
                    .map_err(|e| err_generic(Some(mod_info.clone()), e.into()))?;
                merge_single_rc_pak(
                    &mod_info.name,
                    game_pak_stem,
                    &paks_dir,
                    &pak_bytes,
                    &mut mod_pak,
                    &mut added_paths,
                    &mut audio_paks_written,
                )
                .map_err(|e| err_generic(Some(mod_info.clone()), e))?;
            }
        } else {
            merge_single_rc_pak(
                &mod_info.name,
                game_pak_stem,
                &paks_dir,
                &raw_bytes,
                &mut mod_pak,
                &mut added_paths,
                &mut audio_paks_written,
            )
            .map_err(|e| err_generic(Some(mod_info.clone()), e))?;
        }
    }

    // Inject RC.zip Paks/** -> RogueCore/Content/**
    inject_rc_zip(&options.rc_zip_path, &mut mod_pak, &mut added_paths)
        .map_err(|e| err_generic(None, e))?;

    let mut writer = mod_pak.write_index().map_err(|e| IntegrationErr {
        mod_ctxt: None,
        kind: IntegrationErrKind::Repak(e),
    })?;
    writer.flush().map_err(|e| err_generic(None, e.into()))?;
    drop(writer);
    temp_pak
        .as_file()
        .sync_all()
        .map_err(|e| err_generic(None, e.into()))?;

    if let Some(gate) = &options.commit_gate {
        gate.enter_commit_phase();
    }
    temp_pak
        .persist(&mod_pak_target)
        .map_err(|e| err_generic(None, anyhow::anyhow!("failed to persist {}: {}", mod_pak_target.display(), e.error)))?;

    let prev = load_rc_state(&paks_dir);
    let active_audio: HashSet<String> = audio_paks_written.iter().cloned().collect();
    for old_audio in prev.audio_paks {
        if !active_audio.contains(&old_audio) {
            let _ = fs::remove_file(paks_dir.join(old_audio));
        }
    }
    save_rc_state(
        &paks_dir,
        &ManagedRcState {
            audio_paks: audio_paks_written,
        },
    )
    .map_err(|e| err_generic(None, e))?;

    ue4ss::sync_rogue_core_ue4ss(
        &installation.binaries_directory(),
        &options.ue4ss_zip_path,
        &ue4ss_payloads,
    )
    .map_err(|e| err_generic(None, e))?;

    Ok(())
}

fn merge_single_rc_pak<W: Write + Seek>(
    mod_name: &str,
    game_pak_stem: &str,
    paks_dir: &Path,
    pak_bytes: &[u8],
    bundle: &mut repak::PakWriter<W>,
    added_paths: &mut HashSet<String>,
    audio_paks_written: &mut Vec<String>,
) -> Result<()> {
    let mut cursor = Cursor::new(pak_bytes);
    let pak = crate::pak_builder()
        .reader(&mut cursor)
        .with_context(|| format!("failed to parse Rogue Core pak for `{mod_name}`"))?;
    let files = pak.files();
    if is_audio_only_pak(&files) {
        let filename = audio_pak_filename(game_pak_stem, mod_name);
        write_atomic(paks_dir, &filename, pak_bytes)?;
        if !audio_paks_written.contains(&filename) {
            audio_paks_written.push(filename);
        }
        return Ok(());
    }

    let mount = pak.mount_point().to_string();
    for entry in files {
        let norm = map_rc_entry_path(&mount, &entry)?;
        let lower = norm.to_ascii_lowercase();
        if added_paths.contains(&lower)
            || lower.ends_with("assetregistry.bin")
            || lower.ends_with(".ushaderbytecode")
        {
            continue;
        }
        let data = pak.get(&entry, &mut cursor)?;
        bundle.write_file(&norm, &data)?;
        added_paths.insert(lower);
    }
    Ok(())
}

fn inject_rc_zip<W: Write + Seek>(
    rc_zip_path: &Path,
    bundle: &mut repak::PakWriter<W>,
    added_paths: &mut HashSet<String>,
) -> Result<()> {
    let file = fs::File::open(rc_zip_path)
        .with_context(|| format!("failed to open RC.zip at {}", rc_zip_path.display()))?;
    let mut archive = ZipArchive::new(file)
        .with_context(|| format!("invalid RC.zip at {}", rc_zip_path.display()))?;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        if entry.is_dir() {
            continue;
        }
        let raw_name = entry.name().replace('\\', "/");
        if raw_name.contains("__MACOSX") || raw_name.contains(".DS_Store") {
            continue;
        }
        let Some(suffix) = raw_name.strip_prefix("Paks/") else {
            continue;
        };
        if suffix.is_empty() {
            continue;
        }
        let key = format!("RogueCore/Content/{suffix}");
        let lower = key.to_ascii_lowercase();
        if added_paths.contains(&lower) {
            continue;
        }
        let mut data = Vec::new();
        entry.read_to_end(&mut data)?;
        bundle.write_file(&key, &data)?;
        added_paths.insert(lower);
    }
    Ok(())
}

pub fn uninstall_rogue_core<P: AsRef<Path>>(path_pak: P) -> Result<()> {
    let installation = RcInstallation::from_pak_path(path_pak)?;
    let mod_pak = installation.mod_pak();
    match fs::remove_file(&mod_pak) {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("failed to remove {}", mod_pak.display())),
    }

    let paks_dir = installation.paks_path();
    let prev = load_rc_state(&paks_dir);
    for audio in prev.audio_paks {
        let _ = fs::remove_file(paks_dir.join(audio));
    }
    let _ = fs::remove_file(paks_dir.join(RC_STATE_FILE));
    ue4ss::cleanup_managed_ue4ss(&installation.binaries_directory())?;
    Ok(())
}
