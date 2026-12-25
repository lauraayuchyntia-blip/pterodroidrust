use crate::auth::{hash_password, new_session_token, verify_password, Role};
use crate::db::{
    count_user_servers, get_setting, is_setup_done, log_audit, set_setting, sum_user_ram,
    user_can_access_server, AuditEntry, Egg, ServerRecord, User,
};
use crate::runner::{list_rootfs, read_android_meminfo, read_self_rss_kb, ProcessManager, StartSpec};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use rusqlite::{params, Connection};
use rust_embed::RustEmbed;
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::{Component, PathBuf};
use std::sync::Arc;
use tokio::sync::Mutex;
use tower_http::cors::CorsLayer;
use uuid::Uuid;

#[derive(RustEmbed)]
#[folder = "static/"]
struct StaticAssets;

pub struct AppState {
    pub db: Mutex<Connection>,
    pub runner: ProcessManager,
    pub data_dir: PathBuf,
    pub low_ram: bool,
    pub port: u16,
    pub has_proot: bool,
    pub started_at: chrono::DateTime<chrono::Utc>,
}

pub fn build_router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/", get(index_handler))
        .route("/api/status", get(api_status))
        .route("/api/setup", post(api_setup))
        .route("/api/auth/login", post(api_login))
        .route("/api/auth/logout", post(api_logout))
        .route("/api/auth/me", get(api_me))
        .route("/api/system", get(api_system))
        .route("/api/users", get(api_list_users).post(api_create_user))
        .route("/api/users/:id", delete(api_delete_user))
        .route("/api/eggs", get(api_list_eggs).post(api_create_egg))
        .route("/api/eggs/:id", delete(api_delete_egg))
        .route("/api/servers", get(api_list_servers).post(api_create_server))
        .route("/api/servers/:id", get(api_get_server).put(api_update_server).delete(api_delete_server))
        .route("/api/servers/:id/power", post(api_server_power))
        .route("/api/servers/:id/command", post(api_server_command))
        .route("/api/servers/:id/clear", post(api_server_clear))
        .route("/api/servers/:id/ws", get(api_server_ws))
        .route("/api/servers/:id/files", get(api_files_list).post(api_files_write).delete(api_files_delete))
        .route("/api/servers/:id/files/read", get(api_files_read))
        .route("/api/servers/:id/files/mkdir", post(api_files_mkdir))
        .route("/api/rootfs", get(api_list_rootfs))
        .route("/api/settings", get(api_get_settings).put(api_update_settings))
        .route("/api/audit", get(api_audit))
        .route("/*path", get(static_handler))
        .layer(CorsLayer::permissive())
        .with_state(state)
}

async fn index_handler() -> Response {
    serve_asset("index.html")
}

async fn static_handler(Path(path): Path<String>) -> Response {
    if StaticAssets::get(&path).is_some() {
        serve_asset(&path)
    } else {
        serve_asset("index.html")
    }
}

fn serve_asset(path: &str) -> Response {
    match StaticAssets::get(path) {
        Some(content) => {
            let mime = mime_guess::from_path(path).first_or_octet_stream();
            ([(header::CONTENT_TYPE, mime.as_ref().to_string())], content.data).into_response()
        }
        None => (StatusCode::NOT_FOUND, "Not found").into_response(),
    }
}

fn err(code: StatusCode, msg: impl Into<String>) -> (StatusCode, Json<Value>) {
    (code, Json(json!({ "error": msg.into() })))
}

fn extract_token(headers: &HeaderMap, query_token: Option<&str>) -> Option<String> {
    if let Some(auth) = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()) {
        if let Some(t) = auth.strip_prefix("Bearer ") {
            return Some(t.trim().to_string());
        }
    }
    if let Some(cookie) = headers.get(header::COOKIE).and_then(|v| v.to_str().ok()) {
        for part in cookie.split(';') {
            let p = part.trim();
            if let Some(v) = p.strip_prefix("pt_session=") {
                return Some(v.to_string());
            }
        }
    }
    query_token.map(|s| s.to_string())
}

fn get_user_by_token(conn: &Connection, token: &str) -> Option<User> {
    conn.query_row(
        "SELECT u.id, u.username, u.email, u.role, u.parent_id, u.ram_quota_mb, u.disk_quota_mb, u.max_servers, u.created_at
         FROM sessions s JOIN users u ON u.id = s.user_id
         WHERE s.token = ?1 AND s.expires_at > ?2",
        params![token, chrono::Utc::now().to_rfc3339()],
        |r| {
            Ok(User {
                id: r.get(0)?,
                username: r.get(1)?,
                email: r.get(2)?,
                role: r.get(3)?,
                parent_id: r.get(4)?,
                ram_quota_mb: r.get(5)?,
                disk_quota_mb: r.get(6)?,
                max_servers: r.get(7)?,
                created_at: r.get(8)?,
            })
        },
    )
    .ok()
}

