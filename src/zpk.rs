use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::thread;

use crate::archive::{mem_budget, EntryInfo, Stats};

pub const MAGIC: &[u8; 5] = b"ZPK\x01\x01";
const CHUNK_SIZE: usize = 65536;
const HASH_BITS: usize = 12;
const HASH_SIZE: usize = 1 << HASH_BITS;

const CRC_TABLE: [u32; 256] = {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut j = 0;
        while j < 8 {
            c = if c & 1 != 0 { 0xEDB88320 ^ (c >> 1) } else { c >> 1 };
            j += 1;
        }
        t[i] = c;
        i += 1;
    }
    t
};

#[inline]
pub fn crc32_update(mut crc: u32, data: &[u8]) -> u32 {
    crc = !crc;
    for &b in data {
        crc = CRC_TABLE[((crc ^ b as u32) & 0xFF) as usize] ^ (crc >> 8);
    }
    !crc
}

#[inline]
fn hash4(data: &[u8], i: usize) -> usize {
    let v = u32::from_le_bytes([data[i], data[i + 1], data[i + 2], data[i + 3]]);
    (v.wrapping_mul(2654435761) >> (32 - HASH_BITS)) as usize
}

fn write_ext_len(out: &mut [u8], oi: &mut usize, mut len: usize, cap: usize) -> bool {
    while len >= 255 {
        if *oi >= cap { return false; }
        out[*oi] = 255;
        *oi += 1;
        len -= 255;
    }
    if *oi >= cap { return false; }
    out[*oi] = len as u8;
    *oi += 1;
    true
}

fn lz_compress(src: &[u8], out: &mut [u8], ht: &mut [u16; HASH_SIZE]) -> Option<usize> {
    let n = src.len();
    if n < 13 { return None; }
    let (limit, cap) = (n - 5, n - 1);
    ht.fill(0);
    let (mut ip, mut anchor, mut oi) = (0usize, 0usize, 0usize);

    while ip < limit {
        let h = hash4(src, ip);
        let ref_i = ht[h] as usize;
        ht[h] = ip as u16;

        if ref_i < ip && ip - ref_i <= 65535 && src[ref_i..ref_i + 4] == src[ip..ip + 4] {
            let mut mlen = 4;
            while ip + mlen < limit && src[ref_i + mlen] == src[ip + mlen] {
                mlen += 1;
            }
            let lit_len = ip - anchor;
            if oi >= cap { return None; }
            let token_pos = oi;
            oi += 1;
            out[token_pos] = ((lit_len.min(15) as u8) << 4) | ((mlen - 4).min(15) as u8);

            if lit_len >= 15 && !write_ext_len(out, &mut oi, lit_len - 15, cap) { return None; }
            if oi + lit_len + 2 >= cap { return None; }
            out[oi..oi + lit_len].copy_from_slice(&src[anchor..ip]);
            oi += lit_len;
            out[oi..oi + 2].copy_from_slice(&((ip - ref_i) as u16).to_le_bytes());
            oi += 2;
            if mlen - 4 >= 15 && !write_ext_len(out, &mut oi, mlen - 19, cap) { return None; }

            ip += mlen;
            anchor = ip;
        } else {
            ip += 1;
        }
    }

    let lit_len = n - anchor;
    if oi >= cap { return None; }
    out[oi] = (lit_len.min(15) as u8) << 4;
    oi += 1;
    if lit_len >= 15 && !write_ext_len(out, &mut oi, lit_len - 15, cap) { return None; }
    if oi + lit_len > cap { return None; }
    out[oi..oi + lit_len].copy_from_slice(&src[anchor..n]);
    oi += lit_len;
    Some(oi)
}

fn lz_decompress(src: &[u8], dst: &mut [u8]) -> io::Result<()> {
    let (mut si, mut di) = (0usize, 0usize);
    let err = || io::Error::new(io::ErrorKind::InvalidData, "corrupt ZPK block");

    while si < src.len() {
        let token = src[si];
        si += 1;
        let mut lit_len = (token >> 4) as usize;
        if lit_len == 15 {
            loop {
                if si >= src.len() { return Err(err()); }
                let b = src[si] as usize;
                si += 1;
                lit_len += b;
                if b != 255 { break; }
            }
        }
        if si + lit_len > src.len() || di + lit_len > dst.len() { return Err(err()); }
        dst[di..di + lit_len].copy_from_slice(&src[si..si + lit_len]);
        si += lit_len;
        di += lit_len;
        if si == src.len() { break; }

        if si + 2 > src.len() { return Err(err()); }
        let offset = u16::from_le_bytes([src[si], src[si + 1]]) as usize;
        si += 2;
        if offset == 0 || offset > di { return Err(err()); }

        let mut match_len = (token & 0x0F) as usize + 4;
        if (token & 0x0F) == 15 {
            loop {
                if si >= src.len() { return Err(err()); }
                let b = src[si] as usize;
                si += 1;
                match_len += b;
                if b != 255 { break; }
            }
        }
        if di + match_len > dst.len() { return Err(err()); }
        let mut mpos = di - offset;
        for _ in 0..match_len {
            dst[di] = dst[mpos];
            di += 1;
            mpos += 1;
        }
    }
    if di != dst.len() { return Err(err()); }
    Ok(())
}

