use std::collections::{BTreeSet, HashMap};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result};
use fs_err as fs;
use sha2::{Digest, Sha256};

use super::{ModData_v0_2_0 as ModData, State};

pub fn is_local_mod_path(path: &Path) -> bool {
    if !path.exists() {
        return false;
    }
    if path.is_file() {
        return has_supported_mod_extension(path);
    }
    if path.is_dir() {
        return is_unpacked_mod_dir(path);
    }
    false
}

pub fn has_supported_mod_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|ext| matches!(ext.to_ascii_lowercase().as_str(), "pak" | "zip" | "dll" | "lua"))
        .unwrap_or(false)
}

pub fn is_unpacked_mod_dir(path: &Path) -> bool {
    if !path.is_dir() {
        return false;
    }
    for sub in ["Content", "content", "pak", "paks", "dll", "js"] {
        if path.join(sub).is_dir() {
            return true;
        }
    }
    false
}

pub fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn canonical_or_normalized(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| normalize_lexical(path))
}

fn paths_equal(a: &Path, b: &Path) -> bool {
    let ca = canonical_or_normalized(a);
    let cb = canonical_or_normalized(b);
    #[cfg(target_os = "windows")]
    {
        ca.to_string_lossy()
            .eq_ignore_ascii_case(&cb.to_string_lossy())
    }
    #[cfg(not(target_os = "windows"))]
    {
        ca == cb
    }
}

pub fn is_inside_dir(path: &Path, dir: &Path) -> bool {
    let cp = canonical_or_normalized(path);
    let cd = canonical_or_normalized(dir);
    #[cfg(target_os = "windows")]
    {
        let p_str = cp.to_string_lossy().to_ascii_lowercase();
        let mut d_str = cd.to_string_lossy().to_ascii_lowercase();
        if !d_str.ends_with('\\') && !d_str.ends_with('/') {
            d_str.push('\\');
        }
        p_str == d_str.trim_end_matches(['\\', '/']) || p_str.starts_with(&d_str)
    }
    #[cfg(not(target_os = "windows"))]
    {
        cp.starts_with(&cd)
    }
}

pub fn file_sha256(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buf)?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
    }
    Ok(hex::encode(hasher.finalize()))
}

fn candidate_name(file_name: &str, attempt: usize) -> String {
    if attempt == 0 {
        return file_name.to_string();
    }
    let path = Path::new(file_name);
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| file_name.to_string());
    match path.extension().and_then(|e| e.to_str()) {
        Some(ext) if !ext.is_empty() => format!("{stem} ({}).{ext}", attempt + 1),
        _ => format!("{stem} ({})", attempt + 1),
    }
}

fn candidate_dir_name(dir_name: &str, attempt: usize) -> String {
    if attempt == 0 {
        dir_name.to_string()
    } else {
        format!("{dir_name} ({})", attempt + 1)
    }
}

pub fn relocate_single_file(src: &Path, target_dir: &Path) -> Result<PathBuf> {
    fs::create_dir_all(target_dir)
        .with_context(|| format!("failed to create local mods folder {}", target_dir.display()))?;

    if is_inside_dir(src, target_dir) {
        return Ok(src.to_path_buf());
    }

    let file_name = src
        .file_name()
        .context("local mod file has no file name")?
        .to_string_lossy()
        .to_string();
    let src_hash = file_sha256(src)?;

    let mut attempt = 0usize;
    let dest = loop {
        let candidate = target_dir.join(candidate_name(&file_name, attempt));
        if !candidate.exists() {
            break candidate;
        }
        if paths_equal(src, &candidate) {
            return Ok(candidate);
        }
        if candidate.is_file() {
            if let Ok(existing_hash) = file_sha256(&candidate) {
                if existing_hash == src_hash {
                    if let Err(e) = fs::remove_file(src) {
                        tracing::warn!(
                            "reused identical local mod {} but failed to remove source {}: {e}",
                            candidate.display(),
                            src.display()
                        );
                    }
                    return Ok(candidate);
                }
            }
        }
        attempt += 1;
    };

    if fs::rename(src, &dest).is_ok() {
        return Ok(dest);
    }

    // Cross-volume fallback: copy to temp file in target_dir, fsync, verify SHA-256, persist, then delete source.
    let mut temp = tempfile::NamedTempFile::new_in(target_dir)?;
    {
        let mut input = fs::File::open(src)?;
        let mut hasher = Sha256::new();
        let mut buf = [0u8; 64 * 1024];
        loop {
            let n = input.read(&mut buf)?;
            if n == 0 {
                break;
            }
            temp.write_all(&buf[..n])?;
            hasher.update(&buf[..n]);
        }
        temp.flush()?;
        temp.as_file().sync_all()?;
        let copied_hash = hex::encode(hasher.finalize());
        if copied_hash != src_hash {
            anyhow::bail!(
                "SHA-256 mismatch while moving {} into {}",
                src.display(),
                target_dir.display()
            );
        }
    }

    let persisted = temp
        .persist_noclobber(&dest)
        .map_err(|e| anyhow::anyhow!("failed to persist moved file to {}: {}", dest.display(), e.error))?;
    drop(persisted);
    fs::remove_file(src)
        .with_context(|| format!("moved file verified at {} but failed to remove original {}", dest.display(), src.display()))?;
    Ok(dest)
}

