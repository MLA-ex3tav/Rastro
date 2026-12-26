//! Los gráficos de Office, dibujados con los datos que el propio archivo guarda: barras, líneas, áreas, sectores y puntos.

use roxmltree::Node;

use super::{Palette, deep, emu, from_hsl, get, kid, kids, number, on, paint_of, parse, sheet::shown, to_hsl, walk};
use crate::{
    document::{Area, Draw, Item, Measure, Paint, Shape, Style},
    style::rgb,
};

/// Lo que hay en unas celdas: el texto y, si es un número, su valor.
pub type Find<'a> = &'a dyn Fn(&str) -> Vec<Option<(String, Option<f64>)>>;

const POINTS: usize = 5000;
const SERIES: usize = 60;
const INK: u32 = rgb(0x595959);
const FAINT: u32 = rgb(0xD9D9D9);

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Bar,
    Line,
    Area,
    Pie,
    Dots,
}

struct Series {
    kind: Kind,
    name: String,
    values: Vec<Option<f64>>,
    /// Solo en los de puntos.
    across: Vec<Option<f64>>,
    color: u32,
    own: Vec<(usize, u32)>,
    /// Sin raya o sin marcas en los de líneas y puntos.
    line: bool,
    marks: bool,
    labels: bool,
    percent: bool,
    second: bool,
}

struct Axis {
    low: f64,
    high: f64,
    step: f64,
    format: String,
    hidden: bool,
}

fn whole(node: Node, name: &str) -> Option<String> {
    Some(deep(kid(node, name)?, "v")?.text()?.to_owned())
}

/// Los valores guardados de una serie, cada uno en su sitio.
fn cache(node: Node, find: Find) -> Vec<Option<String>> {
    // Con varios niveles de rótulos, vale el de dentro.
    let from = deep(node, "lvl").unwrap_or(node);
    let points: Vec<_> = from.descendants().filter(|n| n.tag_name().name() == "pt").take(POINTS).collect();
    let count = deep(node, "ptCount").and_then(|c| number(c, "val")).map_or(points.len(), |n| n as usize).min(POINTS);
    // Sin nada guardado, Office lo saca de las celdas al abrirlo.
    if points.is_empty() {
        return deep(node, "f").and_then(|f| f.text()).map(|f| find(f.trim())).unwrap_or_default().into_iter().map(|v| v.map(|(text, n)| n.map_or(text, |n| n.to_string()))).collect();
    }
    let mut out = vec![None; count];
    for point in points {
        if let (Some(at), Some(value)) = (number(point, "idx"), kid(point, "v").and_then(|v| v.text())) {
            if let Some(place) = out.get_mut(at as usize) {
                *place = Some(value.to_owned());
            }
        }
    }
    out
}

fn numbers(node: Option<Node>, find: Find) -> Vec<Option<f64>> {
    node.map(|n| cache(n, find).into_iter().map(|v| v?.trim().parse().ok().filter(|n: &f64| n.is_finite())).collect()).unwrap_or_default()
}

fn words(node: Node) -> String {
    kids(node, "p").map(|p| p.descendants().filter(|n| n.tag_name().name() == "t").filter_map(|t| t.text()).collect::<String>()).collect::<Vec<_>>().join(" ")
}

fn title_of(node: Node) -> Option<String> {
    let title = kid(node, "title")?;
    let text = walk(title, &["tx", "rich"]).map(words).or_else(|| Some(deep(title, "v")?.text()?.to_owned()))?;
    (!text.trim().is_empty()).then_some(text)
}

/// Los colores del tema, y luego los mismos más oscuros y más claros.
fn usual(palette: &Palette, at: usize) -> u32 {
    let base = palette.named(&format!("accent{}", at % 6 + 1)).unwrap_or([0x4472C4, 0xED7D31, 0xA5A5A5, 0xFFC000, 0x5B9BD5, 0x70AD47].map(rgb)[at % 6]);
    let (h, s, l) = to_hsl(base);
    match at / 6 % 3 { 0 => base, 1 => from_hsl(h, s, l * 0.6), _ => from_hsl(h, s, l + (1.0 - l) * 0.45) }
}

fn flat(set: Option<Node>, palette: &Palette) -> Option<u32> {
    match paint_of(set?, palette)? {
        Paint::Solid(color, _) => Some(color),
        Paint::Fade(stops, _) => stops.get(stops.len() / 2).map(|s| s.1),
    }
}

/// Un paso redondo para unas `count` rayas.
fn round_step(span: f64, count: f64) -> f64 {
    let raw = (span / count).max(1e-300);
    let base = 10f64.powf(raw.log10().floor());
    [1.0, 2.0, 5.0, 10.0].into_iter().map(|n| n * base).find(|s| *s >= raw * 0.999).unwrap_or(base * 10.0)
}