async fn require_user(state: &AppState, headers: &HeaderMap, q_tok: Option<&str>) -> Result<User, (StatusCode, Json<Value>)> {
    let token = extract_token(headers, q_tok).ok_or_else(|| err(StatusCode::UNAUTHORIZED, "Silakan login dulu"))?;
    let conn = state.db.lock().await;
    get_user_by_token(&conn, &token).ok_or_else(|| err(StatusCode::UNAUTHORIZED, "Sesi tidak valid atau kadaluarsa"))
}

async fn api_status(State(state): State<Arc<AppState>>) -> Json<Value> {
    let conn = state.db.lock().await;
    let setup_done = is_setup_done(&conn);
    let panel_name = get_setting(&conn, "panel_name").unwrap_or_else(|| "PteroDroid".into());
    Json(json!({
        "setup_done": setup_done,
        "panel_name": panel_name,
        "version": env!("CARGO_PKG_VERSION"),
        "has_proot": state.has_proot,
        "low_ram": state.low_ram,
    }))
}

#[derive(Deserialize)]
struct SetupReq {
    panel_name: String,
    owner_username: String,
    owner_email: String,
    owner_password: String,
    default_runtime: String,
    #[serde(default)]
    low_ram_mode: bool,
}

async fn api_setup(
    State(state): State<Arc<AppState>>,
    Json(req): Json<SetupReq>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if req.owner_username.trim().len() < 3 || req.owner_password.len() < 6 {
        return Err(err(StatusCode::BAD_REQUEST, "Username min 3 huruf & password min 6 karakter"));
    }
    let conn = state.db.lock().await;
    if is_setup_done(&conn) {
        return Err(err(StatusCode::CONFLICT, "Setup awal sudah selesai"));
    }
    let uid = Uuid::new_v4().to_string();
    let now = chrono::Utc::now().to_rfc3339();
    let hash = hash_password(&req.owner_password);

    conn.execute(
        "INSERT INTO users (id, username, email, password_hash, role, parent_id, ram_quota_mb, disk_quota_mb, max_servers, created_at)
         VALUES (?1,?2,?3,?4,'owner',NULL,4096,32768,50,?5)",
        params![uid, req.owner_username.trim(), req.owner_email.trim(), hash, now],
    )
    .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let _ = set_setting(&conn, "panel_name", req.panel_name.trim());
    let _ = set_setting(&conn, "default_runtime", &req.default_runtime);
    let _ = set_setting(&conn, "low_ram_mode", if req.low_ram_mode { "true" } else { "false" });
    log_audit(&conn, req.owner_username.trim(), "setup_completed", "panel");

    let token = new_session_token();
    let exp = (chrono::Utc::now() + chrono::Duration::days(7)).to_rfc3339();
    let _ = conn.execute(
        "INSERT INTO sessions (token, user_id, expires_at) VALUES (?1,?2,?3)",
        params![token, uid, exp],
    );

    Ok(Json(json!({ "ok": true, "token": token })))
}

#[derive(Deserialize)]
struct LoginReq {
    username: String,
    password: String,
}

async fn api_login(
    State(state): State<Arc<AppState>>,
    Json(req): Json<LoginReq>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let conn = state.db.lock().await;
    let row: Result<(String, String, String, String), _> = conn.query_row(
        "SELECT id, username, role, password_hash FROM users WHERE username = ?1 OR email = ?1",
        [req.username.trim()],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    );
    let (uid, uname, role, phash) = row.map_err(|_| err(StatusCode::UNAUTHORIZED, "Akun atau password salah"))?;
    if !verify_password(&req.password, &phash) {
        return Err(err(StatusCode::UNAUTHORIZED, "Akun atau password salah"));
    }
    let token = new_session_token();
    let exp = (chrono::Utc::now() + chrono::Duration::days(7)).to_rfc3339();
    conn.execute(
        "INSERT INTO sessions (token, user_id, expires_at) VALUES (?1,?2,?3)",
        params![token, uid, exp],
    )
    .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    log_audit(&conn, &uname, "login", &role);
    Ok(Json(json!({
        "token": token,
        "user": { "id": uid, "username": uname, "role": role }
    })))
}

async fn api_logout(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Json<Value> {
    if let Some(tok) = extract_token(&headers, None) {
        let conn = state.db.lock().await;
        let _ = conn.execute("DELETE FROM sessions WHERE token = ?1", [tok]);
    }
    Json(json!({ "ok": true }))
}

async fn api_me(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let user = require_user(&state, &headers, None).await?;
    Ok(Json(json!({ "user": user })))
}

async fn api_system(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let _user = require_user(&state, &headers, None).await?;
    let (mem_total_kb, mem_avail_kb) = read_android_meminfo();
    let self_rss_kb = read_self_rss_kb();
    let rootfs = list_rootfs(&state.data_dir);
    let uptime_sec = (chrono::Utc::now() - state.started_at).num_seconds().max(0);

    let (server_count, user_count, egg_count) = {
        let conn = state.db.lock().await;
        let sc: i64 = conn.query_row("SELECT COUNT(*) FROM servers", [], |r| r.get(0)).unwrap_or(0);
        let uc: i64 = conn.query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0)).unwrap_or(0);
        let ec: i64 = conn.query_row("SELECT COUNT(*) FROM eggs", [], |r| r.get(0)).unwrap_or(0);
        (sc, uc, ec)
    };

    Ok(Json(json!({
        "panel_rss_mb": (self_rss_kb as f64) / 1024.0,
        "panel_ram_budget_mb": 32.0,
        "host_ram_total_mb": (mem_total_kb as f64) / 1024.0,
        "host_ram_used_mb": (mem_total_kb.saturating_sub(mem_avail_kb) as f64) / 1024.0,
        "host_ram_avail_mb": (mem_avail_kb as f64) / 1024.0,
        "arch": std::env::consts::ARCH,
        "os": std::env::consts::OS,
        "has_proot": state.has_proot,
        "low_ram": state.low_ram,
        "rootfs_installed": rootfs,
        "server_count": server_count,
        "user_count": user_count,
        "egg_count": egg_count,
        "uptime_sec": uptime_sec,
        "port": state.port,
    })))
}

