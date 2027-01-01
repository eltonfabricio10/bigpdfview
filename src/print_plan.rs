//! Lógica pura do plano de impressão: geometria da folha (incluindo
//! várias páginas por folha), resumo de folhas, plano do frente e
//! verso manual guiado e a decisão de caminho (envio direto ao CUPS
//! ou renderização local).
//!
//! Nada aqui executa comando, abre PDF ou desenha: são funções puras
//! sobre `PrintOptions` + número de páginas, para a pré-visualização,
//! a impressão e os testes compartilharem exatamente a mesma conta.
//! A interface (diálogo) usa estas funções para mostrar o resumo,
//! guiar a virada da pilha e avisar o custo do caminho escolhido
//! antes de enviar.

use crate::i18n::{ntr, tr, trf};
use crate::printing::{
    Duplex, PageSet, PrintColor, PrintOptions, PrintOrientation, PrintScale, SheetOrder,
};

/// Espaço entre páginas dentro de uma folha com várias páginas (pt).
pub(crate) const SHEET_GUTTER_POINTS: f64 = 6.0;

// ---------------------------------------------------------------------
// Seleção de páginas
// ---------------------------------------------------------------------

/// Páginas selecionadas, 1-based, na ordem do documento.
///
/// O intervalo é 1-based e inclusivo; `page_set` filtra pares/ímpares
/// pelo número da página que a pessoa vê (1-based). Intervalo fora do
/// documento é recusado com erro claro, nunca ajustado em silêncio.
pub fn selected_pages(
    page_count: u32,
    range: Option<(u32, u32)>,
    page_set: PageSet,
) -> Result<Vec<u32>, String> {
    let total = page_count;
    let (start, end) = match range {
        Some((start, end)) => (start.max(1), end),
        None => (1, total),
    };
    if start > end || start > total || end > total || end < 1 {
        return Err(trf(
            "Pages {start}–{end} do not fit a document with {total} pages.",
            &[
                ("start", start.to_string()),
                ("end", end.to_string()),
                ("total", total.to_string()),
            ],
        ));
    }
    let pages: Vec<u32> = (start..=end)
        .filter(|page| match page_set {
            PageSet::All => true,
            PageSet::Even => page % 2 == 0,
            PageSet::Odd => page % 2 == 1,
        })
        .collect();
    if pages.is_empty() {
        return Err(tr("The selected range contains no pages to print."));
    }
    Ok(pages)
}

/// Lados impostos do livreto, na ordem de impressão dos lados:
/// para cada folha física, frente e verso. Cada lado é
/// `[esquerda, direita]` com páginas 1-based da seleção; `None`
/// é branco de preenchimento (total arredondado para múltiplo
/// de 4, brancos nas posições finais).
///
/// Ordem de dobra (saddle-stitch) para N posições: folha i tem
/// frente `[N-2i, 2i+1]` e verso `[2i+2, N-2i-1]`. Ex.: 8
/// páginas → [8,1] [2,7] [6,3] [4,5]; dobrando a pilha ao meio,
/// lê-se 1,2,3… na ordem. Intervalo/filtro entram como seleção:
/// impõe-se o que foi escolhido, na ordem escolhida.
pub fn booklet_sides(selected: &[u32]) -> Vec<[Option<u32>; 2]> {
    if selected.is_empty() {
        return Vec::new();
    }
    let total = selected.len().div_ceil(4) * 4;
    let at = |position: usize| selected.get(position - 1).copied();
    let mut sides = Vec::with_capacity(total / 2);
    for sheet in 0..total / 4 {
        sides.push([at(total - 2 * sheet), at(2 * sheet + 1)]);
        sides.push([at(2 * sheet + 2), at(total - 2 * sheet - 1)]);
    }
    sides
}

/// Folhas compostas (lados) de um trabalho, na ordem de
/// impressão: N-up comum agrupa a seleção em sequência; livreto
/// impõe na ordem de dobra com brancos. `None` é célula branca.
/// É a única fonte da ordem para prévia, resumo, plano manual e
/// composição — ninguém reagrupa por conta própria.
pub fn composed_sheets(options: &PrintOptions, selected: &[u32]) -> Vec<Vec<Option<u32>>> {
    let options = options.normalized();
    if options.booklet {
        return booklet_sides(selected)
            .into_iter()
            .map(|side| side.to_vec())
            .collect();
    }
    selected
        .chunks(options.pages_per_sheet.max(1) as usize)
        .map(|chunk| chunk.iter().map(|page| Some(*page)).collect())
        .collect()
}

/// Total de folhas compostas, sem montar folha nenhuma.
pub fn composed_sheet_count(options: &PrintOptions, selected_len: usize) -> usize {
    let options = options.normalized();
    if selected_len == 0 {
        return 0;
    }
    if options.booklet {
        selected_len.div_ceil(4) * 2
    } else {
        selected_len.div_ceil(options.pages_per_sheet.max(1) as usize)
    }
}

/// Uma folha composta pelo índice, sem montar as outras: a
/// prévia de um documento grande não compõe centenas de folhas
/// para mostrar uma. Mesma ordem de `composed_sheets`.
pub fn composed_sheet(
    options: &PrintOptions,
    selected: &[u32],
    sheet_index: usize,
) -> Option<Vec<Option<u32>>> {
    let options = options.normalized();
    if sheet_index >= composed_sheet_count(&options, selected.len()) {
        return None;
    }
    if options.booklet {
        let total = selected.len().div_ceil(4) * 4;
        let at = |position: usize| selected.get(position - 1).copied();
        let sheet = sheet_index / 2;
        let side = if sheet_index.is_multiple_of(2) {
            [at(total - 2 * sheet), at(2 * sheet + 1)]
        } else {
            [at(2 * sheet + 2), at(total - 2 * sheet - 1)]
        };
        return Some(side.to_vec());
    }
    let per_sheet = options.pages_per_sheet.max(1) as usize;
    let start = sheet_index * per_sheet;
    Some(
        selected[start..(start + per_sheet).min(selected.len())]
            .iter()
            .map(|page| Some(*page))
            .collect(),
    )
}

/// Verdadeiro quando a seleção é o documento inteiro desde a página 1
/// (sem intervalo, ou intervalo cobrindo tudo, e sem filtro par/ímpar).
///
/// É a condição para a passada do frente e verso manual poder usar
/// `page-set=odd/even` do CUPS: fora dela, o pareamento frente/verso é
/// pela posição na seleção e a passada vai com lista explícita de
/// páginas, para nunca inverter frente e verso em silêncio (ex.:
/// intervalo começando em página par).
pub fn selection_is_whole_document(options: &PrintOptions, page_count: u32) -> bool {
    let options = options.normalized();
    options.page_set == PageSet::All
        && match options.page_range {
            None => true,
            Some((start, end)) => start <= 1 && end >= page_count,
        }
}

// ---------------------------------------------------------------------
// Geometria da folha e da grade (N-up)
// ---------------------------------------------------------------------

/// Colunas e linhas da grade de uma folha com `pages_per_sheet`
/// páginas, conforme a folha esteja deitada ou em pé.
///
/// 2 por folha em folha paisagem = lado a lado (2×1); em folha retrato
/// = empilhado (1×2). 6 por folha: paisagem 3×2, retrato 2×3. Os
/// quadrados (4, 9, 16) não mudam com a folha.
pub fn sheet_grid(pages_per_sheet: u32, sheet_is_landscape: bool) -> (u32, u32) {
    match (pages_per_sheet, sheet_is_landscape) {
        (2, true) => (2, 1),
        (2, false) => (1, 2),
        (4, _) => (2, 2),
        (6, true) => (3, 2),
        (6, false) => (2, 3),
        (9, _) => (3, 3),
        (16, _) => (4, 4),
        _ => (1, 1),
    }
}

