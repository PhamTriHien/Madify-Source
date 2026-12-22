//! Semua yang terlihat: toolbar, home page, pengaturan, daftar, menu, dan dialog.
//! Tidak ada widget bawaan Windows di sini kecuali kotak ketik alamat.
use super::*;

/// Tema: nama, dua ujung gradasi, dan warna khas untuk bar, kartu, serta latar.
pub const THEMES: [(&str, u32, u32, u32); 12] = [
    ("Api", 0xe02a55, 0xffa63a, 0x7a55b0),
    ("Ungu", 0x7b3cff, 0xff6ac8, 0x7b3cff),
    ("Laut", 0x2468ff, 0x2ee6d0, 0x2468d0),
    ("Hutan", 0x12996a, 0xb6e34a, 0x1a9a62),
    ("Emas", 0xb4631a, 0xffdc80, 0xb88020),
    ("Mawar", 0xff2f74, 0xffa9a0, 0xe03a78),
    ("Es", 0x1c8fd6, 0x9be8ff, 0x4aa8d8),
    ("Neon", 0xff2bd6, 0x22e0ff, 0x9a2be8),
    ("Senja", 0xf0562a, 0x9a4dff, 0xc84a60),
    ("Matcha", 0x5a8f3c, 0xd9e8a0, 0x7a9a4a),
    ("Kopi", 0x7a4a2c, 0xe0b083, 0x9a5f38),
    ("Grafit", 0x5a6472, 0xb9c2cf, 0x78828f),
];

/// Server DNS terenkripsi (DoH): nama, keterangan, alamat. Yang pertama bawaan sistem, terakhir alamat sendiri.
pub const DNS: [(&str, &str, &str); 8] = [
    ("Sistem", "Ikut pengaturan Windows", ""),
    ("Google", "8.8.8.8", "https://dns.google/dns-query"),
    ("Cloudflare", "1.1.1.1", "https://cloudflare-dns.com/dns-query"),
    ("Quad9", "Blokir situs berbahaya", "https://dns.quad9.net/dns-query"),
    ("AdGuard", "Blokir iklan", "https://dns.adguard-dns.com/dns-query"),
    ("OpenDNS", "208.67.222.222", "https://doh.opendns.com/dns-query"),
    ("CleanBrowsing", "Aman untuk keluarga", "https://doh.cleanbrowsing.org/doh/family-filter/"),
    ("Alamat sendiri", "", ""),
];

const SECTIONS: [(&str, &str, &str); 9] = [
    ("Tampilan", "Wallpaper, warna, dan tema", "\u{E790}"),
    ("Khas Madify", "Fitur yang lahir di Madify", "\u{ECAD}"),
    ("Performa", "Memori dan tab yang tidur", "\u{EC4A}"),
    ("Privasi", "Iklan, pelacak, dan jejak", "\u{EA18}"),
    ("Umum", "Bahasa, pencarian, dan penyimpanan", "\u{E713}"),
    ("Pintasan", "Semua tombol cepat", "\u{E765}"),
    ("Akun", "Profil kamu di Madify", "\u{E77B}"),
    ("DNS", "Server alamat yang dipakai Madify", "\u{E774}"),
    ("Tentang", "Versi dan mesin", "\u{E946}"),
];

// Kunci pengaturan yang dibawa Hit::Set.
const WALL: u8 = 0;
const ACCENT: u8 = 1;
const MODE: u8 = 2;
const SLEEP: u8 = 3;
const DISCARD: u8 = 4;
pub(super) const ENGINE: u8 = 5;
const TOGGLE: u8 = 6;
const BUTTON: u8 = 7;
const LIMIT: u8 = 8;
const BURN: u8 = 9;
pub(super) const LANG: u8 = 10;
const DNSKEY: u8 = 11;

const SLEEPS: [u64; 4] = [15, 30, 60, 300];
const DISCARDS: [u64; 4] = [0, 5, 15, 30];
const LIMITS: [u64; 4] = [0, 500, 800, 1500];
const BURNS: [u64; 4] = [5, 10, 30, 60];

#[derive(Clone, Copy, PartialEq)]
enum Look {
    Row,
    /// Pita bergradasi di puncak menu utama.
    Banner,
    /// Ubin cepat; yang berurutan berbagi satu baris.
    Tile,
    /// Tombol zoom; yang berurutan berbagi satu baris dan tidak menutup menu.
    Zoom,
}

pub struct Item {
    look: Look,
    glyph: &'static str,
    text: String,
    key: &'static str,
    on: bool,
    ev: Option<Ev>,
}

enum Kind {
    Menu(Vec<Item>),
    /// Teks, label tombol utama, aksi, dan apakah ada tombol Batal.
    Ask(String, &'static str, Option<Ev>, bool),
    /// Dialog tambah bookmark manual, dengan dua kotak isian.
    AddMark { title: HWND, url: HWND },
    /// Dialog ganti nama grup tab, dengan satu kotak isian.
    Rename { edit: HWND, group: u8 },
}

pub struct Pop {
    kind: Kind,
    sel: i32,
    tag: u8,
    w: i32,
    h: i32,
}

pub fn lerp(a: u32, b: u32, t: f32) -> u32 {
    let f = |s: u32| {
        let (x, y) = ((a >> s & 255) as f32, (b >> s & 255) as f32);
        ((x + (y - x) * t.clamp(0.0, 1.0)) as u32) << s
    };
    f(16) | f(8) | f(0)
}

pub(super) const fn op(c: u32) -> u32 {
    0xff00_0000 | c
}

pub(super) fn inset(r: &RECT, d: i32) -> RECT {
    RECT { left: r.left + d, top: r.top + d, right: r.right - d, bottom: r.bottom - d }
}

impl App {
    pub(super) fn grad(&self) -> (u32, u32) {
        let a = THEMES[self.set.accent.min(THEMES.len() - 1)];
        (op(a.1), op(a.2))
    }
    /// Warna aksen polos untuk teks dan ikon.
    pub(super) fn ac(&self) -> u32 {
        let (a, b) = self.grad();
        lerp(a & 0xffffff, b & 0xffffff, if self.dark { 0.7 } else { 0.15 })
    }
    pub(super) fn glow(&self, h: Hit) -> f32 {
        self.anim.get(&h).copied().unwrap_or(0.0)
    }

    // ---- animasi ----

    fn toggles(&self) -> [bool; 6] {
        [self.set.adblock, self.set.bookmark_bar, self.set.restore, self.set.live_wall, self.set.updates, self.set.side_tabs]
    }

    pub(super) fn moving(&self) -> bool {
        !self.minimized && (self.easing() || self.intro.is_some() || self.tabs.iter().any(|t| t.loading))
    }
    /// Ada tombol atau sakelar yang sedang berubah.
    pub(super) fn easing(&self) -> bool {
        self.intro_moving()
            || self.hover.is_some_and(|h| self.glow(h) < 1.0)
            || self.anim.keys().any(|h| Some(*h) != self.hover)
            || self.toggles().iter().zip(self.tog).any(|(t, v)| v != *t as u8 as f32)
    }

    /// Satu langkah animasi. Timer hanya hidup selama ada yang bergerak.
    pub(super) fn step(&mut self) {
        if let Some(h) = self.hover {
            self.anim.entry(h).or_insert(0.0);
        }
        let hover = self.hover;
        self.anim.retain(|h, v| {
            let to = if Some(*h) == hover { 1.0 } else { 0.0 };
            *v += (to - *v) * 0.34;
            if (to - *v).abs() < 0.03 {
                *v = to;
            }
            *v > 0.0
        });
        let on = self.toggles();
        for (v, t) in self.tog.iter_mut().zip(on) {
            let to = t as u8 as f32;
            *v += (to - *v) * 0.30;
            if (to - *v).abs() < 0.03 {
                *v = to;
            }
        }
        self.spin = (self.spin + if self.anim_ms > 20 { 14.0 } else { 7.0 }) % 360.0;
    }

    // ---- komponen ----

    /// Lebar toolbar. Dengan tab vertikal, tombol jendela dan celah untuk menggeser ikut di baris ini.
    fn bar_w(&self, w: i32) -> i32 {
        if self.set.side_tabs { w - self.s(138 + 32) } else { w }
    }

    pub(super) fn omni_rect(&self, w: i32) -> RECT {
        let x = self.s(166);
        let w = self.bar_w(w);
        rect(x, self.s(47) - self.lift(), (w - x - self.s(162) - self.dl_pill_w(w) - self.ext_w()).max(self.s(60)), self.s(34))
    }

    pub(super) fn button(&mut self, c: &Canvas, r: RECT, glyph: &str, h: Hit, enabled: bool, color: Option<u32>) {
        let k = self.col();
        if enabled {
            let g = self.glow(h);
            if g > 0.0 {
                let press = if self.pressed == Some(h) { self.s(2) } else { 0 };
                c.round(&inset(&r, press), self.s(11), ((g * 255.0) as u32) << 24 | k.hover);
            }
            self.hits.push((r, h));
        }
        let fg = if enabled { lerp(color.unwrap_or(k.text), self.ac(), self.glow(h) * 0.55) } else { lerp(k.bar, k.dim, 0.45) };
        c.text(glyph, &r, &self.fonts.icon, fg, CENTER);
    }

    /// Ikon satu ekstensi tersemat di toolbar: latar saat disorot, lalu ikon aslinya.
    pub(super) fn paint_ext_pin(&mut self, c: &Canvas, r: RECT, i: usize, on: bool) {
        let k = self.col();
        let hit = Hit::Ext(i, super::ext::OPEN);
        let g = self.glow(hit);
        if g > 0.0 {
            let press = if self.pressed == Some(hit) { self.s(2) } else { 0 };
            c.round(&inset(&r, press), self.s(11), ((g * 255.0) as u32) << 24 | k.hover);
        }
        self.hits.push((r, hit));
        let cy = (r.top + r.bottom) / 2;
        let d = self.s(20);
        let ir = rect(r.left + (r.right - r.left - d) / 2, cy - d / 2, d, d);
        match self.ext_icon(i) {
            Some(m) => c.image_round(m, &ir, self.s(5)),
            None => c.text("\u{EA86}", &r, &self.fonts.icon, if on { k.text } else { k.dim }, CENTER),
        }
        // Ekstensi yang dimatikan tampil redup.
        if !on {
            c.round(&ir, self.s(5), 0x9e << 24 | (k.bar & 0xffffff));
        }
    }

    /// Tombol pil. `main` memakai gradasi aksen.
    pub(super) fn pill(&mut self, c: &Canvas, r: RECT, glyph: &str, text: &str, h: Hit, main: bool) {
        let text = tr(text);
        let k = self.col();
        let g = self.glow(h);
        let (a, b) = self.grad();
        let rad = (r.bottom - r.top) / 2;
        let r = if self.pressed == Some(h) { inset(&r, self.s(1)) } else { r };
        if main {
            if g > 0.0 {
                let e = self.s(3);
                c.round2(&inset(&r, -e), rad + e, ((g * 70.0) as u32) << 24 | a & 0xffffff, ((g * 70.0) as u32) << 24 | b & 0xffffff);
            }
            c.round2(&r, rad, a, b);
        } else {
            c.round(&r, rad, op(lerp(k.hover, self.ac(), g * 0.35)));
            c.round(&inset(&r, 1), rad, op(lerp(lerp(k.field, k.hover, 0.5), k.hover, g)));
        }
        let fg = if main { 0xffffff } else { k.text };
        let tw = c.text_width(text, &self.fonts.semi);
        let gw = if glyph.is_empty() { 0 } else { self.s(24) };
        let x = (r.left + r.right - tw - gw) / 2;
        if gw > 0 {
            c.text(glyph, &rect(x, r.top, self.s(16), r.bottom - r.top), &self.fonts.icon, fg, CENTER);
        }
        c.text(text, &rect(x + gw, r.top, tw + self.s(4), r.bottom - r.top), &self.fonts.semi, fg, LEFT);
        self.hits.push((r, h));
    }

    pub(super) fn toggle(&self, c: &Canvas, right: i32, cy: i32, i: usize) {
        let k = self.col();
        let (s, v) = (|n: i32| self.s(n), self.tog[i]);
        let r = rect(right - s(46), cy - s(13), s(46), s(26));
        c.round(&r, s(13), op(lerp(k.hover, k.dim, 0.35)));
        let (a, b) = self.grad();
        let al = ((v * 255.0) as u32) << 24;
        c.round2(&r, s(13), al | a & 0xffffff, al | b & 0xffffff);
        let x = r.left + s(3) + (s(20) as f32 * v) as i32;
        c.round(&rect(x, r.top + s(4), s(20), s(20)), s(10), 0x33000000);
        c.round(&rect(x, r.top + s(3), s(20), s(20)), s(10), 0xffff_ffff);
    }

    /// Pilihan bersegmen. Mengembalikan tepi kirinya.
    pub(super) fn segments(&mut self, c: &Canvas, right: i32, cy: i32, labels: &[&str], sel: usize, key: u8) -> i32 {
        let k = self.col();
        let dpi = self.dpi;
        let s = move |v: i32| v * dpi / 96;
        let ws: Vec<i32> = labels.iter().map(|l| c.text_width(tr(l), &self.fonts.semi) + s(26)).collect();
        let total: i32 = ws.iter().sum::<i32>() + s(8);
        let r = rect(right - total, cy - s(18), total, s(36));
        c.round(&r, s(18), op(k.page));
        let mut x = r.left + s(4);
        let (a, b) = self.grad();
        for (i, l) in labels.iter().enumerate() {
            let h = Hit::Set(key, i as u8);
            let p = rect(x, r.top + s(4), ws[i], s(28));
            let g = self.glow(h);
            if i == sel {
                c.round2(&p, s(14), a, b);
            } else if g > 0.0 {
                c.round(&p, s(14), ((g * 255.0) as u32) << 24 | k.hover);
            }
            c.text(tr(l), &p, &self.fonts.semi, if i == sel { 0xffffff } else { lerp(k.dim, k.text, g) }, CENTER);
            self.hits.push((p, h));
            x += ws[i];
        }
        r.left
    }

    pub(super) fn card(&self, c: &Canvas, r: &RECT, g: f32) {
        let k = self.col();
        c.round(r, self.s(16), op(lerp(k.hover, self.ac(), g * 0.4)));
        c.round(&inset(r, 1), self.s(15), op(lerp(k.field, k.hover, g * 0.35)));
    }

    /// Ikon dalam kotak bulat berwarna aksen transparan.
    pub(super) fn chip(&self, c: &Canvas, x: i32, cy: i32, d: i32, glyph: &str) {
        let (a, b) = self.grad();
        let r = rect(x, cy - d / 2, d, d);
        c.round2(&r, d / 3, 0x38 << 24 | a & 0xffffff, 0x38 << 24 | b & 0xffffff);
        c.text(glyph, &r, &self.fonts.icon, self.ac(), CENTER);
    }

    /// Kartu baris pengaturan: ikon, judul, keterangan. `end` = batas kanan teks.
    pub(super) fn row_card(&self, c: &Canvas, r: RECT, glyph: &str, title: &str, sub: &str, end: i32, g: f32) {
        let k = self.col();
        let s = |v: i32| self.s(v);
        self.card(c, &r, g);
        let cy = (r.top + r.bottom) / 2;
        self.chip(c, r.left + s(16), cy, s(38), glyph);
        let l = r.left + s(68);
        c.text(tr(title), &RECT { left: l, top: cy - s(21), right: end - s(12), bottom: cy + s(1) }, &self.fonts.bold, k.text, LEFT);
        c.text(tr(sub), &RECT { left: l, top: cy, right: end - s(12), bottom: cy + s(20) }, &self.fonts.small, k.dim, LEFT);
    }

    pub(super) fn badge(&self, c: &Canvas, url: &str, title: &str, x: i32, y: i32, d: i32, icon: Option<&Rc<Image>>) {
        let r = rect(x, y, d, d);
        if let Some(i) = icon {
            c.image(i, &r);
            return;
        }
        let sum: usize = host_of(url).bytes().map(usize::from).sum();
        let (_, a, b, _) = THEMES[sum % THEMES.len()];
        c.round2(&r, d / 3, op(a), op(lerp(a, b, 0.6)));
        let ch: String = title.chars().find(|c| c.is_alphanumeric()).unwrap_or('?').to_uppercase().collect();
        c.text(&ch, &r, if d > self.s(24) { &self.fonts.bold } else { &self.fonts.small }, 0xffffff, CENTER);
    }

