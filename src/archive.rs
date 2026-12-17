use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::thread;

use flate2::read::MultiGzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::zpk::{self, sanitize_rel_path};

const IO_BUF: usize = 65536;
const PAR_GZ_BLOCK: usize = 256 * 1024;
const PAR_ZIP_MAX_FILE: u64 = 16 * 1024 * 1024;

pub fn worker_threads() -> usize {
    thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(1, 16)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Zip,
    SevenZ,
    TarGz,
    Tar,
    Zpk,
}

impl Format {
    pub fn from_path(p: &Path) -> Option<Self> {
        let name = p.file_name()?.to_string_lossy().to_ascii_lowercase();
        if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
            Some(Self::TarGz)
        } else if name.ends_with(".zip") {
            Some(Self::Zip)
        } else if name.ends_with(".7z") {
            Some(Self::SevenZ)
        } else if name.ends_with(".tar") {
            Some(Self::Tar)
        } else if name.ends_with(".zpk") {
            Some(Self::Zpk)
        } else {
            None
        }
    }

    pub fn detect(p: &Path) -> io::Result<Self> {
        if let Ok(mut f) = File::open(p) {
            let mut hdr = [0u8; 6];
            if let Ok(n) = f.read(&mut hdr) {
                if n >= 5 && &hdr[..5] == zpk::MAGIC { return Ok(Self::Zpk); }
                if n >= 4 && &hdr[..4] == b"PK\x03\x04" { return Ok(Self::Zip); }
                if n >= 6 && &hdr[..6] == b"7z\xBC\xAF\x27\x1C" { return Ok(Self::SevenZ); }
                if n >= 2 && hdr[0] == 0x1F && hdr[1] == 0x8B { return Ok(Self::TarGz); }
            }
        }
        Self::from_path(p).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "unsupported archive format")
        })
    }
}

#[derive(Debug, Clone)]
pub struct EntryInfo {
    pub name: String,
    pub orig_size: u64,
    pub packed_size: u64,
    pub crc32: Option<u32>,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct Stats {
    pub files: usize,
    pub orig_bytes: u64,
    pub packed_bytes: u64,
}

fn copy_stream<R: Read + ?Sized, W: Write>(
    r: &mut R,
    w: &mut W,
    buf: &mut [u8],
    done: &mut u64,
    total: u64,
    name: &str,
    cb: &mut dyn FnMut(u64, u64, &str) -> bool,
) -> io::Result<u64> {
    let mut copied = 0u64;
    loop {
        if !cb(*done, total, name) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        let n = r.read(buf)?;
        if n == 0 { break; }
        w.write_all(&buf[..n])?;
        copied += n as u64;
        *done += n as u64;
    }
    let _ = cb(*done, total, name);
    Ok(copied)
}

fn write_extracted_file<R: Read + ?Sized>(
    r: &mut R,
    out_p: &Path,
    buf: &mut [u8],
    done: &mut u64,
    total: u64,
    name: &str,
    cb: &mut dyn FnMut(u64, u64, &str) -> bool,
) -> io::Result<u64> {
    if !cb(*done, total, name) {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
    }
    if let Some(p) = out_p.parent() { fs::create_dir_all(p)?; }
    let res = (|| -> io::Result<u64> {
        let mut w = BufWriter::with_capacity(IO_BUF, File::create(out_p)?);
        let copied = copy_stream(r, &mut w, buf, done, total, name, cb)?;
        w.flush()?;
        Ok(copied)
    })();
    if res.is_err() {
        let _ = fs::remove_file(out_p);
    }
    res
}

fn drain_stream<R: Read + ?Sized>(
    r: &mut R,
    buf: &mut [u8],
    done: &mut u64,
    total: u64,
    name: &str,
    cb: &mut dyn FnMut(u64, u64, &str) -> bool,
) -> io::Result<u64> {
    let mut read_total = 0u64;
    loop {
        if !cb(*done, total, name) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        let n = r.read(buf)?;
        if n == 0 { break; }
        read_total += n as u64;
        *done += n as u64;
    }
    let _ = cb(*done, total, name);
    Ok(read_total)
}

fn target_path(dest: &Path, safe_rel: &str, flat: bool) -> PathBuf {
    if flat {
        dest.join(Path::new(safe_rel).file_name().unwrap_or_else(|| "file".as_ref()))
    } else {
        dest.join(safe_rel)
    }
}

fn collect_files(root: &Path, base: &Path, out: &mut Vec<(PathBuf, String, u64)>) -> io::Result<()> {
    let meta = fs::symlink_metadata(root)?;
    if meta.is_file() {
        let rel = root.strip_prefix(base).unwrap_or(root);
        let name = sanitize_rel_path(rel);
        if !name.is_empty() {
            out.push((root.to_path_buf(), name, meta.len()));
        }
    } else if meta.is_dir() {
        for e in fs::read_dir(root)? {
            collect_files(&e?.path(), base, out)?;
        }
    }
    Ok(())
}

/// Multi-core RFC 1952 concatenated gzip stream writer (pigz-style, bounded RAM).
struct ParGzWriter<W: Write> {
    inner: W,
    level: Compression,
    batch: Vec<Vec<u8>>,
    cur: Vec<u8>,
    batch_cap: usize,
}

impl<W: Write> ParGzWriter<W> {
    fn new(inner: W, level: Compression) -> Self {
        let cap = worker_threads();
        Self {
            inner,
            level,
            batch: Vec::with_capacity(cap),
            cur: Vec::with_capacity(PAR_GZ_BLOCK),
            batch_cap: cap,
        }
    }

