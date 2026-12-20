//! Seção "Reconhecimento de texto (OCR)" das Preferências:
//! escolha do idioma entre os instalados de verdade no
//! Tesseract, com aviso claro quando falta o pacote.

use gtk4 as gtk;
use gtk4::prelude::*;

use crate::i18n::tr;
use crate::session::AppSettings;

pub(crate) struct OcrSection {
    pub section: gtk::Frame,
    pub combo: gtk::DropDown,
    pub ids: Vec<String>,
}

pub(crate) fn build_ocr_section(settings: &AppSettings) -> OcrSection {
    let section = crate::ui_helpers::section_frame(&tr("Text recognition (OCR)"));
    let options_box = gtk::Box::new(gtk::Orientation::Vertical, 14);
    options_box.set_margin_top(16);
    options_box.set_margin_bottom(16);
    options_box.set_margin_start(16);
    options_box.set_margin_end(16);

    // Detecção de verdade: o que o Tesseract desta máquina tem.
    let tesseract = crate::ocr::find_tesseract();
    let installed = tesseract
        .as_ref()
        .map(|path| crate::ocr::available_languages(path))
        .unwrap_or_default();
    let interface = crate::ocr_language::interface_code();
    let saved = crate::ocr_language::normalize(&settings.ocr_language);
    let choices = crate::ocr_language::options(&installed, &saved, interface);
    let ids: Vec<String> = choices.iter().map(|(value, _)| value.clone()).collect();
    let labels: Vec<&str> = choices.iter().map(|(_, label)| label.as_str()).collect();
    let model = gtk::StringList::new(&labels);
    let combo = gtk::DropDown::new(Some(model), None::<gtk::Expression>);
    combo.set_selected(ids.iter().position(|value| value == &saved).unwrap_or(0) as u32);

    let row = gtk::Box::new(gtk::Orientation::Horizontal, 16);
    let label = gtk::Label::new(Some(&tr("OCR language:")));
    label.set_width_chars(30);
    label.set_xalign(0.0);
    row.append(&label);
    row.append(&combo);
    options_box.append(&row);

    let hint = gtk::Label::new(Some(&tr(
        "Language used to recognize text in scanned documents. Only languages installed on this computer are listed; combinations with English help in documents that mix both.",
    )));
    hint.set_xalign(0.0);
    hint.set_wrap(true);
    hint.add_css_class("dim-label");
    options_box.append(&hint);

    // Aviso vivo: muda com a escolha, sem esperar salvar.
    let note = gtk::Label::new(None);
    note.set_xalign(0.0);
    note.set_wrap(true);
    note.add_css_class("error");
    let refresh_note = {
        let note = note.clone();
        let ids = ids.clone();
        let installed = installed.clone();
        let present = tesseract.is_some();
        move |combo: &gtk::DropDown| {
            let selected = ids
                .get(combo.selected() as usize)
                .map(String::as_str)
                .unwrap_or("auto");
            match crate::ocr_language::note_text(selected, &installed, present, interface) {
                Some(text) => {
                    note.set_text(&text);
                    note.set_visible(true);
                }
                None => note.set_visible(false),
            }
        }
    };
    refresh_note(&combo);
    combo.connect_selected_notify(move |combo| refresh_note(combo));
    options_box.append(&note);

    section.set_child(Some(&options_box));
    OcrSection {
        section,
        combo,
        ids,
    }
}
