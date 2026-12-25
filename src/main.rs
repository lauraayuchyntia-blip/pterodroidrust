mod api;
mod auth;
mod db;
mod runner;

use api::AppState;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::Mutex;

#[derive(Debug, Clone)]
pub struct CliConfig {
    pub host: String,
    pub port: u16,
    pub data_dir: PathBuf,
    pub workers: usize,
    pub low_ram: bool,
}

impl Default for CliConfig {
    fn default() -> Self {
        let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
        Self {
            host: "0.0.0.0".into(),
            port: 8080,
            data_dir: PathBuf::from(home).join(".pterodroid"),
            workers: 2,
            low_ram: true,
        }
    }
}

fn parse_args() -> CliConfig {
    let mut cfg = CliConfig::default();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--host" => {
                if let Some(v) = args.next() {
                    cfg.host = v;
                }
            }
            "--port" => {
                if let Some(v) = args.next() {
                    if let Ok(p) = v.parse() {
                        cfg.port = p;
                    }
                }
            }
            "--data-dir" => {
                if let Some(v) = args.next() {
                    cfg.data_dir = PathBuf::from(v);
                }
            }
            "--workers" => {
                if let Some(v) = args.next() {
                    if let Ok(w) = v.parse::<usize>() {
                        cfg.workers = w.clamp(1, 4);
                    }
                }
            }
            "--low-ram" => cfg.low_ram = true,
            "--normal-ram" => cfg.low_ram = false,
            "--help" | "-h" => {
                println!(
                    "PteroDroid v{}\n\
                     Panel Pterodactyl full-Rust (no-root PRoot/Native) untuk Android 10 Termux\n\n\
                     Usage: pterodroid [OPTIONS]\n\
                       --host <ADDR>       Bind address (default: 0.0.0.0)\n\
                       --port <PORT>       HTTP port (default: 8080)\n\
                       --data-dir <DIR>    Data & servers directory (default: ~/.pterodroid)\n\
                       --workers <1..4>    Tokio worker threads (default: 1 in low-ram)\n\
                       --low-ram           Aktifkan mode hemat RAM <=32MB (default)\n\
                       --normal-ram        Nonaktifkan pembatasan worker ketat",
                    env!("CARGO_PKG_VERSION")
                );
                std::process::exit(0);
            }
            _ => {}
        }
    }
    if cfg.low_ram && cfg.workers > 1 {
        cfg.workers = 1;
    }
    cfg
}

fn main() {
    let cfg = parse_args();
    std::fs::create_dir_all(&cfg.data_dir).expect("gagal membuat data-dir");
    std::fs::create_dir_all(cfg.data_dir.join("servers")).ok();
    std::fs::create_dir_all(cfg.data_dir.join("rootfs")).ok();

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(cfg.workers)
        .thread_stack_size(1024 * 1024)
        .enable_all()
        .build()
        .expect("gagal memulai tokio runtime");

    rt.block_on(async move {
        let db_path = cfg.data_dir.join("pterodroid.db");
        let conn = db::init_db(&db_path, cfg.low_ram).expect("gagal inisialisasi SQLite");
        let has_proot = runner::detect_proot();

        let state = Arc::new(AppState {
            db: Mutex::new(conn),
            runner: runner::ProcessManager::new(cfg.data_dir.clone()),
            data_dir: cfg.data_dir.clone(),
            low_ram: cfg.low_ram,
            port: cfg.port,
            has_proot,
            started_at: chrono::Utc::now(),
        });

        let app = api::build_router(state.clone());
        let addr: SocketAddr = format!("{}:{}", cfg.host, cfg.port)
            .parse()
            .expect("host/port tidak valid");

        println!("================================================");
        println!(" PteroDroid Panel v{} (Rust No-Root)", env!("CARGO_PKG_VERSION"));
        println!(" Browser URL : http://127.0.0.1:{}", cfg.port);
        println!(" Data Dir    : {}", cfg.data_dir.display());
        println!(" Mode RAM    : {} (workers={})", if cfg.low_ram { "HEMAT <=32MB" } else { "NORMAL" }, cfg.workers);
        println!(" PRoot       : {}", if has_proot { "TERSEDIA" } else { "TIDAK ADA (mode Native aktif)" });
        println!("================================================");

        let listener = tokio::net::TcpListener::bind(addr)
            .await
            .expect("gagal bind port");

        axum::serve(listener, app)
            .with_graceful_shutdown(shutdown_signal(state))
            .await
            .expect("server error");
    });
}

async fn shutdown_signal(state: Arc<AppState>) {
    let _ = tokio::signal::ctrl_c().await;
    println!("\n[PteroDroid] Menghentikan semua server aktif...");
    state.runner.stop_all().await;
    println!("[PteroDroid] Selesai.");
}
