pub mod server_list;

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GameMode {
    #[default]
    Drg,
    RogueCore,
}

impl GameMode {
    pub fn short_label(self) -> &'static str {
        match self {
            Self::Drg => "DRG",
            Self::RogueCore => "DRG:RC",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Drg => "Deep Rock Galactic",
            Self::RogueCore => "DRG: Rogue Core",
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            Self::Drg => Self::RogueCore,
            Self::RogueCore => Self::Drg,
        }
    }

    pub fn steam_launch_url(self, rc_app_id_hint: Option<u32>) -> String {
        match self {
            Self::Drg => format!("steam://rungameid/{DRG_STEAM_APP_ID}"),
            Self::RogueCore => {
                format!(
                    "steam://rungameid/{}",
                    rc_app_id_hint.unwrap_or(ROGUE_CORE_RELEASE_APP_ID)
                )
            }
        }
    }
}

pub const DRG_STEAM_APP_ID: u32 = 548430;
pub const ROGUE_CORE_RELEASE_APP_ID: u32 = 2605790;
pub const ROGUE_CORE_PLAYTEST_APP_ID: u32 = 2860770;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DRGInstallationType {
    Steam,
    Xbox,
}

impl DRGInstallationType {
    pub fn from_exe_path() -> Result<Self> {
        let exe_name = std::env::current_exe()
            .context("could not determine running exe")?
            .file_name()
            .context("failed to get exe path")?
            .to_string_lossy()
            .to_lowercase();
        Ok(match exe_name.as_str() {
            "fsd-win64-shipping.exe" => Self::Steam,
            "fsd-wingdk-shipping.exe" => Self::Xbox,
            _ => bail!("unrecognized exe file name: {exe_name}"),
        })
    }
}

impl DRGInstallationType {
    pub fn from_pak_path<P: AsRef<Path>>(pak: P) -> Result<Self> {
        let pak_name = pak
            .as_ref()
            .file_name()
            .context("failed to get pak file name")?
            .to_string_lossy()
            .to_lowercase();
        Ok(match pak_name.as_str() {
            "fsd-windowsnoeditor.pak" => Self::Steam,
            "fsd-wingdk.pak" => Self::Xbox,
            _ => bail!("unrecognized pak file name: {pak_name}"),
        })
    }
    pub fn binaries_directory_name(&self) -> &'static str {
        match self {
            Self::Steam => "Win64",
            Self::Xbox => "WinGDK",
        }
    }
    pub fn main_pak_name(&self) -> &'static str {
        match self {
            Self::Steam => "FSD-WindowsNoEditor.pak",
            Self::Xbox => "FSD-WinGDK.pak",
        }
    }
    pub fn hook_dll_name(&self) -> &'static str {
        match self {
            Self::Steam => "x3daudio1_7.dll",
            Self::Xbox => "d3d9.dll",
        }
    }
}

#[derive(Debug, Clone)]
pub struct DRGInstallation {
    pub root: PathBuf,
    pub installation_type: DRGInstallationType,
}

impl DRGInstallation {
    /// Returns first DRG installation found. Only supports Steam version
    /// TODO locate Xbox version
    pub fn find() -> Option<Self> {
        steamlocate::SteamDir::locate()
            .and_then(|mut steamdir| {
                steamdir
                    .app(&548430)
                    .map(|a| a.path.join("FSD/Content/Paks/FSD-WindowsNoEditor.pak"))
            })
            .and_then(|path| Self::from_pak_path(path).ok())
    }
    pub fn from_pak_path<P: AsRef<Path>>(pak: P) -> Result<Self> {
        let root = pak
            .as_ref()
            .parent()
            .and_then(Path::parent)
            .and_then(Path::parent)
            .context("failed to get pak parent directory")?
            .to_path_buf();
        Ok(Self {
            root,
            installation_type: DRGInstallationType::from_pak_path(pak)?,
        })
    }
    pub fn binaries_directory(&self) -> PathBuf {
        self.root
            .join("Binaries")
            .join(self.installation_type.binaries_directory_name())
    }
    pub fn paks_path(&self) -> PathBuf {
        self.root.join("Content").join("Paks")
    }
    pub fn main_pak(&self) -> PathBuf {
        self.root
            .join("Content")
            .join("Paks")
            .join(self.installation_type.main_pak_name())
    }
    pub fn modio_directory(&self) -> Option<PathBuf> {
        match self.installation_type {
            DRGInstallationType::Steam => {
                #[cfg(target_os = "windows")]
                {
                    Some(PathBuf::from("C:\\Users\\Public\\mod.io\\2475"))
                }
                #[cfg(target_os = "linux")]
                {
                    steamlocate::SteamDir::locate().map(|s| {
                        s.path.join(
                            "steamapps/compatdata/548430/pfx/drive_c/users/Public/mod.io/2475",
                        )
                    })
                }
            }
            DRGInstallationType::Xbox => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RcInstallation {
    pub root: PathBuf,
    pub steam_app_id: Option<u32>,
}

impl RcInstallation {
    pub fn find() -> Option<Self> {
        let mut steamdir = steamlocate::SteamDir::locate()?;
        for app_id in [ROGUE_CORE_RELEASE_APP_ID, ROGUE_CORE_PLAYTEST_APP_ID] {
            if let Some(app) = steamdir.app(&app_id) {
                let candidate = app.path.join("RogueCore/Content/Paks/RogueCore-Windows.pak");
                if candidate.is_file() {
                    if let Ok(mut install) = Self::from_pak_path(&candidate) {
                        install.steam_app_id = Some(app_id);
                        return Some(install);
                    }
                }
            }
        }
        None
    }

    pub fn from_pak_path<P: AsRef<Path>>(pak: P) -> Result<Self> {
        let path = pak.as_ref();
        if path.is_dir() {
            let direct = path.join("Content/Paks/RogueCore-Windows.pak");
            if direct.is_file() {
                return Self::from_pak_path(direct);
            }
            let nested = path.join("RogueCore/Content/Paks/RogueCore-Windows.pak");
            if nested.is_file() {
                return Self::from_pak_path(nested);
            }
            bail!(
                "could not find RogueCore-Windows.pak under {}",
                path.display()
            );
        }
        let pak_name = path
            .file_name()
            .context("failed to get Rogue Core pak file name")?
            .to_string_lossy()
            .to_lowercase();
        if pak_name != "roguecore-windows.pak" {
            bail!("unrecognized Rogue Core pak file name: {pak_name}");
        }
        let root = path
            .parent()
            .and_then(Path::parent)
            .and_then(Path::parent)
            .context("failed to get Rogue Core pak parent directory")?
            .to_path_buf();
        Ok(Self {
            root,
            steam_app_id: None,
        })
    }

    pub fn binaries_directory(&self) -> PathBuf {
        self.root.join("Binaries").join("Win64")
    }

    pub fn paks_path(&self) -> PathBuf {
        self.root.join("Content").join("Paks")
    }

    pub fn main_pak(&self) -> PathBuf {
        self.paks_path().join("RogueCore-Windows.pak")
    }

    pub fn mod_pak(&self) -> PathBuf {
        self.paks_path().join(self.mod_pak_name())
    }

    pub fn mod_pak_name(&self) -> &'static str {
        "RogueCore-Windows_Mods.pak"
    }

    pub fn content_prefix(&self) -> &'static str {
        "RogueCore"
    }
}