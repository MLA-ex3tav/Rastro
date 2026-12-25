//! PowerPoint: cada diapositiva con sus formas, textos, tablas e imágenes en su sitio.
//! Lo que una diapositiva no dice lo hereda de su diseño, y este de su patrón.

use roxmltree::Node;

use super::{DEEP, Links, Package, Palette, deep, emu, get, kid, kids, link, number, parse, walk};
use crate::{
    document::{Align, Area, Document, Item, Measure, Page, Paragraph, Piece, Shape, Spacing, Style, lines_of},
    style::rgb,
};

const SLIDES: usize = 300;
const POINT: f32 = 96.0 / 72.0;

struct Text {
    paragraph: Paragraph,
    style: Style,
    caps: bool,
    bullet: Option<String>,
    numbered: bool,
    /// La viñeta puede ir de otro color.
    bullet_color: Option<u32>,
}

struct Slide<'a> {
    package: &'a mut Package,
    links: Links,
    palette: Palette,
    /// Las formas del diseño y del patrón, de donde se hereda.
    above: Vec<Node<'a, 'a>>,
    /// Los tres estilos de texto del patrón.
    styles: Option<Node<'a, 'a>>,
    defaults: Option<Node<'a, 'a>>,
    m: &'a Measure,
    items: Vec<Item>,
}

/// Cómo pasar de las medidas de un grupo a las de la diapositiva.
#[derive(Clone, Copy)]
struct Frame {
    x: f32,
    y: f32,
    sx: f32,
    sy: f32,
}

pub fn read(package: &mut Package) -> Option<Document> {
    let part = package.links("").kind("officeDocument").map_or("ppt/presentation.xml".to_owned(), str::to_owned);
    let text = package.text(&part)?;
    let xml = parse(&text)?;
    let root = xml.root_element();
    let links = package.links(&part);
    let size = kid(root, "sldSz");
    let side = |name, or| size.and_then(|s| number(s, name)).map_or(or, emu).clamp(50.0, 6000.0);
    let (width, height) = (side("cx", 1280.0), side("cy", 720.0));
    let slides: Vec<String> = kid(root, "sldIdLst")?.children().filter_map(|s| link(s, "id")).filter_map(|id| links.id(id)).map(str::to_owned).collect();
    let m = Measure::new();
    let mut pages = Vec::new();
    for slide in slides.iter().take(SLIDES) {
        let items = one(package, slide, kid(root, "defaultTextStyle"), &m, (width, height)).unwrap_or_default();
        pages.push(Page { width, height, items });
    }
    let summary = match slides.len() {
        1 => t!("1 diapositiva", "1 slide").into(),
        n if n > SLIDES => tf!("{n} diapositivas (se ven {SLIDES})", "{n} slides ({SLIDES} shown)", n = n, SLIDES = SLIDES),
        n => tf!("{n} diapositivas", "{n} slides", n = n),
    };
    Some(Document { pages, images: std::mem::take(&mut package.images), summary, natural: false })
}

