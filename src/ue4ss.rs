use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use fs_err as fs;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zip::ZipArchive;

const IMAGE_FILE_DLL: u16 = 0x2000;
const IMAGE_FILE_MACHINE_AMD64: u16 = 0x8664;
const MANAGED_STATE_FILE: &str = "mint_ue4ss_state.json";
const MANAGED_MODS_LIST: &str = "mint_installed.txt";

pub const DEFAULT_UE4SSL_SETTINGS_INI: &str = "\
[General]
EnableHotReloadSystem = 1
UseCache = 1
InvalidateCacheIfDLLDiffers = 1
SecondsToScanBeforeGivingUp = 30
bUseUObjectArrayCache = true
EnableSlowCppModUpdateGuard = true
SlowCppModUpdateThresholdMs = 4000

[EngineVersionOverride]
MajorVersion = -1
MinorVersion = -1

[Debug]
ConsoleEnabled = 0

[Threads]
SigScannerNumThreads = 8
SigScannerMultithreadingModuleSizeThreshold = 16777216

[Memory]
MaxMemoryUsageDuringAssetLoading = 80

[Hooks]
HookProcessInternal = 1
HookProcessLocalScriptFunction = 1
HookInitGameState = 1
HookCallFunctionByNameWithArguments = 1
HookBeginPlay = 1
HookLocalPlayerExec = 1
HookProcessEvent = 1
HookUFunctionBind = 1
FExecVTableOffsetInLocalPlayer = 0x28

[CrashDump]
EnableDumping = 1
FullMemoryDump = 0
";

