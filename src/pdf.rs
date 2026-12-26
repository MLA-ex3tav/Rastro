//! PDF con el motor de Windows, en otro proceso y sin permisos: un archivo dañado o malicioso no llega a Rastro ni a tus archivos.
//!
//! El ayudante es este mismo `.exe`. Recibe el PDF por su entrada y devuelve por la salida las medidas y las páginas que se le piden.

use std::{
    io::{self, Read, Write},
    os::windows::process::CommandExt,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::{
        Arc, Mutex,
        mpsc::{Sender, channel},
    },
    thread,
    time::Duration,
};

use windows::{
    Data::Pdf::{PdfDocument, PdfPageRenderOptions},
    Storage::Streams::{DataWriter, InMemoryRandomAccessStream},
    Win32::System::{
        Com::IStream,
        WinRT::{CreateStreamOverRandomAccessStream, RO_INIT_MULTITHREADED, RoInitialize},
    },
    core::GUID,
};
use windows_sys::Win32::{
    Foundation::CloseHandle,
    Security::{
        CreateWellKnownSid, SID_AND_ATTRIBUTES, SetTokenInformation, TOKEN_ADJUST_DEFAULT, TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TokenIntegrityLevel, WinLowLabelSid,
    },
    System::{
        SystemServices::SE_GROUP_INTEGRITY,
        Threading::{CREATE_NO_WINDOW, GetCurrentProcess, OpenProcessToken},
    },
};

use crate::picture::{self, Picture};

pub const LIMIT: u64 = 300 << 20;
const PAGES: u32 = 5000;
/// Lo más grande que se pide una página.
const PIXELS: f64 = 24e6;
const PATIENCE: Duration = Duration::from_secs(20);

const FINE: u32 = 0;
const BROKEN: u32 = 1;
const LOCKED: u32 = 2;

pub enum Problem {
    Locked,
    Broken,
}

/// Mata al ayudante al soltarlo, aunque esté a medias.
pub struct Leash(Mutex<Child>);