fn axis(node: Option<Node>, low: f64, high: f64, count: f64, from_zero: bool) -> Axis {
    let set = |name| node.and_then(|n| walk(n, &["scaling", name])).and_then(|n| get(n, "val")?.parse::<f64>().ok()).filter(|v| v.is_finite());
    let (mut low, mut high) = if low > high { (0.0, 1.0) } else { (low, high) };
    // Si todo queda lejos del cero y junto, Excel empieza más arriba.
    if from_zero || low >= 0.0 && (high - low) > high * 0.166 {
        low = low.min(0.0);
    }
    if high <= 0.0 && from_zero {
        high = 0.0;
    }
    if high - low < 1e-12 {
        high = low + if low == 0.0 { 1.0 } else { low.abs() };
    }
    let unit = node.and_then(|n| kid(n, "majorUnit")).and_then(|n| get(n, "val")?.parse::<f64>().ok()).filter(|s| *s > 0.0);
    let (min, max) = (set("min"), set("max"));
    let span = max.unwrap_or(high) - min.unwrap_or(low);
    let step = unit.filter(|s| span / s < 60.0).unwrap_or_else(|| round_step(span.abs().max(1e-12) * 1.05, count));
    let low = min.unwrap_or_else(|| (low / step + 1e-9).floor() * step);
    let mut top = max.unwrap_or_else(|| (high / step - 1e-9).ceil() * step);
    if max.is_none() && top - high < step * 0.05 && high > 0.0 {
        top += step;
    }
    let format = node.and_then(|n| kid(n, "numFmt")).and_then(|n| get(n, "formatCode")).unwrap_or("General").to_owned();
    Axis { low, high: if top > low { top } else { low + step }, step, format, hidden: node.and_then(|n| kid(n, "delete")).is_some_and(on) }
}

impl Axis {
    fn ticks(&self) -> Vec<f64> {
        (0..=60).map(|i| self.low + self.step * i as f64).take_while(|v| *v <= self.high + self.step * 1e-6).collect()
    }

    fn part(&self, value: f64) -> f32 {
        ((value - self.low) / (self.high - self.low)).clamp(0.0, 1.0) as f32
    }
}

struct Board<'a> {
    m: &'a Measure,
    items: Vec<Item>,
    small: Style,
}

impl Board<'_> {
    /// `side`: -1 empieza en `x`, 0 centrado, 1 acaba en `x`.
    fn say(&mut self, x: f32, y: f32, side: i8, text: &str, style: &Style) {
        let width = self.m.width(style, text);
        let x = match side { -1 => x, 0 => x - width / 2.0, _ => x - width };
        self.items.push(Item::Text { x, y, style: style.clone(), text: text.into() });
    }

    fn cut(&self, text: &str, room: f32) -> String {
        if self.m.width(&self.small, text) <= room {
            return text.into();
        }
        let mut out: String = text.chars().take(80).collect();
        while !out.is_empty() && self.m.width(&self.small, &out) + self.small.size * 0.7 > room {
            out.pop();
        }
        if out.is_empty() { out } else { out.trim_end().to_owned() + "…" }
    }

    fn block(&mut self, x: f32, y: f32, w: f32, h: f32, color: u32) {
        self.items.push(Item::Shape { area: Area { x, y, w, h }, shape: Shape::Box, fill: Some(color), line: None });
    }

    fn line(&mut self, points: &[(f32, f32)], color: u32, width: f32) {
        let mut draws = Vec::with_capacity(points.len());
        for (i, (x, y)) in points.iter().enumerate() {
            draws.push(if i == 0 { Draw::Move(*x, *y) } else { Draw::Line(*x, *y) });
        }
        self.items.push(Item::Path { area: around(points), draws, fill: None, line: Some((Paint::Solid(color, 1.0), width, false)) });
    }

    fn dot(&mut self, x: f32, y: f32, size: f32, color: u32) {
        self.items.push(Item::Shape { area: Area { x: x - size / 2.0, y: y - size / 2.0, w: size, h: size }, shape: Shape::Oval, fill: Some(color), line: Some((0xFF_FFFF, 0.75)) });
    }
}

fn around(points: &[(f32, f32)]) -> Area {
    let (mut l, mut t, mut r, mut b) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for (x, y) in points {
        (l, t, r, b) = (l.min(*x), t.min(*y), r.max(*x), b.max(*y));
    }
    Area { x: l, y: t, w: r - l, h: b - t }
}

/// Un trozo de círculo. Los ángulos van en radianes desde arriba, como las agujas del reloj.
fn slice(x: f32, y: f32, radius: f32, hole: f32, from: f32, to: f32) -> Vec<Draw> {
    let at = |r: f32, a: f32| (x + r * a.sin(), y - r * a.cos());
    let mut draws = Vec::new();
    let mut arc = |r: f32, from: f32, to: f32| {
        let steps = ((to - from).abs() / 1.0).ceil().max(1.0);
        let part = (to - from) / steps;
        let k = 4.0 / 3.0 * (part / 4.0).tan() * r;
        for i in 0..steps as usize {
            let (a, b) = (from + part * i as f32, from + part * (i + 1) as f32);
            let ((x0, y0), (x1, y1)) = (at(r, a), at(r, b));
            draws.push(Draw::Curve([x0 + k * a.cos(), y0 + k * a.sin(), x1 - k * b.cos(), y1 - k * b.sin(), x1, y1]));
        }
    };
    let start = at(radius, from);
    arc(radius, from, to);
    if hole > 0.0 {
        arc(hole, to, from);
        let turn = draws.iter().position(|d| matches!(d, Draw::Curve(p) if { let (x, y) = at(radius, to); (p[4] - x).abs() < 0.01 && (p[5] - y).abs() < 0.01 })).unwrap_or(0);
        let inner = at(hole, to);
        draws.insert(turn + 1, Draw::Line(inner.0, inner.1));
    } else {
        draws.push(Draw::Line(x, y));
    }
    draws.insert(0, Draw::Move(start.0, start.1));
    draws.push(Draw::Close);
    draws
}

