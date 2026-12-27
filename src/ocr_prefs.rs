//! Seção "Reconhecimento de texto (OCR)" das Preferências:
//! escolha do idioma entre os instalados de verdade no
//! Tesseract, com aviso claro quando falta o pacote.

use gtk4 as gtk;
use gtk4::prelude::*;

use crate::i18n::{tr, trf};
use crate::session::AppSettings;
use std::cell::RefCell;
use std::rc::Rc;

pub(crate) struct OcrSection {
    pub section: gtk::Frame,
    pub combo: gtk::DropDown,
    pub ids: Vec<String>,
    pub cache_switch: gtk::Switch,
}

pub(crate) fn build_ocr_section(
    settings: &AppSettings,
    show_toast: &Rc<dyn Fn(&str)>,
) -> OcrSection {
    let section = crate::ui_helpers::section_frame(&tr("Text recognition"));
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
    let label = gtk::Label::new(Some(&tr("Recognition language:")));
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

    // Cache do texto reconhecido: ligar/desligar vale ao salvar
    // as Configurações; limpar é imediato e não depende do
    // interruptor (quem desligou pode querer apagar o que ficou).
    let cache_row = gtk::Box::new(gtk::Orientation::Horizontal, 16);
    let cache_label = gtk::Label::new(Some(&tr("Remember recognized text:")));
    cache_label.set_width_chars(30);
    cache_label.set_xalign(0.0);
    let cache_switch = gtk::Switch::new();
    cache_switch.set_active(settings.ocr_cache_enabled);
    cache_switch.set_valign(gtk::Align::Center);
    cache_row.append(&cache_label);
    cache_row.append(&cache_switch);
    options_box.append(&cache_row);

    let cache_hint = gtk::Label::new(Some(&tr(
        "Recognized text is remembered in the program folder, so reopening a scanned document does not need to recognize it again. Password-protected documents and documents that forbid copying are never remembered.",
    )));
    cache_hint.set_xalign(0.0);
    cache_hint.set_wrap(true);
    cache_hint.add_css_class("dim-label");
    options_box.append(&cache_hint);

    let size_row = gtk::Box::new(gtk::Orientation::Horizontal, 16);
    let size_label = gtk::Label::new(None);
    size_label.set_xalign(0.0);
    size_label.set_hexpand(true);
    let refresh_size = {
        let size_label = size_label.clone();
        move || {
            let bytes = crate::ocr_cache::cache_dir()
                .map(|dir| crate::ocr_cache::total_size(&dir))
                .unwrap_or(0);
            size_label.set_text(&trf(
                "Remembered text: {size}",
                &[("size", crate::engine::human_file_size(bytes))],
            ));
        }
    };
    refresh_size();
    let clear_button = gtk::Button::with_label(&tr("Clear remembered text"));
    {
        let show_toast = show_toast.clone();
        clear_button.connect_clicked(move |button| {
            let Some(dir) = crate::ocr_cache::cache_dir() else {
                return;
            };
            button.set_sensitive(false);
            let button_done = button.clone();
            let refresh_size = refresh_size.clone();
            let show_toast = show_toast.clone();
            // Apagar pode ser muita coisa: fora da thread da tela,
            // com o botão desabilitado até voltar.
            let (sender, receiver) = std::sync::mpsc::channel::<Result<(), String>>();
            let receiver_slot = Rc::new(RefCell::new(Some(receiver)));
            let slot = receiver_slot.clone();
            let token = crate::ui_dispatch::register(Rc::new(move || {
                let result = slot.borrow().as_ref().map(|rx| rx.try_recv());
                match result {
                    Some(Ok(_)) | Some(Err(std::sync::mpsc::TryRecvError::Disconnected)) => {
                        button_done.set_sensitive(true);
                        refresh_size();
                        show_toast(&tr("Remembered text cleared."));
                        false
                    }
                    _ => true,
                }
            }));
            let wake = crate::ui_dispatch::wake_fn(token);
            let spawned = std::thread::Builder::new()
                .name("bigpdfview-ocr-cache".into())
                .spawn(move || {
                    crate::ocr_cache::clear(&dir);
                    let _ = sender.send(Ok(()));
                    wake();
                });
            if spawned.is_err() {
                crate::ui_dispatch::unregister(token);
                button.set_sensitive(true);
            }
        });
    }
    size_row.append(&size_label);
    size_row.append(&clear_button);
    options_box.append(&size_row);

    section.set_child(Some(&options_box));
    OcrSection {
        section,
        combo,
        ids,
        cache_switch,
    }
}
