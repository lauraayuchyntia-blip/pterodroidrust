//! Batas CPU tanpa cgroup: jeda grup proses (SIGSTOP/SIGCONT) kalau melewati jatah.
use std::{fs, thread, time::Duration};

pub fn ticks(group: u32) -> u64 {
    fs::read_dir("/proc").into_iter().flatten().flatten().filter_map(|e| {
        let stat = fs::read_to_string(e.path().join("stat")).ok()?;
        let f: Vec<&str> = stat.rsplit_once(") ")?.1.split(' ').collect();
        if f.get(2)?.parse::<u32>().ok()? != group { return None; }
        Some(f.get(11)?.parse::<u64>().ok()? + f.get(12)?.parse::<u64>().ok()?)
    }).sum()
}
/// `percent`: 100 = satu core penuh. Selesai sendiri saat grup proses mati.
pub fn limit(group: u32, percent: u64) {
    thread::spawn(move || {
        let g = -(group as i32);
        let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as f64;
        let (window, mut last, mut debt) = (0.2f64, ticks(group), 0.0f64);
        while unsafe { libc::kill(g, 0) } == 0 {
            thread::sleep(Duration::from_secs_f64(window));
            let now = ticks(group);
            debt += now.saturating_sub(last) as f64 / hz - window * percent as f64 / 100.0;
            last = now;
            debt = debt.max(0.0);
            if debt > 0.0 {
                let pause = (debt * 100.0 / percent as f64).min(2.0);
                unsafe { libc::kill(g, libc::SIGSTOP); }
                thread::sleep(Duration::from_secs_f64(pause));
                unsafe { libc::kill(g, libc::SIGCONT); }
                debt = (debt - pause * percent as f64 / 100.0).max(0.0);
            }
        }
    });
}
#[cfg(test)]
mod tests {
    use std::{os::unix::process::CommandExt, process::Command, thread, time::Duration};
    #[test]
    fn membatasi() {
        let mut c = Command::new("sh").args(["-c", "while :; do :; done"]).process_group(0).spawn().unwrap();
        super::limit(c.id(), 20);
        thread::sleep(Duration::from_secs(5));
        let used = super::ticks(c.id()) as f64 / unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as f64;
        unsafe { libc::kill(-(c.id() as i32), libc::SIGKILL); }
        c.wait().unwrap();
        println!("CPU terpakai {used:.2}s dari 5s (batas 20%)");
        assert!(used < 2.0);
    }
}
