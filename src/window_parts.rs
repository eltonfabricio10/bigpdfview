//! Peças da janela principal: casca (header/hosts/notebook),
//! restauração da sessão de abas, layout com painéis, estado
//! vazio, arrastar-e-soltar e atalhos da janela inteira.
//! `window::build_ui` só orquestra a ordem de montagem.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

use gtk4 as gtk;
use gtk4::prelude::*;
use libadwaita as adw;

use crate::document_actions::{
    open_document_in_new_tab, open_document_in_new_tab_restoring, open_paths_with_feedback,
    show_open_dialog, split_dropped_paths, OpenDocumentContext,
};
use crate::document_tabs::DocumentTabManager;
use crate::i18n::{ntr, tr, trf};
use crate::keyboard::KeyAction;
use crate::recent_documents::confirm_clear_recent_documents;
use crate::session::{
    last_directory_for_home_path, last_window_geometry_for_home_path,
    last_window_state_for_home_path, load_recent_documents, newest_valid_recent_document,
    remember_window_geometry, should_resume_last_document,
};
use crate::ui_helpers::action_button;
use crate::window::active_controller;

/// Casca da janela: tudo que existe antes do primeiro documento.
pub(crate) struct WindowChromeParts {
    pub(crate) window: adw::ApplicationWindow,
    pub(crate) shell: gtk::Box,
    pub(crate) hamburger_button: gtk::MenuButton,
    pub(crate) menu_box: gtk::Box,
    pub(crate) menu_popover: gtk::Popover,
    pub(crate) header: gtk::HeaderBar,
    pub(crate) title: gtk::Label,
    pub(crate) open_button: gtk::Button,
    pub(crate) print_button: gtk::Button,
    pub(crate) toolbar_host: gtk::Box,
    pub(crate) search_host: gtk::Box,
    pub(crate) last_directory: Option<PathBuf>,
    pub(crate) toast_overlay: adw::ToastOverlay,
    pub(crate) notebook: gtk::Notebook,
    pub(crate) tab_strip: gtk::Box,
    pub(crate) tab_manager: Rc<RefCell<DocumentTabManager>>,
}

