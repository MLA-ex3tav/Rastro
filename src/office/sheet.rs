//! Hojas de cálculo: Excel, los CSV y el contenido de algunos comprimidos. Aquí se leen; las pinta `grid`.

use std::{borrow::Cow, collections::HashMap, sync::Arc};

use rayon::prelude::*;
use roxmltree::Node;

use super::{Links, Package, Palette, chart, emu, get, hex, kid, kids, link, number, on, parse};
use crate::{
    lang::{self, Text},
    document::{Area, Document, Item, Measure, Page, Style},
    grid::{Cell, Grid, Look, Sheet},
    style::{self, rgb},
};

pub const ROWS: usize = 20_000;
pub const COLUMNS: usize = 256;
const SHEETS: usize = 40;

/// Un gráfico o una imagen por encima de las celdas.
struct Float {
    from: Option<(usize, f32, usize, f32)>,
    to: Option<(usize, f32, usize, f32)>,
    size: Option<(f32, f32)>,
    image: Option<usize>,
    chart: Option<String>,
}

pub fn read(package: &mut Package) -> Option<Document> {
    let part = package.links("").kind("officeDocument").map_or("xl/workbook.xml".to_owned(), str::to_owned);
    let text = package.text(&part)?;
    let book = parse(&text)?;
    let links = package.links(&part);
    let palette = Palette::read(package, links.kind("theme"));
    let looks = Arc::new(looks(package, &links, &palette));
    let old_dates = kid(book.root_element(), "workbookPr").and_then(|p| get(p, "date1904")).is_some_and(|v| v != "0" && v != "false");
    let mut raw = Vec::new();
    let mut total = 0;
    for sheet in kids(kid(book.root_element(), "sheets")?, "sheet").filter(|s| get(*s, "state").is_none_or(|s| s == "visible")) {
        total += 1;
        if raw.len() >= SHEETS {
            continue;
        }
        let Some(part) = link(sheet, "id").and_then(|id| links.id(id)) else { continue };
        let Some(text) = package.text(part) else { continue };
        let floats = floats(package, part);
        raw.push((get(sheet, "name").unwrap_or_default().to_owned(), text, floats));
    }
    let shared = shared(package, &links);
    // Cada hoja en su hilo: abrir un libro con muchas tarda lo que la más larga.
    let mut floats = Vec::new();
    let raw: Vec<_> = raw.into_iter().map(|(title, text, over)| { floats.push(over); (title, text) }).collect();
    let mut grids: Vec<Grid> = raw
        .into_par_iter()
        .map_init(Measure::new, |m, (title, text)| {
            let (text, cut) = first_rows(&text, ROWS);
            let mut sheet = Sheet { title, cut, ..Sheet::default() };
            if let Some(xml) = parse(&text) {
                fill_sheet(&mut sheet, xml.root_element(), &shared, &looks, old_dates);
            }
            Grid::new(m, sheet, looks.clone(), (ROWS, COLUMNS))
        })
        .collect();
    // Los gráficos pueden sacar sus datos de cualquier hoja: se dibujan cuando ya están todas.
    let m = Measure::new();
    for (at, over) in floats.into_iter().enumerate().filter(|f| !f.1.is_empty()) {
        let page = place_floats(&m, &grids, at, over, &palette);
        grids[at].set_float(page);
    }
    let summary = if total == 1 { t!("1 hoja", "1 sheet").into() } else { tf!("{total} hojas", "{total} sheets", total = total) };
    Some(Document { images: std::mem::take(&mut package.images), ..document(grids, summary) })
}

fn document(grids: Vec<Grid>, summary: String) -> Document {
    let summary = if grids.iter().any(|g| g.cut) { tf!("{summary} (solo el principio)", "{summary} (only the beginning)", summary = summary) } else { summary };
    Document { grids, summary, ..Document::default() }
}

/// Una hoja sin las filas que no se van a enseñar: leer el XML entero de una enorme es lo que más tarda.
fn first_rows(text: &str, most: usize) -> (Cow<'_, str>, bool) {
    let cut = memchr::memmem::find_iter(text.as_bytes(), "<row ").nth(most);
    match (cut, memchr::memmem::rfind(text.as_bytes(), b"</sheetData>")) {
        (Some(from), Some(to)) if from < to => (format!("{}{}", &text[..from], &text[to..]).into(), true),
        _ => (text.into(), false),
    }
}