    // ---- gambar utama ----

    pub fn paint(&mut self, dc: HDC) {
        let mut r = RECT::default();
        let _ = unsafe { GetClientRect(self.hwnd, &mut r) };
        if r.right <= 0 || r.bottom <= 0 {
            return;
        }
        if self.intro.is_some() {
            let buf = Surface::new(dc, r.right, r.bottom);
            self.hits.clear();
            self.paint_intro(&buf);
            buf.copy_to(dc, 0, 0);
            return;
        }
        let web = self.tabs[self.active].shown;
        let top = self.chrome_h();
        let h = if web { top } else { r.bottom };
        if h == 0 {
            return;
        }
        let buf = Surface::new(dc, r.right, h);
        self.hits.clear();
        let side = self.content.left;
        if !web {
            self.scroll_max = 0;
            // Halaman selalu digambar mulai dari kiri nol, lalu digeser ke kanan bar tab samping.
            let real = self.content;
            let part = (side > 0).then(|| Surface::new(dc, real.right - side, h));
            let whole = &buf;
            let buf = part.as_ref().unwrap_or(whole);
            self.content = RECT { left: 0, right: real.right - side, ..real };
            match self.tabs[self.active].page {
                Page::Home => self.paint_home(buf),
                Page::Settings => self.paint_settings(buf),
                Page::Downloads => self.paint_downloads(buf),
                Page::Extensions => self.paint_exts(buf),
                Page::Web if self.tabs[self.active].err.is_some() => {
                    let (t, u) = self.tabs[self.active].err.unwrap_or_default();
                    self.paint_error(&Canvas::new(buf.dc), t, u);
                }
                Page::Web => {
                    let c = Canvas::new(buf.dc);
                    let a = self.content;
                    c.fill(&a, self.col().page);
                    let (cx, cy, d) = (a.right / 2, (a.top + a.bottom) / 2, self.s(76));
                    c.logo(cx - self.s(19), cy - self.s(20), self.s(38));
                    c.arc(&rect(cx - d / 2, cy - d / 2, d, d), self.s(3), op(self.ac()), self.spin, 100.0);
                }
                _ => self.paint_list(buf),
            }
            self.content = real;
            if let Some(p) = &part {
                self.hits.iter_mut().for_each(|(r, _)| (r.left, r.right) = (r.left + side, r.right + side));
                p.copy_to(whole.dc, side, 0);
            }
        }
        if top > 0 {
            // Bagian halaman yang tergulir ke bawah toolbar tidak boleh menangkap klik.
            self.hits.iter_mut().for_each(|(r, _)| r.top = r.top.max(top));
            self.paint_chrome(&buf, r.right);
        }
        if side > 0 {
            let bar = Surface::new(dc, side, r.bottom - top);
            self.paint_side(&bar, top);
            bar.copy_to(if web { dc } else { buf.dc }, 0, top);
        }
        buf.copy_to(dc, 0, 0);
        if self.scroll > self.scroll_max {
            // Isi halaman memendek (baris dihapus, jendela membesar): gambar ulang pada posisi yang sah.
            self.scroll = self.scroll_max;
            post(Ev::Anim);
        }
    }

    fn paint_chrome(&mut self, buf: &Surface, w: i32) {
        let c = Canvas::new(buf.dc);
        let k = self.col();
        let dpi = self.dpi;
        let s = move |v: i32| v * dpi / 96;
        let h = self.chrome_h();
        let (ga, gb) = self.grad();
        let ac = self.ac();
        let base = if self.private { lerp(k.bar, 0x4a2a86, 0.45) } else { k.bar };
        c.fill(&rect(0, 0, w, h), base);

        // kartu pemberitahuan versi baru
        if let Some(v) = self.news.as_ref().map(|n| n.version.clone()) {
            let r = rect(s(10), h - s(NOTICE) + s(4), w - s(20), s(NOTICE - 12));
            c.round2(&r, s(16), ga, gb);
            c.round(&inset(&r, s(1)), s(15), op(lerp(k.field, ga & 0xffffff, 0.10)));
            c.logo(r.left + s(16), r.top + s(11), s(32));
            let close = rect(r.right - s(42), r.top + s(11), s(32), s(32));
            self.button(&c, close, "\u{E8BB}", Hit::NoNews, true, Some(k.dim));
            let label = if self.fetching { "Mengunduh…" } else { "Perbarui" };
            let bw = c.text_width(tr(label), &self.fonts.semi) + s(62);
            let b = rect(close.left - s(8) - bw, r.top + s(9), bw, s(36));
            self.pill(&c, b, "\u{E896}", label, Hit::Upgrade, !self.fetching);
            let l = r.left + s(62);
            c.text(&trf("Madify {} sudah tersedia", &[&v]), &RECT { left: l, top: r.top + s(8), right: b.left - s(10), bottom: r.top + s(29) }, &self.fonts.bold, k.text, LEFT);
            let sub = tr("Madify dibuka ulang setelah diperbarui, tab kamu tetap ada");
            c.text(sub, &RECT { left: l, top: r.top + s(28), right: b.left - s(10), bottom: r.top + s(47) }, &self.fonts.small, k.dim, LEFT);
        }

        // tombol jendela
        let zoomed = unsafe { IsZoomed(self.hwnd) }.as_bool();
        for (i, (g, hit)) in [("\u{E8BB}", Hit::Close), (if zoomed || self.full() { "\u{E923}" } else { "\u{E922}" }, Hit::Max), ("\u{E921}", Hit::Min)].into_iter().enumerate() {
            let r = rect(w - s(46) * (i as i32 + 1), 0, s(46), s(36));
            let v = self.glow(hit);
            if v > 0.0 {
                c.fill(&r, lerp(base, if hit == Hit::Close { 0xe0263c } else { k.hover }, v));
            }
            c.text(g, &r, &self.fonts.tiny, k.text, CENTER);
            self.hits.push((r, hit));
        }

        if !self.set.side_tabs {
            let avail = w - s(10 + 44 + 138 + 24);
            let pin_w = s(44);
            enum Slot { Head(u8), Tab(usize) }
            let mut slots: Vec<Slot> = Vec::new();
            let (mut headw, mut vis, mut prev) = (0, 0, 0u8);
            for i in 0..self.tabs.len() {
                let g = self.tabs[i].group;
                if g != 0 && g != prev {
                    headw += self.head_w(&c, g);
                    slots.push(Slot::Head(g));
                }
                prev = g;
                if g != 0 && self.groups.get(g as usize - 1).is_some_and(|gr| gr.collapsed) {
                    continue;
                }
                if !self.tabs[i].pinned {
                    vis += 1;
                }
                slots.push(Slot::Tab(i));
            }
            let pins = slots.iter().filter(|sl| matches!(sl, Slot::Tab(i) if self.tabs[*i].pinned)).count() as i32;
            self.tab_w = ((avail - pins * pin_w - headw) / vis.max(1)).clamp(1, s(224));
            let mut x = s(10);
            for sl in &slots {
                match *sl {
                    Slot::Head(g) => {
                        let hw = self.head_w(&c, g);
                        self.paint_group_head(&c, g, rect(x, s(6), hw - s(4), s(33)), 0);
                        x += hw;
                    }
                    Slot::Tab(i) => {
                        let tw = if self.tabs[i].pinned { pin_w } else { self.tab_w };
                        self.paint_tab(&c, i, rect(x, s(6), (tw - s(4)).max(1), s(33)), tw, 0);
                        x += tw;
                    }
                }
            }
            self.button(&c, rect(x + s(2), s(7), s(32), s(31)), "\u{E710}", Hit::NewTab, true, None);
        }

        let t = &self.tabs[self.active];
        let (page, loading, burn, translated, translating) = (t.page, t.loading, t.burn.is_some(), t.translated, t.translating);
        let back = page != Page::Home;
        let fwd = if page == Page::Web { t.fwd } else { !t.url.is_empty() };
        let url = t.url.clone();
        // Dengan tab vertikal toolbar menempati baris paling atas, di kiri tombol jendela.
        let (full_w, w, y) = (w, self.bar_w(w), s(47) - self.lift());
        self.button(&c, rect(s(10), y, s(34), s(34)), "\u{E72B}", Hit::Back, back, None);
        self.button(&c, rect(s(47), y, s(34), s(34)), "\u{E72A}", Hit::Forward, fwd, None);
        let g = if loading && page == Page::Web { "\u{E711}" } else { "\u{E72C}" };
        self.button(&c, rect(s(84), y, s(34), s(34)), g, Hit::Reload, true, None);
        self.button(&c, rect(s(121), y, s(34), s(34)), "\u{E80F}", Hit::Home, true, None);

        let o = self.omni_rect(full_w);
        let focused = unsafe { GetFocus() } == self.edit;
        if focused {
            c.round2(&inset(&o, -s(5)), s(22), 0x30 << 24 | ga & 0xffffff, 0x30 << 24 | gb & 0xffffff);
            c.round2(&inset(&o, -s(2)), s(19), ga, gb);
        } else {
            let g = self.glow(Hit::Omni);
            c.round(&inset(&o, -1), s(18), op(lerp(k.hover, ac, g * 0.6)));
        }
        c.round(&o, s(17), op(k.field));
        self.hits.push((o, Hit::Omni));
        let (g, fg) = match page {
            Page::Web if burn => ("\u{ECAD}", 0xffa63a),
            Page::Web if url.starts_with("https://") => ("\u{E72E}", ac),
            Page::Web => ("\u{E7BA}", 0xffb03a),
            _ => ("\u{E721}", k.dim),
        };
        c.text(g, &rect(o.left + s(9), o.top, s(22), s(34)), &self.fonts.icon, fg, CENTER);
        if page == Page::Web {
            let has_media = !self.tabs[self.active].media.is_empty();
            let tr_x = if self.private { o.right - s(34) } else { o.right - s(64) };
            if has_media {
                self.button(&c, rect(tr_x - s(30), o.top + s(3), s(28), s(28)), "\u{E714}", Hit::Media, true, Some(ac));
            }
            let tr_col = if translated || translating { ac } else { k.dim };
            self.button(&c, rect(tr_x, o.top + s(3), s(28), s(28)), "\u{F2B7}", Hit::Translate, true, Some(tr_col));
            if !self.private {
                let marked = self.marks.iter().any(|m| m.url == url);
                let (g, col) = if marked { ("\u{E735}", ac) } else { ("\u{E734}", k.dim) };
                self.button(&c, rect(o.right - s(34), o.top + s(3), s(28), s(28)), g, Hit::Star, true, Some(col));
            }
        }

        self.offer_w = 0;
        if let Some(label) = self.ext_offer() {
            let bw = c.text_width(tr(label), &self.fonts.semi) + s(28);
            // Di jendela sempit alamatnya lebih penting daripada tombolnya.
            if o.right - o.left > bw + s(170) {
                let media_pad = if page == Page::Web && !self.tabs[self.active].media.is_empty() { s(30) } else { 0 };
                let right_pad = if self.private { s(38) } else { s(68) } + media_pad;
                let r = rect(o.right - right_pad - bw, o.top + s(4), bw, s(26));
                let hit = Hit::Ext(0, super::ext::INSTALL);
                let main = label != "Terpasang";
                if main {
                    c.round2(&inset(&r, -(s(2) as f32 * self.glow(hit)) as i32), s(14), ga, gb);
                } else {
                    c.round(&r, s(13), op(k.hover));
                }
                c.text(tr(label), &r, &self.fonts.semi, if main { 0xffffff } else { k.text }, CENTER);
                self.hits.push((r, hit));
                self.offer_w = bw + s(8);
            }
        }

        // Meter Api: isi pil mengikuti pemakaian memori
        let pw = self.dl_pill_w(w);
        if self.ext_w() > 0 {
            let px = w - s(152) - pw - s(40);
            let bar = self.ext_bar();
            let n = bar.len() as i32;
            for (idx, (i, on)) in bar.into_iter().enumerate() {
                let bx = px - (n - idx as i32) * s(34);
                self.paint_ext_pin(&c, rect(bx, y, s(34), s(34)), i, on);
            }
            self.button(&c, rect(px, y, s(34), s(34)), "\u{EA86}", Hit::Ext(0, super::ext::PUZZLE), true, None);
        }
        if pw > 0 {
            self.paint_dl_pill(&c, rect(w - s(152) - pw, y + s(1), pw - s(8), s(32)));
        }
        let m = rect(w - s(152), y + s(1), s(98), s(32));
        let g = self.glow(Hit::Meter);
        c.round(&m, s(16), op(lerp(k.hover, ac, g * 0.6)));
        c.round(&inset(&m, 1), s(15), op(lerp(k.field, k.hover, g)));
        let heat = self.heat();
        let hot = lerp(0x3cc98a, 0xffa63a, heat * 2.0);
        let hot = if heat > 0.5 { lerp(0xffa63a, 0xff3b4e, heat * 2.0 - 1.0) } else { hot };
        let d = rect(m.left + s(7), m.top + s(6), s(20), s(20));
        c.arc(&d, s(2), op(k.hover), 0.0, 360.0);
        c.arc(&d, s(2), op(hot), -90.0, (360.0 * heat).max(8.0));
        c.text("\u{ECAD}", &d, &self.fonts.tiny, hot, CENTER);
        let label = match &self.doused {
            Some((_, Some(mb), _)) if *mb > 0 => format!("−{mb} MB"),
            Some((_, Some(_), _)) => tr("Sudah hemat").into(),
            Some(_) => tr("Padam…").into(),
            None => format!("{} MB", self.mem_total()),
        };
        c.text(&label, &rect(m.left + s(32), m.top, s(64), s(32)), &self.fonts.small, k.text, LEFT);
        self.hits.push((m, Hit::Meter));
        self.button(&c, rect(w - s(44), y, s(34), s(34)), "\u{E712}", Hit::Menu, true, None);

        let w = full_w;
        if self.set.bookmark_bar {
            let mut x = s(10);
            for i in 0..self.marks.len() {
                let m = &self.marks[i];
                let bw = (c.text_width(&m.title, &self.fonts.small) + s(40)).min(s(180));
                if x + bw > w - s(8) {
                    break;
                }
                let r = rect(x, s(88) - self.lift(), bw, s(27));
                let g = self.glow(Hit::Mark(i));
                if g > 0.0 {
                    c.round(&r, s(9), ((g * 255.0) as u32) << 24 | k.hover);
                }
                self.badge(&c, &m.url, &m.title, x + s(8), r.top + s(5), s(16), self.icons.get(host_of(&m.url)));
                c.text(&m.title, &rect(x + s(30), r.top, bw - s(36), s(27)), &self.fonts.small, lerp(k.dim, k.text, 0.5 + g * 0.5), LEFT);
                self.hits.push((r, Hit::Mark(i)));
                x += bw + s(4);
            }
        }
        if loading && page == Page::Web {
            // garis muat yang berjalan
            let seg = w / 3;
            let x = ((self.spin / 360.0) * (w + seg) as f32) as i32 - seg;
            c.fill(&rect(0, h - s(2), w, s(2)), k.hover);
            c.round2(&rect(x, h - s(2), seg, s(3)), s(1), ga, gb);
        } else if page != Page::Home {
            c.fill(&rect(0, h - 1, w, 1), k.field);
        }
    }

    fn group_label(&self, g: u8) -> String {
        match self.groups.get(g as usize - 1) {
            Some(info) if info.collapsed => {
                let n = self.tabs.iter().filter(|t| t.group == g).count();
                format!("{} {}", info.name, n)
            }
            Some(info) => info.name.clone(),
            None => String::new(),
        }
    }

    fn head_w(&self, c: &Canvas, g: u8) -> i32 {
        self.s(34) + c.text_width(&self.group_label(g), &self.fonts.ui)
    }

