use std::collections::{BTreeMap, HashMap};
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use fs_err as fs;
use serde::{Deserialize, Serialize};
use zip::write::FileOptions;
use zip::{ZipArchive, ZipWriter};

use crate::state::local_mods::{copy_dir_non_symlink, is_unpacked_mod_dir};
use crate::state::{new_id, ModConfig, ModData_v0_2_0 as ModData, ModGroup, ModOrGroup, ModProfile};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    Json,
    Txt,
    PortableZip,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfilePackage {
    pub kind: String,
    pub name: String,
    pub profile: ModProfile,
    #[serde(default)]
    pub groups: BTreeMap<String, ModGroup>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub bundled_local_files: HashMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupPackage {
    pub kind: String,
    pub name: String,
    pub group: ModGroup,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub bundled_local_files: HashMap<String, String>,
}

fn is_local_path_url(url: &str) -> bool {
    let trimmed = url.trim();
    !trimmed.is_empty() && !trimmed.contains("://") && Path::new(trimmed).exists()
}

fn unique_name(existing: impl Fn(&str) -> bool, base: &str) -> String {
    let trimmed = base.trim();
    let seed = if trimmed.is_empty() {
        "imported"
    } else {
        trimmed
    };
    if !existing(seed) {
        return seed.to_string();
    }
    let mut n = 2usize;
    loop {
        let candidate = format!("{seed} ({n})");
        if !existing(&candidate) {
            return candidate;
        }
        n += 1;
    }
}

pub fn build_profile_package(data: &ModData, profile_name: &str) -> Result<ProfilePackage> {
    let profile = data
        .profiles
        .get(profile_name)
        .with_context(|| format!("profile `{profile_name}` not found"))?
        .clone();
    let mut groups = BTreeMap::new();
    for item in &profile.mods {
        if let ModOrGroup::Group { group_name, .. } = item {
            if let Some(group) = data.groups.get(group_name) {
                groups.insert(group_name.clone(), group.clone());
            }
        }
    }
    Ok(ProfilePackage {
        kind: "mint_profile_v1".to_string(),
        name: profile_name.to_string(),
        profile,
        groups,
        bundled_local_files: HashMap::new(),
    })
}

pub fn build_group_package(data: &ModData, group_name: &str) -> Result<GroupPackage> {
    let group = data
        .groups
        .get(group_name)
        .with_context(|| format!("group `{group_name}` not found"))?
        .clone();
    Ok(GroupPackage {
        kind: "mint_group_v1".to_string(),
        name: group_name.to_string(),
        group,
        bundled_local_files: HashMap::new(),
    })
}

pub fn export_profile_txt(data: &ModData, profile_name: &str, only_enabled: bool) -> String {
    let mut out = String::new();
    if only_enabled {
        data.for_each_enabled_mod(profile_name, |mc| {
            out.push_str(&mc.spec.url);
            out.push('\n');
        });
    } else {
        data.for_each_mod(profile_name, |mc| {
            out.push_str(&mc.spec.url);
            out.push('\n');
        });
    }
    out
}

pub fn export_group_txt(data: &ModData, group_name: &str) -> String {
    let mut out = String::new();
    if let Some(group) = data.groups.get(group_name) {
        for mc in &group.mods {
            out.push_str(&mc.spec.url);
            out.push('\n');
        }
    }
    out
}

fn bundle_local_path_into_zip<W: Write + std::io::Seek>(
    zip: &mut ZipWriter<W>,
    options: FileOptions,
    url: &str,
    index: usize,
    mapping: &mut HashMap<String, String>,
) -> Result<()> {
    if mapping.contains_key(url) || !is_local_path_url(url) {
        return Ok(());
    }
    let path = Path::new(url);
    let name = path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| format!("mod_{index}"));
    let archive_rel = format!("local_mods/{index}_{name}");
    if path.is_file() {
        let mut bytes = Vec::new();
        fs::File::open(path)?.read_to_end(&mut bytes)?;
        zip.start_file(&archive_rel, options)?;
        zip.write_all(&bytes)?;
        mapping.insert(url.to_string(), archive_rel);
    } else if path.is_dir() && is_unpacked_mod_dir(path) {
        add_dir_to_zip(zip, options, path, path, &archive_rel)?;
        mapping.insert(url.to_string(), archive_rel);
    }
    Ok(())
}

