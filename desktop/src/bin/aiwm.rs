// aiwm: aios のタイル型 Wayland コンポジタ (sway の小さな親戚)
//   画面 (/dev/dri/card0 の KMS、なければ /dev/fb0: lib/fb.rs と lib/drm.rs) とキーボード・マウス (/dev/input/event*) を持ち、
//   $XDG_RUNTIME_DIR/wayland-0 で Wayland のクライアント (aiterm など) を待つ。
//   窓は横に並べる (sway の splith)。設定は ~/.config/ai.syui.os/wm/config か /etc/aiwm/config (sway と同じ書き方。lib/config.rs)。
//   窓を開いたまま読みなおすのは bindsym の reload か `aiwm reload`、書きまちがいをさがすのは `aiwm -C`
//
// できる Wayland: wl_compositor, wl_subcompositor, wl_shm, wl_seat (キーボード、ポインタ), wl_output,
//   xdg_wm_base (toplevel と popup: メニューや候補の一覧)、入力メソッド (日本語入力の aime wayland など):
//   zwp_text_input_manager_v3 (クライアントの入力欄)、zwp_input_method_manager_v2 (キーをつかんで、確定した字と
//   下書きを入力欄へ。候補の窓は入力欄のカーソルの下。カーソルの場所を言わない入力欄の下書きは、かわりに描く)、zwp_virtual_keyboard_manager_v1 (つかんだけれど使わないキーを戻す)、
//   zwp_relative_pointer_manager_v1 と zwp_pointer_constraints_v1 (ゲームなど: マウスの動きそのものと、ポインタを留める)、
//   クリップボード (wl_data_device と、作業中の窓でなくても読み書きできる ext_data_control_manager_v1: aiclip など。ドラッグはまだ)、
//   zwlr_foreign_toplevel_manager_v1 (窓の一覧と、どれが作業中か: aikey など)、
//   ai_capture_manager_v1 (画面を録る。aiwm のもの: lib/capture.rs。aivideo が使う)、
//   ai_place_manager_v1 (自分の窓を、浮かせて画面のどこに出すか。aiwm のもの: aiterm --at)、
//   ai_words_manager_v1 (窓に描いた字と、その場所。aiwm のもの: AI が、絵を撮らずに読んで押せるように)。
//   GPU のバッファを plane に出せる装置 (NVIDIA) では、ほかに zwp_linux_dmabuf_v1、wp_linux_drm_syncobj_manager_v1 (explicit sync)、
//   wp_presentation: Vulkan や EGL の窓 (lib/dma.rs)
// クライアントの絵が wl_shm のバッファなら、commit のときに写して、すぐ release する。
// GPU のバッファ (dma-buf) なら写さない: 見えている中でいちばん大きい透けない窓を primary plane にそのまま出し、aiwm の絵 (枠、
// バー、ほかの窓、メニュー) はその上の overlay plane で、窓のところを透明にあける。のこりの GPU の窓は CPU で写して重ねる。
// commit は、GPU が描き終わる (acquire の点) のを待ってから中身になり、plane から外れたら release の点を進める
// 壁紙の層 (for_window [app_id="..."] wallpaper enable): その窓を、どのワークスペースでもいちばん下に画面いっぱいに出し、キーも
// ポインタも渡さない。wallpaper toggle で中に入る (その窓だけを映し、キーとポインタはみんなそちらへ)。出るのも同じ操作
// AI の手 (lib/hand.rs): 同じユーザーのプログラム (aish-desk) が、$XDG_RUNTIME_DIR/aiwm で、窓を見て、動かし、マウスとキーを使う。
// どこを動かしているかは光の輪で、言ったことは画面の下に出る。`aiwm shot` (lib/shot.rs) は、いまの画面を PNG に
// 見た目は Mac にならう: 角の丸い窓に題の帯 (つかむと動き、右の赤いボタンで閉じる)、透けるバー (左に ai のアイコンと
// 作業中のプログラムの名前、右にアイコン、時計、ワークスペースの番号)。ai のアイコンを押すと aiwm panel (lib/about.rs)
#[path = "../lib/fb.rs"]
mod fb;
#[path = "../lib/drm.rs"]
mod drm;
#[path = "../lib/dma.rs"]
mod dma;
#[path = "../lib/input.rs"]
mod input;
#[path = "../lib/config.rs"]
mod config;
#[path = "../../../user/src/lib/place.rs"]
mod place;
#[path = "../lib/about.rs"]
mod about;
#[path = "../lib/capture.rs"]
mod capture;
#[path = "../lib/shm.rs"]
mod shm;
#[path = "../lib/door.rs"]
mod door;
#[path = "../lib/peer.rs"]
mod peer;
#[path = "../lib/hand.rs"]
mod hand;
#[path = "../lib/feel.rs"]
mod feel;
#[path = "../lib/shot.rs"]
mod shot;

use aikit_window::{self as panel, keys, text, wl};
use capture::Capture;
use shm::{Buffer, OPAQUE, Pool};
use config::{Action, Binding, Config, Layout};
use hand::{Ask, Glow, Hand};
use keys::Mods;
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::process::exit;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicI32, Ordering};
use wl::{Arg, Conn, Msg};

/// 窓のまわりの線の太さと色、窓どうしの余白、角の丸み
const BORDER: i32 = 1;
const LINE: u32 = 0x3a4152;
const GAP: i32 = 8;
const RADIUS: i32 = 10;
/// 題の帯: 高さ、色 (作業中の窓、ほかの窓)、濃さ
const TITLE_H: i32 = 30;
const TITLE_FONT: f32 = 13.0;
const TITLE_BG: (u32, u32) = (0x222838, 0x171b26);
const TITLE_A: u32 = 244;
/// 題の帯のボタン: 半径、帯の右の端からいちばん右のまんなかまで、ボタンどうしの間、題の字を置かない幅、ほかの窓での色
const KNOB_R: i32 = 7;
const KNOB_X: i32 = 18;
const KNOB_STEP: i32 = 22;
const KNOB_ROOM: i32 = KNOB_X + KNOB_STEP + KNOB_R + 10;
const KNOB_OFF: u32 = 0x4a5164;
/// 浮いた窓の影: 届くところ、下へのずれ、濃さ (作業中の窓、ほかの窓)
const SHADOW: i32 = 32;
const SHADOW_Y: i32 = 10;
const SHADOW_A: (f32, f32) = (120.0, 70.0);
const FOCUS: u32 = 0xf5c518;
const BAR_H: i32 = 28;
const BAR_BG: u32 = 0x0b0d14;
/// バーの濃さ (うしろが透ける) と、押したところやいまのワークスペースの、白の濃さ
const BAR_A: u32 = 165;
const PILL_A: u32 = 52;
const BAR_FONT: f32 = 14.0;
const FG: u32 = 0xf2f4fa;
const DIM: u32 = 0x98a1b6;
/// ai のアイコン (aifont。色は、もとの絵 ai.svg の黄色) と、その押せる幅
const AI: &str = "#f6e717 \u{e001}";
const AI_W: i32 = 40;
const AI_FONT: f32 = 20.0;
/// バーの右のアイコン: 既定のプログラム (入っているものだけ出る)、字の大きさ、押せる幅、動かしなおすまでの時間
const ITEMS: [&str; 11] = ["ailog", "aifile", "aiclip", "aikey", "aivideo", "aibox", "aibt", "aiear", "aivol", "aime", "ainotify"];
const ITEM_FONT: f32 = 16.0;
const ITEM_W: i32 = 32;
const ITEM_RETRY_MS: u32 = 5000;
/// アイコンのあとのことば: アイコンの押せる幅の右の端から、どれだけ左で書きはじめるか、右の余白、いちばん長い幅
const LABEL_IN: i32 = 4;
const LABEL_PAD: i32 = 10;
const LABEL_MAX: i32 = 200;
/// パネルとバーのあいだ、画面の端とのあいだ
const PANEL_GAP: i32 = 6;
/// 知らせの窓の列 (1 つ目のモニターの右上) の幅: これか、画面の 3 分の 1 の、広いほう。窓がそれより大きくても、列の中だけを出す
const CARD_W: i32 = 400;
/// 押してからパネルの窓が来るまで待つ時間 (そのあいだにまた押しても、2 つ目は動かさない)
const PANEL_WAIT_MS: u32 = 3000;
// 浮いた窓: 重なったときにずらす幅、いちばん小さい大きさ
const CASCADE: i32 = 32;
/// かわりに描く下書き (カーソルの場所を言わない入力欄): 字の大きさ、四角の高さ、左右のあき、押したところからのすきま
const DRAFT_SIZE: f32 = 20.0;
const DRAFT_H: i32 = 38;
const DRAFT_PAD: i32 = 12;
const DRAFT_GAP: i32 = 18;
const DRAFT_BG: u32 = 0x161a24;
/// AI のことば (hand.rs): 地の色と濃さ、画面の端からのすきま、いちばん多い行の数、画面の幅のうち使うところ (%)
const SAY_BG: u32 = 0x0b0d14;
const SAY_A: u32 = 215;
const SAY_GAP: i32 = 56;
const SAY_LINES: usize = 3;
const SAY_WIDE: i32 = 72;
/// 光の輪と波の色 (ai の黄色)
const HAND: u32 = 0xf6e717;
/// 1 つの窓の字 (ai_words_manager_v1) の数と、1 つの長さ (バイト) の上限
const WORDS: usize = 4000;
const WORD: usize = 2000;
const SMALLEST: (i32, i32) = (120, 64);
/// 浮いた窓を端へ動かしても、これだけは画面に残す (帯をつかめるように)
const KEEP: i32 = 64;

// グローバル (wl_registry で見せるもの): (名前, インターフェース, 版)
const GLOBALS: [(u32, &str, u32); 22] = [
    (1, "wl_compositor", 4),
    (2, "wl_shm", 1),
    (3, "wl_seat", 5),
    (OUTPUT, "wl_output", 4),
    (5, "xdg_wm_base", 2),
    // クリップボード (ドラッグはまだ)
    (6, "wl_data_device_manager", 3),
    // 窓の中の子の窓 (Firefox はページの中身をこれに描く)
    (7, "wl_subcompositor", 1),
    // 入力メソッド (sway と同じ: キーはまず bindsym、次に入力メソッドがつかんでいればそちら、なければ作業中の窓)
    (8, "zwp_text_input_manager_v3", 1),
    (9, "zwp_input_method_manager_v2", 1),
    (10, "zwp_virtual_keyboard_manager_v1", 1),
    // GPU のバッファ (出せる装置でだけ見せる: Wm::offers)
    (DMABUF, "zwp_linux_dmabuf_v1", 4),
    (SYNCOBJ, "wp_linux_drm_syncobj_manager_v1", 1),
    (PRESENTATION, "wp_presentation", 2),
    (14, "zwp_relative_pointer_manager_v1", 1),
    (15, "zwp_pointer_constraints_v1", 1),
    // 窓の飾りは aiwm が描く (クライアントは自分の題の帯を描かない)。2 つめは GTK 3 が見るもの
    (16, "zxdg_decoration_manager_v1", 1),
    (17, "org_kde_kwin_server_decoration_manager", 1),
    // クリップボードの履歴など (sway と同じ)。作業中の窓でなくても、いつも知らせる
    (18, "ext_data_control_manager_v1", 1),
    (19, "zwlr_foreign_toplevel_manager_v1", 1),
    // 画面を録る (lib/capture.rs)
    (20, capture::MANAGER, 1),
    // 窓の場所
    (21, "ai_place_manager_v1", 1),
    // 窓に描いた字と、その場所
    (22, "ai_words_manager_v1", 1),
];
const OUTPUT: u32 = 4;
const DMABUF: u32 = 11;
const SYNCOBJ: u32 = 12;
const PRESENTATION: u32 = 13;
/// 2 枚目からのモニターの wl_output (1 枚目は 4)
const OUTPUTS: u32 = 100;
/// サーバーがつくるオブジェクトの番号はここから
const SERVER_IDS: u32 = 0xff00_0000;
/// 2 つ以上のキーの bindsym は、そろえてからこれだけ (ミリ秒) 押しつづけたら動く (打っていて重なっただけのものと分ける)
const HOLD_MS: u32 = 300;
/// クリップボードのもと 1 つが並べられる形 (MIME) の数
const MIMES: usize = 256;

enum Obj {
    Display,
    Registry,
    Callback,
    Compositor,
    Surface,
    Region,
    Shm,
    /// バッファは作ったあとプールが消されても使える (Rc で分けあう)
    Pool(Rc<Pool>),
    Buffer(Buffer),
    /// zwp_linux_dmabuf_v1
    DmabufManager,
    /// zwp_linux_buffer_params_v1
    Params(Params),
    DmabufFeedback,
    /// GPU のバッファの wl_buffer
    GpuBuffer(Rc<dma::Dma>),
    SyncManager,
    Timeline(Rc<dma::Timeline>),
    /// wp_linux_drm_syncobj_surface_v1 の surface
    SyncSurface(u32),
    Presentation,
    PresentationFeedback,
    RelativeManager,
    /// zwp_relative_pointer_v1 の wl_pointer
    Relative(u32),
    ConstraintManager,
    /// zwp_locked_pointer_v1 か zwp_confined_pointer_v1 (中身は Client::constraints)
    Constraint,
    DecorationManager,
    /// zxdg_toplevel_decoration_v1 の surface
    Decoration(u32),
    KdeDecorationManager,
    KdeDecoration,
    Seat,
    Keyboard,
    Pointer,
    /// モニター (の何番目か)
    Output(usize),
    WmBase,
    XdgSurface(u32),
    Toplevel(u32),
    Positioner(Positioner),
    /// xdg_popup の surface
    Popup(u32),
    DataManager,
    DataDevice,
    ControlManager,
    ControlDevice,
    /// wl_data_source か ext_data_control_source_v1 (control): 出せる形 (MIME)
    Source { control: bool, mimes: Vec<String> },
    /// wl_data_offer か ext_data_control_offer_v1 (control): 何番目の Selection のものか
    Offer { control: bool, turn: u32 },
    WindowManager,
    /// zwlr_foreign_toplevel_handle_v1 (中身は Client::windows)
    Window,
    Subcompositor,
    /// wl_subsurface: 子の surface
    Subsurface(u32),
    TextInputManager,
    /// zwp_text_input_v3 (中身は Client::text_inputs)
    TextInput,
    ImManager,
    /// zwp_input_method_v2 (使えるのは Wm::im のもの。2 つめは unavailable を送ったもの)
    InputMethod,
    /// zwp_input_popup_surface_v2: 候補の窓の surface
    ImPopup(u32),
    /// zwp_input_method_keyboard_grab_v2
    ImGrab,
    VkManager,
    /// zwp_virtual_keyboard_v1
    VirtualKeyboard,
    CaptureManager,
    PlaceManager,
    WordsManager,
    /// ai_capture_v1 (中身は Wm::captures)
    Capture,
}

/// 要求を振り分けるための Obj の種類
#[derive(Clone, Copy)]
enum K {
    Display,
    Registry,
    Callback,
    Compositor,
    Surface,
    Region,
    Shm,
    Pool,
    Buffer,
    DmabufManager,
    Params,
    DmabufFeedback,
    SyncManager,
    Timeline,
    SyncSurface(u32),
    Presentation,
    PresentationFeedback,
    RelativeManager,
    Relative,
    ConstraintManager,
    Constraint,
    DecorationManager,
    Decoration(u32),
    KdeDecorationManager,
    KdeDecoration,
    Seat,
    Keyboard,
    Pointer,
    Output,
    WmBase,
    XdgSurface(u32),
    Toplevel(u32),
    Positioner,
    Popup(u32),
    DataManager,
    DataDevice,
    ControlManager,
    ControlDevice,
    Source,
    Offer(bool, u32),
    WindowManager,
    Window,
    Subcompositor,
    Subsurface(u32),
    TextInputManager,
    TextInput,
    ImManager,
    InputMethod,
    ImPopup(u32),
    ImGrab,
    VkManager,
    VirtualKeyboard,
    CaptureManager,
    PlaceManager,
    WordsManager,
    Capture,
}

fn kind(o: &Obj) -> K {
    match o {
        Obj::Display => K::Display,
        Obj::Registry => K::Registry,
        Obj::Callback => K::Callback,
        Obj::Compositor => K::Compositor,
        Obj::Surface => K::Surface,
        Obj::Region => K::Region,
        Obj::Shm => K::Shm,
        Obj::Pool(_) => K::Pool,
        Obj::Buffer(_) | Obj::GpuBuffer(_) => K::Buffer,
        Obj::DmabufManager => K::DmabufManager,
        Obj::Params(_) => K::Params,
        Obj::DmabufFeedback => K::DmabufFeedback,
        Obj::SyncManager => K::SyncManager,
        Obj::Timeline(_) => K::Timeline,
        Obj::SyncSurface(s) => K::SyncSurface(*s),
        Obj::Presentation => K::Presentation,
        Obj::PresentationFeedback => K::PresentationFeedback,
        Obj::RelativeManager => K::RelativeManager,
        Obj::Relative(_) => K::Relative,
        Obj::ConstraintManager => K::ConstraintManager,
        Obj::Constraint => K::Constraint,
        Obj::DecorationManager => K::DecorationManager,
        Obj::Decoration(s) => K::Decoration(*s),
        Obj::KdeDecorationManager => K::KdeDecorationManager,
        Obj::KdeDecoration => K::KdeDecoration,
        Obj::Seat => K::Seat,
        Obj::Keyboard => K::Keyboard,
        Obj::Pointer => K::Pointer,
        Obj::Output(_) => K::Output,
        Obj::WmBase => K::WmBase,
        Obj::XdgSurface(s) => K::XdgSurface(*s),
        Obj::Toplevel(s) => K::Toplevel(*s),
        Obj::Positioner(_) => K::Positioner,
        Obj::Popup(s) => K::Popup(*s),
        Obj::DataManager => K::DataManager,
        Obj::DataDevice => K::DataDevice,
        Obj::ControlManager => K::ControlManager,
        Obj::ControlDevice => K::ControlDevice,
        Obj::Source { .. } => K::Source,
        Obj::Offer { control, turn } => K::Offer(*control, *turn),
        Obj::WindowManager => K::WindowManager,
        Obj::Window => K::Window,
        Obj::Subcompositor => K::Subcompositor,
        Obj::Subsurface(s) => K::Subsurface(*s),
        Obj::TextInputManager => K::TextInputManager,
        Obj::TextInput => K::TextInput,
        Obj::ImManager => K::ImManager,
        Obj::InputMethod => K::InputMethod,
        Obj::ImPopup(s) => K::ImPopup(*s),
        Obj::ImGrab => K::ImGrab,
        Obj::VkManager => K::VkManager,
        Obj::VirtualKeyboard => K::VirtualKeyboard,
        Obj::CaptureManager => K::CaptureManager,
        Obj::PlaceManager => K::PlaceManager,
        Obj::WordsManager => K::WordsManager,
        Obj::Capture => K::Capture,
    }
}

/// zwp_linux_buffer_params_v1 に add されたもの: (dma-buf, offset, stride, modifier)。1 枚のものだけ受ける
#[derive(Default)]
struct Params {
    plane: Option<(OwnedFd, u32, u32, u64)>,
    bad: bool,
}

/// syncobj の timeline と点
type Point = (Rc<dma::Timeline>, u64);
/// だれも使わなくなった GPU のバッファ (explicit sync でないもの): wl_buffer.release を送る先
type Freed = Rc<RefCell<Vec<(usize, u32, Weak<dma::Dma>)>>>;

/// commit された GPU のバッファ。だれも使わなくなったら (次の中身にかわって、plane からも外れたら) クライアントに返す
struct Shown {
    dma: Rc<dma::Dma>,
    release: Option<Point>,
    /// (クライアント, wl_buffer)
    from: (usize, u32),
    freed: Freed,
}

impl Drop for Shown {
    fn drop(&mut self) {
        match &self.release {
            Some((t, p)) => t.signal(*p),
            None => self.freed.borrow_mut().push((self.from.0, self.from.1, Rc::downgrade(&self.dma))),
        }
    }
}

enum Content {
    /// attach(null)
    Empty,
    /// wl_shm (wl_buffer の番号も)
    Shm(u32, Buffer),
    Gpu(Rc<Shown>),
}

/// wl_surface.commit の 1 回ぶん。GPU がまだ描いていれば、終わるまで待つ
struct Commit {
    /// 新しい中身 (None は前のまま)
    content: Option<Content>,
    frames: Vec<u32>,
    feedback: Vec<u32>,
    /// この絵の字 (None は前のまま)
    words: Option<Vec<(Rect, String)>>,
    /// 読めるようになったら、GPU が描き終わっている
    wait: Option<OwnedFd>,
}

/// primary plane に出している (出そうとしている) 窓のバッファ
struct OnPlane {
    client: usize,
    surface: u32,
    shown: Rc<Shown>,
    at: drm::Layer,
}

impl OnPlane {
    /// どの窓がどこに (中身の入れかわりは見ない)
    fn place(&self) -> (usize, u32, (u32, u32), (i32, i32, u32, u32)) {
        (self.client, self.surface, self.at.src, self.at.dst)
    }
}

/// xdg_positioner: popup をどこに出すか (親の窓の中の四角 anchor_rect のどこに、どちら向きに)
#[derive(Clone, Copy, Default)]
struct Positioner {
    size: (i32, i32),
    anchor_rect: (i32, i32, i32, i32),
    anchor: u32,
    gravity: u32,
    offset: (i32, i32),
    adjust: u32,
}

impl Positioner {
    /// 親の窓 (window geometry) の中での popup の左上
    fn place(&self) -> (i32, i32) {
        let (ax, ay, aw, ah) = self.anchor_rect;
        let (w, h) = self.size;
        // anchor: 0 none 1 top 2 bottom 3 left 4 right 5 top_left 6 bottom_left 7 top_right 8 bottom_right (gravity も同じ)
        let px = match self.anchor {
            3 | 5 | 6 => ax,
            4 | 7 | 8 => ax + aw,
            _ => ax + aw / 2,
        };
        let py = match self.anchor {
            1 | 5 | 7 => ay,
            2 | 6 | 8 => ay + ah,
            _ => ay + ah / 2,
        };
        let x = match self.gravity {
            3 | 5 | 6 => px - w,
            4 | 7 | 8 => px,
            _ => px - w / 2,
        };
        let y = match self.gravity {
            1 | 5 | 7 => py - h,
            2 | 6 | 8 => py,
            _ => py - h / 2,
        };
        (x + self.offset.0, y + self.offset.1)
    }

    /// 上下をひっくり返したもの (下にはみ出すメニューを上に出す)
    fn flip_y(&self) -> Positioner {
        let f = |v: u32| match v {
            1 => 2,
            2 => 1,
            5 => 6,
            6 => 5,
            7 => 8,
            8 => 7,
            v => v,
        };
        Positioner { anchor: f(self.anchor), gravity: f(self.gravity), offset: (self.offset.0, -self.offset.1), ..*self }
    }
}

#[derive(Clone, Copy)]
struct Popup {
    id: u32,
    /// 親 (toplevel か、ほかの popup) の surface
    parent: u32,
    pos: Positioner,
    /// 親の窓 (window geometry) の中の場所と大きさ (configure で送ったもの)
    x: i32,
    y: i32,
    configured: bool,
}

#[derive(Default)]
struct Surface {
    /// attach されたバッファ (Some(0) は外す)
    pending: Option<u32>,
    pending_frames: Vec<u32>,
    pending_feedback: Vec<u32>,
    pending_words: Option<Vec<(Rect, String)>>,
    /// ai_words_manager_v1 で伝えた、いまの絵の字 (surface の中の場所)。伝えない窓は None
    words: Option<Vec<(Rect, String)>>,
    /// explicit sync (wp_linux_drm_syncobj_surface_v1) を使う。次の commit の acquire と release の点
    sync: bool,
    acquire: Option<Point>,
    release: Option<Point>,
    /// GPU が描き終わるのを待つ commit (前から)
    queue: VecDeque<Commit>,
    /// 写した絵
    image: Vec<u32>,
    iw: usize,
    ih: usize,
    /// GPU のバッファの中身。image は、CPU で写した (loaded) ときだけ
    gpu: Option<Rc<Shown>>,
    loaded: bool,
    xdg: Option<u32>,
    toplevel: Option<u32>,
    title: String,
    /// 最後に送った configure の大きさと、作業中か
    sent: Option<(i32, i32, bool, bool, u8)>,
    /// xdg_surface.set_window_geometry: 絵の中の「窓」の場所 (影などを除いたところ)
    geometry: Option<(i32, i32, i32, i32)>,
    /// subsurface なら親の surface と、親の中の場所
    parent: Option<u32>,
    pos: (i32, i32),
    /// 子を持つ surface の重なり順 (下から)。自分自身も入る。空なら自分だけ
    stack: Vec<u32>,
    popup: Option<Popup>,
    /// xdg_toplevel.set_parent の親 (ダイアログ)、set_app_id、set_min_size / set_max_size
    parent_top: Option<u32>,
    app_id: String,
    /// ai_place_manager_v1 の place: 浮かせて、ここに出す (あいているところの千分率)
    place: Option<(i32, i32)>,
    min_size: (i32, i32),
    max_size: (i32, i32),
    /// 透けない絵 (XRGB): 重ねるときに 1 画素ずつ混ぜず、そのまま写す
    opaque: bool,
    /// 入力メソッドの候補の窓 (zwp_input_popup_surface_v2)
    im_popup: bool,
    /// wl_surface.enter を送ったモニター
    on: Option<usize>,
}

/// zwp_text_input_v3 の、commit でまとめて決まる中身
#[derive(Default, Clone)]
struct TiState {
    /// set_surrounding_text: (カーソルのまわりの字, カーソル, anchor) (バイトの場所)
    surrounding: Option<(String, u32, u32)>,
    /// set_text_change_cause: 0 は入力メソッドが変えた、1 はほか
    cause: u32,
    /// set_content_type: (hint, purpose)
    content: (u32, u32),
    /// set_cursor_rectangle: 入力欄のカーソル (surface の中の場所)
    rect: (i32, i32, i32, i32),
}

/// クライアントの入力欄 (zwp_text_input_v3)
#[derive(Default)]
struct TextInput {
    /// enter を送った surface (キーボードの作業中の窓)
    entered: Option<u32>,
    enabled: bool,
    /// enable (true) / disable (false) と、ほかの set_*: commit で current と enabled になる
    pending_enable: Option<bool>,
    pending: TiState,
    current: TiState,
    /// commit の数 (done の serial)
    serial: u32,
}

/// 入力メソッド (zwp_input_method_v2。seat に 1 つだけ)
struct Im {
    client: usize,
    id: u32,
    /// grab_keyboard のもの: あればキーはこちらへ
    grab: Option<u32>,
    /// 候補の窓: (zwp_input_popup_surface_v2, surface)
    popups: Vec<(u32, u32)>,
    /// activate を送った (入力欄につないでいる)
    active: bool,
    /// commit まで待つもの: commit_string、set_preedit_string、delete_surrounding_text
    commit: Option<String>,
    preedit: Option<(String, i32, i32)>,
    delete: (u32, u32),
    /// いま入力欄にある下書き: (字, 注目のところの始めと終わり (バイト。負ならなし))
    draft: Option<(String, i32, i32)>,
}

/// zwp_pointer_constraints_v1: その窓がキーとポインタの両方の作業中のあいだ、ポインタを留める (lock) か、窓の中から出さない
struct Constraint {
    surface: u32,
    lock: bool,
    /// lifetime が oneshot (1): 一度きいて外れたら、もうきかない
    once: bool,
    active: bool,
    /// set_cursor_position_hint: 留めるのをやめたときのポインタの場所 (surface の中)
    hint: Option<(f64, f64)>,
}

struct Client {
    conn: Conn,
    /// つないだプロセス (わからなければ 0)
    pid: i32,
    objs: HashMap<u32, Obj>,
    /// bind した版 (wl_seat、wl_output と、seat から作った pointer / keyboard)。古い版のクライアントには
    /// あとの版で増えたイベントを送らない (受け手がなくて落ちる)
    vers: HashMap<u32, u32>,
    surfaces: HashMap<u32, Surface>,
    keyboards: Vec<u32>,
    pointers: Vec<u32>,
    text_inputs: BTreeMap<u32, TextInput>,
    constraints: BTreeMap<u32, Constraint>,
    /// クリップボードを知らせる先: (wl_data_device か ext_data_control_device_v1 (true), 番号)
    devices: Vec<(bool, u32)>,
    /// zwlr_foreign_toplevel_manager_v1 と、見せた窓
    watching: Option<u32>,
    windows: Vec<Told>,
    /// 仮想キーボード (入力メソッドのほか) で押しているキー
    vk_down: Vec<u16>,
    /// サーバーがつくったオブジェクトの数
    server_ids: u32,
    /// さいごに送った ping と、返ってきた pong の番号
    pinged: u32,
    ponged: u32,
    dead: bool,
}

/// いまのクリップボード: 中身を持っているクライアントと、そのもと (Obj::Source)
struct Selection {
    client: usize,
    source: u32,
    mimes: Vec<String>,
    /// 何番目か (前のものの offer に receive が来ても、渡さない)
    turn: u32,
}

/// zwlr_foreign_toplevel_handle_v1 で見せた窓と、最後に伝えたこと
struct Told {
    id: u32,
    win: Win,
    title: String,
    app_id: String,
    active: bool,
}

/// つないできたプロセスの番号
fn peer_pid(fd: RawFd) -> i32 {
    let mut c = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut len = size_of::<libc::ucred>() as libc::socklen_t;
    unsafe { libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_PEERCRED, &mut c as *mut _ as *mut _, &mut len) };
    c.pid
}

impl Client {
    /// オブジェクトの版 (わからなければ 1)
    fn ver(&self, id: u32) -> u32 {
        self.vers.get(&id).copied().unwrap_or(1)
    }

    /// wl_pointer.frame (版 5 から)
    fn frame(&mut self, p: u32) {
        if self.ver(p) >= 5 {
            self.conn.send(p, 5, &[]);
        }
    }

    /// サーバーの側からオブジェクトを作る
    fn make(&mut self, o: Obj) -> u32 {
        self.server_ids += 1;
        let id = SERVER_IDS + self.server_ids - 1;
        self.objs.insert(id, o);
        id
    }
}

#[derive(Clone, Copy, PartialEq)]
struct Win {
    client: usize,
    surface: u32,
}

#[derive(Clone, Copy, PartialEq)]
struct Rect {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

impl Rect {
    fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.w && y < self.y + self.h
    }

    fn and(&self, o: Rect) -> Rect {
        let (x, y) = (self.x.max(o.x), self.y.max(o.y));
        Rect { x, y, w: (self.x + self.w).min(o.x + o.w) - x, h: (self.y + self.h).min(o.y + o.h) - y }
    }

    /// この中に入るようにずらした r (入らなければ、左上をそろえる)
    fn hold(&self, r: Rect) -> Rect {
        Rect { x: r.x.clamp(self.x, (self.x + self.w - r.w).max(self.x)), y: r.y.clamp(self.y, (self.y + self.h - r.h).max(self.y)), ..r }
    }
}

/// 窓の場所 (中身) r の、題の帯と線までの外側
fn outer(r: Rect) -> Rect {
    Rect { x: r.x - BORDER, y: r.y - TITLE_H - BORDER, w: r.w + 2 * BORDER, h: r.h + TITLE_H + 2 * BORDER }
}

/// 外側が o の窓の中身の場所
fn inner(o: Rect) -> Rect {
    Rect { x: o.x + BORDER, y: o.y + TITLE_H + BORDER, w: (o.w - 2 * BORDER).max(1), h: (o.h - TITLE_H - 2 * BORDER).max(1) }
}

/// 題の帯の右のボタン (右から): 閉じる (赤)、浮かせるか並べる (緑)
#[derive(Clone, Copy, PartialEq)]
enum Knob {
    Close,
    Float,
}

const KNOBS: [Knob; 2] = [Knob::Close, Knob::Float];

impl Knob {
    /// 外側が o の窓の、押せるところ
    fn rect(self, o: Rect) -> Rect {
        Rect { x: o.x + o.w - KNOB_X - self as i32 * KNOB_STEP - KNOB_STEP / 2, y: o.y + BORDER + TITLE_H / 2 - 12, w: KNOB_STEP, h: 24 }
    }

    /// 色と、ポインタを乗せたときに出す印の色
    fn color(self) -> (u32, u32) {
        match self {
            Knob::Close => (0xff5f57, 0x5c0d09),
            Knob::Float => (0x28c840, 0x0a4d16),
        }
    }

    /// 印の、まんなかから (u, v) のところの濃さ (0 から 1)。float: いま浮いている窓か
    fn mark(self, float: bool, u: f32, v: f32) -> f32 {
        // 左上が (x0, y0)、右下が (x1, y1) の四角
        let bx = |x0: f32, y0: f32, x1: f32, y1: f32| ((u - x0).min(x1 - u).min(v - y0).min(y1 - v) + 0.5).clamp(0.0, 1.0);
        match self {
            // × : 2 本のななめの線
            Knob::Close => {
                let near = (u - v).abs().min((u + v).abs()) * std::f32::consts::FRAC_1_SQRT_2;
                (1.2 - near).clamp(0.0, 1.0) * (3.9 - u.abs().max(v.abs())).clamp(0.0, 1.0)
            }
            // 押すとなる形: 浮いていれば、並んだ 2 つの窓。並んでいれば、重なった 2 つの窓
            Knob::Float if float => bx(-4.0, -3.5, -0.5, 3.5).max(bx(0.5, -3.5, 4.0, 3.5)),
            Knob::Float => bx(-1.5, -1.5, 4.0, 4.0).max(bx(-4.0, -4.0, 1.5, 1.5) - bx(-2.5, -2.5, 5.0, 5.0)),
        }
    }
}

/// 窓の、ポインタのあるところ
#[derive(Clone, Copy, PartialEq)]
enum Part {
    Body,
    Title,
    Knob(Knob),
}

/// ワークスペース: 窓の並びと、その中の作業中の窓
struct Ws {
    wins: Vec<Win>,
    /// 浮いている窓 (タイルに入れない。ダイアログなど)。下から
    floats: Vec<Win>,
    focus: Option<Win>,
    layout: Layout,
    fullscreen: Option<Win>,
    /// tiling: for_window で浮かせる窓も、並べておく
    tiled: bool,
    /// どのモニターのものか
    out: usize,
}

impl Ws {
    fn new(out: usize) -> Ws {
        Ws { wins: vec![], floats: vec![], focus: None, layout: Layout::SplitH, fullscreen: None, tiled: false, out }
    }

