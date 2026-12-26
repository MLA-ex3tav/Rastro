//! La ventana de avance de borrar, restaurar y copiar desde una carpeta protegida. Vive en su propio hilo: aunque el disco
//! no responda, se mueve, se pinta y «Cancelar» vale al momento.

use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    ffi::c_void,
    mem::{size_of, zeroed},
    ptr::{null, null_mut},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use windows::Win32::UI::Shell::{ITaskbarList3, TBPF_INDETERMINATE, TBPF_NORMAL, TaskbarList};
use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::{Dwm::*, Gdi::*},
        System::{LibraryLoader::GetModuleHandleW, SystemInformation::GetTickCount},
        UI::{
            Controls::*,
            HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow},
            WindowsAndMessaging::*,
        },
    },
    w,
};

use crate::{
    copier::time_left,
    folder::wide,
    shell,
    style::{self, Theme, draw, fill, round},
};

/// Lo que se haga antes de esto no necesita ventana.
pub const PATIENCE: Duration = Duration::from_millis(500);

const STYLE: u32 = WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
const WIDTH: i32 = 460;
const HEIGHT: i32 = 150;
const MARGIN: i32 = 20;
const CANCEL: usize = 2;

#[derive(Default, Clone)]
struct Told {
    count: String,
    now: String,
    done: u64,
    /// Cero mientras no se sabe.
    all: u64,
}

#[derive(Default)]
struct State {
    told: Mutex<Told>,
    stop: AtomicBool,
    over: AtomicBool,
}

/// Al soltarla, la ventana se cierra.
pub struct Progress(Arc<State>);

impl Drop for Progress {
    fn drop(&mut self) {
        self.0.over.store(true, Relaxed);
    }
}

impl Progress {
    /// `near`: la ventana sobre la que sale, o 0.
    pub fn open(near: isize, title: &str) -> Progress {
        let state = Arc::new(State::default());
        let (shared, title) = (state.clone(), title.to_owned());
        thread::spawn(move || unsafe { run(near as HWND, &title, shared) });
        Progress(state)
    }

    /// Cuenta por dónde va. Devuelve `false` si la persona lo ha cancelado.
    pub fn tell(&self, count: String, now: String, done: u64, all: u64) -> bool {
        *self.0.told.lock().unwrap() = Told { count, now, done, all };
        !self.0.stop.load(Relaxed)
    }
}

/// Hace un trabajo en otro hilo y, si tarda, enseña por dónde va. Al cancelar pone `stop`; el trabajo lo mira y acaba.
pub fn watched<T: Send>(near: isize, title: &str, stop: &AtomicBool, tell: impl Fn() -> (String, String, u64, u64), work: impl FnOnce() -> T + Send) -> T {
    let (over_tx, over_rx) = mpsc::channel::<()>();
    thread::scope(|scope| {
        let hand = scope.spawn(move || {
            let _over = over_tx;
            work()
        });
        let (start, mut window) = (Instant::now(), None);
        while matches!(over_rx.recv_timeout(Duration::from_millis(60)), Err(mpsc::RecvTimeoutError::Timeout)) {
            if window.is_none() && start.elapsed() > PATIENCE && !stop.load(Relaxed) {
                window = Some(Progress::open(near, title));
            }
            let Some(shown) = &window else { continue };
            let (count, now, done, all) = tell();
            if !shown.tell(count, now, done, all) {
                stop.store(true, Relaxed);
                window = None;
            }
        }
        hand.join().unwrap()
    })
}

struct View {
    window: HWND,
    state: Arc<State>,
    title: String,
    button: HWND,
    theme: Cell<Theme>,
    dpi: Cell<u32>,
    /// Título, texto.
    fonts: Cell<[HFONT; 2]>,
    samples: RefCell<VecDeque<(Instant, u64)>>,
    /// Lo más que ha avanzado la barra: nunca va hacia atrás.
    part: Cell<f64>,
    taskbar: Option<ITaskbarList3>,
}