/// El gráfico entero, con su esquina en el cero. `None` si es de una clase que no se sabe dibujar.
pub fn draw(text: &str, palette: &Palette, m: &Measure, (w, h): (f32, f32), find: Find) -> Option<Vec<Item>> {
    let xml = parse(text)?;
    let space = xml.root_element();
    let chart = kid(space, "chart")?;
    let plot = kid(chart, "plotArea")?;
    if w < 30.0 || h < 30.0 {
        return None;
    }
    let mut all: Vec<Series> = Vec::new();
    let mut names: Vec<String> = Vec::new();
    let (mut sideways, mut stacked, mut hundred, mut hole, mut gap, mut overlap) = (false, false, false, 0.0f32, 1.5f32, 0.0f32);
    let mut value_axes: Vec<&str> = Vec::new();
    for group in plot.children().filter(Node::is_element) {
        let name = group.tag_name().name();
        let kind = match name {
            "barChart" | "bar3DChart" => Kind::Bar,
            "lineChart" | "line3DChart" | "stockChart" | "radarChart" => Kind::Line,
            "areaChart" | "area3DChart" => Kind::Area,
            "pieChart" | "pie3DChart" | "doughnutChart" | "ofPieChart" => Kind::Pie,
            "scatterChart" | "bubbleChart" => Kind::Dots,
            _ => continue,
        };
        let value = |name| kid(group, name).and_then(|n| get(n, "val"));
        sideways |= kind == Kind::Bar && value("barDir") == Some("bar");
        if matches!(kind, Kind::Bar | Kind::Area) {
            let how = value("grouping");
            stacked |= matches!(how, Some("stacked" | "percentStacked"));
            hundred |= how == Some("percentStacked");
        }
        if name == "doughnutChart" {
            hole = value("holeSize").and_then(|v| v.parse().ok()).unwrap_or(50.0f32).clamp(10.0, 90.0) / 100.0;
        }
        if kind == Kind::Bar {
            gap = value("gapWidth").and_then(|v| v.parse().ok()).unwrap_or(150.0f32).clamp(0.0, 500.0) / 100.0;
            overlap = value("overlap").and_then(|v| v.parse().ok()).unwrap_or(0.0f32).clamp(-100.0, 100.0) / 100.0;
        }
        // El segundo eje que aparece es el de la derecha.
        let vertical = kids(group, "axId").filter_map(|a| get(a, "val")).find(|id| kids(plot, "valAx").any(|x| kid(x, "axId").and_then(|a| get(a, "val")) == Some(*id)));
        if let Some(id) = vertical.filter(|id| !value_axes.contains(id)) {
            value_axes.push(id);
        }
        let second = kind != Kind::Dots && vertical.is_some_and(|id| value_axes.first() != Some(&id));
        let told = kid(group, "dLbls");
        let says = |labels: Option<Node>, name| labels.and_then(|l| kid(l, name)).is_some_and(on);
        for ser in kids(group, "ser").take(SERIES.saturating_sub(all.len())) {
            let set = kid(ser, "spPr");
            let at = kid(ser, "idx").and_then(|n| number(n, "val")).map_or(all.len(), |v| v as usize);
            let stroke = set.and_then(|s| kid(s, "ln"));
            let lines = matches!(kind, Kind::Line | Kind::Dots);
            let color = if lines { flat(stroke, palette).or_else(|| flat(kid(ser, "marker").and_then(|m| kid(m, "spPr")), palette)) } else { flat(set, palette) };
            let labels = kid(ser, "dLbls").or(told);
            if names.is_empty() {
                names = kid(ser, "cat").map(|c| {
                    let format = deep(c, "formatCode").and_then(|f| f.text()).unwrap_or("General");
                    let numeric = deep(c, "numCache").is_some();
                    cache(c, find).into_iter().map(|v| v.map_or(String::new(), |v| if numeric { v.parse().map_or(v.clone(), |n| shown(n, format, false)) } else { v })).collect()
                }).unwrap_or_default();
            }
            all.push(Series {
                kind, second,
                name: whole(ser, "tx").or_else(|| cache(kid(ser, "tx")?, find).into_iter().next()?).unwrap_or_else(|| tf!("Serie {n}", "Series {n}", n = all.len() + 1)),
                values: numbers(kid(ser, "val").or(kid(ser, "yVal")), find),
                across: numbers(kid(ser, "xVal"), find),
                color: color.unwrap_or_else(|| usual(palette, at)),
                own: kids(ser, "dPt").filter_map(|p| Some((kid(p, "idx").and_then(|i| number(i, "val"))? as usize, flat(kid(p, "spPr"), palette)?))).collect(),
                line: stroke.is_none_or(|s| kid(s, "noFill").is_none()) && !(kind == Kind::Dots && value("scatterStyle") == Some("marker")),
                marks: match kid(ser, "marker").and_then(|m| kid(m, "symbol")).and_then(|s| get(s, "val")) {
                    Some(sign) => sign != "none",
                    None => kind == Kind::Dots || kid(group, "marker").is_some_and(on) && name == "lineChart",
                },
                labels: says(labels, "showVal") || says(labels, "showPercent"),
                percent: says(labels, "showPercent"),
            });
        }
    }
    all.retain(|s| s.values.iter().any(Option::is_some));
    let pie = all.first()?.kind == Kind::Pie;
    let dots = all.iter().all(|s| s.kind == Kind::Dots);
    let count = all.iter().map(|s| s.values.len()).max()?;
    names.resize(names.len().max(count), String::new());
    for (i, name) in names.iter_mut().enumerate().filter(|(_, n)| n.is_empty()) {
        *name = if deep(plot, "cat").is_some() { String::new() } else { (i + 1).to_string() };
    }

    let size = deep(kid(space, "txPr").unwrap_or(chart), "defRPr").and_then(|r| number(r, "sz")).filter(|_| kid(space, "txPr").is_some()).map_or(13.0, |s| s / 75.0);
    let size = size.min(w / 22.0).min(h / 13.0).clamp(5.0, 40.0);
    let small = Style { color: INK, ..Style::new("Segoe UI", size) };
    let mut board = Board { m, items: Vec::new(), small: small.clone() };
    let set = kid(space, "spPr");
    if set.is_none_or(|s| kid(s, "noFill").is_none())
        && let Some(back) = flat(set, palette)
    {
        board.block(0.0, 0.0, w, h, back);
    }
    let edge = size * 0.8;
    let (mut left, mut top, mut right, mut bottom) = (edge, edge, w - edge, h - edge);
    let silent = kid(chart, "autoTitleDeleted").is_some_and(on);
    let title = title_of(chart).or_else(|| (!silent && all.len() == 1 && kid(chart, "title").is_some() || !silent && all.len() == 1 && pie).then(|| all[0].name.clone()));
    if let Some(title) = title {
        let big = deep(kid(chart, "title").unwrap_or(chart), "defRPr").and_then(|r| number(r, "sz")).map_or(size * 1.4, |s| s / 75.0).clamp(size, h / 6.0);
        let mut style = Style { size: big, ..small.clone() };
        let wide = m.width(&style, &title);
        if wide > w - edge * 2.0 {
            style.size = (style.size * (w - edge * 2.0) / wide).max(size * 0.8);
        }
        board.say(w / 2.0, top + style.size, 0, &title, &style);
        top += style.size * 1.7;
    }
    // La leyenda: las series, o los trozos si es de sectores.
    if let Some(legend) = kid(chart, "legend") {
        let entries: Vec<(String, u32, bool)> = if pie {
            names.iter().enumerate().map(|(i, n)| (n.clone(), color_of(&all[0], i, palette, true), false)).collect()
        } else {
            all.iter().map(|s| (s.name.clone(), s.color, matches!(s.kind, Kind::Line | Kind::Dots))).collect()
        };
        let entries: Vec<_> = entries.into_iter().filter(|e| !e.0.is_empty()).take(40).map(|(n, c, l)| (board.cut(&n, w * 0.3), c, l)).collect();
        let (mark, gap) = (size * 0.75, size * 1.3);
        let place = kid(legend, "legendPos").and_then(|p| get(p, "val")).unwrap_or("r");
        let sign = |board: &mut Board, x: f32, y: f32, color: u32, line: bool| {
            if line { board.line(&[(x, y - size * 0.35), (x + mark, y - size * 0.35)], color, size * 0.18) } else { board.block(x, y - size * 0.72, mark, mark, color) }
        };
        let floats = kid(legend, "overlay").is_some_and(on);
        if matches!(place, "t" | "b") {
            let widths: Vec<f32> = entries.iter().map(|e| mark + size * 0.4 + m.width(&small, &e.0) + gap).collect();
            let mut rows: Vec<Vec<usize>> = vec![Vec::new()];
            let mut used = 0.0;
            for (i, width) in widths.iter().enumerate() {
                if used + width - gap > right - left && used > 0.0 {
                    rows.push(Vec::new());
                    used = 0.0;
                }
                rows.last_mut()?.push(i);
                used += width;
            }
            rows.truncate(4);
            let tall = rows.len() as f32 * size * 1.5;
            let mut y = if place == "t" { top + size } else { bottom - tall + size * 1.2 };
            for row in &rows {
                let mut x = (w - row.iter().map(|i| widths[*i]).sum::<f32>() + gap) / 2.0;
                for &i in row {
                    sign(&mut board, x, y, entries[i].1, entries[i].2);
                    board.say(x + mark + size * 0.4, y, -1, &entries[i].0, &small);
                    x += widths[i];
                }
                y += size * 1.5;
            }
            if !floats {
                if place == "t" { top += tall + size * 0.6 } else { bottom -= tall + size * 0.4 }
            }
        } else {
            let wide = entries.iter().map(|e| m.width(&small, &e.0)).fold(0.0, f32::max) + mark + size * 0.4;
            let fits = (((bottom - top) / (size * 1.5)) as usize).max(1);
            let shown = entries.len().min(fits);
            let x = if place == "l" { left } else { right - wide };
            let mut y = if place == "tr" { top + size } else { (top + bottom - shown as f32 * size * 1.5) / 2.0 + size * 1.1 };
            for entry in entries.iter().take(shown) {
                sign(&mut board, x, y, entry.1, entry.2);
                board.say(x + mark + size * 0.4, y, -1, &entry.0, &small);
                y += size * 1.5;
            }
            if !floats {
                if place == "l" { left += wide + size } else { right -= wide + size }
            }
        }
    }
    if right - left < 20.0 || bottom - top < 20.0 {
        return Some(board.items);
    }
    if pie {
        sectors(&mut board, &all, &names, palette, (left, top, right, bottom), hole, kid(plot, "doughnutChart").or(kid(plot, "pieChart")));
        return Some(board.items);
    }

    // El alcance de los valores en cada eje.
    let total = |i: usize, second: bool| all.iter().filter(|s| s.second == second && matches!(s.kind, Kind::Bar | Kind::Area)).filter_map(|s| s.values.get(i).copied().flatten()).map(f64::abs).sum::<f64>().max(1e-300);
    let reach = |second: bool| {
        let (mut low, mut high) = (f64::MAX, f64::MIN);
        let mut see = |v: f64| (low, high) = (low.min(v), high.max(v));
        for s in all.iter().filter(|s| s.second == second && !(stacked && matches!(s.kind, Kind::Bar | Kind::Area))) {
            s.values.iter().flatten().for_each(|v| see(*v));
        }
        if stacked {
            for i in 0..count {
                let (mut up, mut down) = (0.0, 0.0);
                for v in all.iter().filter(|s| s.second == second && matches!(s.kind, Kind::Bar | Kind::Area)).filter_map(|s| s.values.get(i).copied().flatten()) {
                    if v >= 0.0 { up += v } else { down += v }
                }
                see(up);
                see(down);
            }
        }
        if hundred { (if low < 0.0 { -1.0 } else { 0.0 }, 1.0) } else { (low, high) }
    };
    let axes: Vec<Node> = kids(plot, "valAx").collect();
    let by_id = |id: Option<&&str>| axes.iter().copied().find(|a| kid(*a, "axId").and_then(|n| get(n, "val")) == id.copied());
    let solid = all.iter().any(|s| matches!(s.kind, Kind::Bar | Kind::Area));
    // En los de puntos, el eje de abajo también es de valores.
    let (flat_axis, tall_axis) = if dots {
        let bottom = axes.iter().copied().find(|a| matches!(kid(*a, "axPos").and_then(|p| get(p, "val")), Some("b" | "t")));
        (bottom, axes.iter().copied().find(|a| Some(*a) != bottom))
    } else {
        (kid(plot, "catAx").or(kid(plot, "dateAx")), by_id(value_axes.first()).or(axes.first().copied()))
    };
    let long = if sideways { right - left } else { bottom - top };
    let marks = (long / size / if sideways { 6.0 } else { 3.2 }).clamp(2.0, 10.0) as f64;
    let (low, high) = reach(false);
    let mut value = axis(tall_axis, low, high, marks, solid);
    if hundred {
        (value.low, value.high, value.step) = (low, 1.0, if marks < 6.0 { 0.25 } else { 0.1 });
        value.format = "0%".into();
    }
    let second = all.iter().any(|s| s.second).then(|| { let (low, high) = reach(true); axis(by_id(value_axes.get(1)), low, high, marks, solid) });
    let ticks: Vec<(f64, String)> = value.ticks().into_iter().map(|v| (v, shown(v, &value.format, false))).collect();
    let widest = |ticks: &[(f64, String)]| ticks.iter().map(|t| m.width(&small, &t.1)).fold(0.0, f32::max);
    // Los títulos de los ejes.
    let below = if sideways { tall_axis } else { flat_axis };
    let beside = if sideways { flat_axis } else { tall_axis };
    if let Some(text) = below.and_then(title_of) {
        board.say((left + right) / 2.0, bottom - size * 0.2, 0, &text, &small);
        bottom -= size * 1.6;
    }
    if let Some(text) = beside.and_then(title_of) {
        let width = m.width(&small, &text);
        let area = Area { x: left + size * 0.6 - width / 2.0, y: (top + bottom) / 2.0 - size * 0.6, w: width, h: size * 1.2 };
        let inside = vec![Item::Text { x: area.x, y: area.y + size, style: small.clone(), text }];
        board.items.push(Item::Turned { area, angle: -90.0, flip: (false, false), items: inside });
        left += size * 1.6;
    }
    let flat_hidden = flat_axis.and_then(|a| kid(a, "delete")).is_some_and(on);
    if sideways {
        if !flat_hidden {
            let room = (right - left) * 0.35;
            names.iter_mut().for_each(|n| *n = board.cut(n, room));
            left += names.iter().map(|n| m.width(&small, n)).fold(0.0, f32::max) + size * 0.7;
        }
        bottom -= if value.hidden { 0.0 } else { size * 1.6 };
        right -= size * 0.8;
    } else {
        left += if value.hidden { 0.0 } else { widest(&ticks) + size * 0.7 };
        bottom -= if flat_hidden { 0.0 } else { size * 1.7 };
        if let Some(axis) = second.as_ref().filter(|a| !a.hidden) {
            right -= widest(&axis.ticks().into_iter().map(|v| (v, shown(v, &axis.format, false))).collect::<Vec<_>>()) + size * 0.7;
        }
        top += size * 0.4;
    }
    let (wide, tall) = (right - left, bottom - top);
    if wide < 10.0 || tall < 10.0 {
        return Some(board.items);
    }
    let grid = tall_axis.is_none_or(|a| kid(a, "majorGridlines").is_some());
    for (v, text) in &ticks {
        let part = value.part(*v);
        if sideways {
            let x = left + wide * part;
            if grid {
                board.block(x, top, 1.0, tall, FAINT);
            }
            if !value.hidden {
                board.say(x, bottom + size * 1.3, 0, text, &small);
            }
        } else {
            let y = bottom - tall * part;
            if grid {
                board.block(left, y, wide, 1.0, FAINT);
            }
            if !value.hidden {
                board.say(left - size * 0.5, y + size * 0.35, 1, text, &small);
            }
        }
    }
    if let Some(axis) = second.as_ref().filter(|a| !a.hidden) {
        for v in axis.ticks() {
            let y = bottom - tall * axis.part(v);
            board.say(right + size * 0.5, y + size * 0.35, -1, &shown(v, &axis.format, false), &small);
        }
    }
    let zero = |axis: &Axis| axis.part(0f64.clamp(axis.low, axis.high));
    if dots {
        let xs: Vec<f64> = all.iter().flat_map(|s| s.across.iter().flatten().copied()).collect();
        let (low, high) = if xs.is_empty() { (1.0, count as f64) } else { (xs.iter().copied().fold(f64::MAX, f64::min), xs.iter().copied().fold(f64::MIN, f64::max)) };
        let flat = axis(flat_axis, low, high, (wide / size / 5.0).clamp(2.0, 10.0) as f64, false);
        for v in flat.ticks() {
            let x = left + wide * flat.part(v);
            if flat_axis.is_some_and(|a| kid(a, "majorGridlines").is_some()) {
                board.block(x, top, 1.0, tall, FAINT);
            }
            if !flat.hidden {
                board.say(x, bottom + size * 1.3, 0, &shown(v, &flat.format, false), &small);
            }
        }
        for s in &all {
            let points: Vec<(f32, f32)> = s.values.iter().enumerate()
                .filter_map(|(i, v)| Some((left + wide * flat.part(if s.across.is_empty() { i as f64 + 1.0 } else { s.across.get(i).copied().flatten()? }), bottom - tall * value.part((*v)?)))).collect();
            if s.line && points.len() > 1 {
                board.line(&points, s.color, size * 0.17);
            }
            if s.marks || !s.line {
                points.iter().for_each(|(x, y)| board.dot(*x, *y, size * 0.55, s.color));
            }
        }
        board.block(left, bottom, wide, 1.0, rgb(0xBFBFBF));
        return Some(board.items);
    }

    // Cada rótulo, en el centro de su hueco. Si no caben todos, se saltan.
    let backwards = flat_axis.and_then(|a| walk(a, &["scaling", "orientation"])).and_then(|o| get(o, "val")) == Some("maxMin");
    let slot = if sideways { tall } else { wide } / count as f32;
    let lone = !solid && all.iter().all(|s| s.kind == Kind::Line) && flat_axis.is_some() && tall_axis.and_then(|a| kid(a, "crossBetween")).and_then(|c| get(c, "val")) == Some("midCat")
        || all.iter().all(|s| s.kind == Kind::Area);
    let centre = |i: usize| {
        if lone && count > 1 {
            return left + wide * i as f32 / (count - 1) as f32;
        }
        let at = if sideways != backwards { count - 1 - i } else { i };
        (if sideways { top } else { left }) + slot * (at as f32 + 0.5)
    };
    if !flat_hidden {
        let need = if sideways { size * 1.4 } else { names.iter().map(|n| m.width(&small, n)).fold(0.0, f32::max).min(wide / 3.0).min(size * 9.0) + size * 0.6 };
        // Con pocos, se recortan; con muchos, se saltan.
        let every = if !sideways && count <= 12 { 1 } else { (need / slot).ceil().max(1.0) as usize };
        for (i, name) in names.iter().enumerate().take(count).step_by(every) {
            if sideways {
                board.say(left - size * 0.5, centre(i) + size * 0.35, 1, name, &small);
            } else {
                let name = board.cut(name, (slot * every as f32 - size * 0.3).max(size));
                board.say(centre(i), bottom + size * 1.35, 0, &name, &small);
            }
        }
    }
    let axis_of = |s: &Series| if s.second { second.as_ref().unwrap_or(&value) } else { &value };
    let mut up = vec![[0f64; 2]; count];
    let mut down = up.clone();
    let mut labels: Vec<(f32, f32, i8, String, Style)> = Vec::new();
    let bars: Vec<usize> = (0..all.len()).filter(|i| all[*i].kind == Kind::Bar).collect();
    let format = |s: &Series, v: f64, i: usize| if s.percent { shown(v / total(i, s.second), "0%", false) } else { shown(v, if hundred { "General" } else { &axis_of(s).format }, false) };
    // Primero las áreas, luego las barras y encima las líneas.
    for s in all.iter().filter(|s| s.kind == Kind::Area) {
        let axis = axis_of(s);
        let (mut over, mut under) = (Vec::new(), Vec::new());
        for i in 0..count {
            let v = s.values.get(i).copied().flatten().unwrap_or(0.0) / if hundred { total(i, s.second) } else { 1.0 };
            let from = if stacked { up[i][s.second as usize] } else { 0.0 };
            if stacked {
                up[i][s.second as usize] = from + v;
            }
            over.push((centre(i), bottom - tall * axis.part(from + v)));
            under.push((centre(i), bottom - tall * axis.part(from)));
        }
        let points: Vec<(f32, f32)> = over.into_iter().chain(under.into_iter().rev()).collect();
        let mut draws: Vec<Draw> = points.iter().enumerate().map(|(i, (x, y))| if i == 0 { Draw::Move(*x, *y) } else { Draw::Line(*x, *y) }).collect();
        draws.push(Draw::Close);
        board.items.push(Item::Path { area: around(&points), draws, fill: Some(Paint::Solid(s.color, if stacked { 1.0 } else { 0.75 })), line: None });
    }
    let lanes = if stacked { 1.0 } else { bars.len().max(1) as f32 };
    let thick = slot / (lanes - (lanes - 1.0) * overlap + gap);
    for (lane, s) in bars.iter().map(|i| &all[*i]).enumerate() {
        let axis = axis_of(s);
        for i in 0..count {
            let Some(own) = s.values.get(i).copied().flatten() else { continue };
            let v = own / if hundred { total(i, s.second) } else { 1.0 };
            let pile = if v < 0.0 { &mut down[i][s.second as usize] } else { &mut up[i][s.second as usize] };
            let from = if stacked { *pile } else { 0.0 };
            if stacked {
                *pile += v;
            }
            let (a, b) = if stacked && from != 0.0 { (axis.part(from), axis.part(from + v)) } else { (zero(axis), axis.part(from + v)) };
            let whole = thick * (lanes - (lanes - 1.0) * overlap);
            let shift = if stacked { 0.0 } else { let at = if sideways != backwards { lanes - 1.0 - lane as f32 } else { lane as f32 }; at * thick * (1.0 - overlap) };
            let start = centre(i) - whole / 2.0 + shift;
            let color = color_of(s, i, palette, false);
            let inside = Style { color: contrast(color), ..small.clone() };
            if sideways {
                let (x0, x1) = (left + wide * a.min(b), left + wide * a.max(b));
                board.block(x0, start, x1 - x0, thick, color);
                if s.labels {
                    let y = start + thick / 2.0 + size * 0.35;
                    labels.push(if stacked { ((x0 + x1) / 2.0, y, 0, format(s, own, i), inside) } else if b >= a { (x1 + size * 0.35, y, -1, format(s, own, i), small.clone()) } else { (x0 - size * 0.35, y, 1, format(s, own, i), small.clone()) });
                }
            } else {
                let (y0, y1) = (bottom - tall * a.max(b), bottom - tall * a.min(b));
                board.block(start, y0, thick, y1 - y0, color);
                if s.labels {
                    let x = start + thick / 2.0;
                    labels.push(if stacked { (x, (y0 + y1) / 2.0 + size * 0.35, 0, format(s, own, i), inside) } else if b >= a { (x, y0 - size * 0.35, 0, format(s, own, i), small.clone()) } else { (x, y1 + size * 1.1, 0, format(s, own, i), small.clone()) });
                }
            }
        }
    }
    let base = zero(&value);
    if sideways { board.block(left + wide * base, top, 1.0, tall, rgb(0xBFBFBF)) } else { board.block(left, bottom - tall * base, wide, 1.0, rgb(0xBFBFBF)) }
    for s in all.iter().filter(|s| s.kind == Kind::Line) {
        let axis = axis_of(s);
        let mut run: Vec<(f32, f32)> = Vec::new();
        let mut dots = Vec::new();
        for i in 0..=count {
            match s.values.get(i).copied().flatten() {
                Some(v) => {
                    let at = (centre(i), bottom - tall * axis.part(v));
                    run.push(at);
                    dots.push(at);
                    if s.labels {
                        labels.push((at.0, at.1 - size * 0.6, 0, format(s, v, i), small.clone()));
                    }
                }
                // Un hueco en los datos corta la línea.
                None => {
                    if s.line && run.len() > 1 {
                        board.line(&run, s.color, size * 0.19);
                    }
                    run.clear();
                }
            }
        }
        if s.marks || dots.len() == 1 {
            dots.into_iter().for_each(|(x, y)| board.dot(x, y, size * 0.5, s.color));
        }
    }
    if labels.len() <= 300 {
        for (x, y, side, text, style) in labels {
            board.say(x, y, side, &text, &style);
        }
    }
    Some(board.items)
}

