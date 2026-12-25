//! Hubungan dengan Windows dan browser lain: browser default, dan bookmark yang bisa diimpor.
use crate::store::{entries, Bookmark, Entry, Visit, HISTORY_MAX};
use std::path::{Path, PathBuf};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER};
use windows::Win32::System::Registry::{RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

const PROG: &str = "MadifyHTML";
const CLIENT: &str = "Software\\Clients\\StartMenuInternet\\Madify";

/// Madify sudah menjadi browser default untuk alamat https.
pub fn is_default() -> bool {
    unsafe {
        let Ok(r) = CoCreateInstance::<_, IApplicationAssociationRegistration>(&ApplicationAssociationRegistration, None, CLSCTX_INPROC_SERVER) else {
            return false;
        };
        let Ok(p) = r.QueryCurrentDefault(w!("https"), AT_URLPROTOCOL, AL_EFFECTIVE) else { return false };
        let id = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as _));
        id == PROG
    }
}

/// Daftarkan Madify sebagai browser, khusus pengguna ini. Uninstaller menghapus kunci yang sama.
fn register(exe: &Path) -> windows::core::Result<()> {
    let exe = exe.display();
    let (icon, open) = (format!("\"{exe}\",0"), format!("\"{exe}\" \"%1\""));
    let prog = format!("Software\\Classes\\{PROG}");
    let caps = format!("{CLIENT}\\Capabilities");
    let mut all: Vec<(String, &str, String)> = vec![
        (prog.clone(), "", "Madify Document".into()),
        (format!("{prog}\\DefaultIcon"), "", icon.clone()),
        (format!("{prog}\\shell\\open\\command"), "", open),
        (format!("{prog}\\Application"), "ApplicationName", "Madify".into()),
        (format!("{prog}\\Application"), "ApplicationIcon", icon.clone()),
        (CLIENT.into(), "", "Madify".into()),
        (format!("{CLIENT}\\DefaultIcon"), "", icon.clone()),
        (format!("{CLIENT}\\shell\\open\\command"), "", format!("\"{exe}\"")),
        (caps.clone(), "ApplicationName", "Madify".into()),
        (caps.clone(), "ApplicationDescription", "Lightweight web browser written in Rust".into()),
        (caps.clone(), "ApplicationIcon", icon),
        (format!("{caps}\\StartMenu"), "StartMenuInternet", "Madify".into()),
        ("Software\\RegisteredApplications".into(), "Madify", caps.clone()),
    ];
    all.extend(["http", "https"].map(|p| (format!("{caps}\\URLAssociations"), p, PROG.into())));
    all.extend([".htm", ".html", ".xhtml"].map(|p| (format!("{caps}\\FileAssociations"), p, PROG.into())));
    for (key, name, value) in all {
        let v: Vec<u16> = value.encode_utf16().chain([0]).collect();
        unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(key), &HSTRING::from(name), REG_SZ.0, Some(v.as_ptr() as _), v.len() as u32 * 2) }.ok()?;
    }
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
    Ok(())
}

