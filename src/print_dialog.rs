//! Diálogo de impressão: opções, prévia fiel ao lado dos controles,
//! resumo de folhas, caminho que o trabalho vai tomar e validação
//! antes de fechar.
//!
//! Peças: este arquivo guarda o estado do diálogo (`PrintDialog`,
//! agrupado em casca/controles/estado) e a leitura da escolha;
//! `print_dialog_build` monta os widgets, `print_dialog_wire`
//! liga controles, descoberta, prévia e envio, e
//! `print_dialog_events` trata os eventos assíncronos. Comportamento:
//! descoberta de impressoras em segundo plano com a padrão
//! pré-selecionada, Esc fecha, salvar como PDF sempre disponível,
//! frente e verso manual sempre oferecido, padrões de leigo
//! (orientação automática, escala que não corta), memória das
//! últimas opções por impressora, prévia navegável por folha com
//! erro visível e nada enviado com opção inválida em silêncio.

use crate::app::ViewerController;
use crate::i18n::{tr, trf};
use crate::print_choice::{
    choice_warnings, clicked_page_selection, page_selection, preview_physical_sheet,
    preview_sheet_side, validate_choice, DialogChoice, DuplexChoice,
};
use crate::printing::{
    cached_printer_announcement, inspect_pdf_background, inspect_pdf_page_sizes_background,
    last_known_printer_announcement, paper_size_by_name, print_path, print_path_for_file,
    print_summary, printer_announcement, Duplex, PreviewImage, PrintBackend, PrintColor,
    PrintOptions, PrintOrientation, PrintScale, PrinterAnnouncement, PrinterDiscoveryResult,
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
pub(crate) type PageSizes = Vec<(f64, f64)>;

/// Prévia em andamento: geração + canal da resposta do serviço.
pub(crate) type PreviewReceiver =
    Rc<RefCell<Option<(u64, mpsc::Receiver<Result<PreviewImage, String>>)>>>;

pub(crate) fn attach_label(grid: &gtk::Grid, text: &str, row: i32) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_halign(gtk::Align::Start);
    grid.attach(&label, 0, row, 1, 1);
    label
}

/// Troca o texto só quando muda: `set_text` repetido com o
/// mesmo conteúdo força layout/dano à toa a cada atualização.
pub(crate) fn set_label_text(label: &gtk::Label, text: &str) {
    if label.text() != text {
        label.set_text(text);
    }
}

pub(crate) fn wrap_label(text: Option<&str>) -> gtk::Label {
    let label = gtk::Label::new(text);
    label.set_wrap(true);
    label.set_xalign(0.0);
    label
}

/// Casca do diálogo: janela, grade de controles e ações.
pub(crate) struct DialogShell {
    pub(crate) dialog: gtk::Window,
    pub(crate) content: gtk::Box,
    /// Área que rola com o conteúdo: a altura mínima dela é
    /// quem faz o diálogo crescer quando resumo e aviso
    /// pedem mais altura do que a medida da abertura.
    pub(crate) scrolled: gtk::ScrolledWindow,
    /// Seletor de abas, painel da prévia e ações: medidos
    /// depois de montar os controles para o diálogo nascer
    /// justo no conteúdo, sem sobra (ver `fit_to_content`).
    pub(crate) switcher: gtk::Box,
    pub(crate) preview_panel: gtk::Box,
    pub(crate) actions: gtk::Box,
    pub(crate) grid: gtk::Grid,
    /// Botões das abas: destino salvar como PDF esconde o de
    /// opções (não há máquina) e volta para a Página.
    pub(crate) page_button: gtk::ToggleButton,
    pub(crate) printer_button: gtk::ToggleButton,
    pub(crate) printer_info: gtk::Label,
    /// "Histórico de impressão", ao lado do modelo no cartão.
    pub(crate) history_button: gtk::Button,
    /// Anunciadas pela impressora, reconstruídas a cada sonda.
    pub(crate) printer_options_grid: gtk::Grid,
    pub(crate) preview: PreviewWidgets,
    /// Toasts do próprio diálogo (modal: o toast da janela
    /// principal ficaria atrás dele). Aviso transitório mora
    /// aqui, não no corpo; decisão/bloqueio fica visível.
    pub(crate) toast_overlay: adw::ToastOverlay,
    /// Rodapé esquerdo: mostra o tracejado da área que a
    /// impressora imprime na prévia. Desligado por padrão;
    /// não muda escala, geometria nem envio.
    pub(crate) show_printable_area_check: gtk::CheckButton,
    pub(crate) cancel_button: gtk::Button,
    pub(crate) submit_button: gtk::Button,
}

/// Painel da prévia da folha (imagem, navegação, resumo, avisos).
pub(crate) struct PreviewWidgets {
    /// Área de desenho de tamanho fixo (262×300): a folha é
    /// desenhada sempre no mesmo retângulo dentro dela, então
    /// trocar opção/escala/folha muda só o desenho interno —
    /// quadro, folha e diálogo não se mexem. (Um `gtk::Picture`
    /// pedia o tamanho natural da textura, até 480px, e o
    /// quadro sambava a cada troca.)
    pub(crate) picture: gtk::DrawingArea,
    /// Superfície da folha atual, desenhada pela área acima.
    pub(crate) surface: Rc<RefCell<Option<gtk::cairo::ImageSurface>>>,
    /// Camada do tracejado por cima da superfície: área da
    /// fila e tamanho do papel, resolvidos da sonda guardada.
    /// Ligar/desligar só redesenha a área de desenho — a
    /// folha não é renderizada de novo.
    pub(crate) area_overlay: Rc<RefCell<Option<(crate::printable_area::PrintableArea, f64, f64)>>>,
    pub(crate) previous_sheet_button: gtk::Button,
    pub(crate) sheet_label: gtk::Label,
    pub(crate) next_sheet_button: gtk::Button,
    pub(crate) error_label: gtk::Label,
    /// Primeira linha do resumo ("102 páginas · 26 folhas"),
    /// em destaque; os detalhes vão um por linha abaixo.
    pub(crate) summary_label: gtk::Label,
    pub(crate) summary_details: gtk::Box,
    pub(crate) warning_label: gtk::Label,
}

/// Controles de destino: impressora/arquivo e descoberta.
pub(crate) struct DestinationControls {
    pub(crate) destination_combo: crate::paper_combo::PrintCombo,
    /// Linha da descoberta: só spinner + "Procurando…"
    /// enquanto busca. Não achou/falhou é toast com a ação
    /// "Procurar de novo" no próprio toast (pedido registrado),
    /// nada no corpo do diálogo.
    pub(crate) discovery_box: gtk::Box,
    pub(crate) discovery_spinner: gtk::Spinner,
    pub(crate) discovery_label: gtk::Label,
    pub(crate) file_label: gtk::Label,
    pub(crate) file_row: gtk::Box,
    pub(crate) file_path_label: gtk::Label,
    pub(crate) choose_file_button: gtk::Button,
}

/// Controles de páginas/cópias/papel/escala/margem.
pub(crate) struct PageControls {
    pub(crate) range_combo: crate::paper_combo::PrintCombo,
    pub(crate) from_label: gtk::Label,
    pub(crate) from_spin: gtk::SpinButton,
    pub(crate) to_label: gtk::Label,
    pub(crate) to_spin: gtk::SpinButton,
    pub(crate) copies_spin: gtk::SpinButton,
    pub(crate) collate_check: gtk::CheckButton,
    pub(crate) paper_combo: crate::paper_combo::PrintCombo,
    /// Medida do papel personalizado: só aparece quando o
    /// formato escolhido é o personalizado anunciado.
    pub(crate) custom_paper_row: gtk::Box,
    pub(crate) custom_paper_width_spin: gtk::SpinButton,
    pub(crate) custom_paper_height_spin: gtk::SpinButton,
    pub(crate) orientation_combo: crate::paper_combo::PrintCombo,
    pub(crate) scale_combo: crate::paper_combo::PrintCombo,
    pub(crate) scale_percent_label: gtk::Label,
    pub(crate) scale_spin: gtk::SpinButton,
}

