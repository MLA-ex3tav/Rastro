//! Word, Excel y PowerPoint sin Office. Se lee solo lo que se ve: ni macros, ni enlaces, ni datos externos.
//!
//! Los archivos pueden venir de cualquiera: todo lo que se lee tiene un tope.

mod chart;
mod prose;
mod shapes;
mod sheet;
mod slides;
mod word;

use std::{
    collections::HashMap,
    fs::File,
    io::{BufReader, Read},
};

use roxmltree::{Node, ParsingOptions};
use zip::ZipArchive;

use crate::{
    document::{Document, Paint},
    picture::Raw,
    style::rgb,
};

pub use prose::{fiction, markdown};
pub use sheet::{contents, table};

/// Lo más que puede ocupar una pieza ya descomprimida, y todas juntas.
const PART: u64 = 96 << 20;
const TOTAL: u64 = 384 << 20;
const NODES: u32 = 4_000_000;
/// Tablas dentro de tablas y grupos dentro de grupos.
const DEEP: usize = 12;

pub fn open(path: &str, extension: &str) -> Option<Document> {
    let read: fn(&mut Package) -> Option<Document> = match extension {
        "docx" | "docm" | "dotx" | "dotm" => word::read,
        "xlsx" | "xlsm" | "xltx" | "xltm" => sheet::read,
        "pptx" | "pptm" | "ppsx" | "ppsm" | "potx" | "potm" => slides::read,
        "epub" => prose::epub,
        "odt" | "ott" | "ods" | "ots" | "odp" | "otp" => prose::libre,
        _ => return None,
    };
    read(&mut Package::open(path)?).filter(|d| !d.pages.is_empty() || !d.grids.is_empty())
}

pub struct Package {
    zip: ZipArchive<BufReader<File>>,
    left: u64,
    images: Vec<Raw>,
    seen: HashMap<String, Option<usize>>,
}

impl Package {
    fn open(path: &str) -> Option<Package> {
        let zip = ZipArchive::new(BufReader::new(File::open(path).ok()?)).ok()?;
        Some(Package { zip, left: TOTAL, images: Vec::new(), seen: HashMap::new() })
    }

    fn bytes(&mut self, part: &str) -> Option<Vec<u8>> {
        let limit = PART.min(self.left);
        let mut out = Vec::new();
        self.zip.by_name(part.trim_start_matches('/')).ok()?.take(limit + 1).read_to_end(&mut out).ok()?;
        self.left = self.left.saturating_sub(out.len() as u64);
        (out.len() as u64 <= limit).then_some(out)
    }

    fn text(&mut self, part: &str) -> Option<String> {
        let bytes = self.bytes(part)?;
        if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
            return Some(String::from_utf16_lossy(&rest.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<_>>()));
        }
        let text = String::from_utf8(bytes).ok()?;
        Some(text.strip_prefix('\u{FEFF}').map(str::to_owned).unwrap_or(text))
    }

    /// A qué pieza apunta cada relación de `part`. Las externas no se siguen.
    fn links(&mut self, part: &str) -> Links {
        let (folder, name) = part.rsplit_once('/').unwrap_or(("", part));
        let Some(text) = self.text(&format!("{folder}/_rels/{name}.rels")) else { return Links::default() };
        let mut out = Links::default();
        if let Some(xml) = parse(&text) {
            for link in xml.root_element().children().filter(|n| get(*n, "TargetMode") != Some("External")) {
                if let (Some(id), Some(target), Some(kind)) = (get(link, "Id"), get(link, "Target"), get(link, "Type")) {
                    let kind = kind.rsplit('/').next().unwrap_or_default();
                    out.0.push((id.into(), kind.into(), join(folder, target)));
                }
            }
        }
        out
    }

    /// Una imagen del documento, sin descomprimir aún. La misma no se lee dos veces.
    fn image(&mut self, part: &str) -> Option<usize> {
        if let Some(known) = self.seen.get(part) {
            return *known;
        }
        let picture = if self.images.len() < 300 { self.bytes(part).and_then(Raw::new) } else { None };
        let index = picture.map(|p| {
            self.images.push(p);
            self.images.len() - 1
        });
        self.seen.insert(part.to_owned(), index);
        index
    }
}

#[derive(Default, Clone)]
pub struct Links(Vec<(String, String, String)>);

impl Links {
    fn id(&self, id: &str) -> Option<&str> {
        self.0.iter().find(|l| l.0 == id).map(|l| l.2.as_str())
    }

    fn kind(&self, kind: &str) -> Option<&str> {
        self.0.iter().find(|l| l.1 == kind).map(|l| l.2.as_str())
    }
}

