//! Hojas de cálculo en pantalla: solo se pintan las celdas que se ven, y las letras y los números de los bordes no se van.

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    sync::Arc,
};

use windows_sys::Win32::{Foundation::*, Graphics::Gdi::*};

use crate::{
    canvas::Painter,
    document::{Face, Item, Measure, Page, Style, font_of},
    folder::wide,
    style::{Theme, fill, rgb},
};

/// Alto de las letras y ancho de los números, sin zoom.
pub const HEAD: f32 = 24.0;
pub const SIDE: f32 = 46.0;
const LINES: u32 = rgb(0xE1E1E1);
/// El verde con el que Excel marca la celda elegida.
const CHOSEN: u32 = rgb(0x107C41);

#[derive(Clone)]
pub struct Look {
    pub style: Style,
    pub fill: Option<u32>,
    /// -1 izquierda, 0 centro, 1 derecha.
    pub align: Option<i8>,
    /// -1 arriba, 0 centro, 1 abajo.
    pub down: i8,
    pub wrap: bool,
    pub indent: f32,
    pub format: String,
    /// Izquierda, arriba, derecha y abajo: color y grosor.
    pub sides: [Option<(u32, u8)>; 4],
}

impl Look {
    pub fn plain() -> Look {
        Look { style: Style::new("Calibri", 14.67), fill: None, align: None, down: 1, wrap: false, indent: 0.0, format: String::new(), sides: [None; 4] }
    }
}

pub struct Cell {
    pub column: usize,
    pub text: String,
    /// Los números van a la derecha.
    pub number: Option<f64>,
    pub look: usize,
}

/// Lo leído de una hoja, antes de saber cuánto ocupa.
#[derive(Default)]
pub struct Sheet {
    pub title: String,
    /// Las celdas de cada fila, por orden.
    pub rows: Vec<Vec<Cell>>,
    pub widths: HashMap<usize, f32>,
    pub heights: HashMap<usize, f32>,
    pub usual: (f32, f32),
    /// Fila, columna, filas y columnas que ocupa.
    pub merges: Vec<(usize, usize, usize, usize)>,
    pub frozen: (usize, usize),
    pub bare: bool,
    pub cut: bool,
}

pub struct Grid {
    pub title: String,
    pub cut: bool,
    rows: Vec<Vec<Cell>>,
    looks: Arc<Vec<Look>>,
    pub xs: Vec<f32>,
    pub ys: Vec<f32>,
    merges: Vec<(usize, usize, usize, usize)>,
    /// Las tapadas por una celda combinada, y cuál es.
    covered: HashMap<(usize, usize), (usize, usize)>,
    pub frozen: (usize, usize),
    /// Sin las rayas entre celdas.
    bare: bool,
    /// Hasta dónde llegan las barras: más allá solo hay celdas vacías.
    used: (usize, usize),
    /// Los gráficos y las imágenes, por encima de las celdas.
    pub float: Page,
}

