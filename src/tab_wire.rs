//! Ligação dos eventos de uma aba: despacho/página, rolagem,
//! teclado e botões da barra.

use std::cell::RefCell;
use std::rc::Rc;

use gtk4 as gtk;
use gtk4::prelude::*;
use libadwaita as adw;

use crate::app::ViewerController;
use crate::document_actions::{show_open_dialog, OpenDocumentContext};
use crate::keyboard::KeyAction;
use crate::session::last_directory_for_home_path;
use crate::viewer_state::LayoutMode;

use crate::tab_build::TabWidgetsParts;

/// Acorde por evento, OCR/abertura, foco, desenho e resolução.
pub(crate) fn wire_dispatch_and_page(controller: &Rc<ViewerController>, widgets: &TabWidgetsParts) {
    let ocr_banner_button = widgets.ocr_banner_button.clone();
    let opening_cancel_button = widgets.opening_cancel_button.clone();
    let ocr_banner_dismiss = widgets.ocr_banner_dismiss.clone();
    let drawing_area = widgets.drawing_area.clone();
    let zoom_menu_box = widgets.zoom_menu_box.clone();
    *controller.runtime.weak_self.borrow_mut() = Rc::downgrade(controller);
    // Acorde por evento: serviço Poppler e impressão chamam este
    // tratador na thread da interface quando uma resposta desta aba
    // chega — sem poll. O tratador vive enquanto o controlador viver.
    {
        let weak = Rc::downgrade(controller);
        let token = crate::ui_dispatch::register(Rc::new(move || match weak.upgrade() {
            Some(controller) => {
                controller.drain_events();
                true
            }
            None => false,
        }));
        controller.runtime.dispatch_token.set(token);
    }
    controller.register_as_owner();
    // Uso diário: arrastar seleciona texto, clique segue link,
    // banner de OCR reconhece/cancela/dispensa.
    crate::page_interaction::install(controller);
    {
        let weak = Rc::downgrade(controller);
        ocr_banner_button.connect_clicked(move |_| {
            if let Some(controller) = weak.upgrade() {
                crate::ocr_ui::banner_button_clicked(&controller);
            }
        });
        let weak = Rc::downgrade(controller);
        opening_cancel_button.connect_clicked(move |_| {
            if let Some(controller) = weak.upgrade() {
                crate::open_flow::cancel_opening(&controller);
            }
        });
        let weak = Rc::downgrade(controller);
        ocr_banner_dismiss.connect_clicked(move |_| {
            if let Some(controller) = weak.upgrade() {
                crate::ocr_ui::banner_dismiss_clicked(&controller);
            }
        });
    }

    // Clicking the page must give the canvas keyboard focus: a focusable
    // DrawingArea only takes focus on click while nothing else has it, so
    // after using a toolbar button the shortcuts (PageDown, +, ...) went
    // dead until the user clicked somewhere else. An explicit grab_focus()
    // is needed (focus-on-click alone does not focus this widget), but
    // focusing the huge canvas makes the ScrolledWindow scroll it to
    // "reveal" the focused widget, jumping the view a page back — so the
    // scroll position is saved and restored around the focus grab.
    let focus_click = gtk::GestureClick::new();
    // Listen to every button: the default only reports the primary
    // button, so a secondary click never reached this handler.
    focus_click.set_button(0);
    let focus_area = drawing_area.clone();
    let focus_scrolled = controller.widgets.scrolled.clone();
    let focus_click_controller = Rc::downgrade(controller);
    focus_click.connect_pressed(move |_, _, _, _| {
        let value = focus_scrolled.vadjustment().value();
        focus_area.grab_focus();
        if let Some(controller) = focus_click_controller.upgrade() {
            controller.set_scroll_value_programmatic(value);
        } else {
            focus_scrolled.vadjustment().set_value(value);
        }
    });
    drawing_area.add_controller(focus_click);

    for percentage in [25, 50, 75, 100, 125, 150, 200, 300, 400] {
        let scale = f64::from(percentage) / 100.0;
        let weak = Rc::downgrade(controller);
        let item = crate::main_menu::append_menu_item(
            &zoom_menu_box,
            &format!("{percentage}%"),
            move || {
                if let Some(controller) = weak.upgrade() {
                    controller.set_zoom(scale);
                }
            },
        );
        // Guardado para a marca do percentual atual acompanhar
        // o zoom desta aba (sync_zoom_buttons).
        controller
            .widgets
            .zoom_preset_buttons
            .borrow_mut()
            .push((item, scale));
    }
    controller.sync_zoom_buttons();

    let draw_controller = Rc::downgrade(controller);
    drawing_area.set_paint_fn(Rc::new(move |snapshot, width, height| {
        if let Some(controller) = draw_controller.upgrade() {
            crate::page_paint::paint(&controller, snapshot, width, height);
        }
    }));

    // Resolução do monitor: a textura é renderizada nela
    // (zoom × scale_factor) para não borrar; mudar de monitor
    // pede a página de novo na resolução nova, com a textura
    // atual de prévia enquanto o render não chega.
    let scale_controller = Rc::downgrade(controller);
    drawing_area.connect_scale_factor_notify(move |area| {
        let Some(controller) = scale_controller.upgrade() else {
            return;
        };
        let factor = f64::from(area.scale_factor().max(1));
        if (controller.runtime.device_scale.get() - factor).abs() < f64::EPSILON {
            return;
        }
        controller.runtime.device_scale.set(factor);
        let (path, page_index, scale, rotation) = {
            let state = controller.runtime.state.borrow();
            (
                state.path.clone(),
                state.page_index,
                state.scale,
                state.rotation,
            )
        };
        if let Some(path) = path {
            controller.request_render(path, page_index, scale, rotation);
        } else {
            controller.widgets.area.queue_draw();
        }
    });
    controller
        .runtime
        .device_scale
        .set(f64::from(drawing_area.scale_factor().max(1)));
}