pub fn sanitize_rel_path(p: &Path) -> String {
    p.components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn read_u8<R: Read>(r: &mut R) -> io::Result<u8> {
    let mut b = [0u8; 1];
    r.read_exact(&mut b)?;
    Ok(b[0])
}
fn read_u16<R: Read>(r: &mut R) -> io::Result<u16> {
    let mut b = [0u8; 2];
    r.read_exact(&mut b)?;
    Ok(u16::from_le_bytes(b))
}
fn read_u32<R: Read>(r: &mut R) -> io::Result<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}

fn verify_magic<R: Read>(r: &mut R) -> io::Result<()> {
    let mut m = [0u8; 5];
    r.read_exact(&mut m)?;
    if &m != MAGIC {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid ZPK magic"));
    }
    Ok(())
}

fn pack_one<W: Write>(
    w: &mut W,
    disk_path: &Path,
    arch_name: &str,
    compress: bool,
    done: &mut u64,
    total: u64,
    cb: &mut dyn FnMut(u64, u64, &str) -> bool,
) -> io::Result<(u64, u64)> {
    let nb = arch_name.as_bytes();
    if nb.is_empty() || nb.len() > u16::MAX as usize {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid path length"));
    }
    let mut f = File::open(disk_path)?;
    w.write_all(&[1u8])?;
    w.write_all(&(nb.len() as u16).to_le_bytes())?;
    w.write_all(nb)?;

    let budget = mem_budget();
    let batch_cap = if compress { budget.zpk_batch } else { 1 };
    let (mut orig, mut packed, mut crc) = (0u64, 0u64, 0u32);
    let mut raw_batch: Vec<Vec<u8>> = Vec::with_capacity(batch_cap);

    loop {
        if !cb(*done, total, arch_name) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        raw_batch.clear();
        for _ in 0..batch_cap {
            let mut chunk = vec![0u8; CHUNK_SIZE];
            let mut n = 0;
            while n < CHUNK_SIZE {
                let r = f.read(&mut chunk[n..])?;
                if r == 0 { break; }
                n += r;
            }
            if n == 0 { break; }
            chunk.truncate(n);
            raw_batch.push(chunk);
        }
        if raw_batch.is_empty() { break; }

        let encoded: Vec<(u8, Vec<u8>)> = if compress && raw_batch.len() > 1 && budget.threads > 1 {
            let per_worker = raw_batch.len().div_ceil(budget.threads);
            thread::scope(|s| {
                let handles: Vec<_> = raw_batch
                    .chunks(per_worker)
                    .map(|slice| {
                        s.spawn(move || {
                            let mut comp = vec![0u8; CHUNK_SIZE];
                            let mut ht = vec![0u16; HASH_SIZE].into_boxed_slice();
                            let ht_arr: &mut [u16; HASH_SIZE] = (&mut *ht).try_into().unwrap();
                            slice
                                .iter()
                                .map(|raw| {
                                    if let Some(clen) = lz_compress(raw, &mut comp, ht_arr) {
                                        (1u8, comp[..clen].to_vec())
                                    } else {
                                        (0u8, Vec::new())
                                    }
                                })
                                .collect::<Vec<_>>()
                        })
                    })
                    .collect();
                handles.into_iter().flat_map(|h| h.join().unwrap()).collect()
            })
        } else {
            let mut comp = vec![0u8; CHUNK_SIZE];
            let mut ht = vec![0u16; HASH_SIZE].into_boxed_slice();
            let ht_arr: &mut [u16; HASH_SIZE] = (&mut *ht).try_into().unwrap();
            raw_batch
                .iter()
                .map(|raw| {
                    if compress {
                        if let Some(clen) = lz_compress(raw, &mut comp, ht_arr) {
                            return (1u8, comp[..clen].to_vec());
                        }
                    }
                    (0u8, Vec::new())
                })
                .collect()
        };

        for (raw, (flag, comp)) in raw_batch.iter().zip(encoded.iter()) {
            let n = raw.len();
            orig += n as u64;
            *done += n as u64;
            crc = crc32_update(crc, raw);
            w.write_all(&(n as u32).to_le_bytes())?;
            if *flag == 1 {
                w.write_all(&[1u8])?;
                w.write_all(&(comp.len() as u32).to_le_bytes())?;
                w.write_all(comp)?;
                packed += comp.len() as u64;
            } else {
                w.write_all(&[0u8])?;
                w.write_all(&(n as u32).to_le_bytes())?;
                w.write_all(raw)?;
                packed += n as u64;
            }
        }
        if !cb(*done, total, arch_name) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
    }
    w.write_all(&0u32.to_le_bytes())?;
    w.write_all(&crc.to_le_bytes())?;
    Ok((orig, packed))
}

