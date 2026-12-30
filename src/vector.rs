//! SVG y muestras de letra con APIs nativas de Windows (Direct2D SVG y GDI), sin `resvg` ni crates pesados.
//! Se dibujan en otro proceso sin permisos, como los PDF: lo que tarde o falle se queda allí.
//! Un SVG no puede leer otros archivos, ni salir a Internet, ni ejecutar nada.

use std::{
    ffi::c_void,
    io::{self, Read, Write},
    mem::zeroed,
    ptr::null_mut,
};

use flate2::read::GzDecoder;
use windows::{
    Win32::{
        Foundation::{GlobalFree, RECT},
        Graphics::{
            Direct2D::{
                Common::{D2D_SIZE_F, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT},
                D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_CPU_READ, D2D1_BITMAP_OPTIONS_TARGET,
                D2D1_BITMAP_PROPERTIES1, D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_FACTORY_TYPE_SINGLE_THREADED,
                D2D1_MAP_OPTIONS_READ, D2D1_SVG_ASPECT_ALIGN_X_MID_Y_MID, D2D1_SVG_ASPECT_SCALING_MEET,
                D2D1_SVG_ATTRIBUTE_POD_TYPE_PRESERVE_ASPECT_RATIO, D2D1_SVG_PRESERVE_ASPECT_RATIO,
                D2D1_UNIT_MODE_PIXELS, D2D1CreateFactory, ID2D1Bitmap1,
                ID2D1DeviceContext, ID2D1DeviceContext5, ID2D1Factory1,
            },
            Direct3D::D3D_DRIVER_TYPE_WARP,
            Direct3D11::{D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice},
            Dxgi::{Common::DXGI_FORMAT_B8G8R8A8_UNORM, IDXGIDevice},
            Gdi::{
                AddFontMemResourceEx, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CLEARTYPE_QUALITY, CreateCompatibleDC,
                CreateDIBSection, CreateFontW, CreateSolidBrush, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS,
                DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DeleteDC, DeleteObject, DrawTextW, FF_DONTCARE, FillRect,
                OUT_TT_PRECIS, RemoveFontMemResourceEx, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
            },
        },
        System::{
            Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, IStream},
            Com::StructuredStorage::CreateStreamOnHGlobal,
            Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock},
        },
    },
    core::{Interface, PCWSTR},
};

use crate::{
    folder::wide,
    pdf::{Helper, drop_rights, number, say},
    picture::Picture,
};

pub const LIMIT: u64 = 64 << 20;
const DRAWING: u32 = 0;
const LETTERS: u32 = 1;

pub fn is_drawing(extension: &str) -> bool {
    matches!(extension, "svg" | "svgz")
}

pub fn is_font(extension: &str) -> bool {
    matches!(extension, "ttf" | "otf" | "ttc" | "otc")
}

/// Un SVG con su lado mayor de `side` píxeles. `original` son las medidas que declara.
pub fn drawing(bytes: &[u8], side: u32) -> Option<Picture> {
    ask(DRAWING, bytes, side).map(|a| a.0)
}

/// Una muestra de un tipo de letra y su nombre.
pub fn letters(bytes: &[u8]) -> Option<(Picture, String)> {
    ask(LETTERS, bytes, 2000)
}

fn ask(kind: u32, bytes: &[u8], side: u32) -> Option<(Picture, String)> {
    let mut helper = Helper::start("--draw").ok()?;
    let mut talk = || -> io::Result<(Picture, String)> {
        say(&mut helper.input, kind)?;
        say(&mut helper.input, side)?;
        say(&mut helper.input, bytes.len() as u32)?;
        helper.input.write_all(bytes)?;
        helper.input.flush()?;
        let from = &mut helper.output;
        let mut four = || number(from);
        let (width, height) = (four()? as usize, four()? as usize);
        let original = (four()?, four()?);
        let named = four()?.min(400) as usize;
        // Las medidas las dice el ayudante, que podría estar engañado por el archivo.
        if width == 0 || height == 0 || width.max(height) > side as usize + 1 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut name = vec![0; named];
        helper.output.read_exact(&mut name)?;
        let mut raw = vec![0; width * height * 4];
        helper.output.read_exact(&mut raw)?;
        // El ayudante entrega BGRA premultiplicado listo para Windows.
        let pixels = raw.chunks_exact(4).map(|p| u32::from_le_bytes([p[0], p[1], p[2], p[3]])).collect();
        Ok((Picture { width, height, pixels, original }, String::from_utf8_lossy(&name).into_owned()))
    };
    talk().ok()
}

