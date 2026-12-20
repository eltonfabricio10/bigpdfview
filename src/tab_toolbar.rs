//! Barra de ferramentas e barra de busca de uma aba.

use gtk4 as gtk;
use gtk4::prelude::*;

use crate::i18n::tr;
use crate::ui_helpers::action_button;

pub(crate) struct ToolbarPart {
    pub(crate) root: gtk::Box,
    pub(crate) toolbar: gtk::Box,
    pub(crate) previous_button: gtk::Button,
    pub(crate) page_spin: gtk::SpinButton,
    pub(crate) page_indicator: gtk::Stack,
    pub(crate) page_total: gtk::Label,
    pub(crate) next_button: gtk::Button,
    pub(crate) search_open_button: gtk::Button,
    pub(crate) search_entry: gtk::SearchEntry,
    pub(crate) search_button: gtk::Button,
    pub(crate) prev_match: gtk::Button,
    pub(crate) next_match: gtk::Button,
    pub(crate) search_case_sensitive: gtk::CheckButton,
    pub(crate) search_whole_words: gtk::CheckButton,
    pub(crate) search_highlight_all: gtk::CheckButton,
    pub(crate) zoom_out: gtk::Button,
    pub(crate) zoom_button: gtk::MenuButton,
    pub(crate) zoom_menu_box: gtk::Box,
    pub(crate) zoom_in: gtk::Button,
    pub(crate) fit_width: gtk::Button,
    pub(crate) fit_page: gtk::Button,
    pub(crate) layout_toggle: gtk::Button,
    pub(crate) rotate_left: gtk::Button,
    pub(crate) rotate_right: gtk::Button,
    pub(crate) close_search_button: gtk::Button,
    pub(crate) search_count_label: gtk::Label,
    pub(crate) search_bar: gtk::Box,
}

