//! El recuadro azul: elegir varios arrastrando desde un hueco. El de Windows no empieza sobre una fila, y con la
//! lista llena no hay otra cosa.

use super::*;

/// Al salirse por arriba o por abajo, la lista corre sola.
pub const TIMER_ROLL: usize = 0x5A5A;

/// Lo que había al pulsar, por si se convierte en un recuadro.
pub struct Press {
    at: POINT,
    /// Sobre una fila que no estaba elegida, pero no sobre su icono ni su nombre.
    blank: bool,
    base: HashSet<usize>,
    toggles: bool,
    /// La fila se mueve: empieza el recuadro.
    moved: bool,
}

pub struct Sweep {
    pane: usize,
    /// Donde empezó, contando desde la primera fila: no se mueve al correr la lista.
    from: POINT,
    now: POINT,
    /// Lo elegido de antes, con Control o Mayús.
    base: HashSet<usize>,
    /// Con Control, lo que ya estaba elegido se quita.
    toggles: bool,
    covered: HashSet<usize>,
    /// Hasta moverse un poco es solo un clic.
    drawn: bool,
}

/// El rectángulo entre dos puntos.
fn between(a: POINT, b: POINT) -> RECT {
    RECT { left: a.x.min(b.x), top: a.y.min(b.y), right: a.x.max(b.x), bottom: a.y.max(b.y) }
}

/// Lo elegido de antes más lo cubierto; con Control, lo cubierto cambia.
fn wanted(row: usize, base: &HashSet<usize>, covered: bool, toggles: bool) -> bool {
    let before = base.contains(&row);
    if toggles { before != covered } else { before || covered }
}

/// La primera fila que cumple `past`. A partir de ella, todas lo hacen.
fn first(count: usize, past: impl Fn(usize) -> bool) -> usize {
    let (mut low, mut high) = (0, count);
    while low < high {
        let middle = (low + high) / 2;
        if past(middle) { high = middle } else { low = middle + 1 }
    }
    low
}

impl Ui {
    /// Donde está dibujada una fila o una miniatura.
    fn row_area(&self, row: usize) -> RECT {
        let thumbs = self.view.get() == View::Thumbs;
        let mut area = RECT { left: if thumbs { LVIR_ICON } else { LVIR_BOUNDS } as i32, ..unsafe { zeroed() } };
        unsafe { SendMessageW(self.list, LVM_GETITEMRECT, row, &mut area as *mut _ as isize) };
        if thumbs {
            let middle = (area.left + area.right) / 2;
            area = RECT { left: middle - self.px(THUMB / 2 + 12), top: area.top, right: middle + self.px(THUMB / 2 + 12), bottom: area.top + self.px(THUMB + 42) };
        }
        area
    }

    fn origin(&self) -> POINT {
        if self.rows.borrow().is_empty() {
            return POINT { x: 0, y: 0 };
        }
        let area = self.row_area(0);
        POINT { x: area.left, y: area.top }
    }

    /// A la derecha del nombre, o en otra columna.
    fn beside_name(&self, row: usize, x: i32) -> bool {
        if self.view.get() != View::List {
            return false;
        }
        let Some(name) = self.rows.borrow().get(row).map(|r| wide(r.shown())) else { return true };
        let mut label = RECT { left: LVIR_LABEL as i32, ..unsafe { zeroed() } };
        unsafe {
            SendMessageW(self.list, LVM_GETITEMRECT, row, &mut label as *mut _ as isize);
            let width = SendMessageW(self.list, LVM_GETSTRINGWIDTHW, 0, name.as_ptr() as isize) as i32;
            x > (label.left + width + self.px(12)).min(label.right)
        }
    }

