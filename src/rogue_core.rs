//! Local Rogue Core deployments. Never merge files into an existing mods folder.
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{bail, ensure, Context, Result};
use sha2::{Digest, Sha256};

const SENTINEL: &str = "RogueCore-Windows.pak";
const MANAGED: &str = "~mint-rogue-core";
const MANIFEST: &str = ".mint-rogue-core-v1.json";
type Files = BTreeMap<String, String>;

fn check_link(path: &Path, meta: &Metadata) -> Result<()> {
    ensure!(!meta.is_symlink(), "Refusing link: {}", path.display());
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        ensure!(
            meta.file_attributes() & 0x400 == 0,
            "Refusing reparse point: {}",
            path.display()
        );
    }
    Ok(())
}

fn regular(path: &Path) -> Result<Metadata> {
    let meta =
        fs::symlink_metadata(path).with_context(|| format!("Checking {}", path.display()))?;
    check_link(path, &meta)?;
    ensure!(meta.is_file(), "Expected a file: {}", path.display());
    Ok(meta)
}

pub fn validate(path: &Path) -> Result<()> {
    let mut ancestors = path.ancestors();
    for expected in [SENTINEL, "Paks", "Content", "RogueCore"] {
        let part = ancestors.next().context("Incomplete Rogue Core path")?;
        ensure!(
            part.file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.eq_ignore_ascii_case(expected)),
            "Select RogueCore/Content/Paks/{SENTINEL}"
        );
        let meta =
            fs::symlink_metadata(part).with_context(|| format!("Checking {}", part.display()))?;
        check_link(part, &meta)?;
        ensure!(
            if part == path {
                meta.is_file()
            } else {
                meta.is_dir()
            },
            "Invalid Rogue Core layout: {}",
            part.display()
        );
    }
    Ok(())
}

// Apply Windows filename rules on Linux too, including alternate data streams
// and device names. Archive paths are validated, never used as output paths.
fn safe_component(name: &str) -> bool {
    let device = name
        .split('.')
        .next()
        .unwrap()
        .trim_end()
        .to_ascii_uppercase();
    !name.is_empty()
        && !name.ends_with([' ', '.'])
        && !name
            .chars()
            .any(|c| c.is_control() || "<>:\"/\\|?*\u{fffd}".contains(c))
        && !matches!(
            device.as_str(),
            "NUL" | "CON" | "AUX" | "PRN" | "CONIN$" | "CONOUT$"
        )
        && !["COM", "LPT"].iter().any(|prefix| {
            device
                .strip_prefix(*prefix)
                .is_some_and(|s| s.chars().count() == 1 && "0123456789¹²³".contains(s))
        })
}

fn extension(name: &str) -> String {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.trim_matches(|c| c == ' ' || c == '.').is_empty() => ext.to_ascii_lowercase(),
        _ => String::new(),
    }
}

fn create(path: &Path) -> Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .with_context(|| format!("Cannot create {}", path.display()))
}

struct Stage<'a> {
    dir: Option<&'a Path>,
    names: HashSet<String>,
    files: Files,
    remaining: u64,
}