/// Abas arredondadas originais (o desenho estilo navegador
/// não deu certo — decisão de produto, volta como estava),
/// instalado uma vez. Mantidos do pacote da Nova aba: botão
/// de nova aba com hover de fundo, hover de fundo na aba
/// inativa, linha fina azul embaixo da ativa e aba mais baixa.
/// A linha é sombra interna de 2px, não borda: a do tema
/// somava com a borda e virava uma faixa grossa.
///
/// Geometria igual em todos os estados, para trocar de aba
/// não tremer: mesma margem, mesmo padding e mesma borda de
/// baixo transparente de 2px em toda aba. Só a cor muda;
/// nenhum tamanho muda. Cores do tema, claro e escuro.
fn install_tab_css() {
    thread_local! {
        static INSTALLED: Cell<bool> = const { Cell::new(false) };
    }
    INSTALLED.with(|installed| {
        if installed.replace(true) {
            return;
        }
        let provider = gtk::CssProvider::new();
        provider.load_from_string(
            ".bigpdfview-tab-strip { padding: 1px 4px 0 4px; } \
             .bigpdfview-tab-strip box.bigpdfview-tab { \
               min-height: 18px; padding: 1px 3px 1px 8px; \
               margin: 2px 2px 0 2px; \
               border: 1px solid transparent; \
               border-bottom: 2px solid transparent; \
               border-radius: 7px 7px 0 0; \
               background-color: transparent; box-shadow: none; \
               font-weight: normal; } \
             .bigpdfview-tab-strip box.bigpdfview-tab:hover { \
               background-color: alpha(@window_fg_color, 0.08); } \
             .bigpdfview-tab-strip box.bigpdfview-tab.bigpdfview-tab-active { \
               background-color: alpha(@window_fg_color, 0.10); \
               box-shadow: inset 0 -2px @accent_bg_color; } \
             .bigpdfview-tab-strip box.bigpdfview-tab.bigpdfview-tab-active:hover { \
               background-color: alpha(@window_fg_color, 0.13); } \
             .bigpdfview-tab-strip button.bigpdfview-new-tab-button, \
             .bigpdfview-tab-strip button.bigpdfview-tab-nav-button { \
               min-width: 22px; min-height: 22px; padding: 2px; \
               background-color: transparent; \
               border: none; box-shadow: none; \
               border-radius: 9999px; } \
             .bigpdfview-tab-strip button.bigpdfview-new-tab-button:hover, \
             .bigpdfview-tab-strip button.bigpdfview-tab-nav-button:hover { \
               background-color: alpha(@window_fg_color, 0.10); } \
             .bigpdfview-tab-strip button.bigpdfview-new-tab-button:active, \
             .bigpdfview-tab-strip button.bigpdfview-tab-nav-button:active { \
               background-color: alpha(@window_fg_color, 0.16); } \
             box.bigpdfview-sidebar-edge-tab { \
               background-color: @window_bg_color; \
               border: 1px solid alpha(@window_fg_color, 0.22); \
               box-shadow: none; } \
             box.bigpdfview-sidebar-edge-tab.left { \
               border-left: none; \
               border-radius: 0 7px 7px 0; } \
             box.bigpdfview-sidebar-edge-tab.right { \
               border-right: none; \
               border-radius: 7px 0 0 7px; } \
             box.bigpdfview-sidebar-edge-tab:hover { \
               background-color: mix(@window_bg_color, @window_fg_color, 0.14); \
               border-color: alpha(@window_fg_color, 0.34); } \
             box.bigpdfview-sidebar-edge-tab:active { \
               background-color: mix(@window_bg_color, @window_fg_color, 0.22); \
               border-color: alpha(@window_fg_color, 0.42); } \
             button.bigpdfview-sidebar-edge-toggle { \
               min-width: 20px; min-height: 36px; padding: 0; \
               background-color: transparent; \
               color: @window_fg_color; \
               border: none; \
               box-shadow: none; } \
             button.bigpdfview-sidebar-edge-toggle:hover, \
             button.bigpdfview-sidebar-edge-toggle:active { \
               background-color: transparent; }",
        );
        if let Some(display) = gtk::gdk::Display::default() {
            gtk::style_context_add_provider_for_display(
                &display,
                &provider,
                gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
        }
    });
}

pub(crate) fn build_chrome(app: &adw::Application) -> WindowChromeParts {
    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("BigPDFView")
        .default_width(1080)
        .default_height(760)
        .build();
    // Ícone da janela: no X11 vira o _NET_WM_ICON (barra de
    // tarefas/alt-tab); no Wayland o compositor usa o app id
    // para achar o .desktop, e o nome aqui não atrapalha. O
    // ícone oficial está no GResource e no tema instalado.
    window.set_icon_name(Some("io.bigpdfview.BigPDFView"));
    if let Some((width, height)) = last_window_geometry_for_home_path() {
        window.set_default_size(width, height);
        remember_window_geometry(width, height);
    } else {
        remember_window_geometry(1080, 760);
    }
    if last_window_state_for_home_path() == Some(true) {
        window.maximize();
    }

    let shell = gtk::Box::new(gtk::Orientation::Vertical, 0);

    let (hamburger_button, menu_box, menu_popover) = crate::main_menu::create_hamburger_button();
    let header = gtk::HeaderBar::new();
    let title = gtk::Label::new(Some("BigPDFView"));
    header.set_title_widget(Some(&title));
    // Ordem da barra de título (decisão de produto): hambúrguer
    // no início, colado nas ações, sem ícone oficial na barra
    // (o ícone da janela segue no set_icon_name acima, para
    // barra de tarefas/alt-tab), e imprimir separado dos
    // controles da janela —
    // ☰ abrir, miniaturas ··· imprimir | janela.
    // No modo de menu clássico o hambúrguer some e a barra
    // começa pelo abrir, sem buraco.
    header.pack_start(&hamburger_button);

    let open_button = action_button("bigpdfview-folder-open-symbolic", &tr("Open PDF"));
    header.pack_start(&open_button);
    // Sem botões de painéis laterais no header: expandir e
    // recolher ficam nas bordas das próprias barras (<< / >>) e
    // no menu Exibir.
    let print_button = action_button(
        "bigpdfview-printer-symbolic",
        &tr("Send the current PDF to the default printer"),
    );
    print_button.set_sensitive(false);
    // Respiro antes de minimizar/maximizar/fechar: imprimir é
    // ação do documento, não controle da janela.
    print_button.set_margin_end(8);
    header.pack_end(&print_button);

    let toolbar_host = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    let search_host = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    search_host.set_visible(false);

    let last_directory = last_directory_for_home_path();

    // Toasts por cima de tudo: feedback visível mesmo sem
    // documento, onde a barra de status não aparece.
    let toast_overlay = adw::ToastOverlay::new();

    let notebook = gtk::Notebook::new();
    install_tab_css();
    notebook.set_scrollable(true);
    notebook.set_show_border(false);
    notebook.set_show_tabs(false);
    notebook.set_tab_pos(gtk::PositionType::Top);
    notebook.set_hexpand(true);
    notebook.set_vexpand(true);

    let tab_manager = Rc::new(RefCell::new(DocumentTabManager::new(notebook.clone())));
    // Faixa de abas própria em largura total, acima das
    // miniaturas: dentro do Notebook ela ficava à direita da
    // barra de miniaturas, cuja largura é por documento, e
    // trocar de aba deslocava as abas junto (tremor relatado
    // pelo usuário). O + abre o seletor de PDF direto, ligado
    // em `build_empty_state`; a lista de abas fica no fim da
    // faixa, para trocar de documento sem caçar na faixa.
    let tab_list_button = crate::tab_list::build_tab_list_button(&tab_manager, &window);
    let tab_strip = tab_manager.borrow().install_tab_strip(&tab_list_button);
    WindowChromeParts {
        window,
        shell,
        hamburger_button,
        menu_box,
        menu_popover,
        header,
        title,
        open_button,
        print_button,
        toolbar_host,
        search_host,
        last_directory,
        toast_overlay,
        notebook,
        tab_strip,
        tab_manager,
    }
}

/// Restaura a sessão de abas: todas as abas da última vez, na
/// ordem, cada uma na página/zoom/largura guardados por
/// documento, com a ativa sendo a que estava ativa. Arquivo que
/// sumiu pula com toast, sem modal travando a abertura; aba
/// protegida pede a senha quando a pessoa chegar nela.
///
/// Sem sessão salva (primeiro uso, arquivo inválido), vale a
/// reserva antiga: último documento, ou o recente mais novo
/// avisando. Sessão salva vazia (fechou todas as abas) abre no
/// estado vazio — nada ressuscita.
///
/// Abrir pelo gerenciador de arquivos passa por aqui também (a
/// janela é construída antes de abrir o arquivo pedido), então
/// as abas voltam e o arquivo pedido abre/foca por cima, sem
/// duplicar.
pub(crate) fn restore_tab_session(context: &OpenDocumentContext) {
    if !should_resume_last_document() {
        return;
    }
    let Some(session) = crate::tab_session::load_tab_session() else {
        resume_last_document_fallback(context);
        return;
    };
    let plan = crate::tab_session::restorable_tabs(session, |path| {
        path.is_file()
            && path
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("pdf"))
    });
    if plan.skipped > 0 {
        context.toast_overlay.add_toast(adw::Toast::new(&ntr(
            "{count} document from the last session could not be reopened and was skipped.",
            "{count} documents from the last session could not be reopened and were skipped.",
            plan.skipped as u64,
            &[("count", plan.skipped.to_string())],
        )));
    }
    let tab_manager = &context.tab_manager;
    // Abrir aba a aba não grava sessões parciais: grava uma vez
    // só no fim, já com a ativa certa.
    tab_manager.borrow().set_tab_session_save_suppressed(true);
    for path in &plan.session.paths {
        let _ = open_document_in_new_tab_restoring(context, path.clone());
    }
    if let Some(active) = plan
        .session
        .active
        .and_then(|index| plan.session.paths.get(index))
    {
        tab_manager.borrow().activate_path(active);
    }
    tab_manager.borrow().set_tab_session_save_suppressed(false);
    tab_manager.borrow().save_tab_session_now();
}

