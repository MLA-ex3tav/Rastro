//! Fotos y miniaturas. Se leen con los códecs y las extensiones instaladas en Windows, siempre fuera de la ventana.

use std::{ffi::c_void, mem::size_of};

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
        UI::Shell::{IShellItemImageFactory, SHCreateItemFromParsingName, SHCreateMemStream, SIIGBF, SIIGBF_RESIZETOFIT, SIIGBF_THUMBNAILONLY},
    },
    core::{Error, HSTRING, Result, w},
};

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
        for pixel in &mut self.pixels {
            let rest = 255 - (*pixel >> 24);
            if rest == 0 {
                continue;
            }
            let part = |shift: u32, back: u32| (((*pixel >> shift) & 0xFF) + back * rest / 255).min(255) << shift;
            *pixel = 0xFF00_0000 | part(0, back[0]) | part(8, back[1]) | part(16, back[2]);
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
            | "dng" | "cr2" | "cr3" | "nef" | "arw" | "orf" | "rw2" | "raf"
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

/// Lo mismo con una imagen que ya está en memoria, como las de un documento.
pub fn photo_in(bytes: &[u8], limit: u32) -> Result<Picture> {
    photo_from(&unsafe { SHCreateMemStream(Some(bytes)) }.ok_or_else(Error::empty)?, limit)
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
        let largest = original.0.max(original.1);
        if largest == 0 {
            return Err(Error::empty());
        }
        let shrink = |side: u32| if largest > limit { (side as u64 * limit as u64 / largest as u64).max(1) as u32 } else { side };
        let (width, height) = (shrink(original.0), shrink(original.1));
        let scaler = factory.CreateBitmapScaler()?;
        scaler.Initialize(&frame, width, height, WICBitmapInterpolationModeFant)?;
        let converter = factory.CreateFormatConverter()?;
        converter.Initialize(&scaler, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;
        let mut pixels = vec![0u32; width as usize * height as usize];
        let bytes = std::slice::from_raw_parts_mut(pixels.as_mut_ptr().cast::<u8>(), pixels.len() * 4);
        converter.CopyPixels(std::ptr::null(), width * 4, bytes)?;

        let mut orientation = PROPVARIANT::default();
        let read = frame.GetMetadataQueryReader().and_then(|r| r.GetMetadataByName(w!("System.Photo.Orientation"), &mut orientation));
        let inner = &orientation.Anonymous.Anonymous;
        let orientation = if read.is_ok() && inner.vt == VT_UI2 { inner.Anonymous.uiVal } else { 1 };
        Ok(Picture { width: width as usize, height: height as usize, pixels, original }.turn(orientation))
    }
}

/// Miniatura de cualquier archivo, con las extensiones de Windows. Si no tiene y `or_icon`, su icono grande.
pub fn thumbnail(path: &str, side: i32, or_icon: bool) -> Result<Picture> {
    unsafe {
        let item: IShellItemImageFactory = SHCreateItemFromParsingName(&HSTRING::from(path), None)?;
        let flags = SIIGBF(SIIGBF_RESIZETOFIT.0 | if or_icon { 0 } else { SIIGBF_THUMBNAILONLY.0 });
        let bitmap = item.GetImage(SIZE { cx: side, cy: side }, flags)?;
        let picture = pixels_of(bitmap);
        let _ = DeleteObject(bitmap.into());
        picture.ok_or_else(Error::empty)
    }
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
    fn flattens_over_the_background() {
        let mut p = Picture { width: 3, height: 1, pixels: vec![0, 0xFF11_2233, 0x8000_0080], original: (3, 1) };
        p.flatten(0x0030_2010);
        assert_eq!(p.pixels[..2], [0xFF10_2030, 0xFF11_2233]);
        assert_eq!(p.pixels[2] >> 24, 0xFF);
    }
}
