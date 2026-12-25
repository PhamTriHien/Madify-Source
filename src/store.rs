//! Data tersimpan (pengaturan, bookmark, riwayat, sesi), pengurai alamat, dan daftar blokir.
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const HISTORY_MAX: usize = 5000;

pub const ENGINES: [(&str, &str); 5] = [
    ("Google", "https://www.google.com/search?q="),
    ("DuckDuckGo", "https://duckduckgo.com/?q="),
    ("Bing", "https://www.bing.com/search?q="),
    ("Brave", "https://search.brave.com/search?q="),
    ("Ecosia", "https://www.ecosia.org/search?q="),
];

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub engine: usize,
    pub adblock: bool,
    /// Detik sebelum tab yang tidak aktif ditidurkan.
    pub sleep_secs: u64,
    /// Menit sebelum tab tidur dilepas total dari memori. 0 = tidak pernah.
    pub discard_min: u64,
    pub restore: bool,
    pub bookmark_bar: bool,
    /// Bar bookmark hanya tampil di halaman awal.
    pub bar_home: bool,
    /// "tema:N" atau "file:nama-berkas" di folder data.
    pub wallpaper: String,
    pub accent: usize,
    /// 0 = ikut Windows, 1 = gelap, 2 = terang.
    pub mode: u8,
    /// Wallpaper Kawah mengikuti memori dan jam.
    pub live_wall: bool,
    /// MB; di atas ini tab lain langsung ditidurkan. 0 = tanpa batas.
    pub mem_limit: u64,
    /// Menit sampai Tab Bara hangus.
    pub burn_min: u64,
    /// Urutan di `lang::LANGS`; 0 = Inggris.
    pub lang: usize,
    /// Urutan di `ui::DNS`, dan alamat DoH ketikan sendiri.
    pub dns: usize,
    pub dns_own: String,
    /// Tanya GitHub apakah ada versi baru.
    pub updates: bool,
    /// Sambutan pertama kali sudah dilewati.
    pub welcomed: bool,
    /// Tab berjajar ke bawah di sisi kiri.
    pub side_tabs: bool,
    /// Bar tab dan toolbar lebih pendek.
    pub compact: bool,
    /// Tombol toolbar yang tampil, satu bit per tombol (urutannya di `ui::TOOLS`).
    pub tools: u32,
    /// Bagian halaman awal yang tampil, satu bit per bagian (urutannya di `ui::HOMES`).
    pub home: u32,
    /// Situs yang tabnya tidak pernah ditidurkan, berikut subdomainnya.
    pub awake: Vec<String>,
    /// Tab vertikal hanya ikon, dan melebar saat disentuh kursor.
    pub side_slim: bool,
    /// Bahasa tujuan terjemahan; kosong = ikut bahasa antarmuka.
    pub tr_lang: String,
    /// Tombol terjemahan muncul saat memilih teks di halaman.
    pub tr_quick: bool,
    /// Cache web tidak ditulis ke disk, supaya penulisan ke SSD berkurang.
    pub ram_cache: bool,
    /// Salin bookmark, riwayat, dan pengaturan ke Google Drive pengguna. Mati kecuali dinyalakan.
    pub drive_sync: bool,
}

/// Tombol yang tampil sejak awal: maju sampai ekstensi. Riwayat, Bookmark, dan Unduhan menyusul bila dipilih.
pub const TOOLS_DEFAULT: u32 = 0x7f;

/// Semua bagian halaman awal kecuali jam 12 jam.
pub const HOME_DEFAULT: u32 = 0b11101;