    /// Se ha pulsado. Devuelve si la lista no tiene que enterarse.
    pub fn sweep_press(&self, at: POINT) -> bool {
        self.sweep_end();
        let mut hit = LVHITTESTINFO { pt: at, ..unsafe { zeroed() } };
        let row = usize::try_from(unsafe { SendMessageW(self.list, LVM_HITTEST, 0, &mut hit as *mut _ as isize) }).ok();
        let toggles = pressed(VK_CONTROL);
        let keeps = toggles || pressed(VK_SHIFT);
        let base = if keeps { self.selected().into_iter().collect() } else { HashSet::new() };
        if let Some(row) = row {
            let chosen = unsafe { SendMessageW(self.list, LVM_GETITEMSTATE, row, LVIS_SELECTED as isize) } != 0;
            *self.press.borrow_mut() = Some(Press { at, blank: !chosen && self.beside_name(row, at.x), base, toggles, moved: false });
            return false;
        }
        unsafe { SetFocus(self.list) };
        if !keeps {
            self.set_state(usize::MAX, 0, LVIS_SELECTED);
        }
        self.sweep_start(at, base, toggles, false);
        true
    }

    /// La lista dice que se arrastra una fila. Devuelve si en realidad es un recuadro.
    pub fn sweep_takes_drag(&self) -> bool {
        self.press.borrow_mut().as_mut().is_some_and(|p| {
            p.moved = p.blank;
            p.blank
        })
    }

    /// La lista ya ha terminado con la pulsación.
    pub fn sweep_pressed(&self) {
        let Some(press) = self.press.take().filter(|p| p.moved) else { return };
        self.set_state(usize::MAX, 0, LVIS_SELECTED);
        press.base.iter().for_each(|row| self.set_state(*row, LVIS_SELECTED, LVIS_SELECTED));
        self.sweep_start(press.at, press.base, press.toggles, true);
    }

    fn sweep_start(&self, at: POINT, base: HashSet<usize>, toggles: bool, drawn: bool) {
        let origin = self.origin();
        let from = POINT { x: at.x - origin.x, y: at.y - origin.y };
        *self.sweep.borrow_mut() = Some(Sweep { pane: self.at.get(), from, now: at, base, toggles, covered: HashSet::new(), drawn });
        unsafe { SetCapture(self.list) };
        if drawn {
            let mut now = at;
            unsafe {
                GetCursorPos(&mut now);
                ScreenToClient(self.list, &mut now);
            }
            self.sweep_to(now);
        }
    }

    pub fn sweeping(&self) -> bool {
        self.sweep.borrow().is_some()
    }

    /// El recuadro de esta lista, en sus coordenadas.
    fn sweep_area(&self) -> Option<RECT> {
        let sweep = self.sweep.borrow();
        let sweep = sweep.as_ref().filter(|s| s.drawn && s.pane == self.at.get())?;
        let origin = self.origin();
        Some(between(POINT { x: sweep.from.x + origin.x, y: sweep.from.y + origin.y }, sweep.now))
    }

    /// Las filas que toca.
    fn covered(&self, area: &RECT) -> HashSet<usize> {
        let count = self.rows.borrow().len();
        let start = first(count, |i| self.row_area(i).bottom > area.top);
        let end = first(count, |i| self.row_area(i).top >= area.bottom.max(area.top + 1));
        if start >= end {
            return HashSet::new();
        }
        let touches = |r: RECT| r.left < area.right && r.right > area.left;
        if self.view.get() == View::List {
            return if touches(self.row_area(start)) { (start..end).collect() } else { HashSet::new() };
        }
        // Todas las filas de miniaturas tienen las mismas columnas.
        let top = self.row_area(0).top;
        let columns: Vec<bool> = (0..count).map(|i| self.row_area(i)).take_while(|r| r.top == top).map(touches).collect();
        (start..end).filter(|i| columns[i % columns.len()]).collect()
    }

