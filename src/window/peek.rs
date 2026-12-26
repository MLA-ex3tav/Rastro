//! El panel de vista previa sale solo al elegir algo que se puede ver dentro de Rastro.

use super::*;
use crate::{preview, settings};

pub const TIMER_PEEK: usize = 8;

impl Ui {
    /// El panel está porque se pidió o porque ha salido solo.
    pub fn panel_open(&self) -> bool {
        self.panel.get() || self.auto.borrow().is_some()
    }

    /// El botón y Alt+P. Si se cierra, en esta carpeta no vuelve a salir solo.
    pub fn toggle_panel(&self) {
        let open = self.panel_open();
        self.auto.take();
        self.panel.set(!open);
        *self.dismissed.borrow_mut() = open.then(|| self.now());
        self.layout();
        self.view_chosen();
        self.drop_view();
    }

    fn worth_seeing(&self) -> bool {
        // La carpeta de la que se acaba de salir queda elegida sola: subir no abre el panel.
        let chosen = |r: &Row| if r.dir { !r.folder.is_empty() && self.arrived.borrow().as_ref() != Some(&r.path()) } else { preview::viewable(&r.extension()) };
        matches!(self.selected().as_slice(), [one] if self.rows.borrow().get(*one).is_some_and(chosen))
    }

    fn may_peek(&self) -> bool {
        !self.panel.get() && !self.large.get() && self.dismissed.borrow().as_ref() != Some(&self.now()) && self.worth_seeing() && settings::auto_panel()
    }

    /// Lo elegido ha cambiado: el que salió solo se recoge, o se prepara para salir.
    pub fn peek(&self) {
        let left = matches!(self.selected().as_slice(), [one] if self.rows.borrow().get(*one).is_some_and(|r| self.arrived.borrow().as_ref() != Some(&r.path())));
        if left {
            self.arrived.take();
        }
        let opened = self.auto.borrow().clone();
        if let Some(place) = opened {
            // Con algo puesto, el panel sigue al ir a otra carpeta; al elegir allí un archivo, pasa a ser de esa.
            if self.preview.plays() {
                if place != self.now() && self.chosen_file().is_some() {
                    *self.auto.borrow_mut() = Some(self.now());
                }
                return;
            }
            if place != self.now() || self.selected().is_empty() {
                self.auto.take();
                self.layout();
                self.drop_view();
            }
        } else if self.may_peek() {
            // Se espera lo de un doble clic: si la lista encogiera antes, el segundo caería en otro sitio.
            unsafe { SetTimer(self.window, TIMER_PEEK, GetDoubleClickTime(), None) };
        }
    }

    pub fn peek_now(&self) {
        unsafe { KillTimer(self.window, TIMER_PEEK) };
        // Arrastrando o pulsando no se mueve nada de sitio. Si el botón se soltó en otra ventana, esta sigue creyéndolo
        // pulsado: se mira también el ratón (los dos botones, por si están cambiados).
        let held = [VK_LBUTTON, VK_RBUTTON].into_iter().any(|key| unsafe { GetAsyncKeyState(key as i32) } < 0);
        if held && pressed(VK_LBUTTON) {
            unsafe { SetTimer(self.window, TIMER_PEEK, 100, None) };
        } else if self.may_peek() && !self.editing() {
            *self.auto.borrow_mut() = Some(self.now());
            self.layout();
            self.view_chosen();
        }
    }
}