impl Default for Settings {
    fn default() -> Self {
        Self {
            engine: 0,
            adblock: true,
            sleep_secs: 30,
            discard_min: 0,
            restore: true,
            bookmark_bar: true,
            bar_home: false,
            wallpaper: "tema:0".into(),
            accent: 0,
            mode: 0,
            live_wall: true,
            mem_limit: 800,
            burn_min: 10,
            lang: 0,
            dns: 0,
            dns_own: String::new(),
            updates: true,
            welcomed: false,
            side_tabs: false,
            compact: false,
            tools: TOOLS_DEFAULT,
            home: HOME_DEFAULT,
            awake: Vec::new(),
            side_slim: false,
            tr_lang: String::new(),
            tr_quick: false,
            ram_cache: false,
            drive_sync: false,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[derive(Default)]
pub struct Bookmark {
    #[serde(default)]
    pub id: u64,
    pub url: String,
    pub title: String,
    /// Nama folder, kosong bila di luar folder. Folder ada selama masih berisi.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub folder: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Visit {
    pub url: String,
    pub title: String,
    pub time: u64,
}

/// Satu tab yang disimpan untuk sesi: alamat, judul, dan apakah disematkan atau ikut grup warna.
#[derive(Clone, Serialize, Deserialize)]
pub struct SavedTab {
    pub url: String,
    pub title: String,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub group: u8,
}

/// Grup tab: warna (1..=6), nama, dan apakah sedang dilipat.
#[derive(Clone, Serialize, Deserialize)]
pub struct Group {
    pub color: u8,
    pub name: String,
    #[serde(default)]
    pub collapsed: bool,
}

#[derive(Default, Serialize, Deserialize)]
pub struct Session {
    pub tabs: Vec<SavedTab>,
    pub active: usize,
    #[serde(default)]
    pub groups: Vec<Group>,
}

/// Letak jendela terakhir: kiri, atas, kanan, bawah, dan apakah diperbesar.
#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Place(pub i32, pub i32, pub i32, pub i32, pub bool);

/// Nama keluarga paket bila Madify dipasang dari Microsoft Store (MSIX), selain itu None.
pub fn package() -> Option<String> {
    let (mut b, mut n) = ([0u16; 128], 128u32);
    let r = unsafe {
        windows::Win32::Storage::Packaging::Appx::GetCurrentPackageFamilyName(&mut n, Some(windows::core::PWSTR(b.as_mut_ptr())))
    };
    (r.0 == 0 && n > 1).then(|| String::from_utf16_lossy(&b[..n as usize - 1]))
}

/// Folder data pangkal (profil "Utama"). Profil bernama bersarang di bawah `profiles/`.
fn base_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("MADIFY_DATA") {
        return d.into();
    }
    let local = PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_else(|| ".".into()));
    // Paket Store: LocalState tidak dialihkan Windows, jadi Madify dan WebView2 melihat berkas yang sama.
    if let Some(p) = package() {
        return local.join("Packages").join(p).join("LocalState");
    }
    // Mode portabel: folder "data" di samping madify.exe.
    if let Some(d) = std::env::current_exe().ok().and_then(|e| Some(e.parent()?.join("data"))) {
        if d.is_dir() {
            return d;
        }
    }
    local.join("Madify")
}

/// Buang karakter yang tak aman dari nama profil (cegah lompat folder, batasi panjang).
pub fn clean_profile(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_'))
        .take(40)
        .collect::<String>()
        .trim()
        .to_string()
}

/// Folder data untuk sebuah profil. `None`, kosong, atau "default" berarti profil Utama (pangkal).
pub fn data_dir_for(profile: Option<&str>) -> PathBuf {
    let base = base_dir();
    if let Some(name) = profile {
        let clean = clean_profile(name);
        if !clean.is_empty() && clean != "default" {
            // Windows tidak membedakan huruf besar-kecil: "kerja" dan "Kerja" adalah folder yang sama,
            // jadi pakai ejaan yang sudah ada supaya datanya tidak dibuka dua proses sekaligus.
            let known = profiles().into_iter().find(|p| p.to_lowercase() == clean.to_lowercase());
            return base.join("profiles").join(known.unwrap_or(clean));
        }
    }
    base
}

/// Daftar nama profil bernama yang sudah ada (selain Utama), urut abjad.
pub fn profiles() -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(base_dir().join("profiles"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    v.sort();
    v
}

pub fn load<T: DeserializeOwned>(dir: &Path, name: &str) -> Option<T> {
    let path = dir.join(name);
    let raw = std::fs::read(&path).ok()?;
    match serde_json::from_slice(&raw) {
        Ok(v) => Some(v),
        Err(_) => {
            // Jangan sampai berkas rusak tertimpa diam-diam: simpan salinannya.
            let _ = std::fs::rename(&path, dir.join(format!("{name}.rusak")));
            None
        }
    }
}

/// Tulis ke berkas sementara lalu ganti, supaya data lama aman bila gagal di tengah jalan.
pub fn save<T: Serialize + ?Sized>(dir: &Path, name: &str, value: &T) -> bool {
    let tmp = dir.join(format!("{name}.tmp"));
    serde_json::to_vec(value)
        .ok()
        .and_then(|raw| std::fs::write(&tmp, raw).ok())
        .and_then(|_| std::fs::rename(&tmp, dir.join(name)).ok())
        .is_some()
}

/// Enkripsi data dengan DPAPI (hanya akun Windows yang sama bisa membukanya). Untuk refresh token Google.
pub fn protect(data: &[u8]) -> Option<Vec<u8>> {
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    use windows::Win32::Security::Cryptography::{CryptProtectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB};
    let mut input = data.to_vec();
    let indata = CRYPT_INTEGER_BLOB { cbData: input.len() as u32, pbData: input.as_mut_ptr() };
    let mut out = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptProtectData(&indata, windows::core::PCWSTR::null(), None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out).ok()?;
        let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        let _ = LocalFree(Some(HLOCAL(out.pbData as _)));
        Some(v)
    }
}

/// Buka data yang dienkripsi `protect`.
pub fn unprotect(data: &[u8]) -> Option<Vec<u8>> {
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    use windows::Win32::Security::Cryptography::{CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB};
    let mut input = data.to_vec();
    let indata = CRYPT_INTEGER_BLOB { cbData: input.len() as u32, pbData: input.as_mut_ptr() };
    let mut out = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptUnprotectData(&indata, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out).ok()?;
        let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        let _ = LocalFree(Some(HLOCAL(out.pbData as _)));
        Some(v)
    }
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn encode_query(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Ubah ketikan pengguna menjadi URL, atau pencarian bila bukan alamat.
/// Teks tempelan menjadi satu baris: alamat yang terpotong baris disambung lagi, kalimat diberi spasi.
pub fn one_line(t: &str) -> String {
    let t: String = t.trim().chars().take(32_000).collect();
    let lower = t.to_ascii_lowercase();
    let glue = if lower.starts_with("http://") || lower.starts_with("https://") { "" } else { " " };
    t.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(glue)
}

pub fn resolve(input: &str, engine: usize) -> String {
    let text = input.trim();
    let lower = text.to_ascii_lowercase();
    if ["http://", "https://", "file:///", "madify://", "view-source:", "chrome-extension://"].iter().any(|p| lower.starts_with(p))
        || lower == "about:blank"
    {
        return text.to_string();
    }
    let b = text.as_bytes();
    if b.len() > 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/') {
        let path = text.replace('\\', "/").replace('%', "%25").replace(' ', "%20").replace('#', "%23");
        return format!("file:///{path}");
    }
    if !text.contains(char::is_whitespace) {
        let host_port = text.split(['/', '?', '#']).next().unwrap_or("");
        let (host, port) = match host_port.rsplit_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (host_port, None),
        };
        let port_ok = port.is_none_or(|p| p.parse::<u16>().is_ok());
        let local = host.eq_ignore_ascii_case("localhost");
        let ip = host.parse::<std::net::Ipv4Addr>().is_ok();
        let tld_ok = host.rsplit_once('.').is_some_and(|(name, tld)| {
            !name.is_empty() && tld.chars().count() >= 2 && tld.chars().all(|c| c.is_alphabetic() || c == '-')
                || tld.starts_with("xn--")
        });
        let chars_ok = !host.starts_with('.')
            && !host.contains("..")
            && host.chars().all(|c| c.is_alphanumeric() || c == '-' || c == '.' || c == '_');
        if port_ok && (local || ip) {
            return format!("http://{text}");
        }
        if port_ok && chars_ok && tld_ok {
            return format!("https://{text}");
        }
    }
    let base = ENGINES.get(engine).unwrap_or(&ENGINES[0]).1;
    format!("{base}{}", encode_query(text))
}