    /// Kepala grup di bar tab: titik warna + nama, klik untuk lipat/buka.
    fn paint_group_head(&mut self, c: &Canvas, g: u8, r: RECT, dy: i32) {
        let dpi = self.dpi;
        let s = move |v: i32| v * dpi / 96;
        let k = self.col();
        let Some(col) = self.groups.get(g as usize - 1).map(|g| Self::GROUP_COLS[(g.color as usize - 1) % 6]) else { return };
        let label = self.group_label(g);
        c.round(&r, s(9), 0x3300_0000 | (col & 0xff_ffff));
        c.round(&rect(r.left + s(9), r.top + s(12), s(9), s(9)), s(4), 0xff00_0000 | col);
        c.text(&label, &RECT { left: r.left + s(24), top: r.top, right: r.right - s(6), bottom: r.bottom }, &self.fonts.ui, k.text, LEFT);
        self.hits.push((RECT { top: r.top + dy, bottom: r.bottom + dy, ..r }, Hit::Group(g)));
    }

    /// Warna strip untuk grup tab 1..=6.
    const GROUP_COLS: [u32; 6] = [0x00e0_263c, 0x00ff_8a2a, 0x00f2_c230, 0x003e_c46d, 0x003a_88ff, 0x009b_6bff];

    /// Satu tab di `r`. `tw` = lebar jatahnya; `dy` = jarak kanvas dari atas jendela (nol untuk bar tab atas).
    fn paint_tab(&mut self, c: &Canvas, i: usize, r: RECT, tw: i32, dy: i32) {
        let k = self.col();
        let dpi = self.dpi;
        let s = move |v: i32| v * dpi / 96;
        let (ga, gb) = self.grad();
        let ac = self.ac();
        let down = |r: RECT| RECT { top: r.top + dy, bottom: r.bottom + dy, ..r };
        let t = &self.tabs[i];
        let (id, on) = (t.id, i == self.active);
        let v = self.glow(Hit::Tab(id)).max(self.glow(Hit::TabClose(id))).max(self.glow(Hit::TabAudio(id)));
        if on {
            c.round(&r, s(11), op(lerp(k.hover, ac, 0.22)));
            c.round(&inset(&r, 1), s(10), op(k.hover));
        } else if v > 0.0 {
            c.round(&r, s(11), ((v * 255.0) as u32) << 24 | k.field);
        } else if dy == 0 && i + 1 < self.tabs.len() && i + 1 != self.active {
            c.fill(&rect(r.right + s(1), r.top + s(10), 1, s(13)), k.hover);
        }
        if let Some(end) = t.burn {
            // sumbu Tab Bara: memendek sampai tab hangus
            let total = (self.set.burn_min * 60).max(1) as f32;
            let left = (end.saturating_duration_since(Instant::now()).as_secs_f32() / total).clamp(0.0, 1.0);
            let full = r.right - r.left - s(20);
            let len = ((full as f32 * left) as i32).max(s(4));
            c.round(&rect(r.left + s(10), r.bottom - s(3), full, s(2)), s(1), op(k.field));
            c.round2(&rect(r.left + s(10), r.bottom - s(3), len, s(2)), s(1), 0xffe0_2a55, 0xffff_a63a);
            c.round(&rect(r.left + s(8) + len, r.bottom - s(5), s(6), s(6)), s(3), 0xffff_d070);
        } else if on {
            let (m, half) = ((r.left + r.right) / 2, s(13).min(tw / 4));
            c.round2(&rect(m - half, r.bottom - s(3), half * 2, s(3)), s(2), ga, gb);
        }
        if t.group != 0 {
            if let Some(col) = self.groups.get(t.group as usize - 1).map(|g| g.color) {
                let gc = 0xff00_0000 | Self::GROUP_COLS[(col as usize - 1) % 6];
                c.round(&rect(r.left + s(7), r.top + s(2), (r.right - r.left - s(14)).max(s(4)), s(3)), s(2), gc);
            }
        }
        self.hits.push((down(r), Hit::Tab(id)));
        let mut x = r.left + s(11);
        let mut right = r.right - s(6);
        if tw >= s(40) {
            let iy = r.top + s(8);
            let ir = rect(x, iy, s(16), s(16));
            if t.loading {
                c.arc(&ir, s(2), op(ac), self.spin, 260.0);
            } else if t.burn.is_some() && t.page != Page::Web {
                c.text("\u{ECAD}", &ir, &self.fonts.icon, 0xffa63a, CENTER);
            } else if t.page == Page::Web {
                self.badge(c, &t.url, t.label(), x, iy, s(16), t.icon.as_ref());
            } else {
                let g = match t.page {
                    Page::History => "\u{E81C}",
                    Page::Bookmarks => "\u{E734}",
                    Page::Settings => "\u{E713}",
                    Page::Memory => "\u{E950}",
                    Page::Downloads => "\u{E896}",
                    Page::Extensions => "\u{EA86}",
                    _ => "",
                };
                if g.is_empty() {
                    c.logo(x - s(1), iy - s(1), s(18));
                } else {
                    c.text(g, &ir, &self.fonts.icon, ac, CENTER);
                }
            }
            x += s(25);
        }
        let close = tw >= s(90) || (on && tw >= s(64));
        let sleeping = t.page == Page::Web && t.view.as_ref().is_none_or(|v| v.suspended) && !t.creating;
        let audio = (t.audio || t.muted).then_some(t.muted);
        if close {
            let cr = rect(right - s(21), r.top + s(6), s(21), s(21));
            if on || v > 0.0 {
                let g = self.glow(Hit::TabClose(id));
                if g > 0.0 {
                    c.round(&cr, s(7), ((g * 255.0) as u32) << 24 | 0xe0263c);
                }
                c.text("\u{E8BB}", &cr, &self.fonts.tiny, lerp(k.dim, 0xffffff, g), CENTER);
            }
            self.hits.push((down(cr), Hit::TabClose(id)));
            right -= s(25);
        }
        if let (Some(m), true) = (audio, tw >= s(110)) {
            let ar = rect(right - s(20), r.top + s(6), s(20), s(21));
            c.text(if m { "\u{E74F}" } else { "\u{E767}" }, &ar, &self.fonts.icon, ac, CENTER);
            self.hits.push((down(ar), Hit::TabAudio(id)));
            right -= s(24);
        }
        if right > x + s(12) {
            let fg = if on { k.text } else if sleeping { lerp(k.bar, k.dim, 0.6) } else { lerp(k.dim, k.text, v) };
            c.text(t.label(), &RECT { left: x, top: r.top, right, bottom: r.bottom - s(1) }, &self.fonts.ui, fg, LEFT);
        }
    }

    /// Bar tab samping, digambar di kanvasnya sendiri yang mulai di `dy`.
    fn paint_side(&mut self, buf: &Surface, dy: i32) {
        let c = Canvas::new(buf.dc);
        let k = self.col();
        let dpi = self.dpi;
        let s = move |v: i32| v * dpi / 96;
        let base = if self.private { lerp(k.bar, 0x4a2a86, 0.45) } else { k.bar };
        c.fill(&rect(0, 0, buf.w, buf.h), base);
        let (w, step, top) = (buf.w - s(16), s(37), s(46));
        enum Slot { Head(u8), Tab(usize) }
        let mut slots: Vec<Slot> = Vec::new();
        let mut prev = 0u8;
        for i in 0..self.tabs.len() {
            let g = self.tabs[i].group;
            if g != 0 && g != prev {
                slots.push(Slot::Head(g));
            }
            prev = g;
            if g != 0 && self.groups.get(g as usize - 1).is_some_and(|gr| gr.collapsed) {
                continue;
            }
            slots.push(Slot::Tab(i));
        }
        let n = slots.len() as i32;
        let act = slots.iter().position(|sl| matches!(sl, Slot::Tab(i) if *i == self.active)).unwrap_or(0) as i32;
        let view = (buf.h - top - s(6)).max(step);
        let id = self.tabs[self.active].id;
        if id != self.side_seen {
            self.side_seen = id;
            let y = act * step;
            self.side_scroll = self.side_scroll.min(y).max(y + step - view);
        }
        self.side_scroll = self.side_scroll.clamp(0, (n * step - view).max(0));
        for (si, sl) in slots.iter().enumerate() {
            let y = top + si as i32 * step - self.side_scroll;
            if y + step > top && y < buf.h {
                match *sl {
                    Slot::Head(g) => self.paint_group_head(&c, g, rect(s(8), y, w, s(33)), dy),
                    Slot::Tab(i) => self.paint_tab(&c, i, rect(s(8), y, w, s(33)), w + s(4), dy),
                }
            }
        }
        // Kepala digambar terakhir supaya tab yang tergulir tidak menembusnya.
        c.fill(&rect(0, 0, buf.w, top), base);
        let r = rect(s(8), s(6), w, s(33));
        let real = RECT { top: r.top + dy, bottom: r.bottom + dy, ..r };
        self.hits.iter_mut().filter(|(_, h)| matches!(h, Hit::Tab(_) | Hit::TabClose(_) | Hit::TabAudio(_) | Hit::Group(_))).for_each(|(r, _)| r.top = r.top.max(dy + top));
        let g = self.glow(Hit::NewTab);
        c.round(&r, s(11), op(lerp(lerp(k.field, base, 0.35), k.hover, g)));
        let wide = w > s(100);
        c.text("\u{E710}", &rect(r.left + if wide { s(9) } else { (w - s(20)) / 2 }, r.top, s(20), s(33)), &self.fonts.icon, self.ac(), CENTER);
        if wide {
            c.text(tr("Tab baru"), &RECT { left: r.left + s(36), right: r.right - s(8), ..r }, &self.fonts.semi, k.text, LEFT);
        }
        self.hits.push((real, Hit::NewTab));
        c.fill(&rect(buf.w - 1, 0, 1, buf.h), k.field);
    }

    // ---- home ----

    /// Kunci wallpaper; Kawah Hidup ikut berubah bersama memori dan jam.
    fn wall_key(&self) -> String {
        if self.set.wallpaper == "tema:0" && self.set.live_wall {
            let hour = unsafe { GetLocalTime() }.wHour;
            return format!("tema:0|{}|{}", self.lava, scene::phase(hour));
        }
        self.set.wallpaper.clone()
    }

    /// Siapkan bitmap wallpaper. Tema bawaan dilukis di thread lain supaya antarmuka tidak tersendat.
    pub(super) fn prepare_wall(&mut self, dc: HDC, w: i32, h: i32) {
        let key = self.wall_key();
        if self.wall.as_ref().is_some_and(|(k, s)| *k == key && s.w == w && s.h == h) {
            return;
        }
        if let Some(i) = key.strip_prefix("file:").and_then(|n| Image::from_file(&self.dir.join(n))) {
            let sf = Surface::new(dc, w, h);
            let c = Canvas::new(sf.dc);
            c.cover(&i, w, h);
            c.round(&rect(-9, -9, w + 18, h + 18), 1, 0x4d000000); // gelapkan supaya teks terbaca
            drop(c);
            self.wall = Some((key, sf));
        } else if self.painting.is_none() {
            let mut p = key.strip_prefix("tema:").unwrap_or("0").split('|').map(|n| n.parse::<usize>().unwrap_or(0));
            let (n, heat, phase) = (p.next().unwrap_or(0), p.next().unwrap_or(2), p.next().unwrap_or(3));
            if self.wall.is_none() {
                // Versi seperdelapan ukuran, siap dalam sekejap, supaya tidak ada layar kosong.
                let (sw, sh) = ((w / 8).max(1), (h / 8).max(1));
                let px = scene::render(n, heat as f32 / 4.0, phase, sw as usize, sh as usize);
                self.wall = Some(("kecil".into(), Surface::from_pixels(dc, &px, sw, sh)));
            }
            let (tx, rx) = std::sync::mpsc::channel();
            self.painting = Some(rx);
            let hwnd = self.hwnd.0 as isize;
            std::thread::spawn(move || {
                let px = scene::render(n, heat as f32 / 4.0, phase, w as usize, h as usize);
                let _ = tx.send((key, w, h, px));
                let _ = unsafe { PostMessageW(Some(HWND(hwnd as _)), WM_SCENE, WPARAM(0), LPARAM(0)) };
            });
        }
    }

    fn paint_home(&mut self, buf: &Surface) {
        let (w, h) = (self.content.right.max(1), (self.content.bottom - self.content.top).max(1));
        let top = self.content.top;
        self.prepare_wall(buf.dc, w, h);
        let c = Canvas::new(buf.dc);
        match &self.wall {
            Some((_, sf)) if sf.w == w && sf.h == h => sf.copy_to(buf.dc, 0, top),
            Some((_, sf)) => sf.stretch_to(buf.dc, 0, top, w, h),
            None => c.fill(&self.content, 0x120a1c),
        }
        let dpi = self.dpi;
        let s = move |v: i32| v * dpi / 96;
        let (ga, gb) = self.grad();
        // Teks dengan bayangan supaya terbaca di atas wallpaper apa pun.
        let shadow = |t: &str, r: RECT, f: &Font| {
            let d = s(1);
            c.text(t, &RECT { top: r.top + d, bottom: r.bottom + d, ..r }, f, 0x140a18, CENTER);
            c.text(t, &r, f, 0xffffff, CENTER);
        };
        let t = unsafe { GetLocalTime() };
        let y = top + (h / 2 - s(232)).max(s(4));
        let burn = self.tabs[self.active].burn;
        let line = match burn {
            Some(end) => {
                let left = end.saturating_duration_since(Instant::now()).as_secs();
                trf("Tab Bara  ·  hangus dalam {} menit  ·  tanpa riwayat", &[&left.div_ceil(60)])
            }
            None => {
                let hello = match t.wHour {
                    4..=10 => tr("Selamat pagi"),
                    11..=14 => tr("Selamat siang"),
                    15..=17 => tr("Selamat sore"),
                    _ => tr("Selamat malam"),
                };
                match self.first_name() {
                    Some(n) => format!("{hello}, {n}  ·  {}", date(&t, false)),
                    None => format!("{hello}  ·  {}", date(&t, false)),
                }
            }
        };
        shadow(&format!("{:02}:{:02}", t.wHour, t.wMinute), rect(0, y, w, s(112)), &self.fonts.clock);
        shadow(&line, rect(0, y + s(112), w, s(26)), &self.fonts.bold);

        let bw = s(600).min(w - s(40));
        let b = rect((w - bw) / 2, y + s(164), bw, s(56));
        let v = self.glow(Hit::Omni);
        let al = |lo: f32, hi: f32| ((lo + (hi - lo) * v) as u32) << 24;
        c.round2(&inset(&b, -s(6)), s(34), al(0.0, 70.0) | ga & 0xffffff, al(0.0, 70.0) | gb & 0xffffff);
        c.round(&rect(b.left - s(3), b.top + s(3), bw + s(6), s(59)), s(30), 0x40000000);
        c.round2(&inset(&b, -s(2)), s(30), op(ga), op(gb));
        c.round(&b, s(28), 0xf21a1522);
        c.logo(b.left + s(17), b.top + s(14), s(27));
        c.text(tr("Cari di web atau ketik alamat"), &rect(b.left + s(58), b.top, bw - s(120), s(56)), &self.fonts.bold, lerp(0xb9b1c8, 0xffffff, v), LEFT);
        let go = rect(b.right - s(48), b.top + s(8), s(40), s(40));
        c.round2(&go, s(20), ga, gb);
        c.text("\u{E721}", &go, &self.fonts.icon, 0xffffff, CENTER);
        self.hits.push((b, Hit::Omni));

        let n = self.marks.len().min(12);
        let per = ((w - s(20)) / s(108)).clamp(1, 6) as usize;
        for i in 0..n {
            let row = i / per;
            let cols = per.min(n - row * per) as i32;
            let x = (w - cols * s(108)) / 2 + (i % per) as i32 * s(108);
            let r = rect(x + s(4), b.bottom + s(28) + row as i32 * s(108), s(100), s(100));
            if r.bottom > top + h {
                break;
            }
            let v = self.glow(Hit::Mark(i));
            let lift = (s(4) as f32 * v) as i32;
            let tile = rect(x + s(22), r.top + s(6) - lift, s(64), s(64));
            c.round(&rect(tile.left, tile.top + s(4) + lift, s(64), s(64)), s(20), 0x40000000);
            c.round(&inset(&tile, -1), s(21), 0x40ffffff);
            if v > 0.0 {
                let a = ((v * 255.0) as u32) << 24;
                c.round2(&inset(&tile, -s(2)), s(22), a | ga & 0xffffff, a | gb & 0xffffff);
            }
            c.round(&tile, s(20), 0xe61a1522);
            let m = &self.marks[i];
            self.badge(&c, &m.url, &m.title, tile.left + s(17), tile.top + s(17), s(30), self.icons.get(host_of(&m.url)));
            shadow(&m.title, rect(x + s(4), r.top + s(74), s(100), s(22)), &self.fonts.small);
            self.hits.push((r, Hit::Mark(i)));
        }

        // baris tombol bawah
        let by = top + h - s(52);
        let mut x = s(16);
        let count = engine::BLOCK_COUNT.get();
        let mut chips: Vec<(&str, String, Hit)> = vec![("\u{ECAD}", tr("Tab Bara").into(), Hit::Burn)];
        if count > 0 {
            chips.push(("\u{EA18}", trf("{} iklan dan pelacak diblokir", &[&count]), Hit::Shield));
        }
        chips.push(("\u{E790}", tr("Wallpaper").into(), Hit::Wall));
        for (g, text, hit) in chips {
            let tw = c.text_width(&text, &self.fonts.semi);
            let cw = tw + s(54);
            if hit == Hit::Wall {
                x = w - cw - s(16);
            }
            let r = rect(x, by, cw, s(38));
            let v = self.glow(hit);
            c.round(&inset(&r, -1), s(20), 0x38ffffff);
            if v > 0.0 {
                let a = ((v * 255.0) as u32) << 24;
                c.round2(&inset(&r, -s(2)), s(21), a | ga & 0xffffff, a | gb & 0xffffff);
            }
            c.round(&r, s(19), 0xd9140f1c);
            c.text(g, &rect(r.left + s(14), r.top, s(20), s(38)), &self.fonts.icon, gb & 0xffffff, CENTER);
            c.text(&text, &rect(r.left + s(40), r.top, tw + s(6), s(38)), &self.fonts.semi, 0xffffff, LEFT);
            self.hits.push((r, hit));
            x += cw + s(10);
        }
    }

