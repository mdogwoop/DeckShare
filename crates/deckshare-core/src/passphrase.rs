//! Read-only, bounded splay passphrase extraction. No console keys or secrets are embedded.
//! Only a verified module image profile is accepted; unknown builds fail closed.
use aes::{
    Aes128,
    cipher::{BlockDecrypt, BlockEncrypt, KeyInit},
};
use anyhow::{Context, Result, bail, ensure};
use flate2::read::DeflateDecoder;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{Cursor, Read, Seek, SeekFrom, Write},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

const LIMIT: usize = 128 * 1024 * 1024;
const HEADER: usize = 0xc00;
const TITLE: u64 = 0x0100000000001048;
const IMAGE_SHA: &str = "fda129244ada2e908a05d9cc971d66a185dfd3be119b6f5e35c5087499f49a76";
const PASSPHRASE_OFFSET: usize = 0x6c1520;
const MAX_SCAN_ENTRIES: usize = 20_000;
const ZIP_MAGIC: [u8; 4] = [0x50, 0x4b, 0x03, 0x04];

struct Keyset(BTreeMap<String, Vec<u8>>);

impl Keyset {
    fn load(path: &Path) -> Result<Self> {
        let mut text = String::new();
        File::open(path)
            .context("could not open the selected key file")?
            .take(4 * 1024 * 1024 + 1)
            .read_to_string(&mut text)
            .context("could not read the selected key file")?;
        ensure!(text.len() < 4 * 1024 * 1024, "key file is too large");
        let mut values = BTreeMap::new();
        for line in text.lines() {
            if let Some((name, value)) = line.split('#').next().unwrap_or("").split_once('=')
                && let Ok(value) = crate::ldn::unhex(value.trim())
            {
                values.insert(name.trim().to_owned(), value);
            }
        }
        Ok(Self(values))
    }

    fn get<const N: usize>(&self, name: &str) -> Result<[u8; N]> {
        self.0
            .get(name)
            .and_then(|v| v.as_slice().try_into().ok())
            .with_context(|| format!("key file lacks a valid {name}"))
    }
}

fn part(data: &[u8], start: usize, len: usize) -> Result<&[u8]> {
    data.get(start..start.checked_add(len).context("integer overflow")?)
        .context("truncated or invalid input")
}
fn u32le(data: &[u8], offset: usize) -> Result<usize> {
    Ok(u32::from_le_bytes(part(data, offset, 4)?.try_into()?) as usize)
}
fn u64le(data: &[u8], offset: usize) -> Result<u64> {
    Ok(u64::from_le_bytes(part(data, offset, 8)?.try_into()?))
}
fn bounded(value: u64) -> Result<usize> {
    ensure!(
        value <= LIMIT as u64,
        "input exceeds the 128 MiB extraction limit"
    );
    Ok(value as usize)
}
fn hash_matches(data: &[u8], expected: &[u8]) -> bool {
    Sha256::digest(data).as_slice() == expected
}

fn xts_header(data: &[u8], key: &[u8; 32]) -> Result<Vec<u8>> {
    ensure!(data.len() == HEADER, "truncated NCA header");
    let cipher = Aes128::new_from_slice(&key[..16])?;
    let tweak_cipher = Aes128::new_from_slice(&key[16..])?;
    let mut out = data.to_vec();
    for (index, sector) in out.as_chunks_mut::<512>().0.iter_mut().enumerate() {
        let mut tweak = (index as u128).to_be_bytes().into();
        tweak_cipher.encrypt_block(&mut tweak);
        for block in sector.as_chunks_mut::<16>().0 {
            let mut value = [0; 16];
            for i in 0..16 {
                value[i] = block[i] ^ tweak[i];
            }
            let mut value = value.into();
            cipher.decrypt_block(&mut value);
            for i in 0..16 {
                block[i] = value[i] ^ tweak[i];
            }
            let mut carry = 0;
            for byte in tweak.iter_mut() {
                let next = *byte >> 7;
                *byte = (*byte << 1) | carry;
                carry = next;
            }
            if carry != 0 {
                tweak[0] ^= 0x87;
            }
        }
    }
    Ok(out)
}

