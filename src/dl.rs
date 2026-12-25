//! Unduhan: angka diambil langsung dari mesin empat kali per detik, kecepatannya dihitung
//! dari byte yang benar-benar diterima, bukan perkiraan.
use super::ui::*;
use super::*;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use crate::engine::DlOp;
use windows::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};

#[derive(Clone, Copy, PartialEq)]
enum State { Run, Paused, Done, Stopped }

pub struct Dl {
    pub(super) id: u64,
    tab: u64,
    op: Option<DlOp>,
    job: Option<Arc<crate::media::Job>>,
    /// Ditulis ke daftar unduhan di disk (tidak untuk jendela privat dan Tab Bara).
    keep: bool,
    path: PathBuf,
    host: String,
    got: i64,
    total: i64,
    state: State,
    why: &'static str,
    marks: VecDeque<(Instant, i64)>,
    speed: f64,
    /// Waktu aktif mengunduh, tanpa jeda.
    active: Duration,
    last: Instant,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Saved { #[serde(default)] id: u64, path: PathBuf, host: String, size: i64 }

/// Jeda sesudah byte terakhir sebelum berkas yang utuh dianggap selesai.
const SETTLE: Duration = Duration::from_secs(2);

/// Berkas di letak akhirnya sudah berukuran penuh. Selama diunduh, isinya ada di berkas sementara.
fn complete(path: &std::path::Path, total: i64) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() as i64 == total)
}

/// Byte per detik dari jejak (waktu, byte). Saat data berhenti datang, angkanya ikut turun.
fn rate(m: &VecDeque<(Instant, i64)>, now: Instant) -> f64 {
    let (Some(a), Some(b)) = (m.front(), m.back()) else { return 0.0 };
    let quiet = now.duration_since(b.0).as_secs_f64();
    if quiet > 5.0 {
        return 0.0;
    }
    let secs = b.0.duration_since(a.0).as_secs_f64() + (quiet - 1.0).max(0.0);
    if secs < 0.2 { 0.0 } else { (b.1 - a.1).max(0) as f64 / secs }
}

pub fn size(b: f64) -> String {
    let (v, u) = match b {
        b if b >= 1e9 => (b / 1073741824.0, "GB"),
        b if b >= 1e6 => (b / 1048576.0, "MB"),
        b => (b / 1024.0, "KB"),
    };
    if u == "KB" || v >= 100.0 { format!("{v:.0} {u}") } else { format!("{v:.1} {u}") }
}

fn left(secs: f64) -> String {
    let t = secs.ceil().max(1.0) as u64;
    match t {
        0..=59 => trf("{} dtk", &[&t]),
        60..=3599 => trf("{} mnt {} dtk", &[&(t / 60), &(t % 60)]),
        _ => trf("{} jam {} mnt", &[&(t / 3600), &(t % 3600 / 60)]),
    }
}