    // ---- pengaturan ----

    fn paint_settings(&mut self, buf: &Surface) {
        let c = Canvas::new(buf.dc);
        let k = self.col();
        let dpi = self.dpi;
        let s = move |v: i32| v * dpi / 96;
        let area = self.content;
        let (ga, gb) = self.grad();
        let ac = self.ac();
        c.fill(&area, k.page);

        let wide = area.right >= s(820);
        let nw = if wide { s(226) } else { s(64) };
        let x = s(16) + nw + s(26);
        let w = (area.right - x - s(26)).clamp(s(200), s(860));
        let sec = self.section.min(SECTIONS.len() - 1);
        let (title, sub, glyph) = SECTIONS[sec];
        let y0 = area.top + s(20) - self.scroll;

        // pita judul bergradasi
        self.hero(&c, rect(x, y0, w, s(104)), tr(title), tr(sub), glyph);
        let mut y = y0 + s(120);
        let rh = s(68);
        let gap = s(10);
        let right = x + w - s(18);
        let row = move |y: i32| rect(x, y, w, rh);

        match sec {
            0 => {
                y += self.theme_card(&c, x, y, w) + gap;
                // galeri wallpaper
                let cols = if w >= s(560) { 3 } else { 2 };
                let tw = (w - s(36) - (cols - 1) * s(14)) / cols;
                let th = tw * 9 / 16;
                let count = scene::NAMES.len() as i32 + 1;
                let rows = (count + cols - 1) / cols;
                let card = rect(x, y, w, s(60) + rows * (th + s(38)));
                self.card(&c, &card, 0.0);
                self.chip(&c, x + s(16), y + s(30), s(34), "\u{E790}");
                c.text(tr("Wallpaper home page"), &rect(x + s(62), y + s(8), w - s(80), s(44)), &self.fonts.bold, k.text, LEFT);
                self.make_thumbs(buf.dc, tw, th);
                let own = self.set.wallpaper.strip_prefix("file:").map(str::to_string);
                if own.is_some() && self.own_thumb.as_ref().is_none_or(|(n, t)| Some(n) != own.as_ref() || t.w != tw) {
                    let sf = Surface::new(buf.dc, tw, th);
                    let name = own.clone().unwrap_or_default();
                    if let Some(i) = Image::from_file(&self.dir.join(&name)) {
                        Canvas::new(sf.dc).cover(&i, tw, th);
                    }
                    self.own_thumb = Some((name, sf));
                }
                for i in 0..count {
                    let tx = x + s(18) + (i % cols) * (tw + s(14));
                    let ty = y + s(56) + (i / cols) * (th + s(38));
                    self.wall_tile(&c, buf, rect(tx, ty, tw, th), i as usize, k.field);
                }
                y = card.bottom + gap;

                self.mode_row(&c, row(y));
                y += rh + gap;
                self.toggle_row(&c, row(y), "\u{E734}", "Bar bookmark", "Deretan bookmark di bawah kotak alamat", 1);
                y += rh + gap;
                self.toggle_row(&c, row(y), "\u{E8FD}", "Tab vertikal", "Tab berjajar ke bawah di sisi kiri. Ctrl+Shift+,", 5);
                y += rh + gap;
            }
            1 => {
                self.toggle_row(&c, row(y), "\u{ECAD}", "Kawah Hidup", "Lava di wallpaper Kawah membesar saat memori naik, langitnya ikut jam", 3);
                y += rh + gap;
                let labels = ["5 menit", "10 menit", "30 menit", "1 jam"];
                let l = self.probe(&c, right, &labels);
                self.row_card(&c, row(y), "\u{E916}", "Tab Bara: waktu hangus", "Tab privat yang menutup dirinya sendiri", l, 0.0);
                let sel = BURNS.iter().position(|v| *v == self.set.burn_min).unwrap_or(1);
                self.segments(&c, right, y + rh / 2, &labels, sel, BURN);
                y += rh + gap;
                self.button_row(&c, row(y), "\u{E710}", "Buka Tab Bara", "Riwayat dan cookie-nya ikut hangus. Ctrl+Shift+E", "Nyalakan", 4, true);
                y += rh + gap;
                self.button_row(&c, row(y), "\u{E708}", "Padamkan", "Tidurkan semua tab lain sekarang, tanpa menutupnya", "Padamkan", 5, true);
                y += rh + gap;
            }
            2 => {
                let total = self.mem_total();
                let card = rect(x, y, w, s(132));
                self.card(&c, &card, 0.0);
                let ring = rect(x + s(24), y + s(20), s(92), s(92));
                c.arc(&ring, s(9), op(k.hover), 0.0, 360.0);
                c.arc(&ring, s(9), ga, -90.0, (360.0 * self.heat()).max(4.0));
                c.text(&format!("{:.0}%", self.heat() * 100.0), &ring, &self.fonts.bold, k.text, CENTER);
                c.text(&format!("{total} MB"), &rect(x + s(140), y + s(24), w - s(320), s(40)), &self.fonts.head, k.text, LEFT);
                let asleep = self.tabs.iter().filter(|t| t.view.as_ref().is_some_and(|v| v.suspended)).count();
                let unloaded = self.tabs.iter().filter(|t| t.page == Page::Web && t.view.is_none()).count();
                let own = self.mem.first().map_or(0.0, |m| m.1 as f64 / 1048576.0);
                c.text(&trf("Aplikasi Madify {} MB, sisanya mesin web", &[&format!("{own:.1}")]), &rect(x + s(140), y + s(64), w - s(320), s(22)), &self.fonts.ui, k.dim, LEFT);
                c.text(&trf("{} tab tidur  ·  {} tab belum dimuat", &[&asleep, &unloaded]), &rect(x + s(140), y + s(86), w - s(320), s(22)), &self.fonts.ui, k.dim, LEFT);
                self.pill(&c, rect(right - s(132), y + s(48), s(132), s(38)), "\u{E950}", "Rincian", Hit::Set(BUTTON, 2), false);
                y = card.bottom + gap;
                self.limit_row(&c, row(y));
                y += rh + gap;
                let labels = ["15 dtk", "30 dtk", "1 mnt", "5 mnt"];
                let l = self.probe(&c, right, &labels);
                self.row_card(&c, row(y), "\u{E708}", "Tidurkan tab", "Kecuali yang bersuara atau mengunduh", l, 0.0);
                let sel = SLEEPS.iter().position(|v| *v == self.set.sleep_secs).unwrap_or(1);
                self.segments(&c, right, y + rh / 2, &labels, sel, SLEEP);
                y += rh + gap;
                let labels = ["Tidak", "5 mnt", "15 mnt", "30 mnt"];
                let l = self.probe(&c, right, &labels);
                self.row_card(&c, row(y), "\u{E74D}", "Lepas dari memori", "Paling hemat, tapi isian formulir hilang", l, 0.0);
                let sel = DISCARDS.iter().position(|v| *v == self.set.discard_min).unwrap_or(0);
                self.segments(&c, right, y + rh / 2, &labels, sel, DISCARD);
                y += rh + gap;
            }
            3 => {
                let n = engine::BLOCK_COUNT.get();
                self.toggle_row(&c, row(y), "\u{EA18}", "Blokir iklan dan pelacak", &trf("{} permintaan diblokir sejak Madify dibuka", &[&n]), 0);
                y += rh + gap;
                self.button_row(&c, row(y), "\u{E81C}", "Riwayat", &trf("{} halaman tersimpan di komputer ini", &[&self.history.len()]), "Hapus riwayat", 0, false);
                y += rh + gap;
                self.button_row(&c, row(y), "\u{E894}", "Cookie, cache, dan data situs", "Kamu akan keluar dari semua akun di Madify", "Hapus data", 1, false);
                y += rh + gap;
            }
            4 => {
                self.pick_row(&c, row(y), "\u{F2B7}", "Bahasa", "Bahasa halaman web ikut berubah setelah Madify dibuka ulang", &lang::LANGS.map(|l| l.0), self.set.lang, LANG);
                y += rh + gap;
                self.pick_row(&c, row(y), "\u{E721}", "Mesin pencari", "Dipakai saat ketikan bukan alamat", &ENGINES.map(|e| e.0), self.set.engine, ENGINE);
                y += rh + gap;
                self.toggle_row(&c, row(y), "\u{E81C}", "Pulihkan tab saat Madify dibuka", "Halaman baru dimuat ketika tabnya diklik", 2);
                y += rh + gap;
                if crate::store::package().is_none() {
                    if self.is_default {
                        self.row_card(&c, row(y), "\u{E73E}", "Browser default", "Tautan dari aplikasi lain dibuka di Madify", right, 0.0);
                    } else {
                        self.button_row(&c, row(y), "\u{E774}", "Browser default", "Buka pengaturan Windows, lalu pilih Madify", "Jadikan default", 8, false);
                    }
                    y += rh + gap;
                }
                self.button_row(&c, row(y), "\u{E8B5}", "Impor bookmark", "Dari Chrome, Edge, Brave, Vivaldi, atau Opera di komputer ini", "Impor", 9, false);
                y += rh + gap;
                let dir = self.dir.display().to_string();
                self.button_row(&c, row(y), "\u{E8B7}", "Folder data", &dir, "Buka folder", 3, false);
                y += rh + gap;
            }
            5 => {
                const KEYS: [(&str, &str); 16] = [
                    ("Tab baru", "Ctrl+T"), ("Tab Bara", "Ctrl+Shift+E"), ("Tutup tab", "Ctrl+W"),
                    ("Buka lagi tab tertutup", "Ctrl+Shift+T"), ("Pindah tab", "Ctrl+Tab"), ("Kotak alamat", "Ctrl+L"),
                    ("Bookmark halaman", "Ctrl+D"), ("Riwayat", "Ctrl+H"), ("Unduhan", "Ctrl+J"), ("Cari di halaman", "Ctrl+F"),
                    ("Jendela privat", "Ctrl+Shift+N"), ("Muat ulang", "F5"), ("Layar penuh", "F11"), ("Home page", "Alt+Home"),
                    ("Video di jendela kecil", "Alt+P"), ("Tab vertikal", "Ctrl+Shift+,"),
                ];
                let cols = if w >= s(620) { 2 } else { 1 };
                let cw = (w - (cols - 1) * gap) / cols;
                for (i, (name, keys)) in KEYS.iter().enumerate() {
                    let r = rect(x + (i as i32 % cols) * (cw + gap), y + (i as i32 / cols) * s(58), cw, s(50));
                    self.card(&c, &r, 0.0);
                    let mut kx = r.right - s(12);
                    for key in keys.split('+').rev() {
                        let kw = (c.text_width(key, &self.fonts.semi) + s(18)).max(s(30));
                        let kr = rect(kx - kw, r.top + s(11), kw, s(27));
                        c.round(&RECT { bottom: kr.bottom + s(2), ..kr }, s(7), op(lerp(k.hover, ac, 0.35)));
                        c.round(&kr, s(7), op(k.hover));
                        c.text(key, &kr, &self.fonts.semi, k.text, CENTER);
                        kx -= kw + s(6);
                    }
                    c.text(tr(name), &RECT { left: r.left + s(18), top: r.top, right: kx, bottom: r.bottom }, &self.fonts.bold, k.text, LEFT);
                }
                y += (KEYS.len() as i32 + cols - 1) / cols * s(58);
            }
            6 => {
                self.account_card(&c, rect(x, y, w, s(104)));
                y += s(104) + gap;
                self.row_card(&c, row(y), "\u{EA18}", "Privasi akun", "Hanya nama, email, dan foto yang disimpan, di komputer ini saja", right, 0.0);
                y += rh + gap;
            }
            7 => y = self.paint_dns(&c, x, y, w),
            _ => {
                let card = rect(x, y, w, s(250));
                self.card(&c, &card, 0.0);
                let cx = x + w / 2;
                c.logo(cx - s(46), y + s(24), s(92));
                c.text("Madify", &rect(x, y + s(126), w, s(40)), &self.fonts.head, k.text, CENTER);
                c.text(&trf("Versi {}", &[&env!("CARGO_PKG_VERSION")]), &rect(x, y + s(166), w, s(24)), &self.fonts.bold, ac, CENTER);
                let e = trf("Aplikasi ditulis dengan Rust  ·  Mesin web: WebView2 {}", &[&engine::version()]);
                c.text(&e, &rect(x + s(16), y + s(196), w - s(32), s(24)), &self.fonts.ui, k.dim, CENTER);
                y = card.bottom + gap;
                if crate::store::package().is_none() {
                    self.toggle_row(&c, row(y), "\u{E895}", "Beri tahu versi baru", "Madify menanyakan rilis terbaru ke GitHub", 4);
                    y += rh + gap;
                }
                self.button_row(&c, row(y), "\u{E768}", "Putar ulang sambutan", "Animasi pembuka dan pilihan awal", "Putar", 6, false);
                y += rh + gap;
            }
        }
        let max = (y + self.scroll + s(14) - area.bottom).max(0);
        self.scroll_max = max;

        // sidebar, digambar terakhir supaya selalu di atas
        let nav = rect(s(16), area.top + s(20), nw, area.bottom - area.top - s(40));
        self.card(&c, &nav, 0.0);
        c.logo(nav.left + s(15), nav.top + s(16), s(34));
        if wide {
            c.text("Madify", &rect(nav.left + s(60), nav.top + s(14), nw - s(70), s(38)), &self.fonts.title, k.text, LEFT);
        }
        // Di jendela pendek jaraknya dirapatkan supaya semua menu tetap terlihat.
        let step = ((nav.bottom - nav.top - s(76)) / SECTIONS.len() as i32).clamp(s(20), s(46));
        for (i, (name, _, g)) in SECTIONS.iter().enumerate() {
            let hit = Hit::Nav(i);
            let r = rect(nav.left + s(9), nav.top + s(66) + i as i32 * step, nw - s(18), step - s(4).min(step / 8));
            if r.bottom > nav.bottom {
                break;
            }
            let v = self.glow(hit);
            let on = i == sec;
            if on {
                c.round2(&r, s(12), 0x40 << 24 | ga & 0xffffff, 0x1c << 24 | gb & 0xffffff);
                c.round2(&rect(r.left, (r.top + r.bottom) / 2 - step / 4, s(4), step / 2), s(2), ga, gb);
            } else if v > 0.0 {
                c.round(&r, s(12), ((v * 255.0) as u32) << 24 | k.hover);
            }
            let slide = if on { 0 } else { (v * s(3) as f32) as i32 };
            let fg = if on { k.text } else { lerp(k.dim, k.text, v) };
            c.text(g, &rect(r.left + s(12) + slide, r.top, s(22), r.bottom - r.top), &self.fonts.icon, if on { ac } else { fg }, CENTER);
            if wide {
                c.text(tr(name), &rect(r.left + s(46) + slide, r.top, nw - s(74), r.bottom - r.top), &self.fonts.bold, fg, LEFT);
            }
            self.hits.push((r, hit));
        }
    }

