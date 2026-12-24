//! Índice en memoria: todos los nombres, ya normalizados, seguidos en un solo bloque.

use memchr::memmem;
use rayon::prelude::*;
use rustc_hash::FxHashMap;
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

const CHUNK: usize = 8_192;
const KEEP_PER_CHUNK: usize = 200;
/// Número de registro del directorio raíz en cualquier volumen NTFS.
const ROOT_RECORD: u64 = 5;

/// Minúsculas y sin acentos, para que "Informacion" encuentre "INFORMACIÓN".
pub fn fold(text: &str, out: &mut Vec<u8>) {
    if text.is_ascii() {
        out.extend(text.bytes().map(|b| b.to_ascii_lowercase()));
        return;
    }
    let mut buf = [0; 4];
    for c in text.nfd().filter(|c| !is_combining_mark(*c)).flat_map(char::to_lowercase) {
        out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
    }
}

/// Palabras de una búsqueda, normalizadas.
fn words(query: &str) -> Vec<Vec<u8>> {
    let folded = query.split_whitespace().map(|w| {
        let mut out = Vec::new();
        fold(w, &mut out);
        out
    });
    folded.filter(|w| !w.is_empty()).collect()
}

#[derive(Clone, Copy)]
struct Entry {
    id: u64,
    parent: u64,
    slot: u32,
    volume: u8,
    dir: bool,
    alive: bool,
}

/// Un nombre escrito en los bloques. Renombrar crea otro y deja este sin dueño.
#[derive(Clone, Copy)]
struct Slot {
    entry: u32,
    name: u32,
    folded: u32,
}

#[derive(Default)]
struct Volume {
    root: String,
    by_id: FxHashMap<u64, u32>,
}

#[derive(Default)]
pub struct Index {
    volumes: Vec<Volume>,
    entries: Vec<Entry>,
    slots: Vec<Slot>,
    names: Vec<u8>,
    /// Nombres normalizados separados por NUL, que no puede aparecer en un nombre.
    folded: Vec<u8>,
    dead: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    pub name: String,
    pub folder: String,
    pub dir: bool,
}

/// Lo encontrado en una carpeta: nombre, si es carpeta y cuánto se parece a lo buscado (menos es mejor).
pub struct Group {
    pub folder: String,
    pub names: Vec<(String, bool, u32)>,
    pub noise: u32,
}

/// Lo que pesa estar en la papelera.
const BIN: u32 = 20_000;

/// Parte del índice en la que se busca.
#[derive(Clone, Copy)]
enum Scope {
    All,
    Volume(u8),
    Folder(u8, u64),
}

#[derive(Default)]
pub struct Found {
    pub hits: Vec<Hit>,
    pub total: usize,
}

impl Index {
    pub fn len(&self) -> usize {
        self.volumes.iter().map(|v| v.by_id.len()).sum()
    }

    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn volume(&self, root: &str) -> Option<u8> {
        self.volumes.iter().position(|v| v.root == root).map(|i| i as u8)
    }

    /// Da de alta un volumen, o vacía el que ya tenía esa raíz.
    pub fn open_volume(&mut self, root: &str) -> u8 {
        let at = self.volumes.iter().position(|v| v.root == root).unwrap_or_else(|| {
            self.volumes.push(Volume { root: root.to_owned(), ..Default::default() });
            self.volumes.len() - 1
        });
        let old = std::mem::take(&mut self.volumes[at].by_id);
        self.dead += old.len();
        for entry in old.into_values() {
            self.entries[entry as usize].alive = false;
        }
        at as u8
    }

    pub fn upsert(&mut self, volume: u8, id: u64, parent: u64, dir: bool, name: &str) {
        let slot = self.slots.len() as u32;
        let next = self.entries.len() as u32;
        let entry = *self.volumes[volume as usize].by_id.entry(id).or_insert(next);
        let value = Entry { id, parent, slot, volume, dir, alive: true };
        if entry == next {
            self.entries.push(value);
        } else {
            let old = self.entries[entry as usize];
            if self.name(old.slot) == name {
                self.entries[entry as usize] = Entry { slot: old.slot, ..value };
                return;
            }
            self.entries[entry as usize] = value;
            self.dead += 1;
        }
        self.slots.push(Slot { entry, name: self.names.len() as u32, folded: self.folded.len() as u32 });
        self.names.extend_from_slice(name.as_bytes());
        fold(name, &mut self.folded);
        self.folded.push(0);
    }

