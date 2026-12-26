//! Las formas de Office que no son un recuadro: flechas, rombos, estrellas, bocadillos y las dibujadas a mano.

use std::collections::HashMap;

use roxmltree::Node;

use super::{get, kid, kids, number};
use crate::document::{Area, Draw};

/// Cuánto hay que separar los puntos de control para que una curva sea un cuarto de círculo.
const ROUND: f32 = 0.5523;

fn many(points: &[(f32, f32)]) -> Vec<Draw> {
    let mut out: Vec<Draw> = points.iter().enumerate().map(|(i, (x, y))| if i == 0 { Draw::Move(*x, *y) } else { Draw::Line(*x, *y) }).collect();
    out.push(Draw::Close);
    out
}

pub fn oval(x: f32, y: f32, rx: f32, ry: f32) -> Vec<Draw> {
    let mut out = vec![Draw::Move(x + rx, y)];
    arc(&mut out, (x, y), (rx, ry), 0.0, 360.0);
    out.push(Draw::Close);
    out
}

/// Sigue la elipse desde `from`, `sweep` grados. En el sentido de las agujas del reloj, porque la `y` baja.
fn arc(out: &mut Vec<Draw>, (x, y): (f32, f32), (rx, ry): (f32, f32), from: f32, sweep: f32) {
    let steps = (sweep.abs() / 90.0).ceil().clamp(1.0, 16.0);
    let part = (sweep / steps).to_radians();
    let k = 4.0 / 3.0 * (part / 4.0).tan();
    for i in 0..steps as usize {
        let (a, b) = (from.to_radians() + part * i as f32, from.to_radians() + part * (i + 1) as f32);
        let (x0, y0, x1, y1) = (x + rx * a.cos(), y + ry * a.sin(), x + rx * b.cos(), y + ry * b.sin());
        out.push(Draw::Curve([x0 - k * rx * a.sin(), y0 + k * ry * a.cos(), x1 + k * rx * b.sin(), y1 - k * ry * b.cos(), x1, y1]));
    }
}

/// Los ajustes de una forma: cuánto se redondea, dónde empieza la punta… En cienmilésimas.
pub fn adjusts(node: Option<Node>) -> HashMap<String, f32> {
    let list = node.and_then(|n| kid(n, "avLst"));
    list.map(|l| kids(l, "gd").filter_map(|g| Some((get(g, "name")?.to_owned(), get(g, "fmla")?.strip_prefix("val ")?.trim().parse().ok()?))).collect()).unwrap_or_default()
}

