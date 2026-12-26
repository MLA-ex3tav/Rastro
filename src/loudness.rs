//! Cuánto suena una canción de verdad, medido como lo hacen las emisoras (ITU-R BS.1770): así todas se ponen igual de altas.

use std::{
    collections::HashMap,
    os::windows::fs::MetadataExt,
    sync::{Mutex, atomic::{AtomicBool, Ordering}},
    time::SystemTime,
};

use windows::{
    Win32::{
        Media::MediaFoundation::*,
        System::Com::{IStream, StructuredStorage::PROPVARIANT},
        UI::Shell::SHCreateMemStream,
    },
    core::{GUID, HRESULT, HSTRING, Interface, PCWSTR, Result, s, w},
};

use crate::media::find;

/// A lo que se dejan todas, en LUFS.
const GOAL: f64 = -16.0;
/// Lo que suele sonar una canción de ahora: se supone hasta que está medida.
const USUAL: f64 = -10.0;
/// Se lee entera a la memoria, para no tener el archivo cogido mientras se mide.
const LIMIT: u64 = 300 << 20;
/// Una muy larga se mide a trozos: con esto, en segundos, ya se sabe cómo suena.
const LONG: f64 = 900.0;
const PIECES: usize = 60;

type Mark = (String, u64, Option<SystemTime>);
static KNOWN: Mutex<Option<HashMap<Mark, Option<f64>>>> = Mutex::new(None);

fn mark(path: &str) -> Option<Mark> {
    let meta = std::fs::metadata(path).ok()?;
    // Lo que solo está en la nube no se baja para esto.
    (meta.file_attributes() & 0x0044_1000 == 0 && meta.len() <= LIMIT).then(|| (path.to_lowercase(), meta.len(), meta.modified().ok()))
}

/// Lo ya medido, sin esperar.
pub fn known(path: &str) -> Option<f64> {
    KNOWN.lock().unwrap().as_ref()?.get(&mark(path)?).copied()?
}

/// La mide, si no lo estaba. Nada, si no se puede o se ha dejado a medias.
pub fn of(path: &str, stop: &AtomicBool) -> Option<f64> {
    let mark = mark(path)?;
    if let Some(known) = KNOWN.lock().unwrap().as_ref().and_then(|k| k.get(&mark)) {
        return *known;
    }
    let level = unsafe { measure(path, stop) }.ok().flatten();
    if !stop.load(Ordering::Relaxed) {
        KNOWN.lock().unwrap().get_or_insert_default().insert(mark, level);
    }
    level
}

/// El volumen que hay que poner para que se oiga como las demás. Nunca pasa del máximo, así que no distorsiona: una muy
/// baja solo se puede subir hasta ahí.
pub fn even(volume: f64, level: Option<f64>) -> f64 {
    (volume * 10f64.powf((GOAL - level.unwrap_or(USUAL)) / 20.0)).clamp(0.0, 1.0)
}

