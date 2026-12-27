//! Lo que deja el PC quieto: bloquea teclado y ratón, tapa lo demás con un fondo liso y no lo deja dormirse.
//! Todo es de este proceso: si se cierra de golpe, Windows lo suelta.

use std::{
    mem::{size_of, zeroed},
    os::windows::{io::AsRawHandle, process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command},
    ptr::{null, null_mut},
    sync::atomic::{AtomicU64, Ordering::Relaxed},
    thread::sleep,
    time::{Duration, Instant},
};

use windows_sys::{
    Win32::{
        Foundation::*,
        System::{JobObjects::*, LibraryLoader::GetModuleHandleW, Power::*, Threading::*},
        UI::{Input::KeyboardAndMouse::VK_ESCAPE, WindowsAndMessaging::*},
    },
    w,
};

use crate::ui;

const LIMIT: Duration = Duration::from_secs(20 * 60);
const HOLD: u64 = 2000;
/// Desde cuándo está pulsado Esc, en milisegundos de Windows. 0 si no lo está.
static ESCAPE: AtomicU64 = AtomicU64::new(0);

pub fn without_console(command: &mut Command) {
    command.creation_flags(CREATE_NO_WINDOW);
}

unsafe extern "system" fn keys(code: i32, message: WPARAM, data: LPARAM) -> LRESULT {
    if code < 0 {
        return unsafe { CallNextHookEx(null_mut(), code, message, data) };
    }
    let key = unsafe { &*(data as *const KBDLLHOOKSTRUCT) };
    if key.vkCode == VK_ESCAPE as u32 {
        let down = key.flags & LLKHF_UP == 0;
        if !down {
            ESCAPE.store(0, Relaxed);
        } else if ESCAPE.load(Relaxed) == 0 {
            ESCAPE.store(now(), Relaxed);
        }
    }
    1
}

unsafe extern "system" fn mouse(code: i32, message: WPARAM, data: LPARAM) -> LRESULT {
    if code < 0 { unsafe { CallNextHookEx(null_mut(), code, message, data) } } else { 1 }
}

fn now() -> u64 {
    unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() }.max(1)
}

/// Las que tienen título: ni el escritorio ni la barra de tareas.
unsafe extern "system" fn hide(window: HWND, _: LPARAM) -> i32 {
    unsafe {
        if IsWindowVisible(window) != 0 && GetWindowLongW(window, GWL_STYLE) as u32 & WS_CAPTION == WS_CAPTION {
            ShowWindowAsync(window, SW_HIDE);
        }
    }
    1
}

/// Todo lo que se abre para medir. Se cierra con este programa, aunque sea de golpe.
pub struct Job(HANDLE);

impl Job {
    pub fn new() -> Job {
        unsafe {
            let job = CreateJobObjectW(null(), null());
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(job, JobObjectExtendedLimitInformation, (&raw const limits).cast(), size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32);
            Job(job)
        }
    }

    pub fn add(&self, child: &Child) {
        unsafe { AssignProcessToJobObject(self.0, child.as_raw_handle()) };
    }

