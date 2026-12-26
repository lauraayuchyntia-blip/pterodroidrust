//! Notifikasi email lewat SMTP (TLS, port 465). Pengaturan di smtp.json.
use crate::oci::R;
use lettre::{transport::smtp::authentication::Credentials, Message, SmtpTransport, Transport};
use serde_json::Value;
use std::{fs, path::Path, time::Duration};

pub fn send(root: &Path, subject: &str, body: &str) -> R<()> {
    let c: Value = serde_json::from_slice(&fs::read(root.join("smtp.json")).map_err(|_| "smtp belum diatur")?)?;
    let get = |k: &str| c[k].as_str().ok_or_else(|| format!("smtp: {k} kosong"));
    let msg = Message::builder().from(get("from")?.parse()?).to(get("to")?.parse()?).subject(subject).body(body.to_string())?;
    SmtpTransport::relay(get("host")?)?
        .credentials(Credentials::new(get("user")?.into(), get("password")?.into()))
        .timeout(Some(Duration::from_secs(20)))
        .build()
        .send(&msg)?;
    Ok(())
}
/// Kirim di latar belakang; diam saja kalau email belum diatur.
pub fn notify(root: &Path, subject: String) {
    if !root.join("smtp.json").exists() { return; }
    let root = root.to_path_buf();
    std::thread::spawn(move || if let Err(e) = send(&root, &subject, &subject) { eprintln!("email: {e}"); });
}
