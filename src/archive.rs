use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::zpk::{self, sanitize_rel_path};

const IO_BUF: usize = 65536;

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
        let n = r.read(buf)?;
        if n == 0 { break; }
        w.write_all(&buf[..n])?;
        copied += n as u64;
        *done += n as u64;
        if !cb(*done, total, name) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
    }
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
        let n = r.read(buf)?;
        if n == 0 { break; }
        read_total += n as u64;
        *done += n as u64;
        if !cb(*done, total, name) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
    }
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
        Format::TarGz => list_tar(GzDecoder::new(BufReader::with_capacity(IO_BUF, File::open(archive)?))),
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
            GzDecoder::new(BufReader::with_capacity(IO_BUF, File::open(archive)?)),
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
    let mut total = 0u64;
    for i in 0..z.len() {
        if let Ok(f) = z.by_index_raw(i) {
            if !f.is_dir() { total += f.size(); }
        }
    }
    let mut buf = vec![0u8; IO_BUF];
    let mut st = Stats::default();
    let mut done = 0u64;
    for i in 0..z.len() {
        let mut f = z.by_index(i).map_err(io::Error::other)?;
        if f.is_dir() { continue; }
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
    Ok(st)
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
    .map_err(io::Error::other)?;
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
            let enc = GzEncoder::new(BufWriter::with_capacity(IO_BUF, File::create(archive)?), lvl);
            compress_tar(enc, inputs, archive, cb)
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
    for (disk, name, _) in files {
        zw.start_file(&name, opts).map_err(io::Error::other)?;
        let mut r = BufReader::with_capacity(IO_BUF, File::open(&disk)?);
        st.orig_bytes += copy_stream(&mut r, &mut zw, &mut buf, &mut done, total, &name, cb)?;
        st.files += 1;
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