fn one(package: &mut Package, part: &str, defaults: Option<Node>, m: &Measure, (width, height): (f32, f32)) -> Option<Vec<Item>> {
    let text = package.text(part)?;
    let slide_links = package.links(part);
    let layout_part = slide_links.kind("slideLayout").unwrap_or_default().to_owned();
    let layout_text = package.text(&layout_part).unwrap_or_else(|| "<l/>".into());
    let layout_links = package.links(&layout_part);
    let master_part = layout_links.kind("slideMaster").unwrap_or_default().to_owned();
    let master_text = package.text(&master_part).unwrap_or_else(|| "<m/>".into());
    let master_links = package.links(&master_part);
    let mut palette = Palette::read(package, master_links.kind("theme"));
    let (slide, layout, master) = (parse(&text)?, parse(&layout_text)?, parse(&master_text)?);
    let (slide, layout, master) = (slide.root_element(), layout.root_element(), master.root_element());
    // El patrón puede cambiar qué color es «texto» y cuál «fondo».
    if let Some(map) = kid(master, "clrMap") {
        let named = |name| get(map, name).and_then(|n| palette.named(n));
        let swapped = [("lt1", named("bg1")), ("dk1", named("tx1")), ("lt2", named("bg2")), ("dk2", named("tx2"))];
        for (name, color) in swapped {
            if let Some(color) = color {
                palette.colors.insert(name.into(), color);
            }
        }
    }
    let tree = |root| walk(root, &["cSld", "spTree"]);
    let whole = Frame { x: 0.0, y: 0.0, sx: 1.0, sy: 1.0 };
    let shows = |root: Node| get(root, "showMasterSp").is_none_or(|v| v != "0" && v != "false");
    let mut items = Vec::new();
    // El fondo, del primero que lo diga.
    let mut background = None;
    for (root, links) in [(slide, &slide_links), (layout, &layout_links), (master, &master_links)] {
        if let Some(bg) = walk(root, &["cSld", "bg"]) {
            let area = Area { x: 0.0, y: 0.0, w: width, h: height };
            background = if let Some(set) = kid(bg, "bgPr") {
                match picture_in(set, links, package) {
                    Some(index) => Some(Item::Image { area, index }),
                    None => paint_of(set, &palette).map(|c| Item::Shape { area, shape: Shape::Box, fill: Some(c), line: None }),
                }
            } else {
                kid(bg, "bgRef").and_then(|r| palette.color(r)).map(|c| Item::Shape { area, shape: Shape::Box, fill: Some(c), line: None })
            };
            break;
        }
    }
    items.extend(background);
    // Primero los adornos del patrón y del diseño, sin sus huecos para texto.
    let layers = [(master, master_links, shows(slide) && shows(layout), true), (layout, layout_links, shows(slide), true), (slide, slide_links, true, false)];
    for (root, links, shown, skip) in layers {
        let Some(shapes) = tree(root).filter(|_| shown) else { continue };
        let mut reader = Slide {
            package, links, palette: palette.clone(),
            above: [tree(layout), tree(master)].into_iter().flatten().collect(),
            styles: kid(master, "txStyles"), defaults, m, items: Vec::new(),
        };
        reader.shapes(shapes, whole, skip, 0);
        items.append(&mut reader.items);
    }
    Some(items)
}

fn picture_in(node: Node, links: &Links, package: &mut Package) -> Option<usize> {
    let part = walk(node, &["blipFill", "blip"]).and_then(|b| link(b, "embed")).and_then(|id| links.id(id))?.to_owned();
    package.image(&part)
}

/// El color de relleno. De un degradado, el del medio.
fn paint_of(node: Node, palette: &Palette) -> Option<u32> {
    if let Some(solid) = kid(node, "solidFill") {
        return palette.color(solid);
    }
    let stops: Vec<Node> = kids(walk(node, &["gradFill", "gsLst"])?, "gs").collect();
    palette.color(*stops.get(stops.len() / 2)?)
}

