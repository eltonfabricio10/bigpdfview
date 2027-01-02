//! Montagem dos widgets do diálogo de impressão (casca, prévia e
//! controles). Só construção: quem liga os sinais é
//! `print_dialog_wire`, quem lê a escolha é `print_dialog`.

use crate::dialogs::close_on_escape;
use crate::i18n::{tr, trf};
use crate::print_choice::DuplexChoice;
use crate::print_dialog::{
    attach_label, wrap_label, DestinationControls, DialogControls, DialogShell, PageControls,
    PreviewWidgets, PrinterOptionControls, SheetControls,
};
use crate::print_preload::PreloadedPrintOptions;
use crate::printing::{Duplex, PAPER_SIZES};
use adw::prelude::*;
use gtk4 as gtk;
use libadwaita as adw;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// Geometria externa fixa da prévia: quadro e painel sempre do
/// mesmo tamanho e no mesmo lugar, qualquer que seja escala,
/// orientação, papel, N-up, livreto ou folha mostrada. Dentro
/// do quadro, a folha acompanha a orientação escolhida:
/// retrato em pé, paisagem deitada, automática segue a página
/// (a proporção vem da folha composta da prévia).
pub(crate) const PREVIEW_WIDTH: i32 = 262;
pub(crate) const PREVIEW_HEIGHT: i32 = 300;
const SHEET_MAX_WIDTH: f64 = 242.0;
const SHEET_MAX_HEIGHT: f64 = 280.0;

/// Retângulo da folha dentro do quadro fixo, centrado, com a
/// proporção da folha real (largura × altura em qualquer
/// unidade): deitada fica deitada, em pé fica em pé, sem
/// esticar o quadro nem empurrar o resto do diálogo. Só
/// encolhe se o quadro for alocado menor que o pedido (janela
/// muito estreita), mantendo o centro e a proporção.
fn sheet_rect(width: i32, height: i32, sheet_w: f64, sheet_h: f64) -> (f64, f64, f64, f64) {
    let box_w = SHEET_MAX_WIDTH.min((width - 20).max(1) as f64);
    let box_h = SHEET_MAX_HEIGHT.min((height - 20).max(1) as f64);
    let scale = (box_w / sheet_w.max(1.0)).min(box_h / sheet_h.max(1.0));
    let w = sheet_w.max(1.0) * scale;
    let h = sheet_h.max(1.0) * scale;
    ((width as f64 - w) / 2.0, (height as f64 - h) / 2.0, w, h)
}

