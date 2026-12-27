//! State aplikasi, penanganan kejadian, dan gambar antarmuka.
//!
//! Aturan penting: semua kejadian masuk antrean dan diproses satu per satu di `drain`.
//! Menu dan dialog (yang memutar message loop sendiri) dijalankan sebagai `Modal`
//! setelah pinjaman `APP` dilepas, sehingga tidak ada pinjaman ganda.
use crate::engine::{self, Env, View};
use crate::gfx::*;
use crate::google::Account;
use crate::icon;
use crate::lang::{self, tr, trf};
use crate::update;
use crate::scene;
use crate::store::{self, *};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};
use crate::engine::{DlOp, ViewHandle};
use windows::core::{w, HSTRING};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Memory::{SetProcessWorkingSetSizeEx, SETPROCESSWORKINGSETSIZEEX_FLAGS};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
use windows::Win32::UI::Controls::SetWindowTheme;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

#[path = "dl.rs"]
pub mod dl;
#[path = "ext.rs"]
mod ext;
#[path = "intro.rs"]
mod intro;
#[path = "ui.rs"]
mod ui;
#[path = "sync.rs"]
mod sync;

thread_local! {
    pub static APP: RefCell<Option<App>> = const { RefCell::new(None) };
    static QUEUE: RefCell<VecDeque<Ev>> = const { RefCell::new(VecDeque::new()) };
    pub static MAIN: Cell<HWND> = const { Cell::new(HWND(std::ptr::null_mut())) };
    /// Benar selama teks kotak alamat diubah oleh program, bukan pengguna.
    pub static SETTING_TEXT: Cell<bool> = const { Cell::new(false) };
    /// Layar penuh sedang aktif, jadi Esc berarti keluar darinya.
    static FULL: Cell<bool> = const { Cell::new(false) };
    static EXT_CMD_HIT: Cell<bool> = const { Cell::new(false) };
    /// Warna teks, latar, dan kuas kotak alamat. Terpisah dari `APP` karena Windows
    /// memintanya juga saat `APP` sedang dipinjam (kalau gagal, kotaknya jadi putih).
    pub static EDIT_COLORS: Cell<(COLORREF, COLORREF, HBRUSH)> =
        const { Cell::new((COLORREF(0), COLORREF(0), HBRUSH(std::ptr::null_mut()))) };
    static PERM_CBT_HOOK: Cell<HHOOK> = const { Cell::new(HHOOK(std::ptr::null_mut())) };
}

pub const WM_DRAIN: u32 = WM_APP + 1;
/// Dikirim thread pelukis saat wallpaper selesai.
pub const WM_SCENE: u32 = WM_APP + 2;
/// Dikirim thread login Google saat selesai.
pub const WM_LOGIN: u32 = WM_APP + 3;
/// Dikirim thread pembaruan saat ada kabar.
pub const WM_UPDATE: u32 = WM_APP + 4;
/// Dikirim thread ekstensi saat unduhannya selesai.
pub const WM_EXT: u32 = WM_APP + 5;

pub const WM_SYNC: u32 = WM_APP + 6;
/// Dikirim thread penerjemah saat jawabannya siap.
pub const WM_TRANSLATE: u32 = WM_APP + 7;
pub const WM_MEDIA: u32 = WM_APP + 8;
pub const WM_ENGINE: u32 = WM_APP + 9;

static MAIN_HWND: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
static CROSS_QUEUE: std::sync::OnceLock<std::sync::Mutex<VecDeque<CrossEv>>> = std::sync::OnceLock::new();
static GLOBAL_EV_QUEUE: std::sync::OnceLock<std::sync::Mutex<VecDeque<Ev>>> =
    std::sync::OnceLock::new();
static DRAIN_POSTED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

pub enum CrossEv {
    ExtRpc(crate::web::ext_runtime::HostCmd),
    TrReq(u64, String),
}

pub fn set_main_hwnd(hwnd: HWND) {
    MAIN_HWND.store(hwnd.0 as isize, std::sync::atomic::Ordering::Release);
}

pub fn main_hwnd_raw() -> isize {
    MAIN_HWND.load(std::sync::atomic::Ordering::Acquire)
}

pub fn post_cross(ev: CrossEv) {
    let q = CROSS_QUEUE.get_or_init(|| std::sync::Mutex::new(VecDeque::new()));
    if let Ok(mut g) = q.lock() {
        g.push_back(ev);
    }
    let raw = main_hwnd_raw();
    if raw != 0 {
        let _ = unsafe { PostMessageW(Some(HWND(raw as _)), WM_DRAIN, WPARAM(0), LPARAM(0)) };
    }
}
type Painted = (String, i32, i32, Vec<u32>);

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Cmd {
    NewTab, CloseTab, Reopen, NextTab, PrevTab, TabN(usize), FocusUrl, Reload, HardReload, Back, Forward, Home,
    Star, History, Bookmarks, Downloads, Settings, Memory, Private, ToggleBar, Fullscreen, Print, SavePage, ViewSource,
    ZoomIn, ZoomOut, ZoomReset, Quit, Burn, Unfull,
    Pip, SideTabs, Extensions, Reader, Translate, Media, Find, Inspect,
}

pub enum ExtEv {
    /// Pengguna setuju memasang ekstensi yang sudah disiapkan.
    Install(String),
    /// Mesin selesai memuatnya, atau menolaknya.
    Added(String, windows::core::Result<bool>),
    /// Ekstensi dari folder pengembang selesai dimuat ulang.
    Reloaded(String, windows::core::Result<()>),
    Remove(String),
    Gone(String),
    Open(String),
    /// Sematkan / lepas ikon ekstensi dari toolbar.
    Pin(String),
    /// Nyalakan atau matikan ekstensi.
    Switch(String),
    /// Nyalakan ulang mesin web supaya izin suara tab berlaku.
    Restart,
    /// Minta konfirmasi sebelum menghapus ekstensi.
    Confirm(String),
    /// Jendela kecilnya ditinggalkan.
    Blur(isize),
    Size(i32, i32),
}

pub enum Ev {
    EnvReady(windows::core::Result<Env>),
    ViewReady(u64, windows::core::Result<ViewHandle>),
    Title(u64, String),
    Source(u64, String, bool),
    Loading(u64),
    /// Selesai dimuat: berhasil atau tidak, dan kode galat mesin.
    Loaded(u64, bool, i32),
    Nav(u64, bool, bool),
    Favicon(u64, Vec<u8>),
    FaviconUrl(u64, String),
    Download(u64, i32),
    OpenTab(u64, String),
    CloseTab(u64),
    ForceClose(u64),
    CloseOthers(u64),
    Duplicate(u64),
    Mute(u64),
    Audio(u64, bool),
    PageFullscreen(u64, bool),
    Pin(u64),
    Group(u64, u8),
    GroupMenu(u64),
    NewGroup(u64),
    Recolor(u8, u8),
    RenameGroup(u8),
    Collapse(u8),
    /// Buka submenu profil pengguna.
    ProfileMenu,
    /// Pindah (relaunch) ke profil bernama; "default" = Utama.
    SwitchProfile(String),
    /// Dialog buat profil baru.
    NewProfile,
    DelBookmark(usize),
    OpenMark(String),
    /// Buka halaman Bookmark pada folder ini.
    MarkDir(String),
    MoveMenu(usize),
    MoveMark(usize, String),
    FolderNew(usize),
    FolderRename(usize),
    FolderOpen(String),
    /// Keluarkan semua isi folder.
    FolderFree(String),
    FolderAsk(String),
    FolderDel(String),
    DelHistory(usize),
    Wallpaper(String),
    PickedImage(PathBuf),
    ClearHistory,
    ClearData,
    Cmd(Cmd),
    Go(String),
    Size(bool),
    Moved,
    Dpi(u32),
    Focus,
    Save,
    Tick,
    SceneReady,
    MouseDown(i32, i32, u8),
    MouseUp(i32, i32),
    MouseMove(i32, i32, bool),
    MouseLeave,
    Wheel(i32),
    UrlTyped,
    UrlEnter,
    UrlEsc,
    UrlArrow(i32),
    UrlBlur,
    SuggestClick(i32),
    Anim,
    Theme,
    /// Tidurkan semua tab lain sekarang.
    Douse,
    /// Buka pengaturan pada bagian tertentu.
    Section(usize),
    /// Isi ulang waktu Tab Bara.
    Refuel(u64),
    PickImage,
    ForceQuit,
    PopMove(i32, i32),
    PopClick(i32, i32),
    PopKey(u16),
    PopBlur,
    DlNew(u64, DlOp),
    DlTick,
    /// Bar tab samping perlu dilebarkan atau diciutkan.
    SideTick,
    /// Tombol samping mouse "kembali" ditekan di atas halaman web, pada titik ini.
    WebBack(i32, i32),
    LoginDone,
    SyncDone,
    Update,
    /// Isi halaman pertama sudah ada: latar kembali ke putih bawaan web.
    Dom(u64),
    /// Periksa apakah kursor menyentuh tepi atas saat layar penuh.
    Peek,
    Key(u16),
    /// Hasil picture-in-picture: menyala, atau dimatikan. Keduanya salah berarti gagal.
    Pip(u64, bool, bool),
    /// Impor bookmark dari berkas browser lain.
    Import(PathBuf),
    /// Pilih berkas bookmark untuk diimpor, dan simpan bookmark ke berkas.
    ImportFile,
    ExportMarks(PathBuf),
    Ext(ExtEv),
    ExtMsg,
    /// Paket `.crx` dicegat dari unduhan: pasang lewat jalur ekstensi.
    InstallCrx(String),
    /// Buka dialog untuk memilih berkas `.crx` dari komputer.
    LoadCrx,
    /// Pilih folder ekstensi yang sedang dikembangkan.
    LoadFolder,
    FolderPicked(PathBuf),
    /// Klik kanan di kotak alamat, dan pilihannya.
    EditMenu,
    EditDo(u32),
    /// Tampilkan atau sembunyikan satu tombol toolbar.
    Tool(u8),
    /// Tampilkan atau sembunyikan satu bagian halaman awal.
    HomePart(u8),
    /// Situs ini boleh atau tidak boleh ditidurkan.
    Awake(String),
    PasteGo,
    /// Permintaan atau kabar dari skrip penerjemah di halaman, dan jawaban untuknya.
    TrReq(u64, String),
    TrMsg,
    TrPage,
    TrRestore,
    TrQuick,
    TrLang(String),
    /// Berkas `.crx` sudah dipilih: baca dan pasang.
    CrxPicked(PathBuf),
    MediaFound(u64, crate::media::MediaItem),
    MediaDom(u64, String),
    MediaMsg,
    MediaDl(crate::media::MediaItem),
    MediaDlReady(crate::media::MediaItem),
    MediaProbeReady(u64, crate::media::MediaItem),
    ExtRpc(crate::web::ext_runtime::HostCmd),
    ExtPermissionsDecision {
        ext_id: String,
        permissions: Vec<String>,
        origins: Vec<String>,
        reply_id: u64,
        granted: bool,
    },
    Print(u64),
    TranslatePage(u64),
    ExtCommand(bool, bool, bool, u32),
}

pub enum Modal {
    MainMenu,
    TabMenu(u64, bool),
    GroupMenu(u64),
    ProfileMenu,
    MarkMenu(usize),
    /// Isi folder, pilihan folder, dan pilihan folder tujuan.
    FolderList(usize),
    FolderMenu(usize),
    MoveMenu(usize),
    /// Bookmark yang tidak muat di bar, mulai dari urutan ini.
    MoreMarks(usize),
    AskFolder(String),
    WallMenu,
    ImportMenu,
    ImportFile,
    ExportMarks,
    RowMenu(usize),
    ExtMenu,
    TranslateMenu,
    MediaMenu,
    /// Menu klik-kanan satu ikon ekstensi di toolbar.
    ExtOne(usize),
    AskExt(String, crate::crx::Info),
    AskExtRestart(String),
    AskExtGone(String),
    Meter,
    PickImage,
    LoadCrx,
    LoadFolder,
    LoadMenu,
    ToolMenu,
    HomeMenu,
    EditMenu,
    Msg(String),
    ConfirmClose(u64),
    ConfirmQuit,
    ConfirmClearHistory,
    ConfirmClearData,
    ExtPermissions {
        ext_id: String,
        ext_name: String,
        permissions: Vec<String>,
        origins: Vec<String>,
        reply_id: u64,
    },
    Private,
    Destroy,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Hit {
    Tab(u64), TabClose(u64), TabAudio(u64), NewTab, Back, Forward, Reload, Home, Star, Translate, Media, Menu, Omni, Tool(u8),
    Mark(usize), Folder(usize), MoreMarks(usize), Wall, Row(usize), RowDel(usize), ClearHistory, AddMark,
    Close, Max, Min, Meter, Burn, Shield, Nav(usize), Set(u8, u8), Group(u8),
    Downloads, PickDns, Upgrade, NoNews, Dl(usize, u8), Ext(usize, u8), Intro(u8), Login, Logout,
}

#[derive(Clone, Copy, PartialEq)]
enum Page { Web, Home, History, Bookmarks, Settings, Memory, Downloads, Extensions }

impl Page {
    const INTERNAL: [(Page, &'static str, &'static str); 7] = [
        (Page::Home, "madify://home", "Tab baru"),
        (Page::History, "madify://history", "Riwayat"),
        (Page::Bookmarks, "madify://bookmarks", "Bookmark"),
        (Page::Settings, "madify://settings", "Pengaturan"),
        (Page::Memory, "madify://memory", "Pemakaian memori"),
        (Page::Downloads, "madify://downloads", "Unduhan"),
        (Page::Extensions, "madify://extensions", "Ekstensi"),
    ];
    fn from_url(u: &str) -> Page {
        let u = u.trim_end_matches('/').to_ascii_lowercase();
        // Nama lama dari versi pra-rilis, supaya tab tersimpan tetap terbuka.
        let u = match u.as_str() {
            "madify://riwayat" => "madify://history",
            "madify://bookmark" => "madify://bookmarks",
            "madify://pengaturan" => "madify://settings",
            "madify://memori" => "madify://memory",
            "madify://unduhan" => "madify://downloads",
            u => u,
        };
        Self::INTERNAL.iter().find(|p| p.1 == u).map_or(Page::Home, |p| p.0)
    }
    fn info(self) -> Option<&'static (Page, &'static str, &'static str)> {
        Self::INTERNAL.iter().find(|p| p.0 == self)
    }
}

struct Tab {
    id: u64,
    page: Page,
    url: String,
    title: String,
    icon: Option<Rc<Image>>,
    fav_url: String,
    view: Option<View>,
    creating: bool,
    shown: bool,
    /// Halaman gagal dibuka: judul dan keterangannya.
    err: Option<(&'static str, &'static str)>,
    loading: bool,
    back: bool,
    fwd: bool,
    audio: bool,
    muted: bool,
    downloads: i32,
    seen: Instant,
    /// Videonya sedang tampil di jendela kecil, jadi tab ini tidak ditidurkan.
    pip: bool,
    /// Tab Bara: saat tab ini hangus.
    burn: Option<Instant>,
    /// Tab disematkan: tampil ringkas di kiri dan tidak pernah ditidurkan.
    pinned: bool,
    /// Grup warna, 0 = tanpa grup, 1..=6 = warna.
    group: u8,
    /// Halamannya sedang tampil dalam terjemahan, atau masih diterjemahkan.
    translated: bool,
    translating: bool,
    /// Berapa detak lagi sampai sisa memori pemuatan halaman dibersihkan; 0 = tidak ada.
    tidy: u8,
    tidied: Option<Instant>,
    media: Vec<crate::media::MediaItem>,
    media_yt: String,
    pending_script_open: bool,
    hidden_at: Option<Instant>,
    surface_released: bool,
}

impl Tab {
    /// `awake`: situs yang tidak boleh ditidurkan.
    fn can_sleep(&self, awake: &[String]) -> bool {
        !store::on_site(awake, &self.url) && !self.shown && !self.pinned && !self.audio && !self.pip && !self.loading && self.downloads == 0 && self.view.as_ref().is_some_and(|v| !v.suspended)
    }
    fn can_discard_under_pressure(&self, awake: &[String]) -> bool {
        !store::on_site(awake, &self.url)
            && !self.shown
            && !self.pinned
            && !self.audio
            && !self.pip
            && !self.loading
            && self.downloads == 0
            && self.view.as_ref().is_some_and(|v| v.suspended)
    }
    fn address(&self) -> &str {
        match self.page.info() {
            Some((Page::Home, ..)) => "",
            Some(p) => p.1,
            None if self.url == "about:blank" => "",
            None => &self.url,
        }
    }
    fn label(&self) -> &str {
        match self.page.info() {
            Some(p) => tr(p.2),
            None if self.title.is_empty() => &self.url,
            None => &self.title,
        }
    }
}

#[derive(Clone, Copy)]
struct Colors { bar: u32, field: u32, text: u32, dim: u32, hover: u32, page: u32 }

/// Warna bar, kartu, dan latar untuk satu tema: dasar netral yang dicampur warna khas temanya.
/// Mode terang sengaja abu-abu lembut, bukan putih, supaya tidak menyilaukan.
fn colors(theme: usize, dark: bool, black: bool) -> Colors {
    let tint = ui::THEMES[theme.min(ui::THEMES.len() - 1)].3;
    let m = |base: u32, t: f32| ui::lerp(base, tint, t);
    if black {
        // Hitam pekat: piksel layar OLED benar-benar padam.
        Colors { bar: 0, field: m(0x121115, 0.10), text: 0xf5f3f8, dim: m(0xa9a6af, 0.12), hover: m(0x2a292f, 0.22), page: 0 }
    } else if dark {
        Colors { bar: m(0x141318, 0.08), field: m(0x232228, 0.13), text: 0xf5f3f8, dim: m(0xa9a6af, 0.12), hover: m(0x323138, 0.22), page: m(0x0f0e12, 0.045) }
    } else {
        Colors { bar: m(0xd3d1d7, 0.10), field: m(0xecebee, 0.05), text: 0x231f2a, dim: m(0x5a5661, 0.12), hover: m(0xc3c1c9, 0.18), page: m(0xdddbe0, 0.07) }
    }
}
/// Tinggi kartu pemberitahuan di bawah toolbar.
const NOTICE: i32 = 66;

struct Fonts { ui: Font, semi: Font, title: Font, hello: Font, big: Font, bold: Font, small: Font, icon: Font, clock: Font, head: Font, tiny: Font }

impl Fonts {
    fn new(d: i32) -> Self {
        let s = |v: i32| v * d / 96;
        Self {
            ui: Font::new(s(13), 400, false),
            semi: Font::new(s(13), 400, false),
            title: Font::new(s(18), 400, false),
            hello: Font::new(s(42), 300, false),
            big: Font::new(s(30), 400, true),
            bold: Font::new(s(14), 400, false),
            small: Font::new(s(12), 400, false),
            icon: Font::new(s(14), 400, true),
            clock: Font::new(s(96), 300, false),
            tiny: Font::new(s(10), 400, true),
            head: Font::new(s(26), 350, false),
        }
    }
}

struct PendingPermPrompt {
    ext_id: String,
    ext_name: String,
    permissions: Vec<String>,
    origins: Vec<String>,
    reply_id: u64,
}