/// Controles de folha: páginas por folha, ordem, cor, duplex, rotação.
pub(crate) struct SheetControls {
    pub(crate) per_sheet_combo: crate::paper_combo::PrintCombo,
    pub(crate) order_combo: crate::paper_combo::PrintCombo,
    pub(crate) booklet_check: gtk::CheckButton,
    pub(crate) color_combo: crate::paper_combo::PrintCombo,
    /// "Imprimir marcas": desligado por padrão, só neste
    /// trabalho, nunca lembrado por impressora.
    pub(crate) marks_check: gtk::CheckButton,
    pub(crate) notes_check: gtk::CheckButton,
    pub(crate) margin_spin: gtk::SpinButton,
    pub(crate) duplex_combo: crate::paper_combo::PrintCombo,
    pub(crate) rotation_combo: crate::paper_combo::PrintCombo,
}

/// Fila + anúncio já montados na aba de opções.
pub(crate) type AppliedAnnouncement = Option<(Option<String>, Option<PrinterAnnouncement>)>;

/// Aba "Opções da impressora": o que a fila anuncia além dos
/// controles do diálogo, montada quando a sonda volta.
pub(crate) struct PrinterOptionControls {
    pub(crate) info: gtk::Label,
    pub(crate) history_button: gtk::Button,
    pub(crate) grid: gtk::Grid,
    /// Último anúncio montado na aba (fila + anúncio):
    /// conferência que traz o mesmo não reconstrói nada —
    /// reconstruir igual fazia a tela dar mexida.
    pub(crate) applied: Rc<RefCell<AppliedAnnouncement>>,
    pub(crate) combos: Rc<
        RefCell<
            Vec<(
                crate::printer_options::PrinterOption,
                crate::paper_combo::PrintCombo,
            )>,
        >,
    >,
}

pub(crate) struct DialogControls {
    pub(crate) destination: DestinationControls,
    pub(crate) pages: PageControls,
    pub(crate) sheet: SheetControls,
    pub(crate) printer_options: PrinterOptionControls,
}

/// Acorde por evento do diálogo (descoberta, duplex, tamanhos e
/// prévia acordam a interface quando respondem — sem timer).
pub(crate) struct WakeState {
    pub(crate) token: std::sync::Arc<std::sync::atomic::AtomicU64>,
    pub(crate) wake: crate::ui_dispatch::WakeFn,
}

/// Estado da prévia da folha.
pub(crate) struct PreviewState {
    pub(crate) dirty: Rc<Cell<bool>>,
    pub(crate) generation: Rc<Cell<u64>>,
    /// Dono da prévia na fila do serviço: mudança de controle
    /// coalesce cancelando a prévia velha enfileirada; fechar ou
    /// clicar Imprimir cancela o que restar.
    pub(crate) owner: u64,
    pub(crate) rx: PreviewReceiver,
    pub(crate) sheet_index: Rc<Cell<u32>>,
    pub(crate) total_sheets: Rc<Cell<u32>>,
    /// Chave da última prévia pedida (opções que mudam a folha):
    /// trocar destino, cópias ou frente e verso não re-renderiza
    /// a mesma folha — a última válida fica na tela.
    pub(crate) last_key: Rc<RefCell<Option<String>>>,
    /// Erro que bloqueia a prévia (escolha inválida).
    pub(crate) blocked: Rc<RefCell<Option<String>>>,
}

/// Quem mexeu nos controles: programa ou pessoa.
pub(crate) struct TouchFlags {
    /// Verdadeiro enquanto o programa (descoberta, memória, lista
    /// de duplex) mexe nos controles: não é escolha da pessoa.
    pub(crate) applying: Rc<Cell<bool>>,
    pub(crate) controls_touched: Rc<Cell<bool>>,
    pub(crate) destination_touched: Rc<Cell<bool>>,
}

/// Frente e verso anunciado pela impressora selecionada.
pub(crate) struct DuplexState {
    /// None = não deu para confirmar; Some(lista) = anunciado.
    pub(crate) supported: Rc<RefCell<Option<Vec<Duplex>>>>,
    pub(crate) cache: Rc<RefCell<HashMap<String, Option<PrinterAnnouncement>>>>,
    pub(crate) tx: mpsc::Sender<(String, Option<PrinterAnnouncement>)>,
    pub(crate) rx: DuplexProbeReceiver,
    pub(crate) pending: Rc<RefCell<HashSet<String>>>,
}

/// Tamanhos reais das páginas e proteção do documento, lidos em
/// segundo plano ao abrir (decide o caminho de salvar/imprimir).
pub(crate) type DuplexProbeReceiver =
    Rc<RefCell<mpsc::Receiver<(String, Option<PrinterAnnouncement>)>>>;

pub(crate) struct DocumentProbe {
    pub(crate) page_sizes: Rc<RefCell<Option<PageSizes>>>,
    pub(crate) encrypted: Rc<Cell<bool>>,
    pub(crate) page_sizes_rx: Rc<RefCell<mpsc::Receiver<(PageSizes, bool)>>>,
    pub(crate) page_sizes_tx: mpsc::Sender<(PageSizes, bool)>,
}

pub(crate) struct DialogState {
    pub(crate) file_path: Rc<RefCell<Option<PathBuf>>>,
    pub(crate) wake: WakeState,
    pub(crate) preview: PreviewState,
    pub(crate) flags: TouchFlags,
    pub(crate) duplex: DuplexState,
    pub(crate) discovery_rx: Rc<RefCell<Option<mpsc::Receiver<PrinterDiscoveryResult>>>>,
    pub(crate) document: DocumentProbe,
    /// Fraco para si mesmo: a ação do toast ("Procurar de
    /// novo") precisa voltar ao diálogo sem ciclo de Rc.
    pub(crate) self_weak: RefCell<Option<std::rc::Weak<PrintDialog>>>,
}

/// O diálogo aberto: contexto do documento + casca + controles +
/// estado. Vive num `Rc` enquanto a janela do diálogo viver.
pub(crate) struct PrintDialog {
    pub(crate) controller: Rc<ViewerController>,
    pub(crate) document_path: PathBuf,
    pub(crate) page_count: u32,
    pub(crate) current_page: u32,
    /// Marcas de texto do documento ao abrir o diálogo (foto:
    /// o diálogo é modal, marca não muda por baixo dele).
    /// Vazio = interruptor desabilitado.
    pub(crate) marks: Vec<crate::printing::PrintMark>,
    pub(crate) notes: Vec<crate::printing::PrintNote>,
    /// Vista espelhada na tela: a impressão sai original e o
    /// diálogo avisa (nunca espelha em silêncio nem finge).
    pub(crate) mirrored_view: bool,
    pub(crate) backend: PrintBackend,
    pub(crate) cups_available: bool,
    pub(crate) remembered_by_printer: Rc<HashMap<String, crate::session::RememberedPrintOptions>>,
    pub(crate) last_printer: Option<String>,
    pub(crate) default_file_name: String,
    pub(crate) shell: DialogShell,
    pub(crate) controls: DialogControls,
    pub(crate) state: DialogState,
}

/// Abre o diálogo de impressão do documento atual.
pub(crate) fn show_print_options_dialog(controller: &Rc<ViewerController>) {
    show_print_options_dialog_inner(controller, None);
}

/// O mesmo diálogo aberto pelo clique direito numa página: ela
/// vira a página atual do diálogo e já vem pré-selecionada
/// ("Página atual (N)"), sem navegar na tela nem mudar a
/// página atual do documento. Trocar para todas/intervalo/
/// ímpares/pares continua normal no diálogo.
pub(crate) fn show_print_options_dialog_on_page(
    controller: &Rc<ViewerController>,
    clicked_page_index: i32,
) {
    show_print_options_dialog_inner(controller, Some(clicked_page_index));
}

fn show_print_options_dialog_inner(
    controller: &Rc<ViewerController>,
    clicked_page_index: Option<i32>,
) {
    let (document_path, page_count, current_page, document_rotation, mirrored_view) = {
        let state = controller.runtime.state.borrow();
        match state.path.clone() {
            Some(path) => {
                let page_count = state.page_count.max(1) as u32;
                let current_page =
                    (state.page_index.clamp(0, state.page_count.max(1) - 1) + 1) as u32;
                (
                    path,
                    page_count,
                    current_page,
                    state.rotation,
                    state.mirrored,
                )
            }
            None => {
                drop(state);
                controller.show_toast(&tr("Open a PDF before printing."));
                return;
            }
        }
    };
    // Página do clique manda no diálogo; sem clique em página,
    // vale a página atual da tela, sem pré-seleção.
    let preselected = clicked_page_selection(clicked_page_index, page_count);
    show_dialog(
        controller,
        document_path,
        page_count,
        preselected.unwrap_or(current_page),
        preselected.is_some(),
        document_rotation,
        mirrored_view,
        None,
    );
}

