//! Sinkronisasi data (bookmark, pengaturan, riwayat) lewat Google Drive appDataFolder.
//! Satu berkas `madify-sync.json` di Drive. Versi Drive yang lebih baru dipakai, tetapi bookmark dan
//! riwayat yang belum sempat terkirim dari perangkat ini digabungkan dulu, tidak ditimpa.
use super::*;
use crate::store::{self, Bookmark, Settings, Visit, ENGINES};
use crate::{engine, google, lang};

/// Berkas yang ikut disinkron. Sesi, jendela, dan unduhan tidak ikut: itu khas per-perangkat.
/// Ekstensi juga tidak: daftarnya tanpa folder ekstensinya akan dibaca sebagai "sudah dihapus".
const SYNC_FILES: &[&str] = &["bookmark.json", "pengaturan.json", "riwayat.json"];
const SYNC_NAME: &str = "madify-sync.json";

pub enum SyncMsg {
    /// Data lebih baru ada di Drive: (stempel waktu, isi berkas). Diterapkan di thread utama.
    Pulled(u64, serde_json::Value),
    /// Data lokal didorong ke Drive: (stempel waktu, sidik jari).
    Pushed(u64, u64),
    UpToDate,
    Failed(String),
}

#[derive(serde::Serialize, serde::Deserialize, Default)]
struct Marker {
    updated_at: u64,
    hash: u64,
}

/// Sidik jari isi semua berkas sync (untuk mendeteksi perubahan tanpa melacak tiap simpan).
fn hash_files(dir: &std::path::Path) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for name in SYNC_FILES {
        name.hash(&mut h);
        std::fs::read(dir.join(name)).unwrap_or_default().hash(&mut h);
    }
    h.finish()
}

/// Bookmark Drive ditambah milik perangkat ini yang belum ada di sana.
fn merge_marks(mut remote: Vec<Bookmark>, local: &[Bookmark]) -> Vec<Bookmark> {
    for b in local {
        if !remote.iter().any(|r| r.url == b.url) {
            remote.push(b.clone());
        }
    }
    remote
}

/// Gabungan riwayat urut waktu tanpa kunjungan kembar, dibatasi `HISTORY_MAX` yang terbaru.
pub(super) fn merge_history(mut remote: Vec<Visit>, local: &[Visit]) -> Vec<Visit> {
    remote.extend_from_slice(local);
    remote.sort_by(|a, b| (a.time, &a.url).cmp(&(b.time, &b.url)));
    remote.dedup_by(|a, b| a.time == b.time && a.url == b.url);
    let extra = remote.len().saturating_sub(HISTORY_MAX);
    remote.drain(..extra);
    remote
}

impl App {
    /// Muat refresh token terenkripsi + penanda sync dari disk (saat mulai).
    pub(super) fn load_sync(&mut self) {
        if self.private {
            return;
        }
        self.refresh = std::fs::read(self.dir.join("akun-token"))
            .ok()
            .and_then(|b| store::unprotect(&b))
            .and_then(|b| String::from_utf8(b).ok());
        let m: Marker = store::load(&self.dir, "sync.json").unwrap_or_default();
        self.synced_at = m.updated_at;
        self.sync_hash = m.hash;
    }

    /// Simpan refresh token terenkripsi (DPAPI). Dipanggil setelah login berhasil.
    pub(super) fn save_refresh(&mut self, refresh: &str) {
        if refresh.is_empty() || self.private {
            return;
        }
        if let Some(enc) = store::protect(refresh.as_bytes()) {
            let _ = std::fs::write(self.dir.join("akun-token"), enc);
            self.refresh = Some(refresh.into());
        }
    }

    /// Lupakan sync (saat logout): token + penanda dihapus. Berkas sync di Drive dibiarkan.
    pub(super) fn forget_sync(&mut self) {
        self.refresh = None;
        self.synced_at = 0;
        self.sync_hash = 0;
        self.sync_state = 0;
        self.syncing = None; // hasil sync yang masih berjalan milik akun lama, jangan dipakai
        self.last_sync = None;
        let _ = std::fs::remove_file(self.dir.join("akun-token"));
        let _ = std::fs::remove_file(self.dir.join("sync.json"));
    }

