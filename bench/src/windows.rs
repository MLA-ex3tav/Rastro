//! Cuánto tarda en verse una carpeta abierta, mirando la pantalla: lo que ve una persona, con sus animaciones.

use std::{
    collections::HashSet,
    fs,
    mem::{size_of, zeroed},
    path::Path,
    process::Command,
    ptr::{null, null_mut},
    thread::sleep,
    time::{Duration, Instant},
};

use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::{
            Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute},
            Gdi::*,
        },
        Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW, VS_FIXEDFILEINFO},
        System::Threading::GetSystemTimes,
        UI::{Shell::IsUserAnAdmin, WindowsAndMessaging::*},
    },
    w,
};

use crate::{Res, guard, median, open, summary, today, wide};

const ROUNDS: usize = 5;
const PATHS: [&str; 3] = [r"C:\Users", r"C:\Windows\System32", r"C:\Windows\WinSxS"];

fn pause(ms: u64) {
    sleep(Duration::from_millis(ms));
}

/// Un programa que se mide: su ruta, o ninguna si es el Explorador.
#[derive(Clone, Copy)]
struct Slot<'a> {
    exe: Option<&'a Path>,
    /// Con la ventana ya preparada, como la deja la copia instalada.
    ready: bool,
}

impl Slot<'_> {
    fn class(&self) -> *const u16 {
        if self.exe.is_some() { w!("RastroVentana") } else { w!("CabinetWClass") }
    }

    fn open(&self, argument: &str) -> Res<u32> {
        let program = self.exe.unwrap_or(Path::new("explorer.exe"));
        open(Command::new(program).arg(argument)).map_err(|e| format!("No se pudo abrir {}: {e}", program.display()))
    }
}

fn windows(class: *const u16) -> Vec<HWND> {
    let mut found = Vec::new();
    let mut window = null_mut();
    loop {
        window = unsafe { FindWindowExW(null_mut(), window, class, null()) };
        if window.is_null() {
            return found;
        }
        found.push(window);
    }
}

fn owner(window: HWND) -> u32 {
    let mut id = 0;
    unsafe { GetWindowThreadProcessId(window, &mut id) };
    id
}

fn title(window: HWND) -> String {
    let mut text = [0u16; 512];
    let len = unsafe { GetWindowTextW(window, text.as_mut_ptr(), 512) };
    String::from_utf16_lossy(&text[..len as usize])
}

/// Ya mostrada para Windows, pero sin salir en la pantalla.
fn cloaked(window: HWND) -> bool {
    let mut value = 0u32;
    unsafe { DwmGetWindowAttribute(window, DWMWA_CLOAKED as u32, (&raw mut value).cast(), 4) };
    value != 0
}

fn place(window: HWND) -> Res<RECT> {
    let mut area: RECT = unsafe { zeroed() };
    if unsafe { GetWindowRect(window, &mut area) } == 0 { Err("La ventana se cerró sola".into()) } else { Ok(area) }
}

/// La que está encima en el centro de esta.
fn over(window: HWND) -> Res<HWND> {
    let area = place(window)?;
    let middle = POINT { x: (area.left + area.right) / 2, y: (area.top + area.bottom) / 2 };
    Ok(unsafe { GetAncestor(WindowFromPoint(middle), GA_ROOT) })
}

/// La zona central de la lista, tal como está en la pantalla. No se guarda ninguna imagen.
fn frame(window: HWND) -> Res<Vec<u8>> {
    let area = place(window)?;
    let (width, height) = (area.right - area.left, area.bottom - area.top);
    if width < 200 || height < 160 {
        return Err("La ventana es demasiado pequeña".into());
    }
    let part = |size: i32, share: f32| (size as f32 * share) as i32;
    let (x, y) = (area.left + part(width, 0.3), area.top + part(height, 0.3));
    let (width, height) = (part(width, 0.45), part(height, 0.5));
    let mut pixels = vec![0u8; (width * height * 4) as usize];
    let ok = unsafe {
        let screen = GetDC(null_mut());
        let dc = CreateCompatibleDC(screen);
        let bitmap = CreateCompatibleBitmap(screen, width, height);
        let old = SelectObject(dc, bitmap);
        let copied = BitBlt(dc, 0, 0, width, height, screen, x, y, SRCCOPY) != 0;
        SelectObject(dc, old);
        let mut info: BITMAPINFO = zeroed();
        info.bmiHeader = BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: width, biHeight: -height, biPlanes: 1, biBitCount: 32, ..zeroed() };
        let read = GetDIBits(dc, bitmap, 0, height as u32, pixels.as_mut_ptr().cast(), &mut info, DIB_RGB_COLORS);
        DeleteObject(bitmap);
        DeleteDC(dc);
        ReleaseDC(null_mut(), screen);
        copied && read == height
    };
    if ok { Ok(pixels) } else { Err("No se pudo mirar la pantalla".into()) }
}