unsafe fn run(near: HWND, title: &str, state: Arc<State>) {
    unsafe {
        shell::start();
        let instance = GetModuleHandleW(null());
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(procedure),
            hInstance: instance,
            hIcon: LoadIconW(instance, 1 as _),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            lpszClassName: w!("RastroAvance"),
            ..zeroed()
        };
        RegisterClassExW(&class);
        let window = CreateWindowExW(0, class.lpszClassName, wide(title).as_ptr(), STYLE, 0, 0, 100, 100, null_mut(), null_mut(), instance, null());
        if window.is_null() {
            return;
        }
        let button = CreateWindowExW(0, w!("BUTTON"), tw!("Cancelar", "Cancel"), WS_CHILD | WS_VISIBLE | WS_TABSTOP, 0, 0, 0, 0, window, CANCEL as HMENU, instance, null());
        let view = Box::new(View {
            window,
            state,
            title: title.to_owned(),
            button,
            theme: Cell::new(style::theme()),
            dpi: Cell::new(GetDpiForWindow(if near.is_null() { window } else { near })),
            fonts: Cell::new([null_mut(); 2]),
            samples: RefCell::default(),
            part: Cell::new(0.0),
            taskbar: windows::Win32::System::Com::CoCreateInstance(&TaskbarList, None, windows::Win32::System::Com::CLSCTX_ALL).ok(),
        });
        SetWindowLongPtrW(window, GWLP_USERDATA, &*view as *const View as isize);
        view.dress();
        view.scale();
        view.place(near);
        // Sin quitarle el teclado a la ventana de la que sale.
        ShowWindow(window, SW_SHOWNOACTIVATE);
        SetTimer(window, 1, 60, None);
        let mut message: MSG = zeroed();
        while GetMessageW(&mut message, null_mut(), 0, 0) > 0 {
            if IsDialogMessageW(window, &message) == 0 {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        for font in view.fonts.get() {
            DeleteObject(font);
        }
    }
}

impl View {
    fn px(&self, units: i32) -> i32 {
        units * self.dpi.get() as i32 / 96
    }

    unsafe fn dress(&self) {
        let theme = style::theme();
        self.theme.set(theme);
        unsafe {
            for (what, value) in [(DWMWA_USE_IMMERSIVE_DARK_MODE, theme.dark as u32), (DWMWA_CAPTION_COLOR, theme.bar)] {
                DwmSetWindowAttribute(self.window, what as u32, &value as *const _ as *const c_void, 4);
            }
            InvalidateRect(self.window, null(), 0);
        }
    }

    unsafe fn scale(&self) {
        let fonts = [style::font(self.window, self.px(13), &["Segoe UI Semibold"]), style::font(self.window, self.px(12), &["Segoe UI Variable Text", "Segoe UI"])];
        for old in self.fonts.replace(fonts) {
            unsafe { DeleteObject(old) };
        }
        unsafe { SetWindowPos(self.button, null_mut(), self.px(WIDTH - MARGIN - 110), self.px(HEIGHT - 46), self.px(110), self.px(30), SWP_NOZORDER | SWP_NOACTIVATE) };
    }

    /// En medio de la ventana de la que sale, sin salirse de la pantalla.
    unsafe fn place(&self, near: HWND) {
        unsafe {
            let mut area = RECT { left: 0, top: 0, right: self.px(WIDTH), bottom: self.px(HEIGHT) };
            AdjustWindowRectExForDpi(&mut area, STYLE, 0, 0, self.dpi.get());
            let (w, h) = (area.right - area.left, area.bottom - area.top);
            let mut screen = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..zeroed() };
            GetMonitorInfoW(MonitorFromWindow(near, MONITOR_DEFAULTTOPRIMARY), &mut screen);
            let (work, mut over) = (screen.rcWork, screen.rcWork);
            if !near.is_null() && IsWindowVisible(near) != 0 && IsIconic(near) == 0 {
                GetWindowRect(near, &mut over);
            }
            let x = ((over.left + over.right - w) / 2).min(work.right - w).max(work.left);
            let y = ((over.top + over.bottom - h) / 2).min(work.bottom - h).max(work.top);
            SetWindowPos(self.window, HWND_TOP, x, y, w, h, SWP_NOACTIVATE);
        }
    }

    unsafe fn tick(&self) {
        unsafe {
            if self.state.over.load(Relaxed) {
                DestroyWindow(self.window);
                return;
            }
            let (done, all) = { let told = self.state.told.lock().unwrap(); (told.done, told.all) };
            if all > 0 {
                self.part.set(self.part.get().max(done.min(all) as f64 / all as f64));
                let mut samples = self.samples.borrow_mut();
                samples.push_back((Instant::now(), done));
                while samples.front().is_some_and(|s| s.0.elapsed() > Duration::from_secs(5)) {
                    samples.pop_front();
                }
            }
            if let Some(bar) = &self.taskbar {
                let window = windows::Win32::Foundation::HWND(self.window as _);
                let _ = bar.SetProgressState(window, if all > 0 { TBPF_NORMAL } else { TBPF_INDETERMINATE });
                if all > 0 {
                    let _ = bar.SetProgressValue(window, (self.part.get() * 1000.0) as u64, 1000);
                }
            }
            InvalidateRect(self.window, null(), 0);
        }
    }

    /// Lo que falta, al ritmo de los últimos segundos.
    fn left(&self, told: &Told) -> Option<String> {
        let samples = self.samples.borrow();
        let (first, last) = (samples.front()?, samples.back()?);
        let (time, made) = (last.0.duration_since(first.0).as_secs_f64(), last.1.saturating_sub(first.1));
        (time > 1.5 && made > 0 && told.all > told.done).then(|| time_left((told.all - told.done) as f64 * time / made as f64))
    }

    unsafe fn paint(&self) {
        unsafe {
            let mut paint: PAINTSTRUCT = zeroed();
            let target = BeginPaint(self.window, &mut paint);
            let mut all: RECT = zeroed();
            GetClientRect(self.window, &mut all);
            let mut dc: HDC = null_mut();
            let buffer = BeginBufferedPaint(target, &all, BPBF_COMPATIBLEBITMAP, null(), &mut dc);
            self.paint_on(if buffer == 0 { target } else { dc }, &all);
            if buffer != 0 {
                EndBufferedPaint(buffer, 1);
            }
            EndPaint(self.window, &paint);
        }
    }

    fn paint_on(&self, dc: HDC, all: &RECT) {
        let (t, [title, text], told) = (self.theme.get(), self.fonts.get(), self.state.told.lock().unwrap().clone());
        fill(dc, all, t.bar);
        let line = |y: i32, h: i32| RECT { left: self.px(MARGIN), top: self.px(y), right: all.right - self.px(MARGIN), bottom: self.px(y + h) };
        draw(dc, title, t.text, &self.title, line(12, 22), DT_END_ELLIPSIS);
        if told.all > 0 {
            draw(dc, title, t.text, &format!("{} %", (self.part.get() * 100.0) as u32), line(12, 22), DT_RIGHT);
        }
        let mut count = told.count.clone();
        if let Some(left) = self.left(&told) {
            count += &format!("  ·  {left}");
        }
        draw(dc, text, t.quiet, &count, line(35, 20), DT_END_ELLIPSIS);
        let area = line(62, 5);
        round(dc, &area, self.px(2), t.pressed, t.pressed);
        let wide = area.right - area.left;
        if told.all > 0 {
            let width = (wide as f64 * self.part.get()) as i32;
            if width > self.px(3) {
                round(dc, &RECT { right: area.left + width, ..area }, self.px(2), t.accent, t.accent);
            }
        } else {
            // Aún no se sabe cuánto hay: un trozo que va y viene.
            let (piece, beat) = (wide / 4, (unsafe { GetTickCount() } % 1600) as f64 / 1600.0);
            let from = area.left + ((wide - piece) as f64 * (1.0 - (beat * 2.0 - 1.0).abs())) as i32;
            round(dc, &RECT { left: from, right: from + piece, ..area }, self.px(2), t.accent, t.accent);
        }
        draw(dc, text, t.quiet, &told.now, line(74, 20), DT_PATH_ELLIPSIS);
    }

    fn paint_button(&self, info: &NMCUSTOMDRAW) {
        let (t, dc, area) = (self.theme.get(), info.hdc, info.rc);
        let is = |state| info.uItemState & state != 0;
        fill(dc, &area, t.bar);
        let back = if is(CDIS_SELECTED) { t.pressed } else if is(CDIS_HOT) { t.hot } else { t.field };
        round(dc, &area, self.px(4), back, if is(CDIS_FOCUS) { t.quiet } else { t.line });
        draw(dc, self.fonts.get()[1], t.text, t!("Cancelar", "Cancel"), area, DT_CENTER);
    }

    unsafe fn cancel(&self) {
        self.state.stop.store(true, Relaxed);
        // El disco puede tardar en soltar lo que tenía a medias: la ventana no espera.
        unsafe { DestroyWindow(self.window) };
    }
}

