//! El pintor de los documentos: Direct2D para las formas y DirectWrite para las letras, suaves a cualquier zoom.

use std::{cell::RefCell, collections::HashMap};

use windows::{
    Win32::{
        Foundation::RECT as Bounds,
        Graphics::{
            Direct2D::{Common::*, *},
            DirectWrite::*,
            Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
            Gdi::{HDC as Dc, LOGFONTW},
        },
    },
    core::{HSTRING, w},
};
use windows_numerics::{Matrix3x2, Vector2};
use windows_sys::Win32::{Foundation::RECT, Graphics::Gdi::HDC};

use crate::{
    document::{Area, Draw, Face, Item, Page, Paint, Shape, Style, drawn_size},
    picture::Picture,
};

const fn at(x: f32, y: f32) -> Vector2 {
    Vector2 { X: x, Y: y }
}

fn color(value: u32, alpha: f32) -> D2D1_COLOR_F {
    let part = |shift: u32| ((value >> shift) & 0xFF) as f32 / 255.0;
    D2D1_COLOR_F { r: part(0), g: part(8), b: part(16), a: alpha }
}

fn rect(a: &Area) -> D2D_RECT_F {
    D2D_RECT_F { left: a.x, top: a.y, right: a.x + a.w, bottom: a.y + a.h }
}

/// Las fábricas valen para todos los documentos de un mismo hilo.
struct Tools {
    shapes: ID2D1Factory,
    letters: IDWriteFactory,
    fonts: IDWriteGdiInterop,
    /// Sin ajustes de espacio entre letras ni ligaduras: el texto se midió sin ellos.
    plain: IDWriteTypography,
    dashes: ID2D1StrokeStyle,
}

impl Tools {
    fn new() -> windows::core::Result<Tools> {
        unsafe {
            let shapes: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let letters: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let plain = letters.CreateTypography()?;
            for tag in [DWRITE_FONT_FEATURE_TAG_KERNING, DWRITE_FONT_FEATURE_TAG_STANDARD_LIGATURES, DWRITE_FONT_FEATURE_TAG_CONTEXTUAL_LIGATURES] {
                plain.AddFontFeature(DWRITE_FONT_FEATURE { nameTag: tag, parameter: 0 })?;
            }
            let dashes = shapes.CreateStrokeStyle(&D2D1_STROKE_STYLE_PROPERTIES { miterLimit: 10.0, dashStyle: D2D1_DASH_STYLE_DASH, ..Default::default() }, None)?;
            Ok(Tools { fonts: letters.GetGdiInterop()?, shapes, letters, plain, dashes })
        }
    }
}