/// Deja una ventana preparada y la devuelve.
fn waiting(exe: &Path) -> Res<HWND> {
    open(Command::new(exe).arg("--standby").current_dir(exe.parent().unwrap_or(exe))).map_err(|e| e.to_string())?;
    let start = Instant::now();
    while start.elapsed().as_secs() < 10 {
        let window = unsafe { FindWindowW(w!("RastroVentana"), w!("Rastro en espera")) };
        if !window.is_null() {
            // Solo puede haber una: si es de otro Rastro, se mediría ese.
            let owner = guard::image(window).unwrap_or_default();
            if !owner.to_string_lossy().eq_ignore_ascii_case(&exe.to_string_lossy()) {
                return Err(format!("La ventana en espera es de otro Rastro: {}. Ciérralo y vuelve a medir", owner.display()));
            }
            pause(1000);
            return Ok(window);
        }
        pause(50);
    }
    Err("No deja ninguna ventana preparada: esta versión no tiene --standby".into())
}

/// Espera a que el procesador descanse: una medida no paga por la anterior.
fn calm() {
    let read = || {
        let mut times: [FILETIME; 3] = unsafe { zeroed() };
        let [idle, kernel, user] = &mut times;
        unsafe { GetSystemTimes(idle, kernel, user) };
        let [idle, kernel, user] = times.map(|t| (t.dwHighDateTime as u64) << 32 | t.dwLowDateTime as u64);
        // El tiempo del sistema ya incluye el de descanso.
        (idle, kernel + user)
    };
    let (start, mut before, mut quiet) = (Instant::now(), read(), 0);
    while quiet < 2 && start.elapsed().as_secs() < 8 {
        pause(150);
        let now = read();
        let (idle, total) = (now.0 - before.0, now.1 - before.1);
        quiet = if total > 0 && 1.0 - (idle as f64 / total as f64) < 0.06 { quiet + 1 } else { 0 };
        before = now;
    }
}

/// Desde que se pide hasta el último cambio en la lista. Se da por quieta cuando lleva 1,2 segundos igual.
fn settled(window: HWND, start: Instant) -> Res<f64> {
    let (mut last, mut previous) = (start, Vec::new());
    while start.elapsed().as_secs() < 20 {
        let current = frame(window)?;
        let now = Instant::now();
        if current != previous {
            (last, previous) = (now, current);
        } else if now - last >= Duration::from_millis(1200) {
            let top = over(window)?;
            if cloaked(window) || top != window {
                let mut class = [0u16; 100];
                let len = unsafe { GetClassNameW(top, class.as_mut_ptr(), 100) };
                return Err(format!("Algo tapa la ventana: {} «{}»", String::from_utf16_lossy(&class[..len as usize]), title(top)));
            }
            return Ok(((last - start).as_secs_f64() * 1000.0).round());
        }
        pause(4);
    }
    Err("La lista no se queda quieta".into())
}