impl Dl {
    fn name(&self) -> String {
        self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }
    fn part(&self) -> f32 {
        if self.state == State::Done { 1.0 } else if self.total > 0 { (self.got as f32 / self.total as f32).clamp(0.0, 1.0) } else { 0.0 }
    }
    /// `true`: mesin sudah selesai dengan unduhan ini, tidak perlu ditanya lagi.
    fn poll(&mut self) -> bool {
        let now = Instant::now();
        if let Some(op) = &self.op {
            let r = engine::dl_read(op);
            // Tab atau mesinnya ditutup saat berkas yang sudah utuh masih diperiksa: berkasnya tetap ada.
            if self.settled() && matches!(r.end, Some(engine::DlEnd::Stopped("Dibatalkan"))) && complete(&self.path, self.total) {
                return true;
            }
            if !r.path.as_os_str().is_empty() {
                self.path = r.path;
            }
            if r.got != self.got || self.marks.is_empty() {
                self.marks.push_back((now, r.got));
            }
            self.got = r.got;
            self.total = r.total;
            while self.marks.len() > 2 && now.duration_since(self.marks[0].0) > Duration::from_secs(3) {
                self.marks.pop_front();
            }
            // Waktu pemeriksaan antivirus sesudah byte terakhir tidak ikut dihitung.
            if self.state == State::Run && !self.whole() {
                self.active += now.duration_since(self.last);
            }
            self.last = now;
            let ended = matches!(r.end, Some(engine::DlEnd::Done));
            let state = match r.end {
                // Semua byte sudah diterima dan berkasnya sudah bernama asli, tetapi mesin masih menunggu
                // antivirus, kadang bermenit-menit. Berkasnya sudah utuh, jadi unduhannya dianggap selesai.
                None if self.whole() && (self.state == State::Done || self.marks.back().is_none_or(|m| now.duration_since(m.0) > SETTLE)) && complete(&self.path, self.total) => State::Done,
                None => State::Run,
                Some(engine::DlEnd::Done) => State::Done,
                Some(engine::DlEnd::Paused) => State::Paused,
                Some(engine::DlEnd::Stopped(why)) => {
                    self.why = why;
                    State::Stopped
                }
            };
            if state != self.state {
                self.marks.clear();
            }
            self.state = state;
            self.speed = if state == State::Run { rate(&self.marks, now) } else { 0.0 };
            ended
        } else if let Some(job) = &self.job {
            let got = job.got.load(Ordering::Relaxed);
            let total = job.total.load(Ordering::Relaxed);
            let end = match job.state.load(Ordering::Relaxed) {
                crate::media::STATE_DONE => Some(engine::DlEnd::Done),
                crate::media::STATE_PAUSED => Some(engine::DlEnd::Paused),
                crate::media::STATE_STOPPED => Some(engine::DlEnd::Stopped(job.why())),
                _ => None,
            };
            if got != self.got || self.marks.is_empty() {
                self.marks.push_back((now, got));
            }
            self.got = got;
            self.total = total;
            while self.marks.len() > 2 && now.duration_since(self.marks[0].0) > Duration::from_secs(3) {
                self.marks.pop_front();
            }
            if self.state == State::Run {
                self.active += now.duration_since(self.last);
            }
            self.last = now;
            let state = match end {
                None => State::Run,
                Some(engine::DlEnd::Done) => State::Done,
                Some(engine::DlEnd::Paused) => State::Paused,
                Some(engine::DlEnd::Stopped(why)) => {
                    self.why = why;
                    State::Stopped
                }
            };
            if state != self.state {
                self.marks.clear();
            }
            self.state = state;
            self.speed = if state == State::Run { rate(&self.marks, now) } else { 0.0 };
            matches!(state, State::Done | State::Stopped)
        } else {
            true
        }
    }
    /// Berkasnya sudah utuh, tetapi mesin web belum menyatakannya selesai.
    fn settled(&self) -> bool {
        self.state == State::Done && self.op.is_some()
    }
    /// Semua byte sudah diterima.
    fn whole(&self) -> bool {
        self.total > 0 && self.got >= self.total
    }
    fn info(&self) -> String {
        let (got, total, speed) = (size(self.got as f64), size(self.total as f64), size(self.speed));
        match self.state {
            State::Run if self.whole() => trf("Memeriksa berkas…  ·  {}", &[&got]),
            State::Run if self.total > 0 && self.speed > 0.0 => {
                trf("{} dari {}  ·  {}/dtk  ·  sisa {}", &[&got, &total, &speed, &left((self.total - self.got) as f64 / self.speed)])
            }
            State::Run => trf("{}  ·  {}/dtk", &[&got, &speed]),
            State::Paused => trf("Dijeda  ·  {} dari {}", &[&got, &total]),
            State::Done if self.active.as_secs_f64() > 0.3 => {
                trf("Selesai  ·  {}  ·  rata-rata {}/dtk", &[&got, &size(self.got as f64 / self.active.as_secs_f64())])
            }
            State::Done => trf("Selesai  ·  {}", &[&got]),
            State::Stopped => tr(self.why).into(),
        }
    }
}