thread_local!(static TOOLS: Option<&'static Tools> = Tools::new().ok().map(|t| &*Box::leak(Box::new(t))));

/// Lo que se dibuja, con los textos y las imágenes ya preparados.
pub struct Painter {
    tools: Option<&'static Tools>,
    target: Option<ID2D1DCRenderTarget>,
    brush: Option<ID2D1SolidColorBrush>,
    formats: RefCell<HashMap<(Face, u32), Option<IDWriteTextFormat>>>,
    /// Por la dirección de cada elemento: las páginas no se mueven mientras vive su pintor.
    layouts: RefCell<HashMap<usize, Option<IDWriteTextLayout>>>,
    /// Cada imagen y sus copias a la mitad, al cuarto…
    images: RefCell<HashMap<usize, Vec<ID2D1Bitmap>>>,
}

impl Painter {
    pub fn new() -> Painter {
        let tools = TOOLS.with(|t| *t);
        let target = tools.and_then(|t| {
            let how = D2D1_RENDER_TARGET_PROPERTIES {
                // Un documento es casi todo letra: subirlo a la tarjeta y traerlo de vuelta tarda más que dibujarlo.
                r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_IGNORE },
                dpiX: 96.0,
                dpiY: 96.0,
                ..Default::default()
            };
            unsafe { t.shapes.CreateDCRenderTarget(&how) }.ok()
        });
        let brush = target.as_ref().and_then(|t| unsafe { t.CreateSolidColorBrush(&color(0, 1.0), None) }.ok());
        Painter { tools, target, brush, formats: RefCell::default(), layouts: RefCell::default(), images: RefCell::default() }
    }

    /// La imagen número `index`, de la más grande a la más pequeña.
    pub fn set_image(&self, index: usize, levels: &[Picture]) {
        let Some(target) = &self.target else { return };
        let how = D2D1_BITMAP_PROPERTIES { pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED }, dpiX: 96.0, dpiY: 96.0 };
        let made = levels.iter().filter(|p| !p.pixels.is_empty() && p.pixels.len() == p.width * p.height).filter_map(|p| {
            let size = D2D_SIZE_U { width: p.width as u32, height: p.height as u32 };
            unsafe { target.CreateBitmap(size, Some(p.pixels.as_ptr().cast()), p.width as u32 * 4, &how) }.ok()
        });
        self.images.borrow_mut().insert(index, made.collect());
    }

    /// Dibuja en `clip` lo que diga `act`, todo de una vez.
    pub fn draw(&self, dc: HDC, clip: &RECT, act: impl FnOnce(&Canvas)) {
        let (Some(tools), Some(target), Some(brush)) = (self.tools, &self.target, &self.brush) else { return };
        let bounds = Bounds { left: clip.left, top: clip.top, right: clip.right, bottom: clip.bottom };
        if clip.right <= clip.left || clip.bottom <= clip.top || unsafe { target.BindDC(Dc(dc), &bounds) }.is_err() {
            return;
        }
        unsafe { target.BeginDraw() };
        // El destino empieza en la esquina de `clip`.
        act(&Canvas { painter: self, tools, target, brush, clip: *clip });
        let _ = unsafe { target.EndDraw(None, None) };
    }

    fn format(&self, tools: &Tools, face: &Face, size: f32) -> Option<IDWriteTextFormat> {
        self.formats
            .borrow_mut()
            .entry((face.clone(), size.to_bits()))
            .or_insert_with(|| unsafe {
                let wanted = |family: &str| {
                    let mut font = LOGFONTW { lfHeight: -16, lfWeight: if face.bold { 700 } else { 400 }, lfItalic: face.italic as u8, ..Default::default() };
                    for (to, from) in font.lfFaceName.iter_mut().take(31).zip(family.encode_utf16()) {
                        *to = from;
                    }
                    font
                };
                // Los documentos nombran las letras como Windows las llamaba antes: «Arial Black» es Arial, muy negra.
                let font = [&*face.family, "Segoe UI"].iter().find_map(|f| tools.fonts.CreateFontFromLOGFONT(&wanted(f)).ok())?;
                let names = font.GetFontFamily().ok()?.GetFamilyNames().ok()?;
                let mut name = vec![0u16; names.GetStringLength(0).ok()? as usize + 1];
                names.GetString(0, &mut name).ok()?;
                name.pop();
                let format = tools.letters.CreateTextFormat(&HSTRING::from_wide(&name), None, font.GetWeight(), font.GetStyle(), font.GetStretch(), size, w!("")).ok()?;
                format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP).ok()?;
                // La línea en la que se apoya la letra queda siempre a `size` del borde.
                format.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, size * 1.4, size).ok()?;
                Some(format)
            })
            .clone()
    }

    fn layout(&self, tools: &Tools, key: usize, style: &Style, text: &str) -> Option<IDWriteTextLayout> {
        let mut layouts = self.layouts.borrow_mut();
        if layouts.len() > 30_000 {
            layouts.clear();
        }
        layouts
            .entry(key)
            .or_insert_with(|| unsafe {
                let text: Vec<u16> = text.encode_utf16().collect();
                let layout = tools.letters.CreateTextLayout(&text, &self.format(tools, &style.face, drawn_size(style))?, 1e6, 1e4).ok()?;
                let all = DWRITE_TEXT_RANGE { startPosition: 0, length: text.len() as u32 };
                let _ = layout.SetTypography(&tools.plain, all);
                if style.face.underline {
                    let _ = layout.SetUnderline(true, all);
                }
                if style.face.strike {
                    let _ = layout.SetStrikethrough(true, all);
                }
                Some(layout)
            })
            .clone()
    }
}

