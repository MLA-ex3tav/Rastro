//! DLL COM en proceso (`InprocServer32`) para `DelegateExecute` de Windows.
//!
//! Corre dentro del propio `explorer.exe` al pulsar Win+E o abrir una carpeta:
//! - Si hay una ventana de Rastro en espera, la despierta directo por `WM_COPYDATA` en < 1 ms (sin `CreateProcess`).
//! - Si no la hay (o es de otra versión), lanza `rastro.exe` junto a esta DLL como respaldo.

use std::{
    cell::{Cell, RefCell},
    ffi::c_void,
    mem::zeroed,
    path::PathBuf,
    ptr::null_mut,
    sync::atomic::{AtomicIsize, AtomicU32, Ordering},
};

use windows::{
    Win32::{
        Foundation::{
            CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_NOINTERFACE, HINSTANCE, HWND, LPARAM,
            POINT, S_FALSE, S_OK, WPARAM,
        },
        System::{
            Com::{CoTaskMemFree, IClassFactory, IClassFactory_Impl},
            DataExchange::COPYDATASTRUCT,
            LibraryLoader::GetModuleFileNameW,
            Threading::{
                CREATE_NEW_PROCESS_GROUP, CreateProcessW, PROCESS_INFORMATION, STARTF_USESHOWWINDOW,
                STARTUPINFOW,
            },
        },
        UI::{
            Shell::{
                IExecuteCommand, IExecuteCommand_Impl, IObjectWithSelection, IObjectWithSelection_Impl,
                IShellItem, IShellItemArray, SIGDN, SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_FILESYSPATH,
            },
            WindowsAndMessaging::{
                AllowSetForegroundWindow, FindWindowW, GetWindowThreadProcessId, SMTO_ABORTIFHUNG,
                SW_SHOWNORMAL, SendMessageTimeoutW, WM_COPYDATA,
            },
        },
    },
    core::{BOOL, GUID, HRESULT, Interface, PCWSTR, PWSTR, Ref, Result, implement, w},
};

/// Debe coincidir con `install.rs`.
const CLSID: GUID = GUID::from_u128(0x8b6f4c2a_3e19_4f0d_9a7b_5c8d2e1f4a60);
/// Debe coincidir con `standby.rs`.
const TAG: usize = 0x5241_5354;
const DLL_PROCESS_ATTACH: u32 = 1;

static MODULE: AtomicIsize = AtomicIsize::new(0);
static LOCKS: AtomicU32 = AtomicU32::new(0);