async fn api_list_users(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let me = require_user(&state, &headers, None).await?;
    let role = Role::from_str(&me.role);
    if !role.can_manage_users() && role != Role::Support {
        return Err(err(StatusCode::FORBIDDEN, "Role kamu tidak punya akses daftar user"));
    }
    let conn = state.db.lock().await;
    let mut users = Vec::new();
    let sql = if role == Role::Reseller {
        "SELECT id, username, email, role, parent_id, ram_quota_mb, disk_quota_mb, max_servers, created_at FROM users WHERE parent_id = ?1 OR id = ?1 ORDER BY created_at DESC"
    } else {
        "SELECT id, username, email, role, parent_id, ram_quota_mb, disk_quota_mb, max_servers, created_at FROM users ORDER BY created_at DESC"
    };
    let mut stmt = conn.prepare(sql).map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let map_row = |r: &rusqlite::Row| {
        Ok(User {
            id: r.get(0)?,
            username: r.get(1)?,
            email: r.get(2)?,
            role: r.get(3)?,
            parent_id: r.get(4)?,
            ram_quota_mb: r.get(5)?,
            disk_quota_mb: r.get(6)?,
            max_servers: r.get(7)?,
            created_at: r.get(8)?,
        })
    };
    if role == Role::Reseller {
        let rows = stmt.query_map([&me.id], map_row).map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        for u in rows.flatten() { users.push(u); }
    } else {
        let rows = stmt.query_map([], map_row).map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        for u in rows.flatten() { users.push(u); }
    }
    Ok(Json(json!({ "users": users })))
}

#[derive(Deserialize)]
struct CreateUserReq {
    username: String,
    email: String,
    password: String,
    role: String,
    #[serde(default = "default_ram_q")]
    ram_quota_mb: i64,
    #[serde(default = "default_disk_q")]
    disk_quota_mb: i64,
    #[serde(default = "default_max_s")]
    max_servers: i64,
}
fn default_ram_q() -> i64 { 512 }
fn default_disk_q() -> i64 { 2048 }
fn default_max_s() -> i64 { 2 }

async fn api_create_user(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<CreateUserReq>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let me = require_user(&state, &headers, None).await?;
    let my_role = Role::from_str(&me.role);
    if !my_role.can_manage_users() {
        return Err(err(StatusCode::FORBIDDEN, "Tidak diizinkan membuat user"));
    }
    let target_role = Role::from_str(&req.role);
    if my_role == Role::Reseller && target_role != Role::User {
        return Err(err(StatusCode::FORBIDDEN, "Reseller hanya bisa membuat akun User"));
    }
    if my_role != Role::Owner && target_role.level() >= my_role.level() {
        return Err(err(StatusCode::FORBIDDEN, "Tidak bisa membuat role setara atau lebih tinggi"));
    }
    if req.username.trim().len() < 3 || req.password.len() < 6 {
        return Err(err(StatusCode::BAD_REQUEST, "Username min 3 huruf & password min 6 karakter"));
    }
    let conn = state.db.lock().await;
    let id = Uuid::new_v4().to_string();
    let now = chrono::Utc::now().to_rfc3339();
    let hash = hash_password(&req.password);
    let parent_id = if my_role == Role::Reseller { Some(me.id.clone()) } else { None };
    conn.execute(
        "INSERT INTO users (id, username, email, password_hash, role, parent_id, ram_quota_mb, disk_quota_mb, max_servers, created_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
        params![id, req.username.trim(), req.email.trim(), hash, target_role.as_str(), parent_id, req.ram_quota_mb, req.disk_quota_mb, req.max_servers, now],
    )
    .map_err(|e| err(StatusCode::CONFLICT, format!("Gagal membuat user: {}", e)))?;
    log_audit(&conn, &me.username, "create_user", req.username.trim());
    Ok(Json(json!({ "ok": true, "id": id })))
}

