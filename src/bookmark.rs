//! Páginas favoritadas: várias por documento, guardadas junto
//! do estado por documento (`document_state.txt`), sem painel.
//! Menu Favoritos lista as páginas e leva a cada uma; B
//! favorita/desfavorita a atual, Shift+B vai para a próxima
//! favorita depois da página atual (circulando). Não confundir
//! com a marca de texto do pincel. O favorito único antigo
//! migra para a lista na leitura (ver `session`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gtk4 as gtk;
use gtk4::prelude::*;

use crate::app::ViewerController;
use crate::i18n::{tr, trf};
use crate::main_menu::{append_menu_item_full, append_menu_separator, MenuContext};
use crate::window::active_controller;

/// Alternar uma página na lista: já favorita sai, senão entra.
/// Lista sempre em ordem crescente, sem repetição.
pub(crate) fn toggled_favorites(favorites: &[i32], page_index: i32) -> Vec<i32> {
    let mut pages: Vec<i32> = favorites
        .iter()
        .copied()
        .filter(|page| *page != page_index)
        .collect();
    if pages.len() == favorites.len() {
        pages.push(page_index);
        pages.sort_unstable();
    }
    pages
}

/// Próxima favorita depois da página atual, circulando para a
/// primeira ao passar da última. Uma só favorita é ela mesma.
pub(crate) fn next_favorite(favorites: &[i32], page_index: i32) -> Option<i32> {
    favorites
        .iter()
        .copied()
        .find(|page| *page > page_index)
        .or_else(|| favorites.first().copied())
}

fn current_favorites(controller: &ViewerController) -> Option<(PathBuf, i32, i32, Vec<i32>)> {
    let (path, page_index, page_count) = {
        let state = controller.runtime.state.borrow();
        (state.path.clone()?, state.page_index, state.page_count)
    };
    let favorites = crate::session::load_document_view(&path)
        .map(|view| view.favorite_pages)
        .unwrap_or_default();
    Some((path, page_index, page_count, favorites))
}

/// A página atual já é favorita? (rótulo dinâmico nos menus)
pub(crate) fn current_page_is_favorite(controller: &ViewerController) -> bool {
    current_favorites(controller)
        .is_some_and(|(_, page_index, _, favorites)| favorites.contains(&page_index))
}

fn save_favorites(controller: &ViewerController, path: &Path, favorites: &[i32]) -> bool {
    match crate::session::try_set_favorites(path, favorites) {
        Ok(()) => true,
        Err(_) => {
            controller.show_toast(&tr("Could not save the favorite page for this document."));
            false
        }
    }
}

/// Favorita a página atual deste documento — ou desfavorita,
/// se ela já estiver na lista.
pub(crate) fn toggle_favorite(controller: &ViewerController) {
    let Some((path, page_index, page_count, favorites)) = current_favorites(controller) else {
        return;
    };
    if page_count <= 0 {
        return;
    }
    let was_favorite = favorites.contains(&page_index);
    let updated = toggled_favorites(&favorites, page_index);
    if !save_favorites(controller, &path, &updated) {
        return;
    }
    if was_favorite {
        controller.show_status(&trf(
            "Favorite removed from page {page}.",
            &[("page", (page_index + 1).to_string())],
        ));
    } else {
        controller.show_status(&trf(
            "Page {page} favorited.",
            &[("page", (page_index + 1).to_string())],
        ));
    }
}

/// Vai para uma página favoritada específica (item do menu).
pub(crate) fn go_to_favorite_page(controller: &ViewerController, page_index: i32) {
    let page_count = controller.runtime.state.borrow().page_count;
    if page_count <= 0 {
        return;
    }
    let target = page_index.clamp(0, page_count - 1);
    controller.navigate_to(target);
    controller.show_status(&trf(
        "Back to favorite page {page}.",
        &[("page", (target + 1).to_string())],
    ));
}

/// Shift+B: próxima favorita depois da página atual.
pub(crate) fn go_to_next_favorite(controller: &ViewerController) {
    let Some((_path, page_index, page_count, favorites)) = current_favorites(controller) else {
        return;
    };
    let Some(target) = next_favorite(&favorites, page_index) else {
        controller.show_toast(&tr("No favorite page in this document yet."));
        return;
    };
    if page_count <= 0 {
        return;
    }
    go_to_favorite_page(controller, target);
}

/// Remove uma página da lista (× ao lado do item do menu).
pub(crate) fn remove_favorite(controller: &ViewerController, page_index: i32) {
    let Some((path, _current, _count, favorites)) = current_favorites(controller) else {
        return;
    };
    let updated: Vec<i32> = favorites
        .into_iter()
        .filter(|page| *page != page_index)
        .collect();
    if save_favorites(controller, &path, &updated) {
        controller.show_status(&trf(
            "Favorite removed from page {page}.",
            &[("page", (page_index + 1).to_string())],
        ));
    }
}

