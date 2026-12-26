//! Two-phase local mod moves. Save the new path before calling `finish`.

use std::fs::Metadata;
use std::io::{self, ErrorKind};
use std::path::{Component, Path, PathBuf};

use anyhow::{ensure, Context, Result};
use fs_err as fs;
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;

/// Dropping this leaves both the original and the persistent library file intact.
#[derive(Debug)]
pub struct Prepared {
    path: PathBuf,
    source: PathBuf,
    original: Metadata,
    digest: [u8; 32],
}

impl Prepared {
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Call only after the updated state has been saved successfully.
    pub fn finish(self) -> Result<()> {
        if self.source == self.path {
            return Ok(());
        }

        // Check against the original snapshot, not just against each other:
        // both files could have changed while the caller was saving state.
        let (copy, digest) = snapshot(&self.path)?;
        ensure!(digest == self.digest, "Library copy changed; original kept");
        let (source, digest) = snapshot(&self.source)?;
        ensure!(
            digest == self.digest && unchanged(&self.original, &source),
            "Source changed; original kept"
        );
        ensure!(
            unchanged(&copy, &regular_file(&self.path)?),
            "Library copy changed; original kept"
        );
        if fs::canonicalize(&self.source)? != fs::canonicalize(&self.path)? {
            ensure!(
                unchanged(&source, &regular_file(&self.source)?),
                "Source changed; original kept"
            );
            fs::remove_file(&self.source)?;
        }
        Ok(())
    }
}

// Check ancestors too, before creating any missing library directories. `is_symlink`
// on Path alone would miss dangling links and hide metadata errors.
fn check_links(path: &Path) -> Result<()> {
    let mut part = PathBuf::new();
    for component in path.components() {
        part.push(component);
        if !matches!(component, Component::Normal(_)) {
            continue;
        }
        let metadata = match fs::symlink_metadata(&part) {
            Ok(metadata) => metadata,
            Err(err) if err.kind() == ErrorKind::NotFound => continue,
            Err(err) => return Err(err.into()),
        };
        ensure!(!is_link(&metadata), "Refusing link: {}", part.display());
    }
    Ok(())
}

#[cfg(windows)]
fn is_link(metadata: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    // FILE_ATTRIBUTE_REPARSE_POINT includes directory junctions.
    metadata.file_attributes() & 0x400 != 0
}

#[cfg(not(windows))]
fn is_link(metadata: &Metadata) -> bool {
    metadata.is_symlink()
}

fn regular_file(path: &Path) -> Result<Metadata> {
    check_links(path)?;
    let metadata = fs::symlink_metadata(path)?;
    ensure!(metadata.is_file(), "Not a regular file: {}", path.display());
    Ok(metadata)
}

fn unchanged(before: &Metadata, after: &Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if before.dev() != after.dev() || before.ino() != after.ino() {
            return false;
        }
    }
    before.len() == after.len()
        && before.modified().ok() == after.modified().ok()
        && before.created().ok() == after.created().ok()
}

fn snapshot(path: &Path) -> Result<(Metadata, [u8; 32])> {
    let before = regular_file(path)?;
    let mut hasher = Sha256::new();
    let bytes = io::copy(&mut fs::File::open(path)?, &mut hasher)?;
    ensure!(
        bytes == before.len() && unchanged(&before, &regular_file(path)?),
        "File changed while reading: {}",
        path.display()
    );
    Ok((before, hasher.finalize().into()))
}

/// Prepare a verified library file without removing or overwriting any mod.
pub fn prepare(source: &Path, folder: &Path) -> Result<Prepared> {
    ensure!(!folder.as_os_str().is_empty(), "Choose a library folder");
    ensure!(
        source
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| {
                ext.eq_ignore_ascii_case("pak") || ext.eq_ignore_ascii_case("zip")
            }),
        "Expected a local .pak or .zip file"
    );
    #[cfg(windows)]
    ensure!(
        !source.file_name().unwrap().to_string_lossy().contains(':'),
        "Expected a file, not an alternate data stream"
    );
    // Keep relative paths stable even if the working directory changes before finish.
    let cwd = std::env::current_dir()?;
    let source = cwd.join(source);
    let folder = cwd.join(folder);
    let (original, digest) = snapshot(&source)?;
    check_links(&folder)?;
    fs::create_dir_all(&folder)?;
    let path = if fs::canonicalize(source.parent().unwrap())? == fs::canonicalize(&folder)? {
        source.clone()
    } else {
        library_copy(&source, &folder, original.len(), digest)?
    };
    Ok(Prepared {
        path,
        source,
        original,
        digest,
    })
}

