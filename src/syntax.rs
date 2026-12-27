//! Colores para el código. No entiende los lenguajes: reconoce comentarios, textos, números y palabras clave, y con eso basta para leerlo bien.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Plain,
    Comment,
    Text,
    Number,
    Word,
    /// Tipos, clases y constantes.
    Type,
    Call,
    /// Atributos, claves y directivas.
    Mark,
    Tag,
}

/// Qué queda abierto al acabar una línea.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum State {
    #[default]
    Free,
    Comment,
    /// Un texto de varias líneas, y cuál de los del lenguaje.
    Text(u8),
    /// Dentro de `<etiqueta …`.
    Tag,
}

#[derive(Clone, Copy, PartialEq)]
enum Family {
    Code,
    Markup,
    Style,
    Data,
}

pub struct Language {
    family: Family,
    line: &'static [&'static str],
    block: Option<(&'static str, &'static str)>,
    /// Los signos que abren y cierran un texto de una línea.
    quotes: &'static str,
    /// Textos que siguen en la línea siguiente.
    long: &'static [(&'static str, &'static str)],
    words: &'static str,
    /// Da igual en mayúsculas que en minúsculas.
    any_case: bool,
}

const BASE: Language = Language { family: Family::Code, line: &["//"], block: Some(("/*", "*/")), quotes: "\"'", long: &[], words: "", any_case: false };

const JS: &str = "abstract any as async await boolean break case catch class const continue debugger declare default delete do else enum export extends false finally for from function get if implements import in instanceof interface is keyof let namespace never new null number of package private protected public readonly return satisfies set static string super switch symbol this throw true try type typeof undefined unknown var void while with yield";