#[derive(Debug, Clone)]
pub struct Ue4ssModPayload {
    pub mod_dir_name: String,
    pub dll_bytes: Option<Vec<u8>>,
    pub js_files: BTreeMap<String, Vec<u8>>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct ManagedUe4ssState {
    dwmapi_sha256: Option<String>,
    created_settings_ini: bool,
    installed_mod_dirs: Vec<String>,
    extracted_core_files: Vec<String>,
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub fn validate_pe_dll_bytes(bytes: &[u8]) -> Result<()> {
    if bytes.len() < 0x40 || &bytes[0..2] != b"MZ" {
        bail!("file is not a valid PE binary (missing MZ header)");
    }
    let e_lfanew = u32::from_le_bytes([bytes[0x3C], bytes[0x3D], bytes[0x3E], bytes[0x3F]]) as usize;
    let coff_end = e_lfanew
        .checked_add(24)
        .context("corrupt PE header offset")?;
    if coff_end > bytes.len() {
        bail!("truncated PE header");
    }
    if &bytes[e_lfanew..e_lfanew + 4] != b"PE\0\0" {
        bail!("invalid PE signature");
    }
    let machine = u16::from_le_bytes([bytes[e_lfanew + 4], bytes[e_lfanew + 5]]);
    let characteristics = u16::from_le_bytes([bytes[e_lfanew + 22], bytes[e_lfanew + 23]]);
    if machine != IMAGE_FILE_MACHINE_AMD64 {
        bail!("UE4SS native mod DLL must be x86_64 (machine 0x{machine:04x})");
    }
    if (characteristics & IMAGE_FILE_DLL) == 0 {
        bail!("PE file is not marked as a DLL (missing IMAGE_FILE_DLL flag)");
    }
    Ok(())
}

pub fn sanitize_mod_dir_name(input: &str) -> String {
    let mut trimmed = input.trim();
    for ext in [".zip", ".pak", ".dll"] {
        if let Some(split) = trimmed.len().checked_sub(ext.len()) {
            if split > 0
                && trimmed
                    .get(split..)
                    .is_some_and(|tail| tail.eq_ignore_ascii_case(ext))
            {
                if let Some(head) = trimmed.get(..split) {
                    trimmed = head;
                    break;
                }
            }
        }
    }
    let mut s: String = trimmed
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
    s = s
        .trim_matches(|c: char| c.is_whitespace() || c == '.')
        .to_string();
    if s.is_empty() {
        s = "mod".to_string();
    }
    if s.to_ascii_lowercase().starts_with("ue4ssl.") {
        s = format!("mod_{s}");
    }
    let base = s.split('.').next().unwrap_or(&s).to_ascii_uppercase();
    let is_reserved = matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || base
            .strip_prefix("COM")
            .and_then(|n| n.parse::<u8>().ok())
            .is_some_and(|n| (1..=9).contains(&n))
        || base
            .strip_prefix("LPT")
            .and_then(|n| n.parse::<u8>().ok())
            .is_some_and(|n| (1..=9).contains(&n));
    if is_reserved {
        format!("_{s}")
    } else {
        s
    }
}

fn is_framework_dll_name(norm_lower: &str) -> bool {
    let file_name = norm_lower.rsplit('/').next().unwrap_or(norm_lower);
    matches!(file_name, "dwmapi.dll" | "ue4ssl.dll" | "d3d9.dll")
}

pub fn zip_has_ue4ss_payload(path: &Path) -> bool {
    let Ok(file) = fs::File::open(path) else {
        return false;
    };
    let Ok(mut archive) = ZipArchive::new(file) else {
        return false;
    };
    for i in 0..archive.len() {
        let Ok(entry) = archive.by_index(i) else {
            continue;
        };
        if !entry.is_file() {
            continue;
        }
        let name = entry.name().replace('\\', "/").to_ascii_lowercase();
        if (name.ends_with(".dll") && !is_framework_dll_name(&name)) || name.ends_with("js/main.js")
        {
            return true;
        }
    }
    false
}

pub fn inspect_mod_for_ue4ss(mod_name: &str, path: &Path) -> Result<Option<Ue4ssModPayload>> {
    if !path.exists() {
        return Ok(None);
    }

    if path.is_dir() {
        let mut dll_bytes = None;
        let dll_dir = path.join("dll");
        if dll_dir.is_dir() {
            let main_dll = dll_dir.join("main.dll");
            let chosen = if main_dll.is_file() {
                Some(main_dll)
            } else {
                let mut dlls: Vec<PathBuf> = fs::read_dir(&dll_dir)?
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| {
                        p.is_file()
                            && p.extension()
                                .and_then(|e| e.to_str())
                                .is_some_and(|e| e.eq_ignore_ascii_case("dll"))
                    })
                    .collect();
                dlls.sort();
                dlls.into_iter().next()
            };
            if let Some(dll_path) = chosen {
                let bytes = fs::read(&dll_path)?;
                validate_pe_dll_bytes(&bytes)
                    .with_context(|| format!("invalid DLL in mod `{mod_name}` ({})", dll_path.display()))?;
                dll_bytes = Some(bytes);
            }
        }
        let mut js_files = BTreeMap::new();
        let js_dir = path.join("js");
        if js_dir.join("main.js").is_file() {
            collect_js_dir(&js_dir, &js_dir, &mut js_files)?;
        }
        if dll_bytes.is_none() && js_files.is_empty() {
            return Ok(None);
        }
        return Ok(Some(Ue4ssModPayload {
            mod_dir_name: sanitize_mod_dir_name(mod_name),
            dll_bytes,
            js_files,
        }));
    }

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if ext == "dll" {
        let bytes = fs::read(path)?;
        validate_pe_dll_bytes(&bytes)
            .with_context(|| format!("invalid DLL mod `{mod_name}` ({})", path.display()))?;
        return Ok(Some(Ue4ssModPayload {
            mod_dir_name: sanitize_mod_dir_name(mod_name),
            dll_bytes: Some(bytes),
            js_files: BTreeMap::new(),
        }));
    }

    let file = fs::File::open(path)?;
    let Ok(mut archive) = ZipArchive::new(file) else {
        return Ok(None);
    };

    let mut dll_candidates: Vec<(usize, String)> = Vec::new();
    let mut js_base: Option<String> = None;
    for i in 0..archive.len() {
        let entry = archive.by_index(i)?;
        if !entry.is_file() {
            continue;
        }
        let Some(enclosed) = entry.enclosed_name().map(Path::to_path_buf) else {
            continue;
        };
        let norm = enclosed.to_string_lossy().replace('\\', "/");
        let lower = norm.to_ascii_lowercase();
        if lower.ends_with(".dll") && !is_framework_dll_name(&lower) {
            dll_candidates.push((i, norm));
        } else if js_base.is_none() && lower.ends_with("js/main.js") {
            let pos = norm.len().saturating_sub("js/main.js".len());
            if let Some(head) = norm.get(..pos) {
                js_base = Some(head.to_string());
            }
        }
    }

    let selected_dll_idx = dll_candidates
        .iter()
        .find(|(_, n)| n.eq_ignore_ascii_case("dll/main.dll"))
        .or_else(|| {
            dll_candidates
                .iter()
                .find(|(_, n)| n.eq_ignore_ascii_case("main.dll"))
        })
        .or_else(|| {
            dll_candidates
                .iter()
                .find(|(_, n)| n.to_ascii_lowercase().ends_with("/dll/main.dll"))
        })
        .or_else(|| {
            dll_candidates
                .iter()
                .find(|(_, n)| n.to_ascii_lowercase().starts_with("dll/"))
        })
        .or_else(|| dll_candidates.first())
        .map(|(idx, _)| *idx);

    let dll_bytes = if let Some(idx) = selected_dll_idx {
        let mut entry = archive.by_index(idx)?;
        let mut bytes = Vec::new();
        entry.read_to_end(&mut bytes)?;
        validate_pe_dll_bytes(&bytes)
            .with_context(|| format!("invalid DLL inside mod `{mod_name}` ({})", entry.name()))?;
        Some(bytes)
    } else {
        None
    };

    let mut js_files = BTreeMap::new();
    if let Some(base) = js_base {
        let prefix = format!("{base}js/");
        let prefix_lower = prefix.to_ascii_lowercase();
        for i in 0..archive.len() {
            let mut entry = archive.by_index(i)?;
            if !entry.is_file() {
                continue;
            }
            let Some(enclosed) = entry.enclosed_name().map(Path::to_path_buf) else {
                continue;
            };
            let norm = enclosed.to_string_lossy().replace('\\', "/");
            if norm.to_ascii_lowercase().starts_with(&prefix_lower) {
                if let Some(rel) = norm.get(prefix.len()..).filter(|r| !r.is_empty()) {
                    let mut buf = Vec::new();
                    entry.read_to_end(&mut buf)?;
                    js_files.insert(rel.to_string(), buf);
                }
            }
        }
    }

    if dll_bytes.is_none() && js_files.is_empty() {
        return Ok(None);
    }

    Ok(Some(Ue4ssModPayload {
        mod_dir_name: sanitize_mod_dir_name(mod_name),
        dll_bytes,
        js_files,
    }))
}

fn collect_js_dir(root: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let ft = entry.file_type()?;
        if ft.is_symlink() {
            continue;
        }
        let path = entry.path();
        if ft.is_dir() {
            collect_js_dir(root, &path, out)?;
        } else {
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            out.insert(rel, fs::read(&path)?);
        }
    }
    Ok(())
}