fn ctr(data: &mut [u8], key: &[u8; 16], upper: &[u8], absolute: u64) -> Result<()> {
    ensure!(
        upper.len() == 8 && absolute.is_multiple_of(16),
        "invalid NCA counter"
    );
    let cipher = Aes128::new(key.into());
    for (i, block) in data.chunks_mut(16).enumerate() {
        let mut counter = [0; 16];
        for j in 0..8 {
            counter[j] = upper[7 - j];
        }
        counter[8..].copy_from_slice(&(absolute / 16 + i as u64).to_be_bytes());
        let mut stream = counter.into();
        cipher.encrypt_block(&mut stream);
        for (byte, mask) in block.iter_mut().zip(stream) {
            *byte ^= mask;
        }
    }
    Ok(())
}

fn header<R: Read>(reader: &mut R, keys: &Keyset) -> Result<(Vec<u8>, bool)> {
    let mut bytes = vec![0; HEADER];
    reader
        .read_exact(&mut bytes)
        .context("could not read NCA header")?;
    let plaintext = matches!(part(&bytes, 0x200, 4)?, b"NCA2" | b"NCA3");
    if !plaintext {
        bytes = xts_header(&bytes, &keys.get("header_key")?)?;
    }
    ensure!(
        matches!(part(&bytes, 0x200, 4)?, b"NCA2" | b"NCA3"),
        "invalid NCA header or incorrect header_key"
    );
    Ok((bytes, plaintext))
}

fn main_from_nca<R: Read + Seek>(
    reader: &mut R,
    file_len: u64,
    h: &[u8],
    plaintext: bool,
    keys: &Keyset,
) -> Result<Vec<u8>> {
    ensure!(
        u64le(h, 0x210)? == TITLE && h[0x205] == 0,
        "not a Switch splay program NCA"
    );
    ensure!(
        part(h, 0x230, 16)?.iter().all(|b| *b == 0),
        "rights-managed NCA is unsupported"
    );
    ensure!(
        u64le(h, 0x208)? == file_len,
        "split or truncated NCA is unsupported"
    );
    let mut found = None;
    for i in 0..4 {
        let start = u32le(h, 0x240 + i * 16)? as u64 * 512;
        let end = u32le(h, 0x244 + i * 16)? as u64 * 512;
        if start == 0 {
            continue;
        }
        ensure!(
            start >= HEADER as u64 && end > start && end <= file_len,
            "invalid NCA section extent"
        );
        let fs = part(h, 0x400 + i * 512, 512)?;
        ensure!(
            hash_matches(fs, part(h, 0x280 + i * 32, 32)?),
            "NCA filesystem header hash mismatch"
        );
        if fs[2..4] != [1, 2] {
            continue;
        }
        ensure!(found.is_none(), "ambiguous ExeFS sections");
        let mut section = vec![0; bounded(end - start)?];
        reader.seek(SeekFrom::Start(start))?;
        reader.read_exact(&mut section)?;
        ensure!(
            matches!(fs[4], 1 | 3),
            "unsupported NCA encryption (requires standard AES-CTR)"
        );
        if !plaintext && fs[4] == 3 {
            let generation = h[0x206].max(h[0x220]).saturating_sub(1);
            let kind = ["application", "ocean", "system"]
                .get(h[0x207] as usize)
                .context("unknown NCA key area")?;
            let area: [u8; 16] = keys.get(&format!("key_area_key_{kind}_{generation:02x}"))?;
            let mut content_key = part(h, 0x320, 16)?.to_vec();
            Aes128::new((&area).into()).decrypt_block((&mut content_key[..]).into());
            ctr(
                &mut section,
                content_key.as_slice().try_into()?,
                part(fs, 0x140, 8)?,
                start,
            )?;
        }
        let table = part(
            &section,
            bounded(u64le(fs, 0x30)?)?,
            bounded(u64le(fs, 0x38)?)?,
        )?;
        ensure!(
            hash_matches(table, part(fs, 8, 32)?),
            "ExeFS hash table mismatch (wrong keys or damaged input)"
        );
        let pfs = part(
            &section,
            bounded(u64le(fs, 0x40)?)?,
            bounded(u64le(fs, 0x48)?)?,
        )?;
        let block = u32le(fs, 0x28)?;
        ensure!(
            (512..=4 * 1024 * 1024).contains(&block) && block.is_power_of_two(),
            "invalid ExeFS hash block size"
        );
        for (index, data) in pfs.chunks(block).enumerate() {
            ensure!(
                hash_matches(data, part(table, index * 32, 32)?),
                "ExeFS content hash mismatch"
            );
        }
        found = Some(pfs_main(pfs)?);
    }
    found.context("no supported ExeFS section found")
}

