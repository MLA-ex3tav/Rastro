//! Word: párrafos, listas, tablas e imágenes, repartidos en páginas parecidas a las de Word.

use std::collections::HashMap;

use roxmltree::Node;

use super::{DEEP, Links, Package, Palette, deep, emu, get, hex, kid, kids, link, number, on, parse, walk};
use crate::{
    document::{Align, Area, Document, Item, Line, Measure, Page, Paragraph, Piece, Shape, Spacing, Style, lines_of},
    style::rgb,
};

const PAGES: usize = 400;

/// Las medidas de Word: 1.440 por pulgada.
fn twip(value: f32) -> f32 {
    value / 15.0
}

#[derive(Clone)]
struct Look {
    paragraph: Paragraph,
    text: Style,
    caps: bool,
    hidden: bool,
    list: Option<(String, usize)>,
    /// Dos párrafos seguidos del mismo estilo no se separan.
    together: bool,
    style: String,
    page_before: bool,
}

struct Level {
    kind: String,
    text: String,
    start: u32,
    left: Option<f32>,
    first: Option<f32>,
}

struct Reader<'a, 'x> {
    package: &'a mut Package,
    links: Links,
    palette: Palette,
    styles: HashMap<&'x str, Node<'x, 'x>>,
    default_style: Option<&'x str>,
    base: Look,
    levels: HashMap<(String, usize), Level>,
    counts: HashMap<String, Vec<u32>>,
    m: Measure,
}

pub(super) enum Block {
    Lines { lines: Vec<Line>, before: f32, after: f32, page_before: bool, fill: Option<u32> },
    Row { height: f32, items: Vec<Item> },
}

pub(super) struct Flow {
    pub(super) pages: Vec<Page>,
    y: f32,
    size: (f32, f32),
    margin: [f32; 4],
}

pub fn read(package: &mut Package) -> Option<Document> {
    let part = package.links("").kind("officeDocument").map_or("word/document.xml".to_owned(), str::to_owned);
    let text = package.text(&part)?;
    let xml = parse(&text)?;
    let links = package.links(&part);
    let palette = Palette::read(package, links.kind("theme"));
    let styles_text = links.kind("styles").and_then(|p| package.text(p)).unwrap_or_else(|| "<styles/>".into());
    let styles_xml = parse(&styles_text)?;
    let numbers_text = links.kind("numbering").and_then(|p| package.text(p)).unwrap_or_else(|| "<numbering/>".into());
    let numbers_xml = parse(&numbers_text)?;

    let text_style = Style::new(if palette.minor.is_empty() { "Times New Roman" } else { &palette.minor }, 10.0 * 96.0 / 72.0);
    let base = Look {
        paragraph: Paragraph::new(text_style.clone()), text: text_style, caps: false, hidden: false, list: None, together: false,
        style: String::new(), page_before: false,
    };
    let root = styles_xml.root_element();
    let styles: HashMap<_, _> = kids(root, "style").filter_map(|s| Some((get(s, "styleId")?, s))).collect();
    let default_style = kids(root, "style").find(|s| get(*s, "type") == Some("paragraph") && get(*s, "default").is_some_and(|d| d != "0")).and_then(|s| get(s, "styleId"));
    let mut reader = Reader { package, links, palette, styles, default_style, base, levels: levels(numbers_xml.root_element()), counts: HashMap::new(), m: Measure::new() };
    let mut base = reader.base.clone();
    if let Some(p) = walk(root, &["docDefaults", "pPrDefault", "pPr"]) {
        reader.paragraph(&mut base, p);
    }
    if let Some(r) = walk(root, &["docDefaults", "rPrDefault", "rPr"]) {
        reader.run(&mut base, r);
    }
    reader.base = base;

    let body = kid(xml.root_element(), "body")?;
    let section = kids(body, "sectPr").last().or_else(|| deep(body, "sectPr"));
    let sizes = section.and_then(|s| kid(s, "pgSz"));
    let side = |name, or| sizes.and_then(|s| number(s, name)).map_or(or, twip).clamp(200.0, 4000.0);
    let margins = section.and_then(|s| kid(s, "pgMar"));
    let edge = |name| margins.and_then(|s| number(s, name)).map_or(96.0, |v| twip(v.abs())).min(600.0);
    let mut flow = Flow { pages: Vec::new(), y: 0.0, size: (side("w", 794.0), side("h", 1123.0)), margin: [edge("left"), edge("top"), edge("right"), edge("bottom")] };
    if flow.margin[0] + flow.margin[2] > flow.size.0 - 60.0 || flow.margin[1] + flow.margin[3] > flow.size.1 - 60.0 {
        flow.margin = [40.0; 4];
    }
    flow.new_page();
    let width = flow.size.0 - flow.margin[0] - flow.margin[2];
    let mut last = String::new();
    reader.blocks(body, width, 0, &mut last, &mut |block| {
        flow.add(block);
        flow.pages.len() <= PAGES
    });
    let count = flow.pages.len();
    let summary = match count {
        n if n > PAGES => tf!("primeras {PAGES} páginas", "first {PAGES} pages", PAGES = PAGES),
        1 => t!("1 página", "1 page").into(),
        n => tf!("unas {n} páginas", "about {n} pages", n = n),
    };
    Some(Document { pages: flow.pages, images: std::mem::take(&mut reader.package.images), summary, natural: false })
}