    fn flush_batch(&mut self) -> io::Result<()> {
        if self.batch.is_empty() { return Ok(()); }
        let lvl = self.level;
        let blocks = std::mem::take(&mut self.batch);
        let compressed: Vec<io::Result<Vec<u8>>> = if blocks.len() > 1 {
            thread::scope(|s| {
                let handles: Vec<_> = blocks
                    .into_iter()
                    .map(|blk| {
                        s.spawn(move || {
                            let mut enc = GzEncoder::new(Vec::with_capacity(blk.len() / 2), lvl);
                            enc.write_all(&blk)?;
                            enc.finish()
                        })
                    })
                    .collect();
                handles.into_iter().map(|h| h.join().unwrap()).collect()
            })
        } else {
            blocks
                .into_iter()
                .map(|blk| {
                    let mut enc = GzEncoder::new(Vec::with_capacity(blk.len() / 2), lvl);
                    enc.write_all(&blk)?;
                    enc.finish()
                })
                .collect()
        };
        for item in compressed {
            let data = item?;
            self.inner.write_all(&data)?;
        }
        Ok(())
    }

    fn finish(mut self) -> io::Result<W> {
        if !self.cur.is_empty() {
            let blk = std::mem::take(&mut self.cur);
            self.batch.push(blk);
        }
        self.flush_batch()?;
        self.inner.flush()?;
        Ok(self.inner)
    }
}

impl<W: Write> Write for ParGzWriter<W> {
    fn write(&mut self, mut buf: &[u8]) -> io::Result<usize> {
        let orig_len = buf.len();
        while !buf.is_empty() {
            let space = PAR_GZ_BLOCK - self.cur.len();
            let take = space.min(buf.len());
            self.cur.extend_from_slice(&buf[..take]);
            buf = &buf[take..];
            if self.cur.len() == PAR_GZ_BLOCK {
                let full = std::mem::replace(&mut self.cur, Vec::with_capacity(PAR_GZ_BLOCK));
                self.batch.push(full);
                if self.batch.len() >= self.batch_cap {
                    self.flush_batch()?;
                }
            }
        }
        Ok(orig_len)
    }

