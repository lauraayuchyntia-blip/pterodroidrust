use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{broadcast, Mutex};

const MAX_LOG_LINES: usize = 200; // Strict RAM cap per server console

#[derive(Debug, Clone, Serialize)]
pub struct RuntimeMetrics {
    pub status: String,
    pub pid: Option<u32>,
    pub ram_kb: u64,
    pub uptime_sec: i64,
}

pub struct ServerHandle {
    pub child: Option<Child>,
    pub stdin: Option<ChildStdin>,
    pub logs: VecDeque<String>,
    pub tx: broadcast::Sender<String>,
    pub status: String,
    pub started_at: Option<chrono::DateTime<chrono::Utc>>,
    pub stop_cmd: String,
}

#[derive(Clone)]
pub struct ProcessManager {
    pub data_dir: PathBuf,
    pub procs: Arc<Mutex<HashMap<String, ServerHandle>>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct StartSpec {
    pub id: String,
    pub runtime: String, // "native" | "proot"
    pub rootfs_name: String,
    pub startup_cmd: String,
    pub stop_cmd: String,
    pub env_json: String,
    pub port: i64,
    pub ram_limit_mb: i64,
}

pub fn detect_proot() -> bool {
    std::process::Command::new("which")
        .arg("proot")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

pub fn read_self_rss_kb() -> u64 {
    read_pid_rss_kb(std::process::id())
}

pub fn read_pid_rss_kb(pid: u32) -> u64 {
    let status_path = format!("/proc/{}/status", pid);
    if let Ok(text) = std::fs::read_to_string(status_path) {
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("VmRSS:") {
                if let Some(num) = rest.split_whitespace().next() {
                    if let Ok(kb) = num.parse::<u64>() {
                        return kb;
                    }
                }
            }
        }
    }
    0
}

pub fn read_android_meminfo() -> (u64, u64) {
    let mut total_kb = 0u64;
    let mut avail_kb = 0u64;
    if let Ok(text) = std::fs::read_to_string("/proc/meminfo") {
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("MemTotal:") {
                total_kb = rest
                    .split_whitespace()
                    .next()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
            } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
                avail_kb = rest
                    .split_whitespace()
                    .next()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
            }
        }
    }
    (total_kb, avail_kb)
}

pub fn list_rootfs(data_dir: &Path) -> Vec<String> {
    let root = data_dir.join("rootfs");
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(root) {
        for e in rd.flatten() {
            if e.path().is_dir() {
                if let Some(name) = e.file_name().to_str() {
                    out.push(name.to_string());
                }
            }
        }
    }
    out.sort();
    out
}

impl ProcessManager {
    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            data_dir,
            procs: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn server_dir(&self, server_id: &str) -> PathBuf {
        self.data_dir.join("servers").join(server_id)
    }

    pub async fn metrics(&self, server_id: &str) -> RuntimeMetrics {
        let mut map = self.procs.lock().await;
        if let Some(h) = map.get_mut(server_id) {
            if let Some(child) = h.child.as_mut() {
                if let Ok(Some(code)) = child.try_wait() {
                    h.status = "offline".into();
                    h.child = None;
                    h.stdin = None;
                    let msg = format!("[PteroDroid] Proses berhenti ({})", code);
                    Self::push_log(&mut h.logs, &h.tx, msg);
                }
            }
            let pid = h.child.as_ref().and_then(|c| c.id());
            let ram_kb = pid.map(read_pid_rss_kb).unwrap_or(0);
            let uptime_sec = if h.status == "online" {
                h.started_at
                    .map(|t| (chrono::Utc::now() - t).num_seconds().max(0))
                    .unwrap_or(0)
            } else {
                0
            };
            return RuntimeMetrics {
                status: h.status.clone(),
                pid,
                ram_kb,
                uptime_sec,
            };
        }
        RuntimeMetrics {
            status: "offline".into(),
            pid: None,
            ram_kb: 0,
            uptime_sec: 0,
        }
    }

    fn push_log(logs: &mut VecDeque<String>, tx: &broadcast::Sender<String>, line: String) {
        if logs.len() >= MAX_LOG_LINES {
            logs.pop_front();
        }
        logs.push_back(line.clone());
        let _ = tx.send(line);
    }

    pub async fn subscribe(&self, server_id: &str) -> (Vec<String>, broadcast::Receiver<String>) {
        let mut map = self.procs.lock().await;
        let entry = map.entry(server_id.to_string()).or_insert_with(|| {
            let (tx, _) = broadcast::channel(64);
            ServerHandle {
                child: None,
                stdin: None,
                logs: VecDeque::with_capacity(MAX_LOG_LINES),
                tx,
                status: "offline".into(),
                started_at: None,
                stop_cmd: "SIGINT".into(),
            }
        });
        (entry.logs.iter().cloned().collect(), entry.tx.subscribe())
    }

    pub async fn clear_logs(&self, server_id: &str) {
        let mut map = self.procs.lock().await;
        if let Some(h) = map.get_mut(server_id) {
            h.logs.clear();
        }
    }