impl Stage<'_> {
    fn add(&mut self, name: &str, size: u64, mut input: impl Read) -> Result<()> {
        ensure!(safe_component(name), "Unsafe filename: {name:?}");
        ensure!(
            self.names.insert(name.to_lowercase()),
            "Duplicate package: {name}"
        );
        ensure!(
            size > 0 && size <= self.remaining,
            "Empty or oversized package: {name}"
        );
        self.remaining -= size;
        let mut output = match self.dir {
            Some(dir) => Some(create(&dir.join(name))?),
            None => None,
        };
        let mut hash = Sha256::new();
        let mut written = 0;
        let mut buffer = [0; 64 * 1024];
        loop {
            let n = input.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            written += n as u64;
            ensure!(written <= size, "Package exceeds declared size: {name}");
            if let Some(output) = &mut output {
                output.write_all(&buffer[..n])?;
            }
            hash.update(&buffer[..n]);
        }
        ensure!(written == size, "Truncated package: {name}");
        if let Some(output) = output {
            output.sync_all()?;
        }
        self.files
            .insert(name.to_owned(), hex::encode(hash.finalize()));
        Ok(())
    }

    fn load(&mut self, source: &Path) -> Result<()> {
        let size = regular(source)?.len();
        let name = source
            .file_name()
            .and_then(|s| s.to_str())
            .context("Invalid mod filename")?;
        let file = File::open(source)?;
        match extension(name).as_str() {
            "pak" => return self.add(name, size, file),
            "zip" => (),
            _ => bail!("Choose a local .pak or .zip file"),
        }

        let mut zip = zip::ZipArchive::new(file)?;
        let before = self.files.len();
        let mut pairs = BTreeMap::new();
        for i in 0..zip.len() {
            let entry = zip.by_index(i)?;
            let path = entry.name().replace('\\', "/");
            let path = path.strip_suffix('/').unwrap_or(&path);
            ensure!(
                path.split('/').all(safe_component),
                "Unsafe ZIP path: {path:?}"
            );
            let kind = entry.unix_mode().unwrap_or(0) & 0o170000;
            if entry.is_dir() {
                ensure!(
                    matches!(kind, 0 | 0o040000) && entry.size() == 0,
                    "Invalid ZIP directory: {path}"
                );
                continue;
            }
            ensure!(
                matches!(kind, 0 | 0o100000),
                "Not a regular ZIP file: {path}"
            );
            let base = path.rsplit('/').next().unwrap();
            match extension(base).as_str() {
                "pak" => (),
                "utoc" | "ucas" => {
                    let (stem, ext) = path.rsplit_once('.').unwrap();
                    let flags = pairs.entry(stem.to_lowercase()).or_insert(0u8);
                    *flags |= if ext.eq_ignore_ascii_case("utoc") {
                        1
                    } else {
                        2
                    };
                }
                // Ignore documentation and previews, not arbitrary installers or scripts.
                "md" | "txt" | "png" | "jpg" | "jpeg" => continue,
                _ => bail!("Unsupported file in ZIP: {path}"),
            }
            self.add(base, entry.size(), entry)?;
        }
        ensure!(self.files.len() > before, "ZIP contains no packages");
        for (stem, flags) in pairs {
            ensure!(flags == 3, "Missing .utoc or .ucas partner for {stem}");
        }
        Ok(())
    }
}

// Reconstruct the manifest from real directory entries. Never use paths from
// the on-disk manifest, even when deciding which files to remove.
fn verify(dir: &Path) -> Result<Files> {
    let marker = dir.join(MANIFEST);
    regular(&marker)?;
    let mut files = Files::new();
    for item in fs::read_dir(dir)? {
        let path = item?.path();
        if path == marker {
            continue;
        }
        regular(&path)?;
        let name = path
            .file_name()
            .unwrap()
            .to_str()
            .context("Invalid deployed filename")?;
        ensure!(
            safe_component(name) && matches!(extension(name).as_str(), "pak" | "utoc" | "ucas"),
            "Unexpected file: {name}"
        );
        let mut hash = Sha256::new();
        io::copy(&mut File::open(&path)?, &mut hash)?;
        files.insert(name.to_owned(), hex::encode(hash.finalize()));
    }
    let expected = serde_json::to_vec(&files)?;
    ensure!(
        !files.is_empty()
            && regular(&marker)?.len() == expected.len() as u64
            && fs::read(&marker)? == expected,
        "Managed files or manifest have changed"
    );
    Ok(files)
}

fn check_collisions(paks: &Path, managed: &Path, names: &HashSet<String>) -> Result<()> {
    let mut dirs = vec![paks.to_owned()];
    while let Some(dir) = dirs.pop() {
        for item in fs::read_dir(dir.clone())? {
            let item = item?;
            let path = item.path();
            if path == managed {
                continue;
            }
            let name = item.file_name().to_string_lossy().to_lowercase();
            ensure!(
                !names.contains(&name) && !(dir == paks && name == MANAGED),
                "Conflicting game or mod file: {}",
                path.display()
            );
            let meta = fs::symlink_metadata(&path)?;
            check_link(&path, &meta)?;
            if meta.is_dir() {
                dirs.push(path);
            }
        }
    }
    Ok(())
}

/// Validate a local Rogue Core mod without writing anything to disk.
pub fn validate_mod(path: &Path) -> Result<()> {
    let mut stage = Stage {
        dir: None,
        names: HashSet::new(),
        files: Files::new(),
        remaining: 32 * 1024 * 1024 * 1024,
    };
    stage.load(path)
}

