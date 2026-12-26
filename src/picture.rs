//! Fotos y miniaturas. Se leen con los códecs y las extensiones instaladas en Windows, siempre fuera de la ventana.

use std::{ffi::c_void, mem::size_of, os::windows::fs::MetadataExt};

use windows::{
    Win32::{
        Foundation::{GENERIC_READ, SIZE},
        Graphics::{
            Gdi::{BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDIBits, GetObjectW, HBITMAP},
            Imaging::*,
        },
        System::{
            Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IStream, StructuredStorage::PROPVARIANT},
            Variant::VT_UI2,
        },
        UI::Shell::{IShellItemImageFactory, SHCreateItemFromParsingName, SHCreateMemStream, SIIGBF, SIIGBF_INCACHEONLY, SIIGBF_RESIZETOFIT, SIIGBF_THUMBNAILONLY},
    },
    core::{Error, HSTRING, Result, w},
};

use rayon::prelude::*;

use crate::{raster, vector};

/// Píxeles BGRA con el color ya multiplicado por su transparencia.
#[derive(Clone, Default)]
pub struct Picture {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u32>,
    /// Medidas del original, que puede ser mayor.
    pub original: (u32, u32),
}

impl Picture {
    /// La pone sobre un fondo liso (en orden BGR de Windows, 0x00BBGGRR).
    pub fn flatten(&mut self, back: u32) {
        let back = [(back >> 16) & 0xFF, (back >> 8) & 0xFF, back & 0xFF];
        let blend = |chunk: &mut [u32]| {
            for pixel in chunk {
                let p = *pixel;
                let rest = 255 - (p >> 24);
                if rest == 0 {
                    continue;
                }
                let b = ((p & 0xFF) + back[0] * rest / 255).min(255);
                let g = (((p >> 8) & 0xFF) + back[1] * rest / 255).min(255);
                let r = (((p >> 16) & 0xFF) + back[2] * rest / 255).min(255);
                *pixel = 0xFF00_0000 | b | (g << 8) | (r << 16);
            }
        };
        if self.pixels.len() >= 131_072 {
            self.pixels.par_chunks_mut(65_536).for_each(blend);
        } else {
            blend(&mut self.pixels);
        }
    }

    /// A la mitad, promediando de cuatro en cuatro.
    pub fn half(&self) -> Picture {
        let mean = |a: u32, b: u32| (((a ^ b) & 0xFEFE_FEFE) >> 1) + (a & b);
        let (width, height) = (self.width / 2, self.height / 2);
        let total = width * height;
        let mut pixels = Vec::with_capacity(total);
        if total > 0 {
            pixels.spare_capacity_mut()[..total].par_chunks_mut(width).enumerate().for_each(|(y, row)| {
                let (up, down) = (&self.pixels[y * 2 * self.width..], &self.pixels[(y * 2 + 1) * self.width..]);
                for ((out, a), b) in row.iter_mut().zip(up.chunks_exact(2)).zip(down.chunks_exact(2)) {
                    out.write(mean(mean(a[0], a[1]), mean(b[0], b[1])));
                }
            });
            // SAFETY: todas las `total` posiciones fueron escritas arriba.
            unsafe { pixels.set_len(total) };
        }
        Picture { width, height, pixels, original: self.original }
    }

    /// El fondo sobre el que se distingue: un dibujo negro sin fondo no se vería en el tema oscuro, ni uno blanco en el claro.
    pub fn legible(&self, back: u32) -> u32 {
        let light = |r: u32, g: u32, b: u32| (r * 299 + g * 587 + b * 114) as f64 / 255_000.0;
        let (mut sum, mut weight) = (0.0, 0.0);
        for pixel in self.pixels.iter().step_by(self.pixels.len() / 20_000 + 1) {
            sum += light((pixel >> 16) & 0xFF, (pixel >> 8) & 0xFF, pixel & 0xFF);
            weight += (pixel >> 24) as f64 / 255.0;
        }
        let seen = self.pixels.len().div_ceil(self.pixels.len() / 20_000 + 1) as f64;
        // Opaca, o vacía: da igual.
        if weight > seen * 0.98 || weight == 0.0 {
            return back;
        }
        let behind = light(back & 0xFF, (back >> 8) & 0xFF, (back >> 16) & 0xFF);
        match sum / weight {
            own if (own - behind).abs() > 0.25 => back,
            _ if behind < 0.5 => 0xF3_F3F3,
            _ => 0x20_2020,
        }
    }

