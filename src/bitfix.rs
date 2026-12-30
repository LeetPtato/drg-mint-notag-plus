use std::collections::BTreeSet;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use fs_err as fs;
use mint_lib::{DRGInstallation, DRGInstallationType};
use sha2::{Digest, Sha256};

use crate::providers::ModSpecification;
use crate::state::{ModConfig, ModData_v0_2_0 as ModData};

pub const BITFIX_DLL: &[u8] = include_bytes!("../assets/bitfix/bitfix.dll");
const MANAGED_SCRIPTS_FILE: &str = "mint_installed.txt";

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub fn bitfix_dll_sha256() -> String {
    sha256_hex(BITFIX_DLL)
}

pub fn is_lua_script(path: &Path) -> bool {
    path.is_file()
        && path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("lua"))
}

pub fn bitfix_storage_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("bitfix-scripts")
}

pub fn import_lua_script(src: &Path, data_dir: &Path) -> Result<PathBuf> {
    if !is_lua_script(src) {
        bail!("not a .lua Bitfix script: {}", src.display());
    }
    let storage = bitfix_storage_dir(data_dir);
    fs::create_dir_all(&storage)?;
    let bytes = fs::read(src)?;
    let hash = sha256_hex(&bytes);
    let orig_name = src
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("script.lua");
    let dest = storage.join(format!("{}_{}", &hash[..12], orig_name));
    if !dest.exists() {
        let mut tmp = tempfile::NamedTempFile::new_in(&storage)?;
        tmp.write_all(&bytes)?;
        tmp.as_file().sync_all()?;
        tmp.persist(&dest)?;
    }
    Ok(dest)
}

fn read_managed_scripts(bitfix_dir: &Path) -> BTreeSet<String> {
    let path = bitfix_dir.join(MANAGED_SCRIPTS_FILE);
    fs::read_to_string(path)
        .ok()
        .map(|s| {
            s.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn write_managed_scripts(bitfix_dir: &Path, scripts: &BTreeSet<String>) -> Result<()> {
    fs::create_dir_all(bitfix_dir)?;
    let content = if scripts.is_empty() {
        String::new()
    } else {
        scripts.iter().cloned().collect::<Vec<_>>().join("\n") + "\n"
    };
    fs::write(bitfix_dir.join(MANAGED_SCRIPTS_FILE), content)?;
    Ok(())
}

pub fn discover_external_bitfix_scripts(
    installation: &DRGInstallation,
    mod_data: &mut ModData,
) -> usize {
    if installation.installation_type != DRGInstallationType::Steam {
        return 0;
    }
    let bitfix_dir = installation.binaries_directory().join("bitfix");
    if !bitfix_dir.is_dir() {
        return 0;
    }
    let managed = read_managed_scripts(&bitfix_dir);
    let existing_urls: BTreeSet<String> = mod_data
        .bitfix_scripts
        .iter()
        .map(|m| m.spec.url.to_ascii_lowercase())
        .collect();
    let mut added = 0usize;
    if let Ok(entries) = fs::read_dir(&bitfix_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if !is_lua_script(&p) {
                continue;
            }
            let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if managed.contains(name) {
                continue;
            }
            let url = p.to_string_lossy().to_string();
            if existing_urls.contains(&url.to_ascii_lowercase()) {
                continue;
            }
            mod_data
                .bitfix_scripts
                .push(ModConfig::new(ModSpecification::new(url), false));
            added += 1;
        }
    }
    added
}

fn is_our_bitfix_dll(path: &Path) -> bool {
    fs::read(path)
        .map(|bytes| bytes == BITFIX_DLL)
        .unwrap_or(false)
}

fn sanitize_script_filename(name: &str) -> String {
    let base = Path::new(name)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(name);
    let mut cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_control()
                || std::path::is_separator(c)
                || matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|')
            {
                '_'
            } else {
                c
            }
        })
        .collect();
    if !cleaned.to_ascii_lowercase().ends_with(".lua") {
        cleaned.push_str(".lua");
    }
    cleaned
}

