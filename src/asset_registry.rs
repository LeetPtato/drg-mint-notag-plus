use std::collections::HashMap;
use std::io::{Cursor, Read, Seek, Write};

use anyhow::{anyhow, bail, ensure, Context, Result};
use indexmap::IndexSet;
use unreal_asset::{exports::ExportBaseTrait, reader::ArchiveTrait, types::PackageIndex};

const RC_COOKED_GUID: [u8; 16] = [
    0xe7, 0x9e, 0x7f, 0x71, 0x3a, 0x49, 0xb0, 0xe9, 0x32, 0x91, 0xb3, 0x88, 0x07, 0x81, 0x38, 0x1b,
];
const RC_COOKED_VERSION: u32 = 21;
const STORE_MAGIC_START: u32 = 0x1234_5679;
const STORE_MAGIC_END: u32 = 0x8765_4321;

pub fn validate_rogue_core_cooked_asset_registry(bytes: &[u8]) -> Result<()> {
    let mut input = SliceReader(bytes);
    let guid = input.take(16)?;
    let version = input.u32()?;
    if version < 16 {
        let _ = AssetRegistry::read(bytes)?;
        return Ok(());
    }
    ensure!(guid == RC_COOKED_GUID, "invalid Rogue Core AssetRegistry GUID");
    ensure!(
        version == RC_COOKED_VERSION,
        "unsupported Rogue Core AssetRegistry version {version} (expected {RC_COOKED_VERSION})"
    );
    ensure!(input.u32()? == 1, "expected a cooked Rogue Core AssetRegistry");

    let name_count = input.u32()?;
    let string_bytes = input.u32()?;
    input.take(8)?; // hash algorithm id
    input.skip_array(name_count, 8)?; // name hashes
    let lengths = input.array_bytes(name_count, 2)?;
    let strings_len: u64 = lengths
        .chunks_exact(2)
        .map(|part| {
            let length = u16::from_be_bytes([part[0], part[1]]);
            u64::from(length & 0x7fff) * if (length & 0x8000) == 0 { 1 } else { 2 }
        })
        .sum();
    ensure!(
        strings_len == u64::from(string_bytes),
        "invalid AssetRegistry name batch length"
    );
    input.skip_array(string_bytes, 1)?;

    let tags = input.tag_store(name_count)?;
    let assets = input.u32()?;
    for _ in 0..assets {
        input.names(5, name_count)?;
        let handle = input.u64()?;
        let limit = tags[usize::from((handle >> 63) == 0)];
        let start = u64::from(handle as u32);
        let count = u64::from((handle >> 32) as u16);
        ensure!(
            start + count <= u64::from(limit),
            "invalid AssetRegistry tag map range"
        );
        let bundle_count = input.u32()?;
        for _ in 0..bundle_count {
            input.names(1, name_count)?;
            let ref_count = input.u32()?;
            for _ in 0..ref_count {
                input.names(2, name_count)?;
                input.string()?;
            }
        }
        let chunk_count = input.u32()?;
        input.skip_array(chunk_count, 4)?;
        input.take(4)?; // package flags
    }

    ensure!(
        input.u64()? == 4 && input.u32()? == 0 && input.u32()? == 0 && input.0.is_empty(),
        "unexpected dependency or package data in cooked Rogue Core AssetRegistry"
    );
    Ok(())
}

struct SliceReader<'a>(&'a [u8]);

impl<'a> SliceReader<'a> {
    fn take(&mut self, len: usize) -> Result<&'a [u8]> {
        if len > self.0.len() {
            bail!("truncated AssetRegistry");
        }
        let (part, rest) = self.0.split_at(len);
        self.0 = rest;
        Ok(part)
    }

    fn u32(&mut self) -> Result<u32> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn u64(&mut self) -> Result<u64> {
        let b = self.take(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn array_bytes(&mut self, count: u32, width: usize) -> Result<&'a [u8]> {
        let total = (count as usize)
            .checked_mul(width)
            .context("oversized AssetRegistry section")?;
        self.take(total)
    }

    fn skip_array(&mut self, count: u32, width: usize) -> Result<()> {
        self.array_bytes(count, width).map(|_| ())
    }

    fn string(&mut self) -> Result<()> {
        let length = self.u32()? as i32;
        self.skip_array(length.unsigned_abs(), if length < 0 { 2 } else { 1 })
    }

    fn names(&mut self, count: u32, name_count: u32) -> Result<()> {
        for _ in 0..count {
            let index = self.u32()?;
            ensure!(
                (index & 0x7fff_ffff) < name_count,
                "invalid AssetRegistry name index"
            );
            if (index & 0x8000_0000) != 0 {
                self.take(4)?;
            }
        }
        Ok(())
    }

    fn tag_store(&mut self, name_count: u32) -> Result<[u32; 2]> {
        ensure!(
            self.u32()? == STORE_MAGIC_START,
            "invalid AssetRegistry tag store header"
        );
        let mut counts = [0u32; 11];
        for c in &mut counts {
            *c = self.u32()?;
        }
        let [plain_names, names, plain_paths, paths, text, ansi_offsets, wide_offsets, ansi, wide, plain_pairs, pairs] =
            counts;
        let text_bytes = self.u32()?;
        let mut strings = SliceReader(self.array_bytes(text_bytes, 1)?);
        for _ in 0..text {
            strings.string()?;
        }
        ensure!(
            strings.0.is_empty(),
            "invalid AssetRegistry tag text length"
        );
        self.skip_array(plain_names, 4)?;
        self.names(names, name_count)?;
        self.skip_array(plain_paths, 16)?;
        for _ in 0..paths {
            self.names(4, name_count)?;
        }
        self.skip_array(ansi_offsets, 4)?;
        self.skip_array(wide_offsets, 4)?;
        self.skip_array(ansi, 1)?;
        self.skip_array(wide, 2)?;
        self.skip_array(plain_pairs, 8)?;
        for _ in 0..pairs {
            self.names(1, name_count)?;
            self.take(4)?;
        }
        ensure!(
            self.u32()? == STORE_MAGIC_END,
            "invalid AssetRegistry tag store footer"
        );
        Ok([plain_pairs, pairs])
    }
}

