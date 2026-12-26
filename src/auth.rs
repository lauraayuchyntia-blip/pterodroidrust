//! User dan subuser. Password disimpan sebagai PBKDF2.
use crate::oci::R;
use ring::{pbkdf2, rand::{SecureRandom, SystemRandom}};
use serde_json::{json, Value};
use std::{fs, num::NonZeroU32, path::Path};
const ALG: pbkdf2::Algorithm = pbkdf2::PBKDF2_HMAC_SHA256;
const ROUNDS: NonZeroU32 = match NonZeroU32::new(100_000) { Some(n) => n, None => unreachable!() };

pub fn random() -> R<[u8; 16]> {
    let mut b = [0; 16];
    SystemRandom::new().fill(&mut b).map_err(|_| "rng")?;
    Ok(b)
}
pub fn users(root: &Path) -> Value {
    fs::read(root.join("users.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(json!({}))
}
pub fn set(root: &Path, name: &str, password: &str, admin: bool, servers: &Value) -> R<()> {
    if name.is_empty() || password.len() < 8 { return Err("nama wajib, password minimal 8 karakter".into()); }
    let salt = random()?;
    let mut hash = [0u8; 32];
    pbkdf2::derive(ALG, ROUNDS, &salt, password.as_bytes(), &mut hash);
    let mut all = users(root);
    all[name] = json!({"salt": salt, "hash": hash, "admin": admin, "servers": servers});
    fs::write(root.join("users.json"), all.to_string())?;
    Ok(())
}
pub fn check(root: &Path, name: &str, password: &str) -> bool {
    let u = &users(root)[name];
    let bytes = |k: &str| serde_json::from_value::<Vec<u8>>(u[k].clone()).unwrap_or_default();
    pbkdf2::verify(ALG, ROUNDS, &bytes("salt"), password.as_bytes(), &bytes("hash")).is_ok()
}
/// Kode TOTP 6 digit (RFC 6238, SHA1, 30 detik).
pub fn totp(secret: &[u8], time: u64) -> String {
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, secret);
    let tag = ring::hmac::sign(&key, &(time / 30).to_be_bytes());
    let h = tag.as_ref();
    let i = (h[19] & 15) as usize;
    let n = u32::from_be_bytes([h[i], h[i + 1], h[i + 2], h[i + 3]]) & 0x7fff_ffff;
    format!("{:06}", n % 1_000_000)
}
fn base32(data: &[u8]) -> String {
    let (mut out, mut buf, mut bits) = (String::new(), 0u32, 0);
    for &b in data {
        buf = (buf << 8) | b as u32;
        bits += 8;
        while bits >= 5 { bits -= 5; out.push(b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567"[(buf >> bits) as usize & 31] as char); }
    }
    if bits > 0 { out.push(b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567"[(buf << (5 - bits)) as usize & 31] as char); }
    out
}
/// Aktifkan 2FA; kembalikan kunci untuk aplikasi authenticator.
pub fn enable_totp(root: &Path, name: &str) -> R<String> {
    let mut all = users(root);
    if !all[name].is_object() { return Err("login sebagai user dulu (pemilik tidak perlu 2FA)".into()); }
    let secret = random()?;
    all[name]["totp"] = json!(secret);
    fs::write(root.join("users.json"), all.to_string())?;
    Ok(base32(&secret))
}
pub fn check_code(root: &Path, name: &str, code: &str) -> bool {
    let Ok(secret) = serde_json::from_value::<Vec<u8>>(users(root)[name]["totp"].clone()) else { return true };
    let now = std::time::UNIX_EPOCH.elapsed().map_or(0, |d| d.as_secs());
    [now.saturating_sub(30), now, now + 30].iter().any(|t| totp(&secret, *t) == code)
}
#[cfg(test)]
mod tests {
    #[test]
    fn rfc6238() {
        assert_eq!(super::totp(b"12345678901234567890", 59), "287082");
        assert_eq!(super::base32(b"foobar"), "MZXW6YTBOI");
    }
    #[test]
    fn password() {
        let d = std::env::temp_dir().join(format!("pa{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        super::set(&d, "a", "rahasia123", false, &serde_json::json!([])).unwrap();
        assert!(super::check(&d, "a", "rahasia123") && !super::check(&d, "a", "salah") && !super::check(&d, "x", ""));
        std::fs::remove_dir_all(d).unwrap();
    }
}
