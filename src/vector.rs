//! SVG y muestras de letra. Se dibujan en otro proceso sin permisos, como los PDF: lo que tarde o falle se queda allí.
//! Un SVG no puede leer otros archivos, ni salir a Internet, ni ejecutar nada.

use std::io::{self, Read, Write};

use resvg::{
    tiny_skia::{Pixmap, Transform},
    usvg::{FontdbResolver, ImageHrefResolver, Options, Resolvers, Tree, fontdb::Database},
};

use crate::{
    pdf::{Helper, drop_rights, number, say},
    picture::Picture,
};

pub const LIMIT: u64 = 64 << 20;
const DRAWING: u32 = 0;
const LETTERS: u32 = 1;

pub fn is_drawing(extension: &str) -> bool {
    matches!(extension, "svg" | "svgz")
}

pub fn is_font(extension: &str) -> bool {
    matches!(extension, "ttf" | "otf" | "ttc" | "otc")
}

/// Un SVG con su lado mayor de `side` píxeles. `original` son las medidas que declara.
pub fn drawing(bytes: &[u8], side: u32) -> Option<Picture> {
    ask(DRAWING, bytes, side).map(|a| a.0)
}

/// Una muestra de un tipo de letra y su nombre.
pub fn letters(bytes: &[u8]) -> Option<(Picture, String)> {
    ask(LETTERS, bytes, 2000)
}

fn ask(kind: u32, bytes: &[u8], side: u32) -> Option<(Picture, String)> {
    let mut helper = Helper::start("--draw").ok()?;
    let mut talk = || -> io::Result<(Picture, String)> {
        say(&mut helper.input, kind)?;
        say(&mut helper.input, side)?;
        say(&mut helper.input, bytes.len() as u32)?;
        helper.input.write_all(bytes)?;
        helper.input.flush()?;
        let from = &mut helper.output;
        let mut four = || number(from);
        let (width, height) = (four()? as usize, four()? as usize);
        let original = (four()?, four()?);
        let named = four()?.min(400) as usize;
        // Las medidas las dice el ayudante, que podría estar engañado por el archivo.
        if width == 0 || height == 0 || width.max(height) > side as usize + 1 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut name = vec![0; named];
        helper.output.read_exact(&mut name)?;
        let mut raw = vec![0; width * height * 4];
        helper.output.read_exact(&mut raw)?;
        // De RGBA a lo que usa Windows.
        let pixels = raw.chunks_exact(4).map(|p| u32::from_le_bytes([p[2], p[1], p[0], p[3]])).collect();
        Ok((Picture { width, height, pixels, original }, String::from_utf8_lossy(&name).into_owned()))
    };
    talk().ok()
}

/// El ayudante.
pub fn run() -> i32 {
    let work = || -> io::Result<()> {
        drop_rights()?;
        let (mut input, mut output) = (io::stdin().lock(), io::stdout().lock());
        let (kind, side, size) = (number(&mut input)?, number(&mut input)?, number(&mut input)?);
        let mut bytes = Vec::new();
        input.take((size as u64).min(LIMIT)).read_to_end(&mut bytes)?;
        let drawn = if kind == LETTERS { specimen(bytes, side) } else { draw(&bytes, side, FontdbResolver::system()).map(|(p, size)| (p, size, String::new())) };
        let (image, size, name) = drawn.ok_or(io::ErrorKind::InvalidData)?;
        for n in [image.width(), image.height(), size.0, size.1, name.len() as u32] {
            say(&mut output, n)?;
        }
        output.write_all(name.as_bytes())?;
        output.write_all(image.data())?;
        output.flush()
    };
    work().is_err() as i32
}

fn draw(bytes: &[u8], side: u32, fonts: FontdbResolver) -> Option<(Pixmap, (u32, u32))> {
    let options = Options { font_family: "Segoe UI".into(), languages: vec![crate::lang::code().into(), "en".into(), "es".into()], max_depth: 256, ..Options::default() };
    let images = ImageHrefResolver { resolve_string: Box::new(|_, _, _| None), ..ImageHrefResolver::default() };
    let tree = Tree::from_data(bytes, &options, &Resolvers { image_href: images, font: &fonts }).ok()?;
    let (w, h) = (tree.size().width(), tree.size().height());
    let scale = side as f32 / w.max(h);
    let measure = |v: f32| ((v * scale).round() as u32).clamp(1, side);
    let mut image = Pixmap::new(measure(w), measure(h))?;
    resvg::render(&tree, Transform::from_scale(scale, scale), &mut image.as_mut());
    Some((image, (w.round().max(1.0) as u32, h.round().max(1.0) as u32)))
}