/// `None` si no se conoce: se dibuja como un recuadro.
pub fn preset(kind: &str, adjusts: &HashMap<String, f32>, a: &Area) -> Option<Vec<Draw>> {
    let (x, y, w, h) = (a.x, a.y, a.w, a.h);
    let short = w.min(h);
    let adj = |name: &str, or: f32| adjusts.get(name).copied().unwrap_or(or) / 100_000.0;
    let at = |px: f32, py: f32| (x + w * px, y + h * py);
    let part = |v: f32, side: f32| if side > 0.0 { v / side } else { 0.0 };
    Some(match kind {
        "triangle" | "flowChartExtract" => many(&[at(0.0, 1.0), at(adj("adj", 50_000.0), 0.0), at(1.0, 1.0)]),
        "flowChartMerge" => many(&[at(0.0, 0.0), at(1.0, 0.0), at(0.5, 1.0)]),
        "rtTriangle" => many(&[at(0.0, 0.0), at(1.0, 1.0), at(0.0, 1.0)]),
        "diamond" | "flowChartDecision" => many(&[at(0.5, 0.0), at(1.0, 0.5), at(0.5, 1.0), at(0.0, 0.5)]),
        "parallelogram" | "flowChartInputOutput" => {
            let s = if kind == "parallelogram" { part(short * adj("adj", 25_000.0), w).min(1.0) } else { 0.2 };
            many(&[at(0.0, 1.0), at(s, 0.0), at(1.0, 0.0), at(1.0 - s, 1.0)])
        }
        "trapezoid" => {
            let s = part(short * adj("adj", 25_000.0), w).min(0.5);
            many(&[at(0.0, 1.0), at(s, 0.0), at(1.0 - s, 0.0), at(1.0, 1.0)])
        }
        "flowChartManualOperation" => many(&[at(0.0, 0.0), at(1.0, 0.0), at(0.8, 1.0), at(0.2, 1.0)]),
        "flowChartManualInput" => many(&[at(0.0, 0.2), at(1.0, 0.0), at(1.0, 1.0), at(0.0, 1.0)]),
        "hexagon" | "flowChartPreparation" => {
            let s = if kind == "hexagon" { part(short * adj("adj", 25_000.0), w).min(0.5) } else { 0.2 };
            many(&[at(0.0, 0.5), at(s, 0.0), at(1.0 - s, 0.0), at(1.0, 0.5), at(1.0 - s, 1.0), at(s, 1.0)])
        }
        "octagon" | "snip2DiagRect" | "plaque" => {
            let s = short * adj("adj", 29_289.0).min(0.5);
            let (i, j) = (part(s, w), part(s, h));
            many(&[at(0.0, j), at(i, 0.0), at(1.0 - i, 0.0), at(1.0, j), at(1.0, 1.0 - j), at(1.0 - i, 1.0), at(i, 1.0), at(0.0, 1.0 - j)])
        }
        "snip1Rect" | "foldedCorner" => {
            let s = short * adj("adj", 16_667.0).min(0.5);
            let (i, j) = (part(s, w), part(s, h));
            if kind == "snip1Rect" {
                many(&[at(0.0, 0.0), at(1.0 - i, 0.0), at(1.0, j), at(1.0, 1.0), at(0.0, 1.0)])
            } else {
                many(&[at(0.0, 0.0), at(1.0, 0.0), at(1.0, 1.0 - j), at(1.0 - i, 1.0), at(0.0, 1.0)])
            }
        }
        "snip2SameRect" => {
            let s = short * adj("adj1", 16_667.0).min(0.5);
            let (i, j) = (part(s, w), part(s, h));
            many(&[at(0.0, j), at(i, 0.0), at(1.0 - i, 0.0), at(1.0, j), at(1.0, 1.0), at(0.0, 1.0)])
        }
        "round1Rect" | "round2SameRect" | "round2DiagRect" => {
            let r = short * adj(if kind == "round1Rect" { "adj" } else { "adj1" }, 16_667.0).min(0.5);
            let corners = match kind { "round1Rect" => [0.0, r, 0.0, 0.0], "round2SameRect" => [r, r, 0.0, 0.0], _ => [r, 0.0, r, 0.0] };
            let (l, t, b, k) = (x, y, y + h, 1.0 - ROUND);
            let e = x + w;
            let [p, q, s, u] = corners;
            vec![
                Draw::Move(l + p, t), Draw::Line(e - q, t), Draw::Curve([e - q * k, t, e, t + q * k, e, t + q]), Draw::Line(e, b - s), Draw::Curve([e, b - s * k, e - s * k, b, e - s, b]),
                Draw::Line(l + u, b), Draw::Curve([l + u * k, b, l, b - u * k, l, b - u]), Draw::Line(l, t + p), Draw::Curve([l, t + p * k, l + p * k, t, l + p, t]), Draw::Close,
            ]
        }
        "homePlate" => {
            let s = part(short * adj("adj", 50_000.0), w).min(1.0);
            many(&[at(0.0, 0.0), at(1.0 - s, 0.0), at(1.0, 0.5), at(1.0 - s, 1.0), at(0.0, 1.0)])
        }
        "flowChartOffpageConnector" => many(&[at(0.0, 0.0), at(1.0, 0.0), at(1.0, 0.8), at(0.5, 1.0), at(0.0, 0.8)]),
        "chevron" => {
            let s = part(short * adj("adj", 50_000.0), w).min(1.0);
            many(&[at(0.0, 0.0), at(1.0 - s, 0.0), at(1.0, 0.5), at(1.0 - s, 1.0), at(0.0, 1.0), at(s, 0.5)])
        }
        "pentagon" => many(&[at(0.5, 0.0), at(1.0, 0.382), at(0.809, 1.0), at(0.191, 1.0), at(0.0, 0.382)]),
        "rightArrow" | "leftArrow" | "notchedRightArrow" | "leftRightArrow" => {
            let (body, tip) = (0.5 - adj("adj1", 50_000.0).clamp(0.0, 1.0) / 2.0, part(short * adj("adj2", 50_000.0), w));
            if kind == "leftRightArrow" {
                let tip = tip.min(0.5);
                many(&[
                    at(0.0, 0.5), at(tip, 0.0), at(tip, body), at(1.0 - tip, body), at(1.0 - tip, 0.0), at(1.0, 0.5), at(1.0 - tip, 1.0), at(1.0 - tip, 1.0 - body), at(tip, 1.0 - body), at(tip, 1.0),
                ])
            } else {
                let tip = 1.0 - tip.min(1.0);
                let mut points = vec![(0.0, body), (tip, body), (tip, 0.0), (1.0, 0.5), (tip, 1.0), (tip, 1.0 - body), (0.0, 1.0 - body)];
                if kind == "notchedRightArrow" {
                    points.push(((1.0 - tip) * (1.0 - body * 2.0), 0.5));
                }
                many(&points.into_iter().map(|(px, py)| at(if kind == "leftArrow" { 1.0 - px } else { px }, py)).collect::<Vec<_>>())
            }
        }
        "downArrow" | "upArrow" | "upDownArrow" => {
            let (body, tip) = (0.5 - adj("adj1", 50_000.0).clamp(0.0, 1.0) / 2.0, part(short * adj("adj2", 50_000.0), h));
            if kind == "upDownArrow" {
                let tip = tip.min(0.5);
                many(&[
                    at(0.5, 0.0), at(1.0, tip), at(1.0 - body, tip), at(1.0 - body, 1.0 - tip), at(1.0, 1.0 - tip), at(0.5, 1.0), at(0.0, 1.0 - tip), at(body, 1.0 - tip), at(body, tip), at(0.0, tip),
                ])
            } else {
                let tip = 1.0 - tip.min(1.0);
                let points = [(body, 0.0), (1.0 - body, 0.0), (1.0 - body, tip), (1.0, tip), (0.5, 1.0), (0.0, tip), (body, tip)];
                many(&points.map(|(px, py)| at(px, if kind == "upArrow" { 1.0 - py } else { py })))
            }
        }
        "plus" | "mathPlus" => {
            let s = if kind == "plus" { short * adj("adj", 25_000.0).min(0.5) } else { short * 0.38 };
            let (i, j) = (part(s, w), part(s, h));
            many(&[
                at(i, 0.0), at(1.0 - i, 0.0), at(1.0 - i, j), at(1.0, j), at(1.0, 1.0 - j), at(1.0 - i, 1.0 - j), at(1.0 - i, 1.0), at(i, 1.0), at(i, 1.0 - j), at(0.0, 1.0 - j), at(0.0, j), at(i, j),
            ])
        }
        "star4" | "star5" | "star6" | "star8" | "star10" | "star12" | "star16" | "star24" | "star32" => {
            let tips: usize = kind[4..].parse().ok()?;
            let inner = match tips { 4 => adj("adj", 12_500.0) * 2.0, 5 => 0.382, 6 => 0.577, _ => adj("adj", 37_500.0) * 2.0 };
            many(&(0..tips * 2).map(|i| {
                let (angle, r) = (std::f32::consts::PI * i as f32 / tips as f32, if i % 2 == 0 { 0.5 } else { inner / 2.0 });
                at(0.5 + r * angle.sin(), 0.5 - r * angle.cos())
            }).collect::<Vec<_>>())
        }
        "donut" => {
            let hole = short * adj("adj", 25_000.0).min(0.5);
            let mut out = oval(x + w / 2.0, y + h / 2.0, w / 2.0, h / 2.0);
            out.extend(oval(x + w / 2.0, y + h / 2.0, w / 2.0 - hole, h / 2.0 - hole));
            out
        }
        "frame" => {
            let s = short * adj("adj1", 12_500.0).min(0.5);
            let mut out = many(&[at(0.0, 0.0), at(1.0, 0.0), at(1.0, 1.0), at(0.0, 1.0)]);
            let (i, j) = (part(s, w), part(s, h));
            out.extend(many(&[at(i, j), at(1.0 - i, j), at(1.0 - i, 1.0 - j), at(i, 1.0 - j)]));
            out
        }
        "pie" | "chord" | "arc" => {
            // Los ángulos, en sesentamilésimas de grado.
            let angle = |name: &str, or: f32| adjusts.get(name).copied().unwrap_or(or) / 60_000.0;
            let (from, to) = match kind { "pie" => (angle("adj1", 0.0), angle("adj2", 16_200_000.0)), "chord" => (angle("adj1", 2_700_000.0), angle("adj2", 16_200_000.0)), _ => (angle("adj1", 16_200_000.0), angle("adj2", 0.0)) };
            let (middle, radius) = ((x + w / 2.0, y + h / 2.0), (w / 2.0, h / 2.0));
            let mut out = vec![Draw::Move(middle.0 + radius.0 * from.to_radians().cos(), middle.1 + radius.1 * from.to_radians().sin())];
            arc(&mut out, middle, radius, from, (to - from).rem_euclid(360.0));
            match kind {
                "pie" => out.extend([Draw::Line(middle.0, middle.1), Draw::Close]),
                "chord" => out.push(Draw::Close),
                _ => {}
            }
            out
        }
        "can" | "flowChartMagneticDisk" => {
            let cap = if kind == "can" { short * adj("adj", 25_000.0) / 2.0 } else { h / 6.0 }.min(h / 2.0);
            let mut out = vec![Draw::Move(x, y + cap)];
            arc(&mut out, (x + w / 2.0, y + cap), (w / 2.0, cap), 180.0, 180.0);
            out.push(Draw::Line(x + w, y + h - cap));
            arc(&mut out, (x + w / 2.0, y + h - cap), (w / 2.0, cap), 0.0, 180.0);
            out.push(Draw::Close);
            out.push(Draw::Move(x + w, y + cap));
            arc(&mut out, (x + w / 2.0, y + cap), (w / 2.0, cap), 0.0, 180.0);
            out
        }
        "wedgeRectCallout" | "wedgeRoundRectCallout" | "wedgeEllipseCallout" => {
            let tip = at(0.5 + adj("adj1", -20_833.0), 0.5 + adj("adj2", 62_500.0));
            let (dx, dy) = ((tip.0 - x - w / 2.0) / w.max(1.0), (tip.1 - y - h / 2.0) / h.max(1.0));
            let mut points = vec![at(0.0, 0.0), at(1.0, 0.0), at(1.0, 1.0), at(0.0, 1.0)];
            // La punta sale del lado al que apunta, por la mitad más cercana.
            let (side, near) = if dx.abs() > dy.abs() { (if dx > 0.0 { 1 } else { 3 }, dy) } else { (if dy > 0.0 { 2 } else { 0 }, dx) };
            let (a, b) = if near < 0.0 { (0.167, 0.417) } else { (0.583, 0.833) };
            let root = match side { 0 => [at(a, 0.0), at(b, 0.0)], 1 => [at(1.0, a), at(1.0, b)], 2 => [at(b, 1.0), at(a, 1.0)], _ => [at(0.0, b), at(0.0, a)] };
            if dx.abs() > 0.5 || dy.abs() > 0.5 {
                points.splice(side + 1..side + 1, [root[0], tip, root[1]]);
            }
            many(&points)
        }
        "flowChartDocument" => {
            let (b, e) = (y + h, x + w);
            vec![
                Draw::Move(x, y), Draw::Line(e, y), Draw::Line(e, b - h * 0.17), Draw::Curve([x + w * 0.5, b - h * 0.17, x + w * 0.5, b + h * 0.06, x, b - h * 0.06]), Draw::Close,
            ]
        }
        "flowChartDelay" => {
            let mut out = vec![Draw::Move(x, y), Draw::Line(x + w / 2.0, y)];
            arc(&mut out, (x + w / 2.0, y + h / 2.0), (w / 2.0, h / 2.0), 270.0, 180.0);
            out.extend([Draw::Line(x, y + h), Draw::Close]);
            out
        }
        "heart" => {
            let c = |a: (f32, f32), b: (f32, f32), c: (f32, f32)| Draw::Curve([a.0, a.1, b.0, b.1, c.0, c.1]);
            let start = at(0.5, 0.25);
            vec![Draw::Move(start.0, start.1), c(at(0.71, -0.33), at(1.52, 0.25), at(0.5, 1.0)), c(at(-0.52, 0.25), at(0.29, -0.33), start), Draw::Close]
        }
        "bentConnector2" => vec![Draw::Move(x, y), Draw::Line(x + w, y), Draw::Line(x + w, y + h)],
        "bentConnector3" | "curvedConnector3" => {
            let m = x + w * adj("adj1", 50_000.0);
            if kind == "bentConnector3" {
                vec![Draw::Move(x, y), Draw::Line(m, y), Draw::Line(m, y + h), Draw::Line(x + w, y + h)]
            } else {
                let half = y + h / 2.0;
                vec![Draw::Move(x, y), Draw::Curve([(x + m) / 2.0, y, m, y + h / 4.0, m, half]), Draw::Curve([m, y + h * 0.75, (m + x + w) / 2.0, y + h, x + w, y + h])]
            }
        }
        "leftBracket" | "rightBracket" => {
            let (from, to) = if kind == "leftBracket" { (x + w, x) } else { (x, x + w) };
            let r = (short * adj("adj", 8_333.0)).min(h / 2.0);
            vec![Draw::Move(from, y), Draw::Curve([(from + to) / 2.0, y, to, y + r / 2.0, to, y + r]), Draw::Line(to, y + h - r), Draw::Curve([to, y + h - r / 2.0, (from + to) / 2.0, y + h, from, y + h])]
        }
        "leftBrace" | "rightBrace" => {
            let (from, to) = if kind == "leftBrace" { (x + w, x) } else { (x, x + w) };
            let (m, r, c) = ((from + to) / 2.0, (short * adj("adj1", 8_333.0)).min(h / 4.0), y + h * adj("adj2", 50_000.0));
            vec![
                Draw::Move(from, y), Draw::Curve([m, y, m, y, m, y + r]), Draw::Line(m, c - r), Draw::Curve([m, c, m, c, to, c]), Draw::Curve([m, c, m, c, m, c + r]), Draw::Line(m, y + h - r),
                Draw::Curve([m, y + h, m, y + h, from, y + h]),
            ]
        }
        _ => return None,
    })
}

