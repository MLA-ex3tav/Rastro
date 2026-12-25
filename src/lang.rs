//! El idioma. El español y el inglés van juntos en el código, así que no se puede añadir un texto sin los dos. Los demás
//! son archivos `lang/<código>.txt`, que se buscan por el texto en inglés; lo que no traduzcan sale en inglés.
//! Se usa el primero de la lista de idiomas de Windows que Rastro tenga; si no tiene ninguno, inglés.

use std::{
    collections::HashMap,
    fmt::Display,
    ops::Deref,
    sync::{LazyLock, Mutex},
};

use windows_sys::Win32::Globalization::{GetUserPreferredUILanguages, MUI_LANGUAGE_NAME};

use crate::install::{self, SETTINGS};

/// Cada `lang/*.txt` con su código. La lista la escribe `build.rs`.
const TRANSLATIONS: &[(&str, &str)] = include!(concat!(env!("OUT_DIR"), "/translations.rs"));

/// Un texto fijo: español, inglés.
#[macro_export]
macro_rules! t {
    ($es:literal, $en:literal) => {
        $crate::lang::pick($es, $en)
    };
}

/// Como `format!`, con los dos textos. Los huecos van con nombre, para que cada idioma pueda cambiar el orden.
#[macro_export]
macro_rules! tf {
    ($es:literal, $en:literal $(, $name:ident = $value:expr)* $(,)?) => {{
        // Nunca se ejecuta: hace que no compile si a un texto le falta o le sobra un hueco.
        if false {
            let _ = format!(concat!($es) $(, $name = $value)*);
            let _ = format!(concat!($en) $(, $name = $value)*);
        }
        $crate::lang::fill($crate::lang::pick($es, $en), &[$((stringify!($name), &$value as &dyn std::fmt::Display)),*])
    }};
}

/// Como `w!`, para dárselo a Windows tal cual.
#[macro_export]
macro_rules! tw {
    ($es:literal, $en:literal) => {
        $crate::lang::wide($crate::lang::pick($es, $en))
    };
}

/// Un texto de una tabla fija: se elige al leerlo.
#[derive(Clone, Copy)]
pub struct Text(pub &'static str, pub &'static str);

impl Text {
    pub fn get(self) -> &'static str {
        pick(self.0, self.1)
    }
}

impl Deref for Text {
    type Target = str;

    fn deref(&self) -> &str {
        self.get()
    }
}

/// El código del elegido en los ajustes; sin nada, el de Windows.
const CHOSEN: &str = "Language";

struct Current {
    code: &'static str,
    table: HashMap<String, String>,
}

static CURRENT: LazyLock<Current> = LazyLock::new(|| {
    let codes: Vec<&str> = available().iter().map(|l| l.0).collect();
    let chosen = install::read_text(SETTINGS, CHOSEN).unwrap_or_default();
    let code = match codes.iter().find(|c| **c == chosen) {
        // Las pruebas miran los textos en español, esté como esté el equipo.
        _ if cfg!(test) => "es",
        Some(code) => code,
        None => preferred(&system_languages(), &codes),
    };
    let file = TRANSLATIONS.iter().find(|t| t.0 == code).map_or("", |t| t.1);
    Current { code, table: entries(file).filter(|(_, tr)| !tr.is_empty()).collect() }
});

/// El que está puesto: "es", "en", "fr"...
pub fn code() -> &'static str {
    CURRENT.code
}

pub fn pick(es: &'static str, en: &'static str) -> &'static str {
    match CURRENT.code {
        "es" => es,
        "en" => en,
        // La tabla vive lo que el programa.
        _ => CURRENT.table.get(en).map_or(en, String::as_str),
    }
}

/// Los que se pueden elegir: código y nombre, cada uno escrito en su idioma.
pub fn available() -> Vec<(&'static str, &'static str)> {
    let others = TRANSLATIONS.iter().map(|&(code, file)| (code, name_in(file).unwrap_or(code)));
    [("es", "Español"), ("en", "English")].into_iter().chain(others).collect()
}