/// Teclas do canvas, rolagem (zoom com Ctrl, página do contínuo)
/// e reajuste fit ao redimensionar.
pub(crate) fn wire_scroll(controller: &Rc<ViewerController>) {
    let scroll_controller =
        gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
    // Captura no ScrolledWindow: com Ctrl, a roda é só zoom e o
    // evento para aqui, antes do controlador de rolagem do
    // próprio ScrolledWindow — na fase de bolha sobre o canvas,
    // a rolagem também acontecia junto (relato registrado).
    scroll_controller.set_propagation_phase(gtk::PropagationPhase::Capture);
    let scroll_zoom = Rc::downgrade(controller);
    scroll_controller.connect_scroll(move |scroll, delta_x, delta_y| {
        let _ = delta_x;
        let modifiers = scroll.current_event_state();
        let direction = crate::navigation::scroll_zoom_direction(delta_y, modifiers);
        if direction != 0.0 {
            let Some(scroll_zoom) = scroll_zoom.upgrade() else {
                return gtk::glib::Propagation::Proceed;
            };
            // Delta bruto: frações da roda suave acumulam no
            // gesto em vez de cada uma virar passo cheio.
            scroll_zoom.queue_wheel_zoom(delta_y);
            return gtk::glib::Propagation::Stop;
        }

        gtk::glib::Propagation::Proceed
    });
    controller
        .widgets
        .scrolled
        .add_controller(scroll_controller);

    let continuous_sync_controller = Rc::downgrade(controller);
    controller
        .widgets
        .scrolled
        .vadjustment()
        .connect_value_changed(move |adjustment| {
            let Some(controller) = continuous_sync_controller.upgrade() else {
                return;
            };
            // Code positioning the scroll (explicit navigation, fit,
            // layout switch) is not the user scrolling.
            if controller.runtime.suppress_scroll_sync.get()
                || controller.runtime.first_page_pending.get()
                || controller.runtime.zoom_pending_target.borrow().is_some()
            {
                // Gesto de zoom da roda: a rolagem está ancorada na
                // prévia; derivar a página aqui usaria a escala
                // assentada velha, trocaria a página e pediria
                // render no zoom antigo — branco e pulo.
                // Abertura/restauração ainda posicionando: posição
                // transitória não é rolagem do usuário e não pode
                // sobrescrever a página restaurada.
                return;
            }
            let target_page = {
                let scale = {
                    let state = controller.runtime.state.borrow();
                    if state.layout_mode != LayoutMode::Continuous
                        || state.page_count <= 0
                        || (state.page_height_points <= 0.0 && state.page_sizes.is_empty())
                    {
                        return;
                    }
                    state.scale
                };
                // Geometria em cache: derivar a página da rolagem
                // não recalcula os topos de todas as páginas.
                controller
                    .continuous_geometry(scale)
                    .page_at_offset(adjustment.value(), adjustment.page_size())
            };
            // Derive the current page from the scroll position. This
            // must never reposition the scroll (the old code called
            // explicit navigation here, jumping half a viewport at
            // every page crossing and killing kinetic scroll).
            crate::rendering::sync_current_page_from_scroll(&controller, target_page);
        });

    // Modo fit persistente: quando a área visível muda de tamanho
    // (janela redimensionada, painel aberto/fechado), a
    // página reajusta. O page_size dos ajustes é o tamanho do
    // viewport; debounce de 300 ms para não renderizar a cada pixel
    // do arrasto da borda nem reajustar a página no meio de um
    // arrasto lento do divisor (a página pulando de escala no
    // meio do gesto fazia a tela tremer — relato registrado).
    let refit_generation = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    for adjustment in [
        controller.widgets.scrolled.vadjustment(),
        controller.widgets.scrolled.hadjustment(),
    ] {
        let refit_controller = Rc::downgrade(controller);
        let refit_generation = refit_generation.clone();
        adjustment.connect_page_size_notify(move |_| {
            let generation =
                refit_generation.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            let refit_controller = refit_controller.clone();
            let refit_generation = refit_generation.clone();
            gtk::glib::timeout_add_local(std::time::Duration::from_millis(300), move || {
                if refit_generation.load(std::sync::atomic::Ordering::Relaxed) != generation {
                    return gtk::glib::ControlFlow::Break;
                }
                // Divisor sendo arrastado: espera soltar. O
                // debounce sozinho não basta num arrasto lento
                // com pausas — a página reajustava no meio do
                // gesto e a tela tremia (relato registrado).
                if crate::sidebar::divider_dragging() {
                    return gtk::glib::ControlFlow::Continue;
                }
                if let Some(controller) = refit_controller.upgrade() {
                    if crate::navigation::refit_if_needed(
                        &controller,
                        crate::navigation::RefitAnchor::PreservePoint,
                    ) {
                        controller.notify_state_changed();
                    }
                }
                gtk::glib::ControlFlow::Break
            });
        });
    }
}

