//! Textos corridos: Markdown, libros EPUB y FB2, y los documentos de LibreOffice.

use std::collections::HashMap;

use pulldown_cmark::{Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use roxmltree::Node;

use super::{
    DEEP, Package, get, hex, join, kid, kids, parse, sheet,
    word::{Block, Flow},
};
use crate::{
    document::{Align, Document, Measure, Paragraph, Piece, Spacing, Style, lines_of},
    style::rgb,
};

const PAGES: usize = 400;
const WIDTH: f32 = 654.0;
const SIZE: f32 = 15.0;

/// Va poniendo párrafos en hojas.
struct Book {
    m: Measure,
    flow: Flow,
}

impl Book {
    fn new() -> Book {
        Book { m: Measure::new(), flow: Flow::new((794.0, 1123.0), [70.0; 4]) }
    }

    fn full(&self) -> bool {
        self.flow.pages.len() > PAGES
    }

    fn add(&mut self, p: &Paragraph, new_page: bool) {
        if !self.full() {
            let lines = lines_of(&self.m, p, WIDTH);
            self.flow.add(Block::Lines { lines, before: p.before, after: p.after, page_before: new_page, fill: p.fill, floats: Vec::new() });
        }
    }

    fn finish(self, images: Vec<crate::picture::Raw>, unit: [&str; 2]) -> Option<Document> {
        let full = self.full();
        let pages = self.flow.pages;
        if pages.iter().all(|p| p.items.is_empty()) {
            return None;
        }
        let summary = match pages.len() {
            _ if full => tf!("primeras {PAGES} {unit}", "first {PAGES} {unit}", PAGES = PAGES, unit = unit[1]),
            1 => format!("1 {}", unit[0]),
            n => format!("{n} {}", unit[1]),
        };
        Some(Document { pages, images, summary, grids: Vec::new() })
    }
}

fn body() -> Style {
    Style::new("Segoe UI", SIZE)
}

fn paragraph(style: &Style) -> Paragraph {
    Paragraph { after: 9.0, spacing: Spacing::Times(1.1), ..Paragraph::new(style.clone()) }
}

fn heading(level: usize) -> Style {
    let mut style = Style::new("Segoe UI", [30.0, 24.0, 20.0, 17.0, 15.0, 15.0][level.clamp(1, 6) - 1]);
    style.face.bold = true;
    style
}

fn code(style: &Style) -> Style {
    Style { face: crate::document::Face { family: "Consolas".into(), ..style.face.clone() }, size: style.size * 0.94, back: Some(rgb(0xF0F0F0)), ..style.clone() }
}

fn blank(p: &Paragraph) -> bool {
    p.pieces.iter().all(|p| matches!(p, Piece::Text(t, _) if t.trim().is_empty()))
}

pub fn markdown(text: &str) -> Option<Document> {
    let mut book = Book::new();
    // Los datos de cabecera de algunas notas no son parte del texto.
    let text = text.strip_prefix("---\n").and_then(|t| t.split_once("\n---\n")).map_or(text, |t| t.1);
    let mut p = paragraph(&body());
    let mut looks = vec![body()];
    let mut lists: Vec<Option<u64>> = Vec::new();
    let mut mark = None;
    let (mut quotes, mut block, mut cells, mut columns) = (0, false, 0, 1);
    let mut flush = |p: &mut Paragraph, mark: &mut Option<String>, depth: usize, quotes: usize, next: Paragraph| {
        let mut done = std::mem::replace(p, next);
        if blank(&done) && mark.is_none() {
            return;
        }
        done.left = depth as f32 * 26.0 + quotes as f32 * 20.0;
        done.mark = mark.take().map(|m| (m, body()));
        if done.mark.is_some() || depth > 0 {
            done.after = 4.0;
        }
        book.add(&done, false);
    };
    for event in Parser::new_ext(text, Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS) {
        let look = looks.last().unwrap().clone();
        match event {
            Event::Start(tag) => {
                let mut new = look;
                match tag {
                    Tag::Heading { level, .. } => {
                        flush(&mut p, &mut mark, lists.len(), quotes, paragraph(&body()));
                        let level = match level { HeadingLevel::H1 => 1, HeadingLevel::H2 => 2, HeadingLevel::H3 => 3, HeadingLevel::H4 => 4, _ => 5 };
                        p.before = 10.0;
                        new = heading(level);
                    }
                    Tag::Emphasis => new.face.italic = true,
                    Tag::Strong => new.face.bold = true,
                    Tag::Strikethrough => new.face.strike = true,
                    Tag::Link { .. } => (new.color, new.face.underline) = (rgb(0x0563C1), true),
                    Tag::BlockQuote(_) => {
                        flush(&mut p, &mut mark, lists.len(), quotes, paragraph(&body()));
                        quotes += 1;
                        new.color = rgb(0x606060);
                    }
                    Tag::CodeBlock(_) => {
                        flush(&mut p, &mut mark, lists.len(), quotes, Paragraph { fill: Some(rgb(0xF3F3F3)), ..paragraph(&body()) });
                        block = true;
                        new = Style { back: None, ..code(&body()) };
                    }
                    Tag::List(from) => {
                        flush(&mut p, &mut mark, lists.len(), quotes, paragraph(&body()));
                        lists.push(from);
                    }
                    Tag::Item => {
                        flush(&mut p, &mut mark, lists.len(), quotes, paragraph(&body()));
                        mark = Some(match lists.last_mut() {
                            Some(Some(n)) => {
                                *n += 1;
                                format!("{}.", *n - 1)
                            }
                            _ => "•".into(),
                        });
                    }
                    Tag::Table(sides) => columns = sides.len().max(1),
                    Tag::TableHead => new.face.bold = true,
                    Tag::TableCell => {
                        if cells > 0 {
                            p.pieces.push(Piece::Tab(new.clone()));
                        }
                        cells += 1;
                    }
                    _ => {}
                }
                looks.push(new);
            }
            Event::End(tag) => {
                looks.pop();
                match tag {
                    TagEnd::Paragraph | TagEnd::Heading(_) | TagEnd::Item | TagEnd::HtmlBlock => flush(&mut p, &mut mark, lists.len(), quotes, paragraph(&body())),
                    TagEnd::BlockQuote(_) => {
                        flush(&mut p, &mut mark, lists.len(), quotes, paragraph(&body()));
                        quotes -= 1;
                    }
                    TagEnd::List(_) => drop(lists.pop()),
                    TagEnd::CodeBlock => {
                        block = false;
                        // El último salto de línea no es una línea más.
                        if matches!(p.pieces.last(), Some(Piece::Break)) {
                            p.pieces.pop();
                        }
                        flush(&mut p, &mut mark, lists.len(), quotes, paragraph(&body()));
                    }
                    TagEnd::TableHead | TagEnd::TableRow => {
                        cells = 0;
                        p.after = 3.0;
                        p.tabs = (1..columns).map(|c| (WIDTH / columns as f32 * c as f32, false)).collect();
                        flush(&mut p, &mut mark, 0, quotes, paragraph(&body()));
                    }
                    _ => {}
                }
            }
            Event::Text(text) if block => {
                for line in text.split_inclusive('\n') {
                    p.pieces.push(Piece::Text(line.trim_end_matches(['\n', '\r']).replace('\t', "    "), look.clone()));
                    if line.ends_with('\n') {
                        p.pieces.push(Piece::Break);
                    }
                }
            }
            Event::Text(text) => p.pieces.push(Piece::Text(text.into_string(), look)),
            Event::Code(text) => p.pieces.push(Piece::Text(text.into_string(), code(&look))),
            Event::SoftBreak => p.pieces.push(Piece::Text(" ".into(), look)),
            Event::HardBreak => p.pieces.push(Piece::Break),
            Event::Rule => {
                let line = Style { size: 1.0, ..body() };
                flush(&mut p, &mut mark, 0, quotes, Paragraph { fill: Some(rgb(0xD0D0D0)), spacing: Spacing::Exact(1.0), before: 6.0, after: 15.0, ..Paragraph::new(line) });
                p.pieces.push(Piece::Break);
                flush(&mut p, &mut mark, 0, quotes, paragraph(&body()));
            }
            Event::TaskListMarker(done) => mark = Some(if done { "☑" } else { "☐" }.into()),
            _ => {}
        }
    }
    flush(&mut p, &mut mark, 0, 0, paragraph(&body()));
    book.finish(Vec::new(), [t!("página", "page"), t!("páginas", "pages")])
}

/// XHTML sin su DTD, que es por donde un XML pequeño puede crecer sin fin.
fn plain_xml(text: &str) -> String {
    let mut out = match (text.find("<!DOCTYPE"), text.find("<html")) {
        (Some(from), Some(to)) if from < to => format!("{}{}", &text[..from], &text[to..]),
        _ => text.to_owned(),
    };
    for (name, letter) in [
        ("nbsp", "\u{A0}"), ("mdash", "—"), ("ndash", "–"), ("hellip", "…"), ("laquo", "«"), ("raquo", "»"), ("ldquo", "“"), ("rdquo", "”"), ("lsquo", "‘"),
        ("rsquo", "’"), ("iexcl", "¡"), ("iquest", "¿"), ("aacute", "á"), ("eacute", "é"), ("iacute", "í"), ("oacute", "ó"), ("uacute", "ú"), ("ntilde", "ñ"),
        ("copy", "©"), ("shy", ""), ("bull", "•"), ("middot", "·"),
    ] {
        if out.contains(name) {
            out = out.replace(&format!("&{name};"), letter);
        }
    }
    out
}

fn unescape(link: &str) -> String {
    let (mut out, mut at) = (Vec::new(), link.as_bytes());
    while let [first, rest @ ..] = at {
        let code = rest.get(..2).filter(|_| *first == b'%').and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok());
        out.push(code.unwrap_or(*first));
        at = if code.is_some() { &rest[2..] } else { rest };
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn epub(package: &mut Package) -> Option<Document> {
    let text = package.text("META-INF/container.xml")?;
    let main = get(parse(&text)?.descendants().find(|n| n.tag_name().name() == "rootfile")?, "full-path")?.to_owned();
    let folder = main.rsplit_once('/').map_or("", |f| f.0);
    let text = package.text(&main)?;
    let xml = parse(&text)?;
    let parts: HashMap<_, _> = xml.descendants().filter(|n| n.tag_name().name() == "item").filter_map(|n| Some((get(n, "id")?, get(n, "href")?))).collect();
    let order: Vec<String> =
        xml.descendants().filter(|n| n.tag_name().name() == "itemref").filter_map(|n| Some(join(folder, &unescape(parts.get(get(n, "idref")?)?)))).collect();
    let mut book = Book::new();
    for part in order {
        if book.full() {
            break;
        }
        let Some(text) = package.text(&part).map(|t| plain_xml(&t)) else { continue };
        let Some(xml) = parse(&text) else { continue };
        let Some(main) = kid(xml.root_element(), "body") else { continue };
        let mut web = Web { folder: part.rsplit_once('/').map_or("", |f| f.0).into(), p: paragraph(&body()), new_page: true, book: &mut book, package };
        web.inside(main, &body(), 0);
        web.flush(paragraph(&body()));
    }
    book.finish(std::mem::take(&mut package.images), [t!("página", "page"), t!("páginas", "pages")])
}

/// Una página web sencilla, como los capítulos de un libro.
struct Web<'a> {
    book: &'a mut Book,
    package: &'a mut Package,
    folder: String,
    p: Paragraph,
    new_page: bool,
}

impl Web<'_> {
    fn flush(&mut self, next: Paragraph) {
        let done = std::mem::replace(&mut self.p, next);
        if !blank(&done) {
            self.book.add(&done, std::mem::take(&mut self.new_page));
        }
    }

    fn inside(&mut self, node: Node, look: &Style, deep: usize) {
        // Hay libros con muchas cajas dentro de cajas; más allá, solo su texto.
        if deep > DEEP * 8 || self.book.full() {
            return;
        }
        for child in node.children() {
            if let Some(text) = child.text().filter(|_| child.is_text()) {
                let mut out = String::with_capacity(text.len());
                let after = !matches!(self.p.pieces.last(), Some(Piece::Text(t, _)) if !t.ends_with(' '));
                for letter in text.chars() {
                    if !matches!(letter, ' ' | '\n' | '\r' | '\t') {
                        out.push(letter);
                    } else if if out.is_empty() { !after } else { !out.ends_with(' ') } {
                        out.push(' ');
                    }
                }
                if !out.is_empty() {
                    self.p.pieces.push(Piece::Text(out, look.clone()));
                }
                continue;
            }
            let (name, mut new) = (child.tag_name().name(), look.clone());
            let next = |p: &Paragraph| Paragraph { left: p.left, ..paragraph(&body()) };
            match name {
                "script" | "style" | "head" => {}
                "br" => self.p.pieces.push(Piece::Break),
                "img" | "image" => {
                    let link = child.attributes().find(|a| matches!(a.name(), "src" | "href")).map(|a| a.value().to_owned());
                    if let Some(index) = link.and_then(|l| self.package.image(&join(&self.folder, &unescape(&l)))) {
                        let (w, h) = (self.package.images[index].width as f32, self.package.images[index].height as f32);
                        let fit = (WIDTH / w).min(900.0 / h).min(1.0);
                        self.p.pieces.push(Piece::Image(index, w * fit, h * fit));
                    }
                }
                "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                    self.flush(next(&self.p));
                    self.p.before = 12.0;
                    self.inside(child, &heading(name[1..].parse().unwrap_or(3)), deep + 1);
                    self.flush(next(&self.p));
                }
                "p" | "div" | "section" | "article" | "blockquote" | "ul" | "ol" | "li" | "pre" | "tr" | "table" | "figure" | "figcaption" | "dt" | "dd" | "header" | "footer" | "aside" | "nav" => {
                    let left = self.p.left;
                    let mut own = next(&self.p);
                    if matches!(name, "blockquote" | "ul" | "ol" | "dd") {
                        own.left += 26.0;
                    }
                    self.flush(own.clone());
                    if name == "li" {
                        self.p.mark = Some(("•".into(), body()));
                        self.p.after = 4.0;
                    }
                    self.inside(child, &new, deep + 1);
                    own.left = left;
                    self.flush(own);
                }
                _ => {
                    match name {
                        "b" | "strong" | "th" => new.face.bold = true,
                        "i" | "em" | "cite" => new.face.italic = true,
                        "u" => new.face.underline = true,
                        "sup" => new.raised = 1,
                        "sub" => new.raised = -1,
                        "code" | "tt" => new = code(&new),
                        _ => {}
                    }
                    self.inside(child, &new, deep + 1);
                    if matches!(name, "td" | "th") {
                        self.p.pieces.push(Piece::Tab(new));
                    }
                }
            }
        }
    }
}