    fn flush(&mut self) -> io::Result<()> {
        if !self.cur.is_empty() {
            let blk = std::mem::replace(&mut self.cur, Vec::with_capacity(PAR_GZ_BLOCK));
            self.batch.push(blk);
        }
        self.flush_batch()?;
        self.inner.flush()
    }
}

pub fn list(archive: &Path) -> io::Result<Vec<EntryInfo>> {
    match Format::detect(archive)? {
        Format::Zpk => zpk::list(archive),
        Format::Zip => {
            let mut z = ZipArchive::new(BufReader::with_capacity(IO_BUF, File::open(archive)?))
                .map_err(io::Error::other)?;
            let mut res = Vec::with_capacity(z.len());
            for i in 0..z.len() {
                let f = z.by_index_raw(i).map_err(io::Error::other)?;
                if f.is_dir() { continue; }
                res.push(EntryInfo {
                    name: f.name().to_string(),
                    orig_size: f.size(),
                    packed_size: f.compressed_size(),
                    crc32: Some(f.crc32()),
                });
            }
            Ok(res)
        }
        Format::Tar => list_tar(BufReader::with_capacity(IO_BUF, File::open(archive)?)),
        Format::TarGz => list_tar(MultiGzDecoder::new(BufReader::with_capacity(IO_BUF, File::open(archive)?))),
        Format::SevenZ => {
            let f = File::open(archive)?;
            let len = f.metadata()?.len();
            let r = sevenz_rust::SevenZReader::new(f, len, sevenz_rust::Password::empty())
                .map_err(io::Error::other)?;
            let mut res = Vec::new();
            for e in &r.archive().files {
                if e.is_directory { continue; }
                res.push(EntryInfo {
                    name: e.name.clone(),
                    orig_size: e.size,
                    packed_size: 0,
                    crc32: if e.has_crc { Some(e.crc as u32) } else { None },
                });
            }
            Ok(res)
        }
    }
}

fn list_tar<R: Read>(r: R) -> io::Result<Vec<EntryInfo>> {
    let mut ar = tar::Archive::new(r);
    let mut res = Vec::new();
    for entry in ar.entries()? {
        let e = entry?;
        if !e.header().entry_type().is_file() { continue; }
        let name = e.path()?.to_string_lossy().into_owned();
        let size = e.size();
        res.push(EntryInfo { name, orig_size: size, packed_size: size, crc32: None });
    }
    Ok(res)
}

#[allow(dead_code)]
pub fn archive_stem(p: &Path) -> String {
    let name = p
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "archive".into());
    if name.to_ascii_lowercase().ends_with(".tar.gz") {
        name[..name.len() - 7].to_string()
    } else {
        p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or(name)
    }
}

/// Smart "Extract Here": if archive contains multiple files and has no single wrapping
/// top-level folder, automatically extract into `<base_dir>/<archive_stem>`.
#[allow(dead_code)]
pub fn smart_extract_dir(archive: &Path, base_dir: &Path) -> PathBuf {
    let Ok(entries) = list(archive) else {
        return base_dir.to_path_buf();
    };
    if entries.len() <= 1 {
        return base_dir.to_path_buf();
    }
    let mut common_root: Option<String> = None;
    for e in &entries {
        let rel = sanitize_rel_path(Path::new(&e.name));
        let mut parts = rel.split('/');
        let Some(first) = parts.next() else { continue; };
        if parts.next().is_none() {
            return base_dir.join(archive_stem(archive));
        }
        match &common_root {
            None => common_root = Some(first.to_string()),
            Some(r) if r != first => return base_dir.join(archive_stem(archive)),
            _ => {}
        }
    }
    base_dir.to_path_buf()
}

pub fn extract(archive: &Path, dest: &Path, flat: bool, test_only: bool) -> io::Result<Stats> {
    extract_with_progress(archive, dest, flat, test_only, &mut |_, _, _| true)
}

pub fn extract_with_progress(
    archive: &Path,
    dest: &Path,
    flat: bool,
    test_only: bool,
    cb: &mut dyn FnMut(u64, u64, &str) -> bool,
) -> io::Result<Stats> {
    match Format::detect(archive)? {
        Format::Zpk => zpk::extract_with_progress(archive, Some(dest), flat, test_only, cb),
        Format::Zip => extract_zip(archive, dest, flat, test_only, cb),
        Format::Tar => {
            let f = File::open(archive)?;
            let total = f.metadata().map(|m| m.len()).unwrap_or(0);
            extract_tar(BufReader::with_capacity(IO_BUF, f), dest, flat, test_only, total, cb)
        }
        Format::TarGz => extract_tar(
            MultiGzDecoder::new(BufReader::with_capacity(IO_BUF, File::open(archive)?)),
            dest,
            flat,
            test_only,
            0,
            cb,
        ),
        Format::SevenZ => extract_7z(archive, dest, flat, test_only, cb),
    }
}