/// Tamanho da folha em pontos, com papel, orientação e N-up aplicados.
///
/// `page_width`/`page_height` são as dimensões da página **já com a
/// rotação pedida aplicada** (90°/270° trocam largura e altura).
///
/// Semântica da folha girada no N-up: com 2 ou 6 páginas por folha, a
/// folha gira em relação à orientação escolhida — retrato escolhido
/// vira folha paisagem (páginas lado a lado, como o `number-up` do
/// CUPS faz) e paisagem escolhido vira folha retrato. Na orientação
/// automática, a folha gira conforme a página: página em pé pede
/// folha deitada para 2/6, página deitada pede folha em pé. É a
/// pré-visualização que mostra essa folha antes de imprimir; não é
/// uma troca silenciosa. Com 1, 4, 9 ou 16 por folha, a folha segue a
/// orientação escolhida (automática segue a página).
pub fn effective_sheet_size(
    options: &PrintOptions,
    page_width: f64,
    page_height: f64,
) -> (f64, f64) {
    let options = options.normalized();
    let (width, height) = (options.paper.width_points, options.paper.height_points);
    let page_is_landscape = page_width > page_height;
    // Livreto: folha sempre deitada no papel escolhido (dobra
    // vertical ao meio), independente da orientação do diálogo.
    let sheet_is_landscape = if options.booklet {
        true
    } else if matches!(options.pages_per_sheet, 2 | 6) {
        match options.orientation {
            PrintOrientation::Portrait => true,
            PrintOrientation::Landscape => false,
            PrintOrientation::Auto => !page_is_landscape,
        }
    } else {
        match options.orientation {
            PrintOrientation::Portrait => false,
            PrintOrientation::Landscape => true,
            PrintOrientation::Auto => page_is_landscape,
        }
    };
    if sheet_is_landscape {
        (height, width)
    } else {
        (width, height)
    }
}

/// Retângulo de uma célula da folha, em pontos a partir do canto
/// superior esquerdo da folha.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CellRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// Geometria completa de uma folha: tamanho, grade e o retângulo de
/// cada célula (na ordem das páginas, respeitando linhas/colunas).
///
/// A última folha usa a **mesma** grade das outras: se sobrar uma
/// página só, ela ocupa a primeira célula, nunca a folha inteira.
/// Todas as células ficam dentro da área imprimível (folha menos a
/// margem escolhida), com o respiro (`SHEET_GUTTER_POINTS`) entre
/// elas. Prévia e impressão usam esta mesma geometria.
#[derive(Clone, Debug, PartialEq)]
pub struct SheetGeometry {
    pub sheet_width: f64,
    pub sheet_height: f64,
    /// Área que a impressora realmente imprime nesta folha,
    /// quando a fila informou: a prévia corta nela e desenha
    /// a borda dela, revelando a margem branca exata.
    pub printable: Option<CellRect>,
    pub cols: u32,
    pub rows: u32,
    /// Uma célula por posição da grade (`cols * rows` células), na
    /// ordem em que as páginas são colocadas.
    pub cells: Vec<CellRect>,
}

pub fn sheet_geometry(options: &PrintOptions, page_width: f64, page_height: f64) -> SheetGeometry {
    let options = options.normalized();
    if options.preserve_page_sizes {
        // Extrair páginas: a folha é a própria página (já com a
        // rotação pedida aplicada em `page_width`/`page_height`),
        // uma página por folha, sem margem — tamanhos mistos saem
        // cada um no seu tamanho, sem corte nem branco. Papel e
        // orientação escolhidos não mandam aqui.
        return SheetGeometry {
            sheet_width: page_width,
            sheet_height: page_height,
            printable: None,
            cols: 1,
            rows: 1,
            cells: vec![CellRect {
                x: 0.0,
                y: 0.0,
                width: page_width,
                height: page_height,
            }],
        };
    }
    let (sheet_width, sheet_height) = effective_sheet_size(&options, page_width, page_height);
    let margin = options.margin_mm * 72.0 / 25.4;
    // Área real da fila nesta folha (margens giram com a folha
    // deitada). Ajustar à área de impressão põe as células
    // dentro dela, com a margem escolhida como respiro extra;
    // nas outras escalas a célula segue a folha e a prévia
    // corta na área, como a impressora cortaria.
    let printable_area = options.printable_area.map(|area| {
        let area = area.for_sheet(
            options.paper.width_points,
            options.paper.height_points,
            sheet_width,
            sheet_height,
        );
        CellRect {
            x: area.left_points,
            y: area.top_points,
            width: (sheet_width - area.left_points - area.right_points).max(1.0),
            height: (sheet_height - area.top_points - area.bottom_points).max(1.0),
        }
    });
    let base = match (options.scale, printable_area) {
        (PrintScale::FitToPrintableArea, Some(area)) => CellRect {
            x: area.x + margin,
            y: area.y + margin,
            width: (area.width - 2.0 * margin).max(1.0),
            height: (area.height - 2.0 * margin).max(1.0),
        },
        _ => CellRect {
            x: margin,
            y: margin,
            width: (sheet_width - 2.0 * margin).max(1.0),
            height: (sheet_height - 2.0 * margin).max(1.0),
        },
    };
    let printable = base;
    let (cols, rows) = sheet_grid(options.pages_per_sheet, sheet_width > sheet_height);
    let cells = if options.pages_per_sheet <= 1 {
        vec![printable]
    } else {
        let cell_width = printable.width / f64::from(cols);
        let cell_height = printable.height / f64::from(rows);
        (0..cols * rows)
            .map(|index| {
                let (col, row) = cell_position(index, cols, rows, options.sheet_order);
                CellRect {
                    x: printable.x + f64::from(col) * cell_width + SHEET_GUTTER_POINTS / 2.0,
                    y: printable.y + f64::from(row) * cell_height + SHEET_GUTTER_POINTS / 2.0,
                    width: (cell_width - SHEET_GUTTER_POINTS).max(1.0),
                    height: (cell_height - SHEET_GUTTER_POINTS).max(1.0),
                }
            })
            .collect()
    };
    SheetGeometry {
        sheet_width,
        sheet_height,
        printable: printable_area,
        cols,
        rows,
        cells,
    }
}

/// Coluna e linha da página de índice `index` dentro da grade,
/// respeitando a ordem escolhida (linhas ou colunas primeiro).
pub fn cell_position(index: u32, cols: u32, rows: u32, order: SheetOrder) -> (u32, u32) {
    match order {
        SheetOrder::RowsFirst => (index % cols, index / cols),
        SheetOrder::ColumnsFirst => (index / rows, index % rows),
    }
}

/// Escala de desenho de uma página dentro da sua célula.
///
/// Com várias páginas por folha, a página **nunca é cortada**: a
/// escala pedida é limitada ao ajuste na célula. "Tamanho real"
/// (100%) numa célula menor encolhe até caber; percentual menor que o
/// ajuste é respeitado (página menor na célula); "ajustar" preenche a
/// célula. Com 1 página por folha, a escala pedida vale como está
/// (100% de página maior que a folha corta — é o pedido, e a prévia
/// mostra).
pub fn cell_scale(scale: PrintScale, fit_scale: f64, pages_per_sheet: u32) -> f64 {
    let requested = match scale {
        PrintScale::FitToPrintableArea | PrintScale::FitToPage => fit_scale,
        PrintScale::ActualSize => 1.0,
        PrintScale::Percent(percent) => f64::from(percent.clamp(10, 400)) / 100.0,
    };
    if pages_per_sheet > 1 {
        requested.min(fit_scale)
    } else {
        requested
    }
}

// ---------------------------------------------------------------------
// Resumo de folhas
// ---------------------------------------------------------------------