/// El ayudante.
pub fn run() -> i32 {
    let work = || -> io::Result<()> {
        drop_rights()?;
        let (mut input, mut output) = (io::stdin().lock(), io::stdout().lock());
        let (kind, side, size) = (number(&mut input)?, number(&mut input)?, number(&mut input)?);
        let mut bytes = Vec::new();
        input.take((size as u64).min(LIMIT)).read_to_end(&mut bytes)?;
        let drawn = if kind == LETTERS {
            specimen(&bytes, side)
        } else {
            draw_svg(&bytes, side).map(|(raw, w, h, orig)| (raw, w, h, orig, String::new()))
        };
        let (raw, w, h, orig, name) = drawn.ok_or(io::ErrorKind::InvalidData)?;
        for n in [w, h, orig.0, orig.1, name.len() as u32] {
            say(&mut output, n)?;
        }
        output.write_all(name.as_bytes())?;
        output.write_all(&raw)?;
        output.flush()
    };
    work().is_err() as i32
}

fn memory_stream(bytes: &[u8]) -> Option<IStream> {
    unsafe {
        let mem = GlobalAlloc(GMEM_MOVEABLE, bytes.len()).ok()?;
        let ptr = GlobalLock(mem);
        if ptr.is_null() {
            let _ = GlobalFree(Some(mem));
            return None;
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast::<u8>(), bytes.len());
        let _ = GlobalUnlock(mem);
        match CreateStreamOnHGlobal(mem, true) {
            Ok(stream) => Some(stream),
            Err(_) => {
                let _ = GlobalFree(Some(mem));
                None
            }
        }
    }
}

/// Extrae el ancho y alto declarados en `<svg ...>` (viewBox o width/height) para mantener la relación de aspecto.
fn svg_dimensions(xml: &[u8]) -> Option<(f32, f32)> {
    let text = std::str::from_utf8(&xml[..xml.len().min(8192)]).ok()?;
    let start = text.find("<svg")?;
    let end = text[start..].find('>')? + start;
    let tag = &text[start..end];
    let attr = |name: &str| -> Option<&str> {
        let pat = format!("{name}=");
        let mut rest = tag;
        while let Some(at) = rest.find(&pat) {
            let prev = rest[..at].bytes().last();
            if prev.is_none_or(|b| b.is_ascii_whitespace()) {
                let after = &rest[at + pat.len()..];
                let q = after.bytes().next()?;
                if q == b'"' || q == b'\'' {
                    let val = &after[1..];
                    return Some(&val[..val.find(q as char)?]);
                }
            }
            rest = &rest[at + pat.len()..];
        }
        None
    };
    let num = |s: &str| -> Option<f32> {
        let s = s.trim().trim_end_matches(|c: char| c.is_ascii_alphabetic() || c == '%');
        s.parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0)
    };
    if let (Some(w), Some(h)) = (attr("width").and_then(num), attr("height").and_then(num)) {
        return Some((w, h));
    }
    if let Some(vb) = attr("viewBox") {
        let nums: Vec<f32> = vb.split(|c: char| c.is_ascii_whitespace() || c == ',').filter(|s| !s.is_empty()).filter_map(|s| s.parse().ok()).collect();
        if nums.len() == 4 && nums[2] > 0.0 && nums[3] > 0.0 {
            return Some((nums[2], nums[3]));
        }
    }
    None
}

