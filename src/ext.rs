//! Ekstensi di aplikasi: daftar, tombol di toolbar, jendela kecil, dan halaman Ekstensi.
use super::ui::*;
use super::*;
use crate::crx::{self, Info};
use crate::engine::POP_ID;
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND};

fn yes() -> bool {
    true
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Saved {
    id: String,
    on: bool,
    /// Sudah dihapus pengguna, tetapi mesin web belum sempat melepasnya.
    #[serde(default)]
    gone: bool,
    /// Ikonnya tampil di toolbar atas. Ekstensi lama (tanpa field ini) ikut tampil.
    #[serde(default = "yes")]
    pin: bool,
    /// Lihat `Ext::stale`. Disimpan supaya tidak hilang bila Madify ditutup sebelum ada situs dibuka.
    #[serde(default)]
    stale: bool,
}

pub struct Ext {
    pub(super) id: String,
    pub(super) on: bool,
    pub(super) gone: bool,
    pub(super) pin: bool,
    pub(super) info: Info,
    icon: Option<Image>,
    dyn_icons: std::collections::HashMap<String, Option<Image>>,
    /// Dimuat dari folder pengembang, jadi bisa dimuat ulang.
    dev: bool,
    /// Isi foldernya sudah diganti, tetapi mesin web belum memuatnya lagi.
    stale: bool,
}

/// Jendela kecil milik tombol ekstensi.
pub struct ExtPop {
    hwnd: HWND,
    url: String,
    pub(super) view: Option<View>,
    right: i32,
    top: i32,
}

impl Drop for ExtPop {
    fn drop(&mut self) {
        self.view = None;
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }
}

pub(super) const SWITCH: u8 = 1;
pub(super) const REMOVE: u8 = 2;
pub(super) const INSTALL: u8 = 3;
pub(super) const SHOP: u8 = 4;
pub(super) const PUZZLE: u8 = 5;
pub(super) const OPTIONS: u8 = 6;
/// Klik ikon ekstensi di toolbar: buka jendela kecilnya.
pub(super) const OPEN: u8 = 7;
/// Sematkan / lepas ikon ekstensi dari toolbar.
pub(super) const PIN: u8 = 8;
/// Pasang dari berkas `.crx` di komputer.
pub(super) const LOAD: u8 = 9;
/// Ambil ulang ekstensi dari folder pengembangnya.
pub(super) const RELOAD: u8 = 10;

fn pick_icon_variant<'a>(val: &'a serde_json::Value, target_px: u32) -> Option<&'a serde_json::Value> {
    let map = val.as_object()?;
    if map.contains_key("width") && map.contains_key("height") {
        return Some(val);
    }
    let mut best_ge: Option<(u32, &'a serde_json::Value)> = None;
    let mut best_any: Option<(u32, &'a serde_json::Value)> = None;
    for (k, v) in map {
        let Ok(sz) = k.parse::<u32>() else { continue };
        if sz >= target_px && best_ge.is_none_or(|(b, _)| sz < b) {
            best_ge = Some((sz, v));
        }
        if best_any.is_none_or(|(b, _)| sz > b) {
            best_any = Some((sz, v));
        }
    }
    best_ge.or(best_any).map(|(_, v)| v)
}

fn decode_action_icon(
    rt: &crate::web::ext_runtime::ExtRuntime,
    ext_id: &str,
    val: &serde_json::Value,
    target_px: u32,
) -> Option<Image> {
    if let Some(p) = val.get("path") {
        let path_str = p
            .as_str()
            .or_else(|| pick_icon_variant(p, target_px).and_then(|v| v.as_str()))
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        let rel = path_str.trim_start_matches('/');
        let (bytes, mime) = rt.read_file(ext_id, rel)?;
        return Image::from_web_bytes(&bytes, mime);
    }
    if let Some(d) = val.get("imageData") {
        let img_obj = pick_icon_variant(d, target_px)?;
        let w = img_obj.get("width").and_then(|v| v.as_u64()).filter(|&n| n > 0 && n <= 512)? as u32;
        let h = img_obj.get("height").and_then(|v| v.as_u64()).filter(|&n| n > 0 && n <= 512)? as u32;
        let expected = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
        let data = img_obj.get("data")?.as_array()?;
        if data.len() != expected {
            return None;
        }
        let mut pbgra = Vec::with_capacity(expected);
        for px in data.chunks_exact(4) {
            let r = px[0].as_u64()?.min(255) as u32;
            let g = px[1].as_u64()?.min(255) as u32;
            let b = px[2].as_u64()?.min(255) as u32;
            let a = px[3].as_u64()?.min(255) as u32;
            pbgra.push(((b * a + 127) / 255) as u8);
            pbgra.push(((g * a + 127) / 255) as u8);
            pbgra.push(((r * a + 127) / 255) as u8);
            pbgra.push(a as u8);
        }
        return Image::from_pbgra_owned(w, h, pbgra);
    }
    None
}

impl App {
    pub(super) fn load_exts(&mut self) {
        if self.private {
            return;
        }
        let list: Vec<Saved> = load(&self.dir, "ekstensi.json").unwrap_or_default();
        for s in list {
            // Pembaruan yang sudah diunduh dipasang di sini, selagi mesin web belum menyala.
            if !s.gone {
                let _ = crx::swap(&self.dir, &s.id);
                let _ = crx::adapt(&crx::folder(&self.dir, &s.id), true);
            }
            let info = crx::read(&crx::folder(&self.dir, &s.id));
            let gone = s.gone || info.is_err();
            self.push_ext(s.id, s.on, gone, s.pin, info.unwrap_or_default());
            if let Some(e) = self.exts.last_mut() {
                e.stale = s.stale;
            }
        }
    }

    fn push_ext(&mut self, id: String, on: bool, gone: bool, pin: bool, info: Info) {
        let icon = info.icon.as_deref().and_then(Image::from_file);
        self.exts.retain(|e| e.id != id);
        let dev = crx::source(&self.dir, &id).is_some();
        self.exts.push(Ext {
            id,
            on,
            gone,
            pin,
            info,
            icon,
            dyn_icons: std::collections::HashMap::new(),
            dev,
            stale: false,
        });
    }

    fn save_exts(&mut self) {
        let v: Vec<Saved> = self.exts.iter().map(|e| Saved { id: e.id.clone(), on: e.on, gone: e.gone, pin: e.pin, stale: e.stale }).collect();
        Self::store(&self.dir, &mut self.save_warned, &mut self.modals, "ekstensi.json", &v);
    }

    /// Yang terpasang, dengan nomor urutnya di daftar.
    fn live_exts(&self) -> impl Iterator<Item = (usize, &Ext)> {
        self.exts.iter().enumerate().filter(|(_, e)| !e.gone)
    }

    /// Samakan ekstensi di mesin web dengan daftar kita.
    pub(super) fn sync_exts(&mut self) {
        if self.exts.is_empty() || self.private {
            return;
        }
        let Some(env) = self.env.clone() else { return };
        self.arm_scripts();
        engine::sync_exts_env(
            &env,
            self.exts.iter().map(|e| (e.id.clone(), crx::folder(&self.dir, &e.id), e.on, e.gone)).collect(),
        );
        let old = self.has_stale();
        for e in self.exts.iter_mut().filter(|e| e.stale) {
            e.stale = false;
            if !e.gone {
                engine::reload_ext_env(&env, e.id.clone(), &crx::folder(&self.dir, &e.id), e.on, true);
            }
        }
        self.ext_synced = true;
        if old {
            self.save_exts();
        }
    }

    /// Ada ekstensi yang masih menunggu dimuat lagi oleh mesin web.
    pub(super) fn has_stale(&self) -> bool {
        self.exts.iter().any(|e| e.stale)
    }

    /// Siapkan tab-tab yang menyala supaya pengelola skrip pengguna bisa menjalankan skripnya.
    pub(super) fn arm_scripts(&self) {
        let names: Vec<String> = self.live_exts().filter(|(_, e)| e.on).flat_map(|(_, e)| e.info.worlds.clone()).collect();
        if self.private || names.is_empty() {
            return;
        }
        for v in self.tabs.iter().filter(|t| t.burn.is_none()).filter_map(|t| t.view.as_ref()) {
            v.arm_scripts(&names);
        }
    }

    pub(super) fn ext_job(&mut self, f: impl FnOnce() -> Option<crx::Msg> + Send + 'static) {
        let (tx, hwnd) = (self.ext_tx.clone(), self.hwnd.0 as isize);
        std::thread::spawn(move || {
            if let Some(m) = f() {
                let _ = tx.send(m);
                let _ = unsafe { PostMessageW(Some(HWND(hwnd as _)), WM_EXT, WPARAM(0), LPARAM(0)) };
            }
        });
    }

    /// Cari versi baru ekstensi sekali sehari.
    pub(super) fn refresh_exts(&mut self) {
        let due = self.ext_asked.is_none_or(|t| t.elapsed() > Duration::from_secs(24 * 3600));
        if self.private || !self.set.updates || !due || self.exts.iter().all(|e| e.gone || e.dev) {
            return;
        }
        self.ext_asked = Some(Instant::now());
        let (dir, list) = (self.dir.clone(), self.live_exts().filter(|(_, e)| !e.dev).map(|(_, e)| (e.id.clone(), e.info.clone())).collect::<Vec<_>>());
        self.ext_job(move || {
            list.iter().for_each(|(id, i)| crx::refresh(&dir, id, i));
            None
        });
    }

    pub(super) fn ext_msg(&mut self) {
        while let Ok(m) = self.ext_rx.try_recv() {
            if let crx::Msg::EngineOff = m {
                self.engine_off();
                continue;
            }
            if let crx::Msg::Icon(host) = m {
                self.icons.remove(&host);
                self.read_icons();
                let _ = unsafe { InvalidateRect(Some(self.hwnd), None, false) };
                continue;
            }
            if let crx::Msg::Imported(marks, visits) = m {
                self.imported(marks, visits);
                continue;
            }
            // Selama jendela diperkecil, dialognya akan muncul di luar layar: tunggu sampai dibuka lagi.
            if self.minimized {
                let _ = self.ext_tx.send(m);
                return;
            }
            self.ext_busy = None;
            match m {
                crx::Msg::EngineOff | crx::Msg::Icon(_) | crx::Msg::Imported(..) => {}
                // Sudah terpasang: jangan timpa folder yang sedang dipakai mesin web.
                crx::Msg::Ready(id, _) if self.live_exts().any(|(_, e)| e.id == id) => {
                    crx::discard(&self.dir, &id);
                    self.open_page(Page::Extensions);
                }
                crx::Msg::Ready(id, info) => self.modals.push(Modal::AskExt(id, info)),
                crx::Msg::Fresh(id) => self.fresh_ext(&id),
                crx::Msg::Failed(e) => self.modals.push(Modal::Msg(format!("{}\n\n{e}", tr("Ekstensi tidak bisa dipasang.")))),
            }
        }
    }

    pub(super) fn ext_event(&mut self, ev: ExtEv) {
        match ev {
            ExtEv::Install(id) => {
                let (dir, key) = (self.dir.clone(), id.clone());
                if let Err(e) = crx::swap(&dir, &key) {
                    self.modals.push(Modal::Msg(format!("{}\n\n{e}", tr("Ekstensi tidak bisa dipasang."))));
                    return;
                }
                match crx::read(&crx::folder(&dir, &key)) {
                    Ok(info) => self.push_ext(id, true, false, true, info),
                    Err(e) => return self.modals.push(Modal::Msg(e)),
                }
                self.save_exts();
                self.sync_exts();
            }
            ExtEv::Added(id, r) => {
                let name = self.exts.iter().find(|e| e.id == id).map(|e| e.info.name.clone()).unwrap_or_default();
                match r {
                    Ok(true) if self.needs_restart(&id) => self.modals.push(Modal::AskExtRestart(name)),
                    Ok(true) => self.modals.push(Modal::Msg(trf("{} sudah terpasang. Muat ulang halaman yang sudah terbuka supaya ikut berjalan di sana.", &[&name]))),
                    Ok(false) => {}
                    Err(e) => {
                        self.exts.retain(|e| e.id != id);
                        self.save_exts();
                        let _ = std::fs::remove_dir_all(crx::folder(&self.dir, &id));
                        crx::forget(&self.dir, &id);
                        self.modals.push(Modal::Msg(format!("{} {name}\n\n{e}", tr("Ekstensi tidak bisa dipasang."))));
                    }
                }
            }
            ExtEv::Reloaded(id, r) => {
                let name = self.exts.iter().find(|e| e.id == id).map(|e| e.info.name.clone()).unwrap_or_default();
                self.modals.push(Modal::Msg(match r {
                    Ok(()) => trf("{} sudah dimuat ulang. Muat ulang juga halaman yang sedang terbuka.", &[&name]),
                    Err(e) => format!("{} {name}\n\n{e}", tr("Ekstensi tidak bisa dimuat ulang.")),
                }));
            }
            ExtEv::Gone(id) => {
                self.exts.retain(|e| e.id != id);
                self.save_exts();
                let _ = std::fs::remove_dir_all(crx::folder(&self.dir, &id));
                crx::discard(&self.dir, &id);
                crx::forget(&self.dir, &id);
            }
            ExtEv::Remove(id) => {
                if let Some(e) = self.exts.iter_mut().find(|e| e.id == id) {
                    e.gone = true;
                    e.icon = None;
                }
                self.save_exts();
                self.sync_exts();
            }
            ExtEv::Open(id) => self.open_ext(&id),
            ExtEv::Pin(id) => {
                if let Some(e) = self.exts.iter_mut().find(|e| e.id == id) {
                    e.pin = !e.pin;
                }
                self.save_exts();
            }
            ExtEv::Switch(id) => {
                if let Some(i) = self.exts.iter().position(|e| e.id == id && !e.gone) {
                    self.switch_ext(i);
                }
            }
            ExtEv::Restart => self.restart_engine(),
            ExtEv::Confirm(id) => self.modals.push(Modal::AskExtGone(id)),
            ExtEv::Blur(h) => {
                if self.ext_pop.as_ref().is_some_and(|p| p.hwnd.0 as isize == h) {
                    self.ext_pop = None;
                    self.ext_pop_closed = Some(Instant::now());
                }
            }
            ExtEv::Size(w, h) => self.size_ext(w, h),
        }
    }

    pub(super) fn ext_act(&mut self, i: usize, what: u8) {
        match what {
            INSTALL => {
                if let Some(id) = crx::store_id(&self.cur().url).map(String::from) {
                    self.fetch_ext(id);
                }
            }
            SHOP => self.open_new(crx::STORE),
            PUZZLE => self.modals.push(Modal::ExtMenu),
            LOAD if !self.private => self.modals.push(Modal::LoadMenu),
            LOAD => {}
            OPEN => {
                if let Some(id) = self.exts.get(i).filter(|e| !e.gone).map(|e| e.id.clone()) {
                    self.open_ext(&id);
                }
            }
            _ => {
                let Some(e) = self.exts.get_mut(i).filter(|e| !e.gone) else { return };
                let id = e.id.clone();
                match what {
                    SWITCH => self.switch_ext(i),
                    PIN => {
                        e.pin = !e.pin;
                        self.save_exts();
                    }
                    RELOAD => self.reload_ext(id),
                    REMOVE => self.modals.push(Modal::AskExtGone(id)),
                    OPTIONS => {
                        let u = format!("chrome-extension://{id}/{}", e.info.options);
                        self.open_new(&u);
                    }
                    _ => {}
                }
            }
        }
    }

    /// Unduh dan siapkan sebuah ekstensi lewat jalur internal (bukan unduhan berkas).
    /// Dipakai tombol "Pasang di Madify" dan saat paket `.crx` dicegat dari unduhan.
    pub(super) fn fetch_ext(&mut self, id: String) {
        if self.private || self.live_exts().any(|(_, e)| e.id == id) {
            return self.open_page(Page::Extensions);
        }
        if self.ext_busy.is_some() {
            return;
        }
        self.ext_busy = Some(id.clone());
        let dir = self.dir.clone();
        self.ext_job(move || {
            Some(match crx::fetch(&dir, &id, true) {
                Ok(i) => crx::Msg::Ready(id, i),
                Err(e) => crx::Msg::Failed(e),
            })
        });
    }

    /// Pasang dari berkas `.crx` pilihan pengguna, satu pemasangan setiap kali.
    pub(super) fn open_crx(&mut self, path: PathBuf) {
        if self.private || self.ext_busy.is_some() {
            return;
        }
        self.ext_busy = Some(String::new()); // id-nya baru diketahui setelah berkas dibaca
        let dir = self.dir.clone();
        self.ext_job(move || {
            Some(match crx::open_file(&dir, &path) {
                Ok((id, info)) => crx::Msg::Ready(id, info),
                Err(e) => crx::Msg::Failed(e),
            })
        });
    }

    /// Muat ekstensi yang sedang dikembangkan dari foldernya.
    pub(super) fn open_ext_folder(&mut self, path: PathBuf) {
        if self.private || self.ext_busy.is_some() {
            return;
        }
        self.ext_busy = Some(String::new());
        let (dir, have) = (self.dir.clone(), self.exts.iter().map(|e| e.id.clone()).collect::<Vec<_>>());
        self.ext_job(move || {
            Some(match crx::open_folder(&dir, &path, &have) {
                Ok((id, info)) => crx::Msg::Ready(id, info),
                Err(e) => crx::Msg::Failed(e),
            })
        });
    }

    fn reload_ext(&mut self, id: String) {
        if self.private || self.ext_busy.is_some() {
            return;
        }
        self.ext_busy = Some(id.clone());
        let dir = self.dir.clone();
        self.ext_job(move || {
            Some(match crx::reload(&dir, &id) {
                Ok(()) => crx::Msg::Fresh(id),
                Err(e) => crx::Msg::Failed(e),
            })
        });
    }

    /// Salinan baru dari folder pengembang siap: tukar foldernya, lalu minta mesin web memuatnya lagi.
    fn fresh_ext(&mut self, id: &str) {
        let Some(i) = self.exts.iter().position(|e| e.id == id && !e.gone) else { return crx::discard(&self.dir, id) };
        self.ext_pop = None;
        let folder = crx::folder(&self.dir, id);
        match crx::swap(&self.dir, id).map_err(|e| e.to_string()).and_then(|_| crx::read(&folder)) {
            Ok(info) => {
                let e = &mut self.exts[i];
                e.icon = info.icon.as_deref().and_then(Image::from_file);
                e.dyn_icons.clear();
                e.info = info;
            }
            Err(e) => return self.modals.push(Modal::Msg(format!("{}\n\n{e}", tr("Ekstensi tidak bisa dimuat ulang.")))),
        }
        match self.env.clone() {
            Some(env) => engine::reload_ext_env(&env, id.into(), &folder, self.exts[i].on, false),
            None => {
                crx::nudge(&folder);
                self.exts[i].stale = true;
                self.save_exts();
                self.ext_event(ExtEv::Reloaded(id.into(), Ok(())));
            }
        }
    }

    fn switch_ext(&mut self, i: usize) {
        self.exts[i].on ^= true;
        let (id, on, name) = (self.exts[i].id.clone(), self.exts[i].on, self.exts[i].info.name.clone());
        self.save_exts();
        self.sync_exts();
        if on && self.needs_restart(&id) {
            self.modals.push(Modal::AskExtRestart(name));
        }
    }

    /// Ekstensi yang diberi izin mengambil suara tab: yang terakhir dipasang di antara yang memintanya.
    pub(super) fn want_grab(&self) -> String {
        self.live_exts().filter(|(_, e)| e.on && e.info.captures()).last().map(|(_, e)| e.id.clone()).unwrap_or_default()
    }

    fn needs_restart(&self, _id: &str) -> bool {
        false
    }

    pub(super) fn open_ext(&mut self, id: &str) {
        if self.ext_pop_closed.is_some_and(|t| t.elapsed() < Duration::from_millis(250)) {
            self.ext_pop_closed = None;
            return;
        }
        let Some((on, info_click, info_popup, info_options)) = self
            .exts
            .iter()
            .find(|e| e.id == id && !e.gone)
            .map(|e| (e.on, e.info.click, e.info.popup.clone(), e.info.options.clone()))
        else {
            return;
        };
        if !on {
            return self.open_page(Page::Extensions);
        }
        if self.env.is_some() && !self.ext_synced {
            self.sync_exts();
        }
        let tid = self.tabs.get(self.active).map_or(0, |t| t.id);
        let tab_opt = (tid != 0).then_some(tid);
        if let Some(env) = self.env.as_ref() {
            if self.ext_synced && !env.ext.ext_action_enabled(id, tab_opt) {
                return;
            }
            if tid != 0 {
                env.ext.grant_active_tab(id, tid);
            }
        }
        let rt_popup = engine::ext_popup(id, Some(tid));
        let has_bg = engine::ext_has_bg_action(id);
        let click = match &rt_popup {
            Some(p) => p.is_empty() && has_bg,
            None => info_click,
        };
        if click {
            if self.env.is_none() {
                self.pending_ext_click = Some(id.to_string());
                if !self.env_creating {
                    self.env_creating = true;
                    if let Err(e) = self.start_env() {
                        self.pending_ext_click = None;
                        self.env_failed(&e);
                    }
                }
                return;
            }
            engine::dispatch_action_click(id, tid);
            return;
        }
        let popup_path = rt_popup.unwrap_or(info_popup);
        let page = if popup_path.is_empty() { info_options } else { popup_path.clone() };
        if page.is_empty() {
            return self.open_page(Page::Extensions);
        }
        let url = format!("chrome-extension://{id}/{page}");
        let env = self.env.clone().filter(|_| !popup_path.is_empty());
        let Some(env) = env else { return self.open_new(&url) };
        let at = self.hits.iter().rev().find(|h| h.1 == Hit::Ext(0, PUZZLE)).or_else(|| self.hits.iter().rev().find(|h| h.1 == Hit::Menu)).map_or(RECT::default(), |h| h.0);
        let mut p = POINT { x: at.right, y: at.bottom + self.s(6) };
        let (w, h) = (self.s(360), self.s(420));
        unsafe {
            let _ = ClientToScreen(self.hwnd, &mut p);
            let Ok(hwnd) = CreateWindowExW(WS_EX_TOOLWINDOW, crate::EXTWIN, None, WS_POPUP | WS_CLIPCHILDREN, p.x - w, p.y, w, h, Some(self.hwnd), None, None, None) else { return };
            let round = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &round as *const _ as *const _, 4);
            self.ext_pop = Some(ExtPop { hwnd, url, view: None, right: p.x, top: p.y });
            let _ = ShowWindow(hwnd, SW_SHOW);
            if let Err(e) = engine::create_view(&env, hwnd, POP_ID, false) {
                self.ext_pop = None;
                self.modals.push(Modal::Msg(format!("{}\n\n{e}", tr("Halaman tidak bisa dibuka."))));
            }
        }
    }

    pub(super) fn ext_view(&mut self, ctl: crate::engine::ViewHandle) {
        let (Some(p), Some(env)) = (&mut self.ext_pop, &self.env) else {
            ctl.close();
            return;
        };
        if let Ok(mut v) = View::new(ctl, env, POP_ID) {
            let mut r = RECT::default();
            let _ = unsafe { GetClientRect(p.hwnd, &mut r) };
            v.bounds(r);
            v.paper(0xffffff); // seperti di Chrome; banyak popup tidak menyetel latarnya sendiri
            v.show(true);
            v.go(&p.url);
            if unsafe { IsWindowVisible(p.hwnd) }.as_bool() {
                v.focus();
            }
            p.view = Some(v);
        }
    }

    pub(super) fn ext_loaded(&mut self) {
        if let Some(v) = self.ext_pop.as_ref().and_then(|p| p.view.as_ref()) {
            v.measure(120);
            v.measure(900);
        }
    }

    /// Sesuaikan jendela dengan isi halamannya, dengan batas yang sama seperti Chrome.
    fn size_ext(&mut self, w: i32, h: i32) {
        let (w, h) = (self.s(w.clamp(240, 800)), self.s(h.clamp(80, 600)));
        let Some(p) = &self.ext_pop else { return };
        let left = unsafe {
            let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            let _ = GetMonitorInfoW(MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST), &mut mi);
            (p.right - w).max(mi.rcWork.left)
        };
        let _ = unsafe { SetWindowPos(p.hwnd, None, left, p.top, w, h, SWP_NOZORDER | SWP_NOACTIVATE) };
        if let Some(v) = &p.view {
            v.bounds(rect(0, 0, w, h));
        }
    }

    // ---- tampilan ----

    /// Lebar gugus ekstensi di toolbar: tombol puzzle + satu ikon per ekstensi tersemat.
    pub(super) fn ext_w(&self) -> i32 {
        if self.tool(super::ui::EXTS) && self.live_exts().next().is_some() {
            self.s(38) + self.ext_bar().len() as i32 * self.s(34)
        } else {
            0
        }
    }

    /// Ekstensi yang ikonnya tampil di toolbar (tersemat), dengan nomor urut dan status aktif.
    pub(super) fn ext_bar(&self) -> Vec<(usize, bool)> {
        self.live_exts().filter(|(_, e)| e.pin).map(|(i, e)| (i, e.on)).collect()
    }

    /// Ikon asli ekstensi ke-i, bila berhasil dimuat dari manifest.
    pub(super) fn ext_icon(&self, i: usize) -> Option<&Image> {
        self.exts.get(i).and_then(|e| e.icon.as_ref())
    }

    pub(super) fn resolve_ext_icon(&mut self, i: usize, tab_id: Option<u64>, target_px: u32) -> Option<&Image> {
        let Some(ext_id) = self.exts.get(i).map(|e| e.id.clone()) else {
            return None;
        };
        let rt = self.env.as_ref().map(|e| e.ext.clone());
        let icon_val = rt.as_ref().and_then(|r| r.icon_for(&ext_id, tab_id));
        if let (Some(rt), Some(val)) = (rt, icon_val.filter(|v| !v.is_null())) {
            let key = val.to_string();
            let needs_decode = self.exts.get(i).is_some_and(|e| !e.dyn_icons.contains_key(&key));
            if needs_decode {
                let decoded = decode_action_icon(&rt, &ext_id, &val, target_px);
                if let Some(e) = self.exts.get_mut(i) {
                    if e.dyn_icons.len() >= 16 {
                        e.dyn_icons.clear();
                    }
                    e.dyn_icons.insert(key.clone(), decoded);
                }
            }
            if let Some(Some(img)) = self.exts.get(i).and_then(|e| e.dyn_icons.get(&key)) {
                return Some(img);
            }
        }
        self.ext_icon(i)
    }

    /// Data satu ekstensi untuk menu klik-kanan: (id, nama, aktif, tersemat).
    pub(super) fn ext_at(&self, i: usize) -> Option<(String, String, bool, bool)> {
        self.exts.get(i).filter(|e| !e.gone).map(|e| (e.id.clone(), e.info.name.clone(), e.on, e.pin))
    }

    /// Tombol pasang di kotak alamat, saat halaman ekstensi di Chrome Web Store terbuka.
    pub(super) fn ext_offer(&self) -> Option<&'static str> {
        let t = &self.tabs[self.active];
        if self.private || t.page != Page::Web {
            return None;
        }
        let id = crx::store_id(&t.url)?;
        Some(if self.live_exts().any(|(_, e)| e.id == id) {
            "Terpasang"
        } else if self.ext_busy.is_some() {
            "Mengunduh…"
        } else {
            "Pasang di Madify"
        })
    }

    pub(super) fn ext_items(&self) -> Vec<(String, String, bool)> {
        self.live_exts().map(|(_, e)| (e.id.clone(), e.info.name.clone(), e.on)).collect()
    }

    pub(super) fn paint_exts(&mut self, buf: &Surface) {
        let c = Canvas::new(buf.dc);
        let k = self.col();
        let dpi = self.dpi;
        let s = move |v: i32| v * dpi / 96;
        let area = self.content;
        let (ga, gb) = self.grad();
        c.fill(&area, k.page);
        let w = s(860).min(area.right - s(40));
        let x = (area.right - w) / 2;
        let rh = s(82);
        let list: Vec<usize> = self.live_exts().map(|(i, _)| i).collect();
        self.scroll_max = (s(150) + list.len() as i32 * rh - (area.bottom - area.top)).max(0);
        let y0 = area.top + s(20) - self.scroll;
        let hero = rect(x, y0, w, s(104));
        self.hero(&c, hero, tr("Ekstensi"), &trf("{} terpasang", &[&list.len()]), "\u{EA86}");
        let bw = c.text_width("Chrome Web Store", &self.fonts.semi) + s(62);
        self.pill(&c, rect(hero.right - s(168) - bw, y0 + s(33), bw, s(38)), "\u{E719}", "Chrome Web Store", Hit::Ext(0, SHOP), false);
        // Harus ada di sini: ikon puzzle di toolbar baru muncul setelah ada ekstensi terpasang.
        if !self.private {
            let right = hero.right - s(180) - bw;
            let lw = c.text_width(tr("Muat ekstensi"), &self.fonts.semi) + s(62);
            if right - lw > x + s(290) {
                self.pill(&c, rect(right - lw, y0 + s(33), lw, s(38)), "\u{E8E5}", "Muat ekstensi", Hit::Ext(0, LOAD), false);
            } else {
                self.button(&c, rect(right - s(34), y0 + s(35), s(34), s(34)), "\u{E8E5}", Hit::Ext(0, LOAD), true, None);
            }
        }
        let y1 = y0 + s(120);
        if list.is_empty() {
            let m = if self.private { "Ekstensi tidak berjalan di jendela privat." } else { "Belum ada ekstensi. Buka Chrome Web Store, pilih satu, lalu klik Pasang di Madify." };
            self.empty(&c, rect(x, y1, w, s(160)), "\u{EA86}", tr(m));
        }
        for (at, i) in list.into_iter().enumerate() {
            let r = rect(x, y1 + at as i32 * rh, w, rh - s(10));
            if r.top > area.bottom {
                break;
            }
            if r.bottom < area.top {
                continue;
            }
            self.card(&c, &r, 0.0);
            let (on, name, about, more) = {
                let e = &self.exts[i];
                (e.on, format!("{}  {}", e.info.name, e.info.version), e.info.about.clone(), !e.info.options.is_empty())
            };
            let cy = (r.top + r.bottom) / 2;
            match &self.exts[i].icon {
                Some(m) => c.image(m, &rect(x + s(18), cy - s(18), s(36), s(36))),
                None => self.chip(&c, x + s(18), cy, s(36), "\u{EA86}"),
            }
            let mut end = r.right - s(18);
            let t = rect(end - s(46), cy - s(13), s(46), s(26));
            if on {
                c.round2(&t, s(13), ga, gb);
            } else {
                c.round(&t, s(13), op(lerp(k.hover, k.dim, 0.35)));
            }
            c.round(&rect(t.left + if on { s(23) } else { s(3) }, t.top + s(3), s(20), s(20)), s(10), 0xffff_ffff);
            self.hits.push((inset(&t, -s(6)), Hit::Ext(i, SWITCH)));
            end = t.left - s(12);
            self.button(&c, rect(end - s(34), cy - s(17), s(34), s(34)), "\u{E74D}", Hit::Ext(i, REMOVE), true, Some(k.dim));
            end -= s(38);
            if more && on {
                self.button(&c, rect(end - s(34), cy - s(17), s(34), s(34)), "\u{E713}", Hit::Ext(i, OPTIONS), true, Some(k.dim));
                end -= s(38);
            }
            if self.exts[i].dev {
                self.button(&c, rect(end - s(34), cy - s(17), s(34), s(34)), "\u{E72C}", Hit::Ext(i, RELOAD), true, Some(k.dim));
                end -= s(38);
            }
            let pinned = self.exts[i].pin;
            let pc = if pinned { self.ac() } else { k.dim };
            self.button(&c, rect(end - s(34), cy - s(17), s(34), s(34)), "\u{E718}", Hit::Ext(i, PIN), true, Some(pc));
            end -= s(38);
            let l = x + s(70);
            c.text(&name, &RECT { left: l, top: cy - s(22), right: end - s(8), bottom: cy }, &self.fonts.bold, if on { k.text } else { k.dim }, LEFT);
            c.text(&about, &RECT { left: l, top: cy, right: end - s(8), bottom: cy + s(20) }, &self.fonts.small, k.dim, LEFT);
        }
    }
}