    /// Pita judul bergradasi.
    pub(super) fn hero(&self, c: &Canvas, r: RECT, title: &str, sub: &str, glyph: &str) {
        let s = |v: i32| self.s(v);
        let (ga, gb) = self.grad();
        c.round2(&r, s(22), ga, gb);
        c.round(&rect(r.right - s(150), r.top, s(104), s(104)), s(52), 0x1cffffff);
        c.round(&rect(r.right - s(96), r.top + s(22), s(70), s(70)), s(35), 0x26ffffff);
        c.text(glyph, &rect(r.right - s(96), r.top + s(22), s(70), s(70)), &self.fonts.big, 0xffffff, CENTER);
        let w = r.right - r.left - s(190);
        c.text(title, &rect(r.left + s(26), r.top + s(18), w, s(40)), &self.fonts.head, 0xffffff, LEFT);
        c.text(sub, &rect(r.left + s(26), r.top + s(58), w, s(24)), &self.fonts.bold, 0xffffff, LEFT);
    }

    /// Kartu untuk daftar yang masih kosong.
    pub(super) fn empty(&self, c: &Canvas, r: RECT, glyph: &str, text: &str) {
        let s = |v: i32| self.s(v);
        self.card(c, &r, 0.0);
        self.chip(c, (r.left + r.right) / 2 - s(26), r.top + s(56), s(52), glyph);
        c.text(text, &rect(r.left + s(16), r.top + s(94), r.right - r.left - s(32), s(32)), &self.fonts.bold, self.col().dim, CENTER);
    }

    /// Gambar kecil semua tema, dibuat ulang bila ukurannya berubah.
    pub(super) fn make_thumbs(&mut self, dc: HDC, w: i32, h: i32) {
        if self.thumbs.first().is_none_or(|t| t.w != w || t.h != h) {
            self.thumbs = (0..scene::NAMES.len())
                .map(|i| Surface::from_pixels(dc, &scene::render(i, 0.5, 3, w as usize, h as usize), w, h))
                .collect();
        }
    }

    /// Satu kotak wallpaper; indeks setelah tema terakhir berarti gambar sendiri. `bg` = warna di belakangnya.
    pub(super) fn wall_tile(&mut self, c: &Canvas, buf: &Surface, r: RECT, i: usize, bg: u32) {
        let k = self.col();
        let dpi = self.dpi;
        let s = move |v: i32| v * dpi / 96;
        let (ga, gb) = self.grad();
        let ac = self.ac();
        let hit = Hit::Set(WALL, i as u8);
        let last = i == scene::NAMES.len();
        let own = self.set.wallpaper.starts_with("file:");
        let on = if last { own } else { self.set.wallpaper == format!("tema:{i}") };
        let g = self.glow(hit);
        if last && !own {
            c.fill(&r, k.page);
            c.text("\u{E710}", &r, &self.fonts.big, lerp(k.dim, ac, g), CENTER);
        } else if last {
            if let Some((_, t)) = &self.own_thumb {
                t.copy_to(buf.dc, r.left, r.top);
            }
        } else {
            self.thumbs[i].copy_to(buf.dc, r.left, r.top);
        }
        c.corners(&r, s(14), op(bg));
        if on {
            c.ring(&inset(&r, -s(3)), s(17), s(3), ga, gb);
            let b = rect(r.right - s(32), r.top + s(8), s(24), s(24));
            c.round2(&b, s(12), ga, gb);
            c.text("\u{E73E}", &b, &self.fonts.tiny, 0xffffff, CENTER);
        } else if g > 0.0 {
            let a = ((g * 255.0) as u32) << 24;
            c.ring(&inset(&r, -s(2)), s(16), s(2), a | ga & 0xffffff, a | gb & 0xffffff);
        }
        let name = if last { "Gambar sendiri" } else { scene::NAMES[i] };
        c.text(tr(name), &rect(r.left + s(4), r.bottom + s(5), r.right - r.left - s(8), s(24)), &self.fonts.semi, if on { ac } else { lerp(k.dim, k.text, g) }, LEFT);
        self.hits.push((RECT { bottom: r.bottom + s(28), ..r }, hit));
    }

    pub(super) fn accent_row(&mut self, c: &Canvas, r: RECT) {
        let dpi = self.dpi;
        let s = move |v: i32| v * dpi / 96;
        let left = r.right - s(14) - THEMES.len() as i32 * s(37);
        self.row_card(c, r, "\u{E771}", "Tema", THEMES[self.set.accent.min(THEMES.len() - 1)].0, left, 0.0);
        for (i, a) in THEMES.iter().enumerate() {
            let hit = Hit::Set(ACCENT, i as u8);
            let d = rect(left + i as i32 * s(37) + s(5), r.top + s(20), s(28), s(28));
            let g = self.glow(hit);
            if self.set.accent == i {
                c.ring(&inset(&d, -s(4)), s(18), s(2), op(a.1), op(a.2));
            }
            let p = inset(&d, s(2) - (g * s(2) as f32) as i32);
            c.round2(&p, (p.right - p.left) / 2, op(a.1), op(a.2));
            if self.set.accent == i {
                c.text("\u{E73E}", &d, &self.fonts.icon, 0xffffff, CENTER);
            }
            self.hits.push((d, hit));
        }
    }

    /// Pilihan tema sebagai jendela mini. Mengembalikan tinggi kartunya.
    fn theme_card(&mut self, c: &Canvas, x: i32, y: i32, w: i32) -> i32 {
        let k = self.col();
        let dpi = self.dpi;
        let s = move |v: i32| v * dpi / 96;
        let n = THEMES.len() as i32;
        let cols = if w >= s(700) { 6 } else if w >= s(460) { 4 } else { 3 };
        let tw = (w - s(36) - (cols - 1) * s(12)) / cols;
        let th = s(72);
        let h = s(60) + (n + cols - 1) / cols * (th + s(32)) + s(4);
        self.card(c, &rect(x, y, w, h), 0.0);
        self.chip(c, x + s(16), y + s(30), s(34), "\u{E771}");
        c.text(tr("Tema"), &rect(x + s(62), y + s(8), w - s(80), s(44)), &self.fonts.bold, k.text, LEFT);
        for (i, t) in THEMES.iter().enumerate() {
            let r = rect(x + s(18) + (i as i32 % cols) * (tw + s(12)), y + s(56) + (i as i32 / cols) * (th + s(32)), tw, th);
            let hit = Hit::Set(ACCENT, i as u8);
            let on = self.set.accent == i;
            let m = colors(i, self.dark);
            let (a, b) = (op(t.1), op(t.2));
            let g = self.glow(hit);
            if on {
                c.round2(&inset(&r, -s(3)), s(15), a, b);
            } else {
                c.round(&inset(&r, -s(2)), s(14), op(lerp(k.hover, t.1, g)));
            }
            // jendela mini: bar, kotak alamat, kartu
            c.round(&r, s(12), op(m.page));
            c.round(&rect(r.left, r.top, tw, s(26)), s(12), op(m.bar));
            c.round2(&rect(r.left + s(8), r.top + s(9), s(8), s(8)), s(4), a, b);
            c.round(&rect(r.left + s(22), r.top + s(7), tw - s(32), s(12)), s(6), op(m.field));
            c.round2(&rect(r.left + s(8), r.top + s(34), tw - s(16), s(14)), s(6), a, b);
            c.round(&rect(r.left + s(8), r.top + s(54), (tw - s(22)) / 2, s(11)), s(5), op(m.field));
            c.round(&rect(r.left + s(14) + (tw - s(22)) / 2, r.top + s(54), (tw - s(22)) / 2, s(11)), s(5), op(m.hover));
            c.text(tr(t.0), &rect(r.left, r.bottom + s(5), tw, s(20)), &self.fonts.semi, if on { self.ac() } else { k.text }, CENTER);
            self.hits.push((r, hit));
        }
        h
    }

    // ---- DNS ----

    /// Alamat DoH yang dipilih; kosong berarti ikut sistem.
    pub(super) fn dns_url(&self) -> String {
        match self.set.dns {
            0 => String::new(),
            i if i < DNS.len() - 1 => DNS[i].2.into(),
            _ => self.set.dns_own.clone(),
        }
    }

    fn pick_dns(&mut self, i: usize) {
        let own = DNS.len() - 1;
        if i >= own && (self.set.dns_own.is_empty() || self.set.dns == own) {
            // Alamatnya diketik di kotak alamat, satu-satunya kotak ketik di Madify.
            self.set_edit("dns:https://");
            self.typed = true;
            unsafe {
                let _ = SetFocus(Some(self.edit));
                SendMessageW(self.edit, 0x00B1, Some(WPARAM(99)), Some(LPARAM(99))); // EM_SETSEL: kursor di ujung
            }
            return;
        }
        self.set.dns = i.min(own);
    }

    /// Tangani ketikan "dns:https://…". Benar bila itu memang perintah DNS.
    pub(super) fn typed_dns(&mut self, t: &str) -> bool {
        let Some(v) = t.trim().strip_prefix("dns:") else { return false };
        match store::doh_url(v) {
            Some(u) => {
                self.set.dns_own = u;
                self.set.dns = DNS.len() - 1;
                self.save_settings();
            }
            None => self.modals.push(Modal::Msg(tr("Alamat DNS harus berupa server DoH, contohnya dns:https://dns.google/dns-query").into())),
        }
        self.typed = false;
        self.shown_url.1 = "\0".into();
        self.section = 7;
        self.open_page(Page::Settings);
        true
    }

    fn paint_dns(&mut self, c: &Canvas, x: i32, mut y: i32, w: i32) -> i32 {
        let k = self.col();
        let dpi = self.dpi;
        let s = move |v: i32| v * dpi / 96;
        let gap = s(12);
        let (ga, gb) = self.grad();
        let cols = if w >= s(640) { 4 } else { 2 };
        let tw = (w - (cols - 1) * gap) / cols;
        for (i, d) in DNS.iter().enumerate() {
            let r = rect(x + (i as i32 % cols) * (tw + gap), y + (i as i32 / cols) * (s(100) + gap), tw, s(100));
            let hit = Hit::Set(DNSKEY, i as u8);
            let on = self.set.dns == i;
            let g = self.glow(hit);
            if on {
                c.round2(&inset(&r, -s(2)), s(18), ga, gb);
                c.round(&r, s(16), op(lerp(k.field, k.hover, g * 0.35)));
            } else {
                self.card(c, &r, g);
            }
            let glyph = match i { 0 => "\u{E7F8}", 3 => "\u{EA18}", 4 => "\u{E733}", 6 => "\u{E716}", 7 => "\u{E70F}", _ => "\u{E774}" };
            self.chip(c, r.left + s(14), r.top + s(30), s(34), glyph);
            if on {
                c.text("\u{E73E}", &rect(r.right - s(38), r.top + s(16), s(28), s(28)), &self.fonts.icon, self.ac(), CENTER);
            }
            let sub = if i + 1 < DNS.len() { tr(d.1) } else if self.set.dns_own.is_empty() { tr("Server DoH pilihanmu") } else { host_of(&self.set.dns_own) };
            c.text(tr(d.0), &rect(r.left + s(16), r.top + s(50), tw - s(28), s(24)), &self.fonts.bold, k.text, LEFT);
            c.text(sub, &rect(r.left + s(16), r.top + s(72), tw - s(28), s(20)), &self.fonts.small, k.dim, LEFT);
            self.hits.push((r, hit));
        }
        y += (DNS.len() as i32 + cols - 1) / cols * (s(100) + gap);
        let r = rect(x, y, w, s(68));
        if self.env.is_some() && engine::dns_active() != self.dns_url() {
            self.button_row(c, r, "\u{E72C}", "Terapkan sekarang", "Semua halaman yang terbuka akan dimuat ulang", "Terapkan", 7, true);
        } else {
            let safe = if self.set.dns == 0 { "DNS Windows kamu tidak diubah" } else { "Terenkripsi, dan hanya berlaku di Madify" };
            let t = if self.set.dns == 0 { "DNS bawaan sistem dipakai" } else { "DNS pilihanmu dipakai" };
            self.row_card(c, r, "\u{E72E}", t, safe, r.right - s(18), 0.0);
        }
        y + s(68) + s(10)
    }

    // ---- halaman galat ----

    fn paint_error(&mut self, c: &Canvas, title: &str, sub: &str) {
        let k = self.col();
        let dpi = self.dpi;
        let s = move |v: i32| v * dpi / 96;
        let a = self.content;
        c.fill(&a, k.page);
        let w = s(620).min(a.right - s(40));
        let x = (a.right - w) / 2;
        let y = ((a.top + a.bottom) / 2 - s(170)).max(a.top + s(16));
        self.card(c, &rect(x, y, w, s(320)), 0.0);
        let (ga, gb) = self.grad();
        c.round2(&rect(a.right / 2 - s(40), y + s(30), s(80), s(80)), s(26), 0x38 << 24 | ga & 0xffffff, 0x38 << 24 | gb & 0xffffff);
        c.logo(a.right / 2 - s(24), y + s(46), s(48));
        c.text(tr(title), &rect(x + s(16), y + s(126), w - s(32), s(40)), &self.fonts.head, k.text, CENTER);
        let host = host_of(&self.tabs[self.active].url).to_string();
        c.text(&host, &rect(x + s(16), y + s(166), w - s(32), s(24)), &self.fonts.semi, self.ac(), CENTER);
        c.text(tr(sub), &rect(x + s(16), y + s(192), w - s(32), s(24)), &self.fonts.ui, k.dim, CENTER);
        let bw = c.text_width(tr("Coba lagi"), &self.fonts.semi) + s(70);
        let dw = c.text_width(tr("Pilih DNS"), &self.fonts.semi) + s(70);
        let l = a.right / 2 - (bw + dw + s(10)) / 2;
        self.pill(c, rect(l, y + s(242), bw, s(42)), "\u{E72C}", "Coba lagi", Hit::Reload, true);
        self.pill(c, rect(l + bw + s(10), y + s(242), dw, s(42)), "\u{E774}", "Pilih DNS", Hit::PickDns, false);
    }

    pub(super) fn mode_row(&mut self, c: &Canvas, r: RECT) {
        let sel = self.set.mode.min(2) as usize;
        self.pick_row(c, r, "\u{E706}", "Mode warna", "Otomatis mengikuti Windows", &["Otomatis", "Gelap", "Terang"], sel, MODE);
    }

    pub(super) fn limit_row(&mut self, c: &Canvas, r: RECT) {
        let sel = LIMITS.iter().position(|v| *v == self.set.mem_limit).unwrap_or(2);
        self.pick_row(c, r, "\u{EC4A}", "Batas memori", "Lewat batas, tab lain langsung ditidurkan", &["Mati", "500 MB", "800 MB", "1.5 GB"], sel, LIMIT);
    }

    /// Baris dengan pilihan bersegmen di kanan.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn pick_row(&mut self, c: &Canvas, r: RECT, glyph: &str, title: &str, sub: &str, labels: &[&str], sel: usize, key: u8) {
        let right = r.right - self.s(18);
        let l = self.probe(c, right, labels);
        self.row_card(c, r, glyph, title, sub, l, 0.0);
        self.segments(c, right, (r.top + r.bottom) / 2, labels, sel, key);
    }

    /// Tepi kiri pilihan bersegmen tanpa menggambarnya.
    pub(super) fn probe(&self, c: &Canvas, right: i32, labels: &[&str]) -> i32 {
        right - self.s(8) - labels.iter().map(|l| c.text_width(tr(l), &self.fonts.semi) + self.s(26)).sum::<i32>()
    }

