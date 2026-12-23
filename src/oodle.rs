use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use fs_err as fs;
use sha2::{Digest, Sha256};
use tracing::{error, info, warn};

const OODLE_VERSION: &str = "2.9.10";
const OODLE_BASE_URL: &str = "https://github.com/WorkingRobot/OodleUE/raw/refs/heads/main/Engine/Source/Programs/Shared/EpicGames.Oodle/Sdk";

struct OodlePlatform {
    subpath: &'static str,
    filename: &'static str,
    sha256: &'static str,
}

#[cfg(windows)]
const PLATFORM: Option<OodlePlatform> = Some(OodlePlatform {
    subpath: "win/redist",
    filename: "oo2core_9_win64.dll",
    sha256: "6f5d41a7892ea6b2db420f2458dad2f84a63901c9a93ce9497337b16c195f457",
});

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const PLATFORM: Option<OodlePlatform> = Some(OodlePlatform {
    subpath: "linux/lib",
    filename: "liboo2corelinux64.so.9",
    sha256: "ed7e98f70be1254a80644efd3ae442ff61f854a2fe9debb0b978b95289884e9c",
});

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
const PLATFORM: Option<OodlePlatform> = Some(OodlePlatform {
    subpath: "linuxarm/lib",
    filename: "liboo2corelinuxarm64.so.9",
    sha256: "161a8ecca8cc2d4ea6469779c2cc529ed5bb2765d99466273c29fdbef4657374",
});

#[cfg(target_os = "macos")]
const PLATFORM: Option<OodlePlatform> = Some(OodlePlatform {
    subpath: "mac/lib",
    filename: "liboo2coremac64.2.9.10.dylib",
    sha256: "b09af35f6b84a61e2b6488495c7927e1cef789b969128fa1c845e51a475ec501",
});

#[cfg(not(any(
    windows,
    all(target_os = "linux", target_arch = "x86_64"),
    all(target_os = "linux", target_arch = "aarch64"),
    target_os = "macos"
)))]
const PLATFORM: Option<OodlePlatform> = None;

#[allow(non_camel_case_types)]
type OodleLZDecompressFn = unsafe extern "system" fn(
    comp_buf: *const u8,
    comp_buf_size: usize,
    raw_buf: *mut u8,
    raw_len: usize,
    fuzz_safe: u32,
    check_crc: u32,
    verbosity: u32,
    dec_buf_base: u64,
    dec_buf_size: usize,
    fp_callback: u64,
    callback_user_data: u64,
    decoder_memory: *mut u8,
    decoder_memory_size: usize,
    thread_phase: u32,
) -> isize;

type OodleSetPrintfFn = unsafe extern "system" fn(printf: *const ());

struct LoadedOodle {
    _lib: libloading::Library,
    decompress_fn: OodleLZDecompressFn,
}

static DECOMPRESS_PTR: AtomicUsize = AtomicUsize::new(0);
static INIT_LOCK: Mutex<Option<&'static LoadedOodle>> = Mutex::new(None);
static LAST_ERROR: Mutex<Option<String>> = Mutex::new(None);

pub fn last_error() -> Option<String> {
    LAST_ERROR.lock().unwrap().clone()
}

type OodleDecompress = fn(&[u8], &mut [u8]) -> i32;

pub fn decompress() -> std::result::Result<OodleDecompress, Box<dyn std::error::Error>> {
    if DECOMPRESS_PTR.load(Ordering::Acquire) != 0 {
        return Ok(decompress_entry);
    }

    let mut guard = INIT_LOCK.lock().unwrap();
    if guard.is_some() {
        return Ok(decompress_entry);
    }

    match init_oodle() {
        Ok(loaded) => {
            let leaked: &'static LoadedOodle = Box::leak(Box::new(loaded));
            DECOMPRESS_PTR.store(leaked.decompress_fn as usize, Ordering::Release);
            *LAST_ERROR.lock().unwrap() = None;
            *guard = Some(leaked);
            Ok(decompress_entry)
        }
        Err(err) => {
            let msg = format!("Failed to load Oodle ({err:#})");
            error!("{msg}");
            *LAST_ERROR.lock().unwrap() = Some(msg.clone());
            Err(msg.into())
        }
    }
}

fn decompress_entry(comp_buf: &[u8], raw_buf: &mut [u8]) -> i32 {
    let ptr = DECOMPRESS_PTR.load(Ordering::Acquire);
    if ptr == 0 {
        return 0;
    }
    let decompress_fn: OodleLZDecompressFn = unsafe { std::mem::transmute(ptr) };
    unsafe {
        decompress_fn(
            comp_buf.as_ptr(),
            comp_buf.len(),
            raw_buf.as_mut_ptr(),
            raw_buf.len(),
            1,
            1,
            0,
            0,
            0,
            0,
            0,
            std::ptr::null_mut(),
            0,
            3,
        ) as i32
    }
}

fn oodle_url(platform: &OodlePlatform) -> String {
    format!(
        "{OODLE_BASE_URL}/{}/{}/{}",
        OODLE_VERSION, platform.subpath, platform.filename
    )
}

fn verify_sha256(bytes: &[u8], expected_hex: &str) -> Result<()> {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let actual_hex = hex::encode(hasher.finalize());
    if actual_hex != expected_hex {
        bail!("Oodle SHA-256 mismatch: expected {expected_hex}, got {actual_hex}");
    }
    Ok(())
}

