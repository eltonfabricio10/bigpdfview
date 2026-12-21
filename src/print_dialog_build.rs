//! Montagem dos widgets do diálogo de impressão (casca, prévia e
//! controles). Só construção: quem liga os sinais é
//! `print_dialog_wire`, quem lê a escolha é `print_dialog`.

// ComboBoxText é o controle aprovado do diálogo (depreciado no GTK).
#![allow(deprecated)]

use crate::dialogs::close_on_escape;
use crate::i18n::{tr, trf};
use crate::print_choice::DuplexChoice;
use crate::print_dialog::{
    attach_label, wrap_label, DestinationControls, DialogControls, DialogShell, PageControls,
    PreviewWidgets, SheetControls,
};
use crate::printing::PAPER_SIZES;
use adw::prelude::*;
use gtk4 as gtk;
use libadwaita as adw;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// Casca: janela do diálogo, grade à esquerda, prévia à direita e
/// ações embaixo (sempre visíveis; o conteúdo rola por dentro).
#[allow(deprecated)]
pub(crate) fn build_shell(parent: &adw::ApplicationWindow) -> DialogShell {
    let dialog = gtk::Window::new();
    dialog.set_transient_for(Some(parent));
    dialog.set_modal(true);
    dialog.set_title(Some(&tr("Print")));
    // Compacto e cabendo na janela mãe (980×780 estourava tela
    // baixa): o conteúdo rola por dentro e Imprimir/Cancelar
    // ficam sempre visíveis embaixo.
    let parent_width = parent.width();
    let parent_height = parent.height();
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
    let preview_title = gtk::Label::new(Some(&tr("Sheet preview")));
    preview_title.add_css_class("heading");
    preview_title.set_xalign(0.0);
    preview_panel.append(&preview_title);
    // Quadro da prévia de tamanho FIXO: a folha fica sempre
    // centrada nele, no tamanho proporcional dela, sem pular de
    // posição/tamanho ao trocar escala, opção ou folha. Antes o
    // quadro acompanhava a proporção da textura (retrato alto,
    // deitada baixo) e a folha "se mexia" dentro dele, empurrando
    // navegação e resumo junto. Escala muda o conteúdo desenhado
    // na folha, nunca o lugar da folha.
    let preview_picture = gtk::Picture::new();
    preview_picture.set_can_shrink(true);
    preview_picture.set_content_fit(gtk::ContentFit::Contain);
    preview_picture.set_size_request(262, 300);
    preview_picture.set_hexpand(false);
    preview_picture.set_vexpand(false);
    preview_picture.set_halign(gtk::Align::Center);
    preview_picture.set_valign(gtk::Align::Center);
    let preview_frame = gtk::Frame::new(None);
    preview_frame.set_size_request(262, 300);
    preview_frame.set_halign(gtk::Align::Center);
    preview_frame.set_valign(gtk::Align::Start);
    preview_frame.set_child(Some(&preview_picture));
    preview_panel.append(&preview_frame);
    let preview_nav = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    // Navegação da prévia por ícone (pedido do Elton); o texto
    // fica no tooltip, para quem não conhece a seta.
    let previous_sheet_button = gtk::Button::from_icon_name("bigpdfview-chevron-left-symbolic");
    previous_sheet_button.set_tooltip_text(Some(&tr("Previous sheet")));
    let sheet_label = gtk::Label::new(Some(&tr("Sheet –")));
    sheet_label.set_hexpand(true);
    sheet_label.set_halign(gtk::Align::Center);
    let next_sheet_button = gtk::Button::from_icon_name("bigpdfview-chevron-right-symbolic");
    next_sheet_button.set_tooltip_text(Some(&tr("Next sheet")));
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
    // Detalhes do envio recolhidos: motivo e notas só para quem
    // abrir. O resumo curto e os avisos que exigem decisão ficam
    // sempre visíveis, acima/abaixo daqui.
    let details_label = wrap_label(None);
    details_label.set_max_width_chars(40);
    details_label.add_css_class("dim-label");
    details_label.add_css_class("caption");
    details_label.set_margin_top(4);
    let details_expander = gtk::Expander::new(Some(&tr("Sending details")));
    details_expander.set_child(Some(&details_label));
    details_expander.set_expanded(false);
    preview_panel.append(&details_expander);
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
    let cancel_button = gtk::Button::with_label(&tr("Cancel"));
    let submit_button = gtk::Button::with_label(&tr("Print"));
    submit_button.add_css_class("suggested-action");
    actions.append(&cancel_button);
    actions.append(&submit_button);

    let root = gtk::Box::new(gtk::Orientation::Vertical, 6);
    root.append(&scrolled);
    root.append(&dialog_status);
    root.append(&actions);
    dialog.set_child(Some(&root));
    DialogShell {
        dialog,
        content,
        grid,
        preview: PreviewWidgets {
            picture: preview_picture,
            previous_sheet_button,
            sheet_label,
            next_sheet_button,
            error_label: preview_error_label,
            summary_label,
            details_expander,
            details_label,
            warning_label,
        },
        dialog_status,
        cancel_button,
        submit_button,
    }
}