    pub(super) fn toggle_row(&mut self, c: &Canvas, r: RECT, glyph: &str, title: &str, sub: &str, i: usize) {
        let hit = Hit::Set(TOGGLE, i as u8);
        let right = r.right - self.s(18);
        self.row_card(c, r, glyph, title, sub, right - self.s(50), self.glow(hit));
        self.toggle(c, right, (r.top + r.bottom) / 2, i);
        self.hits.push((r, hit));
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn button_row(&mut self, c: &Canvas, r: RECT, glyph: &str, title: &str, sub: &str, label: &str, id: u8, main: bool) {
        let bw = c.text_width(tr(label), &self.fonts.semi) + self.s(40);
        let right = r.right - self.s(18);
        self.row_card(c, r, glyph, title, sub, right - bw, 0.0);
        let cy = (r.top + r.bottom) / 2;
        self.pill(c, rect(right - bw, cy - self.s(18), bw, self.s(36)), "", label, Hit::Set(BUTTON, id), main);
    }

    pub(super) fn set_option(&mut self, key: u8, v: u8) {
        let i = v as usize;
        match key {
            WALL if i < scene::NAMES.len() => self.handle(Ev::Wallpaper(format!("tema:{i}"))),
            WALL => self.modals.push(Modal::PickImage),
            ACCENT => {
                self.set.accent = i.min(THEMES.len() - 1);
                self.apply_mode();
            }
            DNSKEY => self.pick_dns(i),
            MODE => {
                self.set.mode = v;
                self.apply_mode();
            }
            SLEEP => self.set.sleep_secs = SLEEPS[i.min(3)],
            DISCARD => self.set.discard_min = DISCARDS[i.min(3)],
            LIMIT => self.set.mem_limit = LIMITS[i.min(3)],
            BURN => self.set.burn_min = BURNS[i.min(3)],
            LANG => {
                self.set.lang = i.min(lang::LANGS.len() - 1);
                lang::set(self.set.lang);
            }
            ENGINE => self.set.engine = i.min(ENGINES.len() - 1),
            TOGGLE => match i {
                0 => {
                    self.set.adblock = !self.set.adblock;
                    engine::ADBLOCK.set(self.set.adblock);
                }
                1 => self.set.bookmark_bar = !self.set.bookmark_bar,
                2 => self.set.restore = !self.set.restore,
                3 => self.set.live_wall = !self.set.live_wall,
                5 => self.set.side_tabs = !self.set.side_tabs,
                _ => self.set.updates = !self.set.updates,
            },
            _ => match i {
                0 => self.modals.push(Modal::ConfirmClearHistory),
                1 => self.modals.push(Modal::ConfirmClearData),
                2 => self.open_page(Page::Memory),
                3 => {
                    let _ = std::process::Command::new("explorer.exe").arg(&self.dir).spawn();
                }
                4 => self.command(Cmd::Burn),
                6 => self.intro_start(),
                7 => self.restart_engine(),
                8 => {
                    if let Err(e) = crate::shell::ask_default() {
                        self.modals.push(Modal::Msg(format!("{}\n\n{e}", tr("Pengaturan Windows tidak bisa dibuka."))));
                    }
                }
                9 => self.modals.push(Modal::ImportMenu),
                _ => self.handle(Ev::Douse),
            },
        }
        if key != BUTTON {
            self.save_settings();
        }
    }

    // ---- riwayat, bookmark, memori ----

    fn paint_list(&mut self, buf: &Surface) {
        let c = Canvas::new(buf.dc);
        let k = self.col();
        let dpi = self.dpi;
        let s = move |v: i32| v * dpi / 96;
        let area = self.content;
        let (ga, gb) = self.grad();
        c.fill(&area, k.page);
        let page = self.tabs[self.active].page;
        let w = s(860).min(area.right - s(40));
        let x = (area.right - w) / 2;
        let rh = s(64);
        let n = self.row_count();
        self.scroll_max = (s(150) + n as i32 * rh + s(20) - (area.bottom - area.top)).max(0);
        let y0 = area.top + s(20) - self.scroll;
        let hero = rect(x, y0, w, s(104));
        let (glyph, sub) = match page {
            Page::History => ("\u{E81C}", trf("{} kunjungan tersimpan di komputer ini", &[&n])),
            Page::Bookmarks => ("\u{E735}", trf("{} situs tersimpan", &[&n])),
            _ => ("\u{E950}", trf("Total {} MB  ·  diperbarui otomatis", &[&self.mem_total()])),
        };
        self.hero(&c, hero, tr(page.info().map_or("", |p| p.2)), &sub, glyph);
        if page == Page::History && n > 0 {
            let bw = c.text_width(tr("Hapus semua"), &self.fonts.semi) + s(62);
            self.pill(&c, rect(hero.right - s(168) - bw, y0 + s(33), bw, s(38)), "\u{E74D}", "Hapus semua", Hit::ClearHistory, false);
        } else if page == Page::Bookmarks {
            let bw = c.text_width(tr("Tambah"), &self.fonts.semi) + s(62);
            self.pill(&c, rect(hero.right - s(28) - bw, y0 + s(33), bw, s(38)), "\u{E710}", "Tambah", Hit::AddMark, true);
        }
        let y1 = y0 + s(120);
        if n == 0 {
            let m = if page == Page::History { tr("Belum ada riwayat") } else { tr("Belum ada bookmark. Klik bintang di kotak alamat untuk menambah.") };
            self.empty(&c, rect(x, y1, w, s(160)), glyph, m);
        }
        let first = ((area.top - y1) / rh).max(0) as usize;
        for i in first..n {
            let y = y1 + i as i32 * rh;
            if y > area.bottom {
                break;
            }
            let (title, sub, right, del) = self.row(i);
            let r = rect(x, y, w, rh - s(8));
            let g = self.glow(Hit::Row(i)).max(self.glow(Hit::RowDel(i)));
            self.card(&c, &r, if page == Page::Memory { 0.0 } else { g });
            if page != Page::Memory {
                self.hits.push((r, Hit::Row(i)));
            }
            let cy = (r.top + r.bottom) / 2;
            let mut end = r.right - s(16);
            let mut l = x + s(18);
            if page == Page::Memory {
                self.chip(&c, l, cy, s(34), if i == 0 { "\u{ECAD}" } else { "\u{E950}" });
                l += s(48);
                let max = self.mem.iter().map(|m| m.1).max().unwrap_or(1).max(1);
                let full = s(240).min(w / 3);
                let bar = rect(end - s(84) - full, cy - s(4), full, s(8));
                c.round(&bar, s(4), op(k.hover));
                let bw = (full as u64 * self.mem[i].1 / max) as i32;
                c.round2(&rect(bar.left, bar.top, bw.max(s(8)), s(8)), s(4), ga, gb);
                c.text(&right, &rect(end - s(78), r.top, s(78), r.bottom - r.top), &self.fonts.semi, k.text, RIGHT);
                end = bar.left - s(12);
            } else {
                self.badge(&c, &sub, &title, l, cy - s(13), s(26), self.icons.get(host_of(&sub)));
                l += s(42);
                if del {
                    let d = rect(end - s(32), cy - s(16), s(32), s(32));
                    let v = self.glow(Hit::RowDel(i));
                    if v > 0.0 {
                        c.round(&d, s(10), ((v * 255.0) as u32) << 24 | 0xe0263c);
                    }
                    if g > 0.0 {
                        c.text("\u{E74D}", &d, &self.fonts.icon, lerp(k.dim, 0xffffff, v), CENTER);
                    }
                    self.hits.push((d, Hit::RowDel(i)));
                    end -= s(42);
                }
                if !right.is_empty() {
                    let tw = c.text_width(&right, &self.fonts.small) + s(4);
                    c.text(&right, &rect(end - tw, r.top, tw, r.bottom - r.top), &self.fonts.small, k.dim, RIGHT);
                    end -= tw + s(12);
                }
            }
            let title = if title.is_empty() { &sub } else { &title };
            if sub.is_empty() {
                c.text(title, &RECT { left: l, top: r.top, right: end, bottom: r.bottom }, &self.fonts.bold, k.text, LEFT);
            } else {
                c.text(title, &RECT { left: l, top: cy - s(21), right: end, bottom: cy + s(1) }, &self.fonts.bold, k.text, LEFT);
                c.text(&sub, &RECT { left: l, top: cy, right: end, bottom: cy + s(20) }, &self.fonts.small, k.dim, LEFT);
            }
        }
    }

    pub fn paint_suggest(&self, dc: HDC) {
        let mut r = RECT::default();
        let _ = unsafe { GetClientRect(self.popup, &mut r) };
        let buf = Surface::new(dc, r.right, r.bottom);
        let k = self.col();
        let c = Canvas::new(buf.dc);
        c.fill(&r, k.field);
        let h = self.s(40);
        for (i, b) in self.sugg.iter().enumerate() {
            let y = i as i32 * h;
            if i as i32 == self.sugg_sel {
                c.round(&rect(self.s(4), y + self.s(2), r.right - self.s(8), h - self.s(4)), self.s(8), op(k.hover));
            }
            self.badge(&c, &b.url, &b.title, self.s(12), y + self.s(12), self.s(16), self.icons.get(host_of(&b.url)));
            let x = self.s(38);
            let w = r.right - x - self.s(10);
            c.text(&b.title, &rect(x, y + self.s(3), w, self.s(18)), &self.fonts.ui, k.text, LEFT);
            c.text(&b.url, &rect(x, y + self.s(20), w, self.s(16)), &self.fonts.small, k.dim, LEFT);
        }
        buf.copy_to(dc, 0, 0);
    }

    // ---- menu dan dialog ----

    /// Ubah permintaan menu/dialog menjadi jendela buatan sendiri; sisanya dikembalikan ke antrean.
    pub(super) fn flush_modals(&mut self) {
        for m in std::mem::take(&mut self.modals) {
            let item = |glyph, text: &str, key, ev| Item { look: Look::Row, glyph, text: tr(text).into(), key, on: false, ev };
            let cmd = |glyph, text: &str, key, c| Item { look: Look::Row, glyph, text: tr(text).into(), key, on: false, ev: Some(Ev::Cmd(c)) };
            let sep = || Item { look: Look::Row, glyph: "", text: String::new(), key: "", on: false, ev: None };
            match m {
                Modal::MainMenu => {
                    let asleep = self.tabs.iter().filter(|t| t.view.as_ref().is_some_and(|v| v.suspended)).count();
                    let info = trf("{} MB terpakai  ·  {} tab, {} tidur", &[&self.mem_total(), &self.tabs.len(), &asleep]);
                    let t = &self.tabs[self.active];
                    let zoom = t.view.as_ref().filter(|_| t.page == Page::Web).map(|v| v.zoom_now());
                    let tile = |glyph, text: &str, c| Item { look: Look::Tile, ..cmd(glyph, text, "", c) };
                    let step = |glyph, text: &str, c| Item { look: Look::Zoom, ev: zoom.map(|_| Ev::Cmd(c)), ..item(glyph, text, "", None) };
                    let v = vec![
                        Item { look: Look::Banner, ..item("", &info, "", None) },
                        tile("\u{E710}", "Tab baru", Cmd::NewTab),
                        tile("\u{ECAD}", "Tab Bara", Cmd::Burn),
                        tile("\u{E727}", "Privat", Cmd::Private),
                        tile("\u{E740}", "Layar penuh", Cmd::Fullscreen),
                        step("\u{E738}", "", Cmd::ZoomOut),
                        step("", &format!("{:.0}%", zoom.unwrap_or(1.0) * 100.0), Cmd::ZoomReset),
                        step("\u{E710}", "", Cmd::ZoomIn),
                        cmd("\u{E81C}", "Riwayat", "Ctrl+H", Cmd::History),
                        cmd("\u{E734}", "Bookmark", "Ctrl+Shift+O", Cmd::Bookmarks),
                        cmd("\u{E896}", "Unduhan", "Ctrl+J", Cmd::Downloads),
                        cmd("\u{EA86}", "Ekstensi", "", Cmd::Extensions),
                        cmd("\u{E7A7}", "Buka lagi tab tertutup", "Ctrl+Shift+T", Cmd::Reopen),
                        cmd("\u{E8A7}", "Video di jendela kecil", "Alt+P", Cmd::Pip),
                        cmd("\u{E736}", "Mode Baca", "", Cmd::Reader),
                        cmd("\u{F2B7}", "Terjemahkan halaman", "Alt+T", Cmd::Translate),
                        cmd("\u{E714}", "Unduh media", "", Cmd::Media),
                        cmd("\u{E749}", "Cetak", "Ctrl+P", Cmd::Print),
                        sep(),
                        cmd("\u{E950}", "Pemakaian memori", "", Cmd::Memory),
                        item("\u{E771}", "Tema", "", Some(Ev::Section(0))),
                        cmd("\u{E713}", "Pengaturan", "", Cmd::Settings),
                        cmd("\u{E7E8}", "Keluar", "", Cmd::Quit),
                    ];
                    self.open_menu(v, 324, 1, Some(Hit::Menu));
                }
                Modal::Meter => {
                    let n = self.sleepable();
                    let limit = if self.set.mem_limit == 0 { tr("tanpa batas").to_string() } else { trf("batas {} MB", &[&self.set.mem_limit]) };
                    let v = vec![
                        item("", &trf("{} MB terpakai, {}", &[&self.mem_total(), &limit]), "", None),
                        sep(),
                        item("\u{E708}", &if n > 0 { trf("Padamkan {} tab lain", &[&n]) } else { "Padamkan tab lain".into() }, "", Some(Ev::Douse)),
                        cmd("\u{E950}", "Rincian memori", "", Cmd::Memory),
                        item("\u{E713}", "Atur batas memori", "", Some(Ev::Section(2))),
                    ];
                    self.open_menu(v, 280, 2, Some(Hit::Meter));
                }
                Modal::TabMenu(id, muted) => {
                    let mut v = vec![
                        item("\u{E8C8}", "Duplikat tab", "", Some(Ev::Duplicate(id))),
                        item(if muted { "\u{E767}" } else { "\u{E74F}" }, if muted { "Bunyikan tab" } else { "Bisukan tab" }, "", Some(Ev::Mute(id))),
                    ];
                    if self.index(id).is_some_and(|i| self.tabs[i].burn.is_some()) {
                        v.push(item("\u{ECAD}", "Isi ulang waktu hangus", "", Some(Ev::Refuel(id))));
                    }
                    let side = if self.set.side_tabs { "Tab mendatar" } else { "Tab vertikal" };
                    v.push(cmd("\u{E8FD}", side, "", Cmd::SideTabs));
                    let pinned = self.index(id).is_some_and(|i| self.tabs[i].pinned);
                    v.push(item(if pinned { "\u{E77A}" } else { "\u{E718}" }, if pinned { "Lepas sematan" } else { "Sematkan tab" }, "", Some(Ev::Pin(id))));
                    v.push(item("\u{E790}", "Grup warna", "", Some(Ev::GroupMenu(id))));
                    v.push(sep());
                    v.push(item("\u{E711}", "Tutup tab", "Ctrl+W", Some(Ev::CloseTab(id))));
                    v.push(item("\u{E8BB}", "Tutup tab lainnya", "", Some(Ev::CloseOthers(id))));
                    self.open_menu(v, 260, 3, None);
                }
                Modal::GroupMenu(id) => {
                    let cur = self.index(id).map_or(0, |i| self.tabs[i].group);
                    let mut v = vec![item("\u{E710}", "Grup baru", "", Some(Ev::NewGroup(id)))];
                    for (gi, grp) in self.groups.iter().enumerate() {
                        let gid = gi as u8 + 1;
                        v.push(Item { look: Look::Row, glyph: "\u{EA3B}", text: grp.name.clone(), key: "", on: cur == gid, ev: Some(Ev::Group(id, gid)) });
                    }
                    if cur != 0 {
                        let collapsed = self.groups.get(cur as usize - 1).is_some_and(|g| g.collapsed);
                        let color = self.groups.get(cur as usize - 1).map_or(0, |g| g.color);
                        v.push(sep());
                        v.push(item("\u{E8AC}", "Ganti nama grup", "", Some(Ev::RenameGroup(cur))));
                        v.push(item(if collapsed { "\u{E710}" } else { "\u{E738}" }, if collapsed { "Buka grup" } else { "Lipat grup" }, "", Some(Ev::Collapse(cur))));
                        for (n, name) in ["Merah", "Oranye", "Kuning", "Hijau", "Biru", "Ungu"].iter().enumerate() {
                            let c = n as u8 + 1;
                            v.push(Item { look: Look::Row, glyph: "\u{EA3B}", text: tr(name).to_string(), key: "", on: color == c, ev: Some(Ev::Recolor(cur, c)) });
                        }
                        v.push(sep());
                        v.push(item("\u{E711}", "Keluarkan dari grup", "", Some(Ev::Group(id, 0))));
                    }
                    self.open_menu(v, 240, 3, None);
                }
                Modal::MarkMenu(i) => {
                    let Some(b) = self.marks.get(i) else { continue };
                    let v = vec![
                        item("\u{E8A7}", "Buka di tab baru", "", Some(Ev::Go(b.url.clone()))),
                        sep(),
                        item("\u{E74D}", "Hapus bookmark", "", Some(Ev::DelBookmark(i))),
                    ];
                    self.open_menu(v, 230, 4, None);
                }
                Modal::WallMenu => {
                    let cur = self.set.wallpaper.clone();
                    let mut v: Vec<Item> = scene::NAMES
                        .iter()
                        .enumerate()
                        .map(|(i, n)| {
                            let w = format!("tema:{i}");
                            Item { look: Look::Row, glyph: "\u{E91B}", text: tr(n).to_string(), key: "", on: cur == w, ev: Some(Ev::Wallpaper(w)) }
                        })
                        .collect();
                    v.push(sep());
                    v.push(Item { look: Look::Row, glyph: "\u{E8B9}", text: tr("Pilih gambar sendiri").into(), key: "", on: cur.starts_with("file:"), ev: Some(Ev::PickImage) });
                    v.push(item("\u{E713}", "Pengaturan tampilan", "", Some(Ev::Section(0))));
                    self.open_menu(v, 250, 5, Some(Hit::Wall));
                }
                Modal::ImportMenu => {
                    let v: Vec<Item> = crate::shell::sources().into_iter().map(|(n, f)| item("\u{E734}", &n, "", Some(Ev::Import(f)))).collect();
                    if v.is_empty() {
                        self.open_ask("Tidak ada bookmark dari browser lain di komputer ini.".into(), "Oke", None, false);
                    } else {
                        self.open_menu(v, 260, 6, Some(Hit::Set(BUTTON, 9)));
                    }
                }
                Modal::RowMenu(i) => {
                    let page = self.tabs[self.active].page;
                    let url = match page {
                        Page::Bookmarks => self.marks.get(i).map(|b| b.url.clone()),
                        Page::History => {
                            let n = self.history.len();
                            n.checked_sub(1 + i).and_then(|k| self.history.get(k)).map(|v| v.url.clone())
                        }
                        _ => None,
                    };
                    let Some(url) = url else { continue };
                    let del = if page == Page::Bookmarks { Ev::DelBookmark(i) } else { Ev::DelHistory(i) };
                    let name = if page == Page::Bookmarks { "Hapus bookmark" } else { "Hapus dari riwayat" };
                    let v = vec![
                        item("\u{E8A7}", "Buka di tab baru", "", Some(Ev::Go(url))),
                        sep(),
                        item("\u{E74D}", name, "", Some(del)),
                    ];
                    self.open_menu(v, 240, 8, None);
                }
                Modal::ExtMenu => {
                    let mut v: Vec<Item> = self.ext_items().into_iter().map(|(id, name, on)| Item { look: Look::Row, glyph: "\u{EA86}", text: name, key: if on { "" } else { "Off" }, on: false, ev: Some(Ev::Ext(ExtEv::Open(id))) }).collect();
                    v.push(sep());
                    v.push(cmd("\u{E713}", "Kelola ekstensi", "", Cmd::Extensions));
                    self.open_menu(v, 280, 7, Some(Hit::Ext(0, super::ext::PUZZLE)));
                }
                Modal::TranslateMenu => {
                    let (translated, translating) = (self.tabs[self.active].translated, self.tabs[self.active].translating);
                    let mut v = vec![if translated {
                        item("\u{E72C}", "Tampilkan halaman asli", "Alt+T", Some(Ev::TrRestore))
                    } else {
                        item("\u{F2B7}", if translating { "Menerjemahkan…" } else { "Terjemahkan halaman" }, "Alt+T", Some(Ev::TrPage))
                    }];
                    v.push(sep());
                    v.push(Item { look: Look::Row, glyph: "\u{E8AC}", text: tr("Terjemahan cepat saat memilih teks").into(), key: "", on: self.set.tr_quick, ev: Some(Ev::TrQuick) });
                    v.push(sep());
                    v.push(Item { look: Look::Row, glyph: "\u{E774}", text: tr("Bahasa tujuan").into(), key: "", on: false, ev: None });
                    for &(code, label) in &crate::translate::TARGETS {
                        v.push(Item { look: Look::Row, glyph: "", text: label.into(), key: "", on: self.set.tr_lang.eq_ignore_ascii_case(code), ev: Some(Ev::TrLang(code.into())) });
                    }
                    self.open_menu(v, 270, 9, Some(Hit::Translate));
                }
                Modal::MediaMenu => {
                    let items = self.tabs[self.active].media.clone();
                    let mut v = vec![Item { look: Look::Row, glyph: "\u{E714}", text: tr("Media di halaman ini").into(), key: "", on: false, ev: None }];
                    v.push(sep());
                    if items.is_empty() {
                        v.push(Item { look: Look::Row, glyph: "", text: tr("Tidak ada media yang terdeteksi di halaman ini.").into(), key: "", on: false, ev: None });
                    } else {
                        for m in items {
                            let badge = m.badge();
                            let glyph = match m.kind {
                                crate::media::Kind::Audio => "\u{E8D6}",
                                crate::media::Kind::Hls => "\u{E768}",
                                crate::media::Kind::Video => "\u{E714}",
                            };
                            v.push(Item {
                                look: Look::Row,
                                glyph,
                                text: m.display_label(),
                                key: badge,
                                on: false,
                                ev: Some(Ev::MediaDl(m)),
                            });
                        }
                    }
                    v.push(sep());
                    v.push(cmd("\u{E896}", "Buka daftar unduhan", "Ctrl+J", Cmd::Downloads));
                    let anchor = self.hits.iter().any(|(_, h)| *h == Hit::Media).then_some(Hit::Media).or(Some(Hit::Menu));
                    self.open_menu(v, 360, 10, anchor);
                }
                Modal::ExtOne(i) => {
                    if let Some((id, name, on, pinned)) = self.ext_at(i) {
                        let mut v = vec![Item { look: Look::Row, glyph: "\u{EA86}", text: name, key: "", on: false, ev: None }];
                        v.push(sep());
                        if on {
                            v.push(item("\u{E8A7}", "Buka", "", Some(Ev::Ext(ExtEv::Open(id.clone())))));
                        }
                        v.push(item("\u{E7E8}", if on { "Matikan" } else { "Nyalakan" }, "", Some(Ev::Ext(ExtEv::Switch(id.clone())))));
                        v.push(item("\u{E718}", if pinned { "Lepas dari toolbar" } else { "Sematkan ke toolbar" }, "", Some(Ev::Ext(ExtEv::Pin(id.clone())))));
                        v.push(sep());
                        v.push(item("\u{E74D}", "Hapus", "", Some(Ev::Ext(ExtEv::Confirm(id)))));
                        self.open_menu(v, 240, 8, Some(Hit::Ext(i, super::ext::OPEN)));
                    }
                }
                Modal::AskExt(id, i) => {
                    let mut t = format!("{}\n\n", trf("Pasang {}?", &[&i.name]));
                    if i.access.is_empty() {
                        t.push_str(tr("Ekstensi ini tidak meminta izin khusus."));
                    } else {
                        t.push_str(tr("Ekstensi ini bisa:"));
                        i.access.iter().for_each(|a| t.push_str(&format!("\n·  {a}")));
                    }
                    self.open_ask(t, "Pasang", Some(Ev::Ext(ExtEv::Install(id))), true)
                }
                Modal::AskExtGone(id) => {
                    let name = self.ext_items().into_iter().find(|e| e.0 == id).map(|e| e.1).unwrap_or_default();
                    self.open_ask(trf("Hapus {}? Pengaturan ekstensi ini ikut terhapus.", &[&name]), "Hapus", Some(Ev::Ext(ExtEv::Remove(id))), true)
                }
                Modal::Msg(t) => self.open_ask(t, "Oke", None, false),
                Modal::ConfirmClose(id) => {
                    self.open_ask("Tab ini masih mengunduh berkas. Tutup dan batalkan unduhannya?".into(), "Tutup tab", Some(Ev::ForceClose(id)), true)
                }
                Modal::ConfirmQuit => {
                    self.open_ask("Masih ada unduhan yang berjalan. Keluar dan batalkan unduhannya?".into(), "Keluar", Some(Ev::ForceQuit), true)
                }
                Modal::ConfirmClearHistory => {
                    self.open_ask("Hapus semua riwayat? Tindakan ini tidak bisa dibatalkan.".into(), "Hapus", Some(Ev::ClearHistory), true)
                }
                Modal::ConfirmClearData => self.open_ask(
                    "Hapus semua cookie, cache, dan data situs? Kamu akan keluar dari semua akun di Madify.".into(),
                    "Hapus",
                    Some(Ev::ClearData),
                    true,
                ),
                other => self.modals.push(other),
            }
        }
    }

    fn open_menu(&mut self, v: Vec<Item>, width: i32, tag: u8, anchor: Option<Hit>) {
        // Klik kedua pada tombol yang sama menutup menu, bukan membukanya lagi.
        if self.pop_closed.is_some_and(|(t, at)| t == tag && at.elapsed() < Duration::from_millis(250)) {
            self.pop_closed = None;
            return;
        }
        let w = self.s(width);
        let h = self.menu_rects(&v, w).last().map_or(0, |r| r.bottom) + self.s(6);
        let mut p = POINT::default();
        let a = anchor.and_then(|a| self.hits.iter().rev().find(|x| x.1 == a).map(|x| x.0));
        unsafe {
            match a {
                Some(r) => {
                    p = POINT { x: r.right - w, y: r.bottom + self.s(6) };
                    let _ = ClientToScreen(self.hwnd, &mut p);
                }
                None => {
                    let _ = GetCursorPos(&mut p);
                }
            }
            let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            let _ = GetMonitorInfoW(MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST), &mut mi);
            let m = mi.rcWork;
            if p.y + h > m.bottom {
                p.y = match a {
                    Some(r) => p.y - (r.bottom - r.top) - self.s(12) - h,
                    None => p.y - h,
                };
            }
            p.x = p.x.min(m.right - w).max(m.left);
            p.y = p.y.min(m.bottom - h).max(m.top);
        }
        self.show_pop(Pop { kind: Kind::Menu(v), sel: -1, tag, w, h }, p);
    }