    pub fn remove(&mut self, volume: u8, id: u64) {
        if let Some(entry) = self.volumes[volume as usize].by_id.remove(&id) {
            self.entries[entry as usize].alive = false;
            self.dead += 1;
        }
    }

    /// Reescribe los bloques cuando los nombres sin dueño empiezan a pesar.
    pub fn compact_if_needed(&mut self) {
        if self.dead < 100_000 || self.dead * 4 < self.slots.len() {
            return;
        }
        let mut fresh = Index::default();
        for v in &self.volumes {
            fresh.volumes.push(Volume { root: v.root.clone(), ..Default::default() });
        }
        for e in self.entries.iter().filter(|e| e.alive) {
            fresh.upsert(e.volume, e.id, e.parent, e.dir, self.name(e.slot));
        }
        *self = fresh;
    }

    fn name(&self, slot: u32) -> &str {
        let start = self.slots[slot as usize].name as usize;
        let end = self.slots.get(slot as usize + 1).map_or(self.names.len(), |s| s.name as usize);
        std::str::from_utf8(&self.names[start..end]).unwrap_or_default()
    }

    fn folded_end(&self, slot: usize) -> usize {
        self.slots.get(slot + 1).map_or(self.folded.len(), |s| s.folded as usize) - 1
    }

    /// Carpeta que contiene la entrada, o `None` si su cadena de padres no llega a la raíz.
    fn folder(&self, entry: &Entry) -> Option<String> {
        let volume = &self.volumes[entry.volume as usize];
        let (mut parts, mut parent) = (Vec::new(), entry.parent);
        while parent & 0xFFFF_FFFF_FFFF != ROOT_RECORD {
            let above = &self.entries[*volume.by_id.get(&parent)? as usize];
            if parts.len() > 512 {
                return None;
            }
            parts.push(self.name(above.slot));
            parent = above.parent;
        }
        let mut path = volume.root.clone();
        for part in parts.iter().rev() {
            path.push_str(part);
            path.push('\\');
        }
        Some(path)
    }

    #[cfg(test)]
    fn path(&self, (volume, id): (u8, u64)) -> Option<String> {
        let entry = &self.entries[*self.volumes[volume as usize].by_id.get(&id)? as usize];
        Some(self.folder(entry)? + self.name(entry.slot))
    }

    /// Traduce una ruta. `None` si esa carpeta no está en el índice.
    fn scope(&self, folder: &str) -> Option<Scope> {
        if folder.is_empty() {
            return Some(Scope::All);
        }
        let wanted = format!("{}\\", folder.trim_end_matches('\\')).to_lowercase();
        for (at, volume) in self.volumes.iter().enumerate() {
            let root = volume.root.to_lowercase();
            // La raíz indexada puede estar dentro de lo pedido (solo la carpeta personal).
            if root.starts_with(&wanted) {
                return Some(Scope::Volume(at as u8));
            }
            let Some(inside) = wanted.strip_prefix(&root) else { continue };
            let name = inside.trim_end_matches('\\').rsplit('\\').next()?;
            let found = self.entries.par_iter().find_any(|e| {
                e.alive
                    && e.dir
                    && e.volume as usize == at
                    && self.name(e.slot).to_lowercase() == name
                    && self.folder(e).is_some_and(|f| format!("{f}{name}\\").to_lowercase() == wanted)
            });
            return found.map(|e| Scope::Folder(e.volume, e.id));
        }
        None
    }

