use crate::app::{main_hwnd_raw, WM_ENGINE};
use crate::web::display_list::{argb_from_rgb, DisplayList};
use crate::web::dom::NodeId;
use crate::web::ext_runtime::TabSnap;
use crate::web::gpu::{self, GpuSurface};
use crate::web::net::CookieJar;
use crate::web::os_media::{MediaPlayer, MseAppendMode, MseEndError, MseEvent};
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{COLORREF, E_FAIL, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    DeleteDC, GetDeviceCaps, InvalidateRect, ScreenToClient, SetBrushOrgEx, SetDIBitsToDevice,
    SetStretchBltMode, StretchDIBits, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
    HALFTONE, HDC, HORZRES, SRCCOPY, VERTRES,
};
use windows::Win32::UI::Controls::Dialogs::{
    ChooseColorW, GetOpenFileNameW, GetSaveFileNameW, PrintDlgW, CC_FULLOPEN, CC_RGBINIT,
    CHOOSECOLORW, OFN_ALLOWMULTISELECT, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR,
    OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OPENFILENAMEW, PD_NOSELECTION, PD_NOPAGENUMS,
    PD_RETURNDC, PD_USEDEVMODECOPIESANDCOLLATE, PRINTDLGW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetFocus, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, GetClientRect, GetCursorPos, IsWindowVisible,
    LoadCursorW, PostMessageW, SetCursor, TrackPopupMenu, IDC_ARROW, IDC_HAND, IDC_IBEAM, IDC_NO,
    MF_CHECKED, MF_GRAYED, MF_SEPARATOR, MF_STRING, TPM_LEFTALIGN, TPM_NONOTIFY, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, TPM_TOPALIGN,
};

const MAX_PICKED_FILE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_UI_DRAIN_PASSES: usize = 8;

#[repr(C)]
struct DocInfoW {
    cb_size: i32,
    doc_name: *const u16,
    output: *const u16,
    datatype: *const u16,
    fw_type: u32,
}

#[link(name = "gdi32")]
extern "system" {
    fn StartDocW(hdc: HDC, lpdi: *const DocInfoW) -> i32;
    fn StartPage(hdc: HDC) -> i32;
    fn EndPage(hdc: HDC) -> i32;
    fn EndDoc(hdc: HDC) -> i32;
}

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum CursorKind {
    #[default]
    Arrow,
    Hand,
    IBeam,
    NotAllowed,
}

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct InputMods {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub meta: bool,
}

#[allow(dead_code)]
pub fn snapshot_mods() -> InputMods {
    unsafe {
        InputMods {
            ctrl: GetKeyState(VK_CONTROL.0 as i32) < 0,
            shift: GetKeyState(VK_SHIFT.0 as i32) < 0,
            alt: GetKeyState(VK_MENU.0 as i32) < 0,
            meta: GetKeyState(VK_LWIN.0 as i32) < 0 || GetKeyState(VK_RWIN.0 as i32) < 0,
        }
    }
}