    fn has(&self, w: Win) -> bool {
        self.wins.contains(&w) || self.floats.contains(&w)
    }

    /// 作業中の窓から見て、向き (x, y) には、並んだ窓がもうないか (窓がないときも)
    fn at_edge(&self, x: i32, y: i32) -> bool {
        if self.wins.is_empty() && self.floats.is_empty() {
            return true;
        }
        let Some(i) = self.focus.and_then(|f| self.wins.iter().position(|x| *x == f)) else { return false };
        let along = if self.layout == Layout::SplitV { y } else { x };
        along == 0 || i as i32 + along < 0 || i as i32 + along >= self.wins.len() as i32
    }

    /// 窓を外す。作業中だったなら、次はそのとなりか、いちばん上の浮いた窓。浮いていたか
    fn take(&mut self, w: Win) -> bool {
        let float = self.floats.contains(&w);
        let next = if float {
            self.floats.retain(|x| *x != w);
            self.floats.last().or(self.wins.last()).copied()
        } else {
            let i = self.wins.iter().position(|x| *x == w).unwrap_or(0);
            self.wins.retain(|x| *x != w);
            self.wins.get(i).or(self.wins.last()).or(self.floats.last()).copied()
        };
        if self.focus == Some(w) {
            self.focus = next;
        }
        if self.fullscreen == Some(w) {
            self.fullscreen = None;
        }
        float
    }
}

/// モニター 1 枚。それぞれにワークスペースを 1 つ見せ、べつべつに描いて、めくる
struct Out {
    name: String,
    /// 絵の中の場所
    rect: Rect,
    /// 1 秒にめくれる数の 1000 倍
    refresh: u32,
    /// 見せているワークスペース
    ws: u32,
    /// 描きなおすところ (x0, y0, x1, y1)
    dirty: Option<drm::Area>,
    /// 次に出したあと done を送る frame コールバックと、時刻を送る wp_presentation_feedback (クライアント, surface, 番号)
    frames: Vec<(usize, u32)>,
    feedback: Vec<(usize, u32, u32)>,
    /// めくっているとちゅうのもの (めくり終わったら送る)
    flying: (Vec<(usize, u32)>, Vec<(usize, u32, u32)>),
    /// primary plane に出している窓のバッファと、次の vblank までは映っている前のもの
    plane: Option<OnPlane>,
    leaving: Option<Rc<Shown>>,
    /// plane の窓に、新しい中身が来た (aiwm の絵は変わらない)
    fresh: bool,
    /// 前にめくり終わった時刻 (μs)。しくじったら、次にためす時刻
    vblank: u64,
    retry: u64,
}

impl Out {
    fn new(s: &fb::Screen, ws: u32) -> Out {
        let rect = Rect { x: s.at.0, y: s.at.1, w: s.size.0, h: s.size.1 };
        Out { name: s.name.clone(), rect, refresh: s.refresh.max(1), ws, dirty: None, frames: vec![], feedback: vec![], flying: Default::default(), plane: None, leaving: None, fresh: false, vblank: 0, retry: 0 }
    }

    /// この surface のバッファを、primary plane に出しているか
    fn shows(&self, cid: usize, sid: u32) -> bool {
        self.plane.as_ref().is_some_and(|p| (p.client, p.surface) == (cid, sid))
    }

    /// 四角のうち、ここに入るところを描きなおす (前のものとあわせた四角)
    fn mark(&mut self, r: Rect) {
        let r = self.rect.and(r);
        if r.w > 0 && r.h > 0 {
            self.dirty = drm::union(self.dirty, Some((r.x, r.y, r.x + r.w, r.y + r.h)));
        }
    }
}

/// つかんでいる窓。ポインタからのずれ (左ボタン: 左上のかど。右ボタン: 右下のかどで、大きさを変える)
#[derive(Clone, Copy)]
struct Drag {
    win: Win,
    dx: i32,
    dy: i32,
    size: bool,
}

/// 子の標準出力を 1 行ずつ読む口 (status_command と、バーのアイコン)
#[derive(Default)]
struct Feed {
    fd: Option<RawFd>,
    buf: Vec<u8>,
    /// 書いている子 (片づけたら 0)
    pid: i32,
}

impl Feed {
    /// 来たものを読んで、空でない最後の行を返す。終わっていたら閉じる
    fn read(&mut self) -> Option<String> {
        let fd = self.fd?;
        let mut buf = [0u8; 4096];
        let n = unsafe { libc::read(fd, buf.as_mut_ptr() as *mut _, buf.len()) };
        if n <= 0 {
            if n == 0 {
                unsafe { libc::close(fd) };
                *self = Feed::default();
            }
            return None;
        }
        self.buf.extend_from_slice(&buf[..n as usize]);
        let end = self.buf.iter().rposition(|&b| b == b'\n')?;
        let text = String::from_utf8_lossy(&self.buf[..end]).to_string();
        self.buf.drain(..=end);
        text.lines().rev().find(|l| !l.trim().is_empty()).map(|l| l.trim().to_string())
    }

    /// もう要らない: 子を終わらせて、口を閉じる
    fn stop(&mut self) {
        if self.pid > 0 {
            unsafe { libc::kill(self.pid, libc::SIGTERM) };
        }
        if let Some(fd) = self.fd {
            unsafe { libc::close(fd) };
        }
        *self = Feed::default();
    }
}

/// バーのアイコン。はじめのものは左の端の ai のアイコン (押すと aiwm panel)。あとは右に並ぶもので、CMD bar が 1 行書くたびに、その字をアイコンにする。押すと CMD panel を動かし、app_id が
/// プログラムの名前の窓を、アイコンのすぐ下に出す (Mac のメニューバーのように)
struct Item {
    cmd: String,
    /// プログラムの名前 = panel の窓の app_id
    name: String,
    icon: String,
    feed: Feed,
    /// 次に動かしてみる時刻 (入っていないか、終わったとき)。None なら動かさない (ai のアイコン)
    next: Option<u32>,
}

impl Item {
    fn new(cmd: String) -> Item {
        let name = cmd.split_whitespace().next().and_then(|w| w.rsplit('/').next()).unwrap_or_default().to_string();
        Item { cmd, name, icon: String::new(), feed: Feed::default(), next: Some(wl::now_ms()) }
    }
}

/// 出ているパネルと、そのアイコン (何番目か)
#[derive(Clone, Copy)]
struct Panel {
    win: Win,
    item: usize,
    /// どのモニターのバーの下か
    out: usize,
}

struct Wm {
    fb: fb::Fb,
    text: Option<text::Text>,
    listen: RawFd,
    inputs: input::Inputs,
    clients: BTreeMap<usize, Client>,
    next_client: usize,
    /// モニター (はじめのものが主) と、作業中のもの (新しい窓はここに)
    outs: Vec<Out>,
    at: usize,
    /// ワークスペース (番号 → 中身)。見えているもの (Out::ws) はかならずある
    spaces: BTreeMap<u32, Ws>,
    /// 壁紙の層の窓 (主のモニターに出す。見せるのは最後のもの) と、その中に入っているか
    walls: Vec<Win>,
    inside: bool,
    focus: Option<Win>,
    serial: u32,
    mods: Mods,
    /// 押されているキー (修飾キーのほか。押した順) と、押しつづけるのを待っている bindsym (動く時刻のミリ秒、何番目か)
    down: Vec<u16>,
    hold: Option<(u32, usize)>,
    /// bindsym で使ったキー (離したときもクライアントに送らない)
    eaten: Vec<u16>,
    ptr: (i32, i32),
    ptr_shown: bool,
    ptr_win: Option<Win>,
    /// 窓 (ptr_win) に押したと送ったボタン。みな離すまで、外へ出ても動きと離したのはその窓へ (端まで引いて字を選ぶなど)
    held: Vec<u16>,
    /// ポインタの下の窓が wl_pointer.set_cursor でカーソルを消している
    ptr_hidden: bool,
    /// タブレット (EV_ABS) の最後の場所
    ptr_abs: (i32, i32),
    /// 出ている popup (下から)
    popups: Vec<Win>,
    /// 浮いている窓の「窓」(window geometry) の左上
    float_at: HashMap<(usize, u32), (i32, i32)>,
    /// 人が決めた、浮いた窓の大きさ (なければ窓にまかせる)
    float_to: HashMap<(usize, u32), (i32, i32)>,
    /// tiling で並べる前の、場所と大きさ
    float_was: HashMap<(usize, u32), Rect>,
    /// floating_modifier + ドラッグでつかんでいる、浮いた窓
    drag: Option<Drag>,
    /// 押しっぱなしでくり返す操作 (浮いた窓の move と resize) の、キーと何番目の bindsym か
    again: Option<(u16, usize)>,
    /// ポインタが閉じるボタンの上にある窓と、閉じるボタンを押している窓 (その上で離したら閉じる)
    over: Option<(Win, Knob)>,
    pressed: Option<(Win, Knob)>,
    /// app_id → 画面に出すプログラムの名前
    names: HashMap<String, String>,
    abs_max: (i32, i32),
    config: Config,
    /// 受けられる GPU のバッファ (plane に出せる装置だけ)
    gpu: Option<dma::Gpu>,
    freed: Freed,
    /// plane に出さずに、いつも CPU で写す (AIWM_COPY=1。ためすため)
    copy: bool,
    /// xkb のキーマップ (memfd、NUL まで) と大きさ
    keymap_fd: RawFd,
    keymap_size: u32,
    env: Vec<(String, String)>,
    quit: bool,
    /// 画面を録っているもの
    captures: Vec<Capture<Rc<Shown>, dma::Dma>>,
    /// 起こしたプログラム (まだ終わっていないもの)
    kids: RefCell<Vec<i32>>,
    /// 設定を読みなおす (reload か SIGUSR1)
    stale: bool,
    /// バーの右に出すもの (status_command の最後の行。なければ時計)
    status: String,
    status_feed: Feed,
    /// 動かしている status_command
    status_cmd: Option<String>,
    clock: String,
    /// バーの右のアイコンと、出ているパネル、パネルを待っているアイコン (何番目か、どのモニターか、押した時刻、動かしたプログラム)
    items: Vec<Item>,
    panel: Option<Panel>,
    /// バーのアイコンのプログラムの知らせの窓 (app_id が「名前.card」): 右上に、上から
    cards: Vec<Win>,
    opening: Option<(usize, usize, u32, i32)>,
    /// 閉じるようにいったパネルの窓 (終わるまで)
    closing: Vec<Win>,
    /// 入力メソッドと、それにつないでいる入力欄 (クライアント, zwp_text_input_v3)
    im: Option<Im>,
    ti_active: Option<(usize, u32)>,
    /// さいごに左ボタンで押したところ: (窓, surface の中の場所)。カーソルの場所を言わない入力欄の下書きは、ここに出す
    clicked: Option<(Win, i32, i32)>,
    /// クリップボードと、その番号
    selection: Option<Selection>,
    turn: u32,
    /// AI の頼みが来る口と、その手 (lib/hand.rs)
    door: Option<door::Door>,
    hand: Hand,
    /// 頼まれてから少しのあいだの、窓の絵の変わったところ (lib/feel.rs)
    feel: feel::Feel,
}

/// 画面を開く。NVIDIA の GPU は起きるのに 3 秒ほどかかり、起動のときに始めると間に合わないので、ドライバがついていて
/// /dev/dri/card0 がまだなら、できるまで待つ (30 秒まで。起きなければドライバが外れる)
fn open_screen(conf: &[config::Monitor]) -> std::io::Result<fb::Fb> {
    let starting = || {
        let drv = std::fs::read_dir("/sys/bus/pci/drivers/nvidia").into_iter().flatten().flatten();
        !std::path::Path::new("/dev/dri/card0").exists() && drv.into_iter().any(|e| e.file_name().to_string_lossy().contains(':'))
    };
    let t0 = std::time::Instant::now();
    while starting() && t0.elapsed().as_secs() < 30 {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    fb::Fb::open(conf)
}

fn main() {
    // 版だけ (画面や Wayland を開く前に。aish-pkg test が動くか確かめるのに使う)
    if std::env::args().nth(1).is_some_and(|a| a == "--version" || a == "-V") {
        println!("aiwm {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    if std::env::args().nth(1).is_some_and(|a| a == "panel") {
        about::run();
        return;
    }
    match std::env::args().nth(1).as_deref() {
        Some("reload") => exit(tell_reload()),
        Some("shot") => exit(shot::run(std::env::args().skip(2))),
        Some("-C" | "--validate") => exit(complain(&config::load()) as i32),
        _ => {}
    }
    let config = config::load();
    let fb = open_screen(&config.monitors).unwrap_or_else(|e| {
        eprintln!("aiwm: /dev/dri/card0, /dev/fb0: {} (sudo modprobe simpledrm、QEMU なら AIOS_DISPLAY=1 で virtio_gpu)", e);
        exit(1)
    });
    let inputs = input::Inputs::open();
    if inputs.is_empty() {
        eprintln!("aiwm: no /dev/input/event* (sudo modprobe virtio_input, or usbhid for USB)");
    }
    complain(&config);
    let wake = wake_pipe();
    let (dir, listen) = open_socket().unwrap_or_else(|e| {
        eprintln!("aiwm: {}", e);
        exit(1)
    });
    let (keymap_fd, keymap_size) = make_keymap(&config.layout);
    let mut env = vec![("XDG_RUNTIME_DIR".to_string(), dir.clone()), ("WAYLAND_DISPLAY".to_string(), "wayland-0".to_string())];
    if !config.layout.is_empty() {
        env.push(("XKB_DEFAULT_LAYOUT".into(), config.layout.clone()));
    }
    // GTK (firefox など、[c] のもの) は /opt/c/share の schema やアイコンを XDG_DATA_DIRS で探す
    if std::env::var_os("XDG_DATA_DIRS").is_none() {
        env.push(("XDG_DATA_DIRS".into(), "/opt/c/share:/usr/local/share:/usr/share".into()));
    }
    // モニターごとに、1 番からのワークスペースを
    let outs: Vec<Out> = fb.screens.iter().zip(1..).map(|(s, n)| Out::new(s, n)).collect();
    let spaces = (0..outs.len()).map(|i| (outs[i].ws, Ws::new(i))).collect();
    let (w, h) = (fb.width, fb.height);
    let mid = (outs[0].rect.x + outs[0].rect.w / 2, outs[0].rect.y + outs[0].rect.h / 2);
    let gpu = fb.flips().and_then(dma::Gpu::open);
    // wayland-0.lock を握っているので、ほかの aiwm のものではない
    let path = format!("{}/aiwm", dir);
    let door = door::Door::open(path.as_str().into()).map_err(|e| eprintln!("aiwm: {}: {} (aish-desk cannot use this desktop)", path, e)).ok();
    let mut wm = Wm {
        fb,
        text: text::Text::load(text::FONT).ok(),
        listen,
        abs_max: input_abs_max(&inputs),
        inputs,
        clients: BTreeMap::new(),
        next_client: 1,
        outs,
        at: 0,
        spaces,
        walls: vec![],
        inside: false,
        focus: None,
        serial: 1,
        mods: Mods::default(),
        down: vec![],
        hold: None,
        eaten: vec![],
        ptr: mid,
        ptr_shown: false,
        ptr_win: None,
        held: vec![],
        ptr_hidden: false,
        ptr_abs: mid,
        popups: vec![],
        float_at: HashMap::new(),
        float_to: HashMap::new(),
        float_was: HashMap::new(),
        drag: None,
        again: None,
        over: None,
        pressed: None,
        names: HashMap::new(),
        config,
        gpu,
        freed: Default::default(),
        copy: std::env::var_os("AIWM_COPY").is_some(),
        keymap_fd,
        keymap_size,
        env,
        quit: false,
        captures: vec![],
        kids: RefCell::default(),
        stale: false,
        status: String::new(),
        status_feed: Feed::default(),
        status_cmd: None,
        clock: String::new(),
        items: vec![],
        panel: None,
        cards: vec![],
        opening: None,
        closing: vec![],
        im: None,
        ti_active: None,
        clicked: None,
        selection: None,
        turn: 0,
        door,
        hand: Hand::default(),
        feel: Default::default(),
    };
    wm.start_bar();
    wm.mark_all();
    // カーソルを画面の側 (DRM の cursor plane) に出せれば、その絵を渡す (動かしても下の窓を描きなおさない)
    if wm.fb.hw_cursor() {
        wm.fb.set_cursor(&cursor_image(), CURSOR_W as usize, CURSOR_H as usize, (0, 0));
    }
    eprintln!("aiwm: {}x{} ({}), WAYLAND_DISPLAY={}/wayland-0", w, h, wm.fb.kind(), dir);
    for o in &wm.outs {
        eprintln!("aiwm: output {}: {}x{} at {} {}, {} Hz", o.name, o.rect.w, o.rect.h, o.rect.x, o.rect.y, o.refresh as f32 / 1000.0);
    }
    for cmd in wm.config.autostart.iter().chain(&wm.config.always) {
        wm.spawn(cmd);
    }
    wm.run(wake);
    wm.leave();
    if wm.fb.flips().is_none() {
        wm.fb.fill(0);
        wm.fb.present();
    }
    let _ = std::fs::remove_file(format!("{}/wayland-0", dir));
    let _ = std::fs::remove_file(path);
}

/// 設定の飛ばした行を言う。あれば true
fn complain(c: &Config) -> bool {
    for e in &c.errors {
        eprintln!("aiwm: config: {}", e);
    }
    !c.errors.is_empty()
}

/// シグナルが来たら 1 バイト書く口
static WAKE: AtomicI32 = AtomicI32::new(-1);

/// SIGUSR1 (aiwm reload が送る) なら r、SIGTERM と SIGINT (systemctl stop など) なら q が読める口。-1 なら作れなかった
fn wake_pipe() -> RawFd {
    extern "C" fn woken(sig: i32) {
        let c = if sig == libc::SIGUSR1 { b"r" } else { b"q" };
        unsafe { libc::write(WAKE.load(Ordering::Relaxed), c.as_ptr() as *const _, 1) };
    }
    let mut p = [-1; 2];
    if unsafe { libc::pipe2(p.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) } != 0 {
        eprintln!("aiwm: pipe: {}", std::io::Error::last_os_error());
        return -1;
    }
    WAKE.store(p[1], Ordering::Relaxed);
    shm::guard();
    unsafe {
        let mut a: libc::sigaction = std::mem::zeroed();
        a.sa_sigaction = woken as *const () as usize;
        a.sa_flags = libc::SA_RESTART;
        for sig in [libc::SIGUSR1, libc::SIGTERM, libc::SIGINT] {
            libc::sigaction(sig, &a, std::ptr::null_mut());
        }
    }
    p[0]
}

/// aiwm reload: 動いている aiwm に、設定を読みなおすようにいう。書きまちがいは、ここでも言う
fn tell_reload() -> i32 {
    complain(&config::load());
    for dir in runtime_dirs() {
        let Ok(mut lock) = std::fs::File::open(format!("{}/wayland-0.lock", dir)) else { continue };
        // 握れたら、持ち主はもういない
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) } == 0 {
            continue;
        }
        let mut pid = String::new();
        let _ = std::io::Read::read_to_string(&mut lock, &mut pid);
        // 書いていない (読みなおせない前の版か、ほかのコンポジタ) なら送らない: SIGUSR1 で終わってしまう
        let Some(pid) = pid.trim().parse::<i32>().ok().filter(|p| *p > 1) else {
            eprintln!("aiwm: the running aiwm cannot reload (it is older): start it again");
            return 1;
        };
        if unsafe { libc::kill(pid, libc::SIGUSR1) } != 0 {
            eprintln!("aiwm: {}: {}", pid, std::io::Error::last_os_error());
            return 1;
        }
        return 0;
    }
    eprintln!("aiwm: not running");
    1
}

/// キーボードの配列 (xkb_layout) の xkb キーマップを memfd に書く: (fd, NUL までの大きさ)。
/// 中身は desktop/share/xkb の、xkbcli compile-keymap で作ったもの (us と jp)
fn make_keymap(layout: &str) -> (RawFd, u32) {
    const US: &str = include_str!("../../share/xkb/us.xkb");
    const JP: &str = include_str!("../../share/xkb/jp.xkb");
    let text = match layout {
        "jp" => JP,
        "us" | "" => US,
        other => {
            eprintln!("aiwm: no xkb keymap for layout '{}', using us", other);
            US
        }
    };
    let fd = unsafe { libc::memfd_create(c"aiwm-keymap".as_ptr(), libc::MFD_CLOEXEC) };
    let mut data = text.as_bytes().to_vec();
    data.push(0);
    if fd < 0 || unsafe { libc::write(fd, data.as_ptr() as *const _, data.len()) } != data.len() as isize {
        eprintln!("aiwm: cannot make the keymap: {}", std::io::Error::last_os_error());
        return (fd, 0);
    }
    (fd, data.len() as u32)
}

/// ソケットを置くところ: $XDG_RUNTIME_DIR。なければ /run/user/UID、だめなら /tmp/runtime-UID
fn runtime_dirs() -> Vec<String> {
    let uid = unsafe { libc::getuid() };
    match std::env::var("XDG_RUNTIME_DIR") {
        Ok(d) if !d.is_empty() => vec![d],
        _ => vec![format!("/run/user/{}", uid), format!("/tmp/runtime-{}", uid)],
    }
}

/// runtime_dirs に wayland-0 を作って listen
fn open_socket() -> Result<(String, RawFd), String> {
    let mut last = String::new();
    for dir in runtime_dirs() {
        if let Err(e) = std::fs::create_dir_all(&dir) {
            last = format!("{}: {}", dir, e);
            continue;
        }
        unsafe { libc::chmod(format!("{}\0", dir).as_ptr() as *const _, 0o700) };
        let path = format!("{}/wayland-0", dir);
        // ほかの Wayland の画面と同じく wayland-0.lock を握る。握れたら、前の aiwm が残したソケットのファイルを消す
        // (握れなければ、ほかの aiwm が動いている)。lock の fd は閉じない (終わるまで握る)
        let lock = unsafe { libc::open(format!("{}.lock\0", path).as_ptr() as *const _, libc::O_CREAT | libc::O_RDWR | libc::O_CLOEXEC, 0o600) };
        if lock < 0 || unsafe { libc::flock(lock, libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            last = format!("{}.lock: {} (another aiwm?)", path, std::io::Error::last_os_error());
            if lock >= 0 {
                unsafe { libc::close(lock) };
            }
            continue;
        }
        // aiwm reload が見る番号
        let pid = format!("{}\n", std::process::id());
        unsafe { libc::ftruncate(lock, 0) };
        unsafe { libc::write(lock, pid.as_ptr() as *const _, pid.len()) };
        let _ = std::fs::remove_file(&path);
        let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK, 0) };
        if fd < 0 {
            return Err(format!(
                "unix socket: {} (the kernel is too old: sudo ap -Syu, then reboot)",
                std::io::Error::last_os_error()
            ));
        }
        let (a, len) = wl::sockaddr(&path).map_err(|e| e.to_string())?;
        if unsafe { libc::bind(fd, &a as *const _ as *const libc::sockaddr, len) } != 0 || unsafe { libc::listen(fd, 16) } != 0 {
            last = format!("{}: {} (another aiwm?)", path, std::io::Error::last_os_error());
            unsafe { libc::close(fd) };
            continue;
        }
        return Ok((dir, fd));
    }
    Err(last)
}

fn input_abs_max(_inputs: &input::Inputs) -> (i32, i32) {
    // virtio-tablet は 0..32767
    (32767, 32767)
}

/// for_window の app_id。".*" はどの窓にも合う
fn named(apps: &[String], id: &str) -> bool {
    apps.iter().any(|a| a == ".*" || a == id)
}

// ---- 本体 ----

impl Wm {
    fn width(&self) -> i32 {
        self.fb.width as i32
    }
    fn height(&self) -> i32 {
        self.fb.height as i32
    }

    fn next_serial(&mut self) -> u32 {
        self.serial = self.serial.wrapping_add(1);
        self.serial
    }

    /// 起こしたプログラムの番号 (起こせなければ 0)
    fn spawn(&self, cmd: &str) -> i32 {
        let mut c = std::process::Command::new("/bin/sh");
        c.arg("-c").arg(format!("exec {}", cmd));
        for (k, v) in &self.env {
            c.env(k, v);
        }
        match c.spawn() {
            Ok(k) => {
                self.kids.borrow_mut().push(k.id() as i32);
                k.id() as i32
            }
            Err(e) => {
                eprintln!("aiwm: exec {}: {}", cmd, e);
                0
            }
        }
    }