/// Fundo opaco do tema nos textos que mudam de comprimento no
/// painel da prévia (resumo, detalhes, aviso, folha) e na área
/// da folha: cada repintura cobre a alocação inteira, então
/// resíduo do texto anterior ("pontinhos" à direita de
/// "1 folha" na máquina de produto) não sobrevive fora do dano
/// parcial. Instalado uma vez.
fn install_print_text_css() {
    thread_local! {
        static INSTALLED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    INSTALLED.with(|installed| {
        if installed.replace(true) {
            return;
        }
        let provider = gtk::CssProvider::new();
        provider.load_from_string(".bigpdfview-print-text { background-color: @window_bg_color; }");
        if let Some(display) = gtk::gdk::Display::default() {
            gtk::style_context_add_provider_for_display(
                &display,
                &provider,
                gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
        }
    });
}

/// Texto do painel ocupando a largura cheia do painel sempre:
/// alocação não encolhe com texto curto, então a área pintada
/// (com fundo opaco) cobre onde o texto longo estava.
fn full_width_text(label: &gtk::Label) {
    install_print_text_css();
    label.add_css_class("bigpdfview-print-text");
    label.set_hexpand(true);
    label.set_size_request(PREVIEW_WIDTH, -1);
}

/// Igual, sem largura pedida: o rótulo da folha divide a linha
/// com os botões de navegação e expande no espaço que sobra.
fn opaque_text(label: &gtk::Label) {
    install_print_text_css();
    label.add_css_class("bigpdfview-print-text");
    label.set_hexpand(true);
}

/// Casca: janela do diálogo, grade à esquerda, prévia à direita e
/// ações embaixo (sempre visíveis; o conteúdo rola por dentro).
pub(crate) fn build_shell(parent: &adw::ApplicationWindow) -> DialogShell {
    let dialog = gtk::Window::new();
    dialog.set_transient_for(Some(parent));
    dialog.set_modal(true);
    dialog.set_title(Some(&tr("Print")));
    // Tamanho justo no conteúdo, medido depois de montar os
    // controles (`fit_to_content`, antes de apresentar):
    // tamanho fixo (840×640) deixava sobra à direita dos
    // campos e embaixo. O conteúdo rola por dentro e
    // Imprimir/Cancelar ficam sempre visíveis embaixo.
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
    // Abas dos controles sem notebook antigo (ficou horrível,
    // usuário): seletor segmentado limpo sobre pilha. Nasce
    // visível e habilitado desde a abertura, antes da
    // descoberta e da sonda voltarem — aparecer depois
    // empurrava os controles (usuário). Divisão aprovada pelo
    // usuário: aba Página guarda tudo sobre a folha (destino,
    // páginas, cópias com agrupar ao lado, papel, orientação
    // com livreto ao lado, escala, margem com rotação ao
    // lado, páginas por folha com ordem ao lado, cor, frente
    // e verso, marcas/anotações); aba de opções guarda tudo
    // da máquina (modelo/estado/localização/
    // endereço/driver e tudo que a impressora anunciar, com
    // duplicada da Página espelhada e desabilitada) e some
    // quando o destino é salvar como PDF.
    let printer_info = gtk::Label::new(None);
    printer_info.set_xalign(0.0);
    printer_info.set_selectable(true);
    printer_info.set_wrap(true);
    printer_info.set_margin_top(12);
    printer_info.set_margin_start(12);
    printer_info.set_margin_end(12);
    printer_info.set_margin_bottom(12);
    printer_info.set_hexpand(true);
    // Registro permanente ao lado do modelo, no topo do
    // cartão (decisão do usuário): abre a lista do que já
    // foi impresso nesta impressora.
    let history_button = gtk::Button::with_label(&tr("Print history"));
    history_button.set_valign(gtk::Align::Start);
    history_button.set_margin_top(12);
    history_button.set_margin_end(12);
    history_button.set_margin_bottom(12);
    let info_card = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    info_card.add_css_class("card");
    info_card.append(&printer_info);
    info_card.append(&history_button);
    // Só aparece quando a sonda traz modelo/estado/etc.
    info_card.set_visible(false);
    let printer_options_grid = gtk::Grid::new();
    printer_options_grid.set_row_spacing(8);
    printer_options_grid.set_column_spacing(12);
    printer_options_grid.set_valign(gtk::Align::Start);
    // A aba inteira rola por dentro: cartão da impressora e
    // anunciadas, sem esticar o diálogo.
    let printer_options_column = gtk::Box::new(gtk::Orientation::Vertical, 12);
    printer_options_column.append(&info_card);
    printer_options_column.append(&printer_options_grid);
    let printer_options_scroll = gtk::ScrolledWindow::new();
    printer_options_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    printer_options_scroll.set_propagate_natural_height(false);
    printer_options_scroll.set_child(Some(&printer_options_column));
    printer_options_scroll.set_vexpand(true);
    let printer_options_page = gtk::Box::new(gtk::Orientation::Vertical, 12);
    printer_options_page.set_vexpand(true);
    printer_options_page.append(&printer_options_scroll);

    let stack = gtk::Stack::new();
    stack.set_transition_type(gtk::StackTransitionType::None);
    stack.set_hexpand(true);
    // Altura cheia do diálogo: a aba de opções rola por
    // dentro dela, sem ficar cortada na metade.
    stack.set_vexpand(true);
    // Página rola por dentro: todos os controles da folha sem
    // empurrar a prévia nem esticar o diálogo.
    let page_scroll = gtk::ScrolledWindow::new();
    page_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    page_scroll.set_propagate_natural_height(false);
    page_scroll.set_child(Some(&grid));
    page_scroll.set_vexpand(true);
    stack.add_named(&page_scroll, Some("page"));
    stack.add_named(&printer_options_page, Some("printer"));
    stack.set_visible_child_name("page");

    let page_button = gtk::ToggleButton::with_label(&tr("Page"));
    page_button.set_active(true);
    page_button.set_hexpand(true);
    let printer_button = gtk::ToggleButton::with_label(&tr("Printer options"));
    printer_button.set_hexpand(true);
    let switcher = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    switcher.add_css_class("linked");
    switcher.set_homogeneous(true);
    switcher.set_halign(gtk::Align::Fill);
    switcher.append(&page_button);
    switcher.append(&printer_button);
    {
        let stack = stack.clone();
        let other = printer_button.clone();
        page_button.connect_toggled(move |button| {
            if button.is_active() {
                other.set_active(false);
                stack.set_visible_child_name("page");
            } else if !other.is_active() {
                button.set_active(true);
            }
        });
    }
    {
        let stack = stack.clone();
        let other = page_button.clone();
        printer_button.connect_toggled(move |button| {
            if button.is_active() {
                other.set_active(false);
                stack.set_visible_child_name("printer");
                stack.queue_draw();
            } else if !other.is_active() {
                button.set_active(true);
            }
        });
    }
    let controls_column = gtk::Box::new(gtk::Orientation::Vertical, 12);
    controls_column.set_hexpand(true);
    controls_column.set_vexpand(true);
    controls_column.append(&switcher);
    controls_column.append(&stack);
    content.append(&controls_column);

    let preview_panel = gtk::Box::new(gtk::Orientation::Vertical, 8);
    // Largura fixa do painel: resumo/aviso com texto mais longo
    // quebra linha dentro dela, nunca empurra o quadro.
    preview_panel.set_size_request(PREVIEW_WIDTH, -1);
    preview_panel.set_hexpand(false);
    preview_panel.set_valign(gtk::Align::Start);
    let preview_title = gtk::Label::new(Some(&tr("Sheet preview")));
    preview_title.add_css_class("heading");
    preview_title.set_xalign(0.0);
    preview_panel.append(&preview_title);
    // Quadro de tamanho FIXO de verdade: área de desenho
    // 262×300, com a folha centrada dentro dela na proporção
    // da orientação escolhida (retrato em pé, paisagem/livreto
    // deitada). O `gtk::Picture` anterior pedia o tamanho
    // natural da textura (até 480px conforme orientação/papel),
    // então quadro, grade e diálogo sambavam a cada troca de
    // opção — o `set_size_request` era só mínimo. Agora trocar
    // escala, orientação, papel, N-up, livreto ou folha muda
    // só a folha dentro do quadro, sem mexer no resto.
    let preview_surface: Rc<RefCell<Option<gtk::cairo::ImageSurface>>> =
        Rc::new(RefCell::new(None));
    let area_overlay: Rc<RefCell<Option<(crate::printable_area::PrintableArea, f64, f64)>>> =
        Rc::new(RefCell::new(None));
    install_print_text_css();
    let preview_picture = gtk::DrawingArea::new();
    preview_picture.add_css_class("bigpdfview-print-text");
    preview_picture.set_size_request(PREVIEW_WIDTH, PREVIEW_HEIGHT);
    preview_picture.set_hexpand(false);
    preview_picture.set_vexpand(false);
    preview_picture.set_halign(gtk::Align::Center);
    preview_picture.set_valign(gtk::Align::Center);
    {
        let surface = preview_surface.clone();
        let area_overlay = area_overlay.clone();
        preview_picture.set_draw_func(move |_, context, width, height| {
            let surface = surface.borrow();
            // Proporção da folha composta; sem prévia ainda,
            // folha A4 em pé como ponto de partida.
            let (image_w, image_h) = match surface.as_ref() {
                Some(image) => (f64::from(image.width()), f64::from(image.height())),
                None => (210.0, 297.0),
            };
            let sheet = sheet_rect(width, height, image_w, image_h);
            // Folha branca com borda na orientação escolhida,
            // mesmo sem prévia ainda.
            context.set_source_rgb(1.0, 1.0, 1.0);
            context.rectangle(sheet.0, sheet.1, sheet.2, sheet.3);
            let _ = context.fill_preserve();
            context.set_source_rgba(0.0, 0.0, 0.0, 0.35);
            context.set_line_width(1.0);
            let _ = context.stroke();
            if let Some(image) = surface.as_ref() {
                let _ = context.save();
                context.rectangle(sheet.0, sheet.1, sheet.2, sheet.3);
                context.clip();
                context.translate(sheet.0, sheet.1);
                context.scale(sheet.2 / image_w, sheet.3 / image_h);
                if context.set_source_surface(image, 0.0, 0.0).is_ok() {
                    context.source().set_filter(gtk::cairo::Filter::Good);
                    let _ = context.paint();
                }
                let _ = context.restore();
            }
            // Camada da área de impressão por cima da folha
            // pronta: branco por fora do tracejado. É só
            // desenho aqui — ligar o checkbox não renderiza
            // a folha de novo nem espera a sonda (a área vem
            // guardada dela).
            if let Some((area, paper_width, paper_height)) = *area_overlay.borrow() {
                if let Some((left, top, right, bottom)) =
                    area.overlay_fractions(paper_width, paper_height, sheet.2 / sheet.3)
                {
                    let x = sheet.0 + left * sheet.2;
                    let y = sheet.1 + top * sheet.3;
                    let area_width = sheet.2 * (1.0 - left - right);
                    let area_height = sheet.3 * (1.0 - top - bottom);
                    let _ = context.save();
                    context.rectangle(sheet.0, sheet.1, sheet.2, sheet.3);
                    context.clip();
                    context.set_source_rgb(1.0, 1.0, 1.0);
                    for (fx, fy, fw, fh) in [
                        (sheet.0, sheet.1, sheet.2, y - sheet.1),
                        (
                            sheet.0,
                            y + area_height,
                            sheet.2,
                            sheet.1 + sheet.3 - y - area_height,
                        ),
                        (sheet.0, y, x - sheet.0, area_height),
                        (
                            x + area_width,
                            y,
                            sheet.0 + sheet.2 - x - area_width,
                            area_height,
                        ),
                    ] {
                        if fw > 0.0 && fh > 0.0 {
                            context.rectangle(fx, fy, fw, fh);
                            let _ = context.fill();
                        }
                    }
                    context.set_source_rgba(0.45, 0.45, 0.45, 0.85);
                    context.set_line_width(1.0);
                    context.set_dash(&[4.0, 3.0], 0.0);
                    context.rectangle(x, y, area_width, area_height);
                    let _ = context.stroke();
                    let _ = context.restore();
                }
            }
        });
    }
    let preview_frame = gtk::Frame::new(None);
    preview_frame.set_size_request(PREVIEW_WIDTH, PREVIEW_HEIGHT);
    preview_frame.set_halign(gtk::Align::Center);
    preview_frame.set_valign(gtk::Align::Start);
    preview_frame.set_child(Some(&preview_picture));
    preview_panel.append(&preview_frame);
    let preview_nav = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    // Navegação da prévia por ícone (pedido registrado); o texto
    // fica no tooltip, para quem não conhece a seta.
    let previous_sheet_button = gtk::Button::from_icon_name("bigpdfview-chevron-left-symbolic");
    previous_sheet_button.set_tooltip_text(Some(&tr("Previous sheet")));
    let sheet_label = gtk::Label::new(Some(&tr("Sheet –")));
    opaque_text(&sheet_label);
    sheet_label.set_halign(gtk::Align::Center);
    let next_sheet_button = gtk::Button::from_icon_name("bigpdfview-chevron-right-symbolic");
    next_sheet_button.set_tooltip_text(Some(&tr("Next sheet")));
    preview_nav.append(&previous_sheet_button);
    preview_nav.append(&sheet_label);
    preview_nav.append(&next_sheet_button);
    preview_panel.append(&preview_nav);
    let preview_error_label = wrap_label(None);
    full_width_text(&preview_error_label);
    preview_error_label.set_max_width_chars(34);
    preview_error_label.add_css_class("error");
    preview_error_label.set_visible(false);
    preview_panel.append(&preview_error_label);
    // Resumo em linhas: essencial em destaque com ícone,
    // detalhes um por linha abaixo, alinhados com o texto do
    // essencial. Frase única separada por "·" quebrava no
    // meio das ideias e não se escaneava.
    let summary_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
    let summary_headline = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let summary_icon = gtk::Image::from_icon_name("bigpdfview-file-symbolic");
    summary_icon.set_valign(gtk::Align::Start);
    summary_headline.append(&summary_icon);
    let summary_label = wrap_label(None);
    opaque_text(&summary_label);
    summary_label.set_max_width_chars(30);
    summary_label.add_css_class("heading");
    summary_headline.append(&summary_label);
    summary_box.append(&summary_headline);
    let summary_details = gtk::Box::new(gtk::Orientation::Vertical, 3);
    summary_details.set_margin_start(24);
    summary_box.append(&summary_details);
    preview_panel.append(&summary_box);
    let warning_label = wrap_label(None);
    full_width_text(&warning_label);
    warning_label.set_max_width_chars(34);
    warning_label.add_css_class("warning");
    warning_label.set_visible(false);
    preview_panel.append(&warning_label);
    content.append(&preview_panel);

    let scrolled = gtk::ScrolledWindow::new();
    scrolled.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Automatic);
    // O diálogo não redimensiona sozinho quando uma opção faz o
    // conteúdo pedir mais espaço (aviso que aparece, resumo que
    // quebra outra linha): quem não cabe rola por dentro.
    scrolled.set_propagate_natural_width(false);
    scrolled.set_propagate_natural_height(false);
    scrolled.set_vexpand(true);
    scrolled.set_child(Some(&content));

    // Rodapé: exibir a área de impressão à esquerda (só o
    // tracejado na prévia, sem mudar escala nem envio) e
    // Cancelar/Imprimir à direita.
    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    actions.set_margin_top(4);
    actions.set_margin_bottom(12);
    actions.set_margin_start(12);
    actions.set_margin_end(12);
    let show_printable_area_check = gtk::CheckButton::with_label(&tr("Show printable area"));
    show_printable_area_check.set_active(false);
    show_printable_area_check.set_valign(gtk::Align::Center);
    show_printable_area_check.set_tooltip_text(Some(&tr(
        "Shows a dashed line in the preview at the border this printer can print. It does not change the scale or the printing.",
    )));
    let actions_spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    actions_spacer.set_hexpand(true);
    let cancel_button = gtk::Button::with_label(&tr("Cancel"));
    let submit_button = gtk::Button::with_label(&tr("Print"));
    submit_button.add_css_class("suggested-action");
    actions.append(&show_printable_area_check);
    actions.append(&actions_spacer);
    actions.append(&cancel_button);
    actions.append(&submit_button);

    let root = gtk::Box::new(gtk::Orientation::Vertical, 6);
    root.append(&scrolled);
    root.append(&actions);
    // Toast sobre o diálogo: aviso transitório (impressora não
    // encontrada, escala ajustada, validação) não ocupa o corpo.
    let toast_overlay = adw::ToastOverlay::new();
    toast_overlay.set_child(Some(&root));
    dialog.set_child(Some(&toast_overlay));
    DialogShell {
        dialog,
        content,
        scrolled,
        switcher,
        preview_panel,
        actions,
        grid,
        page_button,
        printer_button,
        printer_info,
        history_button,
        printer_options_grid,
        preview: PreviewWidgets {
            picture: preview_picture,
            surface: preview_surface,
            area_overlay,
            previous_sheet_button,
            sheet_label,
            next_sheet_button,
            error_label: preview_error_label,
            summary_label,
            summary_details,
            warning_label,
        },
        toast_overlay,
        show_printable_area_check,
        cancel_button,
        submit_button,
    }
}

/// Teto do diálogo: cabe na janela mãe com respiro; sem mãe
/// medida, o natural manda.
fn fit_dimension(natural: i32, parent: i32) -> i32 {
    if parent > 0 {
        natural.min((parent - 40).max(320))
    } else {
        natural
    }
}

/// Diálogo justo no conteúdo: largura = controles (linha mais
/// larga da grade ou seletor de abas) + prévia, altura = lado
/// mais alto + ações, sem a sobra do tamanho fixo antigo.
/// Medido com os controles montados e antes de apresentar;
/// fonte e idioma reais entram na conta. O que chegar depois
/// (nome da fila, opções anunciadas) não redimensiona: rola
/// por dentro, como antes.
fn natural_width(widget: &gtk::Widget) -> i32 {
    widget.measure(gtk::Orientation::Horizontal, -1).1
}

fn natural_height(widget: &gtk::Widget) -> i32 {
    widget.measure(gtk::Orientation::Vertical, -1).1
}

/// Altura que o conteúdo pede agora: lado mais alto
/// (controles ou prévia com resumo e aviso) + margens. A
/// prévia é medida na largura dela, para o texto quebrado do
/// resumo/aviso contar as linhas que realmente ocupa — medir
/// sem largura contava uma linha só e a última ficava
/// cortada atrás do aviso.
pub(crate) fn content_needed_height(shell: &DialogShell) -> i32 {
    // A grade mora numa área que rola (propagação desligada),
    // então quem mede é a grade, não a coluna.
    let controls_height =
        natural_height(shell.switcher.upcast_ref()) + 12 + natural_height(shell.grid.upcast_ref());
    let preview_height = shell
        .preview_panel
        .measure(gtk::Orientation::Vertical, PREVIEW_WIDTH)
        .1;
    controls_height.max(preview_height) + 24
}

/// Altura do diálogo inteiro para o conteúdo atual: conteúdo
/// + respiro + rodapé de ações.
pub(crate) fn dialog_needed_height(shell: &DialogShell) -> i32 {
    content_needed_height(shell) + 6 + natural_height(shell.actions.upcast_ref()) + 16
}

pub(crate) fn fit_to_content(shell: &DialogShell, parent: &adw::ApplicationWindow) {
    // A grade mora numa área que rola (propagação desligada),
    // então quem mede é a grade, não a coluna.
    let controls_width =
        natural_width(shell.grid.upcast_ref()).max(natural_width(shell.switcher.upcast_ref()));
    let preview_width = natural_width(shell.preview_panel.upcast_ref());
    // Conteúdo: margens 12+12 e respiro 16 entre os lados.
    let width = controls_width + 16 + preview_width + 24;
    shell.dialog.set_default_size(
        fit_dimension(width, parent.width()),
        fit_dimension(dialog_needed_height(shell), parent.height()),
    );
}

/// Resumo e aviso que aparecem depois da abertura (livreto
/// de um lado só, detalhes a mais) pedem altura que a medida
/// inicial não tinha: o diálogo cresce até caber — só
/// cresce, nunca encolhe, com teto na janela mãe — em vez de
/// deixar a última linha cortada/sobreposta no rodapé. Quem
/// não cabe nem no teto continua rolando por dentro.
pub(crate) fn grow_dialog_to_content(shell: &DialogShell) {
    let needed_content = content_needed_height(shell);
    let parent_height = shell
        .dialog
        .transient_for()
        .map(|parent| parent.height())
        .unwrap_or(0);
    let capped_dialog = fit_dimension(dialog_needed_height(shell), parent_height);
    let capped_content = capped_dialog - 6 - natural_height(shell.actions.upcast_ref()) - 16;
    let target = needed_content.min(capped_content);
    if target > shell.scrolled.min_content_height() && target > shell.scrolled.height() {
        shell.scrolled.set_min_content_height(target);
    }
}

/// Controles montados + destino de arquivo padrão.
pub(crate) struct BuiltControls {
    pub(crate) controls: DialogControls,
    pub(crate) file_path: Rc<RefCell<Option<PathBuf>>>,
    pub(crate) default_file_name: String,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_controls(
    shell: &DialogShell,
    cups_available: bool,
    document_path: &Path,
    page_count: u32,
    current_page: u32,
    has_marks: bool,
    has_notes: bool,
    document_rotation: i32,
    default_file_dir: Option<&Path>,
    // Pré-carga lida antes de montar qualquer widget: destino,
    // papel e frente e verso nascem com a lista final da
    // impressora inicial, sem mexida quando a sonda confere.
    preloaded: &PreloadedPrintOptions,
    remembered_paper: Option<&str>,
) -> BuiltControls {
    let grid = &shell.grid;
    let mut row = 0;
    let (destination, file_path, default_file_name) = build_destination_controls(
        grid,
        &mut row,
        cups_available,
        document_path,
        default_file_dir,
        preloaded,
    );
    let (pages, margin_spin, rotation_combo, booklet_check) = build_page_controls(
        grid,
        &mut row,
        page_count,
        current_page,
        document_rotation,
        preloaded,
        remembered_paper,
    );
    let sheet = build_sheet_controls(
        grid,
        &mut row,
        margin_spin,
        rotation_combo,
        booklet_check,
        has_marks,
        has_notes,
        preloaded
            .announcement
            .as_ref()
            .and_then(|announcement| announcement.duplex.as_deref()),
    );
    BuiltControls {
        controls: DialogControls {
            destination,
            pages,
            sheet,
            printer_options: PrinterOptionControls {
                info: shell.printer_info.clone(),
                history_button: shell.history_button.clone(),
                grid: shell.printer_options_grid.clone(),
                applied: Rc::new(RefCell::new(None)),
                combos: Rc::new(RefCell::new(Vec::new())),
            },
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
    preloaded: &PreloadedPrintOptions,
) -> (DestinationControls, Rc<RefCell<Option<PathBuf>>>, String) {
    let mut row = *next_row;
    attach_label(grid, &tr("Destination"), row);
    let destination_combo = crate::paper_combo::PrintCombo::new();
    // Nasce com a lista pré-carregada e a inicial escolhida;
    // "Procurando…" só quando nada foi descoberto ainda.
    let initial = if !cups_available {
        destination_combo.append(Some("file"), &tr("Save as PDF…"));
        "file".to_string()
    } else if let Some(printers) = &preloaded.printers {
        if printers.is_empty() {
            destination_combo.append(Some("none"), &tr("No printer found"));
            destination_combo.append(Some("file"), &tr("Save as PDF…"));
            "file".to_string()
        } else {
            for printer in printers {
                let label = if printer.is_default {
                    trf("{printer} (default)", &[("printer", printer.name.clone())])
                } else {
                    printer.name.clone()
                };
                destination_combo.append(Some(&format!("printer:{}", printer.name)), &label);
            }
            destination_combo.append(Some("file"), &tr("Save as PDF…"));
            preloaded
                .initial_printer
                .as_ref()
                .map(|printer| format!("printer:{printer}"))
                .unwrap_or_else(|| "file".to_string())
        }
    } else {
        destination_combo.append(Some("searching"), &tr("Searching for printers…"));
        destination_combo.append(Some("file"), &tr("Save as PDF…"));
        "searching".to_string()
    };
    destination_combo.set_active_id(Some(&initial));
    grid.attach(destination_combo.widget(), 1, row, 1, 1);
    row += 1;

    // Descoberta de impressoras: linha enxuta sob o destino,
    // só spinner + "Procurando…" enquanto busca. Não achou/
    // falhou é toast com "Procurar de novo" no próprio toast,
    // nada no corpo (pedido registrado).
    let discovery_spinner = gtk::Spinner::new();
    discovery_spinner.set_visible(false);
    discovery_spinner.set_valign(gtk::Align::Center);
    let discovery_label = wrap_label(None);
    discovery_label.set_hexpand(true);
    discovery_label.set_valign(gtk::Align::Center);
    let discovery_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    discovery_box.append(&discovery_spinner);
    discovery_box.append(&discovery_label);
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
    file_label.set_visible(initial == "file");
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
    file_row.set_visible(initial == "file");
    grid.attach(&file_row, 1, row, 1, 1);
    row += 1;
    *next_row = row;
    (
        DestinationControls {
            destination_combo,
            discovery_box,
            discovery_spinner,
            discovery_label,
            file_label,
            file_row,
            file_path_label,
            choose_file_button,
        },
        file_path,
        default_file_name,
    )
}

/// Largura dos campos do intervalo em caracteres: os dígitos
/// do total de páginas (6 = 1, 102 = 3), teto de 6.
fn range_spin_width_chars(page_count: u32) -> i32 {
    let digits = page_count.max(1).to_string().len() as i32;
    digits.clamp(1, 6)
}

/// Aba Página: intervalo, cópias com agrupar ao lado, papel,
/// orientação com livreto ao lado, escala, margem com
/// rotação ao lado.
fn build_page_controls(
    grid: &gtk::Grid,
    next_row: &mut i32,
    page_count: u32,
    current_page: u32,
    document_rotation: i32,
    preloaded: &PreloadedPrintOptions,
    remembered_paper: Option<&str>,
) -> (
    PageControls,
    gtk::SpinButton,
    crate::paper_combo::PrintCombo,
    gtk::CheckButton,
) {
    let mut row = *next_row;
    let range_combo = crate::paper_combo::PrintCombo::new();
    range_combo.append(Some("all"), &tr("All pages"));
    // Com o número: pelo clique direito a página atual do
    // diálogo é a clicada, que pode não ser a da tela.
    range_combo.append(
        Some("current"),
        &format!("{} ({current_page})", tr("Current page")),
    );
    range_combo.append(Some("range"), &tr("Custom range"));
    range_combo.append(Some("odd"), &tr("Odd pages"));
    range_combo.append(Some("even"), &tr("Even pages"));
    range_combo.set_active_id(Some("all"));
    grid.attach(range_combo.widget(), 1, row, 1, 1);
    row += 1;

    // Da página e até a página são a mesma configuração (o
    // intervalo): os dois campos na mesma linha, cada rótulo
    // junto do seu campo. Campo justo nos dígitos do total
    // (6 páginas = 1 dígito, 102 = 3), sem esticar na coluna.
    // A linha inteira só aparece no intervalo personalizado —
    // escondidos os quatro widgets, a caixa vazia colapsa.
    let range_width = range_spin_width_chars(page_count);
    let from_label = attach_label(grid, &tr("From page"), row);
    from_label.set_visible(false);
    let from_spin = gtk::SpinButton::with_range(1.0, f64::from(page_count), 1.0);
    from_spin.set_value(1.0);
    from_spin.set_sensitive(false);
    from_spin.set_visible(false);
    from_spin.set_width_chars(range_width);
    from_spin.set_max_width_chars(range_width);
    let to_label = gtk::Label::new(Some(&tr("To page")));
    to_label.set_valign(gtk::Align::Center);
    to_label.set_visible(false);
    let to_spin = gtk::SpinButton::with_range(1.0, f64::from(page_count), 1.0);
    to_spin.set_value(f64::from(page_count));
    to_spin.set_sensitive(false);
    to_spin.set_visible(false);
    to_spin.set_width_chars(range_width);
    to_spin.set_max_width_chars(range_width);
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
    // Agrupar ao lado das cópias: é a mesma configuração (como
    // as cópias saem), sem linha própria.
    let collate_check = gtk::CheckButton::with_label(&tr("Group"));
    collate_check.set_active(true);
    collate_check.set_sensitive(false);
    collate_check.set_valign(gtk::Align::Center);
    collate_check.set_tooltip_text(Some(&tr("Grouped: whole document, then the next copy (1, 2, 3, 1, 2, 3). Not grouped: all copies of page 1, then those of page 2…")));
    let copies_row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    copies_row.append(&copies_spin);
    copies_row.append(&collate_check);
    grid.attach(&copies_row, 1, row, 1, 1);
    row += 1;

    attach_label(grid, &tr("Paper"), row);
    // Nasce com a lista pré-carregada da impressora inicial
    // (o catálogo conhecido só quando nada foi sondado ainda):
    // trocar a lista depois da abertura fazia o combo dar
    // mexida (pedido do usuário). Leque próprio com teto de
    // altura: fila com dezenas de formatos não estoura o
    // diálogo (ver paper_combo).
    let announced = preloaded
        .announcement
        .as_ref()
        .and_then(|announcement| crate::paper_sizes::announced_papers(&announcement.options));
    let (papers, default_paper) = match &announced {
        Some((papers, default)) => (papers.clone(), Some(default.as_str())),
        None => (PAPER_SIZES.to_vec(), None),
    };
    let chosen_paper =
        crate::paper_sizes::choose_paper(&papers, remembered_paper, default_paper.or(Some("A4")))
            .map(|paper| paper.media.to_string());
    let paper_combo = crate::paper_combo::PrintCombo::with_papers(&papers, chosen_paper.as_deref());
    grid.attach(paper_combo.widget(), 1, row, 1, 1);
    row += 1;

    // Papel personalizado: largura e altura em milímetros na
    // linha logo abaixo do formato, só quando ele é o
    // escolhido. Nasce como o formato escolhido manda: a
    // medida lembrada/anunciada já vem nos campos.
    let custom_dimensions = remembered_paper
        .and_then(crate::paper_sizes::custom_paper_dimensions)
        .or_else(|| {
            chosen_paper
                .as_deref()
                .and_then(crate::paper_sizes::custom_paper_dimensions)
        });
    let custom_paper_width_spin = gtk::SpinButton::with_range(10.0, 2000.0, 1.0);
    custom_paper_width_spin.set_value(custom_dimensions.map_or(210.0, |(width, _)| width));
    custom_paper_width_spin.set_digits(1);
    custom_paper_width_spin.set_size_request(96, -1);
    let custom_paper_height_spin = gtk::SpinButton::with_range(10.0, 2000.0, 1.0);
    custom_paper_height_spin.set_value(custom_dimensions.map_or(297.0, |(_, height)| height));
    custom_paper_height_spin.set_digits(1);
    custom_paper_height_spin.set_size_request(96, -1);
    let custom_paper_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    custom_paper_row.append(&gtk::Label::new(Some(&tr("Width (mm)"))));
    custom_paper_row.append(&custom_paper_width_spin);
    custom_paper_row.append(&gtk::Label::new(Some(&tr("Height (mm)"))));
    custom_paper_row.append(&custom_paper_height_spin);
    custom_paper_row.set_visible(
        chosen_paper
            .as_deref()
            .is_some_and(crate::paper_sizes::is_custom_paper),
    );
    grid.attach(&custom_paper_row, 1, row, 1, 1);
    row += 1;

    attach_label(grid, &tr("Orientation"), row);
    let orientation_combo = crate::paper_combo::PrintCombo::new();
    orientation_combo.append(Some("auto"), &tr("Automatic"));
    orientation_combo.append(Some("portrait"), &tr("Portrait"));
    orientation_combo.append(Some("landscape"), &tr("Landscape"));
    orientation_combo.set_active_id(Some("auto"));
    // Livreto ao lado da orientação: fixa a folha deitada na
    // ordem de dobra; os controles que ele fixa travam
    // enquanto estiver ligado.
    let booklet_check = gtk::CheckButton::with_label(&tr("Booklet"));
    booklet_check.set_valign(gtk::Align::Center);
    booklet_check.set_tooltip_text(Some(&tr(
        "2 pages on each side of a landscape sheet, in fold order. Print two-sided, fold in half and read in order. Blanks fill the end if the total is not a multiple of 4.",
    )));
    let orientation_row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    orientation_row.append(orientation_combo.widget());
    orientation_row.append(&booklet_check);
    grid.attach(&orientation_row, 1, row, 1, 1);
    row += 1;

    attach_label(grid, &tr("Scale"), row);
    let scale_combo = crate::paper_combo::PrintCombo::new();
    // Padrão: ajustar à página. A área da impressora é só o
    // tracejado opcional da prévia (rodapé do diálogo).
    scale_combo.append(Some("fit"), &tr("Fit to page (enlarges or shrinks)"));
    scale_combo.append(Some("actual"), &tr("Actual size (100%)"));
    scale_combo.append(Some("percent"), &tr("Custom"));
    scale_combo.set_active_id(Some("fit"));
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
    scale_row.append(scale_combo.widget());
    scale_row.append(&scale_spin);
    scale_row.append(&scale_percent_label);
    grid.attach(&scale_row, 1, row, 1, 1);
    row += 1;

    // Margem depois da escala, estreita no tamanho do número,
    // com a rotação ao lado (decisão do usuário).
    attach_label(grid, &tr("Margin (mm)"), row);
    let margin_spin = gtk::SpinButton::with_range(0.0, 25.0, 1.0);
    margin_spin.set_value(0.0);
    margin_spin.set_size_request(96, -1);
    margin_spin.set_halign(gtk::Align::Start);
    let rotation_label = gtk::Label::new(Some(&tr("Rotation")));
    rotation_label.set_valign(gtk::Align::Center);
    let rotation_combo = crate::paper_combo::PrintCombo::new();
    for degrees in ["0", "90", "180", "270"] {
        rotation_combo.append(Some(degrees), &format!("{degrees}°"));
    }
    rotation_combo.set_active_id(Some(match document_rotation.rem_euclid(360) {
        90 => "90",
        180 => "180",
        270 => "270",
        _ => "0",
    }));
    let margin_row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    margin_row.append(&margin_spin);
    margin_row.append(&rotation_label);
    margin_row.append(rotation_combo.widget());
    grid.attach(&margin_row, 1, row, 1, 1);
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
            custom_paper_row,
            custom_paper_width_spin,
            custom_paper_height_spin,
            orientation_combo,
            scale_combo,
            scale_percent_label,
            scale_spin,
        },
        margin_spin,
        rotation_combo,
        booklet_check,
    )
}

/// Aba Página: páginas por folha com ordem ao lado, cor,
/// marcas/anotações e frente e verso. Margem e
/// rotação já foram montadas na linha delas, acima; chegam aqui
/// só para entrar no `SheetControls`.
#[allow(clippy::too_many_arguments)]
fn build_sheet_controls(
    grid: &gtk::Grid,
    next_row: &mut i32,
    margin_spin: gtk::SpinButton,
    rotation_combo: crate::paper_combo::PrintCombo,
    booklet_check: gtk::CheckButton,
    has_marks: bool,
    has_notes: bool,
    // Frente e verso anunciado na pré-carga: automático só
    // nasce se a fila anuncia (sem anúncio, os dois com aviso,
    // como na reconstrução).
    duplex_supported: Option<&[Duplex]>,
) -> SheetControls {
    let mut row = *next_row;
    // Ordem ao lado de páginas por folha: só faz sentido com
    // mais de 1 por folha (linhas ou colunas primeiro).
    attach_label(grid, &tr("Pages per sheet"), row);
    let per_sheet_combo = crate::paper_combo::PrintCombo::new();
    for count in ["1", "2", "4", "6", "9", "16"] {
        per_sheet_combo.append(Some(count), count);
    }
    per_sheet_combo.set_active_id(Some("1"));
    let order_combo = crate::paper_combo::PrintCombo::new();
    order_combo.append(Some("rows"), &tr("Rows first"));
    order_combo.append(Some("columns"), &tr("Columns first"));
    order_combo.set_active_id(Some("rows"));
    order_combo.set_sensitive(false);
    let per_sheet_row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    per_sheet_row.append(per_sheet_combo.widget());
    per_sheet_row.append(order_combo.widget());
    grid.attach(&per_sheet_row, 1, row, 1, 1);
    row += 1;

    attach_label(grid, &tr("Color"), row);
    let color_combo = crate::paper_combo::PrintCombo::new();
    color_combo.append(Some("color"), &tr("In color"));
    color_combo.append(Some("gray"), &tr("Grayscale"));
    color_combo.set_active_id(Some("color"));
    grid.attach(color_combo.widget(), 1, row, 1, 1);
    row += 1;

    // Imprimir marcas: desligado por padrão, só neste
    // trabalho. Sem marcas no documento, desabilitado com o
    // porquê no rótulo (tooltip de widget desabilitado não
    // aparece; o rótulo da linha continua sensível).
    let marks_label = attach_label(grid, &tr("Text marks"), row);
    let marks_check = gtk::CheckButton::with_label(&tr("Print marks"));
    marks_check.set_active(false);
    marks_check.set_sensitive(has_marks);
    if has_marks {
        marks_check.set_tooltip_text(Some(&tr(
            "Paints the text marks over the printed pages, only in this printing. The PDF is not changed.",
        )));
    } else {
        marks_label.set_tooltip_text(Some(&tr("No marks in this document.")));
        marks_check.set_tooltip_text(Some(&tr("No marks in this document.")));
    }
    // Imprimir anotações: mesmo trato das marcas, na mesma
    // linha para o diálogo não crescer.
    let notes_check = gtk::CheckButton::with_label(&tr("Print notes"));
    notes_check.set_active(false);
    notes_check.set_sensitive(has_notes);
    if has_notes {
        notes_check.set_tooltip_text(Some(&tr(
            "Paints the notes over the printed pages, only in this printing. The PDF is not changed.",
        )));
    } else {
        notes_check.set_tooltip_text(Some(&tr("No notes in this document.")));
    }
    let marks_notes_row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    marks_notes_row.append(&marks_check);
    marks_notes_row.append(&notes_check);
    grid.attach(&marks_notes_row, 1, row, 1, 1);
    row += 1;

    attach_label(grid, &tr("Two-sided"), row);
    let duplex_combo = crate::paper_combo::PrintCombo::new();
    // O manual está sempre na lista; os automáticos nascem
    // conforme o que a pré-carga anunciou (rebuild_duplex_items
    // só corrige se a conferência trouxer outra coisa).
    let has_long = duplex_supported.is_none_or(|list| list.contains(&Duplex::LongEdge));
    let has_short = duplex_supported.is_none_or(|list| list.contains(&Duplex::ShortEdge));
    duplex_combo.append(
        Some(DuplexChoice::OneSided.id()),
        &DuplexChoice::OneSided.label(),
    );
    if has_long {
        duplex_combo.append(
            Some(DuplexChoice::AutomaticLongEdge.id()),
            &DuplexChoice::AutomaticLongEdge.label(),
        );
    }
    if has_short {
        duplex_combo.append(
            Some(DuplexChoice::AutomaticShortEdge.id()),
            &DuplexChoice::AutomaticShortEdge.label(),
        );
    }
    duplex_combo.append(
        Some(DuplexChoice::Manual.id()),
        &DuplexChoice::Manual.label(),
    );
    duplex_combo.set_active_id(Some("one-sided"));
    duplex_combo.set_tooltip_text(Some(&tr(
        "Manual: prints the front, you flip the stack, the program prints the back.",
    )));
    grid.attach(duplex_combo.widget(), 1, row, 1, 1);
    row += 1;

    // Sem nota sob o frente e verso (pedido registrado): o
    // manual continua sempre na lista, sem frase embaixo.

    *next_row = row;
    SheetControls {
        per_sheet_combo,
        order_combo,
        booklet_check,
        color_combo,
        marks_check,
        notes_check,
        margin_spin,
        duplex_combo,
        rotation_combo,
    }
}

#[cfg(test)]
mod tests {
    use super::{fit_dimension, range_spin_width_chars, sheet_rect, PREVIEW_HEIGHT, PREVIEW_WIDTH};

    #[test]
    fn dialog_fits_content_capped_by_parent() {
        // Natural manda quando cabe na mãe: sem sobra.
        assert_eq!(fit_dimension(732, 1100), 732);
        // Mãe menor vira teto (com respiro), conteúdo rola.
        assert_eq!(fit_dimension(732, 700), 660);
        // Sem mãe medida, natural.
        assert_eq!(fit_dimension(732, 0), 732);
    }

    #[test]
    fn range_fields_follow_total_digits() {
        assert_eq!(range_spin_width_chars(6), 1);
        assert_eq!(range_spin_width_chars(65), 2);
        assert_eq!(range_spin_width_chars(102), 3);
        assert_eq!(range_spin_width_chars(12_345), 5);
    }

    #[test]
    fn sheet_turns_with_the_chosen_orientation_inside_the_fixed_frame() {
        // Retrato A4: folha em pé, altura cheia do quadro,
        // centrada — quadro e diálogo não mudam de tamanho.
        let portrait = sheet_rect(PREVIEW_WIDTH, PREVIEW_HEIGHT, 339.0, 480.0);
        assert!((portrait.3 - 280.0).abs() < 0.001);
        assert!(portrait.2 < portrait.3);
        // Paisagem/livreto: folha deitada, largura cheia.
        let landscape = sheet_rect(PREVIEW_WIDTH, PREVIEW_HEIGHT, 480.0, 339.0);
        assert!((landscape.2 - 242.0).abs() < 0.001);
        assert!(landscape.3 < landscape.2);
        // Automática segue a página: página deitada dá folha
        // deitada, página em pé dá folha em pé (mesma conta).
        // Centro da folha é o centro do quadro nos dois casos,
        // e nada passa do quadro.
        for rect in [portrait, landscape] {
            assert!((rect.0 + rect.2 / 2.0 - f64::from(PREVIEW_WIDTH) / 2.0).abs() < 0.001);
            assert!((rect.1 + rect.3 / 2.0 - f64::from(PREVIEW_HEIGHT) / 2.0).abs() < 0.001);
            assert!(rect.0 >= 10.0 && rect.1 >= 10.0);
            assert!(rect.0 + rect.2 <= f64::from(PREVIEW_WIDTH) - 10.0 + 0.001);
            assert!(rect.1 + rect.3 <= f64::from(PREVIEW_HEIGHT) - 10.0 + 0.001);
        }
        // Quadro maior (janela larga) centra a mesma folha.
        assert_eq!(
            sheet_rect(400, 400, 480.0, 339.0),
            (
                79.0,
                (400.0 - 242.0 * 339.0 / 480.0) / 2.0,
                242.0,
                242.0 * 339.0 / 480.0
            )
        );
    }
}