pub struct App {
    hwnd: HWND,
    pub edit: HWND,
    popup: HWND,
    dir: PathBuf,
    private: bool,
    set: Settings,
    marks: Vec<Bookmark>,
    next_mark_id: u64,
    /// Folder yang sedang dibuka di halaman Bookmark; kosong untuk tingkat teratas.
    mark_dir: String,
    /// Bookmark yang sedang dipindah atau foldernya diganti nama lewat dialog.
    mark_for: usize,
    history: Vec<Visit>,
    history_dirty: bool,
    saved_session: String,
    save_warned: bool,
    env: Option<Env>,
    env_creating: bool,
    tabs: Vec<Tab>,
    active: usize,
    next_id: u64,
    closed: Vec<(String, String)>,
    icons: HashMap<String, Rc<Image>>,
    /// Host yang logonya sudah diminta sejak Madify dibuka.
    icons_asked: std::collections::HashSet<String>,
    /// Byte PNG favicon terbaru per host, untuk disimpan saat situs di-bookmark.
    fav_bytes: HashMap<String, Vec<u8>>,
    /// Daftar grup tab (indeks = id grup - 1).
    groups: Vec<store::Group>,
    modals: Vec<Modal>,
    dpi: i32,
    fonts: Fonts,
    pub dark: bool,
    edit_brush: HBRUSH,
    hits: Vec<(RECT, Hit)>,
    hover: Option<Hit>,
    pressed: Option<Hit>,
    tab_w: i32,
    scroll: i32,
    typed: bool,
    shown_url: (u64, String),
    sugg: Vec<Bookmark>,
    sugg_sel: i32,
    minimized: bool,
    page_full: bool,
    user_full: bool,
    windowed: Option<(isize, WINDOWPLACEMENT)>,
    wall: Option<(String, Surface)>,
    painting: Option<std::sync::mpsc::Receiver<Painted>>,
    mem: Vec<(String, u64)>,
    minute: u16,
    content: RECT,
    menu: HWND,
    pop: Option<ui::Pop>,
    pop_closed: Option<(u8, Instant)>,
    anim: HashMap<Hit, f32>,
    /// Posisi sakelar 0..1: blokir iklan, bar bookmark, pulihkan tab, Kawah Hidup.
    tog: [f32; 11],
    /// Kursor di atas tab samping yang ringkas, dan apakah barnya sedang dilebarkan.
    side_hot: bool,
    side_open: bool,
    side_scroll: i32,
    /// Lebar tombol "Pasang di Madify" di kotak alamat.
    offer_w: i32,
    /// Tab yang terakhir dipastikan terlihat di bar samping.
    side_seen: u64,
    place: Option<Place>,
    is_default: bool,
    spin: f32,
    /// Jeda timer animasi yang sedang menyala; 0 = mati.
    anim_ms: u32,
    section: usize,
    scroll_max: i32,
    thumbs: Vec<Surface>,
    own_thumb: Option<(String, Surface)>,
    /// Memori sebelum dipadamkan, MB yang hemat (setelah diukur), waktu mulai.
    doused: Option<(u64, Option<u64>, Instant)>,
    /// Tingkat lava Kawah Hidup, 0 sampai 4.
    lava: i32,
    /// Bar ditampilkan sementara di layar penuh karena kursor menyentuh tepi atas.
    peek: bool,
    timers: (bool, bool),
    dls: Vec<dl::Dl>,
    next_dl_id: u64,
    intro: Option<intro::Intro>,
    account: Option<Account>,
    photo: Option<Rc<Image>>,
    login: Option<intro::Login>,
    /// Refresh token Google (untuk sync lewat Drive), dimuat terenkripsi dari akun-token.
    refresh: Option<String>,
    syncing: Option<std::sync::mpsc::Receiver<sync::SyncMsg>>,
    /// Stempel waktu versi data yang terakhir kita tahu ada di Drive.
    synced_at: u64,
    /// Sidik jari isi berkas sync saat terakhir dorong/tarik (deteksi perubahan).
    sync_hash: u64,
    /// 0 diam, 1 sedang sync, 2 selesai, 3 gagal.
    sync_state: u8,
    /// Kapan sync berkala terakhir dijalankan. None = jalankan pada tick berikutnya.
    last_sync: Option<Instant>,
    /// Versi baru yang ditawarkan, dan apakah installernya sedang diunduh.
    news: Option<update::News>,
    fetching: bool,
    upd: Option<std::sync::mpsc::Receiver<update::Msg>>,
    asked: Option<Instant>,
    exts: Vec<ext::Ext>,
    ext_pop: Option<ext::ExtPop>,
    ext_pop_closed: Option<Instant>,
    /// Ekstensi yang boleh mengambil suara tab di mesin yang sedang menyala.
    pub(super) grab: String,
    /// Mesin yang sedang menyala tidak menyimpan cache web ke disk.
    pub(super) lean: bool,
    /// Ekstensi yang sedang diunduh.
    ext_busy: Option<String>,
    /// Daftar ekstensi sudah dicocokkan dengan mesin yang sedang menyala.
    ext_synced: bool,
    pending_ext_click: Option<String>,
    ext_asked: Option<Instant>,
    ext_tx: std::sync::mpsc::Sender<crate::crx::Msg>,
    ext_rx: std::sync::mpsc::Receiver<crate::crx::Msg>,
    tr_tx: std::sync::mpsc::Sender<(u64, String)>,
    tr_rx: std::sync::mpsc::Receiver<(u64, String)>,
    media_tx: std::sync::mpsc::Sender<(u64, Option<String>, Vec<crate::media::MediaItem>)>,
    media_rx: std::sync::mpsc::Receiver<(u64, Option<String>, Vec<crate::media::MediaItem>)>,
    perm_prompt_active: bool,
    pending_perm_prompts: VecDeque<PendingPermPrompt>,
    last_gpu_trim: Option<Instant>,
    last_ws_trim: Option<Instant>,
}

pub fn post(ev: Ev) {
    let q = GLOBAL_EV_QUEUE.get_or_init(|| std::sync::Mutex::new(VecDeque::new()));
    if let Ok(mut g) = q.lock() {
        g.push_back(ev);
    }
    let raw = match main_hwnd_raw() {
        0 => MAIN.get().0 as isize,
        r => r,
    };
    if raw != 0 && !DRAIN_POSTED.swap(true, std::sync::atomic::Ordering::AcqRel) {
        if unsafe { PostMessageW(Some(HWND(raw as _)), WM_DRAIN, WPARAM(0), LPARAM(0)) }.is_err() {
            DRAIN_POSTED.store(false, std::sync::atomic::Ordering::Release);
        }
    }
}

pub fn dispatch(ev: Ev) {
    QUEUE.with_borrow_mut(|q| q.push_back(ev));
    drain();
}

fn drain_shared_queues() {
    DRAIN_POSTED.store(false, std::sync::atomic::Ordering::Release);
    if let Some(q) = GLOBAL_EV_QUEUE.get() {
        if let Ok(mut g) = q.lock() {
            if !g.is_empty() {
                QUEUE.with_borrow_mut(|local| local.extend(g.drain(..)));
            }
        }
    }
    if let Some(q) = CROSS_QUEUE.get() {
        if let Ok(mut g) = q.lock() {
            if !g.is_empty() {
                QUEUE.with_borrow_mut(|local| {
                    while let Some(cev) = g.pop_front() {
                        let ev = match cev {
                            CrossEv::ExtRpc(cmd) => Ev::ExtRpc(cmd),
                            CrossEv::TrReq(id, raw) => Ev::TrReq(id, raw),
                        };
                        local.push_back(ev);
                    }
                });
            }
        }
    }
}

pub fn drain() {
    loop {
        drain_shared_queues();
        let modals = APP.with(|a| {
            let Ok(mut a) = a.try_borrow_mut() else { return None };
            let app = a.as_mut()?;
            let ev = QUEUE.with_borrow_mut(|q| q.pop_front())?;
            app.handle(ev);
            // Saat keluar, pesan ditampilkan sebagai dialog Windows karena jendela segera ditutup.
            if !app.modals.iter().any(|m| matches!(m, Modal::Destroy)) {
                app.flush_modals();
            }
            Some(std::mem::take(&mut app.modals))
        });
        let Some(modals) = modals else { return };
        for m in modals {
            run_modal(m);
        }
    }
}

pub fn take_ext_cmd_hit() -> bool {
    EXT_CMD_HIT.replace(false)
}

pub fn key_to_cmd(vk: u16) -> Option<Cmd> {
    if VIRTUAL_KEY(vk) == VK_ESCAPE && FULL.get() {
        return Some(Cmd::Unfull);
    }
    let down = |k: VIRTUAL_KEY| unsafe { GetKeyState(k.0 as i32) } < 0;
    map_key(vk, down(VK_CONTROL), down(VK_SHIFT), down(VK_MENU))
}

fn map_key(vk: u16, ctrl: bool, shift: bool, alt: bool) -> Option<Cmd> {
    use Cmd::*;
    let v = VIRTUAL_KEY(vk);
    Some(match (ctrl, shift, alt) {
        (true, false, false) => match v {
            VK_T | VK_N => NewTab,
            VK_W | VK_F4 => CloseTab,
            VK_L | VK_K => FocusUrl,
            VK_R => Reload,
            VK_F5 => HardReload,
            VK_D => Star,
            VK_H => History,
            VK_J => Downloads,
            VK_F => Find,
            VK_P => Print,
            VK_S => SavePage,
            VK_U => ViewSource,
            VK_OEM_PLUS | VK_ADD => ZoomIn,
            VK_OEM_MINUS | VK_SUBTRACT => ZoomOut,
            VK_0 | VK_NUMPAD0 => ZoomReset,
            VK_TAB | VK_NEXT => NextTab,
            VK_PRIOR => PrevTab,
            _ if (0x31..=0x39).contains(&vk) => TabN((vk - 0x31) as usize),
            _ => return None,
        },
        (true, true, false) => match v {
            VK_T => Reopen,
            VK_N => Private,
            VK_R => HardReload,
            VK_B => ToggleBar,
            VK_O => Bookmarks,
            VK_E => Burn,
            VK_OEM_COMMA => SideTabs,
            VK_I => Inspect,
            VK_TAB => PrevTab,
            _ => return None,
        },
        (false, false, true) => match v {
            VK_LEFT => Back,
            VK_RIGHT => Forward,
            VK_HOME => Home,
            VK_D => FocusUrl,
            VK_P => Pip,
            VK_T => Translate,
            _ => return None,
        },
        (false, false, false) => match v {
            VK_F5 => Reload,
            VK_F6 => FocusUrl,
            VK_F11 => Fullscreen,
            VK_F12 => Inspect,
            _ => return None,
        },
        _ => return None,
    })
}

impl App {
    pub fn new(hwnd: HWND, edit: HWND, popup: HWND, menu: HWND, dir: PathBuf, private: bool, dpi: u32) -> Self {
        let mut set: Settings = load(&dir, "pengaturan.json").unwrap_or_default();
        set.sleep_secs = set.sleep_secs.clamp(5, 3600);
        set.burn_min = set.burn_min.clamp(1, 240);
        set.engine = set.engine.min(ENGINES.len() - 1);
        engine::ADBLOCK.set(set.adblock);
        engine::sync_adblock();
        let loaded_marks = load::<Vec<Bookmark>>(&dir, "bookmark.json");
        let had_marks_file = loaded_marks.is_some();
        let marks = loaded_marks.unwrap_or_else(|| {
            [("Google", "https://www.google.com/"), ("YouTube", "https://www.youtube.com/"), ("Gmail", "https://mail.google.com/")]
                .into_iter()
                .enumerate()
                .map(|(i, (t, u))| Bookmark { id: (i as u64) + 10, url: u.into(), title: t.into(), ..Default::default() })
                .collect()
        });
        let tog = [set.adblock, set.bookmark_bar, set.restore, set.live_wall, set.updates, set.side_tabs, set.ram_cache, set.drive_sync, set.bar_home, set.side_slim, set.compact].map(|b| b as u8 as f32);
        let (ext_tx, ext_rx) = std::sync::mpsc::channel();
        let (tr_tx, tr_rx) = std::sync::mpsc::channel();
        let (media_tx, media_rx) = std::sync::mpsc::channel();
        let mut app = Self {
            hwnd, edit, popup, private, set, marks,
            next_mark_id: 10,
            mark_dir: String::new(),
            mark_for: 0,
            history: if private { vec![] } else { load(&dir, "riwayat.json").unwrap_or_default() },
            dir,
            history_dirty: false,
            saved_session: String::new(),
            save_warned: false,
            env: None,
            env_creating: false,
            tabs: vec![],
            active: 0,
            next_id: 1,
            closed: vec![],
            icons: HashMap::new(),
            icons_asked: Default::default(),
            fav_bytes: HashMap::new(),
            groups: Vec::new(),
            modals: vec![],
            dpi: dpi as i32,
            fonts: Fonts::new(dpi as i32),
            dark: true,
            edit_brush: HBRUSH::default(),
            hits: vec![],
            hover: None,
            pressed: None,
            tab_w: 1,
            scroll: 0,
            typed: false,
            shown_url: (0, "\0".into()),
            sugg: vec![],
            sugg_sel: -1,
            minimized: false,
            page_full: false,
            user_full: false,
            windowed: None,
            wall: None,
            painting: None,
            mem: vec![],
            minute: 99,
            content: RECT::default(),
            menu,
            pop: None,
            pop_closed: None,
            anim: HashMap::new(),
            tog,
            side_hot: false,
            side_open: false,
            side_scroll: 0,
            offer_w: 0,
            side_seen: 0,
            place: None,
            is_default: false,
            spin: 0.0,
            anim_ms: 0,
            section: 0,
            scroll_max: 0,
            thumbs: vec![],
            own_thumb: None,
            doused: None,
            lava: 0,
            peek: false,
            timers: (false, false),
            dls: vec![],
            next_dl_id: 1,
            intro: None,
            account: None,
            photo: None,
            login: None,
            refresh: None,
            syncing: None,
            synced_at: 0,
            sync_hash: 0,
            sync_state: 0,
            last_sync: None,
            news: None,
            fetching: false,
            upd: None,
            asked: None,
            exts: vec![],
            ext_pop: None,
            ext_pop_closed: None,
            grab: String::new(), lean: false,
            ext_busy: None,
            ext_synced: false,
            pending_ext_click: None,
            ext_asked: None,
            ext_tx,
            ext_rx,
            tr_tx,
            tr_rx,
            media_tx,
            media_rx,
            perm_prompt_active: false,
            pending_perm_prompts: VecDeque::new(),
            last_gpu_trim: None,
            last_ws_trim: None,
        };
        if app.ensure_mark_ids() && had_marks_file {
            app.save_marks();
        }
        lang::set(app.set.lang);
        engine::set_translate_cfg(&app.set.tr_lang, app.set.tr_quick);
        app.load_dls();
        app.load_exts();
        app.load_icons();
        app.load_account();
        app.load_sync();
        app.start_sync();
        app.mem = engine::memory_report(None);
        app.set_edit_font();
        app.apply_mode();
        app
    }

    const SURFACE_RELEASE_IDLE: Duration = Duration::from_secs(5);
    const GPU_TRIM_OVER_INTERVAL: Duration = Duration::from_secs(15);
    const WS_TRIM_COOLDOWN: Duration = Duration::from_secs(4);

    fn trim_gpu_caches(&mut self, force: bool) {
        if force || self.last_gpu_trim.is_none_or(|t| t.elapsed() >= Self::GPU_TRIM_OVER_INTERVAL) {
            crate::web::gpu::trim_gpu_caches(true);
            self.last_gpu_trim = Some(Instant::now());
        }
    }

    fn trim_process_working_set(&mut self) {
        if self.last_ws_trim.is_none_or(|t| t.elapsed() >= Self::WS_TRIM_COOLDOWN) {
            unsafe {
                let _ = SetProcessWorkingSetSizeEx(
                    GetCurrentProcess(),
                    usize::MAX,
                    usize::MAX,
                    SETPROCESSWORKINGSETSIZEEX_FLAGS(0),
                );
            }
            self.last_ws_trim = Some(Instant::now());
        }
    }

    fn find_tab_by_url(&self, resolved: &str) -> Option<usize> {
        let target = if resolved.to_ascii_lowercase().starts_with("madify://") {
            Page::from_url(resolved).info().map_or(resolved, |p| p.1)
        } else {
            resolved
        };
        self.tabs.iter().position(|t| {
            t.burn.is_none() && t.page.info().map_or(t.url.as_str(), |p| p.1) == target
        })
    }

    pub fn start(&mut self, url: Option<String>, no_restore: bool) {
        let sess = if self.private || no_restore || !self.set.restore {
            None
        } else {
            load::<Session>(&self.dir, "sesi.json")
        };
        if let Some(s) = sess {
            for t in &s.tabs {
                let i = self.add_tab(&t.url, &t.title);
                self.tabs[i].pinned = t.pinned;
                self.tabs[i].group = t.group;
            }
            self.groups = s.groups;
            self.active = s.active.min(self.tabs.len().saturating_sub(1));
        }
        let cli_url = url.and_then(|u| {
            let t = u.trim();
            (!t.is_empty()).then(|| t.to_string())
        });
        let has_cli_url = cli_url.is_some();
        if let Some(u) = cli_url {
            let resolved = store::resolve(&u, self.set.engine);
            let idx = self
                .find_tab_by_url(&resolved)
                .unwrap_or_else(|| self.add_tab(&resolved, ""));
            self.active = idx;
        }
        if self.tabs.is_empty() {
            self.add_tab("madify://home", "");
        }
        self.activate(self.active);
        if !self.private && !self.set.welcomed && !has_cli_url {
            self.intro_start();
        }
        self.sync();
        self.drive();
    }

    fn s(&self, v: i32) -> i32 {
        v * self.dpi / 96
    }
    fn col(&self) -> Colors {
        colors(self.set.accent, self.dark, self.black())
    }
    fn black(&self) -> bool {
        self.set.mode == 3
    }
    /// Pasang tema gelap/terang sesuai pengaturan atau Windows.
    fn apply_mode(&mut self) {
        self.dark = match self.set.mode {
            1 | 3 => true,
            2 => false,
            _ => crate::system_dark(),
        };
        unsafe {
            let brush = CreateSolidBrush(cr(self.col().field));
            let old = std::mem::replace(&mut self.edit_brush, brush);
            EDIT_COLORS.set((cr(self.col().text), cr(self.col().field), self.edit_brush));
            let _ = DeleteObject(old.into());
            engine::LOOK.set((self.dark, self.col().page));
            for v in self.tabs.iter().filter_map(|t| t.view.as_ref()) {
                v.scheme();
            }
            self.sync_translate_cfg();
            crate::frame_mode(self.hwnd, self.dark, self.col().bar);
            crate::menu_mode(self.dark);
            let _ = SetWindowTheme(self.edit, if self.dark { w!("DarkMode_Explorer") } else { w!("Explorer") }, None);
            let _ = InvalidateRect(Some(self.edit), None, true);
        }
    }
    /// Memori seluruh proses, dalam MB.
    fn mem_total(&self) -> u64 {
        self.mem.iter().map(|m| m.1).sum::<u64>() / 1_048_576
    }
    /// Pemakaian memori terhadap batas, 0 sampai 1.
    fn heat(&self) -> f32 {
        let limit = if self.set.mem_limit == 0 { 800 } else { self.set.mem_limit };
        (self.mem_total() as f32 / limit as f32).clamp(0.0, 1.0)
    }
    /// Tambahkan situs ke daftar yang tidak pernah ditidurkan.
    fn keep_awake(&mut self, text: &str) {
        if let Some(d) = store::site_of(text) {
            if !self.set.awake.contains(&d) && self.set.awake.len() < ui::AWAKE_MAX {
                self.set.awake.push(d);
            }
        }
    }
    fn sleepable(&self) -> usize {
        self.tabs.iter().filter(|t| t.can_sleep(&self.set.awake)).count()
    }
    /// Isi bar tab pada satu titik: 0 = bukan bar tab, 1 = kosong (untuk menggeser jendela),
    /// 2 = tombol perbesar, 3 = tombol lain.
    pub fn strip_at(&self, x: i32, y: i32) -> u8 {
        // Di layar penuh jendela tidak digeser atau diubah ukurannya; semua klik milik aplikasi.
        if self.full() || y >= self.s(if self.set.side_tabs { 48 } else { 40 }) - self.trim() {
            return 0;
        }
        match self.find(x, y) {
            None => 1,
            Some(Hit::Max) => 2,
            Some(_) => 3,
        }
    }
    fn set_edit_font(&self) {
        unsafe {
            SendMessageW(self.edit, WM_SETFONT, Some(WPARAM(self.fonts.bold.0 .0 as usize)), Some(LPARAM(1)));
        }
    }
    fn index(&self, id: u64) -> Option<usize> {
        self.tabs.iter().position(|t| t.id == id)
    }
    fn cur(&mut self) -> &mut Tab {
        &mut self.tabs[self.active]
    }
    fn full(&self) -> bool {
        self.page_full || self.user_full
    }
    /// Toolbar disembunyikan: layar penuh tanpa intipan, atau sedang di sambutan.
    fn bar_hidden(&self) -> bool {
        self.intro.is_some() || self.full() && !self.peek
    }
    fn chrome_h(&self) -> i32 {
        if self.bar_hidden() {
            0
        } else {
            self.base_h() + if self.bar_on() { self.s(if self.set.compact { 29 } else { 32 }) } else { 0 } + if self.news.is_some() { self.s(NOTICE) } else { 0 }
        }
    }

    fn sync_translate_cfg(&self) {
        engine::set_translate_cfg(&self.set.tr_lang, self.set.tr_quick);
        for v in self.tabs.iter().filter_map(|t| t.view.as_ref()) {
            v.translate_cfg();
        }
    }

    fn bar_on(&self) -> bool {
        self.set.bookmark_bar && !self.marks.is_empty() && (!self.set.bar_home || self.tabs[self.active].page == Page::Home)
    }

    /// Dengan tab vertikal, toolbar naik mengisi tempat bar tab.
    fn lift(&self) -> i32 {
        if self.set.side_tabs { self.s(40) } else { 0 }
    }
    /// Yang dipangkas di atas toolbar pada tampilan ringkas.
    fn trim(&self) -> i32 {
        match (self.set.compact, self.set.side_tabs) {
            (false, _) => 0,
            (true, false) => self.s(9),
            (true, true) => self.s(2),
        }
    }
    /// Tepi atas tombol-tombol toolbar.
    fn tool_y(&self) -> i32 {
        self.s(47) - self.lift() - self.trim()
    }
    /// Tinggi bar tab dan toolbar, tanpa bar bookmark.
    fn base_h(&self) -> i32 {
        self.tool_y() + self.s(if self.set.compact { 38 } else { 41 })
    }
    /// Lebar bar tab samping. Di jendela sempit hanya ikonnya.
    fn side_w(&self, w: i32) -> i32 {
        match self.set.side_tabs && !self.bar_hidden() {
            false => 0,
            true if self.set.side_slim || w < self.s(760) => self.s(60),
            true => self.s(224),
        }
    }

