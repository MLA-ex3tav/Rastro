//! Filtros escritos en la búsqueda: `tipo:vídeos tamaño:>1gb fecha:semana`. Un nombre no puede llevar `:`, `<` ni `>`,
//! así que nunca se confunden con lo que se busca.

use windows_sys::Win32::{
    Foundation::{FILETIME, SYSTEMTIME},
    System::{
        SystemInformation::GetLocalTime,
        Time::{FileTimeToSystemTime, SystemTimeToFileTime, TzSpecificLocalTimeToSystemTime},
    },
};

use crate::{index::fold, lang::Text};

const DAY: u64 = 24 * 3600 * 10_000_000;

/// Título, filtro y opciones: el texto y lo que se escribe.
type Part = (Text, &'static str, &'static [(Text, Text)]);

const fn same(text: &'static str) -> Text {
    Text(text, text)
}

/// Lo que se ofrece en el menú.
pub const MENU: [Part; 3] = [
    (
        Text("Tipo", "Type"),
        "tipo",
        &[
            (Text("Carpetas", "Folders"), Text("carpetas", "folders")),
            (Text("Fotos", "Photos"), Text("fotos", "photos")),
            (Text("Vídeos", "Videos"), Text("vídeos", "videos")),
            (Text("Música", "Music"), Text("música", "music")),
            (Text("Documentos", "Documents"), Text("documentos", "documents")),
            (Text("Comprimidos", "Archives"), Text("comprimidos", "archives")),
            (Text("Programas", "Programs"), Text("programas", "programs")),
        ],
    ),
    (
        Text("Tamaño", "Size"),
        "tamaño",
        &[
            (Text("Menos de 1 MB", "Under 1 MB"), same("<1mb")),
            (Text("Más de 10 MB", "Over 10 MB"), same(">10mb")),
            (Text("Más de 100 MB", "Over 100 MB"), same(">100mb")),
            (Text("Más de 1 GB", "Over 1 GB"), same(">1gb")),
            (Text("Más de 10 GB", "Over 10 GB"), same(">10gb")),
        ],
    ),
    (
        Text("Fecha", "Date"),
        "fecha",
        &[
            (Text("Hoy", "Today"), Text("hoy", "today")),
            (Text("Ayer", "Yesterday"), Text("ayer", "yesterday")),
            (Text("Últimos 7 días", "Last 7 days"), Text("semana", "week")),
            (Text("Últimos 30 días", "Last 30 days"), Text("mes", "month")),
            (Text("Últimos 12 meses", "Last 12 months"), Text("año", "year")),
        ],
    ),
];

/// Lo escrito en el idioma puesto, como se entiende por dentro. Español e inglés valen siempre.
fn canonical(value: &str) -> &str {
    let folded = |text: &str| {
        let mut out = Vec::new();
        fold(text, &mut out);
        out
    };
    MENU.iter().flat_map(|part| part.2).find(|choice| folded(choice.1.get()) == value.as_bytes()).map_or(value, |choice| match choice.1.0 {
        "vídeos" => "videos",
        "música" => "musica",
        "año" => "ano",
        other => other,
    })
}

/// Cómo se escribe cada filtro.
fn written(key: &str) -> &str {
    match key {
        "tipo" => t!("tipo", "type"),
        "tamaño" => t!("tamaño", "size"),
        "fecha" => t!("fecha", "date"),
        _ => key,
    }
}