    fn within(&self, entry: &Entry, scope: Scope) -> bool {
        match scope {
            Scope::All => true,
            Scope::Volume(volume) => entry.volume == volume,
            Scope::Folder(volume, folder) => {
                if entry.volume != volume {
                    return false;
                }
                let by_id = &self.volumes[volume as usize].by_id;
                let mut parent = entry.parent;
                for _ in 0..512 {
                    if parent == folder {
                        return true;
                    }
                    let Some(&above) = by_id.get(&parent) else { return false };
                    parent = self.entries[above as usize].parent;
                }
                false
            }
        }
    }

    /// Busca dentro de `folder` (vacío: en todo). `None` si esa carpeta no está en el índice.
    /// Todas las palabras deben aparecer en el nombre, en cualquier orden.
    pub fn search_in(&self, folder: &str, query: &str, limit: usize) -> Option<Found> {
        Some(self.find(self.scope(folder)?, query, limit))
    }

    /// Todo lo que contiene las palabras y además pasa `accepts` (nombre ya normalizado, y si es carpeta), por carpetas.
    /// Primero las carpetas donde la gente guarda sus cosas; la papelera no sale.
    pub fn gather(&self, folder: &str, query: &str, accepts: &(dyn Fn(&[u8], bool) -> bool + Sync)) -> Option<Vec<Group>> {
        let scope = self.scope(folder)?;
        let words = words(query);
        let whole = words.join(&b' ');
        let finders: Vec<_> = words.iter().map(memmem::Finder::new).collect();
        let found: Vec<(u32, u32)> = (0..self.entries.len() as u32)
            .into_par_iter()
            .with_min_len(4_096)
            .filter_map(|at| {
                let entry = &self.entries[at as usize];
                if !entry.alive {
                    return None;
                }
                let slot = entry.slot as usize;
                let name = &self.folded[self.slots[slot].folded as usize..self.folded_end(slot)];
                let fits = accepts(name, entry.dir) && finders.iter().all(|f| f.find(name).is_some()) && self.within(entry, scope);
                fits.then(|| (at, if words.is_empty() { 0 } else { score(name, &whole, &words) }))
            })
            .collect();
        let mut by_folder: FxHashMap<(u8, u64), Vec<(u32, u32)>> = FxHashMap::default();
        for (at, score) in found {
            let entry = &self.entries[at as usize];
            by_folder.entry((entry.volume, entry.parent)).or_default().push((at, score));
        }
        let mut groups: Vec<Group> = by_folder
            .into_par_iter()
            .filter_map(|(_, all)| {
                let folder = self.folder(&self.entries[all[0].0 as usize])?;
                let noise = noise(&folder);
                let names = all.into_iter().map(|(at, score)| {
                    let entry = &self.entries[at as usize];
                    (self.name(entry.slot).to_owned(), entry.dir, score)
                });
                (noise < BIN).then(|| Group { names: names.collect(), folder, noise })
            })
            .collect();
        groups.par_sort_unstable_by(|a, b| (a.noise, &a.folder).cmp(&(b.noise, &b.folder)));
        Some(groups)
    }

    #[cfg(test)]
    pub fn search(&self, query: &str, limit: usize) -> Found {
        self.find(Scope::All, query, limit)
    }