    /// Kursor masuk atau keluar dari tab samping yang ringkas. Ditunda sebentar supaya tidak berkedip.
    fn side_hover(&mut self, on: bool) {
        let on = on && self.set.side_slim && self.set.side_tabs;
        if on != self.side_hot {
            self.side_hot = on;
            unsafe { SetTimer(Some(self.hwnd), 5, if on { 140 } else { 260 }, None) };
        }
    }

    /// Letak jendela dari pemakaian terakhir.
    pub fn saved_place(&mut self) -> Option<Place> {
        self.place = load(&self.dir, "jendela.json");
        self.place
    }
    fn save_place(&mut self) {
        let mut wp = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
        // Selama layar penuh, yang diingat adalah letak sebelumnya.
        match &self.windowed {
            Some((_, w)) => wp = *w,
            None if unsafe { GetWindowPlacement(self.hwnd, &mut wp) }.is_err() => return,
            None => {}
        }
        let show = SHOW_WINDOW_CMD(wp.showCmd as i32);
        let big = show == SW_SHOWMAXIMIZED || show == SW_SHOWMINIMIZED && wp.flags.contains(WPF_RESTORETOMAXIMIZED);
        let r = wp.rcNormalPosition;
        let p = Some(Place(r.left, r.top, r.right, r.bottom, big));
        if p != self.place && Self::store(&self.dir, &mut self.save_warned, &mut self.modals, "jendela.json", &p) {
            self.place = p;
        }
    }

    // ---- tab ----

    fn add_tab(&mut self, url: &str, title: &str) -> usize {
        let internal = url.starts_with("madify://");
        let id = self.next_id;
        self.next_id += 1;
        self.tabs.push(Tab {
            id,
            page: if internal { Page::from_url(url) } else { Page::Web },
            url: if internal { String::new() } else { url.into() },
            title: if internal { String::new() } else if title.is_empty() { host_of(url).into() } else { title.into() },
            icon: self.icons.get(host_of(url)).cloned(),
            fav_url: String::new(),
            view: None, creating: false, shown: false, err: None, loading: false, back: false, fwd: false,
            audio: false, muted: false, downloads: 0, seen: Instant::now(), pip: false, burn: None, pinned: false, group: 0,
            translated: false, translating: false, tidy: 0, tidied: None,
            media: Vec::new(),
            media_yt: String::new(),
            pending_script_open: false,
            hidden_at: None,
            surface_released: false,
        });
        self.tabs.len() - 1
    }

    fn activate(&mut self, i: usize) {
        let i = i.min(self.tabs.len() - 1);
        if self.page_full && i != self.active {
            if let Some(v) = self.tabs.get(self.active).and_then(|t| t.view.as_ref()) {
                v.exit_fullscreen();
            }
        }
        self.cur().seen = Instant::now();
        self.active = i;
        if self.tabs[i].group != 0 {
            if let Some(g) = self.groups.get_mut(self.tabs[i].group as usize - 1) {
                g.collapsed = false;
            }
        }
        self.scroll = 0;
        self.typed = false;
        self.page_full = false;
        self.hide_suggest();
        self.cur().seen = Instant::now();
        self.entered_page();
        self.focus_content();
        self.sync_ext_tabs();
    }

    fn entered_page(&mut self) {
        match self.cur().page {
            Page::Web => self.ensure_view(self.active),
            Page::Memory => self.mem = engine::memory_report(self.env.as_ref()),
            _ => {}
        }
    }

    fn focus_content(&mut self) {
        self.sync();
        match (self.cur().page, &self.tabs[self.active].view) {
            (Page::Web, Some(v)) => v.focus(),
            (Page::Home, _) => self.focus_url(),
            _ => unsafe {
                let _ = SetFocus(Some(self.hwnd));
            },
        }
    }

    fn focus_url(&mut self) {
        unsafe {
            let _ = SetFocus(Some(self.edit));
            SendMessageW(self.edit, 0x00B1 /* EM_SETSEL */, Some(WPARAM(0)), Some(LPARAM(-1)));
        }
    }

    fn ensure_view(&mut self, i: usize) {
        if self.tabs[i].view.is_some() || self.tabs[i].creating {
            return;
        }
        self.tabs[i].creating = true;
        self.tabs[i].loading = true;
        if let Some(env) = &self.env {
            if let Err(e) = engine::create_view(env, self.hwnd, self.tabs[i].id, self.tabs[i].burn.is_some()) {
                self.view_failed(i, &e);
            }
        } else if !self.env_creating {
            self.env_creating = true;
            if let Err(e) = self.start_env() {
                self.env_failed(&e);
            }
        }
    }

    /// Tutup mesin web lalu nyalakan lagi, supaya pilihan DNS dipakai. Tab lain dimuat saat dibuka.
    fn restart_engine(&mut self) {
        if self.dl_running() {
            self.modals.push(Modal::Msg(tr("Tunggu unduhan selesai dulu, lalu coba lagi.").into()));
            return;
        }
        self.dl_guard(None);
        let pid = self.tabs.iter().find_map(|t| t.view.as_ref()).map_or(0, |v| v.process());
        for t in &mut self.tabs {
            t.view = None;
            t.downloads = 0;
            t.creating = false;
            t.shown = false;
            t.hidden_at = None;
            t.surface_released = false;
            t.loading = false;
            t.audio = false;
            t.media.clear();
            t.media_yt.clear();
        }
        if let Some(t) = self.tabs.get_mut(self.active) {
            if t.page == Page::Web {
                t.creating = true;
            }
        }
        self.ext_pop = None;
        self.ext_synced = false;
        self.page_full = false;
        self.deny_pending_ext_permissions();
        engine::shutdown();
        self.env = None;
        self.env_creating = true;
        // Setelan baru ditolak selama proses mesin yang lama masih hidup.
        self.ext_job(move || {
            engine::wait_exit(pid, 5000);
            Some(crate::crx::Msg::EngineOff)
        });
    }

    pub(super) fn engine_off(&mut self) {
        if let Err(e) = self.start_env() {
            self.env_failed(&e);
        } else if !self.private && (self.grab != self.want_grab() || self.lean != self.set.ram_cache) {
            self.modals.push(Modal::Msg(tr("Setelan mesin web belum berlaku karena jendela privat masih terbuka. Tutup jendela privat, lalu buka ulang Madify.").into()));
        }
    }

    /// Nyalakan mesin web. Jendela privat dan jendela biasa berbagi satu mesin, dan WebView2 menggantung
    /// tanpa galat bila setelannya berbeda. Jadi selama mesinnya masih hidup, izin yang lama dipakai terus.
    fn start_env(&mut self) -> windows::core::Result<()> {
        let used = load::<(String, bool)>(&self.dir, "setelan-mesin.json").unwrap_or_default();
        let want = if self.private || engine::running(&self.dir) { used.clone() } else { (self.want_grab(), self.set.ram_cache) };
        (self.grab, self.lean) = want.clone();
        if want != used {
            Self::store(&self.dir, &mut self.save_warned, &mut self.modals, "setelan-mesin.json", &want);
        }
        engine::create_env(&self.dir, &self.dns_url(), &self.grab, self.lean, self.private)
    }

    // ---- pembaruan ----

    /// Jalankan pekerjaan pembaruan di thread lain; hasilnya datang lewat WM_UPDATE.
    fn update_job(&mut self, f: impl FnOnce() -> Option<update::Msg> + Send + 'static) {
        let (tx, rx) = std::sync::mpsc::channel();
        self.upd = Some(rx);
        let hwnd = self.hwnd.0 as isize;
        std::thread::spawn(move || {
            if let Some(m) = f() {
                let _ = tx.send(m);
                let _ = unsafe { PostMessageW(Some(HWND(hwnd as _)), WM_UPDATE, WPARAM(0), LPARAM(0)) };
            }
        });
    }

    /// Tanya versi baru sesaat setelah dibuka, lalu tiap enam jam.
    fn ask_update(&mut self) {
        let due = self.asked.is_none_or(|t| t.elapsed() > Duration::from_secs(6 * 3600));
        // Versi Store diperbarui oleh Microsoft Store.
        if self.private || !self.set.updates || !due || self.fetching || crate::store::package().is_some() {
            return;
        }
        self.asked = Some(Instant::now());
        if let Some((api, trusted)) = update::source() {
            self.update_job(move || update::check(&api, &trusted).map(update::Msg::News));
        }
    }

    fn upgrade(&mut self) {
        let (Some(n), false) = (self.news.clone(), self.fetching) else { return };
        if self.dl_running() {
            self.modals.push(Modal::Msg(tr("Tunggu unduhan selesai dulu, lalu coba lagi.").into()));
            return;
        }
        self.fetching = true;
        let dir = std::env::temp_dir().join("Madify-Update");
        self.update_job(move || {
            Some(match update::fetch(&n, &dir) {
                Ok(f) => update::Msg::Ready(f),
                Err(e) => update::Msg::Failed(e),
            })
        });
    }

    fn update_msg(&mut self) {
        let Some(m) = self.upd.as_ref().and_then(|r| r.try_recv().ok()) else { return };
        let fail = |e: String| Modal::Msg(format!("{}\n\n{e}", tr("Pembaruan gagal. Coba lagi nanti.")));
        match m {
            update::Msg::News(n) => self.news = Some(n),
            update::Msg::Ready(setup) => {
                // Installer menunggu Madify tertutup, mengganti exe ini, lalu membukanya lagi.
                self.fetching = false;
                let r = std::env::current_exe().and_then(|e| std::process::Command::new(setup).arg("--update").arg(e).spawn());
                match r {
                    Ok(_) => self.handle(Ev::ForceQuit),
                    Err(e) => self.modals.push(fail(e.to_string())),
                }
            }
            update::Msg::Failed(e) => {
                self.fetching = false;
                self.modals.push(fail(e));
            }
        }
    }

    fn view_failed(&mut self, i: usize, e: &windows::core::Error) {
        self.tabs[i].creating = false;
        self.tabs[i].loading = false;
        self.modals.push(Modal::Msg(format!("{}\n\n{e}", tr("Halaman tidak bisa dibuka."))));
    }

    fn env_failed(&mut self, e: &windows::core::Error) {
        self.env_creating = false;
        self.pending_ext_click = None;
        for t in &mut self.tabs {
            t.creating = false;
            t.loading = false;
        }
        self.modals.push(Modal::Msg(format!(
            "{}\n\n{e}",
            tr("Mesin web (Madify Engine) tidak bisa dijalankan. Pastikan memori cukup dan disk tidak penuh.")
        )));
    }

    fn open_new(&mut self, url: &str) {
        self.open_with(url, None);
    }

    fn open_with(&mut self, url: &str, burn: Option<Instant>) {
        let i = self.add_tab(url, "");
        self.tabs[i].burn = burn;
        // Letakkan di sebelah tab aktif, seperti browser lain.
        let t = self.tabs.remove(i);
        let at = if self.tabs.is_empty() { 0 } else { self.active + 1 };
        self.tabs.insert(at, t);
        self.activate(at);
    }

    fn navigate(&mut self, url: &str) {
        self.typed = false;
        self.hide_suggest();
        self.scroll = 0;
        if url.to_ascii_lowercase().starts_with("madify://") {
            self.cur().page = Page::from_url(url);
            self.cur().fav_url.clear();
            self.entered_page();
            self.sync_ext_tabs();
        } else {
            let icon = self.icons.get(host_of(url)).cloned();
            let t = self.cur();
            if host_of(url) != host_of(&t.url) {
                t.fav_url.clear();
            }
            t.page = Page::Web;
            t.url = url.into();
            t.title = host_of(url).into();
            t.icon = icon;
            t.loading = true;
            t.err = None;
            match &t.view {
                Some(v) => {
                    if !v.go(url) {
                        t.loading = false;
                        self.modals.push(Modal::Msg(format!("{}\n{url}", tr("Alamat tidak valid:"))));
                    }
                }
                None => self.ensure_view(self.active),
            }
        }
        self.focus_content();
    }

    fn open_page(&mut self, p: Page) {
        let url = p.info().map_or("madify://home", |x| x.1);
        if let Some(i) = self.tabs.iter().position(|t| t.page == p) {
            self.activate(i);
        } else if self.cur().page == Page::Home && self.cur().view.is_none() && self.cur().burn.is_none() {
            self.navigate(url);
        } else {
            self.open_new(url);
        }
    }

    fn close(&mut self, i: usize, force: bool) {
        if !force && self.dl_busy(Some(self.tabs[i].id)) {
            self.modals.push(Modal::ConfirmClose(self.tabs[i].id));
            return;
        }
        if self.tabs.len() == 1 {
            self.quit();
            return;
        }
        self.dl_guard(Some(self.tabs[i].id));
        let t = self.tabs.remove(i);
        if t.page == Page::Web && t.burn.is_none() {
            self.closed.push((t.url.clone(), t.title.clone()));
            if self.closed.len() > 25 {
                self.closed.remove(0);
            }
        }
        drop(t);
        if i == self.active {
            self.active = i.min(self.tabs.len() - 1);
            self.activate(self.active);
        } else if i < self.active {
            self.active -= 1;
        }
        self.sync_ext_tabs();
    }

    fn quit(&mut self) {
        if self.dl_busy(None) {
            self.modals.push(Modal::ConfirmQuit);
        } else {
            self.deny_pending_ext_permissions();
            self.dl_guard(None);
            self.save_all();
            self.modals.push(Modal::Destroy);
        }
    }

    // ---- penyimpanan ----

    fn store<T: serde::Serialize + ?Sized>(dir: &std::path::Path, warned: &mut bool, modals: &mut Vec<Modal>, name: &str, v: &T) -> bool {
        let ok = store::save(dir, name, v);
        if !ok && !*warned {
            *warned = true;
            modals.push(Modal::Msg(tr("Data Madify gagal disimpan. Periksa ruang kosong di disk.").into()));
        }
        ok
    }
    fn save_settings(&mut self) {
        if !self.private {
            Self::store(&self.dir, &mut self.save_warned, &mut self.modals, "pengaturan.json", &self.set);
        }
    }
    pub(super) fn alloc_mark_id(&mut self) -> u64 {
        let id = self.next_mark_id.max(10);
        self.next_mark_id = id + 1;
        id
    }

    pub(super) fn ensure_mark_ids(&mut self) -> bool {
        let mut max_id = self.next_mark_id.saturating_sub(1).max(9);
        for m in &self.marks {
            if m.id > max_id {
                max_id = m.id;
            }
        }
        self.next_mark_id = max_id + 1;
        let mut migrated = false;
        let mut seen = std::collections::HashSet::new();
        for m in &mut self.marks {
            if m.id < 10 || !seen.insert(m.id) {
                m.id = self.next_mark_id;
                self.next_mark_id += 1;
                seen.insert(m.id);
                migrated = true;
            }
        }
        migrated
    }

    fn save_marks(&mut self) {
        self.ensure_mark_ids();
        if !self.private {
            Self::store(&self.dir, &mut self.save_warned, &mut self.modals, "bookmark.json", &self.marks);
        }
        self.sync_ext_bookmarks();
    }
    /// Tata ulang tab: yang disematkan ke kiri, lalu dikelompokkan per warna grup, sisanya mengikuti.
    /// Buang grup kosong dan beri nomor ulang id-nya sesuai urutan kemunculan.
    fn regroup(&mut self) {
        let mut map = [0u8; 256];
        let mut newg: Vec<store::Group> = Vec::new();
        for t in &self.tabs {
            let g = t.group as usize;
            if g != 0 && map[g] == 0 {
                if let Some(info) = self.groups.get(g - 1) {
                    newg.push(info.clone());
                    map[g] = newg.len() as u8;
                }
            }
        }
        for t in &mut self.tabs {
            if t.group != 0 {
                t.group = map[t.group as usize];
            }
        }
        self.groups = newg;
    }

    fn reorder(&mut self) {
        self.regroup();
        let aid = self.tabs[self.active].id;
        let mut order: Vec<usize> = (0..self.tabs.len()).collect();
        order.sort_by_key(|&i| (!self.tabs[i].pinned, self.tabs[i].group));
        if order.iter().enumerate().all(|(n, &i)| n == i) {
            return;
        }
        let mut old: Vec<Option<Tab>> = self.tabs.drain(..).map(Some).collect();
        self.tabs = order.into_iter().map(|i| old[i].take().unwrap()).collect();
        self.active = self.index(aid).unwrap_or(0);
    }

    fn save_all(&mut self) {
        if self.private {
            return;
        }
        self.save_place();
        if self.history_dirty {
            self.history_dirty =
                !Self::store(&self.dir, &mut self.save_warned, &mut self.modals, "riwayat.json", &self.history);
        }
        // Tab Bara tidak pernah ditulis ke disk.
        let s = Session {
            tabs: self
                .tabs
                .iter()
                .filter(|t| t.burn.is_none())
                .map(|t| store::SavedTab {
                    url: t.page.info().map_or(t.url.clone(), |p| p.1.into()),
                    title: t.title.clone(),
                    pinned: t.pinned,
                    group: t.group,
                })
                .collect(),
            active: self.tabs[..self.active].iter().filter(|t| t.burn.is_none()).count(),
            groups: self.groups.clone(),
        };
        let raw = serde_json::to_string(&s).unwrap_or_default();
        if raw != self.saved_session
            && Self::store(&self.dir, &mut self.save_warned, &mut self.modals, "sesi.json", &s)
        {
            self.saved_session = raw;
        }
    }