pub fn sync_drg_bitfix(
    installation: &DRGInstallation,
    bitfix_enabled: bool,
    scripts: &[(String, PathBuf)],
) -> Result<()> {
    // WinGDK/Xbox uses d3d9.dll for Mint's own hook DLL, so Bitfix only runs on Steam DRG.
    if installation.installation_type != DRGInstallationType::Steam {
        return Ok(());
    }

    let bin_dir = installation.binaries_directory();
    let d3d9_path = bin_dir.join("d3d9.dll");
    let disabled_path = bin_dir.join("d3d9.dll.disabled");
    let bitfix_dir = bin_dir.join("bitfix");

    if d3d9_path.is_file() && !is_our_bitfix_dll(&d3d9_path) {
        if bitfix_enabled {
            bail!(
                "Existing foreign d3d9.dll detected in {}; refusing to overwrite",
                bin_dir.display()
            );
        }
        return Ok(());
    }

    if !bitfix_enabled {
        if d3d9_path.is_file() && is_our_bitfix_dll(&d3d9_path) {
            if disabled_path.exists() {
                let _ = fs::remove_file(&disabled_path);
            }
            fs::rename(&d3d9_path, &disabled_path)?;
        }
        if bitfix_dir.is_dir() {
            for old in read_managed_scripts(&bitfix_dir) {
                let _ = fs::remove_file(bitfix_dir.join(old));
            }
            let _ = fs::remove_file(bitfix_dir.join(MANAGED_SCRIPTS_FILE));
        }
        return Ok(());
    }

    fs::create_dir_all(&bitfix_dir)?;
    if !d3d9_path.is_file() {
        if disabled_path.is_file() && is_our_bitfix_dll(&disabled_path) {
            fs::rename(&disabled_path, &d3d9_path)?;
        } else {
            let mut tmp = tempfile::NamedTempFile::new_in(&bin_dir)?;
            tmp.write_all(BITFIX_DLL)?;
            tmp.as_file().sync_all()?;
            tmp.persist(&d3d9_path)
                .with_context(|| format!("failed to install Bitfix at {}", d3d9_path.display()))?;
        }
    }

    let prev_managed = read_managed_scripts(&bitfix_dir);
    let mut new_managed = BTreeSet::new();
    for (name, src_path) in scripts {
        if !src_path.is_file() {
            continue;
        }
        let filename = sanitize_script_filename(name);
        let dst = bitfix_dir.join(&filename);
        let bytes = fs::read(src_path)?;
        let needs_write = fs::read(&dst).ok().as_deref() != Some(bytes.as_slice());
        if needs_write {
            fs::write(&dst, bytes)?;
        }
        new_managed.insert(filename);
    }

    for stale in prev_managed.difference(&new_managed) {
        let _ = fs::remove_file(bitfix_dir.join(stale));
    }
    write_managed_scripts(&bitfix_dir, &new_managed)?;
    Ok(())
}

pub fn uninstall_drg_bitfix(installation: &DRGInstallation) -> Result<()> {
    if installation.installation_type != DRGInstallationType::Steam {
        return Ok(());
    }
    let bin_dir = installation.binaries_directory();
    let d3d9_path = bin_dir.join("d3d9.dll");
    let disabled_path = bin_dir.join("d3d9.dll.disabled");
    let bitfix_dir = bin_dir.join("bitfix");

    if d3d9_path.is_file() && is_our_bitfix_dll(&d3d9_path) {
        let _ = fs::remove_file(&d3d9_path);
    }
    if disabled_path.is_file() && is_our_bitfix_dll(&disabled_path) {
        let _ = fs::remove_file(&disabled_path);
    }
    if bitfix_dir.is_dir() {
        for old in read_managed_scripts(&bitfix_dir) {
            let _ = fs::remove_file(bitfix_dir.join(old));
        }
        let _ = fs::remove_file(bitfix_dir.join(MANAGED_SCRIPTS_FILE));
        let _ = fs::remove_dir(&bitfix_dir);
    }
    Ok(())
}