/// El sitio del elegido en la lista de los ajustes: 0 si se sigue a Windows, y desde el 1, `available`.
pub fn chosen_at() -> usize {
    let chosen = install::read_text(SETTINGS, CHOSEN).unwrap_or_default();
    available().iter().position(|l| l.0 == chosen).map_or(0, |at| at + 1)
}

/// Se nota al volver a abrir Rastro.
pub fn choose_at(at: usize) -> std::io::Result<()> {
    let code = at.checked_sub(1).and_then(|at| available().get(at).map(|l| l.0));
    install::write_text(SETTINGS, CHOSEN, code.unwrap_or_default())
}

fn system_languages() -> Vec<String> {
    let (mut names, mut size, mut count) = ([0u16; 512], 512u32, 0u32);
    let found = unsafe { GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, names.as_mut_ptr(), &mut size) } != 0;
    let names = if found { String::from_utf16_lossy(&names[..size.min(512) as usize]) } else { String::new() };
    names.split('\0').filter(|n| !n.is_empty()).map(str::to_owned).collect()
}

/// La lista viene en orden de preferencia: "ca-ES", "es-ES", "en-US". Primero vale el nombre entero ("pt-BR") y luego
/// solo el idioma ("pt").
fn preferred<'a>(names: &[String], codes: &[&'a str]) -> &'a str {
    let known = |name: &str| codes.iter().find(|c| c.eq_ignore_ascii_case(name)).copied();
    names.iter().find_map(|name| known(name).or_else(|| known(name.split('-').next()?))).unwrap_or("en")
}

/// La línea `# name = Français`.
fn name_in(file: &str) -> Option<&str> {
    file.lines().find_map(|line| line.trim_start_matches('\u{feff}').strip_prefix("name =")).map(str::trim).filter(|n| !n.is_empty())
}

/// Las parejas `en:` / `tr:` de un archivo.
fn entries(file: &str) -> impl Iterator<Item = (String, String)> + '_ {
    let mut en = None;
    file.lines().filter_map(move |line| {
        if let Some(text) = line.strip_prefix("en: ") {
            en = Some(unescape(text));
        } else if let Some(text) = line.strip_prefix("tr:") {
            return Some((en.take()?, unescape(text.strip_prefix(' ').unwrap_or(text))));
        }
        None
    })
}

/// `\n`, `\r`, `\t` y `\\`: en el archivo cada texto va en una línea.
fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        out.push(match c {
            '\\' => match chars.next() {
                Some('n') => '\n',
                Some('t') => '\t',
                Some('r') => '\r',
                other => other.unwrap_or('\\'),
            },
            c => c,
        });
    }
    out
}

/// Pone cada valor en su hueco `{nombre}`. `{{` y `}}` son las llaves de verdad.
pub fn fill(template: &str, values: &[(&str, &dyn Display)]) -> String {
    let mut out = String::with_capacity(template.len() + 32);
    let mut rest = template;
    while let Some(at) = rest.find(['{', '}']) {
        out.push_str(&rest[..at]);
        let brace = &rest[at..at + 1];
        rest = &rest[at + 1..];
        if let Some(after) = rest.strip_prefix(brace) {
            out.push_str(brace);
            rest = after;
            continue;
        }
        match rest.split_once('}').filter(|_| brace == "{").and_then(|(name, after)| Some((values.iter().find(|v| v.0 == name)?, after))) {
            Some(((_, value), after)) => {
                out.push_str(&value.to_string());
                rest = after;
            }
            None => out.push_str(brace),
        }
    }
    out.push_str(rest);
    out
}

/// El texto en UTF-16 y acabado en cero, guardado para siempre: hay pocos y se repiten.
pub fn wide(text: &'static str) -> *const u16 {
    static KEPT: LazyLock<Mutex<HashMap<&str, &[u16]>>> = LazyLock::new(Mutex::default);
    let mut kept = KEPT.lock().unwrap();
    kept.entry(text).or_insert_with(|| text.encode_utf16().chain([0]).collect::<Vec<_>>().leak()).as_ptr()
}

/// El que separa los decimales.
pub fn decimal() -> &'static str {
    t!(",", ".")
}

#[cfg(test)]
mod tests;
