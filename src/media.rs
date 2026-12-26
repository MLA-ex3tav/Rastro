//! Vídeo y música, con los reproductores de Windows: el moderno, y el antiguo para lo poco que solo abre él. No suena nada hasta que se pulsa: hasta entonces el archivo ni se abre.

use std::{
    cell::Cell,
    ffi::c_void,
    fs::File,
    io::Read,
    mem::ManuallyDrop,
    sync::atomic::{AtomicIsize, Ordering},
};

use windows::{
    Win32::{
        Foundation::{COLORREF, HMODULE, HWND, LPARAM, RECT, WPARAM},
        Graphics::{
            Direct3D::{D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE},
            Direct3D11::{D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION, ID3D11Device, ID3D11Multithread},
        },
        Media::MediaFoundation::*,
        System::{
            Com::{CLSCTX_ALL, CoCreateInstance, StructuredStorage::PROPVARIANT},
            LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
            Variant::VT_I8,
        },
        UI::WindowsAndMessaging::{GetClientRect, PostMessageW},
    },
    core::{BOOL, BSTR, Error, HRESULT, HSTRING, IUnknown, Interface, PCSTR, PCWSTR, Result, s, w},
};
use windows_core::implement;

/// Avisa a la ventana de lo que ha pasado: lleva un `News` y el número del reproductor que lo cuenta.
pub const WM_MEDIA: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 9;

/// Solo sonido: una canción lleva a la siguiente, y todas se ponen igual de altas.
pub fn is_song(extension: &str) -> bool {
    matches!(extension, "mp3" | "wav" | "flac" | "m4a" | "aac" | "wma" | "ogg" | "oga" | "opus" | "aif" | "aiff")
}