fn color_of(s: &Series, at: usize, palette: &Palette, each: bool) -> u32 {
    s.own.iter().find(|o| o.0 == at).map_or_else(|| if each { usual(palette, at) } else { s.color }, |o| o.1)
}

/// Blanco o casi negro, según lo que se lea mejor encima.
fn contrast(back: u32) -> u32 {
    let light = (back & 0xFF) * 299 + (back >> 8 & 0xFF) * 587 + (back >> 16 & 0xFF) * 114;
    if light > 150_000 { rgb(0x262626) } else { 0xFF_FFFF }
}

fn sectors(board: &mut Board, all: &[Series], names: &[String], palette: &Palette, (left, top, right, bottom): (f32, f32, f32, f32), hole: f32, group: Option<Node>) {
    let size = board.small.size;
    let (x, y) = ((left + right) / 2.0, (top + bottom) / 2.0);
    let radius = ((right - left).min(bottom - top) / 2.0 - size * 0.3).max(5.0);
    let start = group.and_then(|g| kid(g, "firstSliceAng")).and_then(|a| number(a, "val")).unwrap_or(0.0).to_radians();
    // Una rosquilla puede tener varios anillos; una tarta, solo uno.
    let rings: Vec<&Series> = if hole > 0.0 { all.iter().take(6).collect() } else { all.iter().take(1).collect() };
    let thick = radius * (1.0 - hole) / rings.len() as f32;
    for (ring, s) in rings.iter().enumerate() {
        let inner = if hole > 0.0 { radius * hole + thick * ring as f32 } else { 0.0 };
        let outer = inner + thick;
        let sum: f64 = s.values.iter().flatten().map(|v| v.abs()).sum();
        if sum <= 0.0 {
            continue;
        }
        let mut angle = start;
        for (i, v) in s.values.iter().enumerate() {
            let part = v.map_or(0.0, |v| v.abs() / sum) as f32;
            if part <= 0.0 {
                continue;
            }
            let color = color_of(s, i, palette, true);
            let to = angle + part * std::f32::consts::TAU;
            let area = Area { x: x - outer, y: y - outer, w: outer * 2.0, h: outer * 2.0 };
            // Un círculo entero no es un trozo: sin raya desde el centro.
            if part > 0.9999 && inner == 0.0 {
                board.items.push(Item::Shape { area, shape: Shape::Oval, fill: Some(color), line: None });
            } else {
                board.items.push(Item::Path { area, draws: slice(x, y, outer, inner, angle, to), fill: Some(Paint::Solid(color, 1.0)), line: Some((Paint::Solid(0xFF_FFFF, 1.0), size * 0.11, false)) });
            }
            if s.labels && part > 0.03 {
                let middle = (angle + to) / 2.0;
                let far = if inner > 0.0 { (inner + outer) / 2.0 } else { outer * 0.68 };
                let text = if s.percent { shown(part as f64, "0%", false) } else { shown(v.unwrap_or(0.0), "General", false) };
                let style = Style { color: contrast(color), ..board.small.clone() };
                board.say(x + far * middle.sin(), y - far * middle.cos() + size * 0.35, 0, &text, &style);
            }
            angle = to;
        }
    }
    let _ = names;
}

