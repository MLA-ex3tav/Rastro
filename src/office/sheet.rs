//! Hojas de cálculo: cada hoja es una página ancha con sus celdas. También los CSV y el contenido de los ZIP.

use std::collections::HashMap;

use roxmltree::Node;

use super::{Links, Package, Palette, get, hex, kid, kids, link, number, on, parse};
use crate::{
    lang::{self, Text},
    document::{Area, Document, Item, Measure, Page, Shape, Style},
    style::{self, rgb},
};

pub const ROWS: usize = 2000;
pub const COLUMNS: usize = 100;
const SHEETS: usize = 40;
const HEAD: f32 = 22.0;
const SIDE: f32 = 46.0;
const TITLE: f32 = 40.0;
const GRID: u32 = rgb(0xD9D9D9);

#[derive(Clone)]
struct Look {
    style: Style,
    fill: Option<u32>,
    /// -1 izquierda, 0 centro, 1 derecha.
    align: Option<i8>,
    format: String,
    border: bool,
}

struct Cell {
    text: String,
    /// Los números van a la derecha.
    right: bool,
    look: usize,
}

#[derive(Default)]
struct Grid {
    title: String,
    cells: HashMap<(usize, usize), Cell>,
    rows: usize,
    columns: usize,
    widths: HashMap<usize, f32>,
    heights: HashMap<usize, f32>,
    /// Fila, columna, filas y columnas que ocupa.
    merges: Vec<(usize, usize, usize, usize)>,
    cut: bool,
}

fn plain() -> Look {
    Look { style: Style::new("Calibri", 14.67), fill: None, align: None, format: String::new(), border: false }
}

pub fn read(package: &mut Package) -> Option<Document> {
    let part = package.links("").kind("officeDocument").map_or("xl/workbook.xml".to_owned(), str::to_owned);
    let text = package.text(&part)?;
    let book = parse(&text)?;
    let links = package.links(&part);
    let palette = Palette::read(package, links.kind("theme"));
    let shared = shared(package, &links);
    let looks = looks(package, &links, &palette);
    let old_dates = kid(book.root_element(), "workbookPr").and_then(|p| get(p, "date1904")).is_some_and(|v| v != "0" && v != "false");
    let mut grids = Vec::new();
    let mut total = 0;
    for sheet in kids(kid(book.root_element(), "sheets")?, "sheet").filter(|s| get(*s, "state").is_none_or(|s| s == "visible")) {
        total += 1;
        if grids.len() >= SHEETS {
            continue;
        }
        let Some(text) = link(sheet, "id").and_then(|id| links.id(id)).and_then(|p| package.text(p)) else { continue };
        let Some(xml) = parse(&text) else { continue };
        let mut grid = Grid { title: get(sheet, "name").unwrap_or_default().into(), ..Grid::default() };
        fill_grid(&mut grid, xml.root_element(), &shared, &looks, old_dates);
        grids.push(grid);
    }
    let summary = if total == 1 { t!("1 hoja", "1 sheet").into() } else { tf!("{total} hojas", "{total} sheets", total = total) };
    Some(draw_grids(grids, &looks, summary))
}

fn shared(package: &mut Package, links: &Links) -> Vec<String> {
    let Some(text) = links.kind("sharedStrings").and_then(|p| package.text(p)) else { return Vec::new() };
    let Some(xml) = parse(&text) else { return Vec::new() };
    kids(xml.root_element(), "si").map(words).collect()
}

/// El texto de una celda, sin la guía de pronunciación japonesa.
fn words(node: Node) -> String {
    node.descendants().filter(|n| n.tag_name().name() == "t" && n.parent().is_none_or(|p| p.tag_name().name() != "rPh")).filter_map(|n| n.text()).collect()
}