    pub fn end(&self) {
        unsafe { TerminateJobObject(self.0, 1) };
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

pub struct Guard {
    /// La franja de arriba, que dice por dónde va.
    strip: HWND,
    /// El fondo liso, detrás de lo que se mide.
    curtain: HWND,
    hooks: [HHOOK; 2],
    since: Option<Instant>,
}

impl Guard {
    pub fn new() -> Guard {
        let [strip, curtain] = ui::covers();
        Guard { strip, curtain, hooks: [null_mut(); 2], since: None }
    }

    /// Qué se mide y cuánto va hecho. Lo que falta se calcula con lo que se ha tardado hasta aquí.
    pub fn progress(&self, step: Option<&str>, done: f32) {
        let spent = self.since.map_or(0.0, |s| s.elapsed().as_secs_f32());
        let left = if done < 0.06 { 0.0 } else { spent / done * (1.0 - done) };
        let left = match (left / 60.0).round() as u32 {
            _ if left == 0.0 => String::new(),
            0 => "Queda menos de un minuto".into(),
            1 => "Queda 1 minuto".into(),
            n => format!("Quedan unos {n} minutos"),
        };
        ui::progress(self.strip, step, done, left);
    }

    /// `input`: también el teclado, el ratón y la pantalla. En GitHub no hay nadie: basta con esconder lo que el servidor
    /// tenga abierto, que se queda delante de lo que se mide.
    pub fn lock(&mut self, input: bool) {
        unsafe {
            SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED);
            if input {
                ShowWindow(self.curtain, SW_SHOW);
                SetForegroundWindow(self.curtain);
                ESCAPE.store(0, Relaxed);
                let instance = GetModuleHandleW(null());
                self.hooks = [SetWindowsHookExW(WH_KEYBOARD_LL, Some(keys), instance, 0), SetWindowsHookExW(WH_MOUSE_LL, Some(mouse), instance, 0)];
                // El puntero, a un rincón: encima de una lista la haría cambiar.
                SetCursorPos(GetSystemMetrics(SM_CXSCREEN) - 1, 0);
            } else if std::env::var_os("GITHUB_ACTIONS").is_some() {
                EnumWindows(Some(hide), 0);
            }
        }
        self.since = Some(Instant::now());
        self.progress(Some("Empezando"), 0.0);
        if input {
            unsafe { ShowWindow(self.strip, SW_SHOWNOACTIVATE) };
        }
    }

    pub fn unlock(&mut self) {
        unsafe {
            for hook in std::mem::replace(&mut self.hooks, [null_mut(); 2]) {
                if !hook.is_null() {
                    UnhookWindowsHookEx(hook);
                }
            }
            ShowWindow(self.curtain, SW_HIDE);
            ShowWindow(self.strip, SW_HIDE);
            SetThreadExecutionState(ES_CONTINUOUS);
        }
        self.since = None;
    }

    /// Atiende las ventanas y el bloqueo un momento: sin esto, Windows quitaría los ganchos por lentos.
    pub fn breathe(&self) {
        unsafe {
            if self.since.is_some() {
                // El fondo es la ventana activa: sin permiso, lo que se mide se abriría detrás.
                AllowSetForegroundWindow(ASFW_ANY);
            }
            MsgWaitForMultipleObjects(0, null(), 0, 30, QS_ALLINPUT);
            let mut message: MSG = zeroed();
            while PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) != 0 {
                DispatchMessageW(&message);
            }
        }
    }

    pub fn stopped(&self) -> Option<&'static str> {
        let since = self.since?;
        let pressed = ESCAPE.load(Relaxed);
        if pressed != 0 && now().saturating_sub(pressed) >= HOLD {
            return Some("Cancelado.");
        }
        (since.elapsed() > LIMIT).then_some("Se paró solo: pasaron 20 minutos.")
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.unlock();
        unsafe {
            DestroyWindow(self.strip);
            DestroyWindow(self.curtain);
        }
    }
}

/// La ventana en espera del Rastro instalado: solo puede haber una, y aquí hace falta la de la versión que se mide.
fn waiting() -> HWND {
    unsafe { FindWindowW(w!("RastroVentana"), w!("Rastro en espera")) }
}

pub fn set_aside() -> Option<PathBuf> {
    let window = waiting();
    if window.is_null() {
        return None;
    }
    let mut path = [0u16; 1024];
    let mut len = 1024;
    unsafe {
        let mut id = 0;
        GetWindowThreadProcessId(window, &mut id);
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, id);
        if process.is_null() || QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut len) == 0 {
            len = 0;
        }
        CloseHandle(process);
        PostMessageW(window, WM_CLOSE, 0, 0);
    }
    for _ in 0..60 {
        if waiting().is_null() {
            break;
        }
        sleep(Duration::from_millis(50));
    }
    (len > 0).then(|| String::from_utf16_lossy(&path[..len as usize]).into())
}

pub fn put_back(exe: &Path) {
    let _ = Command::new(exe).arg("--standby").current_dir(exe.parent().unwrap_or(exe)).spawn();
}