fn pfs_main(pfs: &[u8]) -> Result<Vec<u8>> {
    ensure!(part(pfs, 0, 4)? == b"PFS0", "invalid ExeFS magic");
    let count = u32le(pfs, 4)?;
    ensure!(count <= 256, "too many ExeFS entries");
    let strings = 16 + count * 24;
    let names = part(pfs, strings, u32le(pfs, 8)?)?;
    let base = strings + names.len();
    let mut main = None;
    for i in 0..count {
        let row = 16 + i * 24;
        let name = names
            .get(u32le(pfs, row + 16)?..)
            .context("invalid ExeFS name")?;
        let end = name
            .iter()
            .position(|b| *b == 0)
            .context("unterminated ExeFS name")?;
        if &name[..end] == b"main" {
            ensure!(main.is_none(), "duplicate main module");
            main = Some(
                part(
                    pfs,
                    base.checked_add(bounded(u64le(pfs, row)?)?)
                        .context("offset overflow")?,
                    bounded(u64le(pfs, row + 8)?)?,
                )?
                .to_vec(),
            );
        }
    }
    main.context("ExeFS has no main module")
}

fn lz4_block(input: &[u8], size: usize) -> Result<Vec<u8>> {
    ensure!(size <= LIMIT, "NSO segment is too large");
    let mut out = Vec::with_capacity(size);
    let mut pos = 0;
    fn length(input: &[u8], pos: &mut usize, nibble: usize) -> Result<usize> {
        let mut len = nibble;
        if nibble == 15 {
            loop {
                let byte = *input.get(*pos).context("truncated LZ4 length")?;
                *pos += 1;
                len = len
                    .checked_add(byte as usize)
                    .context("LZ4 length overflow")?;
                if byte != 255 {
                    break;
                }
            }
        }
        Ok(len)
    }
    while pos < input.len() {
        let token = input[pos];
        pos += 1;
        let literals = length(input, &mut pos, (token >> 4) as usize)?;
        ensure!(
            literals <= size - out.len(),
            "LZ4 output exceeds declared size"
        );
        out.extend_from_slice(part(input, pos, literals)?);
        pos += literals;
        if pos == input.len() {
            break;
        }
        let distance = u16::from_le_bytes(part(input, pos, 2)?.try_into()?) as usize;
        pos += 2;
        ensure!(
            distance > 0 && distance <= out.len(),
            "invalid LZ4 back-reference"
        );
        let count = length(input, &mut pos, (token & 15) as usize)?
            .checked_add(4)
            .context("LZ4 length overflow")?;
        ensure!(
            count <= size - out.len(),
            "LZ4 output exceeds declared size"
        );
        for _ in 0..count {
            out.push(out[out.len() - distance]);
        }
    }
    ensure!(out.len() == size, "NSO decompressed size mismatch");
    Ok(out)
}