fn load_managed_state(binaries_dir: &Path) -> ManagedUe4ssState {
    let path = binaries_dir.join("ue4ss").join(MANAGED_STATE_FILE);
    fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save_managed_state(binaries_dir: &Path, state: &ManagedUe4ssState) -> Result<()> {
    let ue4ss_dir = binaries_dir.join("ue4ss");
    let mods_dir = ue4ss_dir.join("mods");
    fs::create_dir_all(&mods_dir)?;
    let list_content = if state.installed_mod_dirs.is_empty() {
        String::new()
    } else {
        format!("{}\n", state.installed_mod_dirs.join("\n"))
    };
    fs::write(mods_dir.join(MANAGED_MODS_LIST), list_content)?;
    fs::write(
        ue4ss_dir.join(MANAGED_STATE_FILE),
        serde_json::to_vec_pretty(state)?,
    )?;
    Ok(())
}

fn read_managed_mod_dirs(binaries_dir: &Path) -> BTreeSet<String> {
    let mut dirs = BTreeSet::new();
    let txt_path = binaries_dir
        .join("ue4ss")
        .join("mods")
        .join(MANAGED_MODS_LIST);
    if let Ok(content) = fs::read_to_string(&txt_path) {
        for line in content.lines().map(str::trim).filter(|l| !l.is_empty()) {
            dirs.insert(line.to_string());
        }
    }
    let state = load_managed_state(binaries_dir);
    for d in state.installed_mod_dirs {
        dirs.insert(d);
    }
    dirs
}

fn extract_ue4ssl_core(
    binaries_dir: &Path,
    ue4ss_zip_path: &Path,
    prev_state: &mut ManagedUe4ssState,
) -> Result<()> {
    let file = fs::File::open(ue4ss_zip_path)
        .with_context(|| format!("failed to open UE4SSL.zip at {}", ue4ss_zip_path.display()))?;
    let mut archive = ZipArchive::new(file)
        .with_context(|| format!("invalid UE4SSL.zip at {}", ue4ss_zip_path.display()))?;

    let mut dwmapi_bytes: Option<Vec<u8>> = None;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        if entry.is_file()
            && entry
                .name()
                .replace('\\', "/")
                .eq_ignore_ascii_case("dwmapi.dll")
        {
            let mut buf = Vec::new();
            entry.read_to_end(&mut buf)?;
            dwmapi_bytes = Some(buf);
            break;
        }
    }

    let dwmapi_path = binaries_dir.join("dwmapi.dll");
    let new_dwmapi_hash = dwmapi_bytes.as_deref().map(sha256_hex);
    if dwmapi_path.is_file() {
        let existing_hash = sha256_hex(&fs::read(&dwmapi_path)?);
        let matches_new = new_dwmapi_hash.as_deref() == Some(existing_hash.as_str());
        let matches_prev = prev_state.dwmapi_sha256.as_deref() == Some(existing_hash.as_str());
        if !matches_new && !matches_prev {
            bail!(
                "Existing foreign dwmapi.dll detected in {}; refusing to overwrite",
                binaries_dir.display()
            );
        }
    }

    fs::create_dir_all(binaries_dir)?;
    let mut extracted = BTreeSet::new();
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let Some(enclosed) = entry.enclosed_name().map(Path::to_path_buf) else {
            continue;
        };
        let rel = enclosed.to_string_lossy().replace('\\', "/");
        if rel.is_empty() || rel.starts_with("__MACOSX") {
            continue;
        }
        let target = binaries_dir.join(&enclosed);
        if entry.is_dir() {
            fs::create_dir_all(&target)?;
            continue;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut buf = Vec::new();
        entry.read_to_end(&mut buf)?;
        let needs_write = match fs::read(&target) {
            Ok(existing) => existing != buf,
            Err(_) => true,
        };
        if needs_write {
            let mut tmp = tempfile::NamedTempFile::new_in(target.parent().unwrap_or(binaries_dir))?;
            tmp.write_all(&buf)?;
            tmp.as_file().sync_all()?;
            tmp.persist(&target)?;
        }
        if !rel.eq_ignore_ascii_case("dwmapi.dll") {
            extracted.insert(rel);
        }
    }

    prev_state.dwmapi_sha256 = new_dwmapi_hash;
    prev_state.extracted_core_files = extracted.into_iter().collect();
    fs::create_dir_all(binaries_dir.join("ue4ss").join("config"))?;
    fs::create_dir_all(binaries_dir.join("ue4ss").join("mods"))?;
    Ok(())
}

