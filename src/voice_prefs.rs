//! Seção "Leitura em voz alta" das Configurações: idioma da
//! voz natural, estado/tamanho do que já foi baixado e botões
//! para baixar ou apagar motor e voz. Baixar passa pela mesma
//! confirmação da leitura (tamanho, origem e licença); apagar
//! pede confirmação e libera a pasta inteira da voz.

use gtk4 as gtk;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::{AdwDialogExt, AlertDialogExt};

use crate::i18n::{tr, trf};
use crate::session::AppSettings;
use crate::voice;
use std::rc::Rc;

pub(crate) struct VoiceSection {
    pub section: gtk::Frame,
    pub combo: gtk::DropDown,
    pub ids: Vec<String>,
}

pub(crate) fn build_voice_section(
    settings: &AppSettings,
    show_toast: &Rc<dyn Fn(&str)>,
) -> VoiceSection {
    let section = crate::ui_helpers::section_frame(&tr("Read aloud"));
    let options_box = gtk::Box::new(gtk::Orientation::Vertical, 14);
    options_box.set_margin_top(16);
    options_box.set_margin_bottom(16);
    options_box.set_margin_start(16);
    options_box.set_margin_end(16);

    let mut ids = vec!["auto".to_string()];
    let mut labels = vec![tr("Automatic (interface language)")];
    for voice in &voice::VOICES {
        ids.push(voice.locale.to_string());
        labels.push(voice.label());
    }
    let model = gtk::StringList::new(&labels.iter().map(String::as_str).collect::<Vec<_>>());
    let combo = gtk::DropDown::new(Some(model), None::<gtk::Expression>);
    let saved = voice::normalize_choice(&settings.speech_voice);
    combo.set_selected(ids.iter().position(|value| value == &saved).unwrap_or(0) as u32);

    let row = gtk::Box::new(gtk::Orientation::Horizontal, 16);
    let label = gtk::Label::new(Some(&tr("Voice language:")));
    label.set_width_chars(30);
    label.set_xalign(0.0);
    row.append(&label);
    row.append(&combo);
    options_box.append(&row);

    let hint = gtk::Label::new(Some(&tr(
        "Natural voice (Piper), downloaded only when you ask and saved in your user folder. Automatic follows the interface language. Japanese and Chinese do not have a natural voice yet.",
    )));
    hint.set_xalign(0.0);
    hint.set_wrap(true);
    hint.add_css_class("dim-label");
    options_box.append(&hint);

    let status = gtk::Label::new(None);
    status.set_xalign(0.0);
    status.set_wrap(true);
    options_box.append(&status);

    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let download_button = gtk::Button::new();
    let remove_button = gtk::Button::with_label(&tr("Remove downloaded voice and engine"));
    buttons.append(&download_button);
    buttons.append(&remove_button);
    options_box.append(&buttons);

    // Estado vivo: muda com a escolha e depois de baixar/apagar,
    // sem esperar salvar as Configurações.
    let refresh: Rc<dyn Fn()> = {
        let combo = combo.clone();
        let ids = ids.clone();
        let status = status.clone();
        let download_button = download_button.clone();
        let remove_button = remove_button.clone();
        Rc::new(move || {
            let choice = ids
                .get(combo.selected() as usize)
                .map(String::as_str)
                .unwrap_or("auto");
            let voice = voice::resolve_voice(choice, crate::i18n::current_language());
            let root = voice::voice_root();
            let (engine, voice_ready, size) = match (&root, voice) {
                (Some(root), Some(voice)) => (
                    voice::engine_present(root),
                    voice::voice_installed(root, voice),
                    voice::dir_size(root),
                ),
                (Some(root), None) => (voice::engine_present(root), false, voice::dir_size(root)),
                _ => (false, false, 0),
            };
            let size_text = crate::engine::human_file_size(size);
            let text = match voice {
                None => tr(
                    "The natural voice is not available yet for Japanese or Chinese. Choose another voice language above.",
                ),
                Some(voice) if engine && voice_ready => trf(
                    "Voice engine and {voice} voice downloaded ({size} on disk).",
                    &[("voice", voice.label()), ("size", size_text)],
                ),
                Some(voice) if engine => trf(
                    "Voice engine downloaded ({size} on disk); the {voice} voice is not downloaded yet.",
                    &[("voice", voice.label()), ("size", size_text)],
                ),
                Some(voice) if voice_ready => trf(
                    "The {voice} voice is downloaded ({size} on disk); the voice engine is not downloaded yet.",
                    &[("voice", voice.label()), ("size", size_text)],
                ),
                Some(_) => tr(
                    "Nothing downloaded yet. The first reading asks before downloading.",
                ),
            };
            status.set_text(&text);
            download_button.set_label(&download_label(engine, voice_ready));
            download_button.set_sensitive(voice.is_some() && !(engine && voice_ready));
            remove_button.set_sensitive(size > 0);
        })
    };
    refresh();
    {
        let refresh = refresh.clone();
        combo.connect_selected_notify(move |_| refresh());
    }

    {
        let combo = combo.clone();
        let ids = ids.clone();
        let section = section.clone();
        let refresh = refresh.clone();
        let show_toast = show_toast.clone();
        download_button.connect_clicked(move |_| {
            let choice = ids
                .get(combo.selected() as usize)
                .map(String::as_str)
                .unwrap_or("auto");
            let Some(voice) = voice::resolve_voice(choice, crate::i18n::current_language()) else {
                return;
            };
            let refresh = refresh.clone();
            let show_toast = show_toast.clone();
            crate::voice_download::confirm_and_download(
                section.upcast_ref::<gtk::Widget>(),
                voice,
                Rc::new(move |outcome| {
                    refresh();
                    if outcome == crate::voice_download::DownloadOutcome::Done {
                        show_toast(&tr("Natural voice ready."));
                    }
                }),
            );
        });
    }

    {
        let section = section.clone();
        let refresh = refresh.clone();
        let show_toast = show_toast.clone();
        remove_button.connect_clicked(move |_| {
            let Some(root) = voice::voice_root() else {
                return;
            };
            let size = crate::engine::human_file_size(voice::dir_size(&root));
            let dialog = adw::AlertDialog::builder()
                .heading(tr("Remove the downloaded voice?"))
                .body(trf(
                    "The voice engine and the downloaded voices ({size}) will be deleted from your user folder. Reading aloud will ask to download again.",
                    &[("size", size)],
                ))
                .build();
            dialog.add_response("cancel", &tr("Cancel"));
            dialog.add_response("remove", &tr("Remove"));
            dialog.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
            dialog.set_default_response(Some("cancel"));
            dialog.set_close_response("cancel");
            let refresh = refresh.clone();
            let show_toast = show_toast.clone();
            dialog.connect_response(None, move |_, response| {
                if response == "remove" {
                    if let Some(root) = voice::voice_root() {
                        voice::remove_all(&root);
                    }
                    refresh();
                    show_toast(&tr("Downloaded voice removed."));
                }
            });
            dialog.present(Some(&section));
        });
    }

    section.set_child(Some(&options_box));
    VoiceSection {
        section,
        combo,
        ids,
    }
}

fn download_label(engine: bool, voice_ready: bool) -> String {
    match (engine, voice_ready) {
        (false, false) => tr("Download engine and voice"),
        (true, false) => tr("Download voice"),
        (false, true) => tr("Download voice engine"),
        (true, true) => tr("Downloaded"),
    }
}
