//! Manage standalone C++ mods for a user-installed UE4SS runtime.
use crate::state::State;
use anyhow::{ensure, Context, Result};
use std::{
    fs,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

#[derive(Default)]
pub(super) struct Plugins {
    pub(super) open: bool,
    source: Option<PathBuf>,
    name: String,
    trusted: bool,
    message: String,
    mods: Vec<PathBuf>,
    root: Option<PathBuf>,
}

fn mods_root(state: &State) -> Result<PathBuf> {
    let bin = if state.config.libraries.rogue_core {
        let pak = state
            .config
            .libraries
            .rogue_pak
            .as_deref()
            .context("Locate the Rogue Core PAK first")?;
        pak.ancestors()
            .nth(3)
            .context("Invalid game location")?
            .join("Binaries/Win64")
    } else {
        mint_lib::DRGInstallation::from_pak_path(
            state
                .config
                .drg_pak_path
                .as_ref()
                .context("Choose the DRG game PAK in Settings first")?,
        )?
        .binaries_directory()
    };
    for dir in [bin.join("ue4ss"), bin] {
        let mods = dir.join("Mods");
        if mods.is_dir()
            && !mods.is_symlink()
            && (dir.join("UE4SS.dll").is_file()
                || dir.join("UE4SSL.dll").is_file()
                || mods.join("mods.txt").is_file())
        {
            return Ok(mods);
        }
    }
    anyhow::bail!("No UE4SS Mods folder found. Install the game's compatible runtime separately.")
}

fn install(root: &Path, source: &Path, name: &str) -> Result<PathBuf> {
    ensure!(
        !name.is_empty()
            && name.len() <= 80
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
        "Use letters, digits, hyphens and underscores for the mod name"
    );
    ensure!(
        !source.is_symlink()
            && source.is_file()
            && source
                .extension()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.eq_ignore_ascii_case("dll")),
        "Select a DLL file"
    );
    let mut input = fs::File::open(source)?;
    let mut header = [0; 64];
    input.read_exact(&mut header)?;
    ensure!(&header[..2] == b"MZ", "Not a Windows DLL");
    input.seek(SeekFrom::Start(
        u32::from_le_bytes(header[60..].try_into()?) as u64
    ))?;
    input.read_exact(&mut header[..24])?;
    ensure!(
        &header[..6] == b"PE\0\0\x64\x86" && header[23] & 0x20 != 0,
        "Expected a 64-bit Windows DLL"
    );
    input.rewind()?;
    let dest = root.join(name);
    fs::create_dir(&dest)
        .context("Could not create a new plugin folder. Existing mods are not overwritten")?;
    let dir = dest.join("dlls");
    let file = dir.join("main.dll");
    let result = (|| -> Result<()> {
        fs::create_dir(&dir)?;
        let mut staged = tempfile::NamedTempFile::new_in(&dir)?;
        std::io::copy(&mut input, &mut staged)?;
        staged.as_file().sync_all()?;
        staged.persist_noclobber(&file)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_dir(&dir);
        let _ = fs::remove_dir(&dest);
    }
    result?;
    Ok(dest)
}

fn set_marker(dir: &Path, enabled: bool) -> Result<()> {
    ensure!(dir.is_dir() && !dir.is_symlink(), "Invalid mod directory");
    let marker = dir.join("enabled.txt");
    if enabled {
        fs::OpenOptions::new().write(true).create_new(true).open(marker)?;
    } else {
        let meta = marker.symlink_metadata()?;
        ensure!(
            meta.is_file() && meta.len() == 0,
            "Refusing to remove a nonempty or linked marker"
        );
        fs::remove_file(marker)?;
    }
    Ok(())
}

impl Plugins {
    fn refresh(&mut self, root: &Path) -> Result<()> {
        self.mods.clear();
        for entry in fs::read_dir(root)? {
            let path = entry?.path();
            if !path.is_symlink() && path.join("dlls/main.dll").is_file() {
                self.mods.push(path);
            }
        }
        self.mods.sort();
        self.root = Some(root.to_owned());
        Ok(())
    }
    pub(super) fn show(&mut self, ctx: &egui::Context, state: &State) {
        if !self.open {
            return;
        }
        let mut open = true;
        egui::Window::new("DLL mods | UE4SS").open(&mut open).default_width(470.).vscroll(true).show(ctx,|ui| {
            let root=match mods_root(state) { Ok(p)=>p, Err(e)=>{ui.label(e.to_string());return;} };
            if self.root.as_ref()!=Some(&root) || ui.button("Refresh").clicked() {
                if self.root.as_ref()!=Some(&root) { self.source=None;self.trusted=false;self.message.clear(); }
                if let Err(e)=self.refresh(&root){ui.label(e.to_string());return;}
            }
            ui.small(root.display().to_string());
            ui.label("Standalone UE4SS C++ mods only. Close the game first. Plugins apply to every profile for this game.");
            ui.colored_label(ui.visuals().warn_fg_color,"A DLL can run arbitrary code. Only install trusted files. This does not install a loader or check compatibility.");
            if ui.button("Select DLL").clicked() {
                if let Some(file)=rfd::FileDialog::new().add_filter("UE4SS plugin", &["dll"]).pick_file(){
                    self.name=file.file_stem().unwrap_or_default().to_string_lossy().into_owned();
                    self.source=Some(file);self.trusted=false;self.message.clear();
                }
            }
            if let Some(source)=self.source.clone(){
                ui.label(source.display().to_string());
                ui.horizontal(|ui|{ui.label("Mod folder");ui.text_edit_singleline(&mut self.name);});
                ui.checkbox(&mut self.trusted,"I trust this DLL and want it installed");
                if ui.add_enabled(self.trusted,egui::Button::new("Install plugin")).clicked(){
                    self.trusted=false;
                    match install(&root,&source,&self.name){
                        Ok(path)=>{self.mods.push(path);self.source=None;self.message="Installed. Use the marker below to enable it.".into();}
                        Err(e)=>self.message=format!("{e:#}"),
                    }
                }
            }
            ui.label(&self.message);
            ui.separator();
            ui.label("Enable markers (enabled.txt). Removing one does not override mods.txt or remove a DLL.");
            for path in &self.mods {
                let mut enabled=path.join("enabled.txt").exists();
                if ui.checkbox(&mut enabled,path.file_name().unwrap_or_default().to_string_lossy().as_ref()).changed(){
                    self.message=match set_marker(path,enabled){ Ok(())=>"Marker updated. Restart the game.".into(),Err(e)=>e.to_string() };
                }
            }
        });
        self.open = open;
        if !open {
            self.trusted = false;
            self.source = None;
            self.root = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn plugin_install_is_explicit_and_never_replaces_files() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("demo.dll");
        let mut bytes = [0u8; 128];
        fs::write(&source, bytes).unwrap();
        assert!(install(temp.path(), &source, "Demo").is_err());
        bytes[..2].copy_from_slice(b"MZ");
        bytes[60] = 64;
        bytes[64..70].copy_from_slice(b"PE\0\0\x64\x86");
        bytes[87] = 0x20;
        fs::write(&source, bytes).unwrap();
        assert!(install(temp.path(), &source, "../demo").is_err());
        let dir = install(temp.path(), &source, "Demo").unwrap();
        assert!(install(temp.path(), &source, "Demo").is_err());
        assert_eq!(fs::read(dir.join("dlls/main.dll")).unwrap(), bytes);
        let marker = dir.join("enabled.txt");
        assert!(!marker.exists());
        set_marker(&dir, true).unwrap();
        assert!(marker.is_file());
        set_marker(&dir, false).unwrap();
        assert!(!marker.exists());
        fs::write(&marker, "keep").unwrap();
        assert!(set_marker(&dir, false).is_err());
    }
}