/// Cada tipo, con sus nombres y sus extensiones.
const KINDS: [(&[&str], &[&str]); 6] = [
    (&["fotos", "foto", "imagenes", "imagen", "photos", "photo", "pictures", "picture", "images", "image"], &["jpg", "jpeg", "png", "gif", "webp", "heic", "heif", "avif", "bmp", "tif", "tiff", "svg", "psd", "raw", "dng", "cr2", "cr3", "nef", "arw", "orf", "rw2", "raf"]),
    (&["videos", "video"], &["mp4", "m4v", "mkv", "mov", "avi", "webm", "wmv", "flv", "mpg", "mpeg", "m2ts", "mts", "3gp", "vob", "ogv"]),
    (&["musica", "audio", "canciones", "music", "songs"], &["mp3", "m4a", "aac", "flac", "wav", "ogg", "opus", "wma", "aiff", "mid", "ape"]),
    (&["documentos", "documento", "documents", "document"], &["pdf", "doc", "docx", "xls", "xlsx", "xlsm", "csv", "ppt", "pptx", "odt", "ods", "odp", "rtf", "txt", "md", "epub", "fb2"]),
    (&["comprimidos", "comprimido", "archives", "archive", "compressed"], &["zip", "rar", "7z", "tar", "gz", "tgz", "bz2", "xz", "zst", "cab", "iso", "img", "vhd", "vhdx", "wim", "dmg", "apk", "jar", "cbz", "cbr"]),
    (&["programas", "programa", "programs", "program", "apps"], &["exe", "msi", "bat", "cmd", "ps1", "appx", "msix"]),
];

#[derive(Clone, PartialEq, Debug)]
enum Kind {
    Folders,
    Files(Vec<String>),
}

#[derive(Clone, PartialEq, Debug, Default)]
pub struct Filter {
    /// Lo que se busca en el nombre.
    pub words: String,
    /// Lo que se busca dentro del contenido de los archivos (`contenido:palabra` o `contenido:"varias palabras"`).
    pub content: Option<String>,
    kind: Option<Kind>,
    /// Entre cuánto y cuánto, los dos incluidos.
    pub size: Option<(u64, u64)>,
    pub date: Option<(u64, u64)>,
    /// Algo que parece un filtro y no se entiende.
    pub odd: Option<String>,
}

/// Separa palabras respetando frases entre comillas (ej. `contenido:"hola mundo"`).
fn split_terms(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let start = i;
        let mut quoted = false;
        while i < bytes.len() {
            if bytes[i] == b'"' {
                quoted = !quoted;
            } else if bytes[i].is_ascii_whitespace() && !quoted {
                break;
            }
            i += 1;
        }
        out.push(&text[start..i]);
    }
    out
}

/// El filtro que es una palabra, y su valor.
fn token(word: &str) -> Option<(&'static str, &str)> {
    let at = word.find([':', '<', '>'])?;
    let mut key = Vec::new();
    fold(&word[..at], &mut key);
    let key = match key.as_slice() {
        b"tipo" | b"type" => "tipo",
        b"tamano" | b"size" => "tamaño",
        b"fecha" | b"date" => "fecha",
        b"contenido" | b"content" | b"texto" | b"text" => "contenido",
        other => MENU.iter().map(|part| part.1).find(|name| {
            let mut own = Vec::new();
            fold(written(name), &mut own);
            own == other
        })?,
    };
    let value = &word[at..];
    Some((key, value.strip_prefix(':').unwrap_or(value)))
}

/// El texto con ese filtro cambiado, o quitado si `value` está vacío.
pub fn with(text: &str, key: &str, value: &str) -> String {
    let mut words: Vec<String> = text.split_whitespace().filter(|w| token(w).is_none_or(|t| t.0 != key)).map(str::to_owned).collect();
    if !value.is_empty() {
        words.push(format!("{}:{value}", written(key)));
    }
    words.join(" ")
}

pub fn value<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.split_whitespace().filter_map(token).find(|t| t.0 == key).map(|t| t.1)
}

impl Filter {
    pub fn parse(text: &str) -> Filter {
        let mut out = Filter::default();
        let mut words = Vec::new();
        for word in split_terms(text) {
            let Some((key, raw_value)) = token(word) else {
                words.push(word);
                continue;
            };
            if key == "contenido" {
                let needle = raw_value.trim().trim_matches('"').trim();
                if !needle.is_empty() {
                    out.content = Some(needle.to_owned());
                }
                continue;
            }
            let mut plain = Vec::new();
            fold(raw_value, &mut plain);
            let value = String::from_utf8(plain).unwrap_or_default();
            let value = canonical(&value);
            // A medio escribir todavía no filtra.
            if value.trim_matches(['<', '>']).is_empty() {
                continue;
            }
            let known = match key {
                "tipo" => {
                    out.kind = Some(kind(value));
                    true
                }
                "tamaño" => {
                    out.size = size(value);
                    out.size.is_some()
                }
                _ => {
                    out.date = date(value);
                    out.date.is_some()
                }
            };
            if !known {
                out.odd = Some(word.to_owned());
            }
        }
        out.words = words.join(" ");
        out
    }

