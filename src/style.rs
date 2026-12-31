//! Colores, fuentes, iconos y textos con el aspecto del Explorador de Windows 11.

use std::{
    ffi::c_void,
    mem::{size_of, zeroed},
    ptr::{null, null_mut},
};

use windows_sys::{
    Win32::{
        Foundation::*,
        Globalization::*,
        Graphics::Gdi::*,
        System::{
            LibraryLoader::{GetProcAddress, LoadLibraryW},
            Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW},
            Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime},
        },
        UI::{
            Controls::*,
            Shell::{StrFormatByteSizeW, StrFormatKBSizeW},
            WindowsAndMessaging::*,
        },
    },
    w,
};

use crate::{folder::wide, picture::Picture};

pub const fn rgb(hex: u32) -> COLORREF {
    (hex >> 16) | (hex & 0xFF00) | ((hex & 0xFF) << 16)
}

#[derive(Clone, Copy)]
pub struct Theme {
    pub dark: bool,
    pub bar: COLORREF,
    pub content: COLORREF,
    pub field: COLORREF,
    pub line: COLORREF,
    pub text: COLORREF,
    pub quiet: COLORREF,
    pub disabled: COLORREF,
    pub hot: COLORREF,
    pub pressed: COLORREF,
    pub row_hot: COLORREF,
    pub selected: COLORREF,
    pub selected_hot: COLORREF,
    /// Fondo del aviso, y el botón principal con su texto.
    pub card: COLORREF,
    pub accent: COLORREF,
    pub accent_hot: COLORREF,
    pub on_accent: COLORREF,
}

const LIGHT: Theme = Theme {
    dark: false,
    bar: rgb(0xF3F3F3),
    content: rgb(0xFFFFFF),
    field: rgb(0xFFFFFF),
    line: rgb(0xE1E1E1),
    text: rgb(0x1A1A1A),
    quiet: rgb(0x5D5D5D),
    disabled: rgb(0xA3A3A3),
    hot: rgb(0xE6E6E6),
    pressed: rgb(0xDCDCDC),
    row_hot: rgb(0xF2F2F2),
    selected: rgb(0xCCE8FF),
    selected_hot: rgb(0xBDE0FB),
    card: rgb(0xF9F9F9),
    accent: rgb(0x005FB8),
    accent_hot: rgb(0x1A6FBF),
    on_accent: rgb(0xFFFFFF),
};
const DARK: Theme = Theme {
    dark: true,
    bar: rgb(0x202020),
    content: rgb(0x191919),
    field: rgb(0x2D2D2D),
    line: rgb(0x383838),
    text: rgb(0xFFFFFF),
    quiet: rgb(0xB8B8B8),
    disabled: rgb(0x6B6B6B),
    hot: rgb(0x343434),
    pressed: rgb(0x2B2B2B),
    row_hot: rgb(0x2A2A2A),
    selected: rgb(0x3F3F3F),
    selected_hot: rgb(0x4A4A4A),
    card: rgb(0x2B2B2B),
    accent: rgb(0x60CDFF),
    accent_hot: rgb(0x5ABCE9),
    on_accent: rgb(0x000000),
};

/// El tema que la persona eligió en Windows.
pub fn theme() -> Theme {
    let (mut light, mut size) = (1u32, 4u32);
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            null_mut(),
            &mut light as *mut _ as *mut c_void,
            &mut size,
        );
    }
    if light == 0 { DARK } else { LIGHT }
}

/// Los menús siguen el tema del sistema. La función solo existe por número, sin nombre público.
pub fn allow_dark_menus() {
    unsafe {
        let library = LoadLibraryW(w!("uxtheme.dll"));
        if let Some(set) = GetProcAddress(library, 135 as *const u8) {
            let set: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(set);
            set(1);
        }
    }
}

/// La primera fuente de la lista que esté instalada.
pub fn font(window: HWND, height: i32, faces: &[&str]) -> HFONT {
    unsafe {
        if let [only] = faces {
            return CreateFontW(
                -height, 0, 0, 0, FW_NORMAL as i32, 0, 0, 0,
                DEFAULT_CHARSET as u32, OUT_DEFAULT_PRECIS as u32, CLIP_DEFAULT_PRECIS as u32, CLEARTYPE_QUALITY as u32,
                0, wide(only).as_ptr(),
            );
        }
        let mut font = null_mut();
        for face in faces {
            DeleteObject(font);
            font = CreateFontW(
                -height, 0, 0, 0, FW_NORMAL as i32, 0, 0, 0,
                DEFAULT_CHARSET as u32, OUT_DEFAULT_PRECIS as u32, CLIP_DEFAULT_PRECIS as u32, CLEARTYPE_QUALITY as u32,
                0, wide(face).as_ptr(),
            );
            let dc = GetDC(window);
            let old = SelectObject(dc, font);
            let mut got = [0u16; 64];
            GetTextFaceW(dc, 64, got.as_mut_ptr());
            SelectObject(dc, old);
            ReleaseDC(window, dc);
            if text_of(&got).eq_ignore_ascii_case(face) {
                break;
            }
        }
        font
    }
}

