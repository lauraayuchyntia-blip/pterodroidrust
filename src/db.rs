//! Database Rust murni: protokol MySQL (opensrv) + mesin SQL GlueSQL, hanya di 127.0.0.1:3306.
use crate::{auth, oci::R};
use async_trait::async_trait;
use gluesql::prelude::{Glue, Payload, SledStorage, Value};
use opensrv_mysql::*;
use ring::digest;
use serde_json::{json, Value as Json};
use std::{collections::HashMap, fs, io, path::{Path, PathBuf}, sync::{Arc, Mutex, Once, OnceLock}};
use tokio::io::AsyncWrite;

type Db = Arc<Mutex<Glue<SledStorage>>>;
static OPEN: OnceLock<Mutex<HashMap<String, Db>>> = OnceLock::new();
static SERVE: Once = Once::new();

fn sha1(parts: &[&[u8]]) -> Vec<u8> { digest::digest(&digest::SHA1_FOR_LEGACY_USE_ONLY, &parts.concat()).as_ref().to_vec() }
fn users(root: &Path) -> Json { fs::read(root.join("db/users.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(json!({})) }

struct Session { root: PathBuf, user: Mutex<String> }
impl Session {
    fn query(&self, sql: &str) -> Result<Vec<Payload>, String> {
        let name = self.user.lock().map_err(|_| "sesi rusak")?.clone();
        if users(&self.root)[&name].is_null() { return Err("database sudah dihapus".into()); }
        let db = {
            let mut map = OPEN.get_or_init(Default::default).lock().map_err(|_| "database sibuk")?;
            match map.get(&name) {
                Some(d) => d.clone(),
                None => {
                    let store = SledStorage::new(self.root.join("db").join(&name)).map_err(|e| e.to_string())?;
                    let d: Db = Arc::new(Mutex::new(Glue::new(store)));
                    map.insert(name, d.clone());
                    d
                }
            }
        };
        let mut glue = db.lock().map_err(|_| "database sibuk")?;
        let lower = sql.trim().trim_end_matches(';').to_lowercase();
        let sql = if lower == "show tables" { "SELECT TABLE_NAME FROM GLUE_TABLES" } else { sql };
        futures::executor::block_on(glue.execute(sql)).map_err(|e| e.to_string())
    }
}

#[async_trait]
impl<W: AsyncWrite + Send + Unpin> AsyncMysqlShim<W> for Session {
    type Error = io::Error;
    fn version(&self) -> String { "8.0.0-ptero-gluesql".into() }
    async fn authenticate(&self, _plugin: &str, user: &[u8], salt: &[u8], data: &[u8]) -> bool {
        let name = String::from_utf8_lossy(user).into_owned();
        let Ok(stored) = serde_json::from_value::<Vec<u8>>(users(&self.root)[&name].clone()) else { return false };
        let mask = sha1(&[salt, &stored]);
        if data.len() != mask.len() { return false; }
        let first: Vec<u8> = data.iter().zip(mask).map(|(a, b)| a ^ b).collect();
        let ok = sha1(&[&first]) == stored;
        if ok { if let Ok(mut u) = self.user.lock() { *u = name; } }
        ok
    }
    async fn on_prepare<'a>(&'a mut self, _q: &'a str, info: StatementMetaWriter<'a, W>) -> io::Result<()> {
        info.error(ErrorKind::ER_UNKNOWN_ERROR, b"prepared statement belum didukung").await
    }
    async fn on_execute<'a>(&'a mut self, _id: u32, _p: ParamParser<'a>, res: QueryResultWriter<'a, W>) -> io::Result<()> {
        res.error(ErrorKind::ER_UNKNOWN_ERROR, b"prepared statement belum didukung").await
    }
    async fn on_close<'a>(&'a mut self, _id: u32) where W: 'async_trait {}
    // wajib membalas, kalau tidak klien menunggu selamanya
    async fn on_init<'a>(&'a mut self, db: &'a str, w: InitWriter<'a, W>) -> io::Result<()> {
        if self.user.lock().is_ok_and(|u| *u == db) { w.ok().await } else { w.error(ErrorKind::ER_DBACCESS_DENIED_ERROR, b"bukan database kamu").await }
    }
    async fn on_query<'a>(&'a mut self, sql: &'a str, res: QueryResultWriter<'a, W>) -> io::Result<()> {
        let lower = sql.trim().to_lowercase();
        // perintah pengaturan dari klien: terima saja
        if lower.starts_with("set ") || lower.starts_with("select @@") { return res.completed(OkResponse::default()).await; }
        match self.query(sql) {
            Err(e) => res.error(ErrorKind::ER_UNKNOWN_ERROR, e.as_bytes()).await,
            Ok(mut all) => match all.pop() {
                Some(Payload::Select { labels, rows }) => {
                    let cols: Vec<Column> = labels.into_iter().map(|c| Column { table: String::new(), column: c, coltype: ColumnType::MYSQL_TYPE_VAR_STRING, colflags: ColumnFlags::empty() }).collect();
                    let mut w = res.start(&cols).await?;
                    for row in rows {
                        w.write_row(row.iter().map(|v| if matches!(v, Value::Null) { None } else { Some(String::from(v)) })).await?;
                    }
                    w.finish().await
                }
                Some(Payload::Insert(n) | Payload::Update(n) | Payload::Delete(n)) => res.completed(OkResponse { affected_rows: n as u64, ..Default::default() }).await,
                _ => res.completed(OkResponse::default()).await,
            },
        }
    }
}

/// Nyalakan server MySQL sekali saja, di thread sendiri.
pub fn serve(root: &Path) -> R<()> {
    let listener = match std::net::TcpListener::bind("127.0.0.1:3306") {
        Ok(l) => l,
        Err(_) if SERVE.is_completed() => return Ok(()),
        Err(e) => return Err(format!("port 3306 dipakai: {e}").into()),
    };
    listener.set_nonblocking(true)?;
    let root = root.to_path_buf();
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_io().build()?;
    SERVE.call_once(move || {
        std::thread::spawn(move || rt.block_on(async move {
            let Ok(listener) = tokio::net::TcpListener::from_std(listener) else { return };
            while let Ok((stream, _)) = listener.accept().await {
                let (r, w) = stream.into_split();
                let session = Session { root: root.clone(), user: Mutex::new(String::new()) };
                tokio::spawn(async move { let _ = AsyncMysqlIntermediary::run_on(session, r, w).await; });
            }
        }));
    });
    Ok(())
}
/// `id` sudah divalidasi (huruf, angka, -) oleh pemanggil.
pub fn manage(root: &Path, id: &str, delete: bool) -> R<String> {
    fs::create_dir_all(root.join("db"))?;
    let name = format!("s_{}", id.replace('-', "_"));
    let mut all = users(root);
    let password: String = auth::random()?.iter().map(|b| format!("{b:02x}")).collect();
    if delete { all.as_object_mut().ok_or("data rusak")?.remove(&name); } else { all[&name] = json!(sha1(&[&sha1(&[password.as_bytes()])])); }
    fs::write(root.join("db/users.json"), all.to_string())?;
    if delete {
        if let Ok(mut m) = OPEN.get_or_init(Default::default).lock() { m.remove(&name); }
        let _ = fs::remove_dir_all(root.join("db").join(&name));
        return Ok("database dihapus".into());
    }
    serve(root)?;
    Ok(format!("host: 127.0.0.1\nport: 3306\ndatabase: {name}\nuser: {name}\npassword: {password}"))
}
