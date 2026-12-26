//! PowerPoint: cada diapositiva con sus formas, textos, tablas e imágenes en su sitio.
//! Lo que una diapositiva no dice lo hereda de su diseño, y este de su patrón.

use std::collections::HashMap;

use rayon::prelude::*;
use roxmltree::Node;

use super::{DEEP, Links, Package, Palette, chart, deep, emu, get, kid, kids, link, number, paint_of, parse, shapes, walk};
use crate::{
    document::{Align, Area, Document, Draw, Item, Measure, Page, Paint, Paragraph, Piece, Shape, Spacing, Style, lines_of},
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

/// Las piezas del archivo, ya leídas: así las diapositivas se componen a la vez.
#[derive(Default)]
struct Stock {
    parts: HashMap<String, (String, Links)>,
    pictures: HashMap<String, usize>,
    palettes: HashMap<String, Palette>,
}

impl Stock {
    /// Trae una pieza y lo que usa: imágenes, gráficos y esquemas.
    fn bring(&mut self, package: &mut Package, part: &str) {
        if part.is_empty() || self.parts.contains_key(part) {
            return;
        }
        let Some(text) = package.text(part) else { return };
        let links = package.links(part);
        for (_, kind, target) in &links.0 {
            match kind.as_str() {
                "image" => {
                    if let Some(index) = package.image(target) {
                        self.pictures.insert(target.clone(), index);
                    }
                }
                "chart" | "diagramData" | "diagramDrawing" if !self.parts.contains_key(target) => self.bring(package, target),
                _ => {}
            }
        }
        self.parts.insert(part.to_owned(), (text, links));
    }

    fn links(&self, part: &str) -> Links {
        self.parts.get(part).map(|p| p.1.clone()).unwrap_or_default()
    }

    /// Una imagen con su recorte.
    fn picture(&self, node: Node, links: &Links) -> Option<(usize, [f32; 4])> {
        let set = kid(node, "blipFill")?;
        let index = *self.pictures.get(links.id(link(kid(set, "blip")?, "embed")?)?)?;
        let cut = kid(set, "srcRect");
        Some((index, ["l", "t", "r", "b"].map(|side| cut.and_then(|c| number(c, side)).map_or(0.0, |v| (v / 100_000.0).clamp(-1.0, 0.95)))))
    }
}

struct Slide<'a> {
    stock: &'a Stock,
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
pub(super) struct Frame {
    pub(super) x: f32,
    pub(super) y: f32,
    pub(super) sx: f32,
    pub(super) sy: f32,
}

impl Frame {
    /// El sitio que dice un `xfrm`.
    pub(super) fn area(&self, set: Node) -> Option<Area> {
        let side = |n, name| number(n, name).map(emu);
        let (off, ext) = (kid(set, "off")?, kid(set, "ext")?);
        Some(Area { x: self.x + side(off, "x")? * self.sx, y: self.y + side(off, "y")? * self.sy, w: side(ext, "cx")? * self.sx, h: side(ext, "cy")? * self.sy })
    }

    /// Las medidas de dentro de un grupo que ocupa `place`.
    pub(super) fn inside(set: Node, place: Area) -> Option<Frame> {
        let pair = |name, a, b| kid(set, name).and_then(|n| Some((emu(number(n, a)?), emu(number(n, b)?))));
        let (from, size) = (pair("chOff", "x", "y")?, pair("chExt", "cx", "cy")?);
        let (sx, sy) = (if size.0 > 0.0 { place.w / size.0 } else { 1.0 }, if size.1 > 0.0 { place.h / size.1 } else { 1.0 });
        Some(Frame { x: place.x - from.0 * sx, y: place.y - from.1 * sy, sx, sy })
    }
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
    let mut stock = Stock::default();
    // El diseño de cada diapositiva y el patrón de cada diseño.
    let mut bases: HashMap<&str, (String, String)> = HashMap::new();
    for slide in slides.iter().take(SLIDES) {
        stock.bring(package, slide);
        let layout = stock.links(slide).kind("slideLayout").unwrap_or_default().to_owned();
        stock.bring(package, &layout);
        let master = stock.links(&layout).kind("slideMaster").unwrap_or_default().to_owned();
        stock.bring(package, &master);
        if !stock.palettes.contains_key(&master) {
            let palette = Palette::read(package, stock.links(&master).kind("theme"));
            stock.palettes.insert(master.clone(), palette);
        }
        bases.insert(slide, (layout, master));
    }
    let known: HashMap<&str, roxmltree::Document> =
        bases.values().flat_map(|(layout, master)| [layout, master]).filter_map(|part| Some((part.as_str(), parse(&stock.parts.get(part)?.0)?))).collect();
    let (empty, defaults) = (parse("<x/>")?, kid(root, "defaultTextStyle"));
    let pages: Vec<Page> = slides
        .par_iter()
        .take(SLIDES)
        .map_init(Measure::new, |m, slide| {
            let (layout, master) = &bases[slide.as_str()];
            let of = |part: &String| known.get(part.as_str()).unwrap_or(&empty).root_element();
            // Una diapositiva rota se queda en blanco; las demás, no.
            let items = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| one(&stock, slide, (layout, of(layout)), (master, of(master)), defaults, m, (width, height))));
            Page { width, height, items: items.ok().flatten().unwrap_or_default(), ..Page::default() }
        })
        .collect();
    let summary = match slides.len() {
        1 => t!("1 diapositiva", "1 slide").into(),
        n if n > SLIDES => tf!("{n} diapositivas (se ven {SLIDES})", "{n} slides ({SLIDES} shown)", n = n, SLIDES = SLIDES),
        n => tf!("{n} diapositivas", "{n} slides", n = n),
    };
    Some(Document { pages, images: std::mem::take(&mut package.images), summary, grids: Vec::new() })
}

