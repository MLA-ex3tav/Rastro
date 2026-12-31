//! Los mandos de un vídeo o una canción: la línea del tiempo arriba y los botones debajo.

use super::*;
use crate::{loudness, settings};

/// Alto de los mandos.
pub const DECK: i32 = 78;
/// Alto de la franja de arriba, donde está la X.
pub const HEAD: i32 = 40;
const TIMER: usize = 1;
const RATES: [f32; 5] = [1.0, 1.25, 1.5, 2.0, 0.5];
const BACK: f64 = 10.0;
const FORWARD: f64 = 30.0;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Part {
    Picture,
    Line,
    Back,
    Play,
    Forward,
    Speaker,
    Level,
    Speed,
    Repeat,
    Large,
    Close,
    /// Solo con canciones: la anterior, la siguiente y todas igual de altas.
    Before,
    After,
    Even,
}
use Part::*;

/// Lo que se elige con los mandos.
pub struct Deck {
    playing: Cell<bool>,
    volume: Cell<f64>,
    muted: Cell<bool>,
    repeat: Cell<bool>,
    rate: Cell<usize>,
    hot: Cell<Option<Part>>,
    /// Lo que se está arrastrando: la línea o el volumen.
    held: Cell<Option<Part>>,
    /// El botón que está pulsado, para que se note.
    down: Cell<Option<Part>>,
    /// A dónde se ha pedido ir. Hasta llegar, manda sobre lo que diga el reproductor.
    target: Cell<Option<f64>>,
    /// Ir a un sitio tarda: no se pide otro hasta que contesta.
    going: Cell<bool>,
    /// El último sitio al que se le mandó otra vez: si no llega justo, no se insiste.
    last: Cell<Option<f64>>,
    /// Lo que se enseña es una canción.
    song: Cell<bool>,
    even: Cell<bool>,
    /// La que se está preparando empieza sola: viene de otra que ha acabado.
    goes: Cell<bool>,
    /// Lo mismo, pedido antes de saber cuál es: vale solo para la que se pida a continuación.
    armed: Cell<bool>,
    /// La puesta vino de otra: si no se puede oír, se pasa a la siguiente.
    follows: Cell<bool>,
    /// La puesta y la de después, para medirlas. Se deja a medias si ya no hacen falta.
    songs: RefCell<Vec<String>>,
    stop: RefCell<Arc<AtomicBool>>,
    glyphs: Cell<HFONT>,
    /// Para el de reproducir, que va sin fondo y más grande.
    large: Cell<HFONT>,
    /// Para la X.
    small: Cell<HFONT>,
}

impl Deck {
    pub fn new() -> Deck {
        Deck {
            playing: Cell::default(),
            volume: Cell::new(settings::volume()),
            muted: Cell::default(),
            repeat: Cell::default(),
            rate: Cell::default(),
            hot: Cell::default(),
            held: Cell::default(),
            down: Cell::default(),
            target: Cell::default(),
            going: Cell::default(),
            last: Cell::default(),
            song: Cell::default(),
            even: Cell::new(settings::even_songs()),
            goes: Cell::default(),
            armed: Cell::default(),
            follows: Cell::default(),
            songs: RefCell::default(),
            stop: RefCell::default(),
            glyphs: Cell::new(null_mut()),
            large: Cell::new(null_mut()),
            small: Cell::new(null_mut()),
        }
    }
}