pub fn text_of(buffer: &[u16]) -> String {
    String::from_utf16_lossy(buffer.split(|c| *c == 0).next().unwrap_or_default())
}

pub fn fill(dc: HDC, area: &RECT, color: COLORREF) {
    unsafe {
        let brush = CreateSolidBrush(color);
        FillRect(dc, area, brush);
        DeleteObject(brush);
    }
}

pub fn round(dc: HDC, area: &RECT, radius: i32, color: COLORREF, border: COLORREF) {
    unsafe {
        let (brush, pen) = (CreateSolidBrush(color), CreatePen(PS_SOLID, 1, border));
        let old = (SelectObject(dc, brush), SelectObject(dc, pen));
        RoundRect(dc, area.left, area.top, area.right, area.bottom, radius * 2, radius * 2);
        SelectObject(dc, old.0);
        SelectObject(dc, old.1);
        DeleteObject(brush);
        DeleteObject(pen);
    }
}

/// Un color por encima de lo que haya, dejándolo ver, y con su borde entero.
pub fn veil(dc: HDC, area: &RECT, color: COLORREF) {
    let how = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 80, AlphaFormat: 0 };
    unsafe {
        let source = CreateCompatibleDC(dc);
        let dot = CreateCompatibleBitmap(dc, 1, 1);
        let old = SelectObject(source, dot);
        SetPixel(source, 0, 0, color);
        AlphaBlend(dc, area.left, area.top, area.right - area.left, area.bottom - area.top, source, 0, 0, 1, 1, how);
        SelectObject(source, old);
        DeleteObject(dot);
        DeleteDC(source);
        let brush = CreateSolidBrush(color);
        FrameRect(dc, area, brush);
        DeleteObject(brush);
    }
}

pub fn draw(dc: HDC, font: HFONT, color: COLORREF, text: &str, mut area: RECT, style: u32) {
    // Con el NUL final: DrawTextW lee el primer carácter aunque la longitud sea 0.
    let text = wide(text);
    unsafe {
        SetBkMode(dc, TRANSPARENT as i32);
        SetTextColor(dc, color);
        let old = SelectObject(dc, font);
        DrawTextW(dc, text.as_ptr(), text.len() as i32 - 1, &mut area, style | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX);
        SelectObject(dc, old);
    }
}

/// Un nombre centrado en dos líneas, partido por donde haga falta.
pub fn draw_lines(dc: HDC, font: HFONT, color: COLORREF, text: &str, mut area: RECT) {
    let text = wide(text);
    unsafe {
        SetBkMode(dc, TRANSPARENT as i32);
        SetTextColor(dc, color);
        let old = SelectObject(dc, font);
        DrawTextW(dc, text.as_ptr(), text.len() as i32 - 1, &mut area, DT_CENTER | DT_WORDBREAK | DT_EDITCONTROL | DT_END_ELLIPSIS | DT_NOPREFIX);
        SelectObject(dc, old);
    }
}

pub fn text_width(dc: HDC, font: HFONT, text: &str) -> i32 {
    let text = wide(text);
    unsafe {
        let mut size: SIZE = zeroed();
        let old = SelectObject(dc, font);
        GetTextExtentPoint32W(dc, text.as_ptr(), text.len() as i32 - 1, &mut size);
        SelectObject(dc, old);
        size.cx
    }
}

/// Copia un icono centrado en un lienzo de `width` x `height`, sin estirarlo.
///
/// Se dibuja sobre negro y sobre blanco: la diferencia da la transparencia, tenga o no canal alfa.
pub fn centred_icon(icon: HICON, side: i32, width: i32, height: i32) -> HICON {
    unsafe {
        let mut info: BITMAPINFO = zeroed();
        info.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            ..zeroed()
        };
        let count = (width * height) as usize;
        let dc = CreateCompatibleDC(null_mut());
        let canvas = |back: u32| {
            let mut bits: *mut c_void = null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if !bitmap.is_null() {
                let pixels = std::slice::from_raw_parts_mut(bits.cast::<u32>(), count);
                pixels.fill(back);
                let old = SelectObject(dc, bitmap);
                DrawIconEx(dc, (width - side) / 2, (height - side) / 2, icon, side, side, 0, null_mut(), DI_NORMAL);
                GdiFlush();
                SelectObject(dc, old);
            }
            (bitmap, bits.cast::<u32>())
        };
        let ((black, on_black), (white, on_white)) = (canvas(0), canvas(0xFF_FFFF));
        let mut out = null_mut();
        if !on_black.is_null() && !on_white.is_null() {
            let pixels = std::slice::from_raw_parts_mut(on_black, count);
            for (pixel, light) in pixels.iter_mut().zip(std::slice::from_raw_parts(on_white, count)) {
                let part = |value: u32, shift: u32| (value >> shift) & 0xFF;
                let alpha = 255 - part(*light, 8).saturating_sub(part(*pixel, 8));
                let straight = |shift| ((part(*pixel, shift) * 255 + alpha / 2).checked_div(alpha).unwrap_or(0)).min(255) << shift;
                *pixel = alpha << 24 | straight(16) | straight(8) | straight(0);
            }
            let zeros = vec![0u8; ((width as usize).div_ceil(16) * 2) * height as usize];
            let mask = CreateBitmap(width, height, 1, 1, zeros.as_ptr().cast());
            out = CreateIconIndirect(&ICONINFO { fIcon: 1, xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: black });
            DeleteObject(mask);
        }
        DeleteObject(black);
        DeleteObject(white);
        DeleteDC(dc);
        out
    }
}

