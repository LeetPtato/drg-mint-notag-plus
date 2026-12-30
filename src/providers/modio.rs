use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(test)]
use mockall::{automock, predicate::*};

use anyhow::{bail, Context, Result};
use fs_err as fs;
use reqwest::{Request, Response};
use reqwest_middleware::{Middleware, Next};
use serde::{de::DeserializeOwned, Deserialize, Deserializer, Serialize};
use task_local_extensions::Extensions;
use tokio::sync::mpsc::Sender;
use tracing::{info, warn};

use crate::error::IntegrationError;

use super::{
    ApprovalStatus, BlobCache, BlobRef, FetchProgress, ModInfo, ModProvider, ModProviderCache,
    ModResolution, ModResponse, ModSpecification, ModioTags, ProviderCache, RequiredStatus,
};

static RE_MOD: OnceLock<regex::Regex> = OnceLock::new();
fn re_mod() -> &'static regex::Regex {
    RE_MOD.get_or_init(|| regex::Regex::new("^https://mod\\.io/g/drg/m/(?P<name_id>[^/#]+)/?(?:#(?:(?P<mod_id>\\d+)(?:/(?P<modfile_id>\\d+))?|[a-z]+))?$").unwrap())
}

fn parse_url(url: &str) -> Result<ModIoModUrl<'_>> {
    let captures = re_mod().captures(url).context("invalid mod.io URL")?;
    let id = |key| captures.name(key).map(|m| m.as_str().parse::<u32>()).transpose();
    Ok(ModIoModUrl {
        name_id: captures.name("name_id").context("missing mod name")?.as_str(),
        mod_id: id("mod_id")?,
        modfile_id: id("modfile_id")?,
    })
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
struct ModIoModUrl<'n> {
    name_id: &'n str,
    mod_id: Option<u32>,
    modfile_id: Option<u32>,
}

pub(crate) const MODIO_DRG_ID: u32 = 2475;
const MODIO_PROVIDER_ID: &str = "modio";

inventory::submit! {
    super::ProviderFactory {
        id: MODIO_PROVIDER_ID,
        new: ModioProvider::<modio::Modio>::new_provider,
        can_provide: |url| parse_url(url).is_ok(),
        parameters: &[
            super::ProviderParameter {
                id: "oauth",
                name: "OAuth Token",
                description: "mod.io OAuth Personal Access Token",
                link: Some("https://mod.io/me/access#tokens"),
            },
        ]
    }
}

fn format_spec(name_id: &str, mod_id: u32, file_id: Option<u32>) -> ModSpecification {
    ModSpecification::new(if let Some(file_id) = file_id {
        format!("https://mod.io/g/drg/m/{}#{}/{}", name_id, mod_id, file_id)
    } else {
        format!("https://mod.io/g/drg/m/{}#{}", name_id, mod_id)
    })
}

pub struct ModioProvider<M: DrgModio> {
    modio: M,
}

impl<M: DrgModio + 'static> ModioProvider<M> {
    fn new_provider(parameters: &HashMap<String, String>) -> Result<Arc<dyn ModProvider>> {
        Ok(Arc::new(Self::new(M::with_parameters(parameters)?)))
    }
    fn new(modio: M) -> Self {
        Self { modio }
    }
}