/// FictionBook: un solo XML con todo el texto.
pub fn fiction(text: &str) -> Option<Document> {
    let xml = parse(text)?;
    let mut book = Book::new();
    for node in kids(xml.root_element(), "body").flat_map(|b| b.descendants()) {
        let name = node.tag_name().name();
        if !matches!(name, "p" | "v" | "subtitle") {
            continue;
        }
        let title = name == "subtitle" || node.ancestors().take(3).any(|a| a.tag_name().name() == "title");
        let style = if title { heading(2) } else { body() };
        let mut p = paragraph(&style);
        p.before = if title { 12.0 } else { 0.0 };
        for text in node.descendants().filter(Node::is_text) {
            let mut style = style.clone();
            for around in text.ancestors().take_while(|a| *a != node) {
                match around.tag_name().name() {
                    "emphasis" => style.face.italic = true,
                    "strong" => style.face.bold = true,
                    _ => {}
                }
            }
            p.pieces.push(Piece::Text(text.text().unwrap_or_default().replace(['\n', '\r'], " "), style));
        }
        book.add(&p, false);
        if book.full() {
            break;
        }
    }
    book.finish(Vec::new(), [t!("página", "page"), t!("páginas", "pages")])
}

/// Escritura de LibreOffice: texto, hojas de cálculo y presentaciones.
pub fn libre(package: &mut Package) -> Option<Document> {
    let text = package.text("content.xml")?;
    let shared = package.text("styles.xml").unwrap_or_else(|| "<a/>".into());
    let (xml, shared) = (parse(&text)?, parse(&shared)?);
    let root = kid(xml.root_element(), "body")?.first_element_child()?;
    if root.tag_name().name() == "spreadsheet" {
        return sheets(root);
    }
    let styles = shared.descendants().chain(xml.descendants()).filter(|n| n.tag_name().name() == "style").filter_map(|n| Some((get(n, "name")?, n))).collect();
    let slides = root.tag_name().name() == "presentation";
    let mut reader = Libre { styles, book: Book::new(), package };
    if slides {
        for (i, slide) in kids(root, "page").enumerate() {
            let mut p = paragraph(&body());
            p.pieces.push(Piece::Text(tf!("Diapositiva {i}", "Slide {i}", i = i + 1), Style { color: rgb(0x808080), ..body() }));
            reader.book.add(&p, i > 0);
            reader.blocks(slide, 0, 0);
        }
    } else {
        reader.blocks(root, 0, 0);
    }
    let Libre { book, package, .. } = reader;
    book.finish(std::mem::take(&mut package.images), [t!("página", "page"), t!("páginas", "pages")])
}