    pub fn sweep_to(&self, now: POINT) {
        let old = self.sweep_area();
        {
            let origin = self.origin();
            let mut sweep = self.sweep.borrow_mut();
            let Some(sweep) = sweep.as_mut() else { return };
            sweep.now = now;
            let (x, y) = (now.x - origin.x - sweep.from.x, now.y - origin.y - sweep.from.y);
            sweep.drawn |= x.abs() > self.px(4) || y.abs() > self.px(4);
        }
        let Some(area) = self.sweep_area() else { return };
        let covered = self.covered(&area);
        let changes: Vec<(usize, bool)> = {
            let mut sweep = self.sweep.borrow_mut();
            let sweep = sweep.as_mut().unwrap();
            let changed = sweep.covered.symmetric_difference(&covered).map(|row| (*row, wanted(*row, &sweep.base, covered.contains(row), sweep.toggles))).collect();
            sweep.covered = covered;
            changed
        };
        for (row, on) in changes {
            self.set_state(row, if on { LVIS_SELECTED } else { 0 }, LVIS_SELECTED);
        }
        let mut seen: RECT = unsafe { zeroed() };
        unsafe {
            GetClientRect(self.list, &mut seen);
            for area in old.into_iter().chain([area]) {
                InvalidateRect(self.list, &RECT { left: area.left - 1, top: area.top - 1, right: area.right + 1, bottom: area.bottom + 1 }, 0);
            }
            if now.y < self.head() || now.y >= seen.bottom {
                SetTimer(self.list, TIMER_ROLL, 30, None);
            } else {
                KillTimer(self.list, TIMER_ROLL);
            }
        }
    }

    /// Alto de los títulos de las columnas, si se ven.
    fn head(&self) -> i32 {
        let mut head: RECT = unsafe { zeroed() };
        if self.view.get() == View::List {
            unsafe { GetClientRect(self.header, &mut head) };
        }
        head.bottom
    }

    /// Corre la lista, más deprisa cuanto más lejos esté el ratón.
    pub fn sweep_roll(&self) {
        let Some(now) = self.sweep.borrow().as_ref().map(|s| s.now) else { return };
        let mut seen: RECT = unsafe { zeroed() };
        unsafe { GetClientRect(self.list, &mut seen) };
        let past = if now.y >= seen.bottom { now.y - seen.bottom + 1 } else { (now.y - self.head()).min(0) };
        let row = if self.view.get() != View::List || self.rows.borrow().is_empty() { self.px(12) } else { let r = self.row_area(0); r.bottom - r.top };
        let steps = 1 + past.abs() / self.px(30).max(1);
        if past != 0 {
            let before = self.origin().y;
            unsafe { SendMessageW(self.list, LVM_SCROLL, 0, (past.signum() * row * steps.min(12)) as isize) };
            if self.origin().y != before {
                unsafe { InvalidateRect(self.list, null(), 0) };
            }
        }
        self.sweep_to(now);
    }

    /// Se suelta: lo elegido se queda.
    pub fn sweep_end(&self) {
        let Some(sweep) = self.sweep.take() else { return };
        let list = self.pane(sweep.pane).list;
        unsafe {
            KillTimer(list, TIMER_ROLL);
            if GetCapture() == list {
                ReleaseCapture();
            }
            InvalidateRect(list, null(), 0);
            // La vista previa ha esperado hasta saber qué se elegía.
            if !self.count_pending.replace(true) {
                PostMessageW(self.window, WM_COUNT, 0, 0);
            }
        }
    }

    /// Escape: como estaba antes.
    pub fn sweep_cancel(&self) -> bool {
        let Some((pane, base)) = self.sweep.borrow().as_ref().map(|s| (s.pane, s.base.clone())) else { return false };
        self.sweep_end();
        self.within(pane, || {
            self.set_state(usize::MAX, 0, LVIS_SELECTED);
            base.iter().for_each(|row| self.set_state(*row, LVIS_SELECTED, LVIS_SELECTED));
        });
        true
    }

    pub fn draw_sweep(&self, dc: HDC) {
        if let Some(mut area) = self.sweep_area() {
            area.top = area.top.max(self.head());
            if area.top < area.bottom {
                style::veil(dc, &area, style::rgb(0x0078D7));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn covers_and_toggles() {
        let area = between(POINT { x: 9, y: 2 }, POINT { x: 3, y: 7 });
        assert_eq!((area.left, area.top, area.right, area.bottom), (3, 2, 9, 7));
        assert_eq!((first(10, |i| i >= 4), first(10, |_| false), first(10, |_| true), first(0, |_| true)), (4, 10, 0, 0));
        let base = HashSet::from([1, 2]);
        assert!(wanted(1, &base, true, false) && wanted(3, &base, true, false) && !wanted(3, &base, false, false));
        assert!(!wanted(1, &base, true, true) && wanted(3, &base, true, true) && wanted(2, &base, false, true));
    }
}