pub fn ensure_ini_entries(
    content: &str,
    required_sections: &[(&str, &[(&str, &str)])],
) -> Option<String> {
    let mut lines: Vec<String> = content.lines().map(str::to_string).collect();
    let mut changed = false;

    for &(section, entries) in required_sections {
        let bounds = lines
            .iter()
            .position(|l| parse_ini_section(l).is_some_and(|s| s.eq_ignore_ascii_case(section)))
            .map(|start| {
                let end = lines
                    .iter()
                    .enumerate()
                    .skip(start + 1)
                    .find_map(|(idx, l)| parse_ini_section(l).map(|_| idx))
                    .unwrap_or(lines.len());
                (start, end)
            });

        let Some((start, end)) = bounds else {
            if !lines.is_empty() && lines.last().is_some_and(|l| !l.trim().is_empty()) {
                lines.push(String::new());
            }
            lines.push(format!("[{section}]"));
            for &(key, value) in entries {
                lines.push(format!("{key} = {value}"));
            }
            changed = true;
            continue;
        };

        let mut missing = Vec::new();
        for &(key, value) in entries {
            let desired = format!("{key} = {value}");
            if let Some(rel_idx) = lines[start + 1..end]
                .iter()
                .position(|l| parse_ini_key(l).is_some_and(|k| k.eq_ignore_ascii_case(key)))
            {
                let line = &mut lines[start + 1 + rel_idx];
                if parse_ini_value(line) != Some(value) {
                    *line = desired;
                    changed = true;
                }
            } else {
                missing.push(desired);
            }
        }
        if !missing.is_empty() {
            let mut insert_at = end;
            while insert_at > start + 1 && lines[insert_at - 1].trim().is_empty() {
                insert_at -= 1;
            }
            lines.splice(insert_at..insert_at, missing);
            changed = true;
        }
    }

    if !changed {
        return None;
    }
    let mut updated = lines.join("\n");
    if !updated.is_empty() {
        updated.push('\n');
    }
    Some(updated)
}