fn looks(package: &mut Package, links: &Links, palette: &Palette) -> Vec<Look> {
    let Some(text) = links.kind("styles").and_then(|p| package.text(p)) else { return vec![plain()] };
    let Some(xml) = parse(&text) else { return vec![plain()] };
    let root = xml.root_element();
    let color = |node: Node| -> Option<u32> {
        if let Some(value) = get(node, "rgb") {
            return hex(value);
        }
        if let Some(theme) = number(node, "theme") {
            let name = ["lt1", "dk1", "lt2", "dk2", "accent1", "accent2", "accent3", "accent4", "accent5", "accent6"].get(theme as usize)?;
            let base = palette.named(name)?;
            let tint = number(node, "tint").unwrap_or(0.0).clamp(-1.0, 1.0);
            let (h, s, l) = super::to_hsl(base);
            return Some(super::from_hsl(h, s, if tint < 0.0 { l * (1.0 + tint) } else { l + (1.0 - l) * tint }));
        }
        // Los colores numerados de los Excel antiguos: solo los básicos.
        match number(node, "indexed")? as u32 {
            0 | 8 => Some(0),
            1 | 9 => Some(0xFF_FFFF),
            2 | 10 => Some(rgb(0xFF0000)),
            3 | 11 => Some(rgb(0x00FF00)),
            4 | 12 => Some(rgb(0x0000FF)),
            5 | 13 => Some(rgb(0xFFFF00)),
            22 => Some(rgb(0xC0C0C0)),
            _ => None,
        }
    };
    let list = |name, item| kid(root, name).map(|n| kids(n, item).collect::<Vec<_>>()).unwrap_or_default();
    let fonts: Vec<Style> = list("fonts", "font")
        .into_iter()
        .map(|f| {
            let mut style = Style::new(kid(f, "name").and_then(|n| get(n, "val")).unwrap_or("Calibri"), kid(f, "sz").and_then(|s| number(s, "val")).unwrap_or(11.0).clamp(1.0, 200.0) * 96.0 / 72.0);
            let is = |name| kid(f, name).is_some_and(on);
            (style.face.bold, style.face.italic, style.face.underline, style.face.strike) = (is("b"), is("i"), is("u"), is("strike"));
            style.color = kid(f, "color").and_then(color).unwrap_or(0);
            style
        })
        .collect();
    let fills: Vec<Option<u32>> = list("fills", "fill")
        .into_iter()
        .map(|f| {
            let pattern = kid(f, "patternFill")?;
            if matches!(get(pattern, "patternType"), None | Some("none")) { None } else { kid(pattern, "fgColor").and_then(color) }
        })
        .collect();
    let borders: Vec<bool> = list("borders", "border").into_iter().map(|b| b.children().any(|side| get(side, "style").is_some_and(|s| s != "none"))).collect();
    let formats: HashMap<u32, String> = list("numFmts", "numFmt").into_iter().filter_map(|f| Some((number(f, "numFmtId")? as u32, get(f, "formatCode")?.to_owned()))).collect();
    let mut out: Vec<Look> = list("cellXfs", "xf")
        .into_iter()
        .map(|x| {
            let at = |name| number(x, name).unwrap_or(0.0) as usize;
            let id = at("numFmtId") as u32;
            Look {
                style: fonts.get(at("fontId")).cloned().unwrap_or(plain().style),
                fill: fills.get(at("fillId")).copied().flatten(),
                align: match kid(x, "alignment").and_then(|a| get(a, "horizontal")) {
                    Some("left") => Some(-1),
                    Some("center" | "centerContinuous") => Some(0),
                    Some("right") => Some(1),
                    _ => None,
                },
                format: formats.get(&id).cloned().unwrap_or_else(|| built_in(id).into()),
                border: borders.get(at("borderId")).copied().unwrap_or(false),
            }
        })
        .collect();
    if out.is_empty() {
        out.push(plain());
    }
    out
}

fn built_in(id: u32) -> &'static str {
    match id {
        1 => "0",
        2 => "0.00",
        3 | 37 | 38 => "#,##0",
        4 | 39 | 40 => "#,##0.00",
        9 => "0%",
        10 => "0.00%",
        11 => "0.00E+00",
        14 => t!("dd/mm/yyyy", "yyyy-mm-dd"),
        15 => "d-mmm-yy",
        16 => "d-mmm",
        17 => "mmm-yy",
        18..=21 => "h:mm:ss",
        22 => t!("dd/mm/yyyy h:mm", "yyyy-mm-dd h:mm"),
        41 | 43 => "#,##0.00",
        42 | 44 => "#,##0.00",
        45 => "mm:ss",
        _ => "",
    }
}