fn extract_zip(
    archive: &Path,
    dest: &Path,
    flat: bool,
    test_only: bool,
    cb: &mut dyn FnMut(u64, u64, &str) -> bool,
) -> io::Result<Stats> {
    let mut z = ZipArchive::new(BufReader::with_capacity(IO_BUF, File::open(archive)?))
        .map_err(io::Error::other)?;
    let mut indices = Vec::with_capacity(z.len());
    let mut total = 0u64;
    for i in 0..z.len() {
        if let Ok(f) = z.by_index_raw(i) {
            if !f.is_dir() {
                total += f.size();
                indices.push(i);
            }
        }
    }
    drop(z);

    let n_threads = worker_threads().min(indices.len().max(1));
    if n_threads <= 1 {
        let mut z = ZipArchive::new(BufReader::with_capacity(IO_BUF, File::open(archive)?))
            .map_err(io::Error::other)?;
        let mut buf = vec![0u8; IO_BUF];
        let mut st = Stats::default();
        let mut done = 0u64;
        for i in indices {
            let mut f = z.by_index(i).map_err(io::Error::other)?;
            let safe_rel = sanitize_rel_path(Path::new(f.name()));
            if safe_rel.is_empty() { continue; }
            st.packed_bytes += f.compressed_size();
            if test_only {
                st.orig_bytes += drain_stream(&mut f, &mut buf, &mut done, total, &safe_rel, cb)?;
            } else {
                let out_p = target_path(dest, &safe_rel, flat);
                st.orig_bytes += write_extracted_file(&mut f, &out_p, &mut buf, &mut done, total, &safe_rel, cb)?;
            }
            st.files += 1;
        }
        return Ok(st);
    }

    let next_idx = AtomicUsize::new(0);
    let done_bytes = AtomicU64::new(0);
    let packed_bytes = AtomicU64::new(0);
    let file_count = AtomicUsize::new(0);
    let active = AtomicUsize::new(n_threads);
    let cancelled = AtomicBool::new(false);
    let first_err: Mutex<Option<io::Error>> = Mutex::new(None);
    let cur_name: Mutex<String> = Mutex::new(String::new());

    thread::scope(|s| {
        for _ in 0..n_threads {
            s.spawn(|| {
                let mut z = match File::open(archive)
                    .and_then(|f| ZipArchive::new(BufReader::with_capacity(IO_BUF, f)).map_err(io::Error::other))
                {
                    Ok(z) => z,
                    Err(e) => {
                        let mut g = first_err.lock().unwrap();
                        if g.is_none() { *g = Some(e); }
                        cancelled.store(true, Ordering::Relaxed);
                        active.fetch_sub(1, Ordering::Release);
                        return;
                    }
                };
                let mut buf = vec![0u8; IO_BUF];
                loop {
                    if cancelled.load(Ordering::Relaxed) { break; }
                    let pos = next_idx.fetch_add(1, Ordering::Relaxed);
                    if pos >= indices.len() { break; }
                    let idx = indices[pos];

                    let res: io::Result<()> = (|| {
                        let mut f = z.by_index(idx).map_err(io::Error::other)?;
                        let safe_rel = sanitize_rel_path(Path::new(f.name()));
                        if safe_rel.is_empty() { return Ok(()); }
                        packed_bytes.fetch_add(f.compressed_size(), Ordering::Relaxed);
                        if let Ok(mut nm) = cur_name.try_lock() {
                            *nm = safe_rel.clone();
                        }

                        let mut local_done = 0u64;
                        let mut wrapped_cb = |d: u64, _tot: u64, _name: &str| -> bool {
                            if cancelled.load(Ordering::Relaxed) { return false; }
                            let delta = d.saturating_sub(local_done);
                            local_done = d;
                            if delta > 0 {
                                done_bytes.fetch_add(delta, Ordering::Relaxed);
                            }
                            !cancelled.load(Ordering::Relaxed)
                        };

                        let mut scratch_done = 0u64;
                        if test_only {
                            drain_stream(&mut f, &mut buf, &mut scratch_done, total, &safe_rel, &mut wrapped_cb)?;
                        } else {
                            let out_p = target_path(dest, &safe_rel, flat);
                            write_extracted_file(&mut f, &out_p, &mut buf, &mut scratch_done, total, &safe_rel, &mut wrapped_cb)?;
                        }
                        file_count.fetch_add(1, Ordering::Relaxed);
                        Ok(())
                    })();

                    if let Err(e) = res {
                        let mut g = first_err.lock().unwrap();
                        if g.is_none() { *g = Some(e); }
                        cancelled.store(true, Ordering::Relaxed);
                        break;
                    }
                }
                active.fetch_sub(1, Ordering::Release);
            });
        }

        while active.load(Ordering::Acquire) > 0 {
            let d = done_bytes.load(Ordering::Relaxed);
            let nm = cur_name.lock().map(|g| g.clone()).unwrap_or_default();
            if !cb(d, total, &nm) {
                cancelled.store(true, Ordering::Relaxed);
                break;
            }
            thread::sleep(std::time::Duration::from_millis(25));
        }
        let nm = cur_name.lock().map(|g| g.clone()).unwrap_or_default();
        let _ = cb(done_bytes.load(Ordering::Relaxed), total, &nm);
    });

    if let Some(e) = first_err.into_inner().unwrap() {
        return Err(e);
    }
    Ok(Stats {
        files: file_count.load(Ordering::Relaxed),
        orig_bytes: done_bytes.load(Ordering::Relaxed),
        packed_bytes: packed_bytes.load(Ordering::Relaxed),
    })
}

