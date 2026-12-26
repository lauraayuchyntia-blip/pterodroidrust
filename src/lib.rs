//! Inti panel: baca egg Pterodactyl dan susun perintah proot.
pub mod auth;
pub mod conf;
pub mod cpu;
pub mod db;
pub mod files;
pub mod mail;
pub mod oci;
use serde::Deserialize;
use serde_json::Value;
use std::{collections::BTreeMap, path::Path, process::Command};

#[derive(Deserialize)]
pub struct Egg {
    pub name: String,
    pub startup: String,
    pub image: Option<String>, // format lama
    #[serde(default)]
    pub images: Vec<String>,
    #[serde(default)]
    pub docker_images: BTreeMap<String, String>,
    #[serde(default)]
    pub config: Config,
    pub scripts: Option<Scripts>,
    #[serde(default)]
    pub variables: Vec<Variable>,
}

#[derive(Deserialize, Default)]
pub struct Config {
    pub startup: Option<String>, // JSON di dalam string
    pub stop: Option<String>,
    pub files: Option<String>,
}

#[derive(Deserialize)]
pub struct Scripts { pub installation: Install }

#[derive(Deserialize)]
pub struct Install {
    pub script: Option<String>,
    pub container: Option<String>,
    pub entrypoint: Option<String>,
}

#[derive(Deserialize)]
pub struct Variable {
    pub env_variable: String,
    #[serde(default)]
    pub default_value: Value,
    #[serde(default)]
    pub user_editable: bool,
}

impl Egg {
    pub fn parse(json: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(json)
    }

    /// Nilai default egg, ditimpa input pengguna (hanya yang boleh diubah), lalu nilai sistem.
    pub fn env(&self, user: &BTreeMap<String, String>, memory_mb: u32, port: u16) -> BTreeMap<String, String> {
        let mut env = BTreeMap::new();
        for v in &self.variables {
            let default = match &v.default_value {
                Value::String(s) => s.clone(),
                Value::Null => String::new(),
                other => other.to_string(),
            };
            let value = user.get(&v.env_variable).filter(|_| v.user_editable).cloned().unwrap_or(default);
            env.insert(v.env_variable.clone(), value);
        }
        env.insert("SERVER_MEMORY".into(), memory_mb.to_string());
        env.insert("SERVER_IP".into(), "0.0.0.0".into());
        env.insert("SERVER_PORT".into(), port.to_string());
        env
    }

    pub fn startup_command(&self, env: &BTreeMap<String, String>) -> String {
        env.iter().fold(self.startup.clone(), |cmd, (k, v)| cmd.replace(&format!("{{{{{k}}}}}"), v))
    }

    pub fn image_list(&self) -> Vec<String> {
        self.docker_images.values().chain(&self.images).chain(&self.image).cloned().collect()
    }

    /// Teks di konsol yang menandakan server sudah online.
    pub fn done_markers(&self) -> Vec<String> {
        let parsed: Option<Value> = self.config.startup.as_deref().and_then(|s| serde_json::from_str(s).ok());
        match parsed.as_ref().map(|v| &v["done"]) {
            Some(Value::String(s)) => vec![s.clone()],
            Some(Value::Array(a)) => a.iter().filter_map(|x| x.as_str().map(String::from)).collect(),
            _ => vec![],
        }
    }
}

/// Variabel ENV bawaan image (PATH Java, Node, dll.).
fn image_env(rootfs: &Path) -> Vec<String> {
    let v: Value = std::fs::read(rootfs.join(".image.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    v["config"]["Env"].as_array().into_iter().flatten().filter_map(|x| x.as_str()).filter(|x| x.contains('=')).map(String::from).collect()
}

/// Jalankan perintah di dalam rootfs memakai proot (tanpa root).
pub fn proot(proot_bin: &Path, rootfs: &Path, data: &Path, mount: &str,
             env: &BTreeMap<String, String>, script: &str, mounts: &[String]) -> Command {
    let mut c = Command::new(proot_bin);
    c.env_clear().args(["--kill-on-exit", "-0", "-r"]).arg(rootfs)
        .args(["-b", "/dev", "-b", "/proc", "-b", "/sys"])
        .arg("-b").arg(format!("{}:{mount}", data.display()))
        .args(mounts.iter().flat_map(|m| ["-b", m.as_str()]))
        .args(["-w", mount, "/usr/bin/env", "-i"])
        .arg("PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin")
        .arg(format!("HOME={mount}"))
        .args(image_env(rootfs))
        .args(env.iter().map(|(k, v)| format!("{k}={v}")))
        .args(["/bin/sh", "-c", script]);
    c
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn egg_dibaca_dan_startup_terisi() {
        let egg = Egg::parse(r#"{"name":"t","startup":"java -Xmx{{SERVER_MEMORY}}M -jar {{JAR}}",
          "config":{"startup":"{\"done\":\"Done\"}","stop":"stop"},
          "variables":[{"env_variable":"JAR","default_value":"server.jar","user_editable":true}]}"#).unwrap();
        let env = egg.env(&BTreeMap::new(), 1024, 25565);
        assert_eq!(egg.startup_command(&env), "java -Xmx1024M -jar server.jar");
        assert_eq!(egg.done_markers(), ["Done"]);
    }
}