pub fn host_of(url: &str) -> &str {
    let rest = url.split_once("://").map_or("", |x| x.1);
    let auth = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = auth.rsplit_once('@').map_or(auth, |x| x.1);
    host.split(':').next().unwrap_or("")
}

/// Nama situs dari ketikan pengguna atau alamat halaman, tanpa `www.`. None bila bukan nama situs.
pub fn site_of(text: &str) -> Option<String> {
    let t = text.trim().to_lowercase();
    let t = if t.contains("://") { t } else { format!("https://{t}") };
    let h = host_of(&t).trim_start_matches("*.").trim_start_matches("www.").trim_matches('.').to_string();
    let ok = (h.contains('.') || h == "localhost") && h.chars().all(|c| c.is_alphanumeric() || matches!(c, '.' | '-' | '_'));
    ok.then_some(h)
}

/// Apakah alamat ini milik salah satu situs di daftar, atau subdomainnya.
pub fn on_site(list: &[String], url: &str) -> bool {
    if list.is_empty() {
        return false;
    }
    let h = host_of(url).to_lowercase();
    list.iter().any(|d| h == *d || h.strip_suffix(d.as_str()).is_some_and(|r| r.ends_with('.')))
}

/// Domain iklan dan pelacak pihak ketiga. Memblokirnya menghemat memori dan kuota.
pub const BLOCKED: &[&str] = &[
    "doubleclick.net", "googlesyndication.com", "googleadservices.com", "google-analytics.com",
    "adservice.google.com", "amazon-adsystem.com", "adnxs.com", "adsrvr.org", "criteo.com",
    "criteo.net", "taboola.com", "outbrain.com", "rubiconproject.com", "pubmatic.com", "openx.net",
    "casalemedia.com", "scorecardresearch.com", "quantserve.com", "moatads.com", "adform.net",
    "smartadserver.com", "bidswitch.net", "yieldmo.com", "sharethrough.com", "3lift.com",
    "teads.tv", "mgid.com", "revcontent.com", "propellerads.com", "popads.net", "popcash.net",
    "adsterra.com", "exoclick.com", "hotjar.com", "mouseflow.com", "fullstory.com",
    "crazyegg.com", "chartbeat.com", "adcolony.com", "serving-sys.com", "media.net",
    "zedo.com", "adroll.com", "demdex.net", "bluekai.com", "innity.com", "innity.net",
    "googletagservices.com", "googletagmanager.com", "app-measurement.com", "branch.io", "amplitude.com",
    "mixpanel.com", "segment.io", "segment.com", "heapanalytics.com", "kissmetrics.com", "ads-twitter.com",
    "static.ads-twitter.com", "analytics.tiktok.com", "ads.tiktok.com", "pixel.spotify.com",
    "adeventtracker.spotify.com", "analytics.spotify.com", "ads.yahoo.com", "advertising.com",
    // Bursa dan jaringan iklan tambahan (cakupan lebih luas, gaya Brave).
    "2mdn.net", "indexww.com", "contextweb.com", "lijit.com", "sonobi.com", "spotxchange.com",
    "spotx.tv", "adsafeprotected.com", "adsymptotic.com", "agkn.com", "rlcdn.com", "crwdcntrl.net",
    "everesttech.net", "gumgum.com", "districtm.io", "sharethrough.com", "yieldlab.net",
    "improvedigital.com", "onetag.com", "richaudience.com", "adyoulike.com", "connatix.com",
    "vidazoo.com", "aniview.com", "primis.tech", "smaato.net", "inmobi.com", "applovin.com",
    "vungle.com", "chartboost.com", "mopub.com", "tapad.com", "liadm.com", "id5-sync.com",
    "pubnative.net", "adkernel.com", "smartclip.net", "adtelligent.com", "yieldmo.com",
    // Pelacak / analitik tambahan.
    "clarity.ms", "mc.yandex.ru", "matomo.cloud", "stats.wp.com", "quantcast.com",
    "cxense.com", "permutive.com", "tynt.com", "parsely.com", "nr-data.net", "bugsnag.com",
    // Popunder / iklan agresif.
    "juicyads.com", "trafficjunky.com", "hilltopads.net", "clickadu.com", "a-mo.net",
    "admaven.com", "mgid.net", "revcontent.net",
];