/// Reserva de quem ainda não tem sessão de abas salva: reabre o
/// último documento (ou o recente mais novo, avisando), como
/// antes da sessão completa.
fn resume_last_document_fallback(context: &OpenDocumentContext) {
    let last = crate::session::last_opened_document();
    let fell_back = last.is_none();
    let restore_path = last.or_else(|| newest_valid_recent_document(&load_recent_documents()));
    if let Some(path) = restore_path {
        if fell_back {
            // Último documento sumiu: abrir outro em silêncio
            // confunde — avisa qual abriu e por quê.
            context.toast_overlay.add_toast(adw::Toast::new(&trf(
                "The document from the last session was not found; I opened the recent {name}.",
                &[(
                    "name",
                    path.file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_else(|| tr("document")),
                )],
            )));
        }
        let _ = open_document_in_new_tab(context, path);
    }
}

/// Marca o arrasto de um divisor enquanto o botão está apertado
/// sobre a alça. O GestureClick sozinho não serve: o gesto
/// interno do GtkPaned reivindica a sequência e cancela o nosso
/// logo que o arrasto começa. O movimento com o botão apertado,
/// depois de apertar perto da alça, é o sinal confiável — quem
/// reajusta a página (fit) espera o arrasto acabar.
fn track_divider_drag(paned: &gtk::Paned) {
    let pressed_near_handle = Rc::new(Cell::new(false));
    let click = gtk::GestureClick::new();
    click.set_button(1);
    click.set_propagation_phase(gtk::PropagationPhase::Capture);
    let pressed_for_click = pressed_near_handle.clone();
    let paned_for_click = paned.downgrade();
    click.connect_pressed(move |_, _, x, _| {
        let near = paned_for_click
            .upgrade()
            .is_some_and(|paned| (x - f64::from(paned.position())).abs() <= 12.0);
        pressed_for_click.set(near);
        if near {
            crate::sidebar::set_divider_dragging(true);
        }
    });
    let pressed_for_release = pressed_near_handle.clone();
    click.connect_released(move |_, _, _, _| {
        pressed_for_release.set(false);
        crate::sidebar::set_divider_dragging(false);
    });
    paned.add_controller(click);
    let motion = gtk::EventControllerMotion::new();
    let pressed_for_motion = pressed_near_handle.clone();
    motion.connect_motion(move |controller, _, _| {
        let button_down = controller
            .current_event_state()
            .contains(gtk::gdk::ModifierType::BUTTON1_MASK);
        if pressed_for_motion.get() && button_down {
            crate::sidebar::set_divider_dragging(true);
        } else if !button_down {
            pressed_for_motion.set(false);
            crate::sidebar::set_divider_dragging(false);
        }
    });
    paned.add_controller(motion);
}

/// Peças do layout da janela.
pub(crate) struct LayoutParts<'a> {
    pub(crate) notebook: &'a gtk::Notebook,
    pub(crate) tab_strip: &'a gtk::Box,
    pub(crate) sidebar: &'a gtk::Box,
    pub(crate) auxiliary_sidebar: &'a gtk::Box,
    pub(crate) shell: &'a gtk::Box,
    pub(crate) header: &'a gtk::HeaderBar,
    pub(crate) toolbar_host: &'a gtk::Box,
    pub(crate) search_host: &'a gtk::Box,
}

