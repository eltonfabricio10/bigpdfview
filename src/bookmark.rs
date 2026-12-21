//! Marcador rápido: uma tecla marca a página atual, outra
//! volta para ela. Um marcador por documento, guardado junto
//! do estado por documento (`document_state.txt`), sem painel
//! nem lista. Marcar em outra página move o marcador; marcar
//! de novo na página marcada desmarca.

use crate::app::ViewerController;
use crate::i18n::trf;

/// Alternar o marcador: na página já marcada, desmarca (-1);
/// em qualquer outra, marca (move) para ela.
pub(crate) fn toggled_bookmark(current: i32, page_index: i32) -> i32 {
    if current == page_index {
        -1
    } else {
        page_index
    }
}

/// Marca a página atual deste documento — ou desmarca, se ela
/// já for a página marcada.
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
    let current = crate::session::load_document_view(&path)
        .map(|view| view.bookmark_page)
        .unwrap_or(-1);
    let target = toggled_bookmark(current, page_index);
    match crate::session::try_set_bookmark(&path, target) {
        Ok(()) if target < 0 => controller.show_status(&trf(
            "Bookmark removed from page {page}.",
            &[("page", (page_index + 1).to_string())],
        )),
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

#[cfg(test)]
mod tests {
    use super::toggled_bookmark;

    #[test]
    fn marking_the_marked_page_unmarks_and_other_pages_move_it() {
        // Sem marcador: marca.
        assert_eq!(toggled_bookmark(-1, 4), 4);
        // Na página marcada: desmarca.
        assert_eq!(toggled_bookmark(4, 4), -1);
        // Em outra página: move.
        assert_eq!(toggled_bookmark(4, 9), 9);
        // Desmarcado de novo na mesma página: marca outra vez.
        assert_eq!(toggled_bookmark(-1, 9), 9);
    }
}