    fn find(&self, scope: Scope, query: &str, limit: usize) -> Found {
        let words = words(query);
        let Some(longest) = (0..words.len()).max_by_key(|&i| words[i].len()) else {
            return Found { hits: Vec::new(), total: 0 };
        };
        let whole = words.join(&b' ');
        let finder = memmem::Finder::new(&words[longest]);
        let others: Vec<_> = (0..words.len()).filter(|&i| i != longest).map(|i| memmem::Finder::new(&words[i])).collect();

        let parts: Vec<(usize, Vec<(u32, u32)>)> = (0..self.slots.len().div_ceil(CHUNK))
            .into_par_iter()
            .map(|chunk| {
                let (first, last) = (chunk * CHUNK, ((chunk + 1) * CHUNK).min(self.slots.len()));
                let end = self.folded_end(last - 1);
                let (mut at, mut slot) = (self.slots[first].folded as usize, first);
                let (mut total, mut best) = (0, Vec::new());
                while at < end
                    && let Some(found) = finder.find(&self.folded[at..end])
                {
                    let position = at + found;
                    slot += self.slots[slot..last].partition_point(|s| s.folded as usize <= position) - 1;
                    let name = &self.folded[self.slots[slot].folded as usize..self.folded_end(slot)];
                    at = self.folded_end(slot) + 1;
                    let entry = &self.entries[self.slots[slot].entry as usize];
                    if entry.alive && entry.slot as usize == slot && others.iter().all(|f| f.find(name).is_some()) && self.within(entry, scope) {
                        total += 1;
                        best.push((score(name, &whole, &words), self.slots[slot].entry));
                    }
                    slot += 1;
                    if slot >= last {
                        break;
                    }
                }
                if best.len() > KEEP_PER_CHUNK {
                    best.select_nth_unstable(KEEP_PER_CHUNK);
                    best.truncate(KEEP_PER_CHUNK);
                }
                (total, best)
            })
            .collect();

        let total = parts.iter().map(|p| p.0).sum();
        let mut best: Vec<_> = parts.into_iter().flat_map(|p| p.1).collect();
        best.sort_unstable();
        best.truncate(2_000.max(limit));
        let mut ranked: Vec<_> = best
            .into_iter()
            .filter_map(|(score, entry)| {
                let entry = &self.entries[entry as usize];
                let folder = self.folder(entry)?;
                Some((score + noise(&folder), folder.len(), folder, entry))
            })
            .collect();
        ranked.sort_by(|a, b| (a.0, a.1, &a.2).cmp(&(b.0, b.1, &b.2)));
        let hits = ranked
            .into_iter()
            .take(limit)
            .map(|(_, _, folder, e)| Hit { name: self.name(e.slot).to_owned(), folder, dir: e.dir })
            .collect();
        Found { hits, total }
    }
}

/// Menor es mejor: nombre exacto, sin extensión, prefijo, inicio de palabra, interior.
fn score(name: &[u8], whole: &[u8], words: &[Vec<u8>]) -> u32 {
    let stem = name.iter().rposition(|&b| b == b'.').filter(|&i| i > 0).map_or(name, |i| &name[..i]);
    let starts_word = |word: &Vec<u8>| {
        memmem::find_iter(name, word).any(|i| i == 0 || !name[i - 1].is_ascii_alphanumeric() || word[0] == b'.')
    };
    let tier = if name == whole {
        0
    } else if stem == whole {
        1
    } else if name.starts_with(whole) {
        2
    } else if words.iter().all(starts_word) {
        3
    } else {
        4
    };
    tier * 1_000 + name.len().min(999) as u32
}

fn contains_ascii_ci(haystack: &[u8], needle_lower: &[u8]) -> bool {
    haystack.windows(needle_lower.len()).any(|w| w.eq_ignore_ascii_case(needle_lower))
}