fn add_dir_to_zip<W: Write + std::io::Seek>(
    zip: &mut ZipWriter<W>,
    options: FileOptions,
    base: &Path,
    dir: &Path,
    archive_root: &str,
) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let ft = entry.file_type()?;
        if ft.is_symlink() {
            continue;
        }
        let path = entry.path();
        if ft.is_dir() {
            add_dir_to_zip(zip, options, base, &path, archive_root)?;
        } else {
            let rel = path
                .strip_prefix(base)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            let entry_name = format!("{archive_root}/{rel}");
            zip.start_file(entry_name, options)?;
            let mut f = fs::File::open(&path)?;
            std::io::copy(&mut f, zip)?;
        }
    }
    Ok(())
}

pub fn export_profile_to_file(
    data: &ModData,
    profile_name: &str,
    format: ExportFormat,
    dest: &Path,
) -> Result<()> {
    match format {
        ExportFormat::Txt => {
            let txt = export_profile_txt(data, profile_name, false);
            fs::write(dest, txt)?;
        }
        ExportFormat::Json => {
            let pkg = build_profile_package(data, profile_name)?;
            fs::write(dest, serde_json::to_vec_pretty(&pkg)?)?;
        }
        ExportFormat::PortableZip => {
            let mut pkg = build_profile_package(data, profile_name)?;
            let file = fs::File::create(dest)?;
            let mut zip = ZipWriter::new(file);
            let options = FileOptions::default().compression_method(zip::CompressionMethod::Deflated);
            let mut mapping = HashMap::new();
            let mut idx = 0usize;
            for item in &pkg.profile.mods {
                if let ModOrGroup::Individual(mc) = item {
                    bundle_local_path_into_zip(&mut zip, options, &mc.spec.url, idx, &mut mapping)?;
                    idx += 1;
                }
            }
            for group in pkg.groups.values() {
                for mc in &group.mods {
                    bundle_local_path_into_zip(&mut zip, options, &mc.spec.url, idx, &mut mapping)?;
                    idx += 1;
                }
            }
            pkg.bundled_local_files = mapping;
            zip.start_file("package.json", options)?;
            zip.write_all(&serde_json::to_vec_pretty(&pkg)?)?;
            zip.finish()?;
        }
    }
    Ok(())
}

pub fn export_group_to_file(
    data: &ModData,
    group_name: &str,
    format: ExportFormat,
    dest: &Path,
) -> Result<()> {
    match format {
        ExportFormat::Txt => {
            let txt = export_group_txt(data, group_name);
            fs::write(dest, txt)?;
        }
        ExportFormat::Json => {
            let pkg = build_group_package(data, group_name)?;
            fs::write(dest, serde_json::to_vec_pretty(&pkg)?)?;
        }
        ExportFormat::PortableZip => {
            let mut pkg = build_group_package(data, group_name)?;
            let file = fs::File::create(dest)?;
            let mut zip = ZipWriter::new(file);
            let options = FileOptions::default().compression_method(zip::CompressionMethod::Deflated);
            let mut mapping = HashMap::new();
            for (idx, mc) in pkg.group.mods.iter().enumerate() {
                bundle_local_path_into_zip(&mut zip, options, &mc.spec.url, idx, &mut mapping)?;
            }
            pkg.bundled_local_files = mapping;
            zip.start_file("package.json", options)?;
            zip.write_all(&serde_json::to_vec_pretty(&pkg)?)?;
            zip.finish()?;
        }
    }
    Ok(())
}

