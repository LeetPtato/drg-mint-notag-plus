use super::{collections::Collections, plugins::Plugins, transfer};
use crate::{
    local_library,
    providers::ModSpecification,
    rogue_core,
    state::{LocalMod, ModConfig, ModOrGroup, State},
};
use anyhow::{ensure, Context, Result};
use std::path::{Path, PathBuf};

#[derive(Default)]
pub(super) struct Library {
    notice: String,
    failed: bool,
    job: Option<std::sync::mpsc::Receiver<Result<usize>>>,
}

fn folder(state: &State) -> PathBuf {
    state
        .config
        .libraries
        .folder
        .clone()
        .unwrap_or_else(|| state.dirs.data_dir.join("local-mods"))
}

// Create the folder if needed and show it in the system file manager.
pub(super) fn open_directory(path: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(path)?;
    opener::open(path).map_err(|error| {
        std::io::Error::new(std::io::ErrorKind::Other, error.to_string())
    })
}

pub(super) fn is_archive(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("pak") || e.eq_ignore_ascii_case("zip"))
}

pub(super) fn storage_controls(ui: &mut egui::Ui, state: &mut State) {
    ui.vertical(|ui| {
        let before = state.config.libraries.clone();
        let default_folder = state.dirs.data_dir.join("local-mods");
        let settings = &mut state.config.libraries;
        let mut changed = ui.checkbox(&mut settings.move_local, "Move new local PAKs and ZIPs into my library")
            .on_hover_text("Only files you pick or drop. Removes the original after the new path is saved. Existing entries are not moved.").changed();
        ui.horizontal(|ui| {
            if ui.button("Choose folder").clicked() {
                if let Some(path) = rfd::FileDialog::new().pick_folder() {
                    settings.folder = Some(path);
                    changed = true;
                }
            }
            if ui.button("Use default").clicked() {
                settings.folder = None;
                changed = true;
            }
            let path = settings.folder.as_ref().unwrap_or(&default_folder).clone();
            if ui.button("Open folder").clicked() {
                if let Err(e) = open_directory(&path) {
                    ui.colored_label(ui.visuals().error_fg_color, e.to_string());
                }
            }
            ui.label(path.display().to_string()).on_hover_text(path.display().to_string());
        });
        if changed {
            if let Err(e) = state.config.save() {
                state.config.libraries = before;
                ui.colored_label(ui.visuals().error_fg_color, e.to_string());
            }
        }
    });
}

fn referenced(state: &State, source: &Path) -> bool {
    let same = |p: &Path| p == source || p.canonicalize().ok().as_deref() == Some(source);
    state.config.libraries.rogue_mods.iter().any(|m|same(&m.path)) ||
        state.mod_data.profiles.values().flat_map(|p| &p.mods).any(|m| matches!(m, ModOrGroup::Individual(mc) if !mc.spec.url.contains("://") && same(Path::new(&mc.spec.url)))) ||
        state.mod_data.groups.values().flat_map(|g| &g.mods).any(|m| !m.spec.url.contains("://") && same(Path::new(&m.spec.url)))
}

