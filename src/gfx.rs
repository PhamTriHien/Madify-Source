//! Pembungkus tipis GDI/GDI+ untuk menggambar antarmuka tanpa HTML.
use crate::lang::rtl;
use std::cell::Cell;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use windows::core::{w, HSTRING};
use windows::Win32::Foundation::{COLORREF, RECT, RPC_E_CHANGED_MODE, S_FALSE, S_OK};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Graphics::GdiPlus::*;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICBitmapSource, IWICImagingFactory,
    WICBitmapInterpolationModeFant, WICConvertBitmapSource, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, IStream, CLSCTX_INPROC_SERVER,
    COINIT_MULTITHREADED,
};
use windows::Win32::UI::Shell::SHCreateMemStream;

const MAX_WEB_IMG_DIM: u32 = 2048;
const MAX_DECODE_PIXELS: u64 = 16_777_216;
const MAX_SOURCE_PIXELS: u64 = 268_435_456;
const PIXEL_FORMAT_32BPP_PARGB: i32 =
    11 | (32 << 8) | PixelFormatAlpha as i32 | PixelFormatPAlpha as i32 | PixelFormatGDI as i32;

struct ComGuard(bool);

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

#[allow(dead_code)]
pub struct DecodedWebImage {
    pub w: u32,
    pub h: u32,
    pub pbgra: Vec<u8>,
}

pub fn rect(x: i32, y: i32, w: i32, h: i32) -> RECT {
    RECT { left: x, top: y, right: x + w, bottom: y + h }
}