/// "BC12" es la fila 11 y la columna 54.
fn place(name: &str) -> Option<(usize, usize)> {
    let split = name.find(|c: char| c.is_ascii_digit())?;
    let letters = &name[..split];
    if letters.is_empty() || letters.len() > 3 {
        return None;
    }
    let column = letters.bytes().try_fold(0usize, |n, b| b.is_ascii_alphabetic().then(|| n * 26 + (b.to_ascii_uppercase() - b'A') as usize + 1))?;
    Some((name[split..].parse::<usize>().ok()?.checked_sub(1)?, column - 1))
}

fn letters(mut column: usize) -> String {
    let mut out = String::new();
    loop {
        out.insert(0, (b'A' + (column % 26) as u8) as char);
        if column < 26 {
            return out;
        }
        column = column / 26 - 1;
    }
}

fn fill_grid(grid: &mut Grid, root: Node, shared: &[String], looks: &[Look], old_dates: bool) {
    for column in kid(root, "cols").map(|c| kids(c, "col").collect::<Vec<_>>()).unwrap_or_default() {
        let (from, to) = (number(column, "min").unwrap_or(1.0) as usize, number(column, "max").unwrap_or(1.0) as usize);
        let hidden = get(column, "hidden").is_some_and(|h| h != "0" && h != "false");
        let width = if hidden { 0.0 } else { number(column, "width").map_or(64.0, |w| w * 7.0 + 5.0).clamp(0.0, 900.0) };
        for at in from.max(1)..=to.min(COLUMNS) {
            grid.widths.insert(at - 1, width);
        }
    }
    let Some(data) = kid(root, "sheetData") else { return };
    let mut next = 0;
    for row in kids(data, "row") {
        let r = number(row, "r").map_or(next, |r| (r as usize).saturating_sub(1));
        next = r + 1;
        if r >= ROWS {
            grid.cut = true;
            break;
        }
        if get(row, "hidden").is_some_and(|h| h != "0" && h != "false") {
            grid.heights.insert(r, 0.0);
        } else if let Some(height) = number(row, "ht") {
            grid.heights.insert(r, (height * 96.0 / 72.0).clamp(2.0, 600.0));
        }
        let mut c = 0;
        for cell in kids(row, "c") {
            let at = get(cell, "r").and_then(place).map_or(c, |p| p.1);
            c = at + 1;
            if at >= COLUMNS {
                grid.cut = true;
                continue;
            }
            let look = number(cell, "s").map_or(0, |s| s as usize).min(looks.len() - 1);
            let value = kid(cell, "v").and_then(|v| v.text()).unwrap_or_default();
            let (text, right) = match get(cell, "t") {
                Some("s") => (value.parse::<usize>().ok().and_then(|i| shared.get(i)).cloned().unwrap_or_default(), false),
                Some("inlineStr") => (kid(cell, "is").map(words).unwrap_or_default(), false),
                Some("b") => (if value == "1" { "VERDADERO" } else { "FALSO" }.into(), false),
                Some("str" | "e" | "d") => (value.to_owned(), false),
                _ => match value.parse::<f64>() {
                    Ok(n) => (shown(n, &looks[look].format, old_dates), true),
                    Err(_) => (value.to_owned(), false),
                },
            };
            let l = &looks[look];
            if !text.is_empty() || l.fill.is_some() || l.border {
                grid.rows = grid.rows.max(r + 1);
                grid.columns = grid.columns.max(at + 1);
                grid.cells.insert((r, at), Cell { text, right, look });
            }
        }
    }
    for merge in kid(root, "mergeCells").map(|m| kids(m, "mergeCell").collect::<Vec<_>>()).unwrap_or_default().into_iter().take(5000) {
        if let Some((from, to)) = get(merge, "ref").and_then(|r| r.split_once(':'))
            && let (Some(a), Some(b)) = (place(from), place(to))
            && a.0 < ROWS && a.1 < COLUMNS && b.0 >= a.0 && b.1 >= a.1
        {
            grid.merges.push((a.0, a.1, b.0.min(ROWS - 1) - a.0 + 1, b.1.min(COLUMNS - 1) - a.1 + 1));
        }
    }
}