impl Leash {
    pub fn cut(&self) {
        if let Ok(mut child) = self.0.lock() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for Leash {
    fn drop(&mut self) {
        self.cut();
    }
}

/// Un PDF abierto.
pub struct Pdf {
    /// Ancho y alto de cada página, a 96 ppp.
    pub sizes: Vec<(f32, f32)>,
    leash: Arc<Leash>,
    input: ChildStdin,
    output: ChildStdout,
}

/// Pide páginas: siempre manda la última lista.
pub struct Requests {
    leash: Arc<Leash>,
    ask: Sender<Vec<(usize, u32)>>,
}

impl Requests {
    pub fn want(&self, pages: Vec<(usize, u32)>) {
        let _ = self.ask.send(pages);
    }
}

impl Drop for Requests {
    fn drop(&mut self) {
        self.leash.cut();
    }
}

/// Este mismo `.exe` haciendo un encargo aparte. Si tarda demasiado, se corta.
pub struct Helper {
    leash: Arc<Leash>,
    pub input: ChildStdin,
    pub output: ChildStdout,
    done: Sender<()>,
}

/// Uno que recibe un archivo ya abierto como entrada.
pub struct Listener<R = ChildStdout> {
    pub leash: Arc<Leash>,
    pub output: R,
    _done: Sender<()>,
}

impl<R> Listener<R> {
    pub fn map<S>(self, wrap: impl FnOnce(R) -> S) -> Listener<S> {
        Listener { leash: self.leash, output: wrap(self.output), _done: self._done }
    }
}

fn spawn(task: &str, input: Stdio) -> io::Result<(Child, ChildStdout)> {
    // En las pruebas el ayudante es el programa de verdad.
    let program = if cfg!(test) { std::env::var_os("RASTRO_EXE") } else { None };
    let mut child = Command::new(program.map_or_else(std::env::current_exe, |p| Ok(p.into()))?)
        .arg(task)
        .stdin(input)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()?;
    let output = child.stdout.take().unwrap();
    Ok((child, output))
}

/// Un archivo que lo deje pensando no puede dejar esperando a los demás. Sin `patience`, hasta que alguien lo corte.
fn hold(child: Child, patience: Option<Duration>) -> (Arc<Leash>, Sender<()>) {
    let leash = Arc::new(Leash(Mutex::new(child)));
    let (done, wait) = channel::<()>();
    let Some(patience) = patience else { return (leash, done) };
    let guard = Arc::downgrade(&leash);
    thread::spawn(move || {
        if wait.recv_timeout(patience) == Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            && let Some(leash) = guard.upgrade()
        {
            leash.cut();
        }
    });
    (leash, done)
}

impl Helper {
    pub fn start(task: &str) -> io::Result<Helper> {
        let (mut child, output) = spawn(task, Stdio::piped())?;
        let input = child.stdin.take().unwrap();
        let (leash, done) = hold(child, Some(PATIENCE));
        Ok(Helper { leash, input, output, done })
    }

    pub fn with_input(task: &str, input: Stdio, patience: Option<Duration>) -> io::Result<Listener> {
        let (child, output) = spawn(task, input)?;
        let (leash, done) = hold(child, patience);
        Ok(Listener { leash, output, _done: done })
    }
}

pub fn number(from: &mut (impl Read + ?Sized)) -> io::Result<u32> {
    let mut four = [0; 4];
    from.read_exact(&mut four)?;
    Ok(u32::from_le_bytes(four))
}

pub fn say(to: &mut impl Write, n: u32) -> io::Result<()> {
    to.write_all(&n.to_le_bytes())
}

impl Pdf {
    pub fn open(bytes: &[u8]) -> Result<Pdf, Problem> {
        let broken = |_| Problem::Broken;
        let Helper { leash, mut input, mut output, done } = Helper::start("--pdf").map_err(broken)?;
        let mut start = || -> io::Result<Result<Vec<(f32, f32)>, Problem>> {
            say(&mut input, bytes.len() as u32)?;
            input.write_all(bytes)?;
            input.flush()?;
            match number(&mut output)? {
                FINE => {}
                LOCKED => return Ok(Err(Problem::Locked)),
                _ => return Ok(Err(Problem::Broken)),
            }
            let count = number(&mut output)?.min(PAGES);
            let size = |n: u32| f32::from_bits(n).clamp(1.0, 20_000.0);
            (0..count).map(|_| Ok((size(number(&mut output)?), size(number(&mut output)?)))).collect::<io::Result<_>>().map(Ok)
        };
        let sizes = start().map_err(broken)??;
        let _ = done.send(());
        if sizes.is_empty() { Err(Problem::Broken) } else { Ok(Pdf { sizes, leash, input, output }) }
    }

    /// Desde aquí las páginas se piden, y llegan por `ready` desde otro hilo.
    pub fn serve(self, mut ready: impl FnMut(usize, u32, Picture) + Send + 'static) -> Requests {
        let Pdf { leash, mut input, mut output, .. } = self;
        let (ask, asked) = channel::<Vec<(usize, u32)>>();
        thread::spawn(move || {
            while let Ok(mut list) = asked.recv() {
                let mut at = 0;
                while at < list.len() {
                    let (page, width) = list[at];
                    let Ok(picture) = one(&mut input, &mut output, page as u32, width) else { return };
                    if let Some(picture) = picture {
                        ready(page, width, picture);
                    }
                    at += 1;
                    if let Some(newer) = asked.try_iter().last() {
                        (list, at) = (newer, 0);
                    }
                }
            }
        });
        Requests { leash, ask }
    }
}

fn one(input: &mut ChildStdin, output: &mut ChildStdout, page: u32, width: u32) -> io::Result<Option<Picture>> {
    say(input, page)?;
    say(input, width)?;
    input.flush()?;
    let (w, h) = (number(output)? as usize, number(output)? as usize);
    if w == 0 || h == 0 {
        return Ok(None);
    }
    // Las medidas las dice el ayudante, que podría estar engañado por el archivo.
    if w as f64 * h as f64 > PIXELS * 2.0 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut pixels = vec![0u32; w * h];
    let bytes = unsafe { std::slice::from_raw_parts_mut(pixels.as_mut_ptr().cast::<u8>(), pixels.len() * 4) };
    output.read_exact(bytes)?;
    pixels.iter_mut().for_each(|p| *p |= 0xFF00_0000);
    Ok(Some(Picture { width: w, height: h, pixels, original: (w as u32, h as u32) }))
}

/// El ayudante. Lo primero que hace es quitarse permisos.
pub fn run() -> i32 {
    let work = || -> io::Result<()> {
        drop_rights()?;
        let (mut input, mut output) = (io::stdin().lock(), io::BufWriter::new(io::stdout().lock()));
        let size = number(&mut input)? as u64;
        let mut bytes = Vec::new();
        (&mut input).take(size.min(LIMIT)).read_to_end(&mut bytes)?;
        let book = match Book::open(&bytes) {
            Ok(book) => book,
            Err(error) => {
                // Falta la contraseña, dicho por Windows de dos maneras.
                say(&mut output, if matches!(error.code().0 as u32, 0x8004_8040 | 0x8007_052B) { LOCKED } else { BROKEN })?;
                return output.flush();
            }
        };
        drop(bytes);
        say(&mut output, FINE)?;
        say(&mut output, book.sizes.len() as u32)?;
        for (w, h) in &book.sizes {
            say(&mut output, w.to_bits())?;
            say(&mut output, h.to_bits())?;
        }
        output.flush()?;
        // Cuando Rastro lo suelta, la entrada se cierra y termina.
        while let Ok(page) = number(&mut input) {
            let width = number(&mut input)?;
            let picture = book.page(page, width).unwrap_or_default();
            say(&mut output, picture.width as u32)?;
            say(&mut output, picture.height as u32)?;
            output.write_all(unsafe { std::slice::from_raw_parts(picture.pixels.as_ptr().cast::<u8>(), picture.pixels.len() * 4) })?;
            output.flush()?;
        }
        Ok(())
    };
    work().is_err() as i32
}

/// Integridad baja, como las pestañas de un navegador: no puede escribir en tus archivos ni tocar otros programas.
pub fn drop_rights() -> io::Result<()> {
    unsafe {
        let mut token = std::ptr::null_mut();
        let mut sid = [0u32; 17];
        let mut size = size_of_val(&sid) as u32;
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_DEFAULT | TOKEN_QUERY, &mut token) == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut done = CreateWellKnownSid(WinLowLabelSid, std::ptr::null_mut(), sid.as_mut_ptr().cast(), &mut size) != 0;
        let label = TOKEN_MANDATORY_LABEL { Label: SID_AND_ATTRIBUTES { Sid: sid.as_mut_ptr().cast(), Attributes: SE_GROUP_INTEGRITY as u32 } };
        done = done && SetTokenInformation(token, TokenIntegrityLevel, (&raw const label).cast(), size_of_val(&label) as u32 + size) != 0;
        let error = io::Error::last_os_error();
        CloseHandle(token);
        if done { Ok(()) } else { Err(error) }
    }
}

struct Book {
    book: PdfDocument,
    sizes: Vec<(f32, f32)>,
}

impl Book {
    fn open(bytes: &[u8]) -> windows::core::Result<Book> {
        // Si ya estaba iniciado de otra forma, sirve igual.
        let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
        let stream = InMemoryRandomAccessStream::new()?;
        let writer = DataWriter::CreateDataWriter(&stream)?;
        writer.WriteBytes(bytes)?;
        writer.StoreAsync()?.get()?;
        writer.DetachStream()?;
        stream.Seek(0)?;
        let book = PdfDocument::LoadFromStreamAsync(&stream)?.get()?;
        let sizes = (0..book.PageCount()?.min(PAGES))
            .map(|i| {
                let size = book.GetPage(i).and_then(|p| p.Size()).unwrap_or_default();
                if size.Width > 0.0 && size.Height > 0.0 { (size.Width, size.Height) } else { (794.0, 1123.0) }
            })
            .collect();
        Ok(Book { book, sizes })
    }