fn library_copy(source: &Path, folder: &Path, len: u64, digest: [u8; 32]) -> Result<PathBuf> {
    let ext = source.extension().unwrap();
    let mut path = folder.join(source.file_name().unwrap());
    check_links(&path)?;

    // Reuse renamed duplicates too, but never substitute a ZIP for a PAK.
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let candidate = entry.path();
        if !candidate
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case(ext))
        {
            continue;
        }
        let metadata = entry.metadata()?;
        if metadata.is_file()
            && !is_link(&metadata)
            && metadata.len() == len
            && snapshot(&candidate)?.1 == digest
        {
            return Ok(candidate);
        }
    }

    let mut staged = NamedTempFile::new_in(folder).context("Creating local mod copy")?;
    io::copy(&mut fs::File::open(source)?, &mut staged)?;
    staged.as_file().sync_all()?;
    ensure!(
        snapshot(staged.path())?.1 == digest,
        "Local mod copy failed verification"
    );

    // Publish only complete files. A concurrent import can win the name even
    // after the directory scan, so never use an overwriting rename here.
    let mut number = 1u64;
    loop {
        match staged.persist_noclobber(&path) {
            Ok(_) => return Ok(path),
            Err(err) if err.error.kind() == ErrorKind::AlreadyExists => {
                staged = err.file;
                check_links(&path)?;
                let mut name = source.file_stem().unwrap().to_owned();
                name.push(format!(" ({number})."));
                name.push(ext);
                path = folder.join(name);
                number += 1;
            }
            Err(err) => return Err(err.error).context("Saving local mod copy"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn dropping_keeps_both_files_and_retry_reuses_the_copy() -> Result<()> {
        let dir = tempdir()?;
        let source = dir.path().join("mod.PaK");
        let folder = dir.path().join("mods/library");
        fs::write(&source, b"first")?;
        let prepared = prepare(&source, &folder)?;
        let path = prepared.path().to_owned();
        assert_eq!(path, folder.join("mod.PaK"));
        drop(prepared);
        assert_eq!(fs::read(&source)?, b"first");
        assert_eq!(fs::read(&path)?, b"first");
        let retry = prepare(&source, &folder)?;
        assert_eq!(retry.path(), path);
        retry.finish()?;
        assert!(!source.exists());
        assert_eq!(fs::read(&path)?, b"first");
        assert_eq!(fs::read_dir(&folder)?.count(), 1);
        Ok(())
    }

    #[test]
    fn collisions_duplicates_and_files_already_in_library() -> Result<()> {
        let dir = tempdir()?;
        let folder = dir.path().join("library");
        fs::create_dir(&folder)?;
        let source = dir.path().join("mod.ZIP");
        let existing = folder.join("mod.ZIP");
        fs::write(&existing, b"old")?;
        fs::write(folder.join("other.pak"), b"new")?;
        fs::write(&source, b"new")?;
        let prepared = prepare(&source, &folder)?;
        let path = prepared.path().to_owned();
        assert_eq!(path, folder.join("mod (1).ZIP"));
        prepared.finish()?;
        let renamed = dir.path().join("renamed.zip");
        fs::write(&renamed, b"new")?;
        let duplicate = prepare(&renamed, &folder)?;
        assert_eq!(duplicate.path(), path);
        duplicate.finish()?;
        assert!(!renamed.exists());
        prepare(&path, &folder.join("."))?.finish()?;
        assert_eq!(fs::read(path)?, b"new");
        assert_eq!(fs::read(existing)?, b"old");
        Ok(())
    }

    #[test]
    fn changes_to_either_or_both_files_prevent_deletion() -> Result<()> {
        for (change_source, change_copy) in [(true, false), (false, true), (true, true)] {
            let dir = tempdir()?;
            let source = dir.path().join("mod.pak");
            fs::write(&source, b"old")?;
            let prepared = prepare(&source, &dir.path().join("library"))?;
            if change_source {
                fs::write(&source, b"new")?;
            }
            if change_copy {
                fs::write(prepared.path(), b"new")?;
            }
            assert!(prepared.finish().is_err());
            assert_eq!(
                fs::read(source)?,
                if change_source { b"new" } else { b"old" }
            );
        }
        Ok(())
    }

    #[test]
    fn missing_library_copy_keeps_source() -> Result<()> {
        let dir = tempdir()?;
        let source = dir.path().join("mod.zip");
        fs::write(&source, b"original")?;
        let prepared = prepare(&source, &dir.path().join("library"))?;
        fs::remove_file(prepared.path())?;
        assert!(prepared.finish().is_err());
        assert_eq!(fs::read(source)?, b"original");
        Ok(())
    }

    #[test]
    fn rejects_unsupported_and_missing_files() -> Result<()> {
        let dir = tempdir()?;
        let folder = dir.path().join("library");
        let bad = dir.path().join("mod.pak.exe");
        fs::write(&bad, b"bad")?;
        assert!(prepare(&bad, &folder).is_err());
        assert!(prepare(&dir.path().join("missing.zip"), &folder).is_err());
        let directory = dir.path().join("folder.zip");
        fs::create_dir(&directory)?;
        assert!(prepare(&directory, &folder).is_err());
        assert!(!folder.exists());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn rejects_links_before_copy_and_before_removal() -> Result<()> {
        use std::os::unix::fs::symlink;
        let dir = tempdir()?;
        let folder = dir.path().join("library");
        let source = dir.path().join("mod.pak");
        fs::write(&source, b"mod")?;
        let link = dir.path().join("link.pak");
        symlink(&source, &link)?;
        assert!(prepare(&link, &folder).is_err());
        symlink(dir.path(), &folder)?;
        assert!(prepare(&source, &folder.join("subdir")).is_err());
        fs::remove_file(&folder)?;
        fs::create_dir(&folder)?;
        let target = folder.join("mod.pak");
        symlink(&source, &target)?;
        assert!(prepare(&source, &folder).is_err());
        fs::remove_file(&target)?;
        let prepared = prepare(&source, &folder)?;
        fs::remove_file(&target)?;
        symlink(&source, &target)?;
        assert!(prepared.finish().is_err());
        assert_eq!(fs::read(&source)?, b"mod");
        fs::remove_file(&target)?;
        let prepared = prepare(&source, &folder)?;
        fs::remove_file(&source)?;
        symlink(&target, &source)?;
        assert!(prepared.finish().is_err());
        assert!(source.is_symlink());
        assert_eq!(fs::read(target)?, b"mod");
        Ok(())
    }
}
