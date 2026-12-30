//! Imágenes que Windows no sabe abrir: Photoshop (PSD/PSB), TGA, QOI, PPM/PGM/PBM y HDR.
//! Decodificadores propios, sin dependencias externas pesadas.

use crate::picture::Picture;

pub fn is_image(extension: &str) -> bool {
    matches!(extension, "psd" | "psb" | "tga" | "qoi" | "ppm" | "pgm" | "pbm" | "pnm" | "hdr")
}

/// La abre reducida para que ningún lado pase de `limit`.
pub fn open(path: &str, extension: &str, limit: u32) -> Option<Picture> {
    let bytes = std::fs::read(path).ok()?;
    match extension {
        "psd" | "psb" => photoshop(&bytes, limit),
        "qoi" => decode_qoi(&bytes).map(|p| fit(p, limit)),
        "tga" => decode_tga(&bytes).map(|p| fit(p, limit)),
        "ppm" | "pgm" | "pbm" | "pnm" => decode_pnm(&bytes).map(|p| fit(p, limit)),
        "hdr" => decode_hdr(&bytes).map(|p| fit(p, limit)),
        _ => None,
    }
}

fn premul(r: u8, g: u8, b: u8, a: u8) -> u32 {
    let (r, g, b, a) = (r as u32, g as u32, b as u32, a as u32);
    let part = |c: u32| (c * a + 127) / 255;
    a << 24 | part(r) << 16 | part(g) << 8 | part(b)
}

fn fit(pic: Picture, limit: u32) -> Picture {
    let limit = limit.max(1) as usize;
    if pic.width.max(pic.height) <= limit {
        return pic;
    }
    let step = pic.width.max(pic.height).div_ceil(limit);
    let (w, h) = (pic.width.div_ceil(step), pic.height.div_ceil(step));
    let mut pixels = Vec::with_capacity(w * h);
    for ty in 0..h {
        let y0 = ty * step;
        let y1 = (y0 + step).min(pic.height);
        for tx in 0..w {
            let x0 = tx * step;
            let x1 = (x0 + step).min(pic.width);
            let (mut a, mut r, mut g, mut b, mut n) = (0u32, 0u32, 0u32, 0u32, 0u32);
            for y in y0..y1 {
                for x in x0..x1 {
                    let p = pic.pixels[y * pic.width + x];
                    a += p >> 24;
                    r += (p >> 16) & 0xFF;
                    g += (p >> 8) & 0xFF;
                    b += p & 0xFF;
                    n += 1;
                }
            }
            pixels.push((a / n) << 24 | (r / n) << 16 | (g / n) << 8 | (b / n));
        }
    }
    Picture { width: w, height: h, pixels, original: pic.original }
}

/// Decodificador QOI (Quite OK Image) completo.
fn decode_qoi(data: &[u8]) -> Option<Picture> {
    if data.len() < 22 || &data[0..4] != b"qoif" {
        return None;
    }
    let width = u32::from_be_bytes(data[4..8].try_into().ok()?) as usize;
    let height = u32::from_be_bytes(data[8..12].try_into().ok()?) as usize;
    let total = width.checked_mul(height)?;
    if width == 0 || height == 0 || total > 64_000_000 {
        return None;
    }
    let mut index = [[0u8; 4]; 64];
    let mut px = [0u8, 0, 0, 255];
    let mut pixels = Vec::with_capacity(total);
    let mut pos = 14usize;
    let end = data.len().saturating_sub(8);
    let mut run = 0usize;
    while pixels.len() < total {
        if run > 0 {
            run -= 1;
        } else if pos < end {
            let b1 = data[pos];
            pos += 1;
            if b1 == 0xFE {
                if pos + 3 > end {
                    return None;
                }
                px[0] = data[pos];
                px[1] = data[pos + 1];
                px[2] = data[pos + 2];
                pos += 3;
            } else if b1 == 0xFF {
                if pos + 4 > end {
                    return None;
                }
                px.copy_from_slice(&data[pos..pos + 4]);
                pos += 4;
            } else if (b1 & 0xC0) == 0x00 {
                px = index[(b1 & 0x3F) as usize];
            } else if (b1 & 0xC0) == 0x40 {
                px[0] = px[0].wrapping_add(((b1 >> 4) & 0x03).wrapping_sub(2));
                px[1] = px[1].wrapping_add(((b1 >> 2) & 0x03).wrapping_sub(2));
                px[2] = px[2].wrapping_add((b1 & 0x03).wrapping_sub(2));
            } else if (b1 & 0xC0) == 0x80 {
                if pos >= end {
                    return None;
                }
                let b2 = data[pos];
                pos += 1;
                let vg = (b1 & 0x3F).wrapping_sub(32);
                px[0] = px[0].wrapping_add(vg.wrapping_sub(8).wrapping_add((b2 >> 4) & 0x0F));
                px[1] = px[1].wrapping_add(vg);
                px[2] = px[2].wrapping_add(vg.wrapping_sub(8).wrapping_add(b2 & 0x0F));
            } else {
                run = (b1 & 0x3F) as usize;
            }
            let hash = (px[0] as usize * 3 + px[1] as usize * 5 + px[2] as usize * 7 + px[3] as usize * 11) % 64;
            index[hash] = px;
        } else {
            break;
        }
        pixels.push(premul(px[0], px[1], px[2], px[3]));
    }
    if pixels.len() != total {
        return None;
    }
    Some(Picture { width, height, pixels, original: (width as u32, height as u32) })
}