static RUST: Language = Language {
    quotes: "\"",
    long: &[("r#\"", "\"#"), ("r\"", "\"")],
    words: "as async await break const continue crate dyn else enum extern false fn for if impl in let loop match mod move mut pub ref return self Self static struct super trait true type union unsafe use where while bool char str u8 u16 u32 u64 u128 usize i8 i16 i32 i64 i128 isize f32 f64",
    ..BASE
};
static SCRIPT: Language = Language { long: &[("`", "`")], words: JS, ..BASE };
static PYTHON: Language = Language {
    line: &["#"],
    block: None,
    long: &[("\"\"\"", "\"\"\""), ("'''", "'''")],
    words: "False None True and as assert async await break case class continue def del elif else except finally for from global if import in is lambda match nonlocal not or pass raise return self try while with yield int str float bool list dict set tuple",
    ..BASE
};
static JAVA: Language = Language {
    long: &[("\"\"\"", "\"\"\"")],
    words: "abstract actual annotation as assert boolean break by byte case catch char class companion const constructor continue data default do double else enum extends false final finally float for fun goto if implements import in init inline inner instanceof int interface internal is lateinit lazy long native new null object open operator out override package private protected public record return sealed short static strictfp super suspend switch synchronized this throw throws transient true try typealias val var vararg void volatile when where while yield",
    ..BASE
};
static SHARP: Language = Language {
    long: &[("@\"", "\"")],
    words: "abstract as async await base bool break byte case catch char checked class const continue decimal default delegate do double else enum event explicit extern false finally fixed float for foreach get goto if implicit in init int interface internal is lock long namespace new null object operator out override params private protected public readonly record ref return sbyte sealed set short sizeof stackalloc static string struct switch this throw true try typeof uint ulong unchecked unsafe ushort using value var virtual void volatile when where while yield",
    ..BASE
};
static C: Language = Language {
    words: "alignas alignof and asm auto bool break case catch char class concept const const_cast constexpr continue decltype default delete do double dynamic_cast else enum explicit export extern false final float for friend goto if inline int long mutable namespace new noexcept not nullptr NULL operator or override private protected public register reinterpret_cast requires return short signed sizeof static static_assert static_cast struct switch template this throw true try typedef typeid typename union unsigned using virtual void volatile wchar_t while size_t uint8_t uint16_t uint32_t uint64_t int8_t int16_t int32_t int64_t",
    ..BASE
};
static GO: Language = Language {
    long: &[("`", "`")],
    words: "any append bool break byte cap case chan close const continue copy default defer delete else error fallthrough false float32 float64 for func go goto if import int int16 int32 int64 int8 interface iota len make map new nil package panic range recover return rune select string struct switch true type uint uint16 uint32 uint64 uint8 var",
    ..BASE
};
static PHP: Language = Language {
    line: &["//", "#"],
    words: "abstract and array as break callable case catch class clone const continue declare default do echo else elseif empty enum extends false final finally fn for foreach function global if implements include include_once instanceof insteadof interface isset list match namespace new null or print private protected public readonly require require_once return self static string switch this throw trait true try unset use var void while xor yield int float bool",
    any_case: true,
    ..BASE
};
static RUBY: Language = Language {
    line: &["#"],
    block: Some(("=begin", "=end")),
    words: "alias and attr_accessor attr_reader attr_writer begin break case class def defined? do else elsif end ensure false for if in include module next nil not or puts raise redo require require_relative rescue retry return self super then true undef unless until when while yield",
    ..BASE
};
static SHELL: Language = Language {
    line: &["#"],
    block: None,
    words: "alias break case cd continue do done echo elif else esac eval exec exit export false fi for function if in local printf read readonly return select set shift source then trap true unset until while",
    ..BASE
};
static POWER: Language = Language {
    line: &["#"],
    block: Some(("<#", "#>")),
    long: &[("@\"", "\"@"), ("@'", "'@")],
    words: "begin break catch class continue data do dynamicparam else elseif end enum exit filter finally for foreach from function hidden if in param process return static switch throw trap try until using var while",
    any_case: true,
    ..BASE
};
static BATCH: Language = Language {
    line: &["rem ", "::", "@rem "],
    block: None,
    quotes: "\"",
    words: "call cd choice cls copy defined del do echo else endlocal equ errorlevel exist exit for geq goto gtr if in leq lss md mkdir move neq not off on pause popd pushd rd ren rmdir set setlocal shift start title type xcopy",
    any_case: true,
    ..BASE
};
static SQL: Language = Language {
    line: &["--", "#"],
    words: "add all alter and any as asc auto_increment begin between bigint blob boolean by cascade case char check column commit constraint create cross current_timestamp database date datetime decimal declare default delete desc distinct double drop else end exec exists explain false float foreign from full function grant group having if in index inner insert int integer into is join key left like limit not null numeric offset on or order outer partition primary procedure real references return returns right rollback select set smallint table text then time timestamp transaction trigger true truncate union unique update use values varchar view when where while with",
    any_case: true,
    ..BASE
};
static STYLE: Language = Language { family: Family::Style, words: "important", ..BASE };
static MARKUP: Language = Language { family: Family::Markup, line: &[], block: Some(("<!--", "-->")), ..BASE };
static JSON: Language = Language { family: Family::Data, words: "true false null", quotes: "\"", ..BASE };
static YAML: Language = Language { family: Family::Data, line: &["#"], block: None, words: "true false null yes no on off True False", ..BASE };
static TOML: Language = Language { family: Family::Data, line: &["#"], block: None, long: &[("\"\"\"", "\"\"\""), ("'''", "'''")], words: "true false", ..BASE };
static INI: Language = Language { family: Family::Data, line: &[";", "#"], block: None, quotes: "\"", words: "true false yes no on off", any_case: true, ..BASE };
static LUA: Language = Language {
    line: &["--"],
    block: Some(("--[[", "]]")),
    long: &[("[[", "]]")],
    words: "and break do else elseif end false for function goto if in local nil not or repeat return self then true until while",
    ..BASE
};
static OTHER: Language = Language {
    line: &["//", "#"],
    words: "and as break case catch class const continue def default do elif else elsif end enum export extends false final finally fn for foreach from func function if implements import in include int interface let local module namespace new nil none null or override package private protected public require return self static string struct super switch then this throw true try type use using var void when where while with yield",
    ..BASE
};