fn parse_ini_section(line: &str) -> Option<&str> {
    line.trim()
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .map(str::trim)
}

fn parse_ini_key(line: &str) -> Option<&str> {
    let t = line.trim();
    if t.starts_with(';') || t.starts_with('#') {
        return None;
    }
    t.split_once('=').map(|(k, _)| k.trim())
}

fn parse_ini_value(line: &str) -> Option<&str> {
    let t = line.trim();
    if t.starts_with(';') || t.starts_with('#') {
        return None;
    }
    t.split_once('=').map(|(_, v)| v.trim())
}

fn write_settings_ini(
    binaries_dir: &Path,
    seed_from_root_ini: bool,
    required_sections: &[(&str, &[(&str, &str)])],
    state: &mut ManagedUe4ssState,
) -> Result<()> {
    let ue4ss_dir = binaries_dir.join("ue4ss");
    fs::create_dir_all(&ue4ss_dir)?;
    let settings_path = ue4ss_dir.join("UE4SS-settings.ini");
    let root_ini_path = binaries_dir.join("UE4SS-settings.ini");

    let (base_content, existed) = if settings_path.is_file() {
        (fs::read_to_string(&settings_path)?, true)
    } else if seed_from_root_ini && root_ini_path.is_file() {
        (fs::read_to_string(&root_ini_path)?, false)
    } else {
        (DEFAULT_UE4SSL_SETTINGS_INI.to_string(), false)
    };

    let final_content = ensure_ini_entries(&base_content, required_sections).unwrap_or(base_content);
    if !existed || fs::read_to_string(&settings_path).ok().as_deref() != Some(final_content.as_str())
    {
        let mut tmp = tempfile::NamedTempFile::new_in(&ue4ss_dir)?;
        tmp.write_all(final_content.as_bytes())?;
        tmp.as_file().sync_all()?;
        tmp.persist(&settings_path)?;
    }
    if !existed {
        state.created_settings_ini = true;
    }
    Ok(())
}

