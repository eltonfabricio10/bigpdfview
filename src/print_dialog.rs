//! Diálogo de impressão: opções, prévia fiel ao lado dos controles,
//! resumo de folhas, caminho que o trabalho vai tomar e validação
//! antes de fechar.
//!
//! Extraído de `app.rs` (que estava grande demais) sem mudar o
//! comportamento que já funcionava: descoberta de impressoras em
//! segundo plano com a padrão pré-selecionada, Esc fecha, salvar
//! como PDF sempre disponível. O novo: frente e verso manual sempre
//! oferecido, padrões de leigo (orientação automática, escala que
//! não corta), memória das últimas opções por impressora, prévia
//! navegável por folha com erro visível e nada enviado com opção
//! inválida ou incompatível em silêncio.

use crate::app::ViewerController;
use crate::dialogs::close_on_escape;
use crate::print_choice::{
    choice_warnings, manual_copies_warning, page_selection, preview_sheet_side,
    remembered_from_choice, validate_choice, DialogChoice, DuplexChoice,
};
use crate::print_flow::PrintExpectation;
use crate::printing::{
    cached_printers, cancel_print_previews, discover_printers_async, inspect_pdf,
    inspect_pdf_page_sizes, paper_size_by_name, print_path, print_path_for_file, print_summary,
    printer_duplex_options, request_print_preview, Duplex, ManualDuplexPlan, ManualPassKind,
    PreviewImage, PrintColor, PrintOptions, PrintOrientation, PrintScale, PrinterDiscoveryResult,
    SheetOrder, PAPER_SIZES,
};
use adw::prelude::*;
use gtk4 as gtk;
use libadwaita as adw;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc;
use std::thread;

/// Tamanhos (largura, altura em pt) das páginas do documento.
type PageSizes = Vec<(f64, f64)>;

/// Prévia em andamento: geração + canal da resposta do serviço.
type PreviewReceiver = Rc<RefCell<Option<(u64, mpsc::Receiver<Result<PreviewImage, String>>)>>>;

fn attach_label(grid: &gtk::Grid, text: &str, row: i32) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_halign(gtk::Align::Start);
    grid.attach(&label, 0, row, 1, 1);
    label
}

fn wrap_label(text: Option<&str>) -> gtk::Label {
    let label = gtk::Label::new(text);
    label.set_wrap(true);
    label.set_xalign(0.0);
    label
}

