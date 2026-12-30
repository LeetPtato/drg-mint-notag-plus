use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use fs_err as fs;
use serde::{Deserialize, Serialize};
use zip::ZipArchive;

pub const PRIMARY_MANIFEST_URL: &str =
    "https://yuri-oss-sg.oss-ap-southeast-1.aliyuncs.com/update.json";
pub const FALLBACK_MANIFEST_URL: &str =
    "https://yuri-oss-hz.oss-cn-hangzhou.aliyuncs.com/update.json";
const PRIMARY_OSS_BASE: &str = "https://yuri-oss-sg.oss-ap-southeast-1.aliyuncs.com/";
const FALLBACK_OSS_BASE: &str = "https://yuri-oss-hz.oss-cn-hangzhou.aliyuncs.com/";

const PINNED_UE4SSL_REL: &str = "releases/ue4ssl/windows/stable/0.31.0/UE4SSL.zip";
const PINNED_UE4SSL_MD5: &str = "b715f195b448481bbf28faf53eac8ae8";
const PINNED_RC_REL: &str = "releases/rc/windows/stable/0.14.0/RC.zip";
const PINNED_RC_MD5: &str = "59916c5845176683585183883e4ddd9a";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeAssetKind {
    Ue4sslZip,
    RcZip,
}

impl RuntimeAssetKind {
    pub fn file_name(self) -> &'static str {
        match self {
            Self::Ue4sslZip => "UE4SSL.zip",
            Self::RcZip => "RC.zip",
        }
    }

    fn pinned(self) -> (&'static str, &'static str) {
        match self {
            Self::Ue4sslZip => (PINNED_UE4SSL_REL, PINNED_UE4SSL_MD5),
            Self::RcZip => (PINNED_RC_REL, PINNED_RC_MD5),
        }
    }

    fn manifest_key(self) -> &'static str {
        match self {
            Self::Ue4sslZip => "ue4ssl",
            Self::RcZip => "rc",
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct AssetMetaMap {
    ue4ssl_md5: Option<String>,
    rc_md5: Option<String>,
}

pub fn runtime_assets_dir(cache_dir: &Path) -> PathBuf {
    cache_dir.join("runtime_assets")
}

pub fn validate_zip_file(path: &Path) -> Result<()> {
    let file = fs::File::open(path)
        .with_context(|| format!("failed to open archive {}", path.display()))?;
    let mut archive = ZipArchive::new(file)
        .with_context(|| format!("invalid zip archive {}", path.display()))?;
    if archive.is_empty() {
        bail!("archive {} is empty", path.display());
    }
    for i in 0..archive.len() {
        let _ = archive
            .by_index(i)
            .with_context(|| format!("corrupt zip entry #{i} in {}", path.display()))?;
    }
    Ok(())
}

pub async fn ensure_runtime_asset(
    kind: RuntimeAssetKind,
    cache_dir: &Path,
    override_path: Option<&Path>,
) -> Result<PathBuf> {
    if let Some(ov) = override_path {
        validate_zip_file(ov)?;
        return Ok(ov.to_path_buf());
    }

    let dir = runtime_assets_dir(cache_dir);
    fs::create_dir_all(&dir)?;
    let target = dir.join(kind.file_name());
    if target.is_file() && validate_zip_file(&target).is_ok() {
        return Ok(target);
    }

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(60))
        .user_agent("LeetPtato/drg-mint-notag-plus")
        .build()?;

    let (rel_path, expected_md5) = resolve_asset_entry(&client, kind).await;
    let bases = [PRIMARY_OSS_BASE, FALLBACK_OSS_BASE];
    let mut last_err = None;
    for base in bases {
        let url = if rel_path.starts_with("http://") || rel_path.starts_with("https://") {
            rel_path.clone()
        } else {
            format!("{base}{}", rel_path.trim_start_matches('/'))
        };
        match download_and_verify(&client, &url, expected_md5.as_deref(), &target, &dir).await {
            Ok(()) => {
                save_meta(&dir, kind, expected_md5.as_deref()).ok();
                return Ok(target);
            }
            Err(e) => {
                tracing::warn!("runtime asset download failed from {url}: {e:#}");
                last_err = Some(e);
            }
        }
    }

    Err(last_err.unwrap_or_else(|| {
        anyhow::anyhow!("failed to download {}", kind.file_name())
    }))
}