fn nso_image(nso: &[u8]) -> Result<Vec<u8>> {
    ensure!(
        nso.len() >= 256 && part(nso, 0, 4)? == b"NSO0",
        "select an NSO main module, not a raw memory image"
    );
    let flags = u32le(nso, 12)?;
    ensure!(
        flags & !0x7f == 0,
        "unsupported NSO compression (ZBIC is not supported)"
    );
    let mut image = Vec::new();
    let mut ranges = Vec::new();
    for i in 0..3 {
        let row = 0x10 + i * 16;
        let offset = u32le(nso, row)?;
        let address = u32le(nso, row + 4)?;
        let size = u32le(nso, row + 8)?;
        let end = address.checked_add(size).context("NSO extent overflow")?;
        ensure!(end <= LIMIT && offset >= 256, "invalid NSO segment extent");
        ensure!(
            ranges.iter().all(|(a, b)| end <= *a || address >= *b),
            "overlapping NSO segments"
        );
        ranges.push((address, end));
        let compressed = flags & (1 << i) != 0;
        let data = part(
            nso,
            offset,
            if compressed {
                u32le(nso, 0x60 + i * 4)?
            } else {
                size
            },
        )?;
        let plain = if compressed {
            lz4_block(data, size)?
        } else {
            data.to_vec()
        };
        if flags & (1 << (i + 3)) != 0 {
            ensure!(
                hash_matches(&plain, part(nso, 0xa0 + i * 32, 32)?),
                "NSO segment hash mismatch"
            );
        }
        if end > image.len() {
            image.resize(end, 0);
        }
        image[address..end].copy_from_slice(&plain);
    }
    Ok(image)
}

fn secret_from_nso(nso: &[u8]) -> Result<[u8; 16]> {
    let image = nso_image(nso)?;
    ensure!(
        crate::ldn::hex(&Sha256::digest(&image)) == IMAGE_SHA,
        "unsupported splay build; no passphrase was written"
    );
    Ok(part(&image, PASSPHRASE_OFFSET, 16)?.try_into()?)
}

fn linked(path: &Path) -> Result<bool> {
    Ok(fs::symlink_metadata(path)?.file_type().is_symlink())
}

fn is_nca_candidate_name(name: &str) -> bool {
    let base = name.rsplit('/').next().unwrap_or(name);
    if base.is_empty() {
        return false;
    }
    let lower = base.to_ascii_lowercase();
    lower.ends_with(".nca") || lower == "00"
}

struct ZipEntryMeta {
    name: String,
    method: u16,
    comp_size: u64,
    uncomp_size: u64,
    local_header_offset: u64,
}

fn u16le(data: &[u8], offset: usize) -> Result<u16> {
    Ok(u16::from_le_bytes(part(data, offset, 2)?.try_into()?))
}