    pub async fn start(&self, spec: StartSpec) -> Result<(), String> {
        let work_dir = self.server_dir(&spec.id);
        std::fs::create_dir_all(&work_dir).map_err(|e| e.to_string())?;

        // Check already running
        {
            let mut map = self.procs.lock().await;
            if let Some(h) = map.get_mut(&spec.id) {
                if let Some(child) = h.child.as_mut() {
                    if let Ok(None) = child.try_wait() {
                        return Err("Server sudah berjalan".into());
                    }
                }
            }
        }

        let cmd_str = spec
            .startup_cmd
            .replace("{PORT}", &spec.port.to_string())
            .replace("{RAM}", &spec.ram_limit_mb.to_string());

        let mut command = if spec.runtime == "proot" {
            let rootfs_dir = self.data_dir.join("rootfs").join(&spec.rootfs_name);
            if !spec.rootfs_name.is_empty() && rootfs_dir.is_dir() && detect_proot() {
                let mut c = Command::new("proot");
                c.arg("--link2symlink")
                    .arg("-0")
                    .arg("-r")
                    .arg(&rootfs_dir)
                    .arg("-b")
                    .arg("/dev")
                    .arg("-b")
                    .arg("/proc")
                    .arg("-b")
                    .arg(format!("{}:/server", work_dir.display()))
                    .arg("-w")
                    .arg("/server")
                    .arg("/bin/sh")
                    .arg("-c")
                    .arg(&cmd_str);
                c
            } else {
                // Graceful fallback to native shell if PRoot/rootfs not yet installed
                let mut c = Command::new("sh");
                c.arg("-c").arg(&cmd_str).current_dir(&work_dir);
                c
            }
        } else {
            let mut c = Command::new("sh");
            c.arg("-c").arg(&cmd_str).current_dir(&work_dir);
            c
        };

        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env("SERVER_PORT", spec.port.to_string())
            .env("SERVER_RAM_MB", spec.ram_limit_mb.to_string())
            .env("TERM", "xterm");

        if let Ok(env_map) = serde_json::from_str::<HashMap<String, String>>(&spec.env_json) {
            for (k, v) in env_map {
                command.env(k, v);
            }
        }

        let mut child = command
            .spawn()
            .map_err(|e| format!("Gagal menjalankan command: {}", e))?;

        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let stdin = child.stdin.take();

        let tx = {
            let mut map = self.procs.lock().await;
            let entry = map.entry(spec.id.clone()).or_insert_with(|| {
                let (tx, _) = broadcast::channel(64);
                ServerHandle {
                    child: None,
                    stdin: None,
                    logs: VecDeque::with_capacity(MAX_LOG_LINES),
                    tx,
                    status: "offline".into(),
                    started_at: None,
                    stop_cmd: spec.stop_cmd.clone(),
                }
            });
            entry.child = Some(child);
            entry.stdin = stdin;
            entry.status = "online".into();
            entry.started_at = Some(chrono::Utc::now());
            entry.stop_cmd = spec.stop_cmd.clone();
            Self::push_log(
                &mut entry.logs,
                &entry.tx,
                format!("[PteroDroid] Memulai ({}) -> {}", spec.runtime, cmd_str),
            );
            entry.tx.clone()
        };

        if let Some(out) = stdout {
            let procs = self.procs.clone();
            let sid = spec.id.clone();
            let tx_c = tx.clone();
            tokio::spawn(async move {
                let mut reader = BufReader::new(out).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    let mut map = procs.lock().await;
                    if let Some(h) = map.get_mut(&sid) {
                        Self::push_log(&mut h.logs, &tx_c, line);
                    }
                }
            });
        }

        if let Some(err) = stderr {
            let procs = self.procs.clone();
            let sid = spec.id.clone();
            let tx_c = tx.clone();
            tokio::spawn(async move {
                let mut reader = BufReader::new(err).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    let mut map = procs.lock().await;
                    if let Some(h) = map.get_mut(&sid) {
                        Self::push_log(&mut h.logs, &tx_c, format!("[stderr] {}", line));
                    }
                }
            });
        }

        Ok(())
    }

    pub async fn send_input(&self, server_id: &str, cmd: &str) -> Result<(), String> {
        let mut map = self.procs.lock().await;
        let h = map
            .get_mut(server_id)
            .ok_or_else(|| "Server tidak aktif".to_string())?;
        if let Some(stdin) = h.stdin.as_mut() {
            stdin
                .write_all(format!("{}\n", cmd).as_bytes())
                .await
                .map_err(|e| e.to_string())?;
            let _ = stdin.flush().await;
            Self::push_log(&mut h.logs, &h.tx, format!("> {}", cmd));
            Ok(())
        } else {
            Err("Stdin server tidak tersedia".into())
        }
    }

    pub async fn stop(&self, server_id: &str, force: bool) -> Result<(), String> {
        let mut map = self.procs.lock().await;
        if let Some(h) = map.get_mut(server_id) {
            if !force && h.stop_cmd != "SIGINT" {
                if let Some(stdin) = h.stdin.as_mut() {
                    let _ = stdin
                        .write_all(format!("{}\n", h.stop_cmd).as_bytes())
                        .await;
                    let _ = stdin.flush().await;
                }
            }
            if let Some(child) = h.child.as_mut() {
                if force {
                    let _ = child.kill().await;
                } else {
                    let _ = child.start_kill();
                }
            }
            h.child = None;
            h.stdin = None;
            h.status = "offline".into();
            h.started_at = None;
            Self::push_log(
                &mut h.logs,
                &h.tx,
                if force {
                    "[PteroDroid] Server dimatikan paksa (kill).".into()
                } else {
                    "[PteroDroid] Server dihentikan.".into()
                },
            );
        }
        Ok(())
    }

    pub async fn stop_all(&self) {
        let ids: Vec<String> = {
            let map = self.procs.lock().await;
            map.keys().cloned().collect()
        };
        for id in ids {
            let _ = self.stop(&id, true).await;
        }
    }
}