/// Un número tal como lo enseñaría Excel con ese formato.
fn shown(n: f64, format: &str, old_dates: bool) -> String {
    let sections: Vec<&str> = format.split(';').collect();
    let (section, n) = match sections.as_slice() {
        [_, negative, ..] if n < 0.0 && !negative.is_empty() => (*negative, n.abs()),
        [_, _, zero, ..] if n == 0.0 => (*zero, n),
        _ => (sections[0], n),
    };
    // Lo que va entre comillas o corchetes no es formato: el símbolo de moneda sale de `[$€-C0A]`.
    let (mut code, mut before, mut after, mut chars) = (String::new(), String::new(), String::new(), section.chars());
    while let Some(c) = chars.next() {
        let mut literal = |text: &str, code: &str| if code.contains(['0', '#', '?']) { after += text } else { before += text };
        match c {
            '"' => literal(&chars.by_ref().take_while(|c| *c != '"').collect::<String>(), &code),
            '[' => {
                let inside: String = chars.by_ref().take_while(|c| *c != ']').collect();
                if let Some(money) = inside.strip_prefix('$') {
                    literal(money.split('-').next().unwrap_or_default(), &code);
                } else if matches!(inside.as_str(), "h" | "hh" | "m" | "mm" | "s" | "ss") {
                    code += &inside;
                }
            }
            '\\' => literal(&chars.next().map(String::from).unwrap_or_default(), &code),
            '_' => {
                chars.next();
                literal(" ", &code);
            }
            '*' => drop(chars.next()),
            '€' | '$' | '£' | '¥' | '(' | ')' | '+' => literal(&c.to_string(), &code),
            '-' | ' ' if !code.to_lowercase().contains(['d', 'm', 'y', 'h', 's']) => literal(&c.to_string(), &code),
            c => code.push(c),
        }
    }
    let lower = code.to_lowercase();
    if lower.contains(['d', 'y', 'h', 's']) || (lower.contains('m') && !lower.contains(['0', '#'])) {
        return date(n, &lower, old_dates);
    }
    if code.is_empty() || lower.contains("general") || code == "@" {
        let text = if n != 0.0 && !(1e-9..1e15).contains(&n.abs()) { format!("{n:E}") } else { format!("{}", (n * 1e9).round() / 1e9) };
        return format!("{before}{}{after}", text.replace('.', lang::decimal()));
    }
    let percent = code.contains('%');
    let n = if percent { n * 100.0 } else { n };
    let decimals = code.split_once('.').map_or(0, |(_, d)| d.chars().take_while(|c| matches!(c, '0' | '#' | '?')).count()).min(15);
    if code.contains(['E', 'e']) {
        return format!("{n:.decimals$E}").replace('.', lang::decimal());
    }
    let text = format!("{:.decimals$}", n.abs());
    let (whole, part) = text.split_once('.').unwrap_or((&text, ""));
    let whole = if code.contains(',') { whole.parse::<usize>().map_or(whole.to_owned(), style::thousands) } else { whole.to_owned() };
    let sign = if n < 0.0 && text.contains(|c: char| ('1'..='9').contains(&c)) { "-" } else { "" };
    format!("{sign}{before}{whole}{}{part}{}{after}", if part.is_empty() { "" } else { lang::decimal() }, if percent { "%" } else { "" }).trim().to_owned()
}