impl<'a> Slide<'a> {
    fn shapes(&mut self, parent: Node, frame: Frame, skip: bool, deep: usize) {
        if deep > DEEP || self.items.len() > 100_000 {
            return;
        }
        for node in parent.children().filter(Node::is_element) {
            if skip && holder(node).is_some() {
                continue;
            }
            match node.tag_name().name() {
                "sp" | "cxnSp" => self.shape(node, frame),
                "pic" => {
                    if let (Some(area), Some(index)) = (self.area(node, frame), picture_in(node, &self.links, self.package)) {
                        self.items.push(Item::Image { area, index });
                    }
                }
                "grpSp" => {
                    let inner = walk(node, &["grpSpPr", "xfrm"]).and_then(|x| {
                        let pair = |name, a, b| kid(x, name).and_then(|n| Some((emu(number(n, a)?), emu(number(n, b)?))));
                        let (at, size, from, inside) = (pair("off", "x", "y")?, pair("ext", "cx", "cy")?, pair("chOff", "x", "y")?, pair("chExt", "cx", "cy")?);
                        let (sx, sy) = (frame.sx * if inside.0 > 0.0 { size.0 / inside.0 } else { 1.0 }, frame.sy * if inside.1 > 0.0 { size.1 / inside.1 } else { 1.0 });
                        Some(Frame { x: frame.x + at.0 * frame.sx - from.0 * sx, y: frame.y + at.1 * frame.sy - from.1 * sy, sx, sy })
                    });
                    self.shapes(node, inner.unwrap_or(frame), skip, deep + 1);
                }
                "graphicFrame" => self.graphic(node, frame),
                "AlternateContent" => {
                    // La alternativa suele ser una imagen de lo que no se sabe dibujar.
                    if let Some(inside) = kid(node, "Fallback").filter(|f| f.has_children()).or(kid(node, "Choice")) {
                        self.shapes(inside, frame, skip, deep + 1);
                    }
                }
                _ => {}
            }
        }
    }

    /// Las formas del diseño y del patrón que rellenan el mismo hueco.
    fn parents(&self, node: Node) -> Vec<Node<'a, 'a>> {
        let Some(own) = holder(node) else { return Vec::new() };
        let kind = |n: Node| match get(n, "type").unwrap_or("body") { "ctrTitle" => "title", "subTitle" | "obj" => "body", k => k }.to_owned();
        let (index, wanted) = (get(own, "idx").map(str::to_owned), kind(own));
        self.above.iter().enumerate().filter_map(|(level, tree)| {
            let all: Vec<_> = tree.children().filter_map(|s| Some((s, holder(s)?))).collect();
            let same = |by: &dyn Fn(Node) -> bool| all.iter().find(|(_, h)| by(*h)).map(|(s, _)| *s);
            // El diseño se busca por número; el patrón solo tiene uno de cada tipo.
            let by_index = if level == 0 && index.is_some() { same(&|h| get(h, "idx") == index.as_deref()) } else { None };
            by_index.or_else(|| same(&|h| kind(h) == wanted))
        }).collect()
    }

    fn area(&self, node: Node, frame: Frame) -> Option<Area> {
        let own = |n: Node| {
            let x = deep_transform(n)?;
            let (off, ext) = (kid(x, "off")?, kid(x, "ext")?);
            Some(Area { x: emu(number(off, "x")?), y: emu(number(off, "y")?), w: emu(number(ext, "cx")?), h: emu(number(ext, "cy")?) })
        };
        let a = own(node).or_else(|| self.parents(node).into_iter().find_map(own))?;
        Some(Area { x: frame.x + a.x * frame.sx, y: frame.y + a.y * frame.sy, w: a.w * frame.sx, h: a.h * frame.sy })
    }

