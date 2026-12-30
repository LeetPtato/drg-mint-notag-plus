pub mod file;
pub mod http;
pub mod modio;

use crate::error::IntegrationError;
use crate::state::config::ConfigWrapper;

use anyhow::{Context, Result};
use fs_err as fs;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::Sender;
use tracing::info;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::{Read, Seek};
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

type Providers = RwLock<HashMap<&'static str, Arc<dyn ModProvider>>>;

pub type ProviderCache = Arc<RwLock<ConfigWrapper<VersionAnnotatedCache>>>;

#[obake::versioned]
#[obake(version("0.0.0"))]
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Cache {
    cache: HashMap<String, Box<dyn ModProviderCache>>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "version")]
pub enum VersionAnnotatedCache {
    #[serde(rename = "0.0.0")]
    V0_0_0(Cache!["0.0.0"]),
}

impl Default for VersionAnnotatedCache {
    fn default() -> Self {
        VersionAnnotatedCache::V0_0_0(Default::default())
    }
}

impl Deref for VersionAnnotatedCache {
    type Target = Cache!["0.0.0"];

    fn deref(&self) -> &Self::Target {
        match self {
            VersionAnnotatedCache::V0_0_0(c) => c,
        }
    }
}

impl DerefMut for VersionAnnotatedCache {
    fn deref_mut(&mut self) -> &mut Self::Target {
        match self {
            VersionAnnotatedCache::V0_0_0(c) => c,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum MaybeVersionedCache {
    Versioned(VersionAnnotatedCache),
    Legacy(Cache!["0.0.0"]),
}

impl Default for MaybeVersionedCache {
    fn default() -> Self {
        MaybeVersionedCache::Versioned(Default::default())
    }
}

pub struct ModStore {
    providers: Providers,
    cache: ProviderCache,
    blob_cache: BlobCache,
    metadata_revision: AtomicU64,
}

impl ModStore {
    pub fn new<P: AsRef<Path>>(
        cache_path: P,
        parameters: &HashMap<String, HashMap<String, String>>,
    ) -> Result<Self> {
        let providers = inventory::iter::<ProviderFactory>()
            .flat_map(|f| {
                let params = parameters.get(f.id).cloned().unwrap_or_default();
                f.parameters
                    .iter()
                    .all(|p| params.contains_key(p.id))
                    .then(|| ((f.new)(&params).map(|p| (f.id, p))))
            })
            .collect::<Result<HashMap<_, _>>>()?;

        let cache_metadata_path = cache_path.as_ref().join("cache.json");

        let cache = read_cache_metadata_or_default(&cache_metadata_path)?;
        let cache = ConfigWrapper::new(&cache_metadata_path, cache);
        cache.save().unwrap();

        Ok(Self {
            providers: RwLock::new(providers),
            cache: Arc::new(RwLock::new(cache)),
            blob_cache: BlobCache::new(cache_path.as_ref().join("blobs")),
            metadata_revision: AtomicU64::new(1),
        })
    }

    pub fn metadata_revision(&self) -> u64 {
        self.metadata_revision.load(Ordering::Relaxed)
    }

    pub fn bump_metadata_revision(&self) {
        self.metadata_revision.fetch_add(1, Ordering::Relaxed);
    }

    pub fn get_provider_factories() -> impl Iterator<Item = &'static ProviderFactory> {
        inventory::iter::<ProviderFactory>()
    }

    pub fn add_provider(
        &self,
        provider_factory: &ProviderFactory,
        parameters: &HashMap<String, String>,
    ) -> Result<()> {
        let provider = (provider_factory.new)(parameters)?;
        self.providers
            .write()
            .unwrap()
            .insert(provider_factory.id, provider);
        Ok(())
    }

    pub async fn add_provider_checked(
        &self,
        provider_factory: &ProviderFactory,
        parameters: &HashMap<String, String>,
    ) -> Result<()> {
        let provider = (provider_factory.new)(parameters)?;
        provider.check().await?;
        self.providers
            .write()
            .unwrap()
            .insert(provider_factory.id, provider);
        Ok(())
    }

    pub fn get_provider(&self, url: &str) -> Result<Arc<dyn ModProvider>> {
        let factory = inventory::iter::<ProviderFactory>()
            .find(|f| (f.can_provide)(url))
            .with_context(|| format!("Could not find mod provider for {:?}", url))?;
        let lock = self.providers.read().unwrap();
        Ok(match lock.get(factory.id) {
            Some(e) => e.clone(),
            None => {
                return Err(IntegrationError::NoProvider {
                    url: url.to_string(),
                    factory,
                }
                .into())
            }
        })
    }

    pub async fn resolve_mods(
        &self,
        mods: &[ModSpecification],
        update: bool,
    ) -> Result<HashMap<ModSpecification, ModInfo>> {
        use futures::stream::{self, StreamExt, TryStreamExt};

        let mut to_resolve = mods.iter().cloned().collect::<HashSet<ModSpecification>>();
        let mut mods_map = HashMap::new();

        // used to deduplicate dependencies from mods already present in the mod list
        let mut precise_mod_specs = HashSet::new();

        while !to_resolve.is_empty() {
            for (u, m) in stream::iter(
                to_resolve
                    .iter()
                    .map(|u| self.resolve_mod(u.to_owned(), update)),
            )
            .boxed()
            .buffer_unordered(5)
            .try_collect::<Vec<_>>()
            .await?
            {
                precise_mod_specs.insert(m.spec.clone());
                mods_map.insert(u, m);
                to_resolve.clear();
                for m in mods_map.values() {
                    for d in &m.suggested_dependencies {
                        if !precise_mod_specs.contains(d) {
                            to_resolve.insert(d.clone());
                        }
                    }
                }
            }
        }

        Ok(mods_map)
    }

    pub async fn resolve_mod(
        &self,
        original_spec: ModSpecification,
        update: bool,
    ) -> Result<(ModSpecification, ModInfo)> {
        let mut spec = original_spec.clone();
        loop {
            match self
                .get_provider(&spec.url)?
                .resolve_mod(&spec, update, self.cache.clone(), &self.blob_cache)
                .await?
            {
                ModResponse::Resolve(m) => {
                    self.bump_metadata_revision();
                    return Ok((original_spec, m));
                }
                ModResponse::Redirect(redirected_spec) => spec = redirected_spec,
            };
        }
    }

    pub async fn fetch_mods(
        &self,
        mods: &[&ModResolution],
        update: bool,
        tx: Option<Sender<FetchProgress>>,
    ) -> Result<Vec<PathBuf>> {
        use futures::stream::{self, StreamExt, TryStreamExt};

        stream::iter(
            mods.iter()
                .map(|res| self.fetch_mod(res, update, tx.clone())),
        )
        .boxed() // without this the future becomes !Send https://github.com/rust-lang/rust/issues/104382
        .buffer_unordered(5)
        .try_collect::<Vec<_>>()
        .await
    }

    pub async fn fetch_mods_ordered(
        &self,
        mods: &[&ModResolution],
        update: bool,
        tx: Option<Sender<FetchProgress>>,
    ) -> Result<Vec<PathBuf>> {
        use futures::stream::{self, StreamExt, TryStreamExt};

        stream::iter(
            mods.iter()
                .map(|res| self.fetch_mod(res, update, tx.clone())),
        )
        .boxed() // without this the future becomes !Send https://github.com/rust-lang/rust/issues/104382
        .buffered(5)
        .try_collect::<Vec<_>>()
        .await
    }

    pub async fn fetch_mod(
        &self,
        res: &ModResolution,
        update: bool,
        tx: Option<Sender<FetchProgress>>,
    ) -> Result<PathBuf> {
        let path = self
            .get_provider(&res.url)?
            .fetch_mod(
                res,
                update,
                self.cache.clone(),
                &self.blob_cache.clone(),
                tx,
            )
            .await?;
        self.bump_metadata_revision();
        Ok(path)
    }

    pub async fn update_cache(&self) -> Result<HashSet<u32>> {
        self.update_cache_with_options(false).await
    }

    pub async fn update_cache_with_options(&self, strict: bool) -> Result<HashSet<u32>> {
        self.blob_cache.clear_timestamps();
        let providers = self.providers.read().unwrap().clone();
        let mut pending_updates = HashSet::new();
        for (name, provider) in providers.iter() {
            info!("updating cache for {name} provider");
            let updated = provider
                .update_cache_with_options(self.cache.clone(), &self.blob_cache, strict)
                .await?;
            pending_updates.extend(updated);
        }
        self.bump_metadata_revision();
        Ok(pending_updates)
    }

    pub fn archive_unused_mods(
        &self,
        referenced_urls: &BTreeSet<String>,
        data_dir: &Path,
    ) -> Result<usize> {
        let archived =
            modio::archive_unused_modio_cache(referenced_urls, &self.cache, data_dir)?;
        if archived > 0 {
            self.bump_metadata_revision();
        }
        Ok(archived)
    }

    pub fn has_pending_update(
        &self,
        spec: &ModSpecification,
        pending_modio_ids: &HashSet<u32>,
    ) -> bool {
        if pending_modio_ids.is_empty() {
            return false;
        }
        modio::is_mod_update_pending(&spec.url, pending_modio_ids, &self.cache, &self.blob_cache)
    }

    pub fn retain_pending_updates(&self, pending_modio_ids: &mut HashSet<u32>) {
        pending_modio_ids
            .retain(|&id| !modio::is_latest_modfile_downloaded(id, &self.cache, &self.blob_cache));
    }

    pub fn get_mod_info(&self, spec: &ModSpecification) -> Option<ModInfo> {
        self.get_provider(&spec.url)
            .ok()?
            .get_mod_info(spec, self.cache.clone(), &self.blob_cache)
    }

    /// Non-blocking variant for UI rendering: never opens `.zip` archives or calls
    /// `fs::metadata` on uncached local mod paths on the UI thread. Returns any local
    /// `PathBuf` whose mtime or `LocalModKind` still needs background probing.
    pub fn get_mod_info_nonblocking(
        &self,
        spec: &ModSpecification,
    ) -> (Option<ModInfo>, Option<PathBuf>) {
        if file::is_local_file_url_in_memory(&spec.url) {
            let path = Path::new(&spec.url);
            let cached_mtime = self.blob_cache.peek_path_mtime(path);
            let cached_kind = self.blob_cache.peek_local_mod_kind(path);
            let needs_probe = (cached_mtime.is_none() || cached_kind.is_none())
                .then(|| path.to_path_buf());
            let info = file::build_file_mod_info(spec, cached_mtime.flatten());
            return (Some(info), needs_probe);
        }
        (self.get_mod_info(spec), None)
    }

    pub fn get_local_mod_kind(&self, path: &Path) -> file::LocalModKind {
        self.blob_cache.get_local_mod_kind(path)
    }

    pub fn peek_local_mod_kind(&self, path: &Path) -> Option<file::LocalModKind> {
        self.blob_cache.peek_local_mod_kind(path)
    }

    pub fn prefetch_local_paths_async(
        self: &Arc<Self>,
        paths: Vec<PathBuf>,
        on_done: impl FnOnce() + Send + 'static,
    ) {
        if paths.is_empty() {
            return;
        }
        let mut to_probe = Vec::new();
        {
            let ts_lock = self.blob_cache.timestamps.read().unwrap();
            let kind_lock = self.blob_cache.local_kinds.read().unwrap();
            let mut inflight = self.blob_cache.in_flight_local.lock().unwrap();
            for p in paths {
                if ts_lock.contains_key(&p) && kind_lock.contains_key(&p) {
                    continue;
                }
                if inflight.insert(p.clone()) {
                    to_probe.push(p);
                }
            }
        }
        if to_probe.is_empty() {
            return;
        }
        let store = Arc::clone(self);
        let work = move || {
            struct InFlightGuard {
                set: Arc<std::sync::Mutex<HashSet<PathBuf>>>,
                paths: Vec<PathBuf>,
            }
            impl Drop for InFlightGuard {
                fn drop(&mut self) {
                    if let Ok(mut lock) = self.set.lock() {
                        for p in &self.paths {
                            lock.remove(p);
                        }
                    }
                }
            }
            let guard = InFlightGuard {
                set: Arc::clone(&store.blob_cache.in_flight_local),
                paths: to_probe,
            };
            for p in &guard.paths {
                let _ = store.blob_cache.get_path_mtime(p);
                let _ = store.blob_cache.get_local_mod_kind(p);
            }
            drop(guard);
            store.bump_metadata_revision();
            on_done();
        };
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn_blocking(work);
        } else {
            std::thread::spawn(work);
        }
    }

    pub fn clear_local_caches(&self) {
        self.blob_cache.clear_timestamps();
        self.bump_metadata_revision();
    }

    pub fn is_pinned(&self, spec: &ModSpecification) -> bool {
        self.get_provider(&spec.url)
            .unwrap()
            .is_pinned(spec, self.cache.clone())
    }

    pub fn get_version_name(&self, spec: &ModSpecification) -> Option<String> {
        self.get_provider(&spec.url)
            .unwrap()
            .get_version_name(spec, self.cache.clone())
    }
}

fn read_cache_metadata_or_default(cache_metadata_path: &PathBuf) -> Result<VersionAnnotatedCache> {
    let cache: MaybeVersionedCache = match fs::read(cache_metadata_path) {
        Ok(buf) => {
            let mut dyn_value = serde_json::from_slice::<serde_json::Value>(&buf)
                .context("failed to deserialize cache metadata into dynamic json value")?;
            let obj_map = dyn_value
                .as_object_mut()
                .context("failed to deserialize cache metadata into object map")?;
            let version = obj_map.remove("version");
            if let Some(v) = version
                && let serde_json::Value::String(vs) = v
            {
                match vs.as_str() {
                    "0.0.0" => {
                        // HACK: workaround a serde issue relating to flattening with tags
                        // involving numeric keys in hashmaps, see
                        // <https://github.com/serde-rs/serde/issues/1183>.
                        match serde_json::from_slice::<Cache!["0.0.0"]>(&buf) {
                            Ok(c) => {
                                MaybeVersionedCache::Versioned(VersionAnnotatedCache::V0_0_0(c))
                            }
                            Err(e) => Err(e).context("failed to deserialize cache as v0.0.0")?,
                        }
                    }
                    _ => unimplemented!(),
                }
            } else {
                // HACK: workaround a serde issue relating to flattening with tags involving
                // numeric keys in hashmaps, see <https://github.com/serde-rs/serde/issues/1183>.
                match serde_json::from_slice::<HashMap<String, Box<dyn ModProviderCache>>>(&buf) {
                    Ok(c) => MaybeVersionedCache::Legacy(Cache_v0_0_0 { cache: c }),
                    Err(e) => Err(e).context("failed to deserialize legacy cache")?,
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => MaybeVersionedCache::default(),
        Err(e) => Err(e).context("failed to read `cache.json`")?,
    };

    let cache: VersionAnnotatedCache = match cache {
        MaybeVersionedCache::Versioned(v) => match v {
            VersionAnnotatedCache::V0_0_0(v) => VersionAnnotatedCache::V0_0_0(v),
        },
        MaybeVersionedCache::Legacy(legacy) => VersionAnnotatedCache::V0_0_0(legacy),
    };

    Ok(cache)
}

pub trait ReadSeek: Read + Seek + Send {}
impl<T: Seek + Read + Send> ReadSeek for T {}

#[derive(Debug)]
pub enum FetchProgress {
    Progress {
        resolution: ModResolution,
        progress: u64,
        size: u64,
    },
    Complete {
        resolution: ModResolution,
    },
}
impl FetchProgress {
    pub fn resolution(&self) -> &ModResolution {
        match self {
            FetchProgress::Progress { resolution, .. } => resolution,
            FetchProgress::Complete { resolution, .. } => resolution,
        }
    }
}

/// Whether a mod can be resolved by clients or not
#[derive(Debug, Clone, Eq, Ord, PartialEq, PartialOrd, Hash)]
pub enum ResolvableStatus {
    Unresolvable(String),
    Resolvable,
}

/// Returned from ModStore
#[derive(Debug, Clone)]
pub struct ModInfo {
    pub provider: &'static str,
    pub name: String,
    pub spec: ModSpecification,          // unpinned version
    pub versions: Vec<ModSpecification>, // pinned versions TODO make this a different type
    pub resolution: ModResolution,
    pub suggested_require: bool,
    pub suggested_dependencies: Vec<ModSpecification>, // ModResponse
    pub modio_tags: Option<ModioTags>,                 // only available for mods from mod.io
    pub modio_id: Option<u32>,                         // only available for mods from mod.io
    pub last_updated: Option<u64>, // unix timestamp in seconds when last downloaded/updated on local PC
}

/// Tags from mod.io.
#[derive(Debug, Clone)]
pub struct ModioTags {
    pub qol: bool,
    pub gameplay: bool,
    pub audio: bool,
    pub visual: bool,
    pub framework: bool,
    pub versions: BTreeSet<String>,
    pub required_status: RequiredStatus,
    pub approval_status: ApprovalStatus,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum RequiredStatus {
    RequiredByAll,
    Optional,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum ApprovalStatus {
    Verified,
    Approved,
    Sandbox,
}

/// Returned from ModProvider
#[derive(Debug, Clone)]
pub enum ModResponse {
    Redirect(ModSpecification),
    Resolve(ModInfo),
}

/// Points to a mod, optionally a specific version
#[derive(
    Debug, Clone, Hash, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub struct ModSpecification {
    pub url: String,
}

impl ModSpecification {
    pub fn new(url: String) -> Self {
        Self { url }
    }
    pub fn satisfies_dependency(&self, other: &ModSpecification) -> bool {
        // TODO this hack works surprisingly well but is still a complete hack and should be replaced
        self.url.starts_with(&other.url) || other.url.starts_with(&self.url)
    }
}

/// Points to a specific version of a specific mod
#[derive(Debug, Clone, Eq, Ord, PartialEq, PartialOrd, Hash)]
pub struct ModResolution {
    pub url: String,
    pub status: ResolvableStatus,
}

impl ModResolution {
    fn resolvable(url: String) -> Self {
        Self {
            url,
            status: ResolvableStatus::Resolvable,
        }
    }
    fn unresolvable(url: String, name: String) -> Self {
        Self {
            url,
            status: ResolvableStatus::Unresolvable(name),
        }
    }
    /// Used to get the URL if resolvable or just return the mod name if not
    pub fn get_resolvable_url_or_name(&self) -> &str {
        match &self.status {
            ResolvableStatus::Resolvable => &self.url,
            ResolvableStatus::Unresolvable(name) => name,
        }
    }
}

#[async_trait::async_trait]
pub trait ModProvider: Send + Sync {
    async fn resolve_mod(
        &self,
        spec: &ModSpecification,
        update: bool,
        cache: ProviderCache,
        blob_cache: &BlobCache,
    ) -> Result<ModResponse>;
    async fn fetch_mod(
        &self,
        url: &ModResolution,
        update: bool,
        cache: ProviderCache,
        blob_cache: &BlobCache,
        tx: Option<Sender<FetchProgress>>,
    ) -> Result<PathBuf>;
    async fn update_cache(
        &self,
        cache: ProviderCache,
        blob_cache: &BlobCache,
    ) -> Result<HashSet<u32>>;
    async fn update_cache_with_options(
        &self,
        cache: ProviderCache,
        blob_cache: &BlobCache,
        _strict: bool,
    ) -> Result<HashSet<u32>> {
        self.update_cache(cache, blob_cache).await
    }
    /// Check if provider is configured correctly
    async fn check(&self) -> Result<()>;
    fn get_mod_info(
        &self,
        spec: &ModSpecification,
        cache: ProviderCache,
        blob_cache: &BlobCache,
    ) -> Option<ModInfo>;
    fn is_pinned(&self, spec: &ModSpecification, cache: ProviderCache) -> bool;
    fn get_version_name(&self, spec: &ModSpecification, cache: ProviderCache) -> Option<String>;
}

#[derive(Clone)]
pub struct ProviderFactory {
    pub id: &'static str,
    #[allow(clippy::type_complexity)]
    new: fn(&HashMap<String, String>) -> Result<Arc<dyn ModProvider>>,
    can_provide: fn(&str) -> bool,
    pub parameters: &'static [ProviderParameter<'static>],
}

impl std::fmt::Debug for ProviderFactory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProviderFactory")
            .field("id", &self.id)
            .field("parameters", &self.parameters)
            .finish()
    }
}

#[derive(Debug, Clone)]
pub struct ProviderParameter<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub description: &'a str,
    pub link: Option<&'a str>,
}

#[typetag::serde(tag = "type")]
pub trait ModProviderCache: Sync + Send + std::fmt::Debug {
    fn new() -> Self
    where
        Self: Sized;
    fn as_any(&self) -> &dyn std::any::Any;
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any;
}

impl Cache {
    fn has<T: ModProviderCache + 'static>(&self, id: &str) -> bool {
        self.cache
            .get(id)
            .and_then(|c| c.as_any().downcast_ref::<T>())
            .is_none()
    }

    fn get<T: ModProviderCache + 'static>(&self, id: &str) -> Option<&T> {
        self.cache
            .get(id)
            .and_then(|c| c.as_any().downcast_ref::<T>())
    }