fn join(folder: &str, target: &str) -> String {
    if let Some(whole) = target.strip_prefix('/') {
        return whole.to_owned();
    }
    let mut steps: Vec<&str> = folder.split('/').filter(|s| !s.is_empty()).collect();
    for step in target.split('/') {
        match step {
            ".." => drop(steps.pop()),
            "." | "" => {}
            step => steps.push(step),
        }
    }
    steps.join("/")
}

fn parse(text: &str) -> Option<roxmltree::Document<'_>> {
    // Sin DTD: es por donde un XML pequeño puede crecer sin fin.
    roxmltree::Document::parse_with_options(text, ParsingOptions { allow_dtd: false, nodes_limit: NODES, ..ParsingOptions::default() }).ok()
}

// Por nombre y sin mirar el espacio de nombres: hay dos variantes del formato con las mismas etiquetas.
fn kid<'a, 'i>(node: Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    node.children().find(|n| n.tag_name().name() == name)
}

fn kids<'a, 'i>(node: Node<'a, 'i>, name: &'static str) -> impl Iterator<Item = Node<'a, 'i>> {
    node.children().filter(move |n| n.tag_name().name() == name)
}

fn deep<'a, 'i>(node: Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    node.descendants().find(|n| n.tag_name().name() == name)
}

fn walk<'a, 'i>(node: Node<'a, 'i>, path: &[&str]) -> Option<Node<'a, 'i>> {
    path.iter().try_fold(node, |n, name| kid(n, name))
}

fn get<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
    node.attributes().find(|a| a.name() == name && a.namespace().is_none_or(|n| !n.contains("relationships"))).map(|a| a.value())
}

/// El identificador de una relación: `r:id`, `r:embed`…
fn link<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
    node.attributes().find(|a| a.name() == name && a.namespace().is_some_and(|n| n.contains("relationships"))).map(|a| a.value())
}

fn number(node: Node, name: &str) -> Option<f32> {
    get(node, name)?.parse().ok().filter(|n: &f32| n.is_finite())
}

/// Un ajuste que está puesto salvo que diga lo contrario: `<b/>`, `<b val="0"/>`.
fn on(node: Node) -> bool {
    !matches!(get(node, "val"), Some("0" | "false" | "off" | "none"))
}

fn hex(text: &str) -> Option<u32> {
    let text = if text.len() == 8 { text.get(2..)? } else { text };
    (text.len() == 6).then(|| u32::from_str_radix(text, 16).ok()).flatten().map(rgb)
}

/// Las unidades de los dibujos: 914.400 por pulgada.
fn emu(value: f32) -> f32 {
    value / 9525.0
}

/// Los colores con nombre del tema del documento.
#[derive(Default, Clone)]
pub struct Palette {
    colors: HashMap<String, u32>,
    major: String,
    minor: String,
}

impl Palette {
    fn read(package: &mut Package, part: Option<&str>) -> Palette {
        let mut out = Palette::default();
        let Some(text) = part.and_then(|p| package.text(p)) else { return out };
        let Some(xml) = parse(&text) else { return out };
        if let Some(scheme) = deep(xml.root_element(), "clrScheme") {
            for color in scheme.children().filter(Node::is_element) {
                if let Some(value) = color.first_element_child().and_then(|c| get(c, "lastClr").or(get(c, "val"))).and_then(hex) {
                    out.colors.insert(color.tag_name().name().into(), value);
                }
            }
        }
        let font = |name| deep(xml.root_element(), name).and_then(|f| kid(f, "latin")).and_then(|f| get(f, "typeface")).unwrap_or_default().to_owned();
        (out.major, out.minor) = (font("majorFont"), font("minorFont"));
        out
    }

    fn named(&self, name: &str) -> Option<u32> {
        let name = match name {
            "bg1" | "light1" | "background1" => "lt1",
            "tx1" | "dark1" | "text1" => "dk1",
            "bg2" | "light2" | "background2" => "lt2",
            "tx2" | "dark2" | "text2" => "dk2",
            "hyperlink" => "hlink",
            name => name,
        };
        self.colors.get(name).copied()
    }

    /// El color que hay dentro de un relleno, con sus retoques. `None` si es transparente.
    fn color(&self, inside: Node) -> Option<u32> {
        self.shade(inside).map(|s| s.0)
    }