    /// Endereza según la orientación que anotó la cámara (EXIF, de 1 a 8).
    fn turn(self, orientation: u16) -> Picture {
        if !(2..=8).contains(&orientation) {
            return self;
        }
        let (w, h) = (self.width, self.height);
        let (width, height) = if orientation >= 5 { (h, w) } else { (w, h) };
        let mut pixels = Vec::with_capacity(self.pixels.len());
        for y in 0..height {
            for x in 0..width {
                let (sx, sy) = match orientation {
                    2 => (w - 1 - x, y),
                    3 => (w - 1 - x, h - 1 - y),
                    4 => (x, h - 1 - y),
                    5 => (y, x),
                    6 => (y, h - 1 - x),
                    7 => (w - 1 - y, h - 1 - x),
                    _ => (w - 1 - y, x),
                };
                pixels.push(self.pixels[sy * w + sx]);
            }
        }
        let original = if orientation >= 5 { (self.original.1, self.original.0) } else { self.original };
        Picture { width, height, pixels, original }
    }
}

pub fn is_photo(extension: &str) -> bool {
    matches!(
        extension,
        "jpg" | "jpeg" | "jpe" | "jfif" | "png" | "gif" | "bmp" | "dib" | "tif" | "tiff" | "webp" | "ico" | "heic" | "heif" | "avif" | "jxl" | "jxr"
            | "dng" | "cr2" | "cr3" | "nef" | "arw" | "orf" | "rw2" | "raf" | "pef" | "srw" | "nrw" | "dds" | "wdp" | "hdp"
    )
}

/// Abre una foto, reducida para que ningún lado pase de `limit`.
pub fn photo(path: &str, limit: u32) -> Result<Picture> {
    unsafe {
        let factory: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let decoder = factory.CreateDecoderFromFilename(&HSTRING::from(path), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand)?;
        decode(&factory, &decoder, limit)
    }
}

/// Una foto en pequeño. Si trae dentro su propia miniatura, basta con el principio del archivo: en un disco mecánico es
/// la diferencia entre leer unos KB o la foto entera.
fn photo_small(path: &str, side: u32) -> Result<Picture> {
    unsafe {
        let factory: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let decoder = factory.CreateDecoderFromFilename(&HSTRING::from(path), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand)?;
        match carried(&factory, &decoder, side) {
            Some(ready) => Ok(ready),
            None => decode(&factory, &decoder, side),
        }
    }
}

/// La miniatura que trae la foto, si da la talla y tiene su misma forma: algunas llevan bandas negras o están recortadas.
unsafe fn carried(factory: &IWICImagingFactory, decoder: &IWICBitmapDecoder, side: u32) -> Option<Picture> {
    unsafe {
        let frame = decoder.GetFrame(0).ok()?;
        let (mut whole, mut own) = ((0, 0), (0, 0));
        frame.GetSize(&mut whole.0, &mut whole.1).ok()?;
        let thumb = frame.GetThumbnail().ok()?;
        thumb.GetSize(&mut own.0, &mut own.1).ok()?;
        let (one, other) = (own.0 as u64 * whole.1 as u64, own.1 as u64 * whole.0 as u64);
        if own.0.max(own.1) < side || one.abs_diff(other) * 50 > one.max(other) {
            return None;
        }
        let mut picture = paint(factory, &thumb, own, side).ok()?;
        picture.original = whole;
        Some(picture.turn(orientation(&frame)))
    }
}

/// Lo mismo con una imagen que ya está en memoria, como las de un documento.
pub fn photo_in(bytes: &[u8], limit: u32) -> Result<Picture> {
    photo_from(&unsafe { SHCreateMemStream(Some(bytes)) }.ok_or_else(Error::empty)?, limit)
}

/// Una imagen de un documento, aún sin descomprimir.
pub struct Raw {
    pub bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

impl Raw {
    /// `None` si no es una imagen que Windows sepa leer.
    pub fn new(bytes: Vec<u8>) -> Option<Raw> {
        let (width, height) = unsafe {
            let factory: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
            let decoder = factory.CreateDecoderFromStream(&SHCreateMemStream(Some(&bytes))?, std::ptr::null(), WICDecodeMetadataCacheOnDemand).ok()?;
            let (mut width, mut height) = (0, 0);
            decoder.GetFrame(0).ok()?.GetSize(&mut width, &mut height).ok()?;
            (width, height)
        };
        (width > 0 && height > 0).then_some(Raw { bytes, width, height })
    }

