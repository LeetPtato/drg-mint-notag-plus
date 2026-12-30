use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use anyhow::{bail, Result};
use fs_err as fs;
use tokio::sync::mpsc::Sender;

use super::{
    BlobCache, FetchProgress, ModInfo, ModProvider, ModResolution, ModResponse, ModSpecification,
    ProviderCache,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalModKind {
    Pak,
    Zip {
        has_pak: bool,
        has_dll: bool,
        has_js: bool,
    },
    Dll,
    Lua,
    UnpackedDir {
        has_content: bool,
        has_dll: bool,
        has_js: bool,
    },
    Missing,
    Unknown,
}

impl LocalModKind {
    pub fn badge(self) -> Option<&'static str> {
        match self {
            Self::Zip {
                has_pak: true,
                has_dll: true,
                ..
            } => Some("PAK+DLL"),
            Self::Zip {
                has_pak: true,
                has_js: true,
                ..
            } => Some("PAK+JS"),
            Self::Zip {
                has_pak: false,
                has_dll: true,
                has_js: true,
            } => Some("DLL+JS"),
            Self::Zip {
                has_pak: false,
                has_dll: true,
                has_js: false,
            }
            | Self::Dll => Some("DLL"),
            Self::Zip {
                has_pak: false,
                has_dll: false,
                has_js: true,
            } => Some("JS"),
            Self::Lua => Some("LUA"),
            Self::UnpackedDir {
                has_content: true,
                has_dll: true,
                ..
            } => Some("DIR+DLL"),
            Self::UnpackedDir {
                has_content: true,
                has_js: true,
                ..
            } => Some("DIR+JS"),
            Self::UnpackedDir {
                has_content: false,
                has_dll: true,
                ..
            } => Some("DLL"),
            Self::UnpackedDir {
                has_content: false,
                has_js: true,
                ..
            } => Some("JS"),
            Self::UnpackedDir { .. } => Some("DIR"),
            Self::Missing => Some("MISSING"),
            Self::Pak | Self::Zip { .. } | Self::Unknown => None,
        }
    }
}

pub fn classify_local_mod(path: &Path) -> LocalModKind {
    if !path.exists() {
        return LocalModKind::Missing;
    }
    if path.is_dir() {
        let has_content = path.join("Content").is_dir() || path.join("content").is_dir();
        let has_dll = path.join("dll").is_dir()
            && fs::read_dir(path.join("dll"))
                .ok()
                .map(|rd| {
                    rd.flatten().any(|e| {
                        e.path()
                            .extension()
                            .and_then(|x| x.to_str())
                            .map(|x| x.eq_ignore_ascii_case("dll"))
                            .unwrap_or(false)
                    })
                })
                .unwrap_or(false);
        let has_js = path.join("js").join("main.js").is_file();
        return LocalModKind::UnpackedDir {
            has_content,
            has_dll,
            has_js,
        };
    }

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "pak" => LocalModKind::Pak,
        "dll" => LocalModKind::Dll,
        "lua" => LocalModKind::Lua,
        "zip" => {
            let Ok(file) = fs::File::open(path) else {
                return LocalModKind::Unknown;
            };
            let Ok(mut archive) = zip::ZipArchive::new(file) else {
                return LocalModKind::Unknown;
            };
            let mut has_pak = false;
            let mut has_dll = false;
            let mut has_js = false;
            for i in 0..archive.len() {
                if let Ok(entry) = archive.by_index(i) {
                    if !entry.is_file() {
                        continue;
                    }
                    let name = entry.name().replace('\\', "/").to_ascii_lowercase();
                    if name.ends_with(".pak") {
                        has_pak = true;
                    } else if name.ends_with(".dll")
                        && !name.ends_with("/dwmapi.dll")
                        && name != "dwmapi.dll"
                        && !name.ends_with("/ue4ssl.dll")
                        && name != "ue4ssl.dll"
                    {
                        has_dll = true;
                    } else if name.ends_with("js/main.js") {
                        has_js = true;
                    }
                }
            }
            LocalModKind::Zip {
                has_pak,
                has_dll,
                has_js,
            }
        }
        _ => LocalModKind::Unknown,
    }
}

pub(crate) fn dir_max_mtime(path: &Path) -> Option<u64> {
    let mut max_ts: Option<u64> = None;
    let Ok(rd) = fs::read_dir(path) else {
        return None;
    };
    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let p = entry.path();
        let ts = if ft.is_dir() {
            dir_max_mtime(&p)
        } else {
            fs::metadata(&p)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
        };
        if let Some(ts) = ts {
            max_ts = Some(max_ts.map_or(ts, |prev| prev.max(ts)));
        }
    }
    max_ts
}

fn path_last_updated(path: &Path, blob_cache: &BlobCache) -> Option<u64> {
    blob_cache.get_path_mtime(path)
}