fn extract_tar<R: Read>(
    r: R,
    dest: &Path,
    flat: bool,
    test_only: bool,
    total: u64,
    cb: &mut dyn FnMut(u64, u64, &str) -> bool,
) -> io::Result<Stats> {
    let mut ar = tar::Archive::new(r);
    let mut buf = vec![0u8; IO_BUF];
    let mut st = Stats::default();
    let mut done = 0u64;
    for entry in ar.entries()? {
        let mut e = entry?;
        if !e.header().entry_type().is_file() { continue; }
        let safe_rel = sanitize_rel_path(&e.path()?);
        if safe_rel.is_empty() { continue; }
        if test_only {
            st.orig_bytes += drain_stream(&mut e, &mut buf, &mut done, total, &safe_rel, cb)?;
        } else {
            let out_p = target_path(dest, &safe_rel, flat);
            st.orig_bytes += write_extracted_file(&mut e, &out_p, &mut buf, &mut done, total, &safe_rel, cb)?;
        }
        st.files += 1;
    }
    Ok(st)
}

fn extract_7z(
    archive: &Path,
    dest: &Path,
    flat: bool,
    test_only: bool,
    cb: &mut dyn FnMut(u64, u64, &str) -> bool,
) -> io::Result<Stats> {
    let f = File::open(archive)?;
    let len = f.metadata()?.len();
    let mut r = sevenz_rust::SevenZReader::new(f, len, sevenz_rust::Password::empty())
        .map_err(io::Error::other)?;
    let total: u64 = r.archive().files.iter().filter(|e| !e.is_directory).map(|e| e.size).sum();
    let mut buf = vec![0u8; IO_BUF];
    let mut st = Stats::default();
    let mut done = 0u64;
    r.for_each_entries(|entry, reader| {
        if entry.is_directory { return Ok(true); }
        let safe_rel = sanitize_rel_path(Path::new(&entry.name));
        if safe_rel.is_empty() { return Ok(true); }
        let n = if test_only {
            drain_stream(reader, &mut buf, &mut done, total, &safe_rel, cb)
        } else {
            let out_p = target_path(dest, &safe_rel, flat);
            write_extracted_file(reader, &out_p, &mut buf, &mut done, total, &safe_rel, cb)
        }
        .map_err(|e| sevenz_rust::Error::Io(e, entry.name.clone().into()))?;
        st.orig_bytes += n;
        st.files += 1;
        Ok(true)
    })
    .map_err(|e| match e {
        sevenz_rust::Error::Io(io_err, _) => io_err,
        other => io::Error::other(other),
    })?;
    Ok(st)
}