    /// Descomprimida, con sus copias a la mitad, al cuarto…: reducir una grande cada vez que se pinta sería lento.
    pub fn levels(&self) -> Vec<Picture> {
        let mut levels: Vec<Picture> = photo_in(&self.bytes, 1600).into_iter().collect();
        while let Some(last) = levels.last().filter(|p| p.width.min(p.height) > 60) {
            let next = last.half();
            levels.push(next);
        }
        levels
    }

    /// Varias a la vez, cada una en su hilo.
    pub fn open_all(images: &[Raw], wanted: &[usize]) -> Vec<(usize, Vec<Picture>)> {
        let next = std::sync::atomic::AtomicUsize::new(0);
        let work = || {
            crate::shell::start();
            std::iter::from_fn(|| wanted.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)))
                .filter_map(|i| Some((*i, std::panic::catch_unwind(|| images[*i].levels()).ok()?)))
                .collect::<Vec<_>>()
        };
        let count = std::thread::available_parallelism().map_or(2, |n| n.get()).min(wanted.len()).min(8);
        std::thread::scope(|s| (0..count).map(|_| s.spawn(work)).collect::<Vec<_>>().into_iter().flat_map(|t| t.join().unwrap_or_default()).collect())
    }
}

pub fn photo_from(stream: &IStream, limit: u32) -> Result<Picture> {
    unsafe {
        let factory: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let decoder = factory.CreateDecoderFromStream(stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)?;
        decode(&factory, &decoder, limit)
    }
}

unsafe fn decode(factory: &IWICImagingFactory, decoder: &IWICBitmapDecoder, limit: u32) -> Result<Picture> {
    unsafe {
        let frame = decoder.GetFrame(0)?;
        let mut original = (0, 0);
        frame.GetSize(&mut original.0, &mut original.1)?;
        Ok(paint(factory, &frame, original, limit)?.turn(orientation(&frame)))
    }
}

/// Cómo se sostuvo la cámara.
unsafe fn orientation(frame: &IWICBitmapFrameDecode) -> u16 {
    unsafe {
        let mut orientation = PROPVARIANT::default();
        let read = frame.GetMetadataQueryReader().and_then(|r| r.GetMetadataByName(w!("System.Photo.Orientation"), &mut orientation));
        let inner = &orientation.Anonymous.Anonymous;
        if read.is_ok() && inner.vt == VT_UI2 { inner.Anonymous.uiVal } else { 1 }
    }
}