    fn save_marker(&mut self) {
        let m = Marker { updated_at: self.synced_at, hash: self.sync_hash };
        store::save(&self.dir, "sync.json", &m);
    }

    /// Mulai sinkronisasi di latar belakang, bila sudah login dan tidak ada yang sedang jalan.
    pub(super) fn start_sync(&mut self) {
        let Some(refresh) = self.refresh.clone().filter(|_| self.set.drive_sync) else { return };
        if self.private || self.syncing.is_some() {
            return;
        }
        let Some(cfg) = google::config(&self.dir) else { return };
        let (tx, rx) = std::sync::mpsc::channel();
        self.syncing = Some(rx);
        self.sync_state = 1;
        let (dir, synced_at, sync_hash, hwnd) =
            (self.dir.clone(), self.synced_at, self.sync_hash, self.hwnd.0 as isize);
        std::thread::spawn(move || {
            let msg = run_sync(&cfg, &refresh, &dir, synced_at, sync_hash);
            let _ = tx.send(msg);
            let _ = unsafe { PostMessageW(Some(HWND(hwnd as _)), WM_SYNC, WPARAM(0), LPARAM(0)) };
        });
    }

    /// Dipanggil berkala (dari tick): dorong perubahan / tarik yang baru, tiap beberapa menit.
    pub(super) fn maybe_sync(&mut self) {
        if !self.set.drive_sync || self.refresh.is_none() || self.syncing.is_some() {
            return;
        }
        if self.last_sync.is_none_or(|t| t.elapsed() > Duration::from_secs(180)) {
            self.last_sync = Some(Instant::now());
            self.start_sync();
        }
    }