    fn shape(&mut self, node: Node, frame: Frame) {
        let Some(area) = self.area(node, frame) else { return };
        let set = kid(node, "spPr");
        let look = kid(node, "style");
        let line = set.and_then(|s| kid(s, "ln"));
        let stroke = match line {
            Some(l) if kid(l, "noFill").is_some() => None,
            Some(l) => paint_of(l, &self.palette).or_else(|| look.and_then(|s| kid(s, "lnRef")).and_then(|r| self.palette.color(r))),
            None => look.and_then(|s| kid(s, "lnRef")).filter(|r| get(*r, "idx") != Some("0")).and_then(|r| self.palette.color(r)),
        };
        let stroke = stroke.map(|c| (c, line.and_then(|l| number(l, "w")).map_or(1.0, emu).clamp(0.5, 60.0)));
        let paint = match set {
            Some(s) if kid(s, "noFill").is_some() => None,
            Some(s) => paint_of(s, &self.palette).or_else(|| look.and_then(|s| kid(s, "fillRef")).filter(|r| get(*r, "idx") != Some("0")).and_then(|r| self.palette.color(r))),
            None => None,
        };
        let paint = paint.or_else(|| if set.is_some_and(|s| kid(s, "noFill").is_some()) { None } else { self.parents(node).into_iter().find_map(|p| paint_of(kid(p, "spPr")?, &self.palette)) });
        let kind = set.and_then(|s| kid(s, "prstGeom")).and_then(|g| get(g, "prst")).unwrap_or("rect");
        let transform = deep_transform(node);
        let flips = |name| transform.and_then(|t| get(t, name)).is_some_and(|v| v == "1" || v == "true");
        let shape = match kind {
            k if k.contains("ellipse") || k == "donut" || k == "chord" || k == "pie" => Shape::Oval,
            k if k.starts_with("round") || k == "flowChartAlternateProcess" => Shape::Round,
            "line" => Shape::Line(flips("flipH") != flips("flipV")),
            k if k.contains("onnector") => Shape::Line(flips("flipH") != flips("flipV")),
            _ => Shape::Box,
        };
        if let Some(index) = set.and_then(|s| picture_in(s, &self.links, self.package)) {
            self.items.push(Item::Image { area, index });
        } else if paint.is_some() || stroke.is_some() {
            self.items.push(Item::Shape { area, shape, fill: paint.filter(|_| !matches!(shape, Shape::Line(_))), line: stroke });
        }
        if let Some(body) = kid(node, "txBody") {
            let color = look.and_then(|s| kid(s, "fontRef")).and_then(|r| self.palette.color(r));
            self.text(node, body, area, color);
        }
    }

    fn text(&mut self, node: Node, body: Node, area: Area, color: Option<u32>) {
        let parents = self.parents(node);
        let bodies: Vec<Node> = std::iter::once(body).chain(parents.iter().filter_map(|p| kid(*p, "txBody"))).collect();
        let asked = |name: &str| bodies.iter().filter_map(|b| kid(*b, "bodyPr")).find_map(|b| get(b, name));
        let inset = |name, or: f32| asked(name).and_then(|v| v.parse().ok()).map_or(or, emu);
        let (l, t, r, b) = (inset("lIns", 9.6), inset("tIns", 4.8), inset("rIns", 9.6), inset("bIns", 4.8));
        let fit = walk(body, &["bodyPr", "normAutofit"]);
        let shrink = fit.and_then(|f| number(f, "fontScale")).map_or(1.0, |v| v / 100_000.0).clamp(0.1, 1.0);
        let tighter = fit.and_then(|f| number(f, "lnSpcReduction")).map_or(0.0, |v| v / 100_000.0).clamp(0.0, 0.5);
        let wraps = asked("wrap") != Some("none");
        let kind = holder(node).map(|h| get(h, "type").unwrap_or("body"));
        let general = match kind { Some("title" | "ctrTitle") => "titleStyle", Some("body" | "subTitle" | "obj") => "bodyStyle", _ => "otherStyle" };
        let mut chain: Vec<Node> = self.defaults.into_iter().chain(self.styles.and_then(|s| kid(s, general))).collect();
        chain.extend(bodies.iter().rev().filter_map(|b| kid(*b, "lstStyle")));
        let width = if wraps { (area.w - l - r).max(10.0) } else { 4000.0 };
        let (lines, height) = self.paragraphs(body, &chain, color, shrink, tighter, width);
        let y = area.y + match asked("anchor") { Some("ctr") => t + (area.h - t - b - height) / 2.0, Some("b") => area.h - b - height, _ => t };
        // Sin ajuste de línea el texto se reparte alrededor de su caja.
        let x = if wraps { area.x + l } else {
            let from = lines.iter().map(left_of).fold(f32::MAX, f32::min);
            if from > 100.0 && from < f32::MAX { area.x + (area.w - width) / 2.0 } else { area.x + l }
        };
        for mut item in lines {
            item.shift(x, y);
            self.items.push(item);
        }
    }