/// Atalhos de leitura do canvas.
pub(crate) fn wire_keyboard(
    controller: &Rc<ViewerController>,
    window: &adw::ApplicationWindow,
    app: &adw::Application,
    tab_manager: &Rc<RefCell<crate::document_tabs::DocumentTabManager>>,
) {
    let window = window.clone();
    let app = app.clone();
    let tab_manager = tab_manager.clone();
    let key_controller = gtk::EventControllerKey::new();
    let input_controller = key_controller.clone();
    controller.widgets.area.add_controller(key_controller);
    let keyboard_controller = Rc::downgrade(controller);
    let last_directory = last_directory_for_home_path();
    let open_window = window.clone();
    let open_app = app.clone();
    let open_tab_manager = tab_manager.clone();
    input_controller.connect_key_pressed(move |_, keyval, _, state| {
        let Some(keyboard_controller) = keyboard_controller.upgrade() else {
            return gtk::glib::Propagation::Proceed;
        };
        let key_name = keyval.name().unwrap_or_default();
        // Configurações em memória: nenhuma leitura de disco por tecla.
        let action = crate::session::with_current_app_settings(|settings| {
            crate::keyboard::resolve_key_action_with_settings(&key_name, state.bits(), settings)
        });
        if let Some(action @ (KeyAction::OpenFile | KeyAction::OpenFolder)) = action {
            let open_context = OpenDocumentContext {
                poppler: keyboard_controller.services.poppler.clone(),
                printer: keyboard_controller.services.printer.clone(),
                app: open_app.clone(),
                window: open_window.clone(),
                tab_manager: open_tab_manager.clone(),
                title_label: keyboard_controller.chrome.title.clone(),
                print_button: keyboard_controller.chrome.print_button.clone(),
                toolbar_host: keyboard_controller.chrome.toolbar_host.clone(),
                search_host: keyboard_controller.chrome.search_host.clone(),
                toast_overlay: keyboard_controller.chrome.toast_overlay.clone(),
            };
            if action == KeyAction::OpenFolder {
                crate::open_folder::show_open_folder_dialog(open_context, last_directory.clone());
                return gtk::glib::Propagation::Stop;
            }
            show_open_dialog(
                open_context,
                Some(keyboard_controller.clone()),
                last_directory.clone(),
            );
            return gtk::glib::Propagation::Stop;
        }
        if let Some(action) = action {
            keyboard_controller.handle_key_action(action);
            return gtk::glib::Propagation::Stop;
        }
        gtk::glib::Propagation::Proceed
    });
}

