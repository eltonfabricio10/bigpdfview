//! Escolha de impressão feita no diálogo: lógica pura, sem GTK.
//!
//! O diálogo (`print_dialog`) lê os controles para um
//! [`DialogChoice`]; aqui essa escolha é validada antes de fechar
//! (intervalo inválido, opção incompatível com salvar como PDF,
//! frente e verso automático que a impressora não anuncia…),
//! resumida para a prévia e convertida para a memória por impressora
//! (`session::RememberedPrintOptions`). Nada é ajustado em silêncio:
//! o que não dá para fazer como escolhido vira mensagem clara em
//! português e o diálogo continua aberto para corrigir.

use crate::i18n::{tr, trf};
use crate::printing::{
    manual_duplex_plan, print_summary, validate_print_options, Duplex, ManualDuplexPlan, PageSet,
    PrintColor, PrintOptions, PrintOrientation, PrintScale, PrintSummary, SheetOrder,
};
use crate::session::RememberedPrintOptions;

/// Como o frente e verso será feito, do ponto de vista de quem usa.
///
/// O manual está sempre disponível, mesmo em impressora sem duplex
/// automático: quem vira a pilha é a pessoa, guiada pelo programa.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DuplexChoice {
    OneSided,
    /// A impressora vira sozinha, como um livro (borda longa).
    AutomaticLongEdge,
    /// A impressora vira sozinha, como um bloco (borda curta).
    AutomaticShortEdge,
    /// Você vira a pilha na mão, em duas passadas guiadas.
    Manual,
}

impl DuplexChoice {
    pub(crate) fn id(self) -> &'static str {
        match self {
            DuplexChoice::OneSided => "one-sided",
            DuplexChoice::AutomaticLongEdge => "long-edge",
            DuplexChoice::AutomaticShortEdge => "short-edge",
            DuplexChoice::Manual => "manual",
        }
    }

    pub(crate) fn from_id(id: &str) -> Self {
        match id {
            "long-edge" => DuplexChoice::AutomaticLongEdge,
            "short-edge" => DuplexChoice::AutomaticShortEdge,
            "manual" => DuplexChoice::Manual,
            _ => DuplexChoice::OneSided,
        }
    }

    /// Rótulo para leigo: diz quem vira a folha, não o nome técnico.
    pub(crate) fn label(self) -> String {
        match self {
            DuplexChoice::OneSided => tr("One side only"),
            DuplexChoice::AutomaticLongEdge => tr("Two-sided (like a book)"),
            DuplexChoice::AutomaticShortEdge => tr("Two-sided (like a pad)"),
            DuplexChoice::Manual => tr("Manual two-sided (flip the stack)"),
        }
    }

    pub(crate) fn is_manual(self) -> bool {
        self == DuplexChoice::Manual
    }

    pub(crate) fn is_automatic(self) -> bool {
        matches!(
            self,
            DuplexChoice::AutomaticLongEdge | DuplexChoice::AutomaticShortEdge
        )
    }

    /// Valor para `PrintOptions::duplex`. No manual, cada passada é
    /// enviada um lado só; quem manda é `manual_duplex_pass`.
    pub(crate) fn options_duplex(self) -> Duplex {
        match self {
            DuplexChoice::AutomaticLongEdge => Duplex::LongEdge,
            DuplexChoice::AutomaticShortEdge => Duplex::ShortEdge,
            DuplexChoice::OneSided | DuplexChoice::Manual => Duplex::OneSided,
        }
    }
}

/// A escolha completa do diálogo: opções do núcleo + modo de frente
/// e verso (o manual não cabe em `PrintOptions::duplex`).
#[derive(Clone, Debug)]
pub(crate) struct DialogChoice {
    pub(crate) options: PrintOptions,
    pub(crate) duplex: DuplexChoice,
}

impl DialogChoice {
    pub(crate) fn is_file(&self) -> bool {
        self.options.print_to_file.is_some()
    }
}