/// O mesmo diálogo sobre outro arquivo (o PDF temporário do
/// trecho selecionado): prévia, resumo e envio iguais, com a
/// pasta do documento original como destino padrão de
/// "salvar como PDF" — nunca a pasta temporária escondida.
pub(crate) fn show_print_options_dialog_for(
    controller: &Rc<ViewerController>,
    document_path: std::path::PathBuf,
    page_count: u32,
    default_file_dir: Option<std::path::PathBuf>,
) {
    show_dialog(
        controller,
        document_path,
        page_count.max(1),
        1,
        false,
        0,
        false,
        default_file_dir,
    );
}

#[allow(deprecated, clippy::too_many_arguments)]
fn show_dialog(
    controller: &Rc<ViewerController>,
    document_path: std::path::PathBuf,
    page_count: u32,
    current_page: u32,
    // Abrir já em "Página atual (N)": só pelo clique direito
    // na página; nos outros caminhos o diálogo abre normal.
    preselect_current_page: bool,
    document_rotation: i32,
    mirrored_view: bool,
    default_file_dir: Option<std::path::PathBuf>,
) {
    let backend = controller.services.printer.backend().clone();
    let cups_available = backend.cups_available();
    // Memória por impressora e última impressora usada, lidas uma
    // vez ao abrir (o arquivo de configurações tem dono único).
    // Abrir o diálogo nunca espera sonda: as opções vêm da
    // pré-carga feita ao abrir o documento, lida ANTES de
    // montar qualquer widget — destino, papel e frente e
    // verso nascem prontos, sem mexida (pedido do usuário).
    // Guardado vencido confere em segundo plano depois.
    let settings = crate::session::current_app_settings();
    let preloaded = crate::print_preload::snapshot(settings.last_printer.as_deref());
    let remembered_paper = preloaded
        .initial_printer
        .as_ref()
        .and_then(|printer| settings.print_options_by_printer.get(printer))
        .map(|remembered| remembered.paper.clone());
    // Foto das marcas deste documento: sem marcas, o
    // interruptor nasce desabilitado; com marcas, desligado.
    let marks = crate::text_highlight::print_marks_for(controller, &document_path);
    let notes = crate::note::print_notes_for(controller, &document_path);
    let shell = crate::print_dialog_build::build_shell(&controller.chrome.window);
    let built = crate::print_dialog_build::build_controls(
        &shell,
        cups_available,
        &document_path,
        page_count,
        current_page,
        !marks.is_empty(),
        !notes.is_empty(),
        document_rotation,
        default_file_dir.as_deref(),
        &preloaded,
        remembered_paper.as_deref(),
    );
    if preselect_current_page {
        // Antes de ligar os sinais: nasce em "Página atual (N)"
        // sem disparar mudança de usuário, e o intervalo
        // personalizado já parte da página clicada se a pessoa
        // trocar para ele. Memória por impressora não guarda
        // intervalo, então nada sobrescreve isto depois.
        built
            .controls
            .pages
            .range_combo
            .set_active_id(Some("current"));
        built
            .controls
            .pages
            .from_spin
            .set_value(f64::from(current_page));
        built
            .controls
            .pages
            .to_spin
            .set_value(f64::from(current_page));
    }
    let state = DialogState::new(built.file_path);
    state.probe_document(&document_path);
    let dialog = Rc::new(PrintDialog {
        controller: controller.clone(),
        document_path,
        page_count,
        current_page,
        marks,
        notes,
        mirrored_view,
        backend,
        cups_available,
        remembered_by_printer: Rc::new(settings.print_options_by_printer),
        last_printer: settings.last_printer,
        default_file_name: built.default_file_name,
        shell,
        controls: built.controls,
        state,
    });
    *dialog.state.self_weak.borrow_mut() = Some(Rc::downgrade(&dialog));
    // Anúncio pré-carregado já vale para validação e área de
    // impressão; fresco também entra no cache do diálogo
    // (vencido confere em segundo plano, sem trocar a tela).
    *dialog.state.duplex.supported.borrow_mut() = preloaded
        .announcement
        .as_ref()
        .and_then(|announcement| announcement.duplex.clone());
    if preloaded.announcement_fresh {
        if let Some(printer) = &preloaded.initial_printer {
            dialog
                .state
                .duplex
                .cache
                .borrow_mut()
                .insert(printer.clone(), preloaded.announcement.clone());
        }
    }
    dialog.wire_controls();
    dialog.wire_preview_navigation();
    dialog.wire_file_chooser();
    dialog.wire_event_handler();
    dialog.start_initial_discovery(&preloaded);
    dialog.refresh_summary();
    dialog.wire_actions();
    // Mede só depois de tudo montado e sincronizado, ainda
    // antes de apresentar: nasce no tamanho final.
    crate::print_dialog_build::fit_to_content(&dialog.shell, &controller.chrome.window);
    dialog.shell.dialog.present();
    if !cups_available {
        // Sem CUPS o destino já é arquivo; o porquê é aviso
        // transitório, toast — não cartão no corpo do diálogo.
        dialog.show_toast(&tr(
            "Printing is not available on this computer; saving as PDF still works.",
        ));
    }
}

impl DialogState {
    fn new(file_path: Rc<RefCell<Option<PathBuf>>>) -> Self {
        let token = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let wake = {
            let token = token.clone();
            std::sync::Arc::new(move || {
                crate::ui_dispatch::wake(token.load(std::sync::atomic::Ordering::Relaxed))
            })
        };
        let (duplex_tx, duplex_rx) = mpsc::channel::<(String, Option<PrinterAnnouncement>)>();
        let (page_sizes_tx, page_sizes_rx) = mpsc::channel::<(PageSizes, bool)>();
        Self {
            file_path,
            wake: WakeState { token, wake },
            preview: PreviewState {
                dirty: Rc::new(Cell::new(true)),
                generation: Rc::new(Cell::new(0)),
                owner: crate::app::next_controller_id(),
                rx: Rc::new(RefCell::new(None)),
                sheet_index: Rc::new(Cell::new(0)),
                total_sheets: Rc::new(Cell::new(0)),
                last_key: Rc::new(RefCell::new(None)),
                blocked: Rc::new(RefCell::new(None)),
            },
            flags: TouchFlags {
                applying: Rc::new(Cell::new(false)),
                controls_touched: Rc::new(Cell::new(false)),
                destination_touched: Rc::new(Cell::new(false)),
            },
            duplex: DuplexState {
                supported: Rc::new(RefCell::new(None)),
                cache: Rc::new(RefCell::new(HashMap::new())),
                tx: duplex_tx,
                rx: Rc::new(RefCell::new(duplex_rx)),
                pending: Rc::new(RefCell::new(HashSet::new())),
            },
            discovery_rx: Rc::new(RefCell::new(None)),
            document: DocumentProbe {
                page_sizes: Rc::new(RefCell::new(None)),
                encrypted: Rc::new(Cell::new(false)),
                page_sizes_rx: Rc::new(RefCell::new(page_sizes_rx)),
                page_sizes_tx,
            },
            self_weak: RefCell::new(None),
        }
    }

    /// Lê tamanhos/proteção em segundo plano e acorda o diálogo.
    /// Sem a inspeção, assume protegido: compõe local e o aviso de
    /// desproteção aparece — nunca finge que sabe.
    fn probe_document(&self, document_path: &std::path::Path) {
        let tx = self.document.page_sizes_tx.clone();
        let path = document_path.to_path_buf();
        let wake = self.wake.wake.clone();
        let fallback_tx = tx.clone();
        let spawned = thread::Builder::new()
            .name("bigpdfview-print-page-sizes".into())
            .spawn(move || {
                let sizes = inspect_pdf_page_sizes_background(&path).unwrap_or_default();
                let encrypted = inspect_pdf_background(&path)
                    .map(|info| info.encrypted)
                    .unwrap_or(false);
                let _ = tx.send((sizes, encrypted));
                wake();
            });
        if spawned.is_err() {
            let _ = fallback_tx.send((PageSizes::default(), true));
            (self.wake.wake)();
        }
    }
}