unsafe fn measure(path: &str, stop: &AtomicBool) -> Result<Option<f64>> {
    type Startup = unsafe extern "system" fn(u32, u32) -> HRESULT;
    type Make = unsafe extern "system" fn(*mut *mut std::ffi::c_void) -> HRESULT;
    type Wrap = unsafe extern "system" fn(*mut std::ffi::c_void, *mut *mut std::ffi::c_void) -> HRESULT;
    type Read = unsafe extern "system" fn(*mut std::ffi::c_void, *mut std::ffi::c_void, *mut *mut std::ffi::c_void) -> HRESULT;
    const SOUND: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
    unsafe {
        let startup: Startup = find(w!("mfplat.dll"), s!("MFStartup"))?;
        let make: Make = find(w!("mfplat.dll"), s!("MFCreateMediaType"))?;
        let wrap: Wrap = find(w!("mfplat.dll"), s!("MFCreateMFByteStreamOnStream"))?;
        let read: Read = find(w!("mfreadwrite.dll"), s!("MFCreateSourceReaderFromByteStream"))?;
        startup(MF_VERSION, 0).ok()?;

        let stream: IStream = {
            let bytes = std::fs::read(path)?;
            let Some(stream) = SHCreateMemStream(Some(&bytes)) else { return Ok(None) };
            stream
        };
        let mut raw = std::ptr::null_mut();
        wrap(stream.as_raw(), &mut raw).ok()?;
        let bytes = IMFByteStream::from_raw(raw);
        // Por el nombre sabe Windows qué clase de archivo es.
        bytes.cast::<IMFAttributes>()?.SetString(&MF_BYTESTREAM_ORIGIN_NAME, PCWSTR(HSTRING::from(path).as_ptr()))?;
        raw = std::ptr::null_mut();
        // Los OGG y Opus no: Windows los reproduce, pero no los deja leer.
        read(bytes.as_raw(), std::ptr::null_mut(), &mut raw).ok()?;
        let reader = IMFSourceReader::from_raw(raw);
        reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
        reader.SetStreamSelection(SOUND, true)?;
        raw = std::ptr::null_mut();
        make(&mut raw).ok()?;
        let wanted = IMFMediaType::from_raw(raw);
        wanted.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        wanted.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_Float)?;
        reader.SetCurrentMediaType(SOUND, None, &wanted)?;
        let form = || -> Result<(u32, u32)> {
            let now = reader.GetCurrentMediaType(SOUND)?;
            Ok((now.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)?, now.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)?))
        };
        let (rate, channels) = form()?;
        if rate < 4000 || channels == 0 {
            return Ok(None);
        }
        let mut meter = Meter::new(rate as f64, channels as usize);
        let whole = reader.GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION).map_or(0.0, |v| v.Anonymous.Anonymous.Anonymous.uhVal as f64 / 1e7);
        let pieces = if whole > LONG { PIECES } else { 1 };
        for piece in 0..pieces {
            let mut left = f64::INFINITY;
            if pieces > 1 {
                let to = PROPVARIANT::from((whole * (piece as f64 + 0.5) / pieces as f64 * 1e7) as i64);
                reader.SetCurrentPosition(&GUID::zeroed(), &to)?;
                meter.cut();
                left = 3.0 * rate as f64;
            }
            while left > 0.0 {
                if stop.load(Ordering::Relaxed) {
                    return Ok(None);
                }
                let (mut flags, mut sample) = (0, None);
                reader.ReadSample(SOUND, 0, None, Some(&mut flags), None, Some(&mut sample))?;
                if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 && form()? != (rate, channels) {
                    break;
                }
                if let Some(sample) = sample {
                    let buffer = sample.ConvertToContiguousBuffer()?;
                    let (mut data, mut length) = (std::ptr::null_mut(), 0);
                    buffer.Lock(&mut data, None, Some(&mut length))?;
                    let sound = std::slice::from_raw_parts(data.cast::<f32>(), length as usize / 4);
                    meter.hear(sound);
                    left -= (sound.len() / channels as usize) as f64;
                    let _ = buffer.Unlock();
                }
                if flags & (MF_SOURCE_READERF_ENDOFSTREAM.0 | MF_SOURCE_READERF_ERROR.0) as u32 != 0 {
                    break;
                }
            }
        }
        Ok(meter.level())
    }
}

/// Un filtro de segundo orden, con su memoria por canal.
struct Filter {
    b: [f64; 3],
    a: [f64; 2],
    kept: Vec<[f64; 2]>,
}

impl Filter {
    fn pass(&mut self, channel: usize, x: f64) -> f64 {
        let k = &mut self.kept[channel];
        let y = self.b[0] * x + k[0];
        *k = [self.b[1] * x - self.a[0] * y + k[1], self.b[2] * x - self.a[1] * y];
        y
    }
}

struct Meter {
    /// Lo que hace la cabeza con los agudos, y lo poco que se oyen los graves.
    filters: [Filter; 2],
    weights: Vec<f64>,
    /// Lo que cabe en una décima de segundo, y lo que se lleva de esta.
    tenth: usize,
    heard: usize,
    sum: f64,
    /// Las últimas décimas, sin saltos en medio.
    last: Vec<f64>,
    /// La energía de cada cuatro décimas seguidas.
    blocks: Vec<f64>,
}