    /// Muat logo bookmark yang tersimpan, lalu ambil yang belum ada atau sudah lama dari situsnya.
    pub(super) fn load_icons(&mut self) {
        if self.private {
            return;
        }
        self.read_icons();
        let mut want: Vec<String> = Vec::new();
        for b in self.marks.iter().filter(|b| b.url.starts_with("http")) {
            let host = host_of(&b.url);
            if icon::stale(&self.dir, host) && self.icons_asked.insert(host.to_string()) {
                want.push(b.url.clone());
            }
        }
        if want.is_empty() {
            return;
        }
        let (dir, tx, hwnd) = (self.dir.clone(), self.ext_tx.clone(), self.hwnd.0 as isize);
        let next = std::sync::Arc::new((want, std::sync::atomic::AtomicUsize::new(0)));
        for _ in 0..next.0.len().min(3) {
            let (dir, tx, next) = (dir.clone(), tx.clone(), next.clone());
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(1)); // halaman pertama didahulukan
                while let Some(url) = next.0.get(next.1.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
                    if icon::fetch(&dir, url) && tx.send(crate::crx::Msg::Icon(host_of(url).to_string())).is_ok() {
                        let _ = unsafe { PostMessageW(Some(HWND(hwnd as _)), WM_EXT, WPARAM(0), LPARAM(0)) };
                    }
                }
            });
        }
    }

    pub(super) fn read_icons(&mut self) {
        let hosts: std::collections::HashSet<String> = self.marks.iter().map(|b| host_of(&b.url).to_string()).collect();
        for h in hosts {
            if !self.icons.contains_key(&h) {
                if let Some(img) = std::fs::read(store::icon_file(&self.dir, &h)).ok().and_then(|b| Image::from_bytes(&b)) {
                    self.icons.insert(h, Rc::new(img));
                }
            }
        }
    }

    fn probe_youtube_tab(&mut self, i: usize, url: &str) {
        let yt = crate::media::extract_youtube_id(url);
        if yt.as_deref() == Some(self.tabs[i].media_yt.as_str()) {
            return;
        }
        if !self.tabs[i].media_yt.is_empty() || yt.is_some() {
            let had = !self.tabs[i].media.is_empty();
            self.tabs[i].media.clear();
            self.tabs[i].media_yt = yt.clone().unwrap_or_default();
            if had && i == self.active {
                self.sync();
            }
        }
        if let Some(vid) = yt {
            let id = self.tabs[i].id;
            let tx = self.media_tx.clone();
            let hwnd = self.hwnd.0 as isize;
            std::thread::spawn(move || {
                let found = crate::media::probe_youtube(&vid);
                let _ = tx.send((id, Some(vid), found));
                let _ = unsafe { PostMessageW(Some(HWND(hwnd as _)), WM_MEDIA, WPARAM(0), LPARAM(0)) };
            });
        }
    }

    fn visit(&mut self, i: usize) {
        let t = &self.tabs[i];
        if self.private || t.burn.is_some() || !t.url.starts_with("http") {
            return;
        }
        if self.history.last().is_some_and(|v| v.url == t.url) {
            return;
        }
        self.history.push(Visit { url: t.url.clone(), title: t.title.clone(), time: now() });
        if self.history.len() > HISTORY_MAX {
            let n = self.history.len() - HISTORY_MAX;
            self.history.drain(..n);
        }
        self.history_dirty = true;
        self.sync_ext_history();
    }

    // ---- kejadian ----

    fn handle(&mut self, ev: Ev) {
        let mut paint = true;
        match ev {
            Ev::EnvReady(Ok(env)) => {
                self.env_creating = false;
                self.env = Some(env);
                self.sync_ext_bookmarks();
                self.sync_ext_history();
                self.sync_ext_tabs();
                if let Some(env) = &self.env {
                    env.ext.sync_downloads(self.dl_snaps());
                }
                self.sync_exts();
                if let Some(eid) = self.pending_ext_click.take() {
                    let active_tid = self.tabs.get(self.active).map_or(0, |t| t.id);
                    engine::dispatch_action_click(&eid, active_tid);
                }
                for i in 0..self.tabs.len() {
                    if std::mem::take(&mut self.tabs[i].creating) {
                        self.ensure_view(i);
                    }
                }
            }
            Ev::EnvReady(Err(e)) => self.env_failed(&e),
            Ev::ViewReady(id, r) => self.view_ready(id, r),
            Ev::Title(id, t) => {
                if let Some(i) = self.index(id) {
                    let url = self.tabs[i].url.clone();
                    let burn = self.tabs[i].burn.is_some();
                    let mut hist_changed = false;
                    if let Some(v) = self.history.iter_mut().rev().take(20).find(|v| !burn && v.url == url) {
                        v.title = t.clone();
                        self.history_dirty = true;
                        hist_changed = true;
                    }
                    if hist_changed {
                        self.sync_ext_history();
                    }
                    self.tabs[i].title = t;
                    self.sync_ext_tabs();
                }
            }
            Ev::Source(id, url, new_doc) => {
                if let Some(i) = self.index(id) {
                    if host_of(&url) != host_of(&self.tabs[i].url) {
                        self.tabs[i].icon = self.icons.get(host_of(&url)).cloned();
                        self.tabs[i].fav_url.clear();
                    }
                    // Situs seperti YouTube berpindah halaman tanpa memuat ulang.
                    let t = &mut self.tabs[i];
                    if !new_doc && t.tidy == 0 && url != t.url && t.tidied.is_none_or(|a| a.elapsed() > Duration::from_secs(60)) {
                        t.tidy = 3;
                    }
                    self.tabs[i].url = url.clone();
                    if new_doc {
                        let had = !self.tabs[i].media.is_empty();
                        self.tabs[i].media.clear();
                        self.tabs[i].media_yt.clear();
                        if had && i == self.active {
                            self.sync();
                        }
                    } else {
                        self.visit(i);
                    }
                    self.probe_youtube_tab(i, &url);
                    self.sync_ext_tabs();
                }
            }
            Ev::Loading(id) => {
                if let Some(i) = self.index(id) {
                    let had = !self.tabs[i].media.is_empty();
                    self.tabs[i].loading = true;
                    self.tabs[i].err = None;
                    self.tabs[i].pip = false;
                    self.tabs[i].fav_url.clear();
                    self.tabs[i].media.clear();
                    self.tabs[i].media_yt.clear();
                    if had && i == self.active {
                        self.sync();
                    }
                    self.sync_ext_tabs();
                }
            }
            Ev::Loaded(engine::POP_ID, ..) => self.ext_loaded(),
            Ev::Loaded(id, ok, code) => {
                if let Some(i) = self.index(id) {
                    self.tabs[i].loading = false;
                    self.tabs[i].err = if ok { None } else { engine::why_failed(code) };
                    if ok {
                        self.tabs[i].tidy = 2;
                        self.visit(i);
                    } else {
                        self.tabs[i].translated = false;
                        self.tabs[i].translating = false;
                    }
                    self.sync_ext_tabs();
                }
            }
            Ev::Nav(id, b, f) => {
                if let Some(i) = self.index(id) {
                    self.tabs[i].back = b;
                    self.tabs[i].fwd = f;
                }
            }
            Ev::Favicon(id, bytes) => {
                if let Some(i) = self.index(id) {
                    let host = host_of(&self.tabs[i].url).to_string();
                    let img = (!bytes.is_empty()).then(|| Image::from_bytes(&bytes)).flatten().map(Rc::new);
                    let marked = self.marks.iter().any(|b| host_of(&b.url) == host);
                    // Logo bookmark yang lebih tajam tidak ditimpa versi kecil dari halaman.
                    let sharper = marked && matches!((self.icons.get(&host), &img), (Some(a), Some(b)) if a.size().0 > b.size().0);
                    if let Some(m) = &img {
                        if self.icons.len() > 200 {
                            let marks = &self.marks;
                            self.icons.retain(|h, _| marks.iter().any(|b| host_of(&b.url) == h));
                        }
                        if !sharper {
                            self.icons.insert(host.clone(), m.clone());
                        }
                    }
                    // Simpan logo situs agar bookmark tetap berlogo setelah Madify dibuka ulang.
                    if !self.private && self.tabs[i].burn.is_none() && !bytes.is_empty() {
                        if marked && !sharper {
                            let _ = std::fs::write(store::icon_file(&self.dir, &host), &bytes);
                        }
                        if self.fav_bytes.len() > 60 {
                            self.fav_bytes.clear();
                        }
                        self.fav_bytes.insert(host, bytes);
                    }
                    self.tabs[i].icon = img;
                }
            }
            Ev::FaviconUrl(id, url) => {
                if let Some(i) = self.index(id) {
                    if self.tabs[i].fav_url != url {
                        self.tabs[i].fav_url = url;
                        self.sync_ext_tabs();
                    }
                }
                paint = false;
            }
            Ev::Download(id, d) => {
                if let Some(i) = self.index(id) {
                    self.tabs[i].downloads = (self.tabs[i].downloads + d).max(0);
                }
                self.dl_poll();
            }
            Ev::OpenTab(id, u) => {
                // Tautan dari Tab Bara tetap di Tab Bara, dengan sisa waktu yang sama.
                let burn = self.index(id).and_then(|i| self.tabs[i].burn);
                self.open_with(&u, burn);
                if let Some(v) = &self.tabs[self.active].view {
                    v.set_opened_by_script(true);
                } else {
                    self.tabs[self.active].pending_script_open = true;
                }
            }
            Ev::CloseTab(engine::POP_ID) => {
                self.ext_pop = None;
                self.focus_content();
            }
            Ev::CloseTab(id) => {
                if let Some(i) = self.index(id) {
                    self.close(i, false);
                }
            }
            Ev::ForceClose(id) => {
                if let Some(i) = self.index(id) {
                    self.close(i, true);
                }
            }
            Ev::CloseOthers(id) => {
                if let Some(i) = self.index(id) {
                    self.activate(i);
                    // Tab yang sedang mengunduh tidak ikut ditutup.
                    self.tabs.retain(|t| t.id == id || t.downloads > 0);
                    self.active = self.index(id).unwrap_or(0);
                    self.sync_ext_tabs();
                }
            }
            Ev::Duplicate(id) => {
                if let Some(i) = self.index(id) {
                    let t = &self.tabs[i];
                    let u = t.page.info().map_or(t.url.clone(), |p| p.1.into());
                    let burn = t.burn;
                    self.open_with(&u, burn);
                }
            }
            Ev::Mute(id) => {
                if let Some(i) = self.index(id) {
                    let t = &mut self.tabs[i];
                    t.muted = !t.muted;
                    if let Some(v) = &t.view {
                        v.mute(t.muted);
                    }
                    self.sync_ext_tabs();
                }
            }
            Ev::Audio(id, playing) => {
                if let Some(i) = self.index(id) {
                    if playing {
                        self.tabs[i].seen = Instant::now();
                    }
                    if self.tabs[i].audio != playing {
                        self.tabs[i].audio = playing;
                        self.sync_ext_tabs();
                    } else {
                        paint = false;
                    }
                } else {
                    paint = false;
                }
            }
            Ev::PageFullscreen(id, on) => {
                if (!on || self.tabs.get(self.active).is_some_and(|t| t.id == id)) && self.page_full != on {
                    self.page_full = on;
                    self.peek = false;
                    self.sync();
                    if let Some(v) = self.tabs.get(self.active).filter(|t| t.page == Page::Web).and_then(|t| t.view.as_ref()) {
                        v.focus();
                    }
                } else {
                    paint = false;
                }
            }
            Ev::GroupMenu(id) => {
                if self.index(id).is_some() {
                    self.modals.push(Modal::GroupMenu(id));
                }
            }
            Ev::Pin(id) => {
                if let Some(i) = self.index(id) {
                    self.tabs[i].pinned = !self.tabs[i].pinned;
                    if self.tabs[i].pinned {
                        self.tabs[i].group = 0;
                    }
                    self.reorder();
                    self.save_all();
                    self.sync_ext_tabs();
                }
            }
            Ev::Group(id, g) => {
                if let Some(i) = self.index(id) {
                    self.tabs[i].group = if self.tabs[i].group == g { 0 } else { g };
                    if self.tabs[i].group != 0 {
                        self.tabs[i].pinned = false;
                    }
                    self.reorder();
                    self.save_all();
                    self.sync_ext_tabs();
                }
            }
            Ev::NewGroup(id) => {
                if let Some(i) = self.index(id) {
                    let color = (self.groups.len() % 6) as u8 + 1;
                    let name = trf("Grup {}", &[&(self.groups.len() + 1)]);
                    self.groups.push(store::Group { color, name, collapsed: false });
                    self.tabs[i].group = self.groups.len() as u8;
                    self.tabs[i].pinned = false;
                    self.reorder();
                    self.save_all();
                    self.sync_ext_tabs();
                }
            }
            Ev::Recolor(g, c) => {
                if let Some(info) = self.groups.get_mut(g as usize - 1) {
                    info.color = c;
                    self.save_all();
                }
            }
            Ev::Collapse(g) => {
                let collapsing = self.groups.get(g as usize - 1).is_some_and(|i| !i.collapsed);
                if collapsing && self.tabs[self.active].group == g {
                    match (0..self.tabs.len()).find(|&j| self.tabs[j].group != g) {
                        Some(j) => self.activate(j),
                        None => return,
                    }
                }
                if let Some(info) = self.groups.get_mut(g as usize - 1) {
                    info.collapsed = collapsing;
                    self.save_all();
                }
            }
            Ev::RenameGroup(g) => self.open_rename(g),
            Ev::ProfileMenu => self.modals.push(Modal::ProfileMenu),
            Ev::SwitchProfile(name) => self.switch_profile(&name),
            Ev::NewProfile => self.open_new_profile(),
            Ev::OpenMark(u) => self.navigate(&u),
            Ev::MarkDir(f) => {
                self.mark_dir = f;
                self.scroll = 0;
                self.open_page(Page::Bookmarks);
            }
            Ev::MoveMenu(i) => self.modals.push(Modal::MoveMenu(i)),
            Ev::MoveMark(i, f) => {
                if self.marks.get(i).is_some_and(|m| m.folder != f) {
                    store::move_mark(&mut self.marks, i, f);
                    self.save_marks();
                }
            }
            Ev::FolderNew(i) => {
                self.mark_for = i;
                self.open_name(ui::FOLDER_NEW, "");
            }
            Ev::FolderRename(i) => {
                if let Some(f) = self.marks.get(i).map(|m| m.folder.clone()) {
                    self.mark_for = i;
                    self.open_name(ui::FOLDER_NAME, &f);
                }
            }
            Ev::FolderOpen(f) => {
                // Dibatasi supaya folder besar tidak membuka ratusan tab sekaligus.
                let l: Vec<String> = self.marks.iter().filter(|m| m.folder == f).take(20).map(|m| m.url.clone()).collect();
                l.iter().for_each(|u| self.open_new(u));
            }
            Ev::FolderFree(f) => {
                self.marks.iter_mut().filter(|m| m.folder == f).for_each(|m| m.folder.clear());
                self.save_marks();
            }
            Ev::FolderAsk(f) => self.modals.push(Modal::AskFolder(f)),
            Ev::FolderDel(f) => {
                self.marks.retain(|m| m.folder != f);
                self.save_marks();
            }
            Ev::DelBookmark(i) => {
                if i < self.marks.len() {
                    self.marks.remove(i);
                    self.save_marks();
                }
            }
            Ev::DelHistory(i) => {
                let n = self.history.len();
                if i < n {
                    self.history.remove(n - 1 - i);
                    self.history_dirty = true;
                    self.sync_ext_history();
                    self.save_all();
                }
            }
            Ev::Wallpaper(w) => {
                self.set.wallpaper = w;
                self.wall = None;
                self.save_settings();
            }
            Ev::PickedImage(p) => self.use_image(p),
            Ev::ClearHistory => {
                self.history.clear();
                self.history_dirty = true;
                self.closed.clear();
                self.scroll = 0;
                self.sync_ext_history();
                self.save_all();
            }
            Ev::ClearData => {
                for v in self.tabs.iter().filter_map(|t| t.view.as_ref()) {
                    v.clear_data();
                }
                if let Some(env) = &self.env {
                    env.jar.clear();
                    env.local_storage.clear();
                }
                crate::web::net::clear_http_cache();
                if !self.private {
                    let _ = std::fs::remove_file(self.dir.join("cookies.json"));
                    let _ = std::fs::remove_file(self.dir.join("local_storage.json"));
                }
                self.modals.push(Modal::Msg(tr("Cookie, cache, dan data situs dihapus.").into()));
            }
            Ev::Cmd(c) => self.command(c),
            Ev::Go(t) => {
                let trimmed = t.trim();
                if !trimmed.is_empty() {
                    self.intro = None;
                    let u = store::resolve(trimmed, self.set.engine);
                    if let Some(i) = self.find_tab_by_url(&u) {
                        self.activate(i);
                    } else {
                        self.open_new(&u);
                    }
                }
            }
            Ev::Size(min) => {
                self.minimized = min;
                self.cur().seen = Instant::now();
                self.hide_suggest();
                // Window diperkecil: tak ada yang terlihat, jadi segera tidurkan tab
                // dan lepas memorinya supaya Madify ringan saat kerja di aplikasi lain.
                // sync() dulu agar view tak terlihat (syarat TrySuspend), baru suspend.
                if min {
                    self.sync();
                    self.sleep_all_now();
                    self.trim_gpu_caches(true);
                    self.trim_process_working_set();
                } else {
                    self.ext_msg(); // pemasangan yang selesai selagi jendela diperkecil
                }
            }
            Ev::Moved => {
                self.hide_suggest();
                if let Some(v) = &self.cur().view {
                    v.moved();
                }
                paint = false;
            }
            Ev::Dpi(d) => {
                self.dpi = d as i32;
                self.fonts = Fonts::new(self.dpi);
                self.set_edit_font();
                for t in &self.tabs {
                    if let Some(v) = &t.view {
                        v.on_dpi_changed();
                    }
                }
                if let Some(v) = self.ext_pop.as_ref().and_then(|p| p.view.as_ref()) {
                    v.on_dpi_changed();
                    v.measure(0);
                }
            }
            Ev::Focus => {
                // Pengguna mungkin baru kembali dari pengaturan Windows.
                self.is_default = crate::shell::is_default();
                if self.cur().page == Page::Web && !self.minimized {
                    if let Some(v) = &self.cur().view {
                        v.focus();
                    }
                }
                paint = false;
            }
            Ev::Save => self.save_all(),
            Ev::Tick => {
                self.ask_update();
                self.refresh_exts();
                paint = self.tick();
            }
            Ev::Update => self.update_msg(),
            Ev::SceneReady => {
                if let Some((key, w, h, px)) = self.painting.take().and_then(|r| r.try_recv().ok()) {
                    let dc = unsafe { GetDC(Some(self.hwnd)) };
                    self.wall = Some((key, Surface::from_pixels(dc, &px, w, h)));
                    unsafe { ReleaseDC(Some(self.hwnd), dc) };
                }
            }
            Ev::MouseDown(x, y, b) => self.mouse_down(x, y, b),
            Ev::MouseUp(x, y) => self.mouse_up(x, y),
            Ev::MouseMove(x, y, left) => paint = self.mouse_move(x, y, left),
            Ev::MouseLeave => {
                self.side_hover(false);
                paint = self.hover.take().is_some();
            }
            Ev::Pip(id, on, off) => {
                if let Some(i) = self.index(id) {
                    self.tabs[i].pip = on;
                }
                if !on && !off {
                    self.modals.push(Modal::Msg(tr("Tidak ada video yang bisa dipindah di halaman ini. Putar videonya dulu, lalu coba lagi.").into()));
                }
            }
            Ev::Import(f) => self.import(&f),
            Ev::ImportFile => self.modals.push(Modal::ImportFile),
            Ev::ExportMarks(f) => {
                let m = match std::fs::write(&f, crate::shell::to_html(&self.marks)) {
                    Ok(_) => trf("{} bookmark disimpan ke berkas.", &[&self.marks.len()]),
                    Err(e) => format!("{}\n\n{e}", tr("Bookmark gagal disimpan ke berkas.")),
                };
                self.modals.push(Modal::Msg(m));
            }
            Ev::Ext(e) => self.ext_event(e),
            Ev::ExtMsg => self.ext_msg(),
            Ev::ExtRpc(cmd) => self.handle_ext_rpc(cmd),
            Ev::ExtPermissionsDecision { ext_id, permissions, origins, reply_id, granted } => {
                self.finish_ext_permissions(&ext_id, &permissions, &origins, reply_id, granted);
                if let Some(next) = self.pending_perm_prompts.pop_front() {
                    self.modals.push(Modal::ExtPermissions {
                        ext_id: next.ext_id,
                        ext_name: next.ext_name,
                        permissions: next.permissions,
                        origins: next.origins,
                        reply_id: next.reply_id,
                    });
                } else {
                    self.perm_prompt_active = false;
                }
                paint = false;
            }
            Ev::Print(id) => {
                if let Some(v) = self.index(id).and_then(|i| self.tabs[i].view.as_ref()) {
                    v.print();
                }
                paint = false;
            }
            Ev::TranslatePage(id) => {
                if let Some(i) = self.index(id) {
                    let t = &self.tabs[i];
                    if t.translated {
                        if let Some(v) = t.view.as_ref() {
                            v.translate_restore();
                        }
                    } else {
                        match &t.view {
                            Some(v) if t.page == Page::Web && t.url.starts_with("http") => v.translate_page(&self.set.tr_lang),
                            _ => self.modals.push(Modal::Msg(tr("Buka halaman web dulu untuk memakai fitur ini.").into())),
                        }
                    }
                }
            }
            Ev::ExtCommand(ctrl, alt, shift, vk) => {
                let active_tid = self.tabs.get(self.active).map(|t| t.id);
                let hit = engine::dispatch_ext_command(ctrl, alt, shift, vk, active_tid);
                EXT_CMD_HIT.set(hit.is_some());
                match hit {
                    Some(eid) if !eid.is_empty() => self.open_ext(&eid),
                    Some(_) => {}
                    None => paint = false,
                }
            }
            Ev::InstallCrx(id) => self.fetch_ext(id),
            Ev::TrReq(id, raw) => {
                let v = serde_json::from_str::<serde_json::Value>(&raw).unwrap_or_default();
                if v["kind"] == "state" {
                    if let Some(i) = self.index(id) {
                        self.tabs[i].translated = v["on"] == true;
                        self.tabs[i].translating = v["busy"] == true;
                    }
                } else {
                    let (tx, hwnd) = (self.tr_tx.clone(), self.hwnd.0 as isize);
                    std::thread::spawn(move || {
                        if let Some(reply) = crate::translate::handle_req(&raw) {
                            let _ = tx.send((id, reply));
                            let _ = unsafe { PostMessageW(Some(HWND(hwnd as _)), WM_TRANSLATE, WPARAM(0), LPARAM(0)) };
                        }
                    });
                    paint = false;
                }
            }
            Ev::TrMsg => {
                while let Ok((id, reply)) = self.tr_rx.try_recv() {
                    if let Some(v) = self.index(id).and_then(|i| self.tabs[i].view.as_ref()) {
                        v.post_msg(&reply);
                    }
                }
                paint = false;
            }
            Ev::TrPage => {
                let t = &self.tabs[self.active];
                match &t.view {
                    Some(v) if t.page == Page::Web && t.url.starts_with("http") => v.translate_page(&self.set.tr_lang),
                    _ => self.modals.push(Modal::Msg(tr("Buka halaman web dulu untuk memakai fitur ini.").into())),
                }
            }
            Ev::TrRestore => {
                if let Some(v) = self.cur().view.as_ref() {
                    v.translate_restore();
                }
            }
            Ev::TrQuick => {
                self.set.tr_quick = !self.set.tr_quick;
                self.save_settings();
                self.sync_translate_cfg();
            }
            Ev::TrLang(code) => {
                self.set.tr_lang = code;
                self.save_settings();
                self.sync_translate_cfg();
                self.handle(Ev::TrPage);
            }
            Ev::LoadCrx if !self.private => self.modals.push(Modal::LoadCrx),
            Ev::LoadCrx => {}
            Ev::LoadFolder if !self.private => self.modals.push(Modal::LoadFolder),
            Ev::LoadFolder => {}
            Ev::FolderPicked(path) => self.open_ext_folder(path),
            Ev::CrxPicked(path) => self.open_crx(path),
            Ev::MediaFound(id, mut item) => {
                let Some(i) = self.index(id) else { return };
                let was_empty = self.tabs[i].media.is_empty();
                let tab_title = self.tabs[i].title.clone();
                if (item.title.is_empty() || item.title == "Video" || item.title == "Audio") && !tab_title.is_empty() {
                    item.title = tab_title.chars().take(72).collect();
                }
                let is_new_hls = item.kind == crate::media::Kind::Hls
                    && !self.tabs[i].media.iter().any(|m| m.canonical == item.canonical);
                let probe_item = is_new_hls.then(|| item.clone());
                crate::media::merge_item(&mut self.tabs[i].media, item);
                if was_empty && !self.tabs[i].media.is_empty() && i == self.active {
                    self.sync();
                }
                if let Some(p) = probe_item {
                    if p.cookie.is_empty() {
                        if let Some(v) = &self.tabs[i].view {
                            let mut p = p;
                            let url = p.url.clone();
                            v.cookies_for(&url, move |cookie| {
                                p.cookie = cookie;
                                post(Ev::MediaProbeReady(id, p));
                            });
                            return;
                        }
                    }
                    post(Ev::MediaProbeReady(id, p));
                }
            }
            Ev::MediaProbeReady(id, p) => {
                let tx = self.media_tx.clone();
                let hwnd = self.hwnd.0 as isize;
                std::thread::spawn(move || {
                    let found = crate::media::probe_hls(&p);
                    if !found.is_empty() {
                        let _ = tx.send((id, None, found));
                        let _ = unsafe { PostMessageW(Some(HWND(hwnd as _)), WM_MEDIA, WPARAM(0), LPARAM(0)) };
                    }
                });
            }
            Ev::MediaDom(id, raw) => {
                if let (Some(i), Some((title, ua, items))) = (self.index(id), crate::media::parse_dom_message(&raw)) {
                    let was_empty = self.tabs[i].media.is_empty();
                    let referer = self.tabs[i].url.clone();
                    let origin = crate::web::url::ParsedUrl::parse(&referer)
                        .map(|u| u.origin())
                        .filter(|o| !o.is_empty() && !o.ends_with(':'))
                        .unwrap_or_default();
                    let page_title = if title.is_empty() { self.tabs[i].title.clone() } else { title };
                    let prev_hls: std::collections::HashSet<String> = self.tabs[i]
                        .media
                        .iter()
                        .filter(|m| m.kind == crate::media::Kind::Hls)
                        .map(|m| m.canonical.clone())
                        .collect();
                    crate::media::enrich_from_dom(&mut self.tabs[i].media, &page_title, &ua, &items, &referer);
                    if !origin.is_empty() {
                        for m in &mut self.tabs[i].media {
                            if m.origin.is_empty() {
                                m.origin = origin.clone();
                            }
                        }
                    }
                    let new_hls: Vec<crate::media::MediaItem> = self.tabs[i]
                        .media
                        .iter()
                        .filter(|m| m.kind == crate::media::Kind::Hls && !prev_hls.contains(&m.canonical))
                        .cloned()
                        .collect();
                    if was_empty && !self.tabs[i].media.is_empty() && i == self.active {
                        self.sync();
                    }
                    for mut hls in new_hls {
                        if hls.origin.is_empty() && !origin.is_empty() {
                            hls.origin = origin.clone();
                        }
                        if hls.cookie.is_empty() {
                            if let Some(v) = &self.tabs[i].view {
                                let url = hls.url.clone();
                                v.cookies_for(&url, move |cookie| {
                                    hls.cookie = cookie;
                                    post(Ev::MediaProbeReady(id, hls));
                                });
                                continue;
                            }
                        }
                        post(Ev::MediaProbeReady(id, hls));
                    }
                }
            }
            Ev::MediaMsg => {
                while let Ok((id, yt_tag, items)) = self.media_rx.try_recv() {
                    if let Some(i) = self.index(id) {
                        if let Some(ref vid) = yt_tag {
                            if self.tabs[i].media_yt != *vid {
                                continue;
                            }
                        }
                        let was_empty = self.tabs[i].media.is_empty();
                        for item in items {
                            crate::media::merge_item(&mut self.tabs[i].media, item);
                        }
                        if was_empty && !self.tabs[i].media.is_empty() && i == self.active {
                            self.sync();
                        }
                    }
                }
            }
            Ev::MediaDl(mut item) => {
                if item.referer.is_empty() {
                    item.referer = self.tabs[self.active].url.clone();
                }
                if item.audio_url.is_none() {
                    if let Some(v) = &self.tabs[self.active].view {
                        let url = item.url.clone();
                        v.cookies_for(&url, move |cookie| {
                            if !cookie.is_empty() {
                                item.cookie = cookie;
                            }
                            post(Ev::MediaDlReady(item));
                        });
                        paint = false;
                    } else {
                        self.dl_media(item);
                    }
                } else {
                    self.dl_media(item);
                }
            }
            Ev::MediaDlReady(item) => {
                self.dl_media(item);
            }
            Ev::Wheel(d) if self.over_side() => self.side_scroll -= d * self.s(74) / 120,
            Ev::Wheel(d) => self.scroll = (self.scroll - d * self.s(90) / 120).clamp(0, self.scroll_max),
            Ev::UrlTyped => {
                self.typed = true;
                self.sugg = suggest(&self.edit_text(), &self.marks, &self.history, 7);
                self.sugg_sel = -1;
                self.show_suggest();
                paint = false;
            }
            Ev::UrlEnter => {
                let t = self.edit_text();
                if !t.trim().is_empty() {
                    if !self.typed_dns(&t) {
                        let u = store::resolve(&t, self.set.engine);
                        self.navigate(&u);
                    }
                }
            }
            Ev::EditMenu => {
                if unsafe { GetFocus() } != self.edit {
                    self.focus_url();
                }
                self.modals.push(Modal::EditMenu);
            }
            Ev::Tool(i) => {
                self.set.tools = if i == ui::TOOL_RESET { store::TOOLS_DEFAULT } else { self.set.tools ^ 1 << i };
                self.save_settings();
            }
            Ev::HomePart(i) => {
                self.set.home = if i == ui::TOOL_RESET { store::HOME_DEFAULT } else { self.set.home ^ 1 << i };
                self.save_settings();
            }
            Ev::Awake(url) => {
                if store::on_site(&self.set.awake, &url) {
                    self.set.awake.retain(|d| !store::on_site(std::slice::from_ref(d), &url));
                } else {
                    self.keep_awake(&url);
                }
                self.save_settings();
            }
            Ev::EditDo(m) => unsafe {
                let _ = SetFocus(Some(self.edit));
                // Dikirim lewat antrean: kotaknya membalas dengan EN_CHANGE, yang butuh App ini.
                let all = m == 0x00B1; // EM_SETSEL
                let _ = PostMessageW(Some(self.edit), m, WPARAM(0), LPARAM(if all { -1 } else { 0 }));
            },
            Ev::PasteGo => {
                let t = store::one_line(&crate::clip_text(self.hwnd));
                if !t.is_empty() {
                    self.set_edit(&t);
                    self.typed = true;
                    self.handle(Ev::UrlEnter);
                }
            }
            Ev::UrlEsc => {
                if self.sugg.is_empty() {
                    self.typed = false;
                    self.shown_url.1 = "\0".into();
                    self.sync();
                    if self.cur().page != Page::Home {
                        self.focus_content();
                    }
                }
                self.hide_suggest();
            }
            Ev::UrlArrow(d) => {
                if !self.sugg.is_empty() {
                    let n = self.sugg.len() as i32;
                    self.sugg_sel = if self.sugg_sel < 0 && d < 0 { n - 1 } else { (self.sugg_sel + d).rem_euclid(n) };
                    let u = self.sugg[self.sugg_sel as usize].url.clone();
                    self.set_edit(&u);
                    unsafe {
                        SendMessageW(self.edit, 0x00B1, Some(WPARAM(u.len())), Some(LPARAM(u.len() as isize)));
                        let _ = InvalidateRect(Some(self.popup), None, false);
                    }
                }
                paint = false;
            }
            Ev::UrlBlur => self.hide_suggest(),
            Ev::SuggestClick(y) => {
                let i = (y / self.s(40)).max(0) as usize;
                if let Some(b) = self.sugg.get(i) {
                    let u = b.url.clone();
                    self.navigate(&u);
                }
            }
            Ev::DlNew(id, op) => {
                self.dl_new(id, op);
                // Tautan unduhan bukan halaman: alamat kembali ke halaman yang sedang tampil.
                if let Some(i) = self.index(id) {
                    let src = self.tabs[i].view.as_ref().map(|v| v.source()).unwrap_or_default();
                    if src.starts_with("http") || src.starts_with("file") {
                        self.tabs[i].url = src;
                    } else {
                        self.tabs[i].page = Page::Downloads;
                    }
                }
            }
            Ev::SideTick => {
                let _ = unsafe { KillTimer(Some(self.hwnd), 5) };
                paint = self.side_open != self.side_hot;
                self.side_open = self.side_hot;
            }
            Ev::WebBack(x, y) => {
                // Selama tab punya riwayat, mesin web yang mundur. Bila habis, samakan dengan tombol Kembali.
                let a = self.content;
                let t = &self.tabs[self.active];
                let inside = x >= a.left && x < a.right && y >= a.top && y < a.bottom;
                if inside && t.page == Page::Web && !t.back && !t.creating {
                    self.command(Cmd::Back);
                }
            }
            Ev::DlTick => {
                self.dl_poll();
                paint = !self.minimized;
            }
            Ev::LoginDone => self.login_done(),
            Ev::SyncDone => self.sync_done(),
            Ev::Dom(id) => {
                if let Some(i) = self.index(id) {
                    self.tabs[i].translated = false;
                    self.tabs[i].translating = false;
                }
                if let Some(v) = self.index(id).and_then(|i| self.tabs[i].view.as_ref()) {
                    v.paper(0xffffff);
                }
                paint = false;
            }
            Ev::Peek => {
                let mut p = POINT::default();
                let mut r = RECT::default();
                unsafe {
                    let _ = GetCursorPos(&mut p);
                    let _ = ScreenToClient(self.hwnd, &mut p);
                    let _ = GetClientRect(self.hwnd, &mut r);
                }
                let typing = unsafe { GetFocus() } == self.edit;
                let inside = p.x >= 0 && p.x < r.right;
                let want = inside && p.y >= 0 && (p.y <= 1 || self.peek && p.y < self.chrome_h() + self.s(24))
                    || self.peek && (typing || self.pop.is_some());
                paint = want != self.peek;
                self.peek = want;
            }
            Ev::Key(k) => match VIRTUAL_KEY(k) {
                VK_RETURN | VK_RIGHT => self.intro_go(0),
                VK_LEFT => self.intro_go(1),
                _ => paint = false,
            },
            Ev::Anim => self.step(),
            Ev::Theme => {
                paint = self.set.mode == 0 && crate::system_dark() != self.dark;
                if paint {
                    self.apply_mode();
                }
            }
            Ev::Douse => {
                let mut n = 0;
                for t in self.tabs.iter_mut().filter(|t| t.can_sleep(&self.set.awake)) {
                    if let Some(v) = &mut t.view {
                        v.suspend();
                        t.surface_released = true;
                        n += 1;
                    }
                }
                self.trim_gpu_caches(true);
                self.trim_process_working_set();
                self.doused = Some((self.mem_total(), if n == 0 { Some(0) } else { None }, Instant::now()));
            }
            Ev::Section(i) => {
                self.section = i;
                self.open_page(Page::Settings);
            }
            Ev::Refuel(id) => {
                let end = self.fuse();
                if let Some(i) = self.index(id) {
                    self.tabs[i].burn = Some(end);
                }
            }
            Ev::PickImage => self.modals.push(Modal::PickImage),
            Ev::ForceQuit => {
                self.deny_pending_ext_permissions();
                self.dl_guard(None);
                self.save_all();
                self.modals.push(Modal::Destroy);
            }
            Ev::PopMove(x, y) => {
                self.pop_move(x, y);
                paint = false;
            }
            Ev::PopClick(x, y) => self.pop_click(x, y),
            Ev::PopKey(k) => {
                self.pop_key(k);
                paint = false;
            }
            Ev::PopBlur => {
                // Abaikan kabar basi bila menu lain sudah terbuka lagi.
                // Pertanyaan tidak hilang hanya karena pengguna pindah ke aplikasi lain.
                let fg = unsafe { GetForegroundWindow() };
                let mut pid = 0;
                unsafe { GetWindowThreadProcessId(fg, Some(&mut pid)) };
                let away = pid != std::process::id();
                if fg != self.menu && !(away && self.asking()) {
                    self.close_pop();
                }
                paint = false;
            }
        }
        self.sync();
        self.drive();
        if paint {
            let _ = unsafe { InvalidateRect(Some(self.hwnd), None, false) };
        }
    }

    /// Nyalakan atau matikan timer animasi sesuai kebutuhan.
    fn drive(&mut self) {
        self.side_timers();
        let ms = match self.moving() {
            false => 0,
            true if self.easing() => 15,
            true => 33, // hanya lingkaran muat: cukup 30 gambar per detik
        };
        if ms != self.anim_ms {
            self.anim_ms = ms;
            unsafe {
                if ms == 0 {
                    let _ = KillTimer(Some(self.hwnd), 2);
                } else {
                    SetTimer(Some(self.hwnd), 2, ms, None);
                }
            }
        }
    }

    /// Timer yang hidup hanya bila perlu: unduhan (3) dan intipan layar penuh (4).
    fn side_timers(&mut self) {
        let want = (self.dl_active(), self.user_full);
        for (id, ms, on, was) in [(3, 250, want.0, self.timers.0), (4, 120, want.1, self.timers.1)] {
            unsafe {
                if on && !was {
                    SetTimer(Some(self.hwnd), id, ms, None);
                } else if was && !on {
                    let _ = KillTimer(Some(self.hwnd), id);
                }
            }
        }
        self.timers = want;
    }

    fn fuse(&self) -> Instant {
        Instant::now() + Duration::from_secs(self.set.burn_min * 60)
    }

    fn view_ready(&mut self, id: u64, r: windows::core::Result<ViewHandle>) {
        let i = self.index(id);
        let ctl = match r {
            Ok(c) if id == engine::POP_ID => return self.ext_view(c),
            Ok(c) => c,
            Err(e) => {
                if let Some(i) = i {
                    self.view_failed(i, &e);
                }
                return;
            }
        };
        let (Some(i), Some(env)) = (i, &self.env) else {
            ctl.close();
            return;
        };
        match View::new(ctl, env, id) {
            Ok(mut v) => {
                v.bounds(self.content);
                v.show(false);
                let t = &mut self.tabs[i];
                v.mute(t.muted);
                if std::mem::take(&mut t.pending_script_open) {
                    v.set_opened_by_script(true);
                }
                let normal = t.burn.is_none();
                let url = t.url.clone();
                t.creating = false;
                t.shown = false;
                t.hidden_at = Some(Instant::now());
                t.surface_released = false;
                t.view = Some(v);
                // Ekstensi disiapkan sebelum halaman pertama dimuat.
                if normal && (!self.ext_synced || self.has_stale()) {
                    self.sync_exts();
                }
                self.arm_scripts();
                let t = &mut self.tabs[i];
                if let Some(v) = &t.view {
                    if !v.go(&url) {
                        t.loading = false;
                    }
                }
                if i == self.active && t.page == Page::Web && unsafe { GetFocus() } != self.edit {
                    self.focus_content();
                }
                self.sync_ext_tabs();
            }
            Err(e) => self.view_failed(i, &e),
        }
    }

    fn tab_snap(&self, index: usize) -> crate::web::ext_runtime::TabSnap {
        let t = &self.tabs[index];
        crate::web::ext_runtime::TabSnap {
            id: t.id,
            index,
            window_id: 1,
            active: index == self.active,
            pinned: t.pinned,
            url: t.address().to_string(),
            title: t.title.clone(),
            fav_icon_url: t.fav_url.clone(),
            loading: t.loading,
            audible: t.audio,
            muted: t.muted,
        }
    }

    fn sync_ext_tabs(&self) {
        let Some(env) = &self.env else { return };
        let snaps = (0..self.tabs.len()).map(|i| self.tab_snap(i)).collect();
        crate::engine::sync_tabs_and_events(env, snaps);
    }

    pub(super) fn sync_ext_bookmarks(&self) {
        let Some(env) = &self.env else { return };
        let items = self
            .marks
            .iter()
            .enumerate()
            .map(|(i, m)| {
                serde_json::json!({
                    "id": m.id.to_string(),
                    "title": m.title,
                    "url": m.url,
                    "folder": m.folder,
                    "index": i,
                })
            })
            .collect();
        env.ext.sync_bookmarks(items);
    }

    pub(super) fn sync_ext_history(&self) {
        let Some(env) = &self.env else { return };
        let items = self
            .history
            .iter()
            .enumerate()
            .rev()
            .map(|(i, v)| {
                serde_json::json!({
                    "id": format!("{i}"),
                    "url": v.url,
                    "title": v.title,
                    "lastVisitTime": v.time.saturating_mul(1000),
                    "visitCount": 1,
                    "typedCount": 0,
                })
            })
            .collect();
        env.ext.sync_history(items);
    }

    fn finish_ext_permissions(
        &mut self,
        ext_id: &str,
        permissions: &[String],
        origins: &[String],
        reply_id: u64,
        granted: bool,
    ) {
        let mut follow_cmds = Vec::new();
        let ok = if let Some(env) = &self.env {
            env.ext.commit_permissions_request(ext_id, permissions, origins, granted, &mut follow_cmds)
        } else {
            false
        };
        for follow in follow_cmds {
            self.handle_ext_rpc(follow);
        }
        if reply_id != 0 {
            engine::resolve_host_rpc_reply(reply_id, Ok(serde_json::json!(ok)));
        }
    }

    fn deny_pending_ext_permissions(&mut self) {
        let pending: Vec<PendingPermPrompt> = self.pending_perm_prompts.drain(..).collect();
        for req in pending {
            self.finish_ext_permissions(&req.ext_id, &req.permissions, &req.origins, req.reply_id, false);
        }
    }

    fn handle_ext_rpc(&mut self, cmd: crate::web::ext_runtime::HostCmd) {
        use crate::web::ext_runtime::HostCmd;
        match cmd {
            HostCmd::TabCreate { url, active, reply_id } => {
                let prev_id = self.tabs.get(self.active).map(|t| t.id);
                self.open_new(&url);
                let created_id = self.tabs[self.active].id;
                if !active {
                    if let Some(pid) = prev_id.and_then(|id| self.index(id)) {
                        self.activate(pid);
                    }
                }
                self.sync_ext_tabs();
                if reply_id != 0 {
                    let res = self
                        .index(created_id)
                        .map(|idx| crate::web::ext_runtime::tab_to_json(&self.tab_snap(idx)))
                        .ok_or_else(|| "tab not found".to_string());
                    engine::resolve_host_rpc_reply(reply_id, res);
                }
            }
            HostCmd::TabUpdate { tab_id, url, active, pinned, muted, reply_id } => {
                let idx_opt = match tab_id {
                    Some(id) => self.index(id),
                    None => (!self.tabs.is_empty()).then_some(self.active),
                };
                let Some(mut idx) = idx_opt else {
                    if reply_id != 0 {
                        engine::resolve_host_rpc_reply(reply_id, Err("tab not found".into()));
                    }
                    return;
                };
                let target_id = self.tabs[idx].id;
                let mut pinned_changed = false;
                if let Some(p) = pinned {
                    if self.tabs[idx].pinned != p {
                        self.tabs[idx].pinned = p;
                        if p {
                            self.tabs[idx].group = 0;
                        }
                        pinned_changed = true;
                    }
                }
                if let Some(m) = muted {
                    self.tabs[idx].muted = m;
                    if let Some(v) = &self.tabs[idx].view { v.mute(m); }
                }
                if pinned_changed {
                    self.reorder();
                    self.save_all();
                    if let Some(new_idx) = self.index(target_id) {
                        idx = new_idx;
                    }
                }
                if active == Some(true) {
                    self.activate(idx);
                }
                if let Some(u) = url {
                    if idx == self.active || active == Some(true) {
                        self.navigate(&u);
                    } else if u.to_ascii_lowercase().starts_with("madify://") {
                        let t = &mut self.tabs[idx];
                        t.page = Page::from_url(&u);
                        t.url.clear();
                        t.title.clear();
                        t.fav_url.clear();
                        t.loading = false;
                    } else {
                        let icon = self.icons.get(host_of(&u)).cloned();
                        let t = &mut self.tabs[idx];
                        if host_of(&u) != host_of(&t.url) {
                            t.fav_url.clear();
                        }
                        t.page = Page::Web;
                        t.url = u.clone();
                        t.title = host_of(&u).into();
                        t.icon = icon;
                        t.loading = true;
                        t.err = None;
                        if let Some(v) = &t.view {
                            if !v.go(&u) {
                                t.loading = false;
                            }
                        } else {
                            self.ensure_view(idx);
                        }
                    }
                }
                self.sync_ext_tabs();
                if reply_id != 0 {
                    let res = self
                        .index(target_id)
                        .map(|i| crate::web::ext_runtime::tab_to_json(&self.tab_snap(i)))
                        .ok_or_else(|| "tab not found".to_string());
                    engine::resolve_host_rpc_reply(reply_id, res);
                }
            }
            HostCmd::TabRemove { tab_ids } => {
                for id in tab_ids {
                    if let Some(i) = self.index(id) { self.close(i, false); }
                }
            }
            HostCmd::TabReload { tab_id } => {
                let idx = tab_id.and_then(|id| self.index(id)).unwrap_or(self.active);
                if let Some(v) = self.tabs.get(idx).and_then(|t| t.view.as_ref()) { v.reload(); }
            }
            HostCmd::TabBack { tab_id } => {
                let idx = tab_id.and_then(|id| self.index(id)).unwrap_or(self.active);
                if let Some(v) = self.tabs.get(idx).and_then(|t| t.view.as_ref()) { v.back(); }
            }
            HostCmd::TabForward { tab_id } => {
                let idx = tab_id.and_then(|id| self.index(id)).unwrap_or(self.active);
                if let Some(v) = self.tabs.get(idx).and_then(|t| t.view.as_ref()) { v.forward(); }
            }
            HostCmd::TabDuplicate { tab_id, reply_id } => {
                let Some(idx) = self.index(tab_id) else {
                    if reply_id != 0 {
                        engine::resolve_host_rpc_reply(reply_id, Err("tab not found".into()));
                    }
                    return;
                };
                let (u, burn) = {
                    let t = &self.tabs[idx];
                    (t.page.info().map_or_else(|| t.url.clone(), |p| p.1.into()), t.burn)
                };
                let i = self.add_tab(&u, "");
                self.tabs[i].burn = burn;
                let t = self.tabs.remove(i);
                let at = (idx + 1).min(self.tabs.len());
                self.tabs.insert(at, t);
                let created_id = self.tabs[at].id;
                self.activate(at);
                self.sync_ext_tabs();
                if reply_id != 0 {
                    let res = self
                        .index(created_id)
                        .map(|ni| crate::web::ext_runtime::tab_to_json(&self.tab_snap(ni)))
                        .ok_or_else(|| "tab not found".to_string());
                    engine::resolve_host_rpc_reply(reply_id, res);
                }
            }
            HostCmd::TabMove { tab_id, index, reply_id } => {
                let Some(old_idx) = self.index(tab_id) else {
                    if reply_id != 0 {
                        engine::resolve_host_rpc_reply(reply_id, Err("tab not found".into()));
                    }
                    return;
                };
                let last = self.tabs.len().saturating_sub(1);
                let new_idx = if index < 0 { last } else { (index as usize).min(last) };
                let active_id = self.tabs[self.active].id;
                if old_idx != new_idx {
                    let t = self.tabs.remove(old_idx);
                    self.tabs.insert(new_idx, t);
                    self.active = self.index(active_id).unwrap_or(0);
                    self.save_all();
                    self.sync_ext_tabs();
                    engine::broadcast_tab_moved(tab_id, old_idx, new_idx);
                } else {
                    self.sync_ext_tabs();
                }
                if reply_id != 0 {
                    let res = self
                        .index(tab_id)
                        .map(|ni| crate::web::ext_runtime::tab_to_json(&self.tab_snap(ni)))
                        .ok_or_else(|| "tab not found".to_string());
                    engine::resolve_host_rpc_reply(reply_id, res);
                }
            }
            HostCmd::TabDiscard { tab_id, reply_id } => {
                let idx_opt = match tab_id {
                    Some(id) => self.index(id),
                    None => self
                        .tabs
                        .iter()
                        .enumerate()
                        .filter(|(i, t)| *i != self.active && t.view.as_ref().is_some_and(|v| !v.suspended))
                        .min_by_key(|(_, t)| t.seen)
                        .map(|(i, _)| i),
                };
                let res = match idx_opt {
                    Some(idx) => {
                        if let Some(v) = self.tabs[idx].view.as_mut() {
                            v.suspend();
                        }
                        let mut obj = crate::web::ext_runtime::tab_to_json(&self.tab_snap(idx));
                        obj["discarded"] = serde_json::Value::Bool(true);
                        Ok(obj)
                    }
                    None => Err("tab not found".into()),
                };
                if reply_id != 0 {
                    engine::resolve_host_rpc_reply(reply_id, res);
                }
            }
            HostCmd::TabGetZoom { tab_id, reply_id } => {
                let idx_opt = match tab_id {
                    Some(id) => self.index(id),
                    None => (!self.tabs.is_empty()).then_some(self.active),
                };
                let res = match idx_opt {
                    Some(idx) => {
                        let z = self.tabs[idx].view.as_ref().map_or(1.0, |v| v.zoom_now());
                        Ok(serde_json::json!(z))
                    }
                    None => Err("tab not found".into()),
                };
                if reply_id != 0 {
                    engine::resolve_host_rpc_reply(reply_id, res);
                }
            }
            HostCmd::TabSetZoom { tab_id, zoom, reply_id } => {
                let idx_opt = match tab_id {
                    Some(id) => self.index(id),
                    None => (!self.tabs.is_empty()).then_some(self.active),
                };
                let res = match idx_opt {
                    Some(idx) => {
                        let tid = self.tabs[idx].id;
                        if let Some(v) = self.tabs[idx].view.as_ref() {
                            let target = if zoom <= 0.0 { 1.0 } else { zoom.clamp(0.4, 3.0) };
                            let old = v.zoom_now();
                            if (target - 1.0).abs() < 1e-6 {
                                v.zoom(0.0);
                            } else if (target - old).abs() > 1e-6 {
                                v.zoom(target - old);
                            }
                            let new_z = v.zoom_now();
                            if (new_z - old).abs() > 1e-6 {
                                engine::broadcast_tab_zoom(tid, old, new_z);
                            }
                            Ok(serde_json::Value::Null)
                        } else {
                            Err("tab view not ready".into())
                        }
                    }
                    None => Err("tab not found".into()),
                };
                if reply_id != 0 {
                    engine::resolve_host_rpc_reply(reply_id, res);
                }
            }
            HostCmd::WindowCreate { urls, incognito, reply_id } => {
                if incognito {
                    let first_url = urls.first().cloned();
                    let spawn_res = std::env::current_exe().and_then(|e| {
                        let mut cmd = std::process::Command::new(e);
                        cmd.arg("--private").arg(format!("--profile={}", self.current_profile()));
                        if let Some(u) = &first_url {
                            cmd.arg(u);
                        }
                        cmd.spawn()
                    });
                    let reply = match spawn_res {
                        Ok(_) => {
                            let tab_urls: Vec<String> = if urls.is_empty() {
                                vec!["madify://home".into()]
                            } else {
                                urls
                            };
                            let tabs: Vec<serde_json::Value> = tab_urls
                                .into_iter()
                                .enumerate()
                                .map(|(index, url)| {
                                    serde_json::json!({
                                        "id": 0,
                                        "index": index,
                                        "windowId": 2,
                                        "active": index == 0,
                                        "highlighted": index == 0,
                                        "selected": index == 0,
                                        "pinned": false,
                                        "incognito": true,
                                        "url": url,
                                        "title": "",
                                        "status": "loading",
                                    })
                                })
                                .collect();
                            Ok(serde_json::json!({
                                "id": 2,
                                "focused": true,
                                "incognito": true,
                                "alwaysOnTop": false,
                                "type": "normal",
                                "state": "normal",
                                "tabs": tabs,
                            }))
                        }
                        Err(e) => {
                            self.modals.push(Modal::Msg(format!("{}\n\n{e}", tr("Jendela privat gagal dibuka."))));
                            Err(e.to_string())
                        }
                    };
                    if reply_id != 0 {
                        engine::resolve_host_rpc_reply(reply_id, reply);
                    }
                } else {
                    let targets: Vec<String> = if urls.is_empty() {
                        vec!["madify://home".into()]
                    } else {
                        urls
                    };
                    let mut created_ids = Vec::with_capacity(targets.len());
                    for u in &targets {
                        self.open_new(u);
                        created_ids.push(self.tabs[self.active].id);
                    }
                    self.sync_ext_tabs();
                    if reply_id != 0 {
                        let tabs: Vec<serde_json::Value> = created_ids
                            .iter()
                            .filter_map(|&id| self.index(id))
                            .map(|idx| crate::web::ext_runtime::tab_to_json(&self.tab_snap(idx)))
                            .collect();
                        engine::resolve_host_rpc_reply(
                            reply_id,
                            Ok(serde_json::json!({
                                "id": 1,
                                "focused": true,
                                "incognito": false,
                                "alwaysOnTop": false,
                                "type": "normal",
                                "state": "normal",
                                "tabs": tabs,
                            })),
                        );
                    }
                }
            }
            HostCmd::OpenOptions { ext_id } => {
                if let Some(env) = &self.env {
                    let (_, opts) = env.ext.popup_or_options(&ext_id);
                    if !opts.is_empty() { self.open_new(&format!("chrome-extension://{ext_id}/{opts}")); }
                }
            }
            HostCmd::OpenPopup { ext_id } => {
                self.open_ext(&ext_id);
            }
            HostCmd::ReloadExt { ext_id } => {
                if let Some(env) = self.env.clone() {
                    if let Some(on) = self.exts.iter().find(|e| e.id == ext_id && !e.gone).map(|e| e.on) {
                        engine::reload_ext_env(&env, ext_id.clone(), &crate::crx::folder(&self.dir, &ext_id), on, true);
                    }
                }
            }
            HostCmd::ActionClicked { ext_id } => {
                let tid = self.tabs.get(self.active).map_or(0, |t| t.id);
                engine::dispatch_action_click(&ext_id, tid);
            }
            HostCmd::ActionUpdated => {
                unsafe { let _ = InvalidateRect(Some(self.hwnd), None, false); }
            }
            HostCmd::Download { url, filename, reply_id } => {
                let tab_idx = self.active;
                let tab_id = self.tabs.get(tab_idx).map_or(0, |t| t.id);
                let referer = self.tabs.get(tab_idx).map(|t| t.url.clone());
                let jar = self
                    .tabs
                    .get(tab_idx)
                    .and_then(|t| t.view.as_ref())
                    .map(View::cookie_jar)
                    .or_else(|| self.env.as_ref().map(|e| e.jar.clone()));
                let trimmed = url.trim_start();
                let low = trimmed.to_ascii_lowercase();
                if low.starts_with("blob:") {
                    let resolved = self
                        .tabs
                        .get(tab_idx)
                        .and_then(|t| t.view.as_ref())
                        .and_then(|v| v.resolve_blob(trimmed))
                        .or_else(|| self.tabs.iter().filter_map(|t| t.view.as_ref()).find_map(|v| v.resolve_blob(trimmed)));
                    if let Some((bytes, mime)) = resolved {
                        let suggested = blob_filename(filename.as_deref(), &mime);
                        let op = engine::DlOp::start_bytes(trimmed, suggested.as_deref(), bytes);
                        if let Some(i) = self.index(tab_id) {
                            self.tabs[i].downloads += 1;
                        }
                        let dl_id = self.dl_new(tab_id, op);
                        if reply_id != 0 {
                            engine::resolve_host_rpc_reply(reply_id, Ok(serde_json::json!(dl_id)));
                        }
                    } else if reply_id != 0 {
                        engine::resolve_host_rpc_reply(reply_id, Err("blob url not found".into()));
                    }
                } else if low.starts_with("chrome-extension://") {
                    let rest = &trimmed[19..];
                    let (ext_id, raw_rel) = rest.split_once('/').unwrap_or((rest, ""));
                    let rel = raw_rel.split(['?', '#']).next().unwrap_or(raw_rel);
                    if let Some((bytes, _mime)) = self.env.as_ref().and_then(|e| e.ext.read_file(ext_id, rel)) {
                        let fallback = rel.rsplit('/').next().filter(|s| !s.is_empty());
                        let suggested = filename.as_deref().filter(|s| !s.is_empty()).or(fallback);
                        let op = engine::DlOp::start_bytes(trimmed, suggested, bytes);
                        if let Some(i) = self.index(tab_id) {
                            self.tabs[i].downloads += 1;
                        }
                        let dl_id = self.dl_new(tab_id, op);
                        if reply_id != 0 {
                            engine::resolve_host_rpc_reply(reply_id, Ok(serde_json::json!(dl_id)));
                        }
                    } else if reply_id != 0 {
                        engine::resolve_host_rpc_reply(reply_id, Err("extension resource not found".into()));
                    }
                } else if low.starts_with("http://")
                    || low.starts_with("https://")
                    || low.starts_with("data:")
                    || low.starts_with("file:")
                {
                    let ext = self.env.as_ref().map(|e| e.ext.clone());
                    let op = engine::DlOp::start_with_ext(&url, filename.as_deref(), jar, referer, ext, Some(tab_id));
                    if let Some(i) = self.index(tab_id) {
                        self.tabs[i].downloads += 1;
                    }
                    let dl_id = self.dl_new(tab_id, op);
                    if reply_id != 0 {
                        engine::resolve_host_rpc_reply(reply_id, Ok(serde_json::json!(dl_id)));
                    }
                } else if reply_id != 0 {
                    engine::resolve_host_rpc_reply(reply_id, Err("unsupported download url".into()));
                }
            }
            HostCmd::InjectScript { ext_id, tab_id, js, world, all_frames, frame_ids, reply_id } => {
                let idx_opt = if tab_id == 0 { Some(self.active) } else { self.index(tab_id) };
                match idx_opt.and_then(|i| self.tabs.get(i)).and_then(|t| t.view.as_ref()) {
                    Some(v) => v.eval_ext_js_async_frames(&ext_id, &js, &world, reply_id, all_frames, frame_ids),
                    None => {
                        if reply_id != 0 {
                            engine::resolve_host_rpc_reply(reply_id, Err("tab view not ready".into()));
                        }
                    }
                }
            }
            HostCmd::InjectCss { ext_id, tab_id, css, css_key } => {
                let idx = if tab_id == 0 { Some(self.active) } else { self.index(tab_id) };
                if let Some(v) = idx.and_then(|i| self.tabs.get(i)).and_then(|t| t.view.as_ref()) {
                    v.inject_ext_css(&ext_id, &css, &css_key);
                }
            }
            HostCmd::RemoveCss { ext_id, tab_id, css_key } => {
                let idx = if tab_id == 0 { Some(self.active) } else { self.index(tab_id) };
                if let Some(v) = idx.and_then(|i| self.tabs.get(i)).and_then(|t| t.view.as_ref()) {
                    v.remove_ext_css(&ext_id, css_key.as_deref());
                }
            }
            HostCmd::StorageChanged { ext_id, area, changes } => {
                engine::broadcast_storage_changed(&ext_id, &area, &changes);
            }
            HostCmd::PermissionsChanged { ext_id, added, permissions } => {
                engine::broadcast_permissions_changed(&ext_id, added, &permissions);
            }
            HostCmd::PermissionsRequest { ext_id, ext_name, permissions, origins, reply_id } => {
                if self.env.is_none() {
                    if reply_id != 0 {
                        engine::resolve_host_rpc_reply(reply_id, Ok(serde_json::json!(false)));
                    }
                    return;
                }
                let display_name = if !ext_name.trim().is_empty() {
                    ext_name
                } else {
                    self.exts
                        .iter()
                        .find(|e| e.id == ext_id && !e.gone && !e.info.name.trim().is_empty())
                        .map(|e| e.info.name.clone())
                        .unwrap_or_else(|| ext_id.clone())
                };
                if self.perm_prompt_active {
                    self.pending_perm_prompts.push_back(PendingPermPrompt {
                        ext_id,
                        ext_name: display_name,
                        permissions,
                        origins,
                        reply_id,
                    });
                } else {
                    self.perm_prompt_active = true;
                    self.modals.push(Modal::ExtPermissions {
                        ext_id,
                        ext_name: display_name,
                        permissions,
                        origins,
                        reply_id,
                    });
                }
            }
            HostCmd::Notify { title, message } => {
                self.modals.push(Modal::Msg(format!("{title}\n\n{message}")));
            }
            HostCmd::BookmarkCreate { title, url, folder, reply_id } => {
                let res = if self.private {
                    Err("cannot modify bookmarks in private mode".into())
                } else if url.is_empty() {
                    if title.is_empty() {
                        Err("title or url required".into())
                    } else {
                        let parent_id = if folder.is_empty() { "1".to_string() } else { format!("folder:{folder}") };
                        Ok(serde_json::json!({
                            "id": format!("folder:{title}"),
                            "parentId": parent_id,
                            "title": title,
                        }))
                    }
                } else {
                    let idx = if let Some(existing) = self.marks.iter().position(|m| m.url == url) {
                        if !title.is_empty() {
                            self.marks[existing].title = title.clone();
                        }
                        if !folder.is_empty() {
                            self.marks[existing].folder = folder.clone();
                        }
                        self.save_marks();
                        existing
                    } else {
                        let id = self.alloc_mark_id();
                        let title_val = if title.is_empty() { host_of(&url).to_string() } else { title.clone() };
                        self.marks.push(Bookmark { id, url: url.clone(), title: title_val, folder: folder.clone() });
                        self.save_marks();
                        self.load_icons();
                        self.marks.len() - 1
                    };
                    let m = &self.marks[idx];
                    let parent_id = if m.folder.is_empty() { "1".to_string() } else { format!("folder:{}", m.folder) };
                    Ok(serde_json::json!({
                        "id": m.id.to_string(),
                        "parentId": parent_id,
                        "index": idx,
                        "title": m.title,
                        "url": m.url,
                    }))
                };
                if reply_id != 0 {
                    engine::resolve_host_rpc_reply(reply_id, res);
                }
            }
            HostCmd::BookmarkRemove { id, reply_id } => {
                let res = if self.private {
                    Err("cannot modify bookmarks in private mode".into())
                } else if let Some(idx) = self.marks.iter().position(|b| b.id.to_string() == id) {
                    self.marks.remove(idx);
                    self.save_marks();
                    Ok(serde_json::Value::Null)
                } else {
                    Err(format!("Can't find bookmark for id {id}"))
                };
                if reply_id != 0 {
                    engine::resolve_host_rpc_reply(reply_id, res);
                }
            }
            HostCmd::CaptureVisibleTab { tab_id, format, reply_id } => {
                let idx_opt = match tab_id {
                    Some(id) => self.index(id),
                    None => (!self.tabs.is_empty()).then_some(self.active),
                };
                let res = match idx_opt.and_then(|i| self.tabs.get(i)).and_then(|t| t.view.as_ref()) {
                    Some(v) => v
                        .capture_visible_png(&format)
                        .map(serde_json::Value::String)
                        .ok_or_else(|| "capture failed".into()),
                    None => Err("tab view not ready".into()),
                };
                if reply_id != 0 {
                    engine::resolve_host_rpc_reply(reply_id, res);
                }
            }
            HostCmd::HistoryDeleteUrl { url } => {
                let before = self.history.len();
                self.history.retain(|v| v.url != url);
                if self.history.len() != before {
                    self.history_dirty = true;
                    self.sync_ext_history();
                    self.save_all();
                }
            }
            HostCmd::HistoryDeleteAll => {
                self.history.clear();
                self.history_dirty = true;
                self.sync_ext_history();
                self.save_all();
            }
            HostCmd::DownloadAct { id, act } => {
                match act {
                    1 => self.dl_set_paused_by_id(id, true),
                    2 => self.dl_set_paused_by_id(id, false),
                    3 => self.dl_cancel_by_id(id),
                    _ => return,
                }
                if let Some(env) = &self.env {
                    env.ext.sync_downloads(self.dl_snaps());
                }
            }
            HostCmd::CreateOffscreen { ext_id, url, reply_id } => {
                if let Some(env) = self.env.clone() {
                    engine::create_offscreen_env(&env, ext_id, url, reply_id);
                } else if reply_id != 0 {
                    engine::resolve_host_rpc_reply(reply_id, Err("engine not ready".into()));
                }
            }
            HostCmd::CloseOffscreen { ext_id, reply_id } => {
                if let Some(env) = self.env.clone() {
                    engine::close_offscreen_env(&env, &ext_id, reply_id);
                } else if reply_id != 0 {
                    engine::resolve_host_rpc_reply(reply_id, Err("engine not ready".into()));
                }
            }
        }
    }

    fn command(&mut self, c: Cmd) {
        if c == Cmd::Reload && self.cur().err.is_some() {
            let u = self.cur().url.clone();
            self.navigate(&u);
            return;
        }
        if self.intro.is_some() && !matches!(c, Cmd::Quit | Cmd::Fullscreen | Cmd::Unfull) {
            return;
        }
        let n = self.tabs.len();
        match c {
            Cmd::NewTab => {
                let i = self.add_tab("madify://home", "");
                self.activate(i);
            }
            Cmd::Burn => {
                let i = self.add_tab("madify://home", "");
                self.tabs[i].burn = Some(self.fuse());
                self.activate(i);
            }
            Cmd::CloseTab => self.close(self.active, false),
            Cmd::Reopen => {
                if let Some((u, _)) = self.closed.pop() {
                    self.open_new(&u);
                }
            }
            Cmd::NextTab => self.activate((self.active + 1) % n),
            Cmd::PrevTab => self.activate((self.active + n - 1) % n),
            Cmd::TabN(8) => self.activate(n - 1),
            Cmd::TabN(i) => {
                if i < n {
                    self.activate(i);
                }
            }
            Cmd::FocusUrl => {
                if self.user_full {
                    self.user_full = false;
                    self.sync();
                }
                self.focus_url();
            }
            Cmd::Reload => {
                let t = self.cur();
                match (t.page, &t.view) {
                    (Page::Web, Some(v)) if t.loading => v.stop(),
                    (Page::Web, Some(v)) => v.reload(),
                    _ => self.entered_page(),
                }
            }
            Cmd::HardReload => {
                let t = self.cur();
                match (t.page, &t.view) {
                    (Page::Web, Some(v)) => v.hard_reload(),
                    _ => self.entered_page(),
                }
            }
            Cmd::Back => {
                let t = self.cur();
                if t.page == Page::Web {
                    match &t.view {
                        Some(v) if t.back => v.back(),
                        _ => {
                            t.page = Page::Home;
                            self.focus_content();
                        }
                    }
                } else if t.page != Page::Home {
                    t.page = Page::Home;
                    self.focus_content();
                }
            }
            Cmd::Forward => {
                let t = self.cur();
                if t.page != Page::Web && !t.url.is_empty() {
                    t.page = Page::Web;
                    self.entered_page();
                    self.focus_content();
                } else if let Some(v) = &t.view {
                    v.forward();
                }
            }
            Cmd::Translate => {
                let on = self.tabs[self.active].translated;
                self.handle(if on { Ev::TrRestore } else { Ev::TrPage });
            }
            Cmd::Media => {
                if self.cur().page == Page::Web && !self.cur().media.is_empty() {
                    self.modals.push(Modal::MediaMenu);
                } else {
                    if self.cur().page == Page::Web {
                        let url = self.cur().url.clone();
                        if let Some(vid) = crate::media::extract_youtube_id(&url) {
                            if self.cur().media_yt != vid {
                                self.probe_youtube_tab(self.active, &url);
                                return;
                            }
                        }
                    }
                    self.modals.push(Modal::Msg(tr("Tidak ada media yang terdeteksi di halaman ini.").into()));
                }
            }
            Cmd::Home => {
                self.cur().page = Page::Home;
                self.typed = false;
                self.focus_content();
            }
            Cmd::Star => {
                let (page, url, title) = {
                    let t = &self.tabs[self.active];
                    (t.page, t.url.clone(), t.label().to_string())
                };
                if page == Page::Web && !self.private {
                    match self.marks.iter().position(|m| m.url == url) {
                        Some(i) => {
                            self.marks.remove(i);
                        }
                        None => {
                            if let Some(bytes) = self.fav_bytes.get(host_of(&url)) {
                                let _ = std::fs::write(store::icon_file(&self.dir, host_of(&url)), bytes);
                            }
                            let id = self.alloc_mark_id();
                            self.marks.push(Bookmark { id, url, title, folder: String::new() });
                        }
                    }
                    self.save_marks();
                    self.load_icons();
                }
            }
            Cmd::History => self.open_page(Page::History),
            Cmd::Bookmarks => self.open_page(Page::Bookmarks),
            Cmd::Settings => self.open_page(Page::Settings),
            Cmd::Memory => self.open_page(Page::Memory),
            Cmd::Downloads => self.open_page(Page::Downloads),
            Cmd::Extensions => self.open_page(Page::Extensions),
            Cmd::SideTabs => {
                self.set.side_tabs = !self.set.side_tabs;
                self.save_settings();
            }
            Cmd::Pip | Cmd::Reader | Cmd::Print | Cmd::SavePage | Cmd::ViewSource | Cmd::ZoomIn | Cmd::ZoomOut | Cmd::ZoomReset | Cmd::Find | Cmd::Inspect => {
                let dark = self.dark;
                let t = self.cur();
                match (t.page, &t.view) {
                    (Page::Web, Some(v)) => match c {
                        Cmd::Pip => v.pip(t.id),
                        Cmd::Reader => v.reader(dark),
                        Cmd::Print => v.print(),
                        Cmd::SavePage => v.save_page(),
                        Cmd::ViewSource => v.view_source(),
                        Cmd::Find => v.find_toggle(),
                        Cmd::Inspect => v.toggle_inspector(),
                        _ => {
                            let old = v.zoom_now();
                            match c {
                                Cmd::ZoomIn => v.zoom(0.1),
                                Cmd::ZoomOut => v.zoom(-0.1),
                                _ => v.zoom(0.0),
                            }
                            let new_z = v.zoom_now();
                            if (new_z - old).abs() > 1e-6 {
                                engine::broadcast_tab_zoom(t.id, old, new_z);
                            }
                        }
                    },
                    _ => self.modals.push(Modal::Msg(tr("Buka halaman web dulu untuk memakai fitur ini.").into())),
                }
            }
            Cmd::Private => self.modals.push(Modal::Private),
            Cmd::ToggleBar => {
                self.set.bookmark_bar = !self.set.bookmark_bar;
                self.save_settings();
            }
            Cmd::Fullscreen => {
                if self.page_full {
                    return;
                }
                self.set_full(!self.user_full);
            }
            Cmd::Unfull => {
                let was_page = std::mem::take(&mut self.page_full);
                self.set_full(false);
                if was_page {
                    if let Some(v) = self.tabs.get(self.active).and_then(|t| t.view.as_ref()) {
                        v.exit_fullscreen();
                    }
                }
            }
            Cmd::Quit => self.quit(),
        }
    }

    /// Masuk atau keluar layar penuh. Fokus dipindah dari kotak alamat yang ikut tersembunyi,
    /// supaya F11 dan Esc tetap terbaca.
    fn set_full(&mut self, on: bool) {
        self.user_full = on;
        self.peek = false;
        self.sync();
        match (&self.tabs[self.active].view, self.tabs[self.active].page) {
            (Some(v), Page::Web) => v.focus(),
            _ => {
                let _ = unsafe { SetFocus(Some(self.hwnd)) };
            }
        }
    }

    /// Tidurkan sekarang semua tab yang boleh ditidurkan (dipakai saat window diperkecil).
    /// Aturannya sama dengan `can_sleep`: tab tersemat, bersuara, PiP, mengunduh, atau memuat tetap jalan.
    fn sleep_all_now(&mut self) {
        for t in self.tabs.iter_mut().filter(|t| t.can_sleep(&self.set.awake)) {
            if let Some(v) = &mut t.view {
                v.suspend();
                t.surface_released = true;
            }
        }
    }

    /// Penghemat memori: tidurkan tab yang tidak dilihat dan tidak bersuara.
    fn tick(&mut self) -> bool {
        dl::release_old();
        self.save_all();
        self.maybe_sync();
        let mut changed = self.burn_out();
        if !self.minimized || self.set.mem_limit > 0 {
            let before = self.mem_total();
            self.mem = engine::memory_report(self.env.as_ref());
            if !self.minimized {
                changed |= before != self.mem_total();
            }
        }
        // Lava berubah hanya bila bergeser jelas, supaya wallpaper tidak dilukis bolak-balik.
        let level = self.heat() * 4.0;
        if (level - self.lava as f32).abs() > 0.65 {
            self.lava = level.round() as i32;
        }
        let total = self.mem_total();
        if let Some((before, saved, at)) = &mut self.doused {
            if saved.is_none() && at.elapsed() > Duration::from_millis(2500) {
                *saved = Some(before.saturating_sub(total));
                changed = true;
            } else if at.elapsed() > Duration::from_secs(12) {
                self.doused = None;
                changed = true;
            }
        }
        let over = self.set.mem_limit > 0 && total > self.set.mem_limit;
        let sleep_secs = if over { self.set.sleep_secs.min(5) } else { self.set.sleep_secs };
        let (sleep, drop_after) = (Duration::from_secs(sleep_secs), Duration::from_secs(self.set.discard_min * 60));
        let quiet = crate::shell::idle_ms() >= 700;
        for t in self.tabs.iter_mut().filter(|t| t.tidy > 0 && !t.loading) {
            // Menunggu pengguna diam sejenak, karena pembersihan menjeda skrip halaman sekejap.
            if t.tidy > 1 || !quiet {
                t.tidy = (t.tidy - 1).max(1);
                continue;
            }
            t.tidy = 0;
            if let Some(v) = t.view.as_ref().filter(|v| !v.suspended) {
                v.tidy();
                t.tidied = Some(Instant::now());
            }
        }
        let lru_suspended = if over {
            self.tabs
                .iter()
                .enumerate()
                .filter(|&(i, t)| i != self.active && t.can_discard_under_pressure(&self.set.awake))
                .min_by_key(|(_, t)| t.seen)
                .map(|(i, _)| i)
        } else {
            None
        };
        let mut discarded = false;
        for (i, t) in self.tabs.iter_mut().enumerate() {
            if i != self.active && !t.shown && !t.surface_released {
                let hidden_idle = t.hidden_at.map_or_else(|| t.seen.elapsed(), |h| h.elapsed());
                if hidden_idle >= Self::SURFACE_RELEASE_IDLE {
                    if let Some(v) = t.view.as_ref() {
                        v.release_surface();
                        t.surface_released = true;
                    }
                }
            }
            if t.shown || t.pinned || t.audio || t.pip || t.downloads > 0 || t.loading || store::on_site(&self.set.awake, &t.url) {
                t.seen = Instant::now();
                continue;
            }
            let idle = t.seen.elapsed();
            let Some(v) = &mut t.view else { continue };
            if !v.suspended && idle >= sleep {
                v.suspend();
                t.surface_released = true;
                changed = true;
            }
            if self.set.discard_min > 0 && idle >= drop_after && i != self.active {
                t.view = None;
                t.back = false;
                t.fwd = false;
                t.hidden_at = None;
                t.surface_released = false;
                discarded = true;
                changed = true;
            }
        }
        if over && !discarded {
            if let Some(idx) = lru_suspended {
                let t = &mut self.tabs[idx];
                if t.view.as_ref().is_some_and(|v| v.suspended) {
                    t.view = None;
                    t.back = false;
                    t.fwd = false;
                    t.hidden_at = None;
                    t.surface_released = false;
                    discarded = true;
                    changed = true;
                }
            }
        }
        if discarded {
            self.trim_gpu_caches(true);
            self.trim_process_working_set();
        } else if over {
            self.trim_gpu_caches(false);
        }
        if self.intro.is_none() && self.tabs[self.active].page != Page::Home || self.minimized {
            self.wall = None; // bitmap wallpaper hanya disimpan selama home page dipakai
        }
        if self.intro.is_none() && self.tabs[self.active].page != Page::Settings || self.minimized {
            self.thumbs.clear();
            self.own_thumb = None;
        }
        let m = unsafe { GetLocalTime() }.wMinute;
        if m != std::mem::replace(&mut self.minute, m) && self.tabs[self.active].page == Page::Home {
            changed = true;
        }
        changed
    }

    /// Tutup Tab Bara yang waktunya habis. Tab yang sedang mengunduh menunggu unduhannya selesai.
    fn burn_out(&mut self) -> bool {
        while let Some(i) = self.tabs.iter().position(|t| t.downloads == 0 && t.burn.is_some_and(|b| b <= Instant::now())) {
            if self.tabs.len() == 1 {
                self.add_tab("madify://home", "");
            }
            self.close(i, true);
        }
        self.tabs.iter().any(|t| t.burn.is_some()) && !self.minimized
    }

    /// Kursor sedang di atas bar tab samping.
    fn over_side(&self) -> bool {
        let mut p = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut p);
            let _ = ScreenToClient(self.hwnd, &mut p);
        }
        p.x >= 0 && p.x < self.content.left && p.y >= self.content.top
    }

    /// Ambil bookmark dari sebuah berkas, dan riwayatnya bila berkas itu milik profil browser lain.
    fn import(&mut self, file: &std::path::Path) {
        let (file, tmp) = (file.to_path_buf(), self.dir.join("impor-sementara"));
        self.ext_job(move || {
            let marks = std::fs::read(&file).ok().and_then(|b| crate::shell::read(&b));
            let own = file.file_name().is_some_and(|n| n == "Bookmarks");
            let visits = if own { crate::shell::history(&file.with_file_name("History"), &tmp) } else { vec![] };
            Some(crate::crx::Msg::Imported(marks, visits))
        });
    }

    pub(super) fn imported(&mut self, marks: Option<Vec<Bookmark>>, visits: Vec<Visit>) {
        if marks.is_none() && visits.is_empty() {
            self.modals.push(Modal::Msg(tr("Bookmark itu tidak bisa dibaca.").into()));
            return;
        }
        let mut have: std::collections::HashSet<String> = self.marks.iter().map(|m| m.url.clone()).collect();
        let before = self.marks.len();
        for mut b in marks.into_iter().flatten() {
            if have.insert(b.url.clone()) {
                b.id = self.alloc_mark_id();
                self.marks.push(b);
            }
        }
        self.save_marks();
        self.load_icons();
        let marks = self.marks.len() - before;
        let mut msg = trf("{} bookmark ditambahkan. Yang sudah ada tidak digandakan.", &[&marks]);
        if !visits.is_empty() && !self.private {
            let n = self.history.len();
            self.history = sync::merge_history(visits, &self.history);
            self.history_dirty = true;
            self.sync_ext_history();
            msg = trf("{} bookmark dan {} riwayat ditambahkan. Yang sudah ada tidak digandakan.", &[&marks, &self.history.len().saturating_sub(n)]);
        }
        self.modals.push(Modal::Msg(msg));
    }

    fn use_image(&mut self, src: PathBuf) {
        if Image::from_file(&src).is_none() {
            self.modals.push(Modal::Msg(tr("Gambar itu tidak bisa dibaca. Pakai berkas JPG, PNG, atau BMP.").into()));
            return;
        }
        if self.private {
            let path = if src.is_absolute() {
                src
            } else {
                std::env::current_dir().map(|d| d.join(&src)).unwrap_or(src)
            };
            self.set.wallpaper = format!("file:{}", path.to_string_lossy());
            self.wall = None;
            self.own_thumb = None;
            return;
        }
        // Disalin supaya wallpaper tetap ada walau gambar aslinya dipindah.
        let ext = src.extension().and_then(|e| e.to_str()).unwrap_or("jpg").to_ascii_lowercase();
        let name = format!("wallpaper-{}.{ext}", now());
        match std::fs::copy(&src, self.dir.join(&name)) {
            Ok(_) => {
                let old = self.set.wallpaper.strip_prefix("file:").map(|n| self.dir.join(n));
                self.set.wallpaper = format!("file:{name}");
                self.wall = None;
                self.save_settings();
                if let Some(old) = old {
                    let _ = std::fs::remove_file(old);
                }
            }
            Err(e) => {
                let _ = std::fs::remove_file(self.dir.join(&name));
                self.modals.push(Modal::Msg(format!("{}\n\n{e}", tr("Wallpaper gagal disimpan."))));
            }
        }
    }

    // ---- tata letak ----

    /// Samakan jendela anak (kotak alamat, halaman web) dengan state.
    fn sync(&mut self) {
        self.apply_fullscreen();
        FULL.set(self.user_full || self.page_full);
        let mut r = RECT::default();
        let _ = unsafe { GetClientRect(self.hwnd, &mut r) };
        let top = self.chrome_h();
        let side = self.side_w(r.right);
        // Tab samping yang melebar menggeser halaman, bukan menyempitkannya: isinya tidak disusun ulang.
        let wide = self.set.side_slim && self.side_open && side > 0;
        let left = if wide { self.s(224) } else { side };
        let content = rect(left, top, r.right - side, (r.bottom - top).max(0));
        let resized = content != self.content && !self.minimized;
        if resized {
            self.content = content;
        }
        let (active, min, intro) = (self.active, self.minimized, self.intro.is_some());
        for (i, t) in self.tabs.iter_mut().enumerate() {
            let on = i == active && t.page == Page::Web && !min && !intro && t.err.is_none();
            let Some(v) = &mut t.view else { continue };
            if on && (resized || !t.shown) {
                v.bounds(self.content);
            }
            if on != t.shown {
                v.show(on);
                t.shown = on;
                t.seen = Instant::now();
                if on {
                    t.hidden_at = None;
                    t.surface_released = false;
                } else {
                    t.hidden_at = Some(Instant::now());
                }
            } else if !on && t.hidden_at.is_none() {
                t.hidden_at = Some(Instant::now());
            }
        }
        let o = self.omni_rect(r.right);
        let h = self.s(19);
        let reserve = self.s(34) + self.omni_icons();
        let (x, w) = (o.left + self.s(34), o.right - o.left - reserve - self.offer_w);
        unsafe {
            let _ = SetWindowPos(self.edit, None, x, o.top + (o.bottom - o.top - h) / 2, w.max(0), h, SWP_NOZORDER | SWP_NOACTIVATE);
            let want = !self.bar_hidden();
            if IsWindowVisible(self.edit).as_bool() != want && !min {
                let _ = ShowWindow(self.edit, if want { SW_SHOWNA } else { SW_HIDE });
            }
        }
        let t = &self.tabs[active];
        let now = (t.id, t.address().to_string());
        if now != self.shown_url && !(self.typed && now.0 == self.shown_url.0) {
            self.set_edit(&now.1);
            self.shown_url = now;
        }
        let title = format!("{} - Madify{}", self.tabs[active].label(), if self.private { " (Privat)" } else { "" });
        unsafe {
            let mut buf = [0u16; 512];
            let n = GetWindowTextW(self.hwnd, &mut buf) as usize;
            let new: Vec<u16> = title.encode_utf16().take(500).collect();
            if buf[..n] != new[..] {
                let _ = SetWindowTextW(self.hwnd, &HSTRING::from_wide(&new));
            }
        }
    }

    fn apply_fullscreen(&mut self) {
        unsafe {
            if self.full() && self.windowed.is_none() {
                let style = GetWindowLongPtrW(self.hwnd, GWL_STYLE);
                let mut wp = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
                let _ = GetWindowPlacement(self.hwnd, &mut wp);
                self.windowed = Some((style, wp));
                let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
                let _ = GetMonitorInfoW(MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST), &mut mi);
                SetWindowLongPtrW(self.hwnd, GWL_STYLE, style & !(WS_OVERLAPPEDWINDOW.0 as isize));
                let m = mi.rcMonitor;
                let _ = SetWindowPos(self.hwnd, None, m.left, m.top, m.right - m.left, m.bottom - m.top, SWP_NOZORDER | SWP_FRAMECHANGED);
            } else if !self.full() {
                if let Some((style, wp)) = self.windowed.take() {
                    SetWindowLongPtrW(self.hwnd, GWL_STYLE, style);
                    let _ = SetWindowPlacement(self.hwnd, &wp);
                    let _ = SetWindowPos(self.hwnd, None, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED);
                }
            }
        }
    }

    fn edit_text(&self) -> String {
        unsafe {
            let n = GetWindowTextLengthW(self.edit).max(0) as usize;
            let mut b = vec![0u16; n + 1];
            let n = GetWindowTextW(self.edit, &mut b) as usize;
            String::from_utf16_lossy(&b[..n])
        }
    }

    fn set_edit(&self, s: &str) {
        SETTING_TEXT.set(true);
        let _ = unsafe { SetWindowTextW(self.edit, &HSTRING::from(s)) };
        SETTING_TEXT.set(false);
    }

    fn show_suggest(&mut self) {
        if self.sugg.is_empty() {
            self.hide_suggest();
            return;
        }
        let mut r = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut r);
            let o = self.omni_rect(r.right);
            let mut p = POINT { x: o.left, y: o.bottom + self.s(2) };
            let _ = ClientToScreen(self.hwnd, &mut p);
            let h = self.s(40) * self.sugg.len() as i32;
            let _ = SetWindowPos(self.popup, Some(HWND_TOP), p.x, p.y, o.right - o.left, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
            let _ = InvalidateRect(Some(self.popup), None, false);
        }
    }

    fn hide_suggest(&mut self) {
        self.sugg.clear();
        self.sugg_sel = -1;
        let _ = unsafe { ShowWindow(self.popup, SW_HIDE) };
    }

    // ---- tetikus ----

    fn find(&self, x: i32, y: i32) -> Option<Hit> {
        self.hits.iter().rev().find(|(r, _)| hit(r, x, y)).map(|h| h.1)
    }

    fn mouse_down(&mut self, x: i32, y: i32, button: u8) {
        let h = self.find(x, y);
        match (button, h) {
            (0, Some(Hit::Tab(id))) => {
                if let Some(i) = self.index(id) {
                    if i != self.active {
                        self.activate(i);
                    }
                }
            }
            (0, Some(Hit::Omni)) => self.focus_url(),
            (0, _) => {
                if self.cur().page != Page::Web {
                    let _ = unsafe { SetFocus(Some(self.hwnd)) };
                }
            }
            (1, Some(Hit::Tab(id) | Hit::TabClose(id) | Hit::TabAudio(id))) => {
                if let Some(i) = self.index(id) {
                    self.close(i, false);
                }
            }
            (1, Some(Hit::Mark(i))) => {
                let u = self.marks[i].url.clone();
                self.open_new(&u);
            }
            (2, Some(Hit::Tab(id) | Hit::TabClose(id) | Hit::TabAudio(id))) => {
                let m = self.index(id).is_some_and(|i| self.tabs[i].muted);
                self.modals.push(Modal::TabMenu(id, m));
            }
            (2, Some(Hit::Mark(i))) => self.modals.push(Modal::MarkMenu(i)),
            (2, Some(Hit::Folder(i))) => self.modals.push(Modal::FolderMenu(i)),
            (2, Some(Hit::Row(i) | Hit::RowDel(i))) if self.cur().page == Page::Bookmarks => match self.mark_rows().get(i) {
                Some(Entry::Mark(i)) => self.modals.push(Modal::MarkMenu(*i)),
                Some(Entry::Folder(i, _)) => self.modals.push(Modal::FolderMenu(*i)),
                _ => {}
            },
            (2, Some(Hit::Row(i) | Hit::RowDel(i))) => self.modals.push(Modal::RowMenu(i)),
            (2, Some(Hit::Ext(i, ext::OPEN))) => self.modals.push(Modal::ExtOne(i)),
            (2, Some(Hit::Back | Hit::Forward | Hit::Reload | Hit::Home | Hit::Star | Hit::Translate | Hit::Media | Hit::Menu | Hit::Meter | Hit::Tool(_) | Hit::Ext(0, ext::PUZZLE))) => self.modals.push(Modal::ToolMenu),
            (2, None) if (self.tool_y()..self.base_h()).contains(&y) && !self.bar_hidden() => self.modals.push(Modal::ToolMenu),
            (2, None) if y >= self.content.top && self.cur().page == Page::Home => self.modals.push(Modal::HomeMenu),
            _ => {}
        }
        if button == 0 {
            self.pressed = h;
        }
    }

    fn mouse_up(&mut self, x: i32, y: i32) {
        let p = self.pressed.take();
        let h = self.find(x, y);
        if p != h {
            return;
        }
        let Some(h) = h else { return };
        match h {
            Hit::Tab(_) | Hit::Omni => {}
            Hit::TabClose(id) => {
                if let Some(i) = self.index(id) {
                    self.close(i, false);
                }
            }
            Hit::TabAudio(id) => self.handle(Ev::Mute(id)),
            Hit::NewTab => self.command(Cmd::NewTab),
            Hit::Back => self.command(Cmd::Back),
            Hit::Forward => self.command(Cmd::Forward),
            Hit::Reload => self.command(Cmd::Reload),
            Hit::Home => self.command(Cmd::Home),
            Hit::Star => self.command(Cmd::Star),
            Hit::Tool(i) => self.command(match i as usize {
                ui::HISTORY => Cmd::History,
                ui::MARKS => Cmd::Bookmarks,
                _ => Cmd::Downloads,
            }),
            Hit::Translate => self.modals.push(Modal::TranslateMenu),
            Hit::Media => self.modals.push(Modal::MediaMenu),
            Hit::Menu => self.modals.push(Modal::MainMenu),
            Hit::Wall => self.modals.push(Modal::WallMenu),
            Hit::ClearHistory => self.modals.push(Modal::ConfirmClearHistory),
            Hit::AddMark => self.open_add_mark(),
            Hit::Group(g) => self.handle(Ev::Collapse(g)),
            Hit::Close => self.command(Cmd::Quit),
            Hit::Max if self.full() => {
                let was_page = std::mem::take(&mut self.page_full);
                self.set_full(false);
                if was_page {
                    if let Some(v) = self.tabs.get(self.active).and_then(|t| t.view.as_ref()) {
                        v.exit_fullscreen();
                    }
                }
            }
            Hit::Max | Hit::Min => unsafe {
                let how = match h {
                    Hit::Min => SW_MINIMIZE,
                    _ if IsZoomed(self.hwnd).as_bool() => SW_RESTORE,
                    _ => SW_MAXIMIZE,
                };
                let _ = ShowWindow(self.hwnd, how);
            },
            Hit::Meter => self.modals.push(Modal::Meter),
            Hit::Burn => self.command(Cmd::Burn),
            Hit::Shield => self.handle(Ev::Section(3)),
            Hit::Nav(i) => {
                self.section = i;
                self.scroll = 0;
            }
            Hit::Set(key, v) => self.set_option(key, v),
            Hit::Downloads => self.open_page(Page::Downloads),
            Hit::Upgrade => self.upgrade(),
            Hit::NoNews => self.news = None,
            Hit::PickDns => self.handle(Ev::Section(7)),
            Hit::Dl(i, what) => self.dl_act(i, what),
            Hit::Ext(i, what) => self.ext_act(i, what),
            Hit::Intro(how) => self.intro_go(how),
            Hit::Login => self.login(),
            Hit::Logout => {
                self.login = None;
                self.logout();
            }
            Hit::Mark(i) => {
                if let Some(b) = self.marks.get(i) {
                    let u = b.url.clone();
                    self.navigate(&u);
                }
            }
            Hit::Folder(i) => self.modals.push(Modal::FolderList(i)),
            Hit::MoreMarks(n) => self.modals.push(Modal::MoreMarks(n)),
            Hit::Row(i) => self.row_click(i),
            Hit::RowDel(i) => match self.cur().page {
                Page::History => {
                    let n = self.history.len();
                    if i < n {
                        self.history.remove(n - 1 - i);
                        self.history_dirty = true;
                        self.sync_ext_history();
                    }
                }
                Page::Bookmarks => match self.mark_rows().get(i) {
                    Some(Entry::Mark(i)) => self.handle(Ev::DelBookmark(*i)),
                    Some(Entry::Folder(i, _)) => self.handle(Ev::FolderAsk(self.marks[*i].folder.clone())),
                    _ => {}
                },
                _ => {}
            },
        }
    }

    fn mouse_move(&mut self, x: i32, y: i32, left: bool) -> bool {
        if let (true, Some(Hit::Tab(id))) = (left, self.pressed) {
            let at = if self.set.side_tabs { (y - self.content.top - self.s(46) + self.side_scroll).max(0) / self.s(37) } else { (x - self.s(10)) / self.tab_w.max(1) };
            let to = at.clamp(0, self.tabs.len() as i32 - 1) as usize;
            if let Some(from) = self.index(id).filter(|f| *f != to) {
                let t = self.tabs.remove(from);
                self.tabs.insert(to, t);
                self.active = to;
                return true;
            }
        }
        self.side_hover(x >= 0 && x < self.content.left && y >= self.content.top);
        let h = self.find(x, y);
        let changed = h != self.hover;
        self.hover = h;
        changed
    }

    // ---- halaman daftar ----

    /// Folder yang sedang dibuka, atau kosong bila isinya sudah habis.
    pub(super) fn open_dir(&self) -> &str {
        if self.marks.iter().any(|m| m.folder == self.mark_dir) { &self.mark_dir } else { "" }
    }

    pub(super) fn mark_rows(&self) -> Vec<Entry> {
        entries(&self.marks, self.open_dir())
    }

    fn row_count(&self) -> usize {
        match self.tabs[self.active].page {
            Page::History => self.history.len(),
            Page::Bookmarks => self.mark_rows().len(),
            Page::Memory => self.mem.len(),
            _ => 0,
        }
    }

    /// Judul, keterangan, teks kanan, bisa dihapus.
    fn row(&self, i: usize) -> (String, String, String, bool) {
        match self.tabs[self.active].page {
            Page::History => {
                let v = &self.history[self.history.len() - 1 - i];
                (v.title.clone(), v.url.clone(), when(v.time), true)
            }
            Page::Bookmarks => match self.mark_rows()[i] {
                Entry::Up => (tr("Semua bookmark").into(), String::new(), String::new(), false),
                Entry::Folder(i, n) => (self.marks[i].folder.clone(), String::new(), trf("{} bookmark", &[&n]), true),
                Entry::Mark(i) => (self.marks[i].title.clone(), self.marks[i].url.clone(), String::new(), true),
            },
            _ => (tr(&self.mem[i].0).to_string(), String::new(), format!("{:.1} MB", self.mem[i].1 as f64 / 1048576.0), false),
        }
    }

    fn row_click(&mut self, i: usize) {
        match self.cur().page {
            Page::History => {
                if i < self.history.len() {
                    let u = self.history[self.history.len() - 1 - i].url.clone();
                    self.open_new(&u);
                }
            }
            Page::Bookmarks => {
                match self.mark_rows().get(i) {
                    Some(Entry::Mark(i)) => {
                        let u = self.marks[*i].url.clone();
                        self.open_new(&u);
                    }
                    Some(Entry::Folder(i, _)) => self.handle(Ev::MarkDir(self.marks[*i].folder.clone())),
                    Some(Entry::Up) => self.handle(Ev::MarkDir(String::new())),
                    None => {}
                }
            }
            Page::Memory => self.entered_page(),
            _ => {}
        }
    }
}