impl PrintDialog {
    /// Papel escolhido: formato comum pelo nome anunciado;
    /// personalizado com a medida dos campos — modelo vira
    /// medida concreta no envio, nome concreto anunciado sem
    /// edição sai exatamente como a fila anunciou.
    fn collect_paper(&self) -> crate::printing::PaperSize {
        let Some(id) = self.controls.pages.paper_combo.active_id() else {
            return PAPER_SIZES[0].clone();
        };
        if !crate::paper_sizes::is_custom_paper(&id) {
            return paper_size_by_name(&id);
        }
        let width = self.controls.pages.custom_paper_width_spin.value();
        let height = self.controls.pages.custom_paper_height_spin.value();
        if let Some((announced_width, announced_height)) =
            crate::paper_sizes::custom_paper_dimensions(&id)
        {
            if (announced_width - width).abs() < 0.05 && (announced_height - height).abs() < 0.05 {
                return paper_size_by_name(&id);
            }
        }
        crate::paper_sizes::custom_paper(&id, width, height)
    }

    /// Mostra/esconde a medida do personalizado conforme o
    /// formato escolhido, sem mexer nos valores digitados.
    pub(crate) fn sync_custom_paper_row(&self) {
        let active = self.controls.pages.paper_combo.active_id();
        let custom = active
            .as_deref()
            .is_some_and(crate::paper_sizes::is_custom_paper);
        self.controls.pages.custom_paper_row.set_visible(custom);
        // Sem borda não tem margem: campo travado no valor
        // lembrado, prévia e envio com margem zero.
        let borderless = active
            .as_deref()
            .is_some_and(crate::paper_sizes::is_borderless_media);
        self.controls.sheet.margin_spin.set_sensitive(!borderless);
    }

    /// Lê a escolha atual dos controles. É a única fonte para o
    /// envio, a prévia, o resumo e a memória. Nada é zerado em
    /// silêncio: cópias/frente e verso escolhidos para arquivo
    /// continuam na escolha e a validação recusa com mensagem.
    pub(crate) fn collect_choice(&self) -> DialogChoice {
        let mode = self
            .controls
            .pages
            .range_combo
            .active_id()
            .map(|id| id.to_string())
            .unwrap_or_else(|| "all".to_string());
        let (page_range, page_set) = page_selection(
            &mode,
            self.current_page,
            (
                self.controls.pages.from_spin.value_as_int().max(1) as u32,
                self.controls.pages.to_spin.value_as_int().max(1) as u32,
            ),
        );
        let destination = self
            .controls
            .destination
            .destination_combo
            .active_id()
            .map(|id| id.to_string())
            .unwrap_or_else(|| "default".to_string());
        let (printer, print_to_file) = if destination == "file" {
            (None, self.state.file_path.borrow().clone())
        } else if let Some(name) = destination.strip_prefix("printer:") {
            (Some(name.to_string()), None)
        } else {
            (None, None)
        };
        let duplex = self
            .controls
            .sheet
            .duplex_combo
            .active_id()
            .map(|id| DuplexChoice::from_id(&id))
            .unwrap_or(DuplexChoice::OneSided);
        let paper = self.collect_paper();
        // Opções anunciadas no valor atual (inclusive padrão):
        // tipo/origem do papel podem mudar a área imprimível.
        let selected_announced: Vec<(String, String)> = self
            .controls
            .printer_options
            .combos
            .borrow()
            .iter()
            .filter_map(|(option, combo)| {
                combo
                    .active_id()
                    .map(|chosen| (option.name.clone(), chosen.to_string()))
            })
            .collect();
        // Só o diferente do padrão da fila viaja: no padrão,
        // quem decide é a impressora.
        let printer_options: Vec<(String, String)> = self
            .controls
            .printer_options
            .combos
            .borrow()
            .iter()
            .filter_map(|(option, combo)| {
                // Espelhada do diálogo nunca viaja de novo:
                // quem manda é o controle de lá.
                if option.controlled_in_dialog {
                    return None;
                }
                let chosen = combo.active_id()?.to_string();
                (chosen != option.default).then(|| (option.name.clone(), chosen))
            })
            .collect();
        // Área real desta fila para este papel/tipo/origem,
        // só quando a exibição está ligada: é o tracejado da
        // prévia, varia por impressora e não muda a impressão.
        let printable_area = if self.shell.show_printable_area_check.is_active() {
            printer.as_deref().and_then(|printer| {
                self.printable_area_for(printer, &paper, &selected_announced, duplex)
            })
        } else {
            None
        };
        DialogChoice {
            options: PrintOptions {
                page_range,
                page_set,
                copies: self.controls.pages.copies_spin.value_as_int().max(1) as u32,
                collate: self.controls.pages.collate_check.is_active(),
                printer,
                print_to_file,
                orientation: match self.controls.pages.orientation_combo.active_id().as_deref() {
                    Some("landscape") => PrintOrientation::Landscape,
                    Some("portrait") => PrintOrientation::Portrait,
                    _ => PrintOrientation::Auto,
                },
                scale: match self.controls.pages.scale_combo.active_id().as_deref() {
                    Some("actual") => PrintScale::ActualSize,
                    Some("percent") => PrintScale::Percent(
                        self.controls.pages.scale_spin.value_as_int().clamp(10, 400) as u32,
                    ),
                    _ => PrintScale::FitToPage,
                },
                paper,
                printable_area,
                margin_mm: self.controls.sheet.margin_spin.value(),
                pages_per_sheet: self
                    .controls
                    .sheet
                    .per_sheet_combo
                    .active_id()
                    .and_then(|id| id.parse::<u32>().ok())
                    .unwrap_or(1),
                booklet: self.controls.sheet.booklet_check.is_active(),
                sheet_order: match self.controls.sheet.order_combo.active_id().as_deref() {
                    Some("columns") => SheetOrder::ColumnsFirst,
                    _ => SheetOrder::RowsFirst,
                },
                color: match self.controls.sheet.color_combo.active_id().as_deref() {
                    Some("gray") => PrintColor::Grayscale,
                    _ => PrintColor::Color,
                },
                duplex: duplex.options_duplex(),
                rotation: self
                    .controls
                    .sheet
                    .rotation_combo
                    .active_id()
                    .and_then(|id| id.parse::<i32>().ok())
                    .unwrap_or(0),
                manual_duplex_pass: None,
                overwrite_existing: false,
                preserve_page_sizes: false,
                document_encrypted: self.state.document.encrypted.get(),
                // Imprimir/salvar pelo diálogo é o uso
                // permitido; quem respeita cópia proibida é
                // extrair páginas.
                respect_copy_permission: false,
                // Só neste trabalho: desligado, as marcas nem
                // viajam nas opções; ligado, compõe sobre as
                // páginas e a prévia mostra o mesmo.
                print_marks: self.controls.sheet.marks_check.is_active() && !self.marks.is_empty(),
                printer_options,
                marks: if self.controls.sheet.marks_check.is_active() {
                    self.marks.clone()
                } else {
                    Vec::new()
                },
                print_notes: self.controls.sheet.notes_check.is_active() && !self.notes.is_empty(),
                notes: if self.controls.sheet.notes_check.is_active() {
                    self.notes.clone()
                } else {
                    Vec::new()
                },
            },
            duplex,
        }
    }