fn levels(root: Node) -> HashMap<(String, usize), Level> {
    let mut out = HashMap::new();
    for list in kids(root, "num") {
        let (Some(id), Some(kind)) = (get(list, "numId"), kid(list, "abstractNumId").and_then(|n| get(n, "val"))) else { continue };
        let Some(source) = kids(root, "abstractNum").find(|a| get(*a, "abstractNumId") == Some(kind)) else { continue };
        for level in kids(source, "lvl") {
            let Some(at) = number(level, "ilvl") else { continue };
            let value = |name| kid(level, name).and_then(|n| get(n, "val"));
            let indent = walk(level, &["pPr", "ind"]);
            let hanging = indent.and_then(|i| number(i, "hanging")).map(|v| -twip(v));
            out.insert((id.to_owned(), at as usize), Level {
                kind: value("numFmt").unwrap_or("decimal").into(),
                text: value("lvlText").unwrap_or_default().into(),
                start: value("start").and_then(|v| v.parse().ok()).unwrap_or(1),
                left: indent.and_then(|i| number(i, "left").or(number(i, "start"))).map(twip),
                first: hanging.or(indent.and_then(|i| number(i, "firstLine")).map(twip)),
            });
        }
    }
    out
}

fn counted(kind: &str, n: u32) -> String {
    match kind {
        "lowerLetter" | "upperLetter" => {
            let letter = (b'a' + ((n.max(1) - 1) % 26) as u8) as char;
            let text = letter.to_string().repeat(((n.max(1) - 1) / 26 + 1).min(5) as usize);
            if kind == "upperLetter" { text.to_uppercase() } else { text }
        }
        "lowerRoman" | "upperRoman" => {
            let (mut n, mut out) = (n.min(3999), String::new());
            for (value, sign) in [(1000, "m"), (900, "cm"), (500, "d"), (400, "cd"), (100, "c"), (90, "xc"), (50, "l"), (40, "xl"), (10, "x"), (9, "ix"), (5, "v"), (4, "iv"), (1, "i")] {
                while n >= value {
                    out += sign;
                    n -= value;
                }
            }
            if kind == "upperRoman" { out.to_uppercase() } else { out }
        }
        "decimalZero" => format!("{n:02}"),
        "none" => String::new(),
        _ => n.to_string(),
    }
}