/// Tanggal menurut bahasa yang dipilih. `short` memakai pola ringkas.
fn date(t: &SYSTEMTIME, short: bool) -> String {
    use windows::Win32::Globalization::{GetDateFormatEx, DATE_LONGDATE, ENUM_DATE_FORMATS_FLAGS};
    let mut b = [0u16; 128];
    let loc = HSTRING::from(lang::code());
    let n = unsafe {
        if short {
            GetDateFormatEx(&loc, ENUM_DATE_FORMATS_FLAGS(0), Some(t), w!("d MMM"), Some(&mut b), None)
        } else {
            GetDateFormatEx(&loc, DATE_LONGDATE, Some(t), None, Some(&mut b), None)
        }
    };
    String::from_utf16_lossy(&b[..(n - 1).max(0) as usize])
}

/// Teks sebuah kontrol jendela.
fn win_text(h: HWND) -> String {
    let mut buf = [0u16; 2048];
    let n = unsafe { GetWindowTextW(h, &mut buf) } as usize;
    String::from_utf16_lossy(&buf[..n])
}

fn when(unix: u64) -> String {
    let ticks = (unix + 11_644_473_600) * 10_000_000;
    let ft = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    let (mut utc, mut loc) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    unsafe {
        let _ = FileTimeToSystemTime(&ft, &mut utc);
        let _ = SystemTimeToTzSpecificLocalTime(None, &utc, &mut loc);
    }
    format!("{} {:02}:{:02}", date(&loc, true), loc.wHour, loc.wMinute)
}