pub fn is_media(extension: &str, path: &str) -> bool {
    match extension {
        "mp4" | "m4v" | "mov" | "avi" | "wmv" | "mkv" | "webm" | "3gp" | "3g2" | "mpg" | "mpeg" | "m2ts" | "mts" => true,
        song if is_song(song) => true,
        // También es TypeScript: un vídeo lleva esta marca cada 188 bytes.
        "ts" => {
            let mut start = [0; 189];
            File::open(path).is_ok_and(|mut f| f.read_exact(&mut start).is_ok()) && start[0] == 0x47 && start[188] == 0x47
        }
        _ => false,
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum News {
    /// No se puede reproducir.
    Failed,
    /// No admite esa velocidad.
    Refused,
    /// Abierto, o ha empezado a sonar.
    Ready,
    /// Ha llegado a donde se le mandó.
    Arrived,
    Ended,
    Other,
}

impl News {
    const ALL: [News; 6] = [News::Failed, News::Refused, News::Ready, News::Arrived, News::Ended, News::Other];

    pub fn read(number: usize) -> News {
        News::ALL.get(number).copied().unwrap_or(News::Other)
    }

    /// No poder saltar o cambiar de velocidad no impide seguir viéndolo.
    fn of(kind: MFP_EVENT_TYPE, failed: bool) -> News {
        match kind {
            MFP_EVENT_TYPE_POSITION_SET => News::Arrived,
            MFP_EVENT_TYPE_RATE_SET if failed => News::Refused,
            MFP_EVENT_TYPE_PLAY | MFP_EVENT_TYPE_MEDIAITEM_CREATED | MFP_EVENT_TYPE_MEDIAITEM_SET | MFP_EVENT_TYPE_ERROR if failed => News::Failed,
            MFP_EVENT_TYPE_PLAY | MFP_EVENT_TYPE_MEDIAITEM_SET => News::Ready,
            MFP_EVENT_TYPE_PLAYBACK_ENDED => News::Ended,
            _ => News::Other,
        }
    }

    /// Lo que cuenta el moderno. Hasta que hay imagen o sonido no dice nada: así no tapa el fotograma con un hueco negro.
    fn modern(event: MF_MEDIA_ENGINE_EVENT) -> Option<News> {
        Some(match event {
            MF_MEDIA_ENGINE_EVENT_ERROR => News::Failed,
            MF_MEDIA_ENGINE_EVENT_PLAYING | MF_MEDIA_ENGINE_EVENT_FIRSTFRAMEREADY => News::Ready,
            MF_MEDIA_ENGINE_EVENT_SEEKED => News::Arrived,
            MF_MEDIA_ENGINE_EVENT_ENDED => News::Ended,
            MF_MEDIA_ENGINE_EVENT_PAUSE => News::Other,
            _ => return None,
        })
    }
}

enum Engine {
    Modern(IMFMediaEngineEx),
    /// Con la última velocidad pedida.
    Old(IMFPMediaPlayer, Cell<f32>),
}
use Engine::*;

pub struct Player {
    engine: Engine,
    /// Para no hacer caso a lo que diga uno ya cerrado.
    pub id: isize,
    screen: HWND,
    /// El color de lo que no llena la imagen.
    back: u32,
}

fn tell(window: isize, news: News, id: isize) {
    let _ = unsafe { PostMessageW(Some(HWND(window as _)), WM_MEDIA, WPARAM(news as usize), LPARAM(id)) };
}

/// Una función de una biblioteca de Windows. Las ediciones N no traen las de vídeo: se buscan al usarlas, y no al abrir Rastro.
pub unsafe fn find<F: Copy>(library: PCWSTR, name: PCSTR) -> Result<F> {
    const { assert!(size_of::<F>() == size_of::<usize>()) };
    unsafe {
        let library = LoadLibraryExW(library, None, LOAD_LIBRARY_SEARCH_SYSTEM32)?;
        let found = GetProcAddress(library, name).ok_or_else(Error::from_win32)?;
        Ok(std::mem::transmute_copy(&found))
    }
}

#[implement(IMFMediaEngineNotify)]
struct Listener(isize, isize);

impl IMFMediaEngineNotify_Impl for Listener_Impl {
    fn EventNotify(&self, event: u32, _: usize, _: u32) -> Result<()> {
        if let Some(news) = News::modern(MF_MEDIA_ENGINE_EVENT(event as i32)) {
            tell(self.0, news, self.1);
        }
        Ok(())
    }
}

/// La tarjeta gráfica, para que un vídeo grande no cargue el procesador.
unsafe fn graphics() -> Result<IMFDXGIDeviceManager> {
    type Device = unsafe extern "system" fn(*mut c_void, D3D_DRIVER_TYPE, HMODULE, u32, *const c_void, u32, u32, *mut *mut c_void, *mut c_void, *mut c_void) -> HRESULT;
    type Manager = unsafe extern "system" fn(*mut u32, *mut *mut c_void) -> HRESULT;
    unsafe {
        let device: Device = find(w!("d3d11.dll"), s!("D3D11CreateDevice"))?;
        let manager: Manager = find(w!("mfplat.dll"), s!("MFCreateDXGIDeviceManager"))?;
        let none = std::ptr::null_mut();
        let mut raw = none;
        let flags = D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT;
        device(none, D3D_DRIVER_TYPE_HARDWARE, HMODULE::default(), flags.0, none, 0, D3D11_SDK_VERSION, &mut raw, none, none).ok()?;
        let device = ID3D11Device::from_raw(raw);
        let _ = device.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
        let mut token = 0;
        manager(&mut token, &mut raw).ok()?;
        let manager = IMFDXGIDeviceManager::from_raw(raw);
        manager.ResetDevice(&device, token)?;
        Ok(manager)
    }
}

unsafe fn modern(path: &str, window: isize, screen: HWND, id: isize) -> Result<IMFMediaEngineEx> {
    type Startup = unsafe extern "system" fn(u32, u32) -> HRESULT;
    type Attributes = unsafe extern "system" fn(*mut *mut c_void, u32) -> HRESULT;
    unsafe {
        let startup: Startup = find(w!("mfplat.dll"), s!("MFStartup"))?;
        let attributes: Attributes = find(w!("mfplat.dll"), s!("MFCreateAttributes"))?;
        startup(MF_VERSION, 0).ok()?;
        let mut raw = std::ptr::null_mut();
        attributes(&mut raw, 3).ok()?;
        let settings = IMFAttributes::from_raw(raw);
        let listener: IMFMediaEngineNotify = Listener(window, id).into();
        settings.SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &listener.cast::<IUnknown>()?)?;
        settings.SetUINT64(&MF_MEDIA_ENGINE_PLAYBACK_HWND, screen.0 as u64)?;
        if let Ok(graphics) = graphics() {
            settings.SetUnknown(&MF_MEDIA_ENGINE_DXGI_MANAGER, &graphics.cast::<IUnknown>()?)?;
        }
        let factory: IMFMediaEngineClassFactory = CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_ALL)?;
        let engine: IMFMediaEngineEx = factory.CreateInstance(0, &settings)?.cast()?;
        if let Err(e) = engine.SetSource(&BSTR::from(path)).and_then(|_| engine.Play()) {
            let _ = engine.Shutdown();
            return Err(e);
        }
        Ok(engine)
    }
}

#[implement(IMFPMediaPlayerCallback)]
struct Watcher(isize, isize);