fn extract_bundled_local_files(
    archive: &mut ZipArchive<Cursor<Vec<u8>>>,
    mapping: &HashMap<String, String>,
    local_mods_dir: &Path,
) -> Result<HashMap<String, String>> {
    let mut url_rewrites = HashMap::new();
    if mapping.is_empty() {
        return Ok(url_rewrites);
    }
    fs::create_dir_all(local_mods_dir)?;

    let temp_extract = local_mods_dir
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .and_then(|p| {
            let _ = fs::create_dir_all(p);
            tempfile::tempdir_in(p).ok()
        })
        .filter(|td| !crate::state::local_mods::is_inside_dir(td.path(), local_mods_dir))
        .map_or_else(tempfile::tempdir, Ok)?;
    for (orig_url, archive_rel) in mapping {
        let mut matched_files = Vec::new();
        for i in 0..archive.len() {
            let entry = archive.by_index(i)?;
            let Some(enclosed) = entry.enclosed_name().map(Path::to_path_buf) else {
                continue;
            };
            let norm = enclosed.to_string_lossy().replace('\\', "/");
            if entry.is_file() && (norm == *archive_rel || norm.starts_with(&format!("{archive_rel}/"))) {
                matched_files.push((i, norm));
            }
        }
        if matched_files.is_empty() {
            continue;
        }
        let is_single_file = matched_files.len() == 1 && matched_files[0].1 == *archive_rel;
        if is_single_file {
            let (idx, _) = matched_files[0];
            let mut entry = archive.by_index(idx)?;
            let base_name = Path::new(orig_url)
                .file_name()
                .or_else(|| Path::new(archive_rel).file_name())
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "mod.pak".to_string());
            let mut tmp_file = temp_extract.path().join(&base_name);
            let mut n = 2usize;
            while tmp_file.exists() {
                tmp_file = temp_extract.path().join(format!("{n}_{base_name}"));
                n += 1;
            }
            let mut out = fs::File::create(&tmp_file)?;
            std::io::copy(&mut entry, &mut out)?;
            drop(out);
            let final_path = crate::state::local_mods::relocate_single_file(&tmp_file, local_mods_dir)?;
            url_rewrites.insert(orig_url.clone(), final_path.to_string_lossy().to_string());
        } else {
            let dir_name = Path::new(orig_url)
                .file_name()
                .or_else(|| Path::new(archive_rel).file_name())
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "unpacked_mod".to_string());
            let tmp_dir = temp_extract.path().join(&dir_name);
            fs::create_dir_all(&tmp_dir)?;
            let prefix = format!("{archive_rel}/");
            for (idx, norm) in matched_files {
                let Some(rel) = norm.strip_prefix(&prefix) else {
                    continue;
                };
                let dst = tmp_dir.join(rel);
                if let Some(parent) = dst.parent() {
                    fs::create_dir_all(parent)?;
                }
                let mut entry = archive.by_index(idx)?;
                let mut out = fs::File::create(&dst)?;
                std::io::copy(&mut entry, &mut out)?;
            }
            let dst_dir = unique_dir_path(local_mods_dir, &dir_name);
            if fs::rename(&tmp_dir, &dst_dir).is_err() {
                copy_dir_non_symlink(&tmp_dir, &dst_dir)?;
            }
            url_rewrites.insert(orig_url.clone(), dst_dir.to_string_lossy().to_string());
        }
    }

    Ok(url_rewrites)
}

fn unique_dir_path(parent: &Path, name: &str) -> PathBuf {
    let candidate = parent.join(name);
    if !candidate.exists() {
        return candidate;
    }
    let mut n = 2usize;
    loop {
        let next = parent.join(format!("{name} ({n})"));
        if !next.exists() {
            return next;
        }
        n += 1;
    }
}

fn assign_fresh_ids_to_group(group: &mut ModGroup, rewrites: &HashMap<String, String>) -> HashMap<String, String> {
    let mut member_id_map = HashMap::new();
    group.id = new_id();
    for mc in &mut group.mods {
        let old_key = mc.effective_member_key().to_string();
        let fresh = new_id();
        mc.id = fresh.clone();
        mc.member_id = Some(fresh.clone());
        member_id_map.insert(old_key, fresh);
        if let Some(new_url) = rewrites.get(&mc.spec.url) {
            mc.spec.url = new_url.clone();
        }
    }
    member_id_map
}

pub fn import_profile_from_text(data: &mut ModData, text: &str, name_hint: Option<&str>) -> Result<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        bail!("Import content is empty");
    }

    if trimmed.starts_with('{') {
        if let Ok(pkg) = serde_json::from_str::<ProfilePackage>(trimmed) {
            return Ok(apply_profile_package(data, pkg, &HashMap::new()));
        }
        if let Ok(profile) = serde_json::from_str::<ModProfile>(trimmed) {
            let pkg = ProfilePackage {
                kind: "mint_profile_v1".to_string(),
                name: name_hint.unwrap_or("imported").to_string(),
                profile,
                groups: BTreeMap::new(),
                bundled_local_files: HashMap::new(),
            };
            return Ok(apply_profile_package(data, pkg, &HashMap::new()));
        }
        bail!("JSON does not match a mint profile package");
    }

    let specs: Vec<ModOrGroup> = trimmed
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| ModOrGroup::Individual(ModConfig::new(crate::providers::ModSpecification::new(l.to_string()), false)))
        .collect();
    if specs.is_empty() {
        bail!("No mod URLs or paths found in import text");
    }
    let name = unique_name(|n| data.profiles.contains_key(n), name_hint.unwrap_or("imported"));
    data.profiles.insert(
        name.clone(),
        ModProfile {
            mods: specs,
            ignored_dependencies: Default::default(),
        },
    );
    data.active_profile = name.clone();
    Ok(name)
}