/// Berkas logo situs yang disimpan (favicon), supaya bookmark tetap berlogo setelah dibuka ulang.
pub fn icon_file(dir: &Path, host: &str) -> PathBuf {
    let folder = dir.join("ikon");
    let _ = std::fs::create_dir_all(&folder);
    let safe: String = host.chars().map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' { c } else { '_' }).collect();
    folder.join(format!("{safe}.png"))
}

pub fn is_blocked(url: &str) -> bool {
    let host = host_of(url).to_ascii_lowercase();
    BLOCKED.iter().any(|d| host == *d || host.strip_suffix(d).is_some_and(|p| p.ends_with('.')))
}

/// Satu baris di daftar bookmark. Angkanya nomor bookmark; untuk folder, bookmark pertama di dalamnya.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Entry {
    Up,
    Folder(usize, usize),
    Mark(usize),
}

/// Isi folder `dir`, atau tingkat teratas bila kosong: folder muncul di tempat bookmark pertamanya.
pub fn entries(marks: &[Bookmark], dir: &str) -> Vec<Entry> {
    let mut out = Vec::new();
    if !dir.is_empty() {
        out.push(Entry::Up);
        out.extend((0..marks.len()).filter(|i| marks[*i].folder == dir).map(Entry::Mark));
        return out;
    }
    let mut at: std::collections::HashMap<&str, usize> = Default::default();
    for (i, m) in marks.iter().enumerate() {
        if m.folder.is_empty() {
            out.push(Entry::Mark(i));
        } else if let Some(Entry::Folder(_, n)) = at.get(m.folder.as_str()).and_then(|k| out.get_mut(*k)) {
            *n += 1;
        } else {
            at.insert(&m.folder, out.len());
            out.push(Entry::Folder(i, 1));
        }
    }
    out
}