fn floats(package: &mut Package, part: &str) -> Vec<Float> {
    let Some(drawing) = package.links(part).kind("drawing").map(str::to_owned) else { return Vec::new() };
    let links = package.links(&drawing);
    let Some(text) = package.text(&drawing) else { return Vec::new() };
    let Some(xml) = parse(&text) else { return Vec::new() };
    let anchors = xml.root_element().children().filter(|n| matches!(n.tag_name().name(), "twoCellAnchor" | "oneCellAnchor" | "absoluteAnchor"));
    let mut out = Vec::new();
    for anchor in anchors.take(200) {
        let size = kid(anchor, "ext").and_then(|e| Some((emu(number(e, "cx")?), emu(number(e, "cy")?))));
        let target = |name: &str, link_name| anchor.descendants().find(|n| n.tag_name().name() == name && link(*n, link_name).is_some()).and_then(|n| links.id(link(n, link_name)?)).map(str::to_owned);
        let chart = target("chart", "id").and_then(|p| package.text(&p));
        let image = if chart.is_none() { target("blip", "embed").and_then(|p| package.image(&p)) } else { None };
        if chart.is_some() || image.is_some() {
            out.push(Float { from: chart::corner(kid(anchor, "from")), to: chart::corner(kid(anchor, "to")), size, image, chart });
        }
    }
    out
}

/// Los datos de un gráfico que no los lleva guardados: están en las celdas.
fn cells_of(grids: &[Grid], order: &str) -> Vec<Option<(String, Option<f64>)>> {
    let (name, area) = order.rsplit_once('!').unwrap_or(("", order));
    let name = name.trim_matches('\'').replace("''", "'");
    let area = area.replace('$', "");
    let (from, to) = area.split_once(':').unwrap_or((&area, &area));
    match (grids.iter().find(|g| g.title == name), place(from), place(to)) {
        (Some(grid), Some(from), Some(to)) => grid.values(from, to),
        _ => Vec::new(),
    }
}

