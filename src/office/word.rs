//! Word: párrafos, listas, tablas e imágenes, repartidos en páginas parecidas a las de Word.

use std::collections::HashMap;

use roxmltree::Node;

use super::{
    DEEP, Links, Package, Palette, chart, emu, get, hex, kid, kids, link, number, on, parse,
    slides::{Frame, figure, turn, turned},
    walk,
};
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
    /// Los estilos ya resueltos: casi todos los párrafos usan los mismos cuatro.
    known: HashMap<String, Look>,
    /// La página y cuántas hay, al componer una cabecera o un pie.
    page: (usize, usize),
    /// El número que toca escribir en lugar de lo guardado en un campo.
    count: Option<String>,
    /// Dentro de una celda o de un cuadro, donde los dibujos van entre las letras.
    closed: bool,
    /// Los dibujos con sitio propio del párrafo en marcha. Sin lista, van entre las letras.
    floats: Option<Vec<Float>>,
    /// Por dónde va la hoja, para saber qué queda al lado de un dibujo.
    spot: Spot,
    /// Un dibujo a un lado: en qué hoja, hasta qué altura, y cuánto quita por la izquierda y por la derecha.
    aside: Option<(usize, f32, f32, f32)>,
}

/// Una cabecera o un pie ya compuestos.
struct Strip {
    items: Vec<Item>,
    tall: f32,
    /// Los dibujos con sitio propio, y si se mueven con el texto.
    fixed: Vec<(Item, bool)>,
}

/// Un dibujo que no va entre las letras: tiene su sitio en la hoja.
pub(super) struct Float {
    items: Vec<Item>,
    size: (f32, f32),
    /// Desde dónde se cuenta, y cuánto o a qué lado.
    across: (Side, Shift),
    down: (Side, Shift),
    behind: bool,
    wrap: Wrap,
}

#[derive(Clone, Copy, PartialEq)]
enum Side {
    Page,
    Margin,
    /// El párrafo que lo sujeta.
    Here,
    /// El margen del final: el derecho o el de abajo.
    Far,
}

#[derive(Clone, Copy)]
enum Shift {
    By(f32),
    /// 0 al principio, 1 en el centro, 2 al final.
    To(u8),
}

#[derive(Clone, Copy, PartialEq)]
enum Wrap {
    /// El texto pasa por encima o por debajo del dibujo.
    None,
    /// El texto se aparta a un lado.
    Aside,
    /// El texto sigue más abajo.
    Under,
}

/// Por dónde va el texto: papel, márgenes, hoja y altura.
#[derive(Clone, Copy, Default)]
struct Spot {
    size: (f32, f32),
    margin: [f32; 4],
    page: usize,
    y: f32,
}

impl Spot {
    fn place(&self, float: &Float) -> (f32, f32) {
        let at = |(side, shift): (Side, Shift), long: f32, own: f32, start: f32, end: f32, here: f32| {
            let (from, room) = match side { Side::Page => (0.0, long), Side::Margin => (start, long - start - end), Side::Here => (here, long - here - end), Side::Far => (long - end, end) };
            from + match shift { Shift::By(v) => v, Shift::To(0) => 0.0, Shift::To(1) => (room - own) / 2.0, Shift::To(_) => room - own }
        };
        let m = &self.margin;
        (at(float.across, self.size.0, float.size.0, m[0], m[2], m[0]), at(float.down, self.size.1, float.size.1, m[1], m[3], self.y))
    }
}

/// El papel de una parte del documento, y sus cabeceras y pies: la normal, la de la primera hoja y la de las pares.
#[derive(Clone, Default)]
struct Section {
    size: (f32, f32),
    margin: [f32; 4],
    /// A qué distancia del borde van la cabecera y el pie.
    far: (f32, f32),
    heads: [Option<String>; 3],
    feet: [Option<String>; 3],
    first_differs: bool,
    follows: bool,
}

pub(super) enum Block {
    Lines { lines: Vec<Line>, before: f32, after: f32, page_before: bool, fill: Option<u32>, floats: Vec<Float> },
    Row { height: f32, items: Vec<Item> },
}