/// Hanya yang butuh dialog Windows atau menutup jendela; sisanya digambar sendiri di `ui`.
fn run_modal(m: Modal) {
    match m {
        Modal::PickImage => {
            if let Some(p) = crate::pick_image(MAIN.get()) {
                dispatch(Ev::PickedImage(p));
            }
        }
        Modal::ImportFile => {
            if let Some(p) = crate::pick_marks(MAIN.get()) {
                dispatch(Ev::Import(p));
            }
        }
        Modal::ExportMarks => {
            if let Some(p) = crate::save_marks_as(MAIN.get()) {
                dispatch(Ev::ExportMarks(p));
            }
        }
        Modal::LoadCrx => {
            if let Some(p) = crate::pick_crx(MAIN.get()) {
                dispatch(Ev::CrxPicked(p));
            }
        }
        Modal::LoadFolder => {
            match crate::pick_folder(MAIN.get()) {
                Ok(Some(p)) => dispatch(Ev::FolderPicked(p)),
                Ok(None) => {}
                Err(e) => run_modal(Modal::Msg(format!("{}\n\n{e}", tr("Ekstensi tidak bisa dipasang.")))),
            }
        }
        Modal::Msg(t) => unsafe {
            MessageBoxW(Some(MAIN.get()), &HSTRING::from(t), w!("Madify"), MB_OK | MB_ICONINFORMATION);
        },
        Modal::ExtPermissions { ext_id, ext_name, permissions, origins, reply_id } => {
            let granted = prompt_ext_permissions(MAIN.get(), &ext_name, &ext_id, &permissions, &origins);
            let alive = APP.with(|a| a.try_borrow().map_or(true, |g| g.is_some()));
            if alive {
                QUEUE.with_borrow_mut(|q| {
                    q.push_front(Ev::ExtPermissionsDecision {
                        ext_id,
                        permissions,
                        origins,
                        reply_id,
                        granted,
                    });
                });
            } else if reply_id != 0 {
                engine::resolve_host_rpc_reply(reply_id, Ok(serde_json::json!(false)));
            }
        }
        Modal::Private => {
            let r = std::env::current_exe().and_then(|e| {
                // Jendela privat memakai pengaturan profil yang membukanya.
                let profile = APP.with(|a| a.borrow().as_ref().map(|a| a.current_profile())).unwrap_or_default();
                std::process::Command::new(e).arg("--private").arg(format!("--profile={profile}")).spawn()
            });
            if let Err(e) = r {
                run_modal(Modal::Msg(format!("{}\n\n{e}", tr("Jendela privat gagal dibuka."))));
            }
        }
        Modal::Destroy => {
            let _ = unsafe { DestroyWindow(MAIN.get()) };
        }
        _ => {}
    }
}