pub fn hit(r: &RECT, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

/// 0xRRGGBB menjadi COLORREF (0xBBGGRR).
pub fn cr(rgb: u32) -> COLORREF {
    COLORREF((rgb & 0xff) << 16 | rgb & 0xff00 | rgb >> 16 & 0xff)
}

pub fn startup() {
    let mut token = 0usize;
    let input = GdiplusStartupInput { GdiplusVersion: 1, ..Default::default() };
    unsafe { GdiplusStartup(&mut token, &input, null_mut()) };
}

#[allow(dead_code)]
pub struct PbgraImage {
    pub id: u64,
    pub w: u32,
    pub h: u32,
    pub pixels: Vec<u8>,
}

static NEXT_IMAGE_ID: AtomicU64 = AtomicU64::new(1);

fn next_image_id() -> u64 {
    NEXT_IMAGE_ID.fetch_add(1, Ordering::Relaxed)
}

fn validate_pbgra_len(w: u32, h: u32, len: usize) -> bool {
    if w == 0 || h == 0 {
        return false;
    }
    let Some(pixels) = u64::from(w).checked_mul(u64::from(h)) else {
        return false;
    };
    if pixels > MAX_DECODE_PIXELS {
        return false;
    }
    let Some(expected_len) = pixels.checked_mul(4).and_then(|b| usize::try_from(b).ok()) else {
        return false;
    };
    len == expected_len
}

/// `black`: gambarnya nyaris hitam, jadi hilang di latar gelap.
pub struct Image {
    #[allow(dead_code)]
    id: u64,
    gp: Cell<*mut GpBitmap>,
    pbgra: OnceLock<Option<Arc<PbgraImage>>>,
    black: bool,
}

impl Image {
    pub fn from_stream(s: &IStream) -> Option<Self> {
        let mut b = null_mut();
        unsafe { GdipCreateBitmapFromStream(s, &mut b) };
        (!b.is_null()).then(|| Self {
            id: next_image_id(),
            gp: Cell::new(b),
            pbgra: OnceLock::new(),
            black: black(b),
        })
    }
    /// Tidak seperti `from_file`, berkas asalnya tidak terkunci selama gambarnya dipakai.
    pub fn from_bytes(raw: &[u8]) -> Option<Self> {
        Self::from_stream(&unsafe { SHCreateMemStream(Some(raw)) }?)
    }
    pub fn from_pbgra_owned(w: u32, h: u32, pbgra: Vec<u8>) -> Option<Self> {
        if !validate_pbgra_len(w, h, pbgra.len()) {
            return None;
        }
        let is_black = black_from_pbgra(w, h, &pbgra);
        let id = next_image_id();
        let cell = OnceLock::new();
        let _ = cell.set(Some(Arc::new(PbgraImage { id, w, h, pixels: pbgra })));
        Some(Self {
            id,
            gp: Cell::new(null_mut()),
            pbgra: cell,
            black: is_black,
        })
    }
    #[cfg(test)]
    pub fn from_pbgra(w: u32, h: u32, pbgra: &[u8]) -> Option<Self> {
        if !validate_pbgra_len(w, h, pbgra.len()) {
            return None;
        }
        Self::from_pbgra_owned(w, h, pbgra.to_vec())
    }
    fn gp_bitmap(&self) -> *mut GpBitmap {
        let existing = self.gp.get();
        if !existing.is_null() {
            return existing;
        }
        let Some(p) = self.pbgra.get().and_then(|o| o.as_ref()) else {
            return null_mut();
        };
        let bmp = create_gp_bitmap_from_pbgra(p.w, p.h, &p.pixels);
        if !bmp.is_null() {
            self.gp.set(bmp);
        }
        bmp
    }
    #[allow(dead_code)]
    pub fn id(&self) -> u64 {
        self.id
    }
    #[allow(dead_code)]
    pub fn pbgra_data(&self) -> Option<Arc<PbgraImage>> {
        self.pbgra
            .get_or_init(|| {
                let raw = self.gp.get();
                let extracted = extract_pbgra_from_gp(self.id, raw);
                if extracted.is_some() && !raw.is_null() {
                    self.gp.set(null_mut());
                    unsafe { GdipDisposeImage(raw as _) };
                }
                extracted
            })
            .clone()
    }
    #[allow(dead_code)]
    pub fn from_web_bytes(raw: &[u8], content_type: &str) -> Option<Self> {
        if is_svg_payload(raw, content_type) {
            return from_svg_scaled(raw, 1.0);
        }
        Self::from_bytes(raw).or_else(|| {
            let (w, h, pbgra) = decode_wic_bgra(raw, MAX_WEB_IMG_DIM)?;
            Self::from_pbgra_owned(w, h, pbgra)
        })
    }
    pub fn is_black(&self) -> bool {
        self.black
    }
    pub fn from_file(path: &std::path::Path) -> Option<Self> {
        let mut b = null_mut();
        unsafe { GdipCreateBitmapFromFile(&HSTRING::from(path), &mut b) };
        (!b.is_null()).then(|| Self {
            id: next_image_id(),
            gp: Cell::new(b),
            pbgra: OnceLock::new(),
            black: false,
        })
    }
    pub fn size(&self) -> (i32, i32) {
        if let Some(p) = self.pbgra.get().and_then(|o| o.as_ref()) {
            return (p.w.max(1) as i32, p.h.max(1) as i32);
        }
        let bmp = self.gp.get();
        if bmp.is_null() {
            return (1, 1);
        }
        let (mut w, mut h) = (0, 0);
        unsafe {
            GdipGetImageWidth(bmp as _, &mut w);
            GdipGetImageHeight(bmp as _, &mut h);
        }
        (w.max(1) as i32, h.max(1) as i32)
    }
}

fn create_gp_bitmap_from_pbgra(w: u32, h: u32, pbgra: &[u8]) -> *mut GpBitmap {
    if !validate_pbgra_len(w, h, pbgra.len()) {
        return null_mut();
    }
    let Result::Ok(iw) = i32::try_from(w) else { return null_mut(); };
    let Result::Ok(ih) = i32::try_from(h) else { return null_mut(); };
    let Some(row_bytes) = (w as usize).checked_mul(4) else { return null_mut(); };
    let mut bmp: *mut GpBitmap = null_mut();
    unsafe {
        let st = GdipCreateBitmapFromScan0(
            iw,
            ih,
            0,
            PIXEL_FORMAT_32BPP_PARGB,
            None,
            &mut bmp,
        );
        if st != Status(0) || bmp.is_null() {
            if !bmp.is_null() {
                GdipDisposeImage(bmp as _);
            }
            return null_mut();
        }
        let lock_rect = Rect { X: 0, Y: 0, Width: iw, Height: ih };
        let mut data = BitmapData::default();
        let lock_st = GdipBitmapLockBits(
            bmp,
            &lock_rect,
            ImageLockModeWrite.0 as u32,
            PIXEL_FORMAT_32BPP_PARGB,
            &mut data,
        );
        if lock_st != Status(0) || data.Scan0.is_null() {
            if lock_st == Status(0) {
                GdipBitmapUnlockBits(bmp, &mut data);
            }
            GdipDisposeImage(bmp as _);
            return null_mut();
        }
        let copied = if data.Stride.unsigned_abs() as usize >= row_bytes {
            let mut ok = true;
            for row in 0..(h as usize) {
                let Some(row_off) = isize::try_from(row)
                    .ok()
                    .and_then(|r| r.checked_mul(data.Stride as isize))
                else {
                    ok = false;
                    break;
                };
                let src = pbgra.as_ptr().add(row * row_bytes);
                let dst = (data.Scan0 as *mut u8).offset(row_off);
                std::ptr::copy_nonoverlapping(src, dst, row_bytes);
            }
            ok
        } else {
            false
        };
        let unlock_st = GdipBitmapUnlockBits(bmp, &mut data);
        if !copied || unlock_st != Status(0) {
            GdipDisposeImage(bmp as _);
            return null_mut();
        }
        bmp
    }
}

#[allow(dead_code)]
fn extract_pbgra_from_gp(id: u64, bmp: *mut GpBitmap) -> Option<Arc<PbgraImage>> {
    if bmp.is_null() {
        return None;
    }
    let (mut w, mut h) = (0u32, 0u32);
    unsafe {
        if GdipGetImageWidth(bmp as _, &mut w) != Status(0)
            || GdipGetImageHeight(bmp as _, &mut h) != Status(0)
        {
            return None;
        }
    }
    if w == 0 || h == 0 {
        return None;
    }
    let pixel_count = u64::from(w).checked_mul(u64::from(h))?;
    if pixel_count > MAX_DECODE_PIXELS {
        return None;
    }
    let iw = i32::try_from(w).ok()?;
    let ih = i32::try_from(h).ok()?;
    let row_bytes = (w as usize).checked_mul(4)?;
    let total_bytes = usize::try_from(pixel_count.checked_mul(4)?).ok()?;
    let lock_rect = Rect { X: 0, Y: 0, Width: iw, Height: ih };
    let mut data = BitmapData::default();
    unsafe {
        let lock_st = GdipBitmapLockBits(
            bmp,
            &lock_rect,
            ImageLockModeRead.0 as u32,
            PIXEL_FORMAT_32BPP_PARGB,
            &mut data,
        );
        if lock_st != Status(0) || data.Scan0.is_null() {
            if lock_st == Status(0) {
                GdipBitmapUnlockBits(bmp, &mut data);
            }
            return None;
        }
        let mut pixels = vec![0u8; total_bytes];
        let copied = if data.Stride.unsigned_abs() as usize >= row_bytes {
            let mut ok = true;
            for row in 0..(h as usize) {
                let Some(row_off) = isize::try_from(row)
                    .ok()
                    .and_then(|r| r.checked_mul(data.Stride as isize))
                else {
                    ok = false;
                    break;
                };
                let src = (data.Scan0 as *const u8).offset(row_off);
                let dst = pixels.as_mut_ptr().add(row * row_bytes);
                std::ptr::copy_nonoverlapping(src, dst, row_bytes);
            }
            ok
        } else {
            false
        };
        let unlock_st = GdipBitmapUnlockBits(bmp, &mut data);
        if !copied || unlock_st != Status(0) {
            return None;
        }
        Some(Arc::new(PbgraImage { id, w, h, pixels }))
    }
}

/// Hanya untuk ikon kecil: bagian yang terlihat hampir seluruhnya gelap.
fn black(b: *mut GpBitmap) -> bool {
    let (mut w, mut h) = (0, 0);
    unsafe {
        GdipGetImageWidth(b as _, &mut w);
        GdipGetImageHeight(b as _, &mut h);
    }
    if w == 0 || h == 0 || w > 256 || h > 256 {
        return false;
    }
    let (mut seen, mut dark) = (0, 0);
    for i in 0..400u32 {
        let mut c = 0u32;
        unsafe { GdipBitmapGetPixel(b, ((i % 20 * 2 + 1) * w / 40) as i32, ((i / 20 * 2 + 1) * h / 40) as i32, &mut c) };
        if c >> 24 > 128 {
            seen += 1;
            dark += ((c >> 16 & 255).max(c >> 8 & 255).max(c & 255) < 72) as i32;
        }
    }
    seen > 0 && dark * 10 > seen * 9
}

fn black_from_pbgra(w: u32, h: u32, pbgra: &[u8]) -> bool {
    if w == 0 || h == 0 || w > 256 || h > 256 {
        return false;
    }
    let (mut seen, mut dark) = (0, 0);
    for i in 0..400u32 {
        let x = ((i % 20 * 2 + 1) * w / 40) as usize;
        let y = ((i / 20 * 2 + 1) * h / 40) as usize;
        let off = (y * w as usize + x) * 4;
        if off + 4 > pbgra.len() {
            continue;
        }
        let a = pbgra[off + 3];
        if a > 128 {
            seen += 1;
            let max_ch = u32::from(pbgra[off].max(pbgra[off + 1]).max(pbgra[off + 2]));
            dark += (max_ch * 255 < 72 * u32::from(a)) as i32;
        }
    }
    seen > 0 && dark * 10 > seen * 9
}

impl Drop for Image {
    fn drop(&mut self) {
        let bmp = self.gp.get();
        if !bmp.is_null() {
            unsafe { GdipDisposeImage(bmp as _) };
        }
    }
}

/// Bitmap layar di memori, dipakai untuk double-buffer dan cache wallpaper.
pub struct Surface {
    pub dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    pub w: i32,
    pub h: i32,
}

impl Surface {
    pub fn new(reference: HDC, w: i32, h: i32) -> Self {
        unsafe {
            let dc = CreateCompatibleDC(Some(reference));
            let bmp = CreateCompatibleBitmap(reference, w.max(1), h.max(1));
            let old = SelectObject(dc, bmp.into());
            Self { dc, bmp, old, w, h }
        }
    }
    pub fn from_pixels(reference: HDC, px: &[u32], w: i32, h: i32) -> Self {
        let s = Self::new(reference, w, h);
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        if px.len() == (w * h) as usize {
            unsafe {
                SetDIBitsToDevice(s.dc, 0, 0, w as u32, h as u32, 0, 0, 0, h as u32, px.as_ptr() as *const _, &info, DIB_RGB_COLORS);
            }
        }
        s
    }
    /// Tampilkan memenuhi ukuran lain (dipakai sebentar saat jendela diubah ukurannya).
    pub fn stretch_to(&self, dc: HDC, x: i32, y: i32, w: i32, h: i32) {
        unsafe {
            SetStretchBltMode(dc, HALFTONE);
            let _ = StretchBlt(dc, x, y, w, h, Some(self.dc), 0, 0, self.w, self.h, SRCCOPY);
        }
    }
    pub fn copy_to(&self, dc: HDC, x: i32, y: i32) {
        unsafe {
            let _ = BitBlt(dc, x, y, self.w, self.h, Some(self.dc), 0, 0, SRCCOPY);
        }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bmp.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

pub struct Font(pub HFONT);

impl Font {
    pub fn new(px: i32, weight: i32, icon: bool) -> Self {
        // Ikon Windows 11 bila ada; di Windows 10 pakai pendahulunya.
        let has = |f: &str| {
            let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
            std::path::Path::new(&root).join("Fonts").join(f).exists()
        };
        let face = match icon {
            true if has("SegoeIcons.ttf") => w!("Segoe Fluent Icons"),
            true => w!("Segoe MDL2 Assets"),
            _ => w!("Segoe UI"),
        };
        Self(unsafe {
            CreateFontW(
                -px, 0, 0, 0, weight, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, 0, face,
            )
        })
    }
}

impl Drop for Font {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteObject(self.0.into());
        }
    }
}

fn add_round(path: *mut GpPath, r: &RECT, radius: i32) {
    let w = r.right - r.left;
    let h = r.bottom - r.top;
    if w <= 0 || h <= 0 {
        return;
    }
    if radius <= 0 {
        unsafe { GdipAddPathRectangleI(path, r.left, r.top, w, h) };
        return;
    }
    let d = (radius * 2).min(w).min(h);
    unsafe {
        GdipStartPathFigure(path);
        GdipAddPathArcI(path, r.left, r.top, d, d, 180.0, 90.0);
        GdipAddPathArcI(path, r.right - d, r.top, d, d, 270.0, 90.0);
        GdipAddPathArcI(path, r.right - d, r.bottom - d, d, d, 0.0, 90.0);
        GdipAddPathArcI(path, r.left, r.bottom - d, d, d, 90.0, 90.0);
        GdipClosePathFigure(path);
    }
}

pub const LEFT: DRAW_TEXT_FORMAT = DT_LEFT;
pub const CENTER: DRAW_TEXT_FORMAT = DT_CENTER;
pub const RIGHT: DRAW_TEXT_FORMAT = DT_RIGHT;

/// Urutan baca teks: huruf Arab dan Ibrani disusun dari kanan ke kiri, termasuk angka dan tanda bacanya.
fn reading(s: &str) -> DRAW_TEXT_FORMAT {
    let arabic = |c| matches!(c, '\u{590}'..='\u{8ff}' | '\u{fb1d}'..='\u{fdff}' | '\u{fe70}'..='\u{fefc}');
    if rtl() && s.chars().any(arabic) { DT_RTLREADING } else { DT_LEFT }
}

pub struct Canvas {
    pub dc: HDC,
    g: *mut GpGraphics,
}

impl Canvas {
    fn with_mode(dc: HDC, mode: InterpolationMode) -> Self {
        let mut g = null_mut();
        unsafe {
            GdipCreateFromHDC(dc, &mut g);
            GdipSetSmoothingMode(g, SmoothingModeAntiAlias);
            GdipSetInterpolationMode(g, mode);
            GdipSetPixelOffsetMode(g, PixelOffsetModeHalf);
        }
        Self { dc, g }
    }

    /// Kanvas untuk bingkai langsung: interpolasi bilinear yang ringan.
    /// Dipakai tiap frame, jadi dipilih yang murah; untuk ikon kecil dan foto
    /// mungil bedanya tak terlihat.
    pub fn new(dc: HDC) -> Self {
        Self::with_mode(dc, InterpolationModeBilinear)
    }

    /// Kanvas mutu tinggi untuk gambar yang di-cache sekali (wallpaper, thumbnail).
    pub fn hq(dc: HDC) -> Self {
        Self::with_mode(dc, InterpolationModeHighQualityBicubic)
    }

    pub fn fill(&self, r: &RECT, rgb: u32) {
        unsafe {
            let b = CreateSolidBrush(cr(rgb));
            FillRect(self.dc, r, b);
            let _ = DeleteObject(b.into());
        }
    }

    /// Lapisan warna tembus pandang di atas satu area.
    pub fn shade(&self, r: &RECT, argb: u32) {
        unsafe {
            let mut b = null_mut();
            GdipCreateSolidFill(argb, &mut b);
            GdipFillRectangleI(self.g, b as _, r.left, r.top, r.right - r.left, r.bottom - r.top);
            GdipDeleteBrush(b as _);
        }
    }

    /// Kotak bersudut bulat; warna 0xAARRGGBB.
    pub fn round(&self, r: &RECT, radius: i32, argb: u32) {
        self.round2(r, radius, argb, argb);
    }

    /// Kotak bersudut bulat dengan gradasi warna dari kiri ke kanan.
    pub fn round2(&self, r: &RECT, radius: i32, argb: u32, argb2: u32) {
        self.shape(r, argb, argb2, |p| add_round(p, r, radius));
    }

    /// Bingkai bersudut bulat setebal `t`, digambar di dalam `r`.
    pub fn ring(&self, r: &RECT, radius: i32, t: i32, argb: u32, argb2: u32) {
        let inner = RECT { left: r.left + t, top: r.top + t, right: r.right - t, bottom: r.bottom - t };
        self.shape(r, argb, argb2, |p| {
            add_round(p, r, radius);
            add_round(p, &inner, radius - t);
        });
    }

    /// Tutup keempat sudut `r` dengan warna latar, supaya gambar di dalamnya tampak bersudut bulat.
    pub fn corners(&self, r: &RECT, radius: i32, argb: u32) {
        self.shape(r, argb, argb, |p| {
            unsafe { GdipAddPathRectangleI(p, r.left - 1, r.top - 1, r.right - r.left + 2, r.bottom - r.top + 2) };
            add_round(p, r, radius);
        });
    }

    fn shape(&self, r: &RECT, argb: u32, argb2: u32, build: impl FnOnce(*mut GpPath)) {
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        if w <= 0 || h <= 0 {
            return;
        }
        unsafe {
            let (mut brush, mut path): (*mut GpSolidFill, _) = (null_mut(), null_mut());
            if argb == argb2 {
                GdipCreateSolidFill(argb, &mut brush);
            } else {
                let gr = Rect { X: r.left - 1, Y: r.top - 1, Width: w + 2, Height: h + 2 };
                let mut grad = null_mut();
                GdipCreateLineBrushFromRectI(&gr, argb, argb2, LinearGradientModeHorizontal, WrapModeTileFlipXY, &mut grad);
                brush = grad as _;
            }
            GdipCreatePath(FillModeAlternate, &mut path);
            build(path);
            GdipFillPath(self.g, brush as _, path);
            GdipDeletePath(path);
            GdipDeleteBrush(brush as _);
        }
    }

    /// Busur setebal `t` di dalam `r`; sudut dalam derajat, 0 = kanan.
    pub fn arc(&self, r: &RECT, t: i32, argb: u32, start: f32, sweep: f32) {
        let i = t / 2;
        unsafe {
            let mut pen = null_mut();
            GdipCreatePen1(argb, t.max(1) as f32, UnitPixel, &mut pen);
            if sweep < 360.0 {
                GdipSetPenStartCap(pen, LineCapRound);
                GdipSetPenEndCap(pen, LineCapRound);
            }
            GdipDrawArcI(self.g, pen, r.left + i, r.top + i, r.right - r.left - t, r.bottom - r.top - t, start, sweep);
            GdipDeletePen(pen);
        }
    }

    /// Logo Madify: huruf M dari dua lidah api, digambar sebagai vektor.
    pub fn logo(&self, x: i32, y: i32, size: i32) {
        const L: [f32; 38] = [
            12., 96., 0., 66., 20., 48., 27., 16., 41., 32., 47., 50., 58., 63., 57., 73., 54., 80., 49., 87.,
            42., 80., 37., 72., 34., 63., 27., 73., 26., 84., 31., 96., 25., 96., 18., 96., 12., 96.,
        ];
        const R: [f32; 38] = [
            49., 87., 42., 60., 66., 38., 61., 3., 86., 22., 104., 60., 88., 96., 82., 96., 75., 96., 69., 96.,
            74., 84., 74., 73., 68., 62., 63., 72., 57., 80., 49., 87., 49., 87., 49., 87., 49., 87.,
        ];
        let k = size as f32 / 100.0;
        for (pts, top, bottom, a, b) in [(L, 16.0, 96.0, 0xffff_7a2f, 0xffa3_125e), (R, 3.0, 96.0, 0xffff_d84a, 0xffff_4b2b)] {
            let p: Vec<PointF> = pts.chunks(2).map(|c| PointF { X: x as f32 + c[0] * k, Y: y as f32 + c[1] * k }).collect();
            let (p1, p2) = (PointF { X: 0.0, Y: y as f32 + top * k - 1.0 }, PointF { X: 0.0, Y: y as f32 + bottom * k + 1.0 });
            unsafe {
                let (mut path, mut brush) = (null_mut(), null_mut());
                GdipCreatePath(FillModeAlternate, &mut path);
                GdipAddPathBeziers(path, p.as_ptr(), p.len() as i32);
                GdipClosePathFigure(path);
                GdipCreateLineBrush(&p1, &p2, a, b, WrapModeTileFlipXY, &mut brush);
                GdipFillPath(self.g, brush as _, path);
                GdipDeleteBrush(brush as _);
                GdipDeletePath(path);
            }
        }
    }

    pub fn image(&self, img: &Image, r: &RECT) {
        let bmp = img.gp_bitmap();
        if !bmp.is_null() {
            unsafe {
                GdipDrawImageRectI(self.g, bmp as _, r.left, r.top, r.right - r.left, r.bottom - r.top);
            }
        }
    }

    /// Gambar yang dipotong menjadi bersudut bulat.
    pub fn image_round(&self, img: &Image, r: &RECT, radius: i32) {
        unsafe {
            let mut state = 0u32;
            GdipSaveGraphics(self.g, &mut state);
            let mut p = null_mut();
            GdipCreatePath(FillModeAlternate, &mut p);
            add_round(p, r, radius);
            GdipSetClipPath(self.g, p, CombineModeIntersect);
            self.image(img, r);
            GdipRestoreGraphics(self.g, state);
            GdipDeletePath(p);
        }
    }

    /// Gambar memenuhi area tanpa mengubah rasio (seperti "cover").
    pub fn cover(&self, img: &Image, w: i32, h: i32) {
        let (iw, ih) = img.size();
        let k = (w as f64 / iw as f64).max(h as f64 / ih as f64);
        let (dw, dh) = ((iw as f64 * k).ceil() as i32, (ih as f64 * k).ceil() as i32);
        self.image(img, &rect((w - dw) / 2, (h - dh) / 2, dw, dh));
    }

    pub fn text(&self, s: &str, r: &RECT, font: &Font, rgb: u32, align: DRAW_TEXT_FORMAT) {
        let mut buf: Vec<u16> = s.encode_utf16().take(400).collect();
        if buf.is_empty() {
            return;
        }
        let mut r = *r;
        unsafe {
            SelectObject(self.dc, font.0.into());
            SetBkMode(self.dc, TRANSPARENT);
            SetTextColor(self.dc, cr(rgb));
            DrawTextW(self.dc, &mut buf, &mut r, align | reading(s) | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS);
        }
    }

    /// Teks beberapa baris.
    pub fn para(&self, s: &str, r: &RECT, font: &Font, rgb: u32) {
        let mut buf: Vec<u16> = s.encode_utf16().take(1000).collect();
        let mut r = *r;
        unsafe {
            SelectObject(self.dc, font.0.into());
            SetBkMode(self.dc, TRANSPARENT);
            SetTextColor(self.dc, cr(rgb));
            // Paragraf Arab rata kanan, karena barisnya dimulai dari sana.
            let side = if reading(s) == DT_LEFT { DT_LEFT } else { DT_RIGHT | DT_RTLREADING };
            DrawTextW(self.dc, &mut buf, &mut r, side | DT_WORDBREAK | DT_NOPREFIX);
        }
    }

    pub fn para_height(&self, s: &str, w: i32, font: &Font) -> i32 {
        let mut buf: Vec<u16> = s.encode_utf16().take(1000).collect();
        let mut r = rect(0, 0, w, 0);
        unsafe {
            SelectObject(self.dc, font.0.into());
            DrawTextW(self.dc, &mut buf, &mut r, DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX);
        }
        r.bottom
    }

    pub fn text_width(&self, s: &str, font: &Font) -> i32 {
        let mut buf: Vec<u16> = s.encode_utf16().take(200).collect();
        if buf.is_empty() {
            return 0;
        }
        let mut r = RECT::default();
        unsafe {
            SelectObject(self.dc, font.0.into());
            DrawTextW(self.dc, &mut buf, &mut r, DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX);
        }
        r.right
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe { GdipDeleteGraphics(self.g) };
    }
}

pub fn decode_wic_bgra(raw: &[u8], max_dim: u32) -> Option<(u32, u32, Vec<u8>)> {
    if raw.is_empty() || u32::try_from(raw.len()).is_err() {
        return None;
    }
    let cap = if max_dim == 0 { MAX_WEB_IMG_DIM } else { max_dim };
    let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let _com = if hr == S_OK || hr == S_FALSE {
        ComGuard(true)
    } else if hr == RPC_E_CHANGED_MODE {
        ComGuard(false)
    } else {
        return None;
    };
    decode_wic_bgra_inner(raw, cap)
}

fn decode_wic_bgra_inner(raw: &[u8], max_dim: u32) -> Option<(u32, u32, Vec<u8>)> {
    unsafe {
        let wic: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let stream = wic.CreateStream().ok()?;
        stream.InitializeFromMemory(raw).ok()?;
        let dec = wic
            .CreateDecoderFromStream(&stream, null(), WICDecodeMetadataCacheOnDemand)
            .ok()?;
        let frame = dec.GetFrame(0).ok()?;
        let (mut w, mut h) = (0u32, 0u32);
        frame.GetSize(&mut w, &mut h).ok()?;
        if w == 0 || h == 0 {
            return None;
        }
        let src_pixels = u64::from(w).checked_mul(u64::from(h))?;
        if src_pixels > MAX_SOURCE_PIXELS {
            return None;
        }
        let (nw, nh) = if w > max_dim || h > max_dim {
            let big = u64::from(w.max(h));
            let c = u64::from(max_dim);
            let sw = ((u64::from(w) * c + big / 2) / big).max(1) as u32;
            let sh = ((u64::from(h) * c + big / 2) / big).max(1) as u32;
            (sw.min(max_dim), sh.min(max_dim))
        } else {
            (w, h)
        };
        let out_pixels = u64::from(nw).checked_mul(u64::from(nh))?;
        if nw == 0 || nh == 0 || out_pixels > MAX_DECODE_PIXELS {
            return None;
        }
        let stride = nw.checked_mul(4)?;
        let byte_len = usize::try_from(u64::from(stride).checked_mul(u64::from(nh))?).ok()?;
        let mut src: IWICBitmapSource =
            WICConvertBitmapSource(&GUID_WICPixelFormat32bppPBGRA, &frame).ok()?;
        if nw != w || nh != h {
            let scaler = wic.CreateBitmapScaler().ok()?;
            scaler
                .Initialize(&src, nw, nh, WICBitmapInterpolationModeFant)
                .ok()?;
            src = scaler.into();
        }
        let mut buf = vec![0u8; byte_len];
        src.CopyPixels(null(), stride, &mut buf).ok()?;
        Some((nw, nh, buf))
    }
}

#[allow(dead_code)]
fn u32_bgra_to_bytes(pixels: &[u32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(pixels.len() * 4);
    for &px in pixels {
        out.extend_from_slice(&px.to_le_bytes());
    }
    out
}

#[cfg(test)]
pub fn decode_web_bytes_bg(raw: &[u8]) -> Option<DecodedWebImage> {
    decode_web_bytes_bg_max_dim(raw, MAX_WEB_IMG_DIM)
}

pub fn decode_web_bytes_bg_max_dim(raw: &[u8], max_dim: u32) -> Option<DecodedWebImage> {
    if raw.is_empty() {
        return None;
    }
    let cap = if max_dim == 0 { MAX_WEB_IMG_DIM } else { max_dim };
    if is_svg_payload(raw, "") {
        let xml = String::from_utf8_lossy(raw);
        let (iw, ih) = parse_svg_intrinsic_size(&xml);
        let (w, h) = if iw > cap || ih > cap {
            let big = u64::from(iw.max(ih));
            let c = u64::from(cap);
            let sw = ((u64::from(iw) * c + big / 2) / big).max(1) as u32;
            let sh = ((u64::from(ih) * c + big / 2) / big).max(1) as u32;
            (sw.min(cap), sh.min(cap))
        } else {
            (iw, ih)
        };
        let (rw, rh, pixels) = crate::web::os_d2d::rasterize_svg(&xml, w, h)?;
        let expected = usize::try_from(u64::from(rw).checked_mul(u64::from(rh))?).ok()?;
        if pixels.len() != expected {
            return None;
        }
        return Some(DecodedWebImage {
            w: rw,
            h: rh,
            pbgra: u32_bgra_to_bytes(&pixels),
        });
    }
    let (w, h, pbgra) = decode_wic_bgra(raw, cap)?;
    Some(DecodedWebImage { w, h, pbgra })
}

pub fn is_svg_payload(raw: &[u8], content_type: &str) -> bool {
    if content_type.to_ascii_lowercase().contains("svg") {
        return true;
    }
    let s = raw.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(raw);
    let trimmed = s
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .map_or(&[][..], |i| &s[i..]);
    (trimmed.len() >= 4 && trimmed[..4].eq_ignore_ascii_case(b"<svg"))
        || (trimmed.len() >= 5 && trimmed[..5].eq_ignore_ascii_case(b"<?xml"))
}

pub fn from_svg_scaled(raw: &[u8], scale: f32) -> Option<Image> {
    let xml = String::from_utf8_lossy(raw);
    let (w, h) = parse_svg_intrinsic_size(&xml);
    let s = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let rw = (w as f32 * s).round().clamp(1.0, 4096.0) as u32;
    let rh = (h as f32 * s).round().clamp(1.0, 4096.0) as u32;
    let (out_w, out_h, pixels) = crate::web::os_d2d::rasterize_svg(&xml, rw, rh)?;
    let expected = usize::try_from(u64::from(out_w).checked_mul(u64::from(out_h))?).ok()?;
    if pixels.len() != expected {
        return None;
    }
    Image::from_pbgra_owned(out_w, out_h, u32_bgra_to_bytes(&pixels))
}

#[allow(dead_code)]
fn parse_svg_len(val: &str) -> Option<f32> {
    let s = val.trim();
    if s.is_empty() || s.ends_with('%') {
        return None;
    }
    let num = if s.len() >= 2
        && s.is_char_boundary(s.len() - 2)
        && s[s.len() - 2..].eq_ignore_ascii_case("px")
    {
        s[..s.len() - 2].trim()
    } else {
        s
    };
    let v = num.parse::<f32>().ok()?;
    (v.is_finite() && v > 0.0).then_some(v)
}

#[allow(dead_code)]
fn parse_svg_viewbox(val: &str) -> Option<(f32, f32)> {
    let nums: Vec<f32> = val
        .split(|c: char| c.is_ascii_whitespace() || c == ',')
        .filter(|t| !t.is_empty())
        .filter_map(|t| t.parse::<f32>().ok())
        .collect();
    if nums.len() >= 4 && nums[2].is_finite() && nums[3].is_finite() && nums[2] > 0.0 && nums[3] > 0.0 {
        Some((nums[2], nums[3]))
    } else {
        None
    }
}

#[allow(dead_code)]
fn parse_svg_intrinsic_size(xml: &str) -> (u32, u32) {
    let b = xml.as_bytes();
    let mut tag_start = None;
    let mut i = 0usize;
    while i + 4 <= b.len() {
        if b[i] == b'<' && b[i + 1..i + 4].eq_ignore_ascii_case(b"svg") {
            let next = b.get(i + 4).copied();
            if next.is_none_or(|c| c.is_ascii_whitespace() || c == b'>' || c == b'/') {
                tag_start = Some(i + 4);
                break;
            }
        }
        i += 1;
    }
    let Some(mut pos) = tag_start else {
        return (256, 256);
    };
    let mut quote: Option<u8> = None;
    let mut tag_end = b.len();
    let mut scan = pos;
    while scan < b.len() {
        let c = b[scan];
        if let Some(q) = quote {
            if c == q {
                quote = None;
            }
        } else if c == b'"' || c == b'\'' {
            quote = Some(c);
        } else if c == b'>' {
            tag_end = scan;
            break;
        }
        scan += 1;
    }
    let inner_end = if tag_end > pos && b[tag_end - 1] == b'/' {
        tag_end - 1
    } else {
        tag_end
    };
    let mut w_attr = None;
    let mut h_attr = None;
    let mut vb = None;
    while pos < inner_end {
        while pos < inner_end && b[pos].is_ascii_whitespace() {
            pos += 1;
        }
        let name_start = pos;
        while pos < inner_end && !b[pos].is_ascii_whitespace() && b[pos] != b'=' {
            pos += 1;
        }
        if name_start == pos {
            break;
        }
        let name = &xml[name_start..pos];
        while pos < inner_end && b[pos].is_ascii_whitespace() {
            pos += 1;
        }
        let val = if pos < inner_end && b[pos] == b'=' {
            pos += 1;
            while pos < inner_end && b[pos].is_ascii_whitespace() {
                pos += 1;
            }
            if pos < inner_end && (b[pos] == b'"' || b[pos] == b'\'') {
                let q = b[pos];
                pos += 1;
                let vs = pos;
                while pos < inner_end && b[pos] != q {
                    pos += 1;
                }
                let v = &xml[vs..pos];
                if pos < inner_end {
                    pos += 1;
                }
                Some(v)
            } else {
                let vs = pos;
                while pos < inner_end && !b[pos].is_ascii_whitespace() {
                    pos += 1;
                }
                Some(&xml[vs..pos])
            }
        } else {
            None
        };
        if let Some(v) = val {
            if name.eq_ignore_ascii_case("width") {
                w_attr = parse_svg_len(v);
            } else if name.eq_ignore_ascii_case("height") {
                h_attr = parse_svg_len(v);
            } else if name.eq_ignore_ascii_case("viewbox") {
                vb = parse_svg_viewbox(v);
            }
        }
    }
    let (fw, fh) = match (w_attr, h_attr, vb) {
        (Some(w), Some(h), _) => (w, h),
        (Some(w), None, Some((vw, vh))) => (w, w * vh / vw),
        (None, Some(h), Some((vw, vh))) => (h * vw / vh, h),
        (None, None, Some((vw, vh))) => (vw, vh),
        (Some(w), None, None) => (w, w),
        (None, Some(h), None) => (h, h),
        (None, None, None) => (256.0, 256.0),
    };
    let clamp = |v: f32| {
        if v.is_finite() && v > 0.0 {
            (v.round() as u32).clamp(16, 2048)
        } else {
            256
        }
    };
    (clamp(fw), clamp(fh))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_web_bytes_rasterizes_svg_with_intrinsic_size() {
        startup();
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="120" height="80" viewBox="0 0 120 80"><rect width="120" height="80" fill="#ff0000"/></svg>"##;
        let img = Image::from_web_bytes(svg, "image/svg+xml").expect("svg rasterized");
        assert_eq!(img.size(), (120, 80));

        let xml_svg = br##"<?xml version="1.0" encoding="UTF-8"?><svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 48 32"><circle cx="24" cy="16" r="12" fill="#00aa00"/></svg>"##;
        let img2 = Image::from_web_bytes(xml_svg, "").expect("xml svg rasterized");
        assert_eq!(img2.size(), (48, 32));

        assert_eq!(parse_svg_intrinsic_size("<svg></svg>"), (256, 256));
        assert_eq!(parse_svg_intrinsic_size("<svg width='4' height='5000'/>"), (16, 2048));

        assert!(is_svg_payload(svg, "image/svg+xml"));
        assert!(is_svg_payload(xml_svg, ""));
        assert!(!is_svg_payload(b"\x89PNG\r\n\x1a\n", "image/png"));

        let img_2x = from_svg_scaled(svg, 2.0).expect("scaled svg rasterized");
        assert_eq!(img_2x.size(), (240, 160));
        let img_bad_scale = from_svg_scaled(svg, f32::NAN).expect("fallback 1x svg");
        assert_eq!(img_bad_scale.size(), (120, 80));
    }

    #[test]
    fn svg_non_ascii_width_does_not_panic() {
        startup();
        assert_eq!(parse_svg_len("あ"), None);
        assert_eq!(parse_svg_len("あpx"), None);
        assert_eq!(parse_svg_len("10px"), Some(10.0));
        let svg = r##"<svg width="あ" height="10"><rect width="10" height="10" fill="red"/></svg>"##;
        assert_eq!(parse_svg_intrinsic_size(svg), (16, 16));
        let _ = Image::from_web_bytes(svg.as_bytes(), "image/svg+xml");
    }

    fn make_solid_vp8l_webp(w: u32, h: u32, r: u8, g: u8, b: u8, a: u8) -> Vec<u8> {
        let mut payload = Vec::with_capacity(16);
        payload.push(0x2F);
        let alpha_bit = u32::from(a < 255);
        let hdr = (w - 1) | ((h - 1) << 14) | (alpha_bit << 28);
        payload.extend_from_slice(&hdr.to_le_bytes());
        let mut bits: u64 = 0;
        let mut nbits: u32 = 0;
        let mut put = |val: u64, n: u32, out: &mut Vec<u8>| {
            bits |= val << nbits;
            nbits += n;
            while nbits >= 8 {
                out.push((bits & 0xFF) as u8);
                bits >>= 8;
                nbits -= 8;
            }
        };
        put(0, 3, &mut payload);
        for ch in [g, r, b, a] {
            put(0b101, 3, &mut payload);
            put(u64::from(ch), 8, &mut payload);
        }
        put(0b0001, 4, &mut payload);
        if nbits > 0 {
            payload.push((bits & 0xFF) as u8);
        }
        let chunk_size = payload.len() as u32;
        let pad = chunk_size & 1;
        let riff_size = 4 + 8 + chunk_size + pad;
        let mut out = Vec::with_capacity((8 + riff_size) as usize);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&riff_size.to_le_bytes());
        out.extend_from_slice(b"WEBP");
        out.extend_from_slice(b"VP8L");
        out.extend_from_slice(&chunk_size.to_le_bytes());
        out.extend_from_slice(&payload);
        if pad == 1 {
            out.push(0);
        }
        out
    }

    #[test]
    fn wic_webp_full_resolution_and_from_pbgra_round_trip() {
        startup();
        let webp = make_solid_vp8l_webp(200, 120, 0xFF, 0x00, 0x00, 0xFF);
        let (w, h, pbgra) = decode_wic_bgra(&webp, 2048).expect("wic decoded webp");
        assert_eq!((w, h), (200, 120));
        assert_eq!(pbgra.len(), 200 * 120 * 4);
        let center = (60 * 200 + 100) * 4;
        assert_eq!(&pbgra[center..center + 4], &[0x00, 0x00, 0xFF, 0xFF]);

        let img = Image::from_pbgra(w, h, &pbgra).expect("from_pbgra created bitmap");
        drop(pbgra);
        assert_eq!(img.size(), (200, 120));
        assert!(!img.is_black());
        let mut px = 0u32;
        let bmp = img.gp_bitmap();
        assert!(!bmp.is_null());
        unsafe { GdipBitmapGetPixel(bmp, 100, 60, &mut px) };
        assert_eq!(px, 0xFFFF_0000);

        let (sw, sh, scaled) = decode_wic_bgra(&webp, 100).expect("wic scaled webp");
        assert_eq!((sw, sh), (100, 60));
        assert_eq!(scaled.len(), 100 * 60 * 4);

        let web_img = Image::from_web_bytes(&webp, "image/webp").expect("webp via from_web_bytes");
        assert_eq!(web_img.size(), (200, 120));

        assert!(decode_wic_bgra(b"", 2048).is_none());
        assert!(decode_wic_bgra(b"not an image", 2048).is_none());
        assert!(Image::from_pbgra(0, 10, &[]).is_none());
        assert!(Image::from_pbgra(10, 10, &[0u8; 4]).is_none());
        assert!(Image::from_pbgra(5000, 5000, &[]).is_none());
    }

    #[test]
    fn decode_web_bytes_bg_worker_thread_webp_and_svg() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<DecodedWebImage>();
        startup();

        let webp = make_solid_vp8l_webp(200, 120, 0x80, 0x40, 0x20, 0x80);
        let decoded_webp = std::thread::spawn(move || decode_web_bytes_bg(&webp))
            .join()
            .expect("worker join")
            .expect("bg decoded webp");
        assert_eq!((decoded_webp.w, decoded_webp.h), (200, 120));
        let center = (60 * 200 + 100) * 4;
        assert_eq!(&decoded_webp.pbgra[center..center + 4], &[0x10, 0x20, 0x40, 0x80]);
        let webp_img = Image::from_pbgra(decoded_webp.w, decoded_webp.h, &decoded_webp.pbgra)
            .expect("webp from_pbgra");
        assert_eq!(webp_img.size(), (200, 120));

        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="120" height="80" viewBox="0 0 120 80"><rect width="120" height="80" fill="#00ff00"/></svg>"##.to_vec();
        let decoded_svg = std::thread::spawn(move || decode_web_bytes_bg(&svg))
            .join()
            .expect("worker join")
            .expect("bg decoded svg");
        assert_eq!((decoded_svg.w, decoded_svg.h), (120, 80));
        let svg_img = Image::from_pbgra(decoded_svg.w, decoded_svg.h, &decoded_svg.pbgra)
            .expect("svg from_pbgra");
        assert_eq!(svg_img.size(), (120, 80));
    }

    fn make_rgba_png(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
        fn crc32(data: &[u8]) -> u32 {
            let mut crc = 0xFFFF_FFFFu32;
            for &b in data {
                crc ^= u32::from(b);
                for _ in 0..8 {
                    crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
                }
            }
            !crc
        }
        fn adler32(data: &[u8]) -> u32 {
            let (mut s1, mut s2) = (1u32, 0u32);
            for &b in data {
                s1 = (s1 + u32::from(b)) % 65521;
                s2 = (s2 + s1) % 65521;
            }
            (s2 << 16) | s1
        }
        fn push_chunk(out: &mut Vec<u8>, typ: &[u8; 4], body: &[u8]) {
            out.extend_from_slice(&(body.len() as u32).to_be_bytes());
            let start = out.len();
            out.extend_from_slice(typ);
            out.extend_from_slice(body);
            let crc = crc32(&out[start..]);
            out.extend_from_slice(&crc.to_be_bytes());
        }
        let mut raw = Vec::with_capacity((h as usize) * (1 + (w as usize) * 4));
        let row_len = (w as usize) * 4;
        for row in 0..(h as usize) {
            raw.push(0);
            raw.extend_from_slice(&rgba[row * row_len..(row + 1) * row_len]);
        }
        let mut zlib = Vec::with_capacity(raw.len() + 11);
        zlib.extend_from_slice(&[0x78, 0x01, 0x01]);
        let len = raw.len() as u16;
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&(!len).to_le_bytes());
        zlib.extend_from_slice(&raw);
        zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

        let mut ihdr = Vec::with_capacity(13);
        ihdr.extend_from_slice(&w.to_be_bytes());
        ihdr.extend_from_slice(&h.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);

        let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        push_chunk(&mut out, b"IHDR", &ihdr);
        push_chunk(&mut out, b"IDAT", &zlib);
        push_chunk(&mut out, b"IEND", &[]);
        out
    }

    #[test]
    fn image_pbgra_owned_lazy_gp_and_extraction_round_trip() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<PbgraImage>();
        startup();

        let (w, h) = (4u32, 3u32);
        let mut pixels = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                let b = (x * 40 + 10) as u8;
                let g = (y * 60 + 20) as u8;
                let r = (200 - x * 20) as u8;
                pixels.extend_from_slice(&[b, g, r, 0xFF]);
            }
        }
        let expected_pixels = pixels.clone();
        let img = Image::from_pbgra_owned(w, h, pixels).expect("from_pbgra_owned");
        assert!(img.gp.get().is_null(), "gp bitmap must remain lazy until requested");
        assert_eq!(img.size(), (4, 3));
        assert!(!img.is_black());
        assert!(img.id() > 0);
        assert!(img.gp.get().is_null(), "size() must not allocate gp bitmap");

        let data = img.pbgra_data().expect("pbgra_data");
        assert_eq!(data.id, img.id());
        assert_eq!((data.w, data.h), (4, 3));
        assert_eq!(data.pixels, expected_pixels);
        assert!(img.gp.get().is_null(), "pbgra_data() must not allocate gp bitmap");

        let bmp = img.gp_bitmap();
        assert!(!bmp.is_null(), "gp_bitmap() should materialize GpBitmap lazily");
        assert_eq!(img.gp.get(), bmp);
        assert_eq!(img.gp_bitmap(), bmp, "subsequent gp_bitmap() must reuse cached handle");
        for y in 0..h {
            for x in 0..w {
                let off = ((y * w + x) * 4) as usize;
                let expected_argb = (u32::from(expected_pixels[off + 3]) << 24)
                    | (u32::from(expected_pixels[off + 2]) << 16)
                    | (u32::from(expected_pixels[off + 1]) << 8)
                    | u32::from(expected_pixels[off]);
                let mut px = 0u32;
                unsafe { GdipBitmapGetPixel(bmp, x as i32, y as i32, &mut px) };
                assert_eq!(px, expected_argb, "mismatch at ({x}, {y})");
            }
        }

        let dark_pixels = [10u8, 12, 15, 255].repeat(16 * 16);
        let dark_img = Image::from_pbgra_owned(16, 16, dark_pixels).expect("dark icon");
        assert!(dark_img.is_black());
        assert!(dark_img.id() > img.id());

        let rgba = [
            0x12, 0x34, 0x56, 0xFF, 0xAA, 0xBB, 0xCC, 0xFF,
            0xFF, 0x00, 0x80, 0xFF, 0x10, 0x20, 0x30, 0xFF,
        ];
        let png = make_rgba_png(2, 2, &rgba);
        let png_img = Image::from_bytes(&png).expect("png from_bytes");
        assert!(!png_img.gp.get().is_null());
        assert!(png_img.pbgra.get().is_none(), "pbgra cache must be lazy for from_bytes");
        assert_eq!(png_img.size(), (2, 2));
        assert!(png_img.id() > dark_img.id());

        let extracted = png_img.pbgra_data().expect("lazy extract pbgra from png");
        assert_eq!(extracted.id, png_img.id());
        assert_eq!((extracted.w, extracted.h), (2, 2));
        let expected_png_pbgra = vec![
            0x56, 0x34, 0x12, 0xFF, 0xCC, 0xBB, 0xAA, 0xFF,
            0x80, 0x00, 0xFF, 0xFF, 0x30, 0x20, 0x10, 0xFF,
        ];
        assert_eq!(extracted.pixels, expected_png_pbgra);
        let extracted_again = png_img.pbgra_data().expect("cached pbgra");
        assert!(Arc::ptr_eq(&extracted, &extracted_again));
    }

    #[test]
    fn phase8_pbgra_extraction_disposes_duplicate_gp_bitmap() {
        startup();
        let rgba = [
            0xFF, 0x33, 0x00, 0xFF, 0x10, 0x80, 0xC0, 0xFF,
            0x40, 0x50, 0x60, 0xFF, 0x00, 0x00, 0x00, 0x00,
        ];
        let png = make_rgba_png(2, 2, &rgba);
        let img = Image::from_bytes(&png).expect("png from_bytes");
        assert!(!img.gp.get().is_null(), "from_bytes should initially hold a GpBitmap");

        let data = img.pbgra_data().expect("pbgra_data extraction");
        assert!(
            img.gp.get().is_null(),
            "pbgra_data() must dispose redundant GpBitmap after successful extraction"
        );
        assert_eq!(img.size(), (2, 2));
        assert!(img.gp.get().is_null(), "size() must read cached pbgra without recreating gp");

        let recreated = img.gp_bitmap();
        assert!(!recreated.is_null(), "gp_bitmap() must lazily recreate GpBitmap from pbgra");
        assert_eq!(img.gp.get(), recreated);
        assert_eq!(img.gp_bitmap(), recreated);

        let mut px0 = 0u32;
        unsafe { GdipBitmapGetPixel(recreated, 0, 0, &mut px0) };
        assert_eq!(px0, 0xFFFF_3300, "recreated GpBitmap pixel (0,0) mismatch");
        let mut px3 = 0u32;
        unsafe { GdipBitmapGetPixel(recreated, 1, 1, &mut px3) };
        assert_eq!(px3, 0x0000_0000, "recreated GpBitmap transparent pixel (1,1) mismatch");

        let again = img.pbgra_data().expect("cached pbgra_data");
        assert!(Arc::ptr_eq(&data, &again));
    }
}
