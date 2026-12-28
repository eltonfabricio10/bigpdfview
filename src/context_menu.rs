//! Menu de contexto no clique direito, por demanda: só mostra
//! o que cabe no contexto do clique, sem item desabilitado
//! ocupando espaço. Sobre link: abrir/copiar o link. Com
//! seleção: ações da seleção (copiar, marcar, ler em voz
//! alta, imprimir seleção). Sem seleção sobre a página: ações
//! da página enxutas (favoritar, copiar página como imagem,
//! imprimir a página onde o clique foi). Sem documento o menu
//! nem abre; no modo pincel o
//! botão direito é a borracha.

use std::rc::Rc;

use gtk4 as gtk;
use gtk4::prelude::*;

use crate::app::ViewerController;
use crate::i18n::{tr, trf};
use crate::main_menu::{append_menu_item_full, menu_popover};
use crate::page_ops::LinkTarget;

/// Instala o clique direito na área da página desta aba.
pub(crate) fn install(controller: &Rc<ViewerController>) {
    let gesture = gtk::GestureClick::new();
    gesture.set_button(3);
    let weak = Rc::downgrade(controller);
    gesture.connect_pressed(move |gesture, _, x, y| {
        let Some(controller) = weak.upgrade() else {
            return;
        };
        if controller.runtime.state.borrow().path.is_none() {
            return;
        }
        // No modo pincel o botão direito é a borracha.
        if controller.runtime.daily.borrow().brush_active {
            return;
        }
        gesture.set_state(gtk::EventSequenceState::Claimed);
        show(&controller, x, y);
    });
    controller.widgets.area.add_controller(gesture);
}

/// "Selecionar tudo da página" do clique direito: a página
/// onde o clique foi; fora de página, a atual.
fn append_select_page_item(controller: &Rc<ViewerController>, menu_box: &gtk::Box, x: f64, y: f64) {
    let page = crate::page_interaction::page_index_at_canvas(controller, (x, y))
        .unwrap_or_else(|| controller.runtime.state.borrow().page_index);
    let weak = Rc::downgrade(controller);
    append_menu_item_full(
        menu_box,
        Some("bigpdfview-text-select-symbolic"),
        &tr("Select all on page"),
        None,
        move || {
            if let Some(controller) = weak.upgrade() {
                crate::page_interaction::select_all_page(&controller, page);
            }
        },
    );
}

/// "Adicionar anotação aqui": balão nasce no ponto do clique,
/// guardado só no programa.
fn append_add_note_item(controller: &Rc<ViewerController>, menu_box: &gtk::Box, x: f64, y: f64) {
    let Some((page_index, point)) =
        crate::page_interaction::page_point_at_canvas(controller, (x, y))
    else {
        return;
    };
    let weak = Rc::downgrade(controller);
    append_menu_item_full(
        menu_box,
        Some("bigpdfview-info-circle-symbolic"),
        &tr("Add note here"),
        None,
        move || {
            if let Some(controller) = weak.upgrade() {
                crate::note::show_editor(&controller, (x, y), page_index, point, None);
            }
        },
    );
}