fn calc_total(root: &Path, acc: &mut u64) -> io::Result<()> {
    let meta = fs::symlink_metadata(root)?;
    if meta.is_file() {
        *acc += meta.len();
    } else if meta.is_dir() {
        for e in fs::read_dir(root)? {
            calc_total(&e?.path(), acc)?;
        }
    }
    Ok(())
}

fn walk_pack<W: Write>(
    w: &mut W,
    root: &Path,
    base: &Path,
    compress: bool,
    st: &mut Stats,
    done: &mut u64,
    total: u64,
    cb: &mut dyn FnMut(u64, u64, &str) -> bool,
) -> io::Result<()> {
    let meta = fs::symlink_metadata(root)?;
    if meta.is_file() {
        let rel = root.strip_prefix(base).unwrap_or(root);
        let name = sanitize_rel_path(rel);
        let (o, p) = pack_one(w, root, &name, compress, done, total, cb)?;
        st.files += 1;
        st.orig_bytes += o;
        st.packed_bytes += p;
    } else if meta.is_dir() {
        for e in fs::read_dir(root)? {
            walk_pack(w, &e?.path(), base, compress, st, done, total, cb)?;
        }
    }
    Ok(())
}

pub fn compress_with_progress(
    archive: &Path,
    inputs: &[PathBuf],
    compress_flag: bool,
    cb: &mut dyn FnMut(u64, u64, &str) -> bool,
) -> io::Result<Stats> {
    let mut total = 0u64;
    for inp in inputs { let _ = calc_total(inp, &mut total); }
    let io_buf = mem_budget().io_buf;
    let res = (|| -> io::Result<Stats> {
        let mut w = BufWriter::with_capacity(io_buf, File::create(archive)?);
        w.write_all(MAGIC)?;
        let mut st = Stats::default();
        let mut done = 0u64;
        for inp in inputs {
            let base = inp.parent().unwrap_or_else(|| Path::new(""));
            walk_pack(&mut w, inp, base, compress_flag, &mut st, &mut done, total, cb)?;
        }
        w.write_all(&[0u8])?;
        w.flush()?;
        Ok(st)
    })();
    if res.is_err() {
        let _ = fs::remove_file(archive);
    }
    res
}

pub fn list(archive: &Path) -> io::Result<Vec<EntryInfo>> {
    let mut r = BufReader::with_capacity(CHUNK_SIZE, File::open(archive)?);
    verify_magic(&mut r)?;
    let mut entries = Vec::new();
    let mut name_buf = Vec::with_capacity(256);

    loop {
        let tag = read_u8(&mut r)?;
        if tag == 0 { break; }
        if tag != 1 { return Err(io::Error::new(io::ErrorKind::InvalidData, "bad tag")); }
        let nlen = read_u16(&mut r)? as usize;
        name_buf.resize(nlen, 0);
        r.read_exact(&mut name_buf)?;
        let name = String::from_utf8_lossy(&name_buf).into_owned();

        let (mut orig, mut packed) = (0u64, 0u64);
        loop {
            let raw_len = read_u32(&mut r)?;
            if raw_len == 0 { break; }
            let _flag = read_u8(&mut r)?;
            let comp_len = read_u32(&mut r)?;
            r.seek(SeekFrom::Current(comp_len as i64))?;
            orig += raw_len as u64;
            packed += comp_len as u64;
        }
        let crc = read_u32(&mut r)?;
        entries.push(EntryInfo { name, orig_size: orig, packed_size: packed, crc32: Some(crc) });
    }
    Ok(entries)
}