/// Decodificador TGA (sin comprimir y RLE: 24/32-bit RGB/RGBA y 8-bit gris).
fn decode_tga(data: &[u8]) -> Option<Picture> {
    if data.len() < 18 {
        return None;
    }
    let id_len = data[0] as usize;
    let color_map = data[1];
    let kind = data[2];
    let width = u16::from_le_bytes([data[12], data[13]]) as usize;
    let height = u16::from_le_bytes([data[14], data[15]]) as usize;
    let bpp = data[16];
    let desc = data[17];
    let total = width.checked_mul(height)?;
    if color_map != 0 || width == 0 || height == 0 || total > 64_000_000 {
        return None;
    }
    let rle = matches!(kind, 10 | 11);
    let grey = matches!(kind, 3 | 11);
    if !matches!(kind, 2 | 3 | 10 | 11) {
        return None;
    }
    let step = match (grey, bpp) {
        (true, 8) => 1usize,
        (false, 24) => 3,
        (false, 32) => 4,
        _ => return None,
    };
    let mut pos = 18 + id_len;
    let read_px = |p: &[u8]| -> u32 {
        match step {
            1 => premul(p[0], p[0], p[0], 255),
            3 => premul(p[2], p[1], p[0], 255),
            _ => premul(p[2], p[1], p[0], p[3]),
        }
    };
    let mut raw = Vec::with_capacity(total);
    if !rle {
        if pos + total * step > data.len() {
            return None;
        }
        for chunk in data[pos..pos + total * step].chunks_exact(step) {
            raw.push(read_px(chunk));
        }
    } else {
        while raw.len() < total && pos < data.len() {
            let hdr = data[pos];
            pos += 1;
            let count = ((hdr & 0x7F) as usize + 1).min(total - raw.len());
            if hdr & 0x80 != 0 {
                if pos + step > data.len() {
                    return None;
                }
                let px = read_px(&data[pos..pos + step]);
                pos += step;
                raw.resize(raw.len() + count, px);
            } else {
                if pos + count * step > data.len() {
                    return None;
                }
                for chunk in data[pos..pos + count * step].chunks_exact(step) {
                    raw.push(read_px(chunk));
                }
                pos += count * step;
            }
        }
    }
    if raw.len() != total {
        return None;
    }
    let top_down = desc & 0x20 != 0;
    let pixels = if top_down {
        raw
    } else {
        let mut flipped = Vec::with_capacity(total);
        for y in (0..height).rev() {
            flipped.extend_from_slice(&raw[y * width..(y + 1) * width]);
        }
        flipped
    };
    Some(Picture { width, height, pixels, original: (width as u32, height as u32) })
}

