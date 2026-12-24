//! Documentos ya compuestos en páginas: textos, recuadros e imágenes con su sitio, en píxeles de 96 ppp.
//! Aquí se miden, se reparten en líneas y se dibujan a cualquier tamaño.

use std::{cell::RefCell, collections::HashMap, ptr::null_mut, sync::Arc};

use windows_sys::Win32::{Foundation::*, Graphics::Gdi::*};

use crate::{
    folder::wide,
    picture::Picture,
    style::{Bitmap, fill},
};

pub const BLACK: u32 = 0;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Face {
    pub family: Arc<str>,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
}

#[derive(Clone, Debug)]
pub struct Style {
    pub face: Face,
    pub size: f32,
    pub color: u32,
    pub back: Option<u32>,
    /// Superíndice (1) o subíndice (-1).
    pub raised: i8,
}

impl Style {
    pub fn new(family: &str, size: f32) -> Style {
        Style { face: Face { family: family.into(), bold: false, italic: false, underline: false, strike: false }, size, color: BLACK, back: None, raised: 0 }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Area {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Shape {
    Box,
    Round,
    Oval,
    /// De esquina a esquina; `true` si sube.
    Line(bool),
}

#[derive(Clone, Debug)]
pub enum Item {
    /// `y` es la línea sobre la que se apoya la letra.
    Text { x: f32, y: f32, style: Style, text: String },
    Shape { area: Area, shape: Shape, fill: Option<u32>, line: Option<(u32, f32)> },
    Image { area: Area, index: usize },
}

impl Item {
    pub fn shift(&mut self, dx: f32, dy: f32) {
        match self {
            Item::Text { x, y, .. } => (*x, *y) = (*x + dx, *y + dy),
            Item::Shape { area, .. } | Item::Image { area, .. } => (area.x, area.y) = (area.x + dx, area.y + dy),
        }
    }
}

#[derive(Default)]
pub struct Page {
    pub width: f32,
    pub height: f32,
    pub items: Vec<Item>,
}

#[derive(Default)]
pub struct Document {
    pub pages: Vec<Page>,
    pub images: Vec<Picture>,
    /// "3 diapositivas".
    pub summary: String,
    /// Las hojas de cálculo no se encogen para caber a lo ancho.
    pub natural: bool,
}

/// Mide con letras muy grandes: así el reparto no depende del zoom.
pub struct Measure {
    dc: HDC,
    fonts: RefCell<HashMap<Face, (HFONT, f32, f32)>>,
}

const EM: i32 = 1000;

fn font_of(face: &Face, height: i32) -> HFONT {
    unsafe {
        CreateFontW(
            -height, 0, 0, 0, if face.bold { FW_BOLD } else { FW_NORMAL } as i32, face.italic as u32, face.underline as u32, face.strike as u32,
            DEFAULT_CHARSET as u32, OUT_DEFAULT_PRECIS as u32, CLIP_DEFAULT_PRECIS as u32, CLEARTYPE_QUALITY as u32, 0, wide(&face.family).as_ptr(),
        )
    }
}

impl Measure {
    pub fn new() -> Measure {
        Measure { dc: unsafe { CreateCompatibleDC(null_mut()) }, fonts: RefCell::default() }
    }

    /// Elige la letra y devuelve cuánto sube y baja, por unidad de tamaño.
    fn pick(&self, face: &Face) -> (f32, f32) {
        let mut fonts = self.fonts.borrow_mut();
        let (font, up, down) = *fonts.entry(face.clone()).or_insert_with(|| unsafe {
            let font = font_of(face, EM);
            SelectObject(self.dc, font);
            let mut metric: TEXTMETRICW = std::mem::zeroed();
            GetTextMetricsW(self.dc, &mut metric);
            (font, metric.tmAscent as f32 / EM as f32, (metric.tmDescent + metric.tmExternalLeading) as f32 / EM as f32)
        });
        unsafe { SelectObject(self.dc, font) };
        (up, down)
    }

    pub fn heights(&self, style: &Style) -> (f32, f32) {
        let (up, down) = self.pick(&style.face);
        (up * style.size, down * style.size)
    }

    pub fn width(&self, style: &Style, text: &str) -> f32 {
        self.pick(&style.face);
        let text: Vec<u16> = text.encode_utf16().collect();
        let mut size = SIZE { cx: 0, cy: 0 };
        // Una letra vacía no tiene ancho, y Windows leería el puntero igualmente.
        if !text.is_empty() {
            unsafe { GetTextExtentPoint32W(self.dc, text.as_ptr(), text.len().min(8000) as i32, &mut size) };
        }
        size.cx as f32 * drawn_size(style) / EM as f32
    }

    /// Avance de cada letra, en unidades de tamaño.
    fn advances(&self, face: &Face, text: &[u16]) -> Vec<i32> {
        self.pick(face);
        let mut ends = vec![0i32; text.len()];
        let mut size = SIZE { cx: 0, cy: 0 };
        unsafe { GetTextExtentExPointW(self.dc, text.as_ptr(), text.len() as i32, 0, null_mut(), ends.as_mut_ptr(), &mut size) };
        ends
    }
}

impl Drop for Measure {
    fn drop(&mut self) {
        unsafe {
            DeleteDC(self.dc);
            for (font, ..) in self.fonts.borrow().values() {
                DeleteObject(*font);
            }
        }
    }
}

fn drawn_size(style: &Style) -> f32 {
    if style.raised == 0 { style.size } else { style.size * 0.65 }
}

#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub enum Align {
    #[default]
    Left,
    Center,
    Right,
    Justify,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Spacing {
    Times(f32),
    Exact(f32),
    AtLeast(f32),
}

#[derive(Clone, Debug)]
pub enum Piece {
    Text(String, Style),
    Tab(Style),
    Break,
    NewPage,
    Image(usize, f32, f32),
}

#[derive(Clone, Debug)]
pub struct Paragraph {
    pub pieces: Vec<Piece>,
    pub align: Align,
    pub left: f32,
    pub right: f32,
    /// Sangría de la primera línea; negativa si sobresale.
    pub first: f32,
    pub before: f32,
    pub after: f32,
    pub spacing: Spacing,
    /// Viñeta o número.
    pub mark: Option<(String, Style)>,
    pub fill: Option<u32>,
    /// Posición de cada tabulador y si alinea a la derecha.
    pub tabs: Vec<(f32, bool)>,
    /// Da la altura a un párrafo sin texto.
    pub base: Style,
}

impl Paragraph {
    pub fn new(base: Style) -> Paragraph {
        Paragraph {
            pieces: Vec::new(), align: Align::Left, left: 0.0, right: 0.0, first: 0.0, before: 0.0, after: 0.0,
            spacing: Spacing::Times(1.0), mark: None, fill: None, tabs: Vec::new(), base,
        }
    }
}

/// Una línea compuesta. Sus elementos cuentan desde su esquina.
pub struct Line {
    pub height: f32,
    pub items: Vec<Item>,
    pub new_page: bool,
}

struct Chunk {
    piece: Piece,
    x: f32,
    width: f32,
    /// Sin el espacio del final.
    ink: f32,
}

/// Reparte un párrafo en líneas de `width`.
pub fn lines_of(m: &Measure, p: &Paragraph, width: f32) -> Vec<Line> {
    let room = (width - p.right).max(p.left + 8.0);
    let mut out = Vec::new();
    let mut line: Vec<Chunk> = Vec::new();
    let start = |first: bool| if first && (p.first > 0.0 || p.mark.is_none()) { (p.left + p.first).max(0.0) } else { p.left };
    let mut x = start(true);
    let mut finish = |line: &mut Vec<Chunk>, last: bool, new_page: bool| {
        let first = out.is_empty();
        out.push(set_line(m, p, std::mem::take(line), if first { p.mark.as_ref() } else { None }, room, last, new_page));
    };
    for (at, piece) in p.pieces.iter().enumerate() {
        match piece {
            Piece::Break | Piece::NewPage => {
                finish(&mut line, true, matches!(piece, Piece::NewPage));
                x = start(false);
            }
            Piece::Image(index, w, h) => {
                let shrink = ((room - p.left) / w).min(1.0);
                let (w, h) = (w * shrink, h * shrink);
                if x + w > room + 0.5 && !line.is_empty() {
                    finish(&mut line, false, false);
                    x = start(false);
                }
                line.push(Chunk { piece: Piece::Image(*index, w, h), x, width: w, ink: w });
                x += w;
            }
            Piece::Tab(_) => {
                let next = p.tabs.iter().find(|t| t.0 > x + 0.5).copied().unwrap_or((((x / 48.0).floor() + 1.0) * 48.0, false));
                let mut to = next.0;
                if next.1 {
                    let rest = p.pieces[at + 1..].iter().take_while(|p| matches!(p, Piece::Text(..)));
                    to -= rest.map(|p| if let Piece::Text(text, style) = p { m.width(style, text) } else { 0.0 }).sum::<f32>();
                }
                let to = to.min(room).max(x);
                line.push(Chunk { piece: piece.clone(), x, width: to - x, ink: to - x });
                x = to;
            }
            Piece::Text(text, style) => {
                for word in text.split_inclusive([' ', '-']) {
                    let mut word = word;
                    loop {
                        let (full, ink) = (m.width(style, word), m.width(style, word.trim_end_matches(' ')));
                        if x + ink <= room + 0.5 {
                            line.push(Chunk { piece: Piece::Text(word.into(), style.clone()), x, width: full, ink });
                            x += full;
                            break;
                        }
                        if !line.is_empty() {
                            finish(&mut line, false, false);
                            x = start(false);
                            continue;
                        }
                        // Una palabra más larga que la línea se parte por donde quepa.
                        let ends = m.advances(&style.face, &word.encode_utf16().collect::<Vec<_>>());
                        let (mut cut, mut units) = (0, 0);
                        for (byte, letter) in word.char_indices() {
                            units += letter.len_utf16();
                            if cut > 0 && x + ends[units - 1] as f32 * drawn_size(style) / EM as f32 > room {
                                break;
                            }
                            cut = byte + letter.len_utf8();
                        }
                        let (head, tail) = word.split_at(cut);
                        let width = m.width(style, head);
                        line.push(Chunk { piece: Piece::Text(head.into(), style.clone()), x, width, ink: width });
                        x += width;
                        if tail.is_empty() {
                            break;
                        }
                        finish(&mut line, false, false);
                        x = start(false);
                        word = tail;
                    }
                }
            }
        }
    }
    finish(&mut line, true, false);
    out
}

fn set_line(m: &Measure, p: &Paragraph, chunks: Vec<Chunk>, mark: Option<&(String, Style)>, room: f32, last: bool, new_page: bool) -> Line {
    let (mut up, mut down) = (0f32, 0f32);
    let mut tall = |(u, d): (f32, f32)| (up, down) = (up.max(u), down.max(d));
    for chunk in &chunks {
        match &chunk.piece {
            Piece::Text(_, style) | Piece::Tab(style) => tall(m.heights(style)),
            Piece::Image(_, _, h) => tall((*h, 0.0)),
            _ => {}
        }
    }
    if chunks.is_empty() {
        tall(m.heights(&p.base));
    }
    let natural = up + down;
    let height = match p.spacing {
        Spacing::Times(n) => natural * n,
        Spacing::Exact(h) => h,
        Spacing::AtLeast(h) => natural.max(h),
    };
    // El espacio de más va arriba, como en Word.
    let base = up + (height - natural);
    let end = chunks.last().map_or(p.left, |c| c.x + c.ink);
    let spare = (room - end).max(0.0);
    let (mut shift, mut stretch) = (0.0, 0.0);
    match p.align {
        Align::Left => {}
        Align::Center => shift = spare / 2.0,
        Align::Right => shift = spare,
        Align::Justify if last || chunks.iter().any(|c| matches!(c.piece, Piece::Tab(_))) => {}
        Align::Justify => {
            let gaps = chunks.iter().rev().skip(1).filter(|c| c.width > c.ink).count();
            stretch = if gaps > 0 { spare / gaps as f32 } else { 0.0 };
        }
    }
    let mut items = Vec::new();
    if let Some((text, style)) = mark {
        let at = (p.left + p.first.min(0.0)).max(0.0) + if p.first >= 0.0 { -m.width(style, text) - 6.0 } else { 0.0 };
        items.push(Item::Text { x: at + shift, y: base, style: style.clone(), text: text.clone() });
    }
    for chunk in chunks {
        let x = chunk.x + shift;
        match chunk.piece {
            Piece::Text(text, style) => {
                if let Some(back) = style.back {
                    let (u, d) = m.heights(&style);
                    items.push(Item::Shape { area: Area { x, y: base - u, w: chunk.width, h: u + d }, shape: Shape::Box, fill: Some(back), line: None });
                }
                let y = base - match style.raised { 1 => style.size * 0.35, -1 => style.size * -0.12, _ => 0.0 };
                items.push(Item::Text { x, y, style, text });
            }
            Piece::Image(index, w, h) => items.push(Item::Image { area: Area { x, y: base - h, w, h }, index }),
            _ => {}
        }
        if chunk.width > chunk.ink {
            shift += stretch;
        }
    }
    Line { height, items, new_page }
}

/// Lo que se dibuja, con las letras ya creadas al tamaño del zoom.
pub struct Painter {
    measure: Measure,
    fonts: RefCell<HashMap<(Face, i32), HFONT>>,
}

impl Painter {
    pub fn new() -> Painter {
        Painter { measure: Measure::new(), fonts: RefCell::default() }
    }

    fn font(&self, face: &Face, height: i32) -> HFONT {
        let mut fonts = self.fonts.borrow_mut();
        // Cada paso del zoom crea las suyas: se tiran antes de que se acumulen.
        if fonts.len() > 200 {
            for (_, font) in fonts.drain() {
                unsafe { DeleteObject(font) };
            }
        }
        *fonts.entry((face.clone(), height)).or_insert_with(|| font_of(face, height))
    }

    #[allow(clippy::too_many_arguments)]
    /// Dibuja una página con su esquina en `x`, `y`. Fuera de `clip` no se dibuja nada.
    pub fn page(&self, dc: HDC, page: &Page, images: &[Option<Bitmap>], x: f64, y: f64, scale: f64, clip: &RECT) {
        let sx = |v: f32| (x + v as f64 * scale).round() as i32;
        let sy = |v: f32| (y + v as f64 * scale).round() as i32;
        let rect = |a: &Area| RECT { left: sx(a.x), top: sy(a.y), right: sx(a.x + a.w), bottom: sy(a.y + a.h) };
        fill(dc, &RECT { left: sx(0.0), top: sy(0.0), right: sx(page.width), bottom: sy(page.height) }, 0xFF_FFFF);
        for item in &page.items {
            match item {
                Item::Text { x, y, style, text } => {
                    let reach = style.size * 2.0;
                    if sy(*y + reach) < clip.top || sy(*y - reach) > clip.bottom || sx(*x) > clip.right {
                        continue;
                    }
                    let size = drawn_size(style) as f64 * scale;
                    if size < 1.5 {
                        continue;
                    }
                    let text: Vec<u16> = text.encode_utf16().collect();
                    let ends = self.measure.advances(&style.face, &text);
                    let mut from = 0;
                    let steps: Vec<i32> = ends
                        .iter()
                        .map(|end| {
                            let to = (*end as f64 * size / EM as f64).round() as i32;
                            to - std::mem::replace(&mut from, to)
                        })
                        .collect();
                    unsafe {
                        SetBkMode(dc, TRANSPARENT as i32);
                        SetTextColor(dc, style.color);
                        SetTextAlign(dc, TA_BASELINE);
                        let old = SelectObject(dc, self.font(&style.face, size.round() as i32));
                        ExtTextOutW(dc, sx(*x), sy(*y), 0, std::ptr::null(), text.as_ptr(), text.len() as u32, steps.as_ptr());
                        SelectObject(dc, old);
                        SetTextAlign(dc, TA_TOP);
                    }
                }
                Item::Shape { area, shape, fill: back, line } => {
                    let r = rect(area);
                    if r.bottom < clip.top || r.top > clip.bottom || r.left > clip.right {
                        continue;
                    }
                    if let (Shape::Box, Some(color), None) = (shape, back, line) {
                        fill(dc, &r, *color);
                        continue;
                    }
                    unsafe {
                        let brush = back.map_or(GetStockObject(NULL_BRUSH), |c| CreateSolidBrush(c));
                        let pen = line.map_or(GetStockObject(NULL_PEN), |(c, w)| CreatePen(PS_SOLID, ((w as f64 * scale).round() as i32).max(1), c));
                        let old = (SelectObject(dc, brush), SelectObject(dc, pen));
                        match shape {
                            Shape::Box => drop(Rectangle(dc, r.left, r.top, r.right + 1, r.bottom + 1)),
                            Shape::Round => {
                                let corner = (r.right - r.left).min(r.bottom - r.top) / 3;
                                RoundRect(dc, r.left, r.top, r.right, r.bottom, corner, corner);
                            }
                            Shape::Oval => drop(Ellipse(dc, r.left, r.top, r.right, r.bottom)),
                            Shape::Line(rises) => {
                                let (from, to) = if *rises { (r.bottom, r.top) } else { (r.top, r.bottom) };
                                MoveToEx(dc, r.left, from, null_mut());
                                LineTo(dc, r.right, to);
                            }
                        }
                        SelectObject(dc, old.0);
                        SelectObject(dc, old.1);
                        DeleteObject(brush);
                        DeleteObject(pen);
                    }
                }
                Item::Image { area, index } => {
                    let r = rect(area);
                    if r.bottom >= clip.top && r.top <= clip.bottom && r.left <= clip.right
                        && let Some(Some(image)) = images.get(*index)
                    {
                        image.fit(dc, &r);
                    }
                }
            }
        }
    }
}

impl Drop for Painter {
    fn drop(&mut self) {
        for font in self.fonts.borrow().values() {
            unsafe { DeleteObject(*font) };
        }
    }
}

/// Una página dibujada en memoria, para las pruebas.
#[cfg(test)]
pub fn snapshot(page: &Page, images: &[Option<Bitmap>], scale: f64) -> Picture {
    unsafe {
        let (w, h) = ((page.width as f64 * scale) as i32, ((page.height as f64 * scale) as i32).min(4000));
        let mut info: BITMAPINFO = std::mem::zeroed();
        info.bmiHeader = BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..std::mem::zeroed() };
        let mut bits = null_mut();
        let dc = CreateCompatibleDC(null_mut());
        let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        let old = SelectObject(dc, bitmap);
        Painter::new().page(dc, page, images, 0.0, 0.0, scale, &RECT { left: 0, top: 0, right: w, bottom: h });
        GdiFlush();
        let pixels = std::slice::from_raw_parts(bits.cast::<u32>(), (w * h) as usize).to_vec();
        SelectObject(dc, old);
        DeleteObject(bitmap);
        DeleteDC(dc);
        Picture { width: w as usize, height: h as usize, pixels, original: (w as u32, h as u32) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(line: &Line) -> String {
        line.items.iter().filter_map(|i| if let Item::Text { text, .. } = i { Some(text.as_str()) } else { None }).collect()
    }

    #[test]
    fn wraps_words_and_breaks_the_ones_that_do_not_fit() {
        let (m, style) = (Measure::new(), Style::new("Segoe UI", 16.0));
        let mut p = Paragraph::new(style.clone());
        p.pieces = vec![Piece::Text("uno dos tres cuatro cinco seis siete".into(), style.clone())];
        let lines = lines_of(&m, &p, 100.0);
        assert!(lines.len() > 2);
        assert_eq!(lines.iter().map(texts).collect::<String>(), "uno dos tres cuatro cinco seis siete");
        p.pieces = vec![Piece::Text("ñ".repeat(200), style.clone())];
        assert_eq!(lines_of(&m, &p, 100.0).iter().map(texts).collect::<String>(), "ñ".repeat(200));
        // Ni una anchura absurda ni un párrafo vacío se atascan.
        assert!(!lines_of(&m, &p, 0.0).is_empty());
        assert!(lines_of(&m, &Paragraph::new(style), 50.0)[0].height > 10.0);
    }

    #[test]
    fn aligns_to_the_right_edge() {
        let (m, style) = (Measure::new(), Style::new("Segoe UI", 16.0));
        let mut p = Paragraph::new(style.clone());
        p.pieces = vec![Piece::Text("fin".into(), style.clone())];
        p.align = Align::Right;
        let Item::Text { x, .. } = lines_of(&m, &p, 300.0)[0].items[0] else { panic!() };
        assert!((x + m.width(&style, "fin") - 300.0).abs() < 1.0);
    }
}