async fn api_delete_user(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let me = require_user(&state, &headers, None).await?;
    let my_role = Role::from_str(&me.role);
    if !my_role.can_manage_users() {
        return Err(err(StatusCode::FORBIDDEN, "Tidak diizinkan menghapus user"));
    }
    if id == me.id {
        return Err(err(StatusCode::BAD_REQUEST, "Tidak bisa menghapus akun sendiri"));
    }
    let conn = state.db.lock().await;
    let target: (String, Option<String>) = conn
        .query_row("SELECT role, parent_id FROM users WHERE id = ?1", [&id], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(|_| err(StatusCode::NOT_FOUND, "User tidak ditemukan"))?;
    let t_role = Role::from_str(&target.0);
    if t_role == Role::Owner {
        return Err(err(StatusCode::FORBIDDEN, "Akun Owner tidak dapat dihapus"));
    }
    if my_role == Role::Reseller && target.1.as_deref() != Some(me.id.as_str()) {
        return Err(err(StatusCode::FORBIDDEN, "Bukan sub-user kamu"));
    }
    conn.execute("DELETE FROM users WHERE id = ?1", [&id])
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    log_audit(&conn, &me.username, "delete_user", &id);
    Ok(Json(json!({ "ok": true })))
}

async fn api_list_eggs(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let _me = require_user(&state, &headers, None).await?;
    let conn = state.db.lock().await;
    let mut stmt = conn
        .prepare("SELECT id, name, category, runtime, startup_cmd, stop_cmd, default_ram_mb, default_port, description, rootfs_hint FROM eggs ORDER BY category, name")
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let rows = stmt
        .query_map([], |r| {
            Ok(Egg {
                id: r.get(0)?,
                name: r.get(1)?,
                category: r.get(2)?,
                runtime: r.get(3)?,
                startup_cmd: r.get(4)?,
                stop_cmd: r.get(5)?,
                default_ram_mb: r.get(6)?,
                default_port: r.get(7)?,
                description: r.get(8)?,
                rootfs_hint: r.get(9)?,
            })
        })
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let eggs: Vec<Egg> = rows.flatten().collect();
    Ok(Json(json!({ "eggs": eggs })))
}

#[derive(Deserialize)]
struct CreateEggReq {
    name: String,
    category: String,
    runtime: String,
    startup_cmd: String,
    stop_cmd: String,
    default_ram_mb: i64,
    default_port: i64,
    description: String,
    #[serde(default)]
    rootfs_hint: String,
}

async fn api_create_egg(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<CreateEggReq>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let me = require_user(&state, &headers, None).await?;
    if !Role::from_str(&me.role).can_manage_eggs() {
        return Err(err(StatusCode::FORBIDDEN, "Hanya Owner/Admin yang bisa tambah Egg"));
    }
    let id = format!("egg-{}", &Uuid::new_v4().to_string()[..8]);
    let conn = state.db.lock().await;
    conn.execute(
        "INSERT INTO eggs (id, name, category, runtime, startup_cmd, stop_cmd, default_ram_mb, default_port, description, rootfs_hint)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
        params![id, req.name, req.category, req.runtime, req.startup_cmd, req.stop_cmd, req.default_ram_mb, req.default_port, req.description, req.rootfs_hint],
    )
    .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    log_audit(&conn, &me.username, "create_egg", &req.name);
    Ok(Json(json!({ "ok": true, "id": id })))
}

async fn api_delete_egg(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let me = require_user(&state, &headers, None).await?;
    if !Role::from_str(&me.role).can_manage_eggs() {
        return Err(err(StatusCode::FORBIDDEN, "Hanya Owner/Admin yang bisa hapus Egg"));
    }
    let conn = state.db.lock().await;
    conn.execute("DELETE FROM eggs WHERE id = ?1", [&id])
        .map_err(|e| err(StatusCode::CONFLICT, format!("Egg masih dipakai server: {}", e)))?;
    log_audit(&conn, &me.username, "delete_egg", &id);
    Ok(Json(json!({ "ok": true })))
}

fn load_server_record(conn: &Connection, id: &str) -> Option<(ServerRecord, Option<String>)> {
    conn.query_row(
        "SELECT s.id, s.name, s.owner_id, u.username, s.egg_id, e.name, s.runtime, s.rootfs_name,
                s.startup_cmd, s.stop_cmd, s.env_json, s.port, s.ram_limit_mb, s.disk_limit_mb,
                s.restart_policy, s.created_at, u.parent_id
         FROM servers s
         JOIN users u ON u.id = s.owner_id
         JOIN eggs e ON e.id = s.egg_id
         WHERE s.id = ?1",
        [id],
        |r| {
            Ok((
                ServerRecord {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    owner_id: r.get(2)?,
                    owner_name: r.get(3)?,
                    egg_id: r.get(4)?,
                    egg_name: r.get(5)?,
                    runtime: r.get(6)?,
                    rootfs_name: r.get(7)?,
                    startup_cmd: r.get(8)?,
                    stop_cmd: r.get(9)?,
                    env_json: r.get(10)?,
                    port: r.get(11)?,
                    ram_limit_mb: r.get(12)?,
                    disk_limit_mb: r.get(13)?,
                    restart_policy: r.get(14)?,
                    status: "offline".into(),
                    created_at: r.get(15)?,
                },
                r.get(16)?,
            ))
        },
    )
    .ok()
}

async fn api_list_servers(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let me = require_user(&state, &headers, None).await?;
    let records: Vec<(ServerRecord, Option<String>)> = {
        let conn = state.db.lock().await;
        let mut stmt = conn
            .prepare(
                "SELECT s.id, s.name, s.owner_id, u.username, s.egg_id, e.name, s.runtime, s.rootfs_name,
                        s.startup_cmd, s.stop_cmd, s.env_json, s.port, s.ram_limit_mb, s.disk_limit_mb,
                        s.restart_policy, s.created_at, u.parent_id
                 FROM servers s
                 JOIN users u ON u.id = s.owner_id
                 JOIN eggs e ON e.id = s.egg_id
                 ORDER BY s.created_at DESC",
            )
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    ServerRecord {
                        id: r.get(0)?,
                        name: r.get(1)?,
                        owner_id: r.get(2)?,
                        owner_name: r.get(3)?,
                        egg_id: r.get(4)?,
                        egg_name: r.get(5)?,
                        runtime: r.get(6)?,
                        rootfs_name: r.get(7)?,
                        startup_cmd: r.get(8)?,
                        stop_cmd: r.get(9)?,
                        env_json: r.get(10)?,
                        port: r.get(11)?,
                        ram_limit_mb: r.get(12)?,
                        disk_limit_mb: r.get(13)?,
                        restart_policy: r.get(14)?,
                        status: "offline".into(),
                        created_at: r.get(15)?,
                    },
                    r.get(16)?,
                ))
            })
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        rows.flatten().collect()
    };

    let mut out = Vec::new();
    for (mut srv, parent) in records {
        if !user_can_access_server(&me, &srv, parent.as_deref()) {
            continue;
        }
        let m = state.runner.metrics(&srv.id).await;
        srv.status = m.status.clone();
        out.push(json!({ "server": srv, "metrics": m }));
    }
    Ok(Json(json!({ "servers": out })))
}