struct Libre<'a, 'x> {
    styles: HashMap<&'x str, Node<'x, 'x>>,
    book: Book,
    package: &'a mut Package,
}

fn length(text: &str) -> Option<f32> {
    let cut = text.find(|c: char| c.is_ascii_alphabetic() || c == '%')?;
    let n: f32 = text[..cut].parse().ok().filter(|n: &f32| n.is_finite())?;
    Some(n * match &text[cut..] { "cm" => 37.795, "mm" => 3.7795, "in" => 96.0, "pt" => 1.3333, "px" => 1.0, _ => return None })
}

impl Libre<'_, '_> {
    /// Un estilo y aquellos en los que se basa, primero el más general.
    fn dress(&self, name: Option<&str>, look: &mut Style, p: &mut Paragraph) {
        let mut chain = Vec::new();
        let mut at = name;
        while let Some(style) = at.and_then(|n| self.styles.get(n)).filter(|_| chain.len() < DEEP) {
            chain.push(*style);
            at = get(*style, "parent-style-name");
        }
        for style in chain.into_iter().rev() {
            if let Some(t) = kid(style, "text-properties") {
                let set = |name, now: bool, off: &str| get(t, name).map_or(now, |v| v != off);
                look.face.bold = get(t, "font-weight").map_or(look.face.bold, |w| w == "bold" || w.parse().is_ok_and(|n: u32| n > 500));
                look.face.italic = set("font-style", look.face.italic, "normal");
                look.face.underline = set("text-underline-style", look.face.underline, "none");
                look.face.strike = set("text-line-through-style", look.face.strike, "none");
                if let Some(size) = get(t, "font-size").and_then(length) {
                    look.size = size.clamp(4.0, 120.0);
                }
                if let Some(color) = get(t, "color").and_then(|c| hex(c.trim_start_matches('#'))) {
                    look.color = color;
                }
            }
            if let Some(shape) = kid(style, "paragraph-properties") {
                p.align = match get(shape, "text-align") { Some("center") => Align::Center, Some("end" | "right") => Align::Right, Some("justify") => Align::Justify, Some(_) => Align::Left, None => p.align };
            }
        }
        // En hojas claras: el blanco de una presentación oscura no se vería.
        if look.color == 0xFF_FFFF {
            look.color = 0;
        }
    }