/// Dibuja un SVG o SVGZ usando Direct2D nativo de Windows (`ID2D1DeviceContext5`, WARP sin depender de GPU).
fn draw_svg(bytes: &[u8], side: u32) -> Option<(Vec<u8>, u32, u32, (u32, u32))> {
    let owned;
    let xml = if bytes.starts_with(&[0x1F, 0x8B]) {
        let mut out = Vec::new();
        GzDecoder::new(bytes).take(LIMIT).read_to_end(&mut out).ok()?;
        owned = out;
        owned.as_slice()
    } else {
        bytes
    };
    // Validación básica de que hay un elemento `<svg`.
    let head = std::str::from_utf8(&xml[..xml.len().min(4096)]).ok()?;
    if !head.contains("<svg") {
        return None;
    }
    let (orig_w, orig_h) = svg_dimensions(xml).unwrap_or((side as f32, side as f32));
    let scale = side as f32 / orig_w.max(orig_h);
    let w = (orig_w * scale).round().clamp(1.0, side as f32) as u32;
    let h = (orig_h * scale).round().clamp(1.0, side as f32) as u32;

    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let mut d3d = None;
        D3D11CreateDevice(None, D3D_DRIVER_TYPE_WARP, Default::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut d3d), None, None).ok()?;
        let dxgi: IDXGIDevice = d3d?.cast().ok()?;
        let factory: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).ok()?;
        let device = factory.CreateDevice(&dxgi).ok()?;
        let dc: ID2D1DeviceContext = device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE).ok()?;
        let dc5: ID2D1DeviceContext5 = dc.cast().ok()?;

        let stream = memory_stream(xml)?;
        let doc = dc5.CreateSvgDocument(&stream, D2D_SIZE_F { width: w as f32, height: h as f32 }).ok()?;
        if let Ok(root) = doc.GetRoot() {
            let par = D2D1_SVG_PRESERVE_ASPECT_RATIO {
                defer: false.into(),
                align: D2D1_SVG_ASPECT_ALIGN_X_MID_Y_MID,
                meetOrSlice: D2D1_SVG_ASPECT_SCALING_MEET,
            };
            let _ = root.SetAttributeValue2(
                windows::core::w!("preserveAspectRatio"),
                D2D1_SVG_ATTRIBUTE_POD_TYPE_PRESERVE_ASPECT_RATIO,
                (&raw const par).cast(),
                size_of::<D2D1_SVG_PRESERVE_ASPECT_RATIO>() as u32,
            );
        }

        let fmt = D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED };
        let target_props = D2D1_BITMAP_PROPERTIES1 { pixelFormat: fmt, dpiX: 96.0, dpiY: 96.0, bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET, ..zeroed() };
        let target: ID2D1Bitmap1 = dc.CreateBitmap(windows::Win32::Graphics::Direct2D::Common::D2D_SIZE_U { width: w, height: h }, None, 0, &target_props).ok()?;
        dc.SetTarget(&target);
        dc.SetUnitMode(D2D1_UNIT_MODE_PIXELS);
        dc.BeginDraw();
        dc.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
        dc5.DrawSvgDocument(&doc);
        dc.EndDraw(None, None).ok()?;

        let cpu_props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: fmt,
            dpiX: 96.0,
            dpiY: 96.0,
            bitmapOptions: D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
            ..zeroed()
        };
        let cpu: ID2D1Bitmap1 = dc.CreateBitmap(windows::Win32::Graphics::Direct2D::Common::D2D_SIZE_U { width: w, height: h }, None, 0, &cpu_props).ok()?;
        cpu.CopyFromBitmap(None, &target, None).ok()?;
        let mapped = cpu.Map(D2D1_MAP_OPTIONS_READ).ok()?;
        let mut raw = vec![0u8; (w * h * 4) as usize];
        let row_bytes = (w * 4) as usize;
        for y in 0..h as usize {
            let src = std::slice::from_raw_parts(mapped.bits.add(y * mapped.pitch as usize), row_bytes);
            raw[y * row_bytes..(y + 1) * row_bytes].copy_from_slice(src);
        }
        let _ = cpu.Unmap();
        Some((raw, w, h, (orig_w.round().max(1.0) as u32, orig_h.round().max(1.0) as u32)))
    }
}

