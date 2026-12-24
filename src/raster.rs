//! Imágenes que Windows no sabe abrir: Photoshop, TGA, QOI, PPM y HDR.

use std::{fs::File, io::BufReader};

use image::{ImageReader, Limits};

use crate::picture::Picture;

pub fn is_image(extension: &str) -> bool {
    matches!(extension, "psd" | "psb" | "tga" | "qoi" | "ppm" | "pgm" | "pbm" | "pnm" | "pam" | "hdr")
}

/// La abre reducida para que ningún lado pase de `limit`.
pub fn open(path: &str, extension: &str, limit: u32) -> Option<Picture> {
    if matches!(extension, "psd" | "psb") {
        return photoshop(&std::fs::read(path).ok()?, limit);
    }
    let mut reader = ImageReader::new(BufReader::new(File::open(path).ok()?));
    let mut limits = Limits::default();
    limits.max_alloc = Some(1 << 30);
    reader.limits(limits);
    reader.set_format(image::ImageFormat::from_extension(extension)?);
    let image = reader.decode().ok()?;
    let original = (image.width(), image.height());
    let image = if original.0.max(original.1) > limit { image.thumbnail(limit, limit) } else { image }.into_rgba8();
    let pixels = image
        .pixels()
        .map(|p| {
            let [r, g, b, a] = p.0.map(u32::from);
            let part = |c: u32| (c * a + 127) / 255;
            a << 24 | part(r) << 16 | part(g) << 8 | part(b)
        })
        .collect();
    Some(Picture { width: image.width() as usize, height: image.height() as usize, pixels, original })
}

struct Bytes<'a>(&'a [u8]);

impl<'a> Bytes<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, tail) = self.0.split_at_checked(n)?;
        self.0 = tail;
        Some(head)
    }

    fn number(&mut self, bytes: usize) -> Option<usize> {
        Some(self.take(bytes)?.iter().fold(0, |n, b| n << 8 | *b as usize))
    }
}

/// La imagen ya mezclada que Photoshop deja al final del archivo. Las capas no se leen.
fn photoshop(file: &[u8], limit: u32) -> Option<Picture> {
    let mut at = Bytes(file);
    if at.take(4)? != b"8BPS" {
        return None;
    }
    let big = at.number(2)? == 2;
    at.take(6)?;
    let (channels, height, width) = (at.number(2)?, at.number(4)?, at.number(4)?);
    let (depth, mode) = (at.number(2)?, at.number(2)?);
    let size = at.number(4)?;
    let palette = at.take(size)?;
    let size = at.number(4)?;
    at.take(size)?;
    let size = at.number(if big { 8 } else { 4 })?;
    at.take(size)?;
    let used = match mode {
        1 | 8 => 1,
        2 if palette.len() >= 768 => 1,
        3 => 3,
        4 => 4,
        _ => return None,
    };
    if channels < used || !matches!(depth, 8 | 16) || width == 0 || height == 0 || width.max(height) > 300_000 {
        return None;
    }
    let (wide, row) = (depth / 8, width.checked_mul(depth / 8)?);
    // Dónde empieza cada fila de cada canal.
    let packed = match at.number(2)? {
        0 => None,
        1 => {
            let digits = if big { 4 } else { 2 };
            let table = at.take(channels.checked_mul(height)?.checked_mul(digits)?)?;
            let mut from = 0usize;
            let mut starts = Vec::with_capacity(used * height + 1);
            for count in table.chunks_exact(digits).take(used * height) {
                starts.push(from);
                from += count.iter().fold(0, |n, b| n << 8 | *b as usize);
            }
            starts.push(from);
            Some(starts)
        }
        _ => return None,
    };
    let data = at.0;
    let step = width.max(height).div_ceil(limit.max(1) as usize);
    let (w, h) = (width.div_ceil(step), height.div_ceil(step));
    let mut sums = vec![[0u32; 4]; w];
    let mut pixels = Vec::with_capacity(w * h);
    let mut line = Vec::with_capacity(row);
    for top in (0..height).step_by(step) {
        sums.fill([0; 4]);
        let rows = top..(top + step).min(height);
        for y in rows.clone() {
            for channel in 0..used {
                let index = channel * height + y;
                line.clear();
                match &packed {
                    None => line.extend_from_slice(data.get(index * row..(index + 1) * row)?),
                    Some(starts) => unpack(data.get(starts[index]..starts[index + 1])?, row, &mut line),
                }
                line.resize(row, 0);
                for (x, value) in line.iter().step_by(wide).enumerate() {
                    let sum = &mut sums[x / step];
                    sum[channel] += *value as u32;
                }
            }
        }
        for (x, sum) in sums.iter().enumerate() {
            let count = (rows.len() * ((x + 1) * step).min(width).saturating_sub(x * step)).max(1) as u32;
            let [a, b, c, d] = sum.map(|s| s / count);
            let (r, g, b) = match mode {
                2 => {
                    let color = |plane: usize| palette[plane * 256 + a as usize] as u32;
                    (color(0), color(1), color(2))
                }
                3 => (a, b, c),
                // La tinta va guardada al revés: 255 es nada.
                4 => (a * d / 255, b * d / 255, c * d / 255),
                _ => (a, a, a),
            };
            pixels.push(0xFF00_0000 | r << 16 | g << 8 | b);
        }
    }
    Some(Picture { width: w, height: h, pixels, original: (width as u32, height as u32) })
}