    /// 終わるとき: 起こしたプログラムも終わらせて、いなくなるまで待つ (10 秒たってもいれば KILL して、それでもいなくなるまで)。
    /// 待たないと、aiwm を起こしなおしたとき、前のゲームが GPU のメモリを返すより先に次のゲームが始まり、足りなくて落ちる。
    /// KILL のあとも待つのは、ディスクを待っているスレッド (ゲームの中の Chromium の fdatasync) が待ち終わるまで終われず、
    /// そのあいだ GPU のメモリを持っているから (カーネルは、スレッドがみな終わるまで waitpid に返さない)。遅い USB の
    /// スティックでは何十秒にもなった。KILL から 60 秒たってもいれば、あきらめて終わる (init は待ちつづけるので)
    fn leave(&mut self) {
        self.clients.clear();
        let mut kids = self.kids.take();
        let send = |kids: &[i32], sig| {
            for &k in kids {
                unsafe { libc::kill(k, sig) };
            }
        };
        send(&kids, libc::SIGTERM);
        let t0 = std::time::Instant::now();
        let mut killed: Option<std::time::Instant> = None;
        loop {
            kids.retain(|&k| unsafe { libc::waitpid(k, std::ptr::null_mut(), libc::WNOHANG) } == 0);
            if kids.is_empty() {
                if let Some(k) = killed {
                    eprintln!("aiwm: they ended {:.1} s after the kill", k.elapsed().as_secs_f64());
                }
                break;
            }
            match killed {
                None if t0.elapsed().as_secs() >= 10 => {
                    eprintln!("aiwm: {} programs did not end in 10 s (killing them)", kids.len());
                    send(&kids, libc::SIGKILL);
                    killed = Some(std::time::Instant::now());
                }
                Some(k) if k.elapsed().as_secs() >= 60 => {
                    eprintln!("aiwm: {} programs are still there 60 s after the kill (leaving them)", kids.len());
                    break;
                }
                _ => {}
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    /// 四角を描きなおす
    fn mark_rect(&mut self, r: Rect) {
        self.outs.iter_mut().for_each(|o| o.mark(r));
    }

    fn mark_all(&mut self) {
        self.outs.iter_mut().for_each(|o| o.mark(o.rect));
    }

    // ---- モニター ----

    /// (x, y) のあるモニター。どこにも入っていなければ、いちばん近いもの
    fn out_at(&self, x: i32, y: i32) -> usize {
        let far = |r: Rect| {
            let (dx, dy) = (x - x.clamp(r.x, r.x + r.w - 1), y - y.clamp(r.y, r.y + r.h - 1));
            dx as i64 * dx as i64 + dy as i64 * dy as i64
        };
        (0..self.outs.len()).min_by_key(|&i| far(self.outs[i].rect)).unwrap_or(0)
    }

    /// (x, y) にいちばん近い、モニターの中の点
    fn on_screen(&self, (x, y): (i32, i32)) -> (i32, i32) {
        let r = self.outs[self.out_at(x, y)].rect;
        (x.clamp(r.x, r.x + r.w - 1), y.clamp(r.y, r.y + r.h - 1))
    }

    /// モニター i から見て、向き (x, y) のとなり
    fn beside(&self, i: usize, x: i32, y: i32) -> Option<usize> {
        let mid = |i: usize| (self.outs[i].rect.x + self.outs[i].rect.w / 2, self.outs[i].rect.y + self.outs[i].rect.h / 2);
        let (cx, cy) = mid(i);
        (0..self.outs.len())
            .filter(|&j| j != i)
            .map(|j| (j, mid(j).0 - cx, mid(j).1 - cy))
            .filter(|(_, dx, dy)| dx * x + dy * y > (dx * y).abs() + (dy * x).abs())
            .min_by_key(|(_, dx, dy)| dx * dx + dy * dy)
            .map(|(j, _, _)| j)
    }

    /// モニター i で作業する: そこで前に使っていた窓に移る
    fn go_to(&mut self, i: usize) {
        if i == self.at {
            return;
        }
        self.at = i;
        let f = self.cur_ws().focus;
        self.set_focus(f);
        self.mark_titles();
    }

    /// 作業中のモニターの、見えているワークスペース
    fn cur(&self) -> u32 {
        self.outs[self.at].ws
    }

    /// モニター i の、見えているワークスペース
    fn ws_on(&self, i: usize) -> Option<&Ws> {
        self.spaces.get(&self.outs[i].ws)
    }

    /// 見えているワークスペースの窓なら、そのモニターとワークスペース
    fn seen(&self, w: Win) -> Option<(usize, &Ws)> {
        (0..self.outs.len()).find_map(|i| Some((i, self.ws_on(i).filter(|s| s.has(w))?)))
    }

    /// 壁紙の窓の中で作業している (中に入ったまま、ほかのモニターの窓を使っているときは false)
    fn in_wall(&self) -> bool {
        self.inside && self.at == 0
    }

    /// モニター i に出る窓 (下から)。ほかのモニターの浮いた窓も、はみ出してくれば見える (全画面と壁紙の中のほかは)
    fn wins_on(&self, i: usize) -> Vec<Win> {
        let Some(ws) = self.ws_on(i).filter(|_| i != 0 || !self.inside) else { return vec![] };
        let others = (0..self.outs.len()).filter(|&j| j != i && ws.fullscreen.is_none()).filter_map(|j| self.ws_on(j));
        ws.wins.iter().chain(others.flat_map(|o| &o.floats)).chain(&ws.floats).copied().collect()
    }

    /// surface (子の窓や popup でも) を出すモニター
    fn out_of(&self, cid: usize, sid: u32) -> usize {
        let mut w = self.root_of(cid, sid);
        for _ in 0..16 {
            match self.clients[&cid].surfaces.get(&w.surface).and_then(|s| s.popup) {
                Some(p) => w = self.root_of(cid, p.parent),
                None => break,
            }
        }
        if self.walls.contains(&w) || self.cards.contains(&w) {
            return 0;
        }
        if let Some(p) = self.panel.filter(|p| p.win == w) {
            return p.out;
        }
        self.spaces.values().find(|s| s.has(w)).map_or(self.at, |s| s.out)
    }

    /// 窓に、どのモニターにいるかを知らせる (wl_surface.enter と leave)
    fn tell_outputs(&mut self) {
        let wins = self.spaces.values().flat_map(|s| s.wins.iter().chain(&s.floats)).chain(&self.walls).chain(self.panel.iter().map(|p| &p.win)).chain(&self.cards);
        let news: Vec<(Win, usize)> = wins.map(|w| (*w, self.out_of(w.client, w.surface))).collect();
        for (w, i) in news {
            let Some(c) = self.clients.get_mut(&w.client) else { continue };
            let Some(s) = c.surfaces.get_mut(&w.surface).filter(|s| s.on != Some(i)) else { continue };
            let was = s.on.replace(i);
            for (id, o) in c.objs.iter().filter_map(|(id, o)| if let Obj::Output(n) = o { Some((*id, *n)) } else { None }) {
                if o == i {
                    c.conn.send(w.surface, 0, &[Arg::O(id)]);
                } else if was == Some(o) {
                    c.conn.send(w.surface, 1, &[Arg::O(id)]);
                }
            }
        }
    }

    fn run(&mut self, wake: RawFd) {
        let mut last_frame = 0u32;
        while !self.quit {
            // 待つもの: listen、クライアント、入力
            let mut pfds = vec![libc::pollfd { fd: self.listen, events: libc::POLLIN, revents: 0 }];
            let ids: Vec<usize> = self.clients.keys().copied().collect();
            for id in &ids {
                let c = &self.clients[id];
                let ev = libc::POLLIN | if c.conn.pending_out() { libc::POLLOUT } else { 0 };
                pfds.push(libc::pollfd { fd: c.conn.fd, events: ev, revents: 0 });
            }
            let in_fds = self.inputs.fds();
            for fd in &in_fds {
                pfds.push(libc::pollfd { fd: *fd, events: libc::POLLIN, revents: 0 });
            }
            let status_at = pfds.len();
            // 負の fd は poll が飛ばす
            for f in std::iter::once(&self.status_feed).chain(self.items.iter().map(|i| &i.feed)) {
                pfds.push(libc::pollfd { fd: f.fd.unwrap_or(-1), events: libc::POLLIN, revents: 0 });
            }
            let wake_at = pfds.len();
            pfds.push(libc::pollfd { fd: wake, events: libc::POLLIN, revents: 0 });
            // めくり終わったできごとと、GPU が描き終わるのを待っている commit
            let flips = self.fb.flips().is_some();
            let card_at = pfds.len();
            if flips {
                pfds.push(libc::pollfd { fd: self.fb.fd(), events: libc::POLLIN, revents: 0 });
            }
            let wait_at = pfds.len();
            let mut waits = vec![];
            for (id, c) in &self.clients {
                for (sid, s) in &c.surfaces {
                    if let Some(fd) = s.queue.front().and_then(|q| q.wait.as_ref()) {
                        waits.push((*id, *sid));
                        pfds.push(libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLIN, revents: 0 });
                    }
                }
            }
            let door_at = pfds.len();
            if let Some(d) = &self.door {
                d.poll(&mut pfds);
            }
            // 描くものがあれば、前の画面から 16ms たったら描く。時計があれば 1 秒ごとに見る
            let idle = if self.config.bar.is_some() && self.status.is_empty() {
                1000
            } else if self.items.iter().any(|i| i.next.is_some() && i.feed.fd.is_none()) {
                ITEM_RETRY_MS as i32
            } else {
                -1
            };
            let timeout = if flips {
                // めくるものがあれば、その時刻まで (poll はミリ秒なので切り上げる)
                (0..self.outs.len()).filter_map(|i| self.flip_at(i)).min().map_or(idle, |t| t.saturating_sub(now_us()).div_ceil(1000) as i32)
            } else if self.outs.iter().any(|o| o.dirty.is_some()) {
                (16 - wl::now_ms().wrapping_sub(last_frame) as i32).clamp(0, 16)
            } else {
                idle
            };
            // 押しつづけるのを待っている bindsym と、AI の手の光が変わる時刻まで
            let now = wl::now_ms();
            let sooner = [self.hold.map(|h| (h.0.wrapping_sub(now) as i32).max(0)), self.hand.wait(now).map(|t| t as i32)];
            let timeout = sooner.into_iter().flatten().min().filter(|t| timeout < 0 || *t < timeout).unwrap_or(timeout);
            let n = unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as _, timeout) };
            if n < 0 && std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
                eprintln!("aiwm: poll: {}", std::io::Error::last_os_error());
                break;
            }
            if pfds[0].revents & libc::POLLIN != 0 {
                self.accept();
            }
            for (i, id) in ids.iter().enumerate() {
                let r = pfds[1 + i].revents;
                if r != 0 {
                    self.client_ready(*id);
                }
            }
            for (i, _) in in_fds.iter().enumerate() {
                if pfds[1 + ids.len() + i].revents != 0 {
                    for e in self.inputs.read(i) {
                        self.input(e);
                    }
                }
            }
            if pfds[status_at].revents != 0 {
                self.read_status();
            }
            for i in 0..self.items.len() {
                if pfds[status_at + 1 + i].revents != 0 {
                    self.read_item(i);
                }
            }
            if flips && pfds[card_at].revents & libc::POLLIN != 0 {
                for (i, f) in self.fb.flipped() {
                    self.flipped(i, f);
                }
            }
            for (i, (id, sid)) in waits.into_iter().enumerate() {
                if pfds[wait_at + i].revents != 0 {
                    self.drain(id, sid);
                }
            }
            self.held();
            if let Some(mut d) = self.door.take() {
                d.serve(&pfds[door_at..], |b| Some(self.asked(b)));
                self.door = Some(d);
            }
            self.glow();
            if pfds[wake_at].revents & libc::POLLIN != 0 {
                let mut b = [0u8; 64];
                let n = unsafe { libc::read(wake, b.as_mut_ptr() as *mut _, b.len()) }.max(0) as usize;
                self.quit |= b[..n].contains(&b'q');
                self.stale |= b[..n].contains(&b'r');
            }
            // bindsym の番号を使い終わったここで
            if std::mem::take(&mut self.stale) {
                self.reload();
            }
            self.tick();
            self.start_items();
            for i in 0..self.outs.len() {
                if flips && self.flip_at(i).is_some_and(|t| t <= now_us()) {
                    self.flip(i);
                }
            }
            if !flips && self.outs.iter().any(|o| o.dirty.is_some()) && wl::now_ms().wrapping_sub(last_frame) >= 16 {
                self.render();
                last_frame = wl::now_ms();
                for (cid, cb) in self.outs.iter_mut().flat_map(|o| std::mem::take(&mut o.frames)).collect::<Vec<_>>() {
                    if let Some(c) = self.clients.get_mut(&cid) {
                        c.conn.send(cb, 0, &[Arg::U(last_frame)]);
                        c.conn.send(1, 1, &[Arg::U(cb)]);
                        c.objs.remove(&cb);
                    }
                }
            }
            self.release_freed();
            self.tell_windows();
            self.tell_outputs();
            for (id, c) in self.clients.iter_mut() {
                if let Err(e) = c.conn.flush() {
                    eprintln!("aiwm: client {}: write: {} (closing it)", id, e);
                    c.dead = true;
                }
            }
            let dead: Vec<usize> = self.clients.iter().filter(|(_, c)| c.dead).map(|(k, _)| *k).collect();
            for id in dead {
                self.drop_client(id);
            }
            // 終わった子を片づける
            loop {
                let pid = unsafe { libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) };
                if pid <= 0 {
                    break;
                }
                self.kids.borrow_mut().retain(|&k| k != pid);
                // 窓を出さずに終わった (押すと切りかわるだけのもの): すぐに、また押せる
                self.opening.take_if(|o| o.3 == pid);
                // その番号は、もうほかの子のものになりうる
                for f in std::iter::once(&mut self.status_feed).chain(self.items.iter_mut().map(|i| &mut i.feed)).filter(|f| f.pid == pid) {
                    f.pid = 0;
                }
            }
        }
    }

    /// 設定を読みなおす。窓も、動いているプログラムもそのまま: exec は動かさない (exec_always は動かす)。
    /// for_window と配列の環境変数は、これから出る窓に
    fn reload(&mut self) {
        let new = config::load();
        complain(&new);
        eprintln!("aiwm: reloaded the config");
        // 覚えている bindsym の番号は、もうちがうもの
        self.hold = None;
        self.again = None;
        let old = std::mem::replace(&mut self.config, new);
        if old.layout != self.config.layout {
            self.change_keymap();
        }
        // 壁紙の中にいて、出る操作がなくなったら、閉じこめない
        if self.inside && !self.config.binds.iter().any(|b| b.action == Action::Wallpaper) {
            self.enter_wall(false);
        }
        if old.monitors != self.config.monitors {
            eprintln!("aiwm: output lines take effect when aiwm starts again");
        }
        self.start_bar();
        self.relayout();
        self.mark_all();
        for cmd in &self.config.always {
            self.spawn(cmd);
        }
    }

    /// 配列を変えて、つないでいるキーボードにも知らせる
    fn change_keymap(&mut self) {
        // 前の fd は、まだ送っていないメッセージにあるかもしれないので閉じない
        (self.keymap_fd, self.keymap_size) = make_keymap(&self.config.layout);
        self.env.retain(|(k, _)| k != "XKB_DEFAULT_LAYOUT");
        if !self.config.layout.is_empty() {
            self.env.push(("XKB_DEFAULT_LAYOUT".into(), self.config.layout.clone()));
        }
        let format = if self.keymap_size > 0 { 1 } else { 0 };
        let grab = self.im_grab();
        for (id, c) in self.clients.iter_mut() {
            for k in c.keyboards.iter().copied().chain(grab.filter(|g| g.0 == *id).map(|g| g.1)) {
                c.conn.send(k, 0, &[Arg::U(format), Arg::Fd(self.keymap_fd), Arg::U(self.keymap_size)]);
            }
        }
    }

    /// バーのプログラムを、設定のとおりに。前から動いているものは、そのまま使う
    fn start_bar(&mut self) {
        let status = self.config.bar.as_ref().and_then(|b| b.1.clone());
        if status != self.status_cmd {
            self.status_feed.stop();
            self.status.clear();
            self.clock.clear();
            if let Some(cmd) = &status {
                self.status_feed = self.spawn_piped(cmd);
            }
            self.status_cmd = status;
        }
        let cmds = match (&self.config.bar, &self.config.items) {
            (None, _) => vec![],
            (_, Some(items)) => items.clone(),
            _ => ITEMS.map(String::from).to_vec(),
        };
        if self.config.bar.is_some() == !self.items.is_empty() && self.items.iter().skip(1).map(|i| &i.cmd).eq(&cmds) {
            return;
        }
        self.close_panel();
        self.opening = None;
        let mut had = std::mem::take(&mut self.items);
        if self.config.bar.is_some() {
            let me = place::me().map_or("aiwm".into(), |p| p.to_string_lossy().into_owned());
            self.items.push(Item { cmd: me, name: about::APP.into(), icon: AI.into(), feed: Feed::default(), next: None });
            for cmd in cmds {
                let at = had.iter().position(|i| i.next.is_some() && i.cmd == cmd);
                self.items.push(at.map(|i| had.remove(i)).unwrap_or_else(|| Item::new(cmd)));
            }
        }
        for mut i in had {
            i.feed.stop();
        }
    }

    fn accept(&mut self) {
        loop {
            let fd = unsafe { libc::accept4(self.listen, std::ptr::null_mut(), std::ptr::null_mut(), libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK) };
            if fd < 0 {
                return;
            }
            let mut objs = HashMap::new();
            objs.insert(1, Obj::Display);
            let id = self.next_client;
            self.next_client += 1;
            self.clients.insert(id, Client { conn: Conn::new(fd), pid: peer_pid(fd), objs, vers: HashMap::new(), surfaces: HashMap::new(), keyboards: vec![], pointers: vec![], text_inputs: BTreeMap::new(), constraints: BTreeMap::new(), devices: vec![], watching: None, windows: vec![], vk_down: vec![], server_ids: 0, pinged: 0, ponged: 0, dead: false });
        }
    }

    fn client_ready(&mut self, id: usize) {
        let Some(c) = self.clients.get_mut(&id) else { return };
        match c.conn.recv() {
            Ok(true) => {}
            r => {
                // Ok(false) はクライアントが閉じた (ふつうの終わり)
                if let Err(e) = r {
                    eprintln!("aiwm: client {}: read: {} (closing it)", id, e);
                }
                c.dead = true;
                return;
            }
        }
        loop {
            let Some(c) = self.clients.get_mut(&id) else { return };
            if c.dead {
                return;
            }
            let Some(m) = c.conn.next() else { return };
            self.request(id, m);
        }
    }

    fn drop_client(&mut self, id: usize) {
        let held = self.clients.remove(&id).map(|c| c.vk_down).unwrap_or_default();
        self.captures.retain(|k| k.client != id);
        self.closing.retain(|w| w.client != id);
        if self.im.as_ref().is_some_and(|im| im.client == id) {
            self.im = None;
            self.mark_all();
        }
        if self.ti_active.is_some_and(|t| t.0 == id) {
            self.ti_active = None;
            self.im_deactivate();
        }
        if self.focus.is_some_and(|f| f.client == id) {
            self.focus = None;
        }
        if self.ptr_win.is_some_and(|f| f.client == id) {
            self.ptr_win = None;
        }
        for o in &mut self.outs {
            o.frames.retain(|f| f.0 != id);
            o.feedback.retain(|f| f.0 != id);
            o.flying.0.retain(|f| f.0 != id);
            o.flying.1.retain(|f| f.0 != id);
        }
        if self.popups.iter().any(|p| p.client == id) {
            self.popups.retain(|p| p.client != id);
            self.mark_all();
        }
        let gone: Vec<Win> = self.spaces.values().flat_map(|s| s.wins.iter().chain(s.floats.iter())).chain(&self.walls).chain(self.panel.iter().map(|p| &p.win)).chain(&self.cards).copied().filter(|w| w.client == id).collect();
        for w in gone {
            self.unmap(w);
        }
        if self.selection.as_ref().is_some_and(|s| s.client == id) {
            self.select(None);
        }
        held.into_iter().for_each(|code| self.key(code, 0));
    }

    // ---- 要求 ----

    fn request(&mut self, cid: usize, mut m: Msg) {
        let serial_now = self.serial;
        // configure を送りかえす窓がある (xdg_toplevel の set_maximized など)
        let mut resend = false;
        let offers = |name: u32| match name {
            DMABUF => self.gpu.is_some(),
            SYNCOBJ => self.gpu.as_ref().is_some_and(|g| g.sync),
            PRESENTATION => self.fb.flips().is_some(),
            _ => true,
        };
        let c = self.clients.get_mut(&cid).unwrap();
        let Some(obj) = c.objs.get(&m.id).map(kind) else {
            // 消したばかりのものへの要求は捨てる
            return;
        };
        macro_rules! new_obj {
            ($o:expr) => {{
                let nid = m.uint();
                c.objs.insert(nid, $o);
                nid
            }};
        }
        match (obj, m.op) {
            (K::Display, 0) => {
                // sync
                let cb = m.uint();
                c.conn.send(cb, 0, &[Arg::U(serial_now)]);
                c.conn.send(1, 1, &[Arg::U(cb)]);
            }
            (K::Display, 1) => {
                let reg = new_obj!(Obj::Registry);
                let more = (1..self.outs.len() as u32).map(|i| (OUTPUTS + i, "wl_output", 4));
                for (name, iface, ver) in GLOBALS.into_iter().filter(|g| offers(g.0)).chain(more) {
                    c.conn.send(reg, 0, &[Arg::U(name), Arg::S(iface), Arg::U(ver)]);
                }
            }
            (K::Registry, 0) => {
                let name = m.uint();
                let _iface = m.string();
                let ver = m.uint();
                let o = match name {
                    1 => Obj::Compositor,
                    2 => Obj::Shm,
                    3 => Obj::Seat,
                    OUTPUT => Obj::Output(0),
                    n if n > OUTPUTS && ((n - OUTPUTS) as usize) < self.outs.len() => Obj::Output((n - OUTPUTS) as usize),
                    5 => Obj::WmBase,
                    6 => Obj::DataManager,
                    7 => Obj::Subcompositor,
                    8 => Obj::TextInputManager,
                    9 => Obj::ImManager,
                    10 => Obj::VkManager,
                    14 => Obj::RelativeManager,
                    15 => Obj::ConstraintManager,
                    16 => Obj::DecorationManager,
                    17 => Obj::KdeDecorationManager,
                    18 => Obj::ControlManager,
                    19 => Obj::WindowManager,
                    20 => Obj::CaptureManager,
                    21 => Obj::PlaceManager,
                    22 => Obj::WordsManager,
                    DMABUF if offers(name) => Obj::DmabufManager,
                    SYNCOBJ if offers(name) => Obj::SyncManager,
                    PRESENTATION if offers(name) => Obj::Presentation,
                    _ => {
                        eprintln!("aiwm: client {}: bind of unknown global {} (closing it)", cid, name);
                        c.dead = true;
                        return;
                    }
                };
                let nid = new_obj!(o);
                c.vers.insert(nid, ver);
                if let Some(Obj::Output(i)) = c.objs.get(&nid) {
                    let (i, o) = (*i, &self.outs[*i]);
                    let r = o.rect;
                    c.conn.send(nid, 0, &[Arg::I(r.x), Arg::I(r.y), Arg::I(r.w * 254 / 960), Arg::I(r.h * 254 / 960), Arg::I(0), Arg::S("aios"), Arg::S(&o.name), Arg::I(0)]);
                    c.conn.send(nid, 1, &[Arg::U(3), Arg::I(r.w), Arg::I(r.h), Arg::I(o.refresh as i32)]);
                    // scale と done は版 2 から、name は版 4 から
                    if ver >= 2 {
                        c.conn.send(nid, 3, &[Arg::I(1)]);
                        if ver >= 4 {
                            c.conn.send(nid, 4, &[Arg::S(&o.name)]);
                        }
                        c.conn.send(nid, 2, &[]);
                    }
                    // そこにいる窓の enter は、もう送っていても、もう一度 (tell_outputs)
                    c.surfaces.values_mut().filter(|s| s.on == Some(i)).for_each(|s| s.on = None);
                }
                match name {
                    19 => c.watching = Some(nid),
                    // default_mode: Server
                    17 => c.conn.send(nid, 0, &[Arg::U(2)]),
                    2 => {
                        c.conn.send(nid, 0, &[Arg::U(0)]);
                        c.conn.send(nid, 0, &[Arg::U(1)]);
                    }
                    3 => {
                        c.conn.send(nid, 0, &[Arg::U(3)]);
                        // name は版 2 から
                        if ver >= 2 {
                            c.conn.send(nid, 1, &[Arg::S("seat0")]);
                        }
                    }
                    // 版 4 からは feedback の表で、その前は modifier (版 3) か format のイベントで、受けられるものを言う
                    DMABUF if ver < 4 => {
                        let mut last = 0;
                        for &(f, m) in self.gpu.iter().flat_map(|g| &g.formats) {
                            if ver == 3 {
                                c.conn.send(nid, 1, &[Arg::U(f), Arg::U((m >> 32) as u32), Arg::U(m as u32)]);
                            } else if f != last {
                                c.conn.send(nid, 0, &[Arg::U(f)]);
                                last = f;
                            }
                        }
                    }
                    PRESENTATION => c.conn.send(nid, 0, &[Arg::U(libc::CLOCK_MONOTONIC as u32)]),
                    _ => {}
                }
            }
            // zwp_linux_dmabuf_v1: destroy (0)、create_params (1)、get_default_feedback (2)、get_surface_feedback (3)
            (K::DmabufManager | K::SyncManager | K::Presentation | K::Timeline | K::DmabufFeedback | K::Params, 0) => self.destroy(cid, m.id),
            (K::DmabufManager, 1) => {
                new_obj!(Obj::Params(Params::default()));
            }
            (K::DmabufManager, 2 | 3) => {
                let nid = new_obj!(Obj::DmabufFeedback);
                let Some(g) = &self.gpu else { return };
                let dev = g.dev.to_le_bytes();
                let all: Vec<u8> = (0..g.formats.len() as u16).flat_map(|i| i.to_le_bytes()).collect();
                // format_table (1)、main_device (2)。組は 1 つで、plane に出せるもの: tranche_target_device (4)、
                // tranche_flags (6。1 = scanout)、tranche_formats (5)、tranche_done (3)。done (0)
                c.conn.send(nid, 1, &[Arg::Fd(g.table.as_raw_fd()), Arg::U(g.table_len())]);
                c.conn.send(nid, 2, &[Arg::A(&dev)]);
                c.conn.send(nid, 4, &[Arg::A(&dev)]);
                c.conn.send(nid, 6, &[Arg::U(1)]);
                c.conn.send(nid, 5, &[Arg::A(&all)]);
                c.conn.send(nid, 3, &[]);
                c.conn.send(nid, 0, &[]);
            }
            // zwp_linux_buffer_params_v1: add (1)、create (2)、create_immed (3)
            (K::Params, 1) => {
                let fd = c.conn.take_fd();
                let (idx, offset, stride, hi, lo) = (m.uint(), m.uint(), m.uint(), m.uint(), m.uint());
                let Some(Obj::Params(p)) = c.objs.get_mut(&m.id) else { return };
                let Some(fd) = fd.map(|fd| unsafe { OwnedFd::from_raw_fd(fd) }) else { return };
                p.bad |= idx != 0 || p.plane.is_some();
                p.plane = Some((fd, offset, stride, (hi as u64) << 32 | lo as u64));
            }
            (K::Params, op @ (2 | 3)) => {
                let nid = if op == 3 { m.uint() } else { 0 };
                let (w, h, format, flags) = (m.int(), m.int(), m.uint(), m.uint());
                let Some(Obj::Params(p)) = c.objs.get_mut(&m.id) else { return };
                let (bad, plane) = (p.bad || flags != 0 || w <= 0 || h <= 0, p.plane.take());
                let made = match (plane, &self.gpu) {
                    (Some((fd, offset, stride, modifier)), Some(g)) if !bad => {
                        dma::Dma::new(g, dma::Desc { fd, w: w as u32, h: h as u32, format, modifier, offset, stride })
                    }
                    _ => Err(std::io::Error::other("bad params")),
                };
                match made {
                    Ok(d) => {
                        let nid = if op == 3 {
                            nid
                        } else {
                            c.server_ids += 1;
                            SERVER_IDS + c.server_ids - 1
                        };
                        c.objs.insert(nid, Obj::GpuBuffer(Rc::new(d)));
                        // created (0)
                        if op == 2 {
                            c.conn.send(m.id, 0, &[Arg::U(nid)]);
                        }
                    }
                    Err(e) => {
                        eprintln!("aiwm: client {}: cannot use the dma-buf {}x{}: {}", cid, w, h, e);
                        // failed (1)。create_immed では、もうその wl_buffer を使うので、つづけられない
                        c.conn.send(m.id, 1, &[]);
                        c.dead |= op == 3;
                    }
                }
            }
            (K::DmabufManager | K::DmabufFeedback | K::Params, _) => {}
            // wp_linux_drm_syncobj_manager_v1: destroy (0)、get_surface (1)、import_timeline (2)
            (K::SyncManager, 1) => {
                let (nid, sid) = (m.uint(), m.uint());
                c.objs.insert(nid, Obj::SyncSurface(sid));
                if let Some(s) = c.surfaces.get_mut(&sid) {
                    s.sync = true;
                }
            }
            (K::SyncManager, 2) => {
                let nid = m.uint();
                let fd = c.conn.take_fd().map(|fd| unsafe { OwnedFd::from_raw_fd(fd) });
                match fd.zip(self.gpu.as_ref()).map(|(fd, g)| dma::Timeline::import(g, fd)) {
                    Some(Ok(t)) => {
                        c.objs.insert(nid, Obj::Timeline(Rc::new(t)));
                    }
                    e => {
                        eprintln!("aiwm: client {}: cannot import the syncobj: {:?} (closing it)", cid, e.and_then(|e| e.err()));
                        c.dead = true;
                    }
                }
            }
            // wp_linux_drm_syncobj_surface_v1: destroy (0)、set_acquire_point (1)、set_release_point (2)
            (K::SyncSurface(sid), 0) => {
                if let Some(s) = c.surfaces.get_mut(&sid) {
                    (s.sync, s.acquire, s.release) = (false, None, None);
                }
                self.destroy(cid, m.id);
            }
            (K::SyncSurface(sid), op @ (1 | 2)) => {
                let (tid, point) = (m.uint(), (m.uint() as u64) << 32 | m.uint() as u64);
                let Some(Obj::Timeline(t)) = c.objs.get(&tid) else { return };
                let point = Some((t.clone(), point));
                if let Some(s) = c.surfaces.get_mut(&sid) {
                    *if op == 1 { &mut s.acquire } else { &mut s.release } = point;
                }
            }
            // wp_presentation: destroy (0)、feedback (1)
            (K::Presentation, 1) => {
                let (sid, nid) = (m.uint(), m.uint());
                c.objs.insert(nid, Obj::PresentationFeedback);
                if let Some(s) = c.surfaces.get_mut(&sid) {
                    s.pending_feedback.push(nid);
                }
            }
            (K::SyncManager | K::Timeline | K::SyncSurface(_) | K::Presentation | K::PresentationFeedback, _) => {}
            // ai_capture_manager_v1: capture (1)。ai_capture_v1: destroy (0)、done (1)
            (K::CaptureManager, 1) => {
                let (nid, out) = (m.uint(), m.uint());
                let Some(Obj::Output(i)) = c.objs.get(&out) else { return };
                let (i, o) = (*i, &self.outs[*i]);
                c.objs.insert(nid, Obj::Capture);
                match Capture::new(cid, nid, i, (o.rect.w, o.rect.h), &cursor_image()) {
                    Ok((cap, fd)) => {
                        eprintln!("aiwm: client {}: recording {}", cid, o.name);
                        c.conn.send_fd(nid, 0, &[Arg::I(o.rect.w), Arg::I(o.rect.h), Arg::U(o.refresh), Arg::U(capture::SLOTS as u32)], fd);
                        self.captures.push(cap);
                        self.shoot(i, now_us());
                    }
                    Err(e) => eprintln!("aiwm: client {}: capture: {}", cid, e),
                }
            }
            (K::Capture, 0) => {
                self.captures.retain(|k| (k.client, k.id) != (cid, m.id));
                self.destroy(cid, m.id);
            }
            (K::Capture, 1) => {
                let serial = m.uint();
                if let Some(k) = self.captures.iter_mut().find(|k| (k.client, k.id) == (cid, m.id))
                    && k.done(serial)
                {
                    let i = k.out;
                    self.shoot(i, now_us());
                }
            }
            (K::CaptureManager | K::Capture, _) => {}
            // ai_place_manager_v1: place (0) surface と、あいているところの左から・上から何千分の 1 か (窓を出す前に)
            (K::PlaceManager, 0) => {
                let (sid, x, y) = (m.uint(), m.int(), m.int());
                if let Some(s) = c.surfaces.get_mut(&sid) {
                    s.place = Some((x.clamp(0, 1000), y.clamp(0, 1000)));
                }
            }
            (K::PlaceManager, _) => {}
            // ai_words_manager_v1: destroy (0)、begin (1: surface)、word (2: surface, x, y, 幅, 高さ, 字)。begin から次の commit までのものが、
            // その絵の字のすべて (絵といっしょにかわる)。begin のない commit では、前のまま
            (K::WordsManager, 0) => self.destroy(cid, m.id),
            (K::WordsManager, 1) => {
                let sid = m.uint();
                if let Some(s) = c.surfaces.get_mut(&sid) {
                    s.pending_words = Some(vec![]);
                }
            }
            (K::WordsManager, 2) => {
                let (sid, at, text) = (m.uint(), Rect { x: m.int(), y: m.int(), w: m.int(), h: m.int() }, m.string());
                let all = c.surfaces.get_mut(&sid).and_then(|s| s.pending_words.as_mut());
                if let Some(all) = all.filter(|all| all.len() < WORDS && text.len() <= WORD && !text.trim().is_empty()) {
                    // 太く見せるために、2 度かさねて描いた字は、1 つ
                    if all.last().is_none_or(|l| l.0 != at || l.1 != text) {
                        all.push((at, text));
                    }
                }
            }
            (K::WordsManager, _) => {}
            (K::Compositor, 0) => {
                let sid = new_obj!(Obj::Surface);
                if c.surfaces.insert(sid, Surface::default()).is_some() {
                    eprintln!("aiwm: client {}: surface {} is already in use (closing it)", cid, sid);
                    c.dead = true;
                }
            }
            (K::Compositor, 1) => {
                new_obj!(Obj::Region);
            }
            (K::Region, 0) | (K::Callback, _) | (K::Positioner, 0) => self.destroy(cid, m.id),
            // wl_data_device_manager と ext_data_control_manager_v1: create_data_source (0)、get_data_device (1)、destroy (2)
            (k @ (K::DataManager | K::ControlManager), op @ (0 | 1)) => {
                let control = matches!(k, K::ControlManager);
                if op == 0 {
                    new_obj!(Obj::Source { control, mimes: vec![] });
                } else {
                    let nid = new_obj!(if control { Obj::ControlDevice } else { Obj::DataDevice });
                    c.devices.push((control, nid));
                    if control || self.focus.is_some_and(|f| f.client == cid) {
                        self.offer(cid, Some(nid));
                    }
                }
            }
            (K::DataManager | K::ControlManager, _) => self.destroy(cid, m.id),
            // wl_data_source と ext_data_control_source_v1: offer (0)、destroy (1)、set_actions (2)
            (K::Source, 0) => {
                let mime = m.string();
                if let Some(Obj::Source { mimes, .. }) = c.objs.get_mut(&m.id)
                    && mimes.len() < MIMES
                {
                    mimes.push(mime);
                }
            }
            (K::Source, 1) => {
                let id = m.id;
                self.destroy(cid, id);
                if self.selection.as_ref().is_some_and(|s| (s.client, s.source) == (cid, id)) {
                    self.select(None);
                }
            }
            (K::Source, _) => {}
            // wl_data_device: start_drag (0)、set_selection (1: source, serial)、release (2)。作業中の窓のものだけが変えられる
            (K::DataDevice, 1) => {
                let source = m.uint();
                if self.focus.is_some_and(|f| f.client == cid) {
                    self.select(Some((cid, source)).filter(|_| source != 0));
                } else {
                    self.cancel(cid, source);
                }
            }
            // ext_data_control_device_v1: set_selection (0)、destroy (1)、set_primary_selection (2。primary はない)
            (K::ControlDevice, 0) => {
                let source = m.uint();
                self.select(Some((cid, source)).filter(|_| source != 0));
            }
            (K::ControlDevice, 2) => {
                let source = m.uint();
                self.cancel(cid, source);
            }
            (K::DataDevice, 2) | (K::ControlDevice, 1) => {
                let id = m.id;
                c.devices.retain(|d| d.1 != id);
                self.destroy(cid, id);
            }
            (K::DataDevice | K::ControlDevice, _) => {}
            // wl_data_offer: accept (0)、receive (1)、destroy (2)、finish (3)、set_actions (4)。
            // ext_data_control_offer_v1: receive (0)、destroy (1)
            (K::Offer(control, turn), op) if op == !control as u16 => {
                let mime = m.string();
                let fd = c.conn.take_fd().map(|fd| unsafe { OwnedFd::from_raw_fd(fd) });
                if let Some(fd) = fd {
                    self.receive(turn, &mime, fd);
                }
            }
            (K::Offer(control, _), op) if op == 1 + !control as u16 => self.destroy(cid, m.id),
            (K::Offer(..), _) => {}
            // zwlr_foreign_toplevel_manager_v1: stop (0)。finished (1) を返す
            (K::WindowManager, _) => {
                c.watching = None;
                c.conn.send(m.id, 1, &[]);
            }
            // zwlr_foreign_toplevel_handle_v1: activate (4)、close (5)、destroy (7)。ほかは、並べかたは aiwm が決めるので聞かない
            (K::Window, op) => {
                let id = m.id;
                let win = c.windows.iter().find(|t| t.id == id).map(|t| t.win);
                match (op, win) {
                    (4, Some(w)) => {
                        if let Some(n) = self.ws_of(w) {
                            self.switch_to(n);
                            self.set_focus(Some(w));
                        }
                    }
                    (5, Some(w)) => self.ask_close(w),
                    (7, _) => {
                        c.windows.retain(|t| t.id != id);
                        self.destroy(cid, id);
                    }
                    _ => {}
                }
            }
            (K::Region, _) => {}
            // xdg_positioner: set_size (1)、set_anchor_rect (2)、set_anchor (3)、set_gravity (4)、
            // set_constraint_adjustment (5)、set_offset (6)
            (K::Positioner, op) => {
                let v: Vec<i32> = match op {
                    1 | 6 => vec![m.int(), m.int()],
                    2 => vec![m.int(), m.int(), m.int(), m.int()],
                    3..=5 => vec![m.int()],
                    _ => vec![],
                };
                let Some(Obj::Positioner(p)) = c.objs.get_mut(&m.id) else { return };
                match op {
                    1 => p.size = (v[0], v[1]),
                    2 => p.anchor_rect = (v[0], v[1], v[2], v[3]),
                    3 => p.anchor = v[0] as u32,
                    4 => p.gravity = v[0] as u32,
                    5 => p.adjust = v[0] as u32,
                    6 => p.offset = (v[0], v[1]),
                    _ => {}
                }
            }
            // xdg_popup: destroy (0)、grab (1)
            (K::Popup(sid), 0) => {
                self.destroy(cid, m.id);
                self.close_popup(cid, sid);
            }
            (K::Popup(_), _) => {}
            // wl_subcompositor: destroy (0)、get_subsurface (1)
            (K::Subcompositor, 0) => self.destroy(cid, m.id),
            (K::Subcompositor, 1) => {
                let nid = m.uint();
                let (sid, pid) = (m.uint(), m.uint());
                // 親は 1 つだけで、自分の子や孫ではいけない
                let taken = c.surfaces.get(&sid).is_none_or(|s| s.parent.is_some());
                let above = std::iter::successors(Some(pid), |p| c.surfaces.get(p)?.parent).any(|p| p == sid);
                if taken || above || !c.surfaces.contains_key(&pid) {
                    eprintln!("aiwm: client {}: bad get_subsurface {} {} (closing it)", cid, sid, pid);
                    c.dead = true;
                    return;
                }
                c.objs.insert(nid, Obj::Subsurface(sid));
                let s = c.surfaces.get_mut(&sid).unwrap();
                s.parent = Some(pid);
                s.pos = (0, 0);
                let p = c.surfaces.get_mut(&pid).unwrap();
                if p.stack.is_empty() {
                    p.stack.push(pid);
                }
                p.stack.push(sid);
            }
            (K::Subcompositor, _) => {}
            // wl_subsurface: destroy (0)、set_position (1)、place_above (2)、place_below (3)、set_sync (4)、set_desync (5)。
            // commit はいつもすぐ見せる (desync と同じ)
            (K::Subsurface(sid), 0) => {
                self.destroy(cid, m.id);
                self.detach_sub(cid, sid);
            }
            (K::Subsurface(sid), 1) => {
                let pos = (m.int(), m.int());
                if let Some(s) = c.surfaces.get_mut(&sid) {
                    s.pos = pos;
                }
                self.mark_surface(cid, sid);
            }
            (K::Subsurface(sid), op @ (2 | 3)) => {
                let sib = m.uint();
                let Some(pid) = c.surfaces.get(&sid).and_then(|s| s.parent) else { return };
                let Some(p) = c.surfaces.get_mut(&pid) else { return };
                p.stack.retain(|&x| x != sid);
                let i = p.stack.iter().position(|&x| x == sib).map_or(p.stack.len(), |i| i + (op == 2) as usize);
                p.stack.insert(i, sid);
                self.mark_surface(cid, sid);
            }
            (K::Subsurface(_), _) => {}
            (K::Shm, 0) => {
                let nid = m.uint();
                let fd = c.conn.take_fd();
                let size = m.int().max(0) as usize;
                match fd.and_then(|fd| Pool::map(fd, size)) {
                    Some(p) => {
                        c.objs.insert(nid, Obj::Pool(Rc::new(p)));
                    }
                    None => {
                        eprintln!("aiwm: client {}: cannot map the shm pool ({} bytes) (closing it)", cid, size);
                        c.dead = true;
                    }
                }
            }
            (K::Pool, 0) => {
                let nid = m.uint();
                let (offset, w, h, stride, format) = (m.int(), m.int(), m.int(), m.int(), m.uint());
                let Some(Obj::Pool(pool)) = c.objs.get(&m.id) else { return };
                let pool = pool.clone();
                if offset < 0 || w <= 0 || h <= 0 || stride < w * 4 {
                    eprintln!("aiwm: client {}: bad buffer {}x{} stride {} offset {} (closing it)", cid, w, h, stride, offset);
                    c.dead = true;
                    return;
                }
                c.objs.insert(nid, Obj::Buffer(Buffer { pool, offset: offset as usize, w: w as usize, h: h as usize, stride: stride as usize, format }));
            }
            (K::Pool, 1) => self.destroy(cid, m.id),
            (K::Pool, 2) => {
                let size = m.int().max(0) as usize;
                let Some(Obj::Pool(p)) = c.objs.get(&m.id) else { return };
                let fd = unsafe { libc::dup(p.fd) };
                if let Some(np) = Pool::map(fd, size) {
                    c.objs.insert(m.id, Obj::Pool(Rc::new(np)));
                }
            }
            (K::Buffer, 0) => self.destroy(cid, m.id),
            (K::Surface, 0) => {
                let sid = m.id;
                self.destroy(cid, sid);
                self.detach_sub(cid, sid);
                let c = self.clients.get_mut(&cid).unwrap();
                if let Some(s) = c.surfaces.remove(&sid) {
                    // 子は親をなくす (もう見えない)
                    for k in s.stack {
                        if let Some(ks) = c.surfaces.get_mut(&k).filter(|_| k != sid) {
                            ks.parent = None;
                        }
                    }
                }
                self.unmap(Win { client: cid, surface: sid });
                self.close_popup(cid, sid);
                if let Some(im) = self.im.as_mut().filter(|im| im.client == cid && im.popups.iter().any(|p| p.1 == sid)) {
                    im.popups.retain(|p| p.1 != sid);
                    self.mark_all();
                }
            }
            (K::Surface, 1) => {
                let b = m.uint();
                if let Some(s) = c.surfaces.get_mut(&m.id) {
                    s.pending = Some(b);
                }
            }
            (K::Surface, 3) => {
                let cb = new_obj!(Obj::Callback);
                if let Some(s) = c.surfaces.get_mut(&m.id) {
                    s.pending_frames.push(cb);
                }
            }
            (K::Surface, 6) => self.commit(cid, m.id),
            (K::Surface, _) => {}
            (K::Seat, 0) => {
                let v = c.ver(m.id);
                let p = new_obj!(Obj::Pointer);
                c.vers.insert(p, v);
                c.pointers.push(p);
            }
            (K::Seat, 1) => {
                let v = c.ver(m.id);
                let k = new_obj!(Obj::Keyboard);
                c.vers.insert(k, v);
                c.keyboards.push(k);
                // 1 = XKB_V1 (クライアントは libxkbcommon で読む)。0 なら「キーマップなし」
                let format = if self.keymap_size > 0 { 1 } else { 0 };
                c.conn.send(k, 0, &[Arg::U(format), Arg::Fd(self.keymap_fd), Arg::U(self.keymap_size)]);
                // repeat_info は版 4 から
                if v >= 4 {
                    c.conn.send(k, 5, &[Arg::I(25), Arg::I(600)]);
                }
                // すでに作業中の窓なら、すぐ enter
                if let Some(f) = self.focus.filter(|f| f.client == cid) {
                    let s = self.next_serial();
                    let (d, l) = self.mods.mask();
                    let c = self.clients.get_mut(&cid).unwrap();
                    c.conn.send(k, 1, &[Arg::U(s), Arg::O(f.surface), Arg::A(&[])]);
                    c.conn.send(k, 4, &[Arg::U(s), Arg::U(d), Arg::U(0), Arg::U(l), Arg::U(0)]);
                }
            }
            (K::Seat, 3) => self.destroy(cid, m.id),
            (K::Seat, _) => {}
            (K::Keyboard, 0) => {
                let id = m.id;
                c.keyboards.retain(|&k| k != id);
                self.destroy(cid, id);
            }
            (K::Pointer, 1) => {
                let id = m.id;
                c.pointers.retain(|&k| k != id);
                self.destroy(cid, id);
            }
            (K::Pointer, 0) => {
                // set_cursor (serial, surface, hotspot): 消す (surface が 0) のだけをきく。形は aiwm のもののまま
                let (_, sid) = (m.uint(), m.uint());
                if self.ptr_win.is_some_and(|w| w.client == cid) {
                    self.hide_cursor(sid == 0);
                }
            }
            (K::Pointer, _) | (K::Keyboard, _) => {}
            // zwp_relative_pointer_manager_v1: destroy (0)、get_relative_pointer (1)。zwp_relative_pointer_v1: destroy (0)
            (K::RelativeManager | K::Relative | K::ConstraintManager, 0) => self.destroy(cid, m.id),
            (K::RelativeManager, 1) => {
                let (nid, pid) = (m.uint(), m.uint());
                c.objs.insert(nid, Obj::Relative(pid));
            }
            // zwp_pointer_constraints_v1: lock_pointer (1)、confine_pointer (2): (id, surface, pointer, region, lifetime)。
            // region (窓の一部だけ) は見ない
            (K::ConstraintManager, op @ (1 | 2)) => {
                let (nid, sid) = (m.uint(), m.uint());
                let (_, _, life) = (m.uint(), m.uint(), m.uint());
                c.objs.insert(nid, Obj::Constraint);
                c.constraints.insert(nid, Constraint { surface: sid, lock: op == 1, once: life == 1, active: false, hint: None });
                self.constrain();
            }
            // zwp_locked_pointer_v1: destroy (0)、set_cursor_position_hint (1)、set_region (2)。zwp_confined_pointer_v1: destroy (0)、set_region (1)
            (K::Constraint, 0) => {
                let id = m.id;
                let was = c.constraints.remove(&id);
                self.destroy(cid, id);
                if let Some((x, y)) = was.as_ref().filter(|l| l.active && l.lock).and_then(|l| l.hint)
                    && let Some((ox, oy)) = self.surface_origin(self.root_of(cid, was.unwrap().surface))
                {
                    let old = self.ptr;
                    self.ptr = self.on_screen((ox + x as i32, oy + y as i32));
                    self.pointer_moved(old);
                }
            }
            (K::Constraint, 1) => {
                if let Some(l) = c.constraints.get_mut(&m.id).filter(|l| l.lock) {
                    l.hint = Some((m.fixed(), m.fixed()));
                }
            }
            (K::RelativeManager | K::Relative | K::ConstraintManager | K::Constraint, _) => {}
            // 飾りは、何をたのまれても server_side (2)。xdg のほうは xdg_surface.configure といっしょに
            (K::DecorationManager | K::Decoration(_), 0) | (K::KdeDecoration, 0) => self.destroy(cid, m.id),
            (K::DecorationManager, _) => {
                let (nid, top) = (m.uint(), m.uint());
                let Some(Obj::Toplevel(sid)) = c.objs.get(&top) else { return };
                c.objs.insert(nid, Obj::Decoration(*sid));
                c.conn.send(nid, 0, &[Arg::U(2)]);
            }
            (K::Decoration(sid), _) => {
                c.conn.send(m.id, 0, &[Arg::U(2)]);
                if let Some(s) = c.surfaces.get_mut(&sid).filter(|s| s.sent.is_some()) {
                    s.sent = None;
                    resend = true;
                }
            }
            (K::KdeDecorationManager, _) => {
                let nid = new_obj!(Obj::KdeDecoration);
                c.conn.send(nid, 0, &[Arg::U(2)]);
            }
            (K::KdeDecoration, _) => c.conn.send(m.id, 0, &[Arg::U(2)]),
            (K::Output, 0) => self.destroy(cid, m.id),
            (K::Output, _) => {}
            (K::WmBase, 0) => self.destroy(cid, m.id),
            (K::WmBase, 1) => {
                new_obj!(Obj::Positioner(Positioner::default()));
            }
            (K::WmBase, 2) => {
                let nid = m.uint();
                let sid = m.uint();
                c.objs.insert(nid, Obj::XdgSurface(sid));
                if let Some(s) = c.surfaces.get_mut(&sid) {
                    s.xdg = Some(nid);
                }
            }
            (K::WmBase, 3) => c.ponged = m.uint(),
            (K::WmBase, _) => {}
            (K::XdgSurface(_), 0) => self.destroy(cid, m.id),
            (K::XdgSurface(sid), 1) => {
                let nid = m.uint();
                c.objs.insert(nid, Obj::Toplevel(sid));
                if let Some(s) = c.surfaces.get_mut(&sid) {
                    s.toplevel = Some(nid);
                }
            }
            (K::XdgSurface(sid), 2) => {
                // get_popup: 親 (xdg_surface、なくてもよい) と positioner。configure は最初の commit のあとで送る
                let nid = m.uint();
                let (parent, posid) = (m.uint(), m.uint());
                let pos = match c.objs.get(&posid) {
                    Some(Obj::Positioner(p)) => *p,
                    _ => Positioner::default(),
                };
                let psid = match c.objs.get(&parent) {
                    Some(Obj::XdgSurface(p)) => *p,
                    _ => 0,
                };
                if std::env::var_os("AIWM_DEBUG").is_some() {
                    eprintln!("aiwm: popup {} (surface {}) parent {} size {:?} anchor {:?} {} gravity {} offset {:?} adjust {}", nid, sid, psid, pos.size, pos.anchor_rect, pos.anchor, pos.gravity, pos.offset, pos.adjust);
                }
                c.objs.insert(nid, Obj::Popup(sid));
                if let Some(s) = c.surfaces.get_mut(&sid) {
                    s.popup = Some(Popup { id: nid, parent: psid, pos, x: 0, y: 0, configured: false });
                }
                self.popups.push(Win { client: cid, surface: sid });
            }
            (K::XdgSurface(sid), 3) => {
                let g = (m.int(), m.int(), m.int(), m.int());
                if let Some(s) = c.surfaces.get_mut(&sid) {
                    s.geometry = (g.2 > 0 && g.3 > 0).then_some(g);
                }
            }
            (K::XdgSurface(_), _) => {}
            (K::Toplevel(sid), 0) => {
                if let Some(s) = c.surfaces.get_mut(&sid) {
                    s.toplevel = None;
                    s.sent = None;
                }
                self.destroy(cid, m.id);
                self.unmap(Win { client: cid, surface: sid });
            }
            (K::Toplevel(sid), 1) => {
                // set_parent: 親の xdg_toplevel (0 なら親なし)
                let pid = m.uint();
                let psid = match c.objs.get(&pid) {
                    Some(Obj::Toplevel(p)) => Some(*p),
                    _ => None,
                };
                if let Some(s) = c.surfaces.get_mut(&sid) {
                    s.parent_top = psid;
                }
            }
            (K::Toplevel(sid), 2) => {
                let t = m.string();
                if let Some(s) = c.surfaces.get_mut(&sid).filter(|s| s.title != t) {
                    s.title = t;
                    self.mark_titles();
                }
            }
            (K::Toplevel(sid), 3) => {
                let t = m.string();
                let Some(s) = c.surfaces.get_mut(&sid) else { return };
                if s.app_id == t {
                    return;
                }
                eprintln!("aiwm: client {}: app_id \"{}\"", cid, t);
                s.app_id = t;
                // 最初の commit のあとなら、ここで並べる。もう並べた窓で、for_window の決まりに合うようになったら、入れなおす
                let w = Win { client: cid, surface: sid };
                let (waiting, placed) = (s.sent.is_some(), self.ws_of(w).is_some());
                if waiting && self.is_unplaced(w) {
                    self.place_new(w);
                } else if placed && (self.wants_wall(w) || self.wants_float(w) && !self.is_float(w)) {
                    self.unmap(w);
                    self.place_new(w);
                    if !self.walls.contains(&w) {
                        self.place_float(w);
                    }
                }
            }
            (K::Toplevel(sid), op @ (7 | 8)) => {
                // set_max_size (7)、set_min_size (8)
                let wh = (m.int(), m.int());
                if let Some(s) = c.surfaces.get_mut(&sid) {
                    if op == 7 {
                        s.max_size = wh;
                    } else {
                        s.min_size = wh;
                    }
                }
            }
            (K::Toplevel(sid), 9..=12) => {
                // set_maximized (9)、unset_maximized (10)、set_fullscreen (11)、unset_fullscreen (12): 並べかたは aiwm が
                // 決めるので変えないが、xdg-shell の決まりどおり、いまの大きさと状態の configure を送りかえす (Blender は
                // 最大化をたのんだあと、その答えの configure を待つ。来なければ自分で決めた大きさ (画面いっぱい) のまま描く)
                if let Some(s) = c.surfaces.get_mut(&sid) {
                    s.sent = None;
                    resend = true;
                }
            }
            (K::Toplevel(_), _) => {}
            // zwp_text_input_manager_v3: destroy (0)、get_text_input (1: id, seat)
            (K::TextInputManager, 0) => self.destroy(cid, m.id),
            (K::TextInputManager, _) => {
                let tid = new_obj!(Obj::TextInput);
                let _seat = m.uint();
                c.text_inputs.insert(tid, TextInput::default());
                // すでに作業中の窓なら、すぐ enter
                if let Some(f) = self.focus.filter(|f| f.client == cid) {
                    c.conn.send(tid, 0, &[Arg::O(f.surface)]);
                    c.text_inputs.get_mut(&tid).unwrap().entered = Some(f.surface);
                }
            }
            // zwp_text_input_v3: destroy (0)、enable (1)、disable (2)、set_surrounding_text (3)、set_text_change_cause (4)、
            // set_content_type (5)、set_cursor_rectangle (6)、commit (7)。commit までのものは pending に
            (K::TextInput, 0) => {
                let id = m.id;
                c.text_inputs.remove(&id);
                self.destroy(cid, id);
                if self.ti_active == Some((cid, id)) {
                    self.ti_active = None;
                    self.im_deactivate();
                }
            }
            (K::TextInput, 7) => {
                let id = m.id;
                let Some(t) = c.text_inputs.get_mut(&id) else { return };
                t.serial = t.serial.wrapping_add(1);
                if let Some(e) = t.pending_enable.take() {
                    t.enabled = e;
                }
                t.current = t.pending.clone();
                self.ti_commit(cid, id);
            }
            (K::TextInput, op) => {
                let Some(t) = c.text_inputs.get_mut(&m.id) else { return };
                match op {
                    // enable は、まえの set_* をみな忘れる
                    1 => {
                        t.pending_enable = Some(true);
                        t.pending = TiState::default();
                    }
                    2 => t.pending_enable = Some(false),
                    3 => t.pending.surrounding = Some((m.string(), m.uint(), m.uint())),
                    4 => t.pending.cause = m.uint(),
                    5 => t.pending.content = (m.uint(), m.uint()),
                    6 => t.pending.rect = (m.int(), m.int(), m.int(), m.int()),
                    _ => {}
                }
            }
            // zwp_input_method_manager_v2: get_input_method (0: seat, id)、destroy (1)
            (K::ImManager, 0) => {
                let _seat = m.uint();
                let nid = m.uint();
                c.objs.insert(nid, Obj::InputMethod);
                if self.im.is_some() {
                    // 入力メソッドはひとつだけ (あとのものは使えない)
                    c.conn.send(nid, 6, &[]);
                    return;
                }
                self.im = Some(Im { client: cid, id: nid, grab: None, popups: vec![], active: false, commit: None, preedit: None, delete: (0, 0), draft: None });
                // もう入力欄が enable されていれば、すぐつなぐ
                if self.ti_active.is_some() {
                    self.im_send_state(true);
                }
            }
            (K::ImManager, _) => self.destroy(cid, m.id),
            // zwp_input_method_v2: commit_string (0)、set_preedit_string (1)、delete_surrounding_text (2)、commit (3)、
            // get_input_popup_surface (4)、grab_keyboard (5)、destroy (6)
            (K::InputMethod, op) => {
                let id = m.id;
                let mine = self.im.as_ref().is_some_and(|im| im.client == cid && im.id == id);
                match op {
                    0 => {
                        let t = m.string();
                        if let Some(im) = self.im.as_mut().filter(|_| mine) {
                            im.commit = Some(t);
                        }
                    }
                    1 => {
                        let p = (m.string(), m.int(), m.int());
                        if let Some(im) = self.im.as_mut().filter(|_| mine) {
                            im.preedit = Some(p);
                        }
                    }
                    2 => {
                        let d = (m.uint(), m.uint());
                        if let Some(im) = self.im.as_mut().filter(|_| mine) {
                            im.delete = d;
                        }
                    }
                    3 if mine => self.im_commit(),
                    4 => {
                        let nid = m.uint();
                        let sid = m.uint();
                        c.objs.insert(nid, Obj::ImPopup(sid));
                        if let Some(s) = c.surfaces.get_mut(&sid) {
                            s.im_popup = true;
                        }
                        if let Some(im) = self.im.as_mut().filter(|_| mine) {
                            im.popups.push((nid, sid));
                        }
                        self.im_popup_rect();
                    }
                    5 => {
                        let nid = m.uint();
                        c.objs.insert(nid, Obj::ImGrab);
                        if !mine {
                            return;
                        }
                        // つかんだキーボードの配列とくり返しと、いまの修飾キー
                        let format = if self.keymap_size > 0 { 1 } else { 0 };
                        c.conn.send(nid, 0, &[Arg::U(format), Arg::Fd(self.keymap_fd), Arg::U(self.keymap_size)]);
                        c.conn.send(nid, 3, &[Arg::I(25), Arg::I(600)]);
                        let (d, l) = self.mods.mask();
                        let serial = self.next_serial();
                        let c = self.clients.get_mut(&cid).unwrap();
                        c.conn.send(nid, 2, &[Arg::U(serial), Arg::U(d), Arg::U(0), Arg::U(l), Arg::U(0)]);
                        if let Some(im) = self.im.as_mut() {
                            im.grab = Some(nid);
                        }
                    }
                    6 => {
                        self.destroy(cid, id);
                        if mine {
                            self.im = None;
                            self.mark_all();
                        }
                    }
                    _ => {}
                }
            }
            // zwp_input_popup_surface_v2: destroy (0)
            (K::ImPopup(sid), _) => {
                let id = m.id;
                if let Some(s) = c.surfaces.get_mut(&sid) {
                    s.im_popup = false;
                }
                self.destroy(cid, id);
                if let Some(im) = self.im.as_mut().filter(|im| im.client == cid) {
                    im.popups.retain(|p| p.0 != id);
                }
                self.mark_all();
            }
            // zwp_input_method_keyboard_grab_v2: release (0)
            (K::ImGrab, _) => {
                let id = m.id;
                self.destroy(cid, id);
                if let Some(im) = self.im.as_mut().filter(|im| im.client == cid && im.grab == Some(id)) {
                    im.grab = None;
                }
            }
            // zwp_virtual_keyboard_manager_v1: create_virtual_keyboard (0: seat, id)
            (K::VkManager, _) => {
                let _seat = m.uint();
                let nid = m.uint();
                c.objs.insert(nid, Obj::VirtualKeyboard);
            }
            // zwp_virtual_keyboard_v1: keymap (0)、key (1)、modifiers (2)、destroy (3)。入力メソッドのキーは、つかんだもののもどし
            // なので作業中の窓へ。ほか (aikey など) のキーは、キーボードのものと同じにあつかう (bindsym も入力メソッドも。sway と同じ。
            // 押しっぱなしのくり返しは state 2 で、修飾キーはキーからわかるので modifiers は見ない)。
            // 配列は aiwm のもの (入力メソッドはつかんだキーボードの配列をそのまま渡してくる) なので、送られたものは使わない
            (K::VirtualKeyboard, 0) => {
                if let Some(fd) = c.conn.take_fd() {
                    unsafe { libc::close(fd) };
                }
            }
            (K::VirtualKeyboard, 1) => {
                let (time, key, state) = (m.uint(), m.uint(), m.uint());
                if self.im.as_ref().is_some_and(|im| im.client == cid) {
                    self.focus_send(3, &[time, key, state]);
                } else if key < 0x100 {
                    let code = key as u16;
                    if state < 2 {
                        c.vk_down.retain(|k| *k != code);
                    }
                    if state == 1 {
                        c.vk_down.push(code);
                    }
                    self.key(code, state as i32);
                }
            }
            (K::VirtualKeyboard, 2) => {
                let v = [m.uint(), m.uint(), m.uint(), m.uint()];
                if self.im.as_ref().is_some_and(|im| im.client == cid) {
                    self.focus_send(4, &v);
                }
            }
            (K::VirtualKeyboard, _) => {
                let held = std::mem::take(&mut c.vk_down);
                self.destroy(cid, m.id);
                held.into_iter().for_each(|code| self.key(code, 0));
            }
            #[allow(unreachable_patterns)]
            _ => {
                eprintln!("aiwm: client {}: unknown request {} on {}", cid, m.op, m.id);
            }
        }
        if resend {
            self.relayout();
        }
    }

    // ---- クリップボード ----

    /// クリップボードの中身を持つものを変える (None は空)。前のもとには cancelled、みなに新しいものを知らせる
    fn select(&mut self, to: Option<(usize, u32)>) {
        if to.is_some() && to == self.selection.as_ref().map(|s| (s.client, s.source)) {
            return;
        }
        if let Some(old) = self.selection.take() {
            self.cancel(old.client, old.source);
        }
        self.turn = self.turn.wrapping_add(1);
        self.selection = to.and_then(|(client, source)| match self.clients.get(&client)?.objs.get(&source)? {
            Obj::Source { mimes, .. } => Some(Selection { client, source, mimes: mimes.clone(), turn: self.turn }),
            _ => None,
        });
        for id in self.clients.keys().copied().collect::<Vec<_>>() {
            self.offer(id, None);
        }
    }

    /// もとに、もう使わないと言う: wl_data_source の cancelled (2) か ext_data_control_source_v1 の cancelled (1)
    fn cancel(&mut self, cid: usize, source: u32) {
        let Some(c) = self.clients.get_mut(&cid) else { return };
        if let Some(&Obj::Source { control, .. }) = c.objs.get(&source) {
            c.conn.send(source, if control { 1 } else { 2 }, &[]);
        }
    }

    /// いまのクリップボードを知らせる (only ならその device だけ)。wl_data_device には、作業中の窓のクライアントのときだけ
    fn offer(&mut self, cid: usize, only: Option<u32>) {
        let here = self.focus.is_some_and(|f| f.client == cid);
        let Some(c) = self.clients.get_mut(&cid) else { return };
        for (control, dev) in c.devices.clone() {
            if only.is_some_and(|o| o != dev) || !(control || here) {
                continue;
            }
            // data_offer (0) で作り、offer (0) で形を並べてから、selection (wl_data_device は 5、ext_data_control_device_v1 は 1)
            let id = self.selection.as_ref().map_or(0, |s| {
                let id = c.make(Obj::Offer { control, turn: s.turn });
                c.conn.send(dev, 0, &[Arg::O(id)]);
                s.mimes.iter().for_each(|m| c.conn.send(id, 0, &[Arg::S(m)]));
                id
            });
            c.conn.send(dev, if control { 1 } else { 5 }, &[Arg::O(id)]);
        }
    }

    /// 中身をくださいと言われた: 持っているクライアントに、書く口 (fd) を渡す。もう古いものなら閉じるだけ (相手には空に見える)
    fn receive(&mut self, turn: u32, mime: &str, fd: OwnedFd) {
        let Some(s) = self.selection.as_ref().filter(|s| s.turn == turn && s.mimes.iter().any(|m| m == mime)) else { return };
        let Some(c) = self.clients.get_mut(&s.client) else { return };
        let Some(&Obj::Source { control, .. }) = c.objs.get(&s.source) else { return };
        // send: wl_data_source は 1、ext_data_control_source_v1 は 0
        c.conn.send_fd(s.source, if control { 0 } else { 1 }, &[Arg::S(mime)], fd);
    }

    // ---- 窓の一覧 (zwlr_foreign_toplevel_manager_v1) ----

    /// 見ているクライアントに、増えた窓、なくなった窓、変わったこと (名前、app_id、作業中か) を知らせる
    fn tell_windows(&mut self) {
        if self.clients.values().all(|c| c.watching.is_none()) {
            return;
        }
        let wins = self.spaces.values().flat_map(|s| s.wins.iter().chain(&s.floats)).chain(&self.walls);
        let now: Vec<(Win, String, String, bool)> = wins
            .filter_map(|w| {
                let s = self.clients.get(&w.client)?.surfaces.get(&w.surface)?;
                Some((*w, s.title.clone(), s.app_id.clone(), self.focus == Some(*w)))
            })
            .collect();
        for c in self.clients.values_mut() {
            let Some(manager) = c.watching else { continue };
            let gone = |t: &Told| !now.iter().any(|n| n.0 == t.win);
            for t in c.windows.iter().filter(|t| gone(t)) {
                c.conn.send(t.id, 6, &[]);
            }
            c.windows.retain(|t| !gone(t));
            for (win, title, app_id, active) in &now {
                let i = c.windows.iter().position(|t| t.win == *win).unwrap_or_else(|| {
                    let id = c.make(Obj::Window);
                    c.conn.send(manager, 0, &[Arg::O(id)]);
                    // 名前はまだ伝えていない (かならず伝わるように、ありえない名前に)
                    c.windows.push(Told { id, win: *win, title: "\0".into(), app_id: "\0".into(), active: !active });
                    c.windows.len() - 1
                });
                let t = &mut c.windows[i];
                // title (0)、app_id (1)、state (4: activated は 2)、done (5)
                let mut news = false;
                if t.title != *title {
                    c.conn.send(t.id, 0, &[Arg::S(title)]);
                    t.title = title.clone();
                    news = true;
                }
                if t.app_id != *app_id {
                    c.conn.send(t.id, 1, &[Arg::S(app_id)]);
                    t.app_id = app_id.clone();
                    news = true;
                }
                if t.active != *active {
                    c.conn.send(t.id, 4, &[Arg::A(if *active { &[2, 0, 0, 0] } else { &[] })]);
                    t.active = *active;
                    news = true;
                }
                if news {
                    c.conn.send(t.id, 5, &[]);
                }
            }
        }
    }

    // ---- 入力メソッド ----

    /// 入力欄の commit: 作業中の窓の enable した入力欄なら入力メソッドにつなぎ (activate)、いまの中身を送る。
    /// disable したらはなす (deactivate)
    fn ti_commit(&mut self, cid: usize, id: u32) {
        let Some(t) = self.clients.get(&cid).and_then(|c| c.text_inputs.get(&id)) else { return };
        let here = t.enabled && t.entered.is_some() && self.focus.is_some_and(|f| f.client == cid && t.entered == Some(f.surface));
        let was = self.ti_active == Some((cid, id));
        if here {
            if !was {
                // ほかの入力欄がつないでいたら、そちらをはなしてから
                if self.ti_active.is_some() {
                    self.im_deactivate();
                }
                self.ti_active = Some((cid, id));
            }
            self.im_send_state(!was);
            self.im_popup_rect();
        } else if was {
            self.ti_active = None;
            self.im_deactivate();
        }
    }

    /// 入力メソッドへ入力欄の中身 (surrounding_text、text_change_cause、content_type) と done。activate なら先に activate
    fn im_send_state(&mut self, activate: bool) {
        let Some((tc, tid)) = self.ti_active else { return };
        let Some(st) = self.clients.get(&tc).and_then(|c| c.text_inputs.get(&tid)).map(|t| t.current.clone()) else { return };
        let Some(im) = self.im.as_mut() else { return };
        if activate {
            im.active = true;
        } else if !im.active {
            return;
        }
        let Some(c) = self.clients.get_mut(&im.client) else { return };
        if activate {
            c.conn.send(im.id, 0, &[]);
        }
        if let Some((text, cursor, anchor)) = &st.surrounding {
            c.conn.send(im.id, 2, &[Arg::S(text), Arg::U(*cursor), Arg::U(*anchor)]);
        }
        c.conn.send(im.id, 3, &[Arg::U(st.cause)]);
        c.conn.send(im.id, 4, &[Arg::U(st.content.0), Arg::U(st.content.1)]);
        c.conn.send(im.id, 5, &[]);
    }

    /// 入力メソッドを入力欄からはなす (deactivate と done)。候補の窓も消える
    fn im_deactivate(&mut self) {
        let Some(im) = self.im.as_mut() else { return };
        if !std::mem::take(&mut im.active) {
            return;
        }
        im.commit = None;
        im.preedit = None;
        im.draft = None;
        im.delete = (0, 0);
        if let Some(c) = self.clients.get_mut(&im.client) {
            c.conn.send(im.id, 1, &[]);
            c.conn.send(im.id, 5, &[]);
        }
        self.mark_all();
    }

    /// 入力メソッドの commit: ためたもの (下書き、確定した字、消すまわりの字) を入力欄へ送り、done (serial は入力欄の commit の数)
    fn im_commit(&mut self) {
        let before = self.draft_rect();
        let Some(im) = self.im.as_mut() else { return };
        let commit = im.commit.take();
        let preedit = im.preedit.take();
        let delete = std::mem::take(&mut im.delete);
        if !im.active {
            return;
        }
        im.draft = preedit.clone().filter(|p| !p.0.is_empty());
        let after = self.draft_rect();
        for r in [before, after].into_iter().flatten() {
            self.mark_rect(r);
        }
        if before.map(|r| (r.x, r.y)) != after.map(|r| (r.x, r.y)) {
            self.im_popup_rect();
        }
        let Some((tc, tid)) = self.ti_active else { return };
        let Some(c) = self.clients.get_mut(&tc) else { return };
        let Some(serial) = c.text_inputs.get(&tid).map(|t| t.serial) else { return };
        if let Some((text, b, e)) = &preedit {
            c.conn.send(tid, 2, &[Arg::S(text), Arg::I(*b), Arg::I(*e)]);
        }
        if let Some(text) = &commit {
            c.conn.send(tid, 3, &[Arg::S(text)]);
        }
        if delete != (0, 0) {
            c.conn.send(tid, 4, &[Arg::U(delete.0), Arg::U(delete.1)]);
        }
        c.conn.send(tid, 5, &[Arg::U(serial)]);
    }

    /// つないでいる入力欄の窓と、そのカーソル (surface の中)。場所を言わない (set_cursor_rectangle がない) なら None
    fn ti_caret(&self) -> Option<(Win, Option<(i32, i32, i32, i32)>)> {
        self.im.as_ref().filter(|im| im.active)?;
        let (tc, tid) = self.ti_active?;
        let f = self.focus.filter(|f| f.client == tc)?;
        let r = self.clients.get(&tc)?.text_inputs.get(&tid)?.current.rect;
        Some((f, Some(r).filter(|r| *r != (0, 0, 0, 0))))
    }

    /// 場所を言わない入力欄のかわりのカーソル: 下書きを描く四角と、押したところの上に出すか。Unreal Engine の Linux 版など、
    /// 確定した字しか見ないもののため。押したところのすぐ上 (上になければ下) に、まだ押していなければ窓の下のほうに
    fn draft_place(&self, f: Win) -> Option<(Rect, bool)> {
        let s = self.im.as_ref()?.draft.as_ref().map_or("", |d| &d.0);
        let full = self.text.as_ref()?.width(s, DRAFT_SIZE) + 2 * DRAFT_PAD + 2;
        let (x, y, middle) = match self.clicked.filter(|c| c.0 == f) {
            Some((_, x, y)) => {
                let (ox, oy) = self.surface_origin(f)?;
                (ox + x, oy + y, false)
            }
            None => {
                let r = self.rect_of(f)?;
                (r.x + r.w / 2, r.y + r.h * 3 / 4, true)
            }
        };
        let o = self.outs[self.out_at(x, y)].rect;
        let w = full.min(o.w - 2 * DRAFT_GAP);
        let up = y - DRAFT_GAP - DRAFT_H >= o.y + BAR_H;
        let top = if up { y - DRAFT_GAP - DRAFT_H } else { y + DRAFT_GAP };
        Some((o.hold(Rect { x: if middle { x - w / 2 } else { x }, y: top, w, h: DRAFT_H }), up))
    }

    /// 下書きをかわりに描く四角 (場所を言わない入力欄に、下書きがあるとき)
    fn draft_rect(&self) -> Option<Rect> {
        let (f, _) = self.ti_caret().filter(|c| c.1.is_none())?;
        self.im.as_ref()?.draft.as_ref()?;
        Some(self.draft_place(f)?.0)
    }

    /// 下書きを描く: 下線と、注目のところ (変換している文節) の太い下線か、カーソル
    fn draw_draft(&mut self) {
        let Some(r) = self.draft_rect() else { return };
        let Some((s, b, e)) = self.im.as_ref().and_then(|im| im.draft.clone()) else { return };
        let Some(t) = self.text.take() else { return };
        text::round(&mut self.fb, (r.x, r.y, r.w, r.h), RADIUS, LINE, 255);
        text::round(&mut self.fb, (r.x + 1, r.y + 1, r.w - 2, r.h - 2), RADIUS - 1, DRAFT_BG, 255);
        let (s, at) = fit_draft(&s, b, e, r.w - 2 * DRAFT_PAD, |s| t.width(s, DRAFT_SIZE));
        let (x, base) = (r.x + 1 + DRAFT_PAD, r.y + 25);
        t.draw(&mut self.fb, s, x, base, DRAFT_SIZE, FG);
        text::round(&mut self.fb, (x, base + 5, t.width(s, DRAFT_SIZE), 1), 0, DIM, 255);
        if let Some((b, e)) = at {
            let (l, w) = (x + t.width(&s[..b], DRAFT_SIZE), t.width(&s[b..e], DRAFT_SIZE));
            let mark = if w > 0 { (l, base + 4, w, 3) } else { (l, r.y + 9, 2, r.h - 18) };
            text::round(&mut self.fb, mark, 0, FOCUS, 255);
        }
        self.text = Some(t);
    }

    /// 候補の窓を出すところ: (入力メソッドのクライアント, surface, 画面の x, y) と、入力欄のカーソル (画面の四角)。
    /// 入力欄のカーソルのすぐ下 (はみ出すなら上)。下書きをかわりに描いていれば、押したところをかくさないほう
    fn im_popup_place(&self) -> Option<(usize, u32, i32, i32, Rect)> {
        let im = self.im.as_ref()?;
        let (f, caret) = self.ti_caret()?;
        let (cur, gap, up) = match caret {
            Some((rx, ry, rw, rh)) => {
                let (ox, oy) = self.surface_origin(f)?;
                (Rect { x: ox + rx, y: oy + ry, w: rw.max(1), h: rh.max(1) }, 0, false)
            }
            None => {
                let (r, up) = self.draft_place(f)?;
                (r, PANEL_GAP, up)
            }
        };
        let ic = self.clients.get(&im.client)?;
        let &(_, sid) = im.popups.iter().find(|p| ic.surfaces.get(&p.1).is_some_and(|s| s.iw > 0))?;
        let s = &ic.surfaces[&sid];
        let (pw, ph) = (s.iw as i32, s.ih as i32);
        let o = self.outs[self.out_at(cur.x, cur.y)].rect;
        let (over, under) = (cur.y - gap - ph, cur.y + cur.h + gap);
        let y = if over >= o.y && (up || under + ph > o.y + o.h) { over } else { under };
        let at = o.hold(Rect { x: cur.x, y, w: pw, h: ph });
        Some((im.client, sid, at.x, at.y, cur))
    }

    /// 候補の窓に、入力欄のカーソルがどこか (候補の窓から見た四角) を知らせる
    fn im_popup_rect(&mut self) {
        let Some((ic, _, x, y, cur)) = self.im_popup_place() else { return };
        // 出ている候補の窓が動くかもしれない (前の場所も描きなおす)
        self.mark_all();
        let popups = self.im.as_ref().map(|im| im.popups.clone()).unwrap_or_default();
        let Some(c) = self.clients.get_mut(&ic) else { return };
        for (pid, _) in popups {
            c.conn.send(pid, 0, &[Arg::I(cur.x - x), Arg::I(cur.y - y), Arg::I(cur.w), Arg::I(cur.h)]);
        }
    }

    /// 仮想キーボードのキー (op 3: time, key, state) や修飾キー (op 4: depressed, latched, locked, group) を作業中の窓へ
    fn focus_send(&mut self, op: u16, v: &[u32]) {
        let Some(f) = self.focus else { return };
        let serial = self.next_serial();
        let Some(c) = self.clients.get_mut(&f.client) else { return };
        let mut args = vec![Arg::U(serial)];
        args.extend(v.iter().map(|&x| Arg::U(x)));
        for k in c.keyboards.clone() {
            c.conn.send(k, op, &args);
        }
    }

    /// 入力メソッドがつかんでいるキーボード: (クライアント, zwp_input_method_keyboard_grab_v2)
    fn im_grab(&self) -> Option<(usize, u32)> {
        self.im.as_ref().and_then(|im| im.grab.map(|g| (im.client, g)))
    }

    /// クライアントが消したもの: delete_id を返す
    fn destroy(&mut self, cid: usize, id: u32) {
        let c = self.clients.get_mut(&cid).unwrap();
        c.objs.remove(&id);
        c.vers.remove(&id);
        if id < SERVER_IDS {
            c.conn.send(1, 1, &[Arg::U(id)]);
        }
    }

    fn commit(&mut self, cid: usize, sid: u32) {
        let c = self.clients.get_mut(&cid).unwrap();
        let Some(s) = c.surfaces.get_mut(&sid) else { return };
        let (acquire, release) = (s.acquire.take(), s.release.take());
        let mut q = Commit { content: None, frames: std::mem::take(&mut s.pending_frames), feedback: std::mem::take(&mut s.pending_feedback), words: s.pending_words.take(), wait: None };
        if let Some(bid) = s.pending.take() {
            q.content = match c.objs.get(&bid) {
                Some(Obj::Buffer(b)) => Some(Content::Shm(bid, b.clone())),
                Some(Obj::GpuBuffer(d)) => {
                    if s.sync && (acquire.is_none() || release.is_none()) {
                        eprintln!("aiwm: client {}: a buffer without its acquire or release point (closing it)", cid);
                        c.dead = true;
                        return;
                    }
                    q.wait = match &acquire {
                        Some((t, p)) => t.wait(*p),
                        // implicit sync: dma-buf は、描き終わると読める
                        None => Some(&d.d.fd).filter(|fd| !readable(fd.as_raw_fd())).and_then(|fd| fd.try_clone().ok()),
                    };
                    Some(Content::Gpu(Rc::new(Shown { dma: d.clone(), release, from: (cid, bid), freed: self.freed.clone() })))
                }
                _ => Some(Content::Empty),
            };
        }
        s.queue.push_back(q);
        self.drain(cid, sid);
    }

    /// GPU が描き終わった commit を、前から順に中身にする
    fn drain(&mut self, cid: usize, sid: u32) {
        loop {
            let Some(s) = self.clients.get_mut(&cid).and_then(|c| c.surfaces.get_mut(&sid)) else { return };
            if s.queue.front().is_none_or(|q| q.wait.as_ref().is_some_and(|fd| !readable(fd.as_raw_fd()))) {
                return;
            }
            let q = s.queue.pop_front().unwrap();
            self.apply(cid, sid, q);
        }
    }

    fn apply(&mut self, cid: usize, sid: u32, q: Commit) {
        let out = self.out_of(cid, sid);
        let c = self.clients.get_mut(&cid).unwrap();
        let Some(s) = c.surfaces.get_mut(&sid) else { return };
        self.outs[out].frames.extend(q.frames.into_iter().map(|cb| (cid, cb)));
        // まだ出していない前の中身は、もう出ない: discarded (2)
        if q.content.is_some() {
            for f in self.outs.iter_mut().flat_map(|o| o.feedback.extract_if(.., |f| f.0 == cid && f.1 == sid)) {
                c.conn.send(f.2, 2, &[]);
                c.conn.send(1, 1, &[Arg::U(f.2)]);
                c.objs.remove(&f.2);
            }
        }
        self.outs[out].feedback.extend(q.feedback.into_iter().map(|f| (cid, sid, f)));
        if q.words.is_some() {
            s.words = q.words;
        }
        let now = wl::now_ms();
        let watched = self.feel.on(now);
        // plane の窓の中身だけが変わるか (枠や、ほかの絵はそのまま)
        let mut same = self.outs.iter().any(|o| o.shows(cid, sid));
        match q.content {
            None => {}
            Some(Content::Empty) => {
                s.image.clear();
                (s.iw, s.ih, s.gpu, same) = (0, 0, None, false);
            }
            Some(Content::Shm(bid, b)) => {
                // 見ているあいだは、前の絵とくらべる (feel.rs)
                if watched {
                    std::mem::swap(&mut s.image, &mut self.feel.spare);
                } else if !self.feel.spare.is_empty() {
                    self.feel.spare = vec![];
                }
                if b.copy(&mut s.image) {
                    if watched {
                        let at = feel::diff(if s.iw == b.w { &self.feel.spare } else { &[] }, &s.image, b.w);
                        if !at.is_empty() {
                            self.feel.changed((cid, sid), at, now);
                        }
                    }
                    (s.iw, s.ih, s.opaque, s.gpu, same) = (b.w, b.h, b.format != 0, None, false);
                } else {
                    eprintln!("aiwm: client {}: the shm pool is too small for the buffer {} (closing it)", cid, bid);
                    c.dead = true;
                    return;
                }
                // 待っているあいだに消されていなければ
                if matches!(c.objs.get(&bid), Some(Obj::Buffer(_))) {
                    c.conn.send(bid, 0, &[]);
                }
            }
            Some(Content::Gpu(g)) => {
                let (w, h) = (g.dma.d.w as usize, g.dma.d.h as usize);
                same &= (s.iw, s.ih) == (w, h) && g.dma.opaque && s.gpu.is_some();
                (s.iw, s.ih, s.opaque, s.loaded) = (w, h, g.dma.opaque, false);
                s.gpu = Some(g);
                if watched {
                    self.feel.drew((cid, sid));
                }
            }
        }
        if s.im_popup {
            // 候補の窓: 出すところは入力欄のカーソルで決まる (render)
            self.mark_all();
            return;
        }
        let is_top = s.toplevel.is_some();
        let w = Win { client: cid, surface: sid };
        if let Some(p) = s.popup {
            if std::env::var_os("AIWM_DEBUG").is_some() {
                eprintln!("aiwm: popup surface {} commit {}x{} configured {}", sid, s.iw, s.ih, p.configured);
            }
            if !p.configured {
                self.configure_popup(cid, sid);
            }
            self.mark_all();
            // 出てきた popup がポインタの下なら、そちらに enter
            if self.ptr_shown {
                self.pointer_moved(self.ptr);
            }
            return;
        }
        // まだ app_id も絵もない窓は、大きさをまかせる (0x0) configure だけ返して、どこに入れるかは、どちらかが来てから決める。SDL は
        // はじめの configure のあとで app_id を言うので、先に並べると、あとで for_window の決まりで大きさが変わってしまう
        let blank = is_top && s.app_id.is_empty() && s.iw == 0;
        let new = is_top && self.is_unplaced(w);
        if new && blank {
            let serial = self.next_serial();
            let c = self.clients.get_mut(&cid).unwrap();
            let s = c.surfaces.get_mut(&sid).unwrap();
            if let (Some(top), Some(xdg), None) = (s.toplevel, s.xdg, s.sent) {
                s.sent = Some((0, 0, false, false, 0));
                c.conn.send(top, 0, &[Arg::I(0), Arg::I(0), Arg::A(&[])]);
                c.conn.send(xdg, 0, &[Arg::U(serial)]);
            }
        } else if new {
            self.place_new(w);
        } else {
            if self.is_float(w) && !self.float_at.contains_key(&(cid, sid)) {
                // 最初の絵: 大きすぎれば縮めてもらい (relayout)、真ん中に置く
                self.relayout();
                self.place_float(w);
            }
            if same {
                // はみ出して見えているほかのモニターでは、写しているので描きなおす
                let r = self.rect_of(self.root_of(cid, sid));
                for o in &mut self.outs {
                    if o.shows(cid, sid) {
                        o.fresh = true;
                    } else if let Some(r) = r {
                        o.mark(r);
                    }
                }
            } else if self.is_float(w) || self.is_panel(w) || self.cards.contains(&w) {
                // 浮いた窓は大きさが変わるかもしれない (前の大きさのところも描きなおす)
                self.mark_all();
            } else {
                self.mark_surface(cid, sid);
            }
        }
    }

    /// まだどこにも入れていない窓 (閉じてもらっているパネルは、もう入れない)
    fn is_unplaced(&self, w: Win) -> bool {
        self.ws_of(w).is_none() && !self.walls.contains(&w) && !self.is_panel(w) && !self.cards.contains(&w) && !self.closing.contains(&w)
    }

    /// 新しい窓を、壁紙の層か、浮いた窓か、今のワークスペースの並びに入れる
    fn place_new(&mut self, w: Win) {
        if self.wants_card(w) {
            // 知らせ: 右上に置くだけ。キーボードも、出ているパネルも、そのまま
            self.cards.push(w);
            self.relayout();
            return;
        }
        if let Some(item) = self.item_of(w) {
            // バーのアイコンのパネル: 前のものがあれば閉じて、キーボードもそちらへ
            self.close_panel();
            let out = self.opening.take().filter(|o| o.0 == item).map_or(self.at, |o| o.1);
            if self.bar_rect(out).is_some() {
                self.panel = Some(Panel { win: w, item, out });
                self.set_focus(Some(w));
                self.relayout();
            } else {
                self.ask_close(w);
                self.closing.push(w);
            }
            return;
        }
        self.close_panel();
        if self.wants_wall(w) {
            // 画面いっぱいで、いちばん下。作業中の窓は変えない (中に入っているときは、新しいほうへ)
            self.walls.push(w);
            if self.in_wall() {
                self.set_focus(Some(w));
            }
            self.relayout();
            return;
        }
        let (float, focus) = (self.wants_float(w), self.focus);
        // ダイアログは、見えている親の窓のモニターに
        let parent = self.clients[&w.client].surfaces.get(&w.surface).and_then(|s| s.parent_top);
        if let Some((i, _)) = parent.and_then(|p| self.seen(Win { client: w.client, surface: p })) {
            self.at = i;
        }
        let ws = self.cur_ws();
        if float {
            // ダイアログなど。場所は絵が来てから (place_float)
            ws.floats.push(w);
        } else {
            // 作業中の窓のうしろに
            let at = focus.and_then(|f| ws.wins.iter().position(|x| *x == f)).map_or(ws.wins.len(), |i| i + 1);
            ws.wins.insert(at, w);
        }
        ws.fullscreen = None;
        self.set_focus(Some(w));
        self.relayout();
    }

    /// 新しい窓を浮かせるか: いつも浮くものか、for_window で決めた app_id (そのワークスペースを tiling で並べているときは、並べる)
    fn wants_float(&self, w: Win) -> bool {
        let Some(s) = self.clients.get(&w.client).and_then(|c| c.surfaces.get(&w.surface)) else { return false };
        let n = self.ws_of(w).unwrap_or(self.outs[self.at].ws);
        self.always_floats(w) || named(&self.config.float_apps, &s.app_id) && !self.spaces.get(&n).is_some_and(|s| s.tiled)
    }

    /// いつも浮く窓: 親がある (ダイアログ)、大きさが決まっている、場所を言った
    fn always_floats(&self, w: Win) -> bool {
        let Some(s) = self.clients.get(&w.client).and_then(|c| c.surfaces.get(&w.surface)) else { return false };
        s.parent_top.is_some() || (s.min_size.0 > 0 && s.min_size == s.max_size) || s.place.is_some()
    }

    /// 新しい窓を壁紙の層に置くか (for_window で決めた app_id。その窓のダイアログはふつうに浮かせる)
    fn wants_wall(&self, w: Win) -> bool {
        let Some(s) = self.clients.get(&w.client).and_then(|c| c.surfaces.get(&w.surface)) else { return false };
        s.parent_top.is_none() && named(&self.config.wall_apps, &s.app_id)
    }

    /// バーのアイコンのパネルなら、どのアイコンか (app_id で)
    fn item_of(&self, w: Win) -> Option<usize> {
        let s = self.clients.get(&w.client)?.surfaces.get(&w.surface)?;
        self.items.iter().position(|i| i.name == s.app_id && s.parent_top.is_none())
    }

    fn is_panel(&self, w: Win) -> bool {
        self.panel.is_some_and(|p| p.win == w)
    }

    /// バーのアイコンのプログラムの知らせの窓か (app_id が「名前.card」)
    fn wants_card(&self, w: Win) -> bool {
        let Some(s) = self.clients.get(&w.client).and_then(|c| c.surfaces.get(&w.surface)) else { return false };
        s.parent_top.is_none() && s.app_id.strip_suffix(".card").is_some_and(|n| self.items.iter().any(|i| i.name == n))
    }

    /// 知らせの窓の列の幅 (see の card_width。ainotify は、カードをこれより大きくしない)
    fn card_width(&self) -> i32 {
        let w = self.outs.first().map_or(0, |o| o.rect.w);
        CARD_W.max(w / 3).min(w - 2 * PANEL_GAP).max(0)
    }

    /// 知らせの窓の場所: 1 つ目のモニターの右の列 (幅は card_width まで。上はバーが上ならその下、下は画面の下かバーの上まで)。
    /// いくつもあれば、下へ並べる。列からはみ出すところは出さず、入らない窓は出さない
    fn card_rect(&self, w: Win) -> Option<Rect> {
        let o = self.outs.first()?.rect;
        let bar = self.bar_rect(0).filter(|_| !self.full(0));
        let mut y = match bar {
            Some(b) if b.y == o.y => b.y + b.h + PANEL_GAP,
            _ => o.y + PANEL_GAP,
        };
        let bottom = match bar {
            Some(b) if b.y > o.y => b.y - PANEL_GAP,
            _ => o.y + o.h - PANEL_GAP,
        };
        for &c in &self.cards {
            let (cw, ch) = self.float_size(c);
            let (cw, ch) = (cw.min(self.card_width()), ch.min(bottom - y));
            if cw <= 0 || ch <= 0 {
                return None;
            }
            if c == w {
                return Some(Rect { x: o.x + o.w - cw - PANEL_GAP, y, w: cw, h: ch });
            }
            y += ch + PANEL_GAP;
        }
        None
    }

    /// パネルの場所: アイコンの真下 (バーが下なら真上) で、画面の中
    fn panel_rect(&self, p: Panel) -> Option<Rect> {
        let (b, i) = (self.bar_rect(p.out)?, self.item_rects(p.out).into_iter().find(|(n, _)| *n == p.item).map(|(_, r)| r));
        let (w, h) = self.float_size(p.win);
        let (mid, o) = (i.map_or(b.x + b.w, |r| r.x + r.w / 2), self.outs[p.out].rect);
        let room = Rect { x: b.x + PANEL_GAP, y: o.y, w: b.w - 2 * PANEL_GAP, h: o.h };
        let x = room.hold(Rect { x: mid - w / 2, y: o.y, w, h }).x;
        Some(Rect { x, y: if b.y == o.y { b.y + b.h + PANEL_GAP } else { b.y - PANEL_GAP - h }, w, h })
    }

    /// 出ているパネルを片づける (閉じてもらい、待たずに消す)
    fn close_panel(&mut self) {
        let Some(p) = self.panel else { return };
        self.ask_close(p.win);
        self.closing.push(p.win);
        self.drop_panel();
    }

    /// パネルがなくなった: キーボードは前の窓へ
    fn drop_panel(&mut self) {
        let Some(p) = self.panel.take() else { return };
        self.ptr_win = self.ptr_win.filter(|w| *w != p.win);
        // (つながりが切れたのなら、focus はもう None)
        if self.focus.is_none_or(|f| f == p.win) {
            let f = self.cur_ws().focus;
            self.set_focus(f);
        }
        self.mark_all();
        if self.ptr_shown {
            self.pointer_moved(self.ptr);
        }
    }

    /// 窓に、閉じてもらう (xdg_toplevel.close)
    fn ask_close(&mut self, w: Win) {
        if let Some(c) = self.clients.get_mut(&w.client)
            && let Some(top) = c.surfaces.get(&w.surface).and_then(|s| s.toplevel)
        {
            c.conn.send(top, 1, &[]);
        }
    }

    fn is_float(&self, w: Win) -> bool {
        self.spaces.values().any(|s| s.floats.contains(&w))
    }

    /// 浮いた窓は並べ、並んだ窓は浮かせる
    fn toggle_float(&mut self, w: Win) {
        let r = self.rect_of(w);
        let Some(ws) = self.ws_of(w).and_then(|n| self.spaces.get_mut(&n)) else { return };
        if let Some(i) = ws.floats.iter().position(|x| *x == w) {
            ws.floats.remove(i);
            ws.wins.push(w);
            self.float_at.remove(&(w.client, w.surface));
            self.float_to.remove(&(w.client, w.surface));
        } else if let Some(i) = ws.wins.iter().position(|x| *x == w) {
            ws.wins.remove(i);
            ws.floats.push(w);
            if ws.fullscreen == Some(w) {
                ws.fullscreen = None;
            }
            // 今の場所の少し内側に、縦も横も 3/4 で
            if let Some(r) = r {
                self.float_at.insert((w.client, w.surface), (r.x + r.w / 8, r.y + r.h / 8));
                self.float_resize(w, r.w * 3 / 4, r.h * 3 / 4);
            }
        }
        self.relayout();
    }

    /// いまのワークスペースの窓を、左にあるものから並べる (いつも浮く窓のほかは、みな)。もどすと、もとの場所と大きさで浮く。
    /// 言われなければ、浮いた窓があるなら並べ、なければもどす
    fn tile(&mut self, want: Option<bool>) {
        let ws = self.cur_ws();
        ws.fullscreen = None;
        let (floats, wins, tiled) = (ws.floats.clone(), ws.wins.clone(), ws.tiled);
        let mut loose: Vec<Win> = floats.into_iter().filter(|w| !self.always_floats(*w)).collect();
        let on = want.unwrap_or(if loose.is_empty() && wins.is_empty() { !tiled } else { !loose.is_empty() });
        self.cur_ws().tiled = on;
        if on {
            loose.sort_by_key(|w| self.rect_of(*w).map(|r| (r.x, r.y)));
            for w in loose {
                let was = self.rect_of(w);
                self.toggle_float(w);
                if let Some(r) = was {
                    self.float_was.insert((w.client, w.surface), r);
                }
            }
            self.relayout();
            return;
        }
        // はじめから並んでいた窓は、いまの場所の少し内側に
        let wins: Vec<(Win, Option<Rect>)> = wins.into_iter().map(|w| (w, self.rect_of(w).map(|r| Rect { x: r.x + r.w / 8, y: r.y + r.h / 8, w: r.w * 3 / 4, h: r.h * 3 / 4 }))).collect();
        for (w, r) in wins {
            let was = self.float_was.remove(&(w.client, w.surface));
            self.toggle_float(w);
            if let Some(r) = was.or(r) {
                self.float_at.insert((w.client, w.surface), (r.x, r.y));
                self.float_resize(w, r.w, r.h);
            }
        }
        // 作業中の窓を、いちばん上へ
        let f = self.cur_ws().focus;
        self.set_focus(f);
        self.relayout();
    }

    /// 動かしたり大きさを変えたりできる窓 (浮いていて、どの窓も全画面でない)
    fn is_loose(&self, w: Win) -> bool {
        self.seen(w).is_some_and(|(_, s)| s.floats.contains(&w) && s.fullscreen.is_none())
    }

    /// 浮いた窓の大きさ (window geometry か絵の大きさ)
    fn float_size(&self, w: Win) -> (i32, i32) {
        let Some(s) = self.clients.get(&w.client).and_then(|c| c.surfaces.get(&w.surface)) else { return (1, 1) };
        let (gw, gh) = s.geometry.map_or((s.iw as i32, s.ih as i32), |g| (g.2, g.3));
        (gw.max(1), gh.max(1))
    }

    /// 浮いた窓を、言われた場所か、親の窓 (なければ窓を並べるところ) の真ん中に置く。絵がまだなければ置かない
    fn place_float(&mut self, w: Win) {
        let Some(s) = self.clients.get(&w.client).and_then(|c| c.surfaces.get(&w.surface)) else { return };
        if s.iw == 0 {
            return;
        }
        let parent = s.parent_top.and_then(|p| self.rect_of(Win { client: w.client, surface: p }));
        let out = self.out_of(w.client, w.surface);
        let a = parent.unwrap_or_else(|| self.area(out));
        let (fw, fh) = self.float_size(w);
        if let Some((x, y)) = s.place {
            let a = inner(self.area(out));
            let at = (a.x + (a.w - fw).max(0) * x / 1000, a.y + (a.h - fh).max(0) * y / 1000);
            self.float_at.insert((w.client, w.surface), at);
            return;
        }
        let (o, top) = (self.outs[out].rect, self.float_top(out));
        let room = Rect { x: o.x, y: top, w: o.w, h: o.y + o.h - top };
        let Rect { mut x, mut y, .. } = room.hold(Rect { x: a.x + (a.w - fw) / 2, y: a.y + (a.h - fh + TITLE_H) / 2, w: fw, h: fh });
        // 同じところにもう浮いた窓があれば、ずらして重ねる
        let others: Vec<(i32, i32)> = self.spaces.values().filter(|s| s.floats.contains(&w)).flat_map(|s| &s.floats).filter(|o| **o != w).filter_map(|o| self.float_at.get(&(o.client, o.surface)).copied()).collect();
        while others.contains(&(x, y)) && x + CASCADE < o.x + o.w - SMALLEST.0 && y + CASCADE < o.y + o.h - SMALLEST.1 {
            (x, y) = (x + CASCADE, y + CASCADE);
        }
        self.float_at.insert((w.client, w.surface), (x, y));
    }

    /// モニター i の、浮いた窓の中身のいちばん上 (題の帯がバーに隠れないところ)
    fn float_top(&self, i: usize) -> i32 {
        let top = self.config.bar.as_ref().is_some_and(|b| b.0);
        self.outs[i].rect.y + if top { self.bar_h() } else { 0 } + TITLE_H + BORDER
    }

    /// 浮いた窓を (x, y) へ。つかめるところが画面に残るように。まんなかがほかのモニターに入れば、そこの窓になる
    fn float_move(&mut self, w: Win, x: i32, y: i32) {
        let (fw, fh) = self.float_size(w);
        let (i, j) = (self.out_at(x + fw / 2, y), self.out_at(x + fw / 2, y + fh / 2));
        let o = self.outs[i].rect;
        let x = x.clamp(KEEP - fw, self.width() - KEEP);
        self.float_at.insert((w.client, w.surface), (x, y.clamp(self.float_top(i), o.y + o.h - BORDER)));
        let hidden = self.inside && j == 0 || self.ws_on(j).is_none_or(|s| s.fullscreen.is_some());
        if let Some((k, _)) = self.seen(w).filter(|(k, _)| *k != j && !hidden) {
            let (from, to, on) = (self.outs[k].ws, self.outs[j].ws, self.focus == Some(w));
            self.put(w, from, to);
            if on {
                self.at = j;
                self.mark_titles();
            }
        }
        self.mark_all();
    }

    /// 窓を、ワークスペース from から to へ移す (あった場所はそのまま)
    fn put(&mut self, w: Win, from: u32, to: u32) {
        let Some(float) = self.spaces.get_mut(&from).map(|s| s.take(w)) else { return };
        let at = self.at;
        let dst = self.spaces.entry(to).or_insert_with(|| Ws::new(at));
        if float { &mut dst.floats } else { &mut dst.wins }.push(w);
        dst.focus = Some(w);
    }

    /// 浮いた窓の大きさを変えてもらう (窓の決めた最小と最大のあいだで、画面まで)
    fn float_resize(&mut self, w: Win, width: i32, height: i32) {
        let Some(s) = self.clients.get(&w.client).and_then(|c| c.surfaces.get(&w.surface)) else { return };
        let a = inner(self.area(self.out_of(w.client, w.surface)));
        let fit = |n: i32, small: i32, min: i32, max: i32, all: i32| {
            let top = if max > 0 { max.min(all) } else { all };
            n.clamp(small.max(min).min(top), top)
        };
        let to = (fit(width, SMALLEST.0, s.min_size.0, s.max_size.0, a.w), fit(height, SMALLEST.1, s.min_size.1, s.max_size.1, a.h));
        if self.float_to.insert((w.client, w.surface), to) != Some(to) {
            self.relayout();
        }
    }

    /// surface (子の窓でも) が属している窓 (いちばん上の親)
    fn root_of(&self, cid: usize, mut sid: u32) -> Win {
        let c = &self.clients[&cid];
        for _ in 0..32 {
            match c.surfaces.get(&sid).and_then(|s| s.parent) {
                Some(p) => sid = p,
                None => break,
            }
        }
        Win { client: cid, surface: sid }
    }

    /// surface の絵が変わった: その窓を描きなおす
    fn mark_surface(&mut self, cid: usize, sid: u32) {
        // 窓の中だけ (枠やほかの窓は変わらない)
        if let Some(r) = self.rect_of(self.root_of(cid, sid)) {
            self.mark_rect(r);
        }
    }

    /// popup を置く場所を決めて configure を送る。画面からはみ出すなら上下を返し、それでもだめなら画面の中へずらす
    fn configure_popup(&mut self, cid: usize, sid: u32) {
        let Some(p) = self.clients[&cid].surfaces.get(&sid).and_then(|s| s.popup) else { return };
        let origin = self.geom_origin(cid, p.parent).unwrap_or((0, 0));
        let (mut w, mut h) = (p.pos.size.0.max(1), p.pos.size.1.max(1));
        // 親の窓の、popup のもとになるところのあるモニターの中に
        let r = p.pos.anchor_rect;
        let o = self.outs[self.out_at(origin.0 + r.0 + r.2 / 2, origin.1 + r.1 + r.3 / 2)].rect;
        let (top, end) = (o.y - origin.1, o.y + o.h - origin.1);
        let (mut x, mut y) = p.pos.place();
        // constraint_adjustment: slide_x 1, slide_y 2, flip_x 4, flip_y 8, resize_x 16, resize_y 32。
        // 上下にはみ出すなら: 返して入ればそれ、だめなら (resize_y なら) 入るところまで縮める、それでもだめならずらす
        if y + h > end || y < top {
            let (_, fy) = p.pos.flip_y().place();
            if p.pos.adjust & 8 != 0 && fy >= top && fy + h <= end {
                y = fy;
            } else if p.pos.adjust & 32 != 0 && end - y.max(top) >= 64 {
                y = y.max(top);
                h = end - y;
            }
        }
        if p.pos.adjust & 16 != 0 && w > o.w {
            w = o.w;
        }
        let at = o.hold(Rect { x: origin.0 + x, y: origin.1 + y, w, h });
        (x, y) = (at.x - origin.0, at.y - origin.1);
        let serial = self.next_serial();
        let c = self.clients.get_mut(&cid).unwrap();
        let Some(s) = c.surfaces.get_mut(&sid) else { return };
        let Some(pp) = s.popup.as_mut() else { return };
        pp.x = x;
        pp.y = y;
        pp.configured = true;
        let (pid, xdg) = (pp.id, s.xdg);
        c.conn.send(pid, 0, &[Arg::I(x), Arg::I(y), Arg::I(w), Arg::I(h)]);
        if let Some(xdg) = xdg {
            c.conn.send(xdg, 0, &[Arg::U(serial)]);
        }
    }

    /// popup が消えた (destroy されたか、surface ごとなくなった)
    fn close_popup(&mut self, cid: usize, sid: u32) {
        let w = Win { client: cid, surface: sid };
        if !self.popups.contains(&w) {
            return;
        }
        self.popups.retain(|p| *p != w);
        if let Some(s) = self.clients.get_mut(&cid).and_then(|c| c.surfaces.get_mut(&sid)) {
            s.popup = None;
        }
        if self.ptr_win == Some(w) {
            self.ptr_win = None;
        }
        self.mark_all();
        if self.ptr_shown {
            self.pointer_moved(self.ptr);
        }
    }

    /// 出ている popup をみんな閉じてもらう (外をクリックしたとき)。上のものから popup_done
    fn dismiss_popups(&mut self) {
        for w in self.popups.clone().into_iter().rev() {
            if let Some(c) = self.clients.get_mut(&w.client) {
                if let Some(id) = c.surfaces.get(&w.surface).and_then(|s| s.popup).map(|p| p.id) {
                    c.conn.send(id, 1, &[]);
                }
            }
        }
    }

    /// xdg_surface の「窓」(window geometry) の左上が、画面のどこにあるか
    fn geom_origin(&self, cid: usize, sid: u32) -> Option<(i32, i32)> {
        self.geom_origin_n(cid, sid, 0)
    }

    fn geom_origin_n(&self, cid: usize, sid: u32, depth: u32) -> Option<(i32, i32)> {
        let s = self.clients.get(&cid)?.surfaces.get(&sid)?;
        if let Some(p) = s.popup {
            if depth > 16 {
                return None;
            }
            let (ox, oy) = self.geom_origin_n(cid, p.parent, depth + 1)?;
            return Some((ox + p.x, oy + p.y));
        }
        let r = self.rect_of(Win { client: cid, surface: sid })?;
        Some((r.x, r.y))
    }

    /// surface の絵の左上 (0, 0) が画面のどこか (window geometry の分だけずらす)
    fn surface_origin(&self, w: Win) -> Option<(i32, i32)> {
        let (x, y) = self.geom_origin(w.client, w.surface)?;
        let (gx, gy) = self.geom_off(w);
        Some((x - gx, y - gy))
    }

    /// ポインタの動きを送る窓と、その surface の左上。ボタンを押しているあいだは、押した窓
    /// (押したまま、そこから開いた popup に入ったときはのぞく: メニューは引いて離してもえらべる)
    fn pointed(&self) -> Option<(Win, (i32, i32))> {
        let hit = self.target_at(self.ptr.0, self.ptr.1);
        let held = self.ptr_win.filter(|_| !self.held.is_empty());
        match held.and_then(|w| Some((w, self.surface_origin(w)?))) {
            Some(h) if !hit.is_some_and(|(w, _)| w.client == h.0.client && self.popups.contains(&w)) => Some(h),
            _ => hit,
        }
    }

    /// (x, y) にあるもの: popup (上から) か窓と、その surface の左上
    fn target_at(&self, x: i32, y: i32) -> Option<(Win, (i32, i32))> {
        for &w in self.popups.iter().rev() {
            let Some(s) = self.clients.get(&w.client).and_then(|c| c.surfaces.get(&w.surface)) else { continue };
            let Some((ox, oy)) = self.geom_origin(w.client, w.surface) else { continue };
            let (gw, gh) = s.geometry.map_or((s.iw as i32, s.ih as i32), |g| (g.2, g.3));
            if (Rect { x: ox, y: oy, w: gw, h: gh }).contains(x, y) {
                return Some((w, self.surface_origin(w)?));
            }
        }
        let (w, r) = self.win_at(x, y)?;
        let (gx, gy) = self.geom_off(w);
        Some((w, (r.x - gx, r.y - gy)))
    }

    /// subsurface をやめる (親の重なり順から外す)
    fn detach_sub(&mut self, cid: usize, sid: u32) {
        self.mark_surface(cid, sid);
        let c = self.clients.get_mut(&cid).unwrap();
        let Some(pid) = c.surfaces.get_mut(&sid).and_then(|s| s.parent.take()) else { return };
        if let Some(p) = c.surfaces.get_mut(&pid) {
            p.stack.retain(|&x| x != sid);
        }
    }

    fn cur_ws(&mut self) -> &mut Ws {
        let i = self.at;
        self.spaces.entry(self.outs[i].ws).or_insert_with(|| Ws::new(i))
    }

    fn ws_of(&self, w: Win) -> Option<u32> {
        self.spaces.iter().find(|(_, s)| s.has(w)).map(|(n, _)| *n)
    }

    fn unmap(&mut self, w: Win) {
        if let Some(i) = self.walls.iter().position(|x| *x == w) {
            self.walls.remove(i);
            self.focus = self.focus.filter(|f| *f != w);
            self.ptr_win = self.ptr_win.filter(|p| *p != w);
            if self.inside {
                self.enter_wall(true);
            }
            self.relayout();
            return;
        }
        if self.is_panel(w) {
            self.drop_panel();
            return;
        }
        if let Some(i) = self.cards.iter().position(|c| *c == w) {
            self.cards.remove(i);
            self.mark_all();
            return;
        }
        let Some(n) = self.ws_of(w) else { return };
        self.float_at.remove(&(w.client, w.surface));
        self.float_to.remove(&(w.client, w.surface));
        self.float_was.remove(&(w.client, w.surface));
        if self.drag.is_some_and(|d| d.win == w) {
            self.drag = None;
        }
        let ws = self.spaces.get_mut(&n).unwrap();
        ws.take(w);
        let (next, empty) = (ws.focus, ws.wins.is_empty() && ws.floats.is_empty());
        if n == self.cur() {
            if self.focus == Some(w) {
                self.focus = None;
            }
            self.set_focus(next);
        } else if empty && !self.outs.iter().any(|o| o.ws == n) {
            self.spaces.remove(&n);
        }
        if self.ptr_win == Some(w) {
            self.ptr_win = None;
        }
        self.relayout();
    }

    // ---- 並べ方 ----

    fn bar_h(&self) -> i32 {
        if self.config.bar.is_some() { BAR_H } else { 0 }
    }

    /// モニター i の、窓を並べるところ (バーを除く)
    fn area(&self, i: usize) -> Rect {
        let (o, bh) = (self.outs[i].rect, self.bar_h());
        let top = self.config.bar.as_ref().is_none_or(|b| b.0);
        Rect { x: o.x + GAP, y: o.y + if top { bh } else { 0 } + GAP, w: o.w - 2 * GAP, h: o.h - bh - 2 * GAP }
    }

    /// ワークスペース ws の窓 w (題の帯と線の内側) の場所。タブで隠れている窓も大きさは返す
    fn tile_rect(&self, ws: &Ws, w: Win) -> Option<Rect> {
        let i = ws.wins.iter().position(|x| *x == w)? as i32;
        if ws.fullscreen == Some(w) {
            return Some(self.outs[ws.out].rect);
        }
        let a = self.area(ws.out);
        let n = ws.wins.len() as i32;
        let outer = match ws.layout {
            Layout::SplitH => {
                let x0 = a.x + (a.w + GAP) * i / n;
                let x1 = a.x + (a.w + GAP) * (i + 1) / n - GAP;
                Rect { x: x0, y: a.y, w: x1 - x0, h: a.h }
            }
            Layout::SplitV => {
                let y0 = a.y + (a.h + GAP) * i / n;
                let y1 = a.y + (a.h + GAP) * (i + 1) / n - GAP;
                Rect { x: a.x, y: y0, w: a.w, h: y1 - y0 }
            }
            Layout::Tabbed => a,
        };
        Some(inner(outer))
    }

    /// 今見えている窓の場所 (ほかのワークスペースや、タブ・全画面で隠れているものは None)
    fn rect_of(&self, w: Win) -> Option<Rect> {
        if self.walls.contains(&w) {
            return self.wall_shown(w).then(|| self.outs[0].rect);
        }
        if let Some(p) = self.panel.filter(|p| p.win == w) {
            return self.panel_rect(p);
        }
        if self.cards.contains(&w) {
            return self.card_rect(w);
        }
        // 壁紙の中にいるあいだは、そのモニターにはほかの窓は出さない
        let (i, ws) = self.seen(w).filter(|(i, _)| *i != 0 || !self.inside)?;
        if ws.floats.contains(&w) {
            if let Some(f) = ws.fullscreen {
                return (f == w).then(|| self.outs[i].rect);
            }
            let (x, y) = *self.float_at.get(&(w.client, w.surface))?;
            let (fw, fh) = self.float_size(w);
            return Some(Rect { x, y, w: fw, h: fh });
        }
        if ws.fullscreen.is_some_and(|f| f != w) {
            return None;
        }
        if ws.layout == Layout::Tabbed && ws.fullscreen.is_none() && ws.focus != Some(w) {
            return None;
        }
        self.tile_rect(ws, w)
    }

    /// 壁紙の層の窓 w が見えているか。全画面の窓のうしろでは見えないが、plane に出しておけるなら出したままにする
    /// (写すものは増えず、frame コールバックが止まらないので、うしろでも動きつづける)
    fn wall_shown(&self, w: Win) -> bool {
        let gpu = |w: Win| self.clients.get(&w.client).and_then(|c| c.surfaces.get(&w.surface)).is_some_and(|s| s.gpu.is_some());
        let full = self.ws_on(0).and_then(|ws| ws.fullscreen);
        self.walls.last() == Some(&w) && (self.inside || full.is_none_or(|f| gpu(w) && !gpu(f)))
    }

    /// 壁紙の窓の中に入る (true) か出る
    fn enter_wall(&mut self, on: bool) {
        self.inside = on && !self.walls.is_empty();
        self.drag = None;
        self.dismiss_popups();
        self.close_panel();
        let f = self.cur_ws().focus;
        self.set_focus(f);
        self.relayout();
        if self.ptr_shown {
            self.pointer_moved(self.ptr);
        }
    }

    /// 大きさや状態が変わった窓に configure を送る
    fn relayout(&mut self) {
        let mut todo = vec![];
        for &w in &self.walls {
            todo.push((w, self.outs[0].rect, self.focus == Some(w), true, Layout::SplitH));
        }
        for ws in self.spaces.values() {
            for &w in &ws.wins {
                if let Some(r) = self.tile_rect(ws, w) {
                    todo.push((w, r, self.focus == Some(w), ws.fullscreen == Some(w), ws.layout));
                }
            }
        }
        if let Some(p) = self.panel {
            todo.push((p.win, Rect { x: 0, y: 0, w: 0, h: 0 }, self.focus == Some(p.win), false, Layout::SplitH));
        }
        for &w in &self.cards {
            todo.push((w, Rect { x: 0, y: 0, w: 0, h: 0 }, false, false, Layout::SplitH));
        }
        // 浮いた窓: 大きさは窓にまかせる (0x0)。ただし窓を並べるところより大きければ、そこまでにしてもらう
        for ws in self.spaces.values() {
            let a = inner(self.area(ws.out));
            for &w in &ws.floats {
                if ws.fullscreen == Some(w) {
                    todo.push((w, self.outs[ws.out].rect, self.focus == Some(w), true, ws.layout));
                    continue;
                }
                let (fw, fh) = self.float_size(w);
                // 一度縮めてもらった大きさは送りつづける (0x0 にもどすと、また大きくなる)
                let sent = || self.clients.get(&w.client).and_then(|c| c.surfaces.get(&w.surface)).and_then(|s| s.sent).filter(|k| k.0 > 0).map(|k| (k.0, k.1));
                let prev = self.float_to.get(&(w.client, w.surface)).copied().or_else(sent);
                let r = match prev {
                    Some((pw, ph)) => Rect { x: 0, y: 0, w: pw, h: ph },
                    None if fw > a.w || fh > a.h => Rect { x: 0, y: 0, w: fw.min(a.w), h: fh.min(a.h) },
                    None => Rect { x: 0, y: 0, w: 0, h: 0 },
                };
                todo.push((w, r, self.focus == Some(w), false, ws.layout));
            }
        }
        for (w, r, active, full, layout) in todo {
            let serial = self.next_serial();
            let Some(c) = self.clients.get_mut(&w.client) else { continue };
            let Some(s) = c.surfaces.get_mut(&w.surface) else { continue };
            let key = (r.w, r.h, active, full, layout as u8);
            if s.sent == Some(key) {
                continue;
            }
            s.sent = Some(key);
            let (Some(top), Some(xdg)) = (s.toplevel, s.xdg) else { continue };
            // 状態: fullscreen (2)、activated (4)、tiled left/right/top/bottom (5..8)
            let floating = self.panel.is_some_and(|p| p.win == w) || self.cards.contains(&w) || self.spaces.values().any(|ws| ws.floats.contains(&w));
            let mut sts: Vec<u32> = if full {
                vec![2]
            } else if floating {
                vec![]
            } else {
                vec![5, 6, 7, 8]
            };
            if active {
                sts.push(4);
            }
            let states: Vec<u8> = sts.iter().flat_map(|v| v.to_le_bytes()).collect();
            c.conn.send(top, 0, &[Arg::I(r.w), Arg::I(r.h), Arg::A(&states)]);
            c.conn.send(xdg, 0, &[Arg::U(serial)]);
        }
        self.mark_all();
    }

    /// キーボードの作業中の窓 (見えているワークスペースの窓か None)。モニターも、その窓のところへ
    fn set_focus(&mut self, w: Option<Win>) {
        if let Some(n) = w.filter(|n| !self.walls.contains(n) && !self.is_panel(*n)) {
            self.at = self.seen(n).map_or(self.at, |s| s.0);
            let ws = self.cur_ws();
            ws.focus = Some(n);
            // 浮いた窓はいちばん上へ
            if let Some(i) = ws.floats.iter().position(|x| *x == n) {
                let f = ws.floats.remove(i);
                ws.floats.push(f);
            }
        }
        // 壁紙の中にいるあいだは、壁紙の窓 (ワークスペースの作業中の窓は、出たときのために覚えておくだけ)
        let w = if self.in_wall() { self.walls.last().copied() } else { w };
        if self.focus == w {
            return;
        }
        let serial = self.next_serial();
        if let Some(old) = self.focus {
            if let Some(c) = self.clients.get_mut(&old.client) {
                for k in c.keyboards.clone() {
                    c.conn.send(k, 2, &[Arg::U(serial), Arg::O(old.surface)]);
                }
                // 入力欄にも leave。入力メソッドはその入力欄からはなす
                for (&tid, t) in c.text_inputs.iter_mut() {
                    if let Some(sid) = t.entered.take() {
                        c.conn.send(tid, 1, &[Arg::O(sid)]);
                    }
                }
            }
            if self.ti_active.is_some_and(|t| t.0 == old.client) {
                self.ti_active = None;
                self.im_deactivate();
            }
        }
        let was = std::mem::replace(&mut self.focus, w);
        if let Some(new) = w {
            // クリップボードは、キーボードの enter の前に
            if was.is_none_or(|o| o.client != new.client) {
                self.offer(new.client, None);
            }
            let (d, l) = self.mods.mask();
            if let Some(c) = self.clients.get_mut(&new.client) {
                for k in c.keyboards.clone() {
                    c.conn.send(k, 1, &[Arg::U(serial), Arg::O(new.surface), Arg::A(&[])]);
                    c.conn.send(k, 4, &[Arg::U(serial), Arg::U(d), Arg::U(0), Arg::U(l), Arg::U(0)]);
                }
                for (&tid, t) in c.text_inputs.iter_mut() {
                    c.conn.send(tid, 0, &[Arg::O(new.surface)]);
                    t.entered = Some(new.surface);
                }
            }
        }
        self.constrain();
        self.relayout();
    }

    /// ワークスペース n を、そのモニターに見せて移る (新しければ、作業中のモニターに)。空になった前のものは消す
    fn switch_to(&mut self, n: u32) {
        let i = self.spaces.get(&n).map_or(self.at, |s| s.out);
        let old = self.outs[i].ws;
        if n == old && i == self.at {
            return;
        }
        self.close_panel();
        self.set_focus(None);
        self.at = i;
        self.outs[i].ws = n;
        let f = self.cur_ws().focus;
        if n != old && self.spaces.get(&old).is_some_and(|s| s.wins.is_empty() && s.floats.is_empty()) {
            self.spaces.remove(&old);
        }
        self.set_focus(f);
        self.relayout();
        if self.ptr_shown {
            let p = self.ptr;
            self.pointer_moved(p);
        }
    }

    /// 窓 w をワークスペース n へ
    fn move_to(&mut self, w: Win, n: u32) {
        let Some(from) = self.ws_of(w).filter(|f| *f != n) else { return };
        self.put(w, from, n);
        // 浮いた窓は、ほかのモニターでも同じところに
        let (a, b) = (self.outs[self.spaces[&from].out].rect, self.outs[self.spaces[&n].out].rect);
        if let Some(p) = self.float_at.get_mut(&(w.client, w.surface)) {
            *p = (p.0 - a.x + b.x, p.1 - a.y + b.y);
        }
        // 見えていないところが空になったら、消す
        if self.outs.iter().all(|o| o.ws != from) && self.spaces.get(&from).is_some_and(|s| s.wins.is_empty() && s.floats.is_empty()) {
            self.spaces.remove(&from);
        }
        let next = self.cur_ws().focus;
        self.set_focus(next);
        self.relayout();
    }

    // ---- 入力 ----

    fn input(&mut self, e: input::Event) {
        const EV_SYN: u16 = 0;
        const EV_REL: u16 = 2;
        const EV_ABS: u16 = 3;
        match e.typ {
            input::EV_KEY if e.code >= 0x100 => {
                if e.value == 1 {
                    self.person();
                }
                self.button(e.code, e.value)
            }
            input::EV_KEY => self.key(e.code, e.value),
            EV_ABS => {
                let (w, h) = (self.width(), self.height());
                let was = self.ptr_abs;
                match e.code {
                    0 => self.ptr_abs.0 = (e.value as i64 * (w - 1) as i64 / self.abs_max.0 as i64) as i32,
                    1 => self.ptr_abs.1 = (e.value as i64 * (h - 1) as i64 / self.abs_max.1 as i64) as i32,
                    _ => return,
                }
                self.nudged(self.ptr_abs.0 - was.0, self.ptr_abs.1 - was.1);
                self.motion(self.ptr_abs.0 - was.0, self.ptr_abs.1 - was.1, self.on_screen(self.ptr_abs));
            }
            EV_REL => {
                // ホイール (REL_WHEEL: 上が +1)
                if e.code == 8 {
                    self.person();
                    self.wheel(-e.value);
                    return;
                }
                let (dx, dy) = match e.code {
                    0 => (e.value, 0),
                    1 => (0, e.value),
                    _ => return,
                };
                self.nudged(dx, dy);
                self.motion(dx, dy, self.on_screen((self.ptr.0 + dx, self.ptr.1 + dy)));
            }
            EV_SYN => {}
            _ => {}
        }
    }

    /// マウスが (dx, dy) 動いた。ポインタは to へ (留めているあいだは動かさず、窓の中に限るならその中へ)
    fn motion(&mut self, dx: i32, dy: i32, to: (i32, i32)) {
        let held = self.ptr_win.and_then(|w| {
            let l = self.clients.get(&w.client)?.constraints.values().find(|l| l.active)?;
            Some((l.lock, self.rect_of(self.root_of(w.client, l.surface))?))
        });
        if let Some(w) = self.ptr_win {
            // relative_motion (0): 時刻 (μs) の上と下、動き、加速する前の動き
            let t = now_us();
            let v = [Arg::U((t >> 32) as u32), Arg::U(t as u32), Arg::F(dx as f64), Arg::F(dy as f64), Arg::F(dx as f64), Arg::F(dy as f64)];
            if let Some(c) = self.clients.get_mut(&w.client) {
                let rel = |(id, o): (&u32, &Obj)| if let Obj::Relative(p) = o { Some((*id, *p)) } else { None };
                for (id, p) in c.objs.iter().filter_map(rel).filter(|r| c.pointers.contains(&r.1)).collect::<Vec<_>>() {
                    c.conn.send(id, 0, &v);
                    if held.is_some_and(|h| h.0) {
                        c.frame(p);
                    }
                }
            }
        }
        let old = self.ptr;
        self.ptr = match held {
            Some((true, _)) => return,
            Some((false, r)) => (to.0.clamp(r.x, r.x + r.w - 1), to.1.clamp(r.y, r.y + r.h - 1)),
            None => to,
        };
        self.pointer_moved(old);
    }

    /// 窓 w が、ポインタを留めているか (ゲームの中。押したところに意味はない)
    fn locked(&self, w: Win) -> bool {
        self.clients.get(&w.client).is_some_and(|c| c.constraints.values().any(|l| l.active && l.lock))
    }

    /// ポインタを留めるもの (zwp_pointer_constraints_v1) を、キーとポインタの作業中の窓にあわせてきかせるか外す
    fn constrain(&mut self) {
        let on = self.ptr_win.filter(|w| self.focus == Some(*w));
        let mut todo = vec![];
        for (&cid, c) in &self.clients {
            for (&id, l) in &c.constraints {
                let want = on.is_some_and(|w| w.client == cid && self.root_of(cid, l.surface) == w);
                if want != l.active {
                    todo.push((cid, id, want));
                }
            }
        }
        if !todo.is_empty() {
            self.hand.at = None;
        }
        for (cid, id, want) in todo {
            let c = self.clients.get_mut(&cid).unwrap();
            let l = c.constraints.get_mut(&id).unwrap();
            l.active = want;
            // locked / confined (0)、unlocked / unconfined (1)
            c.conn.send(id, if want { 0 } else { 1 }, &[]);
            if !want && l.once {
                c.constraints.remove(&id);
            }
        }
    }

    fn hide_cursor(&mut self, hide: bool) {
        if hide == self.ptr_hidden {
            return;
        }
        self.ptr_hidden = hide;
        let (x, y) = self.ptr;
        if !self.fb.hw_cursor() {
            self.mark_rect(Rect { x: x - 1, y: y - 1, w: CURSOR_W + 2, h: CURSOR_H + 2 });
        } else if hide {
            self.fb.hide_cursor();
        } else if self.ptr_shown {
            self.fb.move_cursor(x, y);
        }
    }

    fn key(&mut self, code: u16, value: i32) {
        // value: 1 押した、0 離した、2 押しっぱなし (クライアントが自分でくり返すので送らない。浮いた窓の move と resize はくり返す)
        if value == 2 {
            if let Some((_, i)) = self.again.filter(|a| a.0 == code) {
                self.run_action(i);
            }
            return;
        }
        self.again = None;
        let pressed = value == 1;
        if pressed {
            self.person();
        }
        // どのキーでも、押すか離すかしたら、押しつづけるのを待つのはやりなおし
        self.hold = None;
        self.down.retain(|k| *k != code);
        if self.mods.update(code, pressed) {
            let (d, l) = self.mods.mask();
            if let Some((ic, g)) = self.im_grab() {
                // 入力メソッドがつかんでいれば、修飾キーもそちらへ (窓へは入力メソッドが仮想キーボードで送る)
                let serial = self.next_serial();
                if let Some(c) = self.clients.get_mut(&ic) {
                    c.conn.send(g, 2, &[Arg::U(serial), Arg::U(d), Arg::U(0), Arg::U(l), Arg::U(0)]);
                }
            } else if let Some(f) = self.focus {
                let serial = self.next_serial();
                if let Some(c) = self.clients.get_mut(&f.client) {
                    for k in c.keyboards.clone() {
                        c.conn.send(k, 4, &[Arg::U(serial), Arg::U(d), Arg::U(0), Arg::U(l), Arg::U(0)]);
                    }
                }
            }
        } else if pressed {
            let (d, _) = self.mods.mask();
            // 壁紙の中では、出る操作だけ (ほかのキーはみんな中の窓へ)。壁紙がなければ、入る操作はただのキー
            let wall = |b: &Binding| matches!(b.action, Action::Wallpaper);
            // 音量などのキー (XF86Audio…) と、--inhibited と書いたものは、中にいても aiwm が使う
            let (inside, walls) = (self.in_wall(), !self.walls.is_empty());
            let mine = |b: &Binding| b.mods == d && if wall(b) { walls } else { !inside || b.inside || b.keys.iter().all(|&k| keys::is_media(k)) };
            if let Some(i) = self.config.binds.iter().position(|b| b.keys == [code] && mine(b)) {
                self.eaten.push(code);
                let w = self.focus;
                self.run_action(i);
                let moving = matches!(self.config.binds[i].action, Action::Move(..) | Action::Resize(..)) && w.is_some_and(|w| self.is_loose(w));
                if moving || matches!(code, keys::KEY_VOLUMEDOWN | keys::KEY_VOLUMEUP) {
                    self.again = Some((code, i));
                }
                return;
            }
            self.down.push(code);
            if let Some(i) = self.config.binds.iter().position(|b| b.keys.len() > 1 && b.keys == self.down && mine(b)) {
                self.hold = Some((wl::now_ms().wrapping_add(HOLD_MS), i));
            }
        } else if let Some(i) = self.eaten.iter().position(|&k| k == code) {
            self.eaten.remove(i);
            return;
        }
        self.send_key(code, pressed);
    }

    /// 2 つ以上のキーの bindsym: そろえたまま押しつづけたら動く。そこまでのキーは窓に渡してあるので、離したことにする
    fn held(&mut self) {
        let Some((_, i)) = self.hold.filter(|h| wl::now_ms().wrapping_sub(h.0) as i32 >= 0) else { return };
        self.hold = None;
        for code in std::mem::take(&mut self.down) {
            self.send_key(code, false);
            self.eaten.push(code);
        }
        self.run_action(i);
    }

    /// キーを、入力メソッドがつかんでいればそちらへ、なければ作業中の窓へ
    fn send_key(&mut self, code: u16, pressed: bool) {
        if let Some((ic, g)) = self.im_grab() {
            let serial = self.next_serial();
            if let Some(c) = self.clients.get_mut(&ic) {
                c.conn.send(g, 1, &[Arg::U(serial), Arg::U(wl::now_ms()), Arg::U(code as u32), Arg::U(pressed as u32)]);
            }
            return;
        }
        if let Some(f) = self.focus {
            let serial = self.next_serial();
            if let Some(c) = self.clients.get_mut(&f.client) {
                for k in c.keyboards.clone() {
                    c.conn.send(k, 3, &[Arg::U(serial), Arg::U(wl::now_ms()), Arg::U(code as u32), Arg::U(pressed as u32)]);
                }
            }
        }
    }

    fn run_action(&mut self, i: usize) {
        let a = self.config.binds[i].action.clone();
        self.act(&a);
    }

    fn act(&mut self, a: &Action) {
        match a {
            Action::Exec(cmd) => {
                self.spawn(cmd);
            }
            Action::Kill => {
                if let Some(f) = self.focus {
                    self.ask_close(f);
                }
            }
            Action::Focus(x, y) => {
                let (x, y) = (*x, *y);
                let next = self.beside(self.at, x, y);
                let ws = self.cur_ws();
                if let Some(j) = next.filter(|_| ws.at_edge(x, y)) {
                    self.go_to(j);
                } else if let Some(i) = ws.focus.and_then(|f| ws.wins.iter().position(|x| *x == f)) {
                    let n = ws.wins.len() as i32;
                    let w = ws.wins[(i as i32 + x + y).rem_euclid(n) as usize];
                    if ws.fullscreen.is_some() {
                        ws.fullscreen = Some(w);
                    }
                    self.set_focus(Some(w));
                } else if let Some(f) = self.focus {
                    // その向きに浮いた窓がなければ、となりのモニター。それもなければ、いちばん下の窓 (くり返すと全部をまわる)
                    match (self.float_beside(f, x, y), next) {
                        (Some(w), _) => self.set_focus(Some(w)),
                        (None, Some(j)) => self.go_to(j),
                        _ => {
                            let w = self.cur_ws().floats.iter().copied().find(|o| *o != f);
                            self.set_focus(w.or(Some(f)));
                        }
                    }
                }
            }
            Action::FocusMode => {
                let ws = self.cur_ws();
                let float = ws.focus.is_some_and(|f| ws.floats.contains(&f));
                if let Some(w) = if float { ws.wins.first() } else { ws.floats.last() }.copied() {
                    self.set_focus(Some(w));
                }
            }
            Action::Move(x, y, px) => {
                let (x, y, px) = (*x, *y, *px);
                let next = self.beside(self.at, x, y).filter(|&j| j != 0 || !self.inside);
                let ws = self.cur_ws();
                let tile = ws.focus.filter(|f| ws.wins.contains(f));
                if let (Some(w), Some(j), true) = (tile, next, ws.at_edge(x, y)) {
                    // 端の窓は、となりのモニターへ
                    let (from, to) = (self.cur(), self.outs[j].ws);
                    self.put(w, from, to);
                    let dst = self.spaces.get_mut(&to).unwrap();
                    dst.fullscreen = None;
                    if x + y > 0 {
                        dst.wins.rotate_right(1);
                    }
                    self.go_to(j);
                    self.relayout();
                } else if let Some(i) = ws.focus.and_then(|f| ws.wins.iter().position(|x| *x == f)) {
                    let j = i as i32 + x + y;
                    if j >= 0 && (j as usize) < ws.wins.len() {
                        ws.wins.swap(i, j as usize);
                        self.relayout();
                    }
                } else if let Some((w, r)) = self.focus.filter(|w| self.is_loose(*w)).and_then(|w| Some((w, self.rect_of(w)?))) {
                    self.float_move(w, r.x + x * px, r.y + y * px);
                }
            }
            Action::Resize(x, y) => {
                let (x, y) = (*x, *y);
                if let Some(w) = self.focus.filter(|w| self.is_loose(*w)) {
                    // 続けて押したときは、窓が描きなおすのを待たずに、たのんだ大きさから
                    let (fw, fh) = self.float_to.get(&(w.client, w.surface)).copied().unwrap_or_else(|| self.float_size(w));
                    self.float_resize(w, fw + x, fh + y);
                }
            }
            Action::MoveAt(x, y) => {
                if let Some(w) = self.focus.filter(|w| self.is_loose(*w)) {
                    self.float_move(w, *x, *y);
                }
            }
            Action::ResizeTo(w, h) => {
                if let Some(f) = self.focus.filter(|f| self.is_loose(*f)) {
                    self.float_resize(f, *w, *h);
                }
            }
            Action::Workspace(n) => self.switch_to(*n),
            Action::MoveTo(n) => {
                if let Some(f) = self.focus {
                    self.move_to(f, *n);
                }
            }
            Action::Layout(l) => {
                let l = *l;
                let ws = self.cur_ws();
                ws.layout = match (l, ws.layout) {
                    (Some(l), _) => l,
                    (None, Layout::SplitH) => Layout::SplitV,
                    (None, _) => Layout::SplitH,
                };
                self.relayout();
            }
            Action::Fullscreen(want) => {
                let on = self.cur_ws().fullscreen.is_some();
                if *want == Some(on) {
                    return;
                }
                // 浮いた窓は、もどるときの大きさを覚えておく
                if let Some(w) = self.focus.filter(|w| self.is_loose(*w)) {
                    let size = self.float_size(w);
                    self.float_to.entry((w.client, w.surface)).or_insert(size);
                }
                let ws = self.cur_ws();
                ws.fullscreen = if on { None } else { ws.focus };
                self.relayout();
            }
            Action::Float(want) => {
                if let Some(w) = self.focus.filter(|w| *want != Some(self.is_float(*w))) {
                    self.toggle_float(w);
                }
            }
            Action::Tile(want) => self.tile(*want),
            Action::Wallpaper => {
                let on = !self.in_wall();
                self.at = if on { 0 } else { self.at };
                self.enter_wall(on);
            }
            Action::Reload => self.stale = true,
            Action::Exit => self.quit = true,
        }
    }

    // ---- AI の手 (lib/hand.rs) ----

    /// 人が使った。AI が押したままのボタンは離す (人が先)
    fn person(&mut self) {
        self.hand.person(wl::now_ms());
        self.let_go();
    }

    /// 人のマウスが (dx, dy) 動いた
    fn nudged(&mut self, dx: i32, dy: i32) {
        if self.hand.nudged(dx.abs() + dy.abs(), wl::now_ms()) {
            self.person();
        }
    }

    /// AI から見たポインタの場所: 留められているあいだは、さいごに頼んだところ
    fn hand_at(&self) -> (i32, i32) {
        self.hand.at.filter(|_| self.ptr_win.is_some_and(|w| self.locked(w))).unwrap_or(self.ptr)
    }

    fn let_go(&mut self) {
        for code in std::mem::take(&mut self.hand.held) {
            self.button(code, 0);
        }
    }

    /// 口からの頼み: 上から順にして、答えの 1 行
    fn asked(&mut self, b: &[u8]) -> String {
        self.hand.asked(wl::now_ms());
        self.feel.keep(wl::now_ms());
        let mut v = serde_json::Map::new();
        let done = hand::asks(b).and_then(|asks| {
            asks.into_iter().try_for_each(|a| {
                match a {
                    Ask::See => v.append(&mut self.see()),
                    Ask::Read => v.append(&mut self.read()),
                    Ask::Since(n) => v.append(&mut self.since(n)),
                    a => return self.hand_do(a),
                }
                Ok(())
            })
        });
        if let Err(e) = done {
            v.insert("error".into(), e.into());
        }
        let at = self.hand_at();
        v.insert("pointer".into(), vec![at.0, at.1].into());
        v.insert("person".into(), self.hand.person.into());
        format!("{}\n", serde_json::Value::Object(v))
    }

    fn hand_do(&mut self, a: Ask) -> Result<(), String> {
        let now = wl::now_ms();
        let to_win = matches!(a, Ask::Button(..) | Ask::Wheel(_) | Ask::Key(..) | Ask::Text(_));
        match a {
            Ask::See | Ask::Read | Ask::Since(_) => {}
            Ask::Do(id, act) => {
                let w = match id {
                    Some((client, surface)) => Some(self.known(client, surface)?),
                    None => None,
                };
                // 閉じるのとワークスペースへ送るのは、作業中にしなくてもできる
                match (w, act) {
                    (Some(w), Some(Action::Kill)) => self.ask_close(w),
                    (Some(w), Some(Action::MoveTo(n))) => self.move_to(w, n),
                    (w, act) => {
                        if let Some(w) = w {
                            self.bring(w)?;
                        }
                        if let Some(a) = act {
                            self.act(&a);
                        }
                    }
                }
            }
            Ask::Point(x, y) => {
                let (from, to) = (self.hand_at(), self.on_screen((x, y)));
                self.motion(to.0 - from.0, to.1 - from.1, to);
                self.hand.at = Some(to);
                self.hand.moved(now);
            }
            Ask::Button(code, true) => {
                if self.hand.held.contains(&code) {
                    return Err("that button is down already".into());
                }
                self.hand.pressed(self.ptr, now);
                self.hand.held.push(code);
                self.button(code, 1);
            }
            Ask::Button(code, false) => {
                let Some(i) = self.hand.held.iter().position(|c| *c == code) else { return Err("that button is not down (a person took over, or nothing was asked for 3 s)".into()) };
                self.hand.held.remove(i);
                self.hand.moved(now);
                self.button(code, 0);
            }
            Ask::Wheel(n) => {
                self.hand.moved(now);
                self.wheel(n);
            }
            Ask::Key(mods, codes) => self.hand_keys(mods, &codes)?,
            Ask::Text(s) => self.hand_text(&s)?,
            Ask::Say(s) => {
                let i = self.out_at(self.ptr.0, self.ptr.1);
                let (size, w) = (say_size(self.outs[i].rect.h), self.outs[i].rect.w * SAY_WIDE / 100);
                let lines = self.text.as_ref().map_or(vec![], |t| hand::wrap(&s, w, SAY_LINES, |l| t.width(l, size)));
                self.mark_said();
                self.hand.say(&s, lines, i, now);
            }
            Ask::Said(n, s) => self.hand.spoken(n, &s, now),
            Ask::Mark(at) => self.hand.mark(at, now),
        }
        if to_win {
            for cid in [self.focus, self.ptr_win].into_iter().flatten().map(|w| w.client) {
                self.ping(cid);
            }
        }
        Ok(())
    }

    /// ここまでのものを読んだら返事をしてもらう (xdg_wm_base の ping。since の waiting)。見ているときだけ
    fn ping(&mut self, cid: usize) {
        if !self.feel.on(wl::now_ms()) {
            return;
        }
        let serial = self.next_serial();
        let Some(c) = self.clients.get_mut(&cid) else { return };
        if let Some((&id, _)) = c.objs.iter().find(|(_, o)| matches!(o, Obj::WmBase)) {
            c.pinged = serial;
            c.conn.send(id, 0, &[Arg::U(serial)]);
        }
    }

    /// 番号の窓が、出ているか
    fn known(&self, client: usize, surface: u32) -> Result<Win, String> {
        let w = Win { client, surface };
        (self.ws_of(w).is_some() || self.walls.contains(&w)).then_some(w).ok_or(format!("no window {}.{}", client, surface))
    }

    /// 窓を作業中に。見えていなければ、見えるように (ワークスペースを切りかえ、ほかの窓の全画面はやめる)
    fn bring(&mut self, w: Win) -> Result<(), String> {
        let n = self.ws_of(w).ok_or("that is the wallpaper (wallpaper toggle goes into it)")?;
        let ws = self.spaces.get_mut(&n).unwrap();
        if self.inside && ws.out == 0 {
            return Err("inside the wallpaper (wallpaper toggle comes out)".into());
        }
        if ws.fullscreen.is_some_and(|f| f != w) {
            ws.fullscreen = None;
        }
        self.switch_to(n);
        self.set_focus(Some(w));
        self.relayout();
        Ok(())
    }

    /// 作業中の窓に、キーをそのまま (bindsym も入力メソッドも通らない)。修飾キーも、ほんとうに押したように
    fn hand_keys(&mut self, mods: u32, codes: &[u16]) -> Result<(), String> {
        let f = self.focus.ok_or("no window has the keyboard")?;
        const MODS: [(u32, u16); 4] = [(keys::MOD_CTRL, keys::KEY_LEFTCTRL), (keys::MOD_ALT, keys::KEY_LEFTALT), (keys::MOD_LOGO, keys::KEY_LEFTMETA), (keys::MOD_SHIFT, keys::KEY_LEFTSHIFT)];
        let with: Vec<u16> = MODS.iter().filter(|m| mods & m.0 != 0).map(|m| m.1).collect();
        let (own, locked) = self.mods.mask();
        // 修飾キーの知らせ (Err: 押しているもの、CapsLock) と、キー (Ok: 番号、押したか)
        let downs = with.iter().map(|k| Ok((*k, 1))).chain([Err((mods, 0))]).chain(codes.iter().map(|k| Ok((*k, 1))));
        let ups = codes.iter().rev().map(|k| Ok((*k, 0))).chain(with.iter().rev().map(|k| Ok((*k, 0))));
        for e in downs.chain(ups).chain([Err((own, locked))]) {
            let serial = self.next_serial();
            let Some(c) = self.clients.get_mut(&f.client) else { break };
            for kb in c.keyboards.clone() {
                match e {
                    Ok((k, v)) => c.conn.send(kb, 3, &[Arg::U(serial), Arg::U(wl::now_ms()), Arg::U(k as u32), Arg::U(v)]),
                    Err((d, l)) => c.conn.send(kb, 4, &[Arg::U(serial), Arg::U(d), Arg::U(0), Arg::U(l), Arg::U(0)]),
                }
            }
        }
        Ok(())
    }

    /// 作業中の窓に字を打つ: 入力欄 (zwp_text_input_v3) があれば確定した字として、なければキーで
    fn hand_text(&mut self, s: &str) -> Result<(), String> {
        let f = self.focus.ok_or("no window has the keyboard")?;
        if self.im.as_ref().is_some_and(|im| im.active && im.draft.is_some()) {
            return Err("the input method is in the middle of a word".into());
        }
        let Some(c) = self.clients.get_mut(&f.client) else { return Err("the window is gone".into()) };
        if let Some((id, t)) = c.text_inputs.iter().find(|(_, t)| t.enabled && t.entered == Some(f.surface)) {
            c.conn.send(*id, 3, &[Arg::S(s)]);
            c.conn.send(*id, 5, &[Arg::U(t.serial)]);
            return Ok(());
        }
        let keys: Option<Vec<(u32, u16)>> = s.chars().map(|c| hand::typed(c, &self.config.layout)).collect();
        for (m, k) in keys.ok_or("this window has no text field open: only the characters on the keyboard")? {
            self.hand_keys(m, &[k])?;
        }
        Ok(())
    }

    /// いまの机の上: モニター、ワークスペース、窓。false のことは書かない
    fn see(&self) -> serde_json::Map<String, serde_json::Value> {
        use serde_json::{Map, json};
        let yes = |v: &mut serde_json::Value, flags: &[(&str, bool)]| flags.iter().filter(|f| f.1).for_each(|f| v[f.0] = true.into());
        let screens = self.outs.iter().enumerate().map(|(i, o)| {
            let mut v = json!({ "name": o.name, "rect": [o.rect.x, o.rect.y, o.rect.w, o.rect.h], "hz": (o.refresh + 500) / 1000, "workspace": o.ws });
            yes(&mut v, &[("active", i == self.at)]);
            v
        });
        let spaces = self.spaces.iter().map(|(n, s)| {
            let layout = match s.layout {
                Layout::SplitH => "splith",
                Layout::SplitV => "splitv",
                Layout::Tabbed => "tabbed",
            };
            json!({ "n": n, "screen": self.outs[s.out].name, "layout": layout, "tiling": s.tiled, "windows": s.wins.len() + s.floats.len() })
        });
        let wins = self.spaces.iter().flat_map(|(n, s)| s.wins.iter().chain(&s.floats).map(move |w| (*w, Some(*n), s.fullscreen == Some(*w))));
        let all = wins.chain(self.walls.iter().map(|w| (*w, None, false))).chain(self.panel.map(|p| (p.win, None, false)));
        let windows = all.filter_map(|(w, n, full)| {
            let s = self.clients.get(&w.client)?.surfaces.get(&w.surface)?;
            let mut v = json!({ "id": format!("{}.{}", w.client, w.surface), "app": s.app_id, "title": s.title, "pid": self.clients[&w.client].pid });
            if let Some(n) = n {
                v["workspace"] = n.into();
            }
            // 見えている窓だけ、場所がある
            if let Some(r) = self.rect_of(w) {
                v["rect"] = json!([r.x, r.y, r.w, r.h]);
            }
            yes(&mut v, &[("focused", self.focus == Some(w)), ("floating", self.is_float(w)), ("fullscreen", full), ("wallpaper", self.walls.contains(&w)), ("panel", self.is_panel(w))]);
            Some(v)
        });
        let mut v = Map::new();
        v.insert("screens".into(), screens.collect());
        v.insert("workspaces".into(), spaces.collect());
        v.insert("windows".into(), windows.collect());
        v.insert("card_width".into(), self.card_width().into());
        if let Some((w, ..)) = self.part_at(self.ptr.0, self.ptr.1) {
            v.insert("over".into(), format!("{}.{}", w.client, w.surface).into());
        }
        if self.inside {
            v.insert("inside_wallpaper".into(), true.into());
        }
        if let Some(ms) = self.hand.idle(wl::now_ms()) {
            v.insert("person_idle_ms".into(), ms.into());
        }
        v
    }

    /// surface が入っている窓 (子の窓や popup なら、もとの窓) と、絵の左上が画面のどこか
    fn within(&self, (cid, sid): feel::Id) -> Option<(Win, (i32, i32))> {
        let c = self.clients.get(&cid)?;
        let (mut top, mut at) = (sid, (0, 0));
        while let Some(s) = c.surfaces.get(&top)
            && let Some(p) = s.parent
        {
            (top, at) = (p, (at.0 + s.pos.0, at.1 + s.pos.1));
        }
        let o = self.surface_origin(Win { client: cid, surface: top })?;
        while let Some(p) = c.surfaces.get(&top).and_then(|s| s.popup) {
            top = p.parent;
        }
        Some((Win { client: cid, surface: top }, (o.0 + at.0, o.1 + at.1)))
    }

    /// 番号 n のあとに変わったところ (なければ、いまの番号だけ)。場所は画面の画素で、GPU が描いた窓なら空
    fn since(&mut self, n: Option<u32>) -> serde_json::Map<String, serde_json::Value> {
        let now = wl::now_ms();
        let mut v = serde_json::Map::new();
        v.insert("turn".into(), self.feel.watch(now).into());
        let Some(n) = n else { return v };
        let mut all: Vec<serde_json::Value> = vec![];
        for (id, m) in self.feel.since(n) {
            let Some((w, (ox, oy))) = self.within(id) else { continue };
            let popup = self.clients[&id.0].surfaces.get(&id.1).is_some_and(|s| s.popup.is_some());
            let clip = if popup { Some(self.outs[self.out_of(id.0, id.1)].rect) } else { self.rect_of(w) };
            let Some(clip) = clip else { continue };
            let at: Vec<_> = m.at.iter().map(|r| clip.and(Rect { x: r[0] + ox, y: r[1] + oy, w: r[2], h: r[3] })).filter(|r| r.w > 0 && r.h > 0).map(|r| [r.x, r.y, r.w, r.h]).collect();
            if m.gpu || !at.is_empty() {
                all.push(serde_json::json!({ "id": format!("{}.{}", w.client, w.surface), "at": at }));
            }
        }
        v.insert("changed".into(), all.into());
        if let Some(ms) = self.feel.still(n, now) {
            v.insert("still_ms".into(), ms.into());
        }
        // 渡したキーやボタンを、まだ読んでいない窓 (読むと、描いてから pong を返す)
        let late = self.focus.into_iter().chain(self.ptr_win).chain(self.panel.map(|p| p.win));
        let mut late: Vec<_> = late.filter(|w| self.clients.get(&w.client).is_some_and(|c| c.pinged != c.ponged)).map(|w| format!("{}.{}", w.client, w.surface)).collect();
        late.sort();
        late.dedup();
        v.insert("waiting".into(), late.into());
        // 押したアイコンの窓が、まだ出ていない
        if self.opening.is_some() {
            v.insert("opening".into(), true.into());
        }
        v
    }

    /// いま見えている字と、その場所 (画面の画素): バーのものと、窓が ai_words_manager_v1 で伝えたもの。ほかの窓の下のものは入れない
    fn read(&mut self) -> serde_json::Map<String, serde_json::Value> {
        use serde_json::json;
        let row = |r: Rect, t: &str| json!([r.x, r.y, r.w, r.h, t]);
        let (mut all, mut silent) = (vec![], vec![]);
        for i in 0..self.outs.len() {
            let Some(b) = self.bar_rect(i).filter(|_| !self.full(i) && (i != 0 || !self.inside)) else { continue };
            let name = self.app_name(i);
            let (clock, x) = self.bar_right(i);
            let wide = |t: &str| self.text.as_ref().map_or(0, |f| f.width(t, BAR_FONT));
            // アイコンは、プログラムの名前で (ことばがあれば、そのあとに)
            let icon = |n: usize| if n == 0 { "ai".into() } else { format!("{} {}", self.items[n].name, tinted(&self.items[n].icon).1).trim_end().to_string() };
            let mut words: Vec<_> = self.item_rects(i).into_iter().map(|(n, r)| row(r, &icon(n))).collect();
            words.insert(1.min(words.len()), row(Rect { x: b.x + AI_W, w: wide(&name), ..b }, &name));
            words.push(row(Rect { x, w: wide(clock), ..b }, clock));
            words.extend(self.bar_labels(i).into_iter().map(|(n, r)| row(r, &n.to_string())));
            all.push(json!({ "in": "bar", "screen": self.outs[i].name, "words": words }));
        }
        let card = |w: &Win| self.cards.contains(w);
        let over = |x: i32, y: i32| match self.target_at(x, y) {
            Some((w, _)) if self.popups.contains(&w) => Some(w),
            _ => self.part_at(x, y).map(|p| p.0),
        };
        let wins = self.walls.last().copied().into_iter().chain((0..self.outs.len()).flat_map(|i| self.wins_on(i))).chain(self.cards.iter().copied());
        for w in wins.chain(self.panel.map(|p| p.win)).chain(self.popups.iter().copied()) {
            let Some(s) = self.clients.get(&w.client).and_then(|c| c.surfaces.get(&w.surface)) else { continue };
            let Some((top, (ox, oy))) = self.within((w.client, w.surface)) else { continue };
            let id = format!("{}.{}", top.client, top.surface);
            let Some(words) = &s.words else {
                if !silent.contains(&id) {
                    silent.push(id);
                }
                continue;
            };
            let clip = self.rect_of(w);
            let seen = words.iter().filter_map(|(r, t)| {
                let r = Rect { x: r.x + ox, y: r.y + oy, ..*r };
                let (x, y) = (r.x + r.w / 2, r.y + r.h / 2);
                (clip.is_none_or(|c| c.contains(x, y)) && (card(&w) || over(x, y) == Some(w))).then(|| row(clip.map_or(r, |c| c.and(r)), t))
            });
            let mut v = json!({ "id": id, "app": self.clients[&top.client].surfaces[&top.surface].app_id, "words": seen.collect::<Vec<_>>() });
            if card(&w) {
                v["card"] = true.into();
            }
            all.push(v);
        }
        let mut v = serde_json::Map::new();
        v.insert("read".into(), all.into());
        v.insert("silent".into(), silent.into());
        v
    }

    /// 光の輪と波とことばを、時刻にあわせる (変わったところを描きなおす)。頼みがとだえていたら、ボタンを離す
    fn glow(&mut self) {
        let now = wl::now_ms();
        if self.hand.lost(now) {
            self.let_go();
        }
        let next = self.hand.glow(now, Some(self.ptr).filter(|_| self.ptr_shown && !self.ptr_hidden));
        if next == self.hand.shown {
            return;
        }
        let was = std::mem::replace(&mut self.hand.shown, next.clone());
        for g in was.iter().filter(|g| !next.contains(g)).chain(next.iter().filter(|g| !was.contains(g))) {
            if matches!(g, Glow::Say(..)) {
                self.mark_said();
            }
            for (x, y, w, h) in g.rects() {
                self.mark_rect(Rect { x, y, w, h });
            }
        }
    }

    /// ことばの出るところ (言ったときにポインタのあったモニターの、下のまんなか) と、字の大きさ
    fn said_rect(&self) -> Option<(Rect, f32)> {
        let (lines, i) = self.hand.said()?;
        let t = self.text.as_ref()?;
        let o = self.outs[i].rect;
        let size = say_size(o.h);
        let step = (size * 1.5) as i32;
        let w = lines.iter().map(|l| t.width(l, size)).max()? + 3 * step;
        let h = lines.len() as i32 * step + step / 2;
        let bar = if self.config.bar.as_ref().is_some_and(|b| !b.0) { self.bar_h() } else { 0 };
        Some((Rect { x: o.x + (o.w - w) / 2, y: o.y + o.h - bar - SAY_GAP - h, w, h }, size))
    }

    fn mark_said(&mut self) {
        if let Some((r, _)) = self.said_rect() {
            self.mark_rect(r);
        }
    }

    fn draw_glow(&mut self) {
        for g in self.hand.shown.clone() {
            if let Glow::Say(a, n) = g {
                self.draw_said(a, n);
            }
            for (x, y, w, h) in g.rects() {
                let r = self.fb_clip().and(Rect { x, y, w, h });
                for y in r.y..r.y + r.h {
                    for x in r.x..r.x + r.w {
                        self.fb.blend(x, y, HAND, g.at(x, y));
                    }
                }
            }
        }
    }

    /// ことば: 角の丸い地に、ai のアイコンと字。a は濃さ。声が言った spoken 字には、色をつける
    fn draw_said(&mut self, a: u32, mut spoken: u32) {
        let Some((r, size)) = self.said_rect() else { return };
        let seen = self.fb_clip().and(r);
        if seen.w <= 0 || seen.h <= 0 {
            return;
        }
        let Some(t) = self.text.take() else { return };
        let step = (size * 1.5) as i32;
        let mut fb = Faint { fb: &mut self.fb, a, x: (r.x, r.x + r.w) };
        text::round(&mut fb, (r.x, r.y, r.w, r.h), step, HAND, 90);
        text::round(&mut fb, (r.x + 2, r.y + 2, r.w - 4, r.h - 4), step - 2, SAY_BG, SAY_A);
        let (icon, _, rgb) = tinted(AI);
        t.icon(&mut fb, icon, r.x + step, r.y + r.h / 2, size * 1.3, rgb);
        for (l, i) in self.hand.said().map_or(&[][..], |s| s.0).iter().zip(0..) {
            let (x, y) = (r.x + 2 * step, r.y + step / 4 + step * i + (size * 1.1) as i32);
            // 同じ字を 2 度、色の境で分けて描く (境が動いても、字はゆれない)
            let edge = match hand::spoken_part(l, &mut spoken) {
                0 => r.x,
                n => x + t.width(&l[..n], size),
            };
            for (from, to, rgb) in [(r.x, edge, HAND), (edge, r.x + r.w, FG)] {
                fb.x = (from, to);
                t.draw(&mut fb, l, x, y, size, rgb);
            }
        }
        self.text = Some(t);
    }

    /// 浮いた窓 w から見て、向き (x, y) でいちばん近い浮いた窓
    fn float_beside(&self, w: Win, x: i32, y: i32) -> Option<Win> {
        let mid = |w: Win| self.rect_of(w).map(|r| (r.x + r.w / 2, r.y + r.h / 2));
        let (cx, cy) = mid(w)?;
        let others = self.seen(w)?.1.floats.iter().copied().filter(|o| *o != w);
        others
            .filter_map(|o| mid(o).map(|(ox, oy)| (o, ox - cx, oy - cy)))
            .filter(|(_, dx, dy)| dx * x + dy * y > 0)
            .min_by_key(|(_, dx, dy)| dx * dx + dy * dy)
            .map(|(o, _, _)| o)
    }

    /// (x, y) にある窓の中身と、その場所
    fn win_at(&self, x: i32, y: i32) -> Option<(Win, Rect)> {
        self.part_at(x, y).filter(|p| p.2 == Part::Body).map(|(w, r, _)| (w, r))
    }

    /// (x, y) にある窓と、その中身の場所と、窓のどこか。タブの並んだ帯では、そのタブの窓
    fn part_at(&self, x: i32, y: i32) -> Option<(Win, Rect, Part)> {
        let i = self.out_at(x, y);
        // 壁紙の窓は、中に入っているときだけ
        if let Some(&w) = self.walls.last().filter(|_| self.inside && i == 0) {
            return self.rect_of(w).filter(|r| r.contains(x, y)).map(|r| (w, r, Part::Body));
        }
        if let Some((w, r)) = self.panel.and_then(|p| Some((p.win, self.rect_of(p.win)?))).filter(|(_, r)| r.contains(x, y)) {
            return Some((w, r, Part::Body));
        }
        self.wins_on(i).into_iter().rev().find_map(|w| {
            let r = self.rect_of(w)?;
            if r.contains(x, y) {
                return Some((w, r, Part::Body));
            }
            let o = outer(r);
            if !self.framed(w) || !o.contains(x, y) {
                return None;
            }
            if let Some(k) = KNOBS.into_iter().find(|k| k.rect(o).contains(x, y)) {
                return Some((w, r, Part::Knob(k)));
            }
            let tab = self.tab_rects(w, o).into_iter().find(|(_, t)| t.contains(x, y)).map_or(w, |(t, _)| t);
            Some((tab, r, Part::Title))
        })
    }

    /// 題の帯と枠のある窓か (並んでいるか浮いていて、全画面でないもの)
    fn framed(&self, w: Win) -> bool {
        self.seen(w).is_some_and(|(_, ws)| ws.fullscreen != Some(w))
    }

    fn pointer_moved(&mut self, old: (i32, i32)) {
        self.ptr_shown = true;
        if self.ptr_hidden {
            // 窓が消している: 出すのは hide_cursor(false) のとき
        } else if self.fb.hw_cursor() {
            self.fb.move_cursor(self.ptr.0, self.ptr.1);
            if self.fb.flips().is_none() {
                // めくらない装置では、カーソルだけが先に動く
                (0..self.outs.len()).for_each(|i| self.shoot(i, now_us()));
            }
        } else {
            // カーソルの絵のまわりだけ (いちばん長い行は 10 画素)
            self.mark_rect(Rect { x: old.0 - 1, y: old.1 - 1, w: CURSOR_W + 2, h: CURSOR_H + 2 });
            self.mark_rect(Rect { x: self.ptr.0 - 1, y: self.ptr.1 - 1, w: CURSOR_W + 2, h: CURSOR_H + 2 });
        }
        if let Some(d) = self.drag {
            let (x, y) = (self.ptr.0 + d.dx, self.ptr.1 + d.dy);
            match self.float_at.get(&(d.win.client, d.win.surface)).copied() {
                // 大きさは 8 画素ごと (窓に描きなおしてもらう回数を減らす)
                Some((wx, wy)) if d.size => self.float_resize(d.win, (x - wx) & !7, (y - wy) & !7),
                _ => self.float_move(d.win, x, y),
            }
            return;
        }
        let over = self.part_at(self.ptr.0, self.ptr.1).and_then(|p| if let Part::Knob(k) = p.2 { Some((p.0, k)) } else { None });
        if over != self.over {
            // 印は、どのボタンにも出る
            for (w, k) in [over, self.over].into_iter().flatten().flat_map(|(w, _)| KNOBS.map(|k| (w, k))) {
                if let Some(r) = self.rect_of(w) {
                    self.mark_rect(k.rect(outer(r)));
                }
            }
            self.over = over;
        }
        let hit = self.pointed();
        let now = hit.map(|(w, _)| w);
        let serial = self.next_serial();
        if now != self.ptr_win {
            if let Some(o) = self.ptr_win {
                if let Some(c) = self.clients.get_mut(&o.client) {
                    for p in c.pointers.clone() {
                        c.conn.send(p, 1, &[Arg::U(serial), Arg::O(o.surface)]);
                        c.frame(p);
                    }
                }
            }
            if let Some((n, o)) = hit {
                if let Some(c) = self.clients.get_mut(&n.client) {
                    for p in c.pointers.clone() {
                        c.conn.send(p, 0, &[Arg::U(serial), Arg::O(n.surface), Arg::F((self.ptr.0 - o.0) as f64), Arg::F((self.ptr.1 - o.1) as f64)]);
                        c.frame(p);
                        // enter のあとに motion も (GTK は motion で「上にいる」を決めるものがある)
                        c.conn.send(p, 2, &[Arg::U(wl::now_ms()), Arg::F((self.ptr.0 - o.0) as f64), Arg::F((self.ptr.1 - o.1) as f64)]);
                        c.frame(p);
                    }
                }
            }
            self.ptr_win = now;
            self.held.clear();
            // 前の窓が消していたら出す (新しい窓は、消したければ enter のあとで set_cursor をたのむ)
            self.hide_cursor(false);
            self.constrain();
        } else if let Some((n, o)) = hit {
            if let Some(c) = self.clients.get_mut(&n.client) {
                for p in c.pointers.clone() {
                    c.conn.send(p, 2, &[Arg::U(wl::now_ms()), Arg::F((self.ptr.0 - o.0) as f64), Arg::F((self.ptr.1 - o.1) as f64)]);
                    c.frame(p);
                }
            }
        }
    }

    /// ホイールを 1 段ずつ、指しているところの窓へ wl_pointer.axis で (steps: 正で下)
    fn wheel(&mut self, steps: i32) {
        let Some(w) = self.ptr_win else { return };
        if let Some(c) = self.clients.get_mut(&w.client) {
            for p in c.pointers.clone() {
                c.conn.send(p, 4, &[Arg::U(wl::now_ms()), Arg::U(0), Arg::F(steps as f64 * 10.0)]);
                c.frame(p);
            }
        }
    }

    fn button(&mut self, code: u16, value: i32) {
        if value == 2 {
            return;
        }
        // QEMU の virtio のタブレットはホイールを BTN_GEAR_DOWN (0x150) / BTN_GEAR_UP (0x151) で送る
        if code == 0x150 || code == 0x151 {
            if value == 1 {
                self.wheel(if code == 0x151 { -1 } else { 1 });
            }
            return;
        }
        // floating_modifier + 左ボタン: 浮いた窓をつかんで動かす。右ボタン: 大きさを変える (クライアントには送らない)
        if self.drag.is_some() {
            if value == 0 {
                self.drag = None;
                self.eaten.retain(|&k| k != code);
                self.pointer_moved(self.ptr);
            }
            return;
        }
        if value == 0 && code == keys::BTN_LEFT
            && let Some((w, k)) = self.pressed.take().filter(|w| self.over == Some(*w))
        {
            match k {
                Knob::Close => self.ask_close(w),
                // 窓が動くので、ポインタの下のものを見なおす
                Knob::Float => {
                    self.toggle_float(w);
                    self.pointer_moved(self.ptr);
                }
            }
        }
        let fm = self.config.float_mod;
        if value == 1 && matches!(code, keys::BTN_LEFT | keys::BTN_RIGHT) && fm != 0 && self.mods.mask().0 & fm == fm {
            let (x, y) = self.ptr;
            if let Some((w, r)) = self.win_at(x, y).filter(|(w, _)| self.is_loose(*w)) {
                let size = code == keys::BTN_RIGHT;
                let (cx, cy) = if size { (r.x + r.w, r.y + r.h) } else { (r.x, r.y) };
                self.drag = Some(Drag { win: w, dx: cx - x, dy: cy - y, size });
                self.set_focus(Some(w));
                return;
            }
        }
        // aiwm が使った押しは、離したのも窓へは送らない
        if value == 1 && self.press(code) {
            self.eaten.push(code);
            return;
        }
        if let Some(i) = self.eaten.iter().position(|&k| k == code).filter(|_| value == 0) {
            self.eaten.remove(i);
            return;
        }
        self.held.retain(|&k| k != code);
        if let Some(w) = self.ptr_win {
            if value == 1 {
                self.held.push(code);
            }
            if value == 1 && code == keys::BTN_LEFT && !self.locked(w) && let Some((ox, oy)) = self.surface_origin(w) {
                self.clicked = Some((w, self.ptr.0 - ox, self.ptr.1 - oy));
                // 下書きのとちゅうで、ほかを押した: 下書きも候補もそこへ
                if self.draft_rect().is_some() {
                    self.mark_all();
                    self.im_popup_rect();
                }
            }
            let serial = self.next_serial();
            if std::env::var_os("AIWM_DEBUG").is_some() {
                eprintln!("aiwm: button {} {} -> client {} surface {} at {:?}", code, value, w.client, w.surface, self.ptr);
            }
            if let Some(c) = self.clients.get_mut(&w.client) {
                for p in c.pointers.clone() {
                    c.conn.send(p, 3, &[Arg::U(serial), Arg::U(wl::now_ms()), Arg::U(code as u32), Arg::U(value as u32)]);
                    c.frame(p);
                }
            }
        }
        // 窓の外で離した: いま指しているものへ
        if value == 0 && self.held.is_empty() && self.pointed().map(|h| h.0) != self.ptr_win {
            self.pointer_moved(self.ptr);
        }
    }

    /// ボタンを押した。aiwm が使ったら true (バー、題の帯、開いているものを閉じる)。窓の中なら作業中にして false
    fn press(&mut self, code: u16) -> bool {
        let (x, y) = self.ptr;
        // popup の外を押した: popup を閉じてもらい、この押したのは使わない (メニューの外のクリック)
        if !self.popups.is_empty() && !self.target_at(x, y).is_some_and(|(w, _)| self.popups.contains(&w)) {
            self.dismiss_popups();
            return true;
        }
        if self.ptr_win.is_some_and(|w| self.popups.contains(&w)) {
            return false;
        }
        // パネルの外を押した: パネルを閉じる。押したのは、ほかのアイコンでなければ使わない
        let out = self.out_at(x, y);
        let item = self.item_rects(out).into_iter().find(|(_, r)| r.contains(x, y)).map(|(n, _)| n);
        if let Some(p) = self.panel.filter(|p| !self.rect_of(p.win).is_some_and(|r| r.contains(x, y))) {
            self.close_panel();
            if item.is_none_or(|i| (i, out) == (p.item, p.out)) {
                return true;
            }
        }
        self.go_to(out);
        if let Some(i) = item {
            self.open_item(i, code);
            return true;
        }
        if let Some(n) = self.bar_hit(x, y) {
            self.switch_to(n);
            return true;
        }
        let Some((w, r, part)) = self.part_at(x, y) else { return false };
        match part {
            Part::Body => {}
            Part::Knob(k) if code == keys::BTN_LEFT => {
                self.pressed = Some((w, k));
                return true;
            }
            // 浮いた窓は、帯をつかんで動かす
            Part::Title if code == keys::BTN_LEFT && self.is_loose(w) => self.drag = Some(Drag { win: w, dx: r.x - x, dy: r.y - y, size: false }),
            _ => {}
        }
        self.set_focus(Some(w));
        part != Part::Body
    }

    // ---- 描く ----

    fn render(&mut self) {
        for i in 0..self.outs.len() {
            if let Some((x0, y0, x1, y1)) = self.draw(i, None) {
                self.fb.present_rect(x0 as usize, y0 as usize, x1 as usize, y1 as usize);
                self.changed(i, Some((x0, y0, x1, y1)));
                self.shoot(i, now_us());
            }
        }
    }

    /// モニター i を次にめくる時刻 (μs。すぐなら 0)。めくるものがないか、まだめくっているとちゅうなら None
    fn flip_at(&self, i: usize) -> Option<u64> {
        let (d, o) = (self.fb.flips()?, &self.outs[i]);
        if d.busy(i) || !(o.dirty.is_some() || o.fresh || d.cursor_moved(i)) {
            return None;
        }
        // plane の窓が動いているときに、aiwm の絵やカーソルだけ先にめくると、窓の次の絵がその次の vblank になってしまう。
        // 窓の絵が来るのを、vblank のあいだの 3/5 まで待つ
        let wait = if o.plane.is_some() && !o.fresh { o.vblank + 600_000_000 / o.refresh as u64 } else { 0 };
        Some(wait.max(o.retry))
    }

    /// モニター i をめくる (flips() の装置): 窓の GPU のバッファを 1 つ plane に決め、のこりを描いて、いっしょに次の vblank で出す
    fn flip(&mut self, i: usize) {
        let next = self.pick(i);
        let place = |p: &Option<OnPlane>| p.as_ref().map(|p| p.place());
        let o = &mut self.outs[i];
        if place(&next) != place(&o.plane) {
            for (x, y, w, h) in [&next, &o.plane].into_iter().flatten().map(|p| p.at.dst).collect::<Vec<_>>() {
                o.mark(Rect { x, y, w: w as i32, h: h as i32 });
            }
        }
        let hole = next.as_ref().map(|p| (p.client, p.surface));
        let dirty = self.draw(i, hole);
        self.changed(i, dirty);
        let r = self.fb.flip(i, dirty, next.as_ref().map(|p| p.at));
        let o = &mut self.outs[i];
        match r {
            Ok(()) => {
                o.leaving = std::mem::replace(&mut o.plane, next).map(|p| p.shown);
                o.fresh = false;
                o.flying = (std::mem::take(&mut o.frames), std::mem::take(&mut o.feedback));
            }
            Err(e) => {
                o.mark(o.rect);
                match next {
                    // この形は plane に出せない: CPU で写す
                    Some(p) => {
                        eprintln!("aiwm: client {}: {}x{} on the plane: {} (copying it)", p.client, p.at.dst.2, p.at.dst.3, e);
                        p.shown.dma.refused.set(true);
                    }
                    None => {
                        eprintln!("aiwm: {}: flip: {}", o.name, e);
                        o.retry = now_us() + 100_000;
                    }
                }
            }
        }
    }

    /// モニター i がめくり終わった: 前のバッファを返し、frame コールバックと wp_presentation_feedback に時刻を送る
    fn flipped(&mut self, i: usize, f: drm::Flipped) {
        let o = &mut self.outs[i];
        o.vblank = f.us;
        o.leaving = None;
        let (frames, feedback) = std::mem::take(&mut o.flying);
        for (cid, cb) in frames {
            let Some(c) = self.clients.get_mut(&cid) else { continue };
            c.conn.send(cb, 0, &[Arg::U((f.us / 1000) as u32)]);
            c.conn.send(1, 1, &[Arg::U(cb)]);
            c.objs.remove(&cb);
        }
        for (cid, sid, id) in feedback {
            let Some(c) = self.clients.get_mut(&cid) else { continue };
            // sync_output (0)、presented (1: 秒、ナノ秒、次の vblank まで、vblank の番号、どう出したか)
            let outs: Vec<u32> = c.objs.iter().filter(|o| matches!(o.1, Obj::Output(n) if *n == i)).map(|o| *o.0).collect();
            for o in outs {
                c.conn.send(id, 0, &[Arg::O(o)]);
            }
            let s = f.us / 1_000_000;
            // vsync、hw_clock、hw_completion。写さずに出したら zero_copy も
            let copied = !self.outs[i].shows(cid, sid);
            let period = 1_000_000_000_000 / self.outs[i].refresh as u64;
            let v = [(s >> 32) as u32, s as u32, (f.us % 1_000_000 * 1000) as u32, period as u32, 0, f.seq, if copied { 7 } else { 15 }];
            c.conn.send(id, 1, &v.map(Arg::U));
            c.conn.send(1, 1, &[Arg::U(id)]);
            c.objs.remove(&id);
        }
        self.shoot(i, f.us);
    }

    /// モニター i の絵の area が変わった: 録るものの写しが古くなる
    fn changed(&mut self, i: usize, area: Option<drm::Area>) {
        let r = self.outs[i].rect;
        let area = area.map(|a| (a.0 - r.x, a.1 - r.y, a.2 - r.x, a.3 - r.y));
        self.captures.iter_mut().filter(|k| k.out == i).for_each(|k| k.mark(area));
    }

    /// モニター i に出ているものを、録るものに渡す (lib/capture.rs)。us はそれが出た時刻
    fn shoot(&mut self, i: usize, us: u64) {
        let (r, stride) = (self.outs[i].rect, self.fb.stride);
        let cursor = self.ptr_shown && !self.ptr_hidden && self.fb.hw_cursor();
        let (cx, cy) = if cursor { (self.ptr.0 - r.x, self.ptr.1 - r.y) } else { (-1, -1) };
        for k in self.captures.iter_mut().filter(|k| k.out == i) {
            let Some(c) = self.clients.get_mut(&k.client) else { continue };
            let plane = self.outs[i].plane.as_ref();
            let Some((serial, slot, new)) = k.take(self.fb.pixels(), stride, (r.x, r.y), plane.map(|p| p.shown.clone())) else { continue };
            for n in k.gone() {
                c.conn.send(k.id, 3, &[Arg::U(n)]);
            }
            let (mut n, mut src, mut dst) = (0, (0, 0), (0, 0, 0, 0));
            if let Some(p) = plane {
                let (b, first) = (&p.shown.dma, k.number(&p.shown.dma));
                (n, src, dst) = (first.0, p.at.src, (p.at.dst.0 - r.x, p.at.dst.1 - r.y, p.at.dst.2, p.at.dst.3));
                if first.1 {
                    let d = &b.d;
                    let args = [n, d.w, d.h, d.format, (d.modifier >> 32) as u32, d.modifier as u32, d.offset, d.stride].map(Arg::U);
                    match d.fd.try_clone() {
                        Ok(fd) => c.conn.send_fd(k.id, 1, &args, fd),
                        Err(_) => n = 0,
                    }
                }
            }
            let args = [serial, (us >> 32) as u32, us as u32, slot as u32, new as u32, n, src.0, src.1].map(Arg::U);
            let place = [dst.0, dst.1, dst.2 as i32, dst.3 as i32, cx, cy].map(Arg::I);
            c.conn.send(k.id, 2, &args.into_iter().chain(place).collect::<Vec<_>>());
        }
    }

    /// だれも使わなくなった GPU のバッファ (explicit sync でないもの) に wl_buffer.release
    fn release_freed(&mut self) {
        for (cid, bid, d) in self.freed.take() {
            if let Some(c) = self.clients.get_mut(&cid)
                && matches!(c.objs.get(&bid), Some(Obj::GpuBuffer(b)) if std::ptr::eq(Rc::as_ptr(b), d.as_ptr()))
            {
                c.conn.send(bid, 0, &[]);
            }
        }
    }

    /// モニター i に見えている surface: (クライアント, surface, 見えているところ, surface の左上)
    fn visible(&self, i: usize) -> Vec<(usize, u32, Rect, (i32, i32))> {
        let screen = self.outs[i].rect;
        let mut out = vec![];
        let mut tree = |w: Win, (ox, oy): (i32, i32), clip: Rect| {
            let Some(c) = self.clients.get(&w.client) else { return };
            let mut todo = vec![(w.surface, ox, oy, 0)];
            while let Some((sid, x, y, depth)) = todo.pop() {
                let Some(s) = c.surfaces.get(&sid) else { continue };
                let r = clip.and(Rect { x, y, w: s.iw as i32, h: s.ih as i32 });
                if r.w > 0 && r.h > 0 {
                    out.push((w.client, sid, r, (x, y)));
                }
                for k in s.stack.iter().filter(|k| **k != sid && depth < 8) {
                    if let Some(ks) = c.surfaces.get(k) {
                        todo.push((*k, x + ks.pos.0, y + ks.pos.1, depth + 1));
                    }
                }
            }
        };
        let cards = if i == 0 { self.cards.clone() } else { vec![] };
        for w in self.walls.iter().copied().chain(self.wins_on(i)).chain(cards).chain(self.panel.map(|p| p.win)) {
            let Some(r) = self.rect_of(w) else { continue };
            let ((gx, gy), (gw, gh)) = (self.geom_off(w), self.float_size(w));
            tree(w, (r.x - gx, r.y - gy), screen.and(Rect { x: r.x, y: r.y, w: r.w.min(gw), h: r.h.min(gh) }));
        }
        for &w in &self.popups {
            if let Some(o) = self.surface_origin(w) {
                tree(w, o, screen);
            }
        }
        out
    }

    /// モニター i の plane に出す窓のバッファ: 見えている、透けない GPU のバッファのうち、いちばん大きいもの。のこりは CPU で写しておく
    fn pick(&mut self, i: usize) -> Option<OnPlane> {
        self.gpu.as_ref()?;
        let seen: Vec<_> = self.visible(i).into_iter().filter_map(|(c, sid, r, o)| Some((c, sid, r, o, self.clients[&c].surfaces[&sid].gpu.clone()?))).collect();
        let best = seen.iter().filter(|v| v.4.dma.opaque && !v.4.dma.refused.get() && !self.copy).max_by_key(|v| v.2.w * v.2.h);
        let next = best.map(|(c, sid, r, o, g)| OnPlane {
            client: *c,
            surface: *sid,
            shown: g.clone(),
            at: drm::Layer { fb: g.dma.fb, src: ((r.x - o.0) as u32, (r.y - o.1) as u32), dst: (r.x, r.y, r.w as u32, r.h as u32) },
        });
        for (cid, sid, _, _, g) in seen {
            if next.as_ref().is_some_and(|n| (n.client, n.surface) == (cid, sid)) {
                continue;
            }
            let s = self.clients.get_mut(&cid).unwrap().surfaces.get_mut(&sid).unwrap();
            if !s.loaded && !g.dma.read(&mut s.image) {
                eprintln!("aiwm: client {}: cannot read the dma-buf", cid);
                s.image.clear();
            }
            s.loaded = true;
        }
        next
    }

    /// モニター i の変わったところを描く。hole は plane に出す surface (そこは透明にあける)。描いた四角を返す
    fn draw(&mut self, i: usize, hole: Option<(usize, u32)>) -> Option<drm::Area> {
        let (x0, y0, x1, y1) = self.outs[i].dirty.take()?;
        let hole = |c: usize| hole.filter(|h| h.0 == c).map(|h| h.1);
        let stride = self.fb.stride;
        let bg = self.config.bg;
        // 変わった四角の外は描かない (文字やカーソルの blend も、fill_rect も、窓の絵も)
        self.fb.clip = (x0, y0, x1, y1);
        {
            let px = self.fb.pixels();
            for y in y0..y1 {
                px[y as usize * stride + x0 as usize..y as usize * stride + x1 as usize].fill(bg | OPAQUE);
            }
        }
        // 壁紙の層 (いちばん下)
        let (at, main) = (self.outs[i].rect, self.outs[0].rect);
        let wall = self.walls.last().copied().filter(|w| i == 0 && self.wall_shown(*w));
        if let Some((w, c)) = wall.and_then(|w| Some((w, self.clients.get(&w.client)?))) {
            let (gx, gy) = self.geom_off(w);
            let clip = Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 };
            let px = unsafe { std::slice::from_raw_parts_mut(self.fb.pixels().as_mut_ptr(), self.fb.pixels().len()) };
            draw_tree(px, stride, c, w.surface, main.x - gx, main.y - gy, clip, hole(w.client), 0);
        }
        // 並んだ窓と、その上に浮いた窓 (下から)
        let wins = self.wins_on(i);
        if self.ws_on(i).is_none_or(|ws| ws.wins.is_empty() && ws.floats.is_empty()) && wall.is_none() {
            self.draw_hint(at, y0, y1);
        }
        for w in wins {
            self.draw_window(w, hole(w.client));
        }
        if !self.full(i) {
            self.draw_bar(i, y0, y1);
        }
        // 知らせ (1 つ目のモニターだけ。壁紙の中にいるときも、全画面の窓の上にも。枠は窓が自分で描く)
        for w in if i == 0 { self.cards.clone() } else { vec![] } {
            let (Some(r), Some(c)) = (self.rect_of(w), self.clients.get(&w.client)) else { continue };
            let (gx, gy) = self.geom_off(w);
            // 列の中の、自分の場所の外は描かない
            let clip = Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 }.and(r);
            if clip.w <= 0 || clip.h <= 0 {
                continue;
            }
            let px = unsafe { std::slice::from_raw_parts_mut(self.fb.pixels().as_mut_ptr(), self.fb.pixels().len()) };
            draw_tree(px, stride, c, w.surface, r.x - gx, r.y - gy, clip, hole(w.client), 0);
        }
        // バーのアイコンのパネル (枠は窓が自分で描く)
        if let Some((w, r)) = self.panel.and_then(|p| Some((p.win, self.rect_of(p.win)?)))
            && let Some(c) = self.clients.get(&w.client)
        {
            let (gx, gy) = self.geom_off(w);
            let clip = Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 };
            let px = unsafe { std::slice::from_raw_parts_mut(self.fb.pixels().as_mut_ptr(), self.fb.pixels().len()) };
            draw_tree(px, stride, c, w.surface, r.x - gx, r.y - gy, clip, hole(w.client), 0);
        }
        // popup (メニューなど) はいちばん上に
        for w in self.popups.clone() {
            let Some((ox, oy)) = self.surface_origin(w) else { continue };
            let Some(c) = self.clients.get(&w.client) else { continue };
            let clip = Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 };
            let px = unsafe { std::slice::from_raw_parts_mut(self.fb.pixels().as_mut_ptr(), self.fb.pixels().len()) };
            draw_tree(px, stride, c, w.surface, ox, oy, clip, hole(w.client), 0);
        }
        self.draw_draft();
        // 入力メソッドの候補の窓は、そのまた上に
        if let Some((ic, sid, x, y, _)) = self.im_popup_place() {
            if let Some(c) = self.clients.get(&ic) {
                let clip = Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 };
                let px = unsafe { std::slice::from_raw_parts_mut(self.fb.pixels().as_mut_ptr(), self.fb.pixels().len()) };
                draw_tree(px, stride, c, sid, x, y, clip, hole(ic), 0);
            }
        }
        self.draw_glow();
        if self.ptr_shown && !self.ptr_hidden && !self.fb.hw_cursor() {
            self.draw_cursor(y0, y1);
        }
        self.fb.clip = (0, 0, self.width(), self.height());
        Some((x0, y0, x1, y1))
    }

    /// 窓 w を描く: 影、題の帯、中身、まわりの線。四すみは、先にとっておいた下の絵とまぜて丸くする
    fn draw_window(&mut self, w: Win, hole: Option<u32>) {
        let Some(r) = self.rect_of(w) else { return };
        let (framed, float) = (self.framed(w), self.is_float(w));
        let (o, reach) = (if framed { outer(r) } else { r }, if framed && float { SHADOW + SHADOW_Y } else { 0 });
        let dirty = self.fb_clip();
        let all = dirty.and(Rect { x: o.x - reach, y: o.y - reach, w: o.w + 2 * reach, h: o.h + 2 * reach });
        if all.w <= 0 || all.h <= 0 {
            return;
        }
        let on = self.front() == Some(w);
        if framed && float {
            self.draw_shadow(o, if on { SHADOW_A.0 } else { SHADOW_A.1 });
        }
        let under = framed.then(|| self.corners(o));
        if framed {
            self.draw_title(w, o, on);
            for side in [
                Rect { x: o.x, y: o.y, w: o.w, h: BORDER },
                Rect { x: o.x, y: o.y + o.h - BORDER, w: o.w, h: BORDER },
                Rect { x: o.x, y: o.y, w: BORDER, h: o.h },
                Rect { x: o.x + o.w - BORDER, y: o.y, w: BORDER, h: o.h },
            ] {
                self.fill_rect(side, LINE, dirty.y, dirty.y + dirty.h);
            }
        }
        self.fill_back(w, r, dirty.y, dirty.y + dirty.h);
        if let Some(c) = self.clients.get(&w.client) {
            // 窓として見せるところ (set_window_geometry があれば、影などを除いた部分) だけ。子の窓もまとめて、その外は切る
            let ((gx, gy), (gw, gh)) = (self.geom_off(w), self.float_size(w));
            let clip = dirty.and(Rect { x: r.x, y: r.y, w: r.w.min(gw), h: r.h.min(gh) });
            let px = unsafe { std::slice::from_raw_parts_mut(self.fb.pixels().as_mut_ptr(), self.fb.pixels().len()) };
            draw_tree(px, self.fb.stride, c, w.surface, r.x - gx, r.y - gy, clip, hole, 0);
        }
        if let Some(under) = under {
            self.round_off(o, &under);
        }
    }

    /// いま描いているところ (変わった四角)
    fn fb_clip(&self) -> Rect {
        let (x0, y0, x1, y1) = self.fb.clip;
        Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 }
    }

    /// 外側が o の窓の影。窓のうしろには描かない (透ける窓に見えてしまう)。四すみでは、円の外だけに
    fn draw_shadow(&mut self, o: Rect, deep: f32) {
        let c = self.fb_clip().and(Rect { x: o.x - SHADOW, y: o.y - SHADOW + SHADOW_Y, w: o.w + 2 * SHADOW, h: o.h + 2 * SHADOW });
        // 窓の形 (角の円の中心でできた四角) までの遠さ
        let far = |v: i32, at: i32, n: i32| (at + RADIUS - v).max(v + 1 - (at + n - RADIUS)).max(0) as f32;
        for y in c.y..c.y + c.h {
            let dy = far(y, o.y + SHADOW_Y, o.h);
            let hidden = y >= o.y && y < o.y + o.h;
            let edge = hidden && (y < o.y + RADIUS || y >= o.y + o.h - RADIUS);
            let (a, b) = if edge { (o.x + RADIUS, o.x + o.w - RADIUS) } else { (o.x, o.x + o.w) };
            let mut x = c.x;
            while x < c.x + c.w {
                if hidden && x >= a && x < b {
                    x = b;
                    continue;
                }
                let t = (1.0 - (far(x, o.x, o.w).hypot(dy) - RADIUS as f32).max(0.0) / SHADOW as f32).max(0.0);
                let out = if edge { (far(x, o.x, o.w).hypot(far(y, o.y, o.h)) - RADIUS as f32 + 0.5).clamp(0.0, 1.0) } else { 1.0 };
                self.fb.blend(x, y, 0, (deep * t * t * out) as u32);
                x += 1;
            }
        }
    }

    /// 外側が o の窓の、四すみの升目 (RADIUS x RADIUS) の点を順に: (場所, かどからの横、縦)
    fn corner_points(&self, o: Rect) -> Vec<((i32, i32), (i32, i32))> {
        let mut out = Vec::with_capacity((4 * RADIUS * RADIUS) as usize);
        for j in 0..RADIUS {
            for i in 0..RADIUS {
                for (x, y) in [(o.x + i, o.y + j), (o.x + o.w - 1 - i, o.y + j), (o.x + i, o.y + o.h - 1 - j), (o.x + o.w - 1 - i, o.y + o.h - 1 - j)] {
                    out.push(((x, y), (i, j)));
                }
            }
        }
        out
    }

    /// 四すみの、いまの絵
    fn corners(&mut self, o: Rect) -> Vec<u32> {
        let (c, stride) = (self.fb_clip(), self.fb.stride);
        let points = self.corner_points(o);
        let px = self.fb.pixels();
        points.into_iter().map(|((x, y), _)| if c.contains(x, y) { px[y as usize * stride + x as usize] } else { 0 }).collect()
    }

    /// 四すみを丸く: 円の外は、とっておいた絵 under にもどし、円のふちには線を
    fn round_off(&mut self, o: Rect, under: &[u32]) {
        let (c, stride) = (self.fb_clip(), self.fb.stride);
        let points = self.corner_points(o);
        let px = self.fb.pixels();
        let mix = |a: u32, b: u32, t: f32| {
            let ch = |sh: u32| (((a >> sh & 255) as f32 * (1.0 - t) + (b >> sh & 255) as f32 * t).round() as u32) << sh;
            ch(24) | ch(16) | ch(8) | ch(0)
        };
        for (((x, y), (i, j)), &old) in points.into_iter().zip(under) {
            let d = (RADIUS as f32 - i as f32 - 0.5).hypot(RADIUS as f32 - j as f32 - 0.5);
            if d <= RADIUS as f32 - 1.5 || !c.contains(x, y) {
                continue;
            }
            let p = &mut px[y as usize * stride + x as usize];
            let line = mix(*p, LINE | OPAQUE, (d - (RADIUS as f32 - 1.5)).clamp(0.0, 1.0));
            *p = mix(line, old, (d - (RADIUS as f32 - 0.5)).clamp(0.0, 1.0));
        }
    }

    /// 題の帯: 名前と、右にボタン (KNOBS)。タブ (layout tabbed) なら、窓の数に分けて
    fn draw_title(&mut self, w: Win, o: Rect, on: bool) {
        let band = Rect { x: o.x, y: o.y, w: o.w, h: BORDER + TITLE_H };
        let c = self.fb_clip().and(band);
        if c.w <= 0 || c.h <= 0 {
            return;
        }
        let tabs = self.tab_rects(w, o);
        self.glass(band, if on && tabs.is_empty() { TITLE_BG.0 } else { TITLE_BG.1 }, TITLE_A);
        let Some(t) = self.text.take() else { return };
        let base = o.y + BORDER + TITLE_H / 2 + 5;
        let many = tabs.len() > 1;
        for (w, r) in if many { tabs } else { vec![(w, band)] } {
            let here = on && self.front() == Some(w);
            if many && self.rect_of(w).is_some() {
                self.glass(r, if here { TITLE_BG.0 + 0x0a0c10 } else { TITLE_BG.0 }, 255);
            }
            let side = if many { 8 } else { KNOB_ROOM };
            let title = t.fit(&self.title_of(w), r.w - 2 * side, TITLE_FONT);
            let x = r.x + (r.w - t.width(&title, TITLE_FONT)) / 2;
            t.draw(&mut self.fb, &title, x, base, TITLE_FONT, if here { FG } else { DIM });
        }
        // どれかに乗せたら、みなに色と印を出す (Mac と同じ)
        let over = self.over.is_some_and(|h| h.0 == w);
        let float = self.is_float(w);
        for k in KNOBS {
            let (b, (color, mark)) = (k.rect(o), k.color());
            let (cx, cy, d) = (b.x + b.w / 2, b.y + b.h / 2, 2 * KNOB_R);
            text::round(&mut self.fb, (cx - KNOB_R, cy - KNOB_R, d, d), KNOB_R, if on || over { color } else { KNOB_OFF }, 255);
            for y in -KNOB_R..KNOB_R {
                for x in (-KNOB_R..KNOB_R).filter(|_| over) {
                    let a = k.mark(float, x as f32 + 0.5, y as f32 + 0.5).clamp(0.0, 1.0);
                    self.fb.blend(cx + x, cy + y, mark, (a * 255.0) as u32);
                }
            }
        }
        self.text = Some(t);
    }

    /// 四角を、うしろの透ける濃さ a で塗る
    fn glass(&mut self, r: Rect, rgb: u32, a: u32) {
        let c = self.fb_clip().and(r);
        for y in c.y..c.y + c.h {
            for x in c.x..c.x + c.w {
                self.fb.blend(x, y, rgb, a);
            }
        }
    }

    /// 作業中の窓 (パネルを出しているあいだは、その前の窓)
    fn front(&self) -> Option<Win> {
        self.focus.filter(|f| !self.is_panel(*f)).or_else(|| self.ws_on(self.at).and_then(|ws| ws.focus))
    }

    /// 窓 w の場所 r を、絵を描く前に塗る (絵がまだないか、場所より小さいときに見えるところ)。透ける絵 (ARGB) の窓は
    /// 塗らず、うしろの窓や壁紙を見せる
    fn fill_back(&mut self, w: Win, r: Rect, y0: i32, y1: i32) {
        let s = self.clients.get(&w.client).and_then(|c| c.surfaces.get(&w.surface));
        if s.is_none_or(|s| s.opaque || s.iw == 0) {
            self.fill_rect(r, term_bg(), y0, y1);
        }
    }

    /// 窓の絵の中で、窓が始まるところ (set_window_geometry の x, y)。ポインタの場所をずらすのに使う
    fn geom_off(&self, w: Win) -> (i32, i32) {
        self.clients.get(&w.client).and_then(|c| c.surfaces.get(&w.surface)).and_then(|s| s.geometry).map_or((0, 0), |g| (g.0, g.1))
    }

    fn title_of(&self, w: Win) -> String {
        let s = self.clients.get(&w.client).and_then(|c| c.surfaces.get(&w.surface));
        s.map(|s| if s.title.is_empty() { s.app_id.clone() } else { s.title.clone() }).unwrap_or_default()
    }

    /// モニター i のバーに出す名前: そこで作業中の窓のプログラムの名前 (なければ aios)
    fn app_name(&mut self, i: usize) -> String {
        let front = if i == self.at { self.front() } else { self.ws_on(i).and_then(|ws| ws.focus) };
        let id = front.and_then(|w| Some(self.clients.get(&w.client)?.surfaces.get(&w.surface)?.app_id.clone())).filter(|a| !a.is_empty());
        let Some(id) = id else { return "aios".into() };
        self.names.entry(id).or_insert_with_key(|id| program_name(id)).clone()
    }

    /// モニター i のバーの場所
    fn bar_rect(&self, i: usize) -> Option<Rect> {
        let (top, _) = self.config.bar.as_ref().filter(|_| i != 0 || !self.inside)?;
        let o = self.outs[i].rect;
        Some(Rect { y: if *top { o.y } else { o.y + o.h - BAR_H }, h: BAR_H, ..o })
    }

    /// モニター i のバーの、ワークスペースの札 (そこのものだけ): (番号, 場所)。右の端に、小さいものから
    fn bar_labels(&self, i: usize) -> Vec<(u32, Rect)> {
        let (Some(b), Some(t)) = (self.bar_rect(i), self.text.as_ref()) else { return vec![] };
        let mut x = b.x + b.w - 6;
        let mut out = vec![];
        for (&n, _) in self.spaces.iter().rev().filter(|(_, s)| s.out == i) {
            let w = t.width(&n.to_string(), BAR_FONT) + 16;
            x -= w;
            out.push((n, Rect { x, y: b.y, w, h: b.h }));
        }
        out.reverse();
        out
    }

    /// バーの右の、時計 (か status_command の行) の字と、その左の端 (ワークスペースの札の左)
    fn bar_right(&self, i: usize) -> (&str, i32) {
        let right = if self.status.is_empty() { &self.clock } else { &self.status };
        let end = self.bar_labels(i).first().map_or(self.outs[i].rect.x + self.outs[i].rect.w, |(_, r)| r.x);
        (right, end - self.text.as_ref().map_or(0, |t| t.width(right, BAR_FONT)) - 10)
    }

    /// モニター i のバーのアイコン: (何番目か, 場所)。ai のアイコンは左の端、ほかは時計の左に、書いた順で
    fn item_rects(&self, i: usize) -> Vec<(usize, Rect)> {
        let Some(b) = self.bar_rect(i).filter(|_| !self.full(i)) else { return vec![] };
        let shown: Vec<(usize, i32)> = (1..self.items.len()).filter(|&i| !self.items[i].icon.is_empty()).map(|i| (i, self.item_w(i))).collect();
        let mut x = self.bar_right(i).1 - 6 - shown.iter().map(|&(_, w)| w).sum::<i32>();
        let right = shown.into_iter().map(|(i, w)| {
            x += w;
            (i, Rect { x: x - w, y: b.y, w, h: b.h })
        });
        std::iter::once((0, Rect { x: b.x, y: b.y, w: AI_W, h: b.h })).chain(right).collect::<Vec<_>>()
    }

    /// アイコンのあとのことば (長ければ … に)
    fn item_label(&self, i: usize) -> String {
        let (_, label, _) = tinted(&self.items[i].icon);
        match self.text.as_ref() {
            Some(t) if !label.is_empty() => t.fit(label, LABEL_MAX, BAR_FONT),
            _ => String::new(),
        }
    }

    /// アイコンの押せる幅 (ことばがあれば、それもこみで)
    fn item_w(&self, i: usize) -> i32 {
        let label = self.item_label(i);
        match self.text.as_ref() {
            Some(t) if !label.is_empty() => ITEM_W - LABEL_IN + t.width(&label, BAR_FONT) + LABEL_PAD,
            _ => ITEM_W,
        }
    }

    /// モニター i に全画面の窓があって、バーが隠れている
    fn full(&self, i: usize) -> bool {
        self.ws_on(i).is_some_and(|ws| ws.fullscreen.is_some())
    }

    fn bar_hit(&self, x: i32, y: i32) -> Option<u32> {
        let i = self.out_at(x, y);
        if self.full(i) {
            return None;
        }
        self.bar_labels(i).into_iter().find(|(_, r)| r.contains(x, y)).map(|(n, _)| n)
    }

    fn draw_bar(&mut self, out: usize, y0: i32, y1: i32) {
        let Some(b) = self.bar_rect(out) else { return };
        if b.y >= y1 || b.y + b.h <= y0 {
            return;
        }
        self.glass(b, BAR_BG, BAR_A);
        let name = self.app_name(out);
        let labels = self.bar_labels(out);
        let items: Vec<(usize, Rect, String)> = self.item_rects(out).into_iter().map(|(i, r)| (i, r, if i == 0 { String::new() } else { self.item_label(i) })).collect();
        let (right, rx) = self.bar_right(out);
        let right = right.to_string();
        let Some(t) = self.text.take() else { return };
        let base = b.y + b.h / 2 + 5;
        // 押しているアイコンと、いまのワークスペースの地
        let pill = |fb: &mut fb::Fb, r: Rect| text::round(fb, (r.x + 1, r.y + 3, r.w - 2, r.h - 6), 6, 0xffffff, PILL_A);
        for (i, r, label) in items {
            if self.panel.is_some_and(|p| (p.item, p.out) == (i, out)) {
                pill(&mut self.fb, Rect { x: r.x + if i == 0 { 4 } else { 0 }, w: r.w - if i == 0 { 8 } else { 0 }, ..r });
            }
            let (icon, _, rgb) = tinted(&self.items[i].icon);
            let cx = if i == 0 { r.x + r.w / 2 } else { r.x + ITEM_W / 2 };
            t.icon(&mut self.fb, icon, cx, r.y + r.h / 2, if i == 0 { AI_FONT } else { ITEM_FONT }, rgb);
            if !label.is_empty() {
                t.draw(&mut self.fb, &label, r.x + ITEM_W - LABEL_IN, base, BAR_FONT, FG);
            }
        }
        // プログラムの名前は太く (少しずらして 2 度)。作業していないモニターでは、うすく (Mac と同じ)
        let here = out == self.at;
        for _ in 0..2 {
            t.draw(&mut self.fb, &name, b.x + AI_W, base, BAR_FONT, if here { FG } else { DIM });
        }
        for (n, r) in labels {
            let shown = n == self.outs[out].ws;
            if shown {
                pill(&mut self.fb, r);
            }
            t.draw(&mut self.fb, &n.to_string(), r.x + 8, base, BAR_FONT, if shown && here { FG } else { DIM });
        }
        t.draw(&mut self.fb, &right, rx, base, BAR_FONT, FG);
        self.text = Some(t);
    }

    /// タブ (layout tabbed で、窓が 2 つ以上のとき): 窓 w の題の帯 (外側が o) を、ボタンの左で分けたもの
    fn tab_rects(&self, w: Win, o: Rect) -> Vec<(Win, Rect)> {
        let Some((_, ws)) = self.seen(w).filter(|(_, ws)| ws.layout == Layout::Tabbed && ws.wins.len() > 1 && ws.wins.contains(&w)) else { return vec![] };
        let (n, wide) = (ws.wins.len() as i32, o.w - KNOB_ROOM);
        let at = |i: i32| o.x + wide * i / n;
        ws.wins.iter().zip(0..).map(|(w, i)| (*w, Rect { x: at(i), y: o.y, w: at(i + 1) - at(i) - 1, h: BORDER + TITLE_H })).collect()
    }

    /// 時計をすすめる (変わったらバーを描きなおす)
    fn tick(&mut self) {
        if self.config.bar.is_none() || !self.status.is_empty() {
            return;
        }
        let now = clock();
        if now != self.clock {
            self.clock = now;
            self.mark_bar();
        }
    }

    /// cmd を動かし、その標準出力を読む
    fn spawn_piped(&self, cmd: &str) -> Feed {
        use std::os::fd::IntoRawFd;
        let mut c = std::process::Command::new("/bin/sh");
        c.arg("-c").arg(cmd).stdout(std::process::Stdio::piped());
        for (k, v) in &self.env {
            c.env(k, v);
        }
        let child = match c.spawn() {
            Ok(c) => c,
            Err(e) => {
                eprintln!("aiwm: {}: {}", cmd, e);
                return Feed::default();
            }
        };
        let pid = child.id() as i32;
        self.kids.borrow_mut().push(pid);
        let fd = child.stdout.map(|o| o.into_raw_fd());
        if let Some(fd) = fd {
            unsafe { libc::fcntl(fd, libc::F_SETFL, libc::O_NONBLOCK) };
        }
        Feed { fd, buf: vec![], pid }
    }

    /// 題の帯とバーの名前を描きなおす
    fn mark_titles(&mut self) {
        for w in (0..self.outs.len()).filter_map(|i| self.ws_on(i)).flat_map(|ws| ws.wins.iter().chain(&ws.floats)).copied().collect::<Vec<_>>() {
            if let Some(o) = self.rect_of(w).map(outer) {
                self.mark_rect(Rect { h: BORDER + TITLE_H, ..o });
            }
        }
        self.mark_bar();
    }

    fn mark_bar(&mut self) {
        for i in 0..self.outs.len() {
            if let Some(b) = self.bar_rect(i) {
                self.mark_rect(b);
            }
        }
    }

    fn read_status(&mut self) {
        if let Some(line) = self.status_feed.read() {
            self.status = line;
            self.mark_bar();
        }
    }

    // ---- バーの右のアイコン ----

    /// 動いていないアイコンのプログラムを、入っていれば動かす (あとで ap -S で入れても、数秒で出る)
    fn start_items(&mut self) {
        let now = wl::now_ms();
        for i in 0..self.items.len() {
            let it = &self.items[i];
            if it.feed.fd.is_some() || it.next.is_none_or(|t| (now.wrapping_sub(t) as i32) < 0) {
                continue;
            }
            let feed = if installed(&it.cmd) { self.spawn_piped(&format!("exec {} bar", it.cmd)) } else { Feed::default() };
            let it = &mut self.items[i];
            it.next = Some(now.wrapping_add(ITEM_RETRY_MS));
            it.feed = feed;
        }
    }

    fn read_item(&mut self, i: usize) {
        let it = &mut self.items[i];
        match it.feed.read() {
            Some(line) => it.icon = line,
            None if it.feed.fd.is_none() => it.icon.clear(),
            None => return,
        }
        self.mark_bar();
    }

    /// アイコンを押した: パネルのプログラムを動かす (窓が来たら place_new が置く)。右のボタンなら、そう伝える (ちがうことをするかは、プログラムしだい)
    fn open_item(&mut self, i: usize, code: u16) {
        let now = wl::now_ms();
        if self.opening.is_some_and(|(n, _, t, _)| n == i && now.wrapping_sub(t) < PANEL_WAIT_MS) {
            return;
        }
        let pid = self.spawn(&format!("{}{} panel", if code == keys::BTN_RIGHT { "env AIWM_BUTTON=right " } else { "" }, self.items[i].cmd));
        self.opening = Some((i, self.at, now, pid));
    }

    fn fill_rect(&mut self, r: Rect, rgb: u32, y0: i32, y1: i32) {
        let (sw, sh, stride) = (self.width(), self.height(), self.fb.stride);
        let (cx0, _, cx1, _) = self.fb.clip;
        let (x0, x1) = (r.x.max(0).max(cx0), (r.x + r.w).min(sw).min(cx1));
        if x0 >= x1 {
            return;
        }
        let px = self.fb.pixels();
        for y in r.y.max(y0).max(0)..(r.y + r.h).min(y1).min(sh) {
            px[y as usize * stride + x0 as usize..y as usize * stride + x1 as usize].fill(rgb | OPAQUE);
        }
    }

    /// 何もないモニター (絵の中の o) に、はじめに押すキーを出す
    fn draw_hint(&mut self, o: Rect, y0: i32, y1: i32) {
        let Some(t) = self.text.take() else { return };
        let key = self
            .config
            .binds
            .iter()
            .find(|b| matches!(&b.action, Action::Exec(c) if c.starts_with("aiterm")))
            .map(|b| combo_name(b.mods, b.keys[0]))
            .unwrap_or_default();
        let lines = [("aiwm".to_string(), 48.0, FOCUS), (if key.is_empty() { String::new() } else { format!("{}  terminal", key) }, 18.0, 0x8090b0)];
        let mut y = o.y + o.h / 2;
        for (s, size, color) in lines {
            if y - 60 < y1 && y + 20 > y0 {
                t.draw(&mut self.fb, &s, o.x + (o.w - t.width(&s, size)) / 2, y, size, color);
            }
            y += 40;
        }
        self.text = Some(t);
    }

    fn draw_cursor(&mut self, y0: i32, y1: i32) {
        let (px0, py0) = self.ptr;
        for (dy, row) in CURSOR.iter().enumerate() {
            let y = py0 + dy as i32;
            if y < y0 || y >= y1 {
                continue;
            }
            for (dx, ch) in row.bytes().enumerate() {
                let c = match ch {
                    b'#' => 0x000000,
                    b'.' => 0xffffff,
                    _ => continue,
                };
                self.fb.blend(px0 + dx as i32, y, c, 255);
            }
        }
    }
}