/// Botões da barra e da busca.
pub(crate) fn wire_toolbar_buttons(controller: &Rc<ViewerController>, widgets: &TabWidgetsParts) {
    wire_navigation_buttons(controller, widgets);
    wire_search_buttons(controller, widgets);
    wire_view_buttons(controller, widgets);
}

/// Primeira/anterior/próxima/última, página digitada e zoom +/−.
pub(crate) fn wire_navigation_buttons(
    controller: &Rc<ViewerController>,
    widgets: &TabWidgetsParts,
) {
    let first_page_button = widgets.first_page_button.clone();
    let last_page_button = widgets.last_page_button.clone();
    // Tooltip acompanha a tecla configurada: remapear nas
    // Configurações atualiza sem reiniciar.
    {
        let first = first_page_button.clone();
        let last = last_page_button.clone();
        let mirror = widgets.mirror_button.clone();
        controller.subscribe_shortcut_settings_changes(move |shortcuts| {
            let (first_tooltip, last_tooltip) =
                crate::tab_toolbar::first_last_page_tooltips(shortcuts);
            first.set_tooltip_text(Some(&first_tooltip));
            last.set_tooltip_text(Some(&last_tooltip));
            mirror.set_tooltip_text(Some(&crate::tab_toolbar::mirror_page_tooltip(shortcuts)));
        });
    }
    let first_controller = Rc::downgrade(controller);
    first_page_button.connect_clicked(move |_| {
        if let Some(controller) = first_controller.upgrade() {
            controller.handle_key_action(crate::keyboard::KeyAction::FirstPage);
        }
    });
    let last_controller = Rc::downgrade(controller);
    last_page_button.connect_clicked(move |_| {
        if let Some(controller) = last_controller.upgrade() {
            controller.handle_key_action(crate::keyboard::KeyAction::LastPage);
        }
    });
    let previous_button = widgets.previous_button.clone();
    let next_button = widgets.next_button.clone();
    let zoom_out = widgets.zoom_out.clone();
    let zoom_in = widgets.zoom_in.clone();
    let previous_controller = Rc::downgrade(controller);
    previous_button.connect_clicked(move |_| {
        let Some(previous_controller) = previous_controller.upgrade() else {
            return;
        };
        let page = previous_controller.runtime.state.borrow().page_index - 1;
        previous_controller.navigate_to(page);
    });

    let next_controller = Rc::downgrade(controller);
    next_button.connect_clicked(move |_| {
        let Some(next_controller) = next_controller.upgrade() else {
            return;
        };
        let page = next_controller.runtime.state.borrow().page_index + 1;
        next_controller.navigate_to(page);
    });
    let page_entry = controller.widgets.page_entry.clone();
    let page_keys_controller = Rc::downgrade(controller);
    let page_keys = gtk::EventControllerKey::new();
    page_keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    page_keys.connect_key_pressed(move |_, keyval, _, _| {
        let Some(controller) = page_keys_controller.upgrade() else {
            return gtk::glib::Propagation::Proceed;
        };
        match keyval {
            gtk::gdk::Key::Return | gtk::gdk::Key::KP_Enter | gtk::gdk::Key::ISO_Enter => {
                controller.jump_to_typed_page();
                gtk::glib::Propagation::Stop
            }
            gtk::gdk::Key::Escape => {
                controller.cancel_typed_page();
                gtk::glib::Propagation::Stop
            }
            _ => gtk::glib::Propagation::Proceed,
        }
    });
    page_entry.add_controller(page_keys);
    let zoom_out_controller = Rc::downgrade(controller);
    zoom_out.connect_clicked(move |_| {
        let Some(zoom_out_controller) = zoom_out_controller.upgrade() else {
            return;
        };
        zoom_out_controller.change_zoom(-crate::session::ZOOM_STEP);
    });
    let zoom_in_controller = Rc::downgrade(controller);
    zoom_in.connect_clicked(move |_| {
        let Some(zoom_in_controller) = zoom_in_controller.upgrade() else {
            return;
        };
        zoom_in_controller.change_zoom(crate::session::ZOOM_STEP);
    });
}