/// Dónde va cada mando. Con poco ancho faltan los menos necesarios.
fn places(area: &RECT, song: bool, px: impl Fn(i32) -> i32) -> Vec<(Part, RECT)> {
    let top = area.bottom - px(DECK);
    let times = px(58);
    let line = RECT { left: times, top: top + px(6), right: (area.right - times).max(times + px(20)), bottom: top + px(30) };
    let row = top + px(34);
    let square = |left: i32, side: i32| RECT { left, top: row + px(18) - side / 2, right: left + side, bottom: row + px(18) - side / 2 + side };
    let (middle, small, big) = (area.right / 2, px(32), px(36));
    let play = square(middle - big / 2, big);
    let speaker = square(px(10), small);
    // Arriba a la derecha, fuera de la imagen: el vídeo la taparía.
    let close = RECT { left: area.right - px(6) - small, top: px(4), right: area.right - px(6), bottom: px(4) + small };
    let mut out = vec![(Line, line), (Play, play), (Speaker, speaker), (Close, close)];
    let (back, forward) = (square(play.left - px(8) - small, small), square(play.right + px(8), small));
    let (mut left, mut right) = (play.left, play.right);
    if back.left > speaker.right + px(4) {
        out.extend(if song { [(Before, back), (After, forward)] } else { [(Back, back), (Forward, forward)] });
        (left, right) = (back.left, forward.right);
    }
    if song && area.right >= px(560) {
        let (back, forward) = (square(left - px(8) - small, small), square(right + px(8), small));
        out.extend([(Back, back), (Forward, forward)]);
        (left, right) = (back.left, forward.right);
    }
    let level = RECT { left: speaker.right + px(6), right: (speaker.right + px(6) + px(90)).min(left - px(14)), ..speaker };
    if level.right - level.left >= px(36) {
        out.push((Level, level));
    }
    let mut edge = area.right - px(10);
    for (part, width) in [(Large, small), (Repeat, small), (Even, small), (Speed, px(44))] {
        if part == Even && !song {
            continue;
        }
        if edge - width < right + px(6) {
            break;
        }
        out.push((part, RECT { right: edge, ..square(edge - width, small) }));
        edge -= width + px(2);
    }
    out
}

fn inside(area: &RECT, x: i32, y: i32, spare: i32) -> bool {
    x >= area.left - spare && x < area.right + spare && y >= area.top && y < area.bottom
}

/// Qué parte de una línea queda a la izquierda de `x`.
fn share(line: &RECT, x: i32) -> f64 {
    ((x - line.left) as f64 / (line.right - line.left).max(1) as f64).clamp(0.0, 1.0)
}

/// 1×, 1,25×…
fn speed(rate: f32) -> String {
    format!("{rate}×").replace('.', crate::lang::decimal())
}

impl View {
    pub fn is_media(&self) -> bool {
        matches!(&*self.content.borrow(), Content::Media(..))
    }

    fn with_player<R>(&self, act: impl FnOnce(&Player) -> R) -> Option<R> {
        if let Content::Media(_, Some(player)) = &*self.content.borrow() { Some(act(player)) } else { None }
    }

    /// Otro archivo: a velocidad normal y sin nada a medias. El volumen y repetir se quedan.
    pub fn deck_reset(&self) {
        self.deck.playing.set(false);
        self.deck.rate.set(0);
        self.deck.target.set(None);
        self.deck.held.set(None);
        self.deck.down.set(None);
    }

    pub fn deck_will_go(&self) {
        self.deck.armed.set(true);
    }

    pub fn deck_goes(&self) -> bool {
        self.deck.goes.get()
    }

    /// Lo que se preparaba ya no hace falta.
    pub fn deck_forget(&self) {
        self.deck.stop.borrow().store(true, Ordering::SeqCst);
        self.deck.songs.borrow_mut().clear();
        self.deck.goes.set(false);
    }

    pub fn deck_songs(&self, row: &Row, next: Option<&Row>) {
        let song = |row: &&Row| media::is_song(&row.extension());
        self.deck.goes.set(self.deck.armed.take());
        if song(&row) {
            *self.deck.songs.borrow_mut() = [Some(row), next.filter(song)].into_iter().flatten().map(Row::path).collect();
        }
    }

    /// Ya está a la vista: se mide mientras se decide pulsar, y si venía de otra empieza.
    pub fn deck_opened(&self) {
        self.deck.song.set(!self.deck.songs.borrow().is_empty());
        self.deck.follows.set(self.deck.goes.replace(false) && self.deck.song.get());
        self.deck_measure();
        if self.deck.follows.get() {
            self.start(false);
        }
    }