/// Una hoja con el abecedario y frases a varios tamaños, escrita con esa letra.
fn specimen(bytes: Vec<u8>, side: u32) -> Option<(Pixmap, (u32, u32), String)> {
    let mut fonts = Database::new();
    fonts.load_font_data(bytes);
    let face = fonts.faces().next()?.clone();
    let family = face.families.first()?.0.clone();
    let clean = |text: &str| text.replace('&', "&amp;").replace('<', "&lt;").replace('"', "&quot;");
    let style = if face.style == resvg::usvg::fontdb::Style::Normal { "normal" } else { "italic" };
    let mut lines = String::new();
    let mut y = 0;
    for (size, gap, text) in [
        (64, 84, clean(&family).as_str()),
        (34, 74, t!("abcdefghijklmnñopqrstuvwxyz", "abcdefghijklmnopqrstuvwxyz")),
        (34, 48, t!("ABCDEFGHIJKLMNÑOPQRSTUVWXYZ", "ABCDEFGHIJKLMNOPQRSTUVWXYZ")),
        (34, 48, "0123456789 áéíóúü ¿? ¡! () @ € $ % &amp;"),
        (18, 66, t!("El pingüino Wenceslao hizo kilómetros bajo exhaustiva lluvia y frío.", "The quick brown fox jumps over the lazy dog and runs back home.")),
        (26, 46, t!("El pingüino Wenceslao hizo kilómetros bajo lluvia y frío.", "The quick brown fox jumps over the lazy dog.")),
        (40, 62, t!("El pingüino Wenceslao hizo kilómetros", "The quick brown fox jumps")),
        (60, 82, t!("bajo lluvia y frío.", "over the lazy dog.")),
    ] {
        y += gap;
        lines += &format!(r#"<text x="40" y="{y}" font-size="{size}">{text}</text>"#);
    }
    let svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="860" height="{h}"><rect width="860" height="{h}" fill="#fff"/><g font-family="{}" font-weight="{}" font-style="{style}" fill="#1a1a1a">{lines}</g></svg>"##,
        clean(&family).replace('\'', ""), face.weight.0, h = y + 40,
    );
    // Sin las del sistema: si a la letra le faltan signos, que se note.
    let (image, size) = draw(svg.as_bytes(), side, FontdbResolver::new(move || fonts))?;
    Some((image, size, family.chars().take(100).collect()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tiny(inside: &str) -> Option<Pixmap> {
        let svg = format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10">{inside}</svg>"#);
        draw(svg.as_bytes(), 200, FontdbResolver::default()).map(|d| d.0)
    }

    #[test]
    fn draws_at_the_wanted_size() {
        let image = tiny(r##"<rect width="10" height="10" fill="#f00"/>"##).unwrap();
        assert_eq!((image.width(), image.height()), (200, 100));
        assert_eq!((image.data()[..4].to_vec(), image.data()[199 * 4 + 3]), (vec![255, 0, 0, 255], 0));
        assert!(draw(b"<svg", 10, FontdbResolver::default()).is_none());
    }

    #[test]
    fn never_reads_other_files() {
        let logo = concat!("file:///", env!("CARGO_MANIFEST_DIR"), "/logo.png").replace('\\', "/");
        for link in [logo.as_str(), &logo[8..], r"\\equipo\carpeta\a.png"] {
            let image = tiny(&format!(r#"<image href="{link}" width="20" height="10"/>"#)).unwrap();
            assert!(image.data().iter().all(|b| *b == 0));
        }
    }

    #[test]
    fn shows_a_font() {
        let (image, _, name) = specimen(std::fs::read(r"C:\Windows\Fonts\arial.ttf").unwrap(), 800).unwrap();
        assert_eq!(name, "Arial");
        assert!(image.data().chunks_exact(4).filter(|p| p[0] < 80).count() > 2000);
        assert!(specimen(b"nada".to_vec(), 800).is_none());
    }
}
