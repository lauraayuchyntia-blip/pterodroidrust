use std::os::unix::process::CommandExt;
use ptero_core::{mail, auth, conf, files::{self, safe}, oci::{self, R}, proot, Egg};
use serde_json::{json, Value};
use std::{collections::{BTreeMap, HashMap}, fs, io::{BufRead, BufReader, Read, Write}, path::{Path, PathBuf},
    process::{Child, Stdio}, sync::{Arc, Mutex}, thread, time::Duration};

type Log = Arc<Mutex<Vec<String>>>;
#[derive(Default)]
struct Srv { child: Option<Child>, log: Log, busy: Arc<Mutex<()>>, wanted: bool, ready: bool, crashes: Vec<std::time::Instant>, ticks: u64, hist: Vec<(u64, u64)>, ran: HashMap<usize, std::time::Instant> }
type App = Arc<Mutex<HashMap<String, Srv>>>;

fn push(log: &Log, s: String) {
    let mut l = log.lock().unwrap();
    l.push(s);
    if l.len() > 500 { l.remove(0); }
}
fn pipe(r: impl Read + Send + 'static, log: Log) {
    thread::spawn(move || for line in BufReader::new(r).split(b'\n').map_while(Result::ok) {
        push(&log, String::from_utf8_lossy(&line).into_owned());
    });
}
fn spawn(mut c: std::process::Command, root: &Path, log: &Log) -> R<Child> {
    let tmp = root.join("tmp");
    fs::create_dir_all(&tmp)?;
    for k in ["LD_LIBRARY_PATH", "PROOT_LOADER", "PROOT_LOADER_32"] {
        if let Ok(v) = std::env::var(k) { c.env(k, v); }
    }
    let mut ch = c.env("PROOT_TMP_DIR", tmp).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).process_group(0).spawn()?;
    pipe(ch.stdout.take().unwrap(), log.clone());
    pipe(ch.stderr.take().unwrap(), log.clone());
    Ok(ch)
}
struct Cfg { root: PathBuf, proot: PathBuf }