fn describe_ext_permission(perm: &str) -> &str {
    match perm {
        "tabs" => "Read your open tabs",
        "activeTab" => "Access the current tab when you use the extension",
        "bookmarks" => "Read and change your bookmarks",
        "history" => "Read and change your browsing history",
        "downloads" => "Manage your downloads",
        "cookies" => "Read and change site cookies",
        "clipboardRead" => "Read data you copy and paste",
        "clipboardWrite" => "Modify data you copy and paste",
        "notifications" => "Display notifications",
        "webNavigation" => "Monitor your browsing activity",
        "scripting" => "Run scripts on pages you visit",
        "webRequest" | "declarativeNetRequest" => "Inspect or modify network requests",
        "tabCapture" => "Capture audio or video from the current tab",
        "management" => "Manage your extensions",
        "browsingData" => "Clear your browsing data",
        "sessions" => "Access recently closed tabs",
        "topSites" => "Read a list of your most frequently visited sites",
        "nativeMessaging" => "Communicate with cooperating native applications",
        "proxy" => "Control your proxy settings",
        "debugger" => "Access and debug open pages",
        "userScripts" => "Run custom scripts you add",
        "privacy" => "Change your privacy settings",
        "storage" => "Store extension data",
        "contextMenus" => "Add items to the right-click menu",
        "alarms" => "Schedule background tasks",
        "offscreen" => "Run background helper pages",
        other => other,
    }
}