/// Pindahkan bookmark ke akhir folder `to`, tanpa menggeser letak foldernya. Kosong: keluar dari folder.
pub fn move_mark(marks: &mut Vec<Bookmark>, i: usize, to: String) {
    let mut m = marks.remove(i);
    let near = if to.is_empty() { &m.folder } else { &to };
    let at = marks.iter().rposition(|b| b.folder == *near).map_or(i, |k| k + 1);
    m.folder = to;
    marks.insert(at, m);
}

/// Cari saran untuk kotak alamat: bookmark dulu, lalu riwayat terbaru.
pub fn suggest(q: &str, marks: &[Bookmark], history: &[Visit], max: usize) -> Vec<Bookmark> {
    let q = q.trim().to_lowercase();
    let mut out: Vec<Bookmark> = Vec::new();
    if q.is_empty() {
        return out;
    }
    let all = marks
        .iter()
        .map(|b| (&b.url, &b.title))
        .chain(history.iter().rev().map(|v| (&v.url, &v.title)));
    for (url, title) in all {
        if (url.to_lowercase().contains(&q) || title.to_lowercase().contains(&q))
            && !out.iter().any(|o| o.url == *url)
        {
            out.push(Bookmark { url: url.clone(), title: title.clone(), ..Default::default() });
            if out.len() == max {
                break;
            }
        }
    }
    out
}