    /// Solo palabras: la búsqueda de siempre.
    pub fn is_plain(&self) -> bool {
        self.content.is_none() && self.kind.is_none() && self.size.is_none() && self.date.is_none()
    }

    /// Si hay que preguntar al disco para decidir.
    pub fn needs_disk(&self) -> bool {
        self.size.is_some() || self.date.is_some()
    }

    /// Lo que se puede decidir solo con el nombre, ya en minúsculas y sin tildes.
    pub fn accepts(&self, name: &[u8], dir: bool) -> bool {
        match &self.kind {
            Some(Kind::Folders) => dir,
            Some(Kind::Files(all)) => !dir && name.iter().rposition(|b| *b == b'.').is_some_and(|at| all.iter().any(|e| e.as_bytes() == &name[at + 1..])),
            // Las carpetas no tienen tamaño.
            None => !(dir && self.size.is_some()),
        }
    }

    pub fn fits(&self, size: Option<u64>, modified: Option<u64>) -> bool {
        let inside = |range: Option<(u64, u64)>, n: Option<u64>| range.is_none_or(|(from, to)| n.is_some_and(|n| n >= from && n <= to));
        inside(self.size, size) && inside(self.date, modified)
    }
}

fn kind(value: &str) -> Kind {
    if matches!(value, "carpetas" | "carpeta" | "folders" | "folder") {
        return Kind::Folders;
    }
    // Lo demás es una extensión: `tipo:mkv`.
    let known = KINDS.iter().find(|k| k.0.contains(&value)).map(|k| k.1.iter().map(|e| e.to_string()).collect());
    Kind::Files(known.unwrap_or_else(|| value.split(',').map(|e| e.trim_start_matches('.').to_owned()).collect()))
}

/// "1,5gb". Sin unidad son MB.
fn bytes(text: &str) -> Option<u64> {
    let at = text.find(|c: char| c.is_ascii_alphabetic()).unwrap_or(text.len());
    let unit = match &text[at..] {
        "b" => 0,
        "k" | "kb" => 10,
        "" | "m" | "mb" => 20,
        "g" | "gb" => 30,
        "t" | "tb" => 40,
        _ => return None,
    };
    let number: f64 = text[..at].replace(',', ".").parse().ok()?;
    (number.is_finite() && number >= 0.0).then(|| (number * (1u64 << unit) as f64) as u64)
}

fn size(value: &str) -> Option<(u64, u64)> {
    if let Some(rest) = value.strip_prefix('<') {
        return Some((0, bytes(rest.trim_start_matches('='))?.saturating_sub(1)));
    }
    if let Some((from, to)) = value.split_once('-') {
        return Some((bytes(from)?, bytes(to)?));
    }
    Some((bytes(value.trim_start_matches(['>', '=']))?, u64::MAX))
}

fn date(value: &str) -> Option<(u64, u64)> {
    let since = |days| Some((midnight(days)?, u64::MAX));
    match value {
        "hoy" | "today" => since(0),
        "ayer" | "yesterday" => Some((midnight(1)?, midnight(0)? - 1)),
        "semana" | "week" => since(6),
        "mes" | "month" => since(29),
        "ano" | "year" => since(364),
        _ => {
            let year: u16 = value.parse().ok().filter(|y| (1980..=2200).contains(y))?;
            Some((january(year)?, january(year + 1)? - 1))
        }
    }
}