fn date(n: f64, code: &str, old: bool) -> String {
    const MONTHS: [Text; 12] = [
        Text("enero", "January"), Text("febrero", "February"), Text("marzo", "March"), Text("abril", "April"),
        Text("mayo", "May"), Text("junio", "June"), Text("julio", "July"), Text("agosto", "August"),
        Text("septiembre", "September"), Text("octubre", "October"), Text("noviembre", "November"), Text("diciembre", "December"),
    ];
    const DAYS: [Text; 7] = [
        Text("domingo", "Sunday"), Text("lunes", "Monday"), Text("martes", "Tuesday"), Text("miércoles", "Wednesday"),
        Text("jueves", "Thursday"), Text("viernes", "Friday"), Text("sábado", "Saturday"),
    ];
    if !(0.0..2_958_466.0).contains(&n) {
        return n.to_string();
    }
    let seconds = (n * 86_400.0).round() as i64;
    let (days, time) = (seconds / 86_400 + if old { 1462 } else { 0 }, seconds % 86_400);
    // Excel cree que 1900 fue bisiesto: hasta el 1 de marzo hay un día de diferencia.
    let z = days + if days < 60 { 1 } else { 0 } - 25_569 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (day, month) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    let year = yoe + era * 400 + i64::from(month <= 2);
    let half = code.contains("am/pm") || code.contains("a/p");
    let code = code.replace("am/pm", "\u{1}").replace("a/p", "\u{1}");
    let letters: Vec<char> = code.chars().collect();
    let (mut out, mut at, mut after_hour) = (String::new(), 0, false);
    while at < letters.len() {
        let c = letters[at];
        let run = letters[at..].iter().take_while(|l| **l == c).count();
        at += run;
        let two = |v: i64| if run >= 2 { format!("{v:02}") } else { v.to_string() };
        match c {
            'y' => out += &if run > 2 { format!("{year:04}") } else { format!("{:02}", year % 100) },
            // «m» son minutos junto a horas o segundos, y meses en otro caso.
            'm' if after_hour || letters[at..].iter().find(|l| l.is_alphabetic()) == Some(&'s') => out += &two(time / 60 % 60),
            'm' => {
                let name = MONTHS[month as usize - 1].get();
                out += &match run { 1 | 2 => two(month), 3 => name.chars().take(3).collect(), _ => name.to_owned() };
            }
            'd' if run > 2 => {
                let name = DAYS[(z - 719_468 + 4).rem_euclid(7) as usize].get();
                out += &if run == 3 { name.chars().take(3).collect::<String>() } else { name.to_owned() };
            }
            'd' => out += &two(day),
            'h' => out += &two(if half { (time / 3600 + 11) % 12 + 1 } else { time / 3600 }),
            's' => out += &two(time % 60),
            '\u{1}' => out += if time < 43_200 { t!("a. m.", "AM") } else { t!("p. m.", "PM") },
            '0' | '#' | '@' => {}
            c => out.extend(std::iter::repeat_n(c, run)),
        }
        if c.is_alphabetic() {
            after_hour = c == 'h';
        }
    }
    out.trim().trim_end_matches('.').to_owned() + if out.ends_with("m.") { "." } else { "" }
}

fn draw_grids(grids: Vec<Grid>, looks: &[Look], summary: String) -> Document {
    let m = Measure::new();
    let mut cut = false;
    let mut pages = Vec::new();
    for grid in grids {
        cut |= grid.cut;
        pages.push(draw_grid(&m, grid, looks));
    }
    // Todas con el mismo ancho, para que no bailen al pasar de una a otra.
    let widest = pages.iter().map(|p| p.width).fold(0.0, f32::max);
    pages.iter_mut().for_each(|p| p.width = widest);
    let summary = if cut { tf!("{summary} (solo el principio)", "{summary} (only the beginning)", summary = summary) } else { summary };
    Document { pages, images: Vec::new(), summary, natural: true }
}