pub(crate) fn is_local_file_url_in_memory(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty()
        || trimmed.starts_with("http://")
        || trimmed.starts_with("https://")
        || trimmed.contains("://")
    {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    Path::new(trimmed).is_absolute()
        || lower.ends_with(".pak")
        || lower.ends_with(".zip")
        || lower.ends_with(".dll")
        || lower.ends_with(".lua")
        || trimmed.contains('\\')
        || trimmed.contains('/')
}

pub(crate) fn build_file_mod_info(spec: &ModSpecification, last_updated: Option<u64>) -> ModInfo {
    let path = Path::new(&spec.url);
    let file_name = path
        .file_name()
        .map(|s| s.to_string_lossy().to_string());
    let name = file_name
        .clone()
        .unwrap_or_else(|| spec.url.to_string());
    ModInfo {
        provider: FILE_PROVIDER_ID,
        name,
        spec: spec.clone(),
        versions: vec![],
        resolution: ModResolution::unresolvable(
            path.to_string_lossy().to_string(),
            file_name.unwrap_or_else(|| "unknown".to_string()),
        ),
        suggested_require: false,
        suggested_dependencies: vec![],
        modio_tags: None,
        modio_id: None,
        last_updated,
    }
}

inventory::submit! {
    super::ProviderFactory {
        id: FILE_PROVIDER_ID,
        new: FileProvider::new_provider,
        can_provide: |url| {
            let trimmed = url.trim();
            if trimmed.is_empty()
                || trimmed.starts_with("http://")
                || trimmed.starts_with("https://")
                || trimmed.contains("://")
            {
                return false;
            }
            is_local_file_url_in_memory(trimmed) || Path::new(trimmed).exists()
        },
        parameters: &[],
    }
}

#[derive(Debug)]
pub struct FileProvider {}

impl FileProvider {
    pub fn new_provider(_parameters: &HashMap<String, String>) -> Result<Arc<dyn ModProvider>> {
        Ok(Arc::new(Self::new()))
    }
    pub fn new() -> Self {
        Self {}
    }
}

impl Default for FileProvider {
    fn default() -> Self {
        Self::new()
    }
}

const FILE_PROVIDER_ID: &str = "file";

#[async_trait::async_trait]
impl ModProvider for FileProvider {
    async fn resolve_mod(
        &self,
        spec: &ModSpecification,
        _update: bool,
        _cache: ProviderCache,
        blob_cache: &BlobCache,
    ) -> Result<ModResponse> {
        let path = Path::new(&spec.url);
        let name = path
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| spec.url.to_string());
        Ok(ModResponse::Resolve(ModInfo {
            provider: FILE_PROVIDER_ID,
            name,
            spec: spec.clone(),
            versions: vec![],
            resolution: ModResolution::unresolvable(
                path.to_string_lossy().to_string(),
                path.file_name()
                    .map(|p| p.to_string_lossy().to_string())
                    .unwrap_or_else(|| "unknown".to_string()),
            ),
            suggested_require: false,
            suggested_dependencies: vec![],
            modio_tags: None,
            modio_id: None,
            last_updated: path_last_updated(path, blob_cache),
        }))
    }

    async fn fetch_mod(
        &self,
        res: &ModResolution,
        _update: bool,
        _cache: ProviderCache,
        _blob_cache: &BlobCache,
        tx: Option<Sender<FetchProgress>>,
    ) -> Result<PathBuf> {
        let path = PathBuf::from(&res.url);
        if !path.exists() {
            bail!("Local mod file not found: {}", path.display());
        }
        if let Some(tx) = tx {
            tx.send(FetchProgress::Complete {
                resolution: res.clone(),
            })
            .await
            .ok();
        }
        Ok(path)
    }

    async fn update_cache(
        &self,
        _cache: ProviderCache,
        _blob_cache: &BlobCache,
    ) -> Result<HashSet<u32>> {
        Ok(HashSet::new())
    }

    async fn check(&self) -> Result<()> {
        Ok(())
    }

    fn get_mod_info(
        &self,
        spec: &ModSpecification,
        _cache: ProviderCache,
        blob_cache: &BlobCache,
    ) -> Option<ModInfo> {
        let path = Path::new(&spec.url);
        let name = path
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| spec.url.to_string());
        Some(ModInfo {
            provider: FILE_PROVIDER_ID,
            name,
            spec: spec.clone(),
            versions: vec![],
            resolution: ModResolution::unresolvable(
                path.to_string_lossy().to_string(),
                path.file_name()
                    .map(|p| p.to_string_lossy().to_string())
                    .unwrap_or_else(|| "unknown".to_string()),
            ),
            suggested_require: false,
            suggested_dependencies: vec![],
            modio_tags: None,
            modio_id: None,
            last_updated: path_last_updated(path, blob_cache),
        })
    }

    fn is_pinned(&self, _spec: &ModSpecification, _cache: ProviderCache) -> bool {
        true
    }
    fn get_version_name(&self, _spec: &ModSpecification, _cache: ProviderCache) -> Option<String> {
        Some("Local".to_string())
    }
}