/// Layout: faixa de abas em largura total, notebook/estado
/// vazio entre miniaturas e painel auxiliar, com os divisores
/// e suas larguras mínimas.
pub(crate) fn build_layout(parts: LayoutParts<'_>) -> (gtk::Stack, gtk::Paned, gtk::Paned) {
    let LayoutParts {
        notebook,
        tab_strip,
        sidebar,
        auxiliary_sidebar,
        shell,
        header,
        toolbar_host,
        search_host,
    } = parts;
    // Sem documento, o lugar do notebook é o estado vazio (Abrir +
    // recentes); com documento, o notebook. A troca segue o número
    // de abas.
    let document_stack = gtk::Stack::new();
    document_stack.set_hexpand(true);
    document_stack.set_vexpand(true);
    document_stack.add_named(notebook, Some("document"));

    let document_overlay = gtk::Overlay::new();
    document_overlay.set_hexpand(true);
    document_overlay.set_vexpand(true);
    document_overlay.set_child(Some(&document_stack));

    let make_edge_toggle = |panel: &gtk::Box,
                            side_class: &str,
                            halign: gtk::Align,
                            collapse_icon: &'static str,
                            expand_icon: &'static str,
                            collapse_tooltip: String,
                            expand_tooltip: String| {
        let tab = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        tab.add_css_class("bigpdfview-sidebar-edge-tab");
        tab.add_css_class(side_class);
        tab.set_halign(halign);
        tab.set_valign(gtk::Align::Start);
        tab.set_margin_top(6);

        let button = gtk::Button::new();
        button.add_css_class("bigpdfview-sidebar-edge-toggle");
        // Keep the clickable button clear of GtkPaned's invisible
        // resize handle while the outer box stays flush with the divider.
        if halign == gtk::Align::Start {
            button.set_margin_start(6);
            button.set_margin_end(2);
        } else {
            button.set_margin_start(2);
            button.set_margin_end(6);
        }
        button.set_focus_on_click(false);
        button.set_cursor_from_name(Some("pointer"));
        let sync = {
            let button = button.clone();
            let collapse_tooltip = collapse_tooltip.clone();
            let expand_tooltip = expand_tooltip.clone();
            move |visible: bool| {
                let icon_name = if visible { collapse_icon } else { expand_icon };
                let image = gtk::Image::from_icon_name(icon_name);
                image.set_pixel_size(14);
                button.set_child(Some(&image));
                button.set_tooltip_text(Some(if visible {
                    &collapse_tooltip
                } else {
                    &expand_tooltip
                }));
            }
        };
        sync(panel.is_visible());
        {
            let panel = panel.clone();
            button.connect_clicked(move |_| {
                panel.set_visible(!panel.is_visible());
            });
        }
        panel.connect_visible_notify(move |panel| {
            sync(panel.is_visible());
        });
        tab.append(&button);
        tab
    };
    let left_edge_toggle = make_edge_toggle(
        sidebar,
        "left",
        gtk::Align::Start,
        "bigpdfview-chevrons-left-symbolic",
        "bigpdfview-chevrons-right-symbolic",
        tr("Hide thumbnails"),
        tr("Show thumbnails"),
    );
    let right_edge_toggle = make_edge_toggle(
        auxiliary_sidebar,
        "right",
        gtk::Align::End,
        "bigpdfview-chevrons-right-symbolic",
        "bigpdfview-chevrons-left-symbolic",
        tr("Hide outline and details"),
        tr("Show outline and details"),
    );
    document_overlay.add_overlay(&left_edge_toggle);
    document_overlay.add_overlay(&right_edge_toggle);

    let document_paned = gtk::Paned::new(gtk::Orientation::Horizontal);
    document_paned.set_start_child(Some(&document_overlay));
    document_paned.set_end_child(Some(auxiliary_sidebar));
    document_paned.set_resize_start_child(true);
    document_paned.set_resize_end_child(false);
    document_paned.set_shrink_start_child(false);
    // O painel pode encolher abaixo do mínimo do conteúdo:
    // título longo elipsa em vez de empurrar o divisor e
    // alargar a barra sozinho (relato registrado, sumário
    // grande medido em ~328px). Quem manda na largura é a
    // desejada, ancorada ao redimensionar e presa nos limites ao
    // arrastar — nunca o mínimo de um rótulo.
    document_paned.set_shrink_end_child(true);
    // A largura é do painel (padrão estreito), não sobra da
    // janela: a posição inicial fixa fazia o sumário esticar
    // junto com a janela. A âncora mantém o divisor na largura
    // desejada — abertura, redimensionar e reabrir o painel —
    // e arrastar o divisor muda a desejada, presa nos limites.
    document_paned.set_position(i32::MAX);
    let auxiliary_width = Rc::new(Cell::new(crate::sidebar::AUXILIARY_PANEL_WIDTH_DEFAULT));
    let auxiliary_adjusting = Rc::new(Cell::new(false));
    let auxiliary_initialized = Rc::new(Cell::new(false));
    // A largura desejada só muda arrastando o divisor: posição
    // mudando com o total constante é arrasto; total mudando é
    // janela abrindo/redimensionando, e aí quem manda é a
    // âncora abaixo. Depender do gesto de clique para saber do
    // arrasto falhava: o gesto interno do GtkPaned reivindica a
    // sequência e cancela o nosso, a largura nova não era
    // aprendida e a âncora puxava o painel de volta — durante o
    // arrasto, isso é a tela tremendo (relato registrado).
    track_divider_drag(&document_paned);
    let auxiliary_last_total = Rc::new(Cell::new(0_i32));
    let auxiliary_for_position = auxiliary_sidebar.clone();
    let width_for_position = auxiliary_width.clone();
    let adjusting_for_position = auxiliary_adjusting.clone();
    let initialized_for_position = auxiliary_initialized.clone();
    let last_total_for_position = auxiliary_last_total.clone();
    document_paned.connect_position_notify(move |paned| {
        let total = paned.width();
        if total <= 0 {
            return;
        }
        let total_changed = last_total_for_position.replace(total) != total;
        if adjusting_for_position.get()
            || !initialized_for_position.get()
            || total_changed
            || !auxiliary_for_position.is_visible()
        {
            return;
        }
        let panel_width = total - paned.position();
        let clamped = crate::sidebar::auxiliary_panel_width(panel_width);
        width_for_position.set(clamped);
        if clamped != panel_width {
            adjusting_for_position.set(true);
            paned.set_position(crate::sidebar::auxiliary_paned_position(total, clamped));
            adjusting_for_position.set(false);
        }
    });
    // Ancora o divisor na largura desejada só quando o total
    // muda (janela abrindo/redimensionando, painel reabrindo) e
    // nunca durante o arrasto. Uma tentativa por total: a
    // posição alocada pode diferir do alvo pela alça/mínimos do
    // GTK, e exigir igualdade fazia a âncora tentar de novo a
    // cada quadro, brigando com o mouse (relato registrado).
    let auxiliary_for_tick = auxiliary_sidebar.clone();
    let width_for_tick = auxiliary_width.clone();
    let adjusting_for_tick = auxiliary_adjusting.clone();
    let initialized_for_tick = auxiliary_initialized.clone();
    let last_total_for_tick = auxiliary_last_total.clone();
    let anchored_total = Rc::new(Cell::new(None::<i32>));
    let anchored_for_tick = anchored_total.clone();
    document_paned.add_tick_callback(move |paned, _clock| {
        if auxiliary_for_tick.is_visible() && !crate::sidebar::divider_dragging() {
            let total = paned.width();
            if total > 0 && anchored_for_tick.get() != Some(total) {
                let target = crate::sidebar::auxiliary_paned_position(total, width_for_tick.get());
                if paned.position() != target {
                    adjusting_for_tick.set(true);
                    paned.set_position(target);
                    adjusting_for_tick.set(false);
                }
                anchored_for_tick.set(Some(total));
                last_total_for_tick.set(total);
                initialized_for_tick.set(true);
            }
        }
        gtk::glib::ControlFlow::Continue
    });
    // Reabrir o painel ancora de novo mesmo com o mesmo total;
    // ocultar força relayout/repintura limpa para não deixar
    // restos de texto do painel na área da página.
    let anchored_for_visible = anchored_total.clone();
    let paned_for_aux_visible = document_paned.clone();
    let overlay_for_aux_visible = document_overlay.clone();
    auxiliary_sidebar.connect_visible_notify(move |panel| {
        if panel.is_visible() {
            anchored_for_visible.set(None);
        }
        paned_for_aux_visible.queue_resize();
        paned_for_aux_visible.queue_draw();
        overlay_for_aux_visible.queue_draw();
    });
    // Painel auxiliar também respeita a escolha: mostrar/ocultar
    // pelo menu ou pelo × fica gravado para a próxima abertura.
    auxiliary_sidebar.connect_visible_notify(|panel| {
        crate::session::remember_auxiliary_sidebar_visible(panel.is_visible());
    });

    let content_paned = gtk::Paned::new(gtk::Orientation::Horizontal);
    content_paned.set_start_child(Some(sidebar));
    content_paned.set_end_child(Some(&document_paned));
    content_paned.set_resize_start_child(false);
    content_paned.set_resize_end_child(true);
    // A barra não encolhe abaixo do mínimo (124 px) nem com a
    // janela estreita: quem encolhe é a página. Esconder a
    // barra é só pelo botão/menu/×, nunca pelo arrasto.
    content_paned.set_shrink_start_child(false);
    content_paned.set_shrink_end_child(false);
    // A largura é a do documento ativo: a miniatura acompanha
    // a barra ao arrastar o divisor (sem botões −/+).
    crate::sidebar::register_sidebar_paned(&content_paned);
    track_divider_drag(&content_paned);
    content_paned.set_position(crate::sidebar::sidebar_target_width());

    let sidebar_for_resize = sidebar.clone();
    let paned_for_resize = content_paned.clone();
    let sidebar_adjusting = Rc::new(Cell::new(false));
    let resize_adjusting = sidebar_adjusting.clone();
    content_paned.connect_position_notify(move |paned| {
        if resize_adjusting.get() || !sidebar_for_resize.is_visible() {
            return;
        }

        // Arrastar além do mínimo para no mínimo: a barra
        // continua visível e a preferência de visibilidade não
        // muda com o arrasto.
        let current = paned.position();
        let clamped = crate::sidebar::sidebar_drag_width(current);
        if clamped != current {
            resize_adjusting.set(true);
            paned_for_resize.set_position(clamped);
            resize_adjusting.set(false);
        }
        crate::sidebar::note_sidebar_drag(clamped);
    });

    let paned_for_visibility = content_paned.clone();
    let visibility_adjusting = sidebar_adjusting.clone();
    sidebar.connect_visible_notify(move |panel| {
        // Toda mudança de visibilidade é escolha da pessoa
        // (botão do header, menu ou × do painel; arrastar o
        // divisor nunca esconde): grava a preferência.
        crate::session::remember_thumbnail_sidebar_visible(panel.is_visible());
        if visibility_adjusting.get() || !panel.is_visible() {
            return;
        }
        visibility_adjusting.set(true);
        // Reabre na largura do documento ativo — inclusive se a
        // aba trocou com a barra oculta (a posição antiga do
        // divisor era a largura do documento anterior).
        paned_for_visibility.set_position(crate::sidebar::sidebar_target_width());
        visibility_adjusting.set(false);
    });
    shell.append(header);
    shell.append(toolbar_host);
    shell.append(tab_strip);
    shell.append(&content_paned);
    shell.append(search_host);
    (document_stack, document_paned, content_paned)
}