impl Grid {
    pub fn new(m: &Measure, sheet: Sheet, looks: Arc<Vec<Look>>, (most_rows, most_columns): (usize, usize)) -> Grid {
        let Sheet { title, rows, mut widths, mut heights, usual, merges, frozen, bare, cut } = sheet;
        let filled = rows.iter().filter_map(|r| r.last()).map(|c| c.column + 1).max().unwrap_or(0);
        let height = merges.iter().map(|m| m.0 + m.2).fold(rows.len(), usize::max).min(most_rows);
        let width = merges.iter().map(|m| m.1 + m.3).fold(filled, usize::max).min(most_columns);
        let usual = (if usual.0 > 0.0 { usual.0 } else { 64.0 }, if usual.1 > 0.0 { usual.1 } else { 20.0 });
        let starts: HashMap<(usize, usize), usize> = merges.iter().map(|m| ((m.0, m.1), m.3)).collect();
        for (r, row) in rows.iter().enumerate() {
            for cell in row {
                let look = &looks[cell.look];
                // Excel pone ##### si un número no cabe. Aquí la columna no se puede ensanchar a mano: se ensancha sola.
                if cell.number.is_some() && !starts.contains_key(&(r, cell.column)) {
                    let width = widths.entry(cell.column).or_insert(usual.0);
                    if *width > 0.0 && cell.text.len() as f32 * look.style.size * 0.4 > *width {
                        *width = width.max((m.width(&look.style, &cell.text) + 8.0).min(400.0));
                    }
                }
            }
        }
        for (r, row) in rows.iter().enumerate().filter(|(r, _)| !heights.contains_key(r)).map(|(r, row)| (r, row)).collect::<Vec<_>>() {
            // Sin alto propio, Excel lo ajusta a lo que haya dentro.
            let mut tall = usual.1;
            for cell in row.iter().filter(|c| !c.text.is_empty()) {
                let look = &looks[cell.look];
                let line = look.style.size * 1.3;
                let lines = if look.wrap && r < 5000 && !starts.contains_key(&(r, cell.column)) {
                    lines(m, &look.style, &cell.text, widths.get(&cell.column).copied().unwrap_or(usual.0) - 6.0)
                } else {
                    1
                };
                tall = tall.max(line * lines as f32 + 1.0);
            }
            if tall > usual.1 {
                heights.insert(r, tall.min(546.0));
            }
        }
        let edges = |count: usize, known: &HashMap<usize, f32>, usual: f32| {
            let mut at = 0.0;
            std::iter::once(0.0).chain((0..count).map(|i| { at += known.get(&i).copied().unwrap_or(usual); at })).collect::<Vec<f32>>()
        };
        // De más, para que en una pantalla ancha la hoja no se acabe a la mitad.
        let mut used = (height, width);
        let (height, width) = ((height + 90).min(most_rows.max(height)), (width + 50).min(most_columns.max(width)));
        let (xs, ys) = (edges(width, &widths, usual.0), edges(height, &heights, usual.1));
        // Se cuenta el texto que se sale de la última celda; basta con un cálculo a ojo.
        let reach = rows.iter().filter_map(|r| r.last()).filter(|c| c.number.is_none() && !looks[c.look].wrap && c.column < width)
            .map(|c| xs[c.column] + c.text.chars().take(400).count() as f32 * looks[c.look].style.size * 0.5).fold(0.0, f32::max);
        used.1 = used.1.max(xs.partition_point(|x| *x < reach).min(width));
        let covered = merges.iter().filter(|m| m.2 * m.3 < 20_000)
            .flat_map(|&(r, c, h, w)| (r..r + h).flat_map(move |y| (c..c + w).map(move |x| ((y, x), (r, c)))).filter(move |p| p.0 != (r, c))).collect();
        let frozen = (frozen.0.min(height), frozen.1.min(width));
        Grid { title, cut, rows, looks, xs, ys, merges, covered, frozen, bare, used, float: Page::default() }
    }

    /// Lo que ocupa entera, a esa escala.
    pub fn extent(&self, scale: f64) -> (f64, f64) {
        let last = |edges: &[f32], at: usize, more: f32| (edges[at] + more) as f64 * scale;
        (last(&self.xs, self.used.1, SIDE) + 1.0, last(&self.ys, self.used.0, HEAD) + 1.0)
    }

    /// Pone los gráficos y las imágenes, y alarga la hoja si se salen.
    pub fn set_float(&mut self, page: Page) {
        for item in &page.items {
            let (Item::Image { area, .. } | Item::Shape { area, .. }) = item else { continue };
            let reach = |edges: &[f32], end: f32| edges.partition_point(|e| *e < end).min(edges.len() - 1);
            self.used = (self.used.0.max(reach(&self.ys, area.y + area.h)), self.used.1.max(reach(&self.xs, area.x + area.w)));
        }
        self.float = page;
    }