unsafe extern "system" fn procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        let view = GetWindowLongPtrW(window, GWLP_USERDATA) as *const View;
        let Some(view) = view.as_ref() else { return DefWindowProcW(window, message, wparam, lparam) };
        match message {
            WM_TIMER => view.tick(),
            WM_PAINT => view.paint(),
            WM_ERASEBKGND => return 1,
            WM_CLOSE => view.cancel(),
            WM_COMMAND if wparam & 0xFFFF == CANCEL => view.cancel(),
            WM_NOTIFY if (*(lparam as *const NMHDR)).code == NM_CUSTOMDRAW => {
                view.paint_button(&*(lparam as *const NMCUSTOMDRAW));
                return CDRF_SKIPDEFAULT as LRESULT;
            }
            WM_SETTINGCHANGE => view.dress(),
            WM_DPICHANGED => {
                view.dpi.set(wparam as u32 & 0xFFFF);
                let r = &*(lparam as *const RECT);
                SetWindowPos(window, null_mut(), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                view.scale();
            }
            WM_DESTROY => PostQuitMessage(0),
            _ => return DefWindowProcW(window, message, wparam, lparam),
        }
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn work_runs_and_quick_work_shows_nothing() {
        let stop = AtomicBool::new(false);
        assert_eq!(watched(0, "x", &stop, || unreachable!("no ha dado tiempo"), || 7), 7);
        assert!(!stop.load(Relaxed));
    }
}