impl<'x> Reader<'_, 'x> {
    /// Aplica un estilo con nombre, empezando por aquellos en los que se basa.
    fn style(&self, look: &mut Look, id: &str, deep: usize) {
        let Some(style) = self.styles.get(id).copied().filter(|_| deep < DEEP) else { return };
        if let Some(from) = kid(style, "basedOn").and_then(|b| get(b, "val")) {
            self.style(look, from, deep + 1);
        }
        if let Some(p) = kid(style, "pPr") {
            self.paragraph(look, p);
        }
        if let Some(r) = kid(style, "rPr") {
            self.run(look, r);
        }
    }

    fn paragraph(&self, look: &mut Look, node: Node) {
        let p = &mut look.paragraph;
        for set in node.children().filter(Node::is_element) {
            match set.tag_name().name() {
                "jc" => {
                    p.align = match get(set, "val") {
                        Some("center") => Align::Center,
                        Some("right" | "end") => Align::Right,
                        Some("both" | "distribute") => Align::Justify,
                        _ => Align::Left,
                    }
                }
                "ind" => {
                    let side = |a, b| number(set, a).or(number(set, b)).map(twip);
                    p.left = side("left", "start").unwrap_or(p.left).max(0.0);
                    p.right = side("right", "end").unwrap_or(p.right).max(0.0);
                    if let Some(out) = number(set, "hanging") {
                        p.first = -twip(out);
                    } else if let Some(first) = number(set, "firstLine") {
                        p.first = twip(first);
                    }
                }
                "spacing" => {
                    p.before = number(set, "before").map_or(p.before, twip).min(400.0);
                    p.after = number(set, "after").map_or(p.after, twip).min(400.0);
                    if let Some(line) = number(set, "line").filter(|l| *l > 0.0) {
                        p.spacing = match get(set, "lineRule") {
                            Some("exact") => Spacing::Exact(twip(line)),
                            Some("atLeast") => Spacing::AtLeast(twip(line)),
                            _ => Spacing::Times((line / 240.0).min(6.0)),
                        };
                    }
                }
                "contextualSpacing" => look.together = on(set),
                "pageBreakBefore" => look.page_before = on(set),
                "shd" => p.fill = get(set, "fill").and_then(hex),
                "tabs" => {
                    p.tabs = kids(set, "tab").filter(|t| get(*t, "val") != Some("clear")).filter_map(|t| Some((twip(number(t, "pos")?), get(t, "val") == Some("right")))).collect();
                    p.tabs.sort_by(|a, b| a.0.total_cmp(&b.0));
                }
                "numPr" => {
                    let value = |name| kid(set, name).and_then(|n| get(n, "val"));
                    let old = look.list.clone();
                    let id = value("numId").map(str::to_owned).or(old.as_ref().map(|l| l.0.clone()));
                    let level = value("ilvl").and_then(|v| v.parse().ok()).or(old.map(|l| l.1)).unwrap_or(0);
                    look.list = id.filter(|id| id != "0").map(|id| (id, level));
                    // La sangría de la lista; la del propio párrafo, si la hay, viene después.
                    if let Some(l) = look.list.as_ref().and_then(|l| self.levels.get(l)) {
                        p.left = l.left.unwrap_or(p.left);
                        p.first = l.first.unwrap_or(p.first);
                    }
                }
                _ => {}
            }
        }
    }

    fn run(&self, look: &mut Look, node: Node) {
        let text = &mut look.text;
        for set in node.children().filter(Node::is_element) {
            let value = get(set, "val");
            match set.tag_name().name() {
                "b" => text.face.bold = on(set),
                "i" => text.face.italic = on(set),
                "u" => text.face.underline = on(set),
                "strike" | "dstrike" => text.face.strike = on(set),
                "caps" | "smallCaps" => look.caps = on(set),
                "vanish" => look.hidden = on(set),
                "sz" => text.size = number(set, "val").map_or(text.size, |v| (v / 2.0 * 96.0 / 72.0).clamp(1.0, 400.0)),
                "color" => {
                    text.color = value.and_then(hex).or_else(|| get(set, "themeColor").and_then(|n| self.palette.named(n))).unwrap_or(0);
                }
                "rFonts" => {
                    let theme = get(set, "asciiTheme").map(|t| if t.starts_with("major") { "+mj" } else { "+mn" });
                    if let Some(name) = theme.or(get(set, "ascii")).or(get(set, "hAnsi")) {
                        text.face.family = self.palette.font(name).into();
                    }
                }
                "vertAlign" => text.raised = match value { Some("superscript") => 1, Some("subscript") => -1, _ => 0 },
                "shd" => text.back = get(set, "fill").and_then(hex),
                "highlight" => {
                    text.back = Some(rgb(match value {
                        Some("yellow") => 0xFFFF00,
                        Some("green") => 0x00FF00,
                        Some("cyan") => 0x00FFFF,
                        Some("magenta") => 0xFF00FF,
                        Some("red") => 0xFF0000,
                        Some("blue") => 0x0000FF,
                        Some("lightGray") => 0xC0C0C0,
                        Some("darkGray") => 0x808080,
                        Some("darkYellow") => 0x808000,
                        _ => {
                            text.back = None;
                            continue;
                        }
                    }))
                }
                _ => {}
            }
        }
    }

    /// Recorre lo que hay en el cuerpo o en una celda. `add` devuelve `false` para parar.
    fn blocks(&mut self, parent: Node, width: f32, deep: usize, last: &mut String, add: &mut dyn FnMut(Block) -> bool) -> bool {
        if deep > DEEP {
            return true;
        }
        for node in parent.children().filter(Node::is_element) {
            let go = match node.tag_name().name() {
                "p" => {
                    let mut boxes = Vec::new();
                    let block = self.one_paragraph(node, width, last, &mut boxes);
                    let mut go = block.is_none_or(&mut *add);
                    // Los cuadros de texto se leen a continuación, no flotando.
                    for inside in boxes {
                        go = go && self.blocks(inside, width, deep + 1, last, add);
                    }
                    go
                }
                "tbl" => {
                    last.clear();
                    self.table(node, width, deep, add)
                }
                "sdt" => kid(node, "sdtContent").is_none_or(|n| self.blocks(n, width, deep + 1, last, add)),
                "ins" | "smartTag" | "customXml" => self.blocks(node, width, deep + 1, last, add),
                _ => true,
            };
            if !go {
                return false;
            }
        }
        true
    }

    fn one_paragraph<'n>(&mut self, node: Node<'n, 'n>, width: f32, last: &mut String, boxes: &mut Vec<Node<'n, 'n>>) -> Option<Block> {
        let set = kid(node, "pPr");
        let mut look = self.base.clone();
        let style = set.and_then(|s| kid(s, "pStyle")).and_then(|s| get(s, "val")).or(self.default_style).unwrap_or_default().to_owned();
        self.style(&mut look, &style, 0);
        if let Some(set) = set {
            self.paragraph(&mut look, set);
            // `numPr` puede ir después de la sangría propia, que es la que manda.
            if let Some(indent) = kid(set, "ind") {
                let p = &mut look.paragraph;
                p.left = number(indent, "left").or(number(indent, "start")).map_or(p.left, |v| twip(v).max(0.0));
                p.first = number(indent, "hanging").map(|v| -twip(v)).or(number(indent, "firstLine").map(twip)).unwrap_or(p.first);
            }
        }
        look.style = style;
        look.paragraph.base = look.text.clone();
        if let Some(own) = set.and_then(|s| kid(s, "rPr")) {
            let mut mark = look.clone();
            self.run(&mut mark, own);
            look.paragraph.base = mark.text;
        }
        let mut field = 0;
        let mut pieces = Vec::new();
        self.runs(node, &look, &mut pieces, boxes, &mut field, 0);
        // Un párrafo que solo sujeta un cuadro de texto no ocupa.
        if pieces.is_empty() && !boxes.is_empty() {
            return None;
        }
        let mut p = look.paragraph.clone();
        p.pieces = pieces;
        if let Some(list) = &look.list {
            p.mark = self.mark(list, &p.base);
        }
        let near = look.together && !look.style.is_empty() && *last == look.style;
        *last = look.style.clone();
        let lines = lines_of(&self.m, &p, width);
        Some(Block::Lines { lines, before: if near { -p.after } else { p.before }, after: p.after, page_before: look.page_before, fill: p.fill })
    }

    fn mark(&mut self, list: &(String, usize), base: &Style) -> Option<(String, Style)> {
        let level = self.levels.get(list)?;
        let counts = self.counts.entry(list.0.clone()).or_default();
        while counts.len() <= list.1 {
            let start = self.levels.get(&(list.0.clone(), counts.len())).map_or(1, |l| l.start);
            counts.push(start.saturating_sub(1));
        }
        counts.truncate(list.1 + 1);
        counts[list.1] += 1;
        let mut style = base.clone();
        style.face.underline = false;
        if level.kind == "bullet" {
            // Las viñetas de Symbol y Wingdings son letras que solo valen en esas fuentes.
            let sign = match level.text.chars().next() {
                Some('o') => "○",
                Some('\u{F0A7}') => "▪",
                Some('\u{F0D8}') => "➢",
                Some('\u{F0FC}') => "✓",
                Some(c) if !('\u{E000}'..='\u{F8FF}').contains(&c) => return Some((level.text.clone(), style)),
                _ => "•",
            };
            return Some((sign.into(), style));
        }
        let mut text = level.text.clone();
        for (at, count) in counts.iter().enumerate() {
            let kind = self.levels.get(&(list.0.clone(), at)).map_or("decimal", |l| l.kind.as_str());
            text = text.replace(&format!("%{}", at + 1), &counted(kind, *count));
        }
        Some((text, style))
    }

    fn runs<'n>(&mut self, parent: Node<'n, 'n>, look: &Look, out: &mut Vec<Piece>, boxes: &mut Vec<Node<'n, 'n>>, field: &mut i32, deep: usize) {
        if deep > DEEP {
            return;
        }
        for node in parent.children().filter(Node::is_element) {
            match node.tag_name().name() {
                "r" => {
                    let mut look = look.clone();
                    if let Some(set) = kid(node, "rPr") {
                        if let Some(style) = kid(set, "rStyle").and_then(|s| get(s, "val")) {
                            self.style(&mut look, style, 0);
                        }
                        self.run(&mut look, set);
                    }
                    if !look.hidden {
                        self.inside(node, &look, out, boxes, field, deep);
                    }
                }
                "sdt" => {
                    if let Some(content) = kid(node, "sdtContent") {
                        self.runs(content, look, out, boxes, field, deep + 1);
                    }
                }
                "hyperlink" | "ins" | "smartTag" | "fldSimple" | "customXml" | "dir" | "bdo" => self.runs(node, look, out, boxes, field, deep + 1),
                "oMath" | "oMathPara" => {
                    let text: String = node.descendants().filter(|n| n.tag_name().name() == "t").filter_map(|n| n.text()).collect();
                    let mut style = look.text.clone();
                    style.face.family = "Cambria Math".into();
                    out.push(Piece::Text(text, style));
                }
                _ => {}
            }
        }
    }

    fn inside<'n>(&mut self, run: Node<'n, 'n>, look: &Look, out: &mut Vec<Piece>, boxes: &mut Vec<Node<'n, 'n>>, field: &mut i32, deep: usize) {
        if deep > DEEP {
            return;
        }
        let said = |text: &str| Piece::Text(if look.caps { text.to_uppercase() } else { text.to_owned() }, look.text.clone());
        for node in run.children().filter(Node::is_element) {
            match node.tag_name().name() {
                // Entre `begin` y `separate` va la fórmula del campo; después, lo que se ve.
                "fldChar" => match get(node, "fldCharType") {
                    Some("begin") => *field += 1,
                    Some("separate" | "end") => *field = (*field - 1).max(0),
                    _ => {}
                },
                "t" if *field == 0 => out.push(said(&node.text().unwrap_or_default().replace('\n', " "))),
                "noBreakHyphen" => out.push(said("\u{2011}")),
                "sym" => out.push(said("•")),
                "tab" => out.push(Piece::Tab(look.text.clone())),
                "br" if get(node, "type") == Some("page") => out.push(Piece::NewPage),
                "br" | "cr" => out.push(Piece::Break),
                "AlternateContent" => {
                    if let Some(choice) = kid(node, "Choice") {
                        self.inside(choice, look, out, boxes, field, deep + 1);
                    }
                }
                "drawing" | "pict" | "object" => self.drawing(node, out, boxes),
                _ => {}
            }
        }
    }

    fn drawing<'n>(&mut self, node: Node<'n, 'n>, out: &mut Vec<Piece>, boxes: &mut Vec<Node<'n, 'n>>) {
        let extent = deep(node, "extent");
        let side = |name| extent.and_then(|e| number(e, name)).map(emu);
        for image in node.descendants().filter(|n| matches!(n.tag_name().name(), "blip" | "imagedata")) {
            let part = link(image, "embed").or(link(image, "id")).and_then(|id| self.links.id(id)).map(str::to_owned);
            if let Some(index) = part.and_then(|p| self.package.image(&p)) {
                let real = &self.package.images[index].original;
                let ratio = real.1 as f32 / real.0.max(1) as f32;
                // Varias imágenes en un mismo dibujo comparten su tamaño: solo vale para una.
                let w = side("cx").filter(|w| *w > 1.0).unwrap_or(real.0 as f32).min(2000.0);
                out.push(Piece::Image(index, w, side("cy").filter(|h| *h > 1.0).unwrap_or(w * ratio).min(2000.0)));
            }
        }
        boxes.extend(node.descendants().filter(|n| n.tag_name().name() == "txbxContent"));
    }

    fn table(&mut self, table: Node, width: f32, deep: usize, add: &mut dyn FnMut(Block) -> bool) -> bool {
        let mut grid: Vec<f32> = kid(table, "tblGrid").map(|g| kids(g, "gridCol").map(|c| number(c, "w").map_or(60.0, twip).max(4.0)).collect()).unwrap_or_default();
        let columns = kids(table, "tr").take(2000).map(|r| kids(r, "tc").map(span).sum::<usize>()).max().unwrap_or(0).min(200);
        grid.resize(columns.max(grid.len().min(200)), 60.0);
        let total: f32 = grid.iter().sum();
        if grid.is_empty() || total <= 0.0 {
            return true;
        }
        if total > width || total < 20.0 * grid.len() as f32 {
            grid.iter_mut().for_each(|c| *c *= width / total);
        }
        let set = kid(table, "tblPr");
        let named = set.and_then(|s| kid(s, "tblStyle")).and_then(|s| get(s, "val"));
        // Con bordes si los pide la tabla o el estilo del que viene.
        let mut own = set.and_then(|s| kid(s, "tblBorders"));
        let mut style = named.and_then(|n| self.styles.get(n).copied());
        let (mut header, mut steps) = (None, 0);
        while let Some(s) = style.filter(|_| steps < DEEP) {
            own = own.or(walk(s, &["tblPr", "tblBorders"]));
            header = header.or(kids(s, "tblStylePr").find(|t| get(*t, "type") == Some("firstRow")));
            style = kid(s, "basedOn").and_then(|b| get(b, "val")).and_then(|b| self.styles.get(b).copied());
            steps += 1;
        }
        let color = |b: Node| get(b, "color").and_then(hex).unwrap_or(rgb(0x808080));
        let edges = own.and_then(|b| b.children().find(|n| n.is_element() && !matches!(get(*n, "val"), Some("nil" | "none")))).map(color);
        let header_fill = header.and_then(|h| walk(h, &["tcPr", "shd"])).and_then(|s| get(s, "fill")).and_then(hex);
        // Celdas que siguen hacia abajo: se dibujan como una sola, sin repetir su contenido.
        let mut go = true;
        for (at, row) in kids(table, "tr").enumerate() {
            let mut cells = Vec::new();
            let mut column = 0;
            let mut height = walk(row, &["trPr", "trHeight"]).and_then(|h| number(h, "val")).map_or(0.0, twip).min(900.0);
            for cell in kids(row, "tc") {
                let wide = span(cell).min(grid.len().saturating_sub(column));
                if wide == 0 {
                    break;
                }
                let (x, w): (f32, f32) = (grid[..column].iter().sum(), grid[column..column + wide].iter().sum());
                column += wide;
                let set = kid(cell, "tcPr");
                let follows = set.and_then(|s| kid(s, "vMerge")).is_some_and(|v| get(v, "val") != Some("restart"));
                let fill = set.and_then(|s| kid(s, "shd")).and_then(|s| get(s, "fill")).and_then(hex).or(header_fill.filter(|_| at == 0));
                let border = set.and_then(|s| kid(s, "tcBorders")).and_then(|b| b.children().find(|n| n.is_element() && !matches!(get(*n, "val"), Some("nil" | "none")))).map(color).or(edges);
                let (mut items, mut y) = (Vec::new(), 2.0);
                if !follows {
                    let mut last = String::new();
                    self.blocks(cell, (w - 14.0).max(10.0), deep + 1, &mut last, &mut |block| {
                        match block {
                            Block::Lines { lines, before, after, .. } => {
                                y += before.max(0.0);
                                for mut line in lines {
                                    line.items.iter_mut().for_each(|i| i.shift(x + 7.0, y));
                                    items.append(&mut line.items);
                                    y += line.height;
                                }
                                y += after;
                            }
                            Block::Row { height, items: mut inner } => {
                                inner.iter_mut().for_each(|i| i.shift(x + 7.0, y));
                                items.append(&mut inner);
                                y += height;
                            }
                        }
                        items.len() < 50_000
                    });
                }
                height = height.max(y + 2.0);
                cells.push((x, w, fill, border, follows, items));
            }
            let mut out = Vec::new();
            for (x, w, fill, border, follows, mut items) in cells {
                let area = Area { x, y: 0.0, w, h: height };
                if fill.is_some() {
                    out.push(Item::Shape { area, shape: Shape::Box, fill, line: None });
                }
                if let Some(color) = border {
                    let line = Some((color, 0.7));
                    if follows {
                        for x in [x, x + w] {
                            out.push(Item::Shape { area: Area { x, y: 0.0, w: 0.0, h: height }, shape: Shape::Line(false), fill: None, line });
                        }
                    } else {
                        out.push(Item::Shape { area, shape: Shape::Box, fill: None, line });
                    }
                }
                out.append(&mut items);
            }
            go = add(Block::Row { height, items: out });
            if !go {
                break;
            }
        }
        go
    }
}