fn measure(path: &str, slot: Slot) -> Res<f64> {
    let held = match slot.exe {
        Some(exe) if slot.ready => Some(waiting(exe)?),
        _ => None,
    };
    let holder = held.map(owner);
    let mut existing: HashSet<HWND> = windows(slot.class()).into_iter().collect();
    if let Some(held) = held {
        existing.remove(&held);
    }
    calm();
    let name = Path::new(path).file_name().map_or(path.to_lowercase(), |n| n.to_string_lossy().to_lowercase());
    let start = Instant::now();
    let opened = slot.open(path)?;
    while start.elapsed().as_secs() < 15 {
        for window in windows(slot.class()) {
            if existing.contains(&window) || unsafe { IsWindowVisible(window) } == 0 || cloaked(window) {
                continue;
            }
            if slot.exe.is_some() && owner(window) != holder.unwrap_or(opened) {
                continue;
            }
            let title = title(window).to_lowercase();
            if !title.contains(&name) && !(path == PATHS[0] && title.contains("usuarios")) {
                continue;
            }
            let curtain = unsafe { FindWindowW(w!("RastroBenchFondo"), null()) };
            if !curtain.is_null() {
                unsafe { SetWindowPos(curtain, window, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE) };
            }
            let took = settled(window, start);
            unsafe { PostMessageW(window, WM_CLOSE, 0, 0) };
            pause(500);
            return took;
        }
        pause(2);
    }
    Err(format!("No apareció ninguna ventana para {path}"))
}

/// Si algo pasa por delante, esa medida no vale y se repite.
fn steady(path: &str, slot: Slot) -> Res<f64> {
    for _ in 0..2 {
        match measure(path, slot) {
            Err(why) => println!("Se repite: {why}"),
            took => return took,
        }
        pause(2000);
    }
    measure(path, slot)
}

fn version(exe: &Path) -> Res<String> {
    if !exe.file_name().is_some_and(|n| n.eq_ignore_ascii_case("rastro.exe")) {
        return Err("Tiene que ser rastro.exe, no un instalador".into());
    }
    let name = wide(&exe.to_string_lossy());
    unsafe {
        let size = GetFileVersionInfoSizeW(name.as_ptr(), null_mut());
        let mut data = vec![0u8; size as usize];
        let (mut fixed, mut len): (*mut VS_FIXEDFILEINFO, u32) = (null_mut(), 0);
        if size == 0 || GetFileVersionInfoW(name.as_ptr(), 0, size, data.as_mut_ptr().cast()) == 0 || VerQueryValueW(data.as_ptr().cast(), w!("\\"), (&raw mut fixed).cast(), &mut len) == 0 {
            return Err(format!("{} no dice qué versión es", exe.display()));
        }
        let (high, low) = ((*fixed).dwProductVersionMS, (*fixed).dwProductVersionLS);
        Ok(format!("{}.{}.{}", high >> 16, high & 0xFFFF, low >> 16))
    }
}

fn unelevated() -> Res<()> {
    if unsafe { IsUserAnAdmin() } == 0 { Ok(()) } else { Err("Ábrela sin permisos de administrador: con ellos Rastro no deja ventanas preparadas".into()) }
}

