//! File manager: semua path dikurung di dalam folder data server.
use crate::oci::R;
use serde_json::{json, Value};
use std::{fs, io, path::{Path, PathBuf}};
use zip::{write::SimpleFileOptions, ZipArchive, ZipWriter};

/// Path yang dijamin di dalam `data` (induknya harus sudah ada).
pub fn safe(data: &Path, rel: &str) -> R<PathBuf> {
    let root = data.canonicalize()?;
    let p = root.join(rel.trim_start_matches('/'));
    let real = match p.canonicalize() {
        Ok(r) => r,
        Err(_) if fs::symlink_metadata(&p).is_err() => p.parent().ok_or("path")?.canonicalize()?.join(p.file_name().ok_or("path")?),
        Err(_) => return Err("symlink rusak".into()),
    };
    if !real.starts_with(&root) { return Err("path di luar server".into()); }
    Ok(real)
}
fn not_root(data: &Path, p: PathBuf) -> R<PathBuf> {
    if p == data.canonicalize()? { Err("pilih file/folder dulu".into()) } else { Ok(p) }
}
fn copy(from: &Path, to: &Path) -> R<()> {
    let m = fs::symlink_metadata(from)?;
    if m.is_dir() {
        fs::create_dir(to)?;
        for e in fs::read_dir(from)? { let e = e?; copy(&e.path(), &to.join(e.file_name()))?; }
    } else if m.is_file() { fs::copy(from, to)?; }
    Ok(())
}
fn pack(z: &mut ZipWriter<fs::File>, path: &Path, name: &str, skip: &Path) -> R<()> {
    let m = fs::symlink_metadata(path)?;
    if m.is_dir() {
        z.add_directory(name, SimpleFileOptions::default())?;
        for e in fs::read_dir(path)? { let e = e?; pack(z, &e.path(), &format!("{name}/{}", e.file_name().to_string_lossy()), skip)?; }
    } else if m.is_file() && path != skip {
        z.start_file(name, SimpleFileOptions::default().large_file(true))?;
        io::copy(&mut fs::File::open(path)?, z)?;
    }
    Ok(())
}
/// Ekstrak .zip atau .tar.gz ke folder tempat arsip berada.
fn extract(data: &Path, archive: &Path) -> R<()> {
    let dir = archive.parent().ok_or("path")?;
    let name = archive.to_string_lossy().to_lowercase();
    if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
        let mut a = tar::Archive::new(flate2::read::GzDecoder::new(fs::File::open(archive)?));
        for e in a.entries()? {
            let mut e = e?;
            let t = e.header().entry_type();
            if t.is_file() || t.is_dir() { e.unpack_in(dir)?; }
        }
        return Ok(());
    }
    let root = data.canonicalize()?;
    let mut z = ZipArchive::new(fs::File::open(archive)?)?;
    for i in 0..z.len() {
        let mut f = z.by_index(i)?;
        let Some(rel) = f.enclosed_name() else { continue };
        if f.unix_mode().is_some_and(|m| m & 0o170000 == 0o120000) { continue; } // lewati symlink
        // buat folder satu per satu agar symlink lama tidak bisa membawa keluar
        let mut out = dir.to_path_buf();
        let parts: Vec<_> = rel.components().collect();
        for (n, c) in parts.iter().enumerate() {
            out.push(c);
            if fs::symlink_metadata(&out).is_ok_and(|m| m.is_symlink()) { return Err("arsip menimpa symlink".into()); }
            if (n + 1 < parts.len() || f.is_dir()) && !out.is_dir() { fs::create_dir(&out)?; }
        }
        if !out.starts_with(&root) { return Err("path di luar server".into()); }
        if !f.is_dir() { io::copy(&mut f, &mut fs::File::create(&out)?)?; }
    }
    Ok(())
}
pub fn op(data: &Path, op: &str, path: &str, to: &str, text: &str) -> R<Value> {
    let p = safe(data, path)?;
    Ok(match op {
        "ls" => {
            let mut v: Vec<(bool, String, u64)> = fs::read_dir(&p)?.flatten().filter_map(|e| {
                let m = e.metadata().ok()?;
                Some((!m.is_dir(), e.file_name().to_string_lossy().into_owned(), m.len()))
            }).collect();
            v.sort();
            json!(v.into_iter().map(|(f, n, s)| json!({"dir": !f, "name": n, "size": s})).collect::<Vec<_>>())
        }
        "read" => {
            if fs::metadata(&p)?.len() > 1_000_000 { return Err("terlalu besar untuk diedit, unduh saja".into()); }
            json!(fs::read_to_string(p)?)
        }
        "write" => { fs::write(p, text)?; json!("disimpan") }
        "mkdir" => { fs::create_dir(p)?; json!("folder dibuat") }
        "mv" | "cp" => {
            let (from, dest) = (not_root(data, p)?, safe(data, to)?);
            if dest.exists() || dest.starts_with(&from) { return Err("tujuan sudah ada atau di dalam sumber".into()); }
            if op == "mv" { fs::rename(from, dest)?; } else { copy(&from, &dest)?; }
            json!("selesai")
        }
        "rm" => {
            let p = not_root(data, p)?;
            if p.is_dir() { fs::remove_dir_all(p)?; } else { fs::remove_file(p)?; }
            json!("dihapus")
        }
        "zip" => {
            let p = not_root(data, p)?;
            let name = p.file_name().ok_or("nama")?.to_string_lossy().into_owned();
            let out = safe(data, &format!("{path}.zip"))?;
            if out.exists() { return Err("zip sudah ada".into()); }
            let mut z = ZipWriter::new(fs::File::create(&out)?);
            pack(&mut z, &p, &name, &out)?;
            z.finish()?;
            json!("zip dibuat")
        }
        "unzip" => { extract(data, &p)?; json!("diekstrak") }
        _ => return Err("operasi tidak dikenal".into()),
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn zip_unzip_dan_kurungan() {
        let d = std::env::temp_dir().join(format!("pt{}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        let run = |o, p, t| op(&d, o, p, t, "halo");
        run("mkdir", "a", "").unwrap();
        run("write", "a/x.txt", "").unwrap();
        run("zip", "a", "").unwrap();
        run("rm", "a", "").unwrap();
        run("unzip", "a.zip", "").unwrap();
        assert_eq!(run("read", "a/x.txt", "").unwrap(), "halo");
        assert!(run("read", "../../etc/passwd", "").is_err());
        assert!(run("rm", "", "").is_err());
        fs::remove_dir_all(&d).unwrap();
    }
}