/// El lenguaje de un archivo, o `None` si es texto corriente.
pub fn language(extension: &str, name: &str) -> Option<&'static Language> {
    Some(match extension {
        "rs" => &RUST,
        "js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx" | "mts" | "cts" => &SCRIPT,
        "py" | "pyw" | "pyi" | "gd" => &PYTHON,
        "java" | "kt" | "kts" | "scala" | "groovy" | "gradle" | "dart" | "swift" => &JAVA,
        "cs" | "csx" => &SHARP,
        "c" | "h" | "cpp" | "hpp" | "cc" | "cxx" | "hh" | "hxx" | "ino" | "m" | "mm" | "glsl" | "hlsl" | "vert" | "frag" | "wgsl" | "rc" | "idl" => &C,
        "go" => &GO,
        "php" | "phtml" => &PHP,
        "rb" | "rake" | "gemspec" => &RUBY,
        "sh" | "bash" | "zsh" | "fish" | "mk" | "dockerfile" | "cmake" => &SHELL,
        "ps1" | "psm1" | "psd1" => &POWER,
        "bat" | "cmd" => &BATCH,
        "sql" | "ddl" | "dml" | "psql" | "plsql" | "tsql" => &SQL,
        "css" | "scss" | "sass" | "less" => &STYLE,
        "html" | "htm" | "xhtml" | "xml" | "xaml" | "svg" | "vue" | "svelte" | "astro" | "csproj" | "vbproj" | "vcxproj" | "props" | "targets" | "sln" | "plist" | "manifest" | "resx" | "kml" | "gpx" | "rss" | "xsd" | "xsl" | "nuspec" | "wsdl" => &MARKUP,
        "json" | "jsonc" | "json5" | "geojson" | "webmanifest" | "ipynb" | "map" | "har" => &JSON,
        "yml" | "yaml" => &YAML,
        "toml" | "lock" => &TOML,
        "ini" | "cfg" | "conf" | "inf" | "reg" | "properties" | "env" | "editorconfig" | "gitconfig" | "desktop" | "url" | "service" => &INI,
        "lua" => &LUA,
        "r" | "pl" | "pm" | "vb" | "vbs" | "hs" | "ex" | "exs" | "clj" | "zig" | "nim" | "jl" | "tf" | "proto" | "graphql" | "asm" | "s" | "v" | "sv" | "vhd" | "pas" | "f90" | "diff" | "patch" => &OTHER,
        _ => match name.to_lowercase().as_str() {
            "makefile" | "dockerfile" | "cmakelists.txt" | ".gitignore" | ".dockerignore" | ".npmrc" | ".bashrc" | ".profile" | ".zshrc" => &SHELL,
            ".env" | ".editorconfig" | ".gitconfig" | ".gitattributes" => &INI,
            _ => return None,
        },
    })
}

fn letter(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b >= 128
}

impl Language {
    fn is_word(&self, word: &str) -> bool {
        // Las listas van en orden alfabético solo por comodidad: se busca la palabra entera.
        let found = |word: &str| {
            memchr::memmem::find_iter(self.words.as_bytes(), word.as_bytes()).any(|at| {
                let w = self.words.as_bytes();
                (at == 0 || w[at - 1] == b' ') && w.get(at + word.len()).is_none_or(|b| *b == b' ')
            })
        };
        word.len() < 20 && (found(word) || self.any_case && found(&word.to_lowercase()))
    }

    fn comment(&self, rest: &str) -> bool {
        self.line.iter().any(|m| if self.any_case { rest.get(..m.len()).is_some_and(|r| r.eq_ignore_ascii_case(m)) } else { rest.starts_with(m) })
    }