/// Opções com que o diálogo abre quando não há nada lembrado:
/// orientação automática e ajustar à área de impressão da
/// fila (padrão: a prévia revela a borda exata). Os
/// controles do diálogo nascem nesses valores; esta função é a
/// referência testável deles.
#[cfg(test)]
pub(crate) fn default_dialog_options() -> PrintOptions {
    PrintOptions {
        orientation: PrintOrientation::Auto,
        scale: PrintScale::FitToPrintableArea,
        ..PrintOptions::default()
    }
}

/// Página pré-selecionada ao abrir o diálogo pelo clique
/// direito: a página onde o clique foi (índice 0-based vira
/// número 1-based, preso ao documento). Sem página sob o
/// clique, nada é pré-selecionado e o diálogo abre normal.
pub(crate) fn clicked_page_selection(
    clicked_page_index: Option<i32>,
    page_count: u32,
) -> Option<u32> {
    clicked_page_index.map(|index| (index.clamp(0, page_count.max(1) as i32 - 1) + 1) as u32)
}

/// Seleção de páginas a partir do modo do diálogo, sem ajustar nada
/// em silêncio: intervalo invertido continua invertido aqui e é
/// recusado na validação, para a pessoa corrigir no diálogo.
pub(crate) fn page_selection(
    mode: &str,
    current_page: u32,
    custom_range: (u32, u32),
) -> (Option<(u32, u32)>, PageSet) {
    match mode {
        "current" => (Some((current_page, current_page)), PageSet::All),
        "range" => (Some(custom_range), PageSet::All),
        "even" => (None, PageSet::Even),
        "odd" => (None, PageSet::Odd),
        _ => (None, PageSet::All),
    }
}

/// Escolha validada: resumo de folhas e, no manual, o plano das
/// passadas. É o que a prévia mostra e o envio usa.
pub(crate) struct ValidatedChoice {
    pub(crate) summary: PrintSummary,
    pub(crate) manual_plan: Option<ManualDuplexPlan>,
}

/// Valida a escolha antes de enviar. `automatic_duplex_supported`
/// é o que a impressora anuncia: `Some(false)` recusa o automático
/// (a fila ignoraria a opção e sairia um lado só, em silêncio) e
/// sugere o manual; `None` (não deu para confirmar) deixa passar,
/// com o aviso visível no diálogo.
pub(crate) fn validate_choice(
    choice: &DialogChoice,
    page_count: u32,
    automatic_duplex_supported: Option<bool>,
) -> Result<ValidatedChoice, String> {
    let options = &choice.options;
    if let Some((from, to)) = options.page_range {
        if from > to {
            return Err(trf(
                "The first page ({from}) is after the last ({to}). Fix the pages to print.",
                &[("from", from.to_string()), ("to", to.to_string())],
            ));
        }
    }
    validate_print_options(options, page_count as i32)?;
    if choice.is_file() {
        if let Some(path) = &options.print_to_file {
            if path.as_os_str().is_empty() {
                return Err(tr("Choose where to save the PDF."));
            }
        }
        // Cópias e frente e verso não existem em arquivo: avisar e
        // não enviar, em vez de ignorar a escolha em silêncio.
        let copies_incompatible = options.copies > 1;
        let duplex_incompatible = choice.duplex != DuplexChoice::OneSided;
        if copies_incompatible && duplex_incompatible {
            return Err(trf("{copies} copies and two-sided does not apply to saving as PDF. Go back to one side only and 1 copy, or choose a printer.", &[("copies", options.copies.to_string())]));
        }
        if copies_incompatible {
            return Err(trf("{copies} copies does not apply to saving as PDF. Go back to one side only and 1 copy, or choose a printer.", &[("copies", options.copies.to_string())]));
        }
        if duplex_incompatible {
            return Err(tr("two-sided does not apply to saving as PDF. Go back to one side only and 1 copy, or choose a printer."));
        }
    }
    if choice.duplex.is_automatic() && automatic_duplex_supported == Some(false) {
        return Err(tr("This printer does not announce automatic two-sided printing: if you send it like this, it may come out one side only without warning. Use “Manual two-sided (you flip the stack)” or “One side only”."));
    }
    // Resumo e plano recusam seleção vazia/inválida com mensagem
    // clara (ex.: páginas pares num documento de 1 página).
    let summary = print_summary(options, page_count, choice.duplex.is_manual())?;
    let manual_plan = if choice.duplex.is_manual() {
        Some(manual_duplex_plan(options, page_count)?)
    } else {
        None
    };
    Ok(ValidatedChoice {
        summary,
        manual_plan,
    })
}