/// Una forma dibujada punto a punto. Las que se calculan con fórmulas no se saben leer.
pub fn custom(node: Node, a: &Area) -> Option<Vec<Draw>> {
    let mut out = Vec::new();
    for path in kids(kid(node, "pathLst")?, "path").take(200) {
        let side = |name| number(path, name).filter(|v| *v > 0.0);
        let (sx, sy) = (side("w").map_or(1.0 / 9525.0, |w| a.w / w), side("h").map_or(1.0 / 9525.0, |h| a.h / h));
        let point = |node: Node| Some((a.x + number(node, "x")? * sx, a.y + number(node, "y")? * sy));
        let mut last = (a.x, a.y);
        for step in path.children().filter(Node::is_element) {
            if out.len() > 50_000 {
                return None;
            }
            let points: Option<Vec<(f32, f32)>> = kids(step, "pt").map(point).collect();
            let points = points?;
            match (step.tag_name().name(), points.as_slice()) {
                ("moveTo", [p]) => out.push(Draw::Move(p.0, p.1)),
                ("lnTo", [p]) => out.push(Draw::Line(p.0, p.1)),
                ("cubicBezTo", [p, q, r]) => out.push(Draw::Curve([p.0, p.1, q.0, q.1, r.0, r.1])),
                ("quadBezTo", [p, q]) => {
                    let near = |from: (f32, f32)| (from.0 + (p.0 - from.0) * 2.0 / 3.0, from.1 + (p.1 - from.1) * 2.0 / 3.0);
                    let (b, c) = (near(last), near(*q));
                    out.push(Draw::Curve([b.0, b.1, c.0, c.1, q.0, q.1]));
                }
                ("arcTo", []) => {
                    let (rx, ry) = (number(step, "wR")? * sx, number(step, "hR")? * sy);
                    let (from, sweep) = (number(step, "stAng")? / 60_000.0, number(step, "swAng")? / 60_000.0);
                    let middle = (last.0 - rx * from.to_radians().cos(), last.1 - ry * from.to_radians().sin());
                    arc(&mut out, middle, (rx, ry), from, sweep.clamp(-360.0, 360.0));
                }
                ("close", _) => out.push(Draw::Close),
                _ => return None,
            }
            last = match out.last() { Some(Draw::Move(x, y) | Draw::Line(x, y)) => (*x, *y), Some(Draw::Curve(p)) => (p[4], p[5]), _ => last };
        }
    }
    (!out.is_empty()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shapes_stay_in_their_place() {
        let area = Area { x: 10.0, y: 20.0, w: 100.0, h: 40.0 };
        for kind in ["triangle", "diamond", "hexagon", "chevron", "homePlate", "rightArrow", "upArrow", "star5", "donut", "round2SameRect", "can", "plus", "leftRightArrow", "arc", "frame"] {
            for draw in preset(kind, &HashMap::new(), &area).unwrap_or_else(|| panic!("{kind}")) {
                if let Draw::Move(x, y) | Draw::Line(x, y) | Draw::Curve([.., x, y]) = draw {
                    assert!((9.9..110.1).contains(&x) && (19.9..60.1).contains(&y), "{kind}: {x} {y}");
                }
            }
        }
        assert!(preset("desconocida", &HashMap::new(), &area).is_none());
        // Sin tamaño no hay divisiones imposibles.
        for draw in preset("rightArrow", &HashMap::new(), &Area { w: 0.0, h: 0.0, ..area }).unwrap() {
            assert!(!matches!(draw, Draw::Line(x, _) if !x.is_finite()));
        }
    }

    #[test]
    fn free_shapes_fit_their_box() {
        let text = "<g><pathLst><path w='200' h='100'><moveTo><pt x='0' y='0'/></moveTo><lnTo><pt x='200' y='100'/></lnTo><arcTo wR='100' hR='50' stAng='0' swAng='5400000'/><close/></path></pathLst></g>";
        let xml = super::super::parse(text).unwrap();
        let draws = custom(xml.root_element(), &Area { x: 0.0, y: 0.0, w: 20.0, h: 10.0 }).unwrap();
        assert_eq!(draws[1], Draw::Line(20.0, 10.0));
        let Draw::Curve(p) = draws[2] else { panic!() };
        assert!((p[4] - 10.0).abs() < 0.01 && (p[5] - 15.0).abs() < 0.01);
    }
}