fn parse_zip_central_directory(file: &mut File) -> Result<Vec<ZipEntryMeta>> {
    let file_len = file.metadata()?.len();
    ensure!(file_len >= 22, "ZIP archive is truncated");
    let tail_len = file_len.min(65_536 + 22) as usize;
    file.seek(SeekFrom::Start(file_len - tail_len as u64))?;
    let mut tail = vec![0u8; tail_len];
    file.read_exact(&mut tail)?;

    // Locate End of Central Directory record (PK\x05\x06) from end
    let mut eocd_pos = None;
    for pos in (0..=tail_len - 22).rev() {
        if tail[pos..pos + 4] == [0x50, 0x4b, 0x05, 0x06] {
            let comment_len = u16le(&tail, pos + 20)? as usize;
            if pos + 22 + comment_len == tail_len {
                eocd_pos = Some(pos);
                break;
            }
        }
    }
    let eocd = eocd_pos.context("invalid ZIP archive (missing central directory)")?;
    let entry_count = u16le(&tail, eocd + 10)? as usize;
    let cd_size = u32le(&tail, eocd + 12)?;
    let cd_offset = u32le(&tail, eocd + 16)? as u64;
    ensure!(
        entry_count <= MAX_SCAN_ENTRIES,
        "ZIP archive exceeds maximum entry scan limit"
    );
    ensure!(
        cd_offset.saturating_add(cd_size as u64) <= file_len && cd_size <= 32 * 1024 * 1024,
        "ZIP central directory bounds are invalid"
    );

    file.seek(SeekFrom::Start(cd_offset))?;
    let mut cd = vec![0u8; cd_size];
    file.read_exact(&mut cd)?;

    let mut entries = Vec::with_capacity(entry_count.min(1024));
    let mut pos = 0usize;
    for _ in 0..entry_count {
        ensure!(
            pos + 46 <= cd.len() && cd[pos..pos + 4] == [0x50, 0x4b, 0x01, 0x02],
            "corrupted ZIP central directory entry"
        );
        let method = u16le(&cd, pos + 10)?;
        let comp_size = u32le(&cd, pos + 20)? as u64;
        let uncomp_size = u32le(&cd, pos + 24)? as u64;
        let name_len = u16le(&cd, pos + 28)? as usize;
        let extra_len = u16le(&cd, pos + 30)? as usize;
        let comment_len = u16le(&cd, pos + 32)? as usize;
        let local_header_offset = u32le(&cd, pos + 42)? as u64;
        let name = String::from_utf8_lossy(part(&cd, pos + 46, name_len)?).into_owned();
        pos = pos
            .checked_add(46 + name_len + extra_len + comment_len)
            .context("ZIP entry length overflow")?;
        if !name.ends_with('/') {
            entries.push(ZipEntryMeta {
                name,
                method,
                comp_size,
                uncomp_size,
                local_header_offset,
            });
        }
    }
    Ok(entries)
}

fn zip_entry_data_offset(file: &mut File, entry: &ZipEntryMeta) -> Result<u64> {
    file.seek(SeekFrom::Start(entry.local_header_offset))?;
    let mut lh = [0u8; 30];
    file.read_exact(&mut lh)?;
    ensure!(
        lh[..4] == ZIP_MAGIC,
        "invalid ZIP local file header for {}",
        entry.name
    );
    let name_len = u16le(&lh, 26)? as u64;
    let extra_len = u16le(&lh, 28)? as u64;
    entry
        .local_header_offset
        .checked_add(30 + name_len + extra_len)
        .context("ZIP data offset overflow")
}

fn read_zip_entry_prefix(file: &mut File, entry: &ZipEntryMeta, max_bytes: usize) -> Result<Vec<u8>> {
    let data_offset = zip_entry_data_offset(file, entry)?;
    file.seek(SeekFrom::Start(data_offset))?;
    let mut limited = file.take(entry.comp_size);
    let mut out = vec![0u8; max_bytes];
    match entry.method {
        0 => {
            limited.read_exact(&mut out)?;
        }
        8 => {
            let mut dec = DeflateDecoder::new(limited);
            dec.read_exact(&mut out)?;
        }
        other => bail!("unsupported ZIP compression method {other} for {}", entry.name),
    }
    Ok(out)
}

fn read_zip_entry_full(file: &mut File, entry: &ZipEntryMeta) -> Result<Vec<u8>> {
    let expected = bounded(entry.uncomp_size)?;
    let data_offset = zip_entry_data_offset(file, entry)?;
    file.seek(SeekFrom::Start(data_offset))?;
    let limited = file.take(entry.comp_size);
    let mut out = Vec::with_capacity(expected);
    match entry.method {
        0 => {
            limited.take(expected as u64 + 1).read_to_end(&mut out)?;
        }
        8 => {
            let dec = DeflateDecoder::new(limited);
            dec.take(expected as u64 + 1).read_to_end(&mut out)?;
        }
        other => bail!("unsupported ZIP compression method {other} for {}", entry.name),
    }
    ensure!(
        out.len() == expected,
        "ZIP entry {} size mismatch (expected {}, got {})",
        entry.name,
        expected,
        out.len()
    );
    Ok(out)
}