    fn paragraphs(&self, body: Node, chain: &[Node], color: Option<u32>, shrink: f32, tighter: f32, width: f32) -> (Vec<Item>, f32) {
        let (mut out, mut y) = (Vec::new(), 0.0);
        let mut counts = [0u32; 10];
        for p in kids(body, "p") {
            let own = kid(p, "pPr");
            let level = own.and_then(|s| number(s, "lvl")).map_or(0, |v| v as usize).min(8);
            let mut text = self.start(color);
            for list in chain {
                if let Some(set) = list.children().find(|n| n.tag_name().name() == "defPPr") {
                    self.apply(&mut text, set);
                }
                if let Some(set) = list.children().find(|n| n.tag_name().name() == format!("lvl{}pPr", level + 1)) {
                    self.apply(&mut text, set);
                }
            }
            // El color de la forma manda sobre los generales.
            text.style.color = color.unwrap_or(text.style.color);
            if let Some(set) = own {
                self.apply(&mut text, set);
            }
            let mut paragraph = text.paragraph.clone();
            let sized = |mut style: Style| {
                style.size *= shrink;
                style
            };
            for run in p.children().filter(Node::is_element) {
                let mut look = Text { paragraph: text.paragraph.clone(), style: text.style.clone(), bullet: None, ..text };
                if let Some(set) = kid(run, "rPr") {
                    self.letters(&mut look, set);
                }
                match run.tag_name().name() {
                    "r" | "fld" => {
                        let said = kid(run, "t").and_then(|t| t.text()).unwrap_or_default();
                        let said = if look.caps { said.to_uppercase() } else { said.to_owned() };
                        for (at, part) in said.split(['\t']).enumerate() {
                            if at > 0 {
                                paragraph.pieces.push(Piece::Tab(sized(look.style.clone())));
                            }
                            paragraph.pieces.push(Piece::Text(part.to_owned(), sized(look.style.clone())));
                        }
                    }
                    "br" => paragraph.pieces.push(Piece::Break),
                    _ => {}
                }
            }
            let empty = !paragraph.pieces.iter().any(|p| matches!(p, Piece::Text(t, _) if !t.is_empty()));
            paragraph.base = sized(match kid(p, "endParaRPr") {
                Some(end) if empty => {
                    let mut look = Text { paragraph: text.paragraph.clone(), style: text.style.clone(), bullet: None, ..text };
                    self.letters(&mut look, end);
                    look.style
                }
                _ => text.style.clone(),
            });
            if let Spacing::Times(n) = &mut paragraph.spacing {
                *n = (*n - tighter).max(0.5);
            }
            counts[level + 1..].fill(0);
            if !empty && (text.numbered || text.bullet.is_some()) {
                let mut style = match paragraph.pieces.first() { Some(Piece::Text(_, s)) => s.clone(), _ => paragraph.base.clone() };
                style.face.underline = false;
                style.color = text.bullet_color.unwrap_or(style.color);
                counts[level] += 1;
                paragraph.mark = Some((if text.numbered { format!("{}.", counts[level]) } else { text.bullet.clone().unwrap() }, style));
            } else if paragraph.first < 0.0 {
                // Sin viñeta, la primera línea empieza donde diga la sangría.
                counts[level] = 0;
            }
            y += if y > 0.0 { paragraph.before } else { 0.0 };
            for mut line in lines_of(self.m, &paragraph, width) {
                line.items.iter_mut().for_each(|i| i.shift(0.0, y));
                out.append(&mut line.items);
                y += line.height;
            }
            y += paragraph.after;
        }
        (out, y)
    }

    fn start(&self, color: Option<u32>) -> Text {
        let mut style = Style::new(&self.palette.font("+mn"), 18.0 * POINT);
        style.color = color.or(self.palette.named("dk1")).unwrap_or(0);
        Text { paragraph: Paragraph::new(style.clone()), style, caps: false, bullet: None, numbered: false, bullet_color: None }
    }