fn span(cell: Node) -> usize {
    walk(cell, &["tcPr", "gridSpan"]).and_then(|s| number(s, "val")).map_or(1, |v| (v as usize).clamp(1, 200))
}

impl Flow {
    pub(super) fn new(size: (f32, f32), margin: [f32; 4]) -> Flow {
        let mut flow = Flow { pages: Vec::new(), y: 0.0, size, margin };
        flow.new_page();
        flow
    }

    fn new_page(&mut self) {
        self.pages.push(Page { width: self.size.0, height: self.size.1, items: Vec::new() });
        self.y = self.margin[1];
    }

    fn put(&mut self, height: f32, mut items: Vec<Item>) {
        let bottom = self.size.1 - self.margin[3];
        if self.y + height > bottom + 1.0 && self.y > self.margin[1] + 1.0 {
            self.new_page();
        }
        items.iter_mut().for_each(|i| i.shift(self.margin[0], self.y));
        let margin = self.margin[3];
        self.y += height;
        let y = self.y;
        let page = self.pages.last_mut().unwrap();
        page.items.append(&mut items);
        // Una fila más alta que la hoja la alarga: mejor eso que perder texto.
        page.height = page.height.max(y + margin.min(30.0));
    }

    pub(super) fn add(&mut self, block: Block) {
        match block {
            Block::Lines { lines, before, after, page_before, fill } => {
                if page_before && self.y > self.margin[1] {
                    self.new_page();
                }
                // Al principio de la hoja no se deja hueco.
                if self.y > self.margin[1] {
                    self.y += before;
                }
                for mut line in lines {
                    if let Some(color) = fill {
                        let area = Area { x: 0.0, y: 0.0, w: self.size.0 - self.margin[0] - self.margin[2], h: line.height };
                        line.items.insert(0, Item::Shape { area, shape: Shape::Box, fill: Some(color), line: None });
                    }
                    self.put(line.height, line.items);
                    if line.new_page {
                        self.new_page();
                    }
                }
                self.y += after;
            }
            Block::Row { height, items } => self.put(height, items),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_like_word() {
        assert_eq!(["decimal", "lowerLetter", "upperLetter", "lowerRoman", "upperRoman"].map(|k| counted(k, 14)), ["14", "n", "N", "xiv", "XIV"]);
        assert_eq!(counted("lowerLetter", 27), "aa");
        assert_eq!(counted("lowerLetter", 0), "a");
    }
}