/// Carpetas que casi nunca contienen lo que alguien busca a mano.
fn noise(folder: &str) -> u32 {
    let bytes = folder.as_bytes();
    if contains_ascii_ci(bytes, b"\\$recycle.bin\\") {
        return BIN;
    }
    // Lo que empieza por punto lo guardan los programas para ellos.
    const NOISY: [&[u8]; 7] = [b":\\windows\\", b"\\appdata\\", b"\\programdata\\", b"\\node_modules\\", b"\\target\\", b"\\$", b"\\."];
    if NOISY.iter().any(|n| contains_ascii_ci(bytes, n)) { 5_000 } else { 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOT: u64 = 0x0005_0000_0000_0005;

    fn sample() -> (Index, u8) {
        let mut ix = Index::default();
        let c = ix.open_volume("C:\\");
        // El hijo llega antes que el padre, como puede pasar en la MFT.
        ix.upsert(c, 20, 10, false, "Información anual.PDF");
        ix.upsert(c, 10, ROOT, true, "Trabajo");
        ix.upsert(c, 30, ROOT, true, "Windows");
        ix.upsert(c, 31, 30, false, "informe.txt");
        ix.upsert(c, 21, 10, false, "mi informe.txt");
        (ix, c)
    }

    #[test]
    fn gathers_by_folder_without_words() {
        let (ix, _) = sample();
        let all = |folder: &str, query: &str| -> Vec<String> {
            let groups = ix.gather(folder, query, &|name, dir| !dir && name.ends_with(b".txt")).unwrap();
            groups.into_iter().flat_map(|g| g.names.into_iter().map(move |n| format!("{}{}", g.folder, n.0))).collect()
        };
        // Lo de Windows va al final.
        assert_eq!(all("", ""), ["C:\\Trabajo\\mi informe.txt", "C:\\Windows\\informe.txt"]);
        assert_eq!(all("C:\\Trabajo", ""), ["C:\\Trabajo\\mi informe.txt"]);
        assert!(all("", "anual").is_empty() && ix.gather("D:\\x", "", &|_, _| true).is_none());
    }

    fn names(ix: &Index, q: &str) -> Vec<String> {
        ix.search(q, 50).hits.into_iter().map(|h| h.name).collect()
    }

    #[test]
    fn ignores_case_accents_and_word_order() {
        let (ix, _) = sample();
        assert_eq!(names(&ix, "ANUAL informacion"), ["Información anual.PDF"]);
        assert_eq!(ix.search(".pdf", 9).hits[0].folder, "C:\\Trabajo\\");
        assert!(names(&ix, "   ").is_empty());
        assert!(names(&ix, "informe anual").is_empty());
    }

    #[test]
    fn searches_inside_one_folder() {
        let (mut ix, c) = sample();
        ix.upsert(c, 40, 21_000, true, "Trabajo");
        ix.upsert(c, 21_000, ROOT, true, "Otro");
        ix.upsert(c, 41, 40, false, "informe lejano.txt");
        let count = |folder: &str| ix.search_in(folder, "informe", 9).map(|f| f.total);
        assert_eq!(count(""), Some(3));
        assert_eq!(count("C:\\"), Some(3));
        assert_eq!(count("c:\\TRABAJO"), Some(1));
        assert_eq!(count("C:\\Otro\\"), Some(1));
        assert_eq!(count("C:\\Otro\\Trabajo"), Some(1));
        assert_eq!(count("C:\\nada"), None);
        assert_eq!(count("D:\\"), None);
    }

    #[test]
    fn system_folders_rank_last() {
        let (ix, _) = sample();
        assert_eq!(names(&ix, "informe"), ["mi informe.txt", "informe.txt"]);
    }

    #[test]
    fn renames_moves_and_deletes_apply() {
        let (mut ix, c) = sample();
        ix.upsert(c, 10, ROOT, true, "Archivo");
        assert_eq!(ix.path((c, 20)).unwrap(), "C:\\Archivo\\Información anual.PDF");
        assert!(names(&ix, "trabajo").is_empty());
        ix.upsert(c, 20, 30, false, "Información anual.PDF");
        assert_eq!(ix.search("anual", 9).hits[0].folder, "C:\\Windows\\");
        assert_eq!(ix.search("anual", 9).total, 1);
        ix.remove(c, 20);
        assert!(names(&ix, "anual").is_empty());
        assert!(ix.path((c, 20)).is_none());
        assert_eq!(ix.len(), 4);
        ix.open_volume("C:\\");
        assert!(ix.is_empty() && names(&ix, "informe").is_empty());
    }

    #[test]
    fn search_agrees_with_a_naive_scan_across_chunks_and_compaction() {
        let mut ix = Index::default();
        let c = ix.open_volume("C:\\");
        for i in 0..150_000u64 {
            ix.upsert(c, 100 + i, ROOT, false, &format!("f{}.dat", i * 7919 % 150_000));
        }
        for i in 0..110_000 {
            ix.remove(c, 100 + i);
        }
        let expected = (110_000..150_000u64).filter(|i| format!("f{}.dat", i * 7919 % 150_000).contains("99")).count();
        assert_eq!(ix.search("99", 10).total, expected);
        ix.compact_if_needed();
        assert_eq!(ix.slots.len(), 40_000);
        assert_eq!(ix.search("99", 10).total, expected);
    }
}