    fn apply(&self, text: &mut Text, set: Node) {
        let p = &mut text.paragraph;
        if let Some(align) = get(set, "algn") {
            p.align = match align { "ctr" => Align::Center, "r" => Align::Right, "just" | "dist" => Align::Justify, _ => Align::Left };
        }
        p.left = number(set, "marL").map_or(p.left, emu).clamp(0.0, 3000.0);
        p.first = number(set, "indent").map_or(p.first, emu).clamp(-3000.0, 3000.0);
        let size = text.style.size;
        let space = |name, old: f32| match kid(set, name) {
            Some(s) => match (kid(s, "spcPts"), kid(s, "spcPct")) {
                (Some(v), _) => number(v, "val").map_or(old, |v| v / 100.0 * POINT),
                (_, Some(v)) => number(v, "val").map_or(old, |v| v / 100_000.0 * size),
                _ => old,
            },
            None => old,
        };
        (p.before, p.after) = (space("spcBef", p.before).min(500.0), space("spcAft", p.after).min(500.0));
        if let Some(line) = kid(set, "lnSpc") {
            if let Some(v) = kid(line, "spcPct").and_then(|v| number(v, "val")) {
                p.spacing = Spacing::Times((v / 100_000.0).clamp(0.3, 5.0));
            } else if let Some(v) = kid(line, "spcPts").and_then(|v| number(v, "val")) {
                p.spacing = Spacing::Exact((v / 100.0 * POINT).clamp(1.0, 1000.0));
            }
        }
        for mark in set.children().filter(Node::is_element) {
            match mark.tag_name().name() {
                "buNone" => (text.bullet, text.numbered) = (None, false),
                "buChar" => {
                    let sign = get(mark, "char").unwrap_or("•");
                    // Los de Wingdings son letras corrientes fuera de esa fuente.
                    let odd = kid(set, "buFont").and_then(|f| get(f, "typeface")).is_some_and(|f| f.starts_with("Wingdings"));
                    let sign = if odd || sign.chars().any(|c| ('\u{E000}'..='\u{F8FF}').contains(&c)) { "▪" } else { sign };
                    (text.bullet, text.numbered) = (Some(sign.to_owned()), false);
                }
                "buAutoNum" => (text.bullet, text.numbered) = (None, true),
                "buClr" => text.bullet_color = self.palette.color(mark),
                "defRPr" => self.letters(text, mark),
                _ => {}
            }
        }
    }

    fn letters(&self, text: &mut Text, set: Node) {
        let is = |name, old| get(set, name).map_or(old, |v| v == "1" || v == "true");
        let style = &mut text.style;
        style.size = number(set, "sz").map_or(style.size, |v| (v / 100.0 * POINT).clamp(1.0, 1000.0));
        style.face.bold = is("b", style.face.bold);
        style.face.italic = is("i", style.face.italic);
        style.face.underline = get(set, "u").map_or(style.face.underline, |v| v != "none");
        style.face.strike = get(set, "strike").map_or(style.face.strike, |v| v != "noStrike");
        style.raised = number(set, "baseline").map_or(style.raised, |v| if v > 0.0 { 1 } else if v < 0.0 { -1 } else { 0 });
        text.caps = get(set, "cap").map_or(text.caps, |v| v != "none");
        style.color = paint_of(set, &self.palette).unwrap_or(style.color);
        if let Some(name) = kid(set, "latin").and_then(|f| get(f, "typeface")) {
            style.face.family = self.palette.font(name).into();
        }
    }