/// Install the complete selection, or uninstall MINT's deployment if empty.
/// Keep staging and backups outside Paks so Unreal cannot load partial copies.
pub fn apply(game_pak: &Path, mods: &[PathBuf]) -> Result<usize> {
    validate(game_pak)?;
    let paks = game_pak.parent().unwrap();
    let content = paks.parent().unwrap();
    let managed = paks.join(MANAGED);
    let work = tempfile::Builder::new()
        .prefix(".mint-")
        .tempdir_in(content)?;
    let next = work.path().join("new");
    let old = work.path().join("old");
    fs::create_dir(&next)?;
    let mut stage = Stage {
        dir: Some(&next),
        names: HashSet::new(),
        files: Files::new(),
        remaining: 32 * 1024 * 1024 * 1024,
    };
    for source in mods {
        stage
            .load(source)
            .with_context(|| format!("Loading {}", source.display()))?;
    }
    if !mods.is_empty() {
        check_collisions(paks, &managed, &stage.names)?;
        let mut marker = create(&next.join(MANIFEST))?;
        marker.write_all(&serde_json::to_vec(&stage.files)?)?;
        marker.sync_all()?;
    }

    let previous = match fs::symlink_metadata(&managed) {
        Ok(meta) => {
            check_link(&managed, &meta)?;
            ensure!(meta.is_dir(), "Not a managed folder: {}", managed.display());
            let files = verify(&managed)
                .with_context(|| format!("Refusing to replace {}", managed.display()))?;
            fs::rename(&managed, &old)?;
            Some(files)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };

    // From this point on, do not let TempDir recursively delete the backup.
    let work = work.into_path();
    if !mods.is_empty() {
        if let Err(err) = fs::rename(&next, &managed) {
            if previous.is_some() {
                fs::rename(&old, &managed).with_context(|| {
                    format!(
                        "Install failed ({err}); recover backup from {}",
                        old.display()
                    )
                })?;
            }
            fs::remove_dir_all(&next)?;
            fs::remove_dir(&work)?;
            return Err(err.into());
        }
    } else {
        fs::remove_dir(&next)?;
    }
    if let Some(files) = previous {
        for name in files.keys() {
            fs::remove_file(old.join(name))?;
        }
        fs::remove_file(old.join(MANIFEST))?;
        fs::remove_dir(old)?;
    }
    fs::remove_dir(work)?;
    Ok(stage.files.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use zip::{write::FileOptions, ZipWriter};

    fn game(root: &Path) -> Result<PathBuf> {
        let dir = root.join("RogueCore/Content/Paks");
        fs::create_dir_all(&dir)?;
        let path = dir.join(SENTINEL);
        fs::write(&path, b"game")?;
        Ok(path)
    }

    fn archive(root: &Path, names: &[&str]) -> Result<PathBuf> {
        let path = root.join("mods.ZIP");
        let mut zip = ZipWriter::new(File::create(&path)?);
        for &name in names {
            zip.start_file(name, FileOptions::default())?;
            zip.write_all(name.as_bytes())?;
        }
        zip.finish()?;
        Ok(path)
    }

    #[test]
    fn requires_the_game_sentinel_in_its_layout() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let pak = game(temp.path())?;
        validate(&pak)?;
        let other = temp.path().join(SENTINEL);
        fs::rename(&pak, &other)?;
        assert!(validate(&other).is_err());
        assert!(validate(&pak).is_err());
        fs::create_dir(&pak)?;
        assert!(validate(&pak).is_err());
        Ok(())
    }

    #[test]
    fn installs_replaces_and_removes_only_its_packages() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let pak = game(root)?;
        let paks = pak.parent().unwrap();
        let dir = paks.join(MANAGED);
        let external = paks.join("other.pak");
        fs::write(&external, b"external")?;
        let direct = root.join("MyMod.PAK");
        fs::write(&direct, b"one")?;
        let zip = archive(
            root,
            &["A/a.pak", "B/b.PAK", "B/b.utoc", "B/b.ucas", "readme.txt"],
        )?;
        assert_eq!(apply(&pak, &[zip, direct.clone()])?, 5);
        assert_eq!(fs::read(dir.join("a.pak"))?, b"A/a.pak");
        assert_eq!(fs::read(dir.join("b.PAK"))?, b"B/b.PAK");
        assert_eq!(fs::read(dir.join("b.utoc"))?, b"B/b.utoc");
        assert_eq!(fs::read(dir.join("b.ucas"))?, b"B/b.ucas");
        assert!(!dir.join("readme.txt").exists());
        fs::write(&direct, b"two")?;
        assert_eq!(apply(&pak, &[direct.clone()])?, 1);
        assert!(!dir.join("a.pak").exists());
        assert_eq!(fs::read(dir.join("MyMod.PAK"))?, b"two");
        assert_eq!(
            apply(&pak, &[archive(root, &["only.utoc", "only.ucas"])?])?,
            2
        );
        assert_eq!(apply(&pak, &[])?, 0);
        assert_eq!(apply(&pak, &[])?, 0);
        assert!(!dir.exists());
        assert_eq!(fs::read(direct)?, b"two");
        assert_eq!(fs::read(pak)?, b"game");
        assert_eq!(fs::read(external)?, b"external");
        Ok(())
    }

    #[test]
    fn invalid_archives_leave_prior_install_intact() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let pak = game(root)?;
        let dir = pak.parent().unwrap().join(MANAGED);
        let first = archive(root, &["original.pak"])?;
        assert_eq!(apply(&pak, &[first])?, 1);
        for bad in [
            "../escape.pak",
            "..\\escape.pak",
            "/root.pak",
            "C:/abs.pak",
            "x:stream.pak",
            "NUL.pak",
            "other/NEW.PAK",
            "install.bat",
            "x.PS1",
            "mod.lua",
            "setup.exe",
            "plugin.DLL",
            "a.utoc",
            "a.ucas",
            SENTINEL,
        ] {
            let zip = archive(root, &["new.pak", bad])?;
            assert!(apply(&pak, &[zip]).is_err(), "accepted {bad}");
            assert_eq!(fs::read(dir.join("original.pak"))?, b"original.pak");
            assert!(!dir.join("new.pak").exists());
        }
        let zip = archive(root, &["readme.txt"])?;
        assert!(apply(&pak, &[zip]).is_err());
        let zip = archive(root, &["a.utoc", "b.ucas"])?;
        assert!(apply(&pak, &[zip]).is_err());
        let link = root.join("link.zip");
        let mut zip = ZipWriter::new(File::create(&link)?);
        zip.add_symlink("link.pak", "original.pak", FileOptions::default())?;
        zip.finish()?;
        assert!(apply(&pak, &[link]).is_err());
        Ok(())
    }

    #[test]
    fn refuses_collisions_and_unowned_or_changed_deployments() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let pak = game(root)?;
        let paks = pak.parent().unwrap();
        let dir = paks.join(MANAGED);
        let direct = root.join("mod.pak");
        fs::write(&direct, b"abc")?;
        let mods = std::slice::from_ref(&direct);
        assert!(apply(&pak, &[direct.clone(), archive(root, &["MOD.PAK"])?]).is_err());
        fs::create_dir(paks.join("~mods"))?;
        let external = paks.join("~mods/MOD.PAK");
        fs::write(&external, b"external")?;
        assert!(apply(&pak, mods).is_err());
        assert_eq!(fs::read(&external)?, b"external");
        fs::remove_file(external)?;
        fs::create_dir(&dir)?;
        assert!(apply(&pak, mods).is_err());
        assert!(apply(&pak, &[]).is_err());
        fs::remove_dir(&dir)?;
        apply(&pak, mods)?;
        let extra = dir.join("user.pak");
        fs::write(&extra, b"user")?;
        assert!(apply(&pak, &[]).is_err());
        assert_eq!(fs::read(&extra)?, b"user");
        fs::remove_file(extra)?;
        let installed = dir.join("mod.pak");
        fs::write(&installed, b"xyz")?;
        assert!(apply(&pak, mods).is_err());
        assert!(apply(&pak, &[]).is_err());
        assert_eq!(fs::read(&installed)?, b"xyz");
        fs::write(&installed, b"abc")?;
        fs::write(dir.join(MANIFEST), b"{}")?;
        assert!(apply(&pak, &[]).is_err());
        assert!(installed.exists());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn refuses_linked_sources_and_deployments() -> Result<()> {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let pak = game(root)?;
        let dir = pak.parent().unwrap().join(MANAGED);
        let source = root.join("source.pak");
        symlink(&pak, &source)?;
        assert!(apply(&pak, &[source]).is_err());
        symlink(root, &dir)?;
        assert!(apply(&pak, &[]).is_err());
        assert!(dir.is_symlink());
        assert_eq!(fs::read(pak)?, b"game");
        Ok(())
    }
}