pub fn extract_with_progress(
    archive: &Path,
    dest: Option<&Path>,
    flat: bool,
    test_only: bool,
    cb: &mut dyn FnMut(u64, u64, &str) -> bool,
) -> io::Result<Stats> {
    let budget = mem_budget();
    let f = File::open(archive)?;
    let total = f.metadata().map(|m| m.len()).unwrap_or(0);
    let mut r = BufReader::with_capacity(budget.io_buf, f);
    verify_magic(&mut r)?;
    let mut name_buf = Vec::with_capacity(256);
    let base_dir = dest.unwrap_or_else(|| Path::new("."));
    let mut st = Stats::default();
    let batch_cap = budget.zpk_batch;

    loop {
        let tag = read_u8(&mut r)?;
        if tag == 0 { break; }
        if tag != 1 { return Err(io::Error::new(io::ErrorKind::InvalidData, "bad tag")); }
        let nlen = read_u16(&mut r)? as usize;
        name_buf.resize(nlen, 0);
        r.read_exact(&mut name_buf)?;
        let safe_rel = sanitize_rel_path(Path::new(String::from_utf8_lossy(&name_buf).as_ref()));

        if !cb(st.packed_bytes.min(total), total, &safe_rel) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }

        let out_path = if test_only {
            None
        } else {
            let p = if flat {
                base_dir.join(Path::new(&safe_rel).file_name().unwrap_or_else(|| "file".as_ref()))
            } else {
                base_dir.join(&safe_rel)
            };
            if let Some(parent) = p.parent() { fs::create_dir_all(parent)?; }
            Some(p)
        };
        let mut out_file = match &out_path {
            Some(p) => Some(BufWriter::with_capacity(budget.io_buf, File::create(p)?)),
            None => None,
        };

        let mut crc = 0u32;
        let mut file_done = false;
        let mut batch: Vec<(usize, u8, Vec<u8>)> = Vec::with_capacity(batch_cap);

        let loop_res: io::Result<()> = (|| {
            while !file_done {
                if !cb(st.packed_bytes.min(total), total, &safe_rel) {
                    return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
                }
                batch.clear();
                for _ in 0..batch_cap {
                    let raw_len = read_u32(&mut r)? as usize;
                    if raw_len == 0 {
                        file_done = true;
                        break;
                    }
                    if raw_len > CHUNK_SIZE {
                        return Err(io::Error::new(io::ErrorKind::InvalidData, "chunk too large"));
                    }
                    let flag = read_u8(&mut r)?;
                    let comp_len = read_u32(&mut r)? as usize;
                    if comp_len > CHUNK_SIZE {
                        return Err(io::Error::new(io::ErrorKind::InvalidData, "comp chunk too large"));
                    }
                    let mut buf = vec![0u8; comp_len];
                    r.read_exact(&mut buf)?;
                    batch.push((raw_len, flag, buf));
                }
                if batch.is_empty() { break; }

                let decoded: Vec<io::Result<(Vec<u8>, u64)>> = if batch.len() > 1 && budget.threads > 1 {
                    let per_worker = batch.len().div_ceil(budget.threads);
                    thread::scope(|s| {
                        let handles: Vec<_> = batch
                            .chunks(per_worker)
                            .map(|slice| {
                                s.spawn(move || {
                                    slice
                                        .iter()
                                        .map(|(raw_len, flag, comp)| {
                                            let clen = comp.len() as u64;
                                            if *flag == 0 {
                                                Ok((comp.clone(), clen))
                                            } else {
                                                let mut out = vec![0u8; *raw_len];
                                                lz_decompress(comp, &mut out)?;
                                                Ok((out, clen))
                                            }
                                        })
                                        .collect::<Vec<_>>()
                                })
                            })
                            .collect();
                        handles.into_iter().flat_map(|h| h.join().unwrap()).collect()
                    })
                } else {
                    batch
                        .iter()
                        .map(|(raw_len, flag, comp)| {
                            let clen = comp.len() as u64;
                            if *flag == 0 {
                                Ok((comp.clone(), clen))
                            } else {
                                let mut out = vec![0u8; *raw_len];
                                lz_decompress(comp, &mut out)?;
                                Ok((out, clen))
                            }
                        })
                        .collect()
                };

                for item in decoded {
                    let (data, clen) = item?;
                    crc = crc32_update(crc, &data);
                    st.orig_bytes += data.len() as u64;
                    st.packed_bytes += clen;
                    if let Some(ref mut w) = out_file { w.write_all(&data)?; }
                }
                if !cb(st.packed_bytes.min(total), total, &safe_rel) {
                    return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
                }
            }
            let expected = read_u32(&mut r)?;
            if crc != expected {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("CRC mismatch: {safe_rel}"),
                ));
            }
            if let Some(ref mut w) = out_file { w.flush()?; }
            Ok(())
        })();

        drop(out_file);
        if let Err(e) = loop_res {
            if let Some(p) = &out_path { let _ = fs::remove_file(p); }
            return Err(e);
        }
        st.files += 1;
    }
    Ok(st)
}