    fn blocks(&mut self, parent: Node, list: usize, deep: usize) {
        if deep > DEEP * 4 || self.book.full() {
            return;
        }
        let mut first = list > 0;
        for node in parent.children().filter(Node::is_element) {
            match node.tag_name().name() {
                "p" | "h" => {
                    let (mut p, mut look) = (paragraph(&body()), body());
                    if node.tag_name().name() == "h" {
                        look = heading(get(node, "outline-level").and_then(|l| l.parse().ok()).unwrap_or(1));
                        p.before = 10.0;
                    }
                    self.dress(get(node, "style-name"), &mut look, &mut p);
                    p.base = look.clone();
                    p.left = list as f32 * 26.0;
                    if std::mem::take(&mut first) {
                        p.mark = Some(("•".into(), body()));
                    }
                    self.runs(node, &look, &mut p, 0);
                    self.book.add(&p, false);
                }
                "list" => {
                    for item in node.children().filter(Node::is_element) {
                        self.blocks(item, list + 1, deep + 1);
                    }
                }
                "table-row" => {
                    let cells: Vec<Node> = kids(node, "table-cell").collect();
                    let wide = WIDTH / cells.len().max(1) as f32;
                    let mut p = Paragraph { after: 3.0, tabs: (1..cells.len()).map(|c| (wide * c as f32, false)).collect(), ..paragraph(&body()) };
                    for (c, cell) in cells.into_iter().enumerate() {
                        if c > 0 {
                            p.pieces.push(Piece::Tab(body()));
                        }
                        let text: Vec<String> = kids(cell, "p").map(words).collect();
                        p.pieces.push(Piece::Text(text.join(" "), body()));
                    }
                    self.book.add(&p, false);
                }
                "notes" | "tracked-changes" | "forms" => {}
                "image" => {
                    let mut p = paragraph(&body());
                    self.picture(node, None, &mut p);
                    self.book.add(&p, false);
                }
                _ => self.blocks(node, list, deep + 1),
            }
        }
    }