/// Estado vazio + coerência sem documento. Devolve a função que
/// troca notebook/estado vazio conforme o número de abas.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_empty_state(
    poppler: &std::sync::Arc<crate::poppler_service::PopplerService>,
    printer: &Rc<crate::printing::PrintService>,
    app: &adw::Application,
    window: &adw::ApplicationWindow,
    document_stack: &gtk::Stack,
    tab_manager: &Rc<RefCell<DocumentTabManager>>,
    toolbar_host: &gtk::Box,
    search_host: &gtk::Box,
    print_button: &gtk::Button,
    title: &gtk::Label,
    last_directory: &Option<PathBuf>,
    toast_overlay: &adw::ToastOverlay,
) -> (OpenDocumentContext, Rc<dyn Fn()>) {
    // Contexto de abertura compartilhado: estado vazio, recentes e
    // arrastar-e-soltar abrem pelo mesmo caminho, com o mesmo
    // feedback de erro.
    let base_open_context = OpenDocumentContext {
        poppler: poppler.clone(),
        printer: printer.clone(),
        app: app.clone(),
        window: window.clone(),
        tab_manager: tab_manager.clone(),
        title_label: title.clone(),
        print_button: print_button.clone(),
        toolbar_host: toolbar_host.clone(),
        search_host: search_host.clone(),
        toast_overlay: toast_overlay.clone(),
    };
    // Botão + depois da última aba: abre o seletor de PDF
    // direto (decisão de produto). Escolheu, nasce a aba com o
    // arquivo; cancelou, nenhuma aba é criada — a aba só
    // nasce com caminho escolhido, em open_paths_with_feedback.
    // A tela vazia com recentes continua existindo ao fechar
    // tudo / na abertura, pelo estado vazio da janela.
    {
        let new_tab_context = base_open_context.clone();
        let new_tab_last_directory = last_directory.clone();
        tab_manager.borrow().set_new_tab_action(Rc::new(move || {
            show_open_dialog(
                new_tab_context.clone(),
                None,
                new_tab_last_directory.clone(),
            );
        }));
    }
    let empty_open_context = base_open_context.clone();
    let empty_last_directory = last_directory.clone();
    let empty_tab_manager = tab_manager.clone();
    // Limpar recentes da tela vazia: confirmação e toast da
    // janela, e o quadro reconstruído ao fim (estado vazio).
    // O slot é preenchido logo abaixo, quando o estado existe.
    let empty_state_slot: Rc<RefCell<Option<Rc<crate::empty_state::EmptyState>>>> =
        Rc::new(RefCell::new(None));
    let clear_slot = empty_state_slot.clone();
    let clear_window = window.clone();
    let clear_toast_overlay = toast_overlay.clone();
    let folder_open_context = base_open_context.clone();
    let folder_last_directory = last_directory.clone();
    let empty_state = Rc::new(crate::empty_state::EmptyState::new(
        Rc::new(move || {
            show_open_dialog(
                empty_open_context.clone(),
                active_controller(&empty_tab_manager),
                empty_last_directory.clone(),
            );
        }),
        Rc::new(move || {
            crate::open_folder::show_open_folder_dialog(
                folder_open_context.clone(),
                folder_last_directory.clone(),
            );
        }),
        Rc::new({
            let context = base_open_context.clone();
            move |path| {
                open_paths_with_feedback(&context, vec![path]);
            }
        }),
        Rc::new(move || {
            let slot = clear_slot.clone();
            confirm_clear_recent_documents(
                &clear_window,
                &clear_toast_overlay,
                Rc::new(move || {
                    if let Some(state) = slot.borrow().clone() {
                        state.refresh();
                    }
                }),
            );
        }),
    ));
    *empty_state_slot.borrow_mut() = Some(empty_state.clone());
    document_stack.add_named(&empty_state.root, Some("empty"));

    // Coerência sem documento: estado vazio no lugar do notebook,
    // botões de documento do cabeçalho desabilitados, busca
    // escondida. A barra de ferramentas só some sem aba nenhuma;
    // com abas ela fica no lugar, desabilitada na guia vazia,
    // para a faixa de abas não pular de altura na troca.
    // O controlador ativo vem de quem chama quando a troca de
    // aba ainda está no sinal: nesse momento o `current_page`
    // do Notebook ainda aponta para a aba anterior, e ler a
    // ativa por ele invertia a barra de ações — documento sem
    // barra, guia vazia com barra (relato registrado). Fora do
    // sinal (botões, configurações), `None` lê a ativa atual.
    let update_empty_state: Rc<dyn Fn(Option<Rc<crate::app::ViewerController>>)> = Rc::new({
        let document_stack = document_stack.clone();
        let tab_manager = tab_manager.clone();
        let toolbar_host = toolbar_host.clone();
        let search_host = search_host.clone();
        let print_button = print_button.clone();
        let title = title.clone();
        let empty_state = empty_state.clone();
        move |active| {
            // Guia vazia conta como aba (o Notebook aparece com a
            // tela inicial dela), mas barra/busca/imprimir são do
            // documento ativo: sem documento ativo, somem.
            let has_tabs = tab_manager.borrow().tab_count() > 0;
            let active = active.or_else(|| active_controller(&tab_manager));
            let active_has_document = active.as_ref().is_some_and(|controller| {
                controller.runtime.state.borrow().path.is_some()
                    || controller.runtime.opening.borrow().is_some()
            });
            if has_tabs {
                document_stack.set_visible_child_name("document");
            } else {
                empty_state.refresh();
                document_stack.set_visible_child_name("empty");
            }
            if !active_has_document {
                search_host.set_visible(false);
                title.set_text("BigPDFView");
                print_button.set_sensitive(false);
            }
            // Com abas abertas a barra fica sempre no lugar,
            // mesmo na guia vazia (só desabilitada): sumir e
            // voltar fazia a faixa de abas pular de altura a
            // cada troca documento↔Nova aba — o tremor que o
            // usuário continuou vendo. Sem aba nenhuma, aí sim
            // some junto com o notebook (tela vazia limpa).
            toolbar_host.set_visible(has_tabs);
            // Keep the shared host sensitive while tabs exist so GTK4
            // does not leave an outgoing tab's toolbar stuck with
            // INSENSITIVE when it is removed during a tab switch.
            if !has_tabs {
                toolbar_host.set_sensitive(false);
            } else {
                toolbar_host.set_sensitive(true);
                if let Some(controller) = active.as_ref() {
                    controller
                        .widgets
                        .toolbar
                        .set_sensitive(active_has_document);
                }
            }
        }
    });
    tab_manager.borrow().subscribe_tabs_changed({
        let update_empty_state = update_empty_state.clone();
        move || update_empty_state(None)
    });
    tab_manager.borrow().subscribe_active_controller({
        let update_empty_state = update_empty_state.clone();
        move |controller| update_empty_state(Some(controller))
    });
    update_empty_state(None);
    // Para quem chama de fora (menu, configurações), a ativa
    // é a atual do Notebook: a troca já terminou.
    let update_empty_state: Rc<dyn Fn()> = Rc::new(move || update_empty_state(None));
    (base_open_context, update_empty_state)
}