fn meta(cfg: &Cfg, id: &str) -> R<(Value, Egg, BTreeMap<String, String>)> {
    let m: Value = serde_json::from_slice(&fs::read(cfg.root.join(id).join("server.json"))?)?;
    let egg = Egg::parse(m["egg"].as_str().ok_or("egg")?)?;
    let vars = serde_json::from_value(m["vars"].clone()).unwrap_or_default();
    let env = egg.env(&vars, m["memory"].as_u64().unwrap_or(512) as u32, m["port"].as_u64().unwrap_or(25565) as u16);
    let mut env = env;
    for (i, p) in m["ports"].as_array().into_iter().flatten().filter_map(Value::as_u64).enumerate() {
        env.insert(format!("SERVER_PORT_{}", i + 2), p.to_string());
    }
    Ok((m, egg, env))
}
fn start(cfg: &Cfg, app: &App, id: &str) -> R<()> {
    if cfg.root.join(id).join("suspended").exists() { return Err("server disuspend".into()); }
    let (m, egg, mut env) = meta(cfg, id)?;
    // mount: folder bersama di <root>/mounts/<nama>, muncul di /home/container/<nama>
    let mut mounts = vec![];
    for n in m["mounts"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        if n.is_empty() || !n.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') { return Err("nama mount hanya huruf, angka, -".into()); }
        let host = cfg.root.join("mounts").join(n);
        fs::create_dir_all(&host)?;
        mounts.push(format!("{}:/home/container/{n}", host.display()));
    }
    let dir = cfg.root.join(id);
    let cmd = egg.startup_command(&env);
    env.insert("STARTUP".into(), cmd.clone());
    let mut a = app.lock().unwrap();
    let s = a.entry(id.into()).or_default();
    let _idle = s.busy.try_lock().map_err(|_| "masih instalasi")?;
    if s.child.as_mut().is_some_and(|c| c.try_wait().ok().flatten().is_none()) { return Err("sudah jalan".into()); }
    for w in conf::apply(&dir.join("data"), egg.config.files.as_deref().unwrap_or(""), &env) { push(&s.log, w); }
    let mut c = proot(&cfg.proot, &dir.join("run"), &dir.join("data"), "/home/container", &env, &cmd, &mounts);
    c.current_dir(&dir);
    s.log.lock().unwrap().clear();
    s.child = Some(spawn(c, &cfg.root, &s.log)?);
    s.wanted = true;
    if let (Some(p @ 1..), Some(c)) = (m["cpu"].as_u64(), s.child.as_ref()) { ptero_core::cpu::limit(c.id(), p); }
    s.ready = false;
    Ok(())
}
fn send(app: &App, id: &str, line: &str) -> R<()> {
    let mut a = app.lock().unwrap();
    let c = a.get_mut(id).and_then(|s| s.child.as_mut()).ok_or("server belum jalan")?;
    writeln!(c.stdin.as_mut().ok_or("stdin")?, "{line}")?;
    Ok(())
}
fn stop(cfg: &Cfg, app: &App, id: &str) -> R<()> {
    let stop = meta(cfg, id)?.1.config.stop.unwrap_or_default();
    if let Some(s) = app.lock().unwrap().get_mut(id) {
        s.wanted = false;
        if let Some(c) = s.child.as_mut() {
            if c.try_wait()?.is_none() && (stop.is_empty() || stop.starts_with('^')) { signal(c.id(), libc::SIGINT); }
        }
    }
    if !stop.is_empty() && !stop.starts_with('^') { let _ = send(app, id, &stop); }
    for i in 0..60 {
        if let Some(c) = app.lock().unwrap().get_mut(id).and_then(|s| s.child.as_mut()) {
            if c.try_wait()?.is_some() { return Ok(()); }
            if i == 59 { signal(c.id(), libc::SIGKILL); c.wait()?; return Ok(()); }
        } else { return Ok(()); }
        thread::sleep(Duration::from_millis(500));
    }
    Ok(())
}
fn signal(pid: u32, sig: i32) {
    // negatif = seluruh grup proses milik server
    unsafe { libc::kill(-(pid as i32), sig); }
}
/// Total RAM (MB) semua proses dalam grup server.
fn ram_mb(group: u32) -> u64 {
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as u64;
    fs::read_dir("/proc").into_iter().flatten().flatten().filter_map(|e| {
        let stat = fs::read_to_string(e.path().join("stat")).ok()?;
        if stat.rsplit_once(") ")?.1.split(' ').nth(2)?.parse::<u32>().ok()? != group { return None; }
        fs::read_to_string(e.path().join("statm")).ok()?.split(' ').nth(1)?.parse::<u64>().ok()
    }).sum::<u64>() * page / 1_048_576
}
/// Total waktu CPU (tick) proses dalam grup.
fn cpu_ticks(group: u32) -> u64 {
    fs::read_dir("/proc").into_iter().flatten().flatten().filter_map(|e| {
        let stat = fs::read_to_string(e.path().join("stat")).ok()?;
        let f: Vec<&str> = stat.rsplit_once(") ")?.1.split(' ').collect();
        if f.get(2)?.parse::<u32>().ok()? != group { return None; }
        Some(f.get(11)?.parse::<u64>().ok()? + f.get(12)?.parse::<u64>().ok()?)
    }).sum()
}
fn schedules(cfg: &Arc<Cfg>, app: &App, id: &str) {
    let list: Vec<Value> = fs::read(cfg.root.join(id).join("schedules.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    for (i, task) in list.iter().enumerate() {
        let every = task["every_minutes"].as_u64().unwrap_or(0).saturating_mul(60);
        if every == 0 { continue; }
        let due = {
            let mut a = app.lock().unwrap();
            let last = a.entry(id.into()).or_default().ran.entry(i).or_insert_with(std::time::Instant::now);
            let due = last.elapsed().as_secs() >= every;
            if due { *last = std::time::Instant::now(); }
            due
        };
        if !due { continue; }
        let action = match task["action"].as_str().unwrap_or("") { "command" => "input", x @ ("start" | "stop" | "restart" | "backup") => x, _ => continue };
        let (cfg, app, q) = (cfg.clone(), app.clone(), json!({"cmd": action, "id": id, "arg": task["arg"]}));
        thread::spawn(move || if let Err(e) = api(&cfg, &app, q) { eprintln!("jadwal: {e}") });
    }
}
/// Tandai siap, tegakkan batas RAM (opsional), dan nyalakan ulang jika crash.
fn monitor(cfg: Arc<Cfg>, app: App) {
    loop {
        thread::sleep(Duration::from_secs(3));
        let ids: Vec<String> = fs::read_dir(&cfg.root).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        for id in ids {
            let Ok((m, egg, _)) = meta(&cfg, &id) else { continue };
            schedules(&cfg, &app, &id);
            let mut again = false;
            if let Some(s) = app.lock().unwrap().get_mut(&id) {
                let Some(c) = s.child.as_mut() else { continue };
                match c.try_wait() {
                    Ok(None) => {
                        let now = cpu_ticks(c.id());
                        let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as u64;
                        let cpu = if s.ticks == 0 { 0 } else { now.saturating_sub(s.ticks) * 100 / hz / 3 };
                        s.ticks = now;
                        s.hist.push((cpu, ram_mb(c.id())));
                        if s.hist.len() > 60 { s.hist.remove(0); }
                        let text = s.log.lock().unwrap().join("\n");
                        s.ready |= egg.done_markers().iter().any(|d| text.contains(d.as_str()));
                        let max = m["memory"].as_u64().unwrap_or(512);
                        if m["limit"] == true && ram_mb(c.id()) > max + max / 4 {
                            push(&s.log, "Melebihi batas RAM, dimatikan".into());
                            signal(c.id(), libc::SIGKILL);
                        }
                    }
                    Ok(Some(st)) if s.wanted && !st.success() => {
                        s.wanted = false;
                        mail::notify(&cfg.root, format!("Server {id} crash"));
                        s.crashes.retain(|t| t.elapsed().as_secs() < 600);
                        if s.crashes.len() < 3 { s.crashes.push(std::time::Instant::now()); again = true; }
                        else { push(&s.log, "Crash berulang, tidak dinyalakan lagi".into()); }
                    }
                    _ => {}
                }
            }
            if again { if let Err(e) = start(&cfg, &app, &id) { eprintln!("restart {id}: {e}"); } }
        }
    }
}
fn install(cfg: &Cfg, id: &str, log: &Log) -> R<()> {
    let (m, egg, env) = meta(cfg, id)?;
    let dir = cfg.root.join(id);
    let image = m["image"].as_str().map(String::from).or_else(|| egg.image_list().into_iter().next()).ok_or("egg tanpa image")?;
    push(log, format!("Mengunduh {image}"));
    oci::pull(&image, &dir.join("run"))?;
    if let Some(i) = egg.scripts.as_ref().map(|s| &s.installation) {
        if let (Some(script), Some(img)) = (&i.script, &i.container) {
            push(log, format!("Menjalankan instalasi di {img}"));
            oci::pull(img, &dir.join("installer"))?;
            let file = safe(&dir.join("data"), ".install.sh")?;
            fs::write(&file, script.replace("\r\n", "\n"))?;
            let run = format!("{} /mnt/server/.install.sh", i.entrypoint.as_deref().unwrap_or("sh"));
            let st = spawn(proot(&cfg.proot, &dir.join("installer"), &dir.join("data"), "/mnt/server", &env, &run, &[]), &cfg.root, log)?.wait()?;
            if !st.success() { return Err("skrip instalasi gagal".into()); }
        }
    }
    push(log, "Instalasi selesai".into());
    Ok(())
}
fn api(cfg: &Arc<Cfg>, app: &App, q: Value) -> R<Value> {
    let cmd = q["cmd"].as_str().unwrap_or("");
    if cmd == "list" {
        let ids: Vec<String> = fs::read_dir(&cfg.root)?.flatten().filter(|e| e.path().join("server.json").exists())
            .map(|e| e.file_name().to_string_lossy().into()).collect();
        return Ok(json!(ids));
    }
    let id = q["id"].as_str().filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')).ok_or("id hanya huruf, angka, -")?.to_string();
    let dir = cfg.root.join(&id);
    let data = dir.join("data");
    let arg = q["arg"].as_str().unwrap_or("");
    Ok(match cmd {
        "create" => {
            Egg::parse(q["egg"].as_str().ok_or("egg kosong")?)?;
            if dir.exists() { return Err("id sudah dipakai".into()); }
            fs::create_dir_all(&data)?;
            fs::write(dir.join("server.json"), q.to_string())?;
            json!("dibuat")
        }
        "info" => { let (m, egg, _) = meta(cfg, &id)?; json!({"memory": m["memory"], "port": m["port"], "ports": m["ports"], "limit": m["limit"], "cpu": m["cpu"], "mounts": m["mounts"], "vars": m["vars"], "image": m["image"], "pilihan_image": egg.image_list()}) }
        "edit" => {
            let mut m = meta(cfg, &id)?.0;
            let new: Value = serde_json::from_str(q["text"].as_str().ok_or("kosong")?)?;
            for k in ["memory", "port", "ports", "limit", "vars", "image", "cpu", "mounts"] { if let Some(v) = new.get(k) { m[k] = v.clone(); } }
            fs::write(dir.join("server.json"), m.to_string())?;
            json!("disimpan, berlaku saat start berikutnya (ganti image: tekan pull)")
        }
        "status" => {
            let mut a = app.lock().unwrap();
            let s = a.entry(id.clone()).or_default();
            let pid = s.child.as_mut().and_then(|c| c.try_wait().ok()?.is_none().then(|| c.id()));
            let (ready, hist) = (s.ready, s.hist.clone());
            drop(a);
            json!({"state": match pid { Some(_) if ready => "ONLINE", Some(_) => "STARTING", None => "OFFLINE" }, "ram": pid.map(ram_mb), "hist": hist})
        }
        "pull" => {
            let (m, egg, _) = meta(cfg, &id)?;
            let image = m["image"].as_str().map(String::from).or_else(|| egg.image_list().into_iter().next()).ok_or("egg tanpa image")?;
            let (log, busy) = { let mut a = app.lock().unwrap(); let s = a.entry(id.clone()).or_default();
                if s.child.as_mut().is_some_and(|c| c.try_wait().ok().flatten().is_none()) { return Err("stop dulu".into()); }
                (s.log.clone(), s.busy.clone()) };
            thread::spawn(move || {
                let Ok(_g) = busy.try_lock() else { return };
                let _ = fs::remove_dir_all(dir.join("run"));
                match oci::pull(&image, &dir.join("run")) { Ok(()) => push(&log, "Image terpasang".into()), Err(e) => push(&log, format!("GAGAL: {e}")) }
            });
            json!("mengunduh image")
        }
        "install" => {
            let (log, busy) = { let mut a = app.lock().unwrap(); let s = a.entry(id.clone()).or_default();
                if s.child.as_mut().is_some_and(|c| c.try_wait().ok().flatten().is_none()) { return Err("stop dulu".into()); }
                (s.log.clone(), s.busy.clone()) };
            let cfg = cfg.clone();
            thread::spawn(move || {
                let Ok(_g) = busy.try_lock() else { return };
                match install(&cfg, &id, &log) {
                    Ok(()) => mail::notify(&cfg.root, format!("Instalasi {id} selesai")),
                    Err(e) => { push(&log, format!("GAGAL: {e}")); mail::notify(&cfg.root, format!("Instalasi {id} gagal: {e}")); }
                }
            });
            json!("instalasi dimulai")
        }
        "start" => { start(cfg, app, &id)?; json!("jalan") }
        "stop" => { stop(cfg, app, &id)?; json!("berhenti") }
        "restart" => { stop(cfg, app, &id)?; start(cfg, app, &id)?; json!("restart") }
        "input" => { send(app, &id, arg)?; json!("terkirim") }
        "log" => json!(app.lock().unwrap().get(&id).map(|s| s.log.lock().unwrap().join("\n")).unwrap_or_default()),
        "fs" => files::op(&data, q["op"].as_str().unwrap_or(""), arg, q["to"].as_str().unwrap_or(""), q["text"].as_str().unwrap_or(""))?,
        "delete" => { stop(cfg, app, &id)?; let gone = app.lock().unwrap().remove(&id); drop(gone); fs::remove_dir_all(&dir)?; json!("server dihapus") }
        "backup" => {
            let t = std::time::UNIX_EPOCH.elapsed()?.as_secs();
            let f = fs::File::create(dir.join(format!("backup-{t}.tar.gz")))?;
            let mut b = tar::Builder::new(flate2::write::GzEncoder::new(f, Default::default()));
            b.follow_symlinks(false);
            b.append_dir_all(".", &data)?;
            b.into_inner()?.finish()?;
            json!(format!("backup-{t}.tar.gz"))
        }
        "backups" => json!(fs::read_dir(&dir)?.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.starts_with("backup-")).collect::<Vec<_>>()),
        "restore" => {
            if !arg.starts_with("backup-") || arg.contains('/') { return Err("isi nama file backup".into()); }
            if app.lock().unwrap().get_mut(&id).and_then(|s| s.child.as_mut()).is_some_and(|c| c.try_wait().ok().flatten().is_none()) { return Err("stop dulu".into()); }
            // file yang ada ditimpa, file lain dibiarkan
            tar::Archive::new(flate2::read::GzDecoder::new(fs::File::open(dir.join(arg))?)).unpack(&data)?;
            json!("dipulihkan")
        }
        "schedules" => {
            if let Some(t) = q["text"].as_str().filter(|t| !t.trim().is_empty()) {
                let v: Vec<Value> = serde_json::from_str(t)?;
                fs::write(dir.join("schedules.json"), json!(v).to_string())?;
            }
            json!(fs::read_to_string(dir.join("schedules.json")).unwrap_or("[{\"every_minutes\":360,\"action\":\"restart\",\"arg\":\"\"}]".into()))
        }
        "export" => {
            stop(cfg, app, &id)?;
            let tmp = dir.join("export.tmp");
            let mut b = tar::Builder::new(flate2::write::GzEncoder::new(fs::File::create(&tmp)?, Default::default()));
            b.follow_symlinks(false);
            b.append_path_with_name(dir.join("server.json"), "server.json")?;
            b.append_dir_all("data", &data)?;
            b.into_inner()?.finish()?;
            fs::rename(tmp, data.join(format!("{id}.ptero.tar.gz")))?;
            json!("export jadi, unduh lewat file manager")
        }
        "import" => {
            let (from, path) = arg.split_once('/').ok_or("isi: idsumber/namafile")?;
            if !from.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') || from.is_empty() { return Err("id sumber salah".into()); }
            let file = fs::File::open(safe(&cfg.root.join(from).join("data"), path)?)?;
            if dir.exists() { return Err("id sudah dipakai".into()); }
            fs::create_dir_all(&data)?;
            let mut a = tar::Archive::new(flate2::read::GzDecoder::new(file));
            for e in a.entries()? {
                let mut e = e?;
                let t = e.header().entry_type();
                if t.is_file() || t.is_dir() { e.unpack_in(&dir)?; }
            }
            json!("diimpor, tekan install/pull untuk image")
        }
        "suspend" => {
            let f = dir.join("suspended");
            if f.exists() { fs::remove_file(f)?; json!("aktif lagi") } else { stop(cfg, app, &id)?; fs::write(f, "")?; json!("disuspend") }
        }
        _ => return Err("perintah tidak dikenal".into()),
    })
}
const PAGE: &str = r#"<meta name=viewport content="width=device-width"><style>body{font:15px sans-serif;background:#131a20;color:#dbe4ee;margin:10px}button,input,textarea{background:#22303c;color:inherit;border:1px solid #3b4b5a;border-radius:6px;padding:8px;margin:2px;max-width:100%}pre{background:#000;padding:8px;overflow:auto;max-height:45vh}</style><body>
<details><summary>Login</summary><input id=lu placeholder=user><input id=lp type=password placeholder=password><input id=lc placeholder="kode 2FA"><button id=lg>masuk</button></details>
<input id=id placeholder="id server"><br><input id=egg type=file> RAM <input id=mem value=1024 size=5> Port <input id=port value=25565 size=5><br>
<span id=b></span><br><input id=arg placeholder="perintah konsol / path file"><br><textarea id=text rows=5 cols=40></textarea><pre id=out></pre><b id=st></b><canvas id=g width=300 height=80 style="width:100%"></canvas><pre id=con></pre>
<script>const $=i=>document.getElementById(i);let token=location.hash.slice(1);
let call=async(cmd,x={})=>(await fetch('/api',{method:'POST',headers:{'X-Token':token},body:JSON.stringify({cmd,id:$('id').value,arg:$('arg').value,...x})})).json();
$('lg').onclick=async()=>{const r=await call('login',{arg:$('lu').value,text:$('lp').value,code:$('lc').value});if(r.ok){token=r.ok;location.hash=token}else alert(r.error)};
for(const c of 'list create install start stop restart input info edit pull delete backup backups restore schedules suspend useradd userdel users activity lan 2fa export import smtp testmail'.split(' ')){const n=document.createElement('button');n.textContent=c;
n.onclick=async()=>{let x={};if(c=='create')x={egg:await $('egg').files[0].text(),memory:+$('mem').value,port:+$('port').value,vars:JSON.parse($('text').value||'{}')};if(['edit','schedules','useradd','smtp'].includes(c))x={text:$('text').value};if(c=='delete'&&!confirm('Hapus server beserta semua filenya?'))return;
const r=await call(c,x);if(c=='info'&&r.ok)$('text').value=JSON.stringify(r.ok,null,1);if(c=='schedules'&&r.ok)$('text').value=r.ok;$('out').textContent=JSON.stringify(r)};$('b').append(n)}
setInterval(async()=>{if($('id').value){$('con').textContent=(await call('log')).ok||'';const s=(await call('status')).ok;if(!s)return;$('st').textContent=s.state+' | RAM '+(s.ram||0)+' MB | CPU '+(s.hist.at(-1)?.[0]||0)+'% (hijau CPU, biru RAM)';const g=$('g').getContext('2d');g.clearRect(0,0,300,80);for(const [k,col] of [[0,'#4ade80'],[1,'#60a5fa']]){const m=Math.max(100,...s.hist.map(p=>p[k]));g.strokeStyle=col;g.beginPath();s.hist.forEach((p,i)=>g.lineTo(i*5,78-p[k]/m*75));g.stroke()}}},2000)</script><hr><b>File</b> <span id=cwd>/</span><br><span id=fb></span><br><input id=up type=file><div id=ls></div><textarea id=ed rows=10 style="width:100%"></textarea>
<script>let cwd='',sel='';const full=n=>cwd?cwd+'/'+n:n,q=p=>'id='+encodeURIComponent($('id').value)+'&path='+encodeURIComponent(p);
const fsop=async(op,path,x={})=>{const r=await call('fs',{op,arg:path,...x});if(r.error)alert(r.error);return r.ok};
const show=async()=>{const l=await fsop('ls',cwd);if(!l)return;sel='';$('cwd').textContent='/'+cwd;$('ls').textContent='';
for(const f of l){const d=document.createElement('div');d.textContent=(f.dir?'📁 ':'📄 ')+f.name+(f.dir?'':' ('+f.size+' B)');d.style.padding='8px';
d.onclick=async()=>{if(f.dir&&sel==full(f.name)){cwd=sel;return show()}sel=full(f.name);for(const e of $('ls').children)e.style.outline='';d.style.outline='2px solid'};$('ls').append(d)}};
const btn=(t,fn)=>{const b=document.createElement('button');b.textContent=t;b.onclick=fn;$('fb').append(b)};
btn('muat',show);btn('naik',()=>{cwd=cwd.split('/').slice(0,-1).join('/');show()});
btn('edit',async()=>{const t=await fsop('read',sel);if(t!==undefined){$('ed').value=t;$('ed').dataset.f=sel}});
btn('simpan',async()=>{const f=$('ed').dataset.f;if(f)await fsop('write',f,{text:$('ed').value});show()});
for(const [t,op] of [['folder baru','mkdir'],['file baru','write']])btn(t,async()=>{const n=prompt('Nama');if(n)await fsop(op,full(n));show()});
for(const [t,op] of [['rename/pindah','mv'],['salin','cp']])btn(t,async()=>{const to=prompt('Tujuan (path dari folder utama)',sel);if(to)await fsop(op,sel,{to});show()});
btn('hapus',async()=>{if(sel&&confirm('Hapus '+sel+'?'))await fsop('rm',sel);show()});
for(const op of ['zip','unzip'])btn(op,async()=>{await fsop(op,sel);show()});
btn('unduh',()=>{if(sel)location.href='/down?'+q(sel)+'&t='+token});
$('up').onchange=async()=>{const f=$('up').files[0];if(!f)return;$('cwd').textContent='mengunggah...';
const r=await(await fetch('/up?'+q(full(f.name)),{method:'POST',headers:{'X-Token':token},body:f})).json();if(r.error)alert(r.error);$('up').value='';show()};</script>
<style>body{background:#33404d;margin:0;padding:10px}#nav{display:flex;gap:4px;overflow:auto;background:#1f2933;padding:8px;border-radius:8px}#nav button{white-space:nowrap}button{background:#0967d2;border:0}pre{border-radius:8px;font:12px monospace}</style>
<script>(()=>{const nav=document.createElement('div'),srv=document.createElement('div');nav.id=srv.id='nav';document.body.prepend(nav,srv);
const hr=document.querySelector('hr'),files=[];for(let n=hr;n&&n.tagName!='SCRIPT';n=n.nextElementSibling)files.push(n);
const tabs={Konsol:['st','g','con'].map($),File:files,Kelola:['egg','mem','port','text','out'].map($)};
const open=t=>{for(const k in tabs)for(const e of tabs[k])e.style.display=k==t?'':'none'};
for(const k in tabs){const b=document.createElement('button');b.textContent=k;b.onclick=()=>open(k);nav.append(b)}
const send=document.createElement('button');send.textContent='kirim';send.onclick=()=>{call('input');$('arg').value=''};$('arg').after(send);tabs.Konsol.push(send);
const load=async()=>{const l=(await call('list')).ok||[];srv.textContent='';for(const i of l){const b=document.createElement('button');b.textContent='🖥 '+i;b.onclick=()=>{$('id').value=i;open('Konsol')};srv.append(b)}};
load();setInterval(load,5000);open('Kelola')})()</script>"#;

/// Ambil parameter query dan decode %XX.
fn param(url: &str, key: &str) -> String {
    let raw = url.split_once('?').map_or("", |x| x.1).split('&').find_map(|kv| kv.strip_prefix(key)?.strip_prefix('=')).unwrap_or("").as_bytes();
    let (mut out, mut i) = (vec![], 0);
    while i < raw.len() {
        let hex = (raw[i] == b'%').then(|| raw.get(i + 1..i + 3)).flatten().and_then(|h| u8::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok());
        match hex { Some(b) => { out.push(b); i += 3 } None => { out.push(raw[i]); i += 1 } }
    }
    String::from_utf8_lossy(&out).into_owned()
}
fn data_path(cfg: &Cfg, url: &str) -> R<PathBuf> {
    let id = param(url, "id");
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') { return Err("id salah".into()); }
    safe(&cfg.root.join(id).join("data"), &param(url, "path"))
}

type Sessions = Arc<Mutex<HashMap<String, String>>>;
/// Cek login dan izin sebelum menjalankan perintah.
fn gate(cfg: &Arc<Cfg>, app: &App, sessions: &Sessions, who: Option<&str>, q: Value) -> R<Value> {
    let get = |k: &str| q[k].as_str().unwrap_or("").to_string();
    let (cmd, id, arg) = (get("cmd"), get("id"), get("arg"));
    if cmd == "login" {
        if !(auth::check(&cfg.root, &arg, &get("text")) && auth::check_code(&cfg.root, &arg, &get("code"))) { thread::sleep(Duration::from_secs(2)); return Err("login gagal".into()); }
        let t: String = auth::random()?.iter().map(|b| format!("{b:02x}")).collect();
        sessions.lock().unwrap().insert(t.clone(), arg);
        return Ok(json!(t));
    }
    let name = who.ok_or("login dulu")?;
    if cmd == "2fa" { return Ok(json!(format!("Masukkan kunci ini di aplikasi authenticator: {}", auth::enable_totp(&cfg.root, name)?))); }
    let users = auth::users(&cfg.root);
    let admin = name.is_empty() || users[name]["admin"] == true;
    let mine = |i: &str| admin || users[name]["servers"].as_array().is_some_and(|a| a.iter().any(|x| x == i));
    let sub = ["start", "stop", "restart", "input", "log", "status", "fs", "backup", "backups", "restore", "schedules"];
    if cmd != "list" && !(admin || sub.contains(&cmd.as_str()) && mine(&id)) { return Err("tidak punya izin".into()); }
    if !["list", "log", "status", "users", "activity"].contains(&cmd.as_str()) {
        let t = std::time::UNIX_EPOCH.elapsed()?.as_secs();
        let mut f = fs::OpenOptions::new().create(true).append(true).open(cfg.root.join("activity.log"))?;
        writeln!(f, "{}", json!([t, name, cmd, id]))?;
    }
    Ok(match cmd.as_str() {
        "smtp" => { let v: Value = serde_json::from_str(&get("text"))?; fs::write(cfg.root.join("smtp.json"), v.to_string())?; json!("smtp disimpan") }
        "testmail" => { mail::send(&cfg.root, "Tes panel", "Email dari panel berhasil.")?; json!("terkirim") }
        "useradd" => { let v: Value = serde_json::from_str(&get("text"))?; auth::set(&cfg.root, &arg, v["password"].as_str().unwrap_or(""), v["admin"] == true, &v["servers"])?; json!("user disimpan") }
        "userdel" => { let mut u = users.clone(); u.as_object_mut().and_then(|o| o.remove(&arg)).ok_or("user tidak ada")?; fs::write(cfg.root.join("users.json"), u.to_string())?; sessions.lock().unwrap().retain(|_, n| *n != arg); json!("dihapus") }
        "users" => json!(users.as_object().map(|o| o.iter().map(|(n, u)| json!([n, u["admin"], u["servers"]])).collect::<Vec<_>>())),
        "activity" => json!(fs::read_to_string(cfg.root.join("activity.log")).unwrap_or_default().lines().rev().take(50).collect::<Vec<_>>()),
        "lan" => { let f = cfg.root.join("lan"); if f.exists() { fs::remove_file(f)?; json!("LAN mati setelah aplikasi ditutup paksa lalu dibuka") } else { fs::write(f, "")?; json!("LAN aktif setelah aplikasi ditutup paksa lalu dibuka, port 8080") } }
        "list" => json!(api(cfg, app, q.clone())?.as_array().map(|a| a.iter().filter(|x| mine(x.as_str().unwrap_or(""))).collect::<Vec<_>>())),
        _ => api(cfg, app, q.clone())?,
    })
}

fn main() -> R<()> {
    let root = PathBuf::from(std::env::var("PTERO_ROOT").unwrap_or("servers".into()));
    fs::create_dir_all(&root)?;
    let cfg = Arc::new(Cfg { root: root.canonicalize()?, proot: std::env::var("PROOT").unwrap_or("proot".into()).into() });
    let mut raw = [0u8; 16];
    fs::File::open("/dev/urandom")?.read_exact(&mut raw)?;
    let token: String = raw.iter().map(|b| format!("{b:02x}")).collect();
    let http = tiny_http::Server::http(if cfg.root.join("lan").exists() { "0.0.0.0:8080" } else { "127.0.0.1:8080" })?;
    println!("Buka: http://127.0.0.1:8080/#{token}");
    let app = App::default();
    let sessions = Sessions::default();
    { let (cfg, app) = (cfg.clone(), app.clone()); thread::spawn(move || monitor(cfg, app)); }
    for mut r in http.incoming_requests() {
        let (cfg, app, token, sessions) = (cfg.clone(), app.clone(), token.clone(), sessions.clone());
        thread::spawn(move || {
            let header = |k: &str, v: &str| tiny_http::Header::from_bytes(k, v).unwrap();
            let url = r.url().to_string();
            let given = r.headers().iter().find(|h| h.field.equiv("X-Token")).map(|h| h.value.as_str().to_string()).unwrap_or_else(|| param(&url, "t"));
            // None = belum login; "" = pemilik (aplikasi)
            let who = if given == token { Some(String::new()) } else { sessions.lock().unwrap().get(&given).cloned() };
            let allowed = |id: &str| who.as_deref().is_some_and(|n| { let u = &auth::users(&cfg.root)[n]; n.is_empty() || u["admin"] == true || u["servers"].as_array().is_some_and(|a| a.iter().any(|x| x == id)) });
            if url.starts_with("/down?") {
                let file = if allowed(&param(&url, "id")) { data_path(&cfg, &url).and_then(|p| if p.is_file() { Ok(fs::File::open(p)?) } else { Err("bukan file (zip dulu)".into()) }) } else { Err("token salah".into()) };
                let _ = match file {
                    Ok(f) => r.respond(tiny_http::Response::from_file(f).with_header(header("Content-Type", "application/octet-stream")).with_header(header("Content-Disposition", "attachment"))),
                    Err(e) => r.respond(tiny_http::Response::from_string(e.to_string()).with_status_code(400)),
                };
                return;
            }
            if url.starts_with("/up?") {
                let res = (|| -> R<()> {
                    if !allowed(&param(&url, "id")) { return Err("token salah".into()); }
                    let dest = data_path(&cfg, &url)?;
                    let part = dest.with_extension(format!("part-{}", std::process::id()));
                    let mut f = fs::OpenOptions::new().write(true).create_new(true).open(&part)?;
                    let want = r.body_length();
                    let n = std::io::copy(r.as_reader(), &mut f);
                    if !matches!(&n, Ok(n) if want.map_or(true, |w| w as u64 == *n)) { let _ = fs::remove_file(&part); return Err("upload terputus".into()); }
                    fs::rename(part, dest)?;
                    Ok(())
                })();
                let out = match res { Ok(()) => json!({"ok": true}), Err(e) => json!({"error": e.to_string()}) };
                let _ = r.respond(tiny_http::Response::from_string(out.to_string()));
                return;
            }
            if url != "/api" {
                let _ = r.respond(tiny_http::Response::from_string(PAGE).with_header(header("Content-Type", "text/html; charset=utf-8")));
                return;
            }
            let mut body = String::new();
            let _ = r.as_reader().take(2_000_000).read_to_string(&mut body);
            let out = {
                match serde_json::from_str(&body).map_err(Into::into).and_then(|q| gate(&cfg, &app, &sessions, who.as_deref(), q)) {
                    Ok(v) => json!({"ok": v}),
                    Err(e) => json!({"error": e.to_string()}),
                }
            };
            let _ = r.respond(tiny_http::Response::from_string(out.to_string()));
        });
    }
    Ok(())
}