    fn picture(&mut self, image: Node, size: Option<(f32, f32)>, p: &mut Paragraph) {
        let link = image.attributes().find(|a| a.name() == "href").map(|a| a.value().to_owned());
        if let Some(index) = link.and_then(|l| self.package.image(&join("", &l))) {
            let own = &self.package.images[index];
            let (w, h) = size.unwrap_or((own.width as f32, own.height as f32));
            let fit = (WIDTH / w).min(900.0 / h).min(1.0);
            p.pieces.push(Piece::Image(index, w * fit, h * fit));
        }
    }

    fn runs(&mut self, parent: Node, look: &Style, p: &mut Paragraph, deep: usize) {
        if deep > DEEP * 4 {
            return;
        }
        for node in parent.children() {
            if node.is_text() {
                p.pieces.push(Piece::Text(node.text().unwrap_or_default().replace(['\n', '\r'], " "), look.clone()));
                continue;
            }
            match node.tag_name().name() {
                "s" => p.pieces.push(Piece::Text(" ".repeat(get(node, "c").and_then(|c| c.parse().ok()).unwrap_or(1).min(200)), look.clone())),
                "tab" => p.pieces.push(Piece::Tab(look.clone())),
                "line-break" => p.pieces.push(Piece::Break),
                "annotation" | "note" => {}
                "frame" => {
                    let size = get(node, "width").and_then(length).zip(get(node, "height").and_then(length)).filter(|s| s.0 > 0.0 && s.1 > 0.0);
                    if let Some(image) = kid(node, "image") {
                        self.picture(image, size, p);
                    } else {
                        self.runs(node, look, p, deep + 1);
                    }
                }
                _ => {
                    let mut own = look.clone();
                    self.dress(get(node, "style-name"), &mut own, &mut Paragraph::new(body()));
                    self.runs(node, &own, p, deep + 1);
                }
            }
        }
    }
}