    fn deck_measure(&self) {
        let songs = self.deck.songs.borrow().clone();
        if songs.is_empty() || !self.deck.even.get() {
            return;
        }
        let stop: Arc<AtomicBool> = Arc::default();
        self.deck.stop.replace(stop.clone()).store(true, Ordering::SeqCst);
        let (send, window, turn, wait) = (self.again.clone(), self.window as isize, self.turn.get(), !self.deck.follows.get());
        thread::spawn(move || {
            shell::start();
            // Pasando deprisa por la lista no se lee ninguna.
            if wait {
                thread::sleep(Duration::from_millis(150));
            }
            for (at, song) in songs.iter().enumerate() {
                if stop.load(Ordering::SeqCst) {
                    return;
                }
                loudness::of(song, &stop);
                if at == 0 && send.send(Command::Measured(turn)).is_ok() {
                    unsafe { PostMessageW(window as HWND, WM_COMMANDS, 0, 0) };
                }
            }
        });
    }

    pub fn deck_measured(&self) {
        self.tune_volume();
    }

    /// Dice si se pasa a la siguiente en vez de quedarse en esta, que no se puede oír.
    pub fn deck_skips(&self) -> bool {
        let skips = self.deck.follows.replace(false);
        if skips {
            self.deck.playing.set(false);
            self.ask(ask::NEXT_SONG);
        }
        skips
    }

    fn ask(&self, what: usize) {
        unsafe { PostMessageW(self.parent, WM_VIEW, what, 0) };
    }

    /// El volumen elegido, contando lo que suena esta canción.
    fn volume_now(&self) -> f64 {
        let (deck, chosen) = (&self.deck, self.deck.volume.get());
        if deck.song.get() && deck.even.get() { loudness::even(chosen, loudness::known(&self.path.borrow())) } else { chosen }
    }

    fn places(&self) -> Vec<(Part, RECT)> {
        places(&self.area(), self.deck.song.get(), |units| self.px(units))
    }

    pub fn deck_look(&self) {
        let glyphs = style::font(self.window, self.px(16), &["Segoe Fluent Icons", "Segoe MDL2 Assets"]);
        let face = unsafe {
            let mut got = [0u16; 64];
            let dc = GetDC(self.window);
            let old = SelectObject(dc, glyphs);
            GetTextFaceW(dc, 64, got.as_mut_ptr());
            SelectObject(dc, old);
            ReleaseDC(self.window, dc);
            style::text_of(&got)
        };
        unsafe { DeleteObject(self.deck.glyphs.replace(glyphs)) };
        for (font, height) in [(&self.deck.large, 26), (&self.deck.small, 11)] {
            let new = style::font(self.window, self.px(height), &[face.as_str()]);
            unsafe { DeleteObject(font.replace(new)) };
        }
    }

    fn part_at(&self, x: i32, y: i32) -> Part {
        let spare = self.px(8);
        let is = |(part, area): &(Part, RECT)| inside(area, x, y, if matches!(part, Line | Level) { spare } else { 0 });
        self.places().into_iter().find(is).map_or(Picture, |p| p.0)
    }

    /// Repinta solo los mandos: la imagen de encima no cambia.
    fn repaint_deck(&self) {
        self.repaint_from(self.area().bottom - self.px(DECK));
    }

    /// Lo que cambia al pasar por un mando o pulsarlo. La X va aparte: está en la otra punta.
    fn repaint_parts(&self, parts: [Option<Part>; 2]) {
        self.repaint_deck();
        if parts.contains(&Some(Close)) {
            let area = RECT { bottom: self.px(HEAD), ..self.area() };
            unsafe {
                InvalidateRect(self.window, &area, 0);
                UpdateWindow(self.window);
            }
        }
    }

    /// Por dónde va y cuánto dura, contando a dónde se ha pedido ir.
    fn times(&self) -> (f64, f64) {
        let (at, whole) = self.with_player(Player::times).unwrap_or_default();
        (self.deck.target.get().unwrap_or(at), whole)
    }