fn show(controller: &Rc<ViewerController>, x: f64, y: f64) {
    let shortcuts = crate::session::current_app_settings().shortcuts;
    let key = |action: &str| shortcuts.get(action).map(String::as_str);
    let has_selection = controller
        .runtime
        .daily
        .borrow()
        .selection
        .as_ref()
        .is_some_and(|selection| !selection.is_click());
    let link = crate::page_interaction::link_at_canvas(controller, (x, y));

    let menu_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
    menu_box.set_margin_start(6);
    menu_box.set_margin_end(6);
    menu_box.set_margin_top(6);
    menu_box.set_margin_bottom(6);
    menu_box.set_size_request(280, -1);

    if let Some(target) = link {
        // Contexto link: abrir (externo confirma, como no
        // clique) e copiar o endereço quando ele existe.
        let weak = Rc::downgrade(controller);
        let open_target = target.clone();
        let label = match &target {
            LinkTarget::External(_) => tr("Open link"),
            LinkTarget::Internal(page) => {
                trf("Go to page {page}", &[("page", (page + 1).to_string())])
            }
        };
        append_menu_item_full(
            &menu_box,
            Some("bigpdfview-corner-up-right-symbolic"),
            &label,
            None,
            move || {
                if let Some(controller) = weak.upgrade() {
                    crate::page_interaction::activate_link(&controller, open_target.clone());
                }
            },
        );
        if let LinkTarget::External(uri) = target {
            let weak = Rc::downgrade(controller);
            append_menu_item_full(
                &menu_box,
                Some("bigpdfview-copy-symbolic"),
                &tr("Copy link"),
                None,
                move || {
                    if let Some(controller) = weak.upgrade() {
                        crate::page_interaction::copy_link_address(&controller, &uri);
                    }
                },
            );
        }
    } else if has_selection {
        // Contexto seleção: ações do trecho e selecionar tudo
        // da página onde o clique foi (no menu normal e no
        // Ctrl+A, selecionar tudo é o documento inteiro).
        append_select_page_item(controller, &menu_box, x, y);
        append_add_note_item(controller, &menu_box, x, y);
        let weak = Rc::downgrade(controller);
        append_menu_item_full(
            &menu_box,
            Some("bigpdfview-copy-symbolic"),
            &tr("Copy text"),
            Some("Ctrl+C"),
            move || {
                if let Some(controller) = weak.upgrade() {
                    crate::page_interaction::copy_selection(&controller);
                }
            },
        );
        let weak = Rc::downgrade(controller);
        append_menu_item_full(
            &menu_box,
            Some("bigpdfview-highlight-symbolic"),
            &tr("Mark text"),
            key("mark_text"),
            move || {
                if let Some(controller) = weak.upgrade() {
                    crate::text_highlight::toggle_selection(
                        &controller,
                        crate::text_highlight::current_color(),
                    );
                }
            },
        );
        let weak = Rc::downgrade(controller);
        append_menu_item_full(
            &menu_box,
            Some("audio-volume-high-symbolic"),
            &tr("Read aloud"),
            None,
            move || {
                if let Some(controller) = weak.upgrade() {
                    crate::speech::read_selection_aloud(&controller);
                }
            },
        );
        let weak = Rc::downgrade(controller);
        append_menu_item_full(
            &menu_box,
            Some("bigpdfview-printer-symbolic"),
            &tr("Print selection"),
            None,
            move || {
                if let Some(controller) = weak.upgrade() {
                    crate::print_selection::print_selection(&controller);
                }
            },
        );
    } else {
        // Contexto página: enxuto, o resto mora nos menus.
        append_select_page_item(controller, &menu_box, x, y);
        append_add_note_item(controller, &menu_box, x, y);
        let is_favorite = crate::bookmark::current_page_is_favorite(controller);
        let weak = Rc::downgrade(controller);
        append_menu_item_full(
            &menu_box,
            Some(if is_favorite {
                "bigpdfview-star-symbolic"
            } else {
                "bigpdfview-star-outline-symbolic"
            }),
            &if is_favorite {
                tr("Unfavorite page")
            } else {
                tr("Favorite page")
            },
            key("set_bookmark"),
            move || {
                if let Some(controller) = weak.upgrade() {
                    crate::bookmark::toggle_favorite(&controller);
                }
            },
        );
        let weak = Rc::downgrade(controller);
        append_menu_item_full(
            &menu_box,
            Some("bigpdfview-copy-symbolic"),
            &tr("Copy page as image"),
            key("copy_page_image"),
            move || {
                if let Some(controller) = weak.upgrade() {
                    crate::export_ui::copy_page_image(&controller);
                }
            },
        );
        // Imprimir é da página onde o clique foi (pedido do
        // usuário): o diálogo abre com ela pré-selecionada, mesmo
        // que outra seja a página atual no contínuo/duas
        // páginas. Clique fora de página (vão/margem) abre o
        // diálogo normal. Os outros itens não mudam.
        let clicked_page = crate::page_interaction::page_index_at_canvas(controller, (x, y));
        let print_label = match clicked_page {
            Some(page) => trf("Print page {page}", &[("page", (page + 1).to_string())]),
            None => tr("Print"),
        };
        let weak = Rc::downgrade(controller);
        append_menu_item_full(
            &menu_box,
            Some("bigpdfview-printer-symbolic"),
            &print_label,
            key("print"),
            move || {
                if let Some(controller) = weak.upgrade() {
                    match clicked_page {
                        Some(page) => controller.submit_print_page(page),
                        None => controller.submit_print(),
                    }
                }
            },
        );
    }

    let popover = menu_popover(&menu_box);
    popover.set_parent(&controller.widgets.area);
    popover.set_pointing_to(Some(&gtk::gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
    popover.set_has_arrow(false);
    // Fecha e desparenta: popover de clique direito não fica
    // pendurado na área depois de fechar.
    popover.connect_closed(|popover| popover.unparent());
    popover.popup();
}