    fn get_mut<T: ModProviderCache + 'static>(&mut self, id: &str) -> &mut T {
        if self.has::<T>(id) {
            self.cache.insert(id.to_owned(), Box::new(T::new()));
        }
        self.cache
            .get_mut(id)
            .and_then(|c| c.as_any_mut().downcast_mut::<T>())
            .unwrap()
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct BlobRef(String);

#[derive(Debug, Clone)]
pub struct BlobCache {
    path: PathBuf,
    timestamps: Arc<RwLock<HashMap<PathBuf, Option<u64>>>>,
    local_kinds: Arc<RwLock<HashMap<PathBuf, file::LocalModKind>>>,
    in_flight_local: Arc<std::sync::Mutex<HashSet<PathBuf>>>,
}

impl BlobCache {
    pub(crate) fn new<P: AsRef<Path>>(path: P) -> Self {
        fs::create_dir(&path).ok();
        Self {
            path: path.as_ref().to_path_buf(),
            timestamps: Default::default(),
            local_kinds: Default::default(),
            in_flight_local: Default::default(),
        }
    }

    pub(crate) fn write(&self, blob: &[u8]) -> Result<BlobRef> {
        use sha2::{Digest, Sha256};

        let mut hasher = Sha256::new();
        hasher.update(blob);
        let hash = hex::encode(hasher.finalize());

        let tmp = self.path.join(format!(".{hash}"));
        let final_path = self.path.join(&hash);
        fs::write(&tmp, blob)?;
        fs::rename(tmp, &final_path)?;

        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .map(|d| d.as_secs());
        self.timestamps
            .write()
            .unwrap()
            .insert(final_path, now_secs);

        Ok(BlobRef(hash))
    }