fn format_ext_permissions_prompt(
    ext_name: &str,
    ext_id: &str,
    permissions: &[String],
    origins: &[String],
) -> String {
    let name = if ext_name.trim().is_empty() { ext_id } else { ext_name.trim() };
    let mut lines: Vec<String> = Vec::new();
    let mut push_unique = |line: String| {
        if !line.is_empty() && !lines.iter().any(|existing| existing == &line) {
            lines.push(line);
        }
    };

    let covers_all = origins.iter().any(|o| {
        o == "<all_urls>"
            || o.split_once("://").is_some_and(|(_, rest)| rest == "*" || rest.starts_with("*/"))
    });
    if covers_all {
        push_unique("Read and change data on all websites you visit".to_string());
    } else {
        let mut sites: Vec<String> = Vec::new();
        for origin in origins {
            let site = origin
                .split_once("://")
                .and_then(|(_, rest)| rest.split('/').next())
                .map(|host| host.trim_start_matches("*."))
                .filter(|host| !host.is_empty())
                .unwrap_or(origin.as_str())
                .to_string();
            if !sites.iter().any(|s| s == &site) {
                sites.push(site);
            }
        }
        const MAX_SITES: usize = 8;
        for site in sites.iter().take(MAX_SITES) {
            push_unique(format!("Read and change data on {site}"));
        }
        if sites.len() > MAX_SITES {
            push_unique(format!("And {} more websites", sites.len() - MAX_SITES));
        }
    }

    for perm in permissions {
        let trimmed = perm.trim();
        if !trimmed.is_empty() {
            push_unique(describe_ext_permission(trimmed).to_string());
        }
    }

    if lines.is_empty() {
        return format!("Allow extension '{name}' to access additional permissions?");
    }
    let bullets = lines
        .into_iter()
        .map(|line| format!("\u{2022} {line}"))
        .collect::<Vec<_>>()
        .join("\n");
    format!("Allow extension '{name}' to access the following?\n\n{bullets}")
}

unsafe extern "system" fn ext_perm_cbt_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let hook = PERM_CBT_HOOK.get();
    let next = (!hook.is_invalid()).then_some(hook);
    if code == HCBT_ACTIVATE as i32 {
        let dlg = HWND(wparam.0 as *mut _);
        let mut cls = [0u16; 16];
        let n = GetClassNameW(dlg, &mut cls);
        if n > 0 && &cls[..n as usize] == w!("#32770").as_wide() {
            let _ = SetDlgItemTextW(dlg, IDOK.0, w!("Allow"));
            let _ = SetDlgItemTextW(dlg, IDCANCEL.0, w!("Deny"));
            let res = CallNextHookEx(next, code, wparam, lparam);
            PERM_CBT_HOOK.set(HHOOK(std::ptr::null_mut()));
            if !hook.is_invalid() {
                let _ = UnhookWindowsHookEx(hook);
            }
            return res;
        }
    }
    CallNextHookEx(next, code, wparam, lparam)
}

fn prompt_ext_permissions(
    owner: HWND,
    ext_name: &str,
    ext_id: &str,
    permissions: &[String],
    origins: &[String],
) -> bool {
    unsafe {
        if !IsWindow(Some(owner)).as_bool() {
            return false;
        }
        let body = format_ext_permissions_prompt(ext_name, ext_id, permissions, origins);
        let tid = windows::Win32::System::Threading::GetCurrentThreadId();
        if let Ok(h) = SetWindowsHookExW(WH_CBT, Some(ext_perm_cbt_proc), None, tid) {
            PERM_CBT_HOOK.set(h);
        }
        let res = MessageBoxW(
            Some(owner),
            &HSTRING::from(body),
            w!("Permission Request"),
            MB_OKCANCEL | MB_ICONQUESTION | MB_DEFBUTTON2 | MB_SETFOREGROUND,
        );
        let leftover = PERM_CBT_HOOK.replace(HHOOK(std::ptr::null_mut()));
        if !leftover.is_invalid() {
            let _ = UnhookWindowsHookEx(leftover);
        }
        res == IDOK
    }
}

fn blob_filename(suggested: Option<&str>, mime: &str) -> Option<String> {
    if let Some(s) = suggested.filter(|s| !s.is_empty()) {
        return Some(s.to_string());
    }
    let m = mime.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    let ext = match m.as_str() {
        "text/plain" => "txt",
        "text/html" => "html",
        "text/css" => "css",
        "text/csv" => "csv",
        "application/json" => "json",
        "application/javascript" | "text/javascript" => "js",
        "application/pdf" => "pdf",
        "application/zip" => "zip",
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/svg+xml" => "svg",
        "audio/mpeg" => "mp3",
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        _ => return None,
    };
    Some(format!("download.{ext}"))
}

/// Dipanggil sesudah jendela utama tertutup.
pub fn release_downloads() {
    dl::release_after_engine();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pintasan() {
        assert_eq!(map_key(VK_T.0, true, false, false), Some(Cmd::NewTab));
        assert_eq!(map_key(VK_T.0, true, true, false), Some(Cmd::Reopen));
        assert_eq!(map_key(VK_E.0, true, true, false), Some(Cmd::Burn));
        assert_eq!(map_key(VK_P.0, false, false, true), Some(Cmd::Pip));
        assert_eq!(map_key(VK_T.0, false, false, true), Some(Cmd::Translate));
        assert_eq!(map_key(VK_F.0, true, false, false), Some(Cmd::Find));
        assert_eq!(map_key(VK_P.0, true, false, false), Some(Cmd::Print));
        assert_eq!(map_key(VK_S.0, true, false, false), Some(Cmd::SavePage));
        assert_eq!(map_key(VK_U.0, true, false, false), Some(Cmd::ViewSource));
        assert_eq!(map_key(VK_R.0, true, true, false), Some(Cmd::HardReload));
        assert_eq!(map_key(VK_F5.0, true, false, false), Some(Cmd::HardReload));
        assert_eq!(map_key(VK_OEM_PLUS.0, true, false, false), Some(Cmd::ZoomIn));
        assert_eq!(map_key(VK_ADD.0, true, false, false), Some(Cmd::ZoomIn));
        assert_eq!(map_key(VK_OEM_MINUS.0, true, false, false), Some(Cmd::ZoomOut));
        assert_eq!(map_key(VK_SUBTRACT.0, true, false, false), Some(Cmd::ZoomOut));
        assert_eq!(map_key(VK_0.0, true, false, false), Some(Cmd::ZoomReset));
        assert_eq!(map_key(VK_NUMPAD0.0, true, false, false), Some(Cmd::ZoomReset));
        assert_eq!(map_key(0x39, true, false, false), Some(Cmd::TabN(8)));
        assert_eq!(map_key(VK_T.0, false, false, false), None);
        // AltGr (Ctrl+Alt) dipakai untuk mengetik, bukan pintasan.
        assert_eq!(map_key(VK_D.0, true, false, true), None);
    }

    #[test]
    fn halaman_internal() {
        assert!(Page::from_url("madify://HISTORY/") == Page::History);
        assert!(Page::from_url("madify://pengaturan") == Page::Settings);
        assert!(Page::from_url("madify://ngawur") == Page::Home);
        assert_eq!(cr(0x112233).0, 0x332211);
    }

    #[test]
    fn ext_permissions_prompt_format() {
        let msg = format_ext_permissions_prompt(
            "Reader",
            "ext_1",
            &["tabs".into(), "customPerm".into()],
            &["https://*.example.com/*".into()],
        );
        assert!(msg.contains("Reader"));
        assert!(msg.contains("example.com"));
        assert!(msg.contains("Read your open tabs"));
        assert!(msg.contains("customPerm"));

        let fallback = format_ext_permissions_prompt("", "ext_fallback", &[], &["<all_urls>".into()]);
        assert!(fallback.contains("ext_fallback"));
        assert!(fallback.contains("all websites"));

        let empty = format_ext_permissions_prompt("Helper", "ext_2", &[], &[]);
        assert!(empty.contains("Helper"));
    }
}