/// Lee el nombre de familia (nameID = 1) de la tabla `name` de un archivo TTF/OTF/TTC.
fn font_family_name(bytes: &[u8]) -> Option<String> {
    let base = if bytes.starts_with(b"ttcf") && bytes.len() >= 16 {
        u32::from_be_bytes(bytes[12..16].try_into().ok()?) as usize
    } else {
        0
    };
    if base + 12 > bytes.len() {
        return None;
    }
    let sfnt = &bytes[base..base + 4];
    if !matches!(sfnt, b"\0\x01\0\0" | b"OTTO" | b"true" | b"typ1") {
        return None;
    }
    let tables = u16::from_be_bytes(bytes[base + 4..base + 6].try_into().ok()?) as usize;
    let mut name_off = None;
    for i in 0..tables {
        let rec = base + 12 + i * 16;
        if rec + 16 > bytes.len() {
            break;
        }
        if &bytes[rec..rec + 4] == b"name" {
            name_off = Some(u32::from_be_bytes(bytes[rec + 8..rec + 12].try_into().ok()?) as usize);
            break;
        }
    }
    let off = name_off?;
    if off + 6 > bytes.len() {
        return None;
    }
    let count = u16::from_be_bytes(bytes[off + 2..off + 4].try_into().ok()?) as usize;
    let storage = off + u16::from_be_bytes(bytes[off + 4..off + 6].try_into().ok()?) as usize;
    let mut fallback = None;
    for i in 0..count {
        let rec = off + 6 + i * 12;
        if rec + 12 > bytes.len() {
            break;
        }
        let platform = u16::from_be_bytes(bytes[rec..rec + 2].try_into().ok()?);
        let name_id = u16::from_be_bytes(bytes[rec + 6..rec + 8].try_into().ok()?);
        let len = u16::from_be_bytes(bytes[rec + 8..rec + 10].try_into().ok()?) as usize;
        let str_off = storage + u16::from_be_bytes(bytes[rec + 10..rec + 12].try_into().ok()?) as usize;
        if name_id != 1 || str_off + len > bytes.len() || len == 0 {
            continue;
        }
        let raw = &bytes[str_off..str_off + len];
        if platform == 3 || platform == 0 {
            let units: Vec<u16> = raw.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
            let s = String::from_utf16_lossy(&units).trim().to_owned();
            if !s.is_empty() {
                return Some(s.chars().take(100).collect());
            }
        } else if platform == 1 && fallback.is_none() {
            let s: String = raw.iter().map(|&b| b as char).collect();
            let s = s.trim().to_owned();
            if !s.is_empty() {
                fallback = Some(s.chars().take(100).collect());
            }
        }
    }
    fallback
}