/// Converts `FSD/Content/Foo/Bar` (without extension) to `/Game/Foo/Bar`.
pub fn pak_path_to_game_path(path: &str) -> Option<String> {
    let norm = path.replace('\\', "/");
    let stripped = norm.strip_prefix("../../../").unwrap_or(&norm);
    let mut parts = stripped.splitn(3, '/');
    let _proj = parts.next()?;
    let second = parts.next()?;
    let rest = parts.next().unwrap_or("");
    if second.eq_ignore_ascii_case("Content") {
        if rest.is_empty() {
            Some("/Game".to_string())
        } else {
            Some(format!("/Game/{rest}"))
        }
    } else {
        None
    }
}

fn game_path_parent(game_path: &str) -> Option<&str> {
    let (parent, _) = game_path.rsplit_once('/')?;
    if parent.is_empty() {
        Some("/")
    } else {
        Some(parent)
    }
}

/// Compact CityHash64 compatible with UE4/UE5 FName lowercase hashes (zero extra crates).
fn cityhash64(s: &[u8]) -> u64 {
    const K0: u64 = 0xc3a5_c85c_97cb_3127;
    const K1: u64 = 0xb492_b66f_be98_f273;
    const K2: u64 = 0x9ae1_6a3b_2f90_404f;

    #[inline]
    fn fetch64(s: &[u8], off: usize) -> u64 {
        u64::from_le_bytes([
            s[off],
            s[off + 1],
            s[off + 2],
            s[off + 3],
            s[off + 4],
            s[off + 5],
            s[off + 6],
            s[off + 7],
        ])
    }

    #[inline]
    fn fetch32(s: &[u8], off: usize) -> u64 {
        u32::from_le_bytes([s[off], s[off + 1], s[off + 2], s[off + 3]]) as u64
    }

    #[inline]
    fn shift_mix(val: u64) -> u64 {
        val ^ (val >> 47)
    }

    #[inline]
    fn hash_len_16(u: u64, v: u64, mul: u64) -> u64 {
        let mut a = (u ^ v).wrapping_mul(mul);
        a ^= a >> 47;
        let mut b = (v ^ a).wrapping_mul(mul);
        b ^= b >> 47;
        b.wrapping_mul(mul)
    }

    #[inline]
    fn weak_hash_len_32_with_seeds(
        w: u64,
        x: u64,
        y: u64,
        z: u64,
        mut a: u64,
        mut b: u64,
    ) -> (u64, u64) {
        a = a.wrapping_add(w);
        b = b.wrapping_add(a).wrapping_add(z).rotate_right(21);
        let c = a;
        a = a.wrapping_add(x);
        a = a.wrapping_add(y);
        b = b.wrapping_add(a.rotate_right(44));
        (a.wrapping_add(z), b.wrapping_add(c))
    }

    let len = s.len();
    if len <= 16 {
        let mul = K2.wrapping_add((len as u64).wrapping_mul(2));
        if len >= 8 {
            let a = fetch64(s, 0).wrapping_add(K2);
            let b = fetch64(s, len - 8);
            let c = b.rotate_right(37).wrapping_mul(mul).wrapping_add(a);
            let d = a.rotate_right(25).wrapping_add(b).wrapping_mul(mul);
            return hash_len_16(c, d, mul);
        }
        if len >= 4 {
            let a = fetch32(s, 0);
            return hash_len_16(
                (len as u64).wrapping_add(a << 3),
                fetch32(s, len - 4),
                mul,
            );
        }
        if len > 0 {
            let a = s[0] as u32;
            let b = s[len >> 1] as u32;
            let c = s[len - 1] as u32;
            let y = a.wrapping_add(b << 8);
            let z = (len as u32).wrapping_add(c << 2);
            return shift_mix((y as u64).wrapping_mul(K2) ^ (z as u64).wrapping_mul(K0))
                .wrapping_mul(K2);
        }
        return K2;
    }
    if len <= 32 {
        let mul = K2.wrapping_add((len as u64).wrapping_mul(2));
        let a = fetch64(s, 0).wrapping_mul(K1);
        let b = fetch64(s, 8);
        let c = fetch64(s, len - 8).wrapping_mul(mul);
        let d = fetch64(s, len - 16).wrapping_mul(K2);
        return hash_len_16(
            a.wrapping_add(b).rotate_right(43)
                .wrapping_add(c.rotate_right(30))
                .wrapping_add(d),
            a.wrapping_add(b.wrapping_add(K2).rotate_right(18))
                .wrapping_add(c),
            mul,
        );
    }
    if len <= 64 {
        let mul = K2.wrapping_add((len as u64).wrapping_mul(2));
        let a = fetch64(s, 0).wrapping_mul(K2);
        let b = fetch64(s, 8);
        let c = fetch64(s, len - 24);
        let d = fetch64(s, len - 32);
        let e = fetch64(s, 16).wrapping_mul(K2);
        let f = fetch64(s, 24).wrapping_mul(9);
        let g = fetch64(s, len - 8);
        let h = fetch64(s, len - 16).wrapping_mul(mul);
        let u = a.wrapping_add(g).rotate_right(43)
            .wrapping_add((b.rotate_right(30).wrapping_add(c)).wrapping_mul(9));
        let v = ((a.wrapping_add(g)) ^ d).wrapping_add(f).wrapping_add(1);
        let w = u.wrapping_add(v).wrapping_mul(mul).swap_bytes().wrapping_add(h);
        let x = e.wrapping_add(f).rotate_right(42).wrapping_add(c);
        let y = (v.wrapping_add(w).wrapping_mul(mul).swap_bytes().wrapping_add(g)).wrapping_mul(mul);
        let z = e.wrapping_add(f).wrapping_add(c);
        let a = x.wrapping_add(z).wrapping_mul(mul).wrapping_add(y).swap_bytes().wrapping_add(b);
        let b = shift_mix(z.wrapping_add(a).wrapping_mul(mul).wrapping_add(d).wrapping_add(h))
            .wrapping_mul(mul);
        return b.wrapping_add(x);
    }

    let mut x = fetch64(s, len - 40);
    let mut y = fetch64(s, len - 16).wrapping_add(fetch64(s, len - 56));
    let mut z = hash_len_16(
        fetch64(s, len - 48).wrapping_add(len as u64),
        fetch64(s, len - 24),
        K2.wrapping_add(0),
    );
    let mut v = weak_hash_len_32_with_seeds(
        fetch64(s, len - 64),
        fetch64(s, len - 56),
        fetch64(s, len - 48),
        fetch64(s, len - 40),
        len as u64,
        z,
    );
    let mut w = weak_hash_len_32_with_seeds(
        fetch64(s, len - 32),
        fetch64(s, len - 24),
        fetch64(s, len - 16),
        fetch64(s, len - 8),
        y.wrapping_add(K1),
        x,
    );
    x = x.wrapping_mul(K1).wrapping_add(fetch64(s, 0));

    let mut pos = 0usize;
    let mut remaining = (len - 1) & !63;
    loop {
        x = x
            .wrapping_add(y)
            .wrapping_add(v.0)
            .wrapping_add(fetch64(s, pos + 8))
            .rotate_right(37)
            .wrapping_mul(K1);
        y = y
            .wrapping_add(v.1)
            .wrapping_add(fetch64(s, pos + 48))
            .rotate_right(42)
            .wrapping_mul(K1);
        x ^= w.1;
        y = y.wrapping_add(v.0).wrapping_add(fetch64(s, pos + 40));
        z = z.wrapping_add(w.0).rotate_right(33).wrapping_mul(K1);
        v = weak_hash_len_32_with_seeds(
            fetch64(s, pos),
            fetch64(s, pos + 8),
            fetch64(s, pos + 16),
            fetch64(s, pos + 24),
            v.1.wrapping_mul(K1),
            x.wrapping_add(w.0),
        );
        w = weak_hash_len_32_with_seeds(
            fetch64(s, pos + 32),
            fetch64(s, pos + 40),
            fetch64(s, pos + 48),
            fetch64(s, pos + 56),
            z.wrapping_add(w.1),
            y.wrapping_add(fetch64(s, pos + 16)),
        );
        std::mem::swap(&mut z, &mut x);
        pos += 64;
        remaining -= 64;
        if remaining == 0 {
            break;
        }
    }
    let mul = K1.wrapping_add((z & 0xff) << 1);
    hash_len_16(
        hash_len_16(v.0, w.0, mul)
            .wrapping_add(shift_mix(y).wrapping_mul(K0))
            .wrapping_add(z),
        hash_len_16(v.1, w.1, mul).wrapping_add(x),
        mul,
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct NameIndexFlagged(u32, Option<u32>);

impl NameIndexFlagged {
    fn read(r: &mut Cursor<&[u8]>) -> Result<Self> {
        let n = read_u32_le(r)?;
        if (n & 0x8000_0000) != 0 {
            Ok(Self(n & 0x7fff_ffff, Some(read_u32_le(r)?)))
        } else {
            Ok(Self(n, None))
        }
    }

    fn write(&self, w: &mut Vec<u8>) {
        if let Some(num) = self.1 {
            w.extend_from_slice(&(self.0 | 0x8000_0000).to_le_bytes());
            w.extend_from_slice(&num.to_le_bytes());
        } else {
            w.extend_from_slice(&self.0.to_le_bytes());
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct ExportPath {
    object_path: NameIndexFlagged,
    package_path: NameIndexFlagged,
    asset_class: NameIndexFlagged,
}

impl ExportPath {
    fn read(r: &mut Cursor<&[u8]>) -> Result<Self> {
        Ok(Self {
            object_path: NameIndexFlagged::read(r)?,
            package_path: NameIndexFlagged::read(r)?,
            asset_class: NameIndexFlagged::read(r)?,
        })
    }

    fn write(&self, w: &mut Vec<u8>) {
        self.object_path.write(w);
        self.package_path.write(w);
        self.asset_class.write(w);
    }
}

#[derive(Debug, Clone, Copy)]
struct TagPair {
    name: u32,
    type_code: u32,
    index: u32,
}

#[derive(Debug, Clone)]
struct Store {
    pair_count: u32,
    texts: Vec<String>,
    nbl_names: Vec<NameIndexFlagged>,
    names: Vec<NameIndexFlagged>,
    nbl_export_paths: Vec<ExportPath>,
    export_paths: Vec<ExportPath>,
    ansi_strings: Vec<String>,
    wide_strings: Vec<String>,
    pairs: Vec<TagPair>,
}

#[derive(Debug, Clone)]
struct AssetData {
    object_path: NameIndexFlagged,
    package_path: NameIndexFlagged,
    asset_class: NameIndexFlagged,
    package_name: NameIndexFlagged,
    asset_name: NameIndexFlagged,
    tags_has_numberless: bool,
    tags_num: u16,
    tags_pair_begin: u32,
    bundle_count: u32,
    chunk_ids: Vec<u32>,
    flags: u32,
}

#[derive(Debug, Clone)]
pub struct AssetRegistry {
    version: [u8; 16],
    version_int: u32,
    hash_version: u64,
    names: IndexSet<String>,
    store: Store,
    asset_data: Vec<AssetData>,
    dependencies_size: u64,
    dependencies: Vec<u32>,
    package_data_buffer_size: u32,
}

fn read_u8(r: &mut Cursor<&[u8]>) -> Result<u8> {
    let mut b = [0u8; 1];
    r.read_exact(&mut b)?;
    Ok(b[0])
}

fn read_u16_le(r: &mut Cursor<&[u8]>) -> Result<u16> {
    let mut b = [0u8; 2];
    r.read_exact(&mut b)?;
    Ok(u16::from_le_bytes(b))
}

fn read_i16_be(r: &mut Cursor<&[u8]>) -> Result<i16> {
    let mut b = [0u8; 2];
    r.read_exact(&mut b)?;
    Ok(i16::from_be_bytes(b))
}

fn read_u32_le(r: &mut Cursor<&[u8]>) -> Result<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}

fn read_u64_le(r: &mut Cursor<&[u8]>) -> Result<u64> {
    let mut b = [0u8; 8];
    r.read_exact(&mut b)?;
    Ok(u64::from_le_bytes(b))
}

fn utf16_lenient(s: &[u16]) -> String {
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        let u = s[i];
        if u == 0 {
            break;
        }
        if (0xD800..=0xDBFF).contains(&u) {
            let high = u;
            i += 1;
            if i < s.len() && (0xDC00..=0xDFFF).contains(&s[i]) {
                let low = s[i];
                let cp = ((high as u32 - 0xD800) << 10 | (low as u32 - 0xDC00)) + 0x1_0000;
                out.push(char::from_u32(cp).unwrap_or('\u{FFFD}'));
                i += 1;
                continue;
            }
            out.push('\u{FFFD}');
            continue;
        }
        if (0xDC00..=0xDFFF).contains(&u) {
            out.push('\u{FFFD}');
            i += 1;
            continue;
        }
        out.push(char::from_u32(u as u32).unwrap_or('\u{FFFD}'));
        i += 1;
    }
    out
}

impl AssetRegistry {
    pub fn read(bytes: &[u8]) -> Result<Self> {
        let mut r = Cursor::new(bytes);
        let mut version = [0u8; 16];
        r.read_exact(&mut version)?;
        let version_int = read_u32_le(&mut r)?;
        if version_int >= 16 {
            bail!("AssetRegistry version {version_int} uses cooked UE5 layout");
        }
        let name_count = read_u32_le(&mut r)?;
        let _num_string_bytes = read_u32_le(&mut r)?;
        let hash_version = read_u64_le(&mut r)?;
        for _ in 0..name_count {
            let _ = read_u64_le(&mut r)?;
        }
        let mut name_lengths = Vec::with_capacity(name_count as usize);
        for _ in 0..name_count {
            name_lengths.push(read_i16_be(&mut r)?);
        }
        let mut names = IndexSet::with_capacity(name_count as usize);
        for len in name_lengths {
            let s = if len < 0 {
                let count = (len as i32 - i16::MIN as i32) as usize;
                let mut chars = Vec::with_capacity(count);
                for _ in 0..count {
                    chars.push(read_u16_le(&mut r)?);
                }
                utf16_lenient(&chars)
            } else {
                let mut buf = vec![0u8; len as usize];
                r.read_exact(&mut buf)?;
                let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
                String::from_utf8_lossy(&buf[..end]).into_owned()
            };
            names.insert(s);
        }

        let magic = read_u32_le(&mut r)?;
        ensure!(magic == STORE_MAGIC_START, "unexpected AssetRegistry store magic");
        let nbl_names_count = read_u32_le(&mut r)?;
        let names_count = read_u32_le(&mut r)?;
        let nbl_export_path_count = read_u32_le(&mut r)?;
        let export_path_count = read_u32_le(&mut r)?;
        let texts_count = read_u32_le(&mut r)?;
        let ansi_strings_count = read_u32_le(&mut r)?;
        let wide_strings_count = read_u32_le(&mut r)?;
        let _ansi_bytes = read_u32_le(&mut r)?;
        let _wide_bytes = read_u32_le(&mut r)?;
        let nbl_pair_count = read_u32_le(&mut r)?;
        let pair_count = read_u32_le(&mut r)?;
        let _text_bytes = read_u32_le(&mut r)?;

        let mut texts = Vec::with_capacity(texts_count as usize);
        for _ in 0..texts_count {
            let len = read_u32_le(&mut r)? as usize;
            ensure!(len >= 1, "invalid AssetRegistry localized text length");
            let mut chars = vec![0u8; len - 1];
            r.read_exact(&mut chars)?;
            let _nul = read_u8(&mut r)?;
            texts.push(String::from_utf8_lossy(&chars).into_owned());
        }

        let mut nbl_names = Vec::with_capacity(nbl_names_count as usize);
        for _ in 0..nbl_names_count {
            nbl_names.push(NameIndexFlagged::read(&mut r)?);
        }
        let mut store_names = Vec::with_capacity(names_count as usize);
        for _ in 0..names_count {
            store_names.push(NameIndexFlagged::read(&mut r)?);
        }
        let mut nbl_export_paths = Vec::with_capacity(nbl_export_path_count as usize);
        for _ in 0..nbl_export_path_count {
            nbl_export_paths.push(ExportPath::read(&mut r)?);
        }
        let mut export_paths = Vec::with_capacity(export_path_count as usize);
        for _ in 0..export_path_count {
            export_paths.push(ExportPath::read(&mut r)?);
        }
        for _ in 0..ansi_strings_count {
            let _ = read_u32_le(&mut r)?;
        }
        for _ in 0..wide_strings_count {
            let _ = read_u32_le(&mut r)?;
        }

        let mut ansi_strings = Vec::with_capacity(ansi_strings_count as usize);
        for _ in 0..ansi_strings_count {
            let mut buf = Vec::new();
            loop {
                let c = read_u8(&mut r)?;
                if c == 0 {
                    break;
                }
                buf.push(c);
            }
            ansi_strings.push(String::from_utf8_lossy(&buf).into_owned());
        }
        let mut wide_strings = Vec::with_capacity(wide_strings_count as usize);
        for _ in 0..wide_strings_count {
            let mut chars = Vec::new();
            loop {
                let c = read_u16_le(&mut r)?;
                if c == 0 {
                    break;
                }
                chars.push(c);
            }
            wide_strings.push(utf16_lenient(&chars));
        }
        let mut pairs = Vec::with_capacity(nbl_pair_count as usize);
        for _ in 0..nbl_pair_count {
            let name = read_u32_le(&mut r)?;
            let packed = read_u32_le(&mut r)?;
            let type_code = packed & 0x7;
            ensure!(type_code <= 6, "invalid AssetRegistry tag value type {type_code}");
            pairs.push(TagPair {
                name,
                type_code,
                index: packed >> 3,
            });
        }
        ensure!(
            read_u32_le(&mut r)? == STORE_MAGIC_END,
            "invalid AssetRegistry store footer"
        );

        let asset_count = read_u32_le(&mut r)?;
        let mut asset_data = Vec::with_capacity(asset_count as usize);
        for _ in 0..asset_count {
            let object_path = NameIndexFlagged::read(&mut r)?;
            let package_path = NameIndexFlagged::read(&mut r)?;
            let asset_class = NameIndexFlagged::read(&mut r)?;
            let package_name = NameIndexFlagged::read(&mut r)?;
            let asset_name = NameIndexFlagged::read(&mut r)?;
            let handle = read_u64_le(&mut r)?;
            let bundle_count = read_u32_le(&mut r)?;
            let chunk_count = read_u32_le(&mut r)?;
            let mut chunk_ids = Vec::with_capacity(chunk_count as usize);
            for _ in 0..chunk_count {
                chunk_ids.push(read_u32_le(&mut r)?);
            }
            let flags = read_u32_le(&mut r)?;
            asset_data.push(AssetData {
                object_path,
                package_path,
                asset_class,
                package_name,
                asset_name,
                tags_has_numberless: (handle >> 63) != 0,
                tags_num: (handle >> 32) as u16,
                tags_pair_begin: handle as u32,
                bundle_count,
                chunk_ids,
                flags,
            });
        }

        let dependencies_size = read_u64_le(&mut r)?;
        let dep_count = read_u32_le(&mut r)?;
        let mut dependencies = Vec::with_capacity(dep_count as usize);
        for _ in 0..dep_count {
            dependencies.push(read_u32_le(&mut r)?);
        }
        let package_data_buffer_size = read_u32_le(&mut r)?;

        Ok(Self {
            version,
            version_int,
            hash_version,
            names,
            store: Store {
                pair_count,
                texts,
                nbl_names,
                names: store_names,
                nbl_export_paths,
                export_paths,
                ansi_strings,
                wide_strings,
                pairs,
            },
            asset_data,
            dependencies_size,
            dependencies,
            package_data_buffer_size,
        })
    }

    pub fn write_to_vec(&self) -> Result<Vec<u8>> {
        let mut w = Vec::new();
        w.write_all(&self.version)?;
        w.extend_from_slice(&self.version_int.to_le_bytes());
        w.extend_from_slice(&(self.names.len() as u32).to_le_bytes());
        let name_bytes_total: u32 = self
            .names
            .iter()
            .map(|s| {
                if s.is_ascii() {
                    s.len() as u32
                } else {
                    s.encode_utf16().count() as u32 * 2
                }
            })
            .sum();
        w.extend_from_slice(&name_bytes_total.to_le_bytes());
        w.extend_from_slice(&self.hash_version.to_le_bytes());

        for name in &self.names {
            let lower = name.to_ascii_lowercase();
            let hash = if lower.is_ascii() {
                cityhash64(lower.as_bytes())
            } else {
                let utf16: Vec<u8> = lower
                    .encode_utf16()
                    .flat_map(|c| c.to_le_bytes())
                    .collect();
                cityhash64(&utf16)
            };
            w.extend_from_slice(&hash.to_le_bytes());
        }
        for name in &self.names {
            let len: i16 = if name.is_ascii() {
                name.len() as i16
            } else {
                (name.encode_utf16().count() as i16).wrapping_add(i16::MIN)
            };
            w.extend_from_slice(&len.to_be_bytes());
        }
        for name in &self.names {
            if name.is_ascii() {
                w.extend_from_slice(name.as_bytes());
            } else {
                for u in name.encode_utf16() {
                    w.extend_from_slice(&u.to_le_bytes());
                }
            }
        }

        let s = &self.store;
        w.extend_from_slice(&STORE_MAGIC_START.to_le_bytes());
        w.extend_from_slice(&(s.nbl_names.len() as u32).to_le_bytes());
        w.extend_from_slice(&(s.names.len() as u32).to_le_bytes());
        w.extend_from_slice(&(s.nbl_export_paths.len() as u32).to_le_bytes());
        w.extend_from_slice(&(s.export_paths.len() as u32).to_le_bytes());
        w.extend_from_slice(&(s.texts.len() as u32).to_le_bytes());
        w.extend_from_slice(&(s.ansi_strings.len() as u32).to_le_bytes());
        w.extend_from_slice(&(s.wide_strings.len() as u32).to_le_bytes());
        let ansi_bytes: u32 = s.ansi_strings.iter().map(|x| x.len() as u32 + 1).sum();
        let wide_bytes: u32 = s
            .wide_strings
            .iter()
            .map(|x| x.encode_utf16().count() as u32 + 1)
            .sum();
        w.extend_from_slice(&ansi_bytes.to_le_bytes());
        w.extend_from_slice(&wide_bytes.to_le_bytes());
        w.extend_from_slice(&(s.pairs.len() as u32).to_le_bytes());
        w.extend_from_slice(&s.pair_count.to_le_bytes());
        let text_bytes: u32 = s.texts.iter().map(|x| x.len() as u32 + 5).sum();
        w.extend_from_slice(&text_bytes.to_le_bytes());

        for t in &s.texts {
            w.extend_from_slice(&(t.len() as u32 + 1).to_le_bytes());
            w.extend_from_slice(t.as_bytes());
            w.push(0);
        }
        for n in &s.nbl_names {
            n.write(&mut w);
        }
        for n in &s.names {
            n.write(&mut w);
        }
        for ep in &s.nbl_export_paths {
            ep.write(&mut w);
        }
        for ep in &s.export_paths {
            ep.write(&mut w);
        }
        let mut off = 0u32;
        for a in &s.ansi_strings {
            w.extend_from_slice(&off.to_le_bytes());
            off += a.len() as u32 + 1;
        }
        let mut off = 0u32;
        for ws in &s.wide_strings {
            w.extend_from_slice(&off.to_le_bytes());
            off += ws.encode_utf16().count() as u32 + 1;
        }
        for a in &s.ansi_strings {
            w.extend_from_slice(a.as_bytes());
            w.push(0);
        }
        for ws in &s.wide_strings {
            for u in ws.encode_utf16() {
                w.extend_from_slice(&u.to_le_bytes());
            }
            w.extend_from_slice(&0u16.to_le_bytes());
        }
        for p in &s.pairs {
            w.extend_from_slice(&p.name.to_le_bytes());
            w.extend_from_slice(&((p.type_code & 0x7) | (p.index << 3)).to_le_bytes());
        }
        w.extend_from_slice(&STORE_MAGIC_END.to_le_bytes());

        w.extend_from_slice(&(self.asset_data.len() as u32).to_le_bytes());
        for a in &self.asset_data {
            a.object_path.write(&mut w);
            a.package_path.write(&mut w);
            a.asset_class.write(&mut w);
            a.package_name.write(&mut w);
            a.asset_name.write(&mut w);
            let handle = (u64::from(a.tags_has_numberless) << 63)
                | (u64::from(a.tags_num) << 32)
                | u64::from(a.tags_pair_begin);
            w.extend_from_slice(&handle.to_le_bytes());
            w.extend_from_slice(&a.bundle_count.to_le_bytes());
            w.extend_from_slice(&(a.chunk_ids.len() as u32).to_le_bytes());
            for c in &a.chunk_ids {
                w.extend_from_slice(&c.to_le_bytes());
            }
            w.extend_from_slice(&a.flags.to_le_bytes());
        }

        w.extend_from_slice(&self.dependencies_size.to_le_bytes());
        w.extend_from_slice(&(self.dependencies.len() as u32).to_le_bytes());
        for d in &self.dependencies {
            w.extend_from_slice(&d.to_le_bytes());
        }
        w.extend_from_slice(&self.package_data_buffer_size.to_le_bytes());
        Ok(w)
    }

    fn intern_name(&mut self, name: &str) -> NameIndexFlagged {
        if let Some(i) = self.names.get_index_of(name) {
            NameIndexFlagged(i as u32, None)
        } else {
            let i = self.names.len() as u32;
            self.names.insert(name.to_string());
            NameIndexFlagged(i, None)
        }
    }

    fn has_row(&self, object_path: &str, number: Option<u32>) -> bool {
        self.names.get_index_of(object_path).is_some_and(|i| {
            let target = NameIndexFlagged(i as u32, number);
            self.asset_data.iter().any(|a| a.object_path == target)
        })
    }

    pub fn populate_from_uasset(&mut self, pak_path_no_ext: &str, uasset_bytes: &[u8]) -> Result<()> {
        let game_path =
            pak_path_to_game_path(pak_path_no_ext).context("failed to derive /Game path")?;
        let package_path_str = game_path_parent(&game_path)
            .context("asset path has no parent directory")?
            .to_string();

        let asset = unreal_asset::Asset::new(
            Cursor::new(uasset_bytes),
            Some(Cursor::new(&[][..])),
            unreal_asset::engine_version::EngineVersion::VER_UE4_27,
            None,
        )
        .map_err(|e| anyhow!("{e}"))?;

        let root_idx = asset
            .asset_data
            .exports
            .iter()
            .enumerate()
            .find_map(|(i, e)| {
                let base = e.get_base_export();
                if base.outer_index.index == 0
                    && base
                        .object_flags
                        .contains(unreal_asset::flags::EObjectFlags::RF_PUBLIC)
                {
                    PackageIndex::from_export(i as i32).ok()
                } else {
                    None
                }
            })
            .context("no public root export in uasset")?;

        let root = asset.get_export(root_idx).context("root export missing")?;
        let asset_name_str = root.get_base_export().object_name.get_owned_content();
        let asset_class_str = asset
            .get_import(root.get_base_export().class_index)
            .context("invalid root export class import")?
            .object_name
            .get_owned_content();
        let object_path_str = format!("{game_path}.{asset_name_str}");

        if self.has_row(&object_path_str, None) {
            return Ok(());
        }

        let object_path = self.intern_name(&object_path_str);
        let package_path = self.intern_name(&package_path_str);
        let asset_class = self.intern_name(&asset_class_str);
        let package_name = self.intern_name(&game_path);
        let asset_name = self.intern_name(&asset_name_str);

        self.asset_data.push(AssetData {
            object_path,
            package_path,
            asset_class,
            package_name,
            asset_name,
            tags_has_numberless: true,
            tags_num: 0,
            tags_pair_begin: 0,
            bundle_count: 0,
            chunk_ids: Vec::new(),
            flags: 0,
        });

        if let (Some(an), Some(op), Some(ac)) = (
            asset_name_str.strip_suffix("_C"),
            object_path_str.strip_suffix("_C"),
            asset_class_str.strip_suffix("GeneratedClass"),
        ) {
            let op_idx = self.intern_name(op);
            let ac_idx = self.intern_name(ac);
            let an_idx = self.intern_name(an);
            self.asset_data.push(AssetData {
                object_path: op_idx,
                package_path,
                asset_class: ac_idx,
                package_name,
                asset_name: an_idx,
                tags_has_numberless: true,
                tags_num: 0,
                tags_pair_begin: 0,
                bundle_count: 0,
                chunk_ids: Vec::new(),
                flags: 0,
            });
        }
        Ok(())
    }
}

pub struct ModRegistry {
    registry: AssetRegistry,
    by_package: HashMap<String, Vec<usize>>,
}

impl ModRegistry {
    pub fn parse(data: &[u8], game: &AssetRegistry) -> Result<Self> {
        let registry = AssetRegistry::read(data)?;
        if (registry.version, registry.version_int) != (game.version, game.version_int) {
            bail!(
                "mod AssetRegistry version {} does not match game version {}",
                registry.version_int,
                game.version_int
            );
        }
        if registry.store.pair_count != 0 || registry.asset_data.iter().any(|a| a.bundle_count != 0)
        {
            bail!("mod AssetRegistry uses unsupported numbered tag pairs or asset bundles");
        }
        let mut by_package: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, row) in registry.asset_data.iter().enumerate() {
            let pkg = registry.names[row.package_name.0 as usize].to_ascii_lowercase();
            by_package.entry(pkg).or_default().push(i);
        }
        Ok(Self {
            registry,
            by_package,
        })
    }

    pub fn copy_rows(&self, to: &mut AssetRegistry, pak_path_no_ext: &str) -> bool {
        let Some(pkg) = pak_path_to_game_path(pak_path_no_ext) else {
            return false;
        };
        let Some(indices) = self.by_package.get(&pkg.to_ascii_lowercase()) else {
            return false;
        };
        let from = &self.registry;
        let s = &from.store;
        let remap_name = |to: &mut AssetRegistry, n: NameIndexFlagged| {
            NameIndexFlagged(to.intern_name(&from.names[n.0 as usize]).0, n.1)
        };
        let remap_ep = |to: &mut AssetRegistry, e: &ExportPath| ExportPath {
            object_path: remap_name(to, e.object_path),
            package_path: remap_name(to, e.package_path),
            asset_class: remap_name(to, e.asset_class),
        };
        fn push<T>(v: &mut Vec<T>, item: T) -> u32 {
            v.push(item);
            v.len() as u32 - 1
        }

        for row in indices.iter().map(|&i| &from.asset_data[i]) {
            let obj_name = &from.names[row.object_path.0 as usize];
            if to.has_row(obj_name, row.object_path.1) {
                continue;
            }
            let pair_begin = to.store.pairs.len() as u32;
            let start = row.tags_pair_begin as usize;
            let count = row.tags_num as usize;
            if start + count > s.pairs.len() {
                continue;
            }
            for p in &s.pairs[start..start + count] {
                let i = p.index as usize;
                let new_index = match p.type_code {
                    0 => push(&mut to.store.ansi_strings, s.ansi_strings[i].clone()),
                    1 => push(&mut to.store.wide_strings, s.wide_strings[i].clone()),
                    2 => {
                        let n = remap_name(to, s.nbl_names[i]);
                        push(&mut to.store.nbl_names, n)
                    }
                    3 => {
                        let n = remap_name(to, s.names[i]);
                        push(&mut to.store.names, n)
                    }
                    4 => {
                        let ep = remap_ep(to, &s.nbl_export_paths[i]);
                        push(&mut to.store.nbl_export_paths, ep)
                    }
                    5 => {
                        let ep = remap_ep(to, &s.export_paths[i]);
                        push(&mut to.store.export_paths, ep)
                    }
                    6 => push(&mut to.store.texts, s.texts[i].clone()),
                    _ => continue,
                };
                let key = to.intern_name(&from.names[p.name as usize]).0;
                to.store.pairs.push(TagPair {
                    name: key,
                    type_code: p.type_code,
                    index: new_index,
                });
            }
            let new_row = AssetData {
                object_path: remap_name(to, row.object_path),
                package_path: remap_name(to, row.package_path),
                asset_class: remap_name(to, row.asset_class),
                package_name: remap_name(to, row.package_name),
                asset_name: remap_name(to, row.asset_name),
                tags_has_numberless: true,
                tags_num: row.tags_num,
                tags_pair_begin: pair_begin,
                bundle_count: 0,
                chunk_ids: row.chunk_ids.clone(),
                flags: row.flags,
            };
            to.asset_data.push(new_row);
        }
        true
    }
}

#[allow(dead_code)]
fn _assert_seek<T: Seek>(_: &T) {}
