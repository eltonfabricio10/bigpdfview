//! Limpar documentos recentes: a mesma confirmação na tela
//! vazia e no submenu Recentes. Apaga só a lista (`recent.txt`);
//! documentos, abas, posição por documento e cache de OCR ficam
//! como estão — e a confirmação diz isso antes de apagar.

use std::cell::RefCell;
use std::rc::Rc;

use gtk4 as gtk;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::{AdwDialogExt, AlertDialogExt};

use crate::i18n::{tr, trf};
use crate::session::clear_recent_documents;

/// Pergunta antes de limpar e, confirmando, limpa, avisa com
/// toast e chama `after_clear` para a tela voltar ao estado
/// vazio. Falha ao apagar vira toast de erro, sem fingir que
/// limpou nem mexer na tela.
pub(crate) fn confirm_clear_recent_documents(
    parent: &impl IsA<gtk::Widget>,
    toast_overlay: &adw::ToastOverlay,
    after_clear: Rc<dyn Fn()>,
) {
    let dialog = adw::AlertDialog::builder()
        .heading(tr("Clear recent documents?"))
        .body(tr(
            "This removes only the recent documents list. Your PDF files, open tabs, document positions and OCR cache will not be changed.",
        ))
        .build();
    dialog.add_response("cancel", &tr("Cancel"));
    dialog.add_response("clear", &tr("Clear recent documents"));
    dialog.set_response_appearance("clear", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    let toast_overlay = toast_overlay.clone();
    let after_clear = RefCell::new(Some(after_clear));
    dialog.connect_response(None, move |_, response| {
        if response != "clear" {
            return;
        }
        match clear_recent_documents() {
            Ok(()) => {
                if let Some(after_clear) = after_clear.borrow_mut().take() {
                    after_clear();
                }
                toast_overlay.add_toast(adw::Toast::new(&tr("Recent documents cleared.")));
            }
            Err(error) => {
                toast_overlay.add_toast(adw::Toast::new(&trf(
                    "Could not clear recent documents: {error}",
                    &[("error", error.to_string())],
                )));
            }
        }
    });
    dialog.present(Some(parent));
}