    /// Las celdas de una referencia como `Hoja!$B$2:$B$7`, ya sin el nombre de la hoja.
    pub fn values(&self, from: (usize, usize), to: (usize, usize)) -> Vec<Option<(String, Option<f64>)>> {
        let cells = (from.0..=to.0).flat_map(|r| (from.1..=to.1).map(move |c| (r, c)));
        cells.take(5000).map(|(r, c)| self.cell(r, c).filter(|c| !c.text.is_empty()).map(|c| (c.text.clone(), c.number))).collect()
    }

    fn cell(&self, r: usize, c: usize) -> Option<&Cell> {
        let row = self.rows.get(r)?;
        row.binary_search_by_key(&c, |cell| cell.column).ok().map(|at| &row[at])
    }

    pub fn text(&self, (r, c): (usize, usize)) -> &str {
        self.cell(r, c).map_or("", |c| &c.text)
    }

    #[cfg(test)]
    pub fn texts(&self) -> Vec<&str> {
        self.rows.iter().flatten().map(|c| c.text.as_str()).collect()
    }

    fn whole(&self, r: usize, c: usize) -> (usize, usize) {
        self.merges.iter().find(|m| (m.0, m.1) == (r, c)).map_or((1, 1), |m| (m.2, m.3))
    }

    /// Lo inmovilizado, en píxeles y contando los bordes. Si taparía casi toda la vista, no se inmoviliza nada.
    fn held(&self, area: &RECT, scale: f64) -> (usize, usize) {
        let (rows, columns) = self.frozen;
        let fits = |edge: f32, head: f32, room: i32| ((edge + head) as f64 * scale) < room as f64 * 0.7;
        (if fits(self.ys[rows], HEAD, area.bottom) { rows } else { 0 }, if fits(self.xs[columns], SIDE, area.right) { columns } else { 0 })
    }

