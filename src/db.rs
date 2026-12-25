use crate::auth::Role;
use rusqlite::{params, Connection, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct User {
    pub id: String,
    pub username: String,
    pub email: String,
    pub role: String,
    pub parent_id: Option<String>,
    pub ram_quota_mb: i64,
    pub disk_quota_mb: i64,
    pub max_servers: i64,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Egg {
    pub id: String,
    pub name: String,
    pub category: String,
    pub runtime: String, // "native" | "proot"
    pub startup_cmd: String,
    pub stop_cmd: String,
    pub default_ram_mb: i64,
    pub default_port: i64,
    pub description: String,
    pub rootfs_hint: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerRecord {
    pub id: String,
    pub name: String,
    pub owner_id: String,
    pub owner_name: String,
    pub egg_id: String,
    pub egg_name: String,
    pub runtime: String,
    pub rootfs_name: String,
    pub startup_cmd: String,
    pub stop_cmd: String,
    pub env_json: String,
    pub port: i64,
    pub ram_limit_mb: i64,
    pub disk_limit_mb: i64,
    pub restart_policy: String, // "never" | "on-failure" | "always"
    pub status: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEntry {
    pub id: i64,
    pub actor: String,
    pub action: String,
    pub target: String,
    pub created_at: String,
}

pub fn init_db(path: &Path, low_ram: bool) -> Result<Connection> {
    let conn = Connection::open(path)?;
    // Strict RAM budget pragmas for Infinix Hot 9 Play Android 10
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA foreign_keys = ON;",
    )?;
    let cache = if low_ram { -1500 } else { -4000 }; // ~1.5 MB page cache in low-RAM mode
    conn.execute_batch(&format!(
        "PRAGMA cache_size = {}; PRAGMA mmap_size = 0; PRAGMA temp_store = FILE;",
        cache
    ))?;

    conn.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS settings (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS users (
            id TEXT PRIMARY KEY,
            username TEXT UNIQUE NOT NULL,
            email TEXT NOT NULL,
            password_hash TEXT NOT NULL,
            role TEXT NOT NULL,
            parent_id TEXT,
            ram_quota_mb INTEGER NOT NULL DEFAULT 1024,
            disk_quota_mb INTEGER NOT NULL DEFAULT 4096,
            max_servers INTEGER NOT NULL DEFAULT 2,
            created_at TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS sessions (
            token TEXT PRIMARY KEY,
            user_id TEXT NOT NULL,
            expires_at TEXT NOT NULL,
            FOREIGN KEY(user_id) REFERENCES users(id) ON DELETE CASCADE
        );

        CREATE TABLE IF NOT EXISTS eggs (
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            category TEXT NOT NULL,
            runtime TEXT NOT NULL,
            startup_cmd TEXT NOT NULL,
            stop_cmd TEXT NOT NULL,
            default_ram_mb INTEGER NOT NULL,
            default_port INTEGER NOT NULL,
            description TEXT NOT NULL,
            rootfs_hint TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS servers (
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            owner_id TEXT NOT NULL,
            egg_id TEXT NOT NULL,
            runtime TEXT NOT NULL,
            rootfs_name TEXT NOT NULL DEFAULT '',
            startup_cmd TEXT NOT NULL,
            stop_cmd TEXT NOT NULL,
            env_json TEXT NOT NULL DEFAULT '{}',
            port INTEGER NOT NULL,
            ram_limit_mb INTEGER NOT NULL,
            disk_limit_mb INTEGER NOT NULL,
            restart_policy TEXT NOT NULL DEFAULT 'never',
            created_at TEXT NOT NULL,
            FOREIGN KEY(owner_id) REFERENCES users(id) ON DELETE CASCADE,
            FOREIGN KEY(egg_id) REFERENCES eggs(id)
        );

        CREATE TABLE IF NOT EXISTS audit_logs (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            actor TEXT NOT NULL,
            action TEXT NOT NULL,
            target TEXT NOT NULL,
            created_at TEXT NOT NULL
        );
        ",
    )?;

    seed_default_eggs(&conn)?;
    Ok(conn)
}

pub fn seed_default_eggs(conn: &Connection) -> Result<()> {
    let presets = [
        (
            "egg-wa-go",
            "Bot WhatsApp (Golang / Whatsmeow)",
            "Bot WhatsApp",
            "native",
            "./bot",
            "SIGINT",
            96,
            0,
            "Sangat ringan & disarankan untuk Infinix Hot 9 Play. Jalankan binary Go Whatsmeow tanpa Node.js.",
            "native",
        ),
        (
            "egg-wa-node",
            "Bot WhatsApp (Node.js / Baileys)",
            "Bot WhatsApp",
            "proot",
            "node index.js",
            "SIGINT",
            384,
            0,
            "Opsional untuk script Baileys lama. Gunakan hanya jika RAM lega karena runtime Node.js berat.",
            "alpine-arm64",
        ),
        (
            "egg-bot-py",
            "Bot Python (WA / Telegram / Script)",
            "Bot WhatsApp",
            "native",
            "python3 main.py",
            "SIGINT",
            128,
            0,
            "Cocok untuk bot Telegram, automation, atau helper Python di Termux.",
            "native",
        ),
        (
            "egg-mc-bedrock",
            "Minecraft Bedrock Server",
            "Game Server",
            "proot",
            "./bedrock_server",
            "stop",
            1024,
            19132,
            "Server MCBE lokal di Wi-Fi rumah. Pastikan view-distance rendah (4-6) agar RAM aman.",
            "debian-arm64",
        ),
        (
            "egg-mc-java",
            "Minecraft Java (PaperMC Ringan)",
            "Game Server",
            "native",
            "java -Xms256M -Xmx{RAM}M -jar paper.jar nogui",
            "stop",
            1280,
            25565,
            "PaperMC ARM64 untuk main bareng di LAN/Wi-Fi. Disarankan max 2-4 pemain.",
            "native",
        ),
        (
            "egg-samp",
            "SA-MP Server (ARM64/PRoot)",
            "Game Server",
            "proot",
            "./samp03svr",
            "SIGINT",
            192,
            7777,
            "Server SA-MP ringan menggunakan rootfs PRoot Debian/Alpine.",
            "debian-arm64",
        ),
        (
            "egg-web-static",
            "Web Server Statis (HTML/CSS/JS)",
            "Web & Database",
            "native",
            "python3 -m http.server {PORT}",
            "SIGINT",
            32,
            8090,
            "Hosting cepat halaman HTML/CSS/JS lokal tanpa runtime berat.",
            "native",
        ),
        (
            "egg-web-php",
            "Web PHP + SQLite",
            "Web & Database",
            "native",
            "php -S 0.0.0.0:{PORT} -t public",
            "SIGINT",
            64,
            8091,
            "Server PHP built-in dengan SQLite untuk web modular ringan.",
            "native",
        ),
        (
            "egg-api-rust",
            "Custom API / Binary Rust",
            "Web & Database",
            "native",
            "./app --port {PORT}",
            "SIGINT",
            32,
            8092,
            "Binary Rust/C/Go bebas untuk backend API hemat RAM.",
            "native",
        ),
    ];

    let mut stmt = conn.prepare(
        "INSERT OR IGNORE INTO eggs
         (id, name, category, runtime, startup_cmd, stop_cmd, default_ram_mb, default_port, description, rootfs_hint)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
    )?;
    for p in presets {
        stmt.execute(params![p.0, p.1, p.2, p.3, p.4, p.5, p.6, p.7, p.8, p.9])?;
    }
    Ok(())
}

pub fn is_setup_done(conn: &Connection) -> bool {
    let count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM users WHERE role = 'owner'",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);
    count > 0
}

pub fn get_setting(conn: &Connection, key: &str) -> Option<String> {
    conn.query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
        r.get(0)
    })
    .ok()
}

pub fn set_setting(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

pub fn log_audit(conn: &Connection, actor: &str, action: &str, target: &str) {
    let now = chrono::Utc::now().to_rfc3339();
    let _ = conn.execute(
        "INSERT INTO audit_logs (actor, action, target, created_at) VALUES (?1, ?2, ?3, ?4)",
        params![actor, action, target, now],
    );
    // Keep audit table slim
    let _ = conn.execute(
        "DELETE FROM audit_logs WHERE id NOT IN (SELECT id FROM audit_logs ORDER BY id DESC LIMIT 200)",
        [],
    );
}

pub fn count_user_servers(conn: &Connection, user_id: &str) -> i64 {
    conn.query_row(
        "SELECT COUNT(*) FROM servers WHERE owner_id = ?1",
        [user_id],
        |r| r.get(0),
    )
    .unwrap_or(0)
}

pub fn sum_user_ram(conn: &Connection, user_id: &str) -> i64 {
    conn.query_row(
        "SELECT COALESCE(SUM(ram_limit_mb), 0) FROM servers WHERE owner_id = ?1",
        [user_id],
        |r| r.get(0),
    )
    .unwrap_or(0)
}

pub fn user_can_access_server(user: &User, server: &ServerRecord, parent_of_owner: Option<&str>) -> bool {
    let role = Role::from_str(&user.role);
    if role.can_view_all_servers() {
        return true;
    }
    if server.owner_id == user.id {
        return true;
    }
    if role == Role::Reseller && parent_of_owner == Some(user.id.as_str()) {
        return true;
    }
    false
}