/// Arrastar-e-soltar PDFs na janela (gerenciador de arquivos).
pub(crate) fn install_drop_target(
    window: &adw::ApplicationWindow,
    base_open_context: &OpenDocumentContext,
) {
    // Arrastar-e-soltar PDFs na janela (gerenciador de arquivos).
    let drop_target = gtk::DropTarget::new(
        gtk::gdk::FileList::static_type(),
        gtk::gdk::DragAction::COPY,
    );
    let drop_context = (*base_open_context).clone();
    drop_target.connect_drop(move |_, value, _, _| {
        let Ok(file_list) = value.get::<gtk::gdk::FileList>() else {
            return false;
        };
        let paths: Vec<PathBuf> = file_list
            .files()
            .iter()
            .filter_map(|file| file.path())
            .collect();
        // Pasta soltada abre a pasta inteira, com o mesmo
        // checkbox de subpastas do menu.
        let (folders, files): (Vec<PathBuf>, Vec<PathBuf>) =
            paths.into_iter().partition(|path| path.is_dir());
        let (pdfs, rejected) = split_dropped_paths(files);
        if pdfs.is_empty() && folders.len() == 1 {
            crate::open_folder::confirm_open_folder(
                drop_context.clone(),
                folders.into_iter().next().expect("one folder"),
            );
            return true;
        }
        if pdfs.is_empty() {
            drop_context
                .toast_overlay
                .add_toast(adw::Toast::new(&tr("Drop a PDF file to open it.")));
            return false;
        }
        if !rejected.is_empty() {
            drop_context.toast_overlay.add_toast(adw::Toast::new(&tr(
                "Only PDF files are opened; the others were ignored.",
            )));
        }
        open_paths_with_feedback(&drop_context, pdfs) > 0
    });
    window.add_controller(drop_target);
}