    pub fn play(&self) {
        if let Some(was_playing) = self.with_player(|p| {
            let now = p.playing();
            p.toggle();
            now
        }) {
            // El reproductor tarda un poco en pausar o seguir: se cambia el icono al instante.
            self.deck.playing.set(!was_playing);
            return self.repaint_deck();
        }
        if !self.is_media() {
            return;
        }
        self.start(false);
    }

    /// `again`: con el reproductor antiguo, porque el moderno no ha podido con este archivo.
    pub fn start(&self, again: bool) {
        // Lo que suelta el vídeo al pulsar por primera vez no debe tener nada prestado.
        let path = self.path.borrow().clone();
        match Player::start(&path, self.window as isize, self.host as isize, self.theme.get().content, again) {
            Ok(player) => {
                if let Content::Media(_, place) = &mut *self.content.borrow_mut() {
                    *place = Some(player);
                }
                self.deck.playing.set(true);
                self.deck.target.set(None);
                self.deck.going.set(false);
                self.tune();
                self.holds.store(true, Ordering::SeqCst);
                self.plays.store(true, Ordering::SeqCst);
                unsafe { SetTimer(self.window, TIMER, 100, None) };
                self.layout();
            }
            Err(_) => self.cannot_play(),
        }
    }

    /// Le pone al reproductor el volumen y la velocidad elegidos.
    fn tune(&self) {
        let deck = &self.deck;
        self.with_player(|p| p.tune(self.volume_now(), deck.muted.get(), RATES[deck.rate.get()]));
    }

    /// Cambia solo volumen y silencio sin interrumpir la reproducción ni tocar la velocidad.
    fn tune_volume(&self) {
        let deck = &self.deck;
        self.with_player(|p| p.set_volume(self.volume_now(), deck.muted.get()));
    }

    fn go(&self, to: f64) {
        let (_, whole) = self.times();
        if whole <= 0.0 {
            return;
        }
        self.deck.target.set(Some(to.clamp(0.0, whole)));
        if !self.deck.going.get() {
            self.send_there();
        }
        self.repaint_deck();
    }

    fn send_there(&self) {
        if let Some(to) = self.deck.target.get() {
            self.deck.going.set(self.with_player(|p| p.go(to)) == Some(true));
        }
    }

    fn set_volume(&self, to: f64) {
        self.deck.volume.set(to.clamp(0.0, 1.0));
        self.deck.muted.set(false);
        self.tune_volume();
        self.repaint_deck();
    }

    /// Un paso con la rueda o las flechas. De cinco en cinco.
    pub fn louder(&self, steps: f64) {
        let from = if self.deck.muted.get() { 0.0 } else { self.deck.volume.get() };
        self.set_volume(((from * 20.0 + steps).round() / 20.0).clamp(0.0, 1.0));
        settings::keep_volume(self.deck.volume.get());
    }

    fn act(&self, part: Part) {
        let deck = &self.deck;
        match part {
            Picture | Play => return self.play(),
            Back => return self.go(self.times().0 - BACK),
            Forward => return self.go(self.times().0 + FORWARD),
            Speaker if deck.volume.get() == 0.0 => return self.set_volume(0.5),
            Speaker => {
                deck.muted.set(!deck.muted.get());
                self.tune_volume();
                return self.repaint_deck();
            }
            Speed => {
                for step in 1..=RATES.len() {
                    let next = (deck.rate.get() + step) % RATES.len();
                    let ok = self.with_player(|p| p.set_rate(RATES[next])).unwrap_or(true);
                    if ok || next == 0 {
                        deck.rate.set(next);
                        break;
                    }
                }
                return self.repaint_deck();
            }
            Repeat => {
                deck.repeat.set(!deck.repeat.get());
                return self.repaint_deck();
            }
            Before if self.times().0 > 3.0 => return self.go(0.0),
            Before => return self.ask(ask::LAST_SONG),
            After => return self.ask(ask::NEXT_SONG),
            Even => {
                deck.even.set(!deck.even.get());
                settings::keep_even_songs(deck.even.get());
                self.deck_measure();
                self.tune_volume();
                return self.repaint_deck();
            }
            Large => return self.ask(ask::LARGE),
            Close => {
                self.deck.hot.set(None);
                self.deck.down.set(None);
                return self.ask(ask::CLOSE);
            }
            Line | Level => return,
        }
    }