impl IMFPMediaPlayerCallback_Impl for Watcher_Impl {
    fn OnMediaPlayerEvent(&self, event: *const MFP_EVENT_HEADER) {
        unsafe {
            if let Some(event) = event.as_ref() {
                tell(self.0, News::of(event.eEventType, event.hrEvent.is_err()), self.1);
            }
        }
    }
}

type Create = unsafe extern "system" fn(PCWSTR, BOOL, i32, *mut c_void, HWND, *mut *mut c_void) -> HRESULT;

unsafe fn old(path: &str, window: isize, screen: HWND, id: isize) -> Result<IMFPMediaPlayer> {
    unsafe {
        let create: Create = find(w!("mfplay.dll"), s!("MFPCreateMediaPlayer"))?;
        let watcher: IMFPMediaPlayerCallback = Watcher(window, id).into();
        let mut player = std::ptr::null_mut();
        create(PCWSTR(HSTRING::from(path).as_ptr()), true.into(), MFP_OPTION_NONE.0, watcher.as_raw(), screen, &mut player).ok()?;
        Ok(IMFPMediaPlayer::from_raw(player))
    }
}

impl Player {
    /// Empieza a reproducir dentro de `screen` y cuenta lo que pasa a `window`. `again`: el moderno ya no ha podido.
    pub fn start(path: &str, window: isize, screen: isize, back: u32, again: bool) -> Result<Player> {
        static LAST: AtomicIsize = AtomicIsize::new(0);
        let (id, screen) = (LAST.fetch_add(1, Ordering::Relaxed) + 1, HWND(screen as _));
        let last = || unsafe { old(path, window, screen, id) }.map(|p| Old(p, Cell::new(1.0)));
        let engine = if again { last()? } else { unsafe { modern(path, window, screen, id) }.map(Modern).or_else(|_| last())? };
        Ok(Player { engine, id, screen, back })
    }

    pub fn is_modern(&self) -> bool {
        matches!(self.engine, Modern(_))
    }

    pub fn playing(&self) -> bool {
        match &self.engine {
            Modern(e) => unsafe { !e.IsPaused().as_bool() && !e.IsEnded().as_bool() },
            Old(p, _) => unsafe { p.GetState() }.is_ok_and(|s| s == MFP_MEDIAPLAYER_STATE_PLAYING),
        }
    }

    pub fn toggle(&self) {
        let playing = self.playing();
        let _ = unsafe {
            match &self.engine {
                Modern(e) if playing => e.Pause(),
                Modern(e) => {
                    if e.IsEnded().as_bool() {
                        let _ = e.SetCurrentTime(0.0);
                    }
                    e.Play()
                }
                Old(p, _) if playing => p.Pause(),
                Old(p, _) => p.Play(),
            }
        };
    }

    /// Por dónde va y cuánto dura, en segundos.
    pub fn times(&self) -> (f64, f64) {
        match &self.engine {
            Modern(e) => {
                // Hasta que se abre, la duración no es un número.
                let known = |value: f64| if value.is_finite() { value } else { 0.0 };
                unsafe { (known(e.GetCurrentTime()), known(e.GetDuration())) }
            }
            Old(p, _) => {
                let seconds = |value: Result<PROPVARIANT>| value.map_or(0.0, |v| unsafe { v.Anonymous.Anonymous.Anonymous.hVal as f64 / 1e7 });
                unsafe { (seconds(p.GetPosition(&MFP_POSITIONTYPE_100NS)), seconds(p.GetDuration(&MFP_POSITIONTYPE_100NS))) }
            }
        }
    }

    /// Volumen de 0 a 1 y silencio, sin tocar la velocidad.
    pub fn set_volume(&self, volume: f64, muted: bool) {
        let _ = unsafe {
            match &self.engine {
                Modern(e) => e.SetVolume(volume).and_then(|_| e.SetMuted(muted)),
                Old(p, _) => p.SetVolume(volume as f32).and_then(|_| p.SetMute(muted)),
            }
        };
    }

    /// Cambia la velocidad. Dice si el archivo la admite.
    pub fn set_rate(&self, rate: f32) -> bool {
        let (player, now) = match &self.engine {
            Modern(e) => unsafe {
                // La de fábrica también: al terminar de abrirse vuelve a ella.
                return e.IsPlaybackRateSupported(rate as f64).as_bool() && e.SetDefaultPlaybackRate(rate as f64).and_then(|_| e.SetPlaybackRate(rate as f64)).is_ok();
            },
            Old(p, now) => (p, now),
        };
        if (now.get() - rate).abs() < 0.001 {
            return true;
        }
        unsafe {
            let (mut slowest, mut fastest) = (0.0f32, 0.0f32);
            if player.GetSupportedRates(true, &mut slowest, &mut fastest).is_ok() && fastest > 0.0 && (rate < slowest - 0.001 || rate > fastest + 0.001) {
                return false;
            }
            // Parado un instante, el sonido no se corta ni se separa de la imagen.
            let was_playing = self.playing();
            if was_playing {
                let _ = player.Pause();
            }
            let ok = player.SetRate(rate).is_ok();
            if ok {
                now.set(rate);
            }
            if was_playing {
                let _ = player.Play();
            }
            ok
        }
    }