    fn get_path(&self, blob: &BlobRef) -> Option<PathBuf> {
        let path = self.path.join(&blob.0);
        path.exists().then_some(path)
    }

    pub(crate) fn clear_timestamps(&self) {
        self.timestamps.write().unwrap().clear();
        self.local_kinds.write().unwrap().clear();
    }

    pub(crate) fn peek_local_mod_kind(&self, path: &Path) -> Option<file::LocalModKind> {
        self.local_kinds.read().unwrap().get(path).copied()
    }

    pub(crate) fn get_local_mod_kind(&self, path: &Path) -> file::LocalModKind {
        if let Some(cached) = self.peek_local_mod_kind(path) {
            return cached;
        }
        let kind = file::classify_local_mod(path);
        self.local_kinds
            .write()
            .unwrap()
            .insert(path.to_path_buf(), kind);
        kind
    }

    pub(crate) fn get_blob_mtime(&self, blob: &BlobRef) -> Option<u64> {
        let path = self.path.join(&blob.0);
        self.get_path_mtime(&path)
    }

    pub(crate) fn peek_path_mtime(&self, path: &Path) -> Option<Option<u64>> {
        self.timestamps.read().unwrap().get(path).copied()
    }

    pub(crate) fn get_path_mtime(&self, path: &Path) -> Option<u64> {
        if let Some(cached) = self.peek_path_mtime(path) {
            return cached;
        }
        let mtime = match fs::metadata(path) {
            Ok(meta) if meta.is_dir() => file::dir_max_mtime(path),
            Ok(meta) => meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs()),
            Err(_) => None,
        };
        self.timestamps
            .write()
            .unwrap()
            .insert(path.to_path_buf(), mtime);
        mtime
    }
}

inventory::collect!(ProviderFactory);