    /// Lo mismo, y cuánto tapa.
    fn shade(&self, inside: Node) -> Option<(u32, f32)> {
        let node = inside.first_element_child()?;
        let value = get(node, "val");
        let base = match node.tag_name().name() {
            "srgbClr" => hex(value?)?,
            "sysClr" => get(node, "lastClr").and_then(hex)?,
            "schemeClr" => self.named(value?)?,
            "prstClr" => match value? {
                "black" => 0,
                "white" => 0xFF_FFFF,
                "red" => rgb(0xFF0000),
                "green" => rgb(0x008000),
                "blue" => rgb(0x0000FF),
                "yellow" => rgb(0xFFFF00),
                "gray" | "grey" => rgb(0x808080),
                _ => return None,
            },
            _ => return None,
        };
        let (mut h, mut s, mut l) = to_hsl(base);
        let mut cover = 1.0;
        for change in node.children().filter(Node::is_element) {
            let by = number(change, "val").unwrap_or(100_000.0) / 100_000.0;
            match change.tag_name().name() {
                "alpha" if by < 0.02 => return None,
                "alpha" => cover = by.min(1.0),
                "lumMod" => l *= by,
                "lumOff" => l += by,
                "satMod" => s *= by,
                "hueOff" => h += by,
                "tint" => l = 1.0 - (1.0 - l) * by,
                "shade" => l *= by,
                _ => {}
            }
        }
        Some((from_hsl(h, s.clamp(0.0, 1.0), l.clamp(0.0, 1.0)), cover))
    }

    /// `+mn-lt` y compañía son «la letra del tema».
    fn font(&self, name: &str) -> String {
        let name = if name.starts_with("+mj") { &self.major } else if name.starts_with("+mn") { &self.minor } else { name };
        if name.is_empty() { "Calibri".into() } else { name.into() }
    }
}

/// El relleno de una forma, de una raya o de un texto.
fn paint_of(node: Node, palette: &Palette) -> Option<Paint> {
    if let Some(solid) = kid(node, "solidFill") {
        return palette.shade(solid).map(|(color, cover)| Paint::Solid(color, cover));
    }
    let fade = kid(node, "gradFill")?;
    let mut stops: Vec<(f32, u32, f32)> =
        kids(kid(fade, "gsLst")?, "gs").take(20).filter_map(|s| palette.shade(s).map(|(color, cover)| (number(s, "pos").unwrap_or(0.0) / 100_000.0, color, cover))).collect();
    stops.sort_by(|a, b| a.0.total_cmp(&b.0));
    let angle = kid(fade, "lin").and_then(|l| number(l, "ang")).map_or(90.0, |a| a / 60_000.0);
    if stops.len() < 2 { stops.first().map(|s| Paint::Solid(s.1, s.2)) } else { Some(Paint::Fade(stops, angle)) }
}

fn to_hsl(color: u32) -> (f32, f32, f32) {
    let [r, g, b] = [color & 0xFF, (color >> 8) & 0xFF, (color >> 16) & 0xFF].map(|c| c as f32 / 255.0);
    let (high, low) = (r.max(g).max(b), r.min(g).min(b));
    let (l, d) = ((high + low) / 2.0, high - low);
    if d < 1e-4 {
        return (0.0, 0.0, l);
    }
    let s = if l > 0.5 { d / (2.0 - high - low) } else { d / (high + low) };
    let h = if high == r { (g - b) / d + if g < b { 6.0 } else { 0.0 } } else if high == g { (b - r) / d + 2.0 } else { (r - g) / d + 4.0 };
    (h / 6.0, s, l)
}

fn from_hsl(h: f32, s: f32, l: f32) -> u32 {
    let q = if l < 0.5 { l * (1.0 + s) } else { l + s - l * s };
    let p = 2.0 * l - q;
    let part = |t: f32| {
        let t = t.rem_euclid(1.0);
        let v = if t < 1.0 / 6.0 { p + (q - p) * 6.0 * t } else if t < 0.5 { q } else if t < 2.0 / 3.0 { p + (q - p) * (2.0 / 3.0 - t) * 6.0 } else { p };
        (v * 255.0).round() as u32
    };
    part(h + 1.0 / 3.0) | part(h) << 8 | part(h - 1.0 / 3.0) << 16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_never_leave_the_file() {
        assert_eq!(join("ppt/slides", "../media/a.png"), "ppt/media/a.png");
        assert_eq!(join("word", "/word/b.xml"), "word/b.xml");
        assert_eq!(join("word", "../../../../c"), "c");
    }

    #[test]
    fn colors_survive_the_round_trip() {
        for color in [0, 0xFF_FFFF, 0x12_3456, 0xC0_8040, 0x80_8080] {
            let (h, s, l) = to_hsl(color);
            let back = from_hsl(h, s, l);
            for shift in [0, 8, 16] {
                assert!(((color >> shift) & 0xFF).abs_diff((back >> shift) & 0xFF) <= 1);
            }
        }
        assert_eq!(hex("FF112233"), Some(0x33_2211));
        assert_eq!(hex("auto"), None);
    }

    #[test]
    fn hostile_xml_is_refused() {
        assert!(parse("<!DOCTYPE a [<!ENTITY b \"bbbb\">]><a>&b;</a>").is_none());
        assert!(parse("<a><b></a>").is_none());
    }
}