fn download_oodle_bytes(url: String, expected_sha256: &'static str) -> Result<Vec<u8>> {
    // Run reqwest::blocking on a dedicated OS thread so it never panics when
    // invoked from inside a Tokio runtime context.
    std::thread::spawn(move || -> Result<Vec<u8>> {
        let client = reqwest::blocking::Client::builder()
            .user_agent("LeetPtato/drg-mint-notag-plus")
            .timeout(Duration::from_secs(30))
            .build()
            .context("failed to build HTTP client")?;
        let response = client
            .get(&url)
            .send()
            .with_context(|| format!("failed to download Oodle from {url}"))?
            .error_for_status()
            .with_context(|| format!("HTTP error while downloading Oodle from {url}"))?;
        let bytes = response
            .bytes()
            .context("failed to read Oodle response body")?
            .to_vec();
        verify_sha256(&bytes, expected_sha256)?;
        Ok(bytes)
    })
    .join()
    .map_err(|_| anyhow::anyhow!("Oodle download thread panicked"))?
}

fn write_atomic(dest: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = dest.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let filename = dest
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "oodle".to_string());
    let tmp = dest.with_file_name(format!(".{filename}.{}.tmp", std::process::id()));
    fs::write(&tmp, bytes)?;
    if let Err(err) = fs::rename(&tmp, dest) {
        if dest.exists() {
            let _ = fs::remove_file(dest);
            if let Err(retry_err) = fs::rename(&tmp, dest) {
                let _ = fs::remove_file(&tmp);
                return Err(retry_err.into());
            }
        } else {
            let _ = fs::remove_file(&tmp);
            return Err(err.into());
        }
    }
    Ok(())
}

fn load_library_from_path(path: &Path) -> Result<LoadedOodle> {
    let lib = unsafe { libloading::Library::new(path) }
        .with_context(|| format!("failed to load Oodle library at {}", path.display()))?;
    let decompress_fn: OodleLZDecompressFn = *unsafe {
        lib.get::<OodleLZDecompressFn>(b"OodleLZ_Decompress\0")
    }
    .with_context(|| format!("missing OodleLZ_Decompress export in {}", path.display()))?;
    if let Ok(set_printf) =
        unsafe { lib.get::<OodleSetPrintfFn>(b"OodleCore_Plugins_SetPrintf\0") }
    {
        unsafe { set_printf(std::ptr::null()) };
    }
    Ok(LoadedOodle {
        _lib: lib,
        decompress_fn,
    })
}

fn candidate_paths(filename: &str) -> (Option<PathBuf>, Option<PathBuf>) {
    let exe_path = std::env::current_exe()
        .ok()
        .map(|p| p.with_file_name(filename));
    let cache_path = crate::Dirs::default_xdg()
        .ok()
        .map(|d| d.cache_dir.join(filename));
    (exe_path, cache_path)
}

fn init_oodle() -> Result<LoadedOodle> {
    let platform = PLATFORM.context("Unsupported platform for Oodle decompression")?;
    let (exe_path, cache_path) = candidate_paths(platform.filename);

    if let Some(path) = exe_path.as_deref()
        && path.exists()
    {
        match load_library_from_path(path) {
            Ok(loaded) => {
                info!("loaded Oodle library from {}", path.display());
                return Ok(loaded);
            }
            Err(err) => {
                warn!(
                    "failed to load existing Oodle library at {} ({err:#}); re-downloading",
                    path.display()
                );
            }
        }
    }

    if let Some(path) = cache_path.as_deref()
        && path.exists()
    {
        match load_library_from_path(path) {
            Ok(loaded) => {
                info!("loaded Oodle library from {}", path.display());
                return Ok(loaded);
            }
            Err(err) => {
                warn!(
                    "failed to load cached Oodle library at {} ({err:#}); re-downloading",
                    path.display()
                );
            }
        }
    }

    let url = oodle_url(&platform);
    info!(
        "Oodle library {} not found locally; downloading from {url}",
        platform.filename
    );
    let bytes = download_oodle_bytes(url, platform.sha256)?;

    let mut save_errors = Vec::new();
    for dest in [exe_path.as_deref(), cache_path.as_deref()]
        .into_iter()
        .flatten()
    {
        match write_atomic(dest, &bytes) {
            Ok(()) => {
                info!("saved verified Oodle library to {}", dest.display());
                return load_library_from_path(dest);
            }
            Err(err) => {
                warn!("could not save Oodle library to {}: {err:#}", dest.display());
                save_errors.push(format!("{}: {err}", dest.display()));
            }
        }
    }

    bail!(
        "downloaded Oodle library but failed to save it ({})",
        save_errors.join("; ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_verify_sha256_accepts_valid_and_rejects_invalid() {
        let data = b"hello oodle";
        let valid_sha256 = "7f114b342b2337f929eb4cf1e0b62f00786753b4166dc115de11cf4d8df1df87";
        let mut hasher = Sha256::new();
        hasher.update(data);
        let actual = hex::encode(hasher.finalize());
        assert!(verify_sha256(data, &actual).is_ok());
        assert!(verify_sha256(data, valid_sha256).is_err());
    }

    #[test]
    fn test_load_existing_oodle_dll_if_present() {
        let Some(platform) = PLATFORM else {
            return;
        };
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("release")
            .join(platform.filename);
        if path.exists() {
            let loaded = load_library_from_path(&path).expect("existing release DLL should load");
            assert!(loaded.decompress_fn as usize != 0);
        }
    }

    #[test]
    #[ignore]
    fn test_download_and_load_oodle_from_network() {
        let platform = PLATFORM.expect("supported platform");
        let url = oodle_url(&platform);
        let bytes = download_oodle_bytes(url, platform.sha256).expect("download & verify sha256");
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join(platform.filename);
        write_atomic(&dest, &bytes).unwrap();
        let loaded = load_library_from_path(&dest).unwrap();
        assert!(loaded.decompress_fn as usize != 0);
    }
}
