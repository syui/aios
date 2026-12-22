// 温度とファン (/sys/class/hwmon: カーネルの hwmon.rs)。aios health と aiwatch が見る
use std::fs;
use std::path::Path;

pub struct Fan {
    pub label: String,
    pub rpm: i64,
    pub min: i64,
    pub max: i64,
}

pub struct Heat {
    pub fans: Vec<Fan>,
    /// (名前, 度) を熱い順に。つながっていないセンサー (Mac の SMC は -127) は入れない
    pub temps: Vec<(String, f64)>,
}

fn num(p: &Path) -> Option<i64> {
    fs::read_to_string(p).ok()?.trim().parse().ok()
}

/// 何もなければ None (ドライバのない機械、仮想マシン)
pub fn read() -> Option<Heat> {
    from(Path::new("/sys/class/hwmon"))
}

fn from(class: &Path) -> Option<Heat> {
    let mut h = Heat { fans: Vec::new(), temps: Vec::new() };
    for d in fs::read_dir(class).ok()?.flatten().map(|e| e.path()) {
        for f in fs::read_dir(&d).into_iter().flatten().flatten() {
            let f = f.file_name().to_string_lossy().into_owned();
            let Some(k) = f.strip_suffix("_input") else { continue };
            let Some(v) = num(&d.join(&f)) else { continue };
            let label = fs::read_to_string(d.join(format!("{}_label", k))).map_or(k.to_string(), |s| s.trim().to_string());
            let of = |what: &str| num(&d.join(format!("{}_{}", k, what))).unwrap_or(0);
            if k.starts_with("fan") {
                h.fans.push(Fan { label, rpm: v, min: of("min"), max: of("max") });
            } else if k.starts_with("temp") && v > 0 {
                h.temps.push((label, v as f64 / 1000.0));
            }
        }
    }
    h.temps.sort_by(|a, b| b.1.total_cmp(&a.1));
    (!h.fans.is_empty() || !h.temps.is_empty()).then_some(h)
}

impl Heat {
    /// 音が気になる速さのファン: いちばん遅いときと速いときの、まん中より速い
    pub fn loud(&self) -> Option<&Fan> {
        self.fans.iter().find(|f| f.max > f.min && f.rpm * 2 > f.min + f.max)
    }

    pub fn text(&self) -> String {
        let mut v: Vec<String> = self.fans.iter().map(|f| format!("fan {} {} of {} rpm", f.label, f.rpm, f.max)).collect();
        v.extend(self.temps.first().map(|t| format!("hottest {} {:.0} C", t.0, t.1)));
        v.join(", ")
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_a_chip() {
        let d = std::env::temp_dir().join(format!("heat-{}", std::process::id()));
        let chip = d.join("hwmon0");
        std::fs::create_dir_all(&chip).unwrap();
        let put = |f: &str, s: &str| std::fs::write(chip.join(f), format!("{}\n", s)).unwrap();
        assert!(super::from(&d).is_none());
        for (f, s) in [("name", "applesmc"), ("fan1_input", "4260"), ("fan1_min", "2000"), ("fan1_max", "6500"), ("fan1_label", "Exhaust"), ("temp1_input", "49750"), ("temp1_label", "TC0D"), ("temp2_input", "58000"), ("temp3_input", "-127000")] {
            put(f, s);
        }
        let h = super::from(&d).unwrap();
        assert_eq!(h.text(), "fan Exhaust 4260 of 6500 rpm, hottest temp2 58 C");
        assert_eq!(h.temps.len(), 2);
        assert_eq!(h.loud().unwrap().rpm, 4260);
        put("fan1_input", "2003");
        assert!(super::from(&d).unwrap().loud().is_none());
        std::fs::remove_dir_all(&d).unwrap();
    }
}
