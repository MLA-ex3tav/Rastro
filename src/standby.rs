//! Una ventana ya hecha y sin enseñar, esperando. Abrir Rastro es entonces solo decirle qué carpeta:
//! el programa, sus bibliotecas y los controles ya están listos, que es lo que más tarda.

use std::{
    cell::{Cell, RefCell},
    mem::zeroed,
    process::Command,
    ptr::{null, null_mut},
};

use windows_sys::{
    Win32::{
        Foundation::*,
        System::{DataExchange::COPYDATASTRUCT, Threading::*},
        UI::WindowsAndMessaging::*,
    },
    w,
};

use crate::{
    folder::{self, wide},
    install::{self, VERSION},
    lang, settings,
    window::{self, CLASS},
};

pub const FLAG: &str = "--standby";
/// El título de la que espera: así se la encuentra, y no cuenta como una ventana abierta.
pub const TITLE: &str = "Rastro en espera";
/// Distingue nuestro recado de cualquier otro.
const TAG: usize = 0x5241_5354;

/// Lo que se le pide a la que espera.
pub struct Ask {
    pub start: Option<String>,
    pub choose: Option<String>,
    /// Cómo quiere verse: normal, maximizada o minimizada.
    pub show: i32,
}

pub enum Answer {
    /// No es para esta: que la abra quien la pide.
    No,
    /// Es de otra versión o los ajustes han cambiado: además, sobra.
    Stale,
    Open(Ask),
}

thread_local! {
    static CLAIM: Cell<HANDLE> = const { Cell::new(null_mut()) };
    static MADE_WITH: RefCell<String> = const { RefCell::new(String::new()) };
}

fn waiting() -> HWND {
    unsafe { FindWindowW(wide(CLASS).as_ptr(), wide(TITLE).as_ptr()) }
}

/// Si hay alguna ventana de Rastro además de la que espera.
pub fn another_open() -> bool {
    let class = wide(CLASS);
    let mut found = null_mut();
    loop {
        found = unsafe { FindWindowExW(null_mut(), found, class.as_ptr(), null()) };
        if found.is_null() {
            return false;
        }
        if window::text_in(found) != TITLE {
            return true;
        }
    }
}