/// Un gráfico con su sitio en la página, o su marco vacío con la explicación.
pub fn placed(text: Option<&str>, palette: &Palette, m: &Measure, area: Area) -> Vec<Item> {
    placed_with(text, palette, m, area, &|_| Vec::new())
}

pub fn placed_with(text: Option<&str>, palette: &Palette, m: &Measure, area: Area, find: Find) -> Vec<Item> {
    let Some(mut items) = text.and_then(|t| draw(t, palette, m, (area.w, area.h), find)) else {
        let style = Style { color: rgb(0x808080), ..Style::new("Segoe UI", 16.0) };
        let text = t!("Gráfico: se ve al abrirlo", "Chart: open the file to see it").to_owned();
        let x = area.x + (area.w - m.width(&style, &text)) / 2.0;
        return vec![
            Item::Shape { area, shape: Shape::Box, fill: None, line: Some((rgb(0xC0C0C0), 1.0)) },
            Item::Text { x, y: area.y + area.h / 2.0, style, text },
        ];
    };
    items.iter_mut().for_each(|i| i.shift(area.x, area.y));
    items
}

/// Dónde guarda una hoja de cálculo cada gráfico o imagen: columna, fila y lo que se mete en ellas.
pub fn corner(node: Option<Node>) -> Option<(usize, f32, usize, f32)> {
    let read = |name| kid(node?, name)?.text()?.trim().parse::<f32>().ok().filter(|n| n.is_finite() && *n >= 0.0);
    Some((read("col")? as usize, emu(read("colOff").unwrap_or(0.0)), read("row")? as usize, emu(read("rowOff").unwrap_or(0.0))))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chart(kind: &str, inside: &str) -> String {
        format!(
            "<c:chartSpace xmlns:c='c' xmlns:a='a'><c:chart><c:plotArea><c:{kind}>{inside}<c:ser><c:idx val='0'/><c:tx><c:strRef><c:strCache><c:pt idx='0'><c:v>Ventas</c:v></c:pt></c:strCache></c:strRef></c:tx>\
             <c:dLbls><c:showVal val='1'/></c:dLbls>\
             <c:cat><c:strRef><c:strCache><c:ptCount val='3'/><c:pt idx='0'><c:v>Ene</c:v></c:pt><c:pt idx='2'><c:v>Mar</c:v></c:pt></c:strCache></c:strRef></c:cat>\
             <c:val><c:numRef><c:numCache><c:ptCount val='3'/><c:pt idx='0'><c:v>10</c:v></c:pt><c:pt idx='1'><c:v>20</c:v></c:pt><c:pt idx='2'><c:v>30</c:v></c:pt></c:numCache></c:numRef></c:val></c:ser>\
             </c:{kind}></c:plotArea><c:legend><c:legendPos val='b'/></c:legend></c:chart></c:chartSpace>"
        )
    }

    fn texts(items: &[Item]) -> Vec<String> {
        items.iter().filter_map(|i| if let Item::Text { text, .. } = i { Some(text.clone()) } else { None }).collect()
    }

    #[test]
    fn bars_are_as_tall_as_their_values() {
        let items = draw(&chart("barChart", "<c:barDir val='col'/>"), &Palette::default(), &Measure::new(), (480.0, 290.0), &|_| Vec::new()).unwrap();
        let color = usual(&Palette::default(), 0);
        let bars: Vec<f32> = items.iter().filter_map(|i| match i { Item::Shape { area, fill: Some(c), .. } if *c == color && area.h > 12.0 => Some(area.h), _ => None }).collect();
        assert_eq!(bars.len(), 3);
        assert!((bars[1] / bars[0] - 2.0).abs() < 0.01 && (bars[2] / bars[0] - 3.0).abs() < 0.01);
        let texts = texts(&items);
        for wanted in ["Ene", "Mar", "Ventas", "0", "20"] {
            assert!(texts.iter().any(|t| t == wanted), "{wanted}: {texts:?}");
        }
    }

    #[test]
    fn a_pie_closes_its_circle() {
        let items = draw(&chart("pieChart", ""), &Palette::default(), &Measure::new(), (300.0, 300.0), &|_| Vec::new()).unwrap();
        assert_eq!(items.iter().filter(|i| matches!(i, Item::Path { .. })).count(), 3);
        let ring = slice(0.0, 0.0, 10.0, 5.0, 0.0, 3.0);
        assert!(matches!(ring[0], Draw::Move(..)) && matches!(ring.last(), Some(Draw::Close)));
        assert_eq!(ring.iter().filter(|d| matches!(d, Draw::Line(..))).count(), 1);
    }

    #[test]
    fn steps_are_round_numbers() {
        assert_eq!(round_step(30.0, 6.0), 5.0);
        assert_eq!(round_step(0.9, 5.0), 0.2);
        let axis = axis(None, 0.0, 30.0, 6.0, true);
        assert!(axis.high > 30.0 && axis.low == 0.0 && axis.ticks().len() < 12);
        // Datos imposibles no se atascan.
        assert!(super::axis(None, 0.0, 0.0, 5.0, true).ticks().len() > 1);
        assert!(super::axis(None, -1e300, 1e300, 5.0, true).ticks().len() < 62);
    }

    #[test]
    fn unknown_charts_are_left_alone() {
        assert!(draw(&chart("surfaceChart", ""), &Palette::default(), &Measure::new(), (300.0, 300.0), &|_| Vec::new()).is_none());
        assert_eq!(placed(None, &Palette::default(), &Measure::new(), Area { x: 0.0, y: 0.0, w: 100.0, h: 50.0 }).len(), 2);
    }
}