fn deploy_payloads(
    binaries_dir: &Path,
    payloads: &[Ue4ssModPayload],
    state: &mut ManagedUe4ssState,
) -> Result<()> {
    let mods_dir = binaries_dir.join("ue4ss").join("mods");
    fs::create_dir_all(&mods_dir)?;

    let prev_managed = read_managed_mod_dirs(binaries_dir);
    let mut used_lower: BTreeSet<String> = BTreeSet::new();
    let mut resolved_payloads: Vec<(String, &Ue4ssModPayload)> =
        Vec::with_capacity(payloads.len());
    for payload in payloads {
        let base = &payload.mod_dir_name;
        let mut candidate = base.clone();
        let mut n = 2usize;
        while !used_lower.insert(candidate.to_lowercase()) {
            candidate = format!("{base}_{n}");
            n += 1;
        }
        resolved_payloads.push((candidate, payload));
    }
    let active_names: BTreeSet<String> = resolved_payloads
        .iter()
        .map(|(name, _)| name.clone())
        .collect();

    for stale in prev_managed.difference(&active_names) {
        let stale_path = mods_dir.join(stale);
        if stale_path.is_dir() {
            fs::remove_dir_all(&stale_path).ok();
        }
    }

    for (resolved_name, payload) in resolved_payloads {
        let mod_dir = mods_dir.join(&resolved_name);
        if mod_dir.is_dir() {
            fs::remove_dir_all(&mod_dir).ok();
        }
        fs::create_dir_all(&mod_dir)?;

        if let Some(dll_bytes) = &payload.dll_bytes {
            let dll_path = mod_dir.join("main.dll");
            let mut tmp = tempfile::NamedTempFile::new_in(&mod_dir)?;
            tmp.write_all(dll_bytes)?;
            tmp.as_file().sync_all()?;
            tmp.persist(&dll_path)?;
        }

        for (rel, bytes) in &payload.js_files {
            let target = mod_dir.join("js").join(rel);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&target, bytes)?;
        }
    }

    state.installed_mod_dirs = active_names.into_iter().collect();
    Ok(())
}

pub fn sync_drg_ue4ss(
    binaries_dir: &Path,
    ue4ss_enabled: bool,
    ue4ss_zip_path: Option<&Path>,
    payloads: &[Ue4ssModPayload],
) -> Result<()> {
    if !ue4ss_enabled || payloads.is_empty() {
        cleanup_managed_ue4ss(binaries_dir)?;
        return Ok(());
    }

    let zip_path = ue4ss_zip_path.context(
        "UE4SSL.zip is required to install UE4SS DLL/JS mods (such as Anti-Lag)",
    )?;
    let mut state = load_managed_state(binaries_dir);
    extract_ue4ssl_core(binaries_dir, zip_path, &mut state)?;
    // DRG Season 7 removed UFunction::Bind; disabling HookUFunctionBind prevents 30s timeout.
    write_settings_ini(
        binaries_dir,
        true,
        &[("Hooks", &[("HookUFunctionBind", "0")])],
        &mut state,
    )?;
    deploy_payloads(binaries_dir, payloads, &mut state)?;
    save_managed_state(binaries_dir, &state)?;
    Ok(())
}

pub fn sync_rogue_core_ue4ss(
    binaries_dir: &Path,
    ue4ss_zip_path: &Path,
    payloads: &[Ue4ssModPayload],
) -> Result<()> {
    let mut state = load_managed_state(binaries_dir);
    extract_ue4ssl_core(binaries_dir, ue4ss_zip_path, &mut state)?;
    write_settings_ini(
        binaries_dir,
        false,
        &[
            (
                "EngineVersionOverride",
                &[("MajorVersion", "5"), ("MinorVersion", "6")],
            ),
            (
                "Hooks",
                &[
                    ("HookProcessInternal", "1"),
                    ("HookProcessLocalScriptFunction", "1"),
                ],
            ),
        ],
        &mut state,
    )?;
    deploy_payloads(binaries_dir, payloads, &mut state)?;
    save_managed_state(binaries_dir, &state)?;
    Ok(())
}