/// Cartão de aviso em largura total: fundo discreto do tema
/// (classe `card` do libadwaita, clara/escura) com respiro interno,
/// para mensagem de erro/aviso não ficar misturada aos controles.
/// Tem × próprio: fechar esconde o bloco sem deixar buraco (a
/// linha da grade colapsa) e ele não volta sozinho nesta abertura
/// do diálogo — só um erro novo ou reabrir o diálogo mostra de
/// novo, com o "Procurar de novo" junto.
fn notice_card(child: &impl IsA<gtk::Widget>) -> gtk::Box {
    let card = gtk::Box::new(gtk::Orientation::Vertical, 0);
    card.add_css_class("card");
    let close_button = crate::ui_helpers::small_close_button(&tr("Close"));
    close_button.set_valign(gtk::Align::Start);
    let card_to_close = card.clone();
    close_button.connect_clicked(move |_| card_to_close.set_visible(false));
    let inner = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    inner.set_margin_top(10);
    inner.set_margin_bottom(10);
    inner.set_margin_start(12);
    inner.set_margin_end(6);
    child.set_hexpand(true);
    inner.append(child);
    inner.append(&close_button);
    card.append(&inner);
    card
}

/// Controles montados + destino de arquivo padrão.
pub(crate) struct BuiltControls {
    pub(crate) controls: DialogControls,
    pub(crate) file_path: Rc<RefCell<Option<PathBuf>>>,
    pub(crate) default_file_name: String,
}

pub(crate) fn build_controls(
    grid: &gtk::Grid,
    cups_available: bool,
    document_path: &Path,
    page_count: u32,
    document_rotation: i32,
    default_file_dir: Option<&Path>,
) -> BuiltControls {
    let mut row = 0;
    let (destination, file_path, default_file_name) = build_destination_controls(
        grid,
        &mut row,
        cups_available,
        document_path,
        default_file_dir,
    );
    let (pages, margin_spin, rotation_combo) =
        build_page_controls(grid, &mut row, page_count, document_rotation);
    let sheet = build_sheet_controls(grid, &mut row, margin_spin, rotation_combo);
    BuiltControls {
        controls: DialogControls {
            destination,
            pages,
            sheet,
        },
        file_path,
        default_file_name,
    }
}