#[derive(Deserialize)]
struct CreateServerReq {
    name: String,
    egg_id: String,
    #[serde(default)]
    owner_id: Option<String>,
    #[serde(default)]
    runtime: Option<String>,
    #[serde(default)]
    rootfs_name: String,
    #[serde(default)]
    startup_cmd: Option<String>,
    #[serde(default)]
    port: Option<i64>,
    #[serde(default)]
    ram_limit_mb: Option<i64>,
    #[serde(default)]
    disk_limit_mb: Option<i64>,
    #[serde(default = "default_restart")]
    restart_policy: String,
}
fn default_restart() -> String { "never".into() }

async fn api_create_server(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<CreateServerReq>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let me = require_user(&state, &headers, None).await?;
    let my_role = Role::from_str(&me.role);
    if !my_role.can_create_server() {
        return Err(err(StatusCode::FORBIDDEN, "Role kamu tidak bisa membuat server"));
    }

    let id = format!("srv-{}", &Uuid::new_v4().to_string()[..8]);
    let owner_id = req.owner_id.clone().unwrap_or_else(|| me.id.clone());

    let conn = state.db.lock().await;
    let egg: (String, String, String, i64, i64) = conn
        .query_row(
            "SELECT runtime, startup_cmd, stop_cmd, default_ram_mb, default_port FROM eggs WHERE id = ?1",
            [&req.egg_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .map_err(|_| err(StatusCode::NOT_FOUND, "Egg tidak ditemukan"))?;

    let ram = req.ram_limit_mb.unwrap_or(egg.3).max(16);
    if my_role == Role::Reseller {
        if count_user_servers(&conn, &me.id) >= me.max_servers {
            return Err(err(StatusCode::FORBIDDEN, "Kuota jumlah server reseller habis"));
        }
        if sum_user_ram(&conn, &me.id) + ram > me.ram_quota_mb {
            return Err(err(StatusCode::FORBIDDEN, "Kuota RAM reseller tidak cukup"));
        }
    }

    let runtime = req.runtime.unwrap_or(egg.0);
    let startup = req.startup_cmd.unwrap_or(egg.1);
    let port = req.port.unwrap_or(egg.4);
    let disk = req.disk_limit_mb.unwrap_or(1024);
    let now = chrono::Utc::now().to_rfc3339();

    conn.execute(
        "INSERT INTO servers (id, name, owner_id, egg_id, runtime, rootfs_name, startup_cmd, stop_cmd, env_json, port, ram_limit_mb, disk_limit_mb, restart_policy, created_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,'{}',?9,?10,?11,?12,?13)",
        params![id, req.name.trim(), owner_id, req.egg_id, runtime, req.rootfs_name, startup, egg.2, port, ram, disk, req.restart_policy, now],
    )
    .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    std::fs::create_dir_all(state.runner.server_dir(&id)).ok();
    log_audit(&conn, &me.username, "create_server", &id);
    Ok(Json(json!({ "ok": true, "id": id })))
}

async fn api_get_server(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let me = require_user(&state, &headers, None).await?;
    let (mut srv, parent) = {
        let conn = state.db.lock().await;
        load_server_record(&conn, &id).ok_or_else(|| err(StatusCode::NOT_FOUND, "Server tidak ditemukan"))?
    };
    if !user_can_access_server(&me, &srv, parent.as_deref()) {
        return Err(err(StatusCode::FORBIDDEN, "Akses ditolak"));
    }
    let m = state.runner.metrics(&srv.id).await;
    srv.status = m.status.clone();
    Ok(Json(json!({ "server": srv, "metrics": m })))
}

#[derive(Deserialize)]
struct UpdateServerReq {
    name: Option<String>,
    startup_cmd: Option<String>,
    env_json: Option<String>,
    port: Option<i64>,
    ram_limit_mb: Option<i64>,
    restart_policy: Option<String>,
}

async fn api_update_server(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<UpdateServerReq>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let me = require_user(&state, &headers, None).await?;
    let conn = state.db.lock().await;
    let (srv, parent) = load_server_record(&conn, &id).ok_or_else(|| err(StatusCode::NOT_FOUND, "Server tidak ditemukan"))?;
    if !user_can_access_server(&me, &srv, parent.as_deref()) {
        return Err(err(StatusCode::FORBIDDEN, "Akses ditolak"));
    }
    conn.execute(
        "UPDATE servers SET name=?1, startup_cmd=?2, env_json=?3, port=?4, ram_limit_mb=?5, restart_policy=?6 WHERE id=?7",
        params![
            req.name.unwrap_or(srv.name),
            req.startup_cmd.unwrap_or(srv.startup_cmd),
            req.env_json.unwrap_or(srv.env_json),
            req.port.unwrap_or(srv.port),
            req.ram_limit_mb.unwrap_or(srv.ram_limit_mb),
            req.restart_policy.unwrap_or(srv.restart_policy),
            id
        ],
    )
    .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    log_audit(&conn, &me.username, "update_server", &id);
    Ok(Json(json!({ "ok": true })))
}

async fn api_delete_server(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let me = require_user(&state, &headers, None).await?;
    if !Role::from_str(&me.role).can_delete_server() {
        return Err(err(StatusCode::FORBIDDEN, "Hanya Owner/Admin/Reseller yang bisa hapus server"));
    }
    let _ = state.runner.stop(&id, true).await;
    let conn = state.db.lock().await;
    let (srv, parent) = load_server_record(&conn, &id).ok_or_else(|| err(StatusCode::NOT_FOUND, "Server tidak ditemukan"))?;
    if !user_can_access_server(&me, &srv, parent.as_deref()) {
        return Err(err(StatusCode::FORBIDDEN, "Akses ditolak"));
    }
    conn.execute("DELETE FROM servers WHERE id = ?1", [&id])
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let _ = std::fs::remove_dir_all(state.runner.server_dir(&id));
    log_audit(&conn, &me.username, "delete_server", &id);
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct PowerReq {
    action: String, // "start" | "stop" | "restart" | "kill"
}

async fn api_server_power(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<PowerReq>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let me = require_user(&state, &headers, None).await?;
    let (srv, parent) = {
        let conn = state.db.lock().await;
        load_server_record(&conn, &id).ok_or_else(|| err(StatusCode::NOT_FOUND, "Server tidak ditemukan"))?
    };
    if !user_can_access_server(&me, &srv, parent.as_deref()) {
        return Err(err(StatusCode::FORBIDDEN, "Akses ditolak"));
    }

    let spec = StartSpec {
        id: srv.id.clone(),
        runtime: srv.runtime.clone(),
        rootfs_name: srv.rootfs_name.clone(),
        startup_cmd: srv.startup_cmd.clone(),
        stop_cmd: srv.stop_cmd.clone(),
        env_json: srv.env_json.clone(),
        port: srv.port,
        ram_limit_mb: srv.ram_limit_mb,
    };

    match req.action.as_str() {
        "start" => state.runner.start(spec).await.map_err(|e| err(StatusCode::BAD_REQUEST, e))?,
        "stop" => state.runner.stop(&id, false).await.map_err(|e| err(StatusCode::BAD_REQUEST, e))?,
        "kill" => state.runner.stop(&id, true).await.map_err(|e| err(StatusCode::BAD_REQUEST, e))?,
        "restart" => {
            let _ = state.runner.stop(&id, false).await;
            tokio::time::sleep(std::time::Duration::from_millis(350)).await;
            state.runner.start(spec).await.map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
        }
        _ => return Err(err(StatusCode::BAD_REQUEST, "Aksi tidak dikenal")),
    }
    Ok(Json(json!({ "ok": true, "action": req.action })))
}

#[derive(Deserialize)]
struct CmdReq { command: String }

async fn api_server_command(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<CmdReq>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let me = require_user(&state, &headers, None).await?;
    let (srv, parent) = {
        let conn = state.db.lock().await;
        load_server_record(&conn, &id).ok_or_else(|| err(StatusCode::NOT_FOUND, "Server tidak ditemukan"))?
    };
    if !user_can_access_server(&me, &srv, parent.as_deref()) {
        return Err(err(StatusCode::FORBIDDEN, "Akses ditolak"));
    }
    state.runner.send_input(&id, &req.command).await.map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(json!({ "ok": true })))
}

async fn api_server_clear(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let _me = require_user(&state, &headers, None).await?;
    state.runner.clear_logs(&id).await;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct WsQuery { token: Option<String> }

async fn api_server_ws(
    ws: WebSocketUpgrade,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<WsQuery>,
    Path(id): Path<String>,
) -> Response {
    let user = match require_user(&state, &headers, q.token.as_deref()).await {
        Ok(u) => u,
        Err((c, _)) => return (c, "Unauthorized").into_response(),
    };
    let ok = {
        let conn = state.db.lock().await;
        load_server_record(&conn, &id)
            .map(|(srv, parent)| user_can_access_server(&user, &srv, parent.as_deref()))
            .unwrap_or(false)
    };
    if !ok {
        return (StatusCode::FORBIDDEN, "Forbidden").into_response();
    }
    ws.on_upgrade(move |socket| handle_ws(socket, state, id))
}

async fn handle_ws(socket: WebSocket, state: Arc<AppState>, server_id: String) {
    let (history, mut rx) = state.runner.subscribe(&server_id).await;
    let (mut sender, mut receiver) = socket.split();

    for line in history {
        if sender.send(Message::Text(line)).await.is_err() {
            return;
        }
    }

    let runner_in = state.runner.clone();
    let sid_in = server_id.clone();
    let recv_task = tokio::spawn(async move {
        while let Some(Ok(Message::Text(txt))) = receiver.next().await {
            let trimmed = txt.trim();
            if !trimmed.is_empty() {
                let _ = runner_in.send_input(&sid_in, trimmed).await;
            }
        }
    });

    while let Ok(line) = rx.recv().await {
        if sender.send(Message::Text(line)).await.is_err() {
            break;
        }
    }
    recv_task.abort();
}

// --- Jailed File Manager ---
#[derive(Deserialize)]
struct FileQuery {
    #[serde(default)]
    path: String,
}

fn safe_join(base: &PathBuf, rel: &str) -> Option<PathBuf> {
    let mut out = base.clone();
    for comp in std::path::Path::new(rel).components() {
        match comp {
            Component::Normal(c) => out.push(c),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(out)
}

async fn api_files_list(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<FileQuery>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let me = require_user(&state, &headers, None).await?;
    let (srv, parent) = {
        let conn = state.db.lock().await;
        load_server_record(&conn, &id).ok_or_else(|| err(StatusCode::NOT_FOUND, "Server tidak ditemukan"))?
    };
    if !user_can_access_server(&me, &srv, parent.as_deref()) {
        return Err(err(StatusCode::FORBIDDEN, "Akses ditolak"));
    }
    let root = state.runner.server_dir(&id);
    std::fs::create_dir_all(&root).ok();
    let target = safe_join(&root, &q.path).ok_or_else(|| err(StatusCode::BAD_REQUEST, "Path tidak valid"))?;
    let mut entries = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&target) {
        for e in rd.flatten() {
            let meta = e.metadata().ok();
            let name = e.file_name().to_string_lossy().to_string();
            let is_dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);
            let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
            let rel = if q.path.is_empty() { name.clone() } else { format!("{}/{}", q.path.trim_end_matches('/'), name) };
            entries.push(json!({ "name": name, "path": rel, "is_dir": is_dir, "size": size }));
        }
    }
    entries.sort_by(|a, b| {
        let ad = a["is_dir"].as_bool().unwrap_or(false);
        let bd = b["is_dir"].as_bool().unwrap_or(false);
        bd.cmp(&ad).then_with(|| a["name"].as_str().cmp(&b["name"].as_str()))
    });
    Ok(Json(json!({ "path": q.path, "entries": entries })))
}

async fn api_files_read(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<FileQuery>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let me = require_user(&state, &headers, None).await?;
    let (srv, parent) = {
        let conn = state.db.lock().await;
        load_server_record(&conn, &id).ok_or_else(|| err(StatusCode::NOT_FOUND, "Server tidak ditemukan"))?
    };
    if !user_can_access_server(&me, &srv, parent.as_deref()) {
        return Err(err(StatusCode::FORBIDDEN, "Akses ditolak"));
    }
    let root = state.runner.server_dir(&id);
    let target = safe_join(&root, &q.path).ok_or_else(|| err(StatusCode::BAD_REQUEST, "Path tidak valid"))?;
    let content = std::fs::read_to_string(&target).map_err(|e| err(StatusCode::BAD_REQUEST, format!("Gagal baca file: {}", e)))?;
    Ok(Json(json!({ "path": q.path, "content": content })))
}

#[derive(Deserialize)]
struct WriteFileReq { path: String, content: String }

async fn api_files_write(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<WriteFileReq>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let me = require_user(&state, &headers, None).await?;
    let (srv, parent) = {
        let conn = state.db.lock().await;
        load_server_record(&conn, &id).ok_or_else(|| err(StatusCode::NOT_FOUND, "Server tidak ditemukan"))?
    };
    if !user_can_access_server(&me, &srv, parent.as_deref()) {
        return Err(err(StatusCode::FORBIDDEN, "Akses ditolak"));
    }
    let root = state.runner.server_dir(&id);
    let target = safe_join(&root, &req.path).ok_or_else(|| err(StatusCode::BAD_REQUEST, "Path tidak valid"))?;
    if let Some(p) = target.parent() {
        std::fs::create_dir_all(p).ok();
    }
    std::fs::write(&target, req.content).map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct MkdirReq { path: String }

async fn api_files_mkdir(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<MkdirReq>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let me = require_user(&state, &headers, None).await?;
    let (srv, parent) = {
        let conn = state.db.lock().await;
        load_server_record(&conn, &id).ok_or_else(|| err(StatusCode::NOT_FOUND, "Server tidak ditemukan"))?
    };
    if !user_can_access_server(&me, &srv, parent.as_deref()) {
        return Err(err(StatusCode::FORBIDDEN, "Akses ditolak"));
    }
    let root = state.runner.server_dir(&id);
    let target = safe_join(&root, &req.path).ok_or_else(|| err(StatusCode::BAD_REQUEST, "Path tidak valid"))?;
    std::fs::create_dir_all(&target).map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!({ "ok": true })))
}

async fn api_files_delete(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<FileQuery>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let me = require_user(&state, &headers, None).await?;
    let (srv, parent) = {
        let conn = state.db.lock().await;
        load_server_record(&conn, &id).ok_or_else(|| err(StatusCode::NOT_FOUND, "Server tidak ditemukan"))?
    };
    if !user_can_access_server(&me, &srv, parent.as_deref()) {
        return Err(err(StatusCode::FORBIDDEN, "Akses ditolak"));
    }
    let root = state.runner.server_dir(&id);
    let target = safe_join(&root, &q.path).ok_or_else(|| err(StatusCode::BAD_REQUEST, "Path tidak valid"))?;
    if target.is_dir() {
        std::fs::remove_dir_all(&target).map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    } else if target.exists() {
        std::fs::remove_file(&target).map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    }
    Ok(Json(json!({ "ok": true })))
}

async fn api_list_rootfs(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let _me = require_user(&state, &headers, None).await?;
    let installed = list_rootfs(&state.data_dir);
    Ok(Json(json!({
        "has_proot": state.has_proot,
        "installed": installed,
        "recommended": [
            { "name": "alpine-arm64", "size_mb": 4, "desc": "Alpine Linux 3.20 mini rootfs (paling hemat RAM)" },
            { "name": "debian-arm64", "size_mb": 28, "desc": "Debian Bookworm slim untuk MCBE / SA-MP" }
        ]
    })))
}

async fn api_get_settings(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let me = require_user(&state, &headers, None).await?;
    if !Role::from_str(&me.role).can_manage_settings() && Role::from_str(&me.role) != Role::Admin {
        return Err(err(StatusCode::FORBIDDEN, "Hanya Owner/Admin"));
    }
    let conn = state.db.lock().await;
    Ok(Json(json!({
        "panel_name": get_setting(&conn, "panel_name").unwrap_or_else(|| "PteroDroid".into()),
        "default_runtime": get_setting(&conn, "default_runtime").unwrap_or_else(|| "native".into()),
        "low_ram_mode": get_setting(&conn, "low_ram_mode").unwrap_or_else(|| "true".into()),
    })))
}

#[derive(Deserialize)]
struct SettingsReq {
    panel_name: String,
    default_runtime: String,
    low_ram_mode: bool,
}

async fn api_update_settings(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<SettingsReq>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let me = require_user(&state, &headers, None).await?;
    if !Role::from_str(&me.role).can_manage_settings() {
        return Err(err(StatusCode::FORBIDDEN, "Hanya Owner yang bisa mengubah pengaturan sistem"));
    }
    let conn = state.db.lock().await;
    let _ = set_setting(&conn, "panel_name", req.panel_name.trim());
    let _ = set_setting(&conn, "default_runtime", &req.default_runtime);
    let _ = set_setting(&conn, "low_ram_mode", if req.low_ram_mode { "true" } else { "false" });
    log_audit(&conn, &me.username, "update_settings", &req.panel_name);
    Ok(Json(json!({ "ok": true })))
}

async fn api_audit(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let me = require_user(&state, &headers, None).await?;
    if !matches!(Role::from_str(&me.role), Role::Owner | Role::Admin) {
        return Err(err(StatusCode::FORBIDDEN, "Hanya Owner/Admin"));
    }
    let conn = state.db.lock().await;
    let mut stmt = conn
        .prepare("SELECT id, actor, action, target, created_at FROM audit_logs ORDER BY id DESC LIMIT 50")
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let rows = stmt
        .query_map([], |r| {
            Ok(AuditEntry {
                id: r.get(0)?,
                actor: r.get(1)?,
                action: r.get(2)?,
                target: r.get(3)?,
                created_at: r.get(4)?,
            })
        })
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let logs: Vec<AuditEntry> = rows.flatten().collect();
    Ok(Json(json!({ "logs": logs })))
}