    fn graphic(&mut self, node: Node, frame: Frame) {
        let Some(area) = self.area(node, frame) else { return };
        let Some(table) = deep(node, "tbl") else {
            // Gráficos y SmartArt: se marca el sitio, que es mejor que un hueco sin explicación.
            let style = Style { color: rgb(0x808080), ..Style::new("Segoe UI", 16.0) };
            let text = t!("Gráfico: se ve al abrirlo", "Chart: open the file to see it").to_owned();
            let x = area.x + (area.w - self.m.width(&style, &text)) / 2.0;
            self.items.push(Item::Shape { area, shape: Shape::Box, fill: None, line: Some((rgb(0xC0C0C0), 1.0)) });
            self.items.push(Item::Text { x, y: area.y + area.h / 2.0, style, text });
            return;
        };
        let grid: Vec<f32> = kid(table, "tblGrid").map(|g| kids(g, "gridCol").map(|c| number(c, "w").map_or(60.0, emu) * frame.sx).collect()).unwrap_or_default();
        let first = kid(table, "tblPr").and_then(|s| get(s, "firstRow")).is_some_and(|v| v == "1");
        let banded = kid(table, "tblPr").and_then(|s| get(s, "bandRow")).is_some_and(|v| v == "1");
        let accent = self.palette.named("accent1").unwrap_or(rgb(0x4472C4));
        let (h, s, _) = super::to_hsl(accent);
        let mut y = area.y;
        for (at, row) in kids(table, "tr").enumerate() {
            let mut height = number(row, "h").map_or(20.0, emu) * frame.sy;
            let mut cells = Vec::new();
            let mut x = area.x;
            for (c, cell) in kids(row, "tc").enumerate().take(grid.len()) {
                let wide = number(cell, "gridSpan").map_or(1, |v| (v as usize).clamp(1, 100));
                let w: f32 = grid[c..(c + wide).min(grid.len())].iter().sum();
                let left = x;
                x += grid[c];
                if get(cell, "hMerge").is_some_and(|v| v == "1") || get(cell, "vMerge").is_some_and(|v| v == "1") {
                    continue;
                }
                let head = first && at == 0;
                let set = kid(cell, "tcPr");
                let own = set.and_then(|s| paint_of(s, &self.palette));
                // El estilo de tabla habitual: cabecera de color y filas alternas.
                let usual = if head { Some(accent) } else if banded { Some(super::from_hsl(h, s, if at % 2 == 1 { 0.88 } else { 0.94 })) } else { None };
                let fill = if set.is_some_and(|s| kid(s, "noFill").is_some()) { None } else { own.or(usual) };
                let color = if head && own.is_none() { Some(0xFF_FFFF) } else { None };
                let (items, tall) = kid(cell, "txBody").map(|b| self.paragraphs(b, &self.defaults.into_iter().collect::<Vec<_>>(), color, 1.0, 0.0, (w - 19.0).max(10.0))).unwrap_or_default();
                height = height.max(tall + 9.6);
                cells.push((left, w, fill, items, tall, set.and_then(|s| get(s, "anchor")).map(str::to_owned)));
            }
            for (left, w, fill, items, tall, anchor) in cells {
                self.items.push(Item::Shape { area: Area { x: left, y, w, h: height }, shape: Shape::Box, fill, line: Some((if fill.is_some() { 0xFF_FFFF } else { rgb(0xBFBFBF) }, 1.0)) });
                let down = match anchor.as_deref() { Some("ctr") => (height - tall) / 2.0, Some("b") => height - tall - 4.8, _ => 4.8 };
                for mut item in items {
                    item.shift(left + 9.6, y + down);
                    self.items.push(item);
                }
            }
            y += height;
        }
    }
}

fn left_of(item: &Item) -> f32 {
    match item {
        Item::Text { x, .. } => *x,
        Item::Shape { area, .. } | Item::Image { area, .. } => area.x,
    }
}

fn holder<'a, 'i>(shape: Node<'a, 'i>) -> Option<Node<'a, 'i>> {
    shape.children().find_map(|c| walk(c, &["nvPr", "ph"]))
}

fn deep_transform<'a, 'i>(node: Node<'a, 'i>) -> Option<Node<'a, 'i>> {
    walk(node, &["spPr", "xfrm"]).or(kid(node, "xfrm"))
}