    /// Área imprimível anunciada por esta fila para o papel
    /// e as opções escolhidas. Sem anúncio que case, `None`:
    /// margem não se inventa.
    fn printable_area_for(
        &self,
        printer: &str,
        paper: &crate::printing::PaperSize,
        selected_announced: &[(String, String)],
        duplex: DuplexChoice,
    ) -> Option<crate::printable_area::PrintableArea> {
        // Sem borda anunciado é folha até a beirada, mesmo
        // antes de a sonda da fila voltar.
        if crate::paper_sizes::is_borderless_paper(paper) {
            return Some(crate::printable_area::PrintableArea::FULL_SHEET);
        }
        let duplex = Some(duplex.is_automatic());
        if let Some(announcement) = self.state.duplex.cache.borrow().get(printer) {
            return announcement.as_ref().and_then(|announcement| {
                crate::printable_area::printable_area_for(
                    &announcement.printable_areas,
                    paper,
                    selected_announced,
                    duplex,
                )
            });
        }
        // Fresco ou último conhecido: o tracejado nasce com o
        // guardado, sem esperar a conferência.
        let announcement = cached_printer_announcement(printer)
            .and_then(|announcement| announcement)
            .or_else(|| last_known_printer_announcement(printer));
        announcement.and_then(|announcement| {
            crate::printable_area::printable_area_for(
                &announcement.printable_areas,
                paper,
                selected_announced,
                duplex,
            )
        })
    }

    /// A sonda desta fila já voltou (com ou sem anúncio)?
    fn announcement_known(&self, printer: &str) -> bool {
        self.state.duplex.cache.borrow().contains_key(printer)
            || cached_printer_announcement(printer).is_some()
    }

    /// Suporte a duplex automático para a validação: Some(true/false)
    /// quando a impressora anunciou; None quando não deu para saber.
    pub(crate) fn automatic_support(&self) -> Option<bool> {
        self.state
            .duplex
            .supported
            .borrow()
            .as_ref()
            .map(|supported| supported.iter().any(|option| *option != Duplex::OneSided))
    }

    /// Repintagem completa do diálogo, para nenhum resíduo de
    /// texto anterior ficar sobre o novo (pontinhos à direita
    /// de "1 folha" ao trocar opções, relato registrado — a
    /// invalidação só na janela não resolveu na máquina dele).
    /// Invalida o conteúdo e cada texto do painel da prévia
    /// (que têm fundo opaco do tema e largura cheia, ver
    /// `print_dialog_build`), e repete uma vez no idle, depois
    /// que o layout novo assenta: dano calculado antes da
    /// realocação não cobre onde o texto velho estava.
    pub(crate) fn repaint_dialog(&self) {
        let widgets: Vec<gtk::Widget> = vec![
            self.shell.content.clone().upcast(),
            self.shell.preview.picture.clone().upcast(),
            self.shell.preview.sheet_label.clone().upcast(),
            self.shell.preview.error_label.clone().upcast(),
            self.shell.preview.summary_label.clone().upcast(),
            self.shell.preview.warning_label.clone().upcast(),
        ];
        for widget in &widgets {
            widget.queue_draw();
        }
        gtk::glib::idle_add_local_once(move || {
            for widget in &widgets {
                widget.queue_draw();
            }
        });
    }

    /// Resumo em linhas: essencial em destaque, detalhes um
    /// por linha com ícone, em tom mais leve.
    fn show_summary(&self, summary: &crate::printing::PrintSummary) {
        let mut lines = summary.describe_lines().into_iter();
        if let Some((_, headline)) = lines.next() {
            set_label_text(&self.shell.preview.summary_label, &headline);
        }
        let details = &self.shell.preview.summary_details;
        while let Some(child) = details.first_child() {
            details.remove(&child);
        }
        for (icon, text) in lines {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let image = gtk::Image::from_icon_name(icon);
            image.set_valign(gtk::Align::Start);
            image.add_css_class("dim-label");
            row.append(&image);
            let label = wrap_label(Some(&text));
            label.set_hexpand(true);
            label.set_max_width_chars(28);
            label.add_css_class("dim-label");
            row.append(&label);
            details.append(&row);
        }
        details.set_visible(details.first_child().is_some());
    }

    fn show_summary_error(&self, error: &str) {
        set_label_text(
            &self.shell.preview.summary_label,
            &trf(
                "You cannot print like this: {error}",
                &[("error", error.to_string())],
            ),
        );
        self.shell.preview.summary_details.set_visible(false);
    }

    /// Atualiza resumo, caminho, avisos, navegação da prévia e o
    /// rótulo do botão a partir da escolha atual. Conta pura e
    /// barata: roda a cada mudança de controle, sem renderizar.
    pub(crate) fn refresh_summary(&self) {
        self.sync_printer_option_mirrors();
        let choice = self.collect_choice();
        let validated = validate_choice(&choice, self.page_count, self.automatic_support());
        // Arquivo não tem impressora: o tracejado não se
        // aplica. Na impressora, exibir a área nunca bloqueia
        // prévia nem envio — sem informação, só avisa.
        self.shell
            .show_printable_area_check
            .set_sensitive(!choice.is_file());
        let show_area = self.shell.show_printable_area_check.is_active();
        // Camada do tracejado resolvida aqui, da sonda já
        // guardada: aparece no clique, sem esperar sonda nem
        // renderizar a folha de novo. Quando a sonda volta,
        // o refresh dela põe a camada na hora.
        *self.shell.preview.area_overlay.borrow_mut() = if show_area {
            choice.options.printable_area.map(|area| {
                (
                    area,
                    choice.options.paper.width_points,
                    choice.options.paper.height_points,
                )
            })
        } else {
            None
        };
        self.shell.preview.picture.queue_draw();
        let area_unknown = show_area
            && choice.options.printable_area.is_none()
            && choice.options.printer.is_some();
        let summary = match &validated {
            Ok(validated) => Ok(validated.summary.clone()),
            Err(_) => print_summary(&choice.options, self.page_count, choice.duplex.is_manual()),
        };
        match summary {
            Ok(summary) => {
                *self.state.preview.blocked.borrow_mut() = None;
                let total = summary.composed_sheets_per_copy.max(1);
                self.state.preview.total_sheets.set(total);
                if self.state.preview.sheet_index.get() >= total {
                    self.state.preview.sheet_index.set(total - 1);
                }
                match &validated {
                    Ok(_) => self.show_summary(&summary),
                    Err(error) => self.show_summary_error(error),
                }
                let decision = if choice.is_file() {
                    let sizes = self.state.document.page_sizes.borrow();
                    print_path_for_file(&choice.options, sizes.as_deref())
                } else {
                    print_path(&choice.options)
                };
                // Sem "Detalhes do envio" (decisão de produto):
                // resumo curto e avisos de decisão, sempre
                // visíveis, são o que a pessoa precisa.
                let mut warnings = decision.alerts.clone();
                if let Ok(validated) = &validated {
                    warnings.extend(choice_warnings(&choice, validated));
                }
                if self.mirrored_view {
                    warnings.push(tr(
                        "Mirrored view on screen; printing uses the original page.",
                    ));
                }
                if area_unknown {
                    let known = choice
                        .options
                        .printer
                        .as_deref()
                        .is_some_and(|printer| self.announcement_known(printer));
                    warnings.push(if known {
                        tr("This printer does not inform its printable area for this paper, so the dashed line cannot be shown.")
                    } else {
                        tr("Asking the printer for its printable area…")
                    });
                }
                set_label_text(&self.shell.preview.warning_label, &warnings.join("\n"));
                self.shell
                    .preview
                    .warning_label
                    .set_visible(!warnings.is_empty());
                // A prévia anda lado a lado; o rótulo conta a
                // folha física (102 lados frente e verso são
                // 51 folhas) e diz o lado dela.
                let two_sided = choice.duplex != DuplexChoice::OneSided;
                let (sheet, physical_total) =
                    preview_physical_sheet(two_sided, self.state.preview.sheet_index.get(), total);
                let sheet_text =
                    match preview_sheet_side(two_sided, self.state.preview.sheet_index.get()) {
                        Some(side) => trf(
                            "Sheet {sheet} of {total} ({side})",
                            &[
                                ("sheet", sheet.to_string()),
                                ("total", physical_total.to_string()),
                                ("side", side),
                            ],
                        ),
                        None => trf(
                            "Sheet {sheet} of {total}",
                            &[("sheet", sheet.to_string()), ("total", total.to_string())],
                        ),
                    };
                set_label_text(&self.shell.preview.sheet_label, &sheet_text);
                self.shell
                    .preview
                    .previous_sheet_button
                    .set_sensitive(self.state.preview.sheet_index.get() > 0);
                self.shell
                    .preview
                    .next_sheet_button
                    .set_sensitive(self.state.preview.sheet_index.get() + 1 < total);
            }
            Err(error) => {
                *self.state.preview.blocked.borrow_mut() = Some(error.clone());
                self.state.preview.total_sheets.set(0);
                self.show_summary_error(&error);
                self.shell.preview.warning_label.set_visible(false);
                set_label_text(&self.shell.preview.sheet_label, &tr("Sheet –"));
                self.shell
                    .preview
                    .previous_sheet_button
                    .set_sensitive(false);
                self.shell.preview.next_sheet_button.set_sensitive(false);
            }
        }
        // Resumo e aviso novos podem pedir mais altura do que
        // a abertura mediu: o diálogo cresce até caber, sem
        // linha cortada atrás do aviso nem do rodapé.
        crate::print_dialog_build::grow_dialog_to_content(&self.shell);
        // Resumo atualizado: se a prévia está suja, o tratador do
        // diálogo gera a nova (acorde por evento, sem timer).
        (self.state.wake.wake)();
        self.shell.submit_button.set_label(&if choice.is_file() {
            tr("Save PDF")
        } else if validated
            .as_ref()
            .ok()
            .and_then(|validated| validated.manual_plan.as_ref())
            .is_some_and(|plan| plan.needs_flip())
        {
            tr("Print the front")
        } else {
            tr("Print")
        });
        self.repaint_dialog();
    }