/// 画面に、みな同じだけうすく描く (消えていくことば)
struct Faint<'a> {
    fb: &'a mut fb::Fb,
    a: u32,
    /// 描く x (ここから、ここの前まで)
    x: (i32, i32),
}

impl text::Canvas for Faint<'_> {
    fn width(&self) -> i32 {
        self.fb.width as i32
    }
    fn blend(&mut self, x: i32, y: i32, rgb: u32, a: u32) {
        if (self.x.0..self.x.1).contains(&x) {
            self.fb.blend(x, y, rgb, a * self.a / 255)
        }
    }
}

/// ことばの字の大きさ: 高さ h のモニターで、小さく縮めた配信でも読めるように
fn say_size(h: i32) -> f32 {
    (h as f32 / 45.0).clamp(20.0, 48.0)
}

/// 下書き s のうち、幅 w に入るところと、その中の注目のところ (b..e。負なら None)。注目のところの終わりが見えるように、前から落とす
fn fit_draft(s: &str, b: i32, e: i32, w: i32, width: impl Fn(&str) -> i32) -> (&str, Option<(usize, usize)>) {
    let cut = |v: i32| (0..=(v.max(0) as usize).min(s.len())).rev().find(|&i| s.is_char_boundary(i)).unwrap_or(0);
    let at = if b < 0 || e < 0 { None } else { Some((cut(b.min(e)), cut(b.max(e)))) };
    let edges: Vec<usize> = s.char_indices().map(|c| c.0).chain([s.len()]).collect();
    let last = at.map_or(s.len(), |a| a.1);
    let from = edges.iter().copied().find(|&i| i >= last || width(&s[i..last]) <= w).unwrap_or(0);
    let to = edges.iter().rev().copied().find(|&i| i <= last || width(&s[from..i]) <= w).unwrap_or(s.len());
    (&s[from..to], at.map(|(b, e)| (b.max(from) - from, e - from)))
}