/// Decodificador PNM (P1–P6: PBM, PGM, PPM).
fn decode_pnm(data: &[u8]) -> Option<Picture> {
    if data.len() < 4 || data[0] != b'P' {
        return None;
    }
    let magic = data[1];
    if !(b'1'..=b'6').contains(&magic) {
        return None;
    }
    let mut pos = 2usize;
    let next_num = |pos: &mut usize| -> Option<usize> {
        loop {
            while *pos < data.len() && data[*pos].is_ascii_whitespace() {
                *pos += 1;
            }
            if *pos < data.len() && data[*pos] == b'#' {
                while *pos < data.len() && data[*pos] != b'\n' {
                    *pos += 1;
                }
                continue;
            }
            break;
        }
        let start = *pos;
        while *pos < data.len() && data[*pos].is_ascii_digit() {
            *pos += 1;
        }
        std::str::from_utf8(&data[start..*pos]).ok()?.parse().ok()
    };
    let width = next_num(&mut pos)?;
    let height = next_num(&mut pos)?;
    let total = width.checked_mul(height)?;
    if width == 0 || height == 0 || total > 64_000_000 {
        return None;
    }
    let maxval = if matches!(magic, b'1' | b'4') { 1 } else { next_num(&mut pos)? };
    if maxval == 0 || maxval > 65535 {
        return None;
    }
    let scale = |v: usize| ((v * 255) / maxval).min(255) as u8;
    let mut pixels = Vec::with_capacity(total);
    match magic {
        b'1' | b'2' => {
            for _ in 0..total {
                let v = next_num(&mut pos)?;
                let g = if magic == b'1' { if v == 0 { 255 } else { 0 } } else { scale(v) };
                pixels.push(premul(g, g, g, 255));
            }
        }
        b'3' => {
            for _ in 0..total {
                let (r, g, b) = (scale(next_num(&mut pos)?), scale(next_num(&mut pos)?), scale(next_num(&mut pos)?));
                pixels.push(premul(r, g, b, 255));
            }
        }
        b'4' | b'5' | b'6' => {
            if pos < data.len() && data[pos].is_ascii_whitespace() {
                pos += 1;
            }
            let body = &data[pos..];
            if magic == b'4' {
                let row_bytes = width.div_ceil(8);
                if body.len() < row_bytes * height {
                    return None;
                }
                for y in 0..height {
                    for x in 0..width {
                        let bit = (body[y * row_bytes + x / 8] >> (7 - (x % 8))) & 1;
                        let g = if bit == 0 { 255 } else { 0 };
                        pixels.push(premul(g, g, g, 255));
                    }
                }
            } else {
                let channels = if magic == b'5' { 1 } else { 3 };
                let wide = if maxval > 255 { 2 } else { 1 };
                if body.len() < total * channels * wide {
                    return None;
                }
                let mut i = 0;
                for _ in 0..total {
                    let read_c = |i: &mut usize| -> u8 {
                        let v = if wide == 1 { body[*i] as usize } else { u16::from_be_bytes([body[*i], body[*i + 1]]) as usize };
                        *i += wide;
                        scale(v)
                    };
                    if channels == 1 {
                        let g = read_c(&mut i);
                        pixels.push(premul(g, g, g, 255));
                    } else {
                        let (r, g, b) = (read_c(&mut i), read_c(&mut i), read_c(&mut i));
                        pixels.push(premul(r, g, b, 255));
                    }
                }
            }
        }
        _ => return None,
    }
    Some(Picture { width, height, pixels, original: (width as u32, height as u32) })
}

/// Decodificador Radiance HDR (RGBE + RLE moderno) con mapeo de tono simple.
fn decode_hdr(data: &[u8]) -> Option<Picture> {
    if !data.starts_with(b"#?RADIANCE") && !data.starts_with(b"#?RGBE") {
        return None;
    }
    let header_end = data.windows(2).position(|w| w == b"\n\n")? + 2;
    let rest = &data[header_end..];
    let nl = rest.iter().position(|&b| b == b'\n')?;
    let dim = std::str::from_utf8(&rest[..nl]).ok()?;
    let parts: Vec<&str> = dim.split_whitespace().collect();
    if parts.len() != 4 || parts[0] != "-Y" || parts[2] != "+X" {
        return None;
    }
    let height: usize = parts[1].parse().ok()?;
    let width: usize = parts[3].parse().ok()?;
    let total = width.checked_mul(height)?;
    if width == 0 || height == 0 || total > 64_000_000 {
        return None;
    }
    let mut pos = header_end + nl + 1;
    let mut scan = vec![0u8; width * 4];
    let mut pixels = Vec::with_capacity(total);
    let tone = |c: u8, e: u8| -> u8 {
        if e == 0 {
            return 0;
        }
        let v = (c as f32 + 0.5) * 2.0f32.powi(e as i32 - 136);
        let mapped = (v / (1.0 + v)).powf(1.0 / 2.2);
        (mapped.clamp(0.0, 1.0) * 255.0) as u8
    };
    for _ in 0..height {
        if pos + 4 <= data.len() && data[pos] == 2 && data[pos + 1] == 2 && u16::from_be_bytes([data[pos + 2], data[pos + 3]]) as usize == width {
            pos += 4;
            for ch in 0..4 {
                let mut x = 0;
                while x < width {
                    if pos >= data.len() {
                        return None;
                    }
                    let code = data[pos];
                    pos += 1;
                    if code > 128 {
                        let count = (code as usize - 128).min(width - x);
                        if pos >= data.len() {
                            return None;
                        }
                        let val = data[pos];
                        pos += 1;
                        for k in 0..count {
                            scan[(x + k) * 4 + ch] = val;
                        }
                        x += count;
                    } else {
                        let count = (code as usize).min(width - x);
                        if pos + count > data.len() {
                            return None;
                        }
                        for k in 0..count {
                            scan[(x + k) * 4 + ch] = data[pos + k];
                        }
                        pos += count;
                        x += count;
                    }
                }
            }
        } else {
            if pos + width * 4 > data.len() {
                return None;
            }
            scan.copy_from_slice(&data[pos..pos + width * 4]);
            pos += width * 4;
        }
        for p in scan.chunks_exact(4) {
            pixels.push(premul(tone(p[0], p[3]), tone(p[1], p[3]), tone(p[2], p[3]), 255));
        }
    }
    Some(Picture { width, height, pixels, original: (width as u32, height as u32) })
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