/// O foco está dentro de um menu aberto (item do popover, ou o
/// título cujo popover está visível)? Vale para barra clássica,
/// hambúrguer, submenu de recentes e listas suspensas.
fn focus_is_in_open_menu(window: &adw::ApplicationWindow) -> bool {
    let mut current = gtk::prelude::GtkWindowExt::focus(window);
    while let Some(widget) = current {
        if widget.downcast_ref::<gtk::Popover>().is_some() {
            return true;
        }
        if let Some(button) = widget.downcast_ref::<gtk::MenuButton>() {
            if button.popover().is_some_and(|popover| popover.is_visible()) {
                return true;
            }
        }
        current = widget.parent();
    }
    false
}

/// O foco está na lista de miniaturas? Lá, seta cima/baixo
/// muda de página (é a lista de páginas); na tela principal,
/// as setas rolam como sempre, sem mexer nisso.
fn focus_is_in_thumbnails(window: &adw::ApplicationWindow) -> bool {
    let mut current = gtk::prelude::GtkWindowExt::focus(window);
    while let Some(widget) = current {
        if widget.widget_name() == "thumbnail-list" {
            return true;
        }
        current = widget.parent();
    }
    false
}

/// Atalhos da janela inteira: leitura vale com qualquer foco
/// (miniatura, sumário, botão da barra, menu fechado), não só no
/// canvas. Campo de texto é sagrado: digitando na busca/senha/
/// spin, tecla comum é do campo; só atalhos com Ctrl/F3/Esc
/// atravessam.
pub(crate) fn install_window_keys(
    window: &adw::ApplicationWindow,
    tab_manager: &Rc<RefCell<DocumentTabManager>>,
    base_open_context: &OpenDocumentContext,
    last_directory: &Option<PathBuf>,
    toast_overlay: &adw::ToastOverlay,
) {
    // Atalhos da janela inteira: leitura vale com qualquer foco
    // (miniatura, sumário, botão da barra, menu fechado), não só
    // no canvas. Fase de captura para Espaço não reativar o botão
    // focado em vez de avançar a página. Campo de texto é sagrado:
    // digitando na busca/senha/spin, tecla comum é do campo; só
    // atalhos com Ctrl/F3/Esc atravessam.
    let window_keys = gtk::EventControllerKey::new();
    window_keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let keys_tab_manager = tab_manager.clone();
    let keys_context = (*base_open_context).clone();
    let keys_last_directory = last_directory.clone();
    let keys_toast_overlay = toast_overlay.clone();
    window_keys.connect_key_pressed(move |_, keyval, _, state| {
        let editing = gtk::prelude::GtkWindowExt::focus(&keys_context.window)
            .is_some_and(|widget| widget.downcast::<gtk::Editable>().is_ok());
        // Esc fecha a barra de busca (e devolve foco à página),
        // mesmo digitando nela. Diálogos modais têm o Esc deles.
        if keyval == gtk::gdk::Key::Escape {
            if let Some(controller) = active_controller(&keys_tab_manager) {
                if controller.widgets.search_bar.is_visible() {
                    controller.hide_search();
                    return gtk::glib::Propagation::Stop;
                }
                // Esc sai do modo pincel, volta do zoom na
                // região ou para a voz, sem roubar o Esc de
                // menu aberto.
                if !focus_is_in_open_menu(&keys_context.window)
                    && (crate::text_highlight::deactivate_brush(&controller)
                        || crate::zoom_region::restore(&controller)
                        || crate::speech::stop(&controller))
                {
                    return gtk::glib::Propagation::Stop;
                }
            }
            return gtk::glib::Propagation::Proceed;
        }
        // Menu aberto manda no teclado simples: setas trocam de
        // menu/item, Espaço/Enter ativam o item — nada de virar
        // página por baixo do menu. Atalho com Ctrl/Alt continua
        // atravessando, como num menu de verdade.
        if !state
            .intersects(gtk::gdk::ModifierType::CONTROL_MASK | gtk::gdk::ModifierType::ALT_MASK)
            && focus_is_in_open_menu(&keys_context.window)
        {
            return gtk::glib::Propagation::Proceed;
        }
        let key_name = keyval.name().unwrap_or_default();
        let action = crate::session::with_current_app_settings(|settings| {
            crate::keyboard::resolve_key_action_with_settings(&key_name, state.bits(), settings)
        });
        let Some(action) = action else {
            return gtk::glib::Propagation::Proceed;
        };
        // Na miniatura, cima/baixo muda de página; esquerda/
        // direita continua só rolando de lado, sem virar
        // página. Na tela principal nada muda: seta rola.
        let action = if focus_is_in_thumbnails(&keys_context.window) {
            match action {
                KeyAction::ScrollDown => KeyAction::NextPage,
                KeyAction::ScrollUp => KeyAction::PreviousPage,
                other => other,
            }
        } else {
            action
        };
        if editing && !crate::keyboard::passes_while_editing(action) {
            // No campo: copiar/selecionar/colar e digitar são do
            // campo (Home/End movem o cursor). Atravessam só
            // comandos de janela/aba/busca.
            return gtk::glib::Propagation::Proceed;
        }
        match action {
            KeyAction::OpenFile => {
                show_open_dialog(
                    keys_context.clone(),
                    active_controller(&keys_tab_manager),
                    keys_last_directory.clone(),
                );
                gtk::glib::Propagation::Stop
            }
            KeyAction::OpenFolder => {
                crate::open_folder::show_open_folder_dialog(
                    keys_context.clone(),
                    keys_last_directory.clone(),
                );
                gtk::glib::Propagation::Stop
            }
            KeyAction::Print => {
                if let Some(controller) = active_controller(&keys_tab_manager) {
                    controller.submit_print();
                } else {
                    keys_toast_overlay
                        .add_toast(adw::Toast::new(&tr("Open a PDF before printing.")));
                }
                gtk::glib::Propagation::Stop
            }
            KeyAction::FocusSearch => {
                if let Some(controller) = active_controller(&keys_tab_manager) {
                    if controller.runtime.state.borrow().path.is_some() {
                        controller.show_search();
                    } else {
                        keys_toast_overlay
                            .add_toast(adw::Toast::new(&tr("Open a PDF before searching.")));
                    }
                } else {
                    keys_toast_overlay
                        .add_toast(adw::Toast::new(&tr("Open a PDF before searching.")));
                }
                gtk::glib::Propagation::Stop
            }
            KeyAction::CloseTab => {
                // Sem aba, Ctrl+W não fecha a janela em silêncio.
                if let Some(controller) = active_controller(&keys_tab_manager) {
                    controller.handle_key_action(action);
                }
                gtk::glib::Propagation::Stop
            }
            _ => {
                if let Some(controller) = active_controller(&keys_tab_manager) {
                    controller.handle_key_action(action);
                    gtk::glib::Propagation::Stop
                } else {
                    gtk::glib::Propagation::Proceed
                }
            }
        }
    });
    window.add_controller(window_keys);
}

pub(crate) use crate::window_install::{
    build_sidebars, install_main_menu, wire_header_and_close, wire_print_button, MenuInstall,
};
