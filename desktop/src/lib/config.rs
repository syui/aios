// aiwm の設定 (sway と同じ書き方): 読みこみと、その中身
//   ~/.config/ai.syui.os/wm/config、なければ /etc/aiwm/config、それもなければ組みこみの既定 (desktop/etc/aiwm/config)。
//   include でほかのファイルも読めるので、自分のファイルには `include /etc/aiwm/config` と、足したいものだけ書けばよい。
//   同じキーの bindsym は、あとに書いたものが勝つ (sway と同じ)。set も。ただし include の前に set した変数は、読みこんだ
//   ファイルの中の set では変わらない (既定の $mod や $term を、写さずに変えられる。sway では変わってしまう)
//   わからない行は飛ばして、ファイルの名前と行の番号を errors に残す
use crate::{keys, place};
use std::path::{Path, PathBuf};

const DEFAULT: &str = include_str!("../../etc/aiwm/config");
const DESK: u32 = 0x0e1018;
/// move と resize の 1 回ぶん (書いていないとき)
const STEP: i32 = 10;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Layout {
    /// 横に並べる (sway の splith)
    SplitH,
    /// 縦に積む (splitv)
    SplitV,
    /// タブ (tabbed): 作業中の窓だけを大きく、上にタブ
    Tabbed,
}

#[derive(Clone, PartialEq, Debug)]
pub enum Action {
    Exec(String),
    Kill,
    /// focus left など: 向き (横、縦)
    Focus(i32, i32),
    /// focus mode_toggle: 浮いた窓とタイルの窓のあいだを移る
    FocusMode,
    /// move left など: 向きと、浮いた窓を動かす大きさ
    Move(i32, i32, i32),
    /// move absolute position X Y: 浮いた窓を、そこへ (モニターをみな並べた絵の中)
    MoveAt(i32, i32),
    /// resize grow width など: 浮いた窓の大きさを変える (横、縦)
    Resize(i32, i32),
    /// resize set 幅 高さ
    ResizeTo(i32, i32),
    Workspace(u32),
    MoveTo(u32),
    Layout(Option<Layout>),
    /// fullscreen enable / disable / toggle (None)
    Fullscreen(Option<bool>),
    /// floating enable / disable / toggle (None): 作業中の窓を浮かせる / タイルに戻す
    Float(Option<bool>),
    /// tiling enable / disable / toggle (None): いまのワークスペースの窓を、みな並べる / もとのように浮かせる
    Tile(Option<bool>),
    /// wallpaper toggle: 壁紙の窓の中に入る / 出る
    Wallpaper,
    /// 設定を読みなおす
    Reload,
    Exit,
}

pub struct Binding {
    pub mods: u32,
    /// 押す順のキー。2 つ以上なら、そろえて押しつづけたとき (HOLD_MS)
    pub keys: Vec<u16>,
    pub action: Action,
    /// --inhibited: 壁紙の窓の中に入っているときも (sway の、キーを窓がひとりじめしているときも、と同じ印)
    pub inside: bool,
}

/// output NAME ...: モニター 1 枚の決まり (名前は DP-1、HDMI-A-1 など。起きたときに aiwm のログに出る)
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Monitor {
    pub name: String,
    /// position X Y: 0 0 のものが主 (壁紙の窓が出る)。なければ、ほかのものの右
    pub at: Option<(i32, i32)>,
    /// mode 幅x高さ@Hz。なければモニターのすすめるもの
    pub mode: Option<(u32, u32, Option<f32>)>,
    /// disable
    pub off: bool,
}

pub struct Config {
    pub binds: Vec<Binding>,
    pub layout: String,
    /// exec: 起きたときに動かすもの
    pub autostart: Vec<String>,
    /// exec_always: 読みなおしたときにも動かすもの
    pub always: Vec<String>,
    pub bg: u32,
    /// バー: None なら出さない。(上か, status_command)
    pub bar: Option<(bool, Option<String>)>,
    /// バーの右のアイコン (item) のプログラム。None なら既定 (ITEMS)
    pub items: Option<Vec<String>>,
    /// floating_modifier: これを押しながらドラッグで浮いた窓を動かす
    pub float_mod: u32,
    /// for_window [app_id="..."] floating enable の app_id
    pub float_apps: Vec<String>,
    /// for_window [app_id="..."] wallpaper enable の app_id
    pub wall_apps: Vec<String>,
    pub monitors: Vec<Monitor>,
    /// 飛ばした行 (ファイル:行: わけ)
    pub errors: Vec<String>,
}