/// Aviso das cópias no frente e verso manual: a pilha da frente
/// junta todas as cópias, então virar e imprimir o verso exige
/// separar as cópias depois — em pilha grande, o seguro é uma
/// cópia por vez. `None` quando não há o que avisar.
pub(crate) fn manual_copies_warning(copies: u32, front_sheets_one_copy: u32) -> Option<String> {
    if copies <= 1 {
        return None;
    }
    let total_front = copies * front_sheets_one_copy.max(1);
    Some(trf("{copies} copies in manual two-sided: the front stack will have {total_front} sheets with the copies together; afterwards, separate them and check the order. A large stack is safer 1 copy at a time.", &[("copies", copies.to_string()), ("total_front", total_front.to_string())]))
}

/// Avisos honestos sobre a escolha, para mostrar no diálogo antes
/// de enviar (nada disso bloqueia; bloquear é da validação).
pub(crate) fn choice_warnings(choice: &DialogChoice, validated: &ValidatedChoice) -> Vec<String> {
    let mut warnings = Vec::new();
    if let Some(plan) = &validated.manual_plan {
        let front_sheets = plan
            .passes
            .first()
            .map(|pass| pass.sheet_count())
            .unwrap_or(0);
        if let Some(warning) = manual_copies_warning(plan.copies, front_sheets) {
            warnings.push(warning);
        }
        if !plan.needs_flip() {
            warnings.push(tr("Single sheet: no back to flip."));
        }
    }
    if choice.options.booklet && choice.duplex == DuplexChoice::OneSided {
        warnings.push(tr("Booklet one side only comes out as separate sheets. To fold and read in order, use two-sided."));
    }
    if choice.options.booklet && choice.duplex == DuplexChoice::AutomaticLongEdge {
        warnings.push(tr("In booklet mode, automatic two-sided uses the short edge of the landscape sheet (vertical fold), or the back comes out upside down."));
    }
    if choice.options.pages_per_sheet > 1 && choice.options.scale == PrintScale::ActualSize {
        warnings.push(tr(
            "Actual size with pages per sheet cuts off content. Use “Fit to printable area”.",
        ));
    }
    if let Some(area) = choice.options.printable_area {
        if area != crate::printable_area::PrintableArea::FULL_SHEET {
            let mm = |points: f64| points * 25.4 / 72.0;
            warnings.push(trf(
                "Printable area informed by this printer: {left} mm left, {top} mm top, {right} mm right, {bottom} mm bottom. The dashed line in the preview is that border.",
                &[
                    ("left", format!("{:.1}", mm(area.left_points))),
                    ("top", format!("{:.1}", mm(area.top_points))),
                    ("right", format!("{:.1}", mm(area.right_points))),
                    ("bottom", format!("{:.1}", mm(area.bottom_points))),
                ],
            ));
        }
    }
    warnings
}

/// Lado da folha composta na prévia frente e verso: lados
/// alternam frente/verso. Um lado só, não há lado para dizer.
pub(crate) fn preview_sheet_side(two_sided: bool, side_index: u32) -> Option<String> {
    if !two_sided {
        return None;
    }
    Some(if side_index.is_multiple_of(2) {
        tr("front")
    } else {
        tr("back")
    })
}