/// Rapikan alamat server DoH. "1.1.1.1" atau nama server saja dilengkapi menjadi alamat penuh.
pub fn doh_url(t: &str) -> Option<String> {
    let t = t.trim().trim_end_matches('/');
    let rest = t.strip_prefix("https://").unwrap_or(t);
    let (host, path) = rest.split_once('/').map_or((rest, "dns-query"), |(h, p)| (h, p));
    let good = host.contains('.')
        && host.chars().all(|c| c.is_ascii_alphanumeric() || ".-:".contains(c))
        && path.chars().all(|c| c.is_ascii_graphic());
    good.then(|| format!("https://{host}/{path}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn situs_anti_tidur() {
        let s = |t: &str| site_of(t).unwrap_or_default();
        assert_eq!((s(" https://WWW.Spotify.com/x?y "), s("*.discord.com"), s("web.whatsapp.com:443/a")), ("spotify.com".into(), "discord.com".into(), "web.whatsapp.com".into()));
        assert_eq!((s(""), s("musik saya"), s("spotify"), s("localhost:80")), ("".into(), "".into(), "".into(), "localhost".into()));
        let l = ["spotify.com".to_string()];
        assert!(on_site(&l, "https://open.spotify.com/a") && on_site(&l, "https://www.spotify.com") && on_site(&l, "https://spotify.com/"));
        assert!(!on_site(&l, "https://notspotify.com/") && !on_site(&l, "https://spotify.com.evil.net/") && !on_site(&[], "https://spotify.com"));
    }

    #[test]
    fn folder_bookmark() {
        let b = |u: &str, f: &str| Bookmark { url: u.into(), title: u.into(), folder: f.into(), ..Default::default() };
        let m = [b("1", ""), b("2", "A"), b("3", "B"), b("4", "A"), b("5", "")];
        assert_eq!(entries(&m, ""), [Entry::Mark(0), Entry::Folder(1, 2), Entry::Folder(2, 1), Entry::Mark(4)]);
        assert_eq!(entries(&m, "A"), [Entry::Up, Entry::Mark(1), Entry::Mark(3)]);
        let mut l = m.to_vec();
        move_mark(&mut l, 0, "B".into());
        assert_eq!(l.iter().map(|b| b.url.as_str()).collect::<String>(), "23145");
        assert_eq!(entries(&l, ""), [Entry::Folder(0, 2), Entry::Folder(1, 2), Entry::Mark(4)]);
        move_mark(&mut l, 0, String::new());
        assert_eq!(l.iter().map(|b| b.url.as_str()).collect::<String>(), "31425");
        // Berkas dari versi lama tanpa folder tetap terbaca, dan yang tanpa folder ditulis seperti dulu.
        let old: Bookmark = serde_json::from_str(r#"{"url":"u","title":"t"}"#).unwrap();
        assert!(old.folder.is_empty() && !serde_json::to_string(&old).unwrap().contains("folder"));
    }

    #[test]
    fn alamat_dns() {
        assert_eq!(doh_url(" 1.1.1.1 ").as_deref(), Some("https://1.1.1.1/dns-query"));
        assert_eq!(doh_url("https://dns.nextdns.io/abc12").as_deref(), Some("https://dns.nextdns.io/abc12"));
        assert_eq!(doh_url("http://dns.google/dns-query"), None);
        assert_eq!(doh_url("https://"), None);
        assert_eq!(doh_url("bukan alamat"), None);
    }

    #[test]
    fn alamat_dan_pencarian() {
        assert_eq!(resolve("youtube.com", 0), "https://youtube.com");
        assert_eq!(resolve(" https://a.b/c ", 0), "https://a.b/c");
        assert_eq!(resolve("localhost:3000/x", 0), "http://localhost:3000/x");
        assert_eq!(resolve("192.168.1.1", 0), "http://192.168.1.1");
        assert_eq!(resolve("tokopedia.com/cari?q=a", 0), "https://tokopedia.com/cari?q=a");
        assert_eq!(resolve("C:\\a b\\x.html", 0), "file:///C:/a%20b/x.html");
        assert_eq!(resolve("harga beras", 0), "https://www.google.com/search?q=harga+beras");
        assert_eq!(resolve("1+1=2 & é", 1), "https://duckduckgo.com/?q=1%2B1%3D2+%26+%C3%A9");
        assert!(resolve("javascript:alert(1)", 0).starts_with("https://www.google.com/search"));
        assert!(resolve("3.14", 0).starts_with("https://www.google.com/search"));
        assert!(resolve("node.js:abc", 0).starts_with("https://www.google.com/search"));
        assert!(resolve("x", 99).starts_with("https://www.google.com/"));
    }

    #[test]
    fn blokir_hanya_domain_yang_tepat() {
        assert!(is_blocked("https://ad.doubleclick.net/x"));
        assert!(is_blocked("https://doubleclick.net"));
        assert!(!is_blocked("https://notdoubleclick.net/"));
        assert!(!is_blocked("https://example.com/?u=https://ad.doubleclick.net/"));
        assert!(!is_blocked("https://www.youtube.com/watch?v=1"));
        assert!(!is_blocked("https://doubleclick.net@example.com/"));
    }

    #[test]
    fn saran_tanpa_duplikat() {
        let m = vec![Bookmark { url: "https://y.com/".into(), title: "YouTube".into(), ..Default::default() }];
        let h = vec![
            Visit { url: "https://y.com/".into(), title: "YouTube".into(), time: 1 },
            Visit { url: "https://z.com/you".into(), title: "Z".into(), time: 2 },
        ];
        assert_eq!(suggest("YOU", &m, &h, 7).len(), 2);
        assert_eq!(suggest("you", &m, &h, 1).len(), 1);
        assert!(suggest("  ", &m, &h, 7).is_empty());
    }

    #[test]
    fn simpan_muat_dan_berkas_rusak() {
        let d = std::env::temp_dir().join(format!("madify-uji-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let s = Settings { engine: 2, ..Default::default() };
        assert!(save(&d, "a.json", &s) && save(&d, "a.json", &s));
        assert_eq!(load::<Settings>(&d, "a.json").unwrap().engine, 2);
        std::fs::write(d.join("a.json"), b"{rusak").unwrap();
        assert!(load::<Settings>(&d, "a.json").is_none());
        assert!(d.join("a.json.rusak").exists());
        std::fs::remove_dir_all(&d).unwrap();
    }
}