/// Destaque do botão de ajuste ativo (Largura/Página), instalado
/// uma vez: fundo translúcido da cor de destaque, texto do tema
/// continua legível em claro e escuro.
fn install_fit_button_css() {
    thread_local! {
        static INSTALLED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    INSTALLED.with(|installed| {
        if installed.replace(true) {
            return;
        }
        let provider = gtk::CssProvider::new();
        provider.load_from_string(
            "button.bigpdfview-fit-active { \
               background-color: alpha(@accent_bg_color, 0.28); }",
        );
        if let Some(display) = gtk::gdk::Display::default() {
            gtk::style_context_add_provider_for_display(
                &display,
                &provider,
                gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
        }
    });
}

/// Barra de ferramentas e barra de busca.
pub(crate) fn build_toolbar_part() -> ToolbarPart {
    install_fit_button_css();
    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    toolbar.set_hexpand(true);
    toolbar.set_margin_top(2);
    toolbar.set_margin_bottom(2);
    toolbar.set_margin_start(8);
    toolbar.set_margin_end(8);

    let previous_button = action_button("bigpdfview-chevron-left-symbolic", &tr("Previous page"));
    previous_button.set_sensitive(false);
    let page_spin = gtk::SpinButton::with_range(1.0, 1.0, 1.0);
    page_spin.set_sensitive(false);
    page_spin.set_width_chars(5);
    let page_indicator = gtk::Stack::new();
    page_indicator.set_transition_duration(0);
    let empty_page_indicator = gtk::Label::new(Some("—"));
    empty_page_indicator.set_width_chars(5);
    page_indicator.add_named(&empty_page_indicator, Some("empty"));
    page_indicator.add_named(&page_spin, Some("page"));
    page_indicator.set_visible_child_name("empty");
    let page_total = gtk::Label::new(Some("/ 0"));
    let next_button = action_button("bigpdfview-chevron-right-symbolic", &tr("Next page"));
    next_button.set_sensitive(false);
    let search_open_button = action_button(
        "bigpdfview-list-search-symbolic",
        &tr("Show document search"),
    );
    let search_entry = gtk::SearchEntry::new();
    search_entry.set_placeholder_text(Some(&tr("Search in document")));
    search_entry.set_hexpand(true);
    let search_button = action_button(
        "bigpdfview-search-symbolic",
        &tr("Search the whole document"),
    );
    let prev_match = action_button("bigpdfview-chevron-up-symbolic", &tr("Previous match"));
    let next_match = action_button("bigpdfview-chevron-down-symbolic", &tr("Next match"));
    let search_case_sensitive = gtk::CheckButton::with_label(&tr("Match case"));
    search_case_sensitive.set_tooltip_text(Some(&tr("Match case")));
    let search_whole_words = gtk::CheckButton::with_label(&tr("Whole words"));
    let search_highlight_all = gtk::CheckButton::with_label(&tr("Highlight all"));
    search_whole_words.set_tooltip_text(Some(&tr("Find whole words only")));
    search_highlight_all.set_tooltip_text(Some(&tr("Highlight all matches on the page")));
    prev_match.set_sensitive(false);
    next_match.set_sensitive(false);
    let zoom_out = action_button("bigpdfview-zoom-out-symbolic", &tr("Zoom out"));
    let (zoom_button, zoom_menu_box, _zoom_popover) = crate::main_menu::create_menu_button("—");
    zoom_button.set_has_frame(true);
    zoom_button.set_tooltip_text(Some(&tr("Choose zoom level")));
    zoom_button.set_size_request(88, -1);
    zoom_button.set_sensitive(false);
    let zoom_in = action_button("bigpdfview-zoom-in-symbolic", &tr("Zoom in"));
    // Ícone igual nos dois era indistinguível: rótulo curto junto.
    let fit_width = gtk::Button::new();
    fit_width.set_child(Some(&{
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        let icon = gtk::Image::from_icon_name("bigpdfview-arrows-horizontal-symbolic");
        icon.set_pixel_size(crate::ui_helpers::ICON_PIXEL_SIZE);
        row.append(&icon);
        row.append(&gtk::Label::new(Some(&tr("Width"))));
        row
    }));
    fit_width.set_has_frame(false);
    fit_width.set_tooltip_text(Some(&tr("Fit to width (persistent mode)")));
    let fit_page = gtk::Button::new();
    fit_page.set_child(Some(&{
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        let icon = gtk::Image::from_icon_name("bigpdfview-frame-symbolic");
        icon.set_pixel_size(crate::ui_helpers::ICON_PIXEL_SIZE);
        row.append(&icon);
        row.append(&gtk::Label::new(Some(&tr("Page"))));
        row
    }));
    fit_page.set_has_frame(false);
    fit_page.set_tooltip_text(Some(&tr("Fit to whole page (persistent mode)")));
    let layout_toggle = gtk::Button::with_label(&tr("Single page"));
    layout_toggle.set_tooltip_text(Some(&tr(
        "Switch between single page, continuous and two pages",
    )));
    let rotate_left = action_button(
        "bigpdfview-rotate-counterclockwise-symbolic",
        &tr("Rotate left"),
    );
    let rotate_right = action_button("bigpdfview-rotate-clockwise-symbolic", &tr("Rotate right"));
    let close_search_button = action_button("bigpdfview-x-symbolic", &tr("Close search (Esc)"));
    let search_count_label = gtk::Label::new(None);
    search_count_label.add_css_class("dim-label");

    let search_bar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    search_bar.add_css_class("toolbar");
    search_bar.set_margin_start(8);
    search_bar.set_margin_end(8);
    search_bar.set_margin_top(4);
    search_bar.set_margin_bottom(4);
    search_bar.append(&search_entry);
    search_bar.append(&search_button);
    search_bar.append(&search_case_sensitive);
    search_bar.append(&search_whole_words);
    search_bar.append(&search_highlight_all);
    search_bar.append(&search_count_label);
    search_bar.append(&prev_match);
    search_bar.append(&next_match);
    search_bar.append(&close_search_button);
    search_bar.set_visible(false);

    toolbar.append(&previous_button);
    toolbar.append(&page_indicator);
    toolbar.append(&page_total);
    toolbar.append(&next_button);
    toolbar.append(&search_open_button);
    toolbar.append(&gtk::Separator::new(gtk::Orientation::Vertical));
    toolbar.append(&zoom_out);
    toolbar.append(&zoom_button);
    toolbar.append(&zoom_in);
    toolbar.append(&fit_width);
    toolbar.append(&fit_page);
    toolbar.append(&layout_toggle);
    toolbar.append(&rotate_left);
    toolbar.append(&rotate_right);
    // Widget da página por textura (snapshot/append_texture):
    // rolar e dar zoom compõem a textura pronta na placa de
    // vídeo, sem repintar a página com Cairo a cada quadro.
    ToolbarPart {
        root,
        toolbar,
        previous_button,
        page_spin,
        page_indicator,
        page_total,
        next_button,
        search_open_button,
        search_entry,
        search_button,
        prev_match,
        next_match,
        search_case_sensitive,
        search_whole_words,
        search_highlight_all,
        zoom_out,
        zoom_button,
        zoom_menu_box,
        zoom_in,
        fit_width,
        fit_page,
        layout_toggle,
        rotate_left,
        rotate_right,
        close_search_button,
        search_count_label,
        search_bar,
    }
}