fn words(node: Node) -> String {
    let mut out = String::new();
    for part in node.descendants() {
        match part.tag_name().name() {
            _ if part.is_text() => out += part.text().unwrap_or_default(),
            "s" | "tab" | "line-break" => out.push(' '),
            _ => {}
        }
    }
    out
}

fn sheets(root: Node) -> Option<Document> {
    let times = |node, name| get(node, name).and_then(|n| n.parse().ok()).unwrap_or(1usize).max(1);
    let mut all = Vec::new();
    for table in kids(root, "table").take(100) {
        let (mut rows, mut cut): (Vec<Vec<String>>, bool) = (Vec::new(), false);
        for row in table.descendants().filter(|n| n.tag_name().name() == "table-row") {
            let mut cells = Vec::new();
            for cell in row.children().filter(|n| matches!(n.tag_name().name(), "table-cell" | "covered-table-cell")) {
                let text = kids(cell, "p").map(words).collect::<Vec<_>>().join("\n");
                let room = sheet::COLUMNS.saturating_sub(cells.len());
                cells.extend(std::iter::repeat_n(text, times(cell, "number-columns-repeated").min(room)));
            }
            while cells.last().is_some_and(String::is_empty) {
                cells.pop();
            }
            let room = sheet::ROWS.saturating_sub(rows.len());
            rows.extend(std::iter::repeat_n(cells, times(row, "number-rows-repeated").min(room)));
            if rows.len() >= sheet::ROWS {
                // LibreOffice rellena con filas vacías hasta el final de la hoja.
                cut = !rows.last().unwrap().is_empty();
                break;
            }
        }
        while rows.last().is_some_and(Vec::is_empty) {
            rows.pop();
        }
        all.push((get(table, "name").unwrap_or_default().to_owned(), rows, cut));
    }
    let summary = if all.len() == 1 { t!("1 hoja", "1 sheet").to_owned() } else { tf!("{all} hojas", "{all} sheets", all = all.len()) };
    (!all.is_empty()).then(|| sheet::several(all, &summary))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::Item;

    fn texts(d: &Document) -> Vec<(String, f32, bool)> {
        let all = d.pages.iter().flat_map(|p| &p.items);
        all.filter_map(|i| if let Item::Text { text, style, .. } = i { Some((text.trim().to_owned(), style.size, style.face.bold)) } else { None }).filter(|t| !t.0.is_empty()).collect()
    }

    #[test]
    fn reads_markdown() {
        let d = markdown("---\na: b\n---\n# Hola\n\nun **dos**\n\n1. x\n2. y\n\n```\nlet a;\n```\n\n---\n\n|a|b|\n|-|-|\n|c|d|\n\n- [x] z").unwrap();
        let all = texts(&d);
        assert_eq!(all[0], ("Hola".into(), 30.0, true));
        assert_eq!(all[2], ("dos".into(), SIZE, true));
        let words: Vec<&str> = all.iter().map(|t| t.0.as_str()).collect();
        assert_eq!(words[3..], ["1.", "x", "2.", "y", "let a;", "a", "b", "c", "d", "☑", "z"]);
        assert!(markdown("").is_none());
    }

    #[test]
    fn reads_books() {
        assert_eq!(unescape("a%20b%C3%B1%"), "a bñ%");
        let page = plain_xml("<?xml version=\"1.0\"?><!DOCTYPE html PUBLIC \"x\"><html>a&nbsp;b</html>");
        assert_eq!(parse(&page).unwrap().root_element().text(), Some("a\u{A0}b"));
        let d = fiction("<FictionBook><body><title><p>Uno</p></title><section><p>dos <strong>tres</strong></p></section></body></FictionBook>").unwrap();
        assert_eq!(texts(&d).iter().map(|t| (t.0.as_str(), t.2)).collect::<Vec<_>>(), [("Uno", true), ("dos", false), ("tres", true)]);
    }

    #[test]
    fn measures_like_libreoffice() {
        assert_eq!(length("1in"), Some(96.0));
        assert_eq!((length("12"), length("x"), length("50%")), (None, None, None));
    }
}