    /// Reaplica volumen, silencio y velocidad (por ejemplo al abrirse el archivo).
    pub fn tune(&self, volume: f64, muted: bool, rate: f32) {
        self.set_volume(volume, muted);
        let now = match &self.engine {
            Modern(e) => unsafe { e.GetPlaybackRate() as f32 },
            Old(_, now) => now.get(),
        };
        if (now - rate).abs() > 0.001 {
            self.set_rate(rate);
        }
    }

    /// Desde el principio, al acabar.
    pub fn again(&self) {
        self.go(0.0);
        let _ = unsafe {
            match &self.engine {
                Modern(e) => e.Play(),
                Old(p, _) => p.Play(),
            }
        };
    }

    /// Dice si lo ha admitido: luego avisa al llegar.
    pub fn go(&self, seconds: f64) -> bool {
        let player = match &self.engine {
            Modern(e) => return unsafe { e.SetCurrentTime(seconds.max(0.0)) }.is_ok(),
            Old(p, _) => p,
        };
        let mut to = PROPVARIANT::default();
        unsafe {
            let inner: &mut ManuallyDrop<_> = &mut to.Anonymous.Anonymous;
            inner.vt = VT_I8;
            inner.Anonymous.hVal = (seconds.max(0.0) * 1e7) as i64;
            player.SetPosition(&MFP_POSITIONTYPE_100NS, &to).is_ok()
        }
    }

    /// La forma de la imagen, si la hay: ancho y alto, ya con los píxeles que no son cuadrados.
    pub fn shape(&self) -> Option<(f64, f64)> {
        let (size, ratio) = match &self.engine {
            Modern(e) => {
                let (mut size, mut ratio) = ((0, 0), (0, 0));
                unsafe {
                    e.GetNativeVideoSize(Some(&mut size.0), Some(&mut size.1)).ok()?;
                    let _ = e.GetVideoAspectRatio(Some(&mut ratio.0), Some(&mut ratio.1));
                }
                (size, ratio)
            }
            Old(p, _) => {
                let (mut size, mut ratio) = (windows::Win32::Foundation::SIZE::default(), windows::Win32::Foundation::SIZE::default());
                unsafe { p.GetNativeVideoSize(Some(&mut size), Some(&mut ratio)) }.ok()?;
                ((size.cx.max(0) as u32, size.cy.max(0) as u32), (ratio.cx.max(0) as u32, ratio.cy.max(0) as u32))
            }
        };
        let shape = if ratio.0 > 0 && ratio.1 > 0 { ratio } else { size };
        (size.0 > 0 && shape.1 > 0).then_some((shape.0 as f64, shape.1 as f64))
    }

    /// La ventana ha cambiado de tamaño.
    pub fn refresh(&self) {
        unsafe {
            // Hasta que el vídeo está cargado no lo admiten.
            match &self.engine {
                Modern(e) => {
                    let mut all = RECT::default();
                    let _ = GetClientRect(self.screen, &mut all);
                    let [red, green, blue, _] = self.back.to_le_bytes();
                    let border = MFARGB { rgbBlue: blue, rgbGreen: green, rgbRed: red, rgbAlpha: 255 };
                    let _ = e.UpdateVideoStream(None, Some(&all), Some(&border));
                }
                Old(p, _) => {
                    let _ = p.SetBorderColor(COLORREF(self.back));
                    let _ = p.UpdateVideo();
                }
            }
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let _ = unsafe {
            match &self.engine {
                Modern(e) => e.Shutdown(),
                Old(p, _) => p.Shutdown(),
            }
        };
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
    fn only_some_failures_matter() {
        assert_eq!(News::of(MFP_EVENT_TYPE_POSITION_SET, true), News::Arrived);
        assert_eq!(News::of(MFP_EVENT_TYPE_RATE_SET, true), News::Refused);
        assert_eq!(News::of(MFP_EVENT_TYPE_MEDIAITEM_CREATED, true), News::Failed);
        assert_eq!(News::modern(MF_MEDIA_ENGINE_EVENT_ERROR), Some(News::Failed));
        assert_eq!(News::modern(MF_MEDIA_ENGINE_EVENT_TIMEUPDATE), None);
        assert!(News::ALL.iter().all(|n| News::read(*n as usize) == *n));
    }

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