/// Una imagen lista para dibujar.
pub struct Bitmap {
    handle: HBITMAP,
    pub width: i32,
    pub height: i32,
    opaque: bool,
}

impl Drop for Bitmap {
    fn drop(&mut self) {
        unsafe { DeleteObject(self.handle) };
    }
}

impl Bitmap {
    pub fn new(picture: &Picture) -> Option<Bitmap> {
        let (width, height) = (picture.width as i32, picture.height as i32);
        if picture.pixels.is_empty() || picture.pixels.len() != picture.width * picture.height {
            return None;
        }
        unsafe {
            let mut info: BITMAPINFO = zeroed();
            info.bmiHeader = BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                ..zeroed()
            };
            let mut bits: *mut c_void = null_mut();
            let handle = CreateDIBSection(null_mut(), &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if handle.is_null() || bits.is_null() {
                return None;
            }
            picture.pixels.as_ptr().copy_to_nonoverlapping(bits.cast(), picture.pixels.len());
            Some(Bitmap { handle, width, height, opaque: picture.pixels.iter().all(|p| p >> 24 == 255) })
        }
    }

    fn with(&self, dc: HDC, act: impl FnOnce(HDC)) {
        unsafe {
            let source = CreateCompatibleDC(dc);
            let old = SelectObject(source, self.handle);
            act(source);
            SelectObject(source, old);
            DeleteDC(source);
        }
    }

    /// A tamaño real y con transparencia; `faded` la atenúa.
    pub fn blend(&self, dc: HDC, x: i32, y: i32, faded: bool) {
        let how = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: if faded { 120 } else { 255 }, AlphaFormat: AC_SRC_ALPHA as u8 };
        self.with(dc, |source| unsafe {
            AlphaBlend(dc, x, y, self.width, self.height, source, 0, 0, self.width, self.height, how);
        });
    }

    /// Estirada hasta llenar un hueco, con transparencia.
    pub fn fit(&self, dc: HDC, to: &RECT) {
        let how = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
        self.with(dc, |source| unsafe {
            SetStretchBltMode(dc, HALFTONE);
            SetBrushOrgEx(dc, 0, 0, null_mut());
            let (w, h) = (to.right - to.left, to.bottom - to.top);
            // Mezclar no suaviza al reducir: solo cuando hace falta.
            if self.opaque {
                StretchBlt(dc, to.left, to.top, w, h, source, 0, 0, self.width, self.height, SRCCOPY);
            } else {
                AlphaBlend(dc, to.left, to.top, w, h, source, 0, 0, self.width, self.height, how);
            }
        });
    }

    /// A escala y opaca. Al ampliar mucho solo se dibuja lo que se ve.
    pub fn stretch(&self, dc: HDC, x: f64, y: f64, scale: f64) {
        let mut clip: RECT = unsafe { zeroed() };
        unsafe { GetClipBox(dc, &mut clip) };
        let first = |at: f64, low: i32| ((low as f64 - at) / scale).floor().max(0.0);
        let last = |at: f64, high: i32, size: i32| ((high as f64 - at) / scale).ceil().min(size as f64);
        let (l, t) = (first(x, clip.left), first(y, clip.top));
        let (r, b) = (last(x, clip.right, self.width), last(y, clip.bottom, self.height));
        if r <= l || b <= t {
            return;
        }
        let place = |at: f64, value: f64| (at + value * scale).round() as i32;
        let (left, top) = (place(x, l), place(y, t));
        self.with(dc, |source| unsafe {
            SetStretchBltMode(dc, if scale >= 3.0 { COLORONCOLOR } else { HALFTONE });
            SetBrushOrgEx(dc, 0, 0, null_mut());
            let (w, h) = ((place(x, r) - left).max(1), (place(y, b) - top).max(1));
            StretchBlt(dc, left, top, w, h, source, l as i32, t as i32, (r - l) as i32, (b - t) as i32, SRCCOPY);
        });
    }
}