fn draw_grid(m: &Measure, mut grid: Grid, looks: &[Look]) -> Page {
    // Unas celdas vacías alrededor, como en Excel: ahí cabe el texto que se sale de la suya.
    let rows = grid.merges.iter().map(|m| m.0 + m.2).fold(grid.rows.max(12), usize::max).min(ROWS);
    let columns = grid.merges.iter().map(|m| m.1 + m.3).fold(grid.columns.max(8), usize::max).min(COLUMNS);
    // Excel pone ##### si un número no cabe. Aquí la columna no se puede ensanchar a mano: se ensancha sola.
    for (&(r, c), cell) in grid.cells.iter().filter(|(_, cell)| cell.right) {
        let width = grid.widths.entry(c).or_insert(72.0);
        if *width > 0.0 && !grid.merges.iter().any(|m| (m.0, m.1) == (r, c)) {
            *width = width.max((m.width(&looks[cell.look].style, &cell.text) + 8.0).min(400.0));
        }
    }
    let edges = |count: usize, start: f32, size: &dyn Fn(usize) -> f32| -> Vec<f32> {
        let mut at = start;
        std::iter::once(start).chain((0..count).map(|i| { at += size(i); at })).collect()
    };
    let xs = edges(columns, SIDE, &|c| grid.widths.get(&c).copied().unwrap_or(72.0));
    let ys = edges(rows, TITLE + HEAD, &|r| grid.heights.get(&r).copied().unwrap_or(20.0));
    let (right, bottom) = (xs[columns], ys[rows]);
    let mut items = Vec::new();
    let block = |x: f32, y: f32, w: f32, h: f32, color| Item::Shape { area: Area { x, y, w, h }, shape: Shape::Box, fill: Some(color), line: None };
    let quiet = Style { color: rgb(0x5D5D5D), ..Style::new("Segoe UI", 12.0) };
    let mut title = Style::new("Segoe UI", 16.0);
    title.face.bold = true;
    items.push(Item::Text { x: 10.0, y: 26.0, style: title, text: grid.title.clone() });
    items.push(block(0.0, TITLE, right, HEAD, rgb(0xF3F3F3)));
    items.push(block(0.0, TITLE, SIDE, bottom - TITLE, rgb(0xF3F3F3)));
    for c in 0..columns {
        let (name, w) = (letters(c), xs[c + 1] - xs[c]);
        if w > 8.0 {
            items.push(Item::Text { x: xs[c] + (w - m.width(&quiet, &name)) / 2.0, y: TITLE + 15.0, style: quiet.clone(), text: name });
        }
    }
    for r in 0..rows {
        if ys[r + 1] - ys[r] > 6.0 {
            let name = (r + 1).to_string();
            items.push(Item::Text { x: SIDE - 6.0 - m.width(&quiet, &name), y: (ys[r] + ys[r + 1]) / 2.0 + 4.0, style: quiet.clone(), text: name });
        }
    }
    let covered: std::collections::HashSet<(usize, usize)> = grid.merges.iter().filter(|m| m.2 * m.3 < 20_000)
        .flat_map(|&(r, c, h, w)| (r..r + h).flat_map(move |y| (c..c + w).map(move |x| (y, x))).filter(move |p| *p != (r, c))).collect();
    let spans: HashMap<(usize, usize), (usize, usize)> = grid.merges.iter().map(|&(r, c, h, w)| ((r, c), (h, w))).collect();
    let area_of = |r: usize, c: usize| {
        let (h, w) = spans.get(&(r, c)).copied().unwrap_or((1, 1));
        (xs[c], ys[r], xs[(c + w).min(columns)], ys[(r + h).min(rows)])
    };
    for (x, _) in xs.iter().zip(0..) {
        items.push(block(*x, TITLE, 1.0, bottom - TITLE, GRID));
    }
    for y in std::iter::once(&TITLE).chain(&ys) {
        items.push(block(0.0, *y, right, 1.0, GRID));
    }
    let mut order: Vec<&(usize, usize)> = grid.cells.keys().filter(|p| !covered.contains(p)).collect();
    order.sort();
    let mut texts = Vec::new();
    for &(r, c) in order {
        let cell = &grid.cells[&(r, c)];
        let look = &looks[cell.look];
        let (left, top, mut end, low) = area_of(r, c);
        if end - left < 1.0 || low - top < 1.0 {
            continue;
        }
        if look.fill.is_some() || spans.contains_key(&(r, c)) {
            items.push(block(left + 1.0, top + 1.0, end - left - 1.0, low - top - 1.0, look.fill.unwrap_or(0xFF_FFFF)));
        }
        if look.border {
            items.push(Item::Shape { area: Area { x: left, y: top, w: end - left, h: low - top }, shape: Shape::Box, fill: None, line: Some((rgb(0x7F7F7F), 1.0)) });
        }
        if cell.text.is_empty() {
            continue;
        }
        let align = look.align.unwrap_or(if cell.right { 1 } else { -1 });
        let line = look.style.size * 1.25;
        let fits = (((low - top) / line) as usize).max(1);
        let lines: Vec<&str> = cell.text.lines().take(fits).collect();
        // Un texto largo se extiende por las celdas vacías que tenga a la derecha.
        if align < 0 && !cell.right && !spans.contains_key(&(r, c)) {
            let mut next = c + 1;
            while next < columns && grid.cells.get(&(r, next)).is_none_or(|n| n.text.is_empty()) && !covered.contains(&(r, next)) {
                end = xs[next + 1];
                next += 1;
            }
        }
        // Tapa las rayas por las que pasa el texto.
        let own = area_of(r, c).2;
        if end > own {
            let over = lines.iter().map(|t| m.width(&look.style, t)).fold(0.0, f32::max) + left + 5.0;
            for x in xs.iter().filter(|x| **x >= own && **x < over.min(end)) {
                items.push(block(*x, top + 1.0, 1.0, low - top - 1.0, look.fill.unwrap_or(0xFF_FFFF)));
            }
        }
        let height = line * lines.len() as f32;
        let mut y = if lines.len() > 1 { top } else { (low - height).min((top + low - height) / 2.0) } + look.style.size;
        for text in lines {
            let room = end - left - 6.0;
            let mut text = text.replace('\t', "    ");
            if text.chars().count() > 2000 {
                text = text.chars().take(2000).collect();
            }
            let mut width = m.width(&look.style, &text);
            if width > room {
                if cell.right {
                    text = "#".repeat((room / m.width(&look.style, "#").max(1.0)) as usize);
                } else {
                    // Por mitades: medir letra a letra sería lento con celdas enormes.
                    let letters: Vec<char> = text.chars().collect();
                    let (mut low, mut high) = (0, letters.len());
                    while low < high {
                        let middle = (low + high).div_ceil(2);
                        if m.width(&look.style, &letters[..middle].iter().collect::<String>()) <= room { low = middle } else { high = middle - 1 }
                    }
                    text = letters[..low].iter().collect();
                }
                width = m.width(&look.style, &text);
            }
            let x = match align { 1 => end - 3.0 - width, 0 => left + (end - left - width) / 2.0, _ => left + 3.0 };
            texts.push(Item::Text { x, y, style: look.style.clone(), text });
            y += line;
        }
    }
    items.append(&mut texts);
    Page { width: right + 1.0, height: bottom + 1.0, items }
}