async fn resolve_asset_entry(client: &reqwest::Client, kind: RuntimeAssetKind) -> (String, Option<String>) {
    for manifest_url in [PRIMARY_MANIFEST_URL, FALLBACK_MANIFEST_URL] {
        let Ok(resp) = client.get(manifest_url).send().await else {
            continue;
        };
        if !resp.status().is_success() {
            continue;
        }
        let Ok(json) = resp.json::<serde_json::Value>().await else {
            continue;
        };
        if let Some((path, md5)) = extract_manifest_entry(&json, kind.manifest_key()) {
            return (path, md5);
        }
    }
    let (pinned_rel, pinned_md5) = kind.pinned();
    (pinned_rel.to_string(), Some(pinned_md5.to_string()))
}

fn extract_manifest_entry(json: &serde_json::Value, key: &str) -> Option<(String, Option<String>)> {
    let section = json.get(key)?;
    let platforms = section.get("windows").unwrap_or(section);
    let channel = platforms.get("stable").unwrap_or(platforms);
    let url = channel
        .get("url")
        .or_else(|| channel.get("path"))
        .and_then(|v| v.as_str())?
        .to_string();
    let md5 = channel
        .get("md5")
        .and_then(|v| v.as_str())
        .map(|s| s.to_ascii_lowercase());
    Some((url, md5))
}

async fn download_and_verify(
    client: &reqwest::Client,
    url: &str,
    expected_md5: Option<&str>,
    target: &Path,
    dir: &Path,
) -> Result<()> {
    let resp = client.get(url).send().await?.error_for_status()?;
    let bytes = resp.bytes().await?;
    if let Some(expected) = expected_md5 {
        let actual = md5_hex(&bytes);
        if !actual.eq_ignore_ascii_case(expected) {
            bail!(
                "MD5 mismatch for {url}: expected {expected}, got {actual}"
            );
        }
    }
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    std::io::Write::write_all(&mut temp, &bytes)?;
    temp.as_file().sync_all()?;
    validate_zip_file(temp.path())?;
    temp.persist(target)
        .map_err(|e| anyhow::anyhow!("failed to persist {}: {}", target.display(), e.error))?;
    Ok(())
}

fn save_meta(dir: &Path, kind: RuntimeAssetKind, md5: Option<&str>) -> Result<()> {
    let path = dir.join("manifest_meta.json");
    let mut meta: AssetMetaMap = fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    match kind {
        RuntimeAssetKind::Ue4sslZip => meta.ue4ssl_md5 = md5.map(ToOwned::to_owned),
        RuntimeAssetKind::RcZip => meta.rc_md5 = md5.map(ToOwned::to_owned),
    }
    fs::write(path, serde_json::to_vec_pretty(&meta)?)?;
    Ok(())
}

pub fn file_md5_hex(path: &Path) -> Result<String> {
    let mut bytes = Vec::new();
    fs::File::open(path)?.read_to_end(&mut bytes)?;
    Ok(md5_hex(&bytes))
}

/// Pure-Rust RFC 1321 MD5 digest (lowercase hex), avoiding extra crate dependencies.
pub fn md5_hex(input: &[u8]) -> String {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22,
        5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20,
        4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23,
        6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501,
        0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821,
        0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
        0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed, 0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a,
        0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
        0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
        0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
    ];

    let mut a0: u32 = 0x67452301;
    let mut b0: u32 = 0xefcdab89;
    let mut c0: u32 = 0x98badcfe;
    let mut d0: u32 = 0x10325476;

    let bit_len = (input.len() as u64).wrapping_mul(8);
    let mut msg = input.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());

    for chunk in msg.chunks_exact(64) {
        let mut m = [0u32; 16];
        for (i, word) in m.iter_mut().enumerate() {
            let off = i * 4;
            *word = u32::from_le_bytes([chunk[off], chunk[off + 1], chunk[off + 2], chunk[off + 3]]);
        }
        let mut a = a0;
        let mut b = b0;
        let mut c = c0;
        let mut d = d0;
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let f = f.wrapping_add(a).wrapping_add(K[i]).wrapping_add(m[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(f.rotate_left(S[i]));
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }

    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&a0.to_le_bytes());
    out[4..8].copy_from_slice(&b0.to_le_bytes());
    out[8..12].copy_from_slice(&c0.to_le_bytes());
    out[12..16].copy_from_slice(&d0.to_le_bytes());
    hex::encode(out)
}

#[cfg(test)]
mod tests {
    use super::md5_hex;

    #[test]
    fn md5_matches_rfc1321_vectors() {
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex(b"a"), "0cc175b9c0f1b6a831c399e269772661");
        assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(
            md5_hex(b"message digest"),
            "f96b697d7cb7938d525a2f31aaf161d0"
        );
    }
}