fn source_main_from_zip(
    file: &mut File,
    keys: &Keyset,
    cancel: &AtomicBool,
) -> Result<Vec<u8>> {
    let entries = parse_zip_central_directory(file)?;
    let mut found = None;
    for entry in &entries {
        ensure!(!cancel.load(Ordering::Relaxed), "extraction cancelled");
        if !is_nca_candidate_name(&entry.name) {
            continue;
        }
        if entry.uncomp_size < HEADER as u64 || entry.uncomp_size > LIMIT as u64 {
            continue;
        }
        if entry.method != 0 && entry.method != 8 {
            continue;
        }
        let Ok(prefix) = read_zip_entry_prefix(file, entry, HEADER) else {
            continue;
        };
        let mut hdr_cur = Cursor::new(prefix);
        let Ok((h, plain)) = header(&mut hdr_cur, keys) else {
            continue;
        };
        if u64le(&h, 0x210)? != TITLE || h[0x205] != 0 {
            continue;
        }
        ensure!(
            found.is_none(),
            "multiple splay Program NCAs found in firmware archive; extract and select the intended NCA directly"
        );
        let full_nca = read_zip_entry_full(file, entry)?;
        let len = full_nca.len() as u64;
        let mut cursor = Cursor::new(full_nca);
        found = Some(main_from_nca(&mut cursor, len, &h, plain, keys)?);
    }
    found.context("no Switch splay Program NCA (0100000000001048) found in firmware ZIP")
}

fn source_main(source: &Path, keys_path: &Path, cancel: &AtomicBool) -> Result<Vec<u8>> {
    ensure!(
        !linked(source)?,
        "symlinks are not accepted as extraction sources"
    );
    if source.is_file() {
        let mut file = File::open(source)?;
        let file_len = file.metadata()?.len();
        ensure!(file_len >= 4, "input file is too small");
        let mut magic = [0; 4];
        file.read_exact(&mut magic)?;
        file.seek(SeekFrom::Start(0))?;
        if magic == ZIP_MAGIC {
            let keys = Keyset::load(keys_path)?;
            return source_main_from_zip(&mut file, &keys, cancel);
        }
        ensure!(file_len <= LIMIT as u64, "input is too large");
        if magic == *b"NSO0" {
            let mut bytes = Vec::new();
            file.take((LIMIT + 1) as u64).read_to_end(&mut bytes)?;
            return Ok(bytes);
        }
        let keys = Keyset::load(keys_path)?;
        let (h, plain) = header(&mut file, &keys)?;
        return main_from_nca(&mut file, file_len, &h, plain, &keys);
    }
    let scan_root = if source.join("Contents/registered").is_dir() {
        source.join("Contents/registered")
    } else if source.is_dir() {
        source.to_owned()
    } else {
        bail!(
            "choose a Switch firmware folder (or SYSTEM/Contents/registered), firmware .zip, splay Program NCA, or ExeFS main NSO"
        );
    };
    ensure!(
        !linked(&scan_root)?,
        "linked firmware directory is not accepted"
    );
    let keys = Keyset::load(keys_path)?;
    let mut pending = vec![(scan_root, 0usize)];
    let mut visited = 0usize;
    let mut found = None;
    while let Some((directory, depth)) = pending.pop() {
        ensure!(!cancel.load(Ordering::Relaxed), "extraction cancelled");
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            visited += 1;
            ensure!(visited <= MAX_SCAN_ENTRIES, "directory scan limit exceeded");
            let path = entry.path();
            if linked(&path)? {
                continue;
            }
            if path.is_dir() {
                if depth < 3 {
                    pending.push((path, depth + 1));
                }
                continue;
            }
            let candidate = path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(is_nca_candidate_name);
            if !candidate {
                continue;
            }
            let mut file = File::open(&path)?;
            let file_len = file.metadata()?.len();
            if file_len < HEADER as u64 || file_len > LIMIT as u64 {
                continue;
            }
            let Ok((h, plain)) = header(&mut file, &keys) else {
                continue;
            };
            if u64le(&h, 0x210)? != TITLE || h[0x205] != 0 {
                continue;
            }
            ensure!(
                found.is_none(),
                "multiple splay Program NCAs found; select the intended NCA file directly"
            );
            found = Some(main_from_nca(&mut file, file_len, &h, plain, &keys)?);
        }
    }
    found.context("no Switch splay Program NCA (0100000000001048) found in selected folder")
}