    /// Letak setiap butir menu.
    fn menu_rects(&self, v: &[Item], w: i32) -> Vec<RECT> {
        let s = |n: i32| self.s(n);
        let mut y = s(6);
        let mut out: Vec<RECT> = Vec::with_capacity(v.len());
        for (i, it) in v.iter().enumerate() {
            let same = |j: usize| v[j].look == it.look;
            let first = (0..=i).rev().take_while(|j| same(*j)).last().unwrap_or(i);
            let n = (first..v.len()).take_while(|j| same(*j)).count() as i32;
            let at = (i - first) as i32;
            let (r, h) = match it.look {
                Look::Row if it.text.is_empty() => (rect(s(6), y, w - s(12), s(11)), s(11)),
                Look::Row => (rect(s(6), y, w - s(12), s(38)), s(38)),
                Look::Banner => (rect(s(6), y, w - s(12), s(66)), s(74)),
                Look::Tile => {
                    let cw = (w - s(12) - (n - 1) * s(6)) / n;
                    (rect(s(6) + at * (cw + s(6)), y, cw, s(70)), s(78))
                }
                // tulisan "Zoom" di kiri, tombol-tombol di kanan
                Look::Zoom => (rect(w - s(18) - (n - at) * s(54), y + s(7), s(52), s(30)), s(50)),
            };
            out.push(r);
            if at == n - 1 || it.look == Look::Row {
                y += h;
            }
        }
        out
    }