/// Abre o diálogo de impressão do documento atual.
#[allow(deprecated)]
pub(crate) fn show_print_options_dialog(controller: &Rc<ViewerController>) {
    let (document_path, page_count, current_page, document_rotation) = {
        let state = controller.state.borrow();
        match state.path.clone() {
            Some(path) => {
                let page_count = state.page_count.max(1) as u32;
                let current_page =
                    (state.page_index.clamp(0, state.page_count.max(1) - 1) + 1) as u32;
                (path, page_count, current_page, state.rotation)
            }
            None => {
                drop(state);
                controller.show_toast("Abra um PDF antes de imprimir.");
                return;
            }
        }
    };

    let backend = controller.printer.backend().clone();
    let cups_available = backend.cups_available();
    // Memória por impressora e última impressora usada, lidas uma
    // vez ao abrir (o arquivo de configurações tem dono único).
    let settings = crate::session::current_app_settings();
    let remembered_by_printer = Rc::new(settings.print_options_by_printer);
    let last_printer = settings.last_printer;
    // A lista de impressoras NÃO é buscada aqui: abrir o diálogo
    // nunca espera o lpstat. A descoberta roda em segundo plano
    // (ou vem do cache da sessão) e preenche o destino quando
    // chegar — ver apply_discovery/start_discovery mais abaixo.

    let dialog = gtk::Window::new();
    dialog.set_transient_for(Some(&controller.window));
    dialog.set_modal(true);
    dialog.set_title(Some("Imprimir"));
    // Compacto e cabendo na janela mãe (980×780 estourava tela
    // baixa): o conteúdo rola por dentro e Imprimir/Cancelar
    // ficam sempre visíveis embaixo.
    let parent_width = controller.window.width();
    let parent_height = controller.window.height();
    let dialog_width = if parent_width > 0 {
        (parent_width - 40).clamp(560, 840)
    } else {
        840
    };
    let dialog_height = if parent_height > 0 {
        (parent_height - 40).clamp(440, 640)
    } else {
        640
    };
    dialog.set_default_size(dialog_width, dialog_height);
    close_on_escape(&dialog);

    // Controles à esquerda, prévia à direita; em janela estreita o
    // conteúdo empilha (prévia embaixo, sem esconder nada) — ver o
    // ajuste de orientação no laço de 100 ms.
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 16);
    content.set_margin_top(12);
    content.set_margin_bottom(12);
    content.set_margin_start(12);
    content.set_margin_end(12);
    let grid = gtk::Grid::new();
    grid.set_row_spacing(6);
    grid.set_column_spacing(10);
    grid.set_hexpand(true);
    grid.set_valign(gtk::Align::Start);
    content.append(&grid);

    let preview_panel = gtk::Box::new(gtk::Orientation::Vertical, 8);
    preview_panel.set_size_request(240, -1);
    preview_panel.set_valign(gtk::Align::Start);
    let preview_title = gtk::Label::new(Some("Pré-visualização da folha"));
    preview_title.add_css_class("heading");
    preview_title.set_xalign(0.0);
    preview_panel.append(&preview_title);
    let preview_picture = gtk::Picture::new();
    preview_picture.set_can_shrink(true);
    preview_picture.set_content_fit(gtk::ContentFit::Contain);
    preview_picture.set_size_request(180, 235);
    preview_picture.set_hexpand(false);
    preview_picture.set_vexpand(false);
    preview_picture.set_halign(gtk::Align::Center);
    let preview_frame = gtk::Frame::new(None);
    preview_frame.set_halign(gtk::Align::Center);
    preview_frame.set_valign(gtk::Align::Start);
    preview_frame.set_child(Some(&preview_picture));
    // A prévia tem tamanho próprio (textura de até 480 px): sem o
    // clamp, a altura natural do GtkPicture cresce com a largura
    // oferecida (proporção da folha), e a caixa do diálogo mede
    // altura natural absurda em janela larga — no GTK novo isso
    // vira min > natural e warning repetido. O clamp fixa a
    // largura de medida da prévia no tamanho dela.
    let preview_clamp = adw::Clamp::new();
    preview_clamp.set_maximum_size(262);
    preview_clamp.set_tightening_threshold(262);
    preview_clamp.set_child(Some(&preview_frame));
    preview_panel.append(&preview_clamp);
    let preview_nav = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let previous_sheet_button = gtk::Button::with_label("Folha anterior");
    let sheet_label = gtk::Label::new(Some("Folha –"));
    sheet_label.set_hexpand(true);
    sheet_label.set_halign(gtk::Align::Center);
    let next_sheet_button = gtk::Button::with_label("Próxima folha");
    preview_nav.append(&previous_sheet_button);
    preview_nav.append(&sheet_label);
    preview_nav.append(&next_sheet_button);
    preview_panel.append(&preview_nav);
    let preview_error_label = wrap_label(None);
    preview_error_label.add_css_class("error");
    preview_error_label.set_visible(false);
    preview_panel.append(&preview_error_label);
    let summary_label = wrap_label(None);
    summary_label.set_max_width_chars(40);
    summary_label.add_css_class("heading");
    preview_panel.append(&summary_label);
    let path_label = wrap_label(None);
    path_label.set_max_width_chars(40);
    preview_panel.append(&path_label);
    let warning_label = wrap_label(None);
    warning_label.set_max_width_chars(40);
    warning_label.add_css_class("warning");
    warning_label.set_visible(false);
    preview_panel.append(&warning_label);
    content.append(&preview_panel);

    let scrolled = gtk::ScrolledWindow::new();
    scrolled.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Automatic);
    scrolled.set_vexpand(true);
    scrolled.set_child(Some(&content));

    let dialog_status = wrap_label(None);
    dialog_status.set_margin_start(12);
    dialog_status.set_margin_end(12);
    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    actions.set_halign(gtk::Align::End);
    actions.set_margin_top(4);
    actions.set_margin_bottom(12);
    actions.set_margin_start(12);
    actions.set_margin_end(12);
    let cancel_button = gtk::Button::with_label("Cancelar");
    let submit_button = gtk::Button::with_label("Imprimir");
    submit_button.add_css_class("suggested-action");
    actions.append(&cancel_button);
    actions.append(&submit_button);

    let root = gtk::Box::new(gtk::Orientation::Vertical, 6);
    root.append(&scrolled);
    root.append(&dialog_status);
    root.append(&actions);
    dialog.set_child(Some(&root));

    let mut row = 0;
    // Aviso quando não há CUPS: só dá para salvar como PDF.
    let cups_warning_label = wrap_label(Some(
        "Impressão em impressora indisponível: o comando lp (CUPS) não foi \
         encontrado. Instale o pacote cups-client para imprimir; ainda é \
         possível salvar como PDF.",
    ));
    cups_warning_label.set_visible(!cups_available);
    // Rótulo com quebra dentro do grid: largura natural limitada,
    // senão a altura mínima dele (medida na largura mínima das
    // colunas) passa da altura natural e o grid mede inconsistente.
    cups_warning_label.set_max_width_chars(52);
    grid.attach(&cups_warning_label, 0, row, 2, 1);
    row += 1;

    attach_label(&grid, "Destino", row);
    let destination_combo = gtk::ComboBoxText::new();
    if cups_available {
        destination_combo.append(Some("searching"), "Procurando impressoras…");
    }
    destination_combo.append(Some("file"), "Salvar como PDF…");
    destination_combo.set_active_id(Some(if cups_available { "searching" } else { "file" }));
    destination_combo.set_hexpand(true);
    grid.attach(&destination_combo, 1, row, 1, 1);
    row += 1;

    let discovery_spinner = gtk::Spinner::new();
    discovery_spinner.set_visible(false);
    let discovery_label = wrap_label(None);
    discovery_label.set_max_width_chars(52);
    discovery_label.set_hexpand(true);
    discovery_label.set_visible(false);
    let retry_discovery_button = gtk::Button::with_label("Procurar de novo");
    retry_discovery_button.set_visible(false);
    let discovery_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    discovery_box.append(&discovery_spinner);
    discovery_box.append(&discovery_label);
    discovery_box.append(&retry_discovery_button);
    grid.attach(&discovery_box, 0, row, 2, 1);
    row += 1;

    // Linha do arquivo de destino (só visível para "Salvar como PDF…").
    let default_file_name = document_path
        .file_stem()
        .map(|stem| format!("{}-impressao.pdf", stem.to_string_lossy()))
        .unwrap_or_else(|| "documento-impressao.pdf".to_string());
    let default_file_path = document_path
        .parent()
        .map(|parent| parent.join(&default_file_name))
        .unwrap_or_else(|| PathBuf::from(&default_file_name));
    let file_path: Rc<RefCell<Option<PathBuf>>> =
        Rc::new(RefCell::new(Some(default_file_path.clone())));
    let file_path_label = gtk::Label::new(Some(&default_file_path.display().to_string()));
    file_path_label.set_halign(gtk::Align::Start);
    file_path_label.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    file_path_label.set_max_width_chars(30);
    file_path_label.set_visible(!cups_available);
    grid.attach(&file_path_label, 0, row, 1, 1);
    let choose_file_button = gtk::Button::with_label("Escolher…");
    choose_file_button.set_visible(!cups_available);
    grid.attach(&choose_file_button, 1, row, 1, 1);
    row += 1;

    attach_label(&grid, "Intervalo", row);
    let range_combo = gtk::ComboBoxText::new();
    range_combo.append(Some("all"), "Todas as páginas");
    range_combo.append(Some("current"), "Página atual");
    range_combo.append(Some("range"), "Intervalo personalizado");
    range_combo.append(Some("even"), "Páginas pares");
    range_combo.append(Some("odd"), "Páginas ímpares");
    range_combo.set_active_id(Some("all"));
    grid.attach(&range_combo, 1, row, 1, 1);
    row += 1;

    let from_label = attach_label(&grid, "Da página", row);
    from_label.set_visible(false);
    let from_spin = gtk::SpinButton::with_range(1.0, f64::from(page_count), 1.0);
    from_spin.set_value(1.0);
    from_spin.set_sensitive(false);
    from_spin.set_visible(false);
    grid.attach(&from_spin, 1, row, 1, 1);
    row += 1;

    let to_label = attach_label(&grid, "Até a página", row);
    to_label.set_visible(false);
    let to_spin = gtk::SpinButton::with_range(1.0, f64::from(page_count), 1.0);
    to_spin.set_value(f64::from(page_count));
    to_spin.set_sensitive(false);
    to_spin.set_visible(false);
    grid.attach(&to_spin, 1, row, 1, 1);
    row += 1;

    attach_label(&grid, "Cópias", row);
    let copies_spin = gtk::SpinButton::with_range(1.0, 99.0, 1.0);
    copies_spin.set_value(1.0);
    grid.attach(&copies_spin, 1, row, 1, 1);
    row += 1;

    attach_label(&grid, "Intercalar cópias", row);
    let collate_check = gtk::CheckButton::with_label("Intercalar");
    collate_check.set_active(true);
    collate_check.set_sensitive(false);
    collate_check.set_tooltip_text(Some(
        "Intercalado: sai o documento inteiro, depois a próxima cópia. \
         Sem intercalar: saem todas as cópias da página 1, depois as da 2…",
    ));
    grid.attach(&collate_check, 1, row, 1, 1);
    row += 1;

    attach_label(&grid, "Papel", row);
    let paper_combo = gtk::ComboBoxText::new();
    for paper in PAPER_SIZES {
        paper_combo.append(Some(paper.media), paper.name);
    }
    paper_combo.set_active_id(Some("A4"));
    grid.attach(&paper_combo, 1, row, 1, 1);
    row += 1;

    attach_label(&grid, "Orientação", row);
    let orientation_combo = gtk::ComboBoxText::new();
    orientation_combo.append(Some("auto"), "Automática (segue a página)");
    orientation_combo.append(Some("portrait"), "Retrato");
    orientation_combo.append(Some("landscape"), "Paisagem");
    orientation_combo.set_active_id(Some("auto"));
    grid.attach(&orientation_combo, 1, row, 1, 1);
    row += 1;

    attach_label(&grid, "Escala", row);
    let scale_combo = gtk::ComboBoxText::new();
    scale_combo.append(Some("fit"), "Ajustar à página (amplia ou reduz)");
    scale_combo.append(Some("actual"), "Tamanho real (100%)");
    scale_combo.append(Some("percent"), "Personalizada");
    scale_combo.set_active_id(Some("fit"));
    grid.attach(&scale_combo, 1, row, 1, 1);
    row += 1;

    let scale_percent_label = attach_label(&grid, "Escala (%)", row);
    scale_percent_label.set_visible(false);
    let scale_spin = gtk::SpinButton::with_range(10.0, 400.0, 5.0);
    scale_spin.set_value(100.0);
    scale_spin.set_sensitive(false);
    scale_spin.set_visible(false);
    grid.attach(&scale_spin, 1, row, 1, 1);
    row += 1;

    attach_label(&grid, "Margem (mm)", row);
    let margin_spin = gtk::SpinButton::with_range(0.0, 25.0, 1.0);
    margin_spin.set_value(0.0);
    grid.attach(&margin_spin, 1, row, 1, 1);
    row += 1;

    attach_label(&grid, "Páginas por folha", row);
    let per_sheet_combo = gtk::ComboBoxText::new();
    for count in ["1", "2", "4", "6", "9", "16"] {
        per_sheet_combo.append(Some(count), count);
    }
    per_sheet_combo.set_active_id(Some("1"));
    grid.attach(&per_sheet_combo, 1, row, 1, 1);
    row += 1;

    attach_label(&grid, "Ordem das páginas", row);
    let order_combo = gtk::ComboBoxText::new();
    order_combo.append(Some("rows"), "Linhas primeiro");
    order_combo.append(Some("columns"), "Colunas primeiro");
    order_combo.set_active_id(Some("rows"));
    order_combo.set_sensitive(false);
    grid.attach(&order_combo, 1, row, 1, 1);
    row += 1;

    attach_label(&grid, "Cor", row);
    let color_combo = gtk::ComboBoxText::new();
    color_combo.append(Some("color"), "Colorido");
    color_combo.append(Some("gray"), "Escala de cinza");
    color_combo.set_active_id(Some("color"));
    grid.attach(&color_combo, 1, row, 1, 1);
    row += 1;

    attach_label(&grid, "Frente e verso", row);
    let duplex_combo = gtk::ComboBoxText::new();
    // O manual está sempre na lista; os automáticos entram/saem
    // conforme o que a impressora anuncia (rebuild_duplex_items).
    for choice in [
        DuplexChoice::OneSided,
        DuplexChoice::AutomaticLongEdge,
        DuplexChoice::AutomaticShortEdge,
        DuplexChoice::Manual,
    ] {
        duplex_combo.append(Some(choice.id()), choice.label_pt());
    }
    duplex_combo.set_active_id(Some("one-sided"));
    duplex_combo.set_tooltip_text(Some(
        "Manual funciona em qualquer impressora: imprime a frente, você \
         vira a pilha inteira e o programa imprime o verso.",
    ));
    grid.attach(&duplex_combo, 1, row, 1, 1);
    row += 1;

    let duplex_note = wrap_label(None);
    duplex_note.set_max_width_chars(52);
    duplex_note.set_visible(false);
    grid.attach(&duplex_note, 0, row, 2, 1);
    row += 1;

    attach_label(&grid, "Rotação", row);
    let rotation_combo = gtk::ComboBoxText::new();
    for degrees in ["0", "90", "180", "270"] {
        rotation_combo.append(Some(degrees), &format!("{degrees}°"));
    }
    rotation_combo.set_active_id(Some(match document_rotation.rem_euclid(360) {
        90 => "90",
        180 => "180",
        270 => "270",
        _ => "0",
    }));
    grid.attach(&rotation_combo, 1, row, 1, 1);

    // Estado compartilhado entre os controles do diálogo.
    // Acorde por evento do diálogo: descoberta, duplex, tamanhos e
    // prévia acordam a interface quando respondem — sem timer de
    // espera. O número do tratador é preenchido ao registrá-lo.
    let dialog_token = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let dialog_wake: crate::ui_dispatch::WakeFn = {
        let dialog_token = dialog_token.clone();
        std::sync::Arc::new(move || {
            crate::ui_dispatch::wake(dialog_token.load(std::sync::atomic::Ordering::Relaxed))
        })
    };
    let preview_dirty = Rc::new(Cell::new(true));
    let preview_generation = Rc::new(Cell::new(0u64));
    // Dono da prévia na fila do serviço: mudança de controle
    // coalesce cancelando a prévia velha enfileirada, fechar o
    // diálogo ou clicar Imprimir cancela o que restar — o envio
    // nunca espera prévia que ninguém mais quer.
    let preview_owner = crate::app::next_controller_id();
    let preview_rx: PreviewReceiver = Rc::new(RefCell::new(None));
    let sheet_index = Rc::new(Cell::new(0u32));
    let total_sheets = Rc::new(Cell::new(0u32));
    // Erro que bloqueia a prévia (escolha inválida): a prévia some
    // e o erro aparece, em vez de ficar uma prévia velha na tela.
    let preview_blocked: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
    // Verdadeiro enquanto o programa (descoberta, memória, lista de
    // duplex) mexe nos controles: isso não é escolha da pessoa.
    let applying = Rc::new(Cell::new(false));
    let controls_touched = Rc::new(Cell::new(false));
    let destination_touched = Rc::new(Cell::new(false));
    // O que a impressora selecionada anuncia de frente e verso:
    // None = não deu para confirmar; Some(lista) = anunciado.
    let duplex_supported: Rc<RefCell<Option<Vec<Duplex>>>> = Rc::new(RefCell::new(None));
    let duplex_cache: Rc<RefCell<HashMap<String, Option<Vec<Duplex>>>>> =
        Rc::new(RefCell::new(HashMap::new()));
    let (duplex_tx, duplex_rx) = mpsc::channel::<(String, Option<Vec<Duplex>>)>();
    let duplex_rx = Rc::new(RefCell::new(duplex_rx));
    let duplex_pending: Rc<RefCell<HashSet<String>>> = Rc::new(RefCell::new(HashSet::new()));
    let discovery_rx: Rc<RefCell<Option<mpsc::Receiver<PrinterDiscoveryResult>>>> =
        Rc::new(RefCell::new(None));
    // Tamanhos reais das páginas e se o documento está protegido
    // por senha, lidos em segundo plano ao abrir: é o que decide se
    // salvar como PDF copia o original ou gera arquivo novo (e se
    // desprotege), e o aviso de caminho tem de dizer a verdade —
    // documento cifrado compõe local, nunca vai direto ao CUPS.
    let page_sizes: Rc<RefCell<Option<PageSizes>>> = Rc::new(RefCell::new(None));
    let document_encrypted = Rc::new(Cell::new(false));
    let (page_sizes_tx, page_sizes_rx) = mpsc::channel::<(PageSizes, bool)>();
    let page_sizes_rx = Rc::new(RefCell::new(page_sizes_rx));
    {
        let path = document_path.clone();
        let wake = dialog_wake.clone();
        let fallback_tx = page_sizes_tx.clone();
        let spawned = thread::Builder::new()
            .name("gpdfview-print-page-sizes".into())
            .spawn(move || {
                let sizes = inspect_pdf_page_sizes(&path).unwrap_or_default();
                let encrypted = inspect_pdf(&path)
                    .map(|info| info.encrypted)
                    .unwrap_or(false);
                let _ = page_sizes_tx.send((sizes, encrypted));
                wake();
            });
        if spawned.is_err() {
            // Sem a inspeção, assume protegido: compõe local e o
            // aviso de desproteção aparece — nunca finge que sabe.
            let _ = fallback_tx.send((PageSizes::default(), true));
            dialog_wake();
        }
    }

    // Lê a escolha atual dos controles. É a única fonte para o
    // envio, a prévia, o resumo e a memória. Nada é zerado em
    // silêncio: cópias/frente e verso escolhidos para arquivo
    // continuam na escolha e a validação recusa com mensagem.
    let collect_choice = {
        let range_combo = range_combo.clone();
        let from_spin = from_spin.clone();
        let to_spin = to_spin.clone();
        let copies_spin = copies_spin.clone();
        let collate_check = collate_check.clone();
        let destination_combo = destination_combo.clone();
        let file_path = file_path.clone();
        let paper_combo = paper_combo.clone();
        let orientation_combo = orientation_combo.clone();
        let scale_combo = scale_combo.clone();
        let scale_spin = scale_spin.clone();
        let margin_spin = margin_spin.clone();
        let per_sheet_combo = per_sheet_combo.clone();
        let order_combo = order_combo.clone();
        let color_combo = color_combo.clone();
        let duplex_combo = duplex_combo.clone();
        let rotation_combo = rotation_combo.clone();
        let document_encrypted = document_encrypted.clone();
        Rc::new(move || {
            let mode = range_combo
                .active_id()
                .map(|id| id.to_string())
                .unwrap_or_else(|| "all".to_string());
            let (page_range, page_set) = page_selection(
                &mode,
                current_page,
                (
                    from_spin.value_as_int().max(1) as u32,
                    to_spin.value_as_int().max(1) as u32,
                ),
            );
            let destination = destination_combo
                .active_id()
                .map(|id| id.to_string())
                .unwrap_or_else(|| "default".to_string());
            let (printer, print_to_file) = if destination == "file" {
                (None, file_path.borrow().clone())
            } else if let Some(name) = destination.strip_prefix("printer:") {
                (Some(name.to_string()), None)
            } else {
                (None, None)
            };
            let duplex = duplex_combo
                .active_id()
                .map(|id| DuplexChoice::from_id(&id))
                .unwrap_or(DuplexChoice::OneSided);
            DialogChoice {
                options: PrintOptions {
                    page_range,
                    page_set,
                    copies: copies_spin.value_as_int().max(1) as u32,
                    collate: collate_check.is_active(),
                    printer,
                    print_to_file,
                    orientation: match orientation_combo.active_id().as_deref() {
                        Some("landscape") => PrintOrientation::Landscape,
                        Some("portrait") => PrintOrientation::Portrait,
                        _ => PrintOrientation::Auto,
                    },
                    scale: match scale_combo.active_id().as_deref() {
                        Some("actual") => PrintScale::ActualSize,
                        Some("percent") => {
                            PrintScale::Percent(scale_spin.value_as_int().clamp(10, 400) as u32)
                        }
                        _ => PrintScale::FitToPage,
                    },
                    paper: paper_combo
                        .active_id()
                        .map(|id| paper_size_by_name(&id))
                        .unwrap_or(PAPER_SIZES[0]),
                    margin_mm: margin_spin.value(),
                    pages_per_sheet: per_sheet_combo
                        .active_id()
                        .and_then(|id| id.parse::<u32>().ok())
                        .unwrap_or(1),
                    sheet_order: match order_combo.active_id().as_deref() {
                        Some("columns") => SheetOrder::ColumnsFirst,
                        _ => SheetOrder::RowsFirst,
                    },
                    color: match color_combo.active_id().as_deref() {
                        Some("gray") => PrintColor::Grayscale,
                        _ => PrintColor::Color,
                    },
                    duplex: duplex.options_duplex(),
                    rotation: rotation_combo
                        .active_id()
                        .and_then(|id| id.parse::<i32>().ok())
                        .unwrap_or(0),
                    manual_duplex_pass: None,
                    overwrite_existing: false,
                    preserve_page_sizes: false,
                    document_encrypted: document_encrypted.get(),
                    // Imprimir/salvar pelo diálogo é o uso
                    // permitido; quem respeita cópia proibida é
                    // extrair páginas.
                    respect_copy_permission: false,
                },
                duplex,
            }
        })
    };

    // Suporte a duplex automático para a validação: Some(true/false)
    // quando a impressora anunciou; None quando não deu para saber.
    let automatic_support = {
        let duplex_supported = duplex_supported.clone();
        Rc::new(move || {
            duplex_supported
                .borrow()
                .as_ref()
                .map(|supported| supported.iter().any(|option| *option != Duplex::OneSided))
        })
    };

    // Atualiza resumo, caminho, avisos, navegação da prévia e o
    // rótulo do botão a partir da escolha atual. Conta pura e
    // barata: roda a cada mudança de controle, sem renderizar.
    // A prévia só some quando a seleção não tem folha para mostrar
    // (intervalo inválido/vazio); opção incompatível com o destino
    // aparece como erro no resumo, com a prévia ainda visível.
    let refresh_summary = {
        let collect_choice = collect_choice.clone();
        let automatic_support = automatic_support.clone();
        let summary_label = summary_label.clone();
        let path_label = path_label.clone();
        let warning_label = warning_label.clone();
        let sheet_label = sheet_label.clone();
        let previous_sheet_button = previous_sheet_button.clone();
        let next_sheet_button = next_sheet_button.clone();
        let submit_button = submit_button.clone();
        let sheet_index = sheet_index.clone();
        let total_sheets = total_sheets.clone();
        let preview_blocked = preview_blocked.clone();
        let page_sizes = page_sizes.clone();
        let dialog_wake = dialog_wake.clone();
        Rc::new(move || {
            let choice = collect_choice();
            let validated = validate_choice(&choice, page_count, automatic_support());
            let summary = match &validated {
                Ok(validated) => Ok(validated.summary.clone()),
                Err(_) => print_summary(&choice.options, page_count, choice.duplex.is_manual()),
            };
            match summary {
                Ok(summary) => {
                    *preview_blocked.borrow_mut() = None;
                    let total = summary.composed_sheets_per_copy.max(1);
                    total_sheets.set(total);
                    if sheet_index.get() >= total {
                        sheet_index.set(total - 1);
                    }
                    match &validated {
                        Ok(_) => summary_label.set_text(&summary.describe_pt()),
                        Err(error) => {
                            summary_label.set_text(&format!("Não dá para imprimir assim: {error}"))
                        }
                    }
                    let decision = if choice.is_file() {
                        let sizes = page_sizes.borrow();
                        print_path_for_file(&choice.options, sizes.as_deref())
                    } else {
                        print_path(&choice.options)
                    };
                    let mut path_text = format!("Envio: {}.", decision.reason_pt);
                    for note in &decision.notes_pt {
                        path_text.push_str(&format!("\n{note}"));
                    }
                    path_label.set_text(&path_text);
                    let warnings = match &validated {
                        Ok(validated) => choice_warnings(&choice, validated),
                        Err(_) => Vec::new(),
                    };
                    warning_label.set_text(&warnings.join("\n"));
                    warning_label.set_visible(!warnings.is_empty());
                    let side = preview_sheet_side(choice.duplex.is_manual(), sheet_index.get())
                        .map(|side| format!(" ({side})"))
                        .unwrap_or_default();
                    sheet_label
                        .set_text(&format!("Folha {} de {total}{side}", sheet_index.get() + 1));
                    previous_sheet_button.set_sensitive(sheet_index.get() > 0);
                    next_sheet_button.set_sensitive(sheet_index.get() + 1 < total);
                }
                Err(error) => {
                    *preview_blocked.borrow_mut() = Some(error.clone());
                    total_sheets.set(0);
                    summary_label.set_text(&format!("Não dá para imprimir assim: {error}"));
                    path_label.set_text("");
                    warning_label.set_visible(false);
                    sheet_label.set_text("Folha –");
                    previous_sheet_button.set_sensitive(false);
                    next_sheet_button.set_sensitive(false);
                }
            }
            // Resumo atualizado: se a prévia está suja, o tratador do
            // diálogo gera a nova (acorde por evento, sem timer).
            dialog_wake();
            submit_button.set_label(if choice.is_file() {
                "Salvar PDF"
            } else if validated
                .as_ref()
                .ok()
                .and_then(|validated| validated.manual_plan.as_ref())
                .is_some_and(|plan| plan.needs_flip())
            {
                "Imprimir a frente"
            } else {
                "Imprimir"
            });
        })
    };

    // Mudança feita pela pessoa: marca, limpa a nota anterior,
    // agenda prévia nova e atualiza o resumo na hora.
    let user_changed = {
        let applying = applying.clone();
        let controls_touched = controls_touched.clone();
        let preview_dirty = preview_dirty.clone();
        let dialog_status = dialog_status.clone();
        let refresh_summary = refresh_summary.clone();
        Rc::new(move || {
            if applying.get() {
                return;
            }
            controls_touched.set(true);
            dialog_status.set_text("");
            preview_dirty.set(true);
            refresh_summary();
        })
    };

    // Reconstrói a lista de frente e verso conforme o anunciado:
    // um lado só e manual sempre; automático só quando a
    // impressora anuncia (ou quando não deu para confirmar, com
    // aviso). Se a escolha atual some da lista, cai para o manual
    // com aviso visível — nunca para um lado só em silêncio.
    let rebuild_duplex_items = {
        let duplex_combo = duplex_combo.clone();
        let duplex_note = duplex_note.clone();
        let applying = applying.clone();
        let dialog_status = dialog_status.clone();
        Rc::new(move |supported: Option<&Vec<Duplex>>, is_file: bool| {
            let current = duplex_combo
                .active_id()
                .map(|id| DuplexChoice::from_id(&id))
                .unwrap_or(DuplexChoice::OneSided);
            let has_long = supported.is_none_or(|list| list.contains(&Duplex::LongEdge));
            let has_short = supported.is_none_or(|list| list.contains(&Duplex::ShortEdge));
            applying.set(true);
            duplex_combo.remove_all();
            duplex_combo.append(
                Some(DuplexChoice::OneSided.id()),
                DuplexChoice::OneSided.label_pt(),
            );
            if has_long {
                duplex_combo.append(
                    Some(DuplexChoice::AutomaticLongEdge.id()),
                    DuplexChoice::AutomaticLongEdge.label_pt(),
                );
            }
            if has_short {
                duplex_combo.append(
                    Some(DuplexChoice::AutomaticShortEdge.id()),
                    DuplexChoice::AutomaticShortEdge.label_pt(),
                );
            }
            duplex_combo.append(
                Some(DuplexChoice::Manual.id()),
                DuplexChoice::Manual.label_pt(),
            );
            let available = match current {
                DuplexChoice::AutomaticLongEdge => has_long,
                DuplexChoice::AutomaticShortEdge => has_short,
                _ => true,
            };
            if available {
                duplex_combo.set_active_id(Some(current.id()));
            } else {
                duplex_combo.set_active_id(Some(DuplexChoice::Manual.id()));
                dialog_status.set_text(
                    "Esta impressora não anuncia frente e verso automático, \
                     então a escolha foi trocada para o manual (você vira a \
                     pilha).",
                );
            }
            applying.set(false);
            if is_file {
                duplex_note.set_text(
                    "Frente e verso não se aplica a salvar como PDF: deixe \
                     “Um lado só” ou escolha uma impressora.",
                );
                duplex_note.set_visible(true);
            } else {
                match supported {
                    Some(list) if list.iter().all(|option| *option == Duplex::OneSided) => {
                        duplex_note.set_text(
                            "Esta impressora não anuncia frente e verso \
                             automático. O manual funciona em qualquer \
                             impressora: você vira a pilha.",
                        );
                        duplex_note.set_visible(true);
                    }
                    None => {
                        duplex_note.set_text(
                            "Não foi possível confirmar se esta impressora \
                             vira a folha sozinha. Se escolher automático e \
                             sair um lado só, use o manual.",
                        );
                        duplex_note.set_visible(true);
                    }
                    Some(_) => duplex_note.set_visible(false),
                }
            }
        })
    };

    // Aplica as opções lembradas de uma impressora, se houver.
    // Devolve verdadeiro quando aplicou (para a nota no diálogo).
    let apply_remembered = {
        let remembered_by_printer = remembered_by_printer.clone();
        let paper_combo = paper_combo.clone();
        let orientation_combo = orientation_combo.clone();
        let scale_combo = scale_combo.clone();
        let scale_percent_label = scale_percent_label.clone();
        let scale_spin = scale_spin.clone();
        let color_combo = color_combo.clone();
        let duplex_combo = duplex_combo.clone();
        let per_sheet_combo = per_sheet_combo.clone();
        let margin_spin = margin_spin.clone();
        let order_combo = order_combo.clone();
        let applying = applying.clone();
        let dialog_status = dialog_status.clone();
        Rc::new(move |printer: &str| -> bool {
            let Some(remembered) = remembered_by_printer.get(printer) else {
                return false;
            };
            applying.set(true);
            paper_combo.set_active_id(Some(&remembered.paper));
            orientation_combo.set_active_id(Some(&remembered.orientation));
            scale_combo.set_active_id(Some(&remembered.scale));
            scale_spin.set_value(f64::from(remembered.scale_percent));
            scale_spin.set_sensitive(remembered.scale == "percent");
            scale_spin.set_visible(remembered.scale == "percent");
            scale_percent_label.set_visible(remembered.scale == "percent");
            color_combo.set_active_id(Some(&remembered.color));
            per_sheet_combo.set_active_id(Some(&remembered.pages_per_sheet.to_string()));
            order_combo.set_sensitive(remembered.pages_per_sheet > 1);
            margin_spin.set_value(remembered.margin_mm);
            order_combo.set_active_id(Some(&remembered.sheet_order));
            duplex_combo.set_active_id(Some(&remembered.duplex));
            if duplex_combo.active_id().as_deref() != Some(remembered.duplex.as_str()) {
                // Automático lembrado, mas esta impressora não
                // anuncia: manual, com aviso, nunca um lado só.
                duplex_combo.set_active_id(Some(DuplexChoice::Manual.id()));
                dialog_status.set_text(
                    "As opções lembradas pediam frente e verso automático, \
                     mas esta impressora não anuncia: trocado para o manual \
                     (você vira a pilha).",
                );
            }
            applying.set(false);
            true
        })
    };

    // Consulta o frente e verso anunciado pela impressora, fora da
    // thread da interface, com cache por impressora. Enquanto não
    // volta, o estado é "não confirmado" (automático oferecido com
    // aviso; o manual sempre funciona).
    let update_duplex = {
        let duplex_cache = duplex_cache.clone();
        let duplex_pending = duplex_pending.clone();
        let duplex_tx = duplex_tx.clone();
        let duplex_supported = duplex_supported.clone();
        let rebuild_duplex_items = rebuild_duplex_items.clone();
        let preview_dirty = preview_dirty.clone();
        let refresh_summary = refresh_summary.clone();
        let backend = backend.clone();
        let dialog_wake = dialog_wake.clone();
        Rc::new(move |printer: Option<String>, is_file: bool| {
            let Some(printer) = printer else {
                *duplex_supported.borrow_mut() = None;
                rebuild_duplex_items(None, is_file);
                preview_dirty.set(true);
                refresh_summary();
                return;
            };
            if let Some(supported) = duplex_cache.borrow().get(&printer).cloned() {
                *duplex_supported.borrow_mut() = supported.clone();
                rebuild_duplex_items(supported.as_ref(), is_file);
                preview_dirty.set(true);
                refresh_summary();
                return;
            }
            *duplex_supported.borrow_mut() = None;
            rebuild_duplex_items(None, is_file);
            preview_dirty.set(true);
            refresh_summary();
            if !duplex_pending.borrow_mut().insert(printer.clone()) {
                return;
            }
            let backend = backend.clone();
            let tx = duplex_tx.clone();
            let printer_for_thread = printer.clone();
            let wake = dialog_wake.clone();
            let spawned = thread::Builder::new()
                .name("gpdfview-printer-duplex".into())
                .spawn(move || {
                    let supported = printer_duplex_options(&backend, &printer_for_thread);
                    let _ = tx.send((printer_for_thread, supported));
                    wake();
                });
            if spawned.is_err() {
                duplex_pending.borrow_mut().remove(&printer);
            }
        })
    };

    // Liga os controles entre si.
    {
        let destination_combo = destination_combo.clone();
        let file_path_label = file_path_label.clone();
        let choose_file_button = choose_file_button.clone();
        let applying = applying.clone();
        let controls_touched = controls_touched.clone();
        let destination_touched = destination_touched.clone();
        let dialog_status = dialog_status.clone();
        let update_duplex = update_duplex.clone();
        let apply_remembered = apply_remembered.clone();
        let preview_dirty = preview_dirty.clone();
        let refresh_summary = refresh_summary.clone();
        destination_combo.connect_changed(move |combo| {
            let by_program = applying.get();
            if !by_program {
                destination_touched.set(true);
                controls_touched.set(true);
                dialog_status.set_text("");
            }
            let destination = combo
                .active_id()
                .map(|id| id.to_string())
                .unwrap_or_else(|| "default".to_string());
            let is_file = destination == "file";
            file_path_label.set_visible(is_file);
            choose_file_button.set_visible(is_file);
            let printer = destination
                .strip_prefix("printer:")
                .map(|name| name.to_string());
            update_duplex(printer.clone(), is_file);
            // Memória por impressora: na troca feita pela pessoa,
            // aplica sempre; na chegada da descoberta, só se ela
            // ainda não mexeu nas opções.
            if let Some(printer) = &printer {
                if (!by_program || !controls_touched.get())
                    && apply_remembered(printer)
                    && dialog_status.text().is_empty()
                {
                    dialog_status.set_text(&format!(
                        "Opções lembradas da impressora {printer} aplicadas."
                    ));
                }
            }
            preview_dirty.set(true);
            refresh_summary();
        });
    }
    {
        let range_combo = range_combo.clone();
        let from_label = from_label.clone();
        let from_spin = from_spin.clone();
        let to_label = to_label.clone();
        let to_spin = to_spin.clone();
        let user_changed = user_changed.clone();
        range_combo.connect_changed(move |combo| {
            let custom = combo.active_id().as_deref() == Some("range");
            from_label.set_visible(custom);
            from_spin.set_visible(custom);
            from_spin.set_sensitive(custom);
            to_label.set_visible(custom);
            to_spin.set_visible(custom);
            to_spin.set_sensitive(custom);
            user_changed();
        });
    }
    {
        let copies_spin = copies_spin.clone();
        let collate_check = collate_check.clone();
        let user_changed = user_changed.clone();
        copies_spin.connect_value_changed(move |spin| {
            collate_check.set_sensitive(spin.value_as_int() > 1);
            user_changed();
        });
    }
    {
        let scale_combo = scale_combo.clone();
        let scale_percent_label = scale_percent_label.clone();
        let scale_spin = scale_spin.clone();
        let user_changed = user_changed.clone();
        scale_combo.connect_changed(move |combo| {
            let percent = combo.active_id().as_deref() == Some("percent");
            scale_percent_label.set_visible(percent);
            scale_spin.set_visible(percent);
            scale_spin.set_sensitive(percent);
            user_changed();
        });
    }
    {
        let per_sheet_combo = per_sheet_combo.clone();
        let order_combo = order_combo.clone();
        let scale_combo = scale_combo.clone();
        let applying = applying.clone();
        let dialog_status = dialog_status.clone();
        let user_changed = user_changed.clone();
        let previous_per_sheet = Rc::new(Cell::new(1u32));
        per_sheet_combo.connect_changed(move |combo| {
            let per_sheet = combo
                .active_id()
                .and_then(|id| id.parse::<u32>().ok())
                .unwrap_or(1);
            order_combo.set_sensitive(per_sheet > 1);
            // Várias páginas por folha em tamanho real sairia
            // cortado: ao ligar o modo, a escala vira "ajustar",
            // com aviso. Se a pessoa voltar ao tamanho real depois,
            // o aviso de corte fica visível no resumo.
            let auto_fit = !applying.get()
                && previous_per_sheet.get() == 1
                && per_sheet > 1
                && scale_combo.active_id().as_deref() == Some("actual");
            previous_per_sheet.set(per_sheet);
            user_changed();
            if auto_fit {
                scale_combo.set_active_id(Some("fit"));
                dialog_status.set_text(
                    "Escala trocada para “Ajustar à página”: em tamanho real, \
                     várias páginas por folha sairiam cortadas.",
                );
            }
        });
    }
    for widget in [
        margin_spin.clone(),
        scale_spin.clone(),
        from_spin.clone(),
        to_spin.clone(),
    ] {
        let user_changed = user_changed.clone();
        widget.connect_value_changed(move |_| user_changed());
    }
    for combo in [
        paper_combo.clone(),
        orientation_combo.clone(),
        color_combo.clone(),
        duplex_combo.clone(),
        rotation_combo.clone(),
        order_combo.clone(),
    ] {
        let user_changed = user_changed.clone();
        combo.connect_changed(move |_| user_changed());
    }
    {
        let collate_check = collate_check.clone();
        let user_changed = user_changed.clone();
        collate_check.connect_toggled(move |_| user_changed());
    }
    // Navegação da prévia por folha (nunca renderiza o documento
    // inteiro: só a folha pedida).
    {
        let sheet_index = sheet_index.clone();
        let preview_dirty = preview_dirty.clone();
        let refresh_summary = refresh_summary.clone();
        previous_sheet_button.connect_clicked(move |_| {
            sheet_index.set(sheet_index.get().saturating_sub(1));
            preview_dirty.set(true);
            refresh_summary();
        });
    }
    {
        let sheet_index = sheet_index.clone();
        let total_sheets = total_sheets.clone();
        let preview_dirty = preview_dirty.clone();
        let refresh_summary = refresh_summary.clone();
        next_sheet_button.connect_clicked(move |_| {
            let total = total_sheets.get().max(1);
            sheet_index.set((sheet_index.get() + 1).min(total - 1));
            preview_dirty.set(true);
            refresh_summary();
        });
    }

    // Escolha do arquivo de destino: abre na pasta do documento,
    // filtrando PDF, e completa a extensão se faltar.
    {
        let file_path = file_path.clone();
        let file_path_label = file_path_label.clone();
        let user_changed = user_changed.clone();
        let window = controller.window.clone();
        let document_dir = document_path.parent().map(|parent| parent.to_path_buf());
        choose_file_button.connect_clicked(move |_| {
            let file_dialog = gtk::FileChooserNative::builder()
                .title("Salvar PDF")
                .action(gtk::FileChooserAction::Save)
                .transient_for(&window)
                .modal(true)
                .build();
            file_dialog.set_current_name(&default_file_name);
            if let Some(dir) = &document_dir {
                let folder = gtk::gio::File::for_path(dir);
                let _ = file_dialog.set_current_folder(Some(&folder));
            }
            let filter = gtk::FileFilter::new();
            filter.set_name(Some("Documentos PDF"));
            filter.add_mime_type("application/pdf");
            filter.add_pattern("*.pdf");
            file_dialog.add_filter(&filter);
            let file_path = file_path.clone();
            let file_path_label = file_path_label.clone();
            let user_changed = user_changed.clone();
            file_dialog.connect_response(move |dialog, response| {
                if response == gtk::ResponseType::Accept {
                    if let Some(path) = dialog.file().and_then(|file| file.path()) {
                        let path = if path
                            .extension()
                            .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"))
                        {
                            path
                        } else {
                            path.with_extension("pdf")
                        };
                        file_path_label.set_text(&path.display().to_string());
                        *file_path.borrow_mut() = Some(path);
                        user_changed();
                    }
                }
                dialog.destroy();
            });
            file_dialog.show();
        });
    }

    // Aplica o resultado da descoberta de impressoras ao diálogo,
    // sem fechar nem reabrir: preenche o destino, pré-seleciona a
    // última impressora usada (ou a padrão, ou a primeira) e mostra
    // o erro em português quando ela falha. Se a pessoa já escolheu
    // um destino na mão, a escolha dela fica.
    let apply_discovery = {
        let destination_combo = destination_combo.clone();
        let discovery_spinner = discovery_spinner.clone();
        let discovery_label = discovery_label.clone();
        let retry_discovery_button = retry_discovery_button.clone();
        let destination_touched = destination_touched.clone();
        let applying = applying.clone();
        Rc::new(move |result: PrinterDiscoveryResult| {
            discovery_spinner.stop();
            discovery_spinner.set_visible(false);
            let previous = destination_combo
                .active_id()
                .map(|id| id.to_string())
                .unwrap_or_default();
            let user_chose = destination_touched.get();
            applying.set(true);
            destination_combo.remove_all();
            let target = match result {
                Ok(printers) if !printers.is_empty() => {
                    for printer in &printers {
                        let label = if printer.is_default {
                            format!("{} (padrão)", printer.name)
                        } else {
                            printer.name.clone()
                        };
                        destination_combo
                            .append(Some(&format!("printer:{}", printer.name)), &label);
                    }
                    destination_combo.append(Some("file"), "Salvar como PDF…");
                    discovery_label.set_visible(false);
                    retry_discovery_button.set_visible(false);
                    if user_chose
                        && (previous == "file"
                            || printers
                                .iter()
                                .any(|printer| previous == format!("printer:{}", printer.name)))
                    {
                        previous
                    } else if let Some(last) = last_printer
                        .as_ref()
                        .filter(|last| printers.iter().any(|printer| &printer.name == *last))
                    {
                        format!("printer:{last}")
                    } else {
                        let chosen = printers
                            .iter()
                            .find(|printer| printer.is_default)
                            .unwrap_or(&printers[0]);
                        format!("printer:{}", chosen.name)
                    }
                }
                Ok(_) => {
                    destination_combo.append(Some("none"), "Nenhuma impressora encontrada");
                    destination_combo.append(Some("file"), "Salvar como PDF…");
                    discovery_label.set_text(
                        "Nenhuma impressora foi encontrada. Verifique se ela está \
                         ligada e conectada e toque em “Procurar de novo”; você \
                         ainda pode salvar como PDF.",
                    );
                    discovery_label.set_visible(true);
                    retry_discovery_button.set_visible(true);
                    if user_chose && previous == "file" {
                        previous
                    } else {
                        "file".to_string()
                    }
                }
                Err(error) => {
                    destination_combo.append(Some("default"), "Impressora padrão do sistema");
                    destination_combo.append(Some("file"), "Salvar como PDF…");
                    discovery_label.set_text(&error);
                    discovery_label.set_visible(true);
                    retry_discovery_button.set_visible(true);
                    if user_chose && (previous == "file" || previous == "default") {
                        previous
                    } else {
                        "file".to_string()
                    }
                }
            };
            destination_combo.set_active_id(Some(&target));
            applying.set(false);
        })
    };

    let start_discovery = {
        let backend = backend.clone();
        let dialog_wake = dialog_wake.clone();
        let discovery_rx = discovery_rx.clone();
        let discovery_spinner = discovery_spinner.clone();
        let discovery_label = discovery_label.clone();
        let retry_discovery_button = retry_discovery_button.clone();
        Rc::new(move |force_refresh: bool| {
            discovery_spinner.set_visible(true);
            discovery_spinner.start();
            discovery_label.set_text("Procurando impressoras…");
            discovery_label.set_visible(true);
            retry_discovery_button.set_visible(false);
            *discovery_rx.borrow_mut() = Some(discover_printers_async(
                backend.clone(),
                force_refresh,
                Some(dialog_wake.clone()),
            ));
        })
    };
    {
        let start_discovery = start_discovery.clone();
        retry_discovery_button.connect_clicked(move |_| start_discovery(true));
    }

    // Tratador único do diálogo, acordado por evento: entrega
    // descoberta, frente e verso e tamanhos na thread da interface e
    // gera a prévia quando ela está suja. Sem timer de espera; em
    // janela estreita a prévia empilha (orientação pela largura).
    {
        let content = content.clone();
        let dialog_for_width = dialog.clone();
        dialog.connect_notify_local(Some("width"), move |dialog, _| {
            let orientation = if dialog.width() > 0 && dialog.width() < 780 {
                gtk::Orientation::Vertical
            } else {
                gtk::Orientation::Horizontal
            };
            if content.orientation() != orientation {
                content.set_orientation(orientation);
            }
        });
        let _ = dialog_for_width;
    }
    {
        let dialog_weak = dialog.downgrade();
        let discovery_rx = discovery_rx.clone();
        let apply_discovery = apply_discovery.clone();
        let duplex_rx = duplex_rx.clone();
        let duplex_cache = duplex_cache.clone();
        let duplex_pending = duplex_pending.clone();
        let duplex_supported = duplex_supported.clone();
        let rebuild_duplex_items = rebuild_duplex_items.clone();
        let destination_combo = destination_combo.clone();
        let preview_dirty = preview_dirty.clone();
        let refresh_summary = refresh_summary.clone();
        let page_sizes = page_sizes.clone();
        let page_sizes_rx = page_sizes_rx.clone();
        let document_encrypted = document_encrypted.clone();
        let picture_weak = preview_picture.downgrade();
        let error_weak = preview_error_label.downgrade();
        let preview_rx = preview_rx.clone();
        let preview_generation = preview_generation.clone();
        let preview_blocked = preview_blocked.clone();
        let sheet_index = sheet_index.clone();
        let collect_choice = collect_choice.clone();
        let path = document_path.clone();
        let dialog_wake = dialog_wake.clone();
        let token = crate::ui_dispatch::register(Rc::new(move || {
            if dialog_weak.upgrade().is_none() {
                return false;
            }
            let discovery_result = {
                let mut pending = discovery_rx.borrow_mut();
                match pending.as_ref().map(|rx| rx.try_recv()) {
                    Some(Ok(result)) => {
                        *pending = None;
                        Some(result)
                    }
                    Some(Err(mpsc::TryRecvError::Disconnected)) => {
                        *pending = None;
                        Some(Err(
                            "Não foi possível procurar as impressoras. Verifique se o \
                             serviço de impressão (CUPS) está ativo e tente de novo; \
                             você ainda pode salvar como PDF."
                                .to_string(),
                        ))
                    }
                    _ => None,
                }
            };
            if let Some(result) = discovery_result {
                apply_discovery(result);
            }
            if let Ok(rx) = page_sizes_rx.try_borrow_mut() {
                if let Ok((sizes, encrypted)) = rx.try_recv() {
                    *page_sizes.borrow_mut() = Some(sizes);
                    document_encrypted.set(encrypted);
                    refresh_summary();
                }
            }
            if let Ok(rx) = duplex_rx.try_borrow_mut() {
                while let Ok((printer, supported)) = rx.try_recv() {
                    duplex_pending.borrow_mut().remove(&printer);
                    duplex_cache
                        .borrow_mut()
                        .insert(printer.clone(), supported.clone());
                    let selected = destination_combo
                        .active_id()
                        .and_then(|id| id.strip_prefix("printer:").map(str::to_string));
                    if selected.as_deref() == Some(printer.as_str()) {
                        *duplex_supported.borrow_mut() = supported.clone();
                        rebuild_duplex_items(supported.as_ref(), false);
                        preview_dirty.set(true);
                        refresh_summary();
                    }
                }
            }
            // Prévia da folha pedida, pelo serviço com dono e
            // geração (coalescida na fila). Erro de prévia aparece
            // e a imagem some: nunca fica prévia velha fingindo ser
            // a atual. Prévia cancelada (controle mexeu, diálogo
            // fechou, clicou Imprimir) não é erro: a nova já vem
            // ou ninguém mais quer ver.
            {
                let pending = preview_rx.borrow_mut().take();
                if let Some((generation, rx)) = pending {
                    match rx.try_recv() {
                        Ok(result) => {
                            if generation == preview_generation.get() {
                                match result {
                                    Ok(image) => {
                                        if let Some(picture) = picture_weak.upgrade() {
                                            let bytes = gtk::glib::Bytes::from_owned(image.pixels);
                                            let texture = gtk::gdk::MemoryTexture::new(
                                                image.width,
                                                image.height,
                                                gtk::gdk::MemoryFormat::B8g8r8a8Premultiplied,
                                                &bytes,
                                                image.stride,
                                            );
                                            picture.set_paintable(Some(&texture));
                                        }
                                        if let Some(error_label) = error_weak.upgrade() {
                                            error_label.set_visible(false);
                                        }
                                    }
                                    Err(error) if error.contains("cancelada") => {}
                                    Err(error) => {
                                        if let Some(picture) = picture_weak.upgrade() {
                                            picture.set_paintable(gtk::gdk::Paintable::NONE);
                                        }
                                        if let Some(error_label) = error_weak.upgrade() {
                                            error_label.set_text(&format!(
                                                "Não foi possível gerar a prévia: {error}"
                                            ));
                                            error_label.set_visible(true);
                                        }
                                    }
                                }
                            }
                        }
                        Err(mpsc::TryRecvError::Empty) => {
                            *preview_rx.borrow_mut() = Some((generation, rx));
                        }
                        Err(mpsc::TryRecvError::Disconnected) => {}
                    }
                }
            }
            if preview_dirty.get() {
                preview_dirty.set(false);
                let generation = preview_generation.get() + 1;
                preview_generation.set(generation);
                if let Some(blocked) = preview_blocked.borrow().clone() {
                    if let Some(picture) = picture_weak.upgrade() {
                        picture.set_paintable(gtk::gdk::Paintable::NONE);
                    }
                    if let Some(error_label) = error_weak.upgrade() {
                        error_label.set_text(&format!("Prévia indisponível: {blocked}"));
                        error_label.set_visible(true);
                    }
                } else {
                    let options = collect_choice().options;
                    let sheet = sheet_index.get();
                    let rx = request_print_preview(
                        preview_owner,
                        generation,
                        &path,
                        &options,
                        sheet,
                        480,
                        dialog_wake.clone(),
                    );
                    *preview_rx.borrow_mut() = Some((generation, rx));
                }
            }
            true
        }));
        dialog_token.store(token, std::sync::atomic::Ordering::Relaxed);
    }

    if cups_available {
        match cached_printers() {
            Some(printers) => apply_discovery(Ok(printers)),
            None => start_discovery(false),
        }
    } else {
        // Sem CUPS, o destino já é arquivo: nota do frente e verso
        // e resumo coerentes desde a abertura.
        rebuild_duplex_items(None, true);
    }
    refresh_summary();

    // Envio de verdade, depois de validado (e confirmado, nas
    // cópias do manual). Erro imediato mantém o diálogo aberto com
    // as opções intactas; sucesso fecha e o fluxo guiado assume.
    let do_submit: Rc<dyn Fn(DialogChoice, Option<ManualDuplexPlan>)> = {
        let controller = controller.clone();
        let dialog = dialog.clone();
        let dialog_status = dialog_status.clone();
        Rc::new(
            move |choice: DialogChoice, manual_plan: Option<ManualDuplexPlan>| {
                // Clicou Imprimir: prévia enfileirada que ninguém
                // mais quer não segura o envio.
                cancel_print_previews(preview_owner);
                // Lembra as opções desta impressora para a próxima vez
                // (intervalo/cópias/arquivo nunca entram na memória).
                if let Some(printer) = &choice.options.printer {
                    let mut settings = crate::session::current_app_settings();
                    settings
                        .print_options_by_printer
                        .insert(printer.clone(), remembered_from_choice(&choice));
                    settings.last_printer = Some(printer.clone());
                    if let Err(error) = crate::session::save_current_app_settings(&settings) {
                        controller.show_toast(&format!(
                            "Não foi possível lembrar as opções desta impressora: {error}"
                        ));
                    }
                }
                let result = if let Some(plan) = &manual_plan {
                    controller.submit_manual_pass(&choice.options, plan, ManualPassKind::Front)
                } else if choice.is_file() {
                    controller.submit_print_job(
                        choice.options.clone(),
                        PrintExpectation::File {
                            options: choice.options.clone(),
                        },
                    )
                } else {
                    controller.submit_print_job(choice.options.clone(), PrintExpectation::Normal)
                };
                match result {
                    Ok(()) => dialog.close(),
                    Err(error) => {
                        dialog_status.set_text(&format!("Falha na impressão: {error}"));
                    }
                }
            },
        )
    };

    {
        let dialog = dialog.clone();
        cancel_button.connect_clicked(move |_| dialog.close());
    }
    // Fechar o diálogo (botão, Esc, janela) cancela a prévia
    // enfileirada: ela não tem mais para onde ir.
    dialog.connect_close_request(move |_| {
        cancel_print_previews(preview_owner);
        gtk::glib::Propagation::Proceed
    });
    {
        let destination_combo = destination_combo.clone();
        let collect_choice = collect_choice.clone();
        let automatic_support = automatic_support.clone();
        let dialog_status = dialog_status.clone();
        let refresh_summary = refresh_summary.clone();
        let do_submit = do_submit.clone();
        let dialog = dialog.clone();
        submit_button.connect_clicked(move |_| {
            match destination_combo.active_id().as_deref() {
                Some("searching") => {
                    dialog_status.set_text(
                        "Aguarde um instante: ainda estamos procurando as impressoras. \
                         Você já pode escolher “Salvar como PDF…” se preferir.",
                    );
                    return;
                }
                Some("none") => {
                    dialog_status.set_text(
                        "Nenhuma impressora foi encontrada. Toque em “Procurar de novo” \
                         ou escolha “Salvar como PDF…”.",
                    );
                    return;
                }
                _ => {}
            }
            let choice = collect_choice();
            if !choice.is_file() && !cups_available {
                dialog_status.set_text(
                    "Impressão indisponível: o comando lp não foi encontrado. \
                     Escolha salvar como PDF.",
                );
                return;
            }
            // Validação antes de fechar: opção inválida ou
            // incompatível mostra a mensagem aqui e nada é enviado.
            let validated = match validate_choice(&choice, page_count, automatic_support()) {
                Ok(validated) => validated,
                Err(error) => {
                    dialog_status.set_text(&error);
                    refresh_summary();
                    return;
                }
            };
            let manual_plan = validated.manual_plan;
            // Cópias no manual: confirmação explícita, porque a
            // pilha junta as cópias e a ordem final exige separar.
            if let Some(plan) = &manual_plan {
                let front_sheets = plan
                    .passes
                    .first()
                    .map(|pass| pass.sheet_count())
                    .unwrap_or(0);
                if let Some(warning) = manual_copies_warning(plan.copies, front_sheets) {
                    let confirm = adw::AlertDialog::builder()
                        .heading("Imprimir várias cópias no frente e verso manual?")
                        .body(warning)
                        .build();
                    confirm.add_response("back", "Voltar");
                    confirm.add_response("print", "Imprimir assim mesmo");
                    confirm.set_response_appearance("print", adw::ResponseAppearance::Suggested);
                    confirm.set_default_response(Some("back"));
                    confirm.set_close_response("back");
                    let do_submit = do_submit.clone();
                    let choice = choice.clone();
                    let manual_plan = manual_plan.clone();
                    confirm.connect_response(None, move |_, response| {
                        if response == "print" {
                            do_submit(choice.clone(), manual_plan.clone());
                        }
                    });
                    confirm.present(Some(&dialog));
                    return;
                }
            }
            do_submit(choice, manual_plan);
        });
    }

    dialog.present();
}
