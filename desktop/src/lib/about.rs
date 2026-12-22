// aiwm panel: バーの左の端の ai のアイコンを押すと出る、このコンピュータについての小さな窓 (Mac の「この Mac について」)
use crate::panel::{self, ACCENT, DIM, Event, FG, Panel, japanese};
use std::fs;

/// 窓の app_id (aiwm がアイコンの下に置く)
pub const APP: &str = "aiwm";
const AI: &str = "\u{e001}";
const W: i32 = 320;
/// 行のはじまりと、1 行の高さ、名前と値の間の真ん中
const TOP: i32 = 148;
const ROW: i32 = 24;
const MID: i32 = 104;
const KEY_ESC: u16 = 1;

fn say(en: &'static str, ja: &'static str) -> &'static str {
    if japanese() { ja } else { en }
}

pub fn run() {
    let fixed = [(say("Chip", "チップ"), chip()), (say("Graphics", "グラフィックス"), graphics())];
    let rows = |fixed: &[(&'static str, Option<String>)]| -> Vec<(&'static str, String)> {
        let live = [(say("Memory", "メモリ"), memory()), (say("Disk", "ディスク"), disk()), (say("Uptime", "起動から"), uptime())];
        fixed.iter().cloned().chain(live).filter_map(|(k, v)| Some((k, v?))).collect()
    };
    let h = TOP + ROW * rows(&fixed).len() as i32 + 14;
    let mut p = Panel::open(APP, say("About this computer", "このコンピュータについて"), W, h).unwrap_or_else(|e| {
        eprintln!("aiwm: {}", e);
        std::process::exit(1)
    });
    while !p.closed {
        draw(&mut p, &rows(&fixed));
        let (events, _) = p.wait(&[], 2000);
        if events.iter().any(|e| matches!(e, Event::Key(KEY_ESC, _))) {
            return;
        }
    }
}

fn draw(p: &mut Panel, rows: &[(&str, String)]) {
    p.clear();
    p.icon(AI, W / 2, 48, 56.0, ACCENT);
    let mut center = |s: &str, y: i32, size: f32, rgb: u32| {
        let x = (W - p.text.width(s, size)) / 2;
        p.draw(s, x, y, size, rgb);
    };
    center("aios", 104, 20.0, FG);
    center(&format!("aikernel {}", release()), 124, panel::SMALL, DIM);
    for (i, (k, v)) in rows.iter().enumerate() {
        let y = TOP + ROW * i as i32 + 12;
        let x = MID - 6 - p.text.width(k, panel::SMALL);
        p.draw(k, x, y, panel::SMALL, DIM);
        p.draw_in(v, MID + 6, y, W - MID - 6 - 14, panel::SMALL, FG);
    }
    p.show();
}

fn release() -> String {
    fs::read_to_string("/proc/sys/kernel/osrelease").map(|s| s.trim().to_string()).unwrap_or_default()
}

fn chip() -> Option<String> {
    let c = fs::read_to_string("/proc/cpuinfo").ok()?;
    let field = |name: &str| c.lines().find_map(|l| l.strip_prefix(name)?.split_once(':').map(|(_, v)| v.trim().to_string()));
    let name = match field("CPU part").as_deref() {
        Some("0xd03") => "Cortex-A53".into(),
        Some("0xd07") => "Cortex-A57".into(),
        Some("0xd08") => "Cortex-A72".into(),
        Some("0xd0b") => "Cortex-A76".into(),
        Some("0xd0c") => "Neoverse-N1".into(),
        // 「AMD Ryzen 7 5700X 8-Core Processor」は「AMD Ryzen 7 5700X」に
        _ => field("model name").map_or(std::env::consts::ARCH.into(), |n| {
            let n = n.replace("(R)", "").replace("(TM)", "");
            let end = n.find(" CPU @").or_else(|| n.split_whitespace().find(|w| w.ends_with("-Core")).and_then(|w| n.find(w)));
            n[..end.unwrap_or(n.len())].split_whitespace().collect::<Vec<_>>().join(" ")
        }),
    };
    Some(name)
}

/// NVIDIA は RM の言う名前、ほかは画面のドライバの名前
fn graphics() -> Option<String> {
    let nvidia = fs::read_dir("/proc/driver/nvidia/gpus").into_iter().flatten().flatten().find_map(|e| {
        let t = fs::read_to_string(e.path().join("information")).ok()?;
        t.lines().find_map(|l| l.strip_prefix("Model:").map(|m| m.trim().to_string()))
    });
    nvidia.or_else(|| {
        let d = fs::read_link("/sys/class/drm/card0/device/driver").ok()?;
        Some(d.file_name()?.to_string_lossy().into_owned())
    })
}

/// GiB で (1 けたの数なら小数 1 つまで)
fn gib(bytes: u64) -> String {
    let g = bytes as f64 / (1u64 << 30) as f64;
    if g < 9.95 { format!("{:.1}", g) } else { format!("{:.0}", g) }
}

fn memory() -> Option<String> {
    let m = fs::read_to_string("/proc/meminfo").ok()?;
    let kb = |key: &str| m.lines().find_map(|l| l.strip_prefix(key)?.split_whitespace().next()?.parse::<u64>().ok());
    let (total, free) = (kb("MemTotal:")?, kb("MemAvailable:")?);
    Some(format!("{} / {} GB", gib((total - free) << 10), gib(total << 10)))
}

fn disk() -> Option<String> {
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c"/".as_ptr(), &mut s) } != 0 {
        return None;
    }
    let unit = s.f_frsize as u64;
    Some(format!("{} / {} GB", gib((s.f_blocks as u64 - s.f_bfree as u64) * unit), gib(s.f_blocks as u64 * unit)))
}

fn uptime() -> Option<String> {
    let s: f64 = fs::read_to_string("/proc/uptime").ok()?.split_whitespace().next()?.parse().ok()?;
    let m = s as u64 / 60;
    let (d, h, m) = (m / 1440, m / 60 % 24, m % 60);
    Some(match (japanese(), d, h) {
        (false, 0, 0) => format!("{} min", m),
        (false, 0, _) => format!("{} h {} min", h, m),
        (false, ..) => format!("{} d {} h", d, h),
        (true, 0, 0) => format!("{} 分", m),
        (true, 0, _) => format!("{} 時間 {} 分", h, m),
        (true, ..) => format!("{} 日 {} 時間", d, h),
    })
}