/// surface とその子の窓を、下から順に (ox, oy) を左上にして描く。clip の外は描かない。
/// 透明 (アルファ 0) のところは描かず、半透明は重ねる (premultiplied)。hole の surface のところは透明にあける (plane に出す)
#[allow(clippy::too_many_arguments)]
fn draw_tree(px: &mut [u32], stride: usize, c: &Client, sid: u32, ox: i32, oy: i32, clip: Rect, hole: Option<u32>, depth: u32) {
    let Some(s) = c.surfaces.get(&sid) else { return };
    let own = [sid];
    let order: &[u32] = if s.stack.is_empty() { &own } else { &s.stack };
    for &k in order {
        if k != sid {
            if depth < 8 {
                if let Some(ks) = c.surfaces.get(&k) {
                    draw_tree(px, stride, c, k, ox + ks.pos.0, oy + ks.pos.1, clip, hole, depth + 1);
                }
            }
            continue;
        }
        let (iw, ih) = (s.iw as i32, s.ih as i32);
        let x0 = ox.max(clip.x);
        let x1 = (ox + iw).min(clip.x + clip.w);
        let ya = oy.max(clip.y);
        let yb = (oy + ih).min(clip.y + clip.h);
        let open = hole == Some(sid);
        if x0 >= x1 || ya >= yb || (!open && s.image.len() < s.iw * s.ih) {
            continue;
        }
        for y in ya..yb {
            if open {
                px[y as usize * stride + x0 as usize..][..(x1 - x0) as usize].fill(0);
                continue;
            }
            let src = &s.image[((y - oy) as usize) * s.iw + (x0 - ox) as usize..][..(x1 - x0) as usize];
            let dst = &mut px[y as usize * stride + x0 as usize..][..(x1 - x0) as usize];
            if s.opaque {
                dst.copy_from_slice(src);
                continue;
            }
            for (d, &p) in dst.iter_mut().zip(src) {
                let a = p >> 24;
                if a == 255 {
                    *d = p;
                } else if a != 0 {
                    let inv = 255 - a;
                    let ch = |sh: u32| (((p >> sh) & 255) + (((*d >> sh) & 255) * inv) / 255).min(255) << sh;
                    *d = ch(24) | ch(16) | ch(8) | ch(0);
                }
            }
        }
    }
}