    /// Mudança feita pela pessoa: marca, agenda prévia nova
    /// e atualiza o resumo na hora.
    pub(crate) fn user_changed(&self) {
        if self.state.flags.applying.get() {
            return;
        }
        self.state.flags.controls_touched.set(true);
        self.state.preview.dirty.set(true);
        self.refresh_summary();
    }

    /// Reconstrói a lista de frente e verso conforme o anunciado:
    /// um lado só e manual sempre; automático só quando a
    /// impressora anuncia (ou quando não deu para confirmar, com
    /// aviso). Se a escolha atual some da lista, cai para o manual
    /// com aviso visível — nunca para um lado só em silêncio.
    pub(crate) fn rebuild_duplex_items(&self, supported: Option<&Vec<Duplex>>) {
        let current = self
            .controls
            .sheet
            .duplex_combo
            .active_id()
            .map(|id| DuplexChoice::from_id(&id))
            .unwrap_or(DuplexChoice::OneSided);
        let has_long = supported.is_none_or(|list| list.contains(&Duplex::LongEdge));
        let has_short = supported.is_none_or(|list| list.contains(&Duplex::ShortEdge));
        // Lista igual à que já está no combo: não reconstrói
        // (a conferência da pré-carga traz o mesmo anúncio e
        // reconstruir fazia o campo dar mexida).
        let mut wanted = vec![DuplexChoice::OneSided.id()];
        if has_long {
            wanted.push(DuplexChoice::AutomaticLongEdge.id());
        }
        if has_short {
            wanted.push(DuplexChoice::AutomaticShortEdge.id());
        }
        wanted.push(DuplexChoice::Manual.id());
        let current_ids: Vec<String> = self
            .controls
            .sheet
            .duplex_combo
            .items()
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        if current_ids.iter().map(String::as_str).collect::<Vec<_>>() == wanted {
            return;
        }
        self.state.flags.applying.set(true);
        self.controls.sheet.duplex_combo.remove_all();
        self.controls.sheet.duplex_combo.append(
            Some(DuplexChoice::OneSided.id()),
            &DuplexChoice::OneSided.label(),
        );
        if has_long {
            self.controls.sheet.duplex_combo.append(
                Some(DuplexChoice::AutomaticLongEdge.id()),
                &DuplexChoice::AutomaticLongEdge.label(),
            );
        }
        if has_short {
            self.controls.sheet.duplex_combo.append(
                Some(DuplexChoice::AutomaticShortEdge.id()),
                &DuplexChoice::AutomaticShortEdge.label(),
            );
        }
        self.controls.sheet.duplex_combo.append(
            Some(DuplexChoice::Manual.id()),
            &DuplexChoice::Manual.label(),
        );
        let available = match current {
            DuplexChoice::AutomaticLongEdge => has_long,
            DuplexChoice::AutomaticShortEdge => has_short,
            _ => true,
        };
        if available {
            self.controls
                .sheet
                .duplex_combo
                .set_active_id(Some(current.id()));
        } else {
            self.controls
                .sheet
                .duplex_combo
                .set_active_id(Some(DuplexChoice::Manual.id()));
            self.show_toast(&tr(
                "No automatic two-sided on this printer: changed to manual (you flip the stack).",
            ));
        }
        self.state.flags.applying.set(false);
    }

    /// Aplica as opções lembradas de uma impressora, se houver.
    /// Devolve (aplicou, avisou): quem chama só anuncia
    /// "opções lembradas aplicadas" se nenhum aviso mais
    /// importante (duplex trocado) já tiver ido para o toast.
    pub(crate) fn apply_remembered(&self, printer: &str) -> (bool, bool) {
        let Some(remembered) = self.remembered_by_printer.get(printer) else {
            return (false, false);
        };
        self.state.flags.applying.set(true);
        // Papel quem aplica é a reconstrução da lista da fila:
        // lembrado que ela não oferece mais cai no padrão
        // anunciado, nunca em escolha vazia.
        self.controls
            .pages
            .orientation_combo
            .set_active_id(Some(&remembered.orientation));
        self.controls
            .pages
            .scale_combo
            .set_active_id(Some(&remembered.scale));
        self.controls
            .pages
            .scale_spin
            .set_value(f64::from(remembered.scale_percent));
        self.controls
            .pages
            .scale_spin
            .set_sensitive(remembered.scale == "percent");
        self.controls
            .pages
            .scale_spin
            .set_visible(remembered.scale == "percent");
        self.controls
            .pages
            .scale_percent_label
            .set_visible(remembered.scale == "percent");
        self.controls
            .sheet
            .color_combo
            .set_active_id(Some(&remembered.color));
        self.controls
            .sheet
            .per_sheet_combo
            .set_active_id(Some(&remembered.pages_per_sheet.to_string()));
        self.controls
            .sheet
            .order_combo
            .set_sensitive(remembered.pages_per_sheet > 1);
        self.controls
            .sheet
            .booklet_check
            .set_active(remembered.booklet);
        self.controls
            .sheet
            .margin_spin
            .set_value(remembered.margin_mm);
        self.controls
            .sheet
            .order_combo
            .set_active_id(Some(&remembered.sheet_order));
        self.controls
            .sheet
            .duplex_combo
            .set_active_id(Some(&remembered.duplex));
        let mut warned = false;
        if self.controls.sheet.duplex_combo.active_id().as_deref()
            != Some(remembered.duplex.as_str())
        {
            // Automático lembrado, mas esta impressora não
            // anuncia: manual, com aviso, nunca um lado só.
            self.controls
                .sheet
                .duplex_combo
                .set_active_id(Some(DuplexChoice::Manual.id()));
            self.show_toast(&tr("Remembered options asked for automatic two-sided, which this printer does not announce: changed to manual."));
            warned = true;
        }
        self.state.flags.applying.set(false);
        (true, warned)
    }

    /// Aviso transitório do diálogo: toast sobre ele mesmo,
    /// com tempo de ler a frase inteira antes de sumir.
    pub(crate) fn show_toast(&self, message: &str) {
        self.shell
            .toast_overlay
            .add_toast(adw::Toast::builder().title(message).timeout(8).build());
    }

    /// Toast da descoberta sem impressora/com erro: a ação
    /// "Procurar de novo" vai no próprio toast (pedido do
    /// usuário), não em botão no corpo do diálogo. Tempo maior
    /// para dar tempo de tocar.
    pub(crate) fn show_toast_with_retry(&self, message: &str) {
        let toast = adw::Toast::builder()
            .title(message)
            .timeout(10)
            .button_label(tr("Search again"))
            .build();
        if let Some(weak) = self.state.self_weak.borrow().clone() {
            toast.connect_button_clicked(move |_| {
                if let Some(dialog) = weak.upgrade() {
                    dialog.start_discovery(true);
                }
            });
        }
        self.shell.toast_overlay.add_toast(toast);
    }

