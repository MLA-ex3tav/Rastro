use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

use super::*;

#[test]
fn picks_the_first_language_it_knows() {
    let pick = |names: &[&str]| preferred(&names.iter().map(|n| n.to_string()).collect::<Vec<_>>(), &["es", "en", "pt-BR", "fr"]);
    assert_eq!(pick(&["es-MX", "en-US"]), "es");
    assert_eq!(pick(&["en-GB", "es-ES"]), "en");
    assert_eq!(pick(&["ca-ES", "fr-CA"]), "fr");
    assert_eq!(pick(&["pt-BR"]), "pt-BR");
    assert_eq!(pick(&["de-DE"]), "en");
    assert_eq!(pick(&[]), "en");
}

#[test]
fn fills_the_holes_in_any_order() {
    assert_eq!(fill("{b} / {a} {{a}} {z}", &[("a", &1), ("b", &"dos")]), "dos / 1 {a} {z}");
    let n = 3;
    assert_eq!(tf!("{n} archivos", "{n} files", n = n), "3 archivos");
}

#[test]
fn reads_a_translation_file() {
    let file = "# Francés\nname = Français\n\n# es: Copiar\nen: Copy\ntr: Copier\n\nen: a\\nb\ntr:\n";
    assert_eq!(name_in(file), Some("Français"));
    assert_eq!(entries(file).collect::<Vec<_>>(), [("Copy".into(), "Copier".into()), ("a\nb".into(), String::new())]);
}

/// El literal que empieza en `code`, ya sin escapes, y lo que viene detrás.
fn literal(code: &str) -> Option<(String, &str)> {
    let code = code.trim_start();
    if let Some(raw) = code.strip_prefix("r\"") {
        let (text, rest) = raw.split_once('"')?;
        return Some((text.to_owned(), rest));
    }
    let mut chars = code.strip_prefix('"')?.chars();
    let mut out = String::new();
    loop {
        match chars.next()? {
            '"' => return Some((out, chars.as_str())),
            '\\' => match chars.next()? {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'r' => out.push('\r'),
                'u' => {
                    let (hex, rest) = chars.as_str().strip_prefix('{')?.split_once('}')?;
                    out.push(char::from_u32(u32::from_str_radix(hex, 16).ok()?)?);
                    chars = rest.chars();
                }
                // Una línea partida: se salta el sangrado de la siguiente.
                '\r' | '\n' => chars = chars.as_str().trim_start().chars(),
                other => out.push(other),
            },
            c => out.push(c),
        }
    }
}

/// Todos los textos del código: el inglés, con sus versiones en español.
fn collect(folder: &Path, found: &mut BTreeMap<String, BTreeSet<String>>) {
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            if !path.ends_with("lang") {
                collect(&path, found);
            }
        } else if path.extension().is_some_and(|e| e == "rs") {
            let code = fs::read_to_string(&path).unwrap();
            for start in ["t!(", "tf!(", "tw!(", "Text("] {
                for (at, _) in code.match_indices(start) {
                    if code[..at].ends_with(|c: char| c.is_alphanumeric() || c == '_') {
                        continue;
                    }
                    let Some((es, rest)) = literal(&code[at + start.len()..]) else { continue };
                    let Some((en, _)) = rest.trim_start().strip_prefix(',').and_then(literal) else { continue };
                    if !en.is_empty() {
                        found.entry(en).or_default().insert(es);
                    }
                }
            }
        }
    }
}

fn holes(text: &str) -> BTreeSet<&str> {
    let mut all = BTreeSet::new();
    for part in text.replace("{{", "").split('{').skip(1) {
        if let Some((name, _)) = part.split_once('}') {
            all.insert(&text[text.find(&format!("{{{name}}}")).unwrap()..][..name.len() + 2]);
        }
    }
    all
}

fn escape(text: &str) -> String {
    text.replace('\\', r"\\").replace('\n', r"\n").replace('\t', r"\t").replace('\r', r"\r")
}

/// El archivo de un idioma al día con el código, sin perder nada de lo traducido.
fn up_to_date(file: &str, found: &BTreeMap<String, BTreeSet<String>>) -> String {
    let mut done: BTreeMap<String, String> = entries(file).filter(|e| !e.1.is_empty()).collect();
    let mut out = String::from(
        "# Traducción de Rastro. Para un idioma nuevo, copia este archivo como `lang/<código>.txt` (fr, de, pt-BR...),\n\
         # pon su nombre aquí abajo y escribe la traducción detrás de cada `tr:`. Vacío sale en inglés.\n\
         # Deja igual los huecos como {n} (se pueden cambiar de sitio), y \\n y \\t.\n\
         # Los textos «.» y «,» sueltos son el separador de decimales y el de miles.\n\
         # Las palabras de los filtros (type, folders, week...) se traducen con una sola palabra.\n",
    );
    out += &format!("name = {}\n", name_in(file).unwrap_or(""));
    for (en, es) in found {
        let es: Vec<String> = es.iter().map(|s| escape(s)).collect();
        out += &format!("\n# es: {}\nen: {}\ntr:", es.join(" | "), escape(en));
        if let Some(tr) = done.remove(en) {
            out += &format!(" {}", escape(&tr));
        }
        out += "\n";
    }
    // Lo traducido de textos que han cambiado se conserva, apartado.
    for (en, tr) in done {
        out += &format!("\n# ya no se usa\nen: {}\ntr: {}\n", escape(&en), escape(&tr));
    }
    out
}

/// No solo comprueba: pone al día `lang/plantilla.txt` y los idiomas cuando cambian los textos.
#[test]
fn translations_are_up_to_date() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut found = BTreeMap::new();
    collect(&root.join("src"), &mut found);
    assert!(found.len() > 300, "{}", found.len());
    // Lo que se escribe en la búsqueda: los nombres de los filtros y sus palabras.
    let menu = crate::filter::MENU;
    let filters: Vec<&str> = ["type", "size", "date"].into_iter().chain(menu.iter().flat_map(|part| part.2).map(|choice| choice.1.1)).collect();
    let template = root.join("lang/plantilla.txt");
    if !template.exists() {
        fs::write(&template, "").unwrap();
    }
    for entry in fs::read_dir(root.join("lang")).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|e| e != "txt") {
            continue;
        }
        let file = fs::read_to_string(&path).unwrap().replace("\r\n", "\n");
        if !path.ends_with("plantilla.txt") {
            assert!(name_in(&file).is_some(), "{}: falta `name =`", path.display());
            for (en, tr) in entries(&file).filter(|e| !e.1.is_empty() && found.contains_key(&e.0)) {
                assert!(!filters.contains(&en.as_str()) || !tr.contains(char::is_whitespace), "{}: «{en}» es un filtro y tiene que ser una sola palabra", path.display());
                assert_eq!(holes(&en), holes(&tr), "{}: los huecos no coinciden en «{en}»", path.display());
            }
        }
        let new = up_to_date(&file, &found);
        if new != file {
            fs::write(&path, new).unwrap();
        }
    }
}