/// Destino (impressora/arquivo), descoberta e arquivo padrão.
fn build_destination_controls(
    grid: &gtk::Grid,
    next_row: &mut i32,
    cups_available: bool,
    document_path: &Path,
    default_file_dir: Option<&Path>,
) -> (DestinationControls, Rc<RefCell<Option<PathBuf>>>, String) {
    let mut row = *next_row;
    // Aviso quando não há CUPS: bloco próprio em largura total,
    // separado dos controles — erro misturado entre componentes
    // fica espremido e ilegível. Só dá para salvar como PDF.
    let cups_warning_label = wrap_label(Some(&tr("No printer: the lp (CUPS) command was not found. Install the cups-client package to print; saving as PDF still works.")));
    // Rótulo com quebra dentro do grid: largura natural limitada,
    // senão a altura mínima dele (medida na largura mínima das
    // colunas) passa da altura natural e o grid mede inconsistente.
    cups_warning_label.set_max_width_chars(52);
    let cups_warning_box = notice_card(&cups_warning_label);
    cups_warning_box.set_visible(!cups_available);
    grid.attach(&cups_warning_box, 0, row, 2, 1);
    row += 1;

    attach_label(grid, &tr("Destination"), row);
    let destination_combo = gtk::ComboBoxText::new();
    if cups_available {
        destination_combo.append(Some("searching"), &tr("Searching for printers…"));
    }
    destination_combo.append(Some("file"), &tr("Save as PDF…"));
    destination_combo.set_active_id(Some(if cups_available { "searching" } else { "file" }));
    destination_combo.set_hexpand(true);
    grid.attach(&destination_combo, 1, row, 1, 1);
    row += 1;

    // Descoberta de impressoras: bloco de aviso em largura total.
    // Procurando: spinner + texto. Falhou/não achou: mensagem na
    // largura toda, detalhe do sistema em linha secundária apagada
    // e "Procurar de novo" em tamanho natural, à direita, embaixo
    // do texto — nunca esticado ao lado dele.
    let discovery_spinner = gtk::Spinner::new();
    discovery_spinner.set_visible(false);
    discovery_spinner.set_valign(gtk::Align::Start);
    let discovery_label = wrap_label(None);
    discovery_label.set_max_width_chars(52);
    discovery_label.set_hexpand(true);
    let discovery_message_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    discovery_message_row.append(&discovery_spinner);
    discovery_message_row.append(&discovery_label);
    let discovery_detail_label = wrap_label(None);
    discovery_detail_label.set_max_width_chars(52);
    discovery_detail_label.add_css_class("dim-label");
    discovery_detail_label.add_css_class("caption");
    discovery_detail_label.set_visible(false);
    let retry_discovery_button = gtk::Button::with_label(&tr("Search again"));
    retry_discovery_button.set_halign(gtk::Align::End);
    retry_discovery_button.set_valign(gtk::Align::Center);
    retry_discovery_button.set_visible(false);
    let discovery_inner = gtk::Box::new(gtk::Orientation::Vertical, 6);
    discovery_inner.append(&discovery_message_row);
    discovery_inner.append(&discovery_detail_label);
    discovery_inner.append(&retry_discovery_button);
    let discovery_box = notice_card(&discovery_inner);
    discovery_box.set_visible(false);
    grid.attach(&discovery_box, 0, row, 2, 1);
    row += 1;

    // Linha do arquivo de destino (só visível para "Salvar como
    // PDF…"): rótulo próprio na coluna de rótulos; na coluna de
    // controles, caminho ocupando o espaço (elipse no meio, caminho
    // completo no tooltip) e "Escolher…" em tamanho natural.
    let default_file_name = document_path
        .file_stem()
        .map(|stem| {
            trf(
                "{stem}-printing.pdf",
                &[("stem", stem.to_string_lossy().into_owned())],
            )
        })
        .unwrap_or_else(|| tr("document-printing.pdf"));
    let default_file_path = default_file_dir
        .or_else(|| document_path.parent())
        .map(|parent| parent.join(&default_file_name))
        .unwrap_or_else(|| PathBuf::from(&default_file_name));
    let file_path: Rc<RefCell<Option<PathBuf>>> =
        Rc::new(RefCell::new(Some(default_file_path.clone())));
    let file_label = attach_label(grid, &tr("File"), row);
    file_label.set_visible(!cups_available);
    let file_path_label = gtk::Label::new(Some(&default_file_path.display().to_string()));
    file_path_label.set_halign(gtk::Align::Start);
    file_path_label.set_valign(gtk::Align::Center);
    file_path_label.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    file_path_label.set_max_width_chars(40);
    file_path_label.set_hexpand(true);
    file_path_label.set_tooltip_text(Some(&default_file_path.display().to_string()));
    let choose_file_button = gtk::Button::with_label(&tr("Choose…"));
    choose_file_button.set_valign(gtk::Align::Center);
    let file_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    file_row.append(&file_path_label);
    file_row.append(&choose_file_button);
    file_row.set_visible(!cups_available);
    grid.attach(&file_row, 1, row, 1, 1);
    row += 1;
    *next_row = row;
    (
        DestinationControls {
            destination_combo,
            discovery_box,
            discovery_spinner,
            discovery_label,
            discovery_detail_label,
            retry_discovery_button,
            file_label,
            file_row,
            file_path_label,
            choose_file_button,
        },
        file_path,
        default_file_name,
    )
}