    /// Dialog tambah bookmark manual: dua kotak EDIT asli di atas jendela menu.
    pub(super) fn open_add_mark(&mut self) {
        let (w, h) = (self.s(430), self.s(226));
        let mut r = RECT::default();
        let _ = unsafe { GetWindowRect(self.hwnd, &mut r) };
        let p = POINT { x: (r.left + r.right - w) / 2, y: (r.top + r.bottom - h) / 2 };
        let inst = HINSTANCE(unsafe { GetWindowLongPtrW(self.menu, GWLP_HINSTANCE) } as *mut _);
        let mk = |y: i32| -> HWND {
            unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0), w!("EDIT"), None,
                    WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
                    self.s(20), y, w - self.s(40), self.s(30),
                    Some(self.menu), None, Some(inst), None,
                ).unwrap_or_default()
            }
        };
        let (title, url) = (mk(self.s(50)), mk(self.s(120)));
        for e in [title, url] {
            unsafe { SendMessageW(e, WM_SETFONT, Some(WPARAM(self.fonts.ui.0 .0 as usize)), Some(LPARAM(1))); }
        }
        self.show_pop(Pop { kind: Kind::AddMark { title, url }, sel: 1, tag: 0, w, h }, p);
        let _ = unsafe { SetFocus(Some(title)) };
    }

    /// Dialog ganti nama grup tab.
    pub(super) fn open_rename(&mut self, group: u8) {
        let Some(name) = self.groups.get(group as usize - 1).map(|g| g.name.clone()) else { return };
        let (w, h) = (self.s(430), self.s(156));
        let mut r = RECT::default();
        let _ = unsafe { GetWindowRect(self.hwnd, &mut r) };
        let p = POINT { x: (r.left + r.right - w) / 2, y: (r.top + r.bottom - h) / 2 };
        let inst = HINSTANCE(unsafe { GetWindowLongPtrW(self.menu, GWLP_HINSTANCE) } as *mut _);
        let edit = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0), w!("EDIT"), None,
                WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
                self.s(20), self.s(50), w - self.s(40), self.s(30),
                Some(self.menu), None, Some(inst), None,
            ).unwrap_or_default()
        };
        let hs = HSTRING::from(name);
        unsafe {
            let _ = SendMessageW(edit, WM_SETFONT, Some(WPARAM(self.fonts.ui.0 .0 as usize)), Some(LPARAM(1)));
            let _ = SendMessageW(edit, WM_SETTEXT, None, Some(LPARAM(hs.as_ptr() as isize)));
            let _ = SendMessageW(edit, 0x00B1, Some(WPARAM(0)), Some(LPARAM(-1)));
        }
        self.show_pop(Pop { kind: Kind::Rename { edit, group }, sel: 1, tag: 0, w, h }, p);
        let _ = unsafe { SetFocus(Some(edit)) };
    }

    fn open_ask(&mut self, text: String, ok: &'static str, ev: Option<Ev>, cancel: bool) {
        let text = tr(&text).to_string();
        let w = self.s(430);
        let body = unsafe {
            let dc = GetDC(Some(self.hwnd));
            let h = Canvas::new(dc).para_height(&text, w - self.s(108), &self.fonts.bold);
            ReleaseDC(Some(self.hwnd), dc);
            h
        };
        let h = self.s(112) + body.max(self.s(44));
        let mut r = RECT::default();
        let _ = unsafe { GetWindowRect(self.hwnd, &mut r) };
        let p = POINT { x: (r.left + r.right - w) / 2, y: (r.top + r.bottom - h) / 2 };
        // Tindakan yang menghapus sesuatu: fokus awal ada di Batal.
        let sel = if cancel { 0 } else { 1 };
        self.show_pop(Pop { kind: Kind::Ask(text, ok, ev, cancel), sel, tag: 0, w, h }, p);
    }

    fn show_pop(&mut self, pop: Pop, p: POINT) {
        let (w, h) = (pop.w, pop.h);
        // Dialog dengan kotak EDIT jangan ditangkap tetikusnya, supaya kotaknya bisa diklik.
        let grab = !matches!(pop.kind, Kind::AddMark { .. } | Kind::Rename { .. });
        self.hide_suggest();
        self.pop = Some(pop);
        unsafe {
            let _ = SetWindowPos(self.menu, Some(HWND_TOP), p.x, p.y, w, h, SWP_SHOWWINDOW);
            let _ = SetForegroundWindow(self.menu);
            let _ = SetFocus(Some(self.menu));
            if grab {
                SetCapture(self.menu);
            }
            let _ = InvalidateRect(Some(self.menu), None, false);
        }
    }

    pub(super) fn close_pop(&mut self) {
        if self.pop.is_some() {
            let _ = unsafe { ReleaseCapture() };
        }
        if let Some(p) = self.pop.take() {
            match &p.kind {
                Kind::AddMark { title, url } => unsafe {
                    let _ = DestroyWindow(*title);
                    let _ = DestroyWindow(*url);
                },
                Kind::Rename { edit, .. } => unsafe {
                    let _ = DestroyWindow(*edit);
                },
                _ => {}
            }
            self.pop_closed = Some((p.tag, Instant::now()));
            let _ = unsafe { ShowWindow(self.menu, SW_HIDE) };
        }
    }

    fn ask_buttons(&self, p: &Pop) -> [RECT; 2] {
        let s = |v: i32| self.s(v);
        let y = p.h - s(56);
        [rect(p.w - s(20) - s(120) - s(10) - s(110), y, s(110), s(38)), rect(p.w - s(20) - s(120), y, s(120), s(38))]
    }

    fn pop_at(&self, x: i32, y: i32) -> i32 {
        let Some(p) = &self.pop else { return -1 };
        match &p.kind {
            Kind::Menu(v) => {
                let rs = self.menu_rects(v, p.w);
                (0..v.len()).find(|i| v[*i].ev.is_some() && hit(&rs[*i], x, y)).map_or(-1, |i| i as i32)
            }
            Kind::Ask(.., cancel) => {
                let b = self.ask_buttons(p);
                (0..2).find(|i| (*i == 1 || *cancel) && hit(&b[*i as usize], x, y)).unwrap_or(-1)
            }
            Kind::AddMark { .. } | Kind::Rename { .. } => {
                let b = self.ask_buttons(p);
                (0..2).find(|i| hit(&b[*i as usize], x, y)).unwrap_or(-1)
            }
        }
    }

    pub(super) fn pop_move(&mut self, x: i32, y: i32) {
        let at = self.pop_at(x, y);
        if let Some(p) = &mut self.pop {
            if p.sel != at && (at >= 0 || matches!(p.kind, Kind::Menu(_))) {
                p.sel = at;
                let _ = unsafe { InvalidateRect(Some(self.menu), None, false) };
            }
        }
    }

    pub(super) fn pop_click(&mut self, x: i32, y: i32) {
        let at = self.pop_at(x, y);
        if at >= 0 {
            self.pop_choose(at);
        }
    }

    fn pop_choose(&mut self, at: i32) {
        // Tombol zoom boleh diklik berkali-kali: menunya tetap terbuka.
        if let Some(Kind::Menu(v)) = self.pop.as_ref().map(|p| &p.kind) {
            if let Some(Item { look: Look::Zoom, ev: Some(Ev::Cmd(c)), .. }) = v.get(at as usize) {
                let c = *c;
                self.command(c);
                let t = &self.tabs[self.active];
                let z = t.view.as_ref().map_or(1.0, |v| v.zoom_now());
                if let Some(Kind::Menu(v)) = self.pop.as_mut().map(|p| &mut p.kind) {
                    if let Some(i) = v.iter_mut().find(|i| i.look == Look::Zoom && !i.text.is_empty()) {
                        i.text = format!("{:.0}%", z * 100.0);
                    }
                }
                let _ = unsafe { InvalidateRect(Some(self.menu), None, false) };
                return;
            }
        }
        if let Some(Kind::AddMark { title, url }) = self.pop.as_ref().map(|p| &p.kind) {
            let (te, ue) = (*title, *url);
            if at == 1 {
                let (name, addr) = (win_text(te), win_text(ue));
                if !addr.trim().is_empty() {
                    let u = store::resolve(addr.trim(), self.set.engine);
                    let title = if name.trim().is_empty() { host_of(&u).to_string() } else { name.trim().to_string() };
                    if !self.marks.iter().any(|m| m.url == u) {
                        if let Some(bytes) = self.fav_bytes.get(host_of(&u)) {
                            let _ = std::fs::write(store::icon_file(&self.dir, host_of(&u)), bytes);
                        }
                        self.marks.push(Bookmark { url: u, title });
                        self.save_marks();
                    }
                }
            }
            self.close_pop();
            self.pop_closed = None;
            return;
        }
        if let Some(Kind::Rename { edit, group }) = self.pop.as_ref().map(|p| &p.kind) {
            let (ed, g) = (*edit, *group);
            if at == 1 {
                let name = win_text(ed);
                if !name.trim().is_empty() {
                    if let Some(info) = self.groups.get_mut(g as usize - 1) {
                        info.name = name.trim().to_string();
                        self.save_all();
                    }
                }
            }
            self.close_pop();
            self.pop_closed = None;
            return;
        }
        let ev = match self.pop.as_mut().map(|p| &mut p.kind) {
            Some(Kind::Menu(v)) => v.get_mut(at as usize).and_then(|i| i.ev.take()),
            Some(Kind::Ask(_, _, ev, _)) if at == 1 => ev.take(),
            _ => None,
        };
        self.close_pop();
        self.pop_closed = None;
        if let Some(ev) = ev {
            post(ev);
        }
    }

    pub(super) fn pop_key(&mut self, vk: u16) {
        let Some(p) = &mut self.pop else { return };
        match VIRTUAL_KEY(vk) {
            VK_ESCAPE => return self.close_pop(),
            VK_RETURN | VK_SPACE => {
                let sel = p.sel;
                if sel >= 0 {
                    self.pop_choose(sel);
                }
                return;
            }
            VK_DOWN | VK_UP | VK_LEFT | VK_RIGHT | VK_TAB => match &p.kind {
                Kind::Menu(v) => {
                    let n = v.len() as i32;
                    let d = if VIRTUAL_KEY(vk) == VK_UP { -1 } else { 1 };
                    let mut i = if p.sel < 0 && d < 0 { n } else { p.sel };
                    for _ in 0..n {
                        i = (i + d).rem_euclid(n);
                        if v[i as usize].ev.is_some() {
                            break;
                        }
                    }
                    p.sel = i;
                }
                Kind::Ask(.., cancel) => p.sel = if *cancel { 1 - p.sel.clamp(0, 1) } else { 1 },
                Kind::AddMark { .. } | Kind::Rename { .. } => p.sel = 1 - p.sel.clamp(0, 1),
            },
            _ => return,
        }
        let _ = unsafe { InvalidateRect(Some(self.menu), None, false) };
    }

    pub fn paint_pop(&self, dc: HDC) {
        let Some(p) = &self.pop else { return };
        let buf = Surface::new(dc, p.w, p.h);
        let c = Canvas::new(buf.dc);
        let k = self.col();
        let s = |v: i32| self.s(v);
        let (ga, gb) = self.grad();
        c.fill(&rect(0, 0, p.w, p.h), lerp(k.field, k.bar, 0.35));
        match &p.kind {
            Kind::Menu(v) => {
                let rs = self.menu_rects(v, p.w);
                let main = p.tag == 1;
                for (i, it) in v.iter().enumerate() {
                    let r = rs[i];
                    let on = p.sel == i as i32;
                    // Menu utama: tiap ikon punya warnanya sendiri.
                    let (_, ta, tb, _) = THEMES[(i + 5) % THEMES.len()];
                    match it.look {
                        Look::Banner => {
                            c.round2(&r, s(14), ga, gb);
                            c.round(&rect(r.right - s(64), r.top, s(66), s(66)), s(33), 0x1cffffff);
                            c.round(&rect(r.right - s(38), r.top + s(20), s(38), s(38)), s(19), 0x22ffffff);
                            if self.account.is_some() {
                                self.avatar(&c, &rect(r.left + s(12), r.top + s(11), s(44), s(44)));
                            } else {
                                c.round(&rect(r.left + s(12), r.top + s(11), s(44), s(44)), s(14), 0xf01a1522);
                                c.logo(r.left + s(19), r.top + s(18), s(30));
                            }
                            let who = self.account.as_ref().map_or("Madify", |a| &a.name);
                            c.text(who, &rect(r.left + s(68), r.top + s(10), s(200), s(26)), &self.fonts.title, 0xffffff, LEFT);
                            c.text(&it.text, &RECT { left: r.left + s(68), top: r.top + s(35), right: r.right - s(8), bottom: r.top + s(55) }, &self.fonts.small, 0xffffff, LEFT);
                            continue;
                        }
                        Look::Tile => {
                            c.round(&r, s(13), op(if on { k.hover } else { lerp(k.field, k.hover, 0.45) }));
                            if on {
                                c.ring(&r, s(13), s(2), ga, gb);
                            }
                            let m = (r.left + r.right) / 2;
                            let d = rect(m - s(16), r.top + s(9), s(32), s(32));
                            c.round2(&d, s(11), op(ta), op(tb));
                            c.text(it.glyph, &d, &self.fonts.icon, 0xffffff, CENTER);
                            c.text(&it.text, &rect(r.left, r.top + s(45), r.right - r.left, s(20)), &self.fonts.small, k.text, CENTER);
                            continue;
                        }
                        Look::Zoom => {
                            if !it.text.is_empty() {
                                c.text(tr("Zoom"), &rect(s(18), r.top, s(100), s(30)), &self.fonts.semi, k.text, LEFT);
                            }
                            let live = it.ev.is_some();
                            if it.text.is_empty() || on {
                                c.round(&r, s(15), op(if on { k.hover } else { lerp(k.field, k.hover, 0.45) }));
                            }
                            let fg = if !live { lerp(k.bar, k.dim, 0.5) } else if on { self.ac() } else { k.text };
                            if it.text.is_empty() {
                                c.text(it.glyph, &r, &self.fonts.icon, fg, CENTER);
                            } else {
                                c.text(&it.text, &r, &self.fonts.semi, fg, CENTER);
                            }
                            continue;
                        }
                        Look::Row => {}
                    }
                    if it.text.is_empty() {
                        c.fill(&rect(s(14), r.top + s(5), p.w - s(28), 1), k.hover);
                        continue;
                    }
                    if it.ev.is_none() {
                        // kepala menu: teks dan batang memori
                        c.text(&it.text, &rect(r.left + s(12), r.top, r.right - s(24), s(24)), &self.fonts.semi, k.text, LEFT);
                        let b = rect(r.left + s(12), r.top + s(27), r.right - r.left - s(24), s(5));
                        c.round(&b, s(2), op(k.hover));
                        let w = ((b.right - b.left) as f32 * self.heat()) as i32;
                        c.round2(&RECT { right: b.left + w.max(s(5)), ..b }, s(2), ga, gb);
                        continue;
                    }
                    if on {
                        c.round2(&r, s(10), 0x4c << 24 | ga & 0xffffff, 0x24 << 24 | gb & 0xffffff);
                    }
                    let g = rect(r.left + s(7), r.top + s(5), s(28), s(28));
                    if main {
                        let al = if on { 0xff } else { 0x38 } << 24;
                        c.round2(&g, s(9), al | ta, al | tb);
                    }
                    let tint = lerp(ta, tb, if self.dark { 0.7 } else { 0.15 });
                    let fg = if main { if on { 0xffffff } else { tint } } else if on || it.on { self.ac() } else { k.dim };
                    c.text(it.glyph, &g, &self.fonts.icon, fg, CENTER);
                    let kw = if it.key.is_empty() { s(12) } else { c.text_width(it.key, &self.fonts.small) + s(18) };
                    c.text(&it.text, &RECT { left: r.left + s(44), top: r.top, right: r.right - kw, bottom: r.bottom }, &self.fonts.ui, k.text, LEFT);
                    c.text(it.key, &RECT { right: r.right - s(12), ..r }, &self.fonts.small, k.dim, RIGHT);
                    if it.on {
                        c.text("\u{E73E}", &rect(r.right - s(34), r.top, s(22), s(38)), &self.fonts.icon, self.ac(), CENTER);
                    }
                }
            }
            Kind::Rename { .. } => {
                c.round2(&rect(-s(4), -s(6), p.w + s(8), s(10)), s(2), ga, gb);
                c.text(tr("Ganti nama grup"), &rect(s(20), s(16), p.w - s(40), s(26)), &self.fonts.title, k.text, LEFT);
                c.text(tr("Nama grup"), &rect(s(22), s(34), p.w - s(40), s(16)), &self.fonts.small, k.dim, LEFT);
                let b = self.ask_buttons(p);
                for i in 0..2 {
                    let on = p.sel == i as i32;
                    if on {
                        c.round2(&inset(&b[i], -s(3)), s(22), 0x60 << 24 | ga & 0xffffff, 0x60 << 24 | gb & 0xffffff);
                    }
                    if i == 1 {
                        c.round2(&b[i], s(19), ga, gb);
                    } else {
                        c.round(&b[i], s(19), op(k.hover));
                    }
                    c.text(tr(if i == 1 { "Simpan" } else { "Batal" }), &b[i], &self.fonts.semi, if i == 1 { 0xffffff } else { k.text }, CENTER);
                }
            }
            Kind::AddMark { .. } => {
                c.round2(&rect(-s(4), -s(6), p.w + s(8), s(10)), s(2), ga, gb);
                c.text(tr("Tambah bookmark"), &rect(s(20), s(16), p.w - s(40), s(26)), &self.fonts.title, k.text, LEFT);
                c.text(tr("Nama"), &rect(s(22), s(34), p.w - s(40), s(16)), &self.fonts.small, k.dim, LEFT);
                c.text(tr("Alamat"), &rect(s(22), s(104), p.w - s(40), s(16)), &self.fonts.small, k.dim, LEFT);
                let b = self.ask_buttons(p);
                for i in 0..2 {
                    let on = p.sel == i as i32;
                    if on {
                        c.round2(&inset(&b[i], -s(3)), s(22), 0x60 << 24 | ga & 0xffffff, 0x60 << 24 | gb & 0xffffff);
                    }
                    if i == 1 {
                        c.round2(&b[i], s(19), ga, gb);
                    } else {
                        c.round(&b[i], s(19), op(k.hover));
                    }
                    c.text(tr(if i == 1 { "Simpan" } else { "Batal" }), &b[i], &self.fonts.semi, if i == 1 { 0xffffff } else { k.text }, CENTER);
                }
            }
            Kind::Ask(text, ok, ev, cancel) => {
                c.round2(&rect(-s(4), -s(6), p.w + s(8), s(10)), s(2), ga, gb);
                self.chip(&c, s(22), s(24) + s(22), s(44), if ev.is_some() { "\u{E7BA}" } else { "\u{E946}" });
                c.para(text, &RECT { left: s(84), top: s(30), right: p.w - s(24), bottom: p.h - s(66) }, &self.fonts.bold, k.text);
                let b = self.ask_buttons(p);
                for i in 0..2 {
                    if i == 0 && !cancel {
                        continue;
                    }
                    let on = p.sel == i as i32;
                    if on {
                        c.round2(&inset(&b[i], -s(3)), s(22), 0x60 << 24 | ga & 0xffffff, 0x60 << 24 | gb & 0xffffff);
                    }
                    if i == 1 {
                        c.round2(&b[i], s(19), ga, gb);
                    } else {
                        c.round(&b[i], s(19), op(k.hover));
                    }
                    c.text(tr(if i == 1 { ok } else { "Batal" }), &b[i], &self.fonts.semi, if i == 1 { 0xffffff } else { k.text }, CENTER);
                }
            }
        }
        buf.copy_to(dc, 0, 0);
    }
}
