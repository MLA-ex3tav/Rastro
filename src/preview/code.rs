//! El visor de código y de texto: colores, números de línea y selección. Solo se pinta lo que se ve, así que un archivo largo va como uno corto.
use super::*;
use crate::syntax::{self, Kind, Language, State};

/// Una línea más larga no se colorea: habría que recorrerla entera cada vez.
const LONG: usize = 20_000;
/// Con líneas así no hay barra que valga: se parten para que quepan.
const WIDEST: usize = 1000;
const TAB: usize = 4;

struct Letters {
    height: i32,
    font: HFONT,
    /// Lo que ocupa cada letra y cada línea.
    wide: i32,
    tall: i32,
    rise: i32,
}

// Las letras se crean en el hilo que pinta; el texto llega a él sin ellas.
unsafe impl Send for Letters {}

pub(super) struct Code {
    text: String,
    /// Dónde empieza cada línea, y si llega con un comentario o un texto abierto.
    starts: Vec<u32>,
    states: Vec<State>,
    language: Option<&'static Language>,
    /// Dónde empieza cada renglón y de qué línea es: una línea larga puede ocupar varios.
    rows: RefCell<Vec<(u32, u32)>>,
    /// Para cuántas columnas están hechos los renglones.
    columns: Cell<usize>,
    widest: usize,
    wraps: bool,
    letters: RefCell<Option<Letters>>,
    /// Dónde empezó la selección y dónde va.
    pub(super) chosen: Cell<(usize, usize)>,
}

impl Drop for Code {
    fn drop(&mut self) {
        if let Some(letters) = self.letters.borrow_mut().take() {
            unsafe { DeleteObject(letters.font) };
        }
    }
}

/// Cuántas columnas ocupa una letra.
fn cells(c: char, column: usize) -> usize {
    match c {
        '\t' => TAB - column % TAB,
        ' '..='\u{2FF}' => 1,
        '\u{300}'..='\u{36F}' | '\u{200B}'..='\u{200F}' | '\u{FE00}'..='\u{FE0F}' => 0,
        '\u{1100}'..='\u{115F}' | '\u{2E80}'..='\u{A4CF}' | '\u{AC00}'..='\u{D7A3}' | '\u{F900}'..='\u{FAFF}' | '\u{FE30}'..='\u{FE6F}' | '\u{FF00}'..='\u{FF60}' | '\u{1F300}'..='\u{1FAFF}' | '\u{20000}'..='\u{3FFFD}' => 2,
        _ => 1,
    }
}

fn length(text: &str) -> usize {
    if text.bytes().all(|b| (b' '..128).contains(&b)) { text.len() } else { text.chars().fold(0, |at, c| at + cells(c, at)) }
}

impl Code {
    pub(super) fn new(text: String, language: Option<&'static Language>) -> Code {
        let text = if text.contains('\r') { text.replace("\r\n", "\n").replace('\r', "\n") } else { text };
        let mut starts = vec![0];
        starts.extend(memchr::memchr_iter(b'\n', text.as_bytes()).map(|at| at as u32 + 1));
        // El último salto de línea no es una línea más.
        if starts.len() > 1 && starts.last() == Some(&(text.len() as u32)) {
            starts.pop();
        }
        let mut code = Code {
            text, starts, states: Vec::new(), language, rows: RefCell::default(), columns: Cell::new(0), widest: 0, wraps: false, letters: RefCell::default(), chosen: Cell::default(),
        };
        let mut state = State::Free;
        let mut widest = 0;
        for line in 0..code.starts.len() {
            code.states.push(state);
            let text = &code.text[code.line(line)];
            widest = widest.max(length(text));
            if let Some(language) = language.filter(|_| text.len() < LONG) {
                state = language.line(text, state, |_, _| {});
            }
        }
        (code.widest, code.wraps) = (widest, language.is_none() || widest > WIDEST);
        code
    }

    pub(super) fn lines(&self) -> usize {
        self.starts.len()
    }

    fn line(&self, line: usize) -> std::ops::Range<usize> {
        let end = self.starts.get(line + 1).map_or(self.text.len(), |s| *s as usize - 1);
        let from = self.starts[line] as usize;
        // El salto de línea final, si lo hay, queda fuera.
        let end = if line + 1 == self.starts.len() && end > from && self.text.as_bytes()[end - 1] == b'\n' { end - 1 } else { end };
        from..end
    }

    fn row(&self, row: usize) -> std::ops::Range<usize> {
        let rows = self.rows.borrow();
        let (from, line) = rows[row];
        let end = self.line(line as usize).end;
        from as usize..rows.get(row + 1).filter(|r| r.1 == line).map_or(end, |r| r.0 as usize)
    }