pub fn load() -> Config {
    let home = std::env::var("HOME").unwrap_or_default();
    let mut r = Reader::new(&home);
    for path in [place::config("wm").join("config"), "/etc/aiwm/config".into()] {
        match std::fs::read(&path) {
            Ok(b) => {
                r.file(&path, &String::from_utf8_lossy(&b), 0);
                return r.conf;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => r.conf.errors.push(format!("{}: {}", path.display(), e)),
        }
    }
    r.file(Path::new("(default)"), DEFAULT, 0);
    r.conf
}

struct Var {
    name: String,
    value: String,
    /// set したファイルの深さ (include した中は 1 つ深い)
    depth: u32,
}

struct Reader {
    home: String,
    vars: Vec<Var>,
    /// 読んだファイル (2 度めからは読まない。輪になった include も止まる)
    seen: Vec<PathBuf>,
    conf: Config,
}

impl Reader {
    fn new(home: &str) -> Reader {
        let conf = Config {
            binds: vec![],
            layout: String::new(),
            autostart: vec![],
            always: vec![],
            bg: DESK,
            bar: None,
            items: None,
            float_mod: keys::MOD_ALT,
            float_apps: vec![],
            wall_apps: vec![],
            monitors: vec![],
            errors: vec![],
        };
        Reader { home: home.into(), vars: vec![], seen: vec![], conf }
    }

    fn file(&mut self, path: &Path, text: &str, depth: u32) {
        let real = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        if self.seen.contains(&real) {
            return;
        }
        self.seen.push(real);
        let mut in_bar = None;
        for (i, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let r = if in_bar.is_some() {
                self.bar_line(&self.expand(line)).map(|end| {
                    if end {
                        in_bar = None;
                    }
                })
            } else if line == "bar {" || line == "bar{" {
                in_bar = Some(i);
                self.conf.bar.get_or_insert((true, None));
                Ok(())
            } else {
                self.line(line, path, depth)
            };
            if let Err(e) = r {
                self.conf.errors.push(format!("{}:{}: {}", path.display(), i + 1, e));
            }
        }
        if let Some(i) = in_bar {
            self.conf.errors.push(format!("{}:{}: bar {{ has no }}", path.display(), i + 1));
        }
    }

    /// 変数を中身に。長い名前から ($mod と $mod2 など)
    fn expand(&self, line: &str) -> String {
        let mut vs: Vec<&Var> = self.vars.iter().collect();
        vs.sort_by_key(|v| std::cmp::Reverse(v.name.len()));
        vs.iter().fold(line.to_string(), |l, v| l.replace(&v.name, &v.value))
    }

    /// bar { } の中の 1 行。終わり (}) なら true
    fn bar_line(&mut self, line: &str) -> Result<bool, String> {
        let bar = self.conf.bar.get_or_insert((true, None));
        let ws: Vec<&str> = line.split_whitespace().collect();
        match ws.as_slice() {
            ["}"] => return Ok(true),
            ["position", pos @ ("top" | "bottom")] => bar.0 = *pos == "top",
            ["status_command", rest @ ..] => bar.1 = Some(rest.join(" ")).filter(|s| !s.is_empty()),
            ["item", "none"] => self.conf.items = Some(vec![]),
            ["item", rest @ ..] if !rest.is_empty() => self.conf.items.get_or_insert_default().push(rest.join(" ")),
            _ => return Err(format!("bar: ignored: {}", line)),
        }
        Ok(false)
    }

    fn line(&mut self, raw: &str, path: &Path, depth: u32) -> Result<(), String> {
        // set の名前は、前の中身に置きかえない
        if let Some(rest) = raw.strip_prefix("set").filter(|r| r.starts_with(char::is_whitespace)) {
            let (name, value) = rest.trim().split_once(char::is_whitespace).unwrap_or((rest.trim(), ""));
            if name.len() < 2 || !name.starts_with('$') {
                return Err(format!("set: a name starts with $: {}", name));
            }
            let value = self.expand(value.trim());
            match self.vars.iter_mut().find(|v| v.name == name) {
                Some(v) if v.depth < depth => {}
                Some(v) => (v.value, v.depth) = (value, depth),
                None => self.vars.push(Var { name: name.into(), value, depth }),
            }
            return Ok(());
        }
        let line = self.expand(raw);
        let words: Vec<&str> = line.split_whitespace().collect();
        let c = &mut self.conf;
        match words.as_slice() {
            ["include", file] => return self.include(file, path, depth),
            ["bindsym", rest @ ..] => {
                let inside = rest.first() == Some(&"--inhibited");
                let [combo, cmd @ ..] = &rest[inside as usize..] else { return Err(format!("ignored: {}", line)) };
                let (mods, keys) = parse_combo(combo).ok_or(format!("unknown key {}", combo))?;
                let action = parse_action(cmd).ok_or(format!("unknown command {}", cmd.join(" ")))?;
                c.binds.retain(|b| (b.mods, &b.keys) != (mods, &keys));
                c.binds.push(Binding { mods, keys, action, inside });
            }
            ["unbindsym", combo] => {
                let (mods, keys) = parse_combo(combo).ok_or(format!("unknown key {}", combo))?;
                let n = c.binds.len();
                c.binds.retain(|b| (b.mods, &b.keys) != (mods, &keys));
                if c.binds.len() == n {
                    return Err(format!("{} is not bound", combo));
                }
            }
            ["exec", rest @ ..] if !rest.is_empty() => c.autostart.push(rest.join(" ")),
            ["exec_always", rest @ ..] if !rest.is_empty() => c.always.push(rest.join(" ")),
            ["floating_modifier", m, ..] => c.float_mod = parse_combo(&format!("{}+a", m)).ok_or(format!("unknown modifier {}", m))?.0,
            ["for_window", crit, what @ ("floating" | "wallpaper"), "enable"] => {
                // [app_id="firefox"] だけ
                let id = crit.strip_prefix("[app_id=").and_then(|r| r.strip_suffix(']')).ok_or(format!("for_window: only [app_id=\"...\"]: {}", crit))?;
                let apps = if *what == "floating" { &mut c.float_apps } else { &mut c.wall_apps };
                apps.push(id.trim_matches('"').to_string());
            }
            ["input", _, "xkb_layout", l] => c.layout = l.to_string(),
            ["output", _, "bg", color, ..] => c.bg = u32::from_str_radix(color.trim_start_matches('#'), 16).map_err(|_| format!("unknown color {}", color))?,
            ["output", name, rest @ ..] if !rest.is_empty() => c.monitor(name, rest)?,
            _ => return Err(format!("ignored: {}", line)),
        }
        Ok(())
    }

    /// include: ~/ と、ファイルの名前の * を 1 つ使える。/ ではじまらなければ、書いてあるファイルのとなりから
    fn include(&mut self, file: &str, from: &Path, depth: u32) -> Result<(), String> {
        let path = match file.strip_prefix("~/") {
            Some(rest) => Path::new(&self.home).join(rest),
            None => from.parent().unwrap_or(Path::new("/")).join(file),
        };
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let mut found = vec![path.clone()];
        if let Some((a, b)) = name.split_once('*') {
            let fits = |n: &str| n.len() >= a.len() + b.len() && n.starts_with(a) && n.ends_with(b) && (a.starts_with('.') || !n.starts_with('.'));
            found = std::fs::read_dir(path.parent().unwrap_or(Path::new("/"))).into_iter().flatten().flatten().filter(|e| fits(&e.file_name().to_string_lossy())).map(|e| e.path()).collect();
            found.sort();
        }
        for p in found {
            let b = std::fs::read(&p).map_err(|e| format!("include: {}: {}", p.display(), e))?;
            self.file(&p, &String::from_utf8_lossy(&b), depth + 1);
        }
        Ok(())
    }
}

impl Config {
    /// output NAME のあと: position X Y、mode 幅x高さ@Hz、disable、enable (いくつ並べてもよい)
    fn monitor(&mut self, name: &str, mut rest: &[&str]) -> Result<(), String> {
        let old = self.monitors.iter().position(|m| m.name == name);
        let mut m = old.map_or(Monitor { name: name.into(), ..Monitor::default() }, |i| self.monitors[i].clone());
        while !rest.is_empty() {
            let bad = || format!("output: ignored: {}", rest.join(" "));
            rest = match rest {
                ["position" | "pos", x, y, more @ ..] => {
                    m.at = Some((x.parse().map_err(|_| bad())?, y.parse().map_err(|_| bad())?));
                    more
                }
                ["mode" | "resolution" | "res", v, more @ ..] => {
                    m.mode = Some(parse_mode(v).ok_or_else(bad)?);
                    more
                }
                [v @ ("disable" | "enable"), more @ ..] => {
                    m.off = *v == "disable";
                    more
                }
                _ => return Err(bad()),
            };
        }
        match old {
            Some(i) => self.monitors[i] = m,
            None => self.monitors.push(m),
        }
        Ok(())
    }
}

/// 1920x1080 か 1920x1080@165Hz
fn parse_mode(s: &str) -> Option<(u32, u32, Option<f32>)> {
    let (size, hz) = s.split_once('@').map_or((s, None), |(a, b)| (a, Some(b)));
    let (w, h) = size.split_once('x')?;
    let hz = match hz {
        Some(v) => Some(v.trim_end_matches("Hz").parse().ok()?),
        None => None,
    };
    Some((w.parse().ok()?, h.parse().ok()?, hz))
}

/// bindsym に書く命令 (sway と同じ)。わからなければ None
pub fn parse_action(cmd: &[&str]) -> Option<Action> {
    let amount = |n: Option<&&str>| n.and_then(|n| n.parse().ok()).unwrap_or(STEP);
    Some(match cmd {
        ["exec", rest @ ..] if !rest.is_empty() => Action::Exec(rest.join(" ")),
        ["kill"] => Action::Kill,
        ["focus", "mode_toggle"] => Action::FocusMode,
        ["focus", d] => {
            let (x, y) = direction(d)?;
            Action::Focus(x, y)
        }
        ["move", d] | ["move", d, _] | ["move", d, _, "px"] if direction(d).is_some() => {
            let (x, y) = direction(d)?;
            Action::Move(x, y, amount(cmd.get(2)))
        }
        ["move", "absolute", "position", rest @ ..] => {
            let (x, y) = pair(rest)?;
            Action::MoveAt(x, y)
        }
        ["resize", "set", rest @ ..] => {
            let (w, h) = pair(rest).filter(|p| p.0 > 0 && p.1 > 0)?;
            Action::ResizeTo(w, h)
        }
        ["resize", how @ ("grow" | "shrink"), side @ ("width" | "height"), rest @ ..] => {
            let n = amount(rest.first()) * if *how == "grow" { 1 } else { -1 };
            if *side == "width" { Action::Resize(n, 0) } else { Action::Resize(0, n) }
        }
        ["workspace", "number", n] | ["workspace", n] => Action::Workspace(n.parse().ok()?),
        ["move", rest @ ..] if rest.contains(&"workspace") => {
            // move [container|window] [to] workspace [number] N
            let rest = rest.strip_prefix(&["container"]).or(rest.strip_prefix(&["window"])).unwrap_or(rest);
            match rest.strip_prefix(&["to"]).unwrap_or(rest) {
                ["workspace", "number", n] | ["workspace", n] => Action::MoveTo(n.parse().ok()?),
                _ => return None,
            }
        }
        ["layout", "splith"] => Action::Layout(Some(Layout::SplitH)),
        ["layout", "splitv"] => Action::Layout(Some(Layout::SplitV)),
        ["layout", "tabbed" | "stacking"] => Action::Layout(Some(Layout::Tabbed)),
        ["layout", "toggle", "split"] => Action::Layout(None),
        ["fullscreen"] => Action::Fullscreen(None),
        ["fullscreen", how] => Action::Fullscreen(switch(how)?),
        ["floating", how] => Action::Float(switch(how)?),
        ["tiling", how] => Action::Tile(switch(how)?),
        ["wallpaper", "toggle"] => Action::Wallpaper,
        ["reload"] => Action::Reload,
        ["exit"] => Action::Exit,
        _ => return None,
    })
}

/// 2 つの数 (画素。px と書いてもよい)
fn pair(words: &[&str]) -> Option<(i32, i32)> {
    match words {
        [a, b] | [a, "px", b] | [a, b, "px"] | [a, "px", b, "px"] => Some((a.parse().ok()?, b.parse().ok()?)),
        _ => None,
    }
}

/// enable、disable、toggle (None)
fn switch(s: &str) -> Option<Option<bool>> {
    match s {
        "enable" => Some(Some(true)),
        "disable" => Some(Some(false)),
        "toggle" => Some(None),
        _ => None,
    }
}

fn direction(s: &str) -> Option<(i32, i32)> {
    match s {
        "left" | "prev" => Some((-1, 0)),
        "right" | "next" => Some((1, 0)),
        "up" => Some((0, -1)),
        "down" => Some((0, 1)),
        _ => None,
    }
}

/// xkb の名前 → キー番号 (kit の表にないものは、ここで)
fn code_of_name(name: &str) -> Option<u16> {
    match name.to_ascii_lowercase().as_str() {
        "prior" | "page_up" | "pageup" => Some(keys::KEY_PAGEUP),
        "next" | "page_down" | "pagedown" => Some(keys::KEY_PAGEDOWN),
        "insert" => Some(keys::KEY_INSERT),
        _ => keys::code_of_name(name),
    }
}

/// 修飾キーと、ほかのキー (1 つ以上、書いた順)
pub fn parse_combo(s: &str) -> Option<(u32, Vec<u16>)> {
    let (mut m, mut keys) = (0, vec![]);
    for p in s.split('+') {
        m |= match p.to_ascii_lowercase().as_str() {
            "shift" => keys::MOD_SHIFT,
            "ctrl" | "control" => keys::MOD_CTRL,
            "mod1" | "alt" => keys::MOD_ALT,
            "mod4" | "super" | "logo" => keys::MOD_LOGO,
            _ => {
                keys.push(code_of_name(p)?);
                0
            }
        };
    }
    (!keys.is_empty()).then_some((m, keys))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// files を置いた家で、はじめのものを読む
    fn read(name: &str, files: &[(&str, &str)]) -> Config {
        let dir = std::env::temp_dir().join(format!("aiwm-config-{}-{}", std::process::id(), name));
        std::fs::create_dir_all(&dir).unwrap();
        for (f, text) in files {
            std::fs::write(dir.join(f), text).unwrap();
        }
        let mut r = Reader::new(dir.to_str().unwrap());
        r.file(&dir.join(files[0].0), files[0].1, 0);
        std::fs::remove_dir_all(&dir).unwrap();
        r.conf
    }

    fn bound<'a>(c: &'a Config, combo: &str) -> Vec<&'a Action> {
        let (m, k) = parse_combo(combo).unwrap();
        c.binds.iter().filter(|b| b.mods == m && b.keys == k).map(|b| &b.action).collect()
    }

    const BASE: &str = "set $mod Mod1\nset $term aiterm\nbindsym $mod+Return exec $term\nbindsym $mod+q kill\nexec $term\nbar {\n  position top\n}\n";

    #[test]
    fn the_default_is_read_without_errors() {
        let c = read("default", &[("config", DEFAULT)]);
        assert_eq!(c.errors, Vec::<String>::new());
        assert_eq!(bound(&c, "Mod1+Shift+c"), [&Action::Reload]);
        assert!(c.bar.is_some() && c.items.is_none());
    }

    #[test]
    fn own_lines_go_on_top_of_the_included_file() {
        let c = read("own", &[("config", "include base\nbindsym Mod1+q fullscreen\nexec airse\nunbindsym Mod1+Return\nbar {\n item aivol\n position bottom\n}\n"), ("base", BASE)]);
        assert_eq!(c.errors, Vec::<String>::new());
        assert_eq!(bound(&c, "Mod1+q"), [&Action::Fullscreen(None)]);
        assert!(bound(&c, "Mod1+Return").is_empty());
        assert_eq!(c.autostart, ["aiterm", "airse"]);
        assert_eq!((c.bar, c.items), (Some((false, None)), Some(vec!["aivol".to_string()])));
    }

    #[test]
    fn a_variable_set_before_include_stays() {
        let c = read("before", &[("config", "set $mod Mod4\ninclude ~/base\nset $term foot\nbindsym $mod+t exec $term\n"), ("base", BASE)]);
        assert_eq!(bound(&c, "Mod4+Return"), [&Action::Exec("aiterm".into())]);
        assert!(bound(&c, "Mod1+Return").is_empty());
        assert_eq!(bound(&c, "Mod4+t"), [&Action::Exec("foot".into())]);
    }

    #[test]
    fn set_again_and_longer_names() {
        let c = read("set", &[("config", "set $m Mod1\nset $m2 Mod4\nset $m Ctrl\nbindsym $m+a kill\nbindsym $m2+a exit\nset x y\n")]);
        assert_eq!((bound(&c, "Ctrl+a"), bound(&c, "Mod4+a")), (vec![&Action::Kill], vec![&Action::Exit]));
        assert!(c.errors.len() == 1 && c.errors[0].ends_with("config:6: set: a name starts with $: x"), "{:?}", c.errors);
    }

    #[test]
    fn commands_like_sway() {
        let say = |s: &str| parse_action(&s.split_whitespace().collect::<Vec<_>>());
        assert_eq!(say("move absolute position -10 px 20 px"), Some(Action::MoveAt(-10, 20)));
        assert_eq!(say("move absolute position 10 20"), Some(Action::MoveAt(10, 20)));
        assert_eq!((say("resize set 640 480"), say("resize set 0 480"), say("resize set 640")), (Some(Action::ResizeTo(640, 480)), None, None));
        assert_eq!((say("floating enable"), say("floating toggle"), say("floating")), (Some(Action::Float(Some(true))), Some(Action::Float(None)), None));
        assert_eq!((say("tiling toggle"), say("tiling disable"), say("tiling")), (Some(Action::Tile(None)), Some(Action::Tile(Some(false))), None));
        assert_eq!((say("fullscreen disable"), say("fullscreen")), (Some(Action::Fullscreen(Some(false))), Some(Action::Fullscreen(None))));
        assert_eq!(say("move left 20 px"), Some(Action::Move(-1, 0, 20)));
        for s in ["move container to workspace number 3", "move window to workspace 3", "move to workspace 3", "move workspace number 3"] {
            assert_eq!(say(s), Some(Action::MoveTo(3)), "{}", s);
        }
        assert_eq!((say("move workspace"), say("move to workspace x"), say("move workspace to output left")), (None, None, None));
        assert_eq!((parse_combo("Ctrl+Prior"), parse_combo("Ctrl+Shift")), (Some((keys::MOD_CTRL, vec![keys::KEY_PAGEUP])), None));
    }

    #[test]
    fn many_files_and_loops() {
        let c = read("many", &[("config", "include d-*\ninclude config\ninclude no\n"), ("d-2", "exec b\ninclude config\n"), ("d-1", "exec a\n"), (".d-3", "exec c\n")]);
        assert_eq!(c.autostart, ["a", "b"]);
        assert!(c.errors.len() == 1 && c.errors[0].contains("config:3: include: "), "{:?}", c.errors);
    }

    #[test]
    fn monitors_by_name() {
        let c = read("monitors", &[("config", "output * bg #102030 solid_color\noutput DP-1 position -1920 0 mode 1920x1080@165Hz\noutput HDMI-A-1 disable\noutput DP-1 res 1280x720\noutput DP-2 pos 0\noutput DP-2 mode big\n")]);
        let dp = Monitor { name: "DP-1".into(), at: Some((-1920, 0)), mode: Some((1280, 720, None)), off: false };
        assert_eq!((c.bg, &c.monitors), (0x102030, &vec![dp, Monitor { name: "HDMI-A-1".into(), off: true, ..Monitor::default() }]));
        assert_eq!(c.errors.iter().map(|e| e.split("config:").last().unwrap()).collect::<Vec<_>>(), ["5: output: ignored: pos 0", "6: output: ignored: mode big"]);
        assert_eq!(parse_mode("1920x1080@59.94Hz"), Some((1920, 1080, Some(59.94))));
    }

    #[test]
    fn inside_too() {
        let c = read("inside", &[("config", "bindsym --inhibited Mod4+m kill\nbindsym Mod4+q exit\nbindsym --locked Mod4+a kill\nbindsym --inhibited\n")]);
        assert_eq!(c.binds.iter().map(|b| (b.keys.len(), b.inside)).collect::<Vec<_>>(), [(1, true), (1, false)]);
        assert_eq!(c.errors.len(), 2, "{:?}", c.errors);
    }

    #[test]
    fn what_is_wrong_is_said_with_its_line() {
        let c = read("wrong", &[("config", "bindsym Mod1+nokey kill\n\nbindsym Mod1+a dance\noutput * bg blue\nunbindsym Mod1+z\nhello\nbar {\n  colour red\n")]);
        let lines: Vec<&str> = c.errors.iter().map(|e| e.split("config:").last().unwrap()).collect();
        assert_eq!(lines, ["1: unknown key Mod1+nokey", "3: unknown command dance", "4: unknown color blue", "5: Mod1+z is not bound", "6: ignored: hello", "8: bar: ignored: colour red", "7: bar { has no }"]);
    }
}