/// Una foto y sus copias a la mitad, al cuarto…: reducir una enorme cada vez que se pinta sería lento.
pub struct Photo(Vec<Bitmap>);

// Los mapas de bits de Windows valen en cualquier hilo del proceso, y cada uno lo usa solo quien lo tiene.
unsafe impl Send for Photo {}

impl Photo {
    pub fn new(picture: Picture) -> Option<Photo> {
        let mut levels = vec![Bitmap::new(&picture)?];
        let mut last = picture;
        while last.width.min(last.height) > 400 {
            last = last.half();
            levels.extend(Bitmap::new(&last));
        }
        Some(Photo(levels))
    }

    pub fn size(&self) -> (f64, f64) {
        (self.0[0].width as f64, self.0[0].height as f64)
    }

    /// `scale` es sobre la foto entera.
    pub fn stretch(&self, dc: HDC, x: f64, y: f64, scale: f64) {
        let whole = self.0[0].width as f64;
        // La más pequeña que no haya que ampliar.
        let level = self.0.iter().rev().find(|l| l.width as f64 >= whole * scale).unwrap_or(&self.0[0]);
        level.stretch(dc, x, y, scale * whole / level.width as f64);
    }
}

/// Los colores de cada control: barras de desplazamiento, selección y cabeceras.
pub fn dress(control: HWND, dark: bool, name: (windows_sys::core::PCWSTR, windows_sys::core::PCWSTR)) {
    unsafe { SetWindowTheme(control, if dark { name.0 } else { name.1 }, null()) };
}

pub fn thousands(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push_str(t!(".", ","));
        }
        out.push(c);
    }
    out
}

/// "12 KB", como la columna de tamaño del Explorador.
pub fn kilobytes(bytes: u64) -> String {
    let mut out = [0u16; 40];
    unsafe { StrFormatKBSizeW(bytes as i64, out.as_mut_ptr(), 40) };
    text_of(&out)
}

/// "1,4 GB".
pub fn short_size(bytes: u64) -> String {
    let mut out = [0u16; 40];
    unsafe { StrFormatByteSizeW(bytes as i64, out.as_mut_ptr(), 40) };
    text_of(&out)
}

/// Fecha y hora con el formato regional de la persona.
pub fn local_time(ticks: u64) -> Option<SYSTEMTIME> {
    let time = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    unsafe {
        let (mut utc, mut local): (SYSTEMTIME, SYSTEMTIME) = (zeroed(), zeroed());
        let known = ticks != 0 && FileTimeToSystemTime(&time, &mut utc) != 0 && SystemTimeToTzSpecificLocalTime(null(), &utc, &mut local) != 0;
        known.then_some(local)
    }
}

pub fn date(ticks: u64) -> String {
    let Some(local) = local_time(ticks) else { return String::new() };
    let (mut day, mut hour) = ([0u16; 40], [0u16; 40]);
    unsafe {
        GetDateFormatEx(null(), DATE_SHORTDATE, &local, null(), day.as_mut_ptr(), 40, null());
        GetTimeFormatEx(null(), TIME_NOSECONDS, &local, null(), hour.as_mut_ptr(), 40);
    }
    format!("{} {}", text_of(&day), text_of(&hour))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_and_dates_read_well() {
        assert_eq!([0, 999, 1000, 1_893_437].map(thousands), ["0", "999", "1.000", "1.893.437"]);
        assert!(date(133_444_736_000_000_000).contains("23"));
        assert_eq!(date(0), "");
        assert!(kilobytes(1500).starts_with('2') && short_size(1536).starts_with('1'));
    }

    #[test]
    fn empty_text_is_safe_to_draw() {
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            draw(dc, GetStockObject(DEFAULT_GUI_FONT), 0, "", RECT { left: 0, top: 0, right: 50, bottom: 20 }, DT_RIGHT);
            assert_eq!(text_width(dc, GetStockObject(DEFAULT_GUI_FONT), ""), 0);
            DeleteDC(dc);
        }
    }

    #[test]
    fn icons_keep_their_transparency() {
        unsafe {
            let icon = centred_icon(LoadIconW(null_mut(), IDI_WARNING), 16, 20, 28);
            assert!(!icon.is_null());
            let mut info: ICONINFO = zeroed();
            GetIconInfo(icon, &mut info);
            let mut bitmap: BITMAP = zeroed();
            GetObjectW(info.hbmColor, size_of::<BITMAP>() as i32, &mut bitmap as *mut _ as *mut c_void);
            assert_eq!((bitmap.bmWidth, bitmap.bmHeight), (20, 28));
            DestroyIcon(icon);
        }
    }
}