fn dir_fingerprint(dir: &Path) -> Result<String> {
    let mut files = Vec::new();
    collect_files_sorted(dir, dir, &mut files)?;
    let mut hasher = Sha256::new();
    for (rel, full) in files {
        hasher.update(rel.as_bytes());
        hasher.update(b"\0");
        let h = file_sha256(&full)?;
        hasher.update(h.as_bytes());
        hasher.update(b"\n");
    }
    Ok(hex::encode(hasher.finalize()))
}

fn collect_files_sorted(base: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) -> Result<()> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            continue;
        }
        entries.push((entry.path(), file_type.is_dir()));
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    for (path, is_dir) in entries {
        if is_dir {
            collect_files_sorted(base, &path, out)?;
        } else {
            let rel = path
                .strip_prefix(base)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            out.push((rel, path));
        }
    }
    Ok(())
}

pub fn copy_dir_non_symlink(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            continue;
        }
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if file_type.is_dir() {
            copy_dir_non_symlink(&from, &to)?;
        } else {
            fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

pub fn relocate_single_dir(src: &Path, target_dir: &Path) -> Result<PathBuf> {
    fs::create_dir_all(target_dir)
        .with_context(|| format!("failed to create local mods folder {}", target_dir.display()))?;

    if is_inside_dir(src, target_dir) {
        return Ok(src.to_path_buf());
    }

    let dir_name = src
        .file_name()
        .context("local mod directory has no name")?
        .to_string_lossy()
        .to_string();
    let src_fp = dir_fingerprint(src)?;

    let mut attempt = 0usize;
    let dest = loop {
        let candidate = target_dir.join(candidate_dir_name(&dir_name, attempt));
        if !candidate.exists() {
            break candidate;
        }
        if paths_equal(src, &candidate) {
            return Ok(candidate);
        }
        if candidate.is_dir() {
            if let Ok(existing_fp) = dir_fingerprint(&candidate) {
                if existing_fp == src_fp {
                    if let Err(e) = fs::remove_dir_all(src) {
                        tracing::warn!(
                            "reused identical local mod dir {} but failed to remove source {}: {e}",
                            candidate.display(),
                            src.display()
                        );
                    }
                    return Ok(candidate);
                }
            }
        }
        attempt += 1;
    };

    if fs::rename(src, &dest).is_ok() {
        return Ok(dest);
    }

    let staging_name = format!(".moving_{}_{}", std::process::id(), attempt);
    let staging = target_dir.join(staging_name);
    if staging.exists() {
        fs::remove_dir_all(&staging).ok();
    }
    copy_dir_non_symlink(src, &staging)?;
    let copied_fp = dir_fingerprint(&staging)?;
    if copied_fp != src_fp {
        fs::remove_dir_all(&staging).ok();
        anyhow::bail!(
            "content mismatch while moving directory {} into {}",
            src.display(),
            target_dir.display()
        );
    }
    fs::rename(&staging, &dest)?;
    fs::remove_dir_all(src)?;
    Ok(dest)
}

pub fn relocate_dropped_paths(paths: &[PathBuf], target_dir: &Path) -> Result<Vec<PathBuf>> {
    let mut out = Vec::with_capacity(paths.len());
    for path in paths {
        if path.is_file() {
            out.push(relocate_single_file(path, target_dir)?);
        } else if path.is_dir() && is_unpacked_mod_dir(path) {
            out.push(relocate_single_dir(path, target_dir)?);
        } else {
            out.push(path.clone());
        }
    }
    Ok(out)
}

#[derive(Debug, Clone)]
pub struct ConsolidationItem {
    pub from: PathBuf,
    pub file_name: String,
    pub size_bytes: u64,
}

fn dir_size(path: &Path) -> u64 {
    let mut total = 0u64;
    if let Ok(entries) = fs::read_dir(path) {
        for entry in entries.flatten() {
            if let Ok(ft) = entry.file_type() {
                if ft.is_symlink() {
                    continue;
                }
                if ft.is_dir() {
                    total += dir_size(&entry.path());
                } else if let Ok(meta) = entry.metadata() {
                    total += meta.len();
                }
            }
        }
    }
    total
}

fn is_local_url(url: &str) -> bool {
    let trimmed = url.trim();
    !trimmed.is_empty() && !trimmed.contains("://")
}

pub fn plan_consolidation(state: &State) -> Vec<ConsolidationItem> {
    let target_dir = state.effective_local_mods_dir();
    let mut seen = BTreeSet::new();
    let mut items = Vec::new();
    for url in state.all_referenced_urls() {
        if !is_local_url(&url) {
            continue;
        }
        let path = PathBuf::from(&url);
        if !path.exists() || is_inside_dir(&path, &target_dir) {
            continue;
        }
        if !seen.insert(canonical_or_normalized(&path)) {
            continue;
        }
        let size_bytes = if path.is_file() {
            fs::metadata(&path).map(|m| m.len()).unwrap_or(0)
        } else {
            dir_size(&path)
        };
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| url.clone());
        items.push(ConsolidationItem {
            from: path,
            file_name,
            size_bytes,
        });
    }
    items
}