    /// Qué celda hay en ese punto.
    pub fn hit(&self, area: &RECT, scale: f64, scroll: (f64, f64), x: i32, y: i32) -> Option<(usize, usize)> {
        let held = self.held(area, scale);
        let find = |edges: &[f32], head: f32, held: usize, at: i32, scroll: f64| {
            let still = at as f64 / scale - head as f64;
            let place = if still < edges[held] as f64 { still } else { still + scroll / scale };
            (still >= 0.0 && place < *edges.last()? as f64).then(|| edges.partition_point(|e| *e as f64 <= place) - 1)
        };
        let at = (find(&self.ys, HEAD, held.0, y, scroll.1)?, find(&self.xs, SIDE, held.1, x, scroll.0)?);
        Some(self.covered.get(&at).copied().unwrap_or(at))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn paint(&self, dc: HDC, area: &RECT, scale: f64, scroll: (f64, f64), t: &Theme, fonts: &Fonts, painter: &Painter, chosen: Option<(usize, usize)>) {
        let px = |v: f32| (v as f64 * scale).round() as i32;
        let (head, side) = (px(HEAD), px(SIDE));
        let held = self.held(area, scale);
        fill(dc, area, if t.dark { rgb(0x202020) } else { rgb(0xE8E8E8) });
        // Dónde cae cada raya: las inmovilizadas no se mueven.
        let (dx, dy) = (scroll.0.round() as i32, scroll.1.round() as i32);
        let across = |c: usize, still: bool| side + px(self.xs[c]) - if still { 0 } else { dx };
        let down = |r: usize, still: bool| head + px(self.ys[r]) - if still { 0 } else { dy };
        let (stop_x, stop_y) = (across(held.1, true), down(held.0, true));
        let first = |edges: &[f32], from: usize, hidden: i32| edges.partition_point(|e| px(*e) <= hidden).saturating_sub(1).max(from);
        let seen = |edges: &[f32], from: usize, start: i32, moved: i32, end: i32| {
            let a = first(edges, from, start + moved);
            (a, edges.partition_point(|e| px(*e) - moved < end).min(edges.len() - 1).max(a))
        };
        let columns = [(0, held.1), seen(&self.xs, held.1, stop_x - side, dx, area.right - side)];
        let rows = [(0, held.0), seen(&self.ys, held.0, stop_y - head, dy, area.bottom - head)];
        for (v, (r0, r1)) in rows.into_iter().enumerate() {
            for (h, (c0, c1)) in columns.into_iter().enumerate() {
                if r0 >= r1 || c0 >= c1 {
                    continue;
                }
                let place = RECT {
                    left: if h == 0 { side } else { stop_x }, top: if v == 0 { head } else { stop_y },
                    right: (across(c1, h == 0) + 1).min(area.right), bottom: (down(r1, v == 0) + 1).min(area.bottom),
                };
                if place.right <= place.left || place.bottom <= place.top {
                    continue;
                }
                unsafe {
                    let saved = SaveDC(dc);
                    IntersectClipRect(dc, place.left, place.top, place.right, place.bottom);
                    self.part(dc, &place, (r0, r1), (c0, c1), &|c| across(c, h == 0), &|r| down(r, v == 0), scale, fonts, chosen);
                    RestoreDC(dc, saved);
                }
            }
        }
        if !self.float.items.is_empty() {
            let place = RECT { left: stop_x, top: stop_y, right: area.right, bottom: area.bottom };
            painter.draw(dc, &place, |canvas| canvas.page(&self.float, (side - dx) as f64, (head - dy) as f64, scale));
        }
        // Las letras y los números, por encima de lo que pasa por debajo.
        let (bar, line, quiet, on) = (t.bar, t.line, t.quiet, if t.dark { rgb(0x2C3E33) } else { rgb(0xCAEAD8) });
        let (end_x, end_y) = (across(self.xs.len() - 1, false).min(area.right), down(self.ys.len() - 1, false).min(area.bottom));
        fill(dc, &RECT { left: 0, top: 0, right: end_x.max(side), bottom: head }, bar);
        fill(dc, &RECT { left: 0, top: 0, right: side, bottom: end_y.max(head) }, bar);
        let small = fonts.get(&Face { family: "Segoe UI".into(), bold: false, italic: false, underline: false, strike: false }, px(12.0));
        let span = chosen.map(|(r, c)| (r, c, self.whole(r, c)));
        unsafe {
            SetBkMode(dc, TRANSPARENT as i32);
            let old = SelectObject(dc, small);
            let label = |text: &str, place: RECT, clip: RECT, lit: bool| {
                if lit {
                    fill(dc, &RECT { left: place.left.max(clip.left), top: place.top.max(clip.top), ..place }, on);
                }
                SetTextColor(dc, if lit { if t.dark { rgb(0x8FE0B0) } else { CHOSEN } } else { quiet });
                centred(dc, text, &place, &clip);
            };
            for (h, (c0, c1)) in columns.into_iter().enumerate() {
                let clip = RECT { left: if h == 0 { side } else { stop_x }, top: 0, right: area.right, bottom: head };
                for c in c0..c1 {
                    let (left, right) = (across(c, h == 0), across(c + 1, h == 0));
                    if right - left > 4 {
                        label(&letters(c), RECT { left, top: 0, right, bottom: head }, clip, span.is_some_and(|(_, at, (_, w))| (at..at + w).contains(&c)));
                    }
                    if right > clip.left {
                        fill(dc, &RECT { left: right, top: 0, right: right + 1, bottom: head }, line);
                    }
                }
            }
            for (v, (r0, r1)) in rows.into_iter().enumerate() {
                let clip = RECT { left: 0, top: if v == 0 { head } else { stop_y }, right: side, bottom: area.bottom };
                for r in r0..r1 {
                    let (top, bottom) = (down(r, v == 0), down(r + 1, v == 0));
                    if bottom - top > 4 {
                        label(&(r + 1).to_string(), RECT { left: 0, top, right: side, bottom }, clip, span.is_some_and(|(at, _, (h, _))| (at..at + h).contains(&r)));
                    }
                    if bottom > clip.top {
                        fill(dc, &RECT { left: 0, top: bottom, right: side, bottom: bottom + 1 }, line);
                    }
                }
            }
            SelectObject(dc, old);
        }
        fill(dc, &RECT { left: 0, top: 0, right: side, bottom: head }, bar);
        fill(dc, &RECT { left: 0, top: head - 1, right: end_x, bottom: head }, line);
        fill(dc, &RECT { left: side - 1, top: 0, right: side, bottom: end_y }, line);
        // Dónde acaba lo inmovilizado.
        let mark = rgb(0x9A9A9A);
        if held.1 > 0 {
            fill(dc, &RECT { left: stop_x, top: 0, right: stop_x + 1, bottom: end_y }, mark);
        }
        if held.0 > 0 {
            fill(dc, &RECT { left: 0, top: stop_y, right: end_x, bottom: stop_y + 1 }, mark);
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn part(
        &self, dc: HDC, place: &RECT, (r0, r1): (usize, usize), (c0, c1): (usize, usize), across: &dyn Fn(usize) -> i32, down: &dyn Fn(usize) -> i32, scale: f64, fonts: &Fonts,
        chosen: Option<(usize, usize)>,
    ) {
        fill(dc, place, 0xFF_FFFF);
        if !self.bare && scale > 0.35 {
            for c in c0..=c1 {
                fill(dc, &RECT { left: across(c), right: across(c) + 1, ..*place }, LINES);
            }
            for r in r0..=r1 {
                fill(dc, &RECT { top: down(r), bottom: down(r) + 1, ..*place }, LINES);
            }
        }
        // Las combinadas pueden empezar antes de lo que se ve.
        let joined: Vec<_> = self.merges.iter().filter(|m| m.0 < r1 && m.0 + m.2 > r0 && m.1 < c1 && m.1 + m.3 > c0).collect();
        let starts: HashSet<(usize, usize)> = joined.iter().map(|m| (m.0, m.1)).collect();
        let mut seen: Vec<(usize, &Cell, RECT)> = Vec::new();
        for &&(r, c, h, w) in &joined {
            let whole = RECT { left: across(c), top: down(r), right: across(c + w), bottom: down(r + h) };
            fill(dc, &RECT { left: whole.left + 1, top: whole.top + 1, ..whole }, 0xFF_FFFF);
            if let Some(cell) = self.cell(r, c) {
                seen.push((r, cell, whole));
            }
        }
        for r in r0..r1.min(self.rows.len()) {
            let (top, bottom) = (down(r), down(r + 1));
            if bottom > top {
                // También lo que empieza antes: su texto puede llegar hasta aquí.
                let row = &self.rows[r];
                let to = row.partition_point(|c| c.column < c1);
                let from = row.partition_point(|c| c.column < c0);
                let from = row[..from].iter().rposition(|c| !c.text.is_empty()).unwrap_or(from);
                seen.extend(row[from..to].iter().filter(|c| !starts.contains(&(r, c.column)) && !self.covered.contains_key(&(r, c.column)))
                    .map(|c| (r, c, RECT { left: across(c.column), top, right: across(c.column + 1), bottom })));
            }
        }
        for (_, cell, at) in &seen {
            if let Some(color) = self.looks[cell.look].fill {
                // Con fondo no se ven las rayas de alrededor.
                fill(dc, at, color);
            }
        }
        for (r, cell, at) in &seen {
            if !cell.text.is_empty() && at.right > at.left {
                unsafe { self.write(dc, *r, cell, at, starts.contains(&(*r, cell.column)), across, scale, fonts) };
            }
        }
        for (_, cell, at) in &seen {
            for (side, line) in self.looks[cell.look].sides.iter().enumerate() {
                let Some((color, thick)) = line else { continue };
                let thick = ((*thick as f64 * scale).round() as i32).max(1);
                let (before, after) = (thick / 2, thick - thick / 2);
                let strip = match side {
                    0 => RECT { left: at.left - before, right: at.left + after, top: at.top, bottom: at.bottom + 1 },
                    1 => RECT { top: at.top - before, bottom: at.top + after, left: at.left, right: at.right + 1 },
                    2 => RECT { left: at.right - before, right: at.right + after, top: at.top, bottom: at.bottom + 1 },
                    _ => RECT { top: at.bottom - before, bottom: at.bottom + after, left: at.left, right: at.right + 1 },
                };
                fill(dc, &strip, *color);
            }
        }
        if let Some((r, c)) = chosen {
            let (h, w) = self.whole(r, c);
            let at = RECT { left: across(c) - 1, top: down(r) - 1, right: across((c + w).min(self.xs.len() - 1)) + 2, bottom: down((r + h).min(self.ys.len() - 1)) + 2 };
            unsafe {
                let brush = CreateSolidBrush(CHOSEN);
                FrameRect(dc, &at, brush);
                FrameRect(dc, &RECT { left: at.left + 1, top: at.top + 1, right: at.right - 1, bottom: at.bottom - 1 }, brush);
                DeleteObject(brush);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn write(&self, dc: HDC, r: usize, cell: &Cell, at: &RECT, joined: bool, across: &dyn Fn(usize) -> i32, scale: f64, fonts: &Fonts) {
        let look = &self.looks[cell.look];
        let px = |v: f32| (v as f64 * scale).round() as i32;
        let size = px(look.style.size);
        if size < 3 {
            return;
        }
        let (gap, indent) = (px(3.0).max(1), px(look.indent));
        let align = look.align.unwrap_or(if cell.number.is_some() { 1 } else { -1 });
        unsafe {
            let old = SelectObject(dc, fonts.get(&look.style.face, size));
            SetTextColor(dc, look.style.color);
            SetBkMode(dc, TRANSPARENT as i32);
            if look.wrap {
                let text = wide(&clean(&cell.text, false));
                let how = DT_WORDBREAK | DT_NOPREFIX | DT_EDITCONTROL | match align { 1 => DT_RIGHT, 0 => DT_CENTER, _ => DT_LEFT };
                let inside = RECT { left: at.left + gap + if align < 0 { indent } else { 0 }, right: at.right - gap + 1 - if align > 0 { indent } else { 0 }, ..*at };
                let mut need = inside;
                DrawTextW(dc, text.as_ptr(), text.len() as i32 - 1, &mut need, how | DT_CALCRECT);
                let (tall, room) = (need.bottom - need.top, at.bottom - at.top);
                let top = at.top + if tall >= room { 1 } else { match look.down { -1 => 1, 0 => (room - tall) / 2, _ => room - tall } };
                let mut to = RECT { top, bottom: at.bottom, ..inside };
                DrawTextW(dc, text.as_ptr(), text.len() as i32 - 1, &mut to, how);
            } else {
                let text: Vec<u16> = clean(&cell.text, true).encode_utf16().collect();
                let mut need = SIZE { cx: 0, cy: 0 };
                GetTextExtentPoint32W(dc, text.as_ptr(), text.len() as i32, &mut need);
                let x = match align {
                    1 => at.right - gap - indent - need.cx,
                    0 => at.left + (at.right - at.left - need.cx) / 2,
                    _ => at.left + gap + indent,
                };
                let mut clip = RECT { left: at.left + 1, ..*at };
                // Un texto largo se extiende por las celdas vacías que tenga al lado.
                if cell.number.is_none() && !joined && need.cx + gap > at.right - at.left {
                    let row = &self.rows[r];
                    let free = |c: &&Cell| !c.text.is_empty() || self.covered.contains_key(&(r, c.column));
                    let here = row.partition_point(|c| c.column < cell.column);
                    if align <= 0 {
                        let stop = row[here + 1..].iter().find(free).map_or(self.xs.len() - 1, |c| c.column);
                        clip.right = across(stop).min(x + need.cx + gap).max(at.right);
                    }
                    if align >= 0 {
                        let start = row[..here].iter().rev().find(free).map_or(0, |c| c.column + 1);
                        clip.left = (across(start) + 1).max(x - gap).min(at.left + 1);
                    }
                    // Tapa las rayas por las que pasa.
                    for c in 1..self.xs.len() {
                        let line = across(c);
                        if line > clip.left && line < clip.right && (line <= at.left || line >= at.right) {
                            let under = self.cell(r, c).and_then(|c| self.looks[c.look].fill).unwrap_or(0xFF_FFFF);
                            fill(dc, &RECT { left: line, top: at.top + 1, right: line + 1, bottom: at.bottom }, under);
                        }
                    }
                }
                let room = at.bottom - at.top;
                let y = at.top + match look.down { -1 => 1, 0 => (room - need.cy) / 2, _ => (room - need.cy).min((room + need.cy) / 2 - need.cy + room / 8) };
                ExtTextOutW(dc, x, y, ETO_CLIPPED, &clip, text.as_ptr(), text.len() as u32, std::ptr::null());
            }
            SelectObject(dc, old);
        }
    }
}

/// Sin saltos si va en una línea, y nunca más largo de lo que cabe en una pantalla.
fn clean(text: &str, single: bool) -> String {
    text.chars().take(if single { 1000 } else { 8000 }).filter(|c| *c != '\r').map(|c| if c == '\t' || single && c == '\n' { ' ' } else { c }).collect()
}

fn lines(m: &Measure, style: &Style, text: &str, room: f32) -> usize {
    let mut count = 0;
    for line in text.lines().take(60) {
        count += 1;
        let mut x = 0.0;
        for word in line.split_inclusive(' ').take(600) {
            let width = m.width(style, word);
            if x > 0.0 && x + m.width(style, word.trim_end()) > room {
                count += 1;
                x = 0.0;
            }
            count += (width / room.max(1.0)) as usize;
            x += width;
        }
    }
    count.max(1)
}

unsafe fn centred(dc: HDC, text: &str, place: &RECT, clip: &RECT) {
    let text: Vec<u16> = text.encode_utf16().collect();
    let mut need = SIZE { cx: 0, cy: 0 };
    unsafe {
        GetTextExtentPoint32W(dc, text.as_ptr(), text.len() as i32, &mut need);
        let (x, y) = (place.left + (place.right - place.left - need.cx) / 2, place.top + (place.bottom - place.top - need.cy) / 2);
        ExtTextOutW(dc, x, y, ETO_CLIPPED, clip, text.as_ptr(), text.len() as u32, std::ptr::null());
    }
}

pub fn letters(mut column: usize) -> String {
    let mut out = String::new();
    loop {
        out.insert(0, (b'A' + (column % 26) as u8) as char);
        if column < 26 {
            return out;
        }
        column = column / 26 - 1;
    }
}

/// Las letras ya creadas a cada tamaño.
#[derive(Default)]
pub struct Fonts(RefCell<HashMap<(Face, i32), HFONT>>);

impl Fonts {
    pub fn get(&self, face: &Face, height: i32) -> HFONT {
        let mut fonts = self.0.borrow_mut();
        // Cada paso del zoom crea las suyas: se tiran antes de que se acumulen.
        if fonts.len() > 200 {
            fonts.drain().for_each(|(_, font)| _ = unsafe { DeleteObject(font) });
        }
        *fonts.entry((face.clone(), height)).or_insert_with(|| font_of(face, height))
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        self.0.borrow_mut().drain().for_each(|(_, font)| _ = unsafe { DeleteObject(font) });
    }
}

const TABS: [i32; 3] = [16, 10, 30];

/// Las pestañas de las hojas: dónde empieza y acaba cada una, dejando a la vista la elegida.
fn tabs(dc: HDC, font: HFONT, grids: &[Grid], chosen: usize, area: &RECT, dpi: i32) -> Vec<(i32, i32)> {
    let px = |v: i32| v * dpi / 96;
    let mut x = px(TABS[1]);
    let mut out: Vec<(i32, i32)> = grids
        .iter()
        .map(|g| {
            let width = (crate::style::text_width(dc, font, &g.title) + 2 * px(TABS[0])).clamp(px(44), px(220));
            x += width;
            (x - width, x)
        })
        .collect();
    let over = (out[chosen].1 + px(TABS[2]) - area.right).min(x + px(TABS[1]) - area.right).min(out[chosen].0 - px(TABS[1])).max(0);
    out.iter_mut().for_each(|t| (t.0, t.1) = (t.0 - over, t.1 - over));
    out
}

pub fn paint_tabs(dc: HDC, font: HFONT, grids: &[Grid], chosen: usize, area: &RECT, dpi: i32, t: &Theme) {
    fill(dc, area, t.bar);
    fill(dc, &RECT { bottom: area.top + 1, ..*area }, t.line);
    for (i, ((left, right), grid)) in tabs(dc, font, grids, chosen, area, dpi).into_iter().zip(grids).enumerate() {
        let on = i == chosen;
        if on {
            fill(dc, &RECT { left, right, top: area.top, bottom: area.bottom }, t.content);
            fill(dc, &RECT { left, right, top: area.bottom - 3 * dpi / 96, bottom: area.bottom }, if t.dark { rgb(0x4CC38A) } else { CHOSEN });
        } else if i + 1 != chosen {
            fill(dc, &RECT { left: right, right: right + 1, top: area.top + 8 * dpi / 96, bottom: area.bottom - 8 * dpi / 96 }, t.line);
        }
        let gap = 8 * dpi / 96;
        crate::style::draw(dc, font, if on { t.text } else { t.quiet }, &grid.title, RECT { left: left + gap, right: right - gap, ..*area }, DT_CENTER | DT_END_ELLIPSIS);
    }
}

/// La pestaña que hay en ese punto.
pub fn tab_at(window: HWND, font: HFONT, grids: &[Grid], chosen: usize, area: &RECT, dpi: i32, x: i32) -> Option<usize> {
    unsafe {
        let dc = GetDC(window);
        let found = tabs(dc, font, grids, chosen, area, dpi).iter().position(|t| (t.0..t.1).contains(&x));
        ReleaseDC(window, dc);
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cell(column: usize, text: &str) -> Cell {
        Cell { column, text: text.into(), number: None, look: 0 }
    }

    #[test]
    fn finds_the_cell_under_the_mouse_with_frozen_rows() {
        let rows = (0..100).map(|r| vec![cell(0, &r.to_string()), cell(1, "x")]).collect();
        let sheet = Sheet { rows, merges: vec![(50, 1, 2, 2)], frozen: (1, 0), ..Sheet::default() };
        let grid = Grid::new(&Measure::new(), sheet, Arc::new(vec![Look::plain()]), (1000, 100));
        let area = RECT { left: 0, top: 0, right: 600, bottom: 400 };
        let hit = |scroll: f64, x, y| grid.hit(&area, 1.0, (0.0, scroll), x, y);
        assert_eq!(hit(0.0, 50, 30), Some((0, 0)));
        assert_eq!(hit(0.0, 10, 30), None);
        // La primera fila sigue ahí aunque se baje; debajo, lo que toque.
        assert_eq!(hit(200.0, 50, 30), Some((0, 0)));
        assert_eq!(hit(200.0, 50, 24 + 25), Some((11, 0)));
        // Una celda combinada responde entera.
        assert_eq!(hit(1000.0, 46 + 64 * 2 + 5, 24 + 25), Some((50, 1)));
        assert_eq!(grid.text((3, 0)), "3");
        assert_eq!(grid.text((3, 90)), "");
    }

    #[test]
    fn long_text_makes_its_row_taller() {
        let m = Measure::new();
        let looks = Arc::new(vec![Look { wrap: true, ..Look::plain() }]);
        let sheet = Sheet { rows: vec![vec![cell(0, "una frase bastante más larga que la celda")], vec![cell(0, "a")]], ..Sheet::default() };
        let grid = Grid::new(&m, sheet, looks, (1000, 100));
        assert!(grid.ys[1] > 60.0 && grid.ys[2] - grid.ys[1] < 21.0);
    }
}