/// Inspect whether a `prod.keys` file contains the `header_key` needed for NCA/firmware extraction.
pub fn prod_keys_has_header_key(keys: &Path) -> bool {
    Keyset::load(keys)
        .ok()
        .and_then(|k| k.get::<32>("header_key").ok())
        .is_some()
}

/// Writes exactly 16 bytes with 0600 permissions using create_new; never overwrites an existing file.
pub fn extract_to_file(
    source: &Path,
    keys: &Path,
    output: &Path,
    cancel: &AtomicBool,
) -> Result<()> {
    extract_to_managed_file(source, keys, output, false, cancel)
}

/// Extracts the 16-byte GameShare passphrase from an NCA, NSO, firmware ZIP, or firmware directory.
/// When `overwrite` is true, writes atomically with `0600` permissions (for managed `~/.config/deckshare/keys/`).
pub fn extract_to_managed_file(
    source: &Path,
    keys: &Path,
    output: &Path,
    overwrite: bool,
    cancel: &AtomicBool,
) -> Result<()> {
    let nso = source_main(source, keys, cancel)?;
    ensure!(!cancel.load(Ordering::Relaxed), "extraction cancelled");
    let secret = secret_from_nso(&nso)?;
    ensure!(!cancel.load(Ordering::Relaxed), "extraction cancelled");
    if overwrite {
        crate::config::atomic_write_private(output, &secret, 0o600)
    } else {
        save_secret(output, &secret)
    }
}