impl Meter {
    fn new(rate: f64, channels: usize) -> Meter {
        let kept = || vec![[0.0; 2]; channels];
        let turn = |f: f64| (std::f64::consts::PI * f / rate).tan();
        let shelf = {
            let (k, q) = (turn(1681.974450955533), 0.7071752369554196);
            let high = 10f64.powf(3.999843853973347 / 20.0);
            let band = high.powf(0.4996667741545416);
            let whole = 1.0 + k / q + k * k;
            Filter { b: [(high + band * k / q + k * k) / whole, 2.0 * (k * k - high) / whole, (high - band * k / q + k * k) / whole], a: [2.0 * (k * k - 1.0) / whole, (1.0 - k / q + k * k) / whole], kept: kept() }
        };
        let low = {
            let (k, q) = (turn(38.13547087602444), 0.5003270373238773);
            let whole = 1.0 + k / q + k * k;
            Filter { b: [1.0, -2.0, 1.0], a: [2.0 * (k * k - 1.0) / whole, (1.0 - k / q + k * k) / whole], kept: kept() }
        };
        // En 5.1 el de graves no cuenta y los de atrás cuentan más.
        let weights = (0..channels).map(|c| match c { 3 if channels >= 6 => 0.0, 4.. if channels >= 6 => 1.41, _ => 1.0 }).collect();
        Meter { filters: [shelf, low], weights, tenth: (rate / 10.0).round() as usize, heard: 0, sum: 0.0, last: Vec::new(), blocks: Vec::new() }
    }

    /// Lo que viene ahora no va seguido de lo anterior.
    fn cut(&mut self) {
        self.filters.iter_mut().for_each(|f| f.kept.fill([0.0; 2]));
        (self.heard, self.sum) = (0, 0.0);
        self.last.clear();
    }

    fn hear(&mut self, sound: &[f32]) {
        for frame in sound.chunks_exact(self.weights.len()) {
            for (c, x) in frame.iter().enumerate() {
                let x = if x.is_finite() { *x as f64 } else { 0.0 };
                let y = self.filters[0].pass(c, x);
                let y = self.filters[1].pass(c, y);
                self.sum += y * y * self.weights[c];
            }
            self.heard += 1;
            if self.heard == self.tenth {
                self.last.push(self.sum / self.tenth as f64);
                (self.heard, self.sum) = (0, 0.0);
                if let [.., a, b, c, d] = self.last[..] {
                    self.blocks.push((a + b + c + d) / 4.0);
                }
            }
        }
    }

    /// En LUFS. Los silencios no cuentan, ni lo que queda muy por debajo del resto. De un sonido muy corto no se sabe.
    fn level(&self) -> Option<f64> {
        let loud = |energy: f64| -0.691 + 10.0 * energy.log10();
        let mean = |floor: f64| {
            let kept: Vec<f64> = self.blocks.iter().copied().filter(|b| loud(*b) > floor).collect();
            (!kept.is_empty()).then(|| loud(kept.iter().sum::<f64>() / kept.len() as f64))
        };
        mean(mean(-70.0)? - 10.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(rate: f64, high: f64, seconds: f64) -> Vec<f32> {
        (0..(rate * seconds) as usize).flat_map(|i| [((i as f64 * 997.0 / rate * std::f64::consts::TAU).sin() * high) as f32; 2]).collect()
    }

    #[test]
    fn hears_like_the_standard_says() {
        for rate in [44100.0, 48000.0, 96000.0] {
            // El tono de la norma: a -23 dB en los dos canales, -23 LUFS.
            let quiet = 10f64.powf(-23.0 / 20.0);
            let mut meter = Meter::new(rate, 2);
            meter.hear(&tone(rate, quiet, 5.0));
            assert!((meter.level().unwrap() + 23.0).abs() < 0.1, "{rate} {:?}", meter.level());
            // El silencio de después no la hace más baja.
            meter.hear(&vec![0.0; (rate * 20.0) as usize]);
            assert!((meter.level().unwrap() + 23.0).abs() < 0.2, "{rate} {:?}", meter.level());
        }
        assert_eq!(Meter::new(48000.0, 2).level(), None);
    }

    #[test]
    fn all_end_up_the_same() {
        let out = |level: f64, volume: f64| level + 20.0 * even(volume, Some(level)).log10();
        for volume in [0.1, 0.5] {
            assert!((out(-8.0, volume) - out(-20.0, volume)).abs() < 0.001);
        }
        assert!((even(1.0, Some(GOAL)), even(1.0, Some(-30.0)), even(0.0, None)) == (1.0, 1.0, 0.0));
    }

    /// `RASTRO_CANCIONES`: archivos separados por `|`. Dice lo que suena cada uno y lo que se tarda en saberlo.
    #[test]
    #[ignore]
    fn measures_real_songs() {
        crate::shell::start();
        for path in std::env::var("RASTRO_CANCIONES").unwrap().split('|') {
            let start = std::time::Instant::now();
            println!("{:?} {:?} {path}", unsafe { measure(path, &AtomicBool::new(false)) }, start.elapsed());
        }
    }
}