#[allow(dead_code)]
pub fn apply_cursor(kind: CursorKind) {
    let cid = match kind {
        CursorKind::Arrow => IDC_ARROW,
        CursorKind::Hand => IDC_HAND,
        CursorKind::IBeam => IDC_IBEAM,
        CursorKind::NotAllowed => IDC_NO,
    };
    unsafe {
        if let Ok(cur) = LoadCursorW(None, cid) {
            SetCursor(Some(cur));
        }
    }
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub enum InputEvent {
    Resize {
        w: i32,
        h: i32,
        dpi: u32,
    },
    MouseMove {
        x: i32,
        y: i32,
        lbutton: bool,
        mods: InputMods,
        dpi: u32,
    },
    MouseLeave {
        mods: InputMods,
        dpi: u32,
    },
    LButtonDown {
        x: i32,
        y: i32,
        mods: InputMods,
        dpi: u32,
    },
    LButtonUp {
        x: i32,
        y: i32,
        mods: InputMods,
        dpi: u32,
    },
    LButtonDblClk {
        x: i32,
        y: i32,
        mods: InputMods,
        dpi: u32,
    },
    MButtonUp {
        x: i32,
        y: i32,
    },
    XButtonUp {
        back: bool,
    },
    Wheel {
        x: i32,
        y: i32,
        delta: i32,
        mods: InputMods,
        dpi: u32,
    },
    HWheel {
        x: i32,
        y: i32,
        delta: i32,
        mods: InputMods,
        dpi: u32,
    },
    KeyDown {
        vk: u16,
        lparam: isize,
        mods: InputMods,
        dpi: u32,
        paste_text: Option<String>,
    },
    KeyUp {
        vk: u16,
        lparam: isize,
        mods: InputMods,
    },
    Char {
        ch: char,
    },
    SetFocus,
    KillFocus,
    CaptureChanged,
    ImeUpdate {
        preedit: Option<String>,
        commit: Option<String>,
        ended: bool,
    },
    ContextMenuReq {
        x: i32,
        y: i32,
        screen_x: i32,
        screen_y: i32,
        has_clip_text: bool,
        mods: InputMods,
        dpi: u32,
    },
    ContextMenuChoice {
        cmd_id: usize,
        clip_text: Option<String>,
    },
    SelectChoice {
        node: NodeId,
        index: usize,
    },
    FilePickerResult {
        node: NodeId,
        files: Vec<(String, String, Vec<u8>)>,
    },
    ColorPickerResult {
        node: NodeId,
        color: String,
    },
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub enum MediaUiOp {
    OpenUrl {
        node: NodeId,
        url: String,
        has_video: bool,
        muted: bool,
        volume: f32,
        rate: f32,
        autoplay: bool,
        loop_on: bool,
    },
    OpenBytes {
        node: NodeId,
        bytes: Vec<u8>,
        mime: String,
        has_video: bool,
        muted: bool,
        volume: f32,
        rate: f32,
        autoplay: bool,
        loop_on: bool,
    },
    MseOpen {
        node: NodeId,
        ms_id: u64,
        has_video: bool,
        muted: bool,
        volume: f32,
        rate: f32,
        autoplay: bool,
        loop_on: bool,
    },
    MseAddSourceBuffer {
        node: NodeId,
        sb_id: u64,
        mime_type: String,
    },
    MseRemoveSourceBuffer {
        node: NodeId,
        sb_id: u64,
    },
    MseAppendBuffer {
        node: NodeId,
        sb_id: u64,
        bytes: Vec<u8>,
    },
    MseRemoveRange {
        node: NodeId,
        sb_id: u64,
        start: f64,
        end: f64,
    },
    MseAbort {
        node: NodeId,
        sb_id: u64,
    },
    MseSetMode {
        node: NodeId,
        sb_id: u64,
        mode: MseAppendMode,
    },
    MseSetTimestampOffset {
        node: NodeId,
        sb_id: u64,
        offset: f64,
    },
    MseSetAppendWindow {
        node: NodeId,
        sb_id: u64,
        start: f64,
        end: f64,
    },
    MseSetDuration {
        node: NodeId,
        duration: f64,
    },
    MseEndOfStream {
        node: NodeId,
        err: MseEndError,
    },
    Play(NodeId),
    Pause(NodeId),
    Seek(NodeId, f64),
    SetMute(NodeId, bool),
    SetVolume(NodeId, f32),
    SetRate(NodeId, f32),
    SyncBounds(Vec<(NodeId, i32, i32, i32, i32, bool, Option<(f32, f32, f32, f32)>)>),
    EnterPip(NodeId),
    ExitPip(NodeId),
    Remove(NodeId),
    ShutdownAll,
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct MediaUiSnap {
    pub node: NodeId,
    pub playing: bool,
    pub paused: bool,
    pub ended: bool,
    pub has_error: bool,
    pub current_time: f64,
    pub duration: f64,
    pub muted: bool,
    pub pip_closed: bool,
    pub video_width: u32,
    pub video_height: u32,
    pub ready_state: u16,
    pub network_state: u16,
    pub buffered: Vec<(f64, f64)>,
    pub seekable: Vec<(f64, f64)>,
    pub time_updated: bool,
    pub mse_events: Vec<MseEvent>,
}

#[allow(dead_code)]
#[derive(Clone)]
pub struct CommittedFrame {
    pub display_list: Arc<DisplayList>,
    pub webfonts: (u64, Arc<[Arc<[u8]>]>),
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct MenuEntry {
    pub id: usize,
    pub label: String,
    pub enabled: bool,
    pub checked: bool,
    pub separator: bool,
}

#[allow(dead_code)]
pub enum UiMsg {
    CommitFrame {
        hwnd_key: isize,
        frame: CommittedFrame,
        cursor: CursorKind,
        ime_rect: Option<(i32, i32, i32)>,
        url: Option<String>,
        zoom: Option<f64>,
    },
    MetaUpdate {
        hwnd_key: isize,
        url: Option<String>,
        zoom: Option<f64>,
        paper_rgb: Option<u32>,
        cursor: Option<CursorKind>,
        ime_rect: Option<Option<(i32, i32, i32)>>,
    },
    MediaOps {
        hwnd_key: isize,
        ops: Vec<MediaUiOp>,
    },
    ShowContextMenu {
        hwnd_key: isize,
        screen_x: i32,
        screen_y: i32,
        items: Vec<MenuEntry>,
        paste_cmd_id: Option<usize>,
    },
    /// Each entry in `options` is `(label, disabled)` where `true` grays out the item.
    ShowSelectMenu {
        hwnd_key: isize,
        node: NodeId,
        screen_x: i32,
        screen_y: i32,
        options: Vec<(String, bool)>,
        selected: usize,
    },
    OpenFileDialog {
        hwnd_key: isize,
        node: NodeId,
        multiple: bool,
    },
    OpenColorDialog {
        hwnd_key: isize,
        node: NodeId,
        current_rgb: u32,
    },
    SetClipboard {
        hwnd_key: isize,
        text: String,
    },
    SavePageDialog {
        hwnd_key: isize,
        suggested_name: String,
        html: String,
    },
    PrintDialog {
        hwnd_key: isize,
        pages: Vec<DisplayList>,
        webfonts: (u64, Arc<[Arc<[u8]>]>),
    },
    RequestFocus {
        hwnd_key: isize,
    },
    ReleaseCapture,
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub enum PageCmd {
    Navigate(String),
    Back,
    Forward,
    Reload,
    HardReload,
    Stop,
    PostMsg(String),
    EvalExtJsAsyncFrames {
        ext_id: String,
        code: String,
        all_frames: bool,
        world: String,
        reply_id: u64,
    },
    SetOpenedByScript(bool),
    InjectExtCss {
        ext_id: String,
        key: String,
        css: String,
    },
    RemoveExtCss {
        ext_id: String,
        key: String,
    },
    TranslatePage(String),
    TranslateRestore,
    TranslateCfg,
    FindToggle,
    Scheme,
    OnDpiChanged(u32),
    Paper(u32),
    ExitFullscreen,
    SetVisible(bool),
    Suspend,
    Tidy,
    ToggleInspector,
    Mute(bool),
    ClearData,
    Measure(u32),
    Pip(u64),
    Reader(bool),
    Zoom(f64),
    ViewSource,
    RequestSavePage,
    RequestPrintPages,
}

#[allow(dead_code)]
pub enum WorkerCmd {
    CreatePage {
        hwnd_key: isize,
        tab_id: u64,
        private: bool,
        burn: bool,
        w: i32,
        h: i32,
        dpi: u32,
        jar: Arc<CookieJar>,
    },
    ClosePage {
        hwnd_key: isize,
    },
    Input {
        hwnd_key: isize,
        ev: InputEvent,
    },
    PageOp {
        hwnd_key: isize,
        cmd: PageCmd,
    },
    MediaSnaps {
        hwnd_key: isize,
        snaps: Vec<MediaUiSnap>,
    },
    SetAdblock(bool),
    SetLook(bool, u32),
    SetTranslateCfg(String, bool),
    SetDns(String),
    SyncTabs(Vec<TabSnap>),
    SyncExts,
    ReloadExt(String),
    CreateOffscreen {
        ext_id: String,
        url: String,
        reason: String,
    },
    CloseOffscreen(String),
    HostRpcReply {
        reply_id: u64,
        res: Result<serde_json::Value, String>,
    },
    BroadcastStorage {
        ext_id: String,
        area: String,
        changes: serde_json::Value,
    },
    BroadcastPermissions {
        ext_id: String,
        added: bool,
        perms: serde_json::Value,
    },
    BroadcastTabMoved {
        tab_id: u64,
        from: usize,
        to: usize,
    },
    BroadcastTabZoom {
        tab_id: u64,
        old: f64,
        new: f64,
    },
    ActionClick {
        ext_id: String,
        tab_id: u64,
    },
    DispatchExtCommand {
        ext_id: String,
        cmd_name: String,
        tab_id: u64,
    },
    WakeNet,
    Shutdown,
}

const _: fn() = || {
    fn assert_send<T: Send>() {}
    assert_send::<CommittedFrame>();
    assert_send::<UiMsg>();
    assert_send::<WorkerCmd>();
    assert_send::<InputEvent>();
    assert_send::<PageCmd>();
    assert_send::<MediaUiOp>();
    assert_send::<MediaUiSnap>();
};

#[allow(dead_code)]
pub fn coalesce_worker_cmds(cmds: &mut Vec<WorkerCmd>) {
    if cmds.len() <= 1 {
        return;
    }
    let incoming = std::mem::take(cmds);
    let mut out = Vec::with_capacity(incoming.len());
    let mut seen_wake_net = false;

    for cmd in incoming {
        if matches!(cmd, WorkerCmd::WakeNet) {
            if seen_wake_net {
                continue;
            }
            seen_wake_net = true;
            out.push(cmd);
            continue;
        }

        let merged = match (out.last_mut(), &cmd) {
            (
                Some(WorkerCmd::Input {
                    hwnd_key: prev_k,
                    ev: prev_ev,
                }),
                WorkerCmd::Input {
                    hwnd_key: cur_k,
                    ev: cur_ev,
                },
            ) if *prev_k == *cur_k => match (prev_ev, cur_ev) {
                (
                    InputEvent::MouseMove {
                        x: px,
                        y: py,
                        lbutton: plb,
                        mods: pm,
                        dpi: pd,
                    },
                    InputEvent::MouseMove {
                        x,
                        y,
                        lbutton,
                        mods,
                        dpi,
                    },
                ) => {
                    *px = *x;
                    *py = *y;
                    *plb = *lbutton;
                    *pm = *mods;
                    *pd = *dpi;
                    true
                }
                (
                    InputEvent::Resize {
                        w: pw,
                        h: ph,
                        dpi: pd,
                    },
                    InputEvent::Resize { w, h, dpi },
                ) => {
                    *pw = *w;
                    *ph = *h;
                    *pd = *dpi;
                    true
                }
                (
                    InputEvent::Wheel {
                        x: px,
                        y: py,
                        delta: pdelta,
                        mods: pm,
                        dpi: pd,
                    },
                    InputEvent::Wheel {
                        x,
                        y,
                        delta,
                        mods,
                        dpi,
                    },
                ) => {
                    *px = *x;
                    *py = *y;
                    *pdelta = pdelta.saturating_add(*delta);
                    *pm = *mods;
                    *pd = *dpi;
                    true
                }
                (
                    InputEvent::HWheel {
                        x: px,
                        y: py,
                        delta: pdelta,
                        mods: pm,
                        dpi: pd,
                    },
                    InputEvent::HWheel {
                        x,
                        y,
                        delta,
                        mods,
                        dpi,
                    },
                ) => {
                    *px = *x;
                    *py = *y;
                    *pdelta = pdelta.saturating_add(*delta);
                    *pm = *mods;
                    *pd = *dpi;
                    true
                }
                _ => false,
            },
            _ => false,
        };

        if !merged {
            out.push(cmd);
        }
    }

    *cmds = out;
}

#[derive(Clone, Copy)]
struct MediaMeta {
    has_video: bool,
    muted: bool,
    volume: f32,
    rate: f32,
    loop_on: bool,
}

impl Default for MediaMeta {
    fn default() -> Self {
        Self {
            has_video: false,
            muted: false,
            volume: 1.0,
            rate: 1.0,
            loop_on: false,
        }
    }
}

#[allow(dead_code)]
pub struct UiTabState {
    pub hwnd: HWND,
    pub tab_id: u64,
    pub url: String,
    pub zoom: f64,
    pub paper_rgb: u32,
    pub cursor: CursorKind,
    pub ime_rect: Option<(i32, i32, i32)>,
    pub gpu_surface: Option<GpuSurface>,
    pub committed: Option<CommittedFrame>,
    pub media_players: HashMap<NodeId, MediaPlayer>,
    media_meta: HashMap<NodeId, MediaMeta>,
    pending_mse_events: HashMap<NodeId, Vec<MseEvent>>,
    attached_video_visuals: HashMap<NodeId, u64>,
    last_visual_gen: u64,
    last_surface_size: (u32, u32),
}

#[allow(dead_code)]
impl UiTabState {
    pub fn new(hwnd: HWND, tab_id: u64, paper_rgb: u32) -> Self {
        Self {
            hwnd,
            tab_id,
            url: String::new(),
            zoom: 1.0,
            paper_rgb,
            cursor: CursorKind::Arrow,
            ime_rect: None,
            gpu_surface: None,
            committed: None,
            media_players: HashMap::new(),
            media_meta: HashMap::new(),
            pending_mse_events: HashMap::new(),
            attached_video_visuals: HashMap::new(),
            last_visual_gen: 0,
            last_surface_size: (0, 0),
        }
    }

    fn detach_player_visual(&mut self, node: NodeId, player: &MediaPlayer) {
        self.attached_video_visuals.remove(&node);
        if let (Some(surface), Some(vis)) = (self.gpu_surface.as_ref(), player.video_visual()) {
            let _ = surface.detach_child_visual(vis);
        }
    }

    pub fn present_frame(&mut self, dc: Option<HDC>) {
        if self.hwnd.0.is_null() {
            return;
        }
        let mut rc = RECT::default();
        let _ = unsafe { GetClientRect(self.hwnd, &mut rc) };
        let client_w = (rc.right - rc.left).max(0);
        let client_h = (rc.bottom - rc.top).max(0);

        let empty_dl: DisplayList;
        let (dl, wf, init_w, init_h, dst_w, dst_h): (
            &DisplayList,
            Option<(u64, &[Arc<[u8]>])>,
            u32,
            u32,
            i32,
            i32,
        ) = if let Some(ref frame) = self.committed {
            let list = frame.display_list.as_ref();
            let iw = list.width.max(1) as u32;
            let ih = list.height.max(1) as u32;
            let dw = if client_w > 0 { client_w } else { list.width.max(1) };
            let dh = if client_h > 0 { client_h } else { list.height.max(1) };
            (
                list,
                Some((frame.webfonts.0, frame.webfonts.1.as_ref())),
                iw,
                ih,
                dw,
                dh,
            )
        } else {
            if client_w <= 0 || client_h <= 0 {
                return;
            }
            empty_dl = DisplayList::empty(
                client_w,
                client_h,
                argb_from_rgb(self.paper_rgb),
            );
            (
                &empty_dl,
                None,
                client_w as u32,
                client_h as u32,
                client_w,
                client_h,
            )
        };

        let mut surface_recreated = false;
        if self.gpu_surface.is_none() {
            self.gpu_surface = GpuSurface::new(self.hwnd, init_w, init_h);
            surface_recreated = self.gpu_surface.is_some();
        }
        let presented = self
            .gpu_surface
            .as_mut()
            .is_some_and(|gs| gs.present(dl, wf));
        if presented {
            let resized = self.last_surface_size != (init_w, init_h);
            self.last_surface_size = (init_w, init_h);
            let vgen = self.gpu_surface.as_ref().map_or(0, GpuSurface::visual_gen);
            let visual_gen_changed = vgen != self.last_visual_gen;
            if visual_gen_changed {
                self.last_visual_gen = vgen;
                self.attached_video_visuals.clear();
            }
            if (surface_recreated || resized || visual_gen_changed) && !self.media_players.is_empty()
            {
                if let Some(surface) = self.gpu_surface.as_ref() {
                    let mut reattached = false;
                    for (&node, player) in self.media_players.iter_mut() {
                        if self.media_meta.get(&node).map_or(true, |m| m.has_video)
                            && vgen != 0
                            && self.attached_video_visuals.get(&node) != Some(&vgen)
                            && player.attach_dcomp_surface(surface)
                        {
                            self.attached_video_visuals.insert(node, vgen);
                            reattached = true;
                        }
                    }
                    if reattached && visual_gen_changed {
                        let _ = surface.commit_dcomp();
                    }
                }
            }
        } else {
            self.gpu_surface = None;
            self.last_surface_size = (0, 0);
            self.last_visual_gen = 0;
            self.attached_video_visuals.clear();
            if let Some(hdc) = dc {
                if let Some((pw, ph, pbgra)) = gpu::render_display_list_to_pbgra(dl, wf) {
                    unsafe {
                        blit_pbgra_to_dc(hdc, dst_w, dst_h, pw, ph, &pbgra);
                    }
                }
            } else {
                unsafe {
                    let _ = InvalidateRect(Some(self.hwnd), None, false);
                }
            }
        }
    }

    pub fn shutdown_media(&mut self) {
        self.media_meta.clear();
        self.pending_mse_events.clear();
        self.attached_video_visuals.clear();
        let surface = self.gpu_surface.as_ref();
        for (_, mut mp) in self.media_players.drain() {
            if let (Some(surface), Some(vis)) = (surface, mp.video_visual()) {
                let _ = surface.detach_child_visual(vis);
            }
            mp.shutdown();
        }
    }

    pub fn close(&mut self) {
        self.committed = None;
        self.shutdown_media();
        self.gpu_surface = None;
        self.last_surface_size = (0, 0);
        self.last_visual_gen = 0;
    }
}

thread_local! {
    pub static UI_TABS: RefCell<HashMap<isize, UiTabState>> = RefCell::new(HashMap::new());
}

#[allow(dead_code)]
pub fn register_ui_tab(hwnd: HWND, tab_id: u64, paper_rgb: u32) {
    let key = hwnd.0 as isize;
    let old = UI_TABS.with(|m| {
        m.try_borrow_mut()
            .ok()
            .and_then(|mut map| map.insert(key, UiTabState::new(hwnd, tab_id, paper_rgb)))
    });
    if let Some(mut prev) = old {
        prev.close();
    }
}

#[allow(dead_code)]
pub fn remove_ui_tab(hwnd_key: isize) {
    let old = UI_TABS.with(|m| {
        m.try_borrow_mut()
            .ok()
            .and_then(|mut map| map.remove(&hwnd_key))
    });
    if let Some(mut tab) = old {
        tab.close();
    }
}

#[allow(dead_code)]
pub fn with_ui_tab<R>(hwnd_key: isize, f: impl FnOnce(&UiTabState) -> R) -> Option<R> {
    UI_TABS.with(|m| {
        let map = m.try_borrow().ok()?;
        map.get(&hwnd_key).map(f)
    })
}

#[allow(dead_code)]
pub fn with_ui_tab_mut<R>(hwnd_key: isize, f: impl FnOnce(&mut UiTabState) -> R) -> Option<R> {
    UI_TABS.with(|m| {
        let mut map = m.try_borrow_mut().ok()?;
        map.get_mut(&hwnd_key).map(f)
    })
}

#[allow(dead_code)]
pub fn release_tab_surface(hwnd_key: usize) {
    let _ = with_ui_tab_mut(hwnd_key as isize, |tab| {
        if tab.gpu_surface.is_some() || tab.committed.is_some() {
            tab.gpu_surface = None;
            tab.last_surface_size = (0, 0);
            tab.last_visual_gen = 0;
            tab.attached_video_visuals.clear();
            tab.committed = None;
        }
    });
}

#[allow(dead_code)]
pub fn clear_ui_tabs() {
    let drained: Vec<UiTabState> = UI_TABS.with(|m| {
        m.try_borrow_mut()
            .map(|mut map| map.drain().map(|(_, t)| t).collect())
            .unwrap_or_default()
    });
    for mut tab in drained {
        tab.close();
    }
    gpu::shutdown_gpu_tls();
}

static UI_SYNC_QUEUE: OnceLock<Mutex<VecDeque<UiMsg>>> = OnceLock::new();
static UI_SYNC_POSTED: AtomicBool = AtomicBool::new(false);
static MSE_WAKE_POSTED: AtomicBool = AtomicBool::new(false);

fn wake_ui_for_mse() {
    if !MSE_WAKE_POSTED.swap(true, Ordering::SeqCst) {
        let raw = main_hwnd_raw();
        if raw == 0
            || unsafe { PostMessageW(Some(HWND(raw as _)), WM_ENGINE, WPARAM(0), LPARAM(0)) }
                .is_err()
        {
            MSE_WAKE_POSTED.store(false, Ordering::SeqCst);
        }
    }
}

fn ui_sync_queue() -> &'static Mutex<VecDeque<UiMsg>> {
    UI_SYNC_QUEUE.get_or_init(|| Mutex::new(VecDeque::new()))
}

#[allow(dead_code)]
pub fn post_ui_msg(msg: UiMsg) {
    if let Ok(mut q) = ui_sync_queue().lock() {
        q.push_back(msg);
    }
    if !UI_SYNC_POSTED.swap(true, Ordering::SeqCst) {
        let raw = main_hwnd_raw();
        if raw != 0 {
            let _ = unsafe { PostMessageW(Some(HWND(raw as _)), WM_ENGINE, WPARAM(0), LPARAM(0)) };
        } else {
            UI_SYNC_POSTED.store(false, Ordering::SeqCst);
        }
    }
}

static SHARED_BLOBS: OnceLock<Mutex<HashMap<String, (Vec<u8>, String)>>> = OnceLock::new();
static SHARED_MEMORY_REPORT: OnceLock<Mutex<Vec<(String, u64)>>> = OnceLock::new();

fn shared_blobs_map() -> &'static Mutex<HashMap<String, (Vec<u8>, String)>> {
    SHARED_BLOBS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn normalize_blob_key(url: &str) -> &str {
    url.split('#').next().unwrap_or(url)
}

#[allow(dead_code)]
pub fn set_shared_blob(url: String, bytes: Vec<u8>, mime: String) {
    let key = normalize_blob_key(&url).to_string();
    if let Ok(mut map) = shared_blobs_map().lock() {
        map.insert(key, (bytes, mime));
    }
}

#[allow(dead_code)]
pub fn get_shared_blob(url: &str) -> Option<(Vec<u8>, String)> {
    let key = normalize_blob_key(url);
    SHARED_BLOBS
        .get()
        .and_then(|m| m.lock().ok())
        .and_then(|map| map.get(key).cloned())
}

#[allow(dead_code)]
pub fn remove_shared_blobs<I, S>(urls: I)
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let Some(lock) = SHARED_BLOBS.get() else {
        return;
    };
    if let Ok(mut map) = lock.lock() {
        for url in urls {
            map.remove(normalize_blob_key(url.as_ref()));
        }
    }
}

#[allow(dead_code)]
pub fn set_shared_memory_report(rows: Vec<(String, u64)>) {
    let lock = SHARED_MEMORY_REPORT.get_or_init(|| Mutex::new(Vec::new()));
    if let Ok(mut g) = lock.lock() {
        *g = rows;
    }
}

#[allow(dead_code)]
pub fn get_shared_memory_report() -> Vec<(String, u64)> {
    SHARED_MEMORY_REPORT
        .get()
        .and_then(|lock| lock.lock().ok())
        .map(|g| g.clone())
        .unwrap_or_default()
}

#[allow(dead_code)]
pub fn drain_ui_msgs(worker_tx: Option<&mpsc::Sender<WorkerCmd>>) {
    for pass in 0..MAX_UI_DRAIN_PASSES {
        UI_SYNC_POSTED.store(false, Ordering::SeqCst);
        let batch: Vec<UiMsg> = match ui_sync_queue().lock() {
            Ok(mut q) => q.drain(..).collect(),
            Err(_) => return,
        };
        if batch.is_empty() {
            return;
        }
        process_ui_batch(batch, worker_tx);
        if pass + 1 == MAX_UI_DRAIN_PASSES {
            let has_more = ui_sync_queue()
                .lock()
                .map(|q| !q.is_empty())
                .unwrap_or(false);
            if has_more && !UI_SYNC_POSTED.swap(true, Ordering::SeqCst) {
                let raw = main_hwnd_raw();
                if raw != 0 {
                    let _ = unsafe {
                        PostMessageW(Some(HWND(raw as _)), WM_ENGINE, WPARAM(0), LPARAM(0))
                    };
                } else {
                    UI_SYNC_POSTED.store(false, Ordering::SeqCst);
                }
            }
        }
    }
}

fn is_commit_superseded(rest: &[UiMsg], hwnd_key: isize) -> bool {
    for msg in rest {
        match msg {
            UiMsg::CommitFrame { hwnd_key: k, .. } if *k == hwnd_key => return true,
            UiMsg::ShowContextMenu { .. }
            | UiMsg::ShowSelectMenu { .. }
            | UiMsg::OpenFileDialog { .. }
            | UiMsg::OpenColorDialog { .. }
            | UiMsg::SavePageDialog { .. }
            | UiMsg::PrintDialog { .. } => return false,
            _ => {}
        }
    }
    false
}

fn process_ui_batch(batch: Vec<UiMsg>, worker_tx: Option<&mpsc::Sender<WorkerCmd>>) {
    let present_flags: Vec<bool> = (0..batch.len())
        .map(|i| match &batch[i] {
            UiMsg::CommitFrame { hwnd_key, .. } => !is_commit_superseded(&batch[i + 1..], *hwnd_key),
            _ => false,
        })
        .collect();

    for (idx, msg) in batch.into_iter().enumerate() {
        match msg {
            UiMsg::CommitFrame {
                hwnd_key,
                frame,
                cursor,
                ime_rect,
                url,
                zoom,
            } => {
                let should_present = present_flags[idx];
                let apply_cur = with_ui_tab_mut(hwnd_key, |tab| {
                    tab.committed = Some(frame);
                    let cur_changed = tab.cursor != cursor;
                    tab.cursor = cursor;
                    tab.ime_rect = ime_rect;
                    if let Some(u) = url {
                        tab.url = u;
                    }
                    if let Some(z) = zoom {
                        tab.zoom = z;
                    }
                    if should_present {
                        tab.present_frame(None);
                    }
                    cur_changed.then_some((tab.hwnd, cursor))
                })
                .flatten();
                if let Some((hwnd, cur)) = apply_cur {
                    if cursor_over_visible_hwnd(hwnd) {
                        apply_cursor(cur);
                    }
                }
            }
            UiMsg::MetaUpdate {
                hwnd_key,
                url,
                zoom,
                paper_rgb,
                cursor,
                ime_rect,
            } => {
                let apply_cur = with_ui_tab_mut(hwnd_key, |tab| {
                    if let Some(u) = url {
                        tab.url = u;
                    }
                    if let Some(z) = zoom {
                        tab.zoom = z;
                    }
                    let mut paper_changed = false;
                    if let Some(rgb) = paper_rgb {
                        if tab.paper_rgb != rgb {
                            tab.paper_rgb = rgb;
                            paper_changed = true;
                        }
                    }
                    let mut cur_out = None;
                    if let Some(c) = cursor {
                        if tab.cursor != c {
                            tab.cursor = c;
                            cur_out = Some((tab.hwnd, c));
                        }
                    }
                    if let Some(ir) = ime_rect {
                        tab.ime_rect = ir;
                    }
                    if paper_changed && tab.committed.is_none() {
                        tab.present_frame(None);
                    }
                    cur_out
                })
                .flatten();
                if let Some((hwnd, cur)) = apply_cur {
                    if cursor_over_visible_hwnd(hwnd) {
                        apply_cursor(cur);
                    }
                }
            }
            UiMsg::MediaOps { hwnd_key, ops } => {
                apply_media_ops(hwnd_key, ops, worker_tx);
            }
            UiMsg::ShowContextMenu {
                hwnd_key,
                screen_x,
                screen_y,
                items,
                paste_cmd_id,
            } => {
                run_context_menu(hwnd_key, screen_x, screen_y, &items, paste_cmd_id, worker_tx);
            }
            UiMsg::ShowSelectMenu {
                hwnd_key,
                node,
                screen_x,
                screen_y,
                options,
                selected,
            } => {
                run_select_menu(hwnd_key, node, screen_x, screen_y, &options, selected, worker_tx);
            }
            UiMsg::OpenFileDialog {
                hwnd_key,
                node,
                multiple,
            } => {
                run_open_file_dialog(hwnd_key, node, multiple, worker_tx);
            }
            UiMsg::OpenColorDialog {
                hwnd_key,
                node,
                current_rgb,
            } => {
                run_color_dialog(hwnd_key, node, current_rgb, worker_tx);
            }
            UiMsg::SetClipboard { hwnd_key, text } => {
                let owner = ui_tab_hwnd(hwnd_key).unwrap_or_else(|| HWND(main_hwnd_raw() as _));
                crate::clip_set_text(owner, &text);
            }
            UiMsg::SavePageDialog {
                hwnd_key,
                suggested_name,
                html,
            } => {
                run_save_page_dialog(hwnd_key, &suggested_name, &html);
            }
            UiMsg::PrintDialog {
                hwnd_key,
                pages,
                webfonts,
            } => {
                run_print_dialog(hwnd_key, &pages, &webfonts);
            }
            UiMsg::RequestFocus { hwnd_key } => {
                if let Some(hwnd) = ui_tab_hwnd(hwnd_key) {
                    unsafe {
                        let _ = SetFocus(Some(hwnd));
                    }
                }
            }
            UiMsg::ReleaseCapture => unsafe {
                let _ = ReleaseCapture();
            },
        }
    }
}

fn install_or_fail_media_player(
    hwnd_key: isize,
    node: NodeId,
    meta: MediaMeta,
    player: Option<MediaPlayer>,
    error_snaps: &mut Vec<MediaUiSnap>,
) {
    match player {
        Some(player) => {
            player.set_mute(meta.muted);
            player.set_volume(meta.volume);
            player.set_rate(meta.rate);
            let mut pending = Some(player);
            let displaced = with_ui_tab_mut(hwnd_key, |tab| {
                let mut player = pending.take().unwrap();
                let old = tab.media_players.remove(&node);
                if let Some(ref prev) = old {
                    tab.detach_player_visual(node, prev);
                }
                if meta.has_video {
                    if let Some(surface) = tab.gpu_surface.as_ref() {
                        let vgen = surface.visual_gen();
                        if vgen != 0
                            && tab.attached_video_visuals.get(&node) != Some(&vgen)
                            && player.attach_dcomp_surface(surface)
                        {
                            tab.attached_video_visuals.insert(node, vgen);
                        }
                    }
                }
                tab.media_meta.insert(node, meta);
                tab.pending_mse_events.remove(&node);
                tab.media_players.insert(node, player);
                old
            })
            .flatten();
            if let Some(mut old) = displaced {
                old.shutdown();
            }
            if let Some(mut unused) = pending {
                unused.shutdown();
            }
        }
        None => {
            let old = with_ui_tab_mut(hwnd_key, |tab| {
                tab.media_meta.remove(&node);
                tab.pending_mse_events.remove(&node);
                let removed = tab.media_players.remove(&node);
                if let Some(ref prev) = removed {
                    tab.detach_player_visual(node, prev);
                }
                removed
            })
            .flatten();
            if let Some(mut mp) = old {
                mp.shutdown();
            }
            error_snaps.push(MediaUiSnap {
                node,
                playing: false,
                paused: true,
                ended: false,
                has_error: true,
                current_time: 0.0,
                duration: 0.0,
                muted: meta.muted,
                pip_closed: false,
                video_width: 0,
                video_height: 0,
                ready_state: 0,
                network_state: 3,
                buffered: Vec::new(),
                seekable: Vec::new(),
                time_updated: false,
                mse_events: Vec::new(),
            });
        }
    }
}

fn run_mse_op(
    hwnd_key: isize,
    node: NodeId,
    sb_id: u64,
    f: impl FnOnce(&MediaPlayer) -> Result<(), String>,
) {
    let _ = with_ui_tab_mut(hwnd_key, |tab| {
        if let Some(Err(_)) = tab.media_players.get(&node).map(f) {
            tab.pending_mse_events
                .entry(node)
                .or_default()
                .push(MseEvent::Error {
                    sb_id,
                    hr: E_FAIL.0,
                });
        }
    });
}

fn apply_media_ops(
    hwnd_key: isize,
    ops: Vec<MediaUiOp>,
    worker_tx: Option<&mpsc::Sender<WorkerCmd>>,
) {
    let mut error_snaps: Vec<MediaUiSnap> = Vec::new();
    for op in ops {
        match op {
            MediaUiOp::OpenUrl {
                node,
                url,
                has_video,
                muted,
                volume,
                rate,
                autoplay,
                loop_on,
            } => {
                let Some(hwnd) = ui_tab_hwnd(hwnd_key) else {
                    continue;
                };
                let player = MediaPlayer::open(hwnd, &url, has_video, autoplay).ok();
                if let Some(ref p) = player {
                    let wake_cb: Arc<dyn Fn() + Send + Sync> = Arc::new(wake_ui_for_mse);
                    p.set_wake_ui(Some(wake_cb));
                }
                let meta = MediaMeta {
                    has_video,
                    muted,
                    volume,
                    rate,
                    loop_on,
                };
                install_or_fail_media_player(hwnd_key, node, meta, player, &mut error_snaps);
            }
            MediaUiOp::OpenBytes {
                node,
                bytes,
                mime,
                has_video,
                muted,
                volume,
                rate,
                autoplay,
                loop_on,
            } => {
                let Some(hwnd) = ui_tab_hwnd(hwnd_key) else {
                    continue;
                };
                let ext_hint = mime_to_ext_hint(&mime);
                let player = MediaPlayer::open_bytes(hwnd, &bytes, ext_hint, has_video, autoplay);
                if let Some(ref p) = player {
                    let wake_cb: Arc<dyn Fn() + Send + Sync> = Arc::new(wake_ui_for_mse);
                    p.set_wake_ui(Some(wake_cb));
                }
                let meta = MediaMeta {
                    has_video,
                    muted,
                    volume,
                    rate,
                    loop_on,
                };
                install_or_fail_media_player(hwnd_key, node, meta, player, &mut error_snaps);
            }
            MediaUiOp::MseOpen {
                node,
                ms_id: _,
                has_video,
                muted,
                volume,
                rate,
                autoplay,
                loop_on,
            } => {
                let Some(hwnd) = ui_tab_hwnd(hwnd_key) else {
                    continue;
                };
                let wake_cb: Arc<dyn Fn() + Send + Sync> = Arc::new(wake_ui_for_mse);
                let player =
                    MediaPlayer::open_mse_multi(hwnd, has_video, autoplay, Some(wake_cb)).ok();
                let meta = MediaMeta {
                    has_video,
                    muted,
                    volume,
                    rate,
                    loop_on,
                };
                install_or_fail_media_player(hwnd_key, node, meta, player, &mut error_snaps);
            }
            MediaUiOp::MseAddSourceBuffer {
                node,
                sb_id,
                mime_type,
            } => {
                run_mse_op(hwnd_key, node, sb_id, |mp| {
                    mp.mse_add_source_buffer(sb_id, &mime_type)
                });
            }
            MediaUiOp::MseRemoveSourceBuffer { node, sb_id } => {
                run_mse_op(hwnd_key, node, sb_id, |mp| {
                    mp.mse_remove_source_buffer(sb_id)
                });
            }
            MediaUiOp::MseAppendBuffer { node, sb_id, bytes } => {
                run_mse_op(hwnd_key, node, sb_id, |mp| {
                    mp.mse_append_buffer(sb_id, bytes)
                });
            }
            MediaUiOp::MseRemoveRange {
                node,
                sb_id,
                start,
                end,
            } => {
                run_mse_op(hwnd_key, node, sb_id, |mp| {
                    mp.mse_remove_range(sb_id, start, end)
                });
            }
            MediaUiOp::MseAbort { node, sb_id } => {
                run_mse_op(hwnd_key, node, sb_id, |mp| mp.mse_abort(sb_id));
            }
            MediaUiOp::MseSetMode { node, sb_id, mode } => {
                run_mse_op(hwnd_key, node, sb_id, |mp| mp.mse_set_mode(sb_id, mode));
            }
            MediaUiOp::MseSetTimestampOffset {
                node,
                sb_id,
                offset,
            } => {
                run_mse_op(hwnd_key, node, sb_id, |mp| {
                    mp.mse_set_timestamp_offset(sb_id, offset)
                });
            }
            MediaUiOp::MseSetAppendWindow {
                node,
                sb_id,
                start,
                end,
            } => {
                run_mse_op(hwnd_key, node, sb_id, |mp| {
                    mp.mse_set_append_window(sb_id, start, end)
                });
            }
            MediaUiOp::MseSetDuration { node, duration } => {
                run_mse_op(hwnd_key, node, 0, |mp| mp.mse_set_duration(duration));
            }
            MediaUiOp::MseEndOfStream { node, err } => {
                run_mse_op(hwnd_key, node, 0, |mp| mp.mse_end_of_stream(err));
            }
            MediaUiOp::Play(node) => {
                let _ = with_ui_tab(hwnd_key, |tab| {
                    if let Some(mp) = tab.media_players.get(&node) {
                        mp.play();
                    }
                });
            }
            MediaUiOp::Pause(node) => {
                let _ = with_ui_tab(hwnd_key, |tab| {
                    if let Some(mp) = tab.media_players.get(&node) {
                        mp.pause();
                    }
                });
            }
            MediaUiOp::Seek(node, secs) => {
                let _ = with_ui_tab(hwnd_key, |tab| {
                    if let Some(mp) = tab.media_players.get(&node) {
                        mp.seek(secs);
                    }
                });
            }
            MediaUiOp::SetMute(node, muted) => {
                let _ = with_ui_tab_mut(hwnd_key, |tab| {
                    tab.media_meta.entry(node).or_default().muted = muted;
                    if let Some(mp) = tab.media_players.get(&node) {
                        mp.set_mute(muted);
                    }
                });
            }
            MediaUiOp::SetVolume(node, volume) => {
                let _ = with_ui_tab_mut(hwnd_key, |tab| {
                    tab.media_meta.entry(node).or_default().volume = volume;
                    if let Some(mp) = tab.media_players.get(&node) {
                        mp.set_volume(volume);
                    }
                });
            }
            MediaUiOp::SetRate(node, rate) => {
                let _ = with_ui_tab_mut(hwnd_key, |tab| {
                    tab.media_meta.entry(node).or_default().rate = rate;
                    if let Some(mp) = tab.media_players.get(&node) {
                        mp.set_rate(rate);
                    }
                });
            }
            MediaUiOp::SyncBounds(bounds) => {
                let _ = with_ui_tab(hwnd_key, |tab| {
                    for (node, x, y, w, h, visible, clip) in bounds {
                        if let Some(mp) = tab.media_players.get(&node) {
                            mp.sync_bounds_clipped(x, y, w, h, visible, clip);
                        }
                    }
                });
            }
            MediaUiOp::EnterPip(node) => {
                let _ = with_ui_tab_mut(hwnd_key, |tab| {
                    if let Some(mp) = tab.media_players.get_mut(&node) {
                        let _ = mp.enter_pip();
                    }
                });
            }
            MediaUiOp::ExitPip(node) => {
                let _ = with_ui_tab_mut(hwnd_key, |tab| {
                    if let Some(mp) = tab.media_players.get_mut(&node) {
                        mp.exit_pip();
                    }
                });
            }
            MediaUiOp::Remove(node) => {
                let old = with_ui_tab_mut(hwnd_key, |tab| {
                    tab.media_meta.remove(&node);
                    tab.pending_mse_events.remove(&node);
                    let removed = tab.media_players.remove(&node);
                    if let Some(ref prev) = removed {
                        tab.detach_player_visual(node, prev);
                    }
                    removed
                })
                .flatten();
                if let Some(mut mp) = old {
                    mp.shutdown();
                }
            }
            MediaUiOp::ShutdownAll => {
                let drained: Vec<MediaPlayer> = with_ui_tab_mut(hwnd_key, |tab| {
                    tab.media_meta.clear();
                    tab.pending_mse_events.clear();
                    tab.attached_video_visuals.clear();
                    let surface = tab.gpu_surface.as_ref();
                    tab.media_players
                        .drain()
                        .map(|(_, mp)| {
                            if let (Some(surface), Some(vis)) = (surface, mp.video_visual()) {
                                let _ = surface.detach_child_visual(vis);
                            }
                            mp
                        })
                        .collect()
                })
                .unwrap_or_default();
                for mut mp in drained {
                    mp.shutdown();
                }
            }
        }
    }
    if !error_snaps.is_empty() {
        if let Some(tx) = worker_tx {
            let _ = tx.send(WorkerCmd::MediaSnaps {
                hwnd_key,
                snaps: error_snaps,
            });
        }
    }
}

#[allow(dead_code)]
pub fn poll_ui_media(worker_tx: &mpsc::Sender<WorkerCmd>) -> bool {
    MSE_WAKE_POSTED.store(false, Ordering::SeqCst);
    let mut updates: Vec<(isize, Vec<MediaUiSnap>)> = Vec::new();
    let _ = UI_TABS.try_with(|m| {
        let Ok(mut map) = m.try_borrow_mut() else {
            return;
        };
        for (&hwnd_key, tab) in map.iter_mut() {
            if tab.media_players.is_empty() {
                continue;
            }
            let mut snaps = Vec::with_capacity(tab.media_players.len());
            for (&node, mp) in tab.media_players.iter_mut() {
                let meta = tab.media_meta.get(&node).copied().unwrap_or_default();
                let mediaitem_set = mp.take_mediaitem_set();
                let first_frame_ready = mp.take_first_frame_ready();
                if mediaitem_set {
                    mp.set_mute(meta.muted);
                    mp.set_volume(meta.volume);
                    mp.set_rate(meta.rate);
                }
                if (mediaitem_set || first_frame_ready) && meta.has_video {
                    mp.update_video();
                    if let Some(surface) = tab.gpu_surface.as_ref() {
                        let vgen = surface.visual_gen();
                        if vgen != 0 && tab.attached_video_visuals.get(&node) != Some(&vgen) {
                            if mp.attach_dcomp_surface(surface) {
                                tab.attached_video_visuals.insert(node, vgen);
                            }
                        }
                    }
                }
                let mut mse_events = tab
                    .pending_mse_events
                    .remove(&node)
                    .unwrap_or_default();
                mse_events.extend(mp.mse_pump_and_take_events());
                let pip_closed = mp.poll_pip_closed();
                let has_error = mp.has_error();
                let mut ended = mp.is_ended();
                let mut playing = mp.is_playing();
                let mut paused = mp.is_paused();
                if ended && meta.loop_on && !has_error {
                    mp.seek(0.0);
                    mp.play();
                    ended = false;
                    playing = true;
                    paused = false;
                }
                let (video_width, video_height) = if meta.has_video && !has_error {
                    mp.native_size()
                } else {
                    (0, 0)
                };
                snaps.push(MediaUiSnap {
                    node,
                    playing,
                    paused,
                    ended,
                    has_error,
                    current_time: mp.position_secs(),
                    duration: mp.duration_secs(),
                    muted: meta.muted,
                    pip_closed,
                    video_width,
                    video_height,
                    ready_state: mp.ready_state(),
                    network_state: mp.network_state(),
                    buffered: mp.buffered_ranges(),
                    seekable: mp.seekable_ranges(),
                    time_updated: mp.take_time_update(),
                    mse_events,
                });
            }
            if !snaps.is_empty() {
                updates.push((hwnd_key, snaps));
            }
        }
    });
    let any_active = !updates.is_empty();
    for (hwnd_key, snaps) in updates {
        let _ = worker_tx.send(WorkerCmd::MediaSnaps { hwnd_key, snaps });
    }
    any_active
}

#[allow(dead_code)]
pub unsafe fn blit_pbgra_to_dc(
    dc: HDC,
    dst_w: i32,
    dst_h: i32,
    src_w: u32,
    src_h: u32,
    pbgra: &[u8],
) {
    if dst_w <= 0
        || dst_h <= 0
        || src_w == 0
        || src_h == 0
        || src_w > i32::MAX as u32
        || src_h > i32::MAX as u32
    {
        return;
    }
    let Some(expected) = (src_w as usize)
        .checked_mul(src_h as usize)
        .and_then(|n| n.checked_mul(4))
    else {
        return;
    };
    if pbgra.len() < expected {
        return;
    }
    let bi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: src_w as i32,
            biHeight: -(src_h as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    if dst_w as u32 == src_w && dst_h as u32 == src_h {
        SetDIBitsToDevice(
            dc,
            0,
            0,
            src_w,
            src_h,
            0,
            0,
            0,
            src_h,
            pbgra.as_ptr().cast(),
            &bi,
            DIB_RGB_COLORS,
        );
    } else {
        let _ = SetStretchBltMode(dc, HALFTONE);
        let _ = SetBrushOrgEx(dc, 0, 0, None);
        StretchDIBits(
            dc,
            0,
            0,
            dst_w,
            dst_h,
            0,
            0,
            src_w as i32,
            src_h as i32,
            Some(pbgra.as_ptr().cast()),
            &bi,
            DIB_RGB_COLORS,
            SRCCOPY,
        );
    }
}

fn ui_tab_hwnd(hwnd_key: isize) -> Option<HWND> {
    with_ui_tab(hwnd_key, |t| t.hwnd)
}

fn cursor_over_visible_hwnd(hwnd: HWND) -> bool {
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() {
            return false;
        }
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_err() {
            return false;
        }
        if !ScreenToClient(hwnd, &mut pt).as_bool() {
            return false;
        }
        let mut rc = RECT::default();
        if GetClientRect(hwnd, &mut rc).is_err() {
            return false;
        }
        pt.x >= rc.left && pt.x < rc.right && pt.y >= rc.top && pt.y < rc.bottom
    }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn run_context_menu(
    hwnd_key: isize,
    screen_x: i32,
    screen_y: i32,
    items: &[MenuEntry],
    paste_cmd_id: Option<usize>,
    worker_tx: Option<&mpsc::Sender<WorkerCmd>>,
) {
    let Some(hwnd) = ui_tab_hwnd(hwnd_key) else {
        return;
    };
    let Ok(menu) = (unsafe { CreatePopupMenu() }) else {
        return;
    };
    let mut titles: Vec<Vec<u16>> = Vec::with_capacity(items.len());
    for item in items {
        if item.separator {
            unsafe {
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            }
        } else {
            titles.push(to_wide_null(&item.label));
            let mut flags = MF_STRING;
            if !item.enabled {
                flags |= MF_GRAYED;
            }
            if item.checked {
                flags |= MF_CHECKED;
            }
            unsafe {
                let _ = AppendMenuW(
                    menu,
                    flags,
                    item.id,
                    PCWSTR(titles.last().unwrap().as_ptr()),
                );
            }
        }
    }
    let cmd = unsafe {
        TrackPopupMenu(
            menu,
            TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
            screen_x,
            screen_y,
            None,
            hwnd,
            None,
        )
    }
    .0 as usize;
    unsafe {
        let _ = DestroyMenu(menu);
    }
    if cmd != 0 {
        let clip_text = (paste_cmd_id == Some(cmd)).then(|| crate::clip_text(hwnd));
        if let Some(tx) = worker_tx {
            let _ = tx.send(WorkerCmd::Input {
                hwnd_key,
                ev: InputEvent::ContextMenuChoice {
                    cmd_id: cmd,
                    clip_text,
                },
            });
        }
    }
}

fn run_select_menu(
    hwnd_key: isize,
    node: NodeId,
    screen_x: i32,
    screen_y: i32,
    options: &[(String, bool)],
    selected: usize,
    worker_tx: Option<&mpsc::Sender<WorkerCmd>>,
) {
    let Some(hwnd) = ui_tab_hwnd(hwnd_key) else {
        return;
    };
    unsafe {
        let _ = ReleaseCapture();
    }
    let Ok(menu) = (unsafe { CreatePopupMenu() }) else {
        return;
    };
    let mut titles: Vec<Vec<u16>> = Vec::with_capacity(options.len());
    for (idx, (label, disabled)) in options.iter().enumerate() {
        titles.push(to_wide_null(label));
        let mut flags = MF_STRING;
        if *disabled {
            flags |= MF_GRAYED;
        }
        if idx == selected {
            flags |= MF_CHECKED;
        }
        let cmd_id = if *disabled { 0 } else { idx + 1 };
        unsafe {
            let _ = AppendMenuW(
                menu,
                flags,
                cmd_id,
                PCWSTR(titles.last().unwrap().as_ptr()),
            );
        }
    }
    let chosen = unsafe {
        TrackPopupMenu(
            menu,
            TPM_LEFTALIGN | TPM_TOPALIGN | TPM_RETURNCMD | TPM_NONOTIFY,
            screen_x,
            screen_y,
            None,
            hwnd,
            None,
        )
    }
    .0 as usize;
    unsafe {
        let _ = DestroyMenu(menu);
    }
    if chosen > 0 {
        let index = chosen - 1;
        if options.get(index).is_some_and(|(_, disabled)| !*disabled) {
            if let Some(tx) = worker_tx {
                let _ = tx.send(WorkerCmd::Input {
                    hwnd_key,
                    ev: InputEvent::SelectChoice { node, index },
                });
            }
        }
    }
}

fn run_open_file_dialog(
    hwnd_key: isize,
    node: NodeId,
    multiple: bool,
    worker_tx: Option<&mpsc::Sender<WorkerCmd>>,
) {
    let Some(hwnd) = ui_tab_hwnd(hwnd_key) else {
        return;
    };
    let paths = pick_open_files_dialog(hwnd, multiple);
    if paths.is_empty() {
        return;
    }
    let mut files = Vec::new();
    for p in paths {
        let Ok(meta) = std::fs::metadata(&p) else {
            continue;
        };
        if !meta.is_file() || meta.len() > MAX_PICKED_FILE_BYTES {
            continue;
        }
        let Ok(bytes) = std::fs::read(&p) else {
            continue;
        };
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "file".into());
        let mime = infer_mime_from_path(&p).to_string();
        files.push((name, mime, bytes));
    }
    if !files.is_empty() {
        if let Some(tx) = worker_tx {
            let _ = tx.send(WorkerCmd::Input {
                hwnd_key,
                ev: InputEvent::FilePickerResult { node, files },
            });
        }
    }
}

fn run_color_dialog(
    hwnd_key: isize,
    node: NodeId,
    current_rgb: u32,
    worker_tx: Option<&mpsc::Sender<WorkerCmd>>,
) {
    let Some(hwnd) = ui_tab_hwnd(hwnd_key) else {
        return;
    };
    let Some(color) = pick_color_dialog(hwnd, current_rgb) else {
        return;
    };
    if let Some(tx) = worker_tx {
        let _ = tx.send(WorkerCmd::Input {
            hwnd_key,
            ev: InputEvent::ColorPickerResult { node, color },
        });
    }
}

fn run_save_page_dialog(hwnd_key: isize, suggested_name: &str, html: &str) {
    let raw = main_hwnd_raw();
    let owner = if raw != 0 {
        HWND(raw as _)
    } else {
        ui_tab_hwnd(hwnd_key).unwrap_or_default()
    };
    if let Some(path) = pick_save_html_dialog(owner, suggested_name) {
        let _ = std::fs::write(path, html.as_bytes());
    }
}

fn run_print_dialog(
    hwnd_key: isize,
    pages: &[DisplayList],
    webfonts: &(u64, Arc<[Arc<[u8]>]>),
) {
    if pages.is_empty() {
        return;
    }
    let raw = main_hwnd_raw();
    let owner = if raw != 0 {
        HWND(raw as _)
    } else {
        ui_tab_hwnd(hwnd_key).unwrap_or_default()
    };
    let title_str = with_ui_tab(hwnd_key, |t| t.url.clone())
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| "Madify".to_string());
    unsafe {
        let mut pd = PRINTDLGW::default();
        pd.lStructSize = std::mem::size_of::<PRINTDLGW>() as u32;
        pd.hwndOwner = owner;
        pd.Flags = PD_RETURNDC | PD_NOSELECTION | PD_NOPAGENUMS | PD_USEDEVMODECOPIESANDCOLLATE;
        if !PrintDlgW(&mut pd).as_bool() || pd.hDC.is_invalid() {
            return;
        }
        let pdc = pd.hDC;
        let title_w = to_wide_null(&title_str);
        let di = DocInfoW {
            cb_size: std::mem::size_of::<DocInfoW>() as i32,
            doc_name: title_w.as_ptr(),
            output: std::ptr::null(),
            datatype: std::ptr::null(),
            fw_type: 0,
        };
        if StartDocW(pdc, &di) > 0 {
            let pw = GetDeviceCaps(Some(pdc), HORZRES).max(1);
            let ph = GetDeviceCaps(Some(pdc), VERTRES).max(1);
            let wf = Some((webfonts.0, webfonts.1.as_ref()));
            for dl in pages {
                if StartPage(pdc) <= 0 {
                    break;
                }
                let vw = dl.width.max(1);
                let vh = dl.height.max(1);
                let scale = (pw as f32 / vw as f32).min(ph as f32 / vh as f32);
                let dst_w = (vw as f32 * scale).round().max(1.0) as i32;
                let dst_h = (vh as f32 * scale).round().max(1.0) as i32;
                if let Some((bw, bh, pbgra)) = gpu::render_display_list_to_pbgra(dl, wf) {
                    blit_pbgra_to_dc(pdc, dst_w, dst_h, bw, bh, &pbgra);
                }
                let _ = EndPage(pdc);
            }
            let _ = EndDoc(pdc);
        }
        let _ = DeleteDC(pdc);
    }
}

fn pick_open_files_dialog(owner: HWND, multiple: bool) -> Vec<PathBuf> {
    let filter: Vec<u16> = "All Files (*.*)\0*.*\0\0".encode_utf16().collect();
    let mut buf = vec![0u16; 32_768];
    let mut ofn = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        lpstrFile: PWSTR(buf.as_mut_ptr()),
        nMaxFile: buf.len() as u32,
        Flags: OFN_FILEMUSTEXIST
            | OFN_PATHMUSTEXIST
            | OFN_NOCHANGEDIR
            | OFN_EXPLORER
            | if multiple {
                OFN_ALLOWMULTISELECT
            } else {
                Default::default()
            },
        ..Default::default()
    };
    if !unsafe { GetOpenFileNameW(&mut ofn) }.as_bool() {
        return Vec::new();
    }
    let mut parts = Vec::new();
    let mut start = 0usize;
    while start < buf.len() {
        let end = buf[start..].iter().position(|&c| c == 0).unwrap_or(0);
        if end == 0 {
            break;
        }
        parts.push(String::from_utf16_lossy(&buf[start..start + end]));
        start += end + 1;
    }
    match parts.len() {
        0 => Vec::new(),
        1 => vec![PathBuf::from(&parts[0])],
        _ => {
            let dir = PathBuf::from(&parts[0]);
            parts[1..].iter().map(|f| dir.join(f)).collect()
        }
    }
}

fn pick_save_html_dialog(owner: HWND, suggested_name: &str) -> Option<PathBuf> {
    let filter: Vec<u16> = "HTML (*.html)\0*.html\0All Files (*.*)\0*.*\0\0"
        .encode_utf16()
        .collect();
    let def_ext: Vec<u16> = "html\0".encode_utf16().collect();
    let mut buf = vec![0u16; 4096];
    let init: Vec<u16> = suggested_name.encode_utf16().collect();
    let copy_len = init.len().min(buf.len() - 1);
    buf[..copy_len].copy_from_slice(&init[..copy_len]);
    let mut ofn = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        lpstrFile: PWSTR(buf.as_mut_ptr()),
        nMaxFile: buf.len() as u32,
        lpstrDefExt: PCWSTR(def_ext.as_ptr()),
        Flags: OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    if !unsafe { GetSaveFileNameW(&mut ofn) }.as_bool() {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let path_str = String::from_utf16_lossy(&buf[..end]);
    (!path_str.is_empty()).then(|| PathBuf::from(path_str))
}

fn pick_color_dialog(owner: HWND, current_rgb: u32) -> Option<String> {
    let init_r = (current_rgb >> 16) & 0xff;
    let init_g = (current_rgb >> 8) & 0xff;
    let init_b = current_rgb & 0xff;
    let mut cust = [COLORREF(0x00ff_ffff); 16];
    let mut cc = CHOOSECOLORW {
        lStructSize: std::mem::size_of::<CHOOSECOLORW>() as u32,
        hwndOwner: owner,
        rgbResult: COLORREF(init_r | (init_g << 8) | (init_b << 16)),
        lpCustColors: cust.as_mut_ptr(),
        Flags: CC_FULLOPEN | CC_RGBINIT,
        ..Default::default()
    };
    if !unsafe { ChooseColorW(&mut cc) }.as_bool() {
        return None;
    }
    let v = cc.rgbResult.0;
    let r = v & 0xff;
    let g = (v >> 8) & 0xff;
    let b = (v >> 16) & 0xff;
    Some(format!("#{r:02x}{g:02x}{b:02x}"))
}

fn mime_to_ext_hint(mime: &str) -> &str {
    let base = mime.split(';').next().unwrap_or("").trim();
    if !base.contains('/') {
        return if base.is_empty() { "mp4" } else { base };
    }
    if base.eq_ignore_ascii_case("video/mp4") {
        "mp4"
    } else if base.eq_ignore_ascii_case("video/webm") {
        "webm"
    } else if base.eq_ignore_ascii_case("video/ogg") {
        "ogv"
    } else if base.eq_ignore_ascii_case("video/quicktime") {
        "mov"
    } else if base.eq_ignore_ascii_case("audio/mpeg") || base.eq_ignore_ascii_case("audio/mp3") {
        "mp3"
    } else if base.eq_ignore_ascii_case("audio/wav") || base.eq_ignore_ascii_case("audio/x-wav") {
        "wav"
    } else if base.eq_ignore_ascii_case("audio/ogg") {
        "ogg"
    } else if base.eq_ignore_ascii_case("audio/flac") {
        "flac"
    } else if base.eq_ignore_ascii_case("audio/aac") {
        "aac"
    } else if base.eq_ignore_ascii_case("audio/mp4") {
        "m4a"
    } else if base.eq_ignore_ascii_case("audio/webm") {
        "weba"
    } else {
        "bin"
    }
}

fn infer_mime_from_path(p: &Path) -> &'static str {
    let ext = p
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "txt" | "log" | "md" => "text/plain",
        "html" | "htm" => "text/html",
        "css" => "text/css",
        "js" | "mjs" => "text/javascript",
        "json" => "application/json",
        "xml" => "application/xml",
        "csv" => "text/csv",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coalesce_worker_cmds_merges_mousemove_wheel_resize_and_preserves_clicks() {
        let m0 = InputMods::default();
        let m_shift = InputMods {
            shift: true,
            ..Default::default()
        };
        let mut cmds = vec![
            WorkerCmd::Input {
                hwnd_key: 1,
                ev: InputEvent::MouseMove {
                    x: 10,
                    y: 20,
                    lbutton: false,
                    mods: m0,
                    dpi: 96,
                },
            },
            WorkerCmd::Input {
                hwnd_key: 1,
                ev: InputEvent::MouseMove {
                    x: 30,
                    y: 40,
                    lbutton: true,
                    mods: m_shift,
                    dpi: 120,
                },
            },
            WorkerCmd::Input {
                hwnd_key: 1,
                ev: InputEvent::LButtonDown {
                    x: 30,
                    y: 40,
                    mods: m_shift,
                    dpi: 120,
                },
            },
            WorkerCmd::Input {
                hwnd_key: 1,
                ev: InputEvent::MouseMove {
                    x: 50,
                    y: 60,
                    lbutton: true,
                    mods: m_shift,
                    dpi: 120,
                },
            },
            WorkerCmd::Input {
                hwnd_key: 2,
                ev: InputEvent::MouseMove {
                    x: 70,
                    y: 80,
                    lbutton: false,
                    mods: m0,
                    dpi: 96,
                },
            },
            WorkerCmd::Input {
                hwnd_key: 1,
                ev: InputEvent::Resize {
                    w: 800,
                    h: 600,
                    dpi: 96,
                },
            },
            WorkerCmd::Input {
                hwnd_key: 1,
                ev: InputEvent::Resize {
                    w: 1280,
                    h: 720,
                    dpi: 120,
                },
            },
            WorkerCmd::Input {
                hwnd_key: 1,
                ev: InputEvent::KeyDown {
                    vk: 0x41,
                    lparam: 0,
                    mods: m0,
                    dpi: 120,
                    paste_text: None,
                },
            },
            WorkerCmd::Input {
                hwnd_key: 1,
                ev: InputEvent::Resize {
                    w: 1440,
                    h: 900,
                    dpi: 120,
                },
            },
            WorkerCmd::Input {
                hwnd_key: 1,
                ev: InputEvent::Wheel {
                    x: 1,
                    y: 2,
                    delta: 120,
                    mods: m0,
                    dpi: 96,
                },
            },
            WorkerCmd::Input {
                hwnd_key: 1,
                ev: InputEvent::Wheel {
                    x: 3,
                    y: 4,
                    delta: 240,
                    mods: m_shift,
                    dpi: 120,
                },
            },
            WorkerCmd::Input {
                hwnd_key: 1,
                ev: InputEvent::HWheel {
                    x: 5,
                    y: 6,
                    delta: -60,
                    mods: m0,
                    dpi: 96,
                },
            },
            WorkerCmd::Input {
                hwnd_key: 1,
                ev: InputEvent::HWheel {
                    x: 7,
                    y: 8,
                    delta: -120,
                    mods: m_shift,
                    dpi: 120,
                },
            },
            WorkerCmd::WakeNet,
            WorkerCmd::WakeNet,
            WorkerCmd::PageOp {
                hwnd_key: 1,
                cmd: PageCmd::Navigate("https://example.com".into()),
            },
            WorkerCmd::WakeNet,
        ];

        coalesce_worker_cmds(&mut cmds);
        assert_eq!(cmds.len(), 11);

        assert!(matches!(
            &cmds[0],
            WorkerCmd::Input {
                hwnd_key: 1,
                ev: InputEvent::MouseMove {
                    x: 30,
                    y: 40,
                    lbutton: true,
                    mods,
                    dpi: 120,
                }
            } if *mods == m_shift
        ));
        assert!(matches!(
            &cmds[1],
            WorkerCmd::Input {
                hwnd_key: 1,
                ev: InputEvent::LButtonDown { x: 30, y: 40, .. }
            }
        ));
        assert!(matches!(
            &cmds[2],
            WorkerCmd::Input {
                hwnd_key: 1,
                ev: InputEvent::MouseMove { x: 50, y: 60, .. }
            }
        ));
        assert!(matches!(
            &cmds[3],
            WorkerCmd::Input {
                hwnd_key: 2,
                ev: InputEvent::MouseMove { x: 70, y: 80, .. }
            }
        ));
        assert!(matches!(
            &cmds[4],
            WorkerCmd::Input {
                hwnd_key: 1,
                ev: InputEvent::Resize {
                    w: 1280,
                    h: 720,
                    dpi: 120,
                }
            }
        ));
        assert!(matches!(
            &cmds[5],
            WorkerCmd::Input {
                hwnd_key: 1,
                ev: InputEvent::KeyDown { vk: 0x41, .. }
            }
        ));
        assert!(matches!(
            &cmds[6],
            WorkerCmd::Input {
                hwnd_key: 1,
                ev: InputEvent::Resize {
                    w: 1440,
                    h: 900,
                    dpi: 120,
                }
            }
        ));
        assert!(matches!(
            &cmds[7],
            WorkerCmd::Input {
                hwnd_key: 1,
                ev: InputEvent::Wheel {
                    x: 3,
                    y: 4,
                    delta: 360,
                    mods,
                    dpi: 120,
                }
            } if *mods == m_shift
        ));
        assert!(matches!(
            &cmds[8],
            WorkerCmd::Input {
                hwnd_key: 1,
                ev: InputEvent::HWheel {
                    x: 7,
                    y: 8,
                    delta: -180,
                    mods,
                    dpi: 120,
                }
            } if *mods == m_shift
        ));
        assert!(matches!(&cmds[9], WorkerCmd::WakeNet));
        assert!(matches!(
            &cmds[10],
            WorkerCmd::PageOp {
                hwnd_key: 1,
                cmd: PageCmd::Navigate(u)
            } if u.as_str() == "https://example.com"
        ));
    }

    #[test]
    fn shared_blobs_and_memory_report_round_trip() {
        let u1 = "blob:https://bridge-test.local/1111".to_string();
        let u2 = "blob:https://bridge-test.local/2222".to_string();
        set_shared_blob(u1.clone(), vec![1, 2, 3], "text/plain".into());
        set_shared_blob(u2.clone(), vec![4, 5], "application/octet-stream".into());

        assert_eq!(
            get_shared_blob(&u1),
            Some((vec![1, 2, 3], "text/plain".to_string()))
        );
        assert_eq!(
            get_shared_blob("blob:https://bridge-test.local/1111#frag"),
            Some((vec![1, 2, 3], "text/plain".to_string()))
        );
        assert_eq!(
            get_shared_blob(&u2),
            Some((vec![4, 5], "application/octet-stream".to_string()))
        );

        remove_shared_blobs(&[u1.clone()]);
        assert_eq!(get_shared_blob(&u1), None);
        assert_eq!(
            get_shared_blob(&u2),
            Some((vec![4, 5], "application/octet-stream".to_string()))
        );
        remove_shared_blobs(&[u2.clone()]);
        assert_eq!(get_shared_blob(&u2), None);

        let rows = vec![("Tab A".to_string(), 1024u64), ("Tab B".to_string(), 4096u64)];
        set_shared_memory_report(rows.clone());
        assert_eq!(get_shared_memory_report(), rows);
        set_shared_memory_report(Vec::new());
        assert!(get_shared_memory_report().is_empty());
    }

    #[test]
    fn release_tab_surface_clears_committed_and_is_idempotent() {
        let hwnd = HWND(0x1234usize as *mut _);
        let key = hwnd.0 as isize;
        register_ui_tab(hwnd, 42, 0x00ff_ffff);
        let empty_fonts: Arc<[Arc<[u8]>]> = Arc::from(Vec::new());
        let frame = CommittedFrame {
            display_list: Arc::new(DisplayList::empty(320, 240, 0xffff_ffff)),
            webfonts: (0, empty_fonts),
        };
        with_ui_tab_mut(key, |tab| {
            tab.committed = Some(frame);
            tab.last_surface_size = (320, 240);
        });
        release_tab_surface(hwnd.0 as usize);
        let cleared = with_ui_tab(key, |tab| {
            tab.gpu_surface.is_none()
                && tab.committed.is_none()
                && tab.last_surface_size == (0, 0)
        });
        assert_eq!(cleared, Some(true));
        release_tab_surface(hwnd.0 as usize);
        release_tab_surface(0);
        remove_ui_tab(key);
    }
}