pub fn compress(archive: &Path, inputs: &[PathBuf], store_only: bool) -> io::Result<Stats> {
    compress_with_progress(archive, inputs, store_only, &mut |_, _, _| true)
}

pub fn compress_with_progress(
    archive: &Path,
    inputs: &[PathBuf],
    store_only: bool,
    cb: &mut dyn FnMut(u64, u64, &str) -> bool,
) -> io::Result<Stats> {
    let fmt = Format::from_path(archive).unwrap_or(Format::Zip);
    let res = match fmt {
        Format::Zpk => zpk::compress_with_progress(archive, inputs, !store_only, cb),
        Format::Zip => compress_zip(archive, inputs, store_only, cb),
        Format::Tar => compress_tar(BufWriter::with_capacity(IO_BUF, File::create(archive)?), inputs, archive, cb),
        Format::TarGz => {
            let lvl = if store_only { Compression::none() } else { Compression::fast() };
            let par = ParGzWriter::new(BufWriter::with_capacity(IO_BUF, File::create(archive)?), lvl);
            compress_tar_gz(par, inputs, archive, cb)
        }
        Format::SevenZ => compress_7z(archive, inputs, cb),
    };
    if res.is_err() {
        let _ = fs::remove_file(archive);
    }
    res
}

fn compress_zip(
    archive: &Path,
    inputs: &[PathBuf],
    store_only: bool,
    cb: &mut dyn FnMut(u64, u64, &str) -> bool,
) -> io::Result<Stats> {
    let mut files = Vec::new();
    for inp in inputs {
        let base = inp.parent().unwrap_or_else(|| Path::new(""));
        collect_files(inp, base, &mut files)?;
    }
    let total: u64 = files.iter().map(|f| f.2).sum();
    let mut zw = ZipWriter::new(BufWriter::with_capacity(IO_BUF, File::create(archive)?));
    let opts = SimpleFileOptions::default().compression_method(if store_only {
        CompressionMethod::Stored
    } else {
        CompressionMethod::Deflated
    });
    let mut buf = vec![0u8; IO_BUF];
    let mut st = Stats::default();
    let mut done = 0u64;
    let n_threads = worker_threads();

    let mut i = 0;
    while i < files.len() {
        if !cb(done, total, &files[i].1) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        // Batch small/medium files for parallel DEFLATE compression (bounded RAM).
        if !store_only && n_threads > 1 && files[i].2 <= PAR_ZIP_MAX_FILE {
            let mut batch_end = i;
            let mut batch_bytes = 0u64;
            while batch_end < files.len()
                && batch_end - i < n_threads
                && files[batch_end].2 <= PAR_ZIP_MAX_FILE
                && (batch_end == i || batch_bytes + files[batch_end].2 <= PAR_ZIP_MAX_FILE * 2)
            {
                batch_bytes += files[batch_end].2;
                batch_end += 1;
            }
            if batch_end - i > 1 {
                let slice = &files[i..batch_end];
                let packed_batch: Vec<io::Result<(Vec<u8>, u64, String)>> = thread::scope(|s| {
                    let handles: Vec<_> = slice
                        .iter()
                        .map(|(disk, name, len)| {
                            s.spawn(move || {
                                let mut mem = ZipWriter::new(Cursor::new(Vec::with_capacity((*len as usize).min(262144))));
                                mem.start_file(name, opts).map_err(io::Error::other)?;
                                let mut r = BufReader::with_capacity(IO_BUF, File::open(disk)?);
                                let mut lbuf = vec![0u8; IO_BUF];
                                let mut orig = 0u64;
                                loop {
                                    let n = r.read(&mut lbuf)?;
                                    if n == 0 { break; }
                                    mem.write_all(&lbuf[..n])?;
                                    orig += n as u64;
                                }
                                let cursor = mem.finish().map_err(io::Error::other)?;
                                Ok((cursor.into_inner(), orig, name.clone()))
                            })
                        })
                        .collect();
                    handles.into_iter().map(|h| h.join().unwrap()).collect()
                });

                for item in packed_batch {
                    let (mini_zip, orig, name) = item?;
                    let mut za = ZipArchive::new(Cursor::new(mini_zip)).map_err(io::Error::other)?;
                    let entry = za.by_index_raw(0).map_err(io::Error::other)?;
                    zw.raw_copy_file(entry).map_err(io::Error::other)?;
                    st.orig_bytes += orig;
                    done += orig;
                    st.files += 1;
                    if !cb(done, total, &name) {
                        return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
                    }
                }
                i = batch_end;
                continue;
            }
        }

        let (ref disk, ref name, _) = files[i];
        zw.start_file(name, opts).map_err(io::Error::other)?;
        let mut r = BufReader::with_capacity(IO_BUF, File::open(disk)?);
        st.orig_bytes += copy_stream(&mut r, &mut zw, &mut buf, &mut done, total, name, cb)?;
        st.files += 1;
        i += 1;
    }

    zw.finish().map_err(io::Error::other)?;
    st.packed_bytes = fs::metadata(archive).map(|m| m.len()).unwrap_or(0);
    Ok(st)
}

