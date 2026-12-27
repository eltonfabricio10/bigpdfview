//! Área da página de uma aba: desenho, rolagem, banner de OCR
//! e linha de status.

use gtk4 as gtk;
use gtk4::prelude::*;

use crate::i18n::tr;
use crate::page_view::PageView;

pub(crate) struct PagePart {
    pub(crate) drawing_area: PageView,
    pub(crate) scrolled: gtk::ScrolledWindow,
    pub(crate) ocr_banner: gtk::Box,
    pub(crate) ocr_banner_label: gtk::Label,
    pub(crate) ocr_banner_button: gtk::Button,
    pub(crate) ocr_banner_dismiss: gtk::Button,
    pub(crate) status: gtk::Label,
    pub(crate) status_spinner: gtk::Spinner,
    pub(crate) opening_cancel_button: gtk::Button,
    pub(crate) status_row: gtk::Box,
}

/// Área da página, banner de OCR e linha de status.
pub(crate) fn build_page_part(root: &gtk::Box) -> PagePart {
    let drawing_area = PageView::new();
    drawing_area.set_content_width(640);
    drawing_area.set_content_height(820);
    drawing_area.set_hexpand(true);
    drawing_area.set_vexpand(true);
    // The keyboard shortcuts (PageDown, +/-, f, g, ...) are handled by a
    // key controller attached to this area, so it must be able to take
    // keyboard focus — otherwise no shortcut ever fires.
    drawing_area.set_focusable(true);
    // O canvas é gigante (no contínuo, o documento inteiro) e
    // focável para os atalhos: com o "revelar widget focado" padrão
    // do viewport, trocar de aba fazia o GTK animar a rolagem até o
    // topo do canvas (página 1), e o handler de rolagem derivava a
    // página atual dessa animação — a aba restante "voltava" à
    // página 1. Quem posiciona a rolagem é o código (navegação,
    // busca, rolagem do usuário), nunca o foco.
    let viewport = gtk::Viewport::builder()
        .scroll_to_focus(false)
        .child(&drawing_area)
        .build();
    let scrolled = gtk::ScrolledWindow::builder()
        .hexpand(true)
        .vexpand(true)
        .child(&viewport)
        .build();
    root.append(&scrolled);

    // Banner do OCR: oferta/progresso sem bloquear a leitura,
    // escondido até uma página só-imagem aparecer.
    let ocr_banner = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    ocr_banner.set_margin_start(12);
    ocr_banner.set_margin_end(12);
    ocr_banner.set_margin_top(6);
    ocr_banner.set_margin_bottom(2);
    let ocr_banner_label = gtk::Label::new(None);
    ocr_banner_label.set_xalign(0.0);
    ocr_banner_label.set_hexpand(true);
    ocr_banner_label.set_wrap(true);
    let ocr_banner_button = gtk::Button::with_label(&tr("Recognize text"));
    ocr_banner_button.add_css_class("suggested-action");
    // Tamanho natural: texto do banner quebrando em várias linhas
    // não estica os botões na altura dele.
    ocr_banner_button.set_valign(gtk::Align::Center);
    let ocr_banner_dismiss = gtk::Button::with_label(&tr("Not now"));
    ocr_banner_dismiss.set_valign(gtk::Align::Center);
    ocr_banner.append(&ocr_banner_label);
    ocr_banner.append(&ocr_banner_button);
    ocr_banner.append(&ocr_banner_dismiss);
    ocr_banner.set_visible(false);
    root.append(&ocr_banner);

    let status = gtk::Label::new(Some(&tr("Open a PDF to get started")));
    status.set_xalign(0.0);
    status.set_ellipsize(gtk::pango::EllipsizeMode::End);
    let status_spinner = gtk::Spinner::new();
    status_spinner.set_visible(false);
    let status_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    status_row.set_margin_start(12);
    status_row.set_margin_end(12);
    status_row.set_margin_top(6);
    status_row.set_margin_bottom(6);
    status_row.append(&status_spinner);
    status_row.append(&status);
    // Cancelar a abertura assíncrona: só aparece no estado
    // "abrindo…" (validação fora da thread da interface).
    let opening_cancel_button = gtk::Button::with_label(&tr("Cancel opening"));
    opening_cancel_button.set_valign(gtk::Align::Center);
    opening_cancel_button.set_visible(false);
    status_row.append(&opening_cancel_button);
    root.append(&status_row);

    PagePart {
        drawing_area,
        scrolled,
        ocr_banner,
        ocr_banner_label,
        ocr_banner_button,
        ocr_banner_dismiss,
        status,
        status_spinner,
        opening_cancel_button,
        status_row,
    }
}