    /// Reparte las líneas en renglones de `columns`. Sin partir, uno por línea.
    fn spread(&self, columns: usize) {
        let columns = if self.wraps { columns.max(20) } else { usize::MAX };
        if self.columns.replace(columns) == columns {
            return;
        }
        let mut rows = self.rows.borrow_mut();
        rows.clear();
        for line in 0..self.starts.len() {
            let range = self.line(line);
            rows.push((range.start as u32, line as u32));
            // Una letra ocupa como mucho cuatro columnas, y nunca más que sus bytes salvo el tabulador.
            if range.len() <= columns / TAB || !self.wraps {
                continue;
            }
            let text = &self.text[range.clone()];
            let (mut column, mut space, mut from) = (0, 0, 0);
            for (at, c) in text.char_indices() {
                let wide = cells(c, column);
                if column + wide > columns && at > from {
                    // Por el último espacio, si no deja medio renglón vacío.
                    let cut = if space > from && at - space < columns / 2 { space } else { at };
                    rows.push(((range.start + cut) as u32, line as u32));
                    column = length(&text[cut..at]);
                    from = cut;
                }
                column += cells(c, column);
                if c == ' ' || c == '\t' {
                    space = at + 1;
                }
            }
        }
    }

    fn measure(&self, view: &View) -> (i32, i32, i32) {
        let height = ((view.px(13) as f64 * view.zoom.get()).round() as i32).max(4);
        let mut letters = self.letters.borrow_mut();
        if letters.as_ref().is_none_or(|l| l.height != height) {
            let font = style::font(view.window, height, &["Cascadia Mono", "Consolas"]);
            let mut metric: TEXTMETRICW = unsafe { std::mem::zeroed() };
            unsafe {
                let dc = GetDC(view.window);
                let old = SelectObject(dc, font);
                GetTextMetricsW(dc, &mut metric);
                SelectObject(dc, old);
                ReleaseDC(view.window, dc);
            }
            let tall = (metric.tmHeight as f64 * 1.18).round() as i32;
            let new = Letters { height, font, wide: metric.tmAveCharWidth.max(1), tall: tall.max(1), rise: (tall - metric.tmHeight) / 2 };
            if let Some(old) = letters.replace(new) {
                unsafe { DeleteObject(old.font) };
            }
        }
        letters.as_ref().map_or((1, 1, 0), |l| (l.wide, l.tall, l.rise))
    }

    /// Dónde empieza el texto: a la izquierda van los números.
    fn margin(&self, view: &View, wide: i32) -> i32 {
        if self.language.is_none() { view.px(14) } else { wide * (self.lines().max(100).ilog10() as i32 + 1) + view.px(30) }
    }

    pub(super) fn extent(&self, view: &View, area: &RECT) -> (f64, f64) {
        let (wide, tall, _) = self.measure(view);
        let margin = self.margin(view, wide);
        self.spread(((area.right - margin - view.px(10)) / wide).max(1) as usize);
        let across = if self.wraps { 0 } else { margin + self.widest as i32 * wide + view.px(24) };
        (across.max(area.right) as f64, (self.rows.borrow().len() as f64 + 0.5) * tall as f64 + view.px(12) as f64)
    }

    /// La letra que hay en ese punto.
    fn hit(&self, view: &View, x: i32, y: i32) -> usize {
        let (wide, tall, _) = self.measure(view);
        let scroll = view.scroll.get();
        let row = ((y as f64 + scroll.1 - view.px(6) as f64) / tall as f64).max(0.0) as usize;
        let row = row.min(self.rows.borrow().len().saturating_sub(1));
        let wanted = ((x as f64 + scroll.0 - self.margin(view, wide) as f64) / wide as f64).max(0.0);
        let range = self.row(row);
        let mut column = 0;
        for (at, c) in self.text[range.clone()].char_indices() {
            let next = column + cells(c, column);
            if wanted < (column + next) as f64 / 2.0 {
                return range.start + at;
            }
            column = next;
        }
        range.end
    }

    /// Empieza a elegir, o alarga lo elegido.
    pub(super) fn press(&self, view: &View, x: i32, y: i32, more: bool) {
        let at = self.hit(view, x, y);
        self.chosen.set((if more { self.chosen.get().0 } else { at }, at));
    }

    pub(super) fn word(&self, view: &View, x: i32, y: i32) {
        let at = self.hit(view, x, y);
        let is = |c: char| c.is_alphanumeric() || c == '_';
        let from = self.text[..at].rfind(|c| !is(c)).map_or(0, |i| i + self.text[i..].chars().next().map_or(1, char::len_utf8));
        let to = self.text[at..].find(|c| !is(c)).map_or(self.text.len(), |i| at + i);
        self.chosen.set((from, to));
    }