/// Como o frente e verso será feito, para o resumo e para a interface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DuplexMode {
    /// Um lado só.
    OneSided,
    /// Frente e verso automático da impressora.
    Automatic(Duplex),
    /// Frente e verso manual guiado (duas passadas, virando a pilha).
    Manual,
}

/// Resumo puro do trabalho, para a prévia/interface mostrar antes de
/// gastar papel: páginas selecionadas, folhas físicas e passadas.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrintSummary {
    /// Páginas do documento que entram na seleção.
    pub selected_pages: u32,
    /// Folhas compostas por cópia (depois do N-up, antes do duplex).
    pub composed_sheets_per_copy: u32,
    pub copies: u32,
    pub collate: bool,
    pub duplex_mode: DuplexMode,
    /// Folhas físicas de papel no total (cópias incluídas).
    pub total_physical_sheets: u32,
    /// Folhas físicas em cada passada (1 passada, ou frente/verso no
    /// manual). A soma é o total de uma cópia; com cópias, cada
    /// passada imprime as suas folhas `copies` vezes.
    pub sheets_per_pass: Vec<u32>,
    /// Número de passadas pela impressora (1, ou 2 no manual com
    /// verso; documento de 1 folha composta não tem segunda passada).
    pub passes: u32,
    /// Modo livreto: folhas físicas são para dobrar ao meio.
    pub booklet: bool,
    /// Páginas em branco de preenchimento do livreto (0 fora dele).
    pub blank_pages: u32,
}

impl PrintSummary {
    /// Folhas físicas de papel de uma cópia. No manual, frente e
    /// verso dividem a mesma folha: vale a passada maior (a frente),
    /// não a soma das passadas.
    pub fn physical_sheets_one_copy(&self) -> u32 {
        match self.duplex_mode {
            DuplexMode::Manual => self.sheets_per_pass.first().copied().unwrap_or(0),
            _ => self.sheets_per_pass.iter().sum(),
        }
    }

    /// Resumo em linhas para a prévia: primeira linha é o
    /// essencial ("102 páginas · 26 folhas"), as seguintes são
    /// detalhes um por linha, cada um com seu ícone. Antes era
    /// uma frase só separada por "·" quebrando no meio das
    /// ideias — difícil de escanear (relato registrado).
    /// Frente e verso manual diz "as mesmas folhas": são
    /// passadas sobre as mesmas folhas físicas, não o dobro
    /// de papel.
    pub fn describe_lines(&self) -> Vec<(&'static str, String)> {
        let pages = ntr(
            "{count} page",
            "{count} pages",
            u64::from(self.selected_pages),
            &[("count", self.selected_pages.to_string())],
        );
        let sheets_word = |count: u32| {
            ntr(
                "{count} sheet",
                "{count} sheets",
                u64::from(count),
                &[("count", count.to_string())],
            )
        };
        let mut lines = vec![(
            "bigpdfview-file-symbolic",
            format!("{pages} · {}", sheets_word(self.physical_sheets_one_copy())),
        )];
        if self.copies > 1 {
            lines.push((
                "bigpdfview-copy-symbolic",
                trf(
                    "{copies} copies · {total} sheets in all",
                    &[
                        ("copies", self.copies.to_string()),
                        ("total", self.total_physical_sheets.to_string()),
                    ],
                ),
            ));
        }
        if self.booklet {
            lines.push((
                "bigpdfview-columns-2-symbolic",
                tr("booklet: fold the sheets in half"),
            ));
            if self.blank_pages > 0 {
                lines.push((
                    "bigpdfview-frame-symbolic",
                    ntr(
                        "{count} blank page at the end",
                        "{count} blank pages at the end",
                        u64::from(self.blank_pages),
                        &[("count", self.blank_pages.to_string())],
                    ),
                ));
            }
        }
        if self.passes > 1 {
            lines.push((
                "bigpdfview-flip-horizontal-symbolic",
                trf(
                    "manual two-sided: front {front}, back {back} (same sheets)",
                    &[
                        (
                            "front",
                            sheets_word(self.sheets_per_pass.first().copied().unwrap_or(0)),
                        ),
                        (
                            "back",
                            sheets_word(self.sheets_per_pass.get(1).copied().unwrap_or(0)),
                        ),
                    ],
                ),
            ));
        }
        lines
    }

    /// O mesmo resumo numa frase só, para onde linha não cabe
    /// (cabeçalho do progresso).
    pub fn describe(&self) -> String {
        self.describe_lines()
            .into_iter()
            .map(|(_, text)| text)
            .collect::<Vec<_>>()
            .join(" · ")
    }
}

/// Resumo do trabalho a partir das opções e do número de páginas.
///
/// `manual_duplex` diz se o frente e verso será manual guiado (a
/// interface oferece; o núcleo executa passada a passada). Sem ele,
/// `options.duplex` manda: um lado ou duplex automático.
pub fn print_summary(
    options: &PrintOptions,
    page_count: u32,
    manual_duplex: bool,
) -> Result<PrintSummary, String> {
    // A seleção é conferida no intervalo como a pessoa digitou,
    // antes de normalizar: normalizar primeiro transformaria um
    // intervalo invertido (4–2) em 4–4 e o resumo mostraria uma
    // folha que não existe na escolha, com a prévia enganosa.
    let selected = selected_pages(page_count, options.page_range, options.page_set)?;
    let options = options.normalized();
    let selected_pages = selected.len() as u32;
    let composed = composed_sheets(&options, &selected).len() as u32;
    let blank_pages = if options.booklet {
        composed * 2 - selected_pages
    } else {
        0
    };
    let (duplex_mode, sheets_per_pass) = if manual_duplex {
        let front = composed.div_ceil(2);
        let back = composed / 2;
        let passes = if back == 0 {
            vec![front]
        } else {
            vec![front, back]
        };
        (DuplexMode::Manual, passes)
    } else if options.duplex == Duplex::OneSided {
        (DuplexMode::OneSided, vec![composed])
    } else {
        (
            DuplexMode::Automatic(options.duplex),
            vec![composed.div_ceil(2)],
        )
    };
    let sheets_one_copy = if manual_duplex {
        sheets_per_pass.first().copied().unwrap_or(0)
    } else {
        sheets_per_pass.iter().sum()
    };
    Ok(PrintSummary {
        selected_pages,
        composed_sheets_per_copy: composed,
        copies: options.copies,
        collate: options.collate,
        duplex_mode,
        total_physical_sheets: sheets_one_copy * options.copies,
        passes: sheets_per_pass.len() as u32,
        sheets_per_pass,
        booklet: options.booklet,
        blank_pages,
    })
}

// ---------------------------------------------------------------------
// Plano do frente e verso manual guiado
// ---------------------------------------------------------------------

/// Qual passada do frente e verso manual.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManualPassKind {
    /// Primeira passada: frentes (posições pares da seleção, 0-based).
    Front,
    /// Segunda passada, depois de virar a pilha: versos (posições
    /// ímpares da seleção), em ordem reversa para casar com a pilha
    /// virada.
    Back,
}

/// Como uma passada é enviada ao CUPS no caminho rápido.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PassSubmission {
    /// Documento inteiro desde a página 1, 1 página por folha:
    /// `page-set=odd` (frente) ou `page-set=even` (verso), sempre com
    /// `sides=one-sided`; o verso soma `outputorder=reverse`.
    PageSet {
        page_set: PageSet,
        reverse_output: bool,
    },
    /// Seleção parcial (intervalo, página atual, filtro par/ímpar ou
    /// N-up): lista explícita de páginas no `-P`, na ordem crescente
    /// da passada; o verso soma `outputorder=reverse`, que inverte a
    /// saída para casar com a pilha virada. A ordem física final da
    /// pilha só a impressora real confirma (cada modelo entrega a
    /// folha de um jeito); o plano garante o pareamento frente/verso
    /// pela posição na seleção.
    ExplicitPages {
        pages: Vec<u32>,
        reverse_output: bool,
    },
}