    /// Espelha na lista anunciada as opções que o diálogo
    /// controla (cor, escala, papel, frente e verso…): visíveis
    /// como a fila anunciou, desabilitadas e sempre no valor
    /// atual da Página — um controle só manda em cada escolha.
    fn sync_printer_option_mirrors(&self) {
        // Espelhar não é escolha da pessoa: sem a guarda, o
        // `set_active_id` do espelho dispara `user_changed`,
        // que volta aqui com a lista já emprestada e trava.
        let was_applying = self.state.flags.applying.replace(true);
        self.sync_printer_option_mirrors_inner();
        self.state.flags.applying.set(was_applying);
    }

    fn sync_printer_option_mirrors_inner(&self) {
        fn normalized(text: &str) -> String {
            text.chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .flat_map(|c| c.to_lowercase())
                .collect()
        }
        let page = &self.controls.pages;
        let sheet = &self.controls.sheet;
        let active = |combo: &crate::paper_combo::PrintCombo| {
            combo
                .active_id()
                .map(|id| id.to_string())
                .unwrap_or_default()
        };
        for (option, combo) in self.controls.printer_options.combos.borrow_mut().iter_mut() {
            if !option.controlled_in_dialog {
                continue;
            }
            let name = normalized(&option.name);
            let candidates: Vec<String> =
                if name.contains("colormode") || name.contains("colormodel") {
                    if active(&sheet.color_combo) == "gray" {
                        [
                            "monochrome",
                            "grayscale",
                            "gray",
                            "grey",
                            "blackwhite",
                            "black",
                        ]
                        .map(str::to_string)
                        .into()
                    } else {
                        ["color", "colour", "rgb", "cmyk"]
                            .map(str::to_string)
                            .into()
                    }
                } else if name == "scaling" {
                    vec![match active(&page.scale_combo).as_str() {
                        "percent" => page.scale_spin.value_as_int().to_string(),
                        _ => "100".into(),
                    }]
                } else if name.contains("scaling") {
                    match active(&page.scale_combo).as_str() {
                        "actual" | "percent" => ["none", "actualsize"].map(str::to_string).into(),
                        _ => ["fit", "fittopage"].map(str::to_string).into(),
                    }
                } else if name == "fittopage" {
                    vec![if active(&page.scale_combo) == "fit" {
                        "true".into()
                    } else {
                        "false".into()
                    }]
                } else if name == "pagesize" || name == "media" {
                    vec![page.paper_combo.active_id().unwrap_or_default()]
                } else if name.contains("duplex") || name == "sides" {
                    match active(&sheet.duplex_combo).as_str() {
                        "long-edge" => ["two-sided-long-edge", "DuplexNoTumble"]
                            .map(str::to_string)
                            .into(),
                        "short-edge" => ["two-sided-short-edge", "DuplexTumble"]
                            .map(str::to_string)
                            .into(),
                        _ => ["one-sided", "None"].map(str::to_string).into(),
                    }
                } else if name.contains("orientation") {
                    match active(&page.orientation_combo).as_str() {
                        "portrait" => ["portrait", "3"].map(str::to_string).into(),
                        "landscape" => ["landscape", "4"].map(str::to_string).into(),
                        _ => ["auto", "automatic"].map(str::to_string).into(),
                    }
                } else if name == "copies" {
                    vec![page.copies_spin.value_as_int().to_string()]
                } else if name == "collate" {
                    vec![if page.collate_check.is_active() {
                        "True".into()
                    } else {
                        "False".into()
                    }]
                } else if name == "numberup" {
                    vec![active(&sheet.per_sheet_combo)]
                } else if name == "pageset" {
                    vec![match active(&page.range_combo).as_str() {
                        "odd" => "odd".into(),
                        "even" => "even".into(),
                        _ => "all".into(),
                    }]
                } else if name == "pageranges" {
                    vec![format!(
                        "{}-{}",
                        page.from_spin.value_as_int(),
                        page.to_spin.value_as_int()
                    )]
                } else if name == "booklet" {
                    vec![if sheet.booklet_check.is_active() {
                        "True".into()
                    } else {
                        "False".into()
                    }]
                } else if name == "outputorder" {
                    vec!["normal".into()]
                } else if name == "mirror" {
                    vec!["False".into()]
                } else {
                    continue;
                };
            let chosen = candidates
                .iter()
                .find_map(|candidate| {
                    option
                        .values
                        .iter()
                        .find(|value| normalized(value) == normalized(candidate))
                        .cloned()
                })
                .unwrap_or_else(|| candidates[0].clone());
            if !option.values.contains(&chosen) {
                combo.append(
                    Some(&chosen),
                    &crate::printer_options::option_value_label(option, &chosen),
                );
                option.values.push(chosen.clone());
            }
            if combo.active_id().as_deref() != Some(chosen.as_str()) {
                combo.set_active_id(Some(&chosen));
            }
        }
    }

    /// Reconstrói a lista de formatos da aba Página com os
    /// que a impressora selecionada anuncia — cada fila tem
    /// a sua lista, maior que os clássicos. Sem anúncio de
    /// formatos, vale o catálogo conhecido. Escolha: o
    /// lembrado desta fila, senão o padrão anunciado dela.
    pub(crate) fn rebuild_paper_items(
        &self,
        printer: Option<&str>,
        announcement: Option<&PrinterAnnouncement>,
    ) {
        let announced = announcement.and_then(|a| crate::paper_sizes::announced_papers(&a.options));
        let (papers, default) = match &announced {
            Some((papers, default)) => (papers.clone(), Some(default.as_str())),
            None => (PAPER_SIZES.to_vec(), None),
        };
        let remembered = printer
            .and_then(|printer| self.remembered_by_printer.get(printer))
            .map(|remembered| remembered.paper.as_str());
        let current = self.controls.pages.paper_combo.active_id();
        // Trocar de fila sem memória dela: padrão anunciado
        // manda. Sem impressora (arquivo): mantém o atual.
        // Conferência da pré-carga com a pessoa já tendo
        // escolhido: a escolha dela fica, nunca volta sozinha
        // para o lembrado/padrão.
        let keep_current = printer.is_none()
            || (self.state.flags.controls_touched.get()
                && current
                    .as_deref()
                    .is_some_and(|current| papers.iter().any(|paper| paper.media == current)));
        let chosen = crate::paper_sizes::choose_paper(
            &papers,
            if keep_current {
                current.as_deref()
            } else {
                remembered
            },
            default,
        )
        .map(|paper| paper.media.to_string());
        // Medida do personalizado: a lembrada desta fila
        // manda; sem ela, a já digitada fica; nome concreto
        // anunciado traz a medida dele.
        let custom_dimensions = remembered
            .and_then(crate::paper_sizes::custom_paper_dimensions)
            .or_else(|| {
                current
                    .as_deref()
                    .filter(|current| crate::paper_sizes::is_custom_paper(current))
                    .map(|_| {
                        (
                            self.controls.pages.custom_paper_width_spin.value(),
                            self.controls.pages.custom_paper_height_spin.value(),
                        )
                    })
            })
            .or_else(|| {
                chosen
                    .as_deref()
                    .and_then(crate::paper_sizes::custom_paper_dimensions)
            });
        // Lista e escolha iguais às que já estão no combo:
        // não reconstrói — era essa troca igual que fazia o
        // campo dar mexida na abertura.
        let wanted_items: Vec<(String, String)> = papers
            .iter()
            .map(|paper| {
                (
                    paper.media.to_string(),
                    crate::paper_sizes::paper_label(paper),
                )
            })
            .collect();
        if self.controls.pages.paper_combo.items() != wanted_items || current != chosen {
            self.state.flags.applying.set(true);
            self.controls
                .pages
                .paper_combo
                .set_papers(&papers, chosen.as_deref());
            self.state.flags.applying.set(false);
        }
        self.state.flags.applying.set(true);
        if let Some((width, height)) = custom_dimensions {
            self.controls.pages.custom_paper_width_spin.set_value(width);
            self.controls
                .pages
                .custom_paper_height_spin
                .set_value(height);
        }
        self.state.flags.applying.set(false);
        self.sync_custom_paper_row();
        self.sync_printer_option_mirrors();
    }