/// Abre las tres carpetas con Windows, con el nuevo sin preparar y preparado, y con el anterior. Escribe benchmark.js.
pub fn run(out: &Path, exes: &[String]) -> Res<()> {
    unelevated()?;
    let apps = exes.iter().map(|e| Ok((std::path::absolute(e).map_err(|e| e.to_string())?, version(Path::new(e))?, fs::read(e).map_err(|e| e.to_string())?))).collect::<Res<Vec<_>>>()?;
    let [(exe, new, _), previous @ ..] = apps.as_slice() else { return Err("Falta el programa que medir".into()) };
    let mut slots = vec![(Slot { exe: None, ready: false }, "Explorador de Windows".to_owned()), (Slot { exe: Some(exe), ready: false }, format!("Rastro {new}")), (Slot { exe: Some(exe), ready: true }, format!("Rastro {new}, ventana preparada"))];
    slots.extend(previous.iter().map(|(exe, version, _)| (Slot { exe: Some(exe), ready: false }, format!("Rastro {version}"))));

    let (mut done, total) = (0, PATHS.len() * slots.len() * (ROUNDS + 1));
    let mut take = |path: &str, slot: usize, turn: &str| {
        println!("% {:.4}\n@ Abrir {path}   ·   {}   ·   {turn}", done as f32 / total as f32, slots[slot].1);
        done += 1;
        steady(path, slots[slot].0)
    };
    // Una vuelta que no cuenta: si no, el primero pagaría por leer el disco.
    for path in PATHS {
        for slot in 0..slots.len() {
            take(path, slot, "calentando")?;
        }
    }
    let mut times = vec![vec![Vec::new(); slots.len()]; PATHS.len()];
    for turn in 0..ROUNDS {
        let mut order: Vec<usize> = (0..slots.len()).collect();
        if turn % 2 == 1 {
            order.reverse();
        }
        for (path, times) in PATHS.iter().zip(&mut times) {
            for &slot in &order {
                times[slot].push(take(path, slot, &format!("vuelta {} de {ROUNDS}", turn + 1))?);
            }
        }
    }
    if apps.iter().any(|(exe, _, bytes)| fs::read(exe).ok().as_ref() != Some(bytes)) {
        return Err("Un programa cambió mientras se medía".into());
    }

    // `{:?}` escribe los textos y las listas como los quiere JSON.
    let date = today();
    let runs: Vec<String> = PATHS.iter().zip(&times).map(|(path, t)| format!("    [{path:?}, {:?}, {:?}, {:?}]", t[0], t[1], t[2])).collect();
    let before = previous.first().map_or("null".to_owned(), |(_, version, _)| {
        let times: Vec<String> = PATHS.iter().zip(&times).map(|(path, t)| format!("{path:?}: {}", median(&t[3]))).collect();
        format!("{{ \"version\": {version:?}, \"date\": {date:?}, \"times\": {{ {} }} }}", times.join(", "))
    });
    let text = format!("const benchmark = {{\n  \"version\": {new:?},\n  \"date\": {date:?},\n  \"runs\": [\n{}\n  ],\n  \"previous\": {before}\n}};\n", runs.join(",\n"));
    fs::write(out.join("benchmark.js"), text).map_err(|e| e.to_string())?;
    for (path, times) in PATHS.iter().zip(&times) {
        for ((_, name), times) in slots.iter().zip(times) {
            println!("= Abrir {path}|{name}|{}", summary(times));
        }
    }
    Ok(())
}

/// Las carpetas que publican otros exploradores, de hasta 100.000 archivos. Solo lo enseña.
pub fn big(work: &Path, exe: &str) -> Res<()> {
    unelevated()?;
    let exe = std::path::absolute(exe).map_err(|e| e.to_string())?;
    version(&exe)?;
    let base = work.parent().unwrap_or(work).join("aperturas");
    let slots = [("Explorador", None, false), ("Rastro desde cero", Some(exe.as_path()), false), ("Rastro preparado", Some(exe.as_path()), true)];
    let counts = [0, 1_000, 10_000, 100_000];
    let folder = |count: usize| base.join(format!("carpeta-{count}"));
    for count in counts {
        let folder = folder(count);
        fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
        for i in fs::read_dir(&folder).map_err(|e| e.to_string())?.count()..count {
            fs::write(folder.join(format!("archivo_{i:06}.txt")), "").map_err(|e| e.to_string())?;
        }
    }
    pause(5000);
    // La del Rastro instalado se aparta mientras tanto, como en la app.
    let aside = guard::set_aside();
    let done = counts.into_iter().try_for_each(|count| open_big(&folder(count), count, &slots));
    if let Some(exe) = aside {
        guard::put_back(&exe);
    }
    done
}

fn open_big(folder: &Path, count: usize, slots: &[(&str, Option<&Path>, bool); 3]) -> Res<()> {
    let mut told = format!("{count:>7} archivos");
    let mut times = [const { Vec::new() }; 3];
    for turn in 0..4 {
        for ((_, exe, ready), times) in slots.iter().zip(&mut times) {
            let took = measure(&folder.to_string_lossy(), Slot { exe: *exe, ready: *ready })?;
            // La primera no cuenta: es la que carga la caché del disco.
            if turn > 0 {
                times.push(took);
            }
        }
    }
    for ((name, ..), times) in slots.iter().zip(&times) {
        told += &format!(" | {name}: {} ms {times:?}", median(times));
    }
    println!("{told}");
    Ok(())
}