/// Intervalo, cópias, papel, orientação, escala e margem.
fn build_page_controls(
    grid: &gtk::Grid,
    next_row: &mut i32,
    page_count: u32,
    document_rotation: i32,
) -> (PageControls, gtk::SpinButton, gtk::ComboBoxText) {
    let mut row = *next_row;
    let range_combo = gtk::ComboBoxText::new();
    range_combo.append(Some("all"), &tr("All pages"));
    range_combo.append(Some("current"), &tr("Current page"));
    range_combo.append(Some("range"), &tr("Custom range"));
    range_combo.append(Some("odd"), &tr("Odd pages"));
    range_combo.append(Some("even"), &tr("Even pages"));
    range_combo.set_active_id(Some("all"));
    grid.attach(&range_combo, 1, row, 1, 1);
    row += 1;

    // Da página e até a página são a mesma configuração (o
    // intervalo): os dois campos na mesma linha, cada rótulo
    // junto do seu campo, dividindo a largura por igual. A
    // linha inteira só aparece no intervalo personalizado —
    // escondidos os quatro widgets, a caixa vazia colapsa.
    let from_label = attach_label(grid, &tr("From page"), row);
    from_label.set_visible(false);
    let from_spin = gtk::SpinButton::with_range(1.0, f64::from(page_count), 1.0);
    from_spin.set_value(1.0);
    from_spin.set_sensitive(false);
    from_spin.set_visible(false);
    from_spin.set_hexpand(true);
    let to_label = gtk::Label::new(Some(&tr("To page")));
    to_label.set_valign(gtk::Align::Center);
    to_label.set_visible(false);
    let to_spin = gtk::SpinButton::with_range(1.0, f64::from(page_count), 1.0);
    to_spin.set_value(f64::from(page_count));
    to_spin.set_sensitive(false);
    to_spin.set_visible(false);
    to_spin.set_hexpand(true);
    let range_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    range_row.append(&from_spin);
    range_row.append(&to_label);
    range_row.append(&to_spin);
    grid.attach(&range_row, 1, row, 1, 1);
    row += 1;

    attach_label(grid, &tr("Copies"), row);
    let copies_spin = gtk::SpinButton::with_range(1.0, 99.0, 1.0);
    copies_spin.set_value(1.0);
    // Número curto, campo estreito (como o percentual da escala):
    // esticado na coluna inteira, parecia campo de texto.
    copies_spin.set_size_request(96, -1);
    copies_spin.set_halign(gtk::Align::Start);
    grid.attach(&copies_spin, 1, row, 1, 1);
    row += 1;

    attach_label(grid, &tr("Group pages"), row);
    let collate_check = gtk::CheckButton::with_label(&tr("Group"));
    collate_check.set_active(true);
    collate_check.set_sensitive(false);
    collate_check.set_tooltip_text(Some(&tr("Grouped: whole document, then the next copy (1, 2, 3, 1, 2, 3). Not grouped: all copies of page 1, then those of page 2…")));
    grid.attach(&collate_check, 1, row, 1, 1);
    row += 1;

    attach_label(grid, &tr("Paper"), row);
    let paper_combo = gtk::ComboBoxText::new();
    for paper in PAPER_SIZES {
        // Só Carta/Ofício têm nome traduzível; A4/A5/A3 são o mesmo
        // em qualquer idioma.
        let label = match paper.media {
            "Letter" => tr("Letter"),
            "Legal" => tr("Legal"),
            _ => paper.name.to_string(),
        };
        paper_combo.append(Some(paper.media), &label);
    }
    paper_combo.set_active_id(Some("A4"));
    grid.attach(&paper_combo, 1, row, 1, 1);
    row += 1;

    attach_label(grid, &tr("Orientation"), row);
    let orientation_combo = gtk::ComboBoxText::new();
    orientation_combo.append(Some("auto"), &tr("Automatic (follows the page)"));
    orientation_combo.append(Some("portrait"), &tr("Portrait"));
    orientation_combo.append(Some("landscape"), &tr("Landscape"));
    orientation_combo.set_active_id(Some("auto"));
    grid.attach(&orientation_combo, 1, row, 1, 1);
    row += 1;

    attach_label(grid, &tr("Scale"), row);
    let scale_combo = gtk::ComboBoxText::new();
    scale_combo.append(Some("fit"), &tr("Fit to page (enlarges or shrinks)"));
    scale_combo.append(Some("actual"), &tr("Actual size (100%)"));
    scale_combo.append(Some("percent"), &tr("Custom"));
    scale_combo.set_active_id(Some("fit"));
    scale_combo.set_hexpand(true);
    // Percentual na mesma linha da escala: é a mesma configuração,
    // só aparece no modo personalizado (aí o texto do combo é
    // curto e sobra espaço para o número).
    let scale_spin = gtk::SpinButton::with_range(10.0, 400.0, 5.0);
    scale_spin.set_value(100.0);
    scale_spin.set_sensitive(false);
    scale_spin.set_visible(false);
    scale_spin.set_size_request(96, -1);
    let scale_percent_label = gtk::Label::new(Some("%"));
    scale_percent_label.set_visible(false);
    let scale_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    scale_row.append(&scale_combo);
    scale_row.append(&scale_spin);
    scale_row.append(&scale_percent_label);
    grid.attach(&scale_row, 1, row, 1, 1);
    row += 1;

    // Margem fica onde sempre esteve (depois da escala) e a
    // rotação sobe para dividir a linha com ela (pedido do
    // Elton): margem estreita no tamanho do número, rotação pega
    // o espaço que sobra, cada rótulo junto do seu controle.
    attach_label(grid, &tr("Margin (mm)"), row);
    let margin_spin = gtk::SpinButton::with_range(0.0, 25.0, 1.0);
    margin_spin.set_value(0.0);
    margin_spin.set_size_request(96, -1);
    let rotation_label = gtk::Label::new(Some(&tr("Rotation")));
    rotation_label.set_valign(gtk::Align::Center);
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
    rotation_combo.set_hexpand(true);
    let margin_rotation_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    margin_rotation_row.append(&margin_spin);
    margin_rotation_row.append(&rotation_label);
    margin_rotation_row.append(&rotation_combo);
    grid.attach(&margin_rotation_row, 1, row, 1, 1);
    row += 1;

    *next_row = row;
    (
        PageControls {
            range_combo,
            from_label,
            from_spin,
            to_label,
            to_spin,
            copies_spin,
            collate_check,
            paper_combo,
            orientation_combo,
            scale_combo,
            scale_percent_label,
            scale_spin,
        },
        margin_spin,
        rotation_combo,
    )
}