#[unsafe(no_mangle)]
pub extern "system" fn DllMain(module: HINSTANCE, reason: u32, _reserved: *mut c_void) -> BOOL {
    if reason == DLL_PROCESS_ATTACH {
        MODULE.store(module.0 as isize, Ordering::Relaxed);
    }
    BOOL(1)
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllCanUnloadNow() -> HRESULT {
    if LOCKS.load(Ordering::Acquire) == 0 { S_OK } else { S_FALSE }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllGetClassObject(
    clsid: *const GUID,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if ppv.is_null() {
        return E_NOINTERFACE;
    }
    unsafe { *ppv = null_mut() };
    if clsid.is_null() || unsafe { *clsid } != CLSID {
        return CLASS_E_CLASSNOTAVAILABLE;
    }
    let factory: IClassFactory = Factory.into();
    unsafe { factory.query(riid, ppv) }
}

#[implement(IClassFactory)]
struct Factory;

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(
        &self,
        outer: Ref<'_, windows::core::IUnknown>,
        riid: *const GUID,
        object: *mut *mut c_void,
    ) -> Result<()> {
        if object.is_null() {
            return Err(E_NOINTERFACE.into());
        }
        unsafe { *object = null_mut() };
        if outer.is_some() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        LOCKS.fetch_add(1, Ordering::AcqRel);
        let command: IExecuteCommand = OpenCommand {
            target: RefCell::new(None),
            show: Cell::new(SW_SHOWNORMAL.0),
        }
        .into();
        unsafe { command.query(riid, object).ok() }
    }

    fn LockServer(&self, lock: BOOL) -> Result<()> {
        if lock.as_bool() {
            LOCKS.fetch_add(1, Ordering::AcqRel);
        } else {
            LOCKS.fetch_sub(1, Ordering::AcqRel);
        }
        Ok(())
    }
}

#[implement(IExecuteCommand, IObjectWithSelection)]
struct OpenCommand {
    target: RefCell<Option<String>>,
    show: Cell<i32>,
}

impl Drop for OpenCommand {
    fn drop(&mut self) {
        LOCKS.fetch_sub(1, Ordering::AcqRel);
    }
}

impl IObjectWithSelection_Impl for OpenCommand_Impl {
    fn SetSelection(&self, items: Ref<'_, IShellItemArray>) -> Result<()> {
        let Some(items) = items.as_ref() else {
            *self.target.borrow_mut() = None;
            return Ok(());
        };
        let count = unsafe { items.GetCount() }.unwrap_or(0);
        if count == 0 {
            *self.target.borrow_mut() = None;
            return Ok(());
        }
        if let Ok(item) = unsafe { items.GetItemAt(0) } {
            let path = display_name(&item, SIGDN_FILESYSPATH)
                .or_else(|| display_name(&item, SIGDN_DESKTOPABSOLUTEPARSING));
            *self.target.borrow_mut() = path;
        }
        Ok(())
    }

    fn GetSelection(&self, _riid: *const GUID, ppv: *mut *mut c_void) -> Result<()> {
        if !ppv.is_null() {
            unsafe { *ppv = null_mut() };
        }
        Err(E_NOINTERFACE.into())
    }
}

impl IExecuteCommand_Impl for OpenCommand_Impl {
    fn SetKeyState(&self, _state: u32) -> Result<()> {
        Ok(())
    }

    fn SetParameters(&self, _params: &PCWSTR) -> Result<()> {
        Ok(())
    }

    fn SetPosition(&self, _pt: &POINT) -> Result<()> {
        Ok(())
    }

    fn SetShowWindow(&self, show: i32) -> Result<()> {
        self.show.set(show);
        Ok(())
    }

    fn SetNoShowUI(&self, _no_ui: BOOL) -> Result<()> {
        Ok(())
    }

    fn SetDirectory(&self, _dir: &PCWSTR) -> Result<()> {
        Ok(())
    }

    fn Execute(&self) -> Result<()> {
        let raw = self.target.borrow_mut().take();
        let show = self.show.get();
        let target = match raw.as_deref() {
            None | Some("") => String::new(),
            Some(raw) => {
                let lower = raw.to_ascii_lowercase();
                if lower == "::{20d04fe0-3aea-1069-a2d8-08002b30309d}" || lower == "shell:mycomputerfolder" {
                    String::new()
                } else if lower == "::{645ff040-5081-101b-9f08-00aa002f954e}" || lower == "shell:recyclebinfolder" {
                    "shell:RecycleBinFolder".to_owned()
                } else if raw.starts_with("::") || lower.starts_with("shell:") {
                    spawn_raw("explorer.exe", Some(raw), show);
                    return Ok(());
                } else {
                    raw.to_owned()
                }
            }
        };
        let Some(exe) = sibling_rastro() else {
            return Ok(());
        };
        let exe_str = exe.to_string_lossy();
        if !wake_standby(&exe_str, &target, show) {
            let arg = (!target.is_empty()).then_some(target.as_str());
            spawn_raw(&exe_str, arg, show);
        }
        Ok(())
    }
}

fn display_name(item: &IShellItem, kind: SIGDN) -> Option<String> {
    let raw: PWSTR = unsafe { item.GetDisplayName(kind) }.ok()?;
    let text = unsafe { raw.to_string() }.ok();
    unsafe { CoTaskMemFree(Some(raw.0.cast())) };
    text.filter(|s| !s.is_empty())
}

fn sibling_rastro() -> Option<PathBuf> {
    let module = MODULE.load(Ordering::Relaxed);
    if module == 0 {
        return None;
    }
    let mut buf = [0u16; 1024];
    let len = unsafe { GetModuleFileNameW(Some(HINSTANCE(module as *mut c_void).into()), &mut buf) } as usize;
    if len == 0 || len >= buf.len() {
        return None;
    }
    let dll = PathBuf::from(String::from_utf16_lossy(&buf[..len]));
    Some(dll.with_file_name("rastro.exe"))
}

/// Despierta la ventana en espera con el mismo protocolo `WM_COPYDATA` de `standby.rs`.
/// Usa versión `"*"` o la versión incrustada: `standby::receive` la acepta si coincide el `.exe`.
fn wake_standby(exe: &str, folder: &str, show: i32) -> bool {
    let window = unsafe { FindWindowW(w!("RastroVentana"), w!("Rastro en espera")) }.unwrap_or(HWND(null_mut()));
    if window.0.is_null() {
        return false;
    }
    let packed_start = if folder.is_empty() { String::new() } else { format!("+{folder}") };
    // Versión "*" indica llamada desde nuestra propia DLL hermana del mismo directorio.
    let words = format!("*\0{exe}\0{show}\0{packed_start}\0");
    let data: Vec<u16> = words.encode_utf16().collect();
    let copy = COPYDATASTRUCT {
        dwData: TAG,
        cbData: (data.len() * 2) as u32,
        lpData: data.as_ptr() as *mut c_void,
    };
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(window, Some(&mut pid));
        if pid != 0 {
            let _ = AllowSetForegroundWindow(pid);
        }
        let mut answer = 0usize;
        let sent = SendMessageTimeoutW(
            window,
            WM_COPYDATA,
            WPARAM(0),
            LPARAM((&raw const copy) as isize),
            SMTO_ABORTIFHUNG,
            3000,
            Some(&mut answer),
        );
        sent.0 != 0 && answer == 1
    }
}

fn spawn_raw(exe: &str, arg: Option<&str>, show: i32) {
    let mut cmd = match arg {
        Some(a) => format!("\"{exe}\" \"{a}\""),
        None => format!("\"{exe}\""),
    };
    let mut wide: Vec<u16> = cmd.encode_utf16().chain(Some(0)).collect();
    cmd.clear();
    let mut si: STARTUPINFOW = unsafe { zeroed() };
    si.cb = size_of::<STARTUPINFOW>() as u32;
    si.dwFlags = STARTF_USESHOWWINDOW;
    si.wShowWindow = show as u16;
    let mut pi: PROCESS_INFORMATION = unsafe { zeroed() };
    let ok = unsafe {
        CreateProcessW(
            PCWSTR::null(),
            Some(PWSTR(wide.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_NEW_PROCESS_GROUP,
            None,
            PCWSTR::null(),
            &si,
            &mut pi,
        )
    };
    if ok.is_ok() {
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(pi.hThread);
            let _ = windows::Win32::Foundation::CloseHandle(pi.hProcess);
        }
    }
}