    /// Reconstrói a lista anunciada na aba de opções com tudo
    /// que a impressora anuncia — nada filtrado: duplicada do
    /// diálogo e valor único aparecem também, espelhados e
    /// desabilitados — já no valor lembrado dela (ou no padrão
    /// da fila). Sem anúncio nenhum, a aba continua com os
    /// menos usados do diálogo; só cartão e lista somem.
    pub(crate) fn rebuild_printer_options(
        self: &Rc<Self>,
        printer: Option<&str>,
        announcement: Option<&PrinterAnnouncement>,
    ) {
        let controls = &self.controls.printer_options;
        // Mesmo anúncio da mesma fila já montado: não
        // reconstrói (conferência da pré-carga) — reconstruir
        // igual mexia na tela e desfazia escolha já feita.
        let applied_key = (printer.map(str::to_string), announcement.cloned());
        if controls.applied.borrow().as_ref() == Some(&applied_key) {
            self.sync_printer_option_mirrors();
            return;
        }
        *controls.applied.borrow_mut() = Some(applied_key);
        while let Some(child) = controls.grid.first_child() {
            controls.grid.remove(&child);
        }
        controls.info.set_text("");
        controls.combos.borrow_mut().clear();
        let options = announcement
            .map(|announcement| announcement.options.clone())
            .unwrap_or_default();
        let info_rows = announcement
            .map(|announcement| announcement.info.rows())
            .unwrap_or_default();
        if options.is_empty() && info_rows.is_empty() {
            // Sem anúncio a aba continua enquanto o destino é
            // impressora (o anúncio pode chegar depois). O
            // cartão fica só com o histórico de impressão, que
            // não depende do anúncio; sem impressora, some.
            controls.info.set_visible(false);
            controls.history_button.set_sensitive(printer.is_some());
            if let Some(card) = controls.info.parent() {
                card.set_visible(printer.is_some());
            }
            return;
        }
        let remembered: HashMap<String, String> = printer
            .and_then(|printer| self.remembered_by_printer.get(printer))
            .map(|remembered| remembered.printer_options.iter().cloned().collect())
            .unwrap_or_default();
        self.state.flags.applying.set(true);
        // Modelo, estado, localização, endereço e driver no
        // topo da aba, em linguagem simples; as opções vêm
        // depois, separadas.
        // Um rótulo só, criado com o diálogo: só o texto muda
        // quando o anúncio chega, e pinta sempre.
        let info_text = info_rows
            .iter()
            .map(|(label, value)| {
                format!(
                    "<b>{}:</b>  {}",
                    gtk::glib::markup_escape_text(label),
                    gtk::glib::markup_escape_text(value)
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        controls.info.set_markup(&info_text);
        controls.info.set_visible(!info_rows.is_empty());
        controls.history_button.set_sensitive(printer.is_some());
        if let Some(card) = controls.info.parent() {
            card.set_visible(!info_rows.is_empty() || printer.is_some());
        }
        for (row, option) in options.into_iter().enumerate() {
            let row = row as i32;
            let label = gtk::Label::new(Some(&crate::printer_options::option_label(&option)));
            label.set_halign(gtk::Align::Start);
            label.set_xalign(0.0);
            controls.grid.attach(&label, 0, row, 1, 1);
            let combo = crate::paper_combo::PrintCombo::new();
            for value in &option.values {
                // Formato de papel espelhado com o mesmo nome
                // simples da aba Página.
                let label = if matches!(
                    option.name.to_ascii_lowercase().as_str(),
                    "pagesize" | "media"
                ) {
                    crate::paper_sizes::paper_label(&crate::paper_sizes::paper_from_media(value))
                } else {
                    crate::printer_options::option_value_label(&option, value)
                };
                combo.append(Some(value), &label);
            }
            let chosen = remembered
                .get(&option.name)
                .filter(|value| option.values.contains(value))
                .unwrap_or(&option.default);
            combo.set_active_id(Some(chosen));
            // Um valor só não é escolha; espelhada do diálogo
            // também não: as duas aparecem desabilitadas, como
            // no qpdfview, sem esconder o que a fila oferece.
            combo.set_sensitive(!option.controlled_in_dialog && option.values.len() > 1);
            if crate::printer_options::controlled_in_dialog(&option.name) {
                // Tudo sobre a folha mora na aba Página: a
                // duplicada anunciada só espelha o valor dela.
                let hint = tr("Set on the Page tab.");
                combo.set_tooltip_text(Some(&hint));
                label.set_tooltip_text(Some(&hint));
            }
            controls.grid.attach(combo.widget(), 1, row, 1, 1);
            let this = self.clone();
            combo.connect_changed(move |_| this.user_changed());
            controls.combos.borrow_mut().push((option, combo));
        }
        self.state.flags.applying.set(false);
        self.sync_printer_option_mirrors();
    }

    /// Consulta o que a impressora anuncia (frente e verso e
    /// opções avançadas), fora da thread da interface, com
    /// cache por impressora. Enquanto não volta, o estado é
    /// "não confirmado" (automático oferecido com aviso; o
    /// manual sempre funciona) e a lista anunciada fica vazia
    /// — opção da impressora anterior nunca vaza para a nova,
    /// e nada pula de lugar.
    pub(crate) fn update_duplex(self: &Rc<Self>, printer: Option<String>) {
        let Some(printer) = printer else {
            *self.state.duplex.supported.borrow_mut() = None;
            self.rebuild_duplex_items(None);
            self.rebuild_paper_items(None, None);
            self.rebuild_printer_options(None, None);
            self.state.preview.dirty.set(true);
            self.refresh_summary();
            return;
        };
        if let Some(announcement) = self.state.duplex.cache.borrow().get(&printer).cloned() {
            *self.state.duplex.supported.borrow_mut() =
                announcement.as_ref().and_then(|a| a.duplex.clone());
            self.rebuild_duplex_items(announcement.as_ref().and_then(|a| a.duplex.as_ref()));
            self.rebuild_paper_items(Some(&printer), announcement.as_ref());
            self.rebuild_printer_options(Some(&printer), announcement.as_ref());
            self.state.preview.dirty.set(true);
            self.refresh_summary();
            return;
        }
        // Anúncio guardado da abertura anterior (mesma validade
        // da lista de impressoras): reabrir já nasce com a
        // lista anunciada, sem esperar a sonda.
        if let Some(announcement) = cached_printer_announcement(&printer) {
            self.state
                .duplex
                .cache
                .borrow_mut()
                .insert(printer.clone(), announcement.clone());
            *self.state.duplex.supported.borrow_mut() =
                announcement.as_ref().and_then(|a| a.duplex.clone());
            self.rebuild_duplex_items(announcement.as_ref().and_then(|a| a.duplex.as_ref()));
            self.rebuild_paper_items(Some(&printer), announcement.as_ref());
            self.rebuild_printer_options(Some(&printer), announcement.as_ref());
            self.state.preview.dirty.set(true);
            self.refresh_summary();
            return;
        }
        // Sem anúncio fresco: o último conhecido (vencido)
        // segura a tela como nasceu enquanto a sonda confere
        // em segundo plano — voltar ao catálogo genérico e
        // trocar de novo era a mexida. Sem conhecido nenhum,
        // catálogo e automático com aviso, como antes.
        let interim = last_known_printer_announcement(&printer);
        *self.state.duplex.supported.borrow_mut() = interim.as_ref().and_then(|a| a.duplex.clone());
        self.rebuild_duplex_items(interim.as_ref().and_then(|a| a.duplex.as_ref()));
        self.rebuild_paper_items(Some(&printer), interim.as_ref());
        self.rebuild_printer_options(Some(&printer), interim.as_ref());
        self.state.preview.dirty.set(true);
        self.refresh_summary();
        if !self
            .state
            .duplex
            .pending
            .borrow_mut()
            .insert(printer.clone())
        {
            return;
        }
        let backend = self.backend.clone();
        let tx = self.state.duplex.tx.clone();
        let printer_for_thread = printer.clone();
        let wake = self.state.wake.wake.clone();
        let spawned = thread::Builder::new()
            .name("bigpdfview-printer-duplex".into())
            .spawn(move || {
                let announcement = printer_announcement(&backend, &printer_for_thread);
                let _ = tx.send((printer_for_thread, announcement));
                wake();
            });
        if spawned.is_err() {
            self.state.duplex.pending.borrow_mut().remove(&printer);
        }
    }
}