/// Una hoja con el abecedario y frases a varios tamaños, escrita con esa letra usando GDI nativo de Windows.
fn specimen(bytes: &[u8], side: u32) -> Option<(Vec<u8>, u32, u32, (u32, u32), String)> {
    let family = font_family_name(bytes)?;
    let mut installed = 0u32;
    let handle = unsafe { AddFontMemResourceEx(bytes.as_ptr().cast(), bytes.len() as u32, None, &mut installed) };
    if handle.is_invalid() || installed == 0 {
        return None;
    }

    let lines: [(i32, i32, &str); 8] = [
        (64, 84, family.as_str()),
        (34, 74, t!("abcdefghijklmnñopqrstuvwxyz", "abcdefghijklmnopqrstuvwxyz")),
        (34, 48, t!("ABCDEFGHIJKLMNÑOPQRSTUVWXYZ", "ABCDEFGHIJKLMNOPQRSTUVWXYZ")),
        (34, 48, "0123456789 áéíóúü ¿? ¡! () @ € $ % &"),
        (18, 66, t!("El pingüino Wenceslao hizo kilómetros bajo exhaustiva lluvia y frío.", "The quick brown fox jumps over the lazy dog and runs back home.")),
        (26, 46, t!("El pingüino Wenceslao hizo kilómetros bajo lluvia y frío.", "The quick brown fox jumps over the lazy dog.")),
        (40, 62, t!("El pingüino Wenceslao hizo kilómetros", "The quick brown fox jumps")),
        (60, 82, t!("bajo lluvia y frío.", "over the lazy dog.")),
    ];
    let base_w = 860u32;
    let base_h = (lines.iter().map(|l| l.1).sum::<i32>() + 60) as u32;
    let scale = (side as f32 / base_w.max(base_h) as f32).min(1.0);
    let w = (base_w as f32 * scale).round().max(1.0) as u32;
    let h = (base_h as f32 * scale).round().max(1.0) as u32;

    let result = unsafe {
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            return None;
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..zeroed()
            },
            ..zeroed()
        };
        let mut bits: *mut c_void = null_mut();
        let dib = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok();
        let out = if let (Some(dib), false) = (dib, bits.is_null()) {
            let old = SelectObject(dc, dib.into());
            let white = CreateSolidBrush(windows::Win32::Foundation::COLORREF(0x00FF_FFFF));
            let full = RECT { left: 0, top: 0, right: w as i32, bottom: h as i32 };
            FillRect(dc, &full, white);
            let _ = DeleteObject(white.into());
            SetBkMode(dc, TRANSPARENT);
            SetTextColor(dc, windows::Win32::Foundation::COLORREF(0x001A_1A1A));
            let face_w = wide(&family);
            let mut y = (20.0 * scale) as i32;
            for (size, gap, text) in lines {
                let px = -((size as f32 * scale).round().max(8.0) as i32);
                let font = CreateFontW(
                    px,
                    0,
                    0,
                    0,
                    400,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET,
                    OUT_TT_PRECIS,
                    Default::default(),
                    CLEARTYPE_QUALITY,
                    (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
                    PCWSTR(face_w.as_ptr()),
                );
                let prev = SelectObject(dc, font.into());
                let mut r = RECT {
                    left: (40.0 * scale) as i32,
                    top: y,
                    right: w as i32 - (20.0 * scale) as i32,
                    bottom: h as i32,
                };
                let mut text_w = wide(text);
                let len = text_w.len() - 1;
                DrawTextW(dc, &mut text_w[..len], &mut r, DT_LEFT | DT_SINGLELINE | DT_NOPREFIX);
                SelectObject(dc, prev);
                let _ = DeleteObject(font.into());
                y += (gap as f32 * scale).round() as i32;
            }
            SelectObject(dc, old);
            let mut raw = std::slice::from_raw_parts(bits.cast::<u8>(), (w * h * 4) as usize).to_vec();
            // GDI deja el canal alfa en 0: lo ponemos opaco (255).
            for px in raw.chunks_exact_mut(4) {
                px[3] = 255;
            }
            let _ = DeleteObject(dib.into());
            Some((raw, w, h, (base_w, base_h), family))
        } else {
            None
        };
        let _ = DeleteDC(dc);
        out
    };
    let _ = unsafe { RemoveFontMemResourceEx(handle) };
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tiny(inside: &str) -> Option<(Vec<u8>, u32, u32)> {
        let svg = format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10">{inside}</svg>"#);
        draw_svg(svg.as_bytes(), 200).map(|(raw, w, h, _)| (raw, w, h))
    }

    #[test]
    fn draws_at_the_wanted_size() {
        let (raw, w, h) = tiny(r##"<rect width="10" height="10" fill="#f00"/>"##).unwrap();
        assert_eq!((w, h), (200, 100));
        // BGRA: rojo = (0, 0, 255, 255), esquina derecha transparente = 0.
        assert_eq!((raw[0..4].to_vec(), raw[199 * 4 + 3]), (vec![0, 0, 255, 255], 0));
        assert!(draw_svg(b"no es svg", 10).is_none());
    }

    #[test]
    fn never_reads_other_files() {
        let logo = concat!("file:///", env!("CARGO_MANIFEST_DIR"), "/logo.png").replace('\\', "/");
        for link in [logo.as_str(), &logo[8..], r"\\equipo\carpeta\a.png"] {
            let (raw, _, _) = tiny(&format!(r#"<image href="{link}" width="20" height="10"/>"#)).unwrap();
            assert!(raw.iter().all(|b| *b == 0));
        }
    }

    #[test]
    fn shows_a_font() {
        let (raw, _, _, _, name) = specimen(&std::fs::read(r"C:\Windows\Fonts\arial.ttf").unwrap(), 800).unwrap();
        assert_eq!(name, "Arial");
        assert!(raw.chunks_exact(4).filter(|p| p[0] < 80).count() > 2000);
        assert!(specimen(b"nada", 800).is_none());
    }
}