unsafe fn paint(factory: &IWICImagingFactory, source: &IWICBitmapSource, original: (u32, u32), limit: u32) -> Result<Picture> {
    unsafe {
        let largest = original.0.max(original.1);
        if largest == 0 {
            return Err(Error::empty());
        }
        let shrink = |side: u32| if largest > limit { (side as u64 * limit as u64 / largest as u64).max(1) as u32 } else { side };
        let (width, height) = (shrink(original.0), shrink(original.1));
        let scaler = factory.CreateBitmapScaler()?;
        scaler.Initialize(source, width, height, WICBitmapInterpolationModeFant)?;
        let converter = factory.CreateFormatConverter()?;
        converter.Initialize(&scaler, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;
        let mut pixels = vec![0u32; width as usize * height as usize];
        let bytes = std::slice::from_raw_parts_mut(pixels.as_mut_ptr().cast::<u8>(), pixels.len() * 4);
        converter.CopyPixels(std::ptr::null(), width * 4, bytes)?;
        Ok(Picture { width: width as usize, height: height as usize, pixels, original })
    }
}

/// Miniatura de cualquier archivo, con las extensiones de Windows. Si no tiene y `or_icon`, su icono grande.
pub fn thumbnail(path: &str, side: i32, or_icon: bool) -> Result<Picture> {
    thumbnail_as(path, side, if or_icon { SIIGBF_RESIZETOFIT } else { SIIGBF_THUMBNAILONLY })
}

fn thumbnail_as(path: &str, side: i32, how: SIIGBF) -> Result<Picture> {
    unsafe {
        let item: IShellItemImageFactory = SHCreateItemFromParsingName(&HSTRING::from(path), None)?;
        let bitmap = item.GetImage(SIZE { cx: side, cy: side }, SIIGBF_RESIZETOFIT | how)?;
        let picture = pixels_of(bitmap);
        let _ = DeleteObject(bitmap.into());
        picture.ok_or_else(Error::empty)
    }
}

/// La miniatura de la cuadrícula: la propia en lo que Windows no sabe dibujar, y si no, la suya.
/// Dice también si convendría que Windows la guardara: la propia de una foto es más rápida la primera vez, pero no se conserva.
pub fn small(path: &str, side: i32) -> (Picture, bool) {
    let extension = path.rsplit_once('.').map(|e| e.1.to_lowercase()).unwrap_or_default();
    let own = || {
        let meta = std::fs::metadata(path).ok()?;
        // Ni lo enorme ni lo que está solo en la nube.
        if meta.len() > 32 << 20 || meta.file_attributes() & 0x40_0000 != 0 {
            return None;
        }
        if vector::is_drawing(&extension) {
            let mut drawn = vector::drawing(&std::fs::read(path).ok()?, side as u32)?;
            let back = drawn.legible(0x19_1919);
            if back != 0x19_1919 {
                drawn.flatten(back);
            }
            return Some(drawn);
        }
        raster::open(path, &extension, side as u32)
    };
    let mine = vector::is_drawing(&extension) || raster::is_image(&extension);
    // Un archivo que rompa un lector se queda con su icono.
    if let Some(own) = if mine { std::panic::catch_unwind(own).ok().flatten() } else { None } {
        return (own, false);
    }
    // Las cámaras y los móviles hacen JPEG; en los demás la diferencia es pequeña.
    if matches!(extension.as_str(), "jpg" | "jpeg") && std::fs::metadata(path).is_ok_and(|m| m.file_attributes() & 0x40_0000 == 0) {
        if let Ok(ready) = thumbnail_as(path, side, SIIGBF_THUMBNAILONLY | SIIGBF_INCACHEONLY) {
            return (ready, false);
        }
        if let Ok(own) = photo_small(path, side as u32) {
            return (own, true);
        }
    }
    (thumbnail(path, side, true).unwrap_or_default(), false)
}

/// Windows entrega unas miniaturas sin transparencia, otras con el color ya multiplicado por ella y otras no.
fn settle_alpha(pixels: &mut [u32]) {
    let channels = |p: u32| [p & 0xFF, (p >> 8) & 0xFF, (p >> 16) & 0xFF];
    if pixels.iter().all(|p| p >> 24 == 0) {
        pixels.iter_mut().for_each(|p| *p |= 0xFF00_0000);
    } else if pixels.iter().any(|p| channels(*p).iter().any(|c| *c > p >> 24)) {
        for pixel in pixels {
            let alpha = *pixel >> 24;
            let [b, g, r] = channels(*pixel).map(|c| (c * alpha + 127) / 255);
            *pixel = alpha << 24 | r << 16 | g << 8 | b;
        }
    }
}

unsafe fn pixels_of(bitmap: HBITMAP) -> Option<Picture> {
    unsafe {
        let mut shape = BITMAP::default();
        if GetObjectW(bitmap.into(), size_of::<BITMAP>() as i32, Some((&raw mut shape).cast::<c_void>())) == 0 {
            return None;
        }
        let (width, height) = (shape.bmWidth, shape.bmHeight.abs());
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut pixels = vec![0u32; (width * height) as usize];
        let dc = CreateCompatibleDC(None);
        let lines = GetDIBits(dc, bitmap, 0, height as u32, Some(pixels.as_mut_ptr().cast()), &mut info, DIB_RGB_COLORS);
        let _ = DeleteDC(dc);
        settle_alpha(&mut pixels);
        (lines != 0).then_some(Picture { width: width as usize, height: height as usize, pixels, original: (width as u32, height as u32) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turns_photos_like_the_camera_says() {
        // 1 2 3
        // 4 5 6
        let turned = |o| {
            let p = Picture { width: 3, height: 2, pixels: vec![1, 2, 3, 4, 5, 6], original: (3, 2) }.turn(o);
            (p.width, p.pixels)
        };
        assert_eq!(turned(1), (3, vec![1, 2, 3, 4, 5, 6]));
        assert_eq!(turned(2), (3, vec![3, 2, 1, 6, 5, 4]));
        assert_eq!(turned(3), (3, vec![6, 5, 4, 3, 2, 1]));
        assert_eq!(turned(4), (3, vec![4, 5, 6, 1, 2, 3]));
        assert_eq!(turned(5), (2, vec![1, 4, 2, 5, 3, 6]));
        assert_eq!(turned(6), (2, vec![4, 1, 5, 2, 6, 3]));
        assert_eq!(turned(7), (2, vec![6, 3, 5, 2, 4, 1]));
        assert_eq!(turned(8), (2, vec![3, 6, 2, 5, 1, 4]));
    }

    #[test]
    fn opens_photos_and_thumbnails() {
        crate::shell::start();
        let icon = concat!(env!("CARGO_MANIFEST_DIR"), r"\assets\rastro.ico");
        let photo = photo(icon, 16).unwrap();
        assert!(photo.width <= 16 && photo.pixels.len() == photo.width * photo.height);
        assert!(super::photo(concat!(env!("CARGO_MANIFEST_DIR"), r"\Cargo.toml"), 16).is_err());
        assert!(thumbnail(r"C:\Windows", 48, true).unwrap().pixels.iter().any(|p| p >> 24 != 0));
    }

    #[test]
    fn uses_the_thumbnail_inside_the_photo() {
        crate::shell::start();
        let small = |name: &str, side| photo_small(&format!(r"{}\src\picture\{name}.jpg", env!("CARGO_MANIFEST_DIR")), side).unwrap();
        // La foto es roja y su miniatura verde: así se sabe cuál se ha usado.
        let green = |p: &Picture| (p.pixels[p.pixels.len() / 2] >> 8 & 0xFF) > 100;
        let turned = small("con-miniatura", 96);
        assert!(green(&turned) && (turned.width, turned.height, turned.original) == (72, 96, (300, 400)), "{:?}", (turned.width, turned.height, turned.original));
        assert!(!green(&small("con-miniatura", 192)));
        assert!(!green(&small("con-bandas", 96)));
    }

    #[test]
    fn understands_every_kind_of_transparency() {
        let settled = |mut p: Vec<u32>| {
            settle_alpha(&mut p);
            p
        };
        assert_eq!(settled(vec![0x0011_2233, 0]), [0xFF11_2233, 0xFF00_0000]);
        assert_eq!(settled(vec![0x8040_2010, 0]), [0x8040_2010, 0]);
        assert_eq!(settled(vec![0x80FF_0000, 0xFF10_2030]), [0x8080_0000, 0xFF10_2030]);
    }

    #[test]
    fn halves_by_averaging() {
        let p = Picture { width: 3, height: 2, pixels: vec![0xFF00_0000, 0xFF20_4060, 9, 0xFF20_4060, 0xFF40_80C0, 9], original: (3, 2) }.half();
        assert_eq!((p.width, p.height, p.pixels), (1, 1, vec![0xFF20_4060]));
        assert!(Picture { width: 1, height: 1, pixels: vec![1], original: (1, 1) }.half().pixels.is_empty());
    }

    #[test]
    fn dark_drawings_get_a_light_background() {
        let on = |pixel: u32, back| Picture { width: 2, height: 1, pixels: vec![pixel, 0], original: (2, 1) }.legible(back);
        assert_eq!((on(0xFF00_0000, 0x19_1919), on(0xFFFF_FFFF, 0x19_1919)), (0xF3_F3F3, 0x19_1919));
        assert_eq!((on(0xFF00_0000, 0xFF_FFFF), on(0xFFFF_FFFF, 0xFF_FFFF)), (0xFF_FFFF, 0x20_2020));
        assert_eq!(on(0, 0x19_1919), 0x19_1919);
    }

    #[test]
    fn flattens_over_the_background() {
        let mut p = Picture { width: 3, height: 1, pixels: vec![0, 0xFF11_2233, 0x8000_0080], original: (3, 1) };
        p.flatten(0x0030_2010);
        assert_eq!(p.pixels[..2], [0xFF10_2030, 0xFF11_2233]);
        assert_eq!(p.pixels[2] >> 24, 0xFF);
    }
}