    pub fn deck_press(&self, x: i32, y: i32) {
        // Desde aquí las teclas son del reproductor; Escape las devuelve a la lista.
        unsafe { SetFocus(self.window) };
        let part = self.part_at(x, y);
        if matches!(part, Line | Level) {
            self.deck.held.set(Some(part));
            unsafe { SetCapture(self.window) };
            return self.deck_drag(x);
        }
        if part != Picture {
            self.deck.down.set(Some(part));
            self.repaint_parts([Some(part), None]);
        }
        self.act(part);
    }

    /// Dos clics sobre la imagen la agrandan; sobre un mando son dos pulsaciones.
    pub fn deck_twice(&self, x: i32, y: i32) {
        let part = self.part_at(x, y);
        if part == Picture {
            // El primero la ha puesto en marcha o la ha parado: se queda como estaba.
            self.play();
            self.act(Large);
        } else {
            self.deck_press(x, y);
        }
    }

    fn deck_drag(&self, x: i32) {
        let Some(part) = self.deck.held.get() else { return };
        let Some((_, line)) = self.places().into_iter().find(|p| p.0 == part) else { return };
        match part {
            Line => self.go(share(&line, x) * self.times().1),
            _ => self.set_volume(share(&line, x)),
        }
    }

    pub fn deck_move(&self, x: i32, y: i32) {
        if self.deck.held.get().is_some() {
            return self.deck_drag(x);
        }
        let part = Some(self.part_at(x, y)).filter(|p| *p != Picture);
        let before = self.deck.hot.replace(part);
        if before != part {
            self.repaint_parts([before, part]);
            let mut track = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: self.window, dwHoverTime: 0 };
            unsafe { TrackMouseEvent(&mut track) };
        }
    }

    pub fn deck_up(&self) {
        let down = self.deck.down.take();
        if down.is_some() {
            self.repaint_parts([down, None]);
        }
    }

    pub fn deck_leave(&self) {
        self.deck_up();
        let hot = self.deck.hot.take();
        if hot.is_some() {
            self.repaint_parts([hot, None]);
        }
    }

    /// Se suelta lo que se arrastraba.
    pub fn deck_release(&self) {
        match self.deck.held.take() {
            Some(Level) => settings::keep_volume(self.deck.volume.get()),
            Some(Line) if !self.deck.going.get() => self.deck.target.set(None),
            _ => return,
        }
        self.repaint_deck();
    }

    pub fn deck_key(&self, key: u16) -> bool {
        const M: u16 = b'M' as u16;
        const F: u16 = b'F' as u16;
        const N: u16 = b'N' as u16;
        const P: u16 = b'P' as u16;
        if !self.is_media() {
            return false;
        }
        match key {
            VK_SPACE => self.play(),
            VK_LEFT => self.go(self.times().0 - 5.0),
            VK_RIGHT => self.go(self.times().0 + 5.0),
            VK_HOME => self.go(0.0),
            VK_UP => self.louder(1.0),
            VK_DOWN => self.louder(-1.0),
            M => self.act(Speaker),
            N if self.deck.song.get() => self.act(After),
            P if self.deck.song.get() => self.act(Before),
            F | VK_RETURN => self.act(Large),
            _ => return false,
        }
        true
    }

    /// El reproductor cuenta que algo ha pasado.
    pub fn deck_news(&self, news: News) {
        match news {
            News::Failed => return self.played_badly(),
            News::Refused => {
                self.deck.rate.set(0);
                self.with_player(|p| p.set_rate(1.0));
            }
            // El sonido no existe hasta que el archivo está abierto.
            News::Ready => self.tune(),
            News::Arrived => {
                let asked = self.deck.target.get();
                let here = self.with_player(Player::times).unwrap_or_default().0;
                self.deck.going.set(false);
                // Mientras viajaba se pudo pedir otro sitio.
                if asked.is_some_and(|to| (to - here).abs() > 1.0) && self.deck.last.replace(asked) != asked {
                    self.send_there();
                } else if self.deck.held.get() != Some(Line) {
                    self.deck.target.set(None);
                }
            }
            News::Ended if self.deck.repeat.get() => {
                self.deck.playing.set(true);
                self.with_player(Player::again);
            }
            News::Ended => {
                self.deck.playing.set(false);
                if self.deck.song.get() {
                    self.ask(ask::NEXT_SONG);
                }
            }
            News::Other => {
                if let Some(now) = self.with_player(Player::playing) {
                    self.deck.playing.set(now);
                }
            }
        }
        self.repaint_deck();
    }

    pub fn deck_tick(&self) {
        if self.with_player(Player::playing) == Some(true) {
            self.deck.playing.set(true);
            self.repaint_deck();
        }
    }

    /// Lo que hace el mando bajo el ratón: sale en el pie, donde los datos del archivo.
    pub fn deck_hint(&self) -> Option<String> {
        let deck = &self.deck;
        Some(match deck.held.get().or(deck.hot.get()).filter(|_| self.is_media())? {
            Picture | Line => return None,
            Play if deck.playing.get() => t!("Pausar (Espacio)", "Pause (Space)").into(),
            Play => t!("Reproducir (Espacio)", "Play (Space)").into(),
            Back => t!("10 segundos atrás", "Back 10 seconds").into(),
            Forward => t!("30 segundos adelante", "Forward 30 seconds").into(),
            Speaker if deck.muted.get() || deck.volume.get() == 0.0 => t!("Quitar el silencio (M)", "Unmute (M)").into(),
            Speaker => t!("Silenciar (M)", "Mute (M)").into(),
            Level => tf!("Volumen: {percent} %", "Volume: {percent}%", percent = (deck.volume.get() * 100.0).round()),
            Speed => t!("Velocidad", "Speed").into(),
            Repeat if deck.repeat.get() => t!("No repetir", "Don't repeat").into(),
            Repeat => t!("Repetir", "Repeat").into(),
            Before => t!("Canción anterior (P)", "Previous song (P)").into(),
            After => t!("Canción siguiente (N)", "Next song (N)").into(),
            Even if deck.even.get() => t!("Todas las canciones suenan igual de altas. Pulsa para quitarlo", "All songs play equally loud. Click to turn it off").into(),
            Even => t!("Que todas las canciones suenen igual de altas", "Make all songs play equally loud").into(),
            Large => t!("Ver en grande o en el panel (F)", "Large view or panel (F)").into(),
            Close => t!("Cerrar el reproductor", "Close the player").into(),
        })
    }

    pub fn paint_deck(&self, dc: HDC) {
        let (t, deck) = (self.theme.get(), &self.deck);
        let (at, whole) = self.times();
        let playing = deck.playing.get();
        let silent = deck.muted.get() || deck.volume.get() == 0.0;
        // Una línea con su parte llena y su punto.
        let slide = |line: &RECT, part: f64, on: bool, thick: bool| {
            let (middle, half) = ((line.top + line.bottom) / 2, self.px(2) + thick as i32);
            let track = RECT { top: middle - half, bottom: middle + half, ..*line };
            round(dc, &track, half, t.line, t.line);
            if on {
                let to = line.left + ((line.right - line.left) as f64 * part.clamp(0.0, 1.0)) as i32;
                if to > line.left + half {
                    round(dc, &RECT { right: to, ..track }, half, t.accent, t.accent);
                }
                let dot = if thick { self.px(7) } else { self.px(5) };
                round(dc, &RECT { left: to - dot, right: to + dot, top: middle - dot, bottom: middle + dot }, dot, t.accent, t.accent);
            }
        };
        for (part, area) in self.places() {
            let hot = deck.held.get().or(deck.hot.get()) == Some(part);
            let down = deck.down.get() == Some(part);
            let glyph = match part {
                Line => {
                    slide(&area, if whole > 0.0 { at / whole } else { 0.0 }, whole > 0.0, hot);
                    if whole > 0.0 {
                        draw(dc, self.font.get(), t.quiet, &clock(at), RECT { left: self.px(6), right: area.left - self.px(10), ..area }, DT_RIGHT);
                        draw(dc, self.font.get(), t.quiet, &clock(whole), RECT { left: area.right + self.px(10), right: area.right + self.px(56), ..area }, DT_LEFT);
                    }
                    continue;
                }
                Level => {
                    slide(&area, if silent { 0.0 } else { deck.volume.get() }, true, hot);
                    continue;
                }
                Play => {
                    let color = if down { t.quiet } else if hot { t.accent } else { t.text };
                    draw(dc, deck.large.get(), color, if playing { "\u{F8AE}" } else { "\u{F5B0}" }, area, DT_CENTER);
                    continue;
                }
                Back => "\u{ED3C}",
                Forward => "\u{ED3D}",
                Speaker if silent => "\u{E74F}",
                Speaker if deck.volume.get() < 0.34 => "\u{E993}",
                Speaker if deck.volume.get() < 0.67 => "\u{E994}",
                Speaker => "\u{E995}",
                Repeat => "\u{E8EE}",
                Large => "\u{E740}",
                Before => "\u{E892}",
                After => "\u{E893}",
                Even => "\u{E9E9}",
                Close => "\u{E8BB}",
                Speed | Picture => "",
            };
            if hot {
                round(dc, &area, self.px(4), t.hot, t.hot);
            }
            let color = match part {
                Back | Forward if whole <= 0.0 => t.disabled,
                Repeat if deck.repeat.get() => t.accent,
                Even if deck.even.get() => t.accent,
                Speed if deck.rate.get() != 0 => t.accent,
                _ if down => t.quiet,
                _ => t.text,
            };
            if part == Speed {
                draw(dc, self.font.get(), color, &speed(RATES[deck.rate.get()]), area, DT_CENTER);
            } else {
                draw(dc, if part == Close { deck.small.get() } else { deck.glyphs.get() }, color, glyph, area, DT_CENTER);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn controls_fit_at_any_width() {
        for (scale, song) in [(1, false), (2, false), (1, true), (2, true)] {
            for width in 60..1400 {
                let area = RECT { left: 0, top: 0, right: width * scale, bottom: 500 * scale };
                let all = places(&area, song, |units| units * scale);
                assert!(all.iter().any(|p| p.0 == Play));
                for (i, (part, a)) in all.iter().enumerate() {
                    assert!(a.right > a.left && a.bottom <= area.bottom, "{part:?} {width}");
                    if width >= 130 {
                        assert!(a.left >= 0 && a.right <= area.right, "{part:?} {width}");
                        let over = all[i + 1..].iter().find(|(_, b)| a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom);
                        assert!(over.is_none(), "{part:?} {over:?} {width}", over = over.map(|o| o.0));
                    }
                }
            }
        }
        let wide = places(&RECT { left: 0, top: 0, right: 420, bottom: 500 }, false, |units| units);
        assert_eq!(wide.len(), 10);
        let songs = places(&RECT { left: 0, top: 0, right: 420, bottom: 500 }, true, |units| units);
        assert!([Before, After, Even, Repeat].iter().all(|p| songs.iter().any(|s| s.0 == *p)));
    }

    #[test]
    fn reads_a_line() {
        let line = RECT { left: 100, top: 0, right: 300, bottom: 10 };
        assert_eq!((share(&line, 0), share(&line, 200), share(&line, 999)), (0.0, 0.5, 1.0));
        assert_eq!((speed(1.0), speed(1.25)), ("1×".into(), "1,25×".into()));
    }
}