/// PackBits: repeticiones y trozos tal cual.
fn unpack(mut from: &[u8], size: usize, to: &mut Vec<u8>) {
    while let [code, rest @ ..] = from
        && to.len() < size
    {
        let code = *code as i8 as isize;
        from = rest;
        if code >= 0 {
            let n = (code as usize + 1).min(from.len());
            to.extend_from_slice(&from[..n]);
            from = &from[n..];
        } else if code != -128
            && let [value, rest @ ..] = from
        {
            to.resize(to.len() + (1 - code) as usize, *value);
            from = rest;
        }
    }
    to.truncate(size);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn psd(mode: u8, channels: u8, body: &[u8]) -> Vec<u8> {
        let mut file = b"8BPS\0\x01\0\0\0\0\0\0\0".to_vec();
        file.extend([channels, 0, 0, 0, 2, 0, 0, 0, 3, 0, 8, 0, mode]);
        file.extend([0; 12]);
        file.extend(body);
        file
    }

    #[test]
    fn opens_photoshop() {
        // 3 × 2: rojo arriba, azul abajo, comprimido.
        let mut body = vec![0, 1];
        body.extend([0, 2].repeat(6));
        for value in [255, 0, 0, 0, 0, 255] {
            body.extend([(-2i8) as u8, value]);
        }
        let file = psd(3, 3, &body);
        let p = photoshop(&file, 100).unwrap();
        assert_eq!((p.width, p.height, p.pixels[0], p.pixels[5]), (3, 2, 0xFFFF_0000, 0xFF00_00FF));
        let small = photoshop(&file, 1).unwrap();
        assert_eq!((small.width, small.height, small.original), (1, 1, (3, 2)));
        // Cortado por cualquier sitio no se cuelga ni falla.
        for cut in 0..file.len() {
            assert!(photoshop(&file[..cut], 100).is_none());
        }
        let grey = photoshop(&psd(1, 1, &[0, 0, 10, 20, 30, 40, 50, 60]), 100).unwrap();
        assert_eq!(grey.pixels[4], 0xFF32_3232);
    }

    #[test]
    fn unpacks_runs() {
        let mut out = Vec::new();
        unpack(&[(-3i8) as u8, 7, 1, 8, 9, 128, 0, 5], 100, &mut out);
        assert_eq!(out, [7, 7, 7, 7, 8, 9, 5]);
    }
}