/// Uma passada do plano manual.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManualPassPlan {
    pub kind: ManualPassKind,
    /// Folhas compostas desta passada, em ordem de impressão; cada
    /// folha lista as páginas do documento (1-based) que a compõem.
    /// No verso, as folhas vêm em ordem reversa (a última folha
    /// composta imprime primeiro, para casar com a pilha virada).
    pub sheets: Vec<Vec<u32>>,
    /// Páginas do documento nesta passada, na ordem de impressão.
    pub pages_in_print_order: Vec<u32>,
    /// Como enviar no caminho rápido (sem N-up/cinza/margem). Com
    /// renderização local, as folhas acima são compostas aqui e o
    /// envio já sai na ordem certa, sem `outputorder`.
    pub submission: PassSubmission,
    /// Instrução curta em português para a interface guiar a pessoa.
    pub instruction: String,
}

impl ManualPassPlan {
    pub fn sheet_count(&self) -> u32 {
        self.sheets.len() as u32
    }
}

/// Plano completo do frente e verso manual guiado.
///
/// O pareamento é pela **posição na seleção**, não pela paridade
/// absoluta da página: intervalo começando em página par tem a
/// primeira página do intervalo na frente, sem inverter frente e
/// verso em silêncio. Página atual é um intervalo de uma página só
/// (`page_range = Some((p, p))`) e gera uma passada só, sem virada.
/// Cópias e intercalar vão no envio de cada passada (`-n` e
/// `Collate`); o total de folhas já conta as cópias. Com várias
/// cópias, a pilha a virar contém todas as cópias da frente — a
/// ordem física final só a impressora real confirma; para pilha
/// grande, imprimir uma cópia por vez é o caminho seguro (a
/// interface pode avisar usando `copies` daqui).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManualDuplexPlan {
    /// Páginas selecionadas (1-based, ordem do documento).
    pub selected_pages: Vec<u32>,
    /// Folhas compostas por cópia (depois do N-up).
    pub composed_sheets_per_copy: u32,
    pub copies: u32,
    pub collate: bool,
    /// 1 passada (sem verso) ou 2 (frente e verso).
    pub passes: Vec<ManualPassPlan>,
    /// Folhas físicas de papel no total, cópias incluídas.
    pub total_physical_sheets: u32,
}

impl ManualDuplexPlan {
    /// Verdadeiro quando há segunda passada (precisa virar a pilha).
    pub fn needs_flip(&self) -> bool {
        self.passes.len() > 1
    }

    pub fn pass(&self, kind: ManualPassKind) -> Option<&ManualPassPlan> {
        self.passes.iter().find(|pass| pass.kind == kind)
    }
}

/// Monta o plano do frente e verso manual a partir das opções.
///
/// Respeita intervalo, filtro par/ímpar, página atual (intervalo de
/// uma página), N-up (o pareamento é por folha composta), cópias e
/// intercalar. `options.duplex` é ignorado aqui: no manual, cada
/// passada é enviada um lado só (`sides=one-sided` explícito), mesmo
/// em fila com padrão frente e verso.
pub fn manual_duplex_plan(
    options: &PrintOptions,
    page_count: u32,
) -> Result<ManualDuplexPlan, String> {
    let options = options.normalized();
    let selected = selected_pages(page_count, options.page_range, options.page_set)?;
    // Folhas compostas da fonte única (N-up ou imposição do
    // livreto); branco do livreto vira 0 (página 1-based nunca é
    // 0), para a folha manter as duas células na composição.
    let composed: Vec<Vec<u32>> = composed_sheets(&options, &selected)
        .into_iter()
        .map(|sheet| sheet.into_iter().map(|page| page.unwrap_or(0)).collect())
        .collect();
    let front_sheets: Vec<Vec<u32>> = composed.iter().step_by(2).cloned().collect();
    let mut back_sheets: Vec<Vec<u32>> = composed.iter().skip(1).step_by(2).cloned().collect();
    // Verso em ordem reversa: a pilha virada apresenta a última
    // frente primeiro, então o verso dela imprime primeiro.
    back_sheets.reverse();

    let has_back = !back_sheets.is_empty();
    let whole_document =
        selection_is_whole_document(&options, page_count) && options.pages_per_sheet == 1;
    let make_pass = |kind: ManualPassKind, sheets: Vec<Vec<u32>>| {
        let pages_in_print_order: Vec<u32> = sheets
            .iter()
            .flatten()
            .copied()
            .filter(|page| *page > 0)
            .collect();
        let submission = if whole_document {
            PassSubmission::PageSet {
                page_set: match kind {
                    ManualPassKind::Front => PageSet::Odd,
                    ManualPassKind::Back => PageSet::Even,
                },
                reverse_output: kind == ManualPassKind::Back,
            }
        } else {
            // Lista crescente + outputorder=reverse no verso: quem
            // inverte a saída é o CUPS, uma vez só.
            let mut pages = pages_in_print_order.clone();
            pages.sort_unstable();
            PassSubmission::ExplicitPages {
                pages,
                reverse_output: kind == ManualPassKind::Back,
            }
        };
        let instruction = match kind {
            ManualPassKind::Front => {
                if !has_back {
                    tr("Print this side: it is a single sheet, with no back to flip.")
                } else {
                    tr("Print the front of every sheet. Then flip the whole stack (without shuffling it) and put it back in the tray to print the back.")
                }
            }
            ManualPassKind::Back => tr("With the stack flipped in the tray, print the back. Check the first sheet: the back must line up with its front."),
        };
        ManualPassPlan {
            kind,
            sheets,
            pages_in_print_order,
            submission,
            instruction,
        }
    };

    let mut passes = vec![make_pass(ManualPassKind::Front, front_sheets)];
    if has_back {
        passes.push(make_pass(ManualPassKind::Back, back_sheets));
    }
    // Frente e verso dividem a mesma folha física: o total de papel
    // é a passada da frente (a maior), vezes as cópias.
    let physical_one_copy = passes.first().map(|pass| pass.sheet_count()).unwrap_or(0);
    Ok(ManualDuplexPlan {
        composed_sheets_per_copy: composed.len() as u32,
        total_physical_sheets: physical_one_copy * options.copies,
        copies: options.copies,
        collate: options.collate,
        selected_pages: selected,
        passes,
    })
}

// ---------------------------------------------------------------------
// Caminho de impressão: direto ao CUPS ou renderização local
// ---------------------------------------------------------------------

/// Por onde o trabalho vai.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrintPathKind {
    /// PDF original direto ao CUPS (`lp` com as opções): o caminho
    /// rápido, sem renderizar página nenhuma.
    DirectToCups,
    /// Páginas compostas aqui (N-up, cinza ou margens) e o resultado
    /// enviado ao CUPS.
    RenderedThenCups,
    /// Salvar como PDF copiando o original (nada muda no conteúdo).
    PlainCopyToFile,
    /// Salvar como PDF gerando um arquivo novo com as opções.
    RenderedToFile,
}

/// Decisão de caminho, com o motivo em português para a interface
/// avisar o custo antes de enviar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrintPathDecision {
    pub kind: PrintPathKind,
    /// Motivo curto em português (ex.: "envio direto, sem renderizar"
    /// ou "renderização local por causa de: escala de cinza").
    pub reason: String,
    /// Detalhes do caminho, para quem quiser saber (a interface
    /// recolhe atrás de "Detalhes do envio"): rotação no envio
    /// direto, custo de compor aqui etc.
    pub notes: Vec<String>,
    /// Avisos que exigem decisão antes de enviar (ex.: o arquivo
    /// gerado perde a senha do original). A interface mostra
    /// sempre, nunca recolhidos.
    pub alerts: Vec<String>,
}

