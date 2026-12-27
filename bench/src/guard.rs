//! Lo que deja el PC quieto: bloquea teclado y ratón, tapa lo demás con un fondo liso y no lo deja dormirse.
//! Todo es de este proceso: si se cierra de golpe, Windows lo suelta.

use std::{
    mem::{size_of, zeroed},
    os::windows::{io::AsRawHandle, process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command},
    ptr::{null, null_mut},
    sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    thread::sleep,
    time::{Duration, Instant},
};

use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::{JobObjects::*, LibraryLoader::GetModuleHandleW, Power::*, Threading::*},
        UI::{HiDpi::*, Input::KeyboardAndMouse::VK_ESCAPE, WindowsAndMessaging::*},
    },
    w,
};

const LIMIT: Duration = Duration::from_secs(20 * 60);
const HOLD: u64 = 2000;
/// Desde cuándo está pulsado Esc, en milisegundos de Windows. 0 si no lo está.
static ESCAPE: AtomicU64 = AtomicU64::new(0);
static CLICKED: AtomicBool = AtomicBool::new(false);

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

pub fn ask(text: &str) -> bool {
    unsafe { MessageBoxW(null_mut(), wide(text).as_ptr(), w!("Rastro Bench"), MB_OKCANCEL | MB_ICONINFORMATION | MB_SETFOREGROUND) == IDOK }
}

pub fn tell(text: &str) {
    unsafe { MessageBoxW(null_mut(), wide(text).as_ptr(), w!("Rastro Bench"), MB_OK | MB_SETFOREGROUND) };
}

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

unsafe extern "system" fn paint(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match message {
            WM_PAINT => {
                let mut info: PAINTSTRUCT = zeroed();
                let dc = BeginPaint(window, &mut info);
                let mut area: RECT = zeroed();
                GetClientRect(window, &mut area);
                let mut text = [0u16; 300];
                let len = GetWindowTextW(window, text.as_mut_ptr(), 300);
                SetBkMode(dc, TRANSPARENT as i32);
                SetTextColor(dc, 0xFFFFFF);
                SelectObject(dc, GetStockObject(DEFAULT_GUI_FONT));
                DrawTextW(dc, text.as_ptr(), len, &mut area, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
                EndPaint(window, &info);
                0
            }
            WM_LBUTTONUP => {
                CLICKED.store(true, Relaxed);
                0
            }
            // Solo la quita quien la puso.
            WM_CLOSE => 0,
            _ => DefWindowProcW(window, message, wparam, lparam),
        }
    }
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
        unsafe {
            SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let instance = GetModuleHandleW(null());
            for (name, colour) in [(w!("RastroBenchFranja"), 0x00D06707), (w!("RastroBenchFondo"), 0x00201A17)] {
                let class = WNDCLASSW { lpfnWndProc: Some(paint), hInstance: instance, hCursor: LoadCursorW(null_mut(), IDC_ARROW), hbrBackground: CreateSolidBrush(colour), lpszClassName: name, ..zeroed() };
                RegisterClassW(&class);
            }
            let (wide, tall) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
            let strip = CreateWindowExW(WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, w!("RastroBenchFranja"), null(), WS_POPUP, 0, 0, wide, (tall / 32).max(28), null_mut(), null_mut(), instance, null());
            let curtain = CreateWindowExW(WS_EX_TOOLWINDOW, w!("RastroBenchFondo"), null(), WS_POPUP, 0, 0, wide, tall, null_mut(), null_mut(), instance, null());
            Guard { strip, curtain, hooks: [null_mut(); 2], since: None }
        }
    }

    pub fn say(&self, text: &str) {
        let end = if self.hooks[0].is_null() { "   ·   Clic aquí para cancelar" } else { "   ·   Mantén Esc 2 segundos para cancelar" };
        unsafe {
            SetWindowTextW(self.strip, wide(&format!("Rastro Bench   ·   {text}{end}")).as_ptr());
            ShowWindow(self.strip, SW_SHOWNOACTIVATE);
            InvalidateRect(self.strip, null(), 1);
            UpdateWindow(self.strip);
        }
    }

    /// `input`: también el teclado y el ratón.
    pub fn lock(&mut self, input: bool) {
        unsafe {
            SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED);
            ShowWindow(self.curtain, SW_SHOW);
            SetForegroundWindow(self.curtain);
            if input {
                ESCAPE.store(0, Relaxed);
                let instance = GetModuleHandleW(null());
                self.hooks = [SetWindowsHookExW(WH_KEYBOARD_LL, Some(keys), instance, 0), SetWindowsHookExW(WH_MOUSE_LL, Some(mouse), instance, 0)];
                // El puntero, a un rincón: encima de una lista la haría cambiar.
                SetCursorPos(GetSystemMetrics(SM_CXSCREEN) - 1, 0);
            }
        }
        self.since = Some(Instant::now());
        self.say("Midiendo: no toques el PC");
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
            MsgWaitForMultipleObjects(0, null(), 0, 30, QS_ALLINPUT);
            let mut message: MSG = zeroed();
            while PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) != 0 {
                DispatchMessageW(&message);
            }
        }
    }

    pub fn stopped(&self) -> Option<&'static str> {
        if CLICKED.load(Relaxed) {
            return Some("Cancelado: no se midió nada.");
        }
        let since = self.since?;
        let pressed = ESCAPE.load(Relaxed);
        if pressed != 0 && now().saturating_sub(pressed) >= HOLD {
            return Some("Cancelado: no se guardó ninguna medida nueva.");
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