    pub(super) fn all(&self) {
        self.chosen.set((0, self.text.len()));
    }

    pub(super) fn picked(&self) -> String {
        let (a, b) = self.chosen.get();
        self.text[a.min(b)..a.max(b)].replace('\n', "\r\n")
    }

    pub(super) fn paint(&self, view: &View, dc: HDC, area: &RECT, at: (f64, f64)) {
        let t = view.theme.get();
        let (wide, tall, rise) = self.measure(view);
        self.spread(((area.right - self.margin(view, wide) - view.px(10)) / wide).max(1) as usize);
        let (margin, top) = (self.margin(view, wide), view.px(6) - at.1.round() as i32);
        let left = margin - at.0.round() as i32;
        let count = self.rows.borrow().len();
        let first = ((at.1 - view.px(6) as f64) / tall as f64).max(0.0) as usize;
        let last = (first + (area.bottom / tall) as usize + 2).min(count);
        let (a, b) = self.chosen.get();
        let (a, b) = (a.min(b), a.max(b));
        let font = self.letters.borrow().as_ref().map_or(null_mut(), |l| l.font);
        let selected = if t.dark { style::rgb(0x264F78) } else { style::rgb(0xADD6FF) };
        let guide = if t.dark { style::rgb(0x2C2C2C) } else { style::rgb(0xECECEC) };
        let mut known: (u32, Vec<(usize, Kind)>) = (u32::MAX, Vec::new());
        unsafe {
            let saved = SaveDC(dc);
            IntersectClipRect(dc, if self.language.is_some() { margin - view.px(8) } else { 0 }, 0, area.right, area.bottom);
            SelectObject(dc, font);
            SetBkMode(dc, TRANSPARENT as i32);
            for row in first..last {
                let y = top + row as i32 * tall;
                let range = self.row(row);
                let line = self.rows.borrow()[row].1;
                let whole = self.line(line as usize);
                if known.0 != line {
                    known = (line, Vec::new());
                    let text = &self.text[whole.clone()];
                    match self.language.filter(|_| text.len() < LONG) {
                        Some(language) => _ = language.line(text, self.states[line as usize], |end, kind| match known.1.last_mut() {
                            Some(last) if last.1 == kind => last.0 = whole.start + end,
                            _ => known.1.push((whole.start + end, kind)),
                        }),
                        None => known.1.push((whole.end, Kind::Plain)),
                    }
                }
                let text = &self.text[range.clone()];
                // Las rayas que enseñan a qué altura está cada bloque.
                if self.language.is_some() && range.start == whole.start {
                    let mut column = 0;
                    for c in text.chars().take_while(|c| matches!(c, ' ' | '\t')) {
                        if column > 0 && column % TAB == 0 {
                            let x = left + column as i32 * wide;
                            fill(dc, &RECT { left: x, top: y, right: x + 1, bottom: y + tall }, guide);
                        }
                        column += cells(c, column);
                    }
                }
                if a < b && a <= range.end && b > range.start {
                    let from = length(&text[..a.max(range.start) - range.start]);
                    let to = length(&text[..b.min(range.end) - range.start]);
                    // Un salto de línea elegido se ve como un poco más de fondo.
                    let more = i32::from(b > range.end) * wide / 2;
                    fill(dc, &RECT { left: left + from as i32 * wide, top: y, right: left + to as i32 * wide + more, bottom: y + tall }, selected);
                }
                let (mut from, mut column) = (range.start, 0usize);
                for (end, kind) in known.1.iter().filter(|p| p.0 > range.start) {
                    if from >= range.end || left + column as i32 * wide > area.right {
                        break;
                    }
                    let end = (*end).min(range.end);
                    column = self.write(dc, &self.text[from..end], left, y + rise, column, wide, area.right, colour(*kind, &t));
                    from = end;
                }
            }
            RestoreDC(dc, saved);
            if self.language.is_some() {
                let old = SelectObject(dc, font);
                SetTextColor(dc, if t.dark { style::rgb(0x6E7681) } else { style::rgb(0x8C959F) });
                SetBkMode(dc, TRANSPARENT as i32);
                SetTextAlign(dc, TA_RIGHT);
                let mut before = if first > 0 { self.rows.borrow()[first - 1].1 } else { u32::MAX };
                for row in first..last {
                    let line = self.rows.borrow()[row].1;
                    if std::mem::replace(&mut before, line) != line {
                        let text: Vec<u16> = (line + 1).to_string().encode_utf16().collect();
                        ExtTextOutW(dc, margin - view.px(18), top + row as i32 * tall + rise, 0, null(), text.as_ptr(), text.len() as u32, null());
                    }
                }
                SetTextAlign(dc, TA_LEFT);
                SelectObject(dc, old);
            }
        }
    }