fn import(state: &mut State, source: &Path) -> Result<()> {
    ensure!(source.is_file() && !source.is_symlink(), "Choose a regular file");
    let path = source.canonicalize()?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .context("Invalid file name")?
        .to_ascii_lowercase();
    ensure!(
        name.ends_with(".zip") || name.ends_with(".pak"),
        "Expected a ZIP or PAK. Use DLL mods for UE4SS plugins."
    );
    ensure!(
        !name.starts_with("fsd-windows")
            && !name.starts_with("fsd-wingdk")
            && !name.starts_with("roguecore-windows")
            && name != "mods_p.pak",
        "Cannot import a game or integration package"
    );
    let rc = state.config.libraries.rogue_core;
    if rc {
        let pak = state
            .config
            .libraries
            .rogue_pak
            .as_ref()
            .context("Select RogueCore/Content/Paks/RogueCore-Windows.pak")?;
        rogue_core::validate(pak)?;
        rogue_core::validate_mod(&path)?;
    } else {
        let mut stream = crate::get_pak_from_data(Box::new(std::fs::File::open(&path)?))?;
        crate::pak_builder()
            .reader(&mut stream)
            .context("Invalid DRG mod PAK")?;
    }
    let relocate = state.config.libraries.move_local && !referenced(state, &path);
    let prepared = if relocate {
        for pak in [
            state.config.drg_pak_path.as_ref(),
            state.config.libraries.rogue_pak.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            if let Some(dir) = pak.parent().and_then(|d| d.canonicalize().ok()) {
                ensure!(
                    !path.starts_with(&dir),
                    "Do not move files from the installed game"
                );
                ensure!(
                    !folder(state)
                        .canonicalize()
                        .unwrap_or_else(|_| folder(state))
                        .starts_with(&dir),
                    "Choose a library outside the game Paks folder"
                );
            }
        }
        Some(local_library::prepare(
            &path,
            &folder(state).join(if rc { "RogueCore" } else { "DRG" }),
        )?)
    } else {
        None
    };
    let dest = prepared.as_ref().map(|p| p.path()).unwrap_or(&path);
    if rc {
        let mods = &mut state.config.libraries.rogue_mods;
        ensure!(
            !mods.iter().any(|m| m.path == dest),
            "Already in the Rogue Core library"
        );
        mods.push(LocalMod {
            path: dest.to_owned(),
            enabled: true,
        });
        if let Err(e) = state.config.save() {
            state.config.libraries.rogue_mods.pop();
            return Err(e);
        }
    } else {
        let spec = ModSpecification::new(dest.to_str().context("Invalid file path")?.to_owned());
        ensure!(
            !state
                .mod_data
                .any_mod(&state.mod_data.active_profile, |m, _| m.spec == spec),
            "Already in this profile"
        );
        state.mod_data.get_active_profile_mut().mods.insert(
            0,
            ModOrGroup::Individual(ModConfig {
                spec,
                required: false,
                enabled: true,
                priority: 0,
            }),
        );
        if let Err(e) = state.mod_data.save() {
            state.mod_data.get_active_profile_mut().mods.remove(0);
            return Err(e);
        }
    }
    if let Some(p) = prepared {
        p.finish().context("Imported but could not remove original")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Dirs;
    use std::fs;

    fn test_root(name: &str) -> Result<(tempfile::TempDir, PathBuf)> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join(name);
        std::fs::create_dir_all(root.join("RogueCore/Content/Paks"))?;
        std::fs::write(
            root.join("RogueCore/Content/Paks/RogueCore-Windows.pak"),
            b"test",
        )?;
        Ok((temp, root))
    }

    #[test]
    fn imported_files_are_isolated_and_persist_after_restart() -> Result<()> {
        let (_temp, root) = test_root("rogue")?;
        let mut state = State::init(Dirs::from_path(&root)?)?;
        let source = root.join("Local.pak");
        fs::write(&source, include_bytes!("../../test_assets/lints/A.pak"))?;
        assert!(!state.config.libraries.move_local);
        import(&mut state, &source)?;
        assert!(source.exists());
        assert!(import(&mut state, &source).is_err());
        state.config.libraries.move_local = true;
        let second = root.join("Other.pak");
        fs::write(&second, include_bytes!("../../test_assets/lints/B.pak"))?;
        import(&mut state, &second)?;
        assert!(!second.exists());
        let managed = folder(&state).join("DRG/Other.pak");
        assert!(managed.is_file());
        state.config.libraries.rogue_core = true;
        state.config.libraries.rogue_pak = Some(root.join("RogueCore/Content/Paks/RogueCore-Windows.pak"));
        state.config.libraries.folder = Some(root.join("custom"));
        let archive = root.join("Nexus.zip");
        {
            use std::io::Write;
            let mut z = zip::ZipWriter::new(fs::File::create(&archive)?);
            z.start_file("RogueCore/Content/Paks/Example_P.pak", zip::write::FileOptions::default())?;
            z.write_all(include_bytes!("../../test_assets/lints/A.pak"))?;
            z.finish()?;
        }
        import(&mut state, &archive)?;
        assert!(!archive.exists());
        let bad = root.join("broken.zip");
        fs::write(&bad, b"invalid")?;
        assert!(import(&mut state, &bad).is_err());
        assert!(bad.exists());
        drop(state);
        let state = State::init(Dirs::from_path(root.clone())?)?;
        assert_eq!(state.mod_data.get_active_profile().mods.len(), 2);
        assert!(state.config.libraries.rogue_core);
        let pak = root.join("RogueCore/Content/Paks/RogueCore-Windows.pak");
        assert_eq!(state.config.libraries.rogue_pak.as_deref(), Some(pak.as_path()));
        assert_eq!(state.config.libraries.rogue_mods.len(), 1);
        let path = &state.config.libraries.rogue_mods[0].path;
        assert_eq!(
            path.canonicalize()?,
            root.join("custom/RogueCore/Nexus.zip").canonicalize()?
        );
        Ok(())
    }
}