fn one(stock: &Stock, part: &str, (layout_part, layout): (&String, Node), (master_part, master): (&String, Node), defaults: Option<Node>, m: &Measure, (width, height): (f32, f32)) -> Option<Vec<Item>> {
    let slide = parse(&stock.parts.get(part)?.0)?;
    let slide = slide.root_element();
    let (slide_links, layout_links, master_links) = (stock.links(part), stock.links(layout_part), stock.links(master_part));
    let mut palette = stock.palettes.get(master_part).cloned().unwrap_or_default();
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
                match stock.picture(set, links) {
                    Some((index, crop)) => Some(Item::Image { area, index, crop }),
                    None => paint_of(set, &palette).map(|p| filled(area, p)),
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
            stock, links, palette: palette.clone(),
            above: [tree(layout), tree(master)].into_iter().flatten().collect(),
            styles: kid(master, "txStyles"), defaults, m, items: Vec::new(),
        };
        reader.shapes(shapes, whole, skip, 0);
        items.append(&mut reader.items);
    }
    Some(items)
}

/// Un color para lo que no admite degradados: el del medio.
fn flat_of(node: Node, palette: &Palette) -> Option<u32> {
    match paint_of(node, palette)? {
        Paint::Solid(color, _) => Some(color),
        Paint::Fade(stops, _) => stops.get(stops.len() / 2).map(|s| s.1),
    }
}

fn filled(area: Area, paint: Paint) -> Item {
    match paint {
        Paint::Solid(color, cover) if cover > 0.99 => Item::Shape { area, shape: Shape::Box, fill: Some(color), line: None },
        paint => Item::Path { area, draws: outline(&area, Shape::Box), fill: Some(paint), line: None },
    }
}