pub(super) struct Flow {
    pub(super) pages: Vec<Page>,
    y: f32,
    size: (f32, f32),
    margin: [f32; 4],
    /// De qué sección es cada hoja.
    owner: Vec<usize>,
    section: usize,
    /// En qué hoja va y cuántos dibujos lleva ya por detrás del texto.
    behind: (usize, usize),
    /// En una cabecera, el papel de verdad y los dibujos con sitio propio.
    fixed: Option<(Spot, Vec<(Item, bool)>)>,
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
    let mut reader = Reader { package, links: links.clone(), palette, styles, default_style, base, levels: levels(numbers_xml.root_element()), counts: HashMap::new(), m: Measure::new(), known: HashMap::new(), page: (0, 0), count: None, closed: false, floats: None, spot: Spot::default(), aside: None };
    let mut base = reader.base.clone();
    if let Some(p) = walk(root, &["docDefaults", "pPrDefault", "pPr"]) {
        reader.paragraph(&mut base, p);
    }
    if let Some(r) = walk(root, &["docDefaults", "rPrDefault", "rPr"]) {
        reader.run(&mut base, r);
    }
    reader.base = base;

    let body = kid(xml.root_element(), "body")?;
    // Cada sección acaba en el párrafo que lleva sus datos; la última, al final del texto.
    let mut sections: Vec<Section> = Vec::new();
    for set in body.descendants().filter(|n| n.tag_name().name() == "sectPr").take(500) {
        let next = reader.section(set, sections.last());
        sections.push(next);
    }
    if sections.is_empty() {
        sections.push(Section { size: (794.0, 1123.0), margin: [96.0; 4], far: (48.0, 48.0), ..Section::default() });
    }
    // Una cabecera más alta que su margen empuja el texto hacia abajo.
    for section in &mut sections {
        reader.push(section);
    }
    let mut flow = Flow::new(sections[0].size, sections[0].margin);
    let mut last = String::new();
    for node in body.children().filter(Node::is_element) {
        let width = flow.size.0 - flow.margin[0] - flow.margin[2];
        reader.spot = flow.spot();
        let go = reader.block(node, width, 0, &mut last, &mut |block| {
            flow.add(block);
            flow.pages.len() <= PAGES
        });
        if !go {
            break;
        }
        let ends = node.descendants().filter(|n| n.tag_name().name() == "sectPr" && n.parent() != Some(body)).count();
        if ends > 0 && flow.section + ends < sections.len() {
            let next = &sections[flow.section + ends];
            flow.turn(flow.section + ends, next.size, next.margin, next.follows);
        }
    }
    let even = links.kind("settings").and_then(|p| reader.package.text(p)).is_some_and(|t| t.contains("evenAndOddHeaders") && !t.contains("evenAndOddHeaders w:val=\"0\"") && !t.contains("evenAndOddHeaders w:val=\"false\""));
    // Los dibujos que van por delante, encima de todo lo de su hoja.
    flow.pages.iter_mut().for_each(|p| { let mut over = std::mem::take(&mut p.over); p.items.append(&mut over) });
    reader.borders(&mut flow, &sections, even);
    let count = flow.pages.len();
    let summary = match count {
        n if n > PAGES => tf!("primeras {PAGES} páginas", "first {PAGES} pages", PAGES = PAGES),
        1 => t!("1 página", "1 page").into(),
        n => tf!("unas {n} páginas", "about {n} pages", n = n),
    };
    Some(Document { pages: flow.pages, images: std::mem::take(&mut reader.package.images), summary, grids: Vec::new() })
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
                    // Negativa, se sale del margen: así van muchas cabeceras de lado a lado.
                    p.left = side("left", "start").unwrap_or(p.left).max(-600.0);
                    p.right = side("right", "end").unwrap_or(p.right).max(-600.0);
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
        parent.children().filter(Node::is_element).all(|node| self.block(node, width, deep, last, add))
    }

    fn block(&mut self, node: Node, width: f32, deep: usize, last: &mut String, add: &mut dyn FnMut(Block) -> bool) -> bool {
            match node.tag_name().name() {
                "p" => {
                    let mut boxes = Vec::new();
                    let block = self.one_paragraph(node, width, !self.closed, last, &mut boxes);
                    let mut go = block.is_none_or(&mut *add);
                    // Los cuadros de texto se leen a continuación, no flotando.
                    for inside in boxes {
                        go = go && self.blocks(inside, width, deep + 1, last, add);
                    }
                    go
                }
                "tbl" => {
                    last.clear();
                    let closed = std::mem::replace(&mut self.closed, true);
                    let go = self.table(node, width, deep, add);
                    self.closed = closed;
                    go
                }
                "sdt" => kid(node, "sdtContent").is_none_or(|n| self.blocks(n, width, deep + 1, last, add)),
                "ins" | "smartTag" | "customXml" => self.blocks(node, width, deep + 1, last, add),
                _ => true,
            }
    }

    fn section(&mut self, set: Node, before: Option<&Section>) -> Section {
        let sizes = kid(set, "pgSz");
        let side = |name, or| sizes.and_then(|s| number(s, name)).map_or(or, twip).clamp(200.0, 4000.0);
        let margins = kid(set, "pgMar");
        let edge = |name, or| margins.and_then(|s| number(s, name)).map_or(or, |v| twip(v.abs())).min(600.0);
        let mut out = Section {
            size: (side("w", 794.0), side("h", 1123.0)), margin: [edge("left", 96.0), edge("top", 96.0), edge("right", 96.0), edge("bottom", 96.0)], far: (edge("header", 48.0), edge("footer", 48.0)),
            // Lo que no dice una sección lo hereda de la anterior.
            heads: before.map(|b| b.heads.clone()).unwrap_or_default(), feet: before.map(|b| b.feet.clone()).unwrap_or_default(),
            first_differs: kid(set, "titlePg").is_some_and(on), follows: kid(set, "type").and_then(|t| get(t, "val")) == Some("continuous"),
        };
        if out.margin[0] + out.margin[2] > out.size.0 - 60.0 || out.margin[1] + out.margin[3] > out.size.1 - 60.0 {
            out.margin = [40.0; 4];
        }
        for node in set.children().filter(|n| matches!(n.tag_name().name(), "headerReference" | "footerReference")) {
            let at = match get(node, "type") { Some("first") => 1, Some("even") => 2, _ => 0 };
            let part = link(node, "id").and_then(|id| self.links.id(id)).map(str::to_owned);
            if node.tag_name().name() == "headerReference" { out.heads[at] = part } else { out.feet[at] = part }
        }
        out
    }

    /// Una cabecera o un pie, con su altura. Lo que tiene sitio propio en la hoja va aparte.
    fn strip(&mut self, text: &str, links: &Links, section: &Section, page: (usize, usize)) -> Option<Strip> {
        let xml = parse(text)?;
        let own = std::mem::replace(&mut self.links, links.clone());
        self.page = page;
        let mut flow = Flow::new((section.size.0, 1e6), [section.margin[0], 0.0, section.margin[2], 0.0]);
        self.spot = Spot { size: section.size, margin: section.margin, page: usize::MAX, y: 0.0 };
        flow.fixed = Some((Spot { page: 0, ..self.spot }, Vec::new()));
        self.blocks(xml.root_element(), section.size.0 - section.margin[0] - section.margin[2], 0, &mut String::new(), &mut |block| {
            flow.add(block);
            flow.pages.len() < 2
        });
        self.page = (0, 0);
        self.links = own;
        Some(Strip { items: std::mem::take(&mut flow.pages[0].items), tall: flow.y, fixed: flow.fixed.map(|f| f.1).unwrap_or_default() })
    }

    /// Hace sitio para lo que ocupen la cabecera y el pie de una sección.
    fn push(&mut self, section: &mut Section) {
        for (foot, part) in [(false, section.heads[0].clone()), (true, section.feet[0].clone())] {
            let Some(part) = part else { continue };
            let Some(text) = self.package.text(&part) else { continue };
            let links = self.package.links(&part);
            let Some(strip) = self.strip(&text, &links, section, (1, 1)) else { continue };
            let far = if foot { section.far.1 } else { section.far.0 };
            let side = if foot { 3 } else { 1 };
            section.margin[side] = section.margin[side].max((far + strip.tall).min(section.size.1 * 0.4));
        }
    }

    /// Pone a cada hoja su cabecera y su pie, con su número de página.
    fn borders(&mut self, flow: &mut Flow, sections: &[Section], even: bool) {
        let mut texts: HashMap<String, Option<(String, Links)>> = HashMap::new();
        // Las que no llevan número de página son iguales en todas: se componen una vez.
        let mut made: HashMap<(String, usize, usize), Strip> = HashMap::new();
        let count = flow.pages.len();
        for at in 0..count {
            let owner = flow.owner[at].min(sections.len() - 1);
            let section = &sections[owner];
            let first = section.first_differs && (at == 0 || flow.owner[at - 1] != flow.owner[at]);
            let which = if first { 1 } else if even && at % 2 == 1 { 2 } else { 0 };
            for (foot, part) in [(false, &section.heads[which]), (true, &section.feet[which])] {
                let Some(part) = part else { continue };
                let source = texts.entry(part.clone()).or_insert_with(|| Some((self.package.text(part)?, self.package.links(part))));
                let Some((text, links)) = source else { continue };
                let key = (part.clone(), owner, if text.contains("PAGE") { at + 1 } else { 0 });
                if !made.contains_key(&key) {
                    let Some(strip) = self.strip(text, links, section, (at + 1, count)) else { continue };
                    made.insert(key.clone(), strip);
                }
                let strip = &made[&key];
                let page = &mut flow.pages[at];
                let y = if foot { page.height - section.far.1 - strip.tall } else { section.far.0 };
                let moved = |by: f32| move |mut item: Item| {
                    item.shift(0.0, by);
                    item
                };
                // Van por debajo del texto, como en Word.
                let floats = strip.fixed.iter().map(|(item, follows)| moved(if *follows { y } else { 0.0 })(item.clone()));
                let under: Vec<Item> = floats.chain(strip.items.iter().cloned().map(moved(y))).collect();
                page.items.splice(0..0, under);
            }
        }
    }

    fn one_paragraph<'n>(&mut self, node: Node<'n, 'n>, width: f32, loose: bool, last: &mut String, boxes: &mut Vec<Node<'n, 'n>>) -> Option<Block> {
        let set = kid(node, "pPr");
        let style = set.and_then(|s| kid(s, "pStyle")).and_then(|s| get(s, "val")).or(self.default_style).unwrap_or_default().to_owned();
        if !self.known.contains_key(&style) {
            let mut look = self.base.clone();
            self.style(&mut look, &style, 0);
            self.known.insert(style.clone(), look);
        }
        let mut look = self.known[&style].clone();
        if let Some(set) = set {
            self.paragraph(&mut look, set);
            // `numPr` puede ir después de la sangría propia, que es la que manda.
            if let Some(indent) = kid(set, "ind") {
                let p = &mut look.paragraph;
                p.left = number(indent, "left").or(number(indent, "start")).map_or(p.left, |v| twip(v).max(-600.0));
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
        let mut floats = Vec::new();
        self.floats = loose.then(Vec::new);
        self.runs(node, &look, &mut pieces, boxes, &mut field, 0);
        if let Some(found) = self.floats.take() {
            floats = found;
        }
        // Un párrafo que solo sujeta un cuadro de texto no ocupa.
        if pieces.is_empty() && floats.is_empty() && !boxes.is_empty() {
            return None;
        }
        let mut p = look.paragraph.clone();
        p.pieces = pieces;
        if let Some(list) = &look.list {
            p.mark = self.mark(list, &p.base);
        }
        let near = look.together && !look.style.is_empty() && *last == look.style;
        *last = look.style.clone();
        let spot = Spot { y: self.spot.y + p.before, ..self.spot };
        for float in floats.iter().filter(|f| f.wrap == Wrap::Aside) {
            let (x, y) = spot.place(float);
            let (left, right) = (spot.margin[0], spot.size.0 - spot.margin[2]);
            // El texto va por el lado con más sitio.
            let (before, after) = (x - left, right - x - float.size.0);
            let cut = if before > after { (0.0, right - x + 12.0) } else { (x + float.size.0 - left + 12.0, 0.0) };
            self.aside = Some((spot.page, y + float.size.1, cut.0.max(0.0), cut.1.max(0.0)));
        }
        if let Some((page, until, left, right)) = self.aside.filter(|a| loose && a.0 == spot.page && spot.y < a.1 - 6.0)
            && page == spot.page
            && until > spot.y
        {
            (p.left, p.right) = (p.left + left, p.right + right);
        }
        let lines = lines_of(&self.m, &p, width);
        Some(Block::Lines { lines, before: if near { -p.after } else { p.before }, after: p.after, page_before: look.page_before, fill: p.fill, floats })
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
                "fldSimple" if self.page.0 > 0 && self.counted(get(node, "instr").unwrap_or_default()).is_some() => {
                    let text = self.counted(get(node, "instr").unwrap_or_default()).unwrap_or_default();
                    let mut own = look.clone();
                    if let Some(set) = kid(node, "r").and_then(|r| kid(r, "rPr")) {
                        self.run(&mut own, set);
                    }
                    out.push(Piece::Text(text, own.text));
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
                    Some("separate") => *field = (*field - 1).max(0),
                    Some("end") => {
                        // Sin `separate` no hay nada guardado: el número se pone aquí.
                        if let Some(text) = self.count.take() {
                            out.push(said(&text));
                        }
                        *field = (*field - 1).max(0);
                    }
                    _ => {}
                },
                "instrText" if self.page.0 > 0 => self.count = self.counted(node.text().unwrap_or_default()).or(self.count.take()),
                // Lo guardado es el número de cuando se escribió, igual en todas las hojas.
                "t" if self.count.is_some() => {}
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

    /// El número de página o cuántas hay, si es eso lo que pide un campo.
    fn counted(&self, order: &str) -> Option<String> {
        match order.split_whitespace().next()? {
            "PAGE" => Some(self.page.0.to_string()),
            "NUMPAGES" | "SECTIONPAGES" => Some(self.page.1.to_string()),
            _ => None,
        }
    }

    fn drawing<'n>(&mut self, node: Node<'n, 'n>, out: &mut Vec<Piece>, boxes: &mut Vec<Node<'n, 'n>>) {
        if let Some(holder) = node.children().find(|n| matches!(n.tag_name().name(), "inline" | "anchor"))
            && let Some(data) = walk(holder, &["graphic", "graphicData"]).and_then(|d| d.first_element_child())
        {
            return self.placed(holder, data, out);
        }
        // Lo antiguo: imágenes sueltas y cuadros de texto, que se leen a continuación.
        for image in node.descendants().filter(|n| matches!(n.tag_name().name(), "blip" | "imagedata")) {
            let part = link(image, "embed").or(link(image, "id")).and_then(|id| self.links.id(id)).map(str::to_owned);
            if let Some(index) = part.and_then(|p| self.package.image(&p)) {
                let real = (self.package.images[index].width as f32, self.package.images[index].height as f32);
                let look = image.ancestors().find_map(|a| get(a, "style")).unwrap_or_default();
                let side = |name: &str| look.split(';').find_map(|p| p.trim().strip_prefix(name)?.strip_prefix(':')?.trim().strip_suffix("pt")?.parse::<f32>().ok()).map(|v| v * 96.0 / 72.0).filter(|v| *v > 1.0);
                let w = side("width").unwrap_or(real.0).min(2000.0);
                out.push(Piece::Image(index, w, side("height").unwrap_or(w * real.1 / real.0.max(1.0)).min(2000.0)));
            }
        }
        boxes.extend(node.descendants().filter(|n| n.tag_name().name() == "txbxContent"));
    }

    /// Un dibujo moderno: imagen, forma, grupo o gráfico, entre las letras o en su sitio de la hoja.
    fn placed(&mut self, holder: Node, data: Node, out: &mut Vec<Piece>) {
        let extent = kid(holder, "extent");
        let side = |name| extent.and_then(|e| number(e, name)).map(emu).unwrap_or(0.0).clamp(0.0, 3000.0);
        let size = (side("cx"), side("cy"));
        let loose = holder.tag_name().name() == "anchor" && self.floats.is_some();
        // Las imágenes que van con el texto se encogen con él; el resto se queda como está.
        if !loose
            && data.tag_name().name() == "pic"
            && let Some((index, crop)) = self.picture(data)
            && crop == [0.0; 4]
            && size.0 > 1.0
        {
            return out.push(Piece::Image(index, size.0, size.1.max(1.0)));
        }
        let floats = self.floats.take();
        let mut items = Vec::new();
        self.art(data, Frame { x: 0.0, y: 0.0, sx: 1.0, sy: 1.0 }, Some(Area { x: 0.0, y: 0.0, w: size.0, h: size.1 }), 0, &mut items);
        self.floats = floats;
        if items.is_empty() {
            return;
        }
        if !loose {
            return out.push(Piece::Drawing(items, size.0, size.1));
        }
        let place = |name: &str| {
            let set = kid(holder, name);
            let from = match set.and_then(|s| get(s, "relativeFrom")) {
                Some("page" | "leftMargin" | "topMargin") => Side::Page,
                Some("rightMargin" | "bottomMargin") => Side::Far,
                Some("margin" | "column" | "insideMargin" | "outsideMargin") => Side::Margin,
                _ => Side::Here,
            };
            let shift = match (set.and_then(|s| kid(s, "align")).and_then(|a| a.text()), set.and_then(|s| kid(s, "posOffset")).and_then(|o| o.text()?.trim().parse::<f32>().ok())) {
                (_, Some(by)) => Shift::By(emu(by).clamp(-4000.0, 4000.0)),
                (Some("center"), _) => Shift::To(1),
                (Some("right" | "bottom" | "outside"), _) => Shift::To(2),
                _ => Shift::To(0),
            };
            (from, shift)
        };
        let has = |name| kid(holder, name).is_some();
        let behind = get(holder, "behindDoc").is_some_and(|b| b == "1" || b == "true");
        let room = self.spot.size.0 - self.spot.margin[0] - self.spot.margin[2];
        let wrap = if has("wrapTopAndBottom") {
            Wrap::Under
        } else if has("wrapNone") || size.1 > self.spot.size.1 * 0.8 {
            // Un fondo de hoja entera no aparta nada, diga lo que diga.
            Wrap::None
        } else if size.0 > room * 0.7 {
            Wrap::Under
        } else {
            Wrap::Aside
        };
        let float = Float { items, size, across: place("positionH"), down: place("positionV"), behind, wrap };
        if let Some(floats) = &mut self.floats {
            floats.push(float);
        }
    }

    fn picture(&mut self, node: Node) -> Option<(usize, [f32; 4])> {
        let set = kid(node, "blipFill")?;
        let part = self.links.id(link(kid(set, "blip")?, "embed")?)?.to_owned();
        let cut = kid(set, "srcRect");
        Some((self.package.image(&part)?, ["l", "t", "r", "b"].map(|side| cut.and_then(|c| number(c, side)).map_or(0.0, |v| (v / 100_000.0).clamp(-1.0, 0.95)))))
    }

    /// Dibuja lo que haya en `node`. `own` es el sitio de lo de fuera del todo; lo de dentro de un grupo dice el suyo.
    fn art(&mut self, node: Node, frame: Frame, own: Option<Area>, deep: usize, out: &mut Vec<Item>) {
        if deep > DEEP || out.len() > 50_000 {
            return;
        }
        let Some(area) = own.or_else(|| ["spPr", "grpSpPr"].iter().find_map(|s| walk(node, &[s, "xfrm"])).or(kid(node, "xfrm")).and_then(|x| frame.area(x))) else { return };
        match node.tag_name().name() {
            "pic" => {
                if let Some((index, crop)) = self.picture(node) {
                    let (angle, flip) = turn(node);
                    out.append(&mut turned(vec![Item::Image { area, index, crop }], area, angle, flip));
                }
            }
            "wsp" => {
                let picture = kid(node, "spPr").and_then(|s| self.picture(s));
                let mut items = figure(node, area, &self.palette, None, picture);
                if let Some(content) = walk(node, &["txbx", "txbxContent"]) {
                    let set = kid(node, "bodyPr");
                    let inset = |name, or| set.and_then(|s| number(s, name)).map_or(or, emu);
                    let (l, t, r, b) = (inset("lIns", 9.6), inset("tIns", 4.8), inset("rIns", 9.6), inset("bIns", 4.8));
                    let mut strip = Flow::new((area.w, 1e6), [l, 0.0, r, 0.0]);
                    let closed = std::mem::replace(&mut self.closed, true);
                    self.blocks(content, (area.w - l - r).max(10.0), deep + 1, &mut String::new(), &mut |block| {
                        strip.add(block);
                        strip.pages.len() < 2
                    });
                    self.closed = closed;
                    let down = match set.and_then(|s| get(s, "anchor")) { Some("ctr") => t + (area.h - t - b - strip.y) / 2.0, Some("b") => area.h - b - strip.y, _ => t };
                    items.extend(std::mem::take(&mut strip.pages[0].items).into_iter().map(|mut i| {
                        i.shift(area.x, area.y + down);
                        i
                    }));
                }
                out.append(&mut turned(items, area, turn(node).0, (false, false)));
            }
            "wgp" | "grpSp" | "wpc" => {
                let set = walk(node, &["grpSpPr", "xfrm"]);
                let inside = set.and_then(|s| Frame::inside(s, area)).unwrap_or(Frame { x: area.x, y: area.y, sx: 1.0, sy: 1.0 });
                let mut items = Vec::new();
                for child in node.children().filter(Node::is_element) {
                    self.art(child, inside, None, deep + 1, &mut items);
                }
                out.append(&mut turned(items, area, set.and_then(|s| number(s, "rot")).unwrap_or(0.0) / 60_000.0, (false, false)));
            }
            "chart" | "graphicFrame" => {
                let id = if own.is_some() { link(node, "id") } else { super::deep(node, "chart").and_then(|c| link(c, "id")) };
                let text = id.and_then(|id| self.links.id(id)).map(str::to_owned).and_then(|p| self.package.text(&p));
                out.append(&mut chart::placed(text.as_deref(), &self.palette, &self.m, area));
            }
            _ => {}
        }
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
        let mut flow = Flow { pages: Vec::new(), y: 0.0, size, margin, owner: Vec::new(), section: 0, behind: (0, 0), fixed: None };
        flow.new_page();
        flow
    }

    fn new_page(&mut self) {
        self.pages.push(Page { width: self.size.0, height: self.size.1, items: Vec::new(), over: Vec::new() });
        self.owner.push(self.section);
        self.y = self.margin[1];
    }

    /// Empieza otra sección, en hoja nueva salvo que siga en la misma.
    fn turn(&mut self, section: usize, size: (f32, f32), margin: [f32; 4], follows: bool) {
        let same = follows && size == self.size;
        self.section = section;
        if same {
            // Los márgenes de los lados valen ya; el de arriba, desde la hoja siguiente.
            self.margin = margin;
            return;
        }
        (self.size, self.margin) = (size, margin);
        let empty = self.pages.last().is_some_and(|p| p.items.is_empty()) && self.y <= self.margin[1] + 1.0;
        if empty {
            self.pages.pop();
            self.owner.pop();
        }
        self.new_page();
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

    fn spot(&self) -> Spot {
        Spot { size: self.size, margin: self.margin, page: self.pages.len(), y: self.y }
    }

    fn float(&mut self, floats: Vec<Float>) {
        let spot = self.fixed.as_ref().map_or(self.spot(), |f| Spot { y: self.y, ..f.0 });
        let (mut to, count) = (self.y, self.pages.len());
        for float in floats {
            let (x, y) = spot.place(&float);
            let follows = float.down.0 == Side::Here;
            let mut items = float.items;
            items.iter_mut().for_each(|i| i.shift(x, y));
            // El texto que venga sigue por debajo, si el dibujo empieza por aquí.
            if float.wrap == Wrap::Under && y < self.y + 40.0 && y + float.size.1 > self.y && (self.fixed.is_none() || follows) {
                to = to.max(y + float.size.1 + 4.0);
            }
            if let Some((_, fixed)) = &mut self.fixed {
                fixed.extend(items.into_iter().map(|i| (i, follows)));
            } else if let Some(page) = self.pages.last_mut() {
                if float.behind {
                    // Cada uno encima de los anteriores, y todos debajo del texto.
                    let from = if self.behind.0 == count { self.behind.1 } else { 0 };
                    self.behind = (count, from + items.len());
                    page.items.splice(from..from, items);
                } else {
                    page.over.append(&mut items);
                }
            }
        }
        self.y = to;
    }

    pub(super) fn add(&mut self, block: Block) {
        match block {
            Block::Lines { lines, before, after, page_before, fill, floats } => {
                if page_before && self.y > self.margin[1] {
                    self.new_page();
                }
                // Al principio de la hoja no se deja hueco.
                if self.y > self.margin[1] {
                    self.y += before;
                }
                if !floats.is_empty() {
                    // El dibujo va a la hoja en la que empieza su párrafo.
                    if self.y + lines.first().map_or(0.0, |l| l.height) > self.size.1 - self.margin[3] + 1.0 && self.y > self.margin[1] + 1.0 {
                        self.new_page();
                    }
                    self.float(floats);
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