/// Motivos que exigem renderização local, em português.
///
/// O que tira o trabalho do caminho rápido: várias páginas por
/// folha, escala de cinza, margens, escala personalizada diferente
/// de 100% (o `scaling=N` do envio direto é opção dos filtros de
/// imagem e o filtro de PDF do CUPS não o aplica de forma
/// confiável: a prévia prometia 80% e o papel tendia a sair a
/// 100%, em silêncio), documento protegido por senha (o filtro do
/// CUPS não tem a senha: o arquivo cifrado falharia na fila depois
/// do "enviado") e preservar o tamanho de cada página (extrair).
/// Frente e verso (automático ou manual), ímpares/pares, intervalo,
/// cópias, intercalar, papel, orientação, ajustar/tamanho real/
/// percentual 100, rotação e cor colorida vão direto ao CUPS com o
/// PDF original. "Imprimir marcas" ligado também compõe aqui: as
/// marcas vivem no programa, não no PDF. Cinza e N-up nativos do
/// CUPS por capacidade da
/// fila são uma fase futura; hoje a composição local é o que garante
/// que a prévia é o que sai, em qualquer fila.
pub fn raster_reasons(options: &PrintOptions) -> Vec<String> {
    let options = options.normalized();
    let mut reasons = Vec::new();
    if options.booklet {
        reasons.push(tr("booklet"));
    } else if options.pages_per_sheet > 1 {
        reasons.push(tr("pages per sheet"));
    }
    if options.color == PrintColor::Grayscale {
        reasons.push(tr("grayscale"));
    }
    if options.margin_mm > 0.0 {
        reasons.push(tr("margins"));
    }
    if matches!(options.scale, PrintScale::Percent(percent) if percent != 100) {
        reasons.push(tr("custom scale"));
    }
    if options.scale == PrintScale::FitToPrintableArea && options.rotation != 0 {
        // Rodado no envio direto, quem gira é a fila e a área
        // exata da prévia não se garante: compõe aqui.
        reasons.push(tr("rotation"));
    }
    if options.document_encrypted {
        reasons.push(tr("document with password"));
    }
    if options.preserve_page_sizes {
        reasons.push(tr("size of each page"));
    }
    if options.print_marks {
        reasons.push(tr("text marks"));
    }
    if options.print_notes {
        reasons.push(tr("notes"));
    }
    reasons
}

/// Verdadeiro quando as opções exigem renderização local.
pub fn needs_raster(options: &PrintOptions) -> bool {
    !raster_reasons(options).is_empty()
}

/// Caminho que o trabalho vai tomar, para a interface avisar antes.
///
/// Para salvar como PDF, a decisão entre cópia pura e arquivo novo
/// depende do tamanho real das páginas do documento (papel e
/// orientação escolhidos têm de bater com o documento); sem essa
/// informação, esta função assume arquivo novo quando alguma opção
/// altera o conteúdo e cópia pura só no caso trivial. Quem tem os
/// tamanhos usa `print_path_for_file`.
pub fn print_path(options: &PrintOptions) -> PrintPathDecision {
    print_path_for_file(options, None)
}