fn rewrite_urls_in_mod_data(data: &mut ModData, mapping: &HashMap<String, String>) -> bool {
    let mut changed = false;
    for profile in data.profiles.values_mut() {
        for item in &mut profile.mods {
            if let super::ModOrGroup::Individual(mc) = item {
                if let Some(new_url) = mapping.get(&mc.spec.url) {
                    mc.spec.url = new_url.clone();
                    changed = true;
                }
            }
        }
    }
    for group in data.groups.values_mut() {
        for mc in &mut group.mods {
            if let Some(new_url) = mapping.get(&mc.spec.url) {
                mc.spec.url = new_url.clone();
                changed = true;
            }
        }
    }
    for script in &mut data.bitfix_scripts {
        if let Some(new_url) = mapping.get(&script.spec.url) {
            script.spec.url = new_url.clone();
            changed = true;
        }
    }
    changed
}

pub fn execute_consolidation(state: &mut State) -> Result<usize> {
    let target_dir = state.effective_local_mods_dir();
    let urls = state.all_referenced_urls();
    let mut mapping: HashMap<String, String> = HashMap::new();
    let mut moved = 0usize;

    for url in urls {
        if !is_local_url(&url) {
            continue;
        }
        let path = PathBuf::from(&url);
        if !path.exists() || is_inside_dir(&path, &target_dir) {
            continue;
        }
        let new_path = if path.is_file() {
            relocate_single_file(&path, &target_dir)?
        } else if path.is_dir() && is_unpacked_mod_dir(&path) {
            relocate_single_dir(&path, &target_dir)?
        } else {
            continue;
        };
        mapping.insert(url, new_path.to_string_lossy().to_string());
        moved += 1;
    }

    if !mapping.is_empty() {
        let drg_changed = rewrite_urls_in_mod_data(&mut state.mod_data, &mapping);
        let rc_changed = rewrite_urls_in_mod_data(&mut state.rc_mod_data, &mapping);
        if drg_changed {
            state.mod_data.save()?;
        }
        if rc_changed {
            state.rc_mod_data.save()?;
        }
    }

    Ok(moved)
}