thread_local! {
    /// Berkas yang sedang dilindungi, nomor proses mesin web, dan kapan mulai dipegang.
    static HELD: std::cell::RefCell<Vec<(std::fs::File, u32, Instant)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Beri tanda "dari internet" bila mesin belum sempat, supaya Windows tetap memeriksa berkasnya saat dibuka.
fn mark_web(path: &std::path::Path, host: &str) {
    let mut s = path.as_os_str().to_owned();
    s.push(":Zone.Identifier");
    let local = host.is_empty() || host.starts_with("localhost") || host.starts_with("127.");
    if !local && std::fs::metadata(path).is_ok() && std::fs::read(&s).is_err() {
        let _ = std::fs::write(&s, "[ZoneTransfer]\r\nZoneId=3\r\n");
    }
}

/// Lepaskan berkas yang sudah cukup lama dipegang; mesin sudah selesai membatalkannya.
pub fn release_old() {
    HELD.with(|h| h.borrow_mut().retain(|x| x.2.elapsed() < Duration::from_secs(30)));
}

/// Saat Madify keluar: pegang berkasnya sampai mesin web benar-benar berhenti, paling lama 8 detik.
pub fn release_after_engine() {
    let held = HELD.with(|h| std::mem::take(&mut *h.borrow_mut()));
    let Some(pid) = held.iter().map(|x| x.1).find(|p| *p != 0) else { return };
    engine::wait_exit(pid, 8000);
}

impl App {
    pub(super) fn load_dls(&mut self) {
        if self.private {
            return;
        }
        for d in load::<Vec<Saved>>(&self.dir, "unduhan.json").unwrap_or_default() {
            let id = if d.id != 0 {
                self.next_dl_id = self.next_dl_id.max(d.id + 1);
                d.id
            } else {
                let id = self.next_dl_id;
                self.next_dl_id += 1;
                id
            };
            self.dls.push(Dl {
                id, tab: 0, op: None, job: None, keep: true, path: d.path, host: d.host, got: d.size, total: d.size, state: State::Done, why: "",
                marks: VecDeque::new(), speed: 0.0, active: Duration::ZERO, last: Instant::now(),
            });
        }
    }

    fn save_dls(&mut self) {
        let v: Vec<Saved> = self.dls.iter().filter(|d| d.keep && d.state == State::Done)
            .map(|d| Saved { id: d.id, path: d.path.clone(), host: d.host.clone(), size: d.got }).collect();
        let v = &v[v.len().saturating_sub(100)..];
        if !self.private {
            Self::store(&self.dir, &mut self.save_warned, &mut self.modals, "unduhan.json", v);
        }
    }

    pub(super) fn dl_new(&mut self, tab: u64, op: DlOp) -> u64 {
        let id = self.next_dl_id;
        self.next_dl_id += 1;
        let i = self.index(tab);
        let keep = !self.private && i.is_none_or(|i| self.tabs[i].burn.is_none());
        let mut d = Dl {
            id,
            tab,
            host: host_of(&engine::dl_url(&op)).into(), op: Some(op), job: None, keep, path: PathBuf::new(), got: 0, total: 0, state: State::Run,
            why: "", marks: VecDeque::new(), speed: 0.0, active: Duration::ZERO, last: Instant::now(),
        };
        let done = d.poll();
        let instant_end = matches!(d.state, State::Stopped | State::Done);
        let finished_done = d.state == State::Done;
        if done {
            d.op = None;
        }
        self.dls.push(d);
        if instant_end {
            if let Some(ti) = self.index(tab) {
                self.tabs[ti].downloads = (self.tabs[ti].downloads - 1).max(0);
            }
            if finished_done {
                self.save_dls();
            }
        }
        if let Some(env) = &self.env {
            env.ext.sync_downloads(self.dl_snaps());
        }
        id
    }

    pub(super) fn dl_media(&mut self, item: crate::media::MediaItem) {
        let keep = !self.private && self.tabs[self.active].burn.is_none();
        let job = crate::media::start_download(item);
        let id = self.next_dl_id;
        self.next_dl_id += 1;
        let mut d = Dl {
            id,
            tab: 0,
            host: job.host.clone(),
            op: None,
            path: job.path.clone(),
            job: Some(job),
            keep,
            got: 0,
            total: 0,
            state: State::Run,
            why: "",
            marks: VecDeque::new(),
            speed: 0.0,
            active: Duration::ZERO,
            last: Instant::now(),
        };
        d.poll();
        self.dls.push(d);
        if let Some(env) = &self.env {
            env.ext.sync_downloads(self.dl_snaps());
        }
    }

    /// Unduhan milik `tab` (atau semua tab) yang benar-benar masih berjalan. Berkas yang tinggal
    /// menunggu pemeriksaan tidak dihitung, karena dilindungi `dl_guard`.
    pub(super) fn dl_busy(&mut self, tab: Option<u64>) -> bool {
        self.dl_poll();
        let ours = |id: u64| tab.is_none_or(|t| t == id);
        let open: i32 = self.tabs.iter().filter(|t| ours(t.id)).map(|t| t.downloads).sum();
        let media = tab.is_none() && self.dls.iter().any(|d| d.job.is_some() && matches!(d.state, State::Run | State::Paused));
        media || open > self.dls.iter().filter(|d| ours(d.tab) && d.settled()).count() as i32
    }

    /// Dipanggil sebelum tab atau mesin web ditutup. Mesin membatalkan unduhan yang masih diperiksa dan
    /// menghapus berkasnya, padahal isinya sudah utuh. Selama berkasnya dipegang, ia tidak bisa dihapus.
    pub(super) fn dl_guard(&mut self, tab: Option<u64>) {
        use std::os::windows::fs::OpenOptionsExt;
        let engine = self.tabs.iter().find_map(|t| t.view.as_ref()).map_or(0, |v| v.process());
        for d in self.dls.iter().filter(|d| d.settled() && tab.is_none_or(|t| t == d.tab)) {
            let share = FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0; // tanpa izin hapus
            if let Ok(f) = std::fs::OpenOptions::new().read(true).share_mode(share).open(&d.path) {
                mark_web(&d.path, &d.host);
                HELD.with(|h| h.borrow_mut().push((f, engine, Instant::now())));
            }
        }
    }

    pub(super) fn dl_running(&self) -> bool {
        self.dls.iter().any(|d| d.state == State::Run)
    }

    pub(super) fn dl_active(&self) -> bool {
        self.dls.iter().any(|d| matches!(d.state, State::Run | State::Paused))
    }

    pub(super) fn dl_snaps(&self) -> Vec<serde_json::Value> {
        self.dls
            .iter()
            .map(|d| {
                let state = match d.state {
                    State::Run | State::Paused => "in_progress",
                    State::Done => "complete",
                    State::Stopped => "interrupted",
                };
                serde_json::json!({
                    "id": d.id,
                    "url": d.op.as_ref().map(engine::dl_url).unwrap_or_default(),
                    "filename": d.path.to_string_lossy(),
                    "state": state,
                    "bytesReceived": d.got,
                    "totalBytes": d.total,
                    "exists": d.path.exists(),
                    "canResume": d.op.as_ref().is_some_and(engine::dl_can_resume),
                    "paused": d.state == State::Paused,
                    "startTime": "",
                })
            })
            .collect()
    }

    pub(super) fn dl_set_paused_by_id(&mut self, id: u64, paused: bool) {
        let Some(i) = self.dls.iter().position(|d| d.id == id) else { return };
        let state = self.dls[i].state;
        if paused && state == State::Run {
            self.dl_act(i, 1);
        } else if !paused && matches!(state, State::Paused | State::Stopped) {
            self.dl_act(i, 1);
        }
    }

    pub(super) fn dl_cancel_by_id(&mut self, id: u64) {
        let Some(i) = self.dls.iter().position(|d| d.id == id) else { return };
        self.dl_act(i, 2);
    }

    pub fn dl_cancel_all(&mut self) {
        for d in &mut self.dls {
            if matches!(d.state, State::Run | State::Paused) {
                if let Some(op) = &d.op {
                    let _ = op.cancel();
                }
                if let Some(job) = &d.job {
                    job.canceled.store(true, Ordering::Relaxed);
                    job.paused.store(false, Ordering::Relaxed);
                }
            }
        }
    }

    /// Perbarui semua unduhan yang belum selesai.
    pub(super) fn dl_poll(&mut self) {
        let mut changed = false;
        let mut finished_tabs = Vec::new();
        for d in self.dls.iter_mut().filter(|d| d.op.is_some() || d.job.is_some()) {
            let was = d.state == State::Done;
            let was_open = d.op.is_some() && matches!(d.state, State::Run | State::Paused);
            let done = d.poll();
            if was_open && matches!(d.state, State::Done | State::Stopped) {
                finished_tabs.push(d.tab);
            }
            if done {
                d.op = None;
                d.job = None;
            }
            changed |= was != (d.state == State::Done);
        }
        for &tid in &finished_tabs {
            if let Some(i) = self.index(tid) {
                self.tabs[i].downloads = (self.tabs[i].downloads - 1).max(0);
            }
        }
        if changed {
            self.save_dls();
        }
        if changed || !finished_tabs.is_empty() {
            if let Some(env) = &self.env {
                env.ext.sync_downloads(self.dl_snaps());
            }
        }
    }

    pub(super) fn dl_act(&mut self, i: usize, what: u8) {
        let mut resume_tab = None;
        let Some(d) = self.dls.get_mut(i) else { return };
        match (what, &d.op, &d.job) {
            (0 | 3, _, _) if !d.path.exists() => self.modals.push(Modal::Msg(tr("Berkasnya sudah tidak ada di folder unduhan.").into())),
            (0, _, _) => unsafe {
                windows::Win32::UI::Shell::ShellExecuteW(Some(self.hwnd), w!("open"), &HSTRING::from(d.path.as_path()), None, None, SW_SHOWNORMAL);
            },
            (1, Some(op), _) => {
                if d.state == State::Run {
                    let _ = op.pause();
                } else {
                    let was_stopped = d.state == State::Stopped;
                    let tab_id = d.tab;
                    if op.resume().is_ok() && was_stopped {
                        resume_tab = Some(tab_id);
                    }
                }
                d.marks.clear();
            }
            (1, None, Some(job)) => {
                let next = d.state == State::Run;
                job.paused.store(next, Ordering::Relaxed);
                d.state = if next { State::Paused } else { State::Run };
                d.marks.clear();
            }
            (2, Some(op), _) => {
                let _ = op.cancel();
            }
            (2, None, Some(job)) => {
                job.canceled.store(true, Ordering::Relaxed);
                job.paused.store(false, Ordering::Relaxed);
            }
            (3, _, _) => {
                use std::os::windows::process::CommandExt;
                let _ = std::process::Command::new("explorer.exe").raw_arg(format!("/select,\"{}\"", d.path.display())).spawn();
            }
            (5, _, _) => {
                use std::os::windows::process::CommandExt;
                let target = if d.path.exists() {
                    Some(d.path.clone())
                } else if !d.path.as_os_str().is_empty() {
                    let part = crate::web::net::crdownload_path(&d.path);
                    part.exists().then_some(part)
                } else {
                    None
                };
                if let Some(p) = target {
                    let _ = std::process::Command::new("explorer.exe")
                        .raw_arg(format!("/select,\"{}\"", p.display()))
                        .spawn();
                } else {
                    self.modals.push(Modal::Msg(tr("Berkasnya sudah tidak ada di folder unduhan.").into()));
                }
            }
            (4, _, _) => {
                let removed = self.dls.remove(i);
                if let Some(op) = removed.op {
                    let _ = op.cancel();
                }
                if !removed.path.as_os_str().is_empty() {
                    let part = crate::web::net::crdownload_path(&removed.path);
                    if part.exists() {
                        let _ = std::fs::remove_file(part);
                    }
                }
                self.save_dls();
            }
            _ => {}
        }
        if let Some(tab_id) = resume_tab {
            if let Some(ti) = self.index(tab_id) {
                self.tabs[ti].downloads += 1;
            }
        }
        self.dl_poll();
        if let Some(env) = &self.env {
            env.ext.sync_downloads(self.dl_snaps());
        }
    }

    /// Lebar pil unduhan di toolbar; 0 bila tidak ada unduhan pada sesi ini.
    pub(super) fn dl_pill_w(&self, w: i32) -> i32 {
        let show = self.dls.iter().any(|d| d.op.is_some() || d.job.is_some() || d.active > Duration::ZERO);
        if show && w > self.s(700) { self.s(150) } else { 0 }
    }

    pub(super) fn paint_dl_pill(&mut self, c: &Canvas, r: RECT) {
        let k = self.col();
        let s = |v: i32| self.s(v);
        let g = self.glow(Hit::Downloads);
        c.round(&r, s(16), op(lerp(k.hover, self.ac(), g * 0.6)));
        c.round(&inset(&r, 1), s(15), op(lerp(k.field, k.hover, g)));
        let run: Vec<&Dl> = self.dls.iter().filter(|d| d.state == State::Run).collect();
        let (got, total) = run.iter().fold((0i64, 0i64), |a, d| (a.0 + d.got, a.1 + d.total.max(d.got)));
        let part = if run.is_empty() { 1.0 } else { got as f32 / total.max(1) as f32 };
        let d = rect(r.left + s(7), r.top + s(6), s(20), s(20));
        c.arc(&d, s(2), op(k.hover), 0.0, 360.0);
        c.arc(&d, s(2), op(self.ac()), -90.0, (360.0 * part).max(6.0));
        c.text("\u{E896}", &d, &self.fonts.tiny, self.ac(), CENTER);
        let text = if run.is_empty() {
            let d = self.dls.iter().rev().find(|d| d.op.is_some() || d.job.is_some() || d.active > Duration::ZERO);
            tr(match d.map(|d| d.state) { Some(State::Paused) => "Dijeda", Some(State::Stopped) => "Unduhan", _ => "Selesai" }).to_string()
        } else {
            format!("{:.0}%  ·  {}/s", part * 100.0, size(run.iter().map(|d| d.speed).sum()))
        };
        c.text(&text, &RECT { left: r.left + s(33), right: r.right - s(4), ..r }, &self.fonts.small, k.text, LEFT);
        self.hits.push((r, Hit::Downloads));
    }

    pub(super) fn paint_downloads(&mut self, buf: &Surface) {
        let c = Canvas::new(buf.dc);
        let k = self.col();
        let dpi = self.dpi;
        let s = move |v: i32| v * dpi / 96;
        let area = self.content;
        let (ga, gb) = self.grad();
        c.fill(&area, k.page);
        let w = s(860).min(area.right - s(40));
        let x = (area.right - w) / 2;
        let rh = s(98);
        let n = self.dls.len();
        self.scroll_max = (s(150) + n as i32 * rh - (area.bottom - area.top)).max(0);
        let y0 = area.top + s(20) - self.scroll;
        let run = self.dls.iter().filter(|d| d.state == State::Run).count();
        let sub = if run > 0 {
            trf("{} berjalan  ·  {}/dtk", &[&run, &size(self.dls.iter().map(|d| d.speed).sum())])
        } else {
            trf("{} berkas", &[&n])
        };
        self.hero(&c, rect(x, y0, w, s(104)), tr("Unduhan"), &sub, "\u{E896}");
        let y1 = y0 + s(120);
        if n == 0 {
            self.empty(&c, rect(x, y1, w, s(160)), "\u{E896}", tr("Belum ada unduhan"));
        }
        for at in 0..n {
            let i = n - 1 - at; // terbaru di atas
            let r = rect(x, y1 + at as i32 * rh, w, rh - s(10));
            if r.top > area.bottom {
                break;
            }
            if r.bottom < area.top {
                continue;
            }
            self.card(&c, &r, 0.0);
            let d = &self.dls[i];
            let (state, part, name, host, info, why) = (d.state, d.part(), d.name(), d.host.clone(), d.info(), d.why);
            let resumable = d.op.as_ref().is_some_and(engine::dl_can_resume);
            // tombol, dari kanan ke kiri
            let mut acts: Vec<(&str, &str, u8, bool)> = match state {
                State::Run => vec![("\u{E711}", "Batal", 2, false), ("\u{E769}", "Jeda", 1, false)],
                State::Paused => vec![("\u{E711}", "Batal", 2, false), ("\u{E768}", "Lanjut", 1, true)],
                State::Done => vec![("\u{E8BB}", "", 4, false), ("\u{E8B7}", "Folder", 3, false), ("\u{E8A7}", "Buka", 0, true)],
                State::Stopped => vec![("\u{E8BB}", "", 4, false)],
            };
            if state == State::Stopped && why == engine::DL_HELD {
                acts.push(("\u{EA18}", "Tinjau", 5, true));
            } else if state == State::Stopped && resumable {
                acts.push(("\u{E768}", "Lanjut", 1, true));
            }
            let mut end = r.right - s(16);
            for (g, label, what, main) in acts {
                let hit = Hit::Dl(i, what);
                if label.is_empty() {
                    self.button(&c, rect(end - s(32), r.top + s(16), s(32), s(32)), g, hit, true, Some(k.dim));
                    end -= s(38);
                } else {
                    let bw = c.text_width(tr(label), &self.fonts.semi) + s(56);
                    self.pill(&c, rect(end - bw, r.top + s(15), bw, s(34)), g, label, hit, main);
                    end -= bw + s(8);
                }
            }
            // lingkaran persentase
            let ring = rect(r.left + s(16), r.top + s(18), s(52), s(52));
            c.arc(&ring, s(5), op(k.hover), 0.0, 360.0);
            let color = if state == State::Stopped { 0xe0263c } else { self.ac() };
            if part > 0.0 {
                c.arc(&ring, s(5), op(color), -90.0, (360.0 * part).max(4.0));
            }
            match state {
                State::Done => c.text("\u{E73E}", &ring, &self.fonts.icon, color, CENTER),
                State::Stopped => c.text("\u{E7BA}", &ring, &self.fonts.icon, color, CENTER),
                _ => c.text(&format!("{:.0}%", part * 100.0), &ring, &self.fonts.semi, k.text, CENTER),
            }
            let l = r.left + s(84);
            c.text(&name, &RECT { left: l, top: r.top + s(12), right: end - s(8), bottom: r.top + s(34) }, &self.fonts.bold, k.text, LEFT);
            c.text(&host, &RECT { left: l, top: r.top + s(33), right: end - s(8), bottom: r.top + s(52) }, &self.fonts.small, k.dim, LEFT);
            c.text(&info, &RECT { left: l, top: r.top + s(53), right: r.right - s(90), bottom: r.top + s(72) }, &self.fonts.small, k.text, LEFT);
            if matches!(state, State::Run | State::Paused) {
                let bar = rect(l, r.bottom - s(13), r.right - s(18) - l, s(5));
                c.round(&bar, s(2), op(k.hover));
                let fill = ((bar.right - bar.left) as f32 * part) as i32;
                if fill > 0 {
                    c.round2(&RECT { right: bar.left + fill.max(s(5)), ..bar }, s(2), ga, gb);
                }
                let pct = format!("{:.1}%", part * 100.0);
                c.text(&pct, &RECT { left: r.right - s(90), top: r.top + s(53), right: r.right - s(18), bottom: r.top + s(72) }, &self.fonts.semi, k.text, RIGHT);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn berkas_utuh() {
        let f = std::env::temp_dir().join(format!("madify-uji-{}", std::process::id()));
        std::fs::write(&f, [0; 5]).unwrap();
        assert!(complete(&f, 5) && !complete(&f, 6));
        std::fs::remove_file(&f).unwrap();
        assert!(!complete(&f, 5));
    }

    #[test]
    fn kecepatan_asli() {
        let t = Instant::now();
        let at = |ms: u64| t + Duration::from_millis(ms);
        // 2 MB per detik, dicatat tiap 500 ms
        let m: VecDeque<_> = (0..=6).map(|i| (at(i * 500), i as i64 * 1_000_000)).collect();
        assert_eq!(rate(&m, at(3000)).round(), 2_000_000.0);
        assert_eq!(rate(&m, at(3400)).round(), 2_000_000.0);
        assert!(rate(&m, at(6000)) < 1_300_000.0);
        assert_eq!(rate(&m, at(9000)), 0.0);
        assert_eq!(rate(&VecDeque::from([(t, 0)]), t), 0.0);
        let reset = VecDeque::from([(at(0), 5000), (at(1000), 100)]);
        assert_eq!(rate(&reset, at(1000)), 0.0);
    }

    #[test]
    fn tulisan_ukuran() {
        assert_eq!(size(512.0 * 1024.0), "512 KB");
        assert_eq!(size(12.34 * 1048576.0), "12.3 MB");
        assert_eq!(size(2.5 * 1073741824.0), "2.5 GB");
        assert_eq!(left(75.0), "1 min 15 s");
        assert_eq!(left(3700.0), "1 h 1 min");
    }
}