fn save_secret(output: &Path, secret: &[u8; 16]) -> Result<()> {
    if let Some(parent) = output.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts
        .open(output)
        .context("output already exists or cannot be created; choose a new private file")?;
    file.write_all(secret)?;
    file.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xts_matches_synthetic_vector() {
        let key: [u8; 32] = std::array::from_fn(|i| i as u8);
        let vector =
            crate::ldn::unhex("b3a5829f75001e33a3e33d96293537271839b0f42b2193fe6b6639f25fce3dc9")
                .unwrap();
        let mut header = vec![0; HEADER];
        header[512..544].copy_from_slice(&vector);
        let plain = xts_header(&header, &key).unwrap();
        assert_eq!(&plain[512..544], &(0u8..32).collect::<Vec<_>>());
    }

    #[test]
    fn checked_lz4_overlap_and_reject_corruption() {
        assert_eq!(
            lz4_block(&[0x32, b'a', b'b', b'c', 3, 0], 9).unwrap(),
            b"abcabcabc"
        );
        for data in [&[0x00, 0, 0][..], &[0xf0, 255][..], &[0x10, b'a', 2, 0][..]] {
            assert!(lz4_block(data, 16).is_err());
        }
    }

    #[test]
    fn unknown_image_never_yields_a_secret() {
        let mut nso = vec![0; 256];
        nso[..4].copy_from_slice(b"NSO0");
        for i in 0..3 {
            nso[0x10 + i * 16..0x14 + i * 16].copy_from_slice(&256u32.to_le_bytes());
        }
        assert!(secret_from_nso(&nso).is_err());
    }

    #[test]
    fn scans_synthetic_zip_stored_and_deflated_entries() {
        use flate2::{Compression, write::DeflateEncoder};
        // Build a minimal valid ZIP containing 1 stored file + 1 deflated .nca file (invalid header -> cleanly skipped)
        let mut zip_bytes = Vec::new();
        let entries_spec: Vec<(&str, u16, Vec<u8>)> = vec![
            ("readme.txt", 0, b"hello".to_vec()),
            ("firmware/dummy.nca", 8, vec![0x42u8; HEADER + 64]),
        ];
        let mut cd = Vec::new();
        for (name, method, raw) in &entries_spec {
            let lh_offset = zip_bytes.len() as u32;
            let comp = if *method == 8 {
                let mut enc = DeflateEncoder::new(Vec::new(), Compression::fast());
                enc.write_all(raw).unwrap();
                enc.finish().unwrap()
            } else {
                raw.clone()
            };
            // Local file header
            zip_bytes.extend_from_slice(&ZIP_MAGIC);
            zip_bytes.extend_from_slice(&20u16.to_le_bytes());
            zip_bytes.extend_from_slice(&0u16.to_le_bytes());
            zip_bytes.extend_from_slice(&method.to_le_bytes());
            zip_bytes.extend_from_slice(&0u32.to_le_bytes()); // time/date
            zip_bytes.extend_from_slice(&0u32.to_le_bytes()); // crc
            zip_bytes.extend_from_slice(&(comp.len() as u32).to_le_bytes());
            zip_bytes.extend_from_slice(&(raw.len() as u32).to_le_bytes());
            zip_bytes.extend_from_slice(&(name.len() as u16).to_le_bytes());
            zip_bytes.extend_from_slice(&0u16.to_le_bytes());
            zip_bytes.extend_from_slice(name.as_bytes());
            zip_bytes.extend_from_slice(&comp);

            // Central directory entry
            cd.extend_from_slice(&[0x50, 0x4b, 0x01, 0x02]);
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&method.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&(comp.len() as u32).to_le_bytes());
            cd.extend_from_slice(&(raw.len() as u32).to_le_bytes());
            cd.extend_from_slice(&(name.len() as u16).to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&lh_offset.to_le_bytes());
            cd.extend_from_slice(name.as_bytes());
        }
        let cd_offset = zip_bytes.len() as u32;
        zip_bytes.extend_from_slice(&cd);
        // EOCD
        zip_bytes.extend_from_slice(&[0x50, 0x4b, 0x05, 0x06]);
        zip_bytes.extend_from_slice(&0u32.to_le_bytes());
        zip_bytes.extend_from_slice(&(entries_spec.len() as u16).to_le_bytes());
        zip_bytes.extend_from_slice(&(entries_spec.len() as u16).to_le_bytes());
        zip_bytes.extend_from_slice(&(cd.len() as u32).to_le_bytes());
        zip_bytes.extend_from_slice(&cd_offset.to_le_bytes());
        zip_bytes.extend_from_slice(&0u16.to_le_bytes());

        let tmp_dir = std::env::temp_dir().join(format!("deckshare-zip-test-{}", std::process::id()));
        let _ = fs::create_dir_all(&tmp_dir);
        let zip_path = tmp_dir.join("fw.zip");
        let keys_path = tmp_dir.join("prod.keys");
        fs::write(&zip_path, &zip_bytes).unwrap();
        fs::write(&keys_path, "header_key = 0000000000000000000000000000000000000000000000000000000000000000\n").unwrap();

        let mut f = File::open(&zip_path).unwrap();
        let parsed = parse_zip_central_directory(&mut f).unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[1].name, "firmware/dummy.nca");
        let prefix = read_zip_entry_prefix(&mut f, &parsed[1], HEADER).unwrap();
        assert_eq!(prefix.len(), HEADER);
        assert!(prefix.iter().all(|&b| b == 0x42));

        // End-to-end extraction cleanly fails closed (no matching splay NCA)
        let out_path = tmp_dir.join("pass.bin");
        let err = extract_to_file(&zip_path, &keys_path, &out_path, &AtomicBool::new(false))
            .unwrap_err();
        assert!(err.to_string().contains("0100000000001048"));
        assert!(!out_path.exists());
        let _ = fs::remove_dir_all(&tmp_dir);
    }
}