/// Un dibujo en marcha.
pub struct Canvas<'a> {
    painter: &'a Painter,
    tools: &'static Tools,
    target: &'a ID2D1DCRenderTarget,
    brush: &'a ID2D1SolidColorBrush,
    clip: RECT,
}

impl Canvas<'_> {
    fn place(&self, matrix: Matrix3x2) {
        let there = matrix * Matrix3x2::translation(-self.clip.left as f32, -self.clip.top as f32);
        unsafe { self.target.SetTransform(&there) };
    }

    pub fn clear(&self, back: u32) {
        unsafe { self.target.Clear(Some(&color(back, 1.0))) };
    }

    /// Una hoja en blanco con su sombra, en píxeles.
    pub fn sheet(&self, x: f64, y: f64, w: f64, h: f64, dark: bool, unit: f64) {
        self.place(Matrix3x2::identity());
        let (x, y, w, h) = (x.round() as f32, y.round() as f32, w.round() as f32, h.round() as f32);
        let (steps, strong) = (6, if dark { 0.09 } else { 0.028 });
        for step in 0..steps {
            let (out, down) = (((steps - step) as f64 * unit) as f32, (1.5 * unit) as f32);
            let area = D2D_RECT_F { left: x - out, top: y - out + down, right: x + w + out, bottom: y + h + out + down };
            self.ink(0, strong);
            unsafe { self.target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: area, radiusX: out, radiusY: out }, self.brush) };
        }
        self.ink(0xFF_FFFF, 1.0);
        unsafe { self.target.FillRectangle(&D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h }, self.brush) };
    }

    /// Lo que hay en una página, con su esquina en `x`, `y`. Lo que queda fuera de la vista no se dibuja.
    pub fn page(&self, page: &Page, x: f64, y: f64, scale: f64) {
        let see = |low: i32, from: f64| ((low as f64 - from) / scale) as f32;
        let seen = [see(self.clip.left, x), see(self.clip.top, y), see(self.clip.right, x), see(self.clip.bottom, y)];
        let base = Matrix3x2::scale(scale as f32, scale as f32) * Matrix3x2::translation(x.round() as f32, y.round() as f32);
        self.place(base);
        let edge = Area { x: 0.0, y: 0.0, w: page.width, h: page.height };
        unsafe { self.target.PushAxisAlignedClip(&rect(&edge), D2D1_ANTIALIAS_MODE_ALIASED) };
        self.items(&page.items, base, scale as f32, Some(seen));
        unsafe { self.target.PopAxisAlignedClip() };
    }

    fn items(&self, items: &[Item], base: Matrix3x2, scale: f32, seen: Option<[f32; 4]>) {
        let hidden = |x: f32, y: f32, right: f32, bottom: f32| seen.is_some_and(|[l, t, r, b]| x > r || y > b || right < l || bottom < t);
        for item in items {
            match item {
                Item::Text { x, y, style, text } => {
                    let size = drawn_size(style);
                    if size * scale < 1.5 || hidden(*x, y - size * 1.6, f32::MAX, y + size * 0.8) {
                        continue;
                    }
                    if let Some(layout) = self.painter.layout(self.tools, item as *const Item as usize, style, text) {
                        self.ink(style.color, 1.0);
                        unsafe { self.target.DrawTextLayout(at(*x, y - size), &layout, self.brush, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT) };
                    }
                }
                Item::Shape { area, shape, fill, line } => {
                    let around = line.map_or(0.0, |l| l.1) + 1.0;
                    if !hidden(area.x - around, area.y - around, area.x + area.w + around, area.y + area.h + around) {
                        self.shape(area, *shape, *fill, *line, base, scale);
                    }
                }
                Item::Path { area, draws, fill, line } => {
                    if !hidden(area.x - 20.0, area.y - 20.0, area.x + area.w + 20.0, area.y + area.h + 20.0) {
                        self.path(area, draws, fill.as_ref(), line.as_ref(), scale);
                    }
                }
                Item::Image { area, index, crop } => {
                    if !hidden(area.x, area.y, area.x + area.w, area.y + area.h) {
                        self.image(area, *index, *crop, scale);
                    }
                }
                Item::Turned { area, angle, flip, items } => {
                    let centre = at(area.x + area.w / 2.0, area.y + area.h / 2.0);
                    let turned = Matrix3x2::scale_around(if flip.0 { -1.0 } else { 1.0 }, if flip.1 { -1.0 } else { 1.0 }, centre) * Matrix3x2::rotation_around(*angle, centre) * base;
                    self.place(turned);
                    self.items(items, turned, scale, None);
                    self.place(base);
                }
            }
        }
    }

    fn ink(&self, value: u32, alpha: f32) {
        unsafe { self.brush.SetColor(&color(value, alpha)) };
    }

    fn shape(&self, area: &Area, shape: Shape, fill: Option<u32>, line: Option<(u32, f32)>, base: Matrix3x2, scale: f32) {
        let straight = base.M12 == 0.0 && base.M21 == 0.0;
        // Los recuadros, en píxeles enteros: una raya fina entre dos píxeles sale borrosa.
        if let (Shape::Box, true) = (shape, straight) {
            let (sx, sy) = (|v: f32| (v * base.M11 + base.M31).round(), |v: f32| (v * base.M22 + base.M32).round());
            let (l, t, r, b) = (sx(area.x), sy(area.y), sx(area.x + area.w), sy(area.y + area.h));
            self.place(Matrix3x2::identity());
            unsafe {
                if let Some(value) = fill {
                    self.ink(value, 1.0);
                    self.target.FillRectangle(&D2D_RECT_F { left: l, top: t, right: r.max(l + if area.w > 0.0 { 1.0 } else { 0.0 }), bottom: b.max(t + if area.h > 0.0 { 1.0 } else { 0.0 }) }, self.brush);
                }
                if let Some((value, width)) = line {
                    let width = (width * scale).round().max(1.0);
                    let half = if width % 2.0 == 1.0 { 0.5 } else { 0.0 };
                    self.ink(value, 1.0);
                    self.target.DrawRectangle(&D2D_RECT_F { left: l + half, top: t + half, right: r + half, bottom: b + half }, self.brush, width, None);
                }
            }
            return self.place(base);
        }
        let width = |w: f32| w.max(1.0 / scale);
        unsafe {
            match shape {
                Shape::Box => {
                    if let Some(value) = fill {
                        self.ink(value, 1.0);
                        self.target.FillRectangle(&rect(area), self.brush);
                    }
                    if let Some((value, w)) = line {
                        self.ink(value, 1.0);
                        self.target.DrawRectangle(&rect(area), self.brush, width(w), None);
                    }
                }
                Shape::Round(part) => {
                    let radius = area.w.min(area.h) * part;
                    let shape = D2D1_ROUNDED_RECT { rect: rect(area), radiusX: radius, radiusY: radius };
                    if let Some(value) = fill {
                        self.ink(value, 1.0);
                        self.target.FillRoundedRectangle(&shape, self.brush);
                    }
                    if let Some((value, w)) = line {
                        self.ink(value, 1.0);
                        self.target.DrawRoundedRectangle(&shape, self.brush, width(w), None);
                    }
                }
                Shape::Oval => {
                    let shape = D2D1_ELLIPSE { point: at(area.x + area.w / 2.0, area.y + area.h / 2.0), radiusX: area.w / 2.0, radiusY: area.h / 2.0 };
                    if let Some(value) = fill {
                        self.ink(value, 1.0);
                        self.target.FillEllipse(&shape, self.brush);
                    }
                    if let Some((value, w)) = line {
                        self.ink(value, 1.0);
                        self.target.DrawEllipse(&shape, self.brush, width(w), None);
                    }
                }
                Shape::Line(rises) => {
                    let Some((value, w)) = line else { return };
                    let (from, to) = if rises { (area.y + area.h, area.y) } else { (area.y, area.y + area.h) };
                    self.ink(value, 1.0);
                    self.target.DrawLine(at(area.x, from), at(area.x + area.w, to), self.brush, width(w), None);
                }
            }
        }
    }

    fn path(&self, area: &Area, draws: &[Draw], fill: Option<&Paint>, line: Option<&(Paint, f32, bool)>, scale: f32) {
        let make = || -> windows::core::Result<ID2D1PathGeometry> {
            unsafe {
                let path = self.tools.shapes.CreatePathGeometry()?;
                let sink = path.Open()?;
                let mut open = false;
                let begin = |at_draw: usize| {
                    // Un trazo suelto junto a otros cerrados es un adorno: no se rellena.
                    let closed = draws[at_draw + 1..].iter().find(|d| matches!(d, Draw::Move(..) | Draw::Close)) == Some(&Draw::Close);
                    if closed || at_draw == 0 { D2D1_FIGURE_BEGIN_FILLED } else { D2D1_FIGURE_BEGIN_HOLLOW }
                };
                for (i, draw) in draws.iter().enumerate() {
                    if !open && !matches!(draw, Draw::Move(..) | Draw::Close) {
                        sink.BeginFigure(at(area.x, area.y), D2D1_FIGURE_BEGIN_FILLED);
                        open = true;
                    }
                    match *draw {
                        Draw::Move(x, y) => {
                            if open {
                                sink.EndFigure(D2D1_FIGURE_END_OPEN);
                            }
                            sink.BeginFigure(at(x, y), begin(i));
                            open = true;
                        }
                        Draw::Line(x, y) => sink.AddLine(at(x, y)),
                        Draw::Curve(p) => sink.AddBezier(&D2D1_BEZIER_SEGMENT { point1: at(p[0], p[1]), point2: at(p[2], p[3]), point3: at(p[4], p[5]) }),
                        Draw::Close => {
                            if open {
                                sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                            }
                            open = false;
                        }
                    }
                }
                if open {
                    sink.EndFigure(D2D1_FIGURE_END_OPEN);
                }
                sink.Close()?;
                Ok(path)
            }
        };
        let Ok(path) = make() else { return };
        if let Some(brush) = fill.and_then(|f| self.paint(f, area)) {
            unsafe { self.target.FillGeometry(&path, &brush, None) };
        }
        if let Some((paint, width, dashed)) = line
            && let Some(brush) = self.paint(paint, area)
        {
            let style = dashed.then_some(&self.tools.dashes);
            unsafe { self.target.DrawGeometry(&path, &brush, width.max(1.0 / scale), style) };
        }
    }

    fn paint(&self, paint: &Paint, area: &Area) -> Option<ID2D1Brush> {
        use windows::core::Interface;
        match paint {
            Paint::Solid(value, alpha) => {
                self.ink(*value, *alpha);
                self.brush.cast().ok()
            }
            Paint::Fade(stops, angle) => unsafe {
                let stops: Vec<D2D1_GRADIENT_STOP> = stops.iter().map(|(position, value, alpha)| D2D1_GRADIENT_STOP { position: *position, color: color(*value, *alpha) }).collect();
                let stops = self.target.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP).ok()?;
                let (sin, cos) = angle.to_radians().sin_cos();
                // De borde a borde en esa dirección.
                let reach = (area.w * cos.abs() + area.h * sin.abs()) / 2.0;
                let (x, y) = (area.x + area.w / 2.0, area.y + area.h / 2.0);
                let line = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: at(x - cos * reach, y - sin * reach), endPoint: at(x + cos * reach, y + sin * reach) };
                self.target.CreateLinearGradientBrush(&line, None, &stops).ok()?.cast().ok()
            },
        }
    }

    fn image(&self, area: &Area, index: usize, crop: [f32; 4], scale: f32) {
        let images = self.painter.images.borrow();
        let Some(levels) = images.get(&index).filter(|l| !l.is_empty()) else { return };
        let part = (1.0 - crop[0] - crop[2]).max(0.01);
        unsafe {
            // La más pequeña que no haya que ampliar.
            let wanted = area.w * scale / part;
            let level = levels.iter().rev().find(|l| l.GetPixelSize().width as f32 >= wanted).unwrap_or(&levels[0]);
            let size = level.GetSize();
            let from = D2D_RECT_F { left: size.width * crop[0], top: size.height * crop[1], right: size.width * (1.0 - crop[2]), bottom: size.height * (1.0 - crop[3]) };
            self.target.DrawBitmap(level, Some(&rect(area)), 1.0, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, Some(&from));
        }
    }
}
