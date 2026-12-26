//! Terapkan bagian `config.files` egg sebelum server dinyalakan.
use crate::files::safe;
use serde_json::Value;
use std::{collections::BTreeMap, fs, path::Path};

fn fill(mut s: String, env: &BTreeMap<String, String>) -> String {
    let get = |k: &str| env.get(k).cloned().unwrap_or_default();
    s = s.replace("{{server.build.default.port}}", &get("SERVER_PORT"))
        .replace("{{server.build.default.ip}}", "0.0.0.0")
        .replace("{{server.build.memory}}", &get("SERVER_MEMORY"));
    for (k, v) in env {
        for p in ["server.build.env.", "env.", "server.environment."] { s = s.replace(&format!("{{{{{p}{k}}}}}"), v); }
    }
    s
}
/// Kembalikan daftar peringatan untuk ditampilkan di konsol.
pub fn apply(data: &Path, files: &str, env: &BTreeMap<String, String>) -> Vec<String> {
    let mut warn = vec![];
    let Ok(Value::Object(all)) = serde_json::from_str::<Value>(files) else { return warn };
    for (name, spec) in all {
        let parser = spec["parser"].as_str().unwrap_or("");
        let Some(find) = spec["find"].as_object() else { continue };
        let Ok(path) = safe(data, &name) else { warn.push(format!("lewati {name}")); continue };
        let Ok(text) = fs::read_to_string(&path) else { warn.push(format!("{name} belum ada")); continue };
        let pairs = find.iter().filter_map(|(k, v)| match v {
            Value::String(s) => Some((k, fill(s.clone(), env))),
            Value::Number(_) | Value::Bool(_) => Some((k, v.to_string())),
            _ => None,
        });
        let out = match parser {
            "properties" | "ini" | "file" => {
                let mut lines: Vec<String> = text.lines().map(String::from).collect();
                for (k, v) in pairs {
                    // ini memakai "seksi.kunci"
                    let key = if parser == "ini" { k.rsplit('.').next().unwrap_or(k) } else { k };
                    let new = if parser == "file" { v } else { format!("{key}={v}") };
                    let hit = lines.iter_mut().find(|l| if parser == "file" { l.starts_with(key) } else { l.split_once('=').is_some_and(|x| x.0.trim() == key) });
                    match hit { Some(l) => *l = new, None if parser == "properties" => lines.push(new), None => warn.push(format!("{name}: {k} tidak ditemukan")) }
                }
                lines.join("\n") + "\n"
            }
            "json" | "yaml" | "yml" => {
                let yaml = parser != "json";
                let parsed = if yaml { serde_yaml::from_str::<Value>(&text).ok() } else { serde_json::from_str(&text).ok() };
                let Some(mut doc) = parsed else { warn.push(format!("{name}: isi rusak")); continue };
                for (k, v) in pairs {
                    match doc.pointer_mut(&format!("/{}", k.replace('.', "/"))) {
                        Some(slot) => *slot = match (&*slot, serde_json::from_str(&v)) { (Value::String(_), _) | (_, Err(_)) => Value::String(v), (_, Ok(x)) => x },
                        None => warn.push(format!("{name}: {k} tidak ditemukan")),
                    }
                }
                (if yaml { serde_yaml::to_string(&doc).ok() } else { serde_json::to_string_pretty(&doc).ok() }).unwrap_or(text)
            }
            other => { warn.push(format!("{name}: parser {other} belum didukung, edit manual")); continue }
        };
        if fs::write(path, out).is_err() { warn.push(format!("{name}: gagal ditulis")); }
    }
    warn
}
#[cfg(test)]
mod tests {
    #[test]
    fn port_diisi() {
        let d = std::env::temp_dir().join(format!("pc{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("server.properties"), "server-port=1\n").unwrap();
        let env = [("SERVER_PORT".to_string(), "25570".to_string())].into();
        super::apply(&d, r#"{"server.properties":{"parser":"properties","find":{"server-port":"{{server.build.default.port}}"}}}"#, &env);
        assert_eq!(std::fs::read_to_string(d.join("server.properties")).unwrap(), "server-port=25570\n");
        std::fs::remove_dir_all(d).unwrap();
    }
}