    /// Un trozo del mismo color. Devuelve en qué columna acaba.
    #[allow(clippy::too_many_arguments)]
    unsafe fn write(&self, dc: HDC, text: &str, left: i32, y: i32, mut column: usize, wide: i32, right: i32, color: u32) -> usize {
        let (mut out, mut steps) = (Vec::<u16>::with_capacity(text.len()), Vec::<i32>::with_capacity(text.len()));
        let start = column;
        for c in text.chars() {
            let size = cells(c, column);
            let x = left + column as i32 * wide;
            column += size;
            // Lo que queda a un lado solo cuenta para saber dónde va lo siguiente.
            if x > right {
                continue;
            }
            let shown = if c == '\t' { ' ' } else { c };
            let mut pair = [0; 2];
            for (i, unit) in shown.encode_utf16(&mut pair).iter().enumerate() {
                out.push(*unit);
                steps.push(if i == 0 { size as i32 * wide } else { 0 });
            }
        }
        if !out.is_empty() && !text.trim().is_empty() {
            unsafe {
                SetTextColor(dc, color);
                let mut x = left + start as i32 * wide;
                for (text, steps) in out.chunks(4000).zip(steps.chunks(4000)) {
                    ExtTextOutW(dc, x, y, 0, null(), text.as_ptr(), text.len() as u32, steps.as_ptr());
                    x += steps.iter().sum::<i32>();
                }
            }
        }
        column
    }
}

fn colour(kind: Kind, t: &Theme) -> u32 {
    let (light, dark) = match kind {
        Kind::Plain => return if t.dark { style::rgb(0xD4D4D4) } else { style::rgb(0x1F2328) },
        Kind::Comment => (0x5F7D4E, 0x6A9955),
        Kind::Text => (0xA31515, 0xCE9178),
        Kind::Number => (0x098658, 0xB5CEA8),
        Kind::Word => (0x0F4FD6, 0x569CD6),
        Kind::Type => (0x1F7A8C, 0x4EC9B0),
        Kind::Call => (0x795E26, 0xDCDCAA),
        Kind::Mark => (0x0451A5, 0x9CDCFE),
        Kind::Tag => (0x800000, 0x569CD6),
    };
    style::rgb(if t.dark { dark } else { light })
}

pub(super) fn language(row: &Row) -> Option<&'static Language> {
    syntax::language(&row.extension(), &row.name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(code: &Code) -> Vec<&str> {
        let count = code.rows.borrow().len();
        (0..count).map(|r| &code.text[code.row(r)]).collect()
    }

    #[test]
    fn wraps_text_by_words_and_leaves_code_alone() {
        let text = "uno dos tres cuatro cinco seis\r\n\r\nfin\r\n";
        let plain = Code::new(text.into(), None);
        plain.spread(20);
        assert_eq!(rows(&plain), ["uno dos tres cuatro ", "cinco seis", "", "fin"]);
        plain.spread(100);
        assert_eq!(rows(&plain), ["uno dos tres cuatro cinco seis", "", "fin"]);
        let code = Code::new(text.into(), syntax::language("rs", ""));
        code.spread(20);
        assert_eq!((rows(&code).len(), code.widest), (3, 30));
        // Una línea descomunal se parte aunque sea código, y copiarla la devuelve entera.
        let long = Code::new("x".repeat(5000), syntax::language("json", ""));
        long.spread(100);
        assert_eq!(rows(&long).len(), 50);
        long.all();
        assert_eq!(long.picked().len(), 5000);
    }

    #[test]
    fn copies_with_the_line_breaks_of_windows() {
        let code = Code::new("a\nb\n".into(), None);
        assert_eq!(code.lines(), 2);
        code.all();
        assert_eq!(code.picked(), "a\r\nb\r\n");
        assert_eq!(Code::new(String::new(), None).lines(), 1);
    }

    #[test]
    fn letters_take_their_columns() {
        assert_eq!((length("a\tb"), length("\t"), length("año"), length("日本"), length("e\u{301}")), (5, 4, 3, 4, 1));
        let mut wide = Code::new("ñ".repeat(100) + " " + &"日".repeat(60), None);
        wide.wraps = true;
        wide.spread(40);
        assert!(rows(&wide).iter().all(|r| length(r) <= 40));
        assert_eq!(rows(&wide).concat(), wide.text);
    }
}