impl Library {
    pub(super) fn toolbar(
        &mut self,
        ctx: &egui::Context,
        state: &mut State,
        collections: &mut Collections,
        plugins: &mut Plugins,
        idle: bool,
    ) {
        if let Some(rx) = &self.job {
            use std::sync::mpsc::TryRecvError;
            let result = match rx.try_recv() {
                Ok(result) => Some(result),
                Err(TryRecvError::Disconnected) => Some(Err(anyhow::anyhow!("Installation worker stopped"))),
                Err(TryRecvError::Empty) => None,
            };
            if let Some(result) = result {
                self.failed = result.is_err();
                self.notice = match result {
                    Ok(n) => format!("Applied Rogue Core library: {n} files"),
                    Err(e) => format!("{e:#}"),
                };
                self.job = None;
            } else {
                ctx.request_repaint_after(std::time::Duration::from_millis(150));
            }
        }
        let ready = idle && self.job.is_none();
        egui::TopBottomPanel::top("games").show(ctx, |ui| {
            let mut files = Vec::new();
            ui.add_enabled_ui(ready, |ui| {
                ui.horizontal_wrapped(|ui| {
                    let mut rc = state.config.libraries.rogue_core;
                    ui.selectable_value(&mut rc, false, "DRG");
                    ui.selectable_value(&mut rc, true, "DRG: Rogue Core");
                    if rc != state.config.libraries.rogue_core {
                        state.config.libraries.rogue_core = rc;
                        self.notice.clear();
                        plugins.open = false;
                        collections.open = false;
                        if let Err(e) = state.config.save() {
                            self.failed = true;
                            self.notice = e.to_string();
                        }
                    }
                    ui.separator();
                    if ui.button("Add local files").clicked() {
                        files = rfd::FileDialog::new().add_filter("Mod files", &["zip", "pak"]).pick_files().unwrap_or_default();
                    }
                    if ui.button("DLL mods").clicked() { plugins.open = true; }
                    if !rc {
                        if ui.button("Profiles & groups").clicked() { collections.open = true; }
                        transfer::controls(ui,state);
                    }
                });
                if state.config.libraries.move_local { ui.small("Move on import is on. New files will be removed from their original location after saving."); }
            });
            if ready {
                files.extend(ctx.input(|i| i.raw.dropped_files.iter().filter_map(|f| f.path.clone()).collect::<Vec<_>>()));
                files.retain(|p| is_archive(p));
                if !files.is_empty() {
                    let mut errors = vec![];
                    for f in &files {
                        if let Err(e) = import(state,f) { errors.push(format!("{}: {e:#}",f.file_name().unwrap_or_default().to_string_lossy())); }
                    }
                    self.failed = !errors.is_empty();
                    self.notice = format!("Imported {} of {}. {}",files.len()-errors.len(),files.len(),errors.join("; "));
                }
            }
            if !self.notice.is_empty() {
                ui.horizontal(|ui| {
                    if ui.small_button("Dismiss").clicked() { self.notice.clear(); }
                    let color = if self.failed {ui.visuals().error_fg_color} else {ui.visuals().text_color()};
                    ui.add(egui::Label::new(egui::RichText::new(&self.notice).color(color)).truncate(true)).on_hover_text(&self.notice);
                });
            }
        });
    }