/// いまの時刻 (CLOCK_MONOTONIC の μs)
fn now_us() -> u64 {
    let mut ts: libc::timespec = unsafe { std::mem::zeroed() };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as u64 * 1_000_000 + ts.tv_nsec as u64 / 1000
}

/// fd が、もう読めるか
fn readable(fd: RawFd) -> bool {
    let mut p = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
    unsafe { libc::poll(&mut p, 1, 0) > 0 }
}

/// アイコンの行「#rrggbb 字 ことば」を、字 (1 字目)、そのあとのことば、色に (色がなければ、ふつうの色)
fn tinted(line: &str) -> (&str, &str, u32) {
    let hex = |h: &str| u32::from_str_radix(h, 16).ok().filter(|_| h.len() == 6);
    let (rest, rgb) = line.strip_prefix('#').and_then(|l| l.split_once(' ')).and_then(|(h, icon)| Some((icon, hex(h)?))).unwrap_or((line, FG));
    let n = rest.chars().next().map_or(0, char::len_utf8);
    (&rest[..n], rest[n..].trim(), rgb)
}

/// コマンドのプログラムが入っているか (PATH の中か、/ のある名前なら、それが動かせるファイルか)
fn installed(cmd: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let Some(prog) = cmd.split_whitespace().next() else { return false };
    let runs = |p: &std::path::Path| std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
    if prog.contains('/') {
        return runs(std::path::Path::new(prog));
    }
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into())).any(|d| runs(&d.join(prog)))
}