/// Grupo Favoritos: favoritar/desfavoritar a atual e a lista
/// das páginas favoritadas do documento ativo, refeita a cada
/// abertura do menu (como os recentes). Clicar numa página
/// leva a ela; o × ao lado remove da lista sem fechar o menu.
pub(crate) fn build_favoritos_group(
    ctx: &MenuContext,
    menu_shortcuts: &HashMap<String, String>,
) -> (gtk::Box, Rc<dyn Fn()>) {
    let favoritos_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let tab_manager = ctx.tab_manager.clone();
    let shortcut = menu_shortcuts.get("set_bookmark").cloned();
    let refresh_box = favoritos_box.clone();
    let refresh: Rc<dyn Fn()> = Rc::new(move || {
        while let Some(child) = refresh_box.first_child() {
            refresh_box.remove(&child);
        }
        let controller = active_controller(&tab_manager);
        let has_document = controller
            .as_ref()
            .is_some_and(|c| c.runtime.state.borrow().path.is_some());
        let current = controller.as_ref().and_then(|c| current_favorites(c));
        let favorites = current
            .as_ref()
            .map(|(_, _, _, favorites)| favorites.clone())
            .unwrap_or_default();
        // Rótulo e estrela acompanham o estado da página atual:
        // não favoritada convida a favoritar (estrela vazia);
        // favoritada oferece desfavoritar (estrela cheia).
        let is_favorite = current
            .as_ref()
            .is_some_and(|(_, page_index, _, favorites)| favorites.contains(page_index));
        let toggle_manager = tab_manager.clone();
        let toggle_item = append_menu_item_full(
            &refresh_box,
            Some(if is_favorite {
                "bigpdfview-star-symbolic"
            } else {
                "bigpdfview-star-outline-symbolic"
            }),
            &if is_favorite {
                tr("Unfavorite this page")
            } else {
                tr("Favorite this page")
            },
            shortcut.as_deref(),
            move || {
                if let Some(controller) = active_controller(&toggle_manager) {
                    toggle_favorite(&controller);
                }
            },
        );
        toggle_item.set_sensitive(has_document);
        append_menu_separator(&refresh_box);
        if favorites.is_empty() {
            let empty = append_menu_item_full(
                &refresh_box,
                Some("bigpdfview-star-arrow-symbolic"),
                &tr("No favorite pages yet"),
                None,
                || {},
            );
            empty.set_sensitive(false);
            return;
        }
        for page in favorites {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            let go_manager = tab_manager.clone();
            let go_item = append_menu_item_full(
                &row,
                Some("bigpdfview-star-arrow-symbolic"),
                &trf("Page {page}", &[("page", (page + 1).to_string())]),
                None,
                move || {
                    if let Some(controller) = active_controller(&go_manager) {
                        go_to_favorite_page(&controller, page);
                    }
                },
            );
            go_item.set_hexpand(true);
            let remove = crate::ui_helpers::small_close_button(&tr("Remove from favorites"));
            remove.set_valign(gtk::Align::Center);
            let remove_manager = tab_manager.clone();
            let row_weak = row.downgrade();
            let box_weak = refresh_box.downgrade();
            remove.connect_clicked(move |_| {
                if let Some(controller) = active_controller(&remove_manager) {
                    remove_favorite(&controller, page);
                }
                // Some só a linha clicada, sem fechar o menu; a
                // lista inteira é refeita na próxima abertura.
                if let (Some(row), Some(parent)) = (row_weak.upgrade(), box_weak.upgrade()) {
                    parent.remove(&row);
                }
            });
            row.append(&remove);
            refresh_box.append(&row);
        }
    });
    ctx.menu_popover.connect_show({
        let refresh = refresh.clone();
        move |_| refresh()
    });
    refresh();
    (favoritos_box, refresh)
}

#[cfg(test)]
mod tests {
    use super::{next_favorite, toggled_favorites};

    #[test]
    fn toggling_adds_sorted_and_removes() {
        assert_eq!(toggled_favorites(&[], 4), vec![4]);
        assert_eq!(toggled_favorites(&[4, 9], 7), vec![4, 7, 9]);
        assert_eq!(toggled_favorites(&[4, 7, 9], 7), vec![4, 9]);
        assert_eq!(toggled_favorites(&[4], 4), Vec::<i32>::new());
    }

    #[test]
    fn next_favorite_advances_and_wraps() {
        assert_eq!(next_favorite(&[], 3), None);
        assert_eq!(next_favorite(&[4], 0), Some(4));
        assert_eq!(next_favorite(&[4], 4), Some(4));
        assert_eq!(next_favorite(&[4, 9, 12], 4), Some(9));
        assert_eq!(next_favorite(&[4, 9, 12], 10), Some(12));
        assert_eq!(next_favorite(&[4, 9, 12], 12), Some(4));
    }
}