fn deserialize_u32_map<'de, D, V>(deserializer: D) -> std::result::Result<HashMap<u32, V>, D::Error>
where
    D: Deserializer<'de>,
    V: DeserializeOwned,
{
    let raw = HashMap::<String, V>::deserialize(deserializer)?;
    let mut out = HashMap::with_capacity(raw.len());
    for (k, v) in raw {
        let id = k.parse::<u32>().map_err(serde::de::Error::custom)?;
        out.insert(id, v);
    }
    Ok(out)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UnavailableModRecord {
    pub last_checked_secs: u64,
    pub retry_after_secs: u64,
    pub attempts: u32,
    pub reason: String,
}

impl UnavailableModRecord {
    fn new(now_secs: u64, reason: String) -> Self {
        let delay = 3600u64;
        Self {
            last_checked_secs: now_secs,
            retry_after_secs: now_secs.saturating_add(delay),
            attempts: 1,
            reason,
        }
    }

    fn bump(&mut self, now_secs: u64, reason: String) {
        self.attempts = self.attempts.saturating_add(1);
        let shift = (self.attempts.saturating_sub(1)).min(8);
        let delay = (3600u64.saturating_mul(1u64 << shift)).min(7 * 86_400);
        self.last_checked_secs = now_secs;
        self.retry_after_secs = now_secs.saturating_add(delay);
        self.reason = reason;
    }

    fn should_skip(&self, now_secs: u64) -> bool {
        now_secs < self.retry_after_secs
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ModioCache {
    mod_id_map: HashMap<String, u32>,
    #[serde(deserialize_with = "deserialize_u32_map")]
    modfile_blobs: HashMap<u32, BlobRef>,
    #[serde(deserialize_with = "deserialize_u32_map")]
    dependencies: HashMap<u32, Vec<u32>>,
    #[serde(deserialize_with = "deserialize_u32_map")]
    mods: HashMap<u32, ModioMod>,
    last_update_time: Option<SystemTime>,
    #[serde(default, deserialize_with = "deserialize_u32_map")]
    pub unavailable_mods: HashMap<u32, UnavailableModRecord>,
    #[serde(default)]
    pub unavailable_names: HashMap<String, UnavailableModRecord>,
}

impl Default for ModioCache {
    fn default() -> Self {
        Self {
            mod_id_map: Default::default(),
            modfile_blobs: Default::default(),
            dependencies: Default::default(),
            mods: Default::default(),
            last_update_time: Some(SystemTime::now()),
            unavailable_mods: Default::default(),
            unavailable_names: Default::default(),
        }
    }
}

pub(crate) fn archive_unused_modio_cache(
    referenced_urls: &BTreeSet<String>,
    cache: &ProviderCache,
    data_dir: &std::path::Path,
) -> Result<usize> {
    let mut keep_ids = HashSet::new();
    let mut keep_names = HashSet::new();
    for url in referenced_urls {
        if let Ok(parsed) = parse_url(url) {
            if let Some(id) = parsed.mod_id {
                keep_ids.insert(id);
            }
            keep_names.insert(parsed.name_id.to_string());
        }
    }

    let mut lock = cache.write().unwrap();
    let Some(prov) = lock.get::<ModioCache>(MODIO_PROVIDER_ID) else {
        return Ok(0);
    };
    for name in &keep_names {
        if let Some(&id) = prov.mod_id_map.get(name) {
            keep_ids.insert(id);
        }
    }
    // Keep transitive dependencies of referenced mods.
    let mut queue: Vec<u32> = keep_ids.iter().copied().collect();
    while let Some(id) = queue.pop() {
        if let Some(deps) = prov.dependencies.get(&id) {
            for &dep in deps {
                if keep_ids.insert(dep) {
                    queue.push(dep);
                }
            }
        }
    }

    let prov = lock.get_mut::<ModioCache>(MODIO_PROVIDER_ID);
    let unused_ids: Vec<u32> = prov
        .mods
        .keys()
        .copied()
        .filter(|id| !keep_ids.contains(id))
        .collect();
    if unused_ids.is_empty() {
        return Ok(0);
    }

    let archive_path = data_dir.join("deprecated_mods.json");
    let mut archived: HashMap<String, ModioMod> = fs::read(&archive_path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    for id in &unused_ids {
        if let Some(mod_) = prov.mods.remove(id) {
            prov.mod_id_map.remove(&mod_.name_id);
            prov.dependencies.remove(id);
            prov.unavailable_mods.remove(id);
            archived.insert(id.to_string(), mod_);
        }
    }

    fs::create_dir_all(data_dir)?;
    let tmp = tempfile::NamedTempFile::new_in(data_dir)?;
    serde_json::to_writer_pretty(tmp.as_file(), &archived)?;
    tmp.as_file().sync_all()?;
    tmp.persist(&archive_path)?;
    lock.save()?;
    Ok(unused_ids.len())
}

fn is_token_expired_error(err: &anyhow::Error) -> bool {
    let text = format!("{err:#}");
    text.contains("11005")
        || text.contains("401 Unauthorized")
        || text.to_ascii_lowercase().contains("expired access token")
        || text.to_ascii_lowercase().contains("malformed oauth")
}

fn is_not_found_or_unavailable_error(err: &anyhow::Error) -> bool {
    let text = format!("{err:#}").to_ascii_lowercase();
    text.contains("404")
        || text.contains("not found")
        || text.contains("unavailable")
        || text.contains("14004")
        || text.contains("14001")
}

fn is_rate_limit_error(err: &anyhow::Error) -> bool {
    let text = format!("{err:#}").to_ascii_lowercase();
    text.contains("429") || text.contains("rate limit") || text.contains("too many requests")
}

#[typetag::serde]
impl ModProviderCache for ModioCache {
    fn new() -> Self {
        Default::default()
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModioMod {
    name_id: String,
    name: String,
    latest_modfile: Option<u32>,
    modfiles: Vec<ModioFile>,
    tags: HashSet<String>,
}
impl ModioMod {
    fn new(mod_: modio::mods::Mod, files: Vec<modio::files::File>) -> Self {
        Self {
            name_id: mod_.name_id,
            name: mod_.name,
            latest_modfile: mod_.modfile.map(|f| f.id),
            modfiles: files.into_iter().map(ModioFile::new).collect(),
            tags: mod_.tags.into_iter().map(|t| t.name).collect(),
        }
    }
}

fn get_local_last_updated(
    prov: &ModioCache,
    mod_: &ModioMod,
    pinned_modfile_id: Option<u32>,
    blob_cache: &BlobCache,
) -> Option<u64> {
    if let Some(file_id) = pinned_modfile_id {
        return prov
            .modfile_blobs
            .get(&file_id)
            .and_then(|blob| blob_cache.get_blob_mtime(blob));
    }

    if let Some(latest_id) = mod_.latest_modfile
        && let Some(ts) = prov
            .modfile_blobs
            .get(&latest_id)
            .and_then(|blob| blob_cache.get_blob_mtime(blob))
    {
        return Some(ts);
    }

    mod_.modfiles
        .iter()
        .filter_map(|f| prov.modfile_blobs.get(&f.id))
        .filter_map(|blob| blob_cache.get_blob_mtime(blob))
        .max()
}

pub(crate) fn is_latest_modfile_downloaded(
    mod_id: u32,
    cache: &ProviderCache,
    blob_cache: &BlobCache,
) -> bool {
    let lock = cache.read().unwrap();
    let Some(prov) = lock.get::<ModioCache>(MODIO_PROVIDER_ID) else {
        return false;
    };
    let Some(mod_) = prov.mods.get(&mod_id) else {
        return false;
    };
    let Some(latest_id) = mod_.latest_modfile else {
        return false;
    };
    prov.modfile_blobs
        .get(&latest_id)
        .and_then(|b| blob_cache.get_blob_mtime(b))
        .is_some()
}

pub(crate) fn is_mod_update_pending(
    url: &str,
    pending_modio_ids: &HashSet<u32>,
    cache: &ProviderCache,
    blob_cache: &BlobCache,
) -> bool {
    let Ok(parsed) = parse_url(url) else {
        return false;
    };
    if parsed.modfile_id.is_some() {
        return false;
    }
    let lock = cache.read().unwrap();
    let Some(prov) = lock.get::<ModioCache>(MODIO_PROVIDER_ID) else {
        return false;
    };
    let mod_id = parsed
        .mod_id
        .or_else(|| prov.mod_id_map.get(parsed.name_id).copied());
    let Some(mod_id) = mod_id else {
        return false;
    };
    if !pending_modio_ids.contains(&mod_id) {
        return false;
    }
    let Some(mod_) = prov.mods.get(&mod_id) else {
        return false;
    };
    let Some(latest_id) = mod_.latest_modfile else {
        return false;
    };
    prov.modfile_blobs
        .get(&latest_id)
        .and_then(|b| blob_cache.get_blob_mtime(b))
        .is_none()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModioModResponse {
    id: u32,
}

impl From<modio::mods::Mod> for ModioModResponse {
    fn from(value: modio::mods::Mod) -> Self {
        Self { id: value.id }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModioFile {
    id: u32,
    date_added: u64,
    version: Option<String>,
    changelog: Option<String>,
}
impl ModioFile {
    fn new(file: modio::files::File) -> Self {
        Self {
            id: file.id,
            date_added: file.date_added,
            version: file.version,
            changelog: file.changelog,
        }
    }
}

#[derive(Default)]
pub(crate) struct LoggingMiddleware {
    pub(crate) requests: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

#[async_trait::async_trait]
impl Middleware for LoggingMiddleware {
    async fn handle(
        &self,
        req: Request,
        extensions: &mut Extensions,
        next: Next<'_>,
    ) -> reqwest_middleware::Result<Response> {
        loop {
            info!(
                "request started {} {:?}",
                self.requests
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed),
                req.url().path()
            );
            let res = next.clone().run(req.try_clone().unwrap(), extensions).await;
            if let Ok(res) = &res {
                if let Some(retry) = res.headers().get("retry-after") {
                    let secs = retry
                        .to_str()
                        .ok()
                        .and_then(|s| s.trim().parse::<u64>().ok())
                        .unwrap_or(5)
                        .min(60);
                    info!("retrying after {secs}s...");
                    tokio::time::sleep(tokio::time::Duration::from_secs(secs)).await;
                    continue;
                }
            }
            return res;
        }
    }
}

#[cfg_attr(test, automock)]
#[async_trait::async_trait]
pub trait DrgModio: Sync + Send {
    fn with_parameters(parameters: &HashMap<String, String>) -> Result<Self>
    where
        Self: Sized;
    async fn check(&self) -> Result<()>;
    async fn fetch_mod(&self, id: u32) -> Result<ModioMod>;
    async fn fetch_files(&self, mod_id: u32) -> Result<ModioMod>;
    async fn fetch_file(&self, mod_id: u32, modfile_id: u32) -> Result<modio::files::File>;
    async fn fetch_dependencies(&self, mod_id: u32) -> Result<Vec<u32>>;
    async fn fetch_mods_by_name(&self, name_id: &str) -> Result<Vec<ModioModResponse>>;
    async fn fetch_mods_by_ids(&self, filter_ids: Vec<u32>) -> Result<Vec<modio::mods::Mod>>;
    async fn fetch_mod_updates_since(
        &self,
        mod_ids: Vec<u32>,
        last_update: u64,
    ) -> Result<HashSet<u32>>;
    fn download<A: 'static>(&self, action: A) -> modio::download::Downloader
    where
        modio::download::DownloadAction: From<A>;
}

#[async_trait::async_trait]
impl DrgModio for modio::Modio {
    fn with_parameters(parameters: &HashMap<String, String>) -> Result<Self> {
        let client = reqwest_middleware::ClientBuilder::new(reqwest::Client::new())
            .with::<LoggingMiddleware>(Default::default())
            .build();
        let modio = modio::Modio::new(
            modio::Credentials::with_token(
                "".to_owned(), // TODO patch modio to not use API key at all
                parameters
                    .get("oauth")
                    .context("missing OAuth token param")?,
            ),
            client,
        )?;

        Ok(modio)
    }
    async fn check(&self) -> Result<()> {
        use modio::filter::Eq;
        use modio::mods::filters::Id;

        self.game(MODIO_DRG_ID)
            .mods()
            .search(Id::eq(0))
            .collect()
            .await?;
        Ok(())
    }
    async fn fetch_mod(&self, id: u32) -> Result<ModioMod> {
        use modio::filter::{Eq, NotEq};
        use modio::mods::filters::Id;

        let files = self
            .game(MODIO_DRG_ID)
            .mod_(id)
            .files()
            .search(Id::ne(0))
            .collect()
            .await?;
        let mod_ = self
            .game(MODIO_DRG_ID)
            .mods()
            .search(Id::eq(id))
            .first()
            .await?
            .with_context(|| format!("mod {id} not found"))?;

        Ok(ModioMod::new(mod_, files))
    }
    async fn fetch_files(&self, mod_id: u32) -> Result<ModioMod> {
        use modio::filter::{Eq, NotEq};
        use modio::mods::filters::Id;

        let files = self
            .game(MODIO_DRG_ID)
            .mod_(mod_id)
            .files()
            .search(Id::ne(0))
            .collect()
            .await?;
        let mod_ = self
            .game(MODIO_DRG_ID)
            .mods()
            .search(Id::eq(mod_id))
            .first()
            .await?
            .with_context(|| format!("mod {mod_id} not found"))?;

        Ok(ModioMod::new(mod_, files))
    }
    async fn fetch_file(&self, mod_id: u32, modfile_id: u32) -> Result<modio::files::File> {
        use modio::filter::Eq;
        use modio::files::filters::Id;

        self.game(MODIO_DRG_ID)
            .mod_(mod_id)
            .files()
            .search(Id::eq(modfile_id))
            .first()
            .await?
            .with_context(|| format!("file {modfile_id} for mod {mod_id} not found"))
    }
    async fn fetch_dependencies(&self, mod_id: u32) -> Result<Vec<u32>> {
        Ok(self
            .game(MODIO_DRG_ID)
            .mod_(mod_id)
            .dependencies()
            .list()
            .await?
            .into_iter()
            .map(|d| d.mod_id)
            .collect::<Vec<_>>())
    }
    async fn fetch_mods_by_name(&self, name_id: &str) -> Result<Vec<ModioModResponse>> {
        use modio::filter::Eq;
        use modio::mods::filters::NameId;

        let filter = NameId::eq(name_id);
        Ok(self
            .game(MODIO_DRG_ID)
            .mods()
            .search(filter)
            .collect()
            .await?
            .into_iter()
            .map(|m| m.into())
            .collect())
    }
    async fn fetch_mods_by_ids(&self, filter_ids: Vec<u32>) -> Result<Vec<modio::mods::Mod>> {
        use modio::filter::In;
        use modio::mods::filters::Id;

        let filter = Id::_in(filter_ids);

        Ok(self
            .game(MODIO_DRG_ID)
            .mods()
            .search(filter)
            .collect()
            .await?)
    }
    async fn fetch_mod_updates_since(
        &self,
        mod_ids: Vec<u32>,
        last_update: u64,
    ) -> Result<HashSet<u32>> {
        use modio::filter::Cmp;
        use modio::filter::In;
        use modio::filter::NotIn;

        use modio::mods::filters::events::EventType;
        use modio::mods::filters::events::ModId;
        use modio::mods::filters::DateAdded;
        use modio::mods::EventType as EventTypes;

        let events = self
            .game(MODIO_DRG_ID)
            .mods()
            .events(
                EventType::not_in(vec![
                    EventTypes::ModCommentAdded,
                    EventTypes::ModCommentDeleted,
                ])
                .and(ModId::_in(mod_ids))
                .and(DateAdded::gt(last_update)),
            )
            .collect()
            .await?;
        Ok(events.iter().map(|e| e.mod_id).collect::<HashSet<_>>())
    }
    fn download<A>(&self, action: A) -> modio::download::Downloader
    where
        modio::download::DownloadAction: From<A>,
    {
        self.download(action)
    }
}

#[async_trait::async_trait]
impl<M: DrgModio + Send + Sync> ModProvider for ModioProvider<M> {
    async fn resolve_mod(
        &self,
        spec: &ModSpecification,
        update: bool,
        cache: ProviderCache,
        blob_cache: &BlobCache,
    ) -> Result<ModResponse> {
        if spec.url.contains("?preview=") {
            bail!("Preview mod links cannot be added directly, please subscribe to the mod on mod.io and and then use the non-preview link.");
        };

        fn read_cache<F, R>(cache: &ProviderCache, update: bool, f: F) -> Option<R>
        where
            F: Fn(&ModioCache) -> Option<R>,
        {
            (!update)
                .then(|| {
                    cache
                        .read()
                        .unwrap()
                        .get::<ModioCache>(MODIO_PROVIDER_ID)
                        .and_then(f)
                })
                .flatten()
        }
        fn write_cache<F>(cache: &ProviderCache, f: F)
        where
            F: FnOnce(&mut ModioCache),
        {
            f(cache
                .write()
                .unwrap()
                .get_mut::<ModioCache>(MODIO_PROVIDER_ID))
        }

        let url = &spec.url;
        let parsed = parse_url(url)?;

        if let (Some(mod_id), Some(_)) = (parsed.mod_id, parsed.modfile_id) {
            let pinned_modfile_id = parsed.modfile_id;
            let mod_ =
                if let Some(mod_) = read_cache(&cache, update, |c| c.mods.get(&mod_id).cloned()) {
                    mod_
                } else {
                    let mod_ = self.modio.fetch_mod(mod_id).await?;

                    write_cache(&cache, |c| {
                        c.mods.insert(mod_id, mod_.clone());
                        c.mod_id_map.insert(mod_.name_id.to_owned(), mod_id);
                    });

                    mod_
                };

            let dep_ids = match read_cache(&cache, update, |c| c.dependencies.get(&mod_id).cloned())
            {
                Some(deps) => deps,
                None => {
                    let deps = self.modio.fetch_dependencies(mod_id).await?;
                    write_cache(&cache, |c| {
                        c.dependencies.insert(mod_id, deps.clone());
                    });
                    deps
                }
            };

            let deps = {
                // build map of (id -> name) for deps
                let mut name_map = read_cache(&cache, false, |c| {
                    Some(
                        dep_ids
                            .iter()
                            .flat_map(|id| c.mods.get(id).map(|m| (*id, m.name_id.to_string())))
                            .collect::<HashMap<_, _>>(),
                    )
                })
                .unwrap_or_default();

                let filter_ids = dep_ids
                    .iter()
                    .filter(|id| !name_map.contains_key(id))
                    .cloned()
                    .collect::<Vec<_>>();
                if !filter_ids.is_empty() {
                    let mods = self.modio.fetch_mods_by_ids(filter_ids).await?;

                    for m in &mods {
                        name_map.insert(m.id, m.name_id.to_string());
                    }

                    for m in mods {
                        let id = m.id;
                        // TODO avoid fetching mod a second time
                        let m = self.modio.fetch_files(id).await?;
                        write_cache(&cache, |c| {
                            c.mod_id_map.insert(m.name_id.to_owned(), id);
                            c.mods.insert(id, m);
                        });
                    }
                }

                let deps = dep_ids
                    .iter()
                    .filter_map(|id| match name_map.get(id) {
                        Some(name) => Some(format_spec(name, *id, None)),
                        None => {
                            warn!("dependency ID missing from name_map: {id}");
                            None
                        }
                    })
                    .collect();

                deps
            };

            let last_updated = cache
                .read()
                .unwrap()
                .get::<ModioCache>(MODIO_PROVIDER_ID)
                .and_then(|prov| {
                    get_local_last_updated(prov, &mod_, pinned_modfile_id, blob_cache)
                });

            Ok(ModResponse::Resolve(ModInfo {
                provider: MODIO_PROVIDER_ID,
                spec: format_spec(&mod_.name_id, mod_id, None),
                name: mod_.name,
                versions: mod_
                    .modfiles
                    .into_iter()
                    .map(|f| format_spec(&mod_.name_id, mod_id, Some(f.id)))
                    .collect(),
                resolution: ModResolution::resolvable(url.to_owned()),
                suggested_require: mod_.tags.contains("RequiredByAll"),
                suggested_dependencies: deps,
                modio_tags: Some(process_modio_tags(&mod_.tags)),
                modio_id: Some(mod_id),
                last_updated,
            }))
        } else if let Some(mod_id) = parsed.mod_id {
            // only mod ID specified, use latest version (either cached local or remote depending)
            let mod_ = match read_cache(&cache, update, |c| c.mods.get(&mod_id).cloned()) {
                Some(mod_) => mod_,
                None => {
                    let mod_ = self.modio.fetch_mod(mod_id).await?;
                    write_cache(&cache, |c| {
                        c.mods.insert(mod_id, mod_.clone());
                        c.mod_id_map.insert(mod_.name_id.to_owned(), mod_id);
                    });
                    mod_
                }
            };

            Ok(ModResponse::Redirect(format_spec(
                &mod_.name_id,
                mod_id,
                Some(
                    mod_.latest_modfile.with_context(|| {
                        format!("mod {} does not have an associated modfile", url)
                    })?,
                ),
            )))
        } else {
            let name_id = parsed.name_id;

            let cached_id = read_cache(&cache, update, |c| c.mod_id_map.get(name_id).cloned());

            if let Some(id) = cached_id {
                let cached = read_cache(&cache, update, |c| {
                    c.mods.get(&id).and_then(|m| m.latest_modfile)
                });

                let modfile_id = match cached {
                    Some(modfile_id) => modfile_id,
                    None => {
                        let mod_ = self.modio.fetch_mod(id).await?;
                        let modfile_id = mod_.latest_modfile;
                        write_cache(&cache, |c| {
                            c.mods.insert(id, mod_.clone());
                            c.mod_id_map.insert(mod_.name_id, id);
                        });
                        modfile_id.with_context(|| {
                            format!("mod {} does not have an associated modfile", url)
                        })?
                    }
                };

                Ok(ModResponse::Redirect(format_spec(
                    name_id,
                    id,
                    Some(modfile_id),
                )))
            } else {
                let mut mods = self.modio.fetch_mods_by_name(name_id).await?;
                if mods.len() > 1 {
                    bail!("multiple mods returned for mod name_id {}", name_id)
                } else if let Some(mod_) = mods.pop() {
                    let mod_id = mod_.id;
                    let mod_ = self.modio.fetch_mod(mod_id).await?;
                    let modfile_id = mod_.latest_modfile;
                    write_cache(&cache, |c| {
                        c.mods.insert(mod_id, mod_.clone());
                        c.mod_id_map.insert(mod_.name_id, mod_id);
                    });
                    let file = modfile_id.with_context(|| {
                        format!("mod {} does not have an associated modfile", url)
                    })?;

                    Ok(ModResponse::Redirect(format_spec(
                        name_id,
                        mod_id,
                        Some(file),
                    )))
                } else {
                    bail!("no mods returned for mod name_id {}", &name_id)
                }
            }
        }
    }
    async fn fetch_mod(
        &self,
        res: &ModResolution,
        _update: bool,
        cache: ProviderCache,
        blob_cache: &BlobCache,
        tx: Option<Sender<FetchProgress>>,
    ) -> Result<PathBuf> {
        let url = &res.url;
        let parsed = parse_url(url)?;

        if let ModIoModUrl {
            name_id: _,
            mod_id: Some(mod_id),
            modfile_id: Some(modfile_id),
        } = parsed
        {
            Ok(
                if let Some(path) = {
                    let path = cache
                        .read()
                        .unwrap()
                        .get::<ModioCache>(MODIO_PROVIDER_ID)
                        .and_then(|c| c.modfile_blobs.get(&modfile_id))
                        .and_then(|r| blob_cache.get_path(r));
                    path
                } {
                    if let Some(tx) = tx {
                        tx.send(FetchProgress::Complete {
                            resolution: res.clone(),
                        })
                        .await
                        .unwrap();
                    }
                    path
                } else {
                    let file = self.modio.fetch_file(mod_id, modfile_id).await?;

                    let size = file.filesize;
                    let download: modio::download::DownloadAction = file.into();

                    info!("downloading mod {url}...");

                    use futures::stream::TryStreamExt;
                    use tokio::io::AsyncWriteExt;

                    let mut cursor = std::io::Cursor::new(vec![]);
                    let mut stream = Box::pin(self.modio.download(download).stream());
                    while let Some(bytes) = stream.try_next().await? {
                        cursor.write_all(&bytes).await?;
                        if let Some(tx) = &tx {
                            tx.send(FetchProgress::Progress {
                                resolution: res.clone(),
                                progress: cursor.get_ref().len() as u64,
                                size,
                            })
                            .await
                            .unwrap();
                        }
                    }

                    let blob = blob_cache.write(&cursor.into_inner())?;
                    let path = blob_cache.get_path(&blob).unwrap();

                    {
                        let mut lock = cache.write().unwrap();
                        lock.get_mut::<ModioCache>(MODIO_PROVIDER_ID)
                            .modfile_blobs
                            .insert(modfile_id, blob);
                        lock.save()?;
                    }

                    if let Some(tx) = tx {
                        tx.send(FetchProgress::Complete {
                            resolution: res.clone(),
                        })
                        .await
                        .unwrap();
                    }

                    path
                },
            )
        } else {
            bail!("download URL must be fully specified")
        }
    }

    async fn update_cache(
        &self,
        cache: ProviderCache,
        blob_cache: &BlobCache,
    ) -> Result<HashSet<u32>> {
        self.update_cache_with_options(cache, blob_cache, false)
            .await
    }

    async fn update_cache_with_options(
        &self,
        cache: ProviderCache,
        blob_cache: &BlobCache,
        strict: bool,
    ) -> Result<HashSet<u32>> {
        use futures::stream::{self, StreamExt};

        let now = SystemTime::now();
        let now_secs = now
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();

        let (last_update, name_map, previous_latest, unavailable_mods) = {
            let cache = cache.read().unwrap();
            let Some(prov) = cache.get::<ModioCache>(MODIO_PROVIDER_ID) else {
                return Ok(HashSet::new()); // no existing mods, nothing to update
            };
            (
                prov.last_update_time,
                prov.mods
                    .iter()
                    .map(|(id, mod_)| (*id, mod_.name_id.clone()))
                    .collect::<HashMap<_, _>>(),
                prov.mods
                    .iter()
                    .map(|(id, mod_)| (*id, mod_.latest_modfile))
                    .collect::<HashMap<_, _>>(),
                prov.unavailable_mods.clone(),
            )
        };

        let active_ids: Vec<u32> = name_map
            .keys()
            .copied()
            .filter(|id| {
                unavailable_mods
                    .get(id)
                    .map(|r| !r.should_skip(now_secs))
                    .unwrap_or(true)
            })
            .collect();

        if active_ids.is_empty() {
            return Ok(HashSet::new());
        }

        let last_update = last_update
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .unwrap_or_default();

        let mod_ids = match self
            .modio
            .fetch_mod_updates_since(active_ids, last_update.as_secs())
            .await
        {
            Ok(ids) => ids,
            Err(e) if is_token_expired_error(&e) => {
                return Err(IntegrationError::ModioTokenExpired.into());
            }
            Err(e) if !strict && is_rate_limit_error(&e) => {
                warn!("mod.io rate limit during cache check; keeping cached metadata: {e:#}");
                return Ok(HashSet::new());
            }
            Err(e) => return Err(e),
        };

        let mut to_resolve = mod_ids
            .iter()
            .filter_map(|id| name_map.get(id).map(|name| format_spec(name, *id, None)))
            .collect::<HashSet<_>>();

        let mut mods_map = HashMap::new();
        let mut precise_mod_specs = HashSet::new();

        pub async fn resolve_mod<M: DrgModio>(
            prov: &ModioProvider<M>,
            cache: ProviderCache,
            blob_cache: &BlobCache,
            original_spec: ModSpecification,
        ) -> Result<(ModSpecification, ModInfo)> {
            let mut spec = original_spec.clone();
            loop {
                match prov.resolve_mod(&spec, true, cache.clone(), blob_cache).await? {
                    ModResponse::Resolve(m) => {
                        return Ok((original_spec, m));
                    }
                    ModResponse::Redirect(redirected_spec) => spec = redirected_spec,
                };
            }
        }

        let mut had_transient_error = false;
        while !to_resolve.is_empty() {
            let batch: Vec<ModSpecification> = to_resolve.drain().collect();
            let results: Vec<(ModSpecification, Result<(ModSpecification, ModInfo)>)> =
                stream::iter(batch.into_iter().map(|spec| {
                    let cache = cache.clone();
                    async move {
                        let res = resolve_mod(self, cache, blob_cache, spec.clone()).await;
                        (spec, res)
                    }
                }))
                .boxed()
                .buffer_unordered(5)
                .collect::<Vec<_>>()
                .await;

            for (orig_spec, res) in results {
                match res {
                    Ok((u, m)) => {
                        if let Some(mod_id) = m.modio_id {
                            let mut lock = cache.write().unwrap();
                            let c = lock.get_mut::<ModioCache>(MODIO_PROVIDER_ID);
                            c.unavailable_mods.remove(&mod_id);
                            c.unavailable_names.remove(&parse_url(&u.url).map(|p| p.name_id.to_string()).unwrap_or_default());
                        }
                        precise_mod_specs.insert(m.spec.clone());
                        mods_map.insert(u, m);
                    }
                    Err(e) if is_token_expired_error(&e) => {
                        return Err(IntegrationError::ModioTokenExpired.into());
                    }
                    Err(e) if is_not_found_or_unavailable_error(&e) => {
                        warn!(
                            "preserving cached metadata for unavailable mod.io mod {}: {e:#}",
                            orig_spec.url
                        );
                        if let Ok(parsed) = parse_url(&orig_spec.url) {
                            let mut lock = cache.write().unwrap();
                            let c = lock.get_mut::<ModioCache>(MODIO_PROVIDER_ID);
                            if let Some(mod_id) = parsed.mod_id {
                                c.unavailable_mods
                                    .entry(mod_id)
                                    .and_modify(|r| r.bump(now_secs, e.to_string()))
                                    .or_insert_with(|| UnavailableModRecord::new(now_secs, e.to_string()));
                            }
                            c.unavailable_names
                                .entry(parsed.name_id.to_string())
                                .and_modify(|r| r.bump(now_secs, e.to_string()))
                                .or_insert_with(|| UnavailableModRecord::new(now_secs, e.to_string()));
                        }
                    }
                    Err(e) if !strict => {
                        had_transient_error = true;
                        warn!(
                            "skipping mod.io update error for {} (keeping cached data): {e:#}",
                            orig_spec.url
                        );
                    }
                    Err(e) => return Err(e),
                }
            }

            for m in mods_map.values() {
                for d in &m.suggested_dependencies {
                    if !precise_mod_specs.contains(d) {
                        to_resolve.insert(d.clone());
                    }
                }
            }
        }

        let mut lock = cache.write().unwrap();
        let c = lock.get_mut::<ModioCache>(MODIO_PROVIDER_ID);

        let pending_updates = c
            .mods
            .iter()
            .filter_map(|(&mod_id, mod_)| {
                let latest_id = mod_.latest_modfile?;
                let latest_downloaded = c
                    .modfile_blobs
                    .get(&latest_id)
                    .and_then(|b| blob_cache.get_blob_mtime(b))
                    .is_some();
                if latest_downloaded {
                    return None;
                }
                let latest_changed = previous_latest
                    .get(&mod_id)
                    .map_or(false, |&prev| prev != Some(latest_id));
                let has_previous_blob = mod_.modfiles.iter().any(|f| {
                    c.modfile_blobs
                        .get(&f.id)
                        .and_then(|b| blob_cache.get_blob_mtime(b))
                        .is_some()
                });
                (latest_changed || has_previous_blob).then_some(mod_id)
            })
            .collect::<HashSet<_>>();

        if !had_transient_error {
            c.last_update_time = Some(now);
        }
        lock.save()?;

        Ok(pending_updates)
    }

    async fn check(&self) -> Result<()> {
        self.modio.check().await
    }

    fn get_mod_info(
        &self,
        spec: &ModSpecification,
        cache: ProviderCache,
        blob_cache: &BlobCache,
    ) -> Option<ModInfo> {
        let url = &spec.url;
        let parsed = parse_url(url).ok()?;

        let cache = cache.read().unwrap();
        let prov = cache.get::<ModioCache>(MODIO_PROVIDER_ID)?;

        let mod_id = if let Some(mod_id) = parsed.mod_id {
            mod_id
        } else {
            prov.mod_id_map.get(parsed.name_id).cloned()?
        };
        let mod_ = prov.mods.get(&mod_id)?;
        let pinned_modfile_id = parsed.modfile_id;
        let modfile_id = pinned_modfile_id.or(mod_.latest_modfile);

        let deps = prov
            .dependencies
            .get(&mod_id)?
            .iter()
            .map(|id| {
                prov.mods
                    .get(id)
                    .map(|m| format_spec(&m.name_id, *id, None))
            })
            .collect::<Option<Vec<_>>>()?;

        Some(ModInfo {
            provider: MODIO_PROVIDER_ID,
            spec: format_spec(&mod_.name_id, mod_id, None),
            name: mod_.name.clone(),
            versions: mod_
                .modfiles
                .iter()
                .map(|f| format_spec(&mod_.name_id, mod_id, Some(f.id)))
                .collect(),
            resolution: ModResolution::resolvable(
                format_spec(&mod_.name_id, mod_id, modfile_id).url,
            ),
            suggested_require: mod_.tags.contains("RequiredByAll"),
            suggested_dependencies: deps,
            modio_tags: Some(process_modio_tags(&mod_.tags)),
            modio_id: Some(mod_id),
            last_updated: get_local_last_updated(prov, mod_, pinned_modfile_id, blob_cache),
        })
    }

    fn is_pinned(&self, spec: &ModSpecification, _cache: ProviderCache) -> bool {
        parse_url(&spec.url)
            .ok()
            .is_some_and(|p| p.modfile_id.is_some())
    }
    fn get_version_name(&self, spec: &ModSpecification, cache: ProviderCache) -> Option<String> {
        let parsed = parse_url(&spec.url).ok()?;

        let cache = cache.read().unwrap();
        let prov = cache.get::<ModioCache>(MODIO_PROVIDER_ID);

        let mod_id = if let Some(mod_id) = parsed.mod_id {
            mod_id
        } else {
            prov.and_then(|c| c.mod_id_map.get(parsed.name_id).cloned())?
        };

        let mod_ = prov.and_then(|c| c.mods.get(&mod_id).cloned())?;

        if let Some(file_id) = parsed.modfile_id {
            if let Some(file) = mod_.modfiles.iter().find(|f| f.id == file_id) {
                if let Some(version) = &file.version {
                    Some(format!("{} - {}", file.id, version))
                } else {
                    Some(file_id.to_string())
                }
            } else {
                Some(file_id.to_string())
            }
        } else {
            Some("latest".to_string())
        }
    }
}

fn process_modio_tags(set: &HashSet<String>) -> ModioTags {
    let qol = set.contains("QoL");
    let gameplay = set.contains("Gameplay");
    let audio = set.contains("Audio");
    let visual = set.contains("Visual");
    let framework = set.contains("Framework");
    let required_status = if set.contains("RequiredByAll") {
        RequiredStatus::RequiredByAll
    } else {
        RequiredStatus::Optional
    };
    let approval_status = if set.contains("Verified") || set.contains("Auto-Verified") {
        ApprovalStatus::Verified
    } else if set.contains("Approved") {
        ApprovalStatus::Approved
    } else {
        ApprovalStatus::Sandbox
    };
    // Basic heuristic to collect all the tags which begin with a number, like `1.38`.
    let versions = set
        .iter()
        .filter(|i| i.starts_with(char::is_numeric))
        .cloned()
        .collect::<BTreeSet<String>>();

    ModioTags {
        qol,
        gameplay,
        audio,
        visual,
        framework,
        versions,
        required_status,
        approval_status,
    }
}

#[cfg(test)]
mod test {
    use std::sync::{OnceLock, RwLock};

    use crate::{providers::VersionAnnotatedCache, state::config::ConfigWrapper};

    use super::*;

    #[test]
    fn test_modio_url() {
        let valid_mod = ModIoModUrl {
            name_id: "build-inspector",
            mod_id: None,
            modfile_id: None,
        };
        assert_eq!(
            parse_url("https://mod.io/g/drg/m/build-inspector").ok(),
            Some(valid_mod)
        );
        assert_eq!(
            parse_url("https://mod.io/g/drg/m/build-inspector/").ok(),
            Some(valid_mod)
        );
        assert_eq!(
            parse_url("https://mod.io/g/drg/m/build-inspector#discussion").ok(),
            Some(valid_mod)
        );
        assert_eq!(
            parse_url("https://mod.io/g/drg/m/build-inspector/#discussion").ok(),
            Some(valid_mod)
        );

        let valid_mod = ModIoModUrl {
            name_id: "build-inspector",
            mod_id: Some(2101319),
            modfile_id: None,
        };
        assert_eq!(
            parse_url("https://mod.io/g/drg/m/build-inspector#2101319").ok(),
            Some(valid_mod)
        );
        assert_eq!(
            parse_url("https://mod.io/g/drg/m/build-inspector/#2101319").ok(),
            Some(valid_mod)
        );

        let valid_mod = ModIoModUrl {
            name_id: "build-inspector",
            mod_id: Some(2101319),
            modfile_id: Some(3169221),
        };
        assert_eq!(
            parse_url("https://mod.io/g/drg/m/build-inspector#2101319/3169221").ok(),
            Some(valid_mod)
        );
        assert_eq!(
            parse_url("https://mod.io/g/drg/m/build-inspector/#2101319/3169221").ok(),
            Some(valid_mod)
        );

        assert!(parse_url("https://mod.io/g/drg/m/build-inspector#12345678912456789123456789").is_err());
        assert!(parse_url("https://mod.io/g/drg/m/build-inspector#1/4294967296").is_err());
    }

    #[tokio::test]
    async fn test_check_pass() {
        let mut mock = MockDrgModio::new();
        mock.expect_check().times(1).returning(|| Ok(()));
        let modio_provider = ModioProvider::new(mock);
        assert!(modio_provider.check().await.is_ok());
    }

    #[tokio::test]
    async fn test_check_fail() {
        let mut mock = MockDrgModio::new();
        mock.expect_check().times(1).returning(|| bail!("fail"));
        let modio_provider = ModioProvider::new(mock);
        assert!(modio_provider.check().await.is_err());
    }

    struct FullMod {
        mod_: ModioMod,
        dependencies: Vec<u32>,
    }

    static MODS: OnceLock<HashMap<u32, FullMod>> = OnceLock::new();

    #[tokio::test]
    async fn test_fetch_mod_simple() {
        let mods = MODS.get_or_init(|| {
            [(
                3,
                FullMod {
                    mod_: ModioMod {
                        name_id: "test-mod".to_string(),
                        name: "Test Mod".to_string(),
                        latest_modfile: Some(5),
                        modfiles: vec![ModioFile {
                            id: 5,
                            date_added: 12345,
                            version: None,
                            changelog: None,
                        }],
                        tags: HashSet::new(),
                    },
                    dependencies: vec![],
                },
            )]
            .into_iter()
            .collect::<HashMap<_, _>>()
        });
        let mod_names = mods
            .iter()
            .map(|(id, m)| (m.mod_.name_id.as_str(), id))
            .collect::<HashMap<_, _>>();
        let mut mock = MockDrgModio::new();

        mock.expect_fetch_mods_by_name()
            .times(1)
            .returning(move |name| {
                mod_names
                    .get(name)
                    .map(|id| vec![ModioModResponse { id: **id }])
                    .context("not found")
            });
        mock.expect_fetch_mod()
            .times(1)
            .returning(move |id| mods.get(&id).map(|m| m.mod_.clone()).context("not found"));
        mock.expect_fetch_dependencies()
            .times(1)
            .returning(move |id| {
                mods.get(&id)
                    .map(|m| m.dependencies.clone())
                    .context("not found")
            });

        let cache = Arc::new(RwLock::new(ConfigWrapper::<VersionAnnotatedCache>::memory(
            VersionAnnotatedCache::default(),
        )));

        let temp_dir = tempfile::tempdir().unwrap();
        let blob_cache = BlobCache::new(temp_dir.path());

        let modio_provider = ModioProvider::new(mock);
        let resolved_mod = modio_provider
            .resolve_mod(
                &ModSpecification::new("https://mod.io/g/drg/m/test-mod".to_string()),
                false,
                cache.clone(),
                &blob_cache,
            )
            .await
            .unwrap();

        let resolved_mod = match resolved_mod {
            ModResponse::Redirect(spec) => spec,
            _ => unreachable!(),
        };
        let _resolved_mod = modio_provider
            .resolve_mod(&resolved_mod, false, cache.clone(), &blob_cache)
            .await
            .unwrap();
        let resolved_info = match _resolved_mod {
            ModResponse::Resolve(info) => info,
            _ => unreachable!(),
        };
        assert_eq!(resolved_info.last_updated, None);
        for (suffix, expected) in [("/", 5), ("#3/4", 4)] {
            let spec = ModSpecification::new(format!("https://mod.io/g/drg/m/test-mod{suffix}"));
            let cached = modio_provider.get_mod_info(&spec, cache.clone(), &blob_cache).unwrap();
            assert_eq!(cached.resolution.url, format_spec("test-mod", 3, Some(expected)).url);
        }

        let blob = blob_cache.write(b"dummy").unwrap();
        {
            let mut lock = cache.write().unwrap();
            lock.get_mut::<ModioCache>(MODIO_PROVIDER_ID)
                .modfile_blobs
                .insert(5, blob);
        }
        assert!(modio_provider
            .get_mod_info(&resolved_mod, cache.clone(), &blob_cache)
            .unwrap()
            .last_updated
            .is_some());
        let lock = cache.read().unwrap();
        let modio_cache = lock.get::<ModioCache>(MODIO_PROVIDER_ID).unwrap();

        assert_eq!(
            modio_cache.mod_id_map,
            [("test-mod".to_string(), 3)].into_iter().collect()
        );
        assert_eq!(
            modio_cache.dependencies,
            [(3, vec![])].into_iter().collect()
        );
        assert_eq!(
            modio_cache.mods,
            [(3, mods.get(&3).map(|m| m.mod_.clone()).unwrap())]
                .into_iter()
                .collect()
        );
    }

    #[tokio::test]
    async fn test_update_cache_identifies_pending_updates() {
        let temp_dir = tempfile::tempdir().unwrap();
        let blob_cache = BlobCache::new(temp_dir.path());
        let blob_5 = blob_cache.write(b"v1").unwrap();
        let blob_10 = blob_cache.write(b"current").unwrap();

        let cache = Arc::new(RwLock::new(ConfigWrapper::<VersionAnnotatedCache>::memory(
            VersionAnnotatedCache::default(),
        )));
        {
            let mut lock = cache.write().unwrap();
            let c = lock.get_mut::<ModioCache>(MODIO_PROVIDER_ID);
            c.mod_id_map.insert("mod-a".to_string(), 3);
            c.mod_id_map.insert("mod-b".to_string(), 4);
            c.dependencies.insert(3, vec![]);
            c.dependencies.insert(4, vec![]);
            c.mods.insert(
                3,
                ModioMod {
                    name_id: "mod-a".to_string(),
                    name: "Mod A".to_string(),
                    latest_modfile: Some(5),
                    modfiles: vec![ModioFile {
                        id: 5,
                        date_added: 100,
                        version: None,
                        changelog: None,
                    }],
                    tags: HashSet::new(),
                },
            );
            c.mods.insert(
                4,
                ModioMod {
                    name_id: "mod-b".to_string(),
                    name: "Mod B".to_string(),
                    latest_modfile: Some(10),
                    modfiles: vec![ModioFile {
                        id: 10,
                        date_added: 200,
                        version: None,
                        changelog: None,
                    }],
                    tags: HashSet::new(),
                },
            );
            c.modfile_blobs.insert(5, blob_5);
            c.modfile_blobs.insert(10, blob_10);
        }

        let mut mock = MockDrgModio::new();
        let mut call_idx = 0usize;
        mock.expect_fetch_mod_updates_since()
            .times(3)
            .returning(move |_, _| {
                call_idx += 1;
                if call_idx == 1 {
                    Ok(HashSet::from([3, 4]))
                } else {
                    Ok(HashSet::new())
                }
            });
        mock.expect_fetch_mod().returning(|id| match id {
            3 => Ok(ModioMod {
                name_id: "mod-a".to_string(),
                name: "Mod A".to_string(),
                latest_modfile: Some(6),
                modfiles: vec![
                    ModioFile {
                        id: 5,
                        date_added: 100,
                        version: None,
                        changelog: None,
                    },
                    ModioFile {
                        id: 6,
                        date_added: 300,
                        version: None,
                        changelog: None,
                    },
                ],
                tags: HashSet::new(),
            }),
            4 => Ok(ModioMod {
                name_id: "mod-b".to_string(),
                name: "Mod B".to_string(),
                latest_modfile: Some(10),
                modfiles: vec![ModioFile {
                    id: 10,
                    date_added: 200,
                    version: None,
                    changelog: None,
                }],
                tags: HashSet::new(),
            }),
            _ => bail!("unexpected mod id {id}"),
        });
        mock.expect_fetch_dependencies()
            .returning(|_| Ok(vec![]));

        let modio_provider = ModioProvider::new(mock);

        let pending = modio_provider
            .update_cache(cache.clone(), &blob_cache)
            .await
            .unwrap();
        assert_eq!(pending, HashSet::from([3]));
        assert!(is_mod_update_pending(
            "https://mod.io/g/drg/m/mod-a#3",
            &pending,
            &cache,
            &blob_cache,
        ));
        assert!(is_mod_update_pending(
            "https://mod.io/g/drg/m/mod-a",
            &pending,
            &cache,
            &blob_cache,
        ));
        assert!(is_mod_update_pending(
            "https://mod.io/g/drg/m/mod-a/",
            &pending,
            &cache,
            &blob_cache,
        ));
        assert!(is_mod_update_pending(
            "https://mod.io/g/drg/m/mod-a/#3",
            &pending,
            &cache,
            &blob_cache,
        ));
        assert!(!is_mod_update_pending(
            "https://mod.io/g/drg/m/mod-a#99999999999999999999",
            &pending,
            &cache,
            &blob_cache,
        ));
        assert!(!is_mod_update_pending(
            "https://mod.io/g/drg/m/mod-a#3/5",
            &pending,
            &cache,
            &blob_cache,
        ));
        assert!(!is_mod_update_pending(
            "https://mod.io/g/drg/m/mod-b#4",
            &pending,
            &cache,
            &blob_cache,
        ));

        let pending2 = modio_provider
            .update_cache(cache.clone(), &blob_cache)
            .await
            .unwrap();
        assert_eq!(pending2, HashSet::from([3]));

        let blob_6 = blob_cache.write(b"v2").unwrap();
        {
            let mut lock = cache.write().unwrap();
            lock.get_mut::<ModioCache>(MODIO_PROVIDER_ID)
                .modfile_blobs
                .insert(6, blob_6);
        }
        assert!(is_latest_modfile_downloaded(3, &cache, &blob_cache));
        assert!(!is_mod_update_pending(
            "https://mod.io/g/drg/m/mod-a#3",
            &pending2,
            &cache,
            &blob_cache,
        ));

        let pending3 = modio_provider
            .update_cache(cache.clone(), &blob_cache)
            .await
            .unwrap();
        assert!(pending3.is_empty());
    }

    #[tokio::test]
    async fn test_update_cache_preserves_404_unavailable_mod() {
        let temp_dir = tempfile::tempdir().unwrap();
        let blob_cache = BlobCache::new(temp_dir.path());
        let blob_1 = blob_cache.write(b"cached-zip").unwrap();

        let cache = Arc::new(RwLock::new(ConfigWrapper::<VersionAnnotatedCache>::memory(
            VersionAnnotatedCache::default(),
        )));
        {
            let mut lock = cache.write().unwrap();
            let c = lock.get_mut::<ModioCache>(MODIO_PROVIDER_ID);
            c.mod_id_map.insert("gone-mod".to_string(), 7);
            c.dependencies.insert(7, vec![]);
            c.mods.insert(
                7,
                ModioMod {
                    name_id: "gone-mod".to_string(),
                    name: "Gone Mod".to_string(),
                    latest_modfile: Some(77),
                    modfiles: vec![ModioFile {
                        id: 77,
                        date_added: 100,
                        version: None,
                        changelog: None,
                    }],
                    tags: HashSet::new(),
                },
            );
            c.modfile_blobs.insert(77, blob_1);
        }

        let mut mock = MockDrgModio::new();
        mock.expect_fetch_mod_updates_since()
            .returning(|_, _| Ok(HashSet::from([7])));
        mock.expect_fetch_mod()
            .returning(|_| bail!("404 not found"));

        let provider = ModioProvider::new(mock);
        let pending = provider
            .update_cache_with_options(cache.clone(), &blob_cache, false)
            .await
            .unwrap();
        assert!(pending.is_empty());

        let lock = cache.read().unwrap();
        let c = lock.get::<ModioCache>(MODIO_PROVIDER_ID).unwrap();
        // Existing cached mod metadata and blob reference must be preserved.
        assert!(c.mods.contains_key(&7));
        assert!(c.modfile_blobs.contains_key(&77));
        assert!(c.unavailable_mods.contains_key(&7));
    }
}