fn place_floats(m: &Measure, grids: &[Grid], at: usize, floats: Vec<Float>, palette: &Palette) -> Page {
    let grid = &grids[at];
    let point = |(c, dx, r, dy): (usize, f32, usize, f32)| (grid.xs[c.min(grid.xs.len() - 1)] + dx, grid.ys[r.min(grid.ys.len() - 1)] + dy);
    let mut page = Page { width: 1e6, height: 1e7, ..Page::default() };
    for float in floats {
        let (x, y) = float.from.map_or((0.0, 0.0), point);
        let (w, h) = float.to.map(point).map(|(right, bottom)| (right - x, bottom - y)).or(float.size).unwrap_or((0.0, 0.0));
        if w < 2.0 || h < 2.0 {
            continue;
        }
        let area = Area { x, y, w, h };
        match float.image {
            Some(index) => page.items.push(Item::Image { area, index, crop: [0.0; 4] }),
            None => page.items.append(&mut chart::placed_with(float.chart.as_deref(), palette, m, area, &|order| cells_of(grids, order))),
        }
    }
    page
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
    let Some(text) = links.kind("styles").and_then(|p| package.text(p)) else { return vec![Look::plain()] };
    let Some(xml) = parse(&text) else { return vec![Look::plain()] };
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
    let borders: Vec<[Option<(u32, u8)>; 4]> = list("borders", "border")
        .into_iter()
        .map(|b| {
            [["left", "start"], ["top", "top"], ["right", "end"], ["bottom", "bottom"]].map(|names| {
                let side = b.children().find(|s| names.contains(&s.tag_name().name()))?;
                let thick = match get(side, "style")? { "none" => return None, "medium" | "mediumDashed" | "double" => 2, "thick" => 3, _ => 1 };
                Some((kid(side, "color").and_then(color).unwrap_or(0), thick))
            })
        })
        .collect();
    let formats: HashMap<u32, String> = list("numFmts", "numFmt").into_iter().filter_map(|f| Some((number(f, "numFmtId")? as u32, get(f, "formatCode")?.to_owned()))).collect();
    let mut out: Vec<Look> = list("cellXfs", "xf")
        .into_iter()
        .map(|x| {
            let at = |name| number(x, name).unwrap_or(0.0) as usize;
            let id = at("numFmtId") as u32;
            Look {
                style: fonts.get(at("fontId")).cloned().unwrap_or(Look::plain().style),
                fill: fills.get(at("fillId")).copied().flatten(),
                align: match kid(x, "alignment").and_then(|a| get(a, "horizontal")) {
                    Some("left") => Some(-1),
                    Some("center" | "centerContinuous") => Some(0),
                    Some("right") => Some(1),
                    _ => None,
                },
                format: formats.get(&id).cloned().unwrap_or_else(|| built_in(id).into()),
                down: match kid(x, "alignment").and_then(|a| get(a, "vertical")) { Some("top") => -1, Some("center" | "justify" | "distributed") => 0, _ => 1 },
                wrap: kid(x, "alignment").and_then(|a| get(a, "wrapText")).is_some_and(|w| w != "0" && w != "false"),
                indent: kid(x, "alignment").and_then(|a| number(a, "indent")).unwrap_or(0.0).clamp(0.0, 50.0) * 9.0,
                sides: borders.get(at("borderId")).copied().unwrap_or_default(),
            }
        })
        .collect();
    if out.is_empty() {
        out.push(Look::plain());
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

fn fill_sheet(grid: &mut Sheet, root: Node, shared: &[String], looks: &[Look], old_dates: bool) {
    for column in kid(root, "cols").map(|c| kids(c, "col").collect::<Vec<_>>()).unwrap_or_default() {
        let (from, to) = (number(column, "min").unwrap_or(1.0) as usize, number(column, "max").unwrap_or(1.0) as usize);
        let hidden = get(column, "hidden").is_some_and(|h| h != "0" && h != "false");
        let width = if hidden { 0.0 } else { number(column, "width").map_or(64.0, |w| w * 7.0 + 5.0).clamp(0.0, 900.0) };
        for at in from.max(1)..=to.min(COLUMNS) {
            grid.widths.insert(at - 1, width);
        }
    }
    if let Some(usual) = kid(root, "sheetFormatPr") {
        let width = number(usual, "defaultColWidth").map_or(0.0, |w| (w * 7.0 + 5.0).clamp(0.0, 900.0));
        grid.usual = (width, number(usual, "defaultRowHeight").map_or(0.0, |h| (h * 96.0 / 72.0).clamp(2.0, 600.0)));
    }
    if let Some(view) = kid(root, "sheetViews").and_then(|v| kid(v, "sheetView")) {
        grid.bare = get(view, "showGridLines").is_some_and(|v| v == "0" || v == "false");
        if let Some(pane) = kid(view, "pane").filter(|p| get(*p, "state").is_some_and(|s| s.starts_with("frozen"))) {
            let count = |name| number(pane, name).map_or(0, |v| v.clamp(0.0, 200.0) as usize);
            grid.frozen = (count("ySplit"), count("xSplit"));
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
        let mut cells: Vec<Cell> = Vec::new();
        for cell in kids(row, "c") {
            let at = get(cell, "r").and_then(place).map_or(c, |p| p.1);
            c = at + 1;
            if at >= COLUMNS {
                grid.cut = true;
                continue;
            }
            let look = number(cell, "s").map_or(0, |s| s as usize).min(looks.len() - 1);
            let value = kid(cell, "v").and_then(|v| v.text()).unwrap_or_default();
            let (text, number) = match get(cell, "t") {
                Some("s") => (value.parse::<usize>().ok().and_then(|i| shared.get(i)).cloned().unwrap_or_default(), None),
                Some("inlineStr") => (kid(cell, "is").map(words).unwrap_or_default(), None),
                Some("b") => (if value == "1" { "VERDADERO" } else { "FALSO" }.into(), None),
                Some("str" | "e" | "d") => (value.to_owned(), None),
                _ => match value.parse::<f64>() {
                    Ok(n) => (shown(n, &looks[look].format, old_dates), Some(n)),
                    Err(_) => (value.to_owned(), None),
                },
            };
            let l = &looks[look];
            if !text.is_empty() || l.fill.is_some() || l.sides.iter().any(Option::is_some) {
                cells.push(Cell { column: at, text, number, look });
            }
        }
        if !cells.is_empty() {
            // Lo normal es que ya vengan en orden, y una sola vez.
            if !cells.is_sorted_by(|a, b| a.column < b.column) {
                cells.sort_by_key(|c| c.column);
                cells.dedup_by_key(|c| c.column);
            }
            if grid.rows.len() <= r {
                grid.rows.resize_with(r + 1, Vec::new);
            }
            grid.rows[r] = cells;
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
pub(super) fn shown(n: f64, format: &str, old_dates: bool) -> String {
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
    // El último salto de línea no es una fila más.
    if rows.last().is_some_and(|r| r.iter().all(String::is_empty)) {
        rows.pop();
    }
    // Una primera fila sin números, encima de otras, son los títulos.
    let titles = rows.len() > 1 && rows[0].iter().all(|c| !c.is_empty() && !is_number(c));
    Some(simple(title, rows, cut, "", usize::from(titles)))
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
    document(vec![grid_of(&Measure::new(), &looks, title, rows, cut, bold)], summary)
}

/// Varias hojas sin formato, cada una con su nombre y si está cortada.
pub fn several(sheets: Vec<(String, Vec<Vec<String>>, bool)>, summary: &str) -> Document {
    let looks = both_looks();
    let m = Measure::new();
    document(sheets.into_iter().map(|(name, rows, cut)| grid_of(&m, &looks, &name, rows, cut, 0)).collect(), summary.to_owned())
}

fn both_looks() -> Arc<Vec<Look>> {
    let mut heading = Look { fill: Some(rgb(0xE9F2EC)), sides: [None, None, None, Some((rgb(0x9FC5AE), 1))], ..Look::plain() };
    heading.style.face.bold = true;
    Arc::new(vec![Look::plain(), heading])
}

fn is_number(text: &str) -> bool {
    text.starts_with(|c: char| c.is_ascii_digit() || c == '-') && text.chars().all(|c| c.is_ascii_digit() || matches!(c, '.' | ',' | '-' | '%'))
}

fn grid_of(m: &Measure, looks: &Arc<Vec<Look>>, title: &str, rows: Vec<Vec<String>>, cut: bool, bold: usize) -> Grid {
    let mut sheet = Sheet { title: title.into(), cut, frozen: (bold, 0), ..Sheet::default() };
    let wide = |c: usize| sheet_width(rows.iter().take(200).enumerate().filter_map(|(r, row)| Some(m.width(&looks[usize::from(r < bold)].style, &row.get(c)?.chars().take(80).collect::<String>()))));
    // El ancho, según lo que hay en las primeras filas.
    sheet.widths = (0..rows.iter().map(Vec::len).max().unwrap_or(0).min(COLUMNS)).map(|c| (c, wide(c))).collect();
    sheet.rows = rows.into_iter().enumerate().map(|(r, row)| {
        let cells = row.into_iter().enumerate().take(COLUMNS).filter(|(_, text)| !text.is_empty() || r < bold);
        cells.map(|(column, text)| Cell { column, number: is_number(&text).then(|| text.replace(',', ".").parse().unwrap_or(0.0)), text, look: usize::from(r < bold) }).collect()
    }).collect();
    Grid::new(m, sheet, looks.clone(), (ROWS, COLUMNS))
}

fn sheet_width(widths: impl Iterator<Item = f32>) -> f32 {
    widths.fold(0.0f32, |most, w| most.max(w + 14.0)).clamp(50.0, 420.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_cells_like_excel() {
        assert_eq!(place("A1"), Some((0, 0)));
        assert_eq!(place("BC12"), Some((11, 54)));
        assert_eq!([0, 25, 26, 54, 701, 702].map(crate::grid::letters), ["A", "Z", "AA", "BC", "ZZ", "AAA"]);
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
    fn long_sheets_are_cut_without_losing_what_comes_after() {
        let text = "<worksheet><sheetData><row r='1'/><row r='2'/><row r='3'/></sheetData><mergeCells/></worksheet>";
        assert_eq!(first_rows(text, 2), ("<worksheet><sheetData><row r='1'/><row r='2'/></sheetData><mergeCells/></worksheet>".into(), true));
        assert_eq!(first_rows(text, 3), (text.into(), false));
    }

    #[test]
    fn reads_csv_with_quotes() {
        let book = table("a;b\r\n\"uno; dos\";\"di \"\"hola\"\"\"\r\n", "x").unwrap();
        assert_eq!(book.grids[0].texts(), ["a", "b", "uno; dos", "di \"hola\""]);
        // Los títulos se quedan arriba al bajar.
        assert_eq!(book.grids[0].frozen, (1, 0));
        assert!(table("solo texto", "x").is_none());
    }
}