fn compress_tar<W: Write>(
    w: W,
    inputs: &[PathBuf],
    archive: &Path,
    cb: &mut dyn FnMut(u64, u64, &str) -> bool,
) -> io::Result<Stats> {
    let mut files = Vec::new();
    for inp in inputs {
        let base = inp.parent().unwrap_or_else(|| Path::new(""));
        collect_files(inp, base, &mut files)?;
    }
    let total: u64 = files.iter().map(|f| f.2).sum();
    let mut tb = tar::Builder::new(w);
    let mut st = Stats::default();
    let mut done = 0u64;
    for (disk, name, len) in files {
        if !cb(done, total, &name) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        let mut f = File::open(&disk)?;
        tb.append_file(&name, &mut f)?;
        st.orig_bytes += len;
        done += len;
        st.files += 1;
        if !cb(done, total, &name) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
    }
    tb.finish()?;
    drop(tb);
    st.packed_bytes = fs::metadata(archive).map(|m| m.len()).unwrap_or(0);
    Ok(st)
}

fn compress_tar_gz<W: Write>(
    w: ParGzWriter<W>,
    inputs: &[PathBuf],
    archive: &Path,
    cb: &mut dyn FnMut(u64, u64, &str) -> bool,
) -> io::Result<Stats> {
    let mut files = Vec::new();
    for inp in inputs {
        let base = inp.parent().unwrap_or_else(|| Path::new(""));
        collect_files(inp, base, &mut files)?;
    }
    let total: u64 = files.iter().map(|f| f.2).sum();
    let mut tb = tar::Builder::new(w);
    let mut st = Stats::default();
    let mut done = 0u64;
    for (disk, name, len) in files {
        if !cb(done, total, &name) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        let mut f = File::open(&disk)?;
        tb.append_file(&name, &mut f)?;
        st.orig_bytes += len;
        done += len;
        st.files += 1;
        if !cb(done, total, &name) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
    }
    let par = tb.into_inner()?;
    par.finish()?;
    st.packed_bytes = fs::metadata(archive).map(|m| m.len()).unwrap_or(0);
    Ok(st)
}

fn compress_7z(
    archive: &Path,
    inputs: &[PathBuf],
    cb: &mut dyn FnMut(u64, u64, &str) -> bool,
) -> io::Result<Stats> {
    let mut files = Vec::new();
    for inp in inputs {
        let base = inp.parent().unwrap_or_else(|| Path::new(""));
        collect_files(inp, base, &mut files)?;
    }
    let total: u64 = files.iter().map(|f| f.2).sum();
    let mut sz = sevenz_rust::SevenZWriter::create(archive).map_err(io::Error::other)?;
    let mut st = Stats::default();
    let mut done = 0u64;
    for (disk, name, len) in files {
        if !cb(done, total, &name) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        let f = File::open(&disk)?;
        let entry = sevenz_rust::SevenZArchiveEntry::from_path(&disk, name.clone());
        sz.push_archive_entry(entry, Some(f)).map_err(io::Error::other)?;
        st.orig_bytes += len;
        done += len;
        st.files += 1;
        if !cb(done, total, &name) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
    }
    sz.finish().map_err(io::Error::other)?;
    st.packed_bytes = fs::metadata(archive).map(|m| m.len()).unwrap_or(0);
    Ok(st)
}