    /// Recorre una línea desde el estado en que quedó la anterior. `out` recibe dónde acaba cada trozo y de qué es.
    pub fn line(&self, text: &str, mut state: State, mut out: impl FnMut(usize, Kind)) -> State {
        let bytes = text.as_bytes();
        let mut at = 0;
        // Lo que sigue desde la línea anterior.
        loop {
            let close = match state {
                State::Comment => self.block.map(|b| b.1),
                State::Text(n) => self.long.get(n as usize).map(|l| l.1),
                _ => None,
            };
            let Some(close) = close else { break };
            let kind = if state == State::Comment { Kind::Comment } else { Kind::Text };
            match text[at..].find(close) {
                Some(end) => {
                    at += end + close.len();
                    out(at, kind);
                    state = State::Free;
                }
                None => {
                    out(bytes.len(), kind);
                    return state;
                }
            }
        }
        if self.family == Family::Markup {
            return self.markup(text, at, state, out);
        }
        let start = at;
        let mut value = false;
        while at < bytes.len() {
            let (b, rest) = (bytes[at], &text[at..]);
            if b == b' ' || b == b'\t' {
                at += 1;
                while at < bytes.len() && matches!(bytes[at], b' ' | b'\t') {
                    at += 1;
                }
                out(at, Kind::Plain);
                continue;
            }
            if let Some((open, _)) = self.block.filter(|b| rest.starts_with(b.0)) {
                at += open.len();
                let close = self.block.unwrap().1;
                match text[at..].find(close) {
                    Some(end) => at += end + close.len(),
                    None => {
                        out(bytes.len(), Kind::Comment);
                        return State::Comment;
                    }
                }
                out(at, Kind::Comment);
                continue;
            }
            // «#» en medio de una palabra no es un comentario en los archivos de datos ni en la consola.
            if self.comment(rest) && (!matches!(b, b'#' | b';' | b'r' | b'R') || at == start || matches!(bytes[at - 1], b' ' | b'\t' | b';' | b'&' | b'(')) {
                out(bytes.len(), Kind::Comment);
                return State::Free;
            }
            if let Some((n, (open, close))) = self.long.iter().enumerate().find(|(_, l)| rest.starts_with(l.0) && (!l.0.starts_with('r') || at == 0 || !letter(bytes[at - 1]))) {
                at += open.len();
                match text[at..].find(close) {
                    Some(end) => at += end + close.len(),
                    None => {
                        out(bytes.len(), Kind::Text);
                        return State::Text(n as u8);
                    }
                }
                out(at, Kind::Text);
                continue;
            }
            if self.quotes.as_bytes().contains(&b) {
                let from = at;
                at += 1;
                while at < bytes.len() && bytes[at] != b {
                    at += if bytes[at] == b'\\' && self.family != Family::Style && at + 1 < bytes.len() { 2 } else { 1 };
                }
                at = (at + 1).min(bytes.len());
                while !text.is_char_boundary(at) {
                    at += 1;
                }
                // Un apóstrofo suelto en un archivo de datos no abre nada.
                if self.family == Family::Data && b == b'\'' && from > 0 && letter(bytes[from - 1]) {
                    at = from + 1;
                    out(at, Kind::Plain);
                    continue;
                }
                let key = self.family == Family::Data && text[at..].trim_start().starts_with([':', '=']);
                out(at, if key { Kind::Mark } else { Kind::Text });
                continue;
            }
            // Un carácter de Rust: 'a', '\n'. Lo demás con apóstrofo es una vida.
            if b == b'\'' {
                let inside = rest[1..].chars().next();
                let size = match inside { Some('\\') => rest[2..].find('\'').map(|e| e + 3).filter(|s| *s < 14), Some(c) if rest[1 + c.len_utf8()..].starts_with('\'') => Some(2 + c.len_utf8()), _ => None };
                at += size.unwrap_or(1);
                if size.is_none() {
                    while at < bytes.len() && letter(bytes[at]) {
                        at += 1;
                    }
                }
                out(at, if size.is_some() { Kind::Text } else { Kind::Mark });
                continue;
            }
            if b.is_ascii_digit() || b == b'#' && self.family == Family::Style && bytes.get(at + 1).is_some_and(u8::is_ascii_hexdigit) && value {
                at += 1;
                while at < bytes.len() && (bytes[at].is_ascii_alphanumeric() || matches!(bytes[at], b'_' | b'%') || bytes[at] == b'.' && bytes.get(at + 1).is_some_and(u8::is_ascii_digit)) {
                    at += 1;
                }
                out(at, Kind::Number);
                continue;
            }
            let first = letter(b) || matches!(b, b'$' | b'@' | b'#') && bytes.get(at + 1).is_some_and(|n| letter(*n)) || b == b'-' && self.family == Family::Style && bytes.get(at + 1).is_some_and(|n| letter(*n) || *n == b'-');
            if first {
                let from = at;
                at += 1;
                let dash = matches!(self.family, Family::Style | Family::Data);
                while at < bytes.len() && (letter(bytes[at]) || dash && matches!(bytes[at], b'-') || self.family == Family::Data && bytes[at] == b'.') {
                    at += 1;
                }
                let word = &text[from..at];
                let next = text[at..].trim_start();
                let kind = match self.family {
                    Family::Data if next.starts_with([':', '=']) && !value => Kind::Mark,
                    Family::Data if text.trim_start().starts_with('[') && !value => Kind::Type,
                    Family::Data if self.is_word(word) => Kind::Word,
                    Family::Data => Kind::Plain,
                    Family::Style if b == b'@' => Kind::Word,
                    Family::Style if next.starts_with(':') && !value && !text.trim_end().ends_with(['{', ',']) => Kind::Mark,
                    Family::Style if text[at..].starts_with('(') => Kind::Call,
                    Family::Style if value => Kind::Plain,
                    Family::Style => Kind::Tag,
                    _ if matches!(b, b'@' | b'#') => Kind::Mark,
                    _ if b == b'$' => Kind::Mark,
                    // En un objeto, «from: …» o «x.type» no son palabras clave.
                    _ if from > 0 && bytes[from - 1] == b'.' && (from < 2 || bytes[from - 2] != b'.') => if text[at..].starts_with('(') { Kind::Call } else { Kind::Plain },
                    _ if self.is_word(word) => Kind::Word,
                    _ if text[at..].starts_with('(') || text[at..].starts_with("!(") => Kind::Call,
                    _ if word.starts_with(|c: char| c.is_uppercase()) => Kind::Type,
                    _ => Kind::Plain,
                };
                out(at, kind);
                continue;
            }
            match b {
                b':' | b'=' => value = true,
                b';' | b'{' | b'}' | b',' => value = self.family == Family::Style && b == b',' && value,
                _ => {}
            }
            at += rest.chars().next().map_or(1, char::len_utf8);
            out(at, Kind::Plain);
        }
        State::Free
    }