pub fn cleanup_managed_ue4ss(binaries_dir: &Path) -> Result<()> {
    let ue4ss_dir = binaries_dir.join("ue4ss");
    let state_path = ue4ss_dir.join(MANAGED_STATE_FILE);
    if !state_path.is_file() && !ue4ss_dir.join("mods").join(MANAGED_MODS_LIST).is_file() {
        return Ok(());
    }
    let state = load_managed_state(binaries_dir);
    let mods_dir = ue4ss_dir.join("mods");

    for dir_name in read_managed_mod_dirs(binaries_dir) {
        let p = mods_dir.join(dir_name);
        if p.is_dir() {
            fs::remove_dir_all(&p).ok();
        }
    }
    let _ = fs::remove_file(mods_dir.join(MANAGED_MODS_LIST));

    for rel in &state.extracted_core_files {
        let p = binaries_dir.join(rel);
        if p.is_file() {
            let _ = fs::remove_file(&p);
        }
        if let Some(parent) = p.parent() {
            if parent != binaries_dir && parent != ue4ss_dir && parent != mods_dir {
                let _ = fs::remove_dir(parent);
            }
        }
    }

    if state.created_settings_ini {
        let _ = fs::remove_file(ue4ss_dir.join("UE4SS-settings.ini"));
    }

    let dwmapi_path = binaries_dir.join("dwmapi.dll");
    if let Some(managed_hash) = &state.dwmapi_sha256 {
        if dwmapi_path.is_file() {
            if let Ok(bytes) = fs::read(&dwmapi_path) {
                if sha256_hex(&bytes) == *managed_hash {
                    let _ = fs::remove_file(&dwmapi_path);
                }
            }
        }
    }

    let _ = fs::remove_file(&state_path);
    // Clean empty managed directories without touching user-placed files or root UE4SS-settings.ini.
    let _ = fs::remove_dir(ue4ss_dir.join("config"));
    let _ = fs::remove_dir(mods_dir.join("UE4SSL.JavaScript"));
    let _ = fs::remove_dir(mods_dir.join("UE4SSL.JavaScript.Framework").join("js"));
    let _ = fs::remove_dir(mods_dir.join("UE4SSL.JavaScript.Framework"));
    let _ = fs::remove_dir(&mods_dir);
    let _ = fs::remove_dir(&ue4ss_dir);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_mod_dir_name_handles_utf8_and_windows_edge_cases() {
        assert_eq!(
            sanitize_mod_dir_name("Damage Recap / 承伤复盘"),
            "Damage Recap _ 承伤复盘"
        );
        assert_eq!(
            sanitize_mod_dir_name("Damage Recap / 承伤复盘.zip"),
            "Damage Recap _ 承伤复盘"
        );
        assert_eq!(sanitize_mod_dir_name("承"), "承");
        assert_eq!(sanitize_mod_dir_name("承伤"), "承伤");
        assert_eq!(sanitize_mod_dir_name("承伤复"), "承伤复");
        assert_eq!(sanitize_mod_dir_name("承伤复盘"), "承伤复盘");

        let mut emoji = String::new();
        for _ in 0..8 {
            emoji.push('🔥');
            assert!(!sanitize_mod_dir_name(&emoji).is_empty());
        }

        assert_eq!(sanitize_mod_dir_name("Foo . . "), "Foo");
        assert_eq!(sanitize_mod_dir_name("CON"), "_CON");
        assert_eq!(sanitize_mod_dir_name("UE4SSL.Test"), "mod_UE4SSL.Test");
        assert_eq!(sanitize_mod_dir_name("..."), "mod");
        assert_eq!(parse_ini_section(" [Hooks] "), Some("Hooks"));
        assert_eq!(parse_ini_section("[]"), Some(""));
        assert_eq!(parse_ini_section("Hooks"), None);
    }

    #[test]
    fn deploy_payloads_disambiguates_colliding_mod_dir_names() {
        let tmp = tempfile::tempdir().unwrap();
        let mut state = ManagedUe4ssState::default();
        let p1 = Ue4ssModPayload {
            mod_dir_name: "Foo".to_string(),
            dll_bytes: Some(b"first".to_vec()),
            js_files: BTreeMap::new(),
        };
        let p2 = Ue4ssModPayload {
            mod_dir_name: "foo".to_string(),
            dll_bytes: Some(b"second".to_vec()),
            js_files: BTreeMap::new(),
        };
        deploy_payloads(tmp.path(), &[p1, p2], &mut state).unwrap();
        let mods_dir = tmp.path().join("ue4ss").join("mods");
        assert_eq!(fs::read(mods_dir.join("Foo").join("main.dll")).unwrap(), b"first");
        assert_eq!(
            fs::read(mods_dir.join("foo_2").join("main.dll")).unwrap(),
            b"second"
        );
        assert_eq!(state.installed_mod_dirs, vec!["Foo", "foo_2"]);
    }
}