/// Folha física mostrada na prévia: a prévia anda lado a lado
/// (102 lados no frente e verso de 102 páginas), mas folha de
/// papel são 51 — o rótulo diz a folha física e o lado dela,
/// nunca "folha 1 de 102". Ímpar: 103 lados, 52 folhas, a
/// última só com frente. Um lado só: lado é folha.
pub(crate) fn preview_physical_sheet(
    two_sided: bool,
    side_index: u32,
    composed_sides: u32,
) -> (u32, u32) {
    if two_sided {
        (side_index / 2 + 1, composed_sides.div_ceil(2).max(1))
    } else {
        (side_index + 1, composed_sides.max(1))
    }
}

/// Converte a escolha para a memória por impressora. Intervalo,
/// página atual, cópias e caminho de arquivo ficam de fora de
/// propósito (ver `RememberedPrintOptions`).
pub(crate) fn remembered_from_choice(choice: &DialogChoice) -> RememberedPrintOptions {
    let options = &choice.options;
    let (scale, scale_percent) = match options.scale {
        PrintScale::FitToPrintableArea => ("fit-printable", 100),
        // "fit" antigo era o padrão de ajustar; o padrão novo
        // é a área de impressão, então o explícito de hoje
        // grava com nome próprio para não virar padrão amanhã.
        PrintScale::FitToPage => ("fit-page", 100),
        PrintScale::ActualSize => ("actual", 100),
        PrintScale::Percent(percent) => ("percent", percent),
    };
    RememberedPrintOptions {
        paper: options.paper.media.to_string(),
        orientation: match options.orientation {
            PrintOrientation::Auto => "auto",
            PrintOrientation::Portrait => "portrait",
            PrintOrientation::Landscape => "landscape",
        }
        .to_string(),
        scale: scale.to_string(),
        scale_percent,
        color: match options.color {
            PrintColor::Color => "color",
            PrintColor::Grayscale => "gray",
        }
        .to_string(),
        duplex: choice.duplex.id().to_string(),
        pages_per_sheet: options.pages_per_sheet,
        booklet: options.booklet,
        margin_mm: options.margin_mm,
        printer_options: options.printer_options.clone(),
        sheet_order: match options.sheet_order {
            SheetOrder::RowsFirst => "rows",
            SheetOrder::ColumnsFirst => "columns",
        }
        .to_string(),
    }
    .normalized()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn choice() -> DialogChoice {
        DialogChoice {
            options: PrintOptions {
                // Área já resolvida da fila, como o diálogo
                // entrega para validar.
                printable_area: Some(crate::printable_area::PrintableArea {
                    left_points: 10.0,
                    top_points: 10.0,
                    right_points: 10.0,
                    bottom_points: 10.0,
                }),
                ..default_dialog_options()
            },
            duplex: DuplexChoice::OneSided,
        }
    }

    #[test]
    fn duplex_choice_ids_roundtrip_and_manual_is_always_available() {
        for duplex in [
            DuplexChoice::OneSided,
            DuplexChoice::AutomaticLongEdge,
            DuplexChoice::AutomaticShortEdge,
            DuplexChoice::Manual,
        ] {
            assert_eq!(DuplexChoice::from_id(duplex.id()), duplex);
            assert!(!duplex.label().is_empty());
        }
        assert!(DuplexChoice::Manual.is_manual());
        assert_eq!(DuplexChoice::Manual.options_duplex(), Duplex::OneSided);
        assert_eq!(DuplexChoice::from_id("unknown"), DuplexChoice::OneSided);
    }

    #[test]
    fn defaults_are_automatic_orientation_and_fit_scale() {
        let options = default_dialog_options();
        assert_eq!(options.orientation, PrintOrientation::Auto);
        assert_eq!(options.scale, PrintScale::FitToPrintableArea);
    }

    #[test]
    fn inverted_range_is_refused_with_a_clear_message() {
        let mut choice = choice();
        choice.options.page_range = Some((5, 2));
        let error = validate_choice(&choice, 10, None)
            .err()
            .expect("inverted range must be refused");
        assert!(error.contains("first page (5)"), "{error}");
        assert!(error.contains("last (2)"), "{error}");
    }

    #[test]
    fn even_pages_of_a_one_page_document_is_refused() {
        let mut choice = choice();
        choice.options.page_set = PageSet::Even;
        assert!(validate_choice(&choice, 1, None).is_err());
    }

    #[test]
    fn file_destination_refuses_copies_and_duplex_instead_of_ignoring() {
        let mut manual = choice();
        manual.options.print_to_file = Some(PathBuf::from("/tmp/saida.pdf"));
        manual.duplex = DuplexChoice::Manual;
        let error = validate_choice(&manual, 4, None)
            .err()
            .expect("manual in a file must be refused");
        assert!(error.contains("two-sided"), "{error}");

        let mut copies = choice();
        copies.options.print_to_file = Some(PathBuf::from("/tmp/saida.pdf"));
        copies.options.copies = 3;
        let error = validate_choice(&copies, 4, None)
            .err()
            .expect("copies in a file must be refused");
        assert!(error.contains("3 copies"), "{error}");
    }

    #[test]
    fn automatic_duplex_refused_when_printer_does_not_announce_it() {
        let mut choice = choice();
        choice.duplex = DuplexChoice::AutomaticLongEdge;
        choice.options.duplex = Duplex::LongEdge;
        let error = validate_choice(&choice, 4, Some(false))
            .err()
            .expect("automatic without support must be refused");
        assert!(error.contains("Manual two-sided"), "{error}");
        // Sem confirmação (None) ou com suporte, passa; o manual
        // passa sempre, mesmo sem duplex automático.
        assert!(validate_choice(&choice, 4, None).is_ok());
        assert!(validate_choice(&choice, 4, Some(true)).is_ok());
        choice.duplex = DuplexChoice::Manual;
        choice.options.duplex = Duplex::OneSided;
        assert!(validate_choice(&choice, 4, Some(false)).is_ok());
    }

    #[test]
    fn one_page_manual_has_one_pass_and_no_flip() {
        let mut choice = choice();
        choice.duplex = DuplexChoice::Manual;
        choice.options.page_range = Some((1, 1));
        let validated = validate_choice(&choice, 5, Some(false)).expect("manual current page");
        let plan = validated.manual_plan.as_ref().expect("manual plan");
        assert!(!plan.needs_flip());
        assert_eq!(validated.summary.passes, 1);
        assert!(choice_warnings(&choice, &validated)
            .iter()
            .any(|warning| warning.contains("Single sheet")));
    }

    #[test]
    fn summary_describes_passes_with_correct_plural() {
        let mut choice = choice();
        choice.duplex = DuplexChoice::Manual;
        choice.options.page_range = Some((2, 4));
        let validated = validate_choice(&choice, 5, None).expect("manual range");
        let text = validated.summary.describe();
        assert!(text.contains("3 pages · 2 sheets"), "{text}");
        assert!(
            text.contains("manual two-sided: front 2 sheets, back 1 sheet (same sheets)"),
            "{text}"
        );
    }

    #[test]
    fn manual_with_copies_warns_before_sending() {
        assert_eq!(manual_copies_warning(1, 10), None);
        let warning = manual_copies_warning(3, 10).expect("copies warning");
        assert!(warning.contains("3 copies"), "{warning}");
        assert!(warning.contains("30 sheets"), "{warning}");
        assert!(warning.contains("1 copy at a time"), "{warning}");
    }

    #[test]
    fn remembered_options_keep_printer_choices_not_range_or_copies() {
        let mut choice = choice();
        choice.options.page_range = Some((2, 4));
        choice.options.copies = 7;
        choice.options.color = PrintColor::Grayscale;
        choice.options.pages_per_sheet = 2;
        choice.duplex = DuplexChoice::Manual;
        let remembered = remembered_from_choice(&choice);
        assert_eq!(remembered.duplex, "manual");
        assert_eq!(remembered.color, "gray");
        assert_eq!(remembered.pages_per_sheet, 2);
        assert_eq!(remembered.orientation, "auto");
        assert_eq!(remembered.scale, "fit-printable");
        // A estrutura lembrada não tem onde guardar intervalo nem
        // cópias: repetir a escolha não repete páginas nem cópias.
    }

    #[test]
    fn manual_summary_counts_physical_sheets_and_passes() {
        // 102 páginas frente e verso manual: 51 folhas de
        // papel, passada da frente e do verso nas mesmas 51.
        let mut choice = choice();
        choice.duplex = DuplexChoice::Manual;
        let validated = validate_choice(&choice, 102, None).expect("manual 102");
        let text = validated.summary.describe();
        assert!(text.contains("102 pages · 51 sheets"), "{text}");
        assert!(
            text.contains("manual two-sided: front 51 sheets, back 51 sheets (same sheets)"),
            "{text}"
        );
        // Ímpar: 103 páginas, 52 folhas, verso com 51 (a última
        // folha fica só com a frente).
        let validated = validate_choice(&choice, 103, None).expect("manual 103");
        let text = validated.summary.describe();
        assert!(text.contains("103 pages · 52 sheets"), "{text}");
        assert!(
            text.contains("manual two-sided: front 52 sheets, back 51 sheets (same sheets)"),
            "{text}"
        );
    }

    #[test]
    fn preview_counts_physical_sheet_not_side() {
        // 102 lados = 51 folhas: lado 0 é frente da folha 1,
        // lado 101 é verso da folha 51.
        assert_eq!(preview_physical_sheet(true, 0, 102), (1, 51));
        assert_eq!(preview_physical_sheet(true, 1, 102), (1, 51));
        assert_eq!(preview_physical_sheet(true, 101, 102), (51, 51));
        // Ímpar: 103 lados = 52 folhas, último lado é a frente
        // da folha 52.
        assert_eq!(preview_physical_sheet(true, 102, 103), (52, 52));
        assert_eq!(preview_sheet_side(true, 102).as_deref(), Some("front"));
        // Um lado só: lado é folha.
        assert_eq!(preview_physical_sheet(false, 4, 26), (5, 26));
    }

    #[test]
    fn preview_sheet_side_alternates_only_in_manual() {
        assert_eq!(preview_sheet_side(true, 0).as_deref(), Some("front"));
        assert_eq!(preview_sheet_side(true, 1).as_deref(), Some("back"));
        assert_eq!(preview_sheet_side(true, 2).as_deref(), Some("front"));
        assert_eq!(preview_sheet_side(false, 1), None);
    }

    #[test]
    fn clicked_page_is_the_preselected_page() {
        // Clique na página 5 (índice 4) pré-seleciona a 5,
        // mesmo com outra página sendo a atual na tela.
        assert_eq!(clicked_page_selection(Some(4), 10), Some(5));
        assert_eq!(clicked_page_selection(Some(0), 10), Some(1));
        // Preso ao documento, nunca fora dele.
        assert_eq!(clicked_page_selection(Some(99), 10), Some(10));
        assert_eq!(clicked_page_selection(Some(-3), 10), Some(1));
        // Clique fora de página: diálogo abre normal.
        assert_eq!(clicked_page_selection(None, 10), None);
    }

    #[test]
    fn page_selection_does_not_swap_an_inverted_range() {
        assert_eq!(
            page_selection("range", 3, (7, 4)),
            (Some((7, 4)), PageSet::All)
        );
        assert_eq!(
            page_selection("current", 3, (1, 9)),
            (Some((3, 3)), PageSet::All)
        );
        assert_eq!(page_selection("even", 3, (1, 9)), (None, PageSet::Even));
    }
}
