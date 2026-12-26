//! Barra de ferramentas e barra de busca de uma aba.

use gtk4 as gtk;
use gtk4::prelude::*;

use crate::i18n::{tr, trf};
use crate::ui_helpers::action_button;

pub(crate) struct ToolbarPart {
    pub(crate) root: gtk::Box,
    pub(crate) toolbar: gtk::Box,
    pub(crate) first_page_button: gtk::Button,
    pub(crate) previous_button: gtk::Button,
    pub(crate) page_entry: gtk::Entry,
    pub(crate) page_indicator: gtk::Stack,
    pub(crate) page_total: gtk::Label,
    pub(crate) next_button: gtk::Button,
    pub(crate) last_page_button: gtk::Button,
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
    pub(crate) mirror_button: gtk::Button,
    /// Pincel do marca-texto + seletor de cor ao lado.
    pub(crate) highlight_button: gtk::Button,
    pub(crate) highlight_swatch: gtk::Box,
    pub(crate) highlight_color_button: gtk::MenuButton,
    pub(crate) highlight_color_items: Vec<(gtk::Button, crate::text_highlight::HighlightColor)>,
    pub(crate) close_search_button: gtk::Button,
    pub(crate) search_count_label: gtk::Label,
    pub(crate) search_bar: gtk::Box,
}

/// Tooltips de primeira/última com a tecla configurada de
/// verdade: remapear nas Configurações troca o tooltip junto
/// (a ligação assina a mudança), sem prometer Home/End velho.
pub(crate) fn first_last_page_tooltips(
    shortcuts: &std::collections::HashMap<String, String>,
) -> (String, String) {
    let defaults = crate::session::default_shortcuts();
    let key = |action: &str| {
        crate::help::pretty_shortcut(
            shortcuts
                .get(action)
                .or_else(|| defaults.get(action))
                .map(String::as_str)
                .unwrap_or_default(),
        )
    };
    (
        trf(
            "First page ({shortcut})",
            &[("shortcut", key("first_page"))],
        ),
        trf("Last page ({shortcut})", &[("shortcut", key("last_page"))]),
    )
}

/// Tooltip do botão espelhar com a tecla configurada.
pub(crate) fn mirror_page_tooltip(shortcuts: &std::collections::HashMap<String, String>) -> String {
    let defaults = crate::session::default_shortcuts();
    let key = crate::help::pretty_shortcut(
        shortcuts
            .get("mirror_page")
            .or_else(|| defaults.get("mirror_page"))
            .map(String::as_str)
            .unwrap_or_default(),
    );
    trf(
        "Mirror page horizontally ({shortcut})",
        &[("shortcut", key)],
    )
}

/// Tooltip do pincel: ação, cor atual e tecla configurada.
pub(crate) fn highlight_tooltip(color: crate::text_highlight::HighlightColor) -> String {
    let shortcut = crate::session::with_current_app_settings(|settings| {
        let defaults = crate::session::default_shortcuts();
        crate::help::pretty_shortcut(
            settings
                .shortcuts
                .get("mark_text")
                .or_else(|| defaults.get("mark_text"))
                .map(String::as_str)
                .unwrap_or_default(),
        )
    });
    trf(
        "Mark selected text ({color}, {shortcut})",
        &[
            ("color", crate::text_highlight::color_name(color)),
            ("shortcut", shortcut),
        ],
    )
}

