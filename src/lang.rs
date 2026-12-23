//! Terjemahan antarmuka. Kunci di kode memakai bahasa Indonesia; kamusnya `assets/lang.txt`.
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;

/// Nama bahasa dan kode regionalnya. Urutan ini yang disimpan di pengaturan; 0 = bawaan.
pub const LANGS: [(&str, &str); 6] = [
    ("English", "en-US"),
    ("Indonesia", "id-ID"),
    ("Español", "es-ES"),
    ("中文", "zh-CN"),
    ("العربية", "ar-AE"),
    ("Tiếng Việt", "vi-VN"),
];

static LANG: AtomicUsize = AtomicUsize::new(0);

pub fn set(i: usize) {
    LANG.store(i.min(LANGS.len() - 1), Ordering::Relaxed);
}

pub fn code() -> &'static str {
    LANGS[LANG.load(Ordering::Relaxed)].1
}

/// Bahasa yang teksnya ditulis dari kanan ke kiri. Tata letaknya tetap sama dengan bahasa lain.
pub fn rtl() -> bool {
    code().starts_with("ar")
}

fn table() -> &'static HashMap<&'static str, [&'static str; 6]> {
    static T: OnceLock<HashMap<&'static str, [&'static str; 6]>> = OnceLock::new();
    T.get_or_init(|| {
        include_str!("../assets/lang.txt")
            .lines()
            .filter(|l| !l.starts_with('#'))
            .filter_map(|l| {
                let mut p = l.split('|');
                let (id, en, es, zh, ar, vi) = (p.next()?, p.next()?, p.next()?, p.next()?, p.next()?, p.next()?);
                Some((id, [en, id, es, zh, ar, vi]))
            })
            .collect()
    })
}

/// Terjemahkan teks tetap. Teks yang tidak ada di kamus dikembalikan apa adanya.
pub fn tr(s: &str) -> &str {
    table().get(s).map_or(s, |t| t[LANG.load(Ordering::Relaxed)])
}

/// Terjemahkan lalu isi setiap `{}` secara berurutan.
pub fn trf(s: &str, args: &[&dyn std::fmt::Display]) -> String {
    let mut out = String::new();
    let mut parts = tr(s).split("{}");
    out.push_str(parts.next().unwrap_or(""));
    for (i, p) in parts.enumerate() {
        if let Some(a) = args.get(i) {
            out.push_str(&a.to_string());
        }
        out.push_str(p);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kamus_lengkap() {
        for (n, l) in include_str!("../assets/lang.txt").lines().enumerate().filter(|(_, l)| !l.starts_with('#')) {
            let p: Vec<&str> = l.split('|').collect();
            assert_eq!(p.len(), LANGS.len(), "baris {}: {l}", n + 1);
            let holes = p[0].matches("{}").count();
            assert!(p.iter().all(|t| !t.is_empty() && t.matches("{}").count() == holes), "baris {}: {l}", n + 1);
        }
    }

    /// Setiap teks yang dilewatkan ke tr/trf di kode harus ada di kamus.
    #[test]
    fn semua_kunci_ada() {
        for src in [include_str!("app.rs"), include_str!("ui.rs"), include_str!("dl.rs"), include_str!("intro.rs"), include_str!("../setup/src/main.rs")] {
            for part in src.split("tr(\"").skip(1).chain(src.split("trf(\"").skip(1)) {
                let key = part.split('"').next().unwrap_or("").replace("\\u{", "");
                assert!(table().contains_key(key.as_str()), "belum diterjemahkan: {key}");
            }
        }
        assert_eq!(trf("{} mnt {} dtk", &[&1, &2]), "1 min 2 s");
        assert_eq!(tr("https://contoh.id"), "https://contoh.id");
    }

    #[test]
    fn vietnamese_table_entries() {
        assert_eq!(LANGS[5], ("Tiếng Việt", "vi-VN"));
        assert_eq!(table()["Pengaturan"][5], "Cài đặt");
        assert_eq!(table()["AMOLED"][5], "AMOLED");
        assert_eq!(table()["Unduhan"][5], "Tải xuống");
        assert_eq!(table()["Muat dari folder"][5], "Tải từ thư mục");
    }
}