/// El contorno de una forma sencilla, para rellenarlo con un degradado o dejar ver lo de debajo.
fn outline(a: &Area, shape: Shape) -> Vec<Draw> {
    if let Shape::Round(part) = shape {
        let (l, t, r, b, c) = (a.x, a.y, a.x + a.w, a.y + a.h, a.w.min(a.h) * part);
        let k = c * 0.4477;
        return vec![
            Draw::Move(l + c, t), Draw::Line(r - c, t), Draw::Curve([r - k, t, r, t + k, r, t + c]), Draw::Line(r, b - c), Draw::Curve([r, b - k, r - k, b, r - c, b]), Draw::Line(l + c, b),
            Draw::Curve([l + k, b, l, b - k, l, b - c]), Draw::Line(l, t + c), Draw::Curve([l, t + k, l + k, t, l + c, t]), Draw::Close,
        ];
    }
    if shape == Shape::Oval {
        return shapes::oval(a.x + a.w / 2.0, a.y + a.h / 2.0, a.w / 2.0, a.h / 2.0);
    }
    vec![Draw::Move(a.x, a.y), Draw::Line(a.x + a.w, a.y), Draw::Line(a.x + a.w, a.y + a.h), Draw::Line(a.x, a.y + a.h), Draw::Close]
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
                    if let (Some(area), Some((index, crop))) = (self.area(node, frame), self.stock.picture(node, &self.links)) {
                        let (angle, flip) = turn(node);
                        let mut items = vec![Item::Image { area, index, crop }];
                        // El borde de la foto, si lo lleva.
                        if let Some((paint, width, dashed)) = stroke_of(node, &self.palette) {
                            items.push(Item::Path { area, draws: outline(&area, Shape::Box), fill: None, line: Some((paint, width, dashed)) });
                        }
                        self.items.append(&mut turned(items, area, angle, flip));
                    }
                }
                "grpSp" => {
                    let set = walk(node, &["grpSpPr", "xfrm"]);
                    let area = set.and_then(|x| frame.area(x));
                    let inner = area.and_then(|a| Frame::inside(set?, a));
                    let before = std::mem::take(&mut self.items);
                    self.shapes(node, inner.unwrap_or(frame), skip, deep + 1);
                    let items = std::mem::replace(&mut self.items, before);
                    let angle = set.and_then(|x| number(x, "rot")).filter(|_| area.is_some()).unwrap_or(0.0) / 60_000.0;
                    self.items.append(&mut turned(items, area.unwrap_or(Area { x: 0.0, y: 0.0, w: 0.0, h: 0.0 }), angle, (false, false)));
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
        let look = kid(node, "style");
        let (angle, _) = turn(node);
        let above = self.parents(node).into_iter().find_map(|p| paint_of(kid(p, "spPr")?, &self.palette));
        let picture = kid(node, "spPr").and_then(|s| self.stock.picture(s, &self.links));
        let mut items = figure(node, area, &self.palette, above, picture);
        let before = std::mem::take(&mut self.items);
        if let Some(body) = kid(node, "txBody") {
            let color = look.and_then(|s| kid(s, "fontRef")).and_then(|r| self.palette.color(r));
            // En un esquema, el texto puede ir en otro sitio que la forma.
            let place = kid(node, "txXfrm").and_then(|x| frame.area(x));
            self.text(node, body, place.unwrap_or(area), color);
        }
        items.append(&mut self.items);
        self.items = before;
        self.items.append(&mut turned(items, area, angle, (false, false)));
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
        style.color = flat_of(set, &self.palette).unwrap_or(style.color);
        if let Some(name) = kid(set, "latin").and_then(|f| get(f, "typeface")) {
            style.face.family = self.palette.font(name).into();
        }
    }

    /// Un esquema de SmartArt: PowerPoint guarda sus formas ya colocadas en otra pieza.
    fn scheme(&mut self, ids: Node, area: Area) {
        let stock = self.stock;
        let data = link(ids, "dm").and_then(|id| self.links.id(id)).and_then(|p| stock.parts.get(p));
        let id = data.and_then(|d| d.0.split_once("relId=\"")).and_then(|d| d.1.split_once('"')).map(|d| d.0);
        let part = id.and_then(|id| self.links.id(id)).or_else(|| self.links.kind("diagramDrawing")).and_then(|p| stock.parts.get(p));
        let xml = part.and_then(|(text, links)| Some((parse(text)?, links.clone())));
        let Some((xml, links)) = xml else {
            return self.items.append(&mut chart::placed(None, &self.palette, self.m, area));
        };
        if let Some(tree) = kid(xml.root_element(), "spTree") {
            let own = std::mem::replace(&mut self.links, links);
            self.shapes(tree, Frame { x: area.x, y: area.y, sx: 1.0, sy: 1.0 }, false, 1);
            self.links = own;
        }
    }

    fn graphic(&mut self, node: Node, frame: Frame) {
        let Some(area) = self.area(node, frame) else { return };
        let Some(table) = deep(node, "tbl") else {
            let data = deep(node, "graphicData");
            if let Some(ids) = data.and_then(|d| kid(d, "relIds")) {
                return self.scheme(ids, area);
            }
            let part = data.and_then(|d| kid(d, "chart")).and_then(|c| link(c, "id")).and_then(|id| self.links.id(id));
            let text = part.and_then(|p| self.stock.parts.get(p)).map(|p| p.0.as_str());
            self.items.append(&mut chart::placed(text, &self.palette, self.m, area));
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
                let own = set.and_then(|s| flat_of(s, &self.palette));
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

/// El dibujo de una forma, sin su texto ni su giro. `above` es el relleno que hereda.
pub(super) fn figure(node: Node, area: Area, palette: &Palette, above: Option<Paint>, picture: Option<(usize, [f32; 4])>) -> Vec<Item> {
    let set = kid(node, "spPr");
    let look = kid(node, "style");
    let stroke = stroke_of(node, palette);
    let hollow = set.is_some_and(|s| kid(s, "noFill").is_some());
    let styled = |name| look.and_then(|s| kid(s, name)).filter(|r| get(*r, "idx") != Some("0")).and_then(|r| palette.shade(r)).map(|(c, a)| Paint::Solid(c, a));
    let paint = set.filter(|_| !hollow).and_then(|s| paint_of(s, palette).or_else(|| styled("fillRef")));
    let paint = paint.or_else(|| if hollow { None } else { above });
    let geometry = set.and_then(|s| kid(s, "prstGeom"));
    let kind = geometry.and_then(|g| get(g, "prst")).unwrap_or("rect");
    let adjusts = shapes::adjusts(geometry);
    let flip = turn(node).1;
    let straight = kind == "line" || kind.starts_with("straightConnector");
    let shape = match kind {
        "ellipse" | "flowChartConnector" => Shape::Oval,
        "roundRect" | "flowChartAlternateProcess" => Shape::Round(adjusts.get("adj").copied().unwrap_or(16_667.0).clamp(0.0, 50_000.0) / 100_000.0),
        "flowChartTerminator" => Shape::Round(0.5),
        _ if straight => Shape::Line(flip.0 != flip.1),
        _ => Shape::Box,
    };
    let own = set.and_then(|s| kid(s, "custGeom")).and_then(|g| shapes::custom(g, &area)).or_else(|| shapes::preset(kind, &adjusts, &area));
    let mut drawn = Vec::new();
    if let Some((index, crop)) = picture {
        drawn.push(Item::Image { area, index, crop });
    } else if paint.is_some() || stroke.is_some() {
        let open = straight || kind == "arc" || kind.contains("onnector") && kind != "flowChartConnector" || kind.ends_with("Bracket") || kind.ends_with("Brace");
        let paint = paint.filter(|_| !open);
        let plain = own.is_none() && matches!(paint, None | Some(Paint::Solid(_, 0.99..))) && matches!(stroke, None | Some((Paint::Solid(_, 0.99..), _, false)));
        if plain {
            let color = |p: &Paint| if let Paint::Solid(c, _) = p { *c } else { 0 };
            drawn.push(Item::Shape { area, shape, fill: paint.as_ref().map(color), line: stroke.as_ref().map(|s| (color(&s.0), s.1)) });
        } else {
            let draws = own.unwrap_or_else(|| match shape {
                Shape::Line(true) => vec![Draw::Move(area.x, area.y + area.h), Draw::Line(area.x + area.w, area.y)],
                Shape::Line(false) => vec![Draw::Move(area.x, area.y), Draw::Line(area.x + area.w, area.y + area.h)],
                shape => outline(&area, shape),
            });
            drawn.push(Item::Path { area, draws, fill: paint, line: stroke.clone() });
        }
        if open && let Some((paint, width, _)) = &stroke {
            drawn.extend(tips(node, area, shape, paint, *width));
        }
    }
    // El reflejo es solo del dibujo: el texto se sigue leyendo.
    let flip = if straight { (false, false) } else { flip };
    turned(drawn, area, 0.0, flip)
}

/// La raya del borde: color, grosor y si es discontinua.
pub(super) fn stroke_of(node: Node, palette: &Palette) -> Option<(Paint, f32, bool)> {
    let line = kid(node, "spPr").and_then(|s| kid(s, "ln"));
    let named = kid(node, "style").and_then(|s| kid(s, "lnRef"));
    let usual = || named.filter(|r| get(*r, "idx") != Some("0")).and_then(|r| palette.shade(r)).map(|(c, a)| Paint::Solid(c, a));
    let paint = match line {
        Some(l) if kid(l, "noFill").is_some() => None,
        Some(l) => paint_of(l, palette).or_else(usual),
        None => usual(),
    }?;
    let dashed = line.and_then(|l| kid(l, "prstDash")).and_then(|d| get(d, "val")).is_some_and(|d| d != "solid");
    Some((paint, line.and_then(|l| number(l, "w")).map_or(1.0, emu).clamp(0.5, 60.0), dashed))
}

/// Las puntas de flecha de una línea recta.
fn tips(node: Node, area: Area, shape: Shape, paint: &Paint, width: f32) -> Vec<Item> {
    let Shape::Line(rises) = shape else { return Vec::new() };
    let Some(line) = kid(node, "spPr").and_then(|s| kid(s, "ln")) else { return Vec::new() };
    let has = |name| kid(line, name).and_then(|e| get(e, "type")).is_some_and(|t| t != "none");
    let (_, flip) = turn(node);
    let (left, right) = if rises { ((area.x, area.y + area.h), (area.x + area.w, area.y)) } else { ((area.x, area.y), (area.x + area.w, area.y + area.h)) };
    // Reflejada a lo ancho, empieza por la derecha.
    let (start, end) = if flip.0 { (right, left) } else { (left, right) };
    let tip = |from: (f32, f32), to: (f32, f32)| {
        let (dx, dy) = (to.0 - from.0, to.1 - from.1);
        let long = (dx * dx + dy * dy).sqrt().max(0.01);
        let (ux, uy, size) = (dx / long, dy / long, (width * 3.5).max(6.0));
        let (bx, by, half) = (to.0 - ux * size, to.1 - uy * size, size * 0.45);
        let draws = vec![Draw::Move(to.0, to.1), Draw::Line(bx - uy * half, by + ux * half), Draw::Line(bx + uy * half, by - ux * half), Draw::Close];
        Item::Path { area: Area { x: to.0 - size, y: to.1 - size, w: size * 2.0, h: size * 2.0 }, draws, fill: Some(paint.clone()), line: None }
    };
    has("tailEnd").then(|| tip(start, end)).into_iter().chain(has("headEnd").then(|| tip(end, start))).collect()
}

/// Cuánto gira una forma, en grados, y hacia dónde se refleja.
pub(super) fn turn(node: Node) -> (f32, (bool, bool)) {
    let set = deep_transform(node);
    let flips = |name| set.and_then(|t| get(t, name)).is_some_and(|v| v == "1" || v == "true");
    (set.and_then(|t| number(t, "rot")).unwrap_or(0.0) / 60_000.0, (flips("flipH"), flips("flipV")))
}

pub(super) fn turned(items: Vec<Item>, area: Area, angle: f32, flip: (bool, bool)) -> Vec<Item> {
    if items.is_empty() || angle.abs() < 0.01 && flip == (false, false) { items } else { vec![Item::Turned { area, angle, flip, items }] }
}

fn left_of(item: &Item) -> f32 {
    match item {
        Item::Text { x, .. } => *x,
        Item::Shape { area, .. } | Item::Image { area, .. } | Item::Path { area, .. } | Item::Turned { area, .. } => area.x,
    }
}

fn holder<'a, 'i>(shape: Node<'a, 'i>) -> Option<Node<'a, 'i>> {
    shape.children().find_map(|c| walk(c, &["nvPr", "ph"]))
}

fn deep_transform<'a, 'i>(node: Node<'a, 'i>) -> Option<Node<'a, 'i>> {
    walk(node, &["spPr", "xfrm"]).or(kid(node, "xfrm"))
}
