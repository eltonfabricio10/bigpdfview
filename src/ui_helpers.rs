use gtk4 as gtk;
use gtk4::prelude::*;

/// Ícones Tabler são desenhados numa grade de 24 com traço de 2:
/// em 16px o traço vira 1,33px fracionário e borra (cinza).
/// Em 20px fica nítido sem crescer demais o botão.
pub(crate) const ICON_PIXEL_SIZE: i32 = 20;

pub(crate) fn set_button_icon_size(button: &gtk::Button, size: i32) {
    if let Some(image) = button.child().and_then(|c| c.downcast::<gtk::Image>().ok()) {
        image.set_pixel_size(size);
    }
}

pub(crate) fn action_button(icon_name: &str, tooltip: &str) -> gtk::Button {
    let button = gtk::Button::from_icon_name(icon_name);
    set_button_icon_size(&button, ICON_PIXEL_SIZE);
    button.set_tooltip_text(Some(tooltip));
    button.set_has_frame(false);
    button
}