fn exe() -> String {
    std::env::current_exe().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Lo que la ventana lee al hacerse. Si ha cambiado, la que espera ya no vale.
fn made_with() -> String {
    format!("{}|{:?}|{}|{}|{}", settings::panel(), settings::panel_width(), settings::thumbs(), lang::chosen_at(), settings::favorites().join("|"))
}

/// La que espera está en otra carpeta: las rutas van enteras.
fn full(path: &str) -> String {
    if path.is_empty() || folder::is_bin(path) {
        return path.to_owned();
    }
    std::path::absolute(folder::typed_path(path)).map_or_else(|_| path.to_owned(), |p| p.to_string_lossy().into_owned())
}

fn shown_as() -> i32 {
    let mut info: STARTUPINFOW = unsafe { zeroed() };
    unsafe { GetStartupInfoW(&mut info) };
    match info.wShowWindow as i32 {
        how @ (SW_SHOWMAXIMIZED | SW_SHOWMINIMIZED | SW_SHOWMINNOACTIVE) if info.dwFlags & STARTF_USESHOWWINDOW != 0 => how,
        _ => SW_SHOWNORMAL,
    }
}

/// Sin valor va vacío; con él, detrás de un `+`: una carpeta vacía es «Este equipo», que no es lo mismo que nada.
fn packed(value: Option<String>) -> String {
    value.map_or(String::new(), |v| format!("+{v}"))
}

fn unpacked(value: &str) -> Option<String> {
    value.strip_prefix('+').map(str::to_owned)
}

/// Pasa lo pedido a la ventana que espera, si la hay. Dice si la cogió.
pub fn hand(start: Option<&str>, choose: Option<&str>) -> bool {
    let window = waiting();
    // Como administrador no: la que espera no lo es.
    if window.is_null() || install::elevated() {
        return false;
    }
    let words = [VERSION.to_owned(), exe(), shown_as().to_string(), packed(start.map(full)), packed(choose.map(full))].join("\0");
    let data: Vec<u16> = words.encode_utf16().collect();
    let copy = COPYDATASTRUCT { dwData: TAG, cbData: (data.len() * 2) as u32, lpData: data.as_ptr() as _ };
    unsafe {
        let mut process = 0;
        GetWindowThreadProcessId(window, &mut process);
        // Si no, saldría detrás de lo que hubiera delante.
        AllowSetForegroundWindow(process);
        let mut answer = 0;
        let sent = SendMessageTimeoutW(window, WM_COPYDATA, 0, (&raw const copy) as LPARAM, SMTO_ABORTIFHUNG, 3000, &mut answer);
        sent != 0 && answer == 1
    }
}

/// El recado que ha llegado con `WM_COPYDATA`.
///
/// # Safety
/// `lparam` tiene que ser el de ese mensaje.
pub unsafe fn receive(lparam: LPARAM) -> Answer {
    if CLAIM.get().is_null() || lparam == 0 {
        return Answer::No;
    }
    let copy = unsafe { &*(lparam as *const COPYDATASTRUCT) };
    if copy.dwData != TAG || copy.lpData.is_null() {
        return Answer::No;
    }
    let data = unsafe { std::slice::from_raw_parts(copy.lpData as *const u16, copy.cbData as usize / 2) };
    let words = String::from_utf16_lossy(data);
    let mut words = words.split('\0');
    let (Some(version), Some(from), Some(show), Some(start), Some(choose)) = (words.next(), words.next(), words.next(), words.next(), words.next()) else {
        return Answer::No;
    };
    if !from.eq_ignore_ascii_case(&exe()) {
        return Answer::No;
    }
    if version != VERSION || MADE_WITH.with(|m| *m.borrow() != made_with()) {
        return Answer::Stale;
    }
    Answer::Open(Ask { start: unpacked(start), choose: unpacked(choose), show: show.parse().unwrap_or(SW_SHOWNORMAL) })
}

/// Solo espera una. Dice si le toca a esta.
pub fn claim() -> bool {
    unsafe {
        let mutex = CreateMutexW(null(), 0, w!("Local\\RastroEspera"));
        if mutex.is_null() {
            return false;
        }
        if GetLastError() == ERROR_ALREADY_EXISTS {
            CloseHandle(mutex);
            return false;
        }
        CLAIM.set(mutex);
    }
    MADE_WITH.with(|m| *m.borrow_mut() = made_with());
    true
}

pub fn is_waiting() -> bool {
    !CLAIM.get().is_null()
}

/// Deja de esperar: ya es una ventana como las demás.
pub fn release() {
    let mutex = CLAIM.replace(null_mut());
    if !mutex.is_null() {
        unsafe { CloseHandle(mutex) };
    }
}

/// Deja una esperando, si se quiere y no la hay. Una copia suelta no: en un USB impediría expulsarlo.
pub fn prepare() {
    let settled = install::is_installed_copy() || install::is_store_copy();
    if !settled || !settings::resident() || !waiting().is_null() || install::elevated() {
        return;
    }
    let Ok(exe) = std::env::current_exe() else { return };
    let mut command = Command::new(&exe);
    command.arg(FLAG);
    // En su propia carpeta: si no, retendría la del programa que la abrió.
    if let Some(home) = exe.parent() {
        command.current_dir(home);
    }
    let _ = command.spawn();
}

/// Cierra la que espera: al quitar el ajuste o poner otra versión.
pub fn dismiss() {
    let window = waiting();
    if !window.is_null() {
        unsafe { PostMessageW(window, WM_CLOSE, 0, 0) };
    }
}