fn apply_profile_package(
    data: &mut ModData,
    mut pkg: ProfilePackage,
    rewrites: &HashMap<String, String>,
) -> String {
    let mut group_renames = HashMap::new();
    let mut group_member_maps: HashMap<String, HashMap<String, String>> = HashMap::new();

    for (orig_name, mut group) in pkg.groups {
        let member_map = assign_fresh_ids_to_group(&mut group, rewrites);
        let new_name = unique_name(|n| data.groups.contains_key(n), &orig_name);
        group_renames.insert(orig_name.clone(), new_name.clone());
        group_member_maps.insert(orig_name, member_map);
        data.groups.insert(new_name, group);
    }

    for item in &mut pkg.profile.mods {
        match item {
            ModOrGroup::Individual(mc) => {
                mc.id = new_id();
                if let Some(new_url) = rewrites.get(&mc.spec.url) {
                    mc.spec.url = new_url.clone();
                }
            }
            ModOrGroup::Group {
                group_name,
                id,
                member_overrides,
                ..
            } => {
                *id = new_id();
                if let Some(member_map) = group_member_maps.get(group_name) {
                    let remapped = member_overrides
                        .0
                        .iter()
                        .map(|(k, v)| (member_map.get(k).cloned().unwrap_or_else(|| k.clone()), *v))
                        .collect();
                    member_overrides.0 = remapped;
                }
                if let Some(renamed) = group_renames.get(group_name) {
                    *group_name = renamed.clone();
                }
            }
        }
    }

    let profile_name = unique_name(|n| data.profiles.contains_key(n), &pkg.name);
    data.profiles.insert(profile_name.clone(), pkg.profile);
    data.active_profile = profile_name.clone();
    profile_name
}

pub fn import_profile_from_file(
    data: &mut ModData,
    src: &Path,
    local_mods_dir: &Path,
) -> Result<String> {
    let ext = src
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if ext == "zip" {
        let bytes = fs::read(src)?;
        let mut archive = ZipArchive::new(Cursor::new(bytes))?;
        let mut manifest_bytes = Vec::new();
        archive
            .by_name("package.json")
            .context("portable profile zip is missing package.json")?
            .read_to_end(&mut manifest_bytes)?;
        let pkg: ProfilePackage = serde_json::from_slice(&manifest_bytes)
            .context("invalid package.json inside portable profile zip")?;
        let rewrites = extract_bundled_local_files(&mut archive, &pkg.bundled_local_files, local_mods_dir)?;
        Ok(apply_profile_package(data, pkg, &rewrites))
    } else {
        let text = fs::read_to_string(src)?;
        let stem = src.file_stem().and_then(|s| s.to_str());
        import_profile_from_text(data, &text, stem)
    }
}

pub fn import_group_from_file(
    data: &mut ModData,
    src: &Path,
    local_mods_dir: &Path,
) -> Result<String> {
    let ext = src
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let (mut pkg, rewrites) = if ext == "zip" {
        let bytes = fs::read(src)?;
        let mut archive = ZipArchive::new(Cursor::new(bytes))?;
        let mut manifest_bytes = Vec::new();
        archive
            .by_name("package.json")
            .context("portable group zip is missing package.json")?
            .read_to_end(&mut manifest_bytes)?;
        let pkg: GroupPackage = serde_json::from_slice(&manifest_bytes)
            .context("invalid package.json inside portable group zip")?;
        let rewrites = extract_bundled_local_files(&mut archive, &pkg.bundled_local_files, local_mods_dir)?;
        (pkg, rewrites)
    } else {
        let text = fs::read_to_string(src)?;
        let trimmed = text.trim();
        let pkg = if trimmed.starts_with('{') {
            serde_json::from_str::<GroupPackage>(trimmed)
                .context("JSON does not match a mint group package")?
        } else {
            let mods = trimmed
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
                .map(|l| ModConfig::new(crate::providers::ModSpecification::new(l.to_string()), false))
                .collect();
            GroupPackage {
                kind: "mint_group_v1".to_string(),
                name: src
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("imported-group")
                    .to_string(),
                group: ModGroup {
                    id: new_id(),
                    tint_color: None,
                    mods,
                },
                bundled_local_files: HashMap::new(),
            }
        };
        (pkg, HashMap::new())
    };

    let _ = assign_fresh_ids_to_group(&mut pkg.group, &rewrites);
    let name = unique_name(|n| data.groups.contains_key(n), &pkg.name);
    data.groups.insert(name.clone(), pkg.group);
    Ok(name)
}