    pub(super) fn rogue_panel(&mut self, ctx: &egui::Context, state: &mut State) {
        egui::CentralPanel::default().show(ctx,|ui| {
            ui.heading("Deep Rock Galactic: Rogue Core");
            ui.label("Drop Nexus ZIPs or PAKs here. Install required dependencies separately. Close the game before applying changes.");
            ui.hyperlink_to("Browse Nexus Mods", "https://www.nexusmods.com/games/deeprockgalacticroguecore");
            if self.job.is_some() { ui.spinner(); ui.label("Applying packages..."); ui.set_enabled(false); }
            ui.collapsing("Local storage", |ui|storage_controls(ui,state));
            ui.separator();
            let settings = &mut state.config.libraries;
            let before = settings.clone();
            let mut changed = false;
            ui.horizontal(|ui| {
                if ui.button("Locate game PAK").clicked() {
                    if let Some(p) = rfd::FileDialog::new().add_filter("RogueCore-Windows.pak", &["pak"]).pick_file() {
                        if p.file_name().and_then(|n|n.to_str()) == Some("RogueCore-Windows.pak") {
                            settings.rogue_pak = Some(p);
                            changed = true;
                        } else {self.failed = true; self.notice = "Select RogueCore/Content/Paks/RogueCore-Windows.pak".into();}
                    }
                }
                ui.label(settings.rogue_pak.as_deref().map(|p|p.display().to_string()).unwrap_or_else(||"RogueCore/Content/Paks/RogueCore-Windows.pak".into()));
            });
            let mut apply = false;
            let mut clear = false;
            ui.horizontal(|ui| {
                let ready = settings.rogue_pak.is_some();
                apply = ui.add_enabled(ready,egui::Button::new("Apply enabled mods")).clicked();
                clear = ui.add_enabled(ready,egui::Button::new("Uninstall managed mods")).clicked();
                ui.label(format!("{} enabled",settings.rogue_mods.iter().filter(|m|m.enabled).count()));
            });
            let mut remove = None;
            egui::ScrollArea::vertical().show(ui,|ui| {
                for (i,m) in settings.rogue_mods.iter_mut().enumerate() {
                    ui.horizontal(|ui| {
                        changed |= ui.checkbox(&mut m.enabled, m.path.file_name().unwrap_or_default().to_string_lossy().as_ref()).on_hover_text(m.path.display().to_string()).changed();
                        if !m.path.is_file() {ui.colored_label(ui.visuals().warn_fg_color, "Missing file");}
                        if ui.small_button("Remove from list").clicked() {remove=Some(i);}
                    });
                }
            });
            if let Some(i) = remove { settings.rogue_mods.remove(i); changed=true; }
            if changed {
                if let Err(e)=state.config.save() {state.config.libraries = before; self.failed=true; self.notice=e.to_string();return;}
            }
            let settings=&state.config.libraries;
            if let Some(pak) = settings.rogue_pak.clone().filter(|_|apply || clear) {
                let mods=settings.rogue_mods.iter().filter(|m|m.enabled && !clear).map(|m|m.path.clone()).collect::<Vec<_>>();
                let (tx,rx)=std::sync::mpsc::channel();
                self.job=Some(rx);
                self.notice.clear();
                std::thread::spawn(move || {let _ = tx.send(rogue_core::apply(&pak,&mods));});
            }
        });
    }
}
