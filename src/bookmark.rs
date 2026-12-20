//! Marcador rápido: uma tecla marca a página atual, outra
//! volta para ela. Um marcador por documento, guardado junto
//! do estado por documento (`document_state.txt`), sem painel
//! nem lista — marcar de novo troca a página.

use crate::app::ViewerController;
use crate::i18n::trf;

/// Marca a página atual deste documento.
pub(crate) fn set_bookmark(controller: &ViewerController) {
    let (path, page_index, page_count) = {
        let state = controller.runtime.state.borrow();
        (state.path.clone(), state.page_index, state.page_count)
    };
    let Some(path) = path else {
        return;
    };
    if page_count <= 0 {
        return;
    }
    match crate::session::try_set_bookmark(&path, page_index) {
        Ok(()) => controller.show_status(&trf(
            "Page {page} marked.",
            &[("page", (page_index + 1).to_string())],
        )),
        Err(_) => controller.show_toast(&crate::i18n::tr(
            "Could not save the bookmark for this document.",
        )),
    }
}

/// Volta à página marcada deste documento.
pub(crate) fn go_to_bookmark(controller: &ViewerController) {
    let (path, page_count) = {
        let state = controller.runtime.state.borrow();
        (state.path.clone(), state.page_count)
    };
    let Some(path) = path else {
        return;
    };
    let bookmark = crate::session::load_document_view(&path)
        .map(|view| view.bookmark_page)
        .unwrap_or(-1);
    if bookmark < 0 || page_count <= 0 {
        controller.show_toast(&crate::i18n::tr("No bookmark in this document yet."));
        return;
    }
    let target = bookmark.min(page_count - 1);
    controller.navigate_to(target);
    controller.show_status(&trf(
        "Back to marked page {page}.",
        &[("page", (target + 1).to_string())],
    ));
}