/// Como `print_path`, recebendo os tamanhos (largura, altura em pt)
/// de todas as páginas quando o destino é arquivo.
pub fn print_path_for_file(
    options: &PrintOptions,
    page_sizes: Option<&[(f64, f64)]>,
) -> PrintPathDecision {
    let options = options.normalized();
    let reasons = raster_reasons(&options);
    let mut notes = Vec::new();
    if options.rotation != 0 && reasons.is_empty() && options.print_to_file.is_none() {
        notes.push(tr("With rotation, the sheet turns along with the content; check the direction on the first sheet."));
    }
    if options.print_to_file.is_some() {
        if crate::printing::print_to_file_is_plain_copy(&options, page_sizes) {
            if options.document_encrypted {
                notes.push(tr("The copy keeps the original password."));
            }
            return PrintPathDecision {
                kind: PrintPathKind::PlainCopyToFile,
                reason: tr("Copies the original, without changing the content."),
                notes,
                alerts: Vec::new(),
            };
        }
        let mut alerts = Vec::new();
        if options.document_encrypted {
            alerts.push(tr("The generated file will NOT have the original password: whoever receives it opens it without a password."));
        }
        let mut file_reasons = reasons.clone();
        if file_reasons.is_empty() {
            file_reasons.push(tr("options different from the document"));
        }
        return PrintPathDecision {
            kind: PrintPathKind::RenderedToFile,
            reason: trf(
                "Generates a new PDF: {reasons}.",
                &[("reasons", file_reasons.join(", "))],
            ),
            notes,
            alerts,
        };
    }
    if options.document_encrypted {
        notes.push(tr("Document with password: prepared here already opened, so the password is not needed again. A large document may take a little longer."));
    }
    if matches!(options.scale, PrintScale::Percent(percent) if percent != 100) {
        notes.push(tr("The scale is applied here to come out at the exact percentage. A large document may take a little longer."));
    }
    if reasons.is_empty() {
        PrintPathDecision {
            kind: PrintPathKind::DirectToCups,
            reason: tr("Original sent to the printer as it is."),
            notes,
            alerts: Vec::new(),
        }
    } else {
        PrintPathDecision {
            kind: PrintPathKind::RenderedThenCups,
            reason: trf(
                "Prepared here before sending: {reasons}.",
                &[("reasons", reasons.join(", "))],
            ),
            notes,
            alerts: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::printing::{PAPER_A4, PAPER_A5};

    fn options() -> PrintOptions {
        PrintOptions::default()
    }

    #[test]
    fn single_sheet_matches_the_full_composition() {
        // A folha única da prévia é a mesma da composição inteira,
        // em N-up e em livreto, inclusive a última incompleta.
        let selected: Vec<u32> = (1..=13).collect();
        for opts in [
            PrintOptions {
                pages_per_sheet: 4,
                ..options()
            },
            PrintOptions {
                booklet: true,
                ..options()
            },
            options(),
        ] {
            let all = composed_sheets(&opts, &selected);
            assert_eq!(composed_sheet_count(&opts, selected.len()), all.len());
            for (index, sheet) in all.iter().enumerate() {
                assert_eq!(
                    composed_sheet(&opts, &selected, index).as_ref(),
                    Some(sheet)
                );
            }
            assert_eq!(composed_sheet(&opts, &selected, all.len()), None);
        }
        assert_eq!(composed_sheet_count(&options(), 0), 0);
    }

    #[test]
    fn grid_adapts_to_sheet_orientation() {
        assert_eq!(sheet_grid(2, true), (2, 1));
        assert_eq!(sheet_grid(2, false), (1, 2));
        assert_eq!(sheet_grid(6, true), (3, 2));
        assert_eq!(sheet_grid(6, false), (2, 3));
        assert_eq!(sheet_grid(4, true), (2, 2));
        assert_eq!(sheet_grid(4, false), (2, 2));
        assert_eq!(sheet_grid(1, false), (1, 1));
    }

    #[test]
    fn two_up_turns_the_sheet_for_side_by_side_pages() {
        // Página A4 em pé, orientação retrato escolhida, 2 por folha:
        // folha deitada, páginas lado a lado.
        let opts = PrintOptions {
            pages_per_sheet: 2,
            orientation: PrintOrientation::Portrait,
            ..options()
        };
        let geometry = sheet_geometry(&opts, 595.0, 842.0);
        assert_eq!(
            (geometry.sheet_width, geometry.sheet_height),
            (842.0, 595.0)
        );
        assert_eq!((geometry.cols, geometry.rows), (2, 1));
        // Paisagem escolhida com 2 por folha gira para o outro lado.
        let opts = PrintOptions {
            orientation: PrintOrientation::Landscape,
            ..opts.clone()
        };
        assert_eq!(effective_sheet_size(&opts, 842.0, 595.0), (595.0, 842.0));
        // Automática segue a página: página deitada pede folha em pé.
        let opts = PrintOptions {
            orientation: PrintOrientation::Auto,
            ..opts
        };
        assert_eq!(effective_sheet_size(&opts, 842.0, 595.0), (595.0, 842.0));
        assert_eq!(effective_sheet_size(&opts, 595.0, 842.0), (842.0, 595.0));
        // 4 por folha não gira: folha segue a orientação escolhida.
        let opts = PrintOptions {
            pages_per_sheet: 4,
            orientation: PrintOrientation::Portrait,
            ..options()
        };
        assert_eq!(effective_sheet_size(&opts, 595.0, 842.0), (595.0, 842.0));
    }

    #[test]
    fn cells_stay_inside_the_sheet_with_margin_and_gutter() {
        for per_sheet in [2, 4, 6, 9, 16] {
            let opts = PrintOptions {
                pages_per_sheet: per_sheet,
                margin_mm: 10.0,
                ..options()
            };
            let geometry = sheet_geometry(&opts, 595.0, 842.0);
            assert_eq!(geometry.cells.len(), per_sheet as usize);
            let margin = 10.0 * 72.0 / 25.4;
            for cell in &geometry.cells {
                assert!(cell.x >= margin, "cell outside the margin: {cell:?}");
                assert!(cell.y >= margin);
                assert!(cell.x + cell.width <= geometry.sheet_width - margin + 0.001);
                assert!(cell.y + cell.height <= geometry.sheet_height - margin + 0.001);
                assert!(cell.width > 0.0 && cell.height > 0.0);
            }
            // Células não se sobrepõem.
            for (i, a) in geometry.cells.iter().enumerate() {
                for b in geometry.cells.iter().skip(i + 1) {
                    let overlap = a.x < b.x + b.width
                        && b.x < a.x + a.width
                        && a.y < b.y + b.height
                        && b.y < a.y + a.height;
                    assert!(!overlap, "overlapping cells: {a:?} {b:?}");
                }
            }
        }
    }

    #[test]
    fn fit_to_printable_area_uses_the_printer_margins() {
        // Área anunciada pela fila: 10/20/30/40 pt. Ajustar à
        // área põe a célula dentro dela; margem escolhida é
        // respiro extra dentro da área, não da folha.
        let area = crate::printable_area::PrintableArea {
            left_points: 10.0,
            top_points: 20.0,
            right_points: 30.0,
            bottom_points: 40.0,
        };
        let opts = PrintOptions {
            scale: PrintScale::FitToPrintableArea,
            printable_area: Some(area),
            margin_mm: 25.4,
            ..options()
        };
        let geometry = sheet_geometry(&opts, 595.0, 842.0);
        let printable = geometry.printable.expect("printable rect");
        assert_eq!(
            (printable.x, printable.y, printable.width, printable.height),
            (10.0, 20.0, 555.0, 782.0)
        );
        let cell = geometry.cells[0];
        assert_eq!((cell.x, cell.y), (82.0, 92.0));
        assert_eq!((cell.width, cell.height), (411.0, 638.0));
        // Tamanho real: célula na folha toda, mas a área real
        // continua na geometria para a prévia cortar nela.
        let actual = PrintOptions {
            scale: PrintScale::ActualSize,
            printable_area: Some(area),
            ..options()
        };
        let geometry = sheet_geometry(&actual, 595.0, 842.0);
        assert_eq!(geometry.cells[0].x, 0.0);
        assert_eq!(geometry.printable.expect("area").x, 10.0);
        // Folha deitada gira as margens junto.
        let landscape = PrintOptions {
            orientation: PrintOrientation::Landscape,
            ..actual
        };
        let geometry = sheet_geometry(&landscape, 842.0, 595.0);
        let printable = geometry.printable.expect("turned area");
        assert_eq!((printable.x, printable.y), (40.0, 10.0));
        // Padrão direto à fila (ela ajusta à área dela);
        // rodado compõe aqui para a prévia ser exata.
        let fit = PrintOptions {
            scale: PrintScale::FitToPrintableArea,
            printable_area: Some(area),
            ..options()
        };
        assert_eq!(print_path(&fit).kind, PrintPathKind::DirectToCups);
        let rotated = PrintOptions {
            rotation: 90,
            ..fit
        };
        assert!(needs_raster(&rotated));
    }

    #[test]
    fn last_sheet_uses_the_same_grid_never_full_size() {
        // A geometria é a mesma para qualquer folha: a célula da
        // página que sobra sozinha tem o tamanho da célula, não o da
        // folha inteira.
        let opts = PrintOptions {
            pages_per_sheet: 2,
            scale: PrintScale::FitToPage,
            ..options()
        };
        let geometry = sheet_geometry(&opts, 595.0, 842.0);
        assert_eq!(geometry.cells.len(), 2);
        assert!(geometry.cells[0].width < geometry.sheet_width / 2.0);
        assert!(geometry.cells[0].height < geometry.sheet_height);
    }

    #[test]
    fn sheet_order_rows_and_columns_first() {
        // Grade 2x2, linhas primeiro: 0 1 / 2 3.
        assert_eq!(cell_position(1, 2, 2, SheetOrder::RowsFirst), (1, 0));
        assert_eq!(cell_position(2, 2, 2, SheetOrder::RowsFirst), (0, 1));
        // Colunas primeiro: 0 2 / 1 3.
        assert_eq!(cell_position(1, 2, 2, SheetOrder::ColumnsFirst), (0, 1));
        assert_eq!(cell_position(2, 2, 2, SheetOrder::ColumnsFirst), (1, 0));
    }

    #[test]
    fn n_up_never_cuts_the_page() {
        // Tamanho real numa célula menor encolhe até caber.
        assert_eq!(cell_scale(PrintScale::ActualSize, 0.5, 2), 0.5);
        // Percentual maior que o ajuste também é limitado.
        assert_eq!(cell_scale(PrintScale::Percent(200), 0.5, 4), 0.5);
        // Percentual menor é respeitado.
        assert_eq!(cell_scale(PrintScale::Percent(25), 0.5, 4), 0.25);
        // Ajustar preenche a célula.
        assert_eq!(cell_scale(PrintScale::FitToPage, 0.5, 2), 0.5);
        // 1 por folha: a escala pedida vale como está.
        assert_eq!(cell_scale(PrintScale::ActualSize, 0.5, 1), 1.0);
        assert_eq!(cell_scale(PrintScale::Percent(200), 0.5, 1), 2.0);
    }

    #[test]
    fn summary_counts_sheets_for_each_duplex_mode() {
        let opts = options();
        let summary = print_summary(&opts, 12, false).expect("summary");
        assert_eq!(summary.selected_pages, 12);
        assert_eq!(summary.total_physical_sheets, 12);
        assert_eq!(summary.passes, 1);

        let duplex = PrintOptions {
            duplex: Duplex::LongEdge,
            copies: 2,
            ..options()
        };
        let summary = print_summary(&duplex, 13, false).expect("summary");
        assert_eq!(summary.composed_sheets_per_copy, 13);
        assert_eq!(summary.sheets_per_pass, vec![7]);
        assert_eq!(summary.total_physical_sheets, 14);
        assert!(summary.describe().contains("13 pages · 7 sheets"));

        let manual = print_summary(&options(), 13, true).expect("summary");
        assert_eq!(manual.sheets_per_pass, vec![7, 6]);
        assert_eq!(manual.passes, 2);
        // Frente e verso na mesma folha: 7 folhas de papel.
        assert_eq!(manual.total_physical_sheets, 7);

        // N-up + manual: 10 páginas a 2 por folha = 5 folhas
        // compostas, 3 frentes e 2 versos.
        let n_up = PrintOptions {
            pages_per_sheet: 2,
            ..options()
        };
        let summary = print_summary(&n_up, 10, true).expect("summary");
        assert_eq!(summary.composed_sheets_per_copy, 5);
        assert_eq!(summary.sheets_per_pass, vec![3, 2]);
        assert_eq!(summary.total_physical_sheets, 3);

        // Uma página só: sem segunda passada.
        let summary = print_summary(&options(), 1, true).expect("summary");
        assert_eq!(summary.sheets_per_pass, vec![1]);
        assert_eq!(summary.passes, 1);
    }

    #[test]
    fn summary_refuses_inverted_range_instead_of_normalizing_it() {
        // Regressão: normalizar antes de conferir transformava 4–2
        // em 4–4 e a prévia mostrava uma folha inexistente, mesmo
        // com o envio bloqueado pela validação.
        let inverted = PrintOptions {
            page_range: Some((4, 2)),
            ..options()
        };
        let error = print_summary(&inverted, 5, true).expect_err("inverted range");
        assert!(error.contains("4–2"), "{error}");
    }

    #[test]
    fn manual_plan_whole_document_even_and_odd() {
        let plan = manual_duplex_plan(&options(), 6).expect("plan");
        assert!(plan.needs_flip());
        assert_eq!(plan.total_physical_sheets, 3);
        let front = plan.pass(ManualPassKind::Front).expect("front");
        assert_eq!(front.pages_in_print_order, vec![1, 3, 5]);
        assert_eq!(
            front.submission,
            PassSubmission::PageSet {
                page_set: PageSet::Odd,
                reverse_output: false
            }
        );
        let back = plan.pass(ManualPassKind::Back).expect("back");
        // Verso em ordem reversa para a pilha virada.
        assert_eq!(back.pages_in_print_order, vec![6, 4, 2]);
        assert_eq!(
            back.submission,
            PassSubmission::PageSet {
                page_set: PageSet::Even,
                reverse_output: true
            }
        );

        // Total ímpar: a última frente fica sem verso.
        let plan = manual_duplex_plan(&options(), 5).expect("plan");
        assert_eq!(
            plan.pass(ManualPassKind::Front)
                .expect("front")
                .pages_in_print_order,
            vec![1, 3, 5]
        );
        assert_eq!(
            plan.pass(ManualPassKind::Back)
                .expect("back")
                .pages_in_print_order,
            vec![4, 2]
        );
        assert_eq!(plan.total_physical_sheets, 3);
    }

    #[test]
    fn manual_plan_single_page_and_current_page_have_no_back() {
        let plan = manual_duplex_plan(&options(), 1).expect("plan");
        assert!(!plan.needs_flip());
        assert_eq!(plan.passes.len(), 1);
        assert_eq!(plan.total_physical_sheets, 1);

        // Página atual = intervalo de uma página só.
        let current = PrintOptions {
            page_range: Some((7, 7)),
            ..options()
        };
        let plan = manual_duplex_plan(&current, 20).expect("plan");
        assert_eq!(plan.selected_pages, vec![7]);
        assert_eq!(plan.passes.len(), 1);
        assert_eq!(
            plan.passes[0].submission,
            PassSubmission::ExplicitPages {
                pages: vec![7],
                reverse_output: false
            }
        );
    }

    #[test]
    fn manual_plan_range_starting_on_even_page_pairs_by_position() {
        // Intervalo 2–5: a página 2 é a primeira da seleção e vai na
        // frente — nada de inverter frente/verso pela paridade
        // absoluta.
        let range = PrintOptions {
            page_range: Some((2, 5)),
            ..options()
        };
        let plan = manual_duplex_plan(&range, 10).expect("plan");
        let front = plan.pass(ManualPassKind::Front).expect("front");
        assert_eq!(front.pages_in_print_order, vec![2, 4]);
        assert_eq!(
            front.submission,
            PassSubmission::ExplicitPages {
                pages: vec![2, 4],
                reverse_output: false
            }
        );
        let back = plan.pass(ManualPassKind::Back).expect("back");
        assert_eq!(back.pages_in_print_order, vec![5, 3]);
        assert_eq!(
            back.submission,
            PassSubmission::ExplicitPages {
                pages: vec![3, 5],
                reverse_output: true
            }
        );
    }

    #[test]
    fn manual_plan_respects_copies_collate_and_n_up() {
        let copies = PrintOptions {
            copies: 3,
            collate: false,
            ..options()
        };
        let plan = manual_duplex_plan(&copies, 4).expect("plan");
        assert_eq!(plan.copies, 3);
        assert!(!plan.collate);
        assert_eq!(plan.total_physical_sheets, 6);

        // N-up: pareamento por folha composta. 14 páginas a 4 por
        // folha = folhas [1-4] [5-8] [9-12] [13,14]; frente = folhas
        // 1 e 3, verso = folhas 4 e 2 (nessa ordem de impressão).
        let n_up = PrintOptions {
            pages_per_sheet: 4,
            ..options()
        };
        let plan = manual_duplex_plan(&n_up, 14).expect("plan");
        let front = plan.pass(ManualPassKind::Front).expect("front");
        assert_eq!(front.sheets, vec![vec![1, 2, 3, 4], vec![9, 10, 11, 12]]);
        let back = plan.pass(ManualPassKind::Back).expect("back");
        assert_eq!(back.sheets, vec![vec![13, 14], vec![5, 6, 7, 8]]);
        assert_eq!(plan.total_physical_sheets, 2);
    }

    #[test]
    fn booklet_imposition_order_for_4_8_and_5_pages() {
        let pages = |count: u32| (1..=count).collect::<Vec<u32>>();
        // 4 páginas, 1 folha física: frente [4,1], verso [2,3].
        assert_eq!(
            booklet_sides(&pages(4)),
            vec![[Some(4), Some(1)], [Some(2), Some(3)]]
        );
        // 8 páginas, 2 folhas: [8,1] [2,7] [6,3] [4,5] — dobrando
        // a pilha ao meio lê-se 1..8 na ordem.
        assert_eq!(
            booklet_sides(&pages(8)),
            vec![
                [Some(8), Some(1)],
                [Some(2), Some(7)],
                [Some(6), Some(3)],
                [Some(4), Some(5)],
            ]
        );
        // 5 páginas: arredonda para 8 com 3 brancos no fim.
        assert_eq!(
            booklet_sides(&pages(5)),
            vec![
                [None, Some(1)],
                [Some(2), None],
                [None, Some(3)],
                [Some(4), Some(5)],
            ]
        );
        // Intervalo impõe o intervalo escolhido, não o documento.
        assert_eq!(
            booklet_sides(&[10, 11, 12, 13]),
            vec![[Some(13), Some(10)], [Some(11), Some(12)]]
        );
        assert!(booklet_sides(&[]).is_empty());
    }

    #[test]
    fn booklet_manual_plan_fronts_then_backs_reversed() {
        // Fluxo dele: frente = lados ímpares impostos, vira a
        // pilha, verso = lados pares em ordem reversa.
        let booklet = PrintOptions {
            booklet: true,
            ..options()
        };
        let plan = manual_duplex_plan(&booklet, 8).expect("plan");
        assert_eq!(plan.composed_sheets_per_copy, 4);
        assert_eq!(plan.total_physical_sheets, 2);
        let front = plan.pass(ManualPassKind::Front).expect("front");
        assert_eq!(front.sheets, vec![vec![8, 1], vec![6, 3]]);
        let back = plan.pass(ManualPassKind::Back).expect("back");
        assert_eq!(back.sheets, vec![vec![4, 5], vec![2, 7]]);
        // 5 páginas: branco vira 0 na folha, fora da ordem de
        // páginas; resumo nomeia folhas e brancos.
        let plan = manual_duplex_plan(&booklet, 5).expect("plan");
        let front = plan.pass(ManualPassKind::Front).expect("front");
        assert_eq!(front.sheets, vec![vec![0, 1], vec![0, 3]]);
        assert_eq!(front.pages_in_print_order, vec![1, 3]);
        let summary = print_summary(&booklet, 5, true).expect("summary");
        assert_eq!(summary.composed_sheets_per_copy, 4);
        assert_eq!(summary.sheets_per_pass, vec![2, 2]);
        assert_eq!(summary.total_physical_sheets, 2);
        assert_eq!(summary.blank_pages, 3);
        assert!(
            summary.describe().contains("booklet"),
            "{}",
            summary.describe()
        );
        assert!(
            summary.describe().contains("3 blank pages"),
            "{}",
            summary.describe()
        );
        // Linhas do resumo: essencial primeiro, um detalhe por
        // linha (livreto, brancos, frente e verso manual).
        let lines: Vec<String> = summary
            .describe_lines()
            .into_iter()
            .map(|(_, text)| text)
            .collect();
        assert_eq!(lines.len(), 4, "{lines:?}");
        assert_eq!(lines[0], "5 pages · 2 sheets");
        assert!(lines[1].contains("booklet"), "{lines:?}");
        assert!(lines[2].contains("3 blank pages"), "{lines:?}");
        assert!(lines[3].contains("manual two-sided"), "{lines:?}");
        // Automático: 2 folhas físicas, lados na ordem imposta.
        let summary = print_summary(
            &PrintOptions {
                duplex: Duplex::ShortEdge,
                ..booklet.clone()
            },
            8,
            false,
        )
        .expect("summary");
        assert_eq!(summary.total_physical_sheets, 2);
        // Folha sempre deitada no papel escolhido, grade 2x1.
        let geometry = sheet_geometry(&booklet, 595.0, 842.0);
        assert_eq!(
            (geometry.sheet_width, geometry.sheet_height),
            (842.0, 595.0)
        );
        assert_eq!((geometry.cols, geometry.rows), (2, 1));
        // Imposição compõe local, nunca envio direto.
        assert!(needs_raster(&booklet));
        assert_eq!(print_path(&booklet).kind, PrintPathKind::RenderedThenCups);
        // Borda longa vira curta na normalização (dobra vertical).
        let long = PrintOptions {
            duplex: Duplex::LongEdge,
            ..booklet
        };
        assert_eq!(long.normalized().duplex, Duplex::ShortEdge);
        assert_eq!(long.normalized().pages_per_sheet, 2);
    }

    #[test]
    fn path_decision_fast_for_common_options_raster_only_when_required() {
        // Duplex, ímpares, intervalo, cópias, intercalar, papel,
        // orientação, percentual 100, rotação e cor: tudo direto
        // ao CUPS.
        let fast = PrintOptions {
            page_range: Some((2, 9)),
            page_set: PageSet::Odd,
            copies: 3,
            collate: false,
            duplex: Duplex::LongEdge,
            orientation: PrintOrientation::Landscape,
            scale: PrintScale::Percent(100),
            paper: PAPER_A5.clone(),
            rotation: 90,
            color: PrintColor::Color,
            ..options()
        };
        assert_eq!(print_path(&fast).kind, PrintPathKind::DirectToCups);
        assert!(!needs_raster(&fast));

        for (opts, reason) in [
            (
                PrintOptions {
                    pages_per_sheet: 2,
                    ..options()
                },
                "pages per sheet",
            ),
            (
                PrintOptions {
                    color: PrintColor::Grayscale,
                    ..options()
                },
                "grayscale",
            ),
            (
                PrintOptions {
                    margin_mm: 5.0,
                    ..options()
                },
                "margins",
            ),
            (
                PrintOptions {
                    scale: PrintScale::Percent(80),
                    ..options()
                },
                "custom scale",
            ),
            (
                PrintOptions {
                    document_encrypted: true,
                    ..options()
                },
                "document with password",
            ),
        ] {
            let decision = print_path(&opts);
            assert_eq!(decision.kind, PrintPathKind::RenderedThenCups);
            assert!(decision.reason.contains(reason), "{}", decision.reason);
            assert!(needs_raster(&opts));
        }
        let _ = PAPER_A4;
    }
    #[test]
    fn percent_and_encrypted_decisions_say_cost_and_unprotecting() {
        // Percentual != 100 compõe local com motivo visível;
        // percentual 100 continua direto.
        let percent = PrintOptions {
            scale: PrintScale::Percent(80),
            ..options()
        };
        let decision = print_path(&percent);
        assert_eq!(decision.kind, PrintPathKind::RenderedThenCups);
        assert!(
            decision.reason.contains("custom scale"),
            "{}",
            decision.reason
        );
        assert!(decision
            .notes
            .iter()
            .any(|note| note.contains("exact percentage")));
        assert_eq!(
            print_path(&PrintOptions {
                scale: PrintScale::Percent(100),
                ..options()
            })
            .kind,
            PrintPathKind::DirectToCups
        );

        // Cifrado imprimindo: composto já aberto, original nunca direto.
        let encrypted = PrintOptions {
            document_encrypted: true,
            ..options()
        };
        let decision = print_path(&encrypted);
        assert_eq!(decision.kind, PrintPathKind::RenderedThenCups);
        assert!(decision
            .notes
            .iter()
            .any(|note| note.contains("password is not needed again")));

        // Salvar gerando arquivo novo desprotege e avisa; cópia pura
        // preserva e diz que preserva (não diz que desprotegeu).
        let mut save_rendered = encrypted.clone();
        save_rendered.print_to_file = Some(std::path::PathBuf::from("/tmp/saida.pdf"));
        save_rendered.page_range = Some((1, 1));
        let decision = print_path_for_file(&save_rendered, Some(&[(595.0, 842.0)]));
        assert_eq!(decision.kind, PrintPathKind::RenderedToFile);
        assert!(decision
            .alerts
            .iter()
            .any(|alert| alert.contains("will NOT have the original password")));

        let mut save_copy = encrypted;
        save_copy.print_to_file = Some(std::path::PathBuf::from("/tmp/saida.pdf"));
        let decision = print_path_for_file(&save_copy, Some(&[(595.0, 842.0)]));
        assert_eq!(decision.kind, PrintPathKind::PlainCopyToFile);
        assert!(decision
            .notes
            .iter()
            .any(|note| note.contains("keeps the original password")));
        assert!(decision.alerts.is_empty());
    }

    #[test]
    fn preserve_page_sizes_geometry_is_the_page_itself() {
        // Extrair misto: folha = página (A3, depois A4 deitado),
        // papel/orientação escolhidos não mandam, célula cheia.
        let opts = PrintOptions {
            preserve_page_sizes: true,
            paper: PAPER_A5.clone(),
            orientation: PrintOrientation::Portrait,
            ..options()
        };
        for (width, height) in [(420.0, 595.0), (842.0, 1191.0), (842.0, 595.0)] {
            let geometry = sheet_geometry(&opts, width, height);
            assert_eq!(
                (geometry.sheet_width, geometry.sheet_height),
                (width, height)
            );
            assert_eq!(geometry.cells.len(), 1);
            assert_eq!(
                (
                    geometry.cells[0].x,
                    geometry.cells[0].y,
                    geometry.cells[0].width,
                    geometry.cells[0].height
                ),
                (0.0, 0.0, width, height)
            );
        }
        assert!(needs_raster(&opts));
    }
}