/// app_id のプログラムの名前: .desktop の Name か、app_id の最後のところ (org.mozilla.firefox なら firefox)
fn program_name(id: &str) -> String {
    let dirs = std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/opt/c/share:/usr/local/share:/usr/share".into());
    let entry = dirs.split(':').find_map(|d| std::fs::read_to_string(format!("{}/applications/{}.desktop", d, id)).ok());
    let name = entry.and_then(|t| t.lines().find_map(|l| l.strip_prefix("Name=").map(|n| n.trim().to_string()))).filter(|n| !n.is_empty());
    name.unwrap_or_else(|| id.rsplit('.').find(|p| !p.is_empty()).unwrap_or(id).to_string())
}

/// 時計の文字 (年-月-日 時:分)
fn clock() -> String {
    let t = unsafe { libc::time(std::ptr::null_mut()) };
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&t, &mut tm) };
    format!("{}-{:02}-{:02} {:02}:{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min)
}

fn term_bg() -> u32 {
    0x161821
}

fn combo_name(mods: u32, code: u16) -> String {
    let mut s = String::new();
    for (m, n) in [(keys::MOD_LOGO, "Super"), (keys::MOD_CTRL, "Ctrl"), (keys::MOD_ALT, "Alt"), (keys::MOD_SHIFT, "Shift")] {
        if mods & m != 0 {
            s.push_str(n);
            s.push('+');
        }
    }
    s.push_str(match code {
        keys::KEY_ENTER => "Enter",
        _ => "?",
    });
    s
}

/// CURSOR を ARGB の絵に (CURSOR_W x CURSOR_H。# は黒、. は白、ほかは透明)
fn cursor_image() -> Vec<u32> {
    let mut img = vec![0u32; (CURSOR_W * CURSOR_H) as usize];
    for (y, row) in CURSOR.iter().enumerate() {
        for (x, ch) in row.bytes().enumerate().take(CURSOR_W as usize) {
            img[y * CURSOR_W as usize + x] = match ch {
                b'#' => 0xff00_0000,
                b'.' => 0xffff_ffff,
                _ => 0,
            };
        }
    }
    img
}

const CURSOR_H: i32 = 17;
const CURSOR_W: i32 = 10;
const CURSOR: [&str; 17] = [
    "#", "##", "#.#", "#..#", "#...#", "#....#", "#.....#", "#......#", "#.......#", "#........#", "#.....####", "#..#..#", "#.# #..#", "##  #..#", "#    #..#", "     #..#",
    "      ##",
];