/// Un CSV: el separador es el que más se repite en la primera línea.
pub fn table(text: &str, title: &str) -> Option<Document> {
    let first = text.lines().next()?;
    let mark = [';', '\t', ',', '|'].into_iter().max_by_key(|c| (first.matches(*c).count(), *c == ';')).filter(|c| first.contains(*c))?;
    let mut rows: Vec<Vec<String>> = vec![vec![String::new()]];
    let (mut quoted, mut chars) = (false, text.chars().peekable());
    let mut cut = false;
    while let Some(c) = chars.next() {
        let cell = rows.last_mut().unwrap().last_mut().unwrap();
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                chars.next();
                cell.push('"');
            }
            '"' if quoted || cell.is_empty() => quoted = !quoted,
            '\r' => {}
            '\n' if !quoted => {
                if rows.len() >= ROWS {
                    cut = chars.peek().is_some();
                    break;
                }
                rows.push(vec![String::new()]);
            }
            c if c == mark && !quoted => rows.last_mut().unwrap().push(String::new()),
            c => cell.push(c),
        }
    }
    Some(simple(title, rows, cut, "", 0))
}

/// Lo que hay dentro de un ZIP, sin descomprimir nada.
pub fn listing(path: &str) -> Option<Document> {
    let mut package = Package::open(path)?;
    let count = package.zip.len();
    let mut rows = vec![vec![t!("Nombre", "Name").to_owned(), t!("Tamaño", "Size").into(), t!("Comprimido", "Compressed").into(), t!("Fecha", "Date").into()]];
    for at in 0..count.min(ROWS - 1) {
        let Ok(file) = package.zip.by_index_raw(at) else { continue };
        let sizes = if file.is_dir() { [String::new(), String::new()] } else { [file.size(), file.compressed_size()].map(style::short_size) };
        let when = file.last_modified().map(|d| format!("{:02}/{:02}/{} {}:{:02}", d.day(), d.month(), d.year(), d.hour(), d.minute())).unwrap_or_default();
        let [size, packed] = sizes;
        rows.push(vec![file.name().map(|n| n.into_owned()).unwrap_or_default(), size, packed, when]);
    }
    Some(contents(rows, count, false))
}

/// La lista de lo que hay en un archivo comprimido. La primera fila son los títulos.
pub fn contents(mut rows: Vec<Vec<String>>, count: usize, cut: bool) -> Document {
    rows.truncate(ROWS);
    let summary = match count {
        1 => t!("1 elemento", "1 item").to_owned(),
        n if cut => tf!("más de {n} elementos", "more than {n} items", n = style::thousands(n)),
        n => tf!("{n} elementos", "{n} items", n = style::thousands(n)),
    };
    simple(t!("Contenido", "Contents"), rows, cut || count >= ROWS, &summary, 1)
}