/// Busca: abrir/fechar, opções, ocorrências e digitação.
pub(crate) fn wire_search_buttons(controller: &Rc<ViewerController>, widgets: &TabWidgetsParts) {
    let search_button = widgets.search_button.clone();
    let search_case_sensitive = widgets.search_case_sensitive.clone();
    let search_whole_words = widgets.search_whole_words.clone();
    let search_highlight_all = widgets.search_highlight_all.clone();
    let search_open_button = widgets.search_open_button.clone();
    let close_search_button = widgets.close_search_button.clone();
    let prev_match = widgets.prev_match.clone();
    let next_match = widgets.next_match.clone();
    let search_controller = Rc::downgrade(controller);
    search_button.connect_clicked(move |_| {
        if let Some(search_controller) = search_controller.upgrade() {
            search_controller.search_current_page();
        }
    });
    let case_search_controller = Rc::downgrade(controller);
    search_case_sensitive.connect_toggled(move |_| {
        if let Some(controller) = case_search_controller.upgrade() {
            if !controller.widgets.search_entry.text().trim().is_empty() {
                // B23: debounced — rapid toggles run one search.
                controller.search_current_page_debounced();
            }
        }
    });
    let whole_word_controller = Rc::downgrade(controller);
    search_whole_words.connect_toggled(move |_| {
        if let Some(controller) = whole_word_controller.upgrade() {
            if !controller.widgets.search_entry.text().trim().is_empty() {
                // B23: debounced — rapid toggles run one search.
                controller.search_current_page_debounced();
            }
        }
    });
    let highlight_all_controller = Rc::downgrade(controller);
    search_highlight_all.connect_toggled(move |button| {
        if let Some(controller) = highlight_all_controller.upgrade() {
            controller.runtime.state.borrow_mut().search_highlight_all = button.is_active();
            controller.refresh_search_highlights();
        }
    });
    let open_search_controller = Rc::downgrade(controller);
    search_open_button.connect_clicked(move |_| {
        if let Some(open_search_controller) = open_search_controller.upgrade() {
            open_search_controller.show_search();
        }
    });
    let close_search_controller = Rc::downgrade(controller);
    close_search_button.connect_clicked(move |_| {
        if let Some(close_search_controller) = close_search_controller.upgrade() {
            close_search_controller.hide_search();
        }
    });
    let previous_match_controller = Rc::downgrade(controller);
    prev_match.connect_clicked(move |_| {
        if let Some(previous_match_controller) = previous_match_controller.upgrade() {
            previous_match_controller.search_previous_match();
        }
    });
    let next_match_controller = Rc::downgrade(controller);
    next_match.connect_clicked(move |_| {
        if let Some(next_match_controller) = next_match_controller.upgrade() {
            next_match_controller.search_next_match();
        }
    });
    // Busca ao digitar (com debounce, como os toggles).
    let search_changed_controller = Rc::downgrade(controller);
    controller
        .widgets
        .search_entry
        .connect_changed(move |entry| {
            if let Some(controller) = search_changed_controller.upgrade() {
                if controller.widgets.search_bar.is_visible() && !entry.text().trim().is_empty() {
                    controller.search_current_page_debounced();
                }
            }
        });
    // Enter anda para a próxima ocorrência e Shift+Enter para a
    // anterior (circulando), sem refazer a busca. Shift+Enter é
    // capturado antes do campo para não virar um Enter comum;
    // Enter comum chega pelo activate do campo.
    let search_shift_enter_controller = Rc::downgrade(controller);
    let search_keys = gtk::EventControllerKey::new();
    search_keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    search_keys.connect_key_pressed(move |_, keyval, _, state| {
        let is_enter = matches!(
            keyval,
            gtk::gdk::Key::Return | gtk::gdk::Key::KP_Enter | gtk::gdk::Key::ISO_Enter
        );
        if is_enter && state.contains(gtk::gdk::ModifierType::SHIFT_MASK) {
            if let Some(controller) = search_shift_enter_controller.upgrade() {
                controller.search_enter(true);
            }
            return gtk::glib::Propagation::Stop;
        }
        gtk::glib::Propagation::Proceed
    });
    controller.widgets.search_entry.add_controller(search_keys);
    let search_activate_controller = Rc::downgrade(controller);
    controller.widgets.search_entry.connect_activate(move |_| {
        if let Some(search_activate_controller) = search_activate_controller.upgrade() {
            search_activate_controller.search_enter(false);
        }
    });
}