    pub(super) fn sync_done(&mut self) {
        let Some(msg) = self.syncing.as_ref().and_then(|rx| rx.try_recv().ok()) else { return };
        self.syncing = None;
        match msg {
            SyncMsg::Pulled(at, files) => {
                self.sync_state = if self.apply_remote(at, &files) { 2 } else { 3 };
            }
            SyncMsg::Pushed(at, h) => {
                self.synced_at = at;
                self.sync_hash = h;
                self.sync_state = 2;
                self.save_marker();
            }
            SyncMsg::UpToDate => self.sync_state = 2,
            SyncMsg::Failed(_e) => self.sync_state = 3,
        }
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    /// Terapkan data dari Drive. Bagian yang hilang atau tidak terbaca dilewati, bukan mengosongkan data.
    fn apply_remote(&mut self, at: u64, files: &serde_json::Value) -> bool {
        fn part<T: serde::de::DeserializeOwned>(files: &serde_json::Value, name: &str) -> Option<T> {
            serde_json::from_value(files.get(name)?.clone()).ok()
        }
        self.save_all(); // riwayat terbaru mungkin masih di memori saja
        let dirty = hash_files(&self.dir) != self.sync_hash;
        let mut ok = true;
        if let Some(v) = part::<Vec<Bookmark>>(files, "bookmark.json") {
            self.marks = if dirty { merge_marks(v, &self.marks) } else { v };
            self.ensure_mark_ids();
            ok &= store::save(&self.dir, "bookmark.json", &self.marks);
            self.sync_ext_bookmarks();
        }
        if let Some(v) = part::<Vec<Visit>>(files, "riwayat.json") {
            self.history = if dirty { merge_history(v, &self.history) } else { v };
            ok &= store::save(&self.dir, "riwayat.json", &self.history);
            self.sync_ext_history();
        }
        if let Some(mut set) = part::<Settings>(files, "pengaturan.json") {
            // Gambar wallpaper sendiri hanya ada di perangkat pembuatnya.
            if set.wallpaper.starts_with("file:") || self.set.wallpaper.starts_with("file:") {
                set.wallpaper = self.set.wallpaper.clone();
            }
            set.welcomed |= self.set.welcomed;
            // Pilihan per perangkat, tidak ikut perangkat lain.
            (set.drive_sync, set.ram_cache) = (self.set.drive_sync, self.set.ram_cache);
            self.use_settings(set);
            ok &= store::save(&self.dir, "pengaturan.json", &self.set);
        }
        self.load_icons();
        if !ok {
            return false; // penanda tidak dimajukan, jadi tarikan ini diulang nanti
        }
        self.synced_at = at;
        // Hasil gabungan belum ada di Drive: sidik 0 membuatnya didorong pada tick berikutnya.
        self.sync_hash = if dirty { 0 } else { hash_files(&self.dir) };
        if dirty {
            self.last_sync = None;
        }
        self.save_marker();
        true
    }

    /// Pakai pengaturan baru, meniru langkah App::new.
    fn use_settings(&mut self, mut set: Settings) {
        set.sleep_secs = set.sleep_secs.clamp(5, 3600);
        set.burn_min = set.burn_min.clamp(1, 240);
        set.engine = set.engine.min(ENGINES.len() - 1);
        engine::ADBLOCK.set(set.adblock);
        engine::sync_adblock();
        lang::set(set.lang);
        engine::set_translate_cfg(&set.tr_lang, set.tr_quick);
        self.tog = [set.adblock, set.bookmark_bar, set.restore, set.live_wall, set.updates, set.side_tabs, set.ram_cache, set.drive_sync, set.bar_home, set.side_slim, set.compact]
            .map(|b| b as u8 as f32);
        self.set = set;
        self.set_edit_font();
        self.apply_mode();
    }
}

/// Logika sinkronisasi; berjalan di thread terpisah dan tidak menyentuh state App.
fn run_sync(cfg: &google::Config, refresh: &str, dir: &std::path::Path, synced_at: u64, sync_hash: u64) -> SyncMsg {
    let token = match google::access_from_refresh(cfg, refresh) {
        Ok(t) => t,
        Err(e) => return SyncMsg::Failed(e),
    };
    let remote = match google::drive_download(&token, SYNC_NAME) {
        Ok(r) => r,
        Err(e) => return SyncMsg::Failed(e),
    };
    let remote_val: Option<serde_json::Value> = remote.as_deref().and_then(|b| serde_json::from_slice(b).ok());
    let remote_at = remote_val.as_ref().and_then(|v| v.get("updated_at")?.as_u64()).unwrap_or(0);

    // Tarik: versi di Drive lebih baru dari yang kita tahu.
    if remote_at > synced_at {
        let files = remote_val.and_then(|mut v| Some(v.get_mut("files")?.take())).unwrap_or_default();
        return SyncMsg::Pulled(remote_at, files);
    }

    // Dorong: isi lokal berubah sejak dorong terakhir, atau Drive masih kosong.
    let local_hash = hash_files(dir);
    if local_hash != sync_hash || remote.is_none() {
        let now = store::now().max(remote_at + 1);
        let mut files = serde_json::Map::new();
        for name in SYNC_FILES {
            if let Ok(raw) = std::fs::read(dir.join(name)) {
                if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&raw) {
                    files.insert((*name).into(), v);
                }
            }
        }
        let blob = serde_json::json!({ "updated_at": now, "files": files });
        let Ok(bytes) = serde_json::to_vec(&blob) else { return SyncMsg::Failed("serialisasi".into()) };
        return match google::drive_upload(&token, SYNC_NAME, &bytes) {
            Ok(()) => SyncMsg::Pushed(now, local_hash),
            Err(e) => SyncMsg::Failed(e),
        };
    }
    SyncMsg::UpToDate
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gabung_tanpa_kehilangan() {
        let b = |u: &str| Bookmark { url: u.into(), title: u.into(), ..Default::default() };
        let m = merge_marks(vec![b("https://a"), b("https://b")], &[b("https://b"), b("https://c")]);
        assert_eq!(m.iter().map(|x| x.url.as_str()).collect::<Vec<_>>(), ["https://a", "https://b", "https://c"]);

        let v = |u: &str, time| Visit { url: u.into(), title: String::new(), time };
        let h = merge_history(vec![v("x", 1), v("y", 5)], &[v("y", 5), v("z", 3)]);
        assert_eq!(h.iter().map(|x| (x.url.as_str(), x.time)).collect::<Vec<_>>(), [("x", 1), ("z", 3), ("y", 5)]);

        let many: Vec<Visit> = (0..HISTORY_MAX as u64 + 10).map(|t| v("q", t)).collect();
        let h = merge_history(many, &[]);
        assert_eq!((h.len(), h[0].time), (HISTORY_MAX, 10));
    }
}