fn simple(title: &str, rows: Vec<Vec<String>>, cut: bool, summary: &str, bold: usize) -> Document {
    let summary = if summary.is_empty() { tf!("{rows} filas", "{rows} rows", rows = style::thousands(rows.len())) } else { summary.to_owned() };
    let looks = both_looks();
    draw_grids(vec![grid_of(&looks, title, rows, cut, bold)], &looks, summary)
}

/// Varias hojas sin formato, cada una con su nombre y si está cortada.
pub fn several(sheets: Vec<(String, Vec<Vec<String>>, bool)>, summary: &str) -> Document {
    let looks = both_looks();
    draw_grids(sheets.into_iter().map(|(name, rows, cut)| grid_of(&looks, &name, rows, cut, 0)).collect(), &looks, summary.to_owned())
}

fn both_looks() -> [Look; 2] {
    let mut heading = plain();
    heading.style.face.bold = true;
    [plain(), heading]
}

fn grid_of(looks: &[Look; 2], title: &str, rows: Vec<Vec<String>>, cut: bool, bold: usize) -> Grid {
    let m = Measure::new();
    let mut grid = Grid { title: title.into(), rows: rows.len(), cut, ..Grid::default() };
    for (r, row) in rows.into_iter().enumerate() {
        for (c, text) in row.into_iter().enumerate().take(COLUMNS) {
            grid.columns = grid.columns.max(c + 1);
            if text.is_empty() {
                continue;
            }
            let look = usize::from(r < bold);
            // El ancho, según lo que hay en las primeras filas.
            if r < 200 {
                let width = (m.width(&looks[look].style, &text.chars().take(80).collect::<String>()) + 12.0).clamp(50.0, 420.0);
                let widest = grid.widths.entry(c).or_insert(50.0);
                *widest = widest.max(width);
            }
            let right = text.starts_with(|c: char| c.is_ascii_digit() || c == '-') && text.chars().all(|c| c.is_ascii_digit() || matches!(c, '.' | ',' | '-' | '%'));
            grid.cells.insert((r, c), Cell { text, right, look });
        }
    }
    grid
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_cells_like_excel() {
        assert_eq!(place("A1"), Some((0, 0)));
        assert_eq!(place("BC12"), Some((11, 54)));
        assert_eq!([0, 25, 26, 54, 701, 702].map(letters), ["A", "Z", "AA", "BC", "ZZ", "AAA"]);
        for bad in ["", "A", "1", "A0", "AAAAAA1"] {
            assert_eq!(place(bad), None);
        }
    }

    #[test]
    fn shows_numbers_like_excel() {
        let s = |n, f| shown(n, f, false);
        assert_eq!(s(1234.5, ""), "1234,5");
        assert_eq!(s(0.1 + 0.2, "General"), "0,3");
        assert_eq!(s(1234567.891, "#,##0.00"), "1.234.567,89");
        assert_eq!(s(-1234.0, "#,##0"), "-1.234");
        assert_eq!(s(0.256, "0.0%"), "25,6%");
        assert_eq!(s(1234.5, "#,##0.00\\ \"€\""), "1.234,50 €");
        assert_eq!(s(12.0, "[$$-409]#,##0.00"), "$12,00");
        assert_eq!(s(-5.0, "0;(0)"), "(5)");
        assert_eq!(s(46_380.0, "dd/mm/yyyy"), "24/12/2026");
        assert_eq!(s(46_380.75, "d mmm yyyy h:mm"), "24 dic 2026 18:00");
        assert_eq!(s(1.0, "dd/mm/yyyy"), "01/01/1900");
        assert_eq!(s(61.0, "dd/mm/yyyy"), "01/03/1900");
        assert_eq!(s(0.5, "h:mm am/pm"), "12:00 p. m.");
        assert_eq!(s(1e300, "0"), shown(1e300, "0", false));
        assert!(!s(f64::INFINITY, "yyyy").is_empty());
    }

    #[test]
    fn reads_csv_with_quotes() {
        let page = table("a;b\r\n\"uno; dos\";\"di \"\"hola\"\"\"\r\n", "x").unwrap();
        let texts: Vec<_> = page.pages[0].items.iter().filter_map(|i| if let Item::Text { text, .. } = i { Some(text.as_str()) } else { None }).collect();
        assert!(texts.contains(&"uno; dos") && texts.contains(&"di \"hola\""));
        assert!(table("solo texto", "x").is_none());
    }
}