/// Ajustar largura/página, layout e rotação.
pub(crate) fn wire_view_buttons(controller: &Rc<ViewerController>, widgets: &TabWidgetsParts) {
    let fit_width = widgets.fit_width.clone();
    let fit_page = widgets.fit_page.clone();
    let layout_toggle = widgets.layout_toggle.clone();
    let rotate_left = widgets.rotate_left.clone();
    let rotate_right = widgets.rotate_right.clone();
    let fit_controller = Rc::downgrade(controller);
    fit_width.connect_clicked(move |_| {
        if let Some(fit_controller) = fit_controller.upgrade() {
            fit_controller.fit_width();
        }
    });
    let fit_page_controller = Rc::downgrade(controller);
    fit_page.connect_clicked(move |_| {
        if let Some(fit_page_controller) = fit_page_controller.upgrade() {
            fit_page_controller.fit_page();
        }
    });
    let layout_controller = Rc::downgrade(controller);
    layout_toggle.connect_clicked(move |_| {
        let Some(layout_controller) = layout_controller.upgrade() else {
            return;
        };
        // The unified switch resizes the canvas, positions the scroll and
        // renders the pages that become visible (B7, B49).
        let next_mode = layout_controller
            .runtime
            .state
            .borrow()
            .layout_mode
            .toggle();
        layout_controller.set_layout_mode(next_mode);
    });
    let rotate_left_controller = Rc::downgrade(controller);
    rotate_left.connect_clicked(move |_| {
        if let Some(rotate_left_controller) = rotate_left_controller.upgrade() {
            rotate_left_controller.rotate_page(-90);
        }
    });
    let rotate_right_controller = Rc::downgrade(controller);
    rotate_right.connect_clicked(move |_| {
        if let Some(rotate_right_controller) = rotate_right_controller.upgrade() {
            rotate_right_controller.rotate_page(90);
        }
    });
    let mirror_controller = Rc::downgrade(controller);
    widgets.mirror_button.connect_clicked(move |_| {
        if let Some(mirror_controller) = mirror_controller.upgrade() {
            mirror_controller.handle_key_action(crate::keyboard::KeyAction::ToggleMirror);
        }
    });

    // Pincel: clicar abre a barra sobreposta de círculos de
    // cor; escolher liga o modo naquela cor. Ao lado, limpar
    // marcas com confirmação.
    let highlight_controller = Rc::downgrade(controller);
    widgets.highlight_button.connect_clicked(move |button| {
        if let Some(controller) = highlight_controller.upgrade() {
            crate::text_highlight::show_brush_bar(&controller, button);
        }
    });
    let clear_controller = Rc::downgrade(controller);
    widgets.clear_marks_button.connect_clicked(move |_| {
        if let Some(controller) = clear_controller.upgrade() {
            crate::text_highlight::confirm_clear_all(&controller);
        }
    });

    // Sem poll: as respostas dos serviços acordam a interface por
    // evento (ui_dispatch) e cada aba drena a caixa dela.
}