/// Barra de ferramentas e barra de busca.
pub(crate) fn build_toolbar_part() -> ToolbarPart {
    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    toolbar.set_hexpand(true);
    toolbar.set_margin_top(2);
    toolbar.set_margin_bottom(2);
    toolbar.set_margin_start(8);
    toolbar.set_margin_end(8);

    // Primeira/última nas pontas do conjunto de navegação, com o
    // arrow-bar do Tabler: a barra na ponta diz "fim do documento"
    // e se distingue das setas anterior/próxima vizinhas.
    let (first_tooltip, last_tooltip) = crate::session::with_current_app_settings(|settings| {
        first_last_page_tooltips(&settings.shortcuts)
    });
    let first_page_button = action_button("bigpdfview-arrow-bar-to-left-symbolic", &first_tooltip);
    first_page_button.set_sensitive(false);
    let previous_button = action_button("bigpdfview-chevron-left-symbolic", &tr("Previous page"));
    previous_button.set_sensitive(false);
    // Campo de página só para digitar o número (Enter pula, Esc
    // cancela): sem botões −/+, que ocupavam a barra e duplicavam
    // as setas anterior/próxima vizinhas. Número centralizado e
    // largura pelos dígitos do total (sync em set_page_entry_value).
    let page_entry = gtk::Entry::new();
    page_entry.set_sensitive(false);
    gtk::prelude::EditableExt::set_alignment(&page_entry, 0.5);
    page_entry.set_input_purpose(gtk::InputPurpose::Number);
    page_entry.set_width_chars(3);
    page_entry.set_max_width_chars(3);
    let page_indicator = gtk::Stack::new();
    page_indicator.set_transition_duration(0);
    let empty_page_indicator = gtk::Label::new(Some("—"));
    empty_page_indicator.set_width_chars(3);
    page_indicator.add_named(&empty_page_indicator, Some("empty"));
    page_indicator.add_named(&page_entry, Some("page"));
    page_indicator.set_visible_child_name("empty");
    // Sem páginas (abrindo/erro), "— de –": "de 0" parecia defeito.
    let page_total = gtk::Label::new(Some(&trf("of {total}", &[("total", "–".to_string())])));
    let next_button = action_button("bigpdfview-chevron-right-symbolic", &tr("Next page"));
    next_button.set_sensitive(false);
    let last_page_button = action_button("bigpdfview-arrow-bar-to-right-symbolic", &last_tooltip);
    last_page_button.set_sensitive(false);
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
    // Modo de exibição com ícone do modo atual + texto, como os
    // botões Largura/Página vizinhos: só texto ficava sem ícone na
    // barra e só ícone seria críptico para usuário leigo. O ícone
    // troca junto com o rótulo em sync_layout_toggle_label, com os
    // mesmos desenhos do menu Exibir.
    let layout_toggle = gtk::Button::new();
    layout_toggle.set_child(Some(&{
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        let icon = gtk::Image::from_icon_name("bigpdfview-file-symbolic");
        icon.set_pixel_size(crate::ui_helpers::ICON_PIXEL_SIZE);
        row.append(&icon);
        row.append(&gtk::Label::new(Some(&tr("Single page"))));
        row
    }));
    layout_toggle.set_tooltip_text(Some(&tr(
        "Switch between single page, continuous and two pages",
    )));
    let rotate_left = action_button(
        "bigpdfview-rotate-counterclockwise-symbolic",
        &tr("Rotate left"),
    );
    let rotate_right = action_button("bigpdfview-rotate-clockwise-symbolic", &tr("Rotate right"));
    // Espelhar como vista, ao lado de girar, com a tecla
    // configurada no tooltip (atualiza ao remapear, como
    // primeira/última). Marcado quando a vista está espelhada.
    let mirror_tooltip = crate::session::with_current_app_settings(|settings| {
        mirror_page_tooltip(&settings.shortcuts)
    });
    let mirror_button = action_button("bigpdfview-flip-horizontal-symbolic", &mirror_tooltip);
    // Pincel do marca-texto com a cor atual em faixa embaixo do
    // ícone e seletor de cor colado ao lado (pedido do Elton: a
    // cor sai do menu Editar e mora na barra).
    let highlight_color = crate::text_highlight::current_color();
    let highlight_swatch = crate::ui_helpers::highlight_swatch(highlight_color);
    let highlight_button = gtk::Button::new();
    highlight_button.set_child(Some(&{
        let column = gtk::Box::new(gtk::Orientation::Vertical, 1);
        let icon = gtk::Image::from_icon_name("bigpdfview-highlight-symbolic");
        icon.set_pixel_size(crate::ui_helpers::ICON_PIXEL_SIZE);
        column.append(&icon);
        column.append(&highlight_swatch);
        column
    }));
    highlight_button.set_has_frame(false);
    highlight_button.set_tooltip_text(Some(&highlight_tooltip(highlight_color)));
    let (highlight_color_button, highlight_color_box, _highlight_popover) =
        crate::main_menu::create_menu_button("");
    highlight_color_button.set_child(Some(&{
        let icon = gtk::Image::from_icon_name("bigpdfview-chevron-down-symbolic");
        icon.set_pixel_size(16);
        icon
    }));
    highlight_color_button.set_has_frame(false);
    highlight_color_button.set_tooltip_text(Some(&tr("Choose mark color")));
    let mut highlight_color_items = Vec::new();
    for color in [
        crate::text_highlight::HighlightColor::Yellow,
        crate::text_highlight::HighlightColor::Green,
        crate::text_highlight::HighlightColor::Pink,
        crate::text_highlight::HighlightColor::Blue,
    ] {
        let item = gtk::Button::new();
        item.set_child(Some(&{
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            row.append(&crate::ui_helpers::highlight_swatch(color));
            let label = gtk::Label::new(Some(&crate::text_highlight::color_name(color)));
            label.set_xalign(0.0);
            label.set_hexpand(true);
            row.append(&label);
            row
        }));
        item.set_has_frame(false);
        highlight_color_box.append(&item);
        highlight_color_items.push((item, color));
    }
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

    toolbar.append(&first_page_button);
    toolbar.append(&previous_button);
    toolbar.append(&page_indicator);
    toolbar.append(&page_total);
    toolbar.append(&next_button);
    toolbar.append(&last_page_button);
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
    toolbar.append(&mirror_button);
    toolbar.append(&gtk::Separator::new(gtk::Orientation::Vertical));
    toolbar.append(&highlight_button);
    toolbar.append(&highlight_color_button);
    // Widget da página por textura (snapshot/append_texture):
    // rolar e dar zoom compõem a textura pronta na placa de
    // vídeo, sem repintar a página com Cairo a cada quadro.
    ToolbarPart {
        root,
        toolbar,
        first_page_button,
        previous_button,
        page_entry,
        page_indicator,
        page_total,
        next_button,
        last_page_button,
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
        mirror_button,
        highlight_button,
        highlight_swatch,
        highlight_color_button,
        highlight_color_items,
        close_search_button,
        search_count_label,
        search_bar,
    }
}