    fn markup(&self, text: &str, mut at: usize, state: State, mut out: impl FnMut(usize, Kind)) -> State {
        let bytes = text.as_bytes();
        let mut inside = state == State::Tag;
        while at < bytes.len() {
            let rest = &text[at..];
            if !inside {
                if rest.starts_with("<!--") {
                    match rest.find("-->") {
                        Some(end) => at += end + 3,
                        None => {
                            out(bytes.len(), Kind::Comment);
                            return State::Comment;
                        }
                    }
                    out(at, Kind::Comment);
                    continue;
                }
                if rest.starts_with('<') && rest[1..].starts_with(|c: char| c.is_alphabetic() || matches!(c, '/' | '?' | '!')) {
                    at += 1;
                    while at < bytes.len() && (letter(bytes[at]) || matches!(bytes[at], b'/' | b'?' | b'!' | b':' | b'-' | b'.')) {
                        at += 1;
                    }
                    out(at, Kind::Tag);
                    inside = true;
                    continue;
                }
                if rest.starts_with('&')
                    && let Some(end) = rest.find(';').filter(|e| *e < 12)
                {
                    at += end + 1;
                    out(at, Kind::Number);
                    continue;
                }
                let first = rest.chars().next().map_or(1, char::len_utf8);
                let end = rest[first..].find(['<', '&']).map_or(rest.len(), |e| e + first);
                at += end;
                out(at, Kind::Plain);
                continue;
            }
            match bytes[at] {
                b'>' => {
                    at += 1;
                    out(at, Kind::Tag);
                    inside = false;
                }
                b'/' | b'?' => {
                    at += 1;
                    out(at, Kind::Tag);
                }
                q @ (b'"' | b'\'') => {
                    at = text[at + 1..].find(q as char).map_or(bytes.len(), |e| at + e + 2);
                    out(at, Kind::Text);
                }
                b if letter(b) || b == b'@' || b == b':' => {
                    at += 1;
                    while at < bytes.len() && (letter(bytes[at]) || matches!(bytes[at], b'-' | b':' | b'.')) {
                        at += 1;
                    }
                    out(at, Kind::Mark);
                }
                _ => {
                    at += rest.chars().next().map_or(1, char::len_utf8);
                    out(at, Kind::Plain);
                }
            }
        }
        if inside { State::Tag } else { State::Free }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds<'a>(extension: &str, text: &'a str, state: State) -> (Vec<(&'a str, Kind)>, State) {
        let (mut from, mut out) = (0, Vec::new());
        let end = language(extension, "").unwrap().line(text, state, |to, kind| {
            assert!(to >= from && text.is_char_boundary(to), "{text}: {from} {to}");
            if kind != Kind::Plain {
                out.push((&text[from..to], kind));
            }
            from = to;
        });
        assert_eq!(from, text.len(), "{text}");
        (out, end)
    }

    #[test]
    fn colours_rust() {
        let (found, end) = kinds("rs", "let x: &'a str = foo(\"a \\\" b\", 'c', 0x1F); // fin", State::Free);
        for wanted in [("let", Kind::Word), ("'a", Kind::Mark), ("foo", Kind::Call), ("\"a \\\" b\"", Kind::Text), ("'c'", Kind::Text), ("0x1F", Kind::Number), ("// fin", Kind::Comment)] {
            assert!(found.contains(&wanted), "{wanted:?} {found:?}");
        }
        assert_eq!(end, State::Free);
    }

    #[test]
    fn remembers_what_was_left_open() {
        assert_eq!(kinds("rs", "a /* b", State::Free).1, State::Comment);
        let (found, end) = kinds("rs", "c */ let", State::Comment);
        assert_eq!((found, end), (vec![("c */", Kind::Comment), ("let", Kind::Word)], State::Free));
        assert_eq!(kinds("py", "x = \"\"\"uno", State::Free).1, State::Text(0));
        assert_eq!(kinds("py", "dos\"\"\" + 1", State::Text(0)).1, State::Free);
        assert_eq!(kinds("html", "<a href='x'", State::Free).1, State::Tag);
        assert_eq!(kinds("html", "id=b>texto", State::Tag), (vec![("id", Kind::Mark), ("b", Kind::Mark), (">", Kind::Tag)], State::Free));
    }

    #[test]
    fn tells_keys_from_values() {
        let (found, _) = kinds("json", "  \"nombre\": \"valor\", \"n\": 12.5, \"b\": true", State::Free);
        assert_eq!(found, [("\"nombre\"", Kind::Mark), ("\"valor\"", Kind::Text), ("\"n\"", Kind::Mark), ("12.5", Kind::Number), ("\"b\"", Kind::Mark), ("true", Kind::Word)]);
        let (found, _) = kinds("css", "  color: #ff0033; margin: 0 auto;", State::Free);
        assert!(found.contains(&("color", Kind::Mark)) && found.contains(&("#ff0033", Kind::Number)));
        assert!(kinds("yml", "a: http://x#y # nota", State::Free).0.contains(&("# nota", Kind::Comment)));
    }

    #[test]
    fn never_breaks_on_odd_text() {
        for extension in ["rs", "js", "py", "html", "css", "json", "yml", "ini", "sql", "bat", "ps1", "lua", "rb"] {
            for text in ["", "'", "\"\\", "ñ'ü\"é\\ñ", "'\\ñ", "<", "<ñ", "&ñ;", "@", "#", "$ñ", "/*", "*/", "`", "r#\"", "😀'😀'", "<a \"ñ", "0.ñ", "--ñ"] {
                for state in [State::Free, State::Comment, State::Text(0), State::Tag] {
                    kinds(extension, text, state);
                }
            }
        }
    }
}
