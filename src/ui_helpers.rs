use gtk4 as gtk;
use gtk4::prelude::*;

/// Tamanho de exibição dos ícones: 24px, o tamanho nativo da
/// grade Tabler (24×24, traço de 2). A 20px o traço vira 1,67px
/// e todas as bordas caem em fração de pixel — o antialiasing
/// espalha cinza e o ícone parece embaçado (medido em captura
/// ampliada); a 16px é pior (1,33px). A 24px o traço é exatamente
/// 2px e as bordas retas caem na grade de pixels: nítido.
/// É a mesma regra do GNOME para simbólicos (desenhar na grade do
/// tamanho de exibição, traço de 2px, evitar tamanhos
/// intermediários). Não reduzir sem redesenhar na grade nova.
pub(crate) const ICON_PIXEL_SIZE: i32 = 24;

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
