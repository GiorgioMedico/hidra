//! A slider inside a scrolled page must not take the mouse wheel: scrolling the page with
//! the pointer over it would change a device setting. Only dragging, clicking and the
//! keyboard move it.

use adw::glib;
use adw::prelude::*;

/// Switches off the slider's own scroll controller, so wheel and touchpad events go on to
/// the scrolled window around it (with its units and kinetic scrolling).
pub fn leave_scroll_to_page(scale: &gtk::Scale) {
    // The list's declared item type is not `EventController`, so ask for plain objects.
    for obj in scale.observe_controllers().iter::<glib::Object>().flatten() {
        if let Ok(ctl) = obj.downcast::<gtk::EventControllerScroll>() {
            ctl.set_propagation_phase(gtk::PropagationPhase::None);
        }
    }
}