    fn page(&self, index: u32, width: u32) -> windows::core::Result<Picture> {
        // Un BMP: es temporal, y comprimirlo solo gastaría tiempo.
        const BMP: GUID = GUID::from_u128(0x69be8bb4_d66d_47c8_865a_ed1589433782);
        let page = self.book.GetPage(index)?;
        let (w, h) = self.sizes.get(index as usize).map(|s| (s.0 as f64, s.1 as f64)).ok_or_else(windows::core::Error::empty)?;
        let width = (width.max(1) as f64).min((PIXELS * w / h).sqrt()).max(1.0);
        let options = PdfPageRenderOptions::new()?;
        options.SetDestinationWidth(width as u32)?;
        options.SetDestinationHeight((width * h / w).round().max(1.0) as u32)?;
        options.SetBitmapEncoderId(BMP)?;
        let stream = InMemoryRandomAccessStream::new()?;
        page.RenderWithOptionsToStreamAsync(&stream, &options)?.get()?;
        stream.Seek(0)?;
        let stream: IStream = unsafe { CreateStreamOverRandomAccessStream(&stream)? };
        picture::photo_from(&stream, 20_000)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// El PDF más pequeño posible, con una hoja de 200 × 100 puntos.
    fn tiny() -> Vec<u8> {
        let mut out = String::from("%PDF-1.4\n");
        let mut table = String::from("xref\n0 4\n0000000000 65535 f \n");
        for object in ["1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj\n", "2 0 obj<</Type/Pages/Kids[3 0 R]/Count 1>>endobj\n", "3 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 200 100]>>endobj\n"] {
            table += &format!("{:010} 00000 n \n", out.len());
            out += object;
        }
        let at = out.len();
        (out + &table + &format!("trailer<</Size 4/Root 1 0 R>>\nstartxref\n{at}\n%%EOF")).into_bytes()
    }

    #[test]
    fn windows_draws_a_page() {
        let book = Book::open(&tiny()).unwrap();
        assert_eq!(book.sizes.len(), 1);
        assert!((book.sizes[0].0 / book.sizes[0].1 - 2.0).abs() < 0.01);
        let page = book.page(0, 300).unwrap();
        assert_eq!((page.width, page.height), (300, 150));
        assert!(page.pixels.iter().all(|p| p & 0xFF_FFFF == 0xFF_FFFF));
        assert!(book.page(9, 300).is_err());
        assert!(Book::open(b"esto no es un PDF").is_err());
    }

    /// Dibuja los documentos de una carpeta: RASTRO_DOCS='C:\docs' cargo test drawn -- --ignored
    #[test]
    #[ignore]
    fn drawn() {
        crate::shell::start();
        let folder = std::env::var("RASTRO_DOCS").unwrap();
        for file in std::fs::read_dir(&folder).unwrap().flatten() {
            let path = file.path();
            let extension = path.extension().unwrap_or_default().to_string_lossy().to_lowercase();
            let time = std::time::Instant::now();
            let save = |name: String, p: &Picture| {
                let mut out = Vec::new();
                out.extend(b"BM");
                for n in [54 + p.pixels.len() as u32 * 4, 0, 54, 40, p.width as u32, (-(p.height as i32)) as u32, 1 | 32 << 16, 0, 0, 0, 0, 0, 0] {
                    out.extend(n.to_le_bytes());
                }
                out.extend(p.pixels.iter().flat_map(|p| p.to_le_bytes()));
                std::fs::write(format!("{folder}/salida/{name}.bmp"), out).unwrap();
            };
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if extension == "pdf" {
                match Book::open(&std::fs::read(&path).unwrap()) {
                    Ok(book) => save(format!("{name}-0"), &book.page(0, 900).unwrap()),
                    Err(error) => println!("{name}: {error}"),
                }
                println!("{name}: {:?}", time.elapsed());
                continue;
            }
            let Some(d) = crate::office::open(&path.to_string_lossy(), &extension) else { continue };
            println!("{name}: {} páginas, {} elementos, {} imágenes, {}, {:?}", d.pages.len(), d.pages.iter().map(|p| p.items.len()).sum::<usize>(), d.images.len(), d.summary, time.elapsed());
            let painter = crate::canvas::Painter::new();
            for (index, levels) in crate::picture::Raw::open_all(&d.images, &(0..d.images.len()).collect::<Vec<_>>()) {
                painter.set_image(index, &levels);
            }
            println!("  con imágenes: {:?}", time.elapsed());
            for (i, page) in d.pages.iter().enumerate().take(6) {
                let (w, h) = (page.width as i32, (page.height as i32).min(4000));
                for turn in 0..2 {
                    let time = std::time::Instant::now();
                    let picture = crate::document::snapshot(w, h, |dc, clip| painter.draw(dc, clip, |c| { c.clear(0xFF_FFFF); c.page(page, 0.0, 0.0, 1.0) }));
                    if i == 0 {
                        println!("  pintar{}: {:?}", if turn > 0 { " otra vez" } else { "" }, time.elapsed());
                    }
                    save(format!("{name}-{i}"), &picture);
                }
            }
            for (i, grid) in d.grids.iter().enumerate().take(6) {
                let fonts = crate::grid::Fonts::default();
                for (part, scroll) in [(0.0, 0.0), (120.0, 300.0)].into_iter().enumerate() {
                    let time = std::time::Instant::now();
                    let picture = crate::document::snapshot(1100, 700, |dc, clip| grid.paint(dc, clip, 1.0, scroll, &crate::style::theme(), &fonts, &painter, Some((3, 1))));
                    println!("  hoja {i}: {:?}", time.elapsed());
                    save(format!("{name}-{i}-{part}"), &picture);
                }
            }
        }
    }
}
