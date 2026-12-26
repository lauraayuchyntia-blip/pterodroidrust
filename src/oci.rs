//! Unduh image OCI/Docker lalu ekstrak jadi rootfs.
use serde_json::Value;
use std::{error::Error, fs, path::{Component, Path}};
pub type R<T> = Result<T, Box<dyn Error + Send + Sync>>;

pub fn pull(image: &str, dest: &Path) -> R<()> {
    let (mut host, mut repo) = match image.split_once('/') {
        Some((h, r)) if h.contains('.') => (h.to_string(), r.to_string()),
        _ => ("registry-1.docker.io".into(), image.to_string()),
    };
    let mut tag = "latest".to_string();
    if let Some((r, t)) = repo.clone().rsplit_once(':') { repo = r.into(); tag = t.into(); }
    let auth = if host == "registry-1.docker.io" || host == "docker.io" {
        host = "registry-1.docker.io".into();
        if !repo.contains('/') { repo = format!("library/{repo}"); }
        format!("https://auth.docker.io/token?service=registry.docker.io&scope=repository:{repo}:pull")
    } else {
        format!("https://{host}/token?service={host}&scope=repository:{repo}:pull")
    };
    let token: Value = ureq::get(&auth).call()?.into_json()?;
    let bearer = format!("Bearer {}", token["token"].as_str().ok_or("token registry kosong")?);
    let get = |kind: &str, r: &str| ureq::get(&format!("https://{host}/v2/{repo}/{kind}/{r}"))
        .set("Authorization", &bearer)
        .set("Accept", "application/vnd.oci.image.index.v1+json, application/vnd.docker.distribution.manifest.list.v2+json, application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.v2+json")
        .call();
    let mut m: Value = get("manifests", &tag)?.into_json()?;
    if let Some(list) = m["manifests"].as_array() {
        let arch = if std::env::consts::ARCH == "aarch64" { "arm64" } else if std::env::consts::ARCH == "arm" { "arm" } else { "amd64" };
        let d = list.iter().find(|x| x["platform"]["architecture"] == arch)
            .ok_or("image tidak punya versi untuk arsitektur HP ini")?["digest"].as_str().ok_or("digest")?.to_string();
        m = get("manifests", &d)?.into_json()?;
    }
    fs::create_dir_all(dest)?;
    let config: Value = get("blobs", m["config"]["digest"].as_str().ok_or("config")?)?.into_json()?;
    for layer in m["layers"].as_array().ok_or("manifest tanpa layer")? {
        let blob = get("blobs", layer["digest"].as_str().ok_or("digest")?)?.into_reader();
        let mut ar = tar::Archive::new(flate2::read::GzDecoder::new(blob));
        for e in ar.entries()? {
            let mut e = e?;
            let path = e.path()?.into_owned();
            if path.components().any(|c| !matches!(c, Component::Normal(_) | Component::CurDir)) { continue; }
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if let Some(gone) = name.strip_prefix(".wh.") {
                // hapus hanya jika induknya masih di dalam rootfs
                let parent = dest.join(path.parent().unwrap_or(Path::new("")));
                if gone != ".." && gone != "." && gone != ".wh..opq" && parent.canonicalize().is_ok_and(|p| p.starts_with(dest.canonicalize().unwrap_or_default())) {
                    let t = parent.join(gone);
                    let _ = fs::remove_file(&t).or_else(|_| fs::remove_dir_all(&t));
                }
            } else if e.header().entry_type().is_hard_link() {
                // Android melarang hardlink, jadi disalin
                let root = dest.canonicalize()?;
                let src = e.link_name()?.and_then(|l| dest.join(l).canonicalize().ok());
                let parent = dest.join(&path).parent().and_then(|p| p.canonicalize().ok());
                if let (Some(s), Some(p)) = (src, parent) {
                    if s.starts_with(&root) && p.starts_with(&root) { let _ = fs::copy(s, p.join(name)); }
                }
            } else if !e.header().entry_type().is_character_special() {
                e.unpack_in(dest)?;
            }
        }
    }
    let meta = dest.join(".image.json");
    let _ = fs::remove_file(&meta);
    fs::write(meta, config.to_string())?;
    let dns = dest.join("etc/resolv.conf");
    let _ = fs::remove_file(&dns);
    let _ = fs::write(dns, "nameserver 1.1.1.1\n");
    Ok(())
}