fn to_ticks(local: &SYSTEMTIME) -> Option<u64> {
    let (mut utc, mut time) = (*local, FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 });
    let ok = unsafe { TzSpecificLocalTimeToSystemTime(std::ptr::null(), local, &mut utc) != 0 && SystemTimeToFileTime(&utc, &mut time) != 0 };
    ok.then_some((time.dwHighDateTime as u64) << 32 | time.dwLowDateTime as u64)
}

/// La medianoche de aquí, hace esos días.
fn midnight(days: u64) -> Option<u64> {
    unsafe {
        let mut day: SYSTEMTIME = std::mem::zeroed();
        GetLocalTime(&mut day);
        (day.wHour, day.wMinute, day.wSecond, day.wMilliseconds) = (0, 0, 0, 0);
        let mut time = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        if SystemTimeToFileTime(&day, &mut time) == 0 {
            return None;
        }
        let ticks = ((time.dwHighDateTime as u64) << 32 | time.dwLowDateTime as u64).checked_sub(days * DAY)?;
        let time = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
        if FileTimeToSystemTime(&time, &mut day) == 0 { None } else { to_ticks(&day) }
    }
}

fn january(year: u16) -> Option<u64> {
    to_ticks(&SYSTEMTIME { wYear: year, wMonth: 1, wDay: 1, ..unsafe { std::mem::zeroed() } })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn understands_what_is_written() {
        let f = Filter::parse("viaje TIPO:Vídeos tamano:>1gb roma");
        assert_eq!((f.words.as_str(), f.size), ("viaje roma", Some((1 << 30, u64::MAX))));
        assert!(f.accepts(b"a.mkv", false) && !f.accepts(b"a.mkv", true) && !f.accepts(b"a.txt", false) && !f.accepts(b"mkv", false));
        assert!(f.fits(Some(1 << 30), None) && !f.fits(Some(5), None) && !f.fits(None, None));
        assert_eq!(Filter::parse("tamaño<1,5kb").size, Some((0, 1535)));
        assert_eq!(Filter::parse("tamaño:10-20").size, Some((10 << 20, 20 << 20)));
        assert!(Filter::parse("tipo:.pdf,txt").accepts(b"x.txt", false));
        assert!(Filter::parse("tipo:carpetas").accepts(b"x.txt", true));
        assert!(Filter::parse("tamaño:> tipo: hola").is_plain());
        assert_eq!(Filter::parse("tamaño:mucho").odd.as_deref(), Some("tamaño:mucho"));
        assert_eq!(Filter::parse("roma type:Videos size:>1gb date:week"), Filter::parse("roma tipo:vídeos tamaño:>1gb fecha:semana"));
        assert_eq!(Filter::parse("otra:cosa").words, "otra:cosa");
    }

    #[test]
    fn dates_start_at_midnight_here() {
        let (today, yesterday) = (date("hoy").unwrap(), date("ayer").unwrap());
        assert_eq!(yesterday.1 + 1, today.0);
        let hour = crate::style::local_time(today.0).unwrap();
        assert_eq!((hour.wHour, hour.wMinute), (0, 0));
        let first = crate::style::local_time(date("2024").unwrap().0).unwrap();
        assert_eq!((first.wYear, first.wMonth, first.wDay, first.wHour), (2024, 1, 1, 0));
        assert!(date("semana").unwrap().0 < yesterday.0 && date("nunca").is_none() && date("año").is_none());
    }

    #[test]
    fn the_menu_writes_what_it_reads() {
        for (_, key, choices) in MENU {
            for value in choices.iter().flat_map(|c| [c.1.0, c.1.1]) {
                let filter = Filter::parse(&with("hola tipo:raro", key, value));
                assert!(!filter.is_plain() && filter.odd.is_none(), "{key}:{value}");
            }
        }
        assert_eq!(with("a tamaño:>1gb b", "tamaño", "<1mb"), "a b tamaño:<1mb");
        assert_eq!(with("a Tamano>1gb", "tamaño", ""), "a");
        assert_eq!(value("a tipo:fotos", "tipo"), Some("fotos"));
    }
}