/// Windows hanya mengizinkan pengguna sendiri yang memilih, jadi halaman pengaturannya dibuka.
pub fn ask_default() -> windows::core::Result<()> {
    register(&std::env::current_exe()?)?;
    unsafe { ShellExecuteW(None, w!("open"), w!("ms-settings:defaultapps?registeredAppUser=Madify"), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
    Ok(())
}

/// Berkas bookmark dari browser Chromium di komputer ini: nama browser dan profilnya.
pub fn sources() -> Vec<(String, PathBuf)> {
    let env = |n: &str| PathBuf::from(std::env::var_os(n).unwrap_or_default());
    let (local, roam) = (env("LOCALAPPDATA"), env("APPDATA"));
    let mut out = vec![];
    for (name, root) in [
        ("Chrome", local.join("Google\\Chrome\\User Data")),
        ("Edge", local.join("Microsoft\\Edge\\User Data")),
        ("Brave", local.join("BraveSoftware\\Brave-Browser\\User Data")),
        ("Vivaldi", local.join("Vivaldi\\User Data")),
        ("Chromium", local.join("Chromium\\User Data")),
        ("Opera", roam.join("Opera Software\\Opera Stable")),
    ] {
        let mut dirs: Vec<PathBuf> = std::fs::read_dir(&root).into_iter().flatten().flatten().map(|e| e.path()).collect();
        dirs.push(root);
        dirs.sort();
        let found: Vec<PathBuf> = dirs.into_iter().map(|d| d.join("Bookmarks")).filter(|f| f.is_file() || f.with_file_name("History").is_file()).collect();
        // Nama dan akun Google tiap profil, seperti yang tampil di browsernya sendiri.
        let state: serde_json::Value = found.first().and_then(|f| std::fs::read(f.parent()?.parent()?.join("Local State")).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        for f in &found {
            let profile = f.parent().and_then(|p| p.file_name()).unwrap_or_default().to_string_lossy();
            let info = &state["profile"]["info_cache"][profile.as_ref()];
            let who = [&info["user_name"], &info["name"]].into_iter().filter_map(|v| v.as_str()).find(|v| !v.is_empty()).unwrap_or(&profile);
            out.push((if found.len() > 1 || info["user_name"].as_str().is_some_and(|u| !u.is_empty()) { format!("{name} ({who})") } else { name.into() }, f.clone()));
        }
    }
    out
}

/// Riwayat browser Chromium: alamat unik dengan kunjungan terakhirnya, paling banyak `HISTORY_MAX`.
/// Basis datanya dikunci selama browsernya terbuka, jadi yang dibaca salinannya di `tmp`.
/// SQLite-nya bawaan Windows, supaya Madify tidak perlu membawa pustaka sendiri.
pub fn history(file: &Path, tmp: &Path) -> Vec<Visit> {
    if std::fs::copy(file, tmp).is_err() {
        return vec![];
    }
    let out = unsafe { sql_history(tmp) }.unwrap_or_default();
    let _ = std::fs::remove_file(tmp);
    out
}

unsafe fn sql_history(file: &Path) -> Option<Vec<Visit>> {
    use std::ffi::{c_char, c_int, c_void, CString};
    use windows::core::s;
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
    type Db = *mut c_void;
    let lib = LoadLibraryExW(w!("winsqlite3.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
    macro_rules! get {
        ($n:literal, $t:ty) => {
            std::mem::transmute::<unsafe extern "system" fn() -> isize, $t>(GetProcAddress(lib, s!($n))?)
        };
    }
    let open = get!("sqlite3_open_v2", unsafe extern "system" fn(*const c_char, *mut Db, c_int, *const c_char) -> c_int);
    let close = get!("sqlite3_close", unsafe extern "system" fn(Db) -> c_int);
    let prepare = get!("sqlite3_prepare_v2", unsafe extern "system" fn(Db, *const c_char, c_int, *mut Db, *mut *const c_char) -> c_int);
    let step = get!("sqlite3_step", unsafe extern "system" fn(Db) -> c_int);
    let done = get!("sqlite3_finalize", unsafe extern "system" fn(Db) -> c_int);
    let text = get!("sqlite3_column_text", unsafe extern "system" fn(Db, c_int) -> *const u8);
    let size = get!("sqlite3_column_bytes", unsafe extern "system" fn(Db, c_int) -> c_int);
    let int = get!("sqlite3_column_int64", unsafe extern "system" fn(Db, c_int) -> i64);

    let path = CString::new(file.to_str()?).ok()?;
    let sql = CString::new(format!(
        "SELECT url, title, last_visit_time FROM urls WHERE hidden = 0 AND last_visit_time > 0 ORDER BY last_visit_time DESC LIMIT {HISTORY_MAX}"
    ))
    .ok()?;
    let (mut db, mut q) = (std::ptr::null_mut(), std::ptr::null_mut());
    let mut out = vec![];
    if open(path.as_ptr(), &mut db, 1 /* hanya baca */, std::ptr::null()) == 0 && prepare(db, sql.as_ptr(), -1, &mut q, std::ptr::null_mut()) == 0 {
        let col = |i| {
            let p = text(q, i);
            if p.is_null() { String::new() } else { String::from_utf8_lossy(std::slice::from_raw_parts(p, size(q, i).max(0) as usize)).into_owned() }
        };
        while step(q) == 100 {
            let url = col(0);
            // Chromium menghitung mikrodetik sejak 1601.
            let time = (int(q, 2) / 1_000_000 - 11_644_473_600).max(0) as u64;
            if url.starts_with("http://") || url.starts_with("https://") {
                let title = Some(col(1)).filter(|t| !t.is_empty()).unwrap_or_else(|| crate::store::host_of(&url).to_string());
                out.push(Visit { url, title, time });
            }
        }
        done(q);
    }
    close(db);
    Some(out)
}

fn unescape(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let hit = rest.find(';').filter(|n| *n <= 10).and_then(|end| {
            let c = match &rest[1..end] {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "quot" => '"',
                "apos" => '\'',
                "nbsp" => ' ',
                n => {
                    let n = n.strip_prefix('#')?;
                    let hex = n.strip_prefix(['x', 'X']);
                    char::from_u32(hex.map_or_else(|| n.parse().ok(), |h| u32::from_str_radix(h, 16).ok())?)?
                }
            };
            Some((c, end + 1))
        });
        let (c, n) = hit.unwrap_or(('&', 1));
        out.push(c);
        rest = &rest[n..];
    }
    out + rest
}

/// Berkas bookmark HTML (format Netscape) yang diekspor semua browser besar.
fn read_html(raw: &[u8]) -> Option<Vec<Bookmark>> {
    let text = String::from_utf8_lossy(raw);
    let low = text.to_ascii_lowercase(); // panjangnya sama, jadi posisinya berlaku untuk keduanya
    if !low.contains("netscape-bookmark") && !low.contains("<dt>") {
        return None;
    }
    let mut out = vec![];
    let mut at = 0;
    // Folder yang sedang terbuka; `next` adalah judul yang isinya baru akan dimulai.
    let (mut path, mut next): (Vec<String>, String) = Default::default();
    while let Some(n) = low[at..].find('<') {
        let tag = at + n;
        let t = &low[tag..];
        if t.starts_with("<h3") {
            let Some(open) = t.find('>').map(|n| tag + n) else { break };
            let end = low[open..].find("</h3").map_or(low.len(), |n| open + n);
            at = end.max(open + 1);
            // Bar bookmark browser asal adalah tingkat teratas, bukan folder.
            let bar = low[tag..open].contains("personal_toolbar_folder") || low[tag..open].contains("unfiled_bookmarks_folder");
            next = if bar { String::new() } else { unescape(text[open + 1..end].split('<').next().unwrap_or("").trim()) };
            continue;
        } else if t.starts_with("<dl") {
            path.push(std::mem::take(&mut next));
        } else if t.starts_with("</dl") {
            path.pop();
        }
        if !t.starts_with("<a ") {
            at = tag + 1;
            continue;
        }
        let Some(open) = low[tag..].find('>').map(|n| tag + n) else { break };
        let end = low[open..].find("</a>").map_or(low.len(), |n| open + n);
        at = open + 1;
        let Some(h) = low[tag..open].find("href=").map(|n| tag + n + 5) else { continue };
        let val = &text[h..open];
        let url = match val.chars().next() {
            Some(q @ ('"' | '\'')) => val[1..].split(q).next(),
            _ => val.split_ascii_whitespace().next(),
        };
        let url = unescape(url.unwrap_or("").trim());
        if !url.starts_with("http://") && !url.starts_with("https://") {
            continue;
        }
        let title = unescape(text[open + 1..end].split('<').next().unwrap_or("").trim());
        let title = if title.is_empty() { crate::store::host_of(&url).to_string() } else { title };
        out.push(Bookmark { id: 0, url, title, folder: join(&path) });
    }
    Some(out)
}

/// Folder bertingkat menjadi satu nama, karena folder Madify hanya satu tingkat.
fn join(path: &[String]) -> String {
    path.iter().map(|p| p.trim()).filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" / ")
}

/// Bookmark dalam format HTML yang bisa diimpor browser lain.
pub fn to_html(marks: &[Bookmark]) -> String {
    let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;");
    let mut out = String::from(
        "<!DOCTYPE NETSCAPE-Bookmark-file-1>\r\n<META HTTP-EQUIV=\"Content-Type\" CONTENT=\"text/html; charset=UTF-8\">\r\n\
         <TITLE>Bookmarks</TITLE>\r\n<H1>Bookmarks</H1>\r\n<DL><p>\r\n",
    );
    let line = |i: usize| format!("    <DT><A HREF=\"{}\">{}</A>\r\n", esc(&marks[i].url), esc(&marks[i].title));
    for e in entries(marks, "") {
        match e {
            Entry::Mark(i) => out.push_str(&line(i)),
            Entry::Folder(i, _) => {
                out.push_str(&format!("    <DT><H3>{}</H3>\r\n    <DL><p>\r\n", esc(&marks[i].folder)));
                (i..marks.len()).filter(|k| marks[*k].folder == marks[i].folder).for_each(|k| out.push_str(&line(k)));
                out.push_str("    </DL><p>\r\n");
            }
            Entry::Up => {}
        }
    }
    out + "</DL><p>\r\n"
}

/// Isi berkas bookmark, baik milik Chromium (JSON) maupun hasil ekspor (HTML).
pub fn read(raw: &[u8]) -> Option<Vec<Bookmark>> {
    read_json(raw).or_else(|| read_html(raw))
}

/// Isi berkas bookmark, bar bookmark lebih dulu.
fn read_json(raw: &[u8]) -> Option<Vec<Bookmark>> {
    fn walk(v: &serde_json::Value, out: &mut Vec<Bookmark>, path: &mut Vec<String>) {
        let text = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or_default();
        let url = text("url");
        if url.starts_with("http://") || url.starts_with("https://") {
            let title = if text("name").is_empty() { crate::store::host_of(url) } else { text("name") };
            out.push(Bookmark { id: 0, url: url.into(), title: title.into(), folder: join(path) });
        }
        for c in v.get("children").and_then(|c| c.as_array()).into_iter().flatten() {
            if path.len() >= 64 {
                break;
            }
            let name = c.get("name").and_then(|n| n.as_str()).filter(|_| c.get("children").is_some());
            path.push(name.unwrap_or_default().into());
            walk(c, out, path);
            path.pop();
        }
    }
    let v: serde_json::Value = serde_json::from_slice(raw).ok()?;
    let roots = v.get("roots")?;
    let mut out = vec![];
    for k in ["bookmark_bar", "other", "synced"] {
        if let Some(r) = roots.get(k) {
            walk(r, &mut out, &mut vec![]);
        }
    }
    Some(out)
}

/// Sudah berapa lama pengguna tidak menyentuh tetikus atau papan ketik.
pub fn idle_ms() -> u32 {
    use windows::Win32::{System::SystemInformation::GetTickCount, UI::Input::KeyboardAndMouse::*};
    let mut l = LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
    unsafe { if GetLastInputInfo(&mut l).as_bool() { GetTickCount().wrapping_sub(l.dwTime) } else { u32::MAX } }
}

#[cfg(test)]
mod tests {
    #[test]
    fn berkas_html() {
        let raw = "<!DOCTYPE NETSCAPE-Bookmark-file-1><DL><p><DT><H3>Folder</H3><DL><p>\n<DT><A HREF=\"https://a.com/?x=1&amp;y=2\" ADD_DATE=\"1\" ICON=\"data:image/png;base64,AA\">A &lt;b&gt; &#39;é&#39; &x</A>\n<DT><a href='http://b.com/'></a><DT><A HREF=\"javascript:alert(1)\">js</A><DT><A HREF=\"place:x\">p</A>";
        let l = super::read(raw.as_bytes()).unwrap();
        let v: Vec<_> = l.iter().map(|b| (b.url.as_str(), b.title.as_str())).collect();
        assert_eq!(v, [("https://a.com/?x=1&y=2", "A <b> 'é' &x"), ("http://b.com/", "b.com")]);
        assert_eq!(l.iter().map(|b| b.folder.as_str()).collect::<Vec<_>>(), ["Folder", "Folder"]);
        let deep = "<DL><p><DT><H3 PERSONAL_TOOLBAR_FOLDER=\"true\">Bar</H3><DL><p><DT><A HREF=\"http://a\">a</A><DT><H3>K &amp; L</H3><DL><p><DT><H3>M</H3>\n<DL><p><DT><A HREF=\"http://b\">b</A></DL><p><DT><A HREF=\"http://c\">c</A></DL><p><DT><A HREF=\"http://d\">d</A></DL></DL>";
        let d = super::read(deep.as_bytes()).unwrap();
        let f: Vec<_> = d.iter().map(|b| (b.title.as_str(), b.folder.as_str())).collect();
        assert_eq!(f, [("a", ""), ("b", "K & L / M"), ("c", "K & L"), ("d", "")]);
        let r = super::read(super::to_html(&d).as_bytes()).unwrap();
        assert_eq!(r.iter().map(|b| (b.title.as_str(), b.folder.as_str())).collect::<Vec<_>>(), f);
        // Hasil ekspor terbaca kembali persis sama.
        let again = super::read(super::to_html(&l).as_bytes()).unwrap();
        assert_eq!(again.iter().map(|b| (b.url.as_str(), b.title.as_str())).collect::<Vec<_>>(), v);
        assert!(super::read(b"bukan bookmark").is_none());
        assert!(super::read(b"<dt><a href=\"http://x").unwrap().is_empty());
    }

    #[test]
    fn bookmark_chrome() {
        let raw = br#"{"roots":{"other":{"children":[{"name":"C","url":"https://c.id/"}]},
            "bookmark_bar":{"children":[{"name":"A","url":"https://a.id/"},{"name":"F","children":[{"name":"","url":"http://b.id/x"},
            {"name":"js","url":"javascript:alert(1)"}]}]}}}"#;
        let b = super::read(raw).unwrap();
        assert_eq!(b.iter().map(|b| b.title.as_str()).collect::<Vec<_>>(), ["A", "b.id", "C"]);
        assert_eq!(b.iter().map(|b| b.folder.as_str()).collect::<Vec<_>>(), ["", "F", ""]);
        assert!(super::read(b"{}").is_none() && super::read(b"rusak").is_none());
    }
}
