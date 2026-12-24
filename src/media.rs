//! Vídeo y música, con el reproductor de Windows. No suena nada hasta que se pulsa: hasta entonces el archivo ni se abre.

use std::{ffi::c_void, fs::File, io::Read, mem::ManuallyDrop};

use windows::{
    Win32::{
        Foundation::{COLORREF, HWND},
        Media::MediaFoundation::*,
        System::{
            Com::StructuredStorage::PROPVARIANT,
            LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
            Variant::VT_I8,
        },
        UI::WindowsAndMessaging::PostMessageW,
    },
    core::{BOOL, Error, HRESULT, HSTRING, Interface, PCWSTR, Result, s, w},
};
use windows_core::implement;

/// Avisa a la ventana: 1 si algo falló.
pub const WM_MEDIA: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 9;

pub fn is_media(extension: &str, path: &str) -> bool {
    match extension {
        "mp4" | "m4v" | "mov" | "avi" | "wmv" | "mkv" | "webm" | "3gp" | "3g2" | "mpg" | "mpeg" | "m2ts" | "mts" => true,
        "mp3" | "wav" | "flac" | "m4a" | "aac" | "wma" | "ogg" | "oga" | "opus" | "aif" | "aiff" => true,
        // También es TypeScript: un vídeo lleva esta marca cada 188 bytes.
        "ts" => {
            let mut start = [0; 189];
            File::open(path).is_ok_and(|mut f| f.read_exact(&mut start).is_ok()) && start[0] == 0x47 && start[188] == 0x47
        }
        _ => false,
    }
}

/// Con el color de lo que no llena la imagen.
pub struct Player(IMFPMediaPlayer, u32);

#[implement(IMFPMediaPlayerCallback)]
struct Watcher(isize);

impl IMFPMediaPlayerCallback_Impl for Watcher_Impl {
    fn OnMediaPlayerEvent(&self, event: *const MFP_EVENT_HEADER) {
        unsafe {
            if let Some(event) = event.as_ref() {
                let _ = PostMessageW(Some(HWND(self.0 as _)), WM_MEDIA, windows::Win32::Foundation::WPARAM(event.hrEvent.is_err() as usize), Default::default());
            }
        }
    }
}

type Create = unsafe extern "system" fn(PCWSTR, BOOL, i32, *mut c_void, HWND, *mut *mut c_void) -> HRESULT;

impl Player {
    /// Empieza a reproducir dentro de `screen` y cuenta lo que pasa a `window`.
    pub fn start(path: &str, window: isize, screen: isize, back: u32) -> Result<Player> {
        unsafe {
            // Las ediciones N de Windows no lo traen: se busca al usarlo, y no al abrir Rastro.
            let library = LoadLibraryExW(w!("mfplay.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)?;
            let create: Create = std::mem::transmute(GetProcAddress(library, s!("MFPCreateMediaPlayer")).ok_or_else(Error::from_win32)?);
            let watcher: IMFPMediaPlayerCallback = Watcher(window).into();
            let mut player = std::ptr::null_mut();
            create(PCWSTR(HSTRING::from(path).as_ptr()), true.into(), MFP_OPTION_NONE.0, watcher.as_raw(), HWND(screen as _), &mut player).ok()?;
            let player = IMFPMediaPlayer::from_raw(player);
            Ok(Player(player, back))
        }
    }

    pub fn playing(&self) -> bool {
        unsafe { self.0.GetState() }.is_ok_and(|s| s == MFP_MEDIAPLAYER_STATE_PLAYING)
    }

    pub fn toggle(&self) {
        let _ = unsafe { if self.playing() { self.0.Pause() } else { self.0.Play() } };
    }

    /// Por dónde va y cuánto dura, en segundos.
    pub fn times(&self) -> (f64, f64) {
        let seconds = |value: Result<PROPVARIANT>| value.map_or(0.0, |v| unsafe { v.Anonymous.Anonymous.Anonymous.hVal as f64 / 1e7 });
        unsafe { (seconds(self.0.GetPosition(&MFP_POSITIONTYPE_100NS)), seconds(self.0.GetDuration(&MFP_POSITIONTYPE_100NS))) }
    }

    pub fn go(&self, seconds: f64) {
        let mut to = PROPVARIANT::default();
        unsafe {
            let inner: &mut ManuallyDrop<_> = &mut to.Anonymous.Anonymous;
            inner.vt = VT_I8;
            inner.Anonymous.hVal = (seconds.max(0.0) * 1e7) as i64;
            let _ = self.0.SetPosition(&MFP_POSITIONTYPE_100NS, &to);
        }
    }

    pub fn has_picture(&self) -> bool {
        let mut size = windows::Win32::Foundation::SIZE::default();
        unsafe { self.0.GetNativeVideoSize(Some(&mut size), None) }.is_ok() && size.cx > 0
    }

    pub fn refresh(&self) {
        unsafe {
            // Hasta que el vídeo está cargado no lo admite.
            let _ = self.0.SetBorderColor(COLORREF(self.1));
            let _ = self.0.UpdateVideo();
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let _ = unsafe { self.0.Shutdown() };
    }
}

/// 3:07 o 1:02:03.
pub fn clock(seconds: f64) -> String {
    let s = seconds.max(0.0) as u64;
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_video_from_typescript() {
        let path = std::env::temp_dir().join(format!("rastro-{}.ts", std::process::id()));
        let name = path.to_string_lossy();
        std::fs::write(&path, "const a = 1;\n".repeat(40)).unwrap();
        assert!(!is_media("ts", &name));
        std::fs::write(&path, [0x47; 400]).unwrap();
        assert!(is_media("ts", &name));
        std::fs::remove_file(&path).unwrap();
        assert!(is_media("mp4", "") && !is_media("txt", ""));
        assert_eq!((clock(187.9), clock(3723.0)), ("3:07".into(), "1:02:03".into()));
    }
}