/// Páginas por folha, ordem, cor e frente e verso. Margem e
/// rotação já foram montadas na linha delas, acima; chegam aqui
/// só para entrar no `SheetControls`.
fn build_sheet_controls(
    grid: &gtk::Grid,
    next_row: &mut i32,
    margin_spin: gtk::SpinButton,
    rotation_combo: gtk::ComboBoxText,
) -> SheetControls {
    let mut row = *next_row;
    // Páginas por folha e ordem são a mesma configuração (N-up):
    // os dois dropdowns na mesma linha, rótulo uma vez só à
    // esquerda e o da ordem junto do segundo dropdown. O número
    // é curto, então o primeiro dropdown fica estreito e a ordem
    // pega o resto da largura.
    attach_label(grid, &tr("Pages per sheet"), row);
    let per_sheet_combo = gtk::ComboBoxText::new();
    for count in ["1", "2", "4", "6", "9", "16"] {
        per_sheet_combo.append(Some(count), count);
    }
    per_sheet_combo.set_active_id(Some("1"));
    per_sheet_combo.set_size_request(76, -1);
    let order_label = gtk::Label::new(Some(&tr("Page order")));
    order_label.set_valign(gtk::Align::Center);
    let order_combo = gtk::ComboBoxText::new();
    order_combo.append(Some("rows"), &tr("Rows first"));
    order_combo.append(Some("columns"), &tr("Columns first"));
    order_combo.set_active_id(Some("rows"));
    order_combo.set_sensitive(false);
    order_combo.set_hexpand(true);
    let per_sheet_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    per_sheet_row.append(&per_sheet_combo);
    per_sheet_row.append(&order_label);
    per_sheet_row.append(&order_combo);
    grid.attach(&per_sheet_row, 1, row, 1, 1);
    row += 1;

    // Livreto: fixa 2 por folha deitada na ordem de dobra; os
    // controles que ele fixa travam enquanto estiver ligado.
    attach_label(grid, &tr("Booklet"), row);
    let booklet_check = gtk::CheckButton::with_label(&tr("Booklet mode (fold the sheet in half)"));
    booklet_check.set_tooltip_text(Some(&tr(
        "2 pages on each side of a landscape sheet, in fold order. Print two-sided, fold in half and read in order. Blanks fill the end if the total is not a multiple of 4.",
    )));
    grid.attach(&booklet_check, 1, row, 1, 1);
    row += 1;

    attach_label(grid, &tr("Color"), row);
    let color_combo = gtk::ComboBoxText::new();
    color_combo.append(Some("color"), &tr("In color"));
    color_combo.append(Some("gray"), &tr("Grayscale"));
    color_combo.set_active_id(Some("color"));
    grid.attach(&color_combo, 1, row, 1, 1);
    row += 1;

    attach_label(grid, &tr("Two-sided"), row);
    let duplex_combo = gtk::ComboBoxText::new();
    // O manual está sempre na lista; os automáticos entram/saem
    // conforme o que a impressora anuncia (rebuild_duplex_items).
    for choice in [
        DuplexChoice::OneSided,
        DuplexChoice::AutomaticLongEdge,
        DuplexChoice::AutomaticShortEdge,
        DuplexChoice::Manual,
    ] {
        duplex_combo.append(Some(choice.id()), &choice.label());
    }
    duplex_combo.set_active_id(Some("one-sided"));
    duplex_combo.set_tooltip_text(Some(&tr(
        "Manual: prints the front, you flip the stack, the program prints the back.",
    )));
    grid.attach(&duplex_combo, 1, row, 1, 1);
    row += 1;

    let duplex_note = wrap_label(None);
    duplex_note.set_max_width_chars(52);
    duplex_note.add_css_class("dim-label");
    duplex_note.add_css_class("caption");
    duplex_note.set_visible(false);
    grid.attach(&duplex_note, 0, row, 2, 1);
    row += 1;

    *next_row = row;
    SheetControls {
        per_sheet_combo,
        order_combo,
        booklet_check,
        color_combo,
        margin_spin,
        duplex_combo,
        duplex_note,
        rotation_combo,
    }
}
