//! Impressão: envio rápido do PDF original ao CUPS (`lp`) e rasterização
//! de fallback (páginas por folha, cinza, margens) com o Poppler.
//!
//! Caminho rápido: quando as opções permitem, o PDF original é enviado
//! direto ao CUPS sem renderizar nenhuma página — é assim que um documento
//! grande vai rápido para a impressora. Só renderizamos quando o modo exige
//! (páginas por folha, escala de cinza, margens, escala personalizada
//! diferente de 100% — que o filtro do CUPS não aplica de forma confiável —
//! ou documento protegido por senha, que o filtro não consegue abrir) ou
//! para imprimir em arquivo com alterações.
//!
//! A lógica pura mora em módulos pequenos: `print_plan` (geometria da
//! folha, resumo de folhas, plano do frente e verso manual, decisão de
//! caminho) e `print_args` (argv do `lp` sempre explícito, tabela de
//! rotação, leitura do id do trabalho, tradução de erros). Este módulo
//! executa: serviço com fila, envio, renderização, salvar como PDF e
//! cancelamento de verdade no CUPS. Nada é silencioso: opção escolhida
//! é opção enviada; o que não dá para fazer como escolhido vira erro
//! claro em português antes de enviar.

use crate::i18n::{tr, trf};
use cairo::{Context, Format, ImageSurface, PdfSurface};
use poppler::Document;
use std::borrow::Cow;
use std::collections::HashMap;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

/// Tempo limite para o comando `lp` terminar de enviar o trabalho.
pub const DEFAULT_LP_TIMEOUT: Duration = Duration::from_secs(120);
/// Tempo limite total de um trabalho de impressão (renderização incluída).
pub const DEFAULT_JOB_TIMEOUT: Duration = Duration::from_secs(600);
/// Tempo limite para `lpstat`/`lpoptions` (descoberta de impressoras).
///
/// Um `lpstat` local responde em milissegundos; 5 segundos cobre um
/// servidor CUPS lento ou de rede sem deixar a pessoa esperando sem
/// explicação. A descoberta roda em segundo plano (a janela nunca
/// congela esperando) e, passado esse tempo, o diálogo mostra um erro
/// claro em português — salvar como PDF continua disponível.
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(5);
/// Por quanto tempo a lista de impressoras descoberta vale.
///
/// Política do cache: uma descoberta com sucesso vale por 60 segundos
/// (reabrir o diálogo nesse intervalo é instantâneo, sem rodar o
/// `lpstat` de novo). Uma impressora ligada depois disso aparece na
/// abertura seguinte, ou na hora pelo botão "Procurar de novo".
/// Descoberta que falhou NÃO entra no cache: a próxima abertura (ou o
/// botão) tenta de novo, para um CUPS que voltou não ficar escondido.
const PRINTER_CACHE_TTL: Duration = Duration::from_secs(60);
/// Resolução usada ao rasterizar uma página para converter em cinza.
const GRAYSCALE_DPI: f64 = 300.0;
/// Lado máximo, em pixels, da imagem intermediária em cinza.
const GRAYSCALE_MAX_SIDE_PX: i32 = 4096;

// API pura reexportada para a interface usar num lugar só. Nem tudo
// é usado ainda pelo diálogo atual (a interface nova consome daqui).
#[cfg(test)]
pub use crate::print_args::lp_arguments;
#[allow(unused_imports)]
pub use crate::print_args::orientation_requested_value;
#[allow(unused_imports)] // is_same_file é usado pelos testes
pub(crate) use crate::print_file::{is_same_file, print_to_file};
#[allow(unused_imports)]
pub use crate::print_plan::{
    manual_duplex_plan, needs_raster, print_path, print_path_for_file, print_summary,
    raster_reasons, selected_pages, sheet_geometry, sheet_grid, CellRect, DuplexMode,
    ManualDuplexPlan, ManualPassKind, ManualPassPlan, PassSubmission, PrintPathDecision,
    PrintPathKind, PrintSummary, SheetGeometry,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrintOrientation {
    Portrait,
    Landscape,
    Auto,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageSet {
    All,
    Even,
    Odd,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrintScale {
    /// Ajusta a página à folha inteira (amplia ou reduz).
    /// É o padrão do diálogo.
    FitToPage,
    /// Tamanho real (100%).
    ActualSize,
    /// Porcentagem personalizada (10–400).
    Percent(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrintColor {
    Color,
    Grayscale,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Duplex {
    OneSided,
    LongEdge,
    ShortEdge,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SheetOrder {
    /// Linhas primeiro: esquerda → direita, de cima para baixo.
    RowsFirst,
    /// Colunas primeiro: de cima para baixo, da esquerda para a direita.
    ColumnsFirst,
}

/// Tamanho de papel, com o nome que o CUPS entende (`media`) e as
/// dimensões em pontos (1 pt = 1/72 pol).
#[derive(Clone, Debug, PartialEq)]
pub struct PaperSize {
    pub name: Cow<'static, str>,
    pub media: Cow<'static, str>,
    pub width_points: f64,
    pub height_points: f64,
}

pub const PAPER_A4: PaperSize = PaperSize {
    name: Cow::Borrowed("A4"),
    media: Cow::Borrowed("A4"),
    width_points: 595.0,
    height_points: 842.0,
};
#[allow(dead_code)] // usado nos testes e como referência
pub const PAPER_LETTER: PaperSize = PaperSize {
    name: Cow::Borrowed("Letter"),
    media: Cow::Borrowed("Letter"),
    width_points: 612.0,
    height_points: 792.0,
};
#[allow(dead_code)] // usado nos testes e como referência
pub const PAPER_LEGAL: PaperSize = PaperSize {
    name: Cow::Borrowed("Legal"),
    media: Cow::Borrowed("Legal"),
    width_points: 612.0,
    height_points: 1008.0,
};
#[allow(dead_code)] // usado nos testes e como referência
pub const PAPER_A5: PaperSize = PaperSize {
    name: Cow::Borrowed("A5"),
    media: Cow::Borrowed("A5"),
    width_points: 420.0,
    height_points: 595.0,
};
#[allow(dead_code)] // usado nos testes e como referência
pub const PAPER_A3: PaperSize = PaperSize {
    name: Cow::Borrowed("A3"),
    media: Cow::Borrowed("A3"),
    width_points: 842.0,
    height_points: 1191.0,
};

/// Lista quando não há impressora anunciando formatos
/// (salvar como PDF): catálogo conhecido inteiro. Com
/// impressora, a lista é a que a fila anuncia.
pub const PAPER_SIZES: &[PaperSize] = crate::paper_sizes::KNOWN_PAPERS;

pub fn paper_size_by_name(name: &str) -> PaperSize {
    // Nomes em português de versões antigas continuam
    // valendo como chave interna (nunca exibidos).
    let name = match name {
        "Carta" => "Letter",
        "Ofício" => "Legal",
        other => other,
    };
    crate::paper_sizes::paper_from_media(name)
}

/// Uma marca de texto para compor sobre a página impressa:
/// retângulo em pontos da página sem rotação (a geometria da
/// seleção/marca na tela) e a cor translúcida dela. Só existe
/// dentro de um trabalho de impressão com "Imprimir marcas"
/// ligado — nunca é gravada no PDF.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PrintMark {
    pub page_index: i32,
    pub rect: (f64, f64, f64, f64),
    pub rgba: (f32, f32, f32, f32),
}

/// Uma anotação do programa para compor sobre a página
/// impressa: ponto sem rotação e texto. Só dentro de um
/// trabalho com "Imprimir anotações" ligado — nunca no PDF.
#[derive(Clone, Debug, PartialEq)]
pub struct PrintNote {
    pub page_index: i32,
    pub x: f64,
    pub y: f64,
    pub text: String,
}

#[derive(Clone, Debug)]
pub struct PrintOptions {
    /// Intervalo personalizado, 1-based e inclusivo. `None` = todas.
    pub page_range: Option<(u32, u32)>,
    /// Todas as páginas, só as pares ou só as ímpares.
    pub page_set: PageSet,
    pub copies: u32,
    pub collate: bool,
    /// Impressora de destino. `None` = impressora padrão do CUPS.
    pub printer: Option<String>,
    /// `Some(caminho)` = salvar em arquivo PDF em vez de imprimir.
    pub print_to_file: Option<PathBuf>,
    pub orientation: PrintOrientation,
    pub scale: PrintScale,
    pub paper: PaperSize,
    /// Área imprimível anunciada pela fila escolhida para este
    /// papel, resolvida no diálogo só quando a pessoa pede
    /// para exibi-la. É referência visual da prévia (linha
    /// tracejada): não muda escala, geometria nem envio.
    /// `None` = não exibir, destino é arquivo ou a fila não
    /// informou; margem nunca é inventada.
    pub printable_area: Option<crate::printable_area::PrintableArea>,
    /// Margem uniforme em milímetros (0 = sem margem extra).
    pub margin_mm: f64,
    /// Páginas por folha: 1, 2, 4, 6, 9 ou 16.
    pub pages_per_sheet: u32,
    /// Modo livreto (saddle-stitch): folha deitada dobrada ao
    /// meio, 2 páginas por lado na ordem de dobra, total
    /// arredondado para múltiplo de 4 com brancos no fim.
    /// Normalizar fixa 2 por folha e ordem em linhas; a folha
    /// sai deitada no papel escolhido. Composição local sempre
    /// (a imposição não existe no envio direto).
    pub booklet: bool,
    pub sheet_order: SheetOrder,
    pub color: PrintColor,
    pub duplex: Duplex,
    /// Rotação pedida pelo usuário (0, 90, 180 ou 270 graus).
    pub rotation: i32,
    /// Passada do frente e verso manual guiado. `Some(Front)` /
    /// `Some(Back)` envia só aquela passada (um lado só, sempre),
    /// conforme o plano de `manual_duplex_plan`; a interface guia a
    /// virada da pilha entre as duas. `None` = impressão normal.
    /// Não se aplica a salvar como PDF (erro claro, sem fingir).
    pub manual_duplex_pass: Option<ManualPassKind>,
    /// Salvar como PDF por cima de um arquivo que já existe.
    /// `false` (padrão) recusa com `PrintErrorKind::DestinationExists`
    /// para a interface perguntar antes; nunca sobrescreve em
    /// silêncio. Só a interface marca `true`, depois da confirmação
    /// da pessoa.
    pub overwrite_existing: bool,
    /// Cada página sai na sua própria folha, no tamanho fiel dela
    /// (inclusive página deitada), ignorando papel/orientação
    /// escolhidos. Modo explícito só do "extrair páginas": documento
    /// com tamanhos mistos não pode sair cortado/em branco numa
    /// folha do tamanho da primeira página. Exige 1 página por
    /// folha e sem margem (a validação recusa o resto, sem ajustar
    /// em silêncio). Salvar como PDF com papel escolhido não usa
    /// isto: lá a prévia mostra a folha escolhida.
    pub preserve_page_sizes: bool,
    /// O documento está protegido por senha/criptografia (aberto
    /// com senha, ou com restrições que só documento cifrado tem).
    /// Não é escolha da pessoa: é informação da inspeção do serviço
    /// Poppler, que atravessa até a decisão de caminho e a
    /// execução. Documento cifrado nunca vai direto ao CUPS (o
    /// filtro não tem a senha e o trabalho falharia na fila depois
    /// de o programa dizer "enviado"): compõe local já aberto. A
    /// execução confere de novo na inspeção, então um `false`
    /// velho aqui nunca manda o arquivo cifrado direto.
    pub document_encrypted: bool,
    /// Respeitar a permissão de cópia do PDF ao gerar arquivo:
    /// só o "extrair páginas" marca isto. Com cópia proibida, a
    /// geração é recusada com aviso claro (decisão do dono:
    /// respeitar sempre). Imprimir e salvar como PDF pelo diálogo
    /// de impressão não marcam — imprimir é o uso permitido.
    pub respect_copy_permission: bool,
    /// Imprimir as marcas de texto do programa sobre as
    /// páginas, só neste trabalho (desligado por padrão, nunca
    /// lembrado). Ligado força a composição local — o PDF
    /// original direto ao CUPS não tem as marcas — e a prévia
    /// mostra o mesmo que sai. O PDF não é tocado.
    pub print_marks: bool,
    /// Opções avançadas anunciadas pela impressora e escolhidas
    /// na seção recolhida do diálogo (origem, tipo de papel,
    /// qualidade…), só as diferentes do padrão da fila. Viajam
    /// como `-o nome=valor` no envio; salvar como PDF ignora.
    pub printer_options: Vec<(String, String)>,
    /// Marcas do documento no momento de abrir o diálogo;
    /// vazias (ou `print_marks` desligado) saem na normalização.
    pub marks: Vec<PrintMark>,
    /// Imprimir as anotações do programa, só neste trabalho
    /// (desligado por padrão, nunca lembrado). Ligado força a
    /// composição local, igual às marcas.
    pub print_notes: bool,
    /// Anotações do documento ao abrir o diálogo; vazias (ou
    /// desligado) saem na normalização.
    pub notes: Vec<PrintNote>,
}

impl PrintOptions {
    pub fn normalized(&self) -> Self {
        let mut normalized = self.clone();
        normalized.page_range = normalized.page_range.map(|(start, end)| {
            let start = start.max(1);
            (start, end.max(start))
        });
        normalized.copies = normalized.copies.max(1);
        if normalized.print_to_file.is_some() {
            // Arquivo não tem impressora: a folha é a área toda.
            normalized.printable_area = None;
        }
        if let Some(area) = normalized.printable_area {
            let valid = [
                area.left_points,
                area.top_points,
                area.right_points,
                area.bottom_points,
            ]
            .iter()
            .all(|margin| margin.is_finite() && *margin >= 0.0)
                && area.left_points + area.right_points < normalized.paper.width_points
                && area.top_points + area.bottom_points < normalized.paper.height_points;
            if !valid {
                normalized.printable_area = None;
            }
        }
        normalized.margin_mm = normalized.margin_mm.clamp(0.0, 50.0);
        // Papel sem borda é folha até a beirada: margem
        // escolhida não entra na prévia nem no envio (o valor
        // continua lembrado para o formato normal).
        if crate::paper_sizes::is_borderless_paper(&normalized.paper) {
            normalized.margin_mm = 0.0;
        }
        normalized.pages_per_sheet = match normalized.pages_per_sheet {
            1 | 2 | 4 | 6 | 9 | 16 => normalized.pages_per_sheet,
            other => {
                if other < 2 {
                    1
                } else if other < 4 {
                    2
                } else if other < 6 {
                    4
                } else if other < 9 {
                    6
                } else if other < 16 {
                    9
                } else {
                    16
                }
            }
        };
        if let PrintScale::Percent(percent) = normalized.scale {
            normalized.scale = PrintScale::Percent(percent.clamp(10, 400));
        }
        normalized.rotation = normalized.rotation.rem_euclid(360);
        // Marcas só viajam com o interruptor ligado neste
        // trabalho; desligado ou sem marca válida, nada compõe
        // nem força renderização à toa.
        if normalized.print_marks {
            normalized.marks.retain(|mark| {
                mark.page_index >= 0
                    && mark.rect.2 > 0.0
                    && mark.rect.3 > 0.0
                    && mark.rect.0.is_finite()
                    && mark.rect.1.is_finite()
                    && mark.rect.2.is_finite()
                    && mark.rect.3.is_finite()
            });
            normalized.print_marks = !normalized.marks.is_empty();
        } else {
            normalized.marks.clear();
        }
        if normalized.print_notes {
            normalized.notes.retain(|note| {
                note.page_index >= 0
                    && note.x.is_finite()
                    && note.y.is_finite()
                    && !note.text.trim().is_empty()
            });
            normalized.print_notes = !normalized.notes.is_empty();
        } else {
            normalized.notes.clear();
        }
        normalized.printer_options =
            crate::printer_options::clean_choices(&normalized.printer_options);
        if normalized.booklet {
            normalized.pages_per_sheet = 2;
            normalized.sheet_order = SheetOrder::RowsFirst;
            // Folha deitada dobrada na vertical: o verso vira em
            // torno do eixo vertical (borda curta da folha
            // deitada), senão o verso sai de cabeça para baixo.
            // O diálogo avisa quando troca a borda longa por isto.
            if normalized.duplex == Duplex::LongEdge {
                normalized.duplex = Duplex::ShortEdge;
            }
        }
        normalized
    }
}

impl Default for PrintOptions {
    fn default() -> Self {
        Self {
            page_range: None,
            page_set: PageSet::All,
            copies: 1,
            collate: true,
            printer: None,
            print_to_file: None,
            orientation: PrintOrientation::Portrait,
            scale: PrintScale::ActualSize,
            paper: PAPER_A4.clone(),
            printable_area: None,
            margin_mm: 0.0,
            pages_per_sheet: 1,
            booklet: false,
            sheet_order: SheetOrder::RowsFirst,
            color: PrintColor::Color,
            duplex: Duplex::OneSided,
            rotation: 0,
            manual_duplex_pass: None,
            overwrite_existing: false,
            preserve_page_sizes: false,
            document_encrypted: false,
            respect_copy_permission: false,
            print_marks: false,
            printer_options: Vec::new(),
            marks: Vec::new(),
            print_notes: false,
            notes: Vec::new(),
        }
    }
}

/// Uma impressora encontrada pelo CUPS.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrinterInfo {
    pub name: String,
    pub is_default: bool,
}

/// O que o sistema oferece para imprimir: os comandos do CUPS.
#[derive(Clone, Debug, Default)]
pub struct PrintBackend {
    pub lp: Option<PathBuf>,
    pub lpstat: Option<PathBuf>,
    pub lpoptions: Option<PathBuf>,
    /// Comando `cancel`, para cancelar de verdade um trabalho já
    /// entregue ao CUPS.
    pub cancel: Option<PathBuf>,
}

impl PrintBackend {
    /// Procura `lp`, `lpstat`, `lpoptions` e `cancel` no PATH.
    pub fn detect() -> Self {
        Self {
            lp: find_in_path("lp"),
            lpstat: find_in_path("lpstat"),
            lpoptions: find_in_path("lpoptions"),
            cancel: find_in_path("cancel"),
        }
    }

    /// Verdadeiro quando dá para enviar trabalhos para impressora.
    pub fn cups_available(&self) -> bool {
        self.lp.is_some()
    }

    /// Mensagem clara, em português, quando não há como imprimir.
    pub fn unavailable_message() -> String {
        tr("Printing is not available on this computer. You can still save the document as a PDF file.")
    }
}

fn find_in_path(program: &str) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    for directory in std::env::split_paths(&paths) {
        if directory.as_os_str().is_empty() {
            continue;
        }
        let candidate = directory.join(program);
        if candidate.is_file() && is_executable(&candidate) {
            return Some(candidate);
        }
    }
    None
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|metadata| metadata.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable(_path: &Path) -> bool {
    true
}

/// Lista as impressoras do CUPS.
///
/// Roda `lpstat -p -d` (filas + impressora padrão) e `lpstat -e` (só
/// nomes, um por linha — inclui impressora de rede sem fila, que o
/// `-p` não mostra) em paralelo, os dois com `LC_ALL=C`: a saída do
/// `lpstat` é traduzida conforme o idioma do sistema, e forçar o
/// inglês evita depender da tradução. Mesmo assim o parser entende
/// também a saída em português, como rede de segurança.
///
/// Se um dos dois comandos falhar e o outro trouxer impressoras, usa
/// o que veio; se os dois falharem, devolve um erro claro em
/// português (nunca uma lista vazia silenciosa). Lista vazia com
/// sucesso significa "nenhuma impressora encontrada" de verdade.
///
/// Esta função bloqueia até `DISCOVERY_TIMEOUT`; quem chama a partir
/// da interface deve usar `discover_printers_async`.
pub fn list_printers(backend: &PrintBackend) -> Result<Vec<PrinterInfo>, DiscoveryError> {
    // Procura o lpstat de novo se ele não existia quando o backend foi
    // detectado: instalar o cups-client com o programa aberto passa a
    // funcionar sem reiniciar.
    let lpstat = backend
        .lpstat
        .clone()
        .or_else(|| find_in_path("lpstat"))
        .ok_or_else(|| DiscoveryError {
            message: tr("Printing is not available on this computer. You can still save the document as a PDF file."),
            detail: None,
        })?;
    let detailed = {
        let lpstat = lpstat.clone();
        thread::spawn(move || run_lpstat(&lpstat, &["-p", "-d"]))
    };
    let names_only = thread::spawn(move || run_lpstat(&lpstat, &["-e"]));
    let detailed = detailed
        .join()
        .unwrap_or_else(|_| Err(discovery_failure_message("")));
    let names_only = names_only
        .join()
        .unwrap_or_else(|_| Err(discovery_failure_message("")));
    match (detailed, names_only) {
        (Ok(text), extra) => {
            let (names, default) = parse_lpstat_printers(&text);
            let extra_names = extra
                .map(|text| parse_lpstat_names(&text))
                .unwrap_or_default();
            Ok(merge_printer_names(names, extra_names, default))
        }
        (Err(error), Ok(text)) => {
            let names = parse_lpstat_names(&text);
            if names.is_empty() {
                Err(error)
            } else {
                Ok(merge_printer_names(names, Vec::new(), None))
            }
        }
        (Err(error), Err(_)) => Err(error),
    }
}

/// Roda o `lpstat` com idioma forçado e traduz a falha para português.
fn run_lpstat(lpstat: &Path, args: &[&str]) -> Result<String, DiscoveryError> {
    let mut command = Command::new(lpstat);
    // LC_MESSAGES/LANGUAGE também: o CUPS escolhe o idioma da
    // mensagem por eles antes do LC_ALL, e a leitura abaixo
    // depende do texto em inglês.
    command
        .args(args)
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .env("LC_MESSAGES", "C")
        .env("LANGUAGE", "C");
    let cancel = AtomicBool::new(false);
    let output = run_command_with_timeout(&mut command, DISCOVERY_TIMEOUT, &cancel)
        .map_err(|error| discovery_error_message(&error))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        if stderr_means_no_printers(&stderr) {
            // Serviço saudável, nenhuma impressora instalada: o
            // lpstat sai com erro dizendo isso, mas não é falha —
            // é lista vazia, e quem avisa é o "Nenhuma impressora
            // encontrada" do diálogo, sem culpar o serviço.
            return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
        }
        return Err(discovery_failure_message(&stderr));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Falha da descoberta de impressoras, em duas partes: a mensagem
/// para a pessoa (curta, clara, no idioma da interface) e o detalhe
/// cru do sistema, separado — a interface mostra o detalhe numa
/// linha secundária apagada, nunca misturado ao texto principal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveryError {
    pub message: String,
    pub detail: Option<String>,
}

/// Erro de execução do `lpstat` (não iniciou, estourou o tempo) em
/// português claro, dizendo o que a pessoa ainda pode fazer.
fn discovery_error_message(error: &CommandRunError) -> DiscoveryError {
    if matches!(error, CommandRunError::Timeout(_)) {
        DiscoveryError {
            message: trf(
                "Printer search took too long. Try again in a moment.",
                &[("seconds", DISCOVERY_TIMEOUT.as_secs().to_string())],
            ),
            detail: None,
        }
    } else {
        DiscoveryError {
            message: tr("Could not search for printers. Try again in a moment."),
            detail: Some(error.message()),
        }
    }
}

/// O `lpstat` dizendo que não há impressora nenhuma instalada
/// ("No destinations added", com erro de saída mesmo com o
/// serviço saudável). Aceita também a frase em português, como
/// rede de segurança se o idioma forçado não pegar.
fn stderr_means_no_printers(stderr: &str) -> bool {
    let lower = stderr.to_lowercase();
    lower.contains("no destinations added")
        || lower.contains("nenhum destino adicionado")
        || lower.contains("nenhum destino foi adicionado")
}

/// Erro quando o `lpstat` rodou mas falhou de verdade (serviço
/// parado, inacessível...). A mensagem para a pessoa é simples,
/// sem nomear o serviço; o detalhe cru fica guardado no erro,
/// mas não vai para a tela.
fn discovery_failure_message(stderr: &str) -> DiscoveryError {
    DiscoveryError {
        message: tr("Could not search for printers. Try again in a moment."),
        detail: stderr
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .map(|detail| detail.chars().take(160).collect()),
    }
}

/// Interpreta a saída de `lpstat -p -d`, em inglês ou em português.
///
/// Linhas `printer NOME is ...` / `impressora NOME está ...` viram
/// impressoras; a linha `system default destination: NOME` /
/// `destino padrão do sistema: NOME` marca a padrão. Linhas que não
/// casam com nenhum formato conhecido são ignoradas (saída vazia ou
/// malformada devolve lista vazia, sem inventar impressora).
pub fn parse_lpstat_printers(output: &str) -> (Vec<String>, Option<String>) {
    let mut printers = Vec::new();
    let mut default = None;
    for line in output.lines() {
        let line = line.trim();
        if let Some(name) = printer_name_from_line(line) {
            push_unique_name(&mut printers, name);
        } else if let Some(name) = default_name_from_line(line) {
            default = Some(name);
        }
    }
    (printers, default)
}

/// Nome da impressora numa linha de `lpstat -p`, se a linha for uma.
fn printer_name_from_line(line: &str) -> Option<String> {
    for prefix in ["printer ", "impressora ", "a impressora ", "A impressora "] {
        if let Some(rest) = line.strip_prefix(prefix) {
            return valid_printer_name(rest.split_whitespace().next()?);
        }
    }
    None
}

/// Nome da impressora padrão numa linha de `lpstat -d`, se for uma.
fn default_name_from_line(line: &str) -> Option<String> {
    for prefix in [
        "system default destination:",
        "destino padrão do sistema:",
        "destino padrao do sistema:",
        "destino padrão:",
        "destino padrao:",
    ] {
        if let Some(rest) = line.strip_prefix(prefix) {
            return valid_printer_name(rest.split_whitespace().next()?);
        }
    }
    None
}

/// Nomes de destino não têm espaço nem dois-pontos; qualquer outra
/// coisa é linha malformada e não vira impressora fantasma.
fn valid_printer_name(name: &str) -> Option<String> {
    let name = name.trim_end_matches(':');
    if name.is_empty() || name.contains(':') || name.contains('/') {
        None
    } else {
        Some(name.to_string())
    }
}

/// Interpreta a saída de `lpstat -e`: um nome de destino por linha,
/// sem texto traduzido. Linhas com espaço são malformadas e saem.
pub fn parse_lpstat_names(output: &str) -> Vec<String> {
    let mut names = Vec::new();
    for line in output.lines() {
        let line = line.trim();
        if line.is_empty() || line.contains(char::is_whitespace) {
            continue;
        }
        if let Some(name) = valid_printer_name(line) {
            push_unique_name(&mut names, name);
        }
    }
    names
}

fn push_unique_name(names: &mut Vec<String>, name: String) {
    if !names.contains(&name) {
        names.push(name);
    }
}

/// Junta as filas do `-p` com os destinos extras do `-e` (impressora
/// de rede sem fila), sem duplicar, e marca a padrão. Se a padrão não
/// estava em nenhuma lista (padrão sem fila), ela entra no começo —
/// é o destino que o diálogo pré-seleciona pelo nome.
pub fn merge_printer_names(
    names: Vec<String>,
    extra_names: Vec<String>,
    default: Option<String>,
) -> Vec<PrinterInfo> {
    let mut merged = names;
    for name in extra_names {
        push_unique_name(&mut merged, name);
    }
    if let Some(default_name) = &default {
        if !merged.contains(default_name) {
            merged.insert(0, default_name.clone());
        }
    }
    merged
        .into_iter()
        .map(|name| PrinterInfo {
            is_default: Some(&name) == default.as_ref(),
            name,
        })
        .collect()
}

/// Resultado de uma descoberta de impressoras.
pub type PrinterDiscoveryResult = Result<Vec<PrinterInfo>, DiscoveryError>;

#[derive(Default)]
struct PrinterDiscoveryState {
    /// Última descoberta com sucesso e quando ela aconteceu.
    cached: Option<(Instant, Vec<PrinterInfo>)>,
    /// Quem está esperando a descoberta em andamento.
    waiters: Vec<(
        Sender<PrinterDiscoveryResult>,
        Option<crate::ui_dispatch::WakeFn>,
    )>,
    in_flight: bool,
}

/// Cache da descoberta de impressoras, com descoberta em segundo
/// plano. Veja a política em `PRINTER_CACHE_TTL`: sucesso vale por
/// 60 segundos, falha não é guardada, e pedidos simultâneos
/// compartilham uma única rodada do `lpstat`.
pub struct PrinterDiscoveryCache {
    state: Mutex<PrinterDiscoveryState>,
}

impl PrinterDiscoveryCache {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(PrinterDiscoveryState::default()),
        }
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, PrinterDiscoveryState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Lista guardada, se ainda estiver dentro da validade. Quem abre
    /// o diálogo usa isto para já mostrar as impressoras sem esperar.
    pub fn fresh_printers(&self) -> Option<Vec<PrinterInfo>> {
        let state = self.lock_state();
        match &state.cached {
            Some((fetched_at, printers)) if fetched_at.elapsed() < PRINTER_CACHE_TTL => {
                Some(printers.clone())
            }
            _ => None,
        }
    }

    /// Última lista conhecida, mesmo vencida: o diálogo nasce
    /// com ela (pronto, sem mexida) e confere em segundo plano.
    pub fn last_known_printers(&self) -> Option<Vec<PrinterInfo>> {
        let state = self.lock_state();
        state.cached.as_ref().map(|(_, printers)| printers.clone())
    }

    /// Pede a lista de impressoras sem bloquear: devolve um canal que
    /// recebe o resultado (na hora, se o cache estiver válido; senão
    /// quando a descoberta em segundo plano terminar).
    ///
    /// `force_refresh` ignora o cache (botão "Procurar de novo"), mas
    /// ainda aproveita uma descoberta que já esteja em andamento.
    pub fn request<F>(
        self: &Arc<Self>,
        force_refresh: bool,
        wake: Option<crate::ui_dispatch::WakeFn>,
        fetch: F,
    ) -> Receiver<PrinterDiscoveryResult>
    where
        F: FnOnce() -> PrinterDiscoveryResult + Send + 'static,
    {
        let (sender, receiver) = mpsc::channel();
        {
            let mut state = self.lock_state();
            if !force_refresh {
                if let Some((fetched_at, printers)) = &state.cached {
                    if fetched_at.elapsed() < PRINTER_CACHE_TTL {
                        let _ = sender.send(Ok(printers.clone()));
                        if let Some(wake) = wake {
                            wake();
                        }
                        return receiver;
                    }
                }
            }
            state.waiters.push((sender, wake));
            if state.in_flight {
                return receiver;
            }
            state.in_flight = true;
        }
        let cache = Arc::clone(self);
        let spawned = thread::Builder::new()
            .name("bigpdfview-printer-discovery".into())
            .spawn(move || {
                let result = fetch();
                let waiters = {
                    let mut state = cache.lock_state();
                    state.in_flight = false;
                    if let Ok(printers) = &result {
                        state.cached = Some((Instant::now(), printers.clone()));
                    }
                    std::mem::take(&mut state.waiters)
                };
                for (waiter, wake) in waiters {
                    let _ = waiter.send(result.clone());
                    if let Some(wake) = wake {
                        wake();
                    }
                }
            });
        if spawned.is_err() {
            // Sem thread não há descoberta: avisa quem esperava em vez
            // de deixar o diálogo em "procurando" para sempre.
            let waiters = {
                let mut state = self.lock_state();
                state.in_flight = false;
                std::mem::take(&mut state.waiters)
            };
            for (waiter, wake) in waiters {
                let _ = waiter.send(Err(discovery_failure_message("")));
                if let Some(wake) = wake {
                    wake();
                }
            }
        }
        receiver
    }
}

impl Default for PrinterDiscoveryCache {
    fn default() -> Self {
        Self::new()
    }
}

/// O cache de descoberta da sessão (um só, para todas as abas).
pub fn printer_discovery_cache() -> Arc<PrinterDiscoveryCache> {
    static CACHE: OnceLock<Arc<PrinterDiscoveryCache>> = OnceLock::new();
    Arc::clone(CACHE.get_or_init(|| Arc::new(PrinterDiscoveryCache::new())))
}

/// Lista guardada e ainda válida, se houver (abertura instantânea do
/// diálogo de impressão).
pub fn cached_printers() -> Option<Vec<PrinterInfo>> {
    printer_discovery_cache().fresh_printers()
}

/// Última lista conhecida da sessão, mesmo vencida (ver
/// `print_preload`: nascer pronto e conferir depois).
pub fn last_known_printers() -> Option<Vec<PrinterInfo>> {
    printer_discovery_cache().last_known_printers()
}

/// Descobre as impressoras em segundo plano e entrega o resultado
/// pelo canal devolvido. Nunca bloqueia quem chama.
pub fn discover_printers_async(
    backend: PrintBackend,
    force_refresh: bool,
    wake: Option<crate::ui_dispatch::WakeFn>,
) -> Receiver<PrinterDiscoveryResult> {
    printer_discovery_cache().request(force_refresh, wake, move || list_printers(&backend))
}

/// O que a impressora anuncia numa consulta só: frente e
/// verso, opções da aba "Opções da impressora" e o que o
/// sistema sabe dela (modelo, estado, localização, endereço,
/// driver).
#[derive(Clone, Debug, PartialEq)]
pub struct PrinterAnnouncement {
    pub duplex: Option<Vec<Duplex>>,
    pub options: Vec<crate::printer_options::PrinterOption>,
    pub info: crate::printer_options::PrinterSystemInfo,
    /// Área imprimível anunciada por formato: varia por fila.
    /// Vazia = a fila não informou; nada é inventado.
    pub printable_areas: Vec<crate::printable_area::PrintableMedia>,
}

/// Anúncios guardados da sessão, por impressora: quando foi
/// sondado, o anúncio e se ele estava completo. Completo e
/// dentro da validade (a mesma da lista de impressoras) é
/// fresco: reabrir nasce pronto sem sondar. Parcial ou
/// vencido é só o último conhecido: nasce com a lista dele
/// (sem mexida no combo de papel) e a sonda confere em
/// segundo plano — guardar o parcial como fresco fazia a aba
/// de opções nascer vazia de novo sem sondar outra vez.
type PrinterAnnouncementCache =
    Mutex<HashMap<String, (Instant, Option<PrinterAnnouncement>, bool)>>;

fn printer_announcement_cache() -> &'static PrinterAnnouncementCache {
    static CACHE: OnceLock<PrinterAnnouncementCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Anúncio completo guardado e ainda válido: `Some` de fora
/// é "tem guardado fresco", o de dentro é o anúncio.
pub fn cached_printer_announcement(printer: &str) -> Option<Option<PrinterAnnouncement>> {
    let cache = printer_announcement_cache().lock().ok()?;
    let (fetched_at, announcement, complete) = cache.get(printer)?;
    (*complete && fetched_at.elapsed() < PRINTER_CACHE_TTL).then(|| announcement.clone())
}

/// Último anúncio conhecido, mesmo parcial ou vencido: o
/// combo de papel nasce com a lista dele e a sonda confere
/// depois, sem a mexida de trocar a lista na frente da
/// pessoa.
pub fn last_known_printer_announcement(printer: &str) -> Option<PrinterAnnouncement> {
    let cache = printer_announcement_cache().lock().ok()?;
    cache
        .get(printer)
        .and_then(|(_, announcement, _)| announcement.clone())
}

/// Anúncio completo para guardar: opções, endereço e driver
/// presentes. Parcial (fila temporária que não respondeu,
/// sonda que estourou o tempo) não se guarda: guardar o
/// parcial fazia a aba de opções nascer vazia de novo a cada
/// abertura dentro da validade, sem sondar outra vez.
pub fn announcement_is_complete(announcement: &Option<PrinterAnnouncement>) -> bool {
    announcement.as_ref().is_some_and(|announcement| {
        !announcement.options.is_empty()
            && announcement.info.address.is_some()
            && announcement.info.driver.is_some()
    })
}

/// Guarda o anúncio que a sonda acabou de trazer: completo
/// vira fresco; parcial vira só último conhecido (nasce com
/// ele, confere depois). Parcial novo não apaga completo
/// guardado, e "não descobriu nada" não apaga conhecido.
pub fn remember_printer_announcement(printer: &str, announcement: Option<PrinterAnnouncement>) {
    if announcement.is_none() {
        return;
    }
    let complete = announcement_is_complete(&announcement);
    if let Ok(mut cache) = printer_announcement_cache().lock() {
        if !complete
            && cache
                .get(printer)
                .is_some_and(|(_, _, was_complete)| *was_complete)
        {
            return;
        }
        cache.insert(
            printer.to_string(),
            (Instant::now(), announcement, complete),
        );
    }
}

/// Roda um comando de descoberta forçando inglês, como no
/// `lpstat`: a leitura não depende do idioma do sistema.
fn run_discovery_command(command: &mut Command) -> Option<String> {
    run_discovery_command_with_timeout(command, DISCOVERY_TIMEOUT)
}

fn run_discovery_command_with_timeout(command: &mut Command, timeout: Duration) -> Option<String> {
    command
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .env("LC_MESSAGES", "C")
        .env("LANGUAGE", "C");
    let cancel = AtomicBool::new(false);
    let output = run_command_with_timeout(command, timeout, &cancel).ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Tempo para o `lpoptions` de uma fila temporária de rede:
/// pedir as opções dela faz o sistema criar a fila na hora,
/// falando com a impressora — acordar do repouso e responder
/// passa fácil dos 5 segundos da descoberta comum, e matar o
/// comando no meio deixava a aba de opções vazia (só modelo
/// e estado, do `lpstat` local). A sonda roda em segundo
/// plano; a pessoa imprime sem esperar por ela.
const OPTIONS_TIMEOUT: Duration = Duration::from_secs(20);

/// Anúncio da impressora (`lpoptions -l` + `lpstat -l`).
/// `None` = nada deu para descobrir (o CUPS decide no envio).
/// Bloqueia até o tempo limite — chamar fora da interface.
pub fn printer_announcement(backend: &PrintBackend, printer: &str) -> Option<PrinterAnnouncement> {
    printer_announcement_inner(
        backend,
        printer,
        OPTIONS_TIMEOUT,
        &crate::printer_fallback::query_printer_fallback,
    )
}

fn printer_announcement_inner(
    backend: &PrintBackend,
    printer: &str,
    options_timeout: Duration,
    fallback: &dyn Fn(&str) -> Option<crate::printer_fallback::PrinterFallback>,
) -> Option<PrinterAnnouncement> {
    let lpoptions = backend
        .lpoptions
        .clone()
        .or_else(|| find_in_path("lpoptions"));
    let lpstat = backend.lpstat.clone().or_else(|| find_in_path("lpstat"));
    // As sondas rodam juntas: em fila de rede lenta, uma
    // depois da outra somava os tempos limite e a aba de
    // opções demorava a nascer; juntas, o teto é o da mais
    // lenta.
    let (options_text, info_text, device_text, attributes_text, printable_areas) =
        std::thread::scope(|scope| {
            let options = scope.spawn(|| {
                lpoptions.clone().and_then(|lpoptions| {
                    run_discovery_command_with_timeout(
                        Command::new(lpoptions).arg("-p").arg(printer).arg("-l"),
                        options_timeout,
                    )
                })
            });
            let info = scope.spawn(|| {
                lpstat.clone().and_then(|lpstat| {
                    run_discovery_command(Command::new(lpstat).arg("-l").arg("-p").arg(printer))
                })
            });
            // Endereço da fila (`lpstat -v`): vale para qualquer
            // fila, padrão, segunda ou temporária, mesmo quando
            // os atributos não anunciam o endereço.
            let device = scope.spawn(|| {
                lpstat.clone().and_then(|lpstat| {
                    run_discovery_command(Command::new(lpstat).arg("-v").arg(printer))
                })
            });
            // Atributos da fila: anunciam o modelo em qualquer
            // fila, padrão ou segunda impressora, mesmo quando o
            // `lpstat -l` só traz o estado.
            let attributes = scope.spawn(|| {
                lpoptions.clone().and_then(|lpoptions| {
                    run_discovery_command_with_timeout(
                        Command::new(lpoptions).arg("-p").arg(printer),
                        options_timeout,
                    )
                })
            });
            let areas = scope.spawn(|| crate::printable_area::query_printable_areas(printer));
            (
                options.join().unwrap_or_default(),
                info.join().unwrap_or_default(),
                device.join().unwrap_or_default(),
                attributes.join().unwrap_or_default(),
                areas.join().unwrap_or_default(),
            )
        });
    if options_text.is_none()
        && info_text.is_none()
        && device_text.is_none()
        && attributes_text.is_none()
        && printable_areas.is_empty()
    {
        return None;
    }
    let mut info = info_text
        .as_deref()
        .map(|text| crate::printer_options::parse_printer_system_info(text, printer))
        .unwrap_or_default();
    if let Some(attributes) = attributes_text.as_deref() {
        info.fill_missing(crate::printer_options::parse_printer_attributes(
            attributes, printer,
        ));
    }
    if info.address.is_none() {
        info.address = device_text
            .as_deref()
            .and_then(|text| crate::printer_options::parse_device_address(text, printer));
    }
    if info.connection.is_none() {
        info.connection = device_text
            .as_deref()
            .and_then(|text| crate::printer_options::parse_device_connection(text, printer));
    }
    // Driver: o CUPS atual não anuncia interface nem nos
    // atributos; quem diz é o arquivo da fila permanente.
    // Nome anunciado ali ("Canon Printer, driverless, 2.1.1")
    // ganha do genérico "embutido" que os atributos geram
    // quando só dizem "everywhere".
    if info.driver.is_none() || info.driver.as_deref() == Some(&tr("Built-in (no driver needed)")) {
        if let Some(driver) = crate::printer_options::queue_ppd_driver(printer) {
            info.driver = Some(driver);
        }
    }
    // Fila temporária de rede: o endereço dela é o nome da
    // própria fila (`implicitclass://`), mas ela é sem driver
    // por definição — o cartão diz isso sem inventar endereço.
    if info.driver.is_none()
        && device_text
            .as_deref()
            .is_some_and(|text| text.contains("implicitclass://"))
    {
        info.driver = Some(tr("Built-in (no driver needed)"));
    }
    let mut options = options_text
        .as_deref()
        .map(crate::printer_options::parse_printer_options)
        .unwrap_or_default();
    let mut duplex = options_text.as_deref().and_then(parse_duplex_options);
    // Reserva: faltou opção, endereço ou driver (fila
    // temporária que o `lpoptions` não conseguiu criar),
    // pergunta ao serviço o que a fila suporta e completa só
    // o que falta — o anunciado pelo caminho comum fica.
    if options.is_empty() || info.address.is_none() || info.driver.is_none() {
        if let Some(reserve) = fallback(printer) {
            info.fill_missing(reserve.info);
            if options.is_empty() {
                options = reserve.options;
            }
            if duplex.is_none() {
                duplex = reserve.duplex;
            }
        }
    }
    Some(PrinterAnnouncement {
        duplex,
        options,
        info,
        printable_areas,
    })
}

/// Valores de frente e verso que a impressora anuncia (`lpoptions -l`).
/// `None` = não foi possível descobrir (o CUPS decide na hora do envio).
#[cfg(test)]
pub fn printer_duplex_options(backend: &PrintBackend, printer: &str) -> Option<Vec<Duplex>> {
    printer_announcement(backend, printer).and_then(|announcement| announcement.duplex)
}

/// Valores de frente e verso anunciados na saída do `lpoptions -l`.
///
/// A detecção varre TODAS as opções e junta o que qualquer uma
/// anunciar, porque o nome da opção varia por fabricante:
/// filas IPP anunciam `sides` com `two-sided-long-edge`/
/// `two-sided-short-edge`; PPD clássico anuncia `Duplex` com
/// `DuplexNoTumble` (borda longa)/`DuplexTumble` (borda curta);
/// Brother anuncia o mesmo em `BRDuplex`, Konica em `KM-Duplex`.
/// Ler só `sides` (ou só o nome exato `Duplex`) dizia "não
/// anuncia" para impressora que tem frente e verso.
///
/// Listagem com opções e nenhuma de frente e verso é resposta,
/// não dúvida: a fila não anuncia, então só um lado (o manual
/// continua oferecido pela interface). `None` só para saída
/// vazia/sem opção nenhuma — aí não deu para descobrir e a
/// interface oferece o automático sem afirmar suporte.
pub fn parse_duplex_options(lpoptions_output: &str) -> Option<Vec<Duplex>> {
    let mut duplex = vec![Duplex::OneSided];
    let mut saw_option = false;
    for line in lpoptions_output.lines() {
        let Some((name, rest)) = line.split_once('/') else {
            continue;
        };
        let Some((_, values)) = rest.split_once(':') else {
            continue;
        };
        saw_option = true;
        let name = name.trim().to_ascii_lowercase();
        for value in values.split_whitespace() {
            let value = value.trim_start_matches('*');
            let mode = match value {
                "two-sided-long-edge" | "DuplexNoTumble" => Some(Duplex::LongEdge),
                "two-sided-short-edge" | "DuplexTumble" => Some(Duplex::ShortEdge),
                // Opção de frente e verso com valores por borda
                // (nome contém "duplex" ou é o `sides` do IPP).
                "LongEdge" | "long-edge" if name.contains("duplex") || name == "sides" => {
                    Some(Duplex::LongEdge)
                }
                "ShortEdge" | "short-edge" if name.contains("duplex") || name == "sides" => {
                    Some(Duplex::ShortEdge)
                }
                _ => None,
            };
            if let Some(mode) = mode {
                if !duplex.contains(&mode) {
                    duplex.push(mode);
                }
            }
        }
    }
    saw_option.then_some(duplex)
}

/// Verdadeiro quando salvar como PDF é só copiar o PDF original —
/// ou seja, quando o arquivo gerado seria de fato o mesmo documento:
/// todas as páginas, sem N-up, sem cinza, sem rotação, sem margem,
/// escala que não muda o tamanho (100%, ajustar ou percentual 100)
/// **e** papel e orientação escolhidos batendo com o tamanho real de
/// todas as páginas.
///
/// `page_sizes` são os tamanhos (largura, altura em pt) de todas as
/// páginas; sem eles (`None`), papel/orientação não podem ser
/// conferidos e a resposta é `false` fora do caso trivial em que a
/// interface nem mexeu neles — quem salva de verdade sempre passa os
/// tamanhos. Escolher A3 + paisagem para um documento A4 em pé gera
/// arquivo novo em A3 paisagem, nunca uma cópia silenciosa do A4.
pub fn print_to_file_is_plain_copy(
    options: &PrintOptions,
    page_sizes: Option<&[(f64, f64)]>,
) -> bool {
    let options = options.normalized();
    let scale_keeps_size = match options.scale {
        PrintScale::ActualSize | PrintScale::FitToPage => true,
        PrintScale::Percent(percent) => percent == 100,
    };
    if options.page_range.is_some()
        || options.page_set != PageSet::All
        || options.pages_per_sheet != 1
        || options.color != PrintColor::Color
        || options.rotation != 0
        || options.margin_mm != 0.0
        || !scale_keeps_size
        || options.preserve_page_sizes
        || options.manual_duplex_pass.is_some()
        || options.print_marks
        || options.print_notes
    {
        return false;
    }
    let Some(page_sizes) = page_sizes else {
        // Sem os tamanhos do documento, só o padrão intocado
        // (A4 em pé, tamanho real) é tratado como cópia na decisão
        // de caminho da interface; a gravação confere de verdade.
        return options.paper.media == PAPER_A4.media
            && options.orientation == PrintOrientation::Portrait
            && matches!(options.scale, PrintScale::ActualSize);
    };
    if page_sizes.is_empty() {
        return false;
    }
    // Tolerância de 2 pt: A4 real é 595,28 x 841,89 pt.
    let close = |a: f64, b: f64| (a - b).abs() <= 2.0;
    let (paper_w, paper_h) = (options.paper.width_points, options.paper.height_points);
    page_sizes.iter().all(|&(width, height)| {
        let portrait_match = close(width, paper_w) && close(height, paper_h);
        let landscape_match = close(width, paper_h) && close(height, paper_w);
        match options.orientation {
            PrintOrientation::Portrait => portrait_match,
            PrintOrientation::Landscape => landscape_match,
            PrintOrientation::Auto => portrait_match || landscape_match,
        }
    })
}

/// Páginas a imprimir, 0-based, na ordem do documento.
///
/// O intervalo é 1-based e inclusivo; `page_set` filtra pares/ímpares
/// pelo número da página que o usuário vê (1-based).
#[cfg(test)]
pub fn expand_print_pages(
    page_count: i32,
    range: Option<(u32, u32)>,
    page_set: PageSet,
) -> Result<Vec<i32>, String> {
    let pages = selected_pages(page_count.max(0) as u32, range, page_set)?;
    Ok(pages.into_iter().map(|page| page as i32 - 1).collect())
}

/// Valida as opções contra o número de páginas do documento.
/// Faixa inválida é recusada com erro claro, não ajustada em silêncio.
pub fn validate_print_options(options: &PrintOptions, page_count: i32) -> Result<(), String> {
    let total = page_count.max(1) as u32;
    if let Some((start, end)) = options.page_range {
        if start < 1 || end < start || start > total || end > total {
            return Err(trf(
                "Pages {start}–{end} do not fit a document with {total} pages.",
                &[
                    ("start", start.to_string()),
                    ("end", end.to_string()),
                    ("total", total.to_string()),
                ],
            ));
        }
    }
    if !matches!(options.pages_per_sheet, 1 | 2 | 4 | 6 | 9 | 16) {
        return Err(trf(
            "Pages per sheet must be 1, 2, 4, 6, 9 or 16 (not {count}).",
            &[("count", options.pages_per_sheet.to_string())],
        ));
    }
    if let PrintScale::Percent(percent) = options.scale {
        if !(10..=400).contains(&percent) {
            return Err(trf(
                "Scale must be between 10% and 400% (not {percent}%).",
                &[("percent", percent.to_string())],
            ));
        }
    }
    if options.margin_mm < 0.0 || options.margin_mm > 50.0 {
        return Err(tr("Margin must be between 0 and 50 mm."));
    }
    if options.rotation.rem_euclid(90) != 0 {
        return Err(trf(
            "Rotation must be 0°, 90°, 180° or 270° (not {degrees}°).",
            &[("degrees", options.rotation.to_string())],
        ));
    }
    if options.booklet && options.preserve_page_sizes {
        return Err(tr("Booklet mode does not combine with preserving each page's size (extracting pages): the booklet imposes two pages on each side of a folded sheet."));
    }
    if options.preserve_page_sizes && (options.pages_per_sheet != 1 || options.margin_mm != 0.0) {
        return Err(tr("Preserving each page's size (extracting pages) does not combine with multiple pages per sheet or with a margin: each page comes out on its own sheet, at its own size."));
    }
    Ok(())
}

/// Informações mínimas do PDF para imprimir, lidas sem renderizar nada.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PdfPrintInfo {
    pub page_count: i32,
    /// O documento está protegido por senha/criptografia: foi aberto
    /// com senha informada, ou tem restrições de permissão que só
    /// documento cifrado tem (abre sem senha, mas é cifrado).
    /// Limitação honesta: PDF cifrado que abre sem senha e sem
    /// nenhuma restrição não é detectável pela interface do
    /// Poppler; esse caso raro ainda iria direto ao CUPS.
    pub encrypted: bool,
    /// O PDF permite copiar (permissão do autor). Extrair páginas
    /// confere isto na execução, não só no diálogo.
    pub copy_allowed: bool,
}

/// Abre o PDF só para validar e contar as páginas (sem renderizar).
///
/// PDF com senha já aberto com a senha inspeciona normalmente e
/// volta com `encrypted = true` (quem imprime compõe local, nunca
/// manda o arquivo cifrado ao CUPS). PDF com senha ainda não
/// aberto dá erro claro pedindo para abrir e informar a senha
/// antes — nunca um envio que falha calado na fila.
pub fn inspect_pdf(path: &Path) -> Result<PdfPrintInfo, String> {
    inspect_pdf_at(path, false)
}

/// Inspeção da sonda do diálogo, em segundo plano: não passa na
/// frente da prévia da folha nem cancela a prévia enfileirada.
pub fn inspect_pdf_background(path: &Path) -> Result<PdfPrintInfo, String> {
    inspect_pdf_at(path, true)
}

fn inspect_pdf_at(path: &Path, background: bool) -> Result<PdfPrintInfo, String> {
    crate::engine::validate_pdf_path(path)?;
    let service = crate::poppler_service::PopplerService::global();
    let info = if background {
        service.inspect_blocking_background(path)
    } else {
        service.inspect_blocking(path)
    }
    .map_err(|error| print_open_error(&error))?;
    if info.page_count <= 0 {
        return Err(tr("The PDF contains no printable pages."));
    }
    Ok(info)
}

/// Tamanhos (largura, altura em pt) de todas as páginas, sem
/// renderizar. Usado ao salvar como PDF para decidir se a cópia pura
/// é fiel ao papel/orientação escolhidos. Vem do serviço Poppler
/// (fatiado e cacheado no documento aberto).
pub fn inspect_pdf_page_sizes(path: &Path) -> Result<Vec<(f64, f64)>, String> {
    inspect_pdf_page_sizes_at(path, false)
}

/// Tamanhos da sonda do diálogo, em segundo plano (ver
/// `inspect_pdf_background`).
pub fn inspect_pdf_page_sizes_background(path: &Path) -> Result<Vec<(f64, f64)>, String> {
    inspect_pdf_page_sizes_at(path, true)
}

fn inspect_pdf_page_sizes_at(path: &Path, background: bool) -> Result<Vec<(f64, f64)>, String> {
    let service = crate::poppler_service::PopplerService::global();
    let sizes = if background {
        service.page_sizes_blocking_background(path)
    } else {
        service.page_sizes_blocking(path)
    }
        .map_err(|message| {
            // Senha detectada pelo tipo do erro, nunca pelo texto
            // exibido (que muda com o idioma).
            let needs_password = matches!(
                if background {
                    crate::poppler_service::PopplerService::global()
                        .inspect_blocking_background(path)
                } else {
                    crate::poppler_service::PopplerService::global().inspect_blocking(path)
                },
                Err(crate::engine::OpenError::NeedsPassword)
            );
            if needs_password {
                tr("The PDF is password-protected and has not been opened with the password yet. Open the document, enter the password and try again.")
            } else {
                message
            }
        })?;
    if sizes.is_empty() {
        return Err(tr("The PDF contains no printable pages."));
    }
    Ok(sizes)
}

/// Erro de abertura traduzido para a impressão, em português: senha
/// ainda não informada (ou errada) pede para abrir o documento com
/// a senha antes de imprimir; arquivo danificado avisa em
/// linguagem simples, sem detalhe de bastidor.
pub(crate) fn print_open_error(error: &crate::engine::OpenError) -> String {
    use crate::engine::OpenError;
    match error {
        OpenError::NeedsPassword => tr("The PDF is password-protected and has not been opened with the password yet. Open the document, enter the password and try printing again."),
        OpenError::WrongPassword => tr("The saved password does not open this PDF. Open the document, enter the correct password and try printing again."),
        OpenError::Invalid { .. } => {
            tr("Could not open the PDF for printing. The file may be damaged.")
        }
    }
}

/// Erro de entrada/saída em português claro, sem o inglês do sistema
/// como mensagem.
pub(crate) fn io_error_message(error: &io::Error) -> String {
    use io::ErrorKind;
    match error.kind() {
        ErrorKind::NotFound => tr("the file or folder was not found"),
        ErrorKind::PermissionDenied => tr("no permission to access the file or folder"),
        ErrorKind::AlreadyExists => tr("a file with that name already exists"),
        ErrorKind::StorageFull => tr("there is no free space on the disk"),
        ErrorKind::ReadOnlyFilesystem => tr("the disk or folder is read-only"),
        _ => tr("the file could not be accessed"),
    }
}

/// Erro do Cairo (geração do PDF/imagem) em português claro.
fn cairo_error_message(_error: &impl std::fmt::Display) -> String {
    tr("the print file could not be made")
}

/// Roda um comando com tempo limite e cancelamento.
///
/// O processo é encerrado se o tempo limite estourar ou se `cancel` for
/// marcado; nesses casos o erro diz o motivo, em português.
/// Falha ao rodar um comando externo: o tipo é a chave interna
/// (cancelado, tempo limite), a mensagem é só para exibição.
#[derive(Debug)]
pub(crate) enum CommandRunError {
    Cancelled,
    Timeout(Duration),
    Message(String),
}

impl CommandRunError {
    pub(crate) fn message(&self) -> String {
        match self {
            CommandRunError::Cancelled => tr("Operation cancelled by the user."),
            CommandRunError::Timeout(timeout) => trf(
                "Time limit of {seconds} seconds exceeded.",
                &[("seconds", timeout.as_secs().to_string())],
            ),
            CommandRunError::Message(message) => message.clone(),
        }
    }
}

impl std::fmt::Display for CommandRunError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

pub fn run_command_with_timeout(
    command: &mut Command,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Result<std::process::Output, CommandRunError> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| {
            CommandRunError::Message(trf(
                "Could not start the print command: {error}.",
                &[("error", io_error_message(&error))],
            ))
        })?;
    // Ler stdout/stderr em threads desde o início (A7): só ler
    // depois que o processo termina trava quando a saída passa do
    // buffer do pipe (~64 KiB) — o filho bloqueia escrevendo, o pai
    // bloqueia esperando, e só o timeout destrava matando um
    // comando que estava bem.
    let stdout_reader = child.stdout.take().map(|mut pipe| {
        thread::spawn(move || {
            let mut buffer = Vec::new();
            let _ = pipe.read_to_end(&mut buffer);
            buffer
        })
    });
    let stderr_reader = child.stderr.take().map(|mut pipe| {
        thread::spawn(move || {
            let mut buffer = Vec::new();
            let _ = pipe.read_to_end(&mut buffer);
            buffer
        })
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if cancel.load(Ordering::Relaxed) {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(CommandRunError::Cancelled);
                }
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(CommandRunError::Timeout(timeout));
                }
                thread::sleep(Duration::from_millis(10));
            }
            Err(error) => {
                return Err(CommandRunError::Message(trf(
                    "Failed to wait for the print command: {error}.",
                    &[("error", io_error_message(&error))],
                )));
            }
        }
    };
    let stdout = stdout_reader
        .and_then(|reader| reader.join().ok())
        .unwrap_or_default();
    let stderr = stderr_reader
        .and_then(|reader| reader.join().ok())
        .unwrap_or_default();
    Ok(std::process::Output {
        status,
        stdout,
        stderr,
    })
}

/// Resultado de um trabalho que terminou bem.
///
/// "Enviado" não é "impresso": quando o trabalho vai para o CUPS, o
/// resultado guarda o identificador do trabalho e a impressora, para
/// a interface mostrar "na fila da impressora X" e oferecer cancelar
/// de verdade (`PrintService::cancel_cups_job`).
#[derive(Clone, Debug)]
pub struct PrintOutcome {
    /// Mensagem em português para a pessoa (enviado ≠ impresso).
    pub message: String,
    /// Identificador do trabalho no CUPS (`Escritorio-123`), quando
    /// o `lp` o informou. `None` em salvar como PDF ou quando a
    /// saída do `lp` não pôde ser lida (nunca inventado).
    pub cups_job_id: Option<String>,
    /// Impressora de destino pelo nome; `None` = padrão do CUPS ou
    /// arquivo.
    pub printer: Option<String>,
    /// Passada do frente e verso manual que foi enviada, se era uma.
    pub manual_pass: Option<ManualPassKind>,
    /// Caminho que o trabalho tomou (direto, renderizado, arquivo).
    pub path: PrintPathKind,
}

impl PrintOutcome {
    pub(crate) fn simple(message: String, path: PrintPathKind) -> Self {
        Self {
            message,
            cups_job_id: None,
            printer: None,
            manual_pass: None,
            path,
        }
    }
}

/// Tipo da falha, para a interface reagir sem interpretar texto
/// (ex.: perguntar antes de sobrescrever).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrintErrorKind {
    /// Destino já existe e sobrescrever não foi confirmado.
    DestinationExists,
    /// Destino é o próprio documento (ou atalho para ele).
    SameFile,
    /// O PDF proíbe cópia e a operação respeita a permissão.
    CopyDenied,
    /// Cancelado pela pessoa.
    Cancelled,
    /// Opções inválidas para o documento/destino.
    InvalidOptions,
    /// Falha ao falar com o CUPS/impressora.
    Cups,
    /// Falha de arquivo (ler, gravar, pasta).
    Io,
    /// Outra falha, com a mensagem explicando.
    Other,
}

/// Falha de impressão: mensagem em português + o que a interface
/// precisa saber (tipo, passada do manual que falhou, trabalho no
/// CUPS quando existe). Uma passada do frente e verso manual que
/// falha nunca finge sucesso: `manual_pass` diz qual foi.
#[derive(Clone, Debug)]
pub struct PrintFailure {
    pub kind: PrintErrorKind,
    pub message: String,
    pub manual_pass: Option<ManualPassKind>,
    pub cups_job_id: Option<String>,
}

impl PrintFailure {
    pub fn new(kind: PrintErrorKind, message: String) -> Self {
        Self {
            kind,
            message,
            manual_pass: None,
            cups_job_id: None,
        }
    }

    fn with_manual_pass(mut self, pass: Option<ManualPassKind>) -> Self {
        if self.manual_pass.is_none() {
            self.manual_pass = pass;
            if let Some(pass) = pass {
                let message = std::mem::take(&mut self.message);
                self.message = match pass {
                    ManualPassKind::Front => {
                        trf("The front did not print: {error}", &[("error", message)])
                    }
                    ManualPassKind::Back => {
                        trf("The back did not print: {error}", &[("error", message)])
                    }
                };
            }
        }
        self
    }
}

impl std::fmt::Display for PrintFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

/// Verdadeiro quando a mensagem é um cancelamento nosso (ou do
/// serviço de prévia), no idioma ativo: compara com a tradução
/// atual da mesma string, nunca com um trecho fixo em português.
pub(crate) fn is_cancellation_message(message: &str) -> bool {
    message.contains(&tr("Printing cancelled by the user."))
        || message.contains(&tr("Operation cancelled by the user."))
        || message.contains(&tr("Preview cancelled."))
}

impl From<String> for PrintFailure {
    fn from(message: String) -> Self {
        let kind = if is_cancellation_message(&message) {
            PrintErrorKind::Cancelled
        } else {
            PrintErrorKind::Other
        };
        Self::new(kind, message)
    }
}

impl From<&str> for PrintFailure {
    fn from(message: &str) -> Self {
        Self::from(message.to_string())
    }
}

/// Resultado entregue pelo serviço de impressão.
pub type PrintResult = Result<PrintOutcome, PrintFailure>;

struct PrintJob {
    /// Controller (tab) that submitted the job: the outcome is routed
    /// back to it, and only to it.
    owner: u64,
    path: PathBuf,
    options: PrintOptions,
    cancel: Arc<AtomicBool>,
}

/// Outcome channels keyed by owner (tab), shared with the worker.
#[derive(Default)]
struct PrintRoutes {
    senders: HashMap<u64, Sender<PrintResult>>,
    wakes: HashMap<u64, crate::ui_dispatch::WakeFn>,
    undelivered: HashMap<u64, usize>,
}

type SharedPrintRoutes = Arc<Mutex<PrintRoutes>>;

fn lock_print_routes(routes: &SharedPrintRoutes) -> std::sync::MutexGuard<'_, PrintRoutes> {
    routes
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn route_print_outcome(routes: &SharedPrintRoutes, owner: u64, outcome: PrintResult) -> bool {
    let (sender, wake) = {
        let mut routes = lock_print_routes(routes);
        match routes.senders.get(&owner).cloned() {
            Some(sender) => {
                *routes.undelivered.entry(owner).or_insert(0) += 1;
                (sender, routes.wakes.get(&owner).cloned())
            }
            // Owner tab closed: drop the outcome, keep printing.
            None => return true,
        }
    };
    if sender.send(outcome).is_err() {
        let mut routes = lock_print_routes(routes);
        if let Some(count) = routes.undelivered.get_mut(&owner) {
            *count = count.saturating_sub(1);
        }
        routes.senders.remove(&owner);
        routes.wakes.remove(&owner);
        return false;
    }
    // Acorda a interface do dono por evento (sem poll).
    if let Some(wake) = wake {
        wake();
    }
    true
}

enum PrintCommand {
    // Box: as opções (com as marcas) são grandes para a fila.
    Print(Box<PrintJob>),
    Stop,
}

/// Maximum print jobs waiting in the queue (B28): the queue was
/// unbounded, so rapid "Imprimir" clicks could pile up jobs
/// indefinitely. The 9th concurrent submit is refused with a clear
/// message; the cap counts waiting jobs only, not the running one.
pub const MAX_QUEUED_PRINT_JOBS: usize = 8;

/// Trabalho em andamento: dono, bandeira de cancelamento local e o
/// identificador no CUPS assim que o `lp` o entrega (para cancelar
/// de verdade mesmo depois que o `lp` já retornou).
struct CurrentJob {
    owner: u64,
    cancel: Arc<AtomicBool>,
    cups_job: Arc<Mutex<Option<String>>>,
}

type CurrentCancel = Arc<Mutex<Option<CurrentJob>>>;

/// Identificador do último trabalho entregue ao CUPS, compartilhado
/// entre o worker e o serviço.
type LastCupsJob = Arc<Mutex<Option<String>>>;

fn lock_string_slot(
    slot: &Arc<Mutex<Option<String>>>,
) -> std::sync::MutexGuard<'_, Option<String>> {
    slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub struct PrintService {
    requests: Sender<PrintCommand>,
    routes: SharedPrintRoutes,
    receivers: Mutex<HashMap<u64, Receiver<PrintResult>>>,
    stopped: Arc<AtomicBool>,
    backend: PrintBackend,
    queued: Arc<AtomicUsize>,
    queued_by_owner: Arc<Mutex<HashMap<u64, usize>>>,
    current_cancel: CurrentCancel,
    /// Cancelamento pedido enquanto nenhum trabalho rodava: o próximo
    /// trabalho da fila é descartado como cancelado em vez de rodar.
    cancel_pending: Arc<AtomicBool>,
    /// Último trabalho entregue ao CUPS (para cancelar de verdade
    /// depois do "enviado": enviado não é impresso).
    last_cups_job: LastCupsJob,
}

impl PrintService {
    pub fn new() -> io::Result<Self> {
        Self::with_backend_and_timeouts(
            PrintBackend::detect(),
            DEFAULT_LP_TIMEOUT,
            DEFAULT_JOB_TIMEOUT,
        )
    }

    /// Construtor para testes: permite injetar um backend falso (um `lp`
    /// mockado) e tempos limites curtos.
    pub fn with_backend_and_timeouts(
        backend: PrintBackend,
        lp_timeout: Duration,
        job_timeout: Duration,
    ) -> io::Result<Self> {
        let (request_tx, request_rx) = mpsc::channel::<PrintCommand>();
        let routes: SharedPrintRoutes = Arc::new(Mutex::new(PrintRoutes::default()));
        let worker_routes = Arc::clone(&routes);
        let stopped = Arc::new(AtomicBool::new(false));
        let worker_stopped = stopped.clone();
        let queued = Arc::new(AtomicUsize::new(0));
        let worker_queued = queued.clone();
        let queued_by_owner: Arc<Mutex<HashMap<u64, usize>>> = Arc::new(Mutex::new(HashMap::new()));
        let worker_queued_by_owner = Arc::clone(&queued_by_owner);
        let current_cancel: CurrentCancel = Arc::new(Mutex::new(None));
        let worker_cancel = current_cancel.clone();
        let cancel_pending = Arc::new(AtomicBool::new(false));
        let worker_cancel_pending = cancel_pending.clone();
        let last_cups_job: LastCupsJob = Arc::new(Mutex::new(None));
        let worker_last_cups_job = Arc::clone(&last_cups_job);
        let worker_backend = backend.clone();
        thread::Builder::new()
            .name("bigpdfview-printer".into())
            .spawn(move || {
                while let Ok(command) = request_rx.recv() {
                    match command {
                        PrintCommand::Stop => return,
                        PrintCommand::Print(job) => {
                            worker_queued.fetch_sub(1, Ordering::Relaxed);
                            {
                                let mut counts = worker_queued_by_owner
                                    .lock()
                                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                                if let Some(count) = counts.get_mut(&job.owner) {
                                    *count = count.saturating_sub(1);
                                }
                            }
                            // Cancelamento pedido enquanto o trabalho ainda
                            // estava na fila: descarta sem rodar.
                            if worker_cancel_pending.swap(false, Ordering::Relaxed) {
                                let cancelled: PrintResult = Err(PrintFailure::new(
                                    PrintErrorKind::Cancelled,
                                    tr("Printing cancelled by the user."),
                                )
                                .with_manual_pass(job.options.manual_duplex_pass));
                                if !route_print_outcome(&worker_routes, job.owner, cancelled)
                                    || worker_stopped.load(Ordering::Relaxed)
                                {
                                    return;
                                }
                                continue;
                            }
                            let cups_job: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
                            {
                                let mut slot = worker_cancel
                                    .lock()
                                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                                *slot = Some(CurrentJob {
                                    owner: job.owner,
                                    cancel: job.cancel.clone(),
                                    cups_job: Arc::clone(&cups_job),
                                });
                            }
                            let deadline = Instant::now() + job_timeout;
                            let result = print_pdf(
                                &worker_backend,
                                &job.path,
                                &job.options,
                                &job.cancel,
                                deadline,
                                lp_timeout,
                                &cups_job,
                            );
                            if let Some(job_id) = lock_string_slot(&cups_job).clone() {
                                *lock_string_slot(&worker_last_cups_job) = Some(job_id);
                            }
                            {
                                let mut slot = worker_cancel
                                    .lock()
                                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                                *slot = None;
                            }
                            if !route_print_outcome(&worker_routes, job.owner, result)
                                || worker_stopped.load(Ordering::Relaxed)
                            {
                                return;
                            }
                        }
                    }
                }
            })?;

        Ok(Self {
            requests: request_tx,
            routes,
            receivers: Mutex::new(HashMap::new()),
            stopped,
            backend,
            queued,
            queued_by_owner,
            current_cancel,
            cancel_pending,
            last_cups_job,
        })
    }

    /// Registra uma aba como dona de resultados de impressão.
    pub fn register_owner(&self, owner: u64, wake: Option<crate::ui_dispatch::WakeFn>) {
        if let Some(wake) = wake {
            lock_print_routes(&self.routes).wakes.insert(owner, wake);
        }
        let mut receivers = self
            .receivers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if receivers.contains_key(&owner) {
            return;
        }
        let (sender, receiver) = mpsc::channel();
        lock_print_routes(&self.routes)
            .senders
            .insert(owner, sender);
        receivers.insert(owner, receiver);
    }

    /// Desregistra uma aba fechada: resultados tardios dela são
    /// descartados; o serviço compartilhado continua para as outras.
    pub fn unregister_owner(&self, owner: u64) {
        {
            let mut routes = lock_print_routes(&self.routes);
            routes.senders.remove(&owner);
            routes.wakes.remove(&owner);
            routes.undelivered.remove(&owner);
        }
        self.receivers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&owner);
    }

    /// Verdadeiro quando há impressão em andamento ou na fila.
    pub fn has_active_job(&self) -> bool {
        self.queued.load(Ordering::Relaxed) > 0 || self.current_job_active()
    }

    /// Trabalho ativo DESTA aba (rodando ou na fila): o botão de
    /// imprimir compartilhado só vira "cancelar" para a aba dona;
    /// nas outras ele imprime o documento delas (entra na fila).
    pub fn has_active_job_for(&self, owner: u64) -> bool {
        let queued = self
            .queued_by_owner
            .lock()
            .map(|counts| counts.get(&owner).copied().unwrap_or(0))
            .unwrap_or(0);
        if queued > 0 {
            return true;
        }
        self.current_cancel
            .lock()
            .map(|slot| slot.as_ref().is_some_and(|job| job.owner == owner))
            .unwrap_or(false)
    }

    pub fn backend(&self) -> &PrintBackend {
        &self.backend
    }

    /// Verdadeiro quando há um trabalho realmente rodando (não só na fila).
    #[cfg(test)]
    pub fn has_running_job(&self) -> bool {
        self.current_job_active()
    }

    fn current_job_active(&self) -> bool {
        self.current_cancel
            .lock()
            .map(|slot| slot.is_some())
            .unwrap_or(false)
    }

    /// Quantos trabalhos estão na fila (sem contar o em andamento).
    #[cfg(test)]
    pub fn queued_jobs(&self) -> usize {
        self.queued.load(Ordering::Relaxed)
    }

    /// Cancela o trabalho em andamento de verdade.
    ///
    /// Se o trabalho ainda está renderizando ou o `lp` ainda não
    /// entregou, para o trabalho local. Se o `lp` já entregou ao
    /// CUPS (o caso comum: ele retorna em milissegundos), também
    /// cancela o trabalho na fila do CUPS pelo identificador — sem
    /// isso, "cancelado" na tela imprimia mesmo assim. Sem trabalho
    /// rodando, descarta o próximo da fila; sem fila, cancela o
    /// último trabalho entregue ao CUPS, se houver. Devolve `false`
    /// quando não havia nada para cancelar.
    pub fn cancel_current(&self) -> bool {
        let (running_cancel, running_cups_job) = {
            let slot = match self.current_cancel.lock() {
                Ok(slot) => slot,
                Err(poisoned) => poisoned.into_inner(),
            };
            match slot.as_ref() {
                Some(job) => (
                    Some(job.cancel.clone()),
                    lock_string_slot(&job.cups_job).clone(),
                ),
                None => (None, None),
            }
        };
        if let Some(cancel) = running_cancel {
            cancel.store(true, Ordering::Relaxed);
            if let Some(job_id) = running_cups_job {
                cancel_cups_job_async(self.backend.clone(), job_id);
            }
            return true;
        }
        if self.queued.load(Ordering::Relaxed) > 0 {
            self.cancel_pending.store(true, Ordering::Relaxed);
            return true;
        }
        if let Some(job_id) = lock_string_slot(&self.last_cups_job).take() {
            cancel_cups_job_async(self.backend.clone(), job_id);
            return true;
        }
        false
    }

    /// Identificador do último trabalho entregue ao CUPS, se houver.
    #[cfg(test)] // só teste: a interface cancela pelo backend clonado
    pub fn last_cups_job(&self) -> Option<String> {
        lock_string_slot(&self.last_cups_job).clone()
    }

    /// Cancela um trabalho já entregue ao CUPS, pelo identificador
    /// (`PrintOutcome::cups_job_id`). Bloqueia até o comando
    /// `cancel` responder (tempo limite curto): chamar fora da
    /// thread da interface. Mensagens em português.
    #[cfg(test)] // só teste: a interface cancela pelo backend clonado
    pub fn cancel_cups_job(&self, job_id: &str) -> Result<String, String> {
        let message = run_cancel_command(&self.backend, job_id)?;
        let mut last = lock_string_slot(&self.last_cups_job);
        if last.as_deref() == Some(job_id) {
            *last = None;
        }
        Ok(message)
    }

    /// Esquece o identificador guardado quando ele foi cancelado
    /// por fora (`cancel_cups_job_with_backend`), para o botão de
    /// cancelar não tentar cancelar o mesmo trabalho de novo.
    pub fn forget_cups_job(&self, job_id: &str) {
        let mut last = lock_string_slot(&self.last_cups_job);
        if last.as_deref() == Some(job_id) {
            *last = None;
        }
    }

    /// Cancela o último trabalho entregue ao CUPS. Como
    /// `cancel_cups_job`, bloqueia pouco; chamar fora da interface.
    #[cfg(test)] // só teste: a interface cancela pelo backend clonado
    pub fn cancel_last_cups_job(&self) -> Result<String, String> {
        let job_id = self
            .last_cups_job()
            .ok_or_else(|| tr("There is no printing waiting to cancel."))?;
        self.cancel_cups_job(&job_id)
    }

    pub fn submit_for_owner(
        &self,
        owner: u64,
        path: PathBuf,
        options: PrintOptions,
    ) -> Result<(), String> {
        if self.stopped.load(Ordering::Relaxed) {
            return Err(tr("Printing stopped. Restart the program and try again."));
        }
        // Falha rápida, antes de enfileirar: sem CUPS não há como imprimir
        // em impressora (imprimir em arquivo não precisa do CUPS).
        if options.print_to_file.is_none() && !self.backend.cups_available() {
            return Err(PrintBackend::unavailable_message());
        }
        let job = PrintJob {
            owner,
            path,
            options,
            cancel: Arc::new(AtomicBool::new(false)),
        };
        // B28: the queue was unbounded — rapid "Imprimir" clicks
        // could pile up jobs indefinitely. Cap the waiting jobs; the
        // fetch_add returns the previous count, so the check is exact
        // even if two threads submit at once.
        let queued = self.queued.fetch_add(1, Ordering::Relaxed);
        if queued >= MAX_QUEUED_PRINT_JOBS {
            self.queued.fetch_sub(1, Ordering::Relaxed);
            return Err(tr("Too much printing is already waiting. Wait for one to finish before sending another."));
        }
        {
            let mut counts = self
                .queued_by_owner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *counts.entry(owner).or_insert(0) += 1;
        }
        match self.requests.send(PrintCommand::Print(Box::new(job))) {
            Ok(()) => Ok(()),
            Err(_) => {
                self.queued.fetch_sub(1, Ordering::Relaxed);
                let mut counts = self
                    .queued_by_owner
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if let Some(count) = counts.get_mut(&owner) {
                    *count = count.saturating_sub(1);
                }
                Err(tr("Printing stopped. Restart the program and try again."))
            }
        }
    }

    pub fn try_recv(&self, owner: u64) -> Result<PrintResult, TryRecvError> {
        let result = {
            let receivers = self
                .receivers
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match receivers.get(&owner) {
                Some(receiver) => receiver.try_recv(),
                None => Err(TryRecvError::Disconnected),
            }
        };
        if result.is_ok() {
            let mut routes = lock_print_routes(&self.routes);
            if let Some(count) = routes.undelivered.get_mut(&owner) {
                *count = count.saturating_sub(1);
            }
        }
        result
    }

    pub fn shutdown(&self) {
        if !self.stopped.swap(true, Ordering::Relaxed) {
            // Canal sem limite: o envio do Stop nunca é descartado.
            let _ = self.requests.send(PrintCommand::Stop);
        }
    }
}

impl Drop for PrintService {
    fn drop(&mut self) {
        self.shutdown();
    }
}

// The PDF may be opened by Cairo by pathname, so reserve its parent directory
// exclusively before handing that pathname to any writer. Never reuse an
// existing directory (or follow an existing symlink), even after a collision.
struct TemporaryPdf(PathBuf, PathBuf);

impl TemporaryPdf {
    fn create() -> io::Result<Self> {
        Self::create_in(&std::env::temp_dir())
    }

    fn create_in(parent: &Path) -> io::Result<Self> {
        static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
        for _ in 0..128 {
            let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
            let directory = parent.join(format!("bigpdfview-print-{}-{id}", std::process::id()));
            let mut builder = std::fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            match builder.create(&directory) {
                Ok(()) => return Ok(Self(directory.join("document.pdf"), directory)),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "could not reserve an exclusive temporary directory for printing",
        ))
    }
}

impl Drop for TemporaryPdf {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        let _ = std::fs::remove_dir(&self.1);
    }
}

fn job_title_for(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "BigPDFView".to_string())
}

/// Tempo limite do comando `cancel` (responde em milissegundos num
/// CUPS local; o teto só evita esperar para sempre num servidor de
/// rede morto).
const CANCEL_TIMEOUT: Duration = Duration::from_secs(10);

/// Cancela um trabalho no CUPS pelo identificador, com o comando
/// `cancel`. Mensagens em português; identificador inválido é
/// recusado antes de virar argumento de comando.
/// Cancela um trabalho na fila do CUPS a partir do backend
/// clonado. É o caminho da interface: o serviço vive em `Rc` (não
/// pode ir para outra thread), o backend pode — e cancelar bloqueia
/// até o comando `cancel` responder, então roda fora da interface.
pub fn cancel_cups_job_with_backend(
    backend: &PrintBackend,
    job_id: &str,
) -> Result<String, String> {
    run_cancel_command(backend, job_id)
}

fn run_cancel_command(backend: &PrintBackend, job_id: &str) -> Result<String, String> {
    let args = crate::print_args::cancel_arguments(job_id).ok_or_else(|| {
        tr("This printing could not be cancelled here. Cancel it in the system's printer settings.")
    })?;
    let cancel = backend
        .cancel
        .clone()
        .or_else(|| find_in_path("cancel"))
        .ok_or_else(|| tr("Could not cancel here. Cancel it in the system's printer settings."))?;
    let mut command = Command::new(cancel);
    command.args(&args).env("LC_ALL", "C").env("LANG", "C");
    let never_cancel = AtomicBool::new(false);
    let output = run_command_with_timeout(&mut command, CANCEL_TIMEOUT, &never_cancel)
        .map_err(|_| tr("Could not cancel here. Cancel it in the system's printer settings."))?;
    if output.status.success() {
        Ok(tr("Printing cancelled."))
    } else {
        let detail = String::from_utf8_lossy(&output.stderr).to_lowercase();
        if detail.contains("does not exist")
            || detail.contains("not found")
            || detail.contains("unknown")
        {
            Err(tr(
                "This printing is no longer waiting: it has already printed or had already been cancelled.",
            ))
        } else {
            Err(tr(
                "Could not cancel here. Cancel it in the system's printer settings.",
            ))
        }
    }
}

/// Cancela em segundo plano, sem travar quem pediu (botão de parar).
fn cancel_cups_job_async(backend: PrintBackend, job_id: String) {
    let _ = thread::Builder::new()
        .name("bigpdfview-print-cancel".into())
        .spawn(move || {
            let _ = run_cancel_command(&backend, &job_id);
        });
}

fn print_pdf(
    backend: &PrintBackend,
    path: &Path,
    options: &PrintOptions,
    cancel: &AtomicBool,
    deadline: Instant,
    lp_timeout: Duration,
    job_sink: &Arc<Mutex<Option<String>>>,
) -> PrintResult {
    let manual_pass = options.manual_duplex_pass;
    print_pdf_inner(
        backend, path, options, cancel, deadline, lp_timeout, job_sink,
    )
    .map_err(|failure| failure.with_manual_pass(manual_pass))
}

fn print_pdf_inner(
    backend: &PrintBackend,
    path: &Path,
    options: &PrintOptions,
    cancel: &AtomicBool,
    deadline: Instant,
    lp_timeout: Duration,
    job_sink: &Arc<Mutex<Option<String>>>,
) -> PrintResult {
    let mut options = options.normalized();
    if cancel.load(Ordering::Relaxed) {
        return Err(PrintFailure::new(
            PrintErrorKind::Cancelled,
            tr("Printing cancelled by the user."),
        ));
    }
    // Validação antes de qualquer renderização: arquivo, senha e faixa.
    // A inspeção manda no "está cifrado": mesmo se a interface ainda
    // não sabia (inspeção dela em segundo plano), documento protegido
    // nunca vai direto ao CUPS.
    let info = inspect_pdf(path).map_err(PrintFailure::from)?;
    options.document_encrypted = options.document_encrypted || info.encrypted;
    validate_print_options(&options, info.page_count)
        .map_err(|message| PrintFailure::new(PrintErrorKind::InvalidOptions, message))?;

    if let Some(destination) = &options.print_to_file {
        return print_to_file(path, destination, &options, cancel, deadline);
    }

    if !backend.cups_available() {
        return Err(PrintFailure::new(
            PrintErrorKind::Cups,
            PrintBackend::unavailable_message(),
        ));
    }
    let title = job_title_for(path);
    let page_count = info.page_count.max(0) as u32;

    if let Some(pass) = options.manual_duplex_pass {
        return print_manual_pass(
            backend, path, &options, pass, page_count, &title, cancel, deadline, lp_timeout,
            job_sink,
        );
    }

    if needs_raster(&options) {
        let rendered = TemporaryPdf::create().map_err(|error| {
            PrintFailure::new(
                PrintErrorKind::Io,
                trf(
                    "Could not prepare the printing. Try again.",
                    &[("error", io_error_message(&error))],
                ),
            )
        })?;
        let rendered_info = render_for_printing(path, &rendered.0, &options, cancel, deadline)
            .map_err(|render_error| {
                PrintFailure::from(trf(
                    "Failed to generate the print version: {error}",
                    &[("error", render_error)],
                ))
            })?;
        // A versão processada já incorpora faixa, páginas por folha,
        // cinza, margens, rotação e escala. O envio repete explicitamente
        // o que é da impressora (cópias, intercalar, frente e verso,
        // papel, cor) e fixa escala 100% sem ajuste, para a fila não
        // reescalar a folha já composta. A orientação vai explícita
        // conforme a folha composta; folhas mistas (automática com
        // tamanhos variados) vão sem orientação forçada, porque um
        // valor só não expressa a mistura — o tamanho de cada página
        // do arquivo composto manda.
        let mut fallback_options = options.clone();
        fallback_options.page_range = None;
        fallback_options.page_set = PageSet::All;
        fallback_options.scale = PrintScale::ActualSize;
        fallback_options.pages_per_sheet = 1;
        fallback_options.booklet = false;
        fallback_options.margin_mm = 0.0;
        fallback_options.rotation = 0;
        fallback_options.manual_duplex_pass = None;
        fallback_options.preserve_page_sizes = false;
        fallback_options.document_encrypted = false;
        // As marcas já estão compostas no arquivo gerado.
        fallback_options.print_marks = false;
        fallback_options.print_notes = false;
        fallback_options.notes.clear();
        fallback_options.marks.clear();
        fallback_options.orientation = match rendered_info.uniform_landscape {
            Some(true) => PrintOrientation::Landscape,
            Some(false) => PrintOrientation::Portrait,
            None => PrintOrientation::Auto,
        };
        let submission = submit_to_cups(
            backend,
            &rendered.0,
            &fallback_options,
            &title,
            cancel,
            lp_timeout,
            None,
            false,
            job_sink,
        )
        .map_err(|failure| {
            PrintFailure::new(
                failure.kind,
                trf(
                    "Failed to send the processed version: {error}",
                    &[("error", failure.message)],
                ),
            )
        })?;
        Ok(PrintOutcome {
            message: queued_message(
                &trf(
                    "Processed pages ({count} sheet(s)) sent to the printer.",
                    &[("count", rendered_info.sheets.to_string())],
                ),
                options.printer.as_deref(),
                submission.job_id.as_deref(),
            ),
            cups_job_id: submission.job_id,
            printer: options.printer.clone(),
            manual_pass: None,
            path: PrintPathKind::RenderedThenCups,
        })
    } else {
        let submission = submit_to_cups(
            backend, path, &options, &title, cancel, lp_timeout, None, false, job_sink,
        )?;
        Ok(PrintOutcome {
            message: queued_message(
                &tr("The PDF was sent to the printer as it is."),
                options.printer.as_deref(),
                submission.job_id.as_deref(),
            ),
            cups_job_id: submission.job_id,
            printer: options.printer.clone(),
            manual_pass: None,
            path: PrintPathKind::DirectToCups,
        })
    }
}

/// Envia uma passada do frente e verso manual guiado.
///
/// A passada é sempre um lado só (`sides=one-sided` explícito, mesmo
/// em fila com padrão frente e verso). No caminho rápido, documento
/// inteiro usa `page-set=odd/even` (+ `outputorder=reverse` no
/// verso) e seleção parcial usa lista explícita de páginas no `-P`
/// (+ `outputorder=reverse` no verso). Com N-up/cinza/margem, as
/// folhas da passada são compostas aqui já na ordem de impressão e
/// enviadas sem ordem reversa. Falha nesta passada volta com
/// `manual_pass` preenchido: nunca finge sucesso.
#[allow(clippy::too_many_arguments)]
fn print_manual_pass(
    backend: &PrintBackend,
    path: &Path,
    options: &PrintOptions,
    pass: ManualPassKind,
    page_count: u32,
    title: &str,
    cancel: &AtomicBool,
    deadline: Instant,
    lp_timeout: Duration,
    job_sink: &Arc<Mutex<Option<String>>>,
) -> PrintResult {
    let plan = manual_duplex_plan(options, page_count)
        .map_err(|message| PrintFailure::new(PrintErrorKind::InvalidOptions, message))?;
    let pass_plan = plan.pass(pass).ok_or_else(|| {
        PrintFailure::new(
            PrintErrorKind::InvalidOptions,
            tr("This printing has no back: it is a single sheet. Print the front and you are done, without flipping the stack."),
        )
    })?;

    let (submission, path_kind) = if needs_raster(options) {
        let rendered = TemporaryPdf::create().map_err(|error| {
            PrintFailure::new(
                PrintErrorKind::Io,
                trf(
                    "Could not prepare the printing. Try again.",
                    &[("error", io_error_message(&error))],
                ),
            )
        })?;
        let sheets: Vec<Vec<i32>> = pass_plan
            .sheets
            .iter()
            .map(|sheet| {
                sheet
                    .iter()
                    .map(|page| if *page == 0 { -1 } else { *page as i32 - 1 })
                    .collect()
            })
            .collect();
        let rendered_info = render_sheets(path, &rendered.0, options, &sheets, cancel, deadline)
            .map_err(|render_error| {
                PrintFailure::from(trf(
                    "Failed to generate the print version: {error}",
                    &[("error", render_error)],
                ))
            })?;
        let mut fallback_options = options.clone();
        fallback_options.page_range = None;
        fallback_options.page_set = PageSet::All;
        fallback_options.scale = PrintScale::ActualSize;
        fallback_options.pages_per_sheet = 1;
        fallback_options.booklet = false;
        fallback_options.margin_mm = 0.0;
        fallback_options.rotation = 0;
        fallback_options.duplex = Duplex::OneSided;
        fallback_options.manual_duplex_pass = None;
        fallback_options.preserve_page_sizes = false;
        fallback_options.document_encrypted = false;
        // As marcas já estão compostas no arquivo gerado.
        fallback_options.print_marks = false;
        fallback_options.print_notes = false;
        fallback_options.notes.clear();
        fallback_options.marks.clear();
        fallback_options.orientation = match rendered_info.uniform_landscape {
            Some(true) => PrintOrientation::Landscape,
            Some(false) => PrintOrientation::Portrait,
            None => PrintOrientation::Auto,
        };
        let submission = submit_to_cups(
            backend,
            &rendered.0,
            &fallback_options,
            title,
            cancel,
            lp_timeout,
            None,
            false,
            job_sink,
        )?;
        (submission, PrintPathKind::RenderedThenCups)
    } else {
        let mut pass_options = options.clone();
        pass_options.duplex = Duplex::OneSided;
        pass_options.manual_duplex_pass = None;
        let (explicit_pages, reverse_output) = match &pass_plan.submission {
            PassSubmission::PageSet {
                page_set,
                reverse_output,
            } => {
                pass_options.page_range = None;
                pass_options.page_set = *page_set;
                (None, *reverse_output)
            }
            PassSubmission::ExplicitPages {
                pages,
                reverse_output,
            } => (Some(pages.clone()), *reverse_output),
        };
        let submission = submit_to_cups(
            backend,
            path,
            &pass_options,
            title,
            cancel,
            lp_timeout,
            explicit_pages.as_deref(),
            reverse_output,
            job_sink,
        )?;
        (submission, PrintPathKind::DirectToCups)
    };

    let next_step = match pass {
        ManualPassKind::Front if plan.needs_flip() => {
            tr(" When it finishes printing, flip the whole stack (without shuffling it), put it back in the tray and send the back pass.")
        }
        ManualPassKind::Front => tr(" It is a single sheet, with no back to flip."),
        ManualPassKind::Back => {
            tr(" Check the first sheet: the back must line up with its front.")
        }
    };
    Ok(PrintOutcome {
        message: format!(
            "{}{next_step}",
            queued_message(
                &match pass {
                    ManualPassKind::Front => tr("Front pass sent."),
                    ManualPassKind::Back => tr("Back pass sent."),
                },
                options.printer.as_deref(),
                submission.job_id.as_deref(),
            )
        ),
        cups_job_id: submission.job_id,
        printer: options.printer.clone(),
        manual_pass: Some(pass),
        path: path_kind,
    })
}

/// Mensagem de "enviado" honesta: está na fila da impressora X,
/// enviado não quer dizer impresso.
fn queued_message(prefix: &str, printer: Option<&str>, _job_id: Option<&str>) -> String {
    match printer {
        Some(printer) => trf("{prefix} It is waiting to print on printer {printer}. Sent does not mean printed: check the paper at the printer.", &[("prefix", prefix.to_string()), ("printer", printer.to_string())]),
        None => trf("{prefix} It is waiting to print on the default printer. Sent does not mean printed: check the paper at the printer.", &[("prefix", prefix.to_string())]),
    }
}

/// Trabalho entregue ao CUPS.
struct CupsSubmission {
    /// Identificador do trabalho, quando o `lp` o informou.
    job_id: Option<String>,
}

/// Envia o arquivo ao CUPS com o `lp`, com idioma forçado
/// (`LC_ALL=C`) para ler o identificador do trabalho sem depender da
/// tradução do sistema — o nome da impressora não muda com o idioma.
/// O identificador é guardado em `job_sink` assim que o `lp`
/// retorna, para o cancelamento alcançar o trabalho na fila.
#[allow(clippy::too_many_arguments)]
fn submit_to_cups(
    backend: &PrintBackend,
    path: &Path,
    options: &PrintOptions,
    job_title: &str,
    cancel: &AtomicBool,
    lp_timeout: Duration,
    explicit_pages: Option<&[u32]>,
    reverse_output: bool,
    job_sink: &Arc<Mutex<Option<String>>>,
) -> Result<CupsSubmission, PrintFailure> {
    let lp = backend.lp.clone().ok_or_else(|| {
        PrintFailure::new(PrintErrorKind::Cups, PrintBackend::unavailable_message())
    })?;
    let args = crate::print_args::lp_arguments_with(
        options,
        path,
        job_title,
        explicit_pages,
        reverse_output,
    );
    let mut command = Command::new(lp);
    command.args(&args).env("LC_ALL", "C").env("LANG", "C");
    let output = run_command_with_timeout(&mut command, lp_timeout, cancel).map_err(|error| {
        match error {
            CommandRunError::Cancelled => {
                PrintFailure::new(PrintErrorKind::Cancelled, error.message())
            }
            CommandRunError::Timeout(_) => {
                // Matar o cliente não desfaz um trabalho que o servidor
                // já aceitou: avisar para não imprimir em dobro.
                PrintFailure::new(
                    PrintErrorKind::Cups,
                    tr("Printing took too long to answer. It may still print; check the printer before printing again so it does not come out twice."),
                )
            }
            CommandRunError::Message(_) => PrintFailure::new(
                PrintErrorKind::Cups,
                tr("Could not send to the printer. Check that it is on, has paper and shows no error, and try again."),
            ),
        }
    })?;

    if output.status.success() {
        let job_id =
            crate::print_args::parse_lp_request_id(&String::from_utf8_lossy(&output.stdout));
        if let Some(job_id) = &job_id {
            *lock_string_slot(job_sink) = Some(job_id.clone());
        }
        Ok(CupsSubmission { job_id })
    } else {
        Err(PrintFailure::new(
            PrintErrorKind::Cups,
            crate::print_args::translate_lp_error(
                &String::from_utf8_lossy(&output.stderr),
                options.printer.as_deref(),
            ),
        ))
    }
}
/// Dimensões efetivas da página depois da rotação pedida: 90° e 270°
/// trocam largura e altura; 0° e 180° mantêm.
fn rotated_size(width: f64, height: f64, rotation: i32) -> (f64, f64) {
    match rotation.rem_euclid(180) {
        90 => (height, width),
        _ => (width, height),
    }
}

/// O que a renderização local produziu, para o envio ao CUPS repetir
/// a orientação da folha composta explicitamente.
#[derive(Debug)]
pub(crate) struct RenderedInfo {
    /// Folhas compostas no arquivo gerado.
    pub(crate) sheets: u32,
    /// `Some(true)` se todas as folhas são paisagem, `Some(false)` se
    /// todas são retrato, `None` se há mistura (automática com
    /// páginas de tamanhos variados).
    pub(crate) uniform_landscape: Option<bool>,
}

/// Renderiza as páginas pedidas num PDF novo (fallback raster).
///
/// A composição roda no serviço Poppler, uma folha por fatia: a
/// página que a pessoa está olhando passa na frente entre folhas. O
/// cancelamento e o tempo limite são verificados entre as folhas.
pub(crate) fn render_for_printing(
    source: &Path,
    destination: &Path,
    options: &PrintOptions,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Result<RenderedInfo, String> {
    let options = options.normalized();
    let info = inspect_pdf(source)?;
    let selected = crate::print_plan::selected_pages(
        info.page_count.max(0) as u32,
        options.page_range,
        options.page_set,
    )?;
    // Lados da fonte única: N-up em sequência ou imposição do
    // livreto; branco vira -1 e a célula fica vazia.
    let sheets: Vec<Vec<i32>> = crate::print_plan::composed_sheets(&options, &selected)
        .into_iter()
        .map(|sheet| {
            sheet
                .into_iter()
                .map(|page| page.map(|page| page as i32 - 1).unwrap_or(-1))
                .collect()
        })
        .collect();
    render_sheets(source, destination, &options, &sheets, cancel, deadline)
}

/// Renderiza folhas compostas explícitas (cada folha lista as
/// páginas 0-based que a compõem, na ordem de impressão).
///
/// É o caminho da passada do frente e verso manual com N-up: as
/// folhas do verso vêm em ordem reversa e a última folha composta
/// pode ter menos páginas que a grade — agrupar a lista plana de
/// páginas desalinharia as células.
///
/// A composição roda no serviço Poppler, uma folha por fatia: entre
/// folhas, a página que a pessoa está olhando passa na frente. Quem
/// chama espera o fim (thread de impressão) e o cancelamento dela é
/// espelhado para o trabalho na fila.
fn render_sheets(
    source: &Path,
    destination: &Path,
    options: &PrintOptions,
    sheets: &[Vec<i32>],
    cancel: &AtomicBool,
    deadline: Instant,
) -> Result<RenderedInfo, String> {
    let options = options.normalized();
    if sheets.is_empty()
        || sheets
            .iter()
            .all(|sheet| sheet.iter().all(|page| *page < 0))
    {
        return Err(tr("The PDF contains no printable pages."));
    }
    let job = crate::service_work::PrintSheetsJob {
        source: source.to_path_buf(),
        destination: destination.to_path_buf(),
        options,
        sheets: sheets.to_vec(),
        cancel: Arc::new(AtomicBool::new(cancel.load(Ordering::Relaxed))),
        deadline,
        reply: None,
        next_sheet: 0,
        surface: None,
        uniform_landscape: None,
        mixed: false,
    };
    crate::poppler_service::PopplerService::global().print_sheets_blocking(job, cancel)
}

/// Uma folha da composição, na thread do serviço (dona do documento).
/// Devolve `true` se ainda há folhas (continuação na fila).
pub(crate) fn print_sheets_slice(
    document: &Document,
    job: &mut crate::service_work::PrintSheetsJob,
) -> Result<bool, String> {
    let options = &job.options;
    let sheet_pages = job
        .sheets
        .get(job.next_sheet)
        .ok_or_else(|| tr("The PDF contains no printable pages."))?
        .clone();
    let first_page = sheet_pages
        .iter()
        .copied()
        .find(|page| *page >= 0)
        .ok_or_else(|| tr("The PDF contains no printable pages."))?;
    let (first_width, first_height) = {
        let page = document.page(first_page).ok_or_else(|| {
            trf(
                "Could not load page {page}.",
                &[("page", (first_page + 1).to_string())],
            )
        })?;
        page.size()
    };
    // A orientação automática segue a página como ela será impressa
    // (já rodada), não o tamanho cru do PDF. A geometria é a mesma
    // da pré-visualização (`print_plan::sheet_geometry`), inclusive
    // a folha girada do N-up e a última folha na mesma grade.
    let (first_width, first_height) = rotated_size(first_width, first_height, options.rotation);
    let geometry = sheet_geometry(options, first_width, first_height);
    let landscape = geometry.sheet_width > geometry.sheet_height;
    match job.uniform_landscape {
        None => job.uniform_landscape = Some(landscape),
        Some(previous) if previous != landscape => job.mixed = true,
        _ => {}
    }
    if let Some(surface) = job.surface.as_mut() {
        surface
            .set_size(geometry.sheet_width, geometry.sheet_height)
            .map_err(|error| cairo_error_message(&error))?;
    } else {
        job.surface = Some(
            PdfSurface::new(
                geometry.sheet_width,
                geometry.sheet_height,
                &job.destination,
            )
            .map_err(|error| cairo_error_message(&error))?,
        );
    }
    let surface = job
        .surface
        .as_ref()
        .ok_or_else(|| tr("Could not initialize the print surface."))?;
    let context = Context::new(surface).map_err(|error| cairo_error_message(&error))?;
    draw_sheet(
        &context,
        document,
        &sheet_pages,
        &geometry,
        options,
        &job.cancel,
        None,
        &[],
    )?;
    context
        .show_page()
        .map_err(|error| cairo_error_message(&error))?;
    drop(context);
    job.next_sheet += 1;
    if job.next_sheet < job.sheets.len() {
        return Ok(true);
    }
    let surface = job
        .surface
        .take()
        .ok_or_else(|| tr("The PDF contains no printable pages."))?;
    surface.finish();
    surface
        .status()
        .map_err(|error| cairo_error_message(&error))?;
    Ok(false)
}

/// Desenha uma folha (uma ou várias páginas) no contexto dado.
///
/// Usado tanto pelo fallback raster (superfície PDF) quanto pela
/// pré-visualização (superfície de imagem), com a mesma geometria:
/// a última folha usa a mesma grade das outras, nunca tamanho cheio.
/// `preview_scale` é a escala da pré-visualização (pontos da folha
/// para pixels exibidos); `None` é a impressão de verdade. Só muda
/// a resolução do raster em cinza: geometria e cinza visíveis são
/// os mesmos, o custo acompanha o tamanho exibido.
#[allow(clippy::too_many_arguments)]
fn draw_sheet(
    context: &Context,
    document: &Document,
    pages: &[i32],
    geometry: &SheetGeometry,
    options: &PrintOptions,
    cancel: &AtomicBool,
    preview_scale: Option<f64>,
    cached: &[crate::engine::CachedRaster],
) -> Result<(), String> {
    // A área da impressora não entra aqui: é camada por
    // cima da prévia pronta no diálogo (tracejado + branco
    // fora), para ligar o checkbox sem renderizar de novo.
    let drawn = (|| {
        for (index, &page_index) in pages.iter().enumerate() {
            if page_index < 0 {
                continue; // branco do livreto: célula vazia
            }
            let cell = geometry
                .cells
                .get(index)
                .ok_or_else(|| tr("Sheet with too many pages for the chosen grid."))?;
            draw_page_cell(
                context,
                document,
                page_index,
                (cell.x, cell.y, cell.width, cell.height),
                options,
                cancel,
                preview_scale,
                cached,
            )?;
        }
        Ok::<(), String>(())
    })();
    drawn?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn draw_page_cell(
    context: &Context,
    document: &Document,
    page_index: i32,
    rect: (f64, f64, f64, f64),
    options: &PrintOptions,
    cancel: &AtomicBool,
    preview_scale: Option<f64>,
    cached: &[crate::engine::CachedRaster],
) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        return Err(tr("Printing cancelled by the user."));
    }
    // Roda na thread do serviço Poppler (dona do documento).
    let page = document.page(page_index).ok_or_else(|| {
        trf(
            "Could not load page {page}.",
            &[("page", (page_index + 1).to_string())],
        )
    })?;
    let (page_width, page_height) = page.size();
    if !page_width.is_finite()
        || !page_height.is_finite()
        || page_width <= 0.0
        || page_height <= 0.0
    {
        return Err(trf(
            "Page {page} has a size the program cannot use.",
            &[("page", (page_index + 1).to_string())],
        ));
    }
    draw_page_into_rect(
        context,
        &page,
        page_index,
        page_width,
        page_height,
        rect,
        options,
        preview_scale,
        cached,
    )
}

/// Desenha uma página dentro de um retângulo, com rotação, escala e cor.
///
/// A rotação gira o conteúdo ao redor do centro do retângulo. Com
/// várias páginas por folha, a escala é limitada ao ajuste na célula
/// (`print_plan::cell_scale`): a página nunca sai cortada no N-up.
#[allow(clippy::too_many_arguments)]
fn draw_page_into_rect(
    context: &Context,
    page: &poppler::Page,
    page_index: i32,
    page_width: f64,
    page_height: f64,
    rect: (f64, f64, f64, f64),
    options: &PrintOptions,
    preview_scale: Option<f64>,
    cached: &[crate::engine::CachedRaster],
) -> Result<(), String> {
    let (rect_x, rect_y, rect_width, rect_height) = rect;
    let rotation = options.rotation.rem_euclid(360);
    let (effective_width, effective_height) = if rotation == 90 || rotation == 270 {
        (page_height, page_width)
    } else {
        (page_width, page_height)
    };
    let fit_scale = (rect_width / effective_width).min(rect_height / effective_height);
    let scale = crate::print_plan::cell_scale(options.scale, fit_scale, options.pages_per_sheet);
    let draw_width = effective_width * scale;
    let draw_height = effective_height * scale;
    let offset_x = rect_x + (rect_width - draw_width) / 2.0;
    let offset_y = rect_y + (rect_height - draw_height) / 2.0;

    let _ = context.save();
    context.rectangle(rect_x, rect_y, rect_width, rect_height);
    context.clip();
    context.translate(offset_x + draw_width / 2.0, offset_y + draw_height / 2.0);
    context.rotate((rotation as f64).to_radians());
    context.scale(scale, scale);
    context.translate(-page_width / 2.0, -page_height / 2.0);
    // Prévia com raster guardado da tela: reduzir pixels prontos
    // em vez de decodificar a página de novo. Só sem anotações
    // (o render de impressão pode esconder o que o de tela
    // mostra), sem rotação da vista e com escala guardada
    // suficiente para o tamanho exibido. A impressão de verdade
    // nunca passa por aqui (preview_scale None, cached None).
    let reusable = preview_scale.and_then(|preview| {
        cached.iter().find(|raster| {
            raster.rotation == 0
                && raster.serves(page_index, 0, scale * preview)
                && !crate::engine::page_has_annotations(page)
        })
    });
    match (options.color, reusable) {
        (PrintColor::Color, Some(raster)) => {
            crate::pixel_buffer::paint_scaled_pixels(
                context,
                &raster.pixels,
                raster.width,
                raster.height,
                raster.stride,
                page_width,
                page_height,
            )?;
        }
        (PrintColor::Grayscale, Some(raster)) => {
            paint_raster_grayscale(context, raster, page_width, page_height)?;
        }
        (PrintColor::Color, None) => page.render_for_printing(context),
        (PrintColor::Grayscale, None) => paint_page_grayscale(
            context,
            page,
            page_width,
            page_height,
            // Na folha final, uma página reduzida precisa de menos
            // pixels. Mantém até 300 dpi no tamanho impresso.
            preview_scale
                .map(|preview| scale * preview)
                .or_else(|| (scale < 1.0).then_some(scale * GRAYSCALE_DPI / 72.0)),
        )?,
    }
    // Marcas de texto sobre a página já desenhada, nas mesmas
    // coordenadas sem rotação dela: a transformação acima
    // (célula do N-up/livreto, escala, margem, rotação do
    // diálogo) leva página e marcas juntas, então a marca fica
    // sobre o trecho em qualquer composição. Vista espelhada
    // imprime o original (o diálogo avisa) e a marca acompanha
    // o texto original. Em cinza, a marca vira o cinza da cor.
    if options.print_marks {
        for mark in options
            .marks
            .iter()
            .filter(|mark| mark.page_index == page_index)
        {
            let (r, g, b, a) = mark.rgba;
            let (r, g, b) = if options.color == PrintColor::Grayscale {
                let luma = 0.299 * r + 0.587 * g + 0.114 * b;
                (luma, luma, luma)
            } else {
                (r, g, b)
            };
            context.set_source_rgba(f64::from(r), f64::from(g), f64::from(b), f64::from(a));
            context.rectangle(mark.rect.0, mark.rect.1, mark.rect.2, mark.rect.3);
            let _ = context.fill();
        }
    }
    // Anotações sobre a página, nas mesmas coordenadas sem
    // rotação: balão amarelo no ponto e texto ao lado, em
    // caixa clara presa aos limites da página. Em cinza, o
    // amarelo vira o cinza dele.
    if options.print_notes {
        for note in options
            .notes
            .iter()
            .filter(|note| note.page_index == page_index)
        {
            paint_print_note(context, note, page_width, page_height, options.color);
        }
    }
    let _ = context.restore();
    Ok(())
}

/// Balão + texto de uma anotação na folha composta. Texto
/// quebra em linhas de até ~170 pt, no máximo 8 linhas.
fn paint_print_note(
    context: &cairo::Context,
    note: &PrintNote,
    page_width: f64,
    page_height: f64,
    color: PrintColor,
) {
    let gray = color == PrintColor::Grayscale;
    let (br, bg, bb) = if gray {
        (0.92, 0.92, 0.92)
    } else {
        (1.0, 0.95, 0.75)
    };
    context.select_font_face("Sans", cairo::FontSlant::Normal, cairo::FontWeight::Normal);
    context.set_font_size(9.0);
    let max_width = 170.0_f64.min((page_width - 24.0).max(60.0));
    let mut lines: Vec<String> = Vec::new();
    for paragraph in note.text.lines() {
        let mut line = String::new();
        for word in paragraph.split_whitespace() {
            let candidate = if line.is_empty() {
                word.to_string()
            } else {
                format!("{line} {word}")
            };
            let width = context
                .text_extents(&candidate)
                .map(|extents| extents.width())
                .unwrap_or(max_width);
            if width > max_width && !line.is_empty() {
                lines.push(std::mem::take(&mut line));
                line = word.to_string();
            } else {
                line = candidate;
            }
            if lines.len() >= 8 {
                break;
            }
        }
        if !line.is_empty() && lines.len() < 8 {
            lines.push(line);
        }
        if lines.len() >= 8 {
            break;
        }
    }
    if lines.is_empty() {
        return;
    }
    let text_width = lines
        .iter()
        .map(|line| {
            context
                .text_extents(line)
                .map(|extents| extents.width())
                .unwrap_or(0.0)
        })
        .fold(0.0_f64, f64::max);
    let box_width = text_width + 12.0;
    let box_height = lines.len() as f64 * 11.5 + 10.0;
    // Caixa à direita do ponto; sem espaço, à esquerda; sempre
    // dentro da página.
    let mut box_x = note.x + 14.0;
    if box_x + box_width > page_width - 6.0 {
        box_x = note.x - box_width - 6.0;
    }
    box_x = box_x.clamp(6.0, (page_width - box_width - 6.0).max(6.0));
    let box_y = (note.y - 12.0).clamp(6.0, (page_height - box_height - 6.0).max(6.0));
    context.set_source_rgba(br, bg, bb, 0.95);
    context.rectangle(box_x, box_y, box_width, box_height);
    let _ = context.fill_preserve();
    context.set_source_rgba(0.35, 0.28, 0.05, 0.9);
    context.set_line_width(0.8);
    let _ = context.stroke();
    context.set_source_rgba(0.12, 0.12, 0.12, 1.0);
    for (index, line) in lines.iter().enumerate() {
        context.move_to(box_x + 6.0, box_y + 14.0 + index as f64 * 11.5);
        let _ = context.show_text(line);
    }
    // Balãozinho no ponto anotado.
    context.set_source_rgba(
        if gray { 0.85 } else { 1.0 },
        if gray { 0.85 } else { 0.87 },
        if gray { 0.85 } else { 0.30 },
        1.0,
    );
    context.rectangle(note.x + 1.0, note.y - 11.0, 12.0, 10.0);
    let _ = context.fill_preserve();
    context.set_source_rgba(0.35, 0.28, 0.05, 0.9);
    let _ = context.stroke();
}

/// Tamanho do raster em cinza de uma página. Impressão
/// (`preview_factor` None): 300 dpi, teto de 4096 px no lado maior
/// — exatamente como sempre, o papel não muda. Prévia: o tamanho
/// em que a página aparece na tela (fator pontos -> pixels
/// exibidos), nunca maior que o raster de impressão: prévia de
/// 480 px não rasteriza 16 páginas a 300 dpi para mostrar
/// miniaturas de 80 px.
fn grayscale_raster_size(
    page_width: f64,
    page_height: f64,
    preview_factor: Option<f64>,
) -> (i32, i32) {
    let pixels_per_point = GRAYSCALE_DPI / 72.0;
    let mut width_px = (page_width * pixels_per_point).ceil() as i32;
    let mut height_px = (page_height * pixels_per_point).ceil() as i32;
    if width_px > GRAYSCALE_MAX_SIDE_PX || height_px > GRAYSCALE_MAX_SIDE_PX {
        let shrink = GRAYSCALE_MAX_SIDE_PX as f64 / width_px.max(height_px) as f64;
        width_px = (width_px as f64 * shrink).max(1.0) as i32;
        height_px = (height_px as f64 * shrink).max(1.0) as i32;
    }
    if let Some(factor) = preview_factor {
        if factor.is_finite() && factor > 0.0 {
            width_px = width_px.min((page_width * factor).ceil().max(1.0) as i32);
            height_px = height_px.min((page_height * factor).ceil().max(1.0) as i32);
        }
    }
    (width_px.max(1), height_px.max(1))
}

/// Renderiza a página em cinza: rasteriza num `ImageSurface`, converte
/// os pixels para luminância e pinta o resultado no contexto atual.
///
/// O `ImageSurface` cobre exatamente a página em unidades de usuário
/// (a transformação de rotação/escala já foi aplicada pelo chamador).
/// Fundo branco antes de desenhar (página com transparência sai como
/// na prévia, não mais escura) e `render_for_printing` como no
/// caminho em cor (anotação que não deve imprimir não aparece).
/// Cinza da prévia a partir do raster guardado: pinta reduzido
/// numa superfície do tamanho exibido e converte a luminância,
/// sem re-renderizar a página.
fn paint_raster_grayscale(
    context: &Context,
    raster: &crate::engine::CachedRaster,
    page_width: f64,
    page_height: f64,
) -> Result<(), String> {
    let width_px = raster.width.clamp(1, 1024);
    let height_px = ((f64::from(raster.height) * f64::from(width_px) / f64::from(raster.width))
        .round() as i32)
        .max(1);
    let (stride, mut pixels) = crate::pixel_buffer::downscale_pixels(
        &raster.pixels,
        raster.width,
        raster.height,
        raster.stride,
        width_px,
        height_px,
    )?;
    for row in pixels.chunks_mut(stride as usize).take(height_px as usize) {
        for pixel in row.as_chunks_mut::<4>().0 {
            let luma = grayscale_luma(pixel[2], pixel[1], pixel[0]);
            pixel[0] = luma;
            pixel[1] = luma;
            pixel[2] = luma;
        }
    }
    crate::pixel_buffer::paint_scaled_pixels(
        context,
        &pixels,
        width_px,
        height_px,
        stride,
        page_width,
        page_height,
    )
}

fn paint_page_grayscale(
    context: &Context,
    page: &poppler::Page,
    page_width: f64,
    page_height: f64,
    preview_factor: Option<f64>,
) -> Result<(), String> {
    let (width_px, height_px) = grayscale_raster_size(page_width, page_height, preview_factor);
    let mut image = ImageSurface::create(Format::ARgb32, width_px.max(1), height_px.max(1))
        .map_err(|error| cairo_error_message(&error))?;
    {
        let image_context = Context::new(&image).map_err(|error| cairo_error_message(&error))?;
        image_context.set_source_rgb(1.0, 1.0, 1.0);
        image_context
            .paint()
            .map_err(|error| cairo_error_message(&error))?;
        image_context.scale(width_px as f64 / page_width, height_px as f64 / page_height);
        page.render_for_printing(&image_context);
    }
    convert_image_to_grayscale(&mut image)?;
    let _ = context.save();
    context.scale(page_width / width_px as f64, page_height / height_px as f64);
    context
        .set_source_surface(&image, 0.0, 0.0)
        .map_err(|error| cairo_error_message(&error))?;
    context
        .paint()
        .map_err(|error| cairo_error_message(&error))?;
    let _ = context.restore();
    Ok(())
}

/// Luminância BT.601 arredondada, sem ponto flutuante por pixel.
fn grayscale_luma(red: u8, green: u8, blue: u8) -> u8 {
    ((299 * u32::from(red) + 587 * u32::from(green) + 114 * u32::from(blue) + 500) / 1000) as u8
}

/// Converte os pixels de um `ImageSurface` ARGB32 para escala de cinza.
///
/// Os dados são BGRA pré-multiplicados em little-endian (x86_64/aarch64):
/// a luminância BT.601 é aplicada aos três canais, mantendo o alfa.
fn convert_image_to_grayscale(image: &mut ImageSurface) -> Result<(), String> {
    let stride = image.stride() as usize;
    let height = image.height() as usize;
    let mut data = image.data().map_err(|error| cairo_error_message(&error))?;
    for row in data.chunks_mut(stride).take(height) {
        for pixel in row.as_chunks_mut::<4>().0 {
            let luma = grayscale_luma(pixel[2], pixel[1], pixel[0]);
            pixel[0] = luma;
            pixel[1] = luma;
            pixel[2] = luma;
        }
    }
    Ok(())
}

/// Uma folha renderizada para pré-visualização, em pixels BGRA
/// pré-multiplicados (o formato ARGB32 do Cairo em little-endian).
#[derive(Debug)]
pub struct PreviewImage {
    pub width: i32,
    pub height: i32,
    pub stride: usize,
    pub pixels: Vec<u8>,
}

/// Renderiza a primeira folha da impressão numa imagem em memória.
#[cfg(test)] // só teste: o diálogo usa a versão por folha
pub fn render_print_preview(
    source: &Path,
    options: &PrintOptions,
    max_dimension_px: u32,
) -> Result<PreviewImage, String> {
    render_print_preview_sheet(source, options, 0, max_dimension_px)
}

/// Renderiza uma folha da impressão (0-based) numa imagem em
/// memória, com a mesma geometria da impressão de verdade —
/// inclusive a última folha do N-up na mesma grade. O total de
/// folhas vem de `print_summary(...).composed_sheets_per_copy`.
/// Folha fora do trabalho é erro claro, para a interface mostrar em
/// vez de manter uma prévia velha na tela.
///
/// A imagem volta pronta para virar textura do GTK (`MemoryTexture`
/// com o formato `B8g8r8a8Premultiplied`).
#[cfg(test)] // só teste: produção pede a prévia pelo serviço com dono/geração
pub fn render_print_preview_sheet(
    source: &Path,
    options: &PrintOptions,
    sheet_index: u32,
    max_dimension_px: u32,
) -> Result<PreviewImage, String> {
    crate::poppler_service::PopplerService::global().print_preview_blocking(
        source,
        options.clone(),
        sheet_index,
        max_dimension_px,
    )
}

/// Pede a prévia de uma folha sem bloquear quem chama (o diálogo):
/// dono + geração coalescem na fila do serviço — mudança de
/// controle cancela a prévia velha ainda enfileirada, e o envio/
/// inspeção (prioridade maior) passa na frente da prévia. A
/// resposta acorda a interface pelo acorde.
pub fn request_print_preview(
    owner: u64,
    generation: u64,
    source: &Path,
    options: &PrintOptions,
    sheet_index: u32,
    max_dimension_px: u32,
    wake: crate::ui_dispatch::WakeFn,
) -> std::sync::mpsc::Receiver<Result<PreviewImage, String>> {
    crate::poppler_service::PopplerService::global().print_preview_async(
        owner,
        generation,
        source,
        options.clone(),
        sheet_index,
        max_dimension_px,
        wake,
    )
}

/// Cancela as prévias enfileiradas deste diálogo (fechou o diálogo
/// ou clicou Imprimir: prévia que ninguém quer não segura o envio).
pub fn cancel_print_previews(owner: u64) {
    crate::poppler_service::PopplerService::global().cancel_print_previews(owner);
}

/// Uma folha da prévia, na thread do serviço, com a mesma geometria
/// da impressão de verdade — inclusive a última folha do N-up na
/// mesma grade.
pub(crate) fn preview_sheet(
    document: &Document,
    page_count: i32,
    options: &PrintOptions,
    sheet_index: u32,
    max_dimension_px: u32,
    cached: &[crate::engine::CachedRaster],
) -> Result<PreviewImage, String> {
    let options = options.normalized();
    if page_count <= 0 {
        return Err(tr("The PDF contains no printable pages."));
    }
    let selected = crate::print_plan::selected_pages(
        page_count.max(0) as u32,
        options.page_range,
        options.page_set,
    )?;
    // Só a folha pedida: compor todas as folhas de um documento
    // grande para mostrar uma atrasava a prévia.
    let total_sheets = crate::print_plan::composed_sheet_count(&options, selected.len());
    let sheet_pages: Vec<i32> =
        crate::print_plan::composed_sheet(&options, &selected, sheet_index as usize)
            .ok_or_else(|| {
                trf(
                    "Sheet {sheet} does not exist in this printing of {total} sheet(s).",
                    &[
                        ("sheet", (sheet_index + 1).to_string()),
                        ("total", total_sheets.to_string()),
                    ],
                )
            })?
            .into_iter()
            .map(|page| page.map(|page| page as i32 - 1).unwrap_or(-1))
            .collect();
    let first_page = sheet_pages
        .iter()
        .copied()
        .find(|page| *page >= 0)
        .ok_or_else(|| tr("Could not load the first page of the sheet."))?;
    let (first_width, first_height) = {
        let page = document
            .page(first_page)
            .ok_or_else(|| tr("Could not load the first page of the sheet."))?;
        page.size()
    };
    let (first_width, first_height) = rotated_size(first_width, first_height, options.rotation);
    let geometry = sheet_geometry(&options, first_width, first_height);
    let scale =
        (f64::from(max_dimension_px) / geometry.sheet_width.max(geometry.sheet_height)).min(2.0);
    let width_px = (geometry.sheet_width * scale).ceil().max(1.0) as i32;
    let height_px = (geometry.sheet_height * scale).ceil().max(1.0) as i32;
    // Direto no vetor entregue, sem cópia da superfície no fim; o
    // cinza rasteriza no tamanho exibido (preview_scale), não a
    // 300 dpi por página.
    let (stride, pixels) = crate::pixel_buffer::render_to_pixels(width_px, height_px, |context| {
        context.set_source_rgb(1.0, 1.0, 1.0);
        context
            .paint()
            .map_err(|error| cairo_error_message(&error))?;
        context.scale(scale, scale);
        draw_sheet(
            context,
            document,
            &sheet_pages,
            &geometry,
            &options,
            &AtomicBool::new(false),
            Some(scale),
            cached,
        )
    })?;
    let (width, height, stride) = (width_px, height_px, stride as usize);
    Ok(PreviewImage {
        width,
        height,
        stride,
        pixels,
    })
}

#[cfg(test)]
mod tests {
    use super::{
        expand_print_pages, is_same_file, list_printers, lp_arguments, merge_printer_names,
        needs_raster, orientation_requested_value, parse_lpstat_names, parse_lpstat_printers,
        print_to_file, print_to_file_is_plain_copy, render_for_printing, render_print_preview,
        run_command_with_timeout, sheet_grid, DiscoveryError, Duplex, ManualPassKind, PageSet,
        PaperSize, PreviewImage, PrintBackend, PrintColor, PrintMark, PrintNote, PrintOptions,
        PrintOrientation, PrintPathKind, PrintScale, PrintService, PrinterDiscoveryCache,
        PrinterInfo, TemporaryPdf, DEFAULT_JOB_TIMEOUT, DEFAULT_LP_TIMEOUT, MAX_QUEUED_PRINT_JOBS,
        PRINTER_CACHE_TTL,
    };
    use cairo::{Context, PdfSurface};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::thread;
    use std::time::{Duration, Instant};

    #[test]
    fn grayscale_preview_raster_follows_the_displayed_size() {
        // Impressão: A4 a 300 dpi, como sempre.
        assert_eq!(
            super::grayscale_raster_size(595.0, 842.0, None),
            (2480, 3509)
        );
        // Prévia 16/folha exibida a ~80 px por página: o raster
        // acompanha o exibido, não os 300 dpi da impressão.
        let (width, height) = super::grayscale_raster_size(595.0, 842.0, Some(80.0 / 595.0));
        assert_eq!((width, height), (80, 114));
        // Prévia nunca rasteriza maior que a impressão.
        assert_eq!(
            super::grayscale_raster_size(595.0, 842.0, Some(100.0)),
            (2480, 3509)
        );
        // Página gigante na impressão continua no teto de 4096.
        let (width, height) = super::grayscale_raster_size(100_000.0, 100_000.0, None);
        assert!(width <= 4096 && height <= 4096);
    }

    #[test]
    fn reduced_grayscale_pages_use_output_resolution() {
        let full = super::grayscale_raster_size(595.0, 842.0, None);
        let half =
            super::grayscale_raster_size(595.0, 842.0, Some(0.5 * super::GRAYSCALE_DPI / 72.0));
        assert_eq!(half, (1240, 1755));
        assert!(i64::from(half.0) * i64::from(half.1) < i64::from(full.0) * i64::from(full.1));
    }

    #[test]
    fn grayscale_luminance_preserves_neutrals() {
        for value in 0..=255 {
            assert_eq!(super::grayscale_luma(value, value, value), value);
        }
        assert_eq!(super::grayscale_luma(255, 0, 0), 76);
        assert_eq!(super::grayscale_luma(0, 255, 0), 150);
        assert_eq!(super::grayscale_luma(0, 0, 255), 29);
    }

    #[test]
    fn temporary_pdfs_have_unique_private_directories() {
        let temporaries: Vec<_> = (0..64)
            .map(|_| TemporaryPdf::create().expect("reserve temporary directory"))
            .collect();
        let directories: std::collections::HashSet<_> =
            temporaries.iter().map(|pdf| &pdf.1).collect();
        assert_eq!(directories.len(), temporaries.len());
        for pdf in &temporaries {
            assert_eq!(pdf.0.parent(), Some(pdf.1.as_path()));
            assert!(pdf.1.is_dir());
            assert!(!pdf.0.exists());
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = std::fs::metadata(&pdf.1)
                    .expect("directory metadata")
                    .permissions()
                    .mode();
                assert_eq!(mode & 0o777, 0o700);
            }
        }
    }

    #[test]
    fn temporary_pdf_cleans_file_and_directory_on_drop() {
        let temporary = TemporaryPdf::create().expect("reserve temporary directory");
        let path = temporary.0.clone();
        let directory = temporary.1.clone();
        std::fs::write(&path, b"partial PDF").expect("write temporary file");
        drop(temporary);
        assert!(!path.exists());
        assert!(!directory.exists());
    }

    #[test]
    fn temporary_pdf_cleans_directory_on_error_and_unwind() {
        let mut directory = PathBuf::new();
        let result: std::io::Result<()> = (|| {
            let temporary = TemporaryPdf::create()?;
            directory = temporary.1.clone();
            Err(std::io::Error::other("render failed"))
        })();
        assert!(result.is_err());
        assert!(!directory.exists());

        let temporary = TemporaryPdf::create().expect("reserve temporary directory");
        let path = temporary.0.clone();
        let directory = temporary.1.clone();
        let result = std::panic::catch_unwind(move || {
            let _temporary = temporary;
            std::fs::write(&path, b"partial PDF").expect("write temporary file");
            panic!("render failed");
        });
        assert!(result.is_err());
        assert!(!directory.exists());
    }

    #[test]
    fn temporary_pdf_creation_propagates_io_errors() {
        let parent = TemporaryPdf::create().expect("reserve parent directory");
        // A regular file cannot be used as a parent directory.
        std::fs::write(&parent.0, b"not a directory").expect("write parent file");
        assert!(TemporaryPdf::create_in(&parent.0).is_err());
    }

    struct PdfFixture(TemporaryPdf);

    impl PdfFixture {
        fn create() -> Self {
            let path = TemporaryPdf::create().expect("reserve source PDF directory");
            let surface = PdfSurface::new(612.0, 792.0, &path.0).expect("create source PDF");
            for (page, (width, height)) in [(612.0, 792.0), (420.0, 600.0), (300.0, 500.0)]
                .into_iter()
                .enumerate()
            {
                if page > 0 {
                    surface
                        .set_size(width, height)
                        .expect("set source page size");
                }
                let context = Context::new(&surface).expect("create source PDF context");
                context.move_to(40.0, 60.0);
                context
                    .show_text(&format!("Printable page {page}"))
                    .expect("draw source page");
                context.show_page().expect("finish source page");
            }
            surface.finish();
            Self(path)
        }
    }

    fn render_deadline() -> Instant {
        Instant::now() + Duration::from_secs(120)
    }

    /// O PDF gerado, conferido pelo serviço Poppler (a thread dona):
    /// número de páginas e tamanho de cada folha.
    struct RenderedDoc {
        sizes: Vec<(f64, f64)>,
    }

    struct RenderedPage((f64, f64));

    impl RenderedPage {
        fn size(&self) -> (f64, f64) {
            self.0
        }
    }

    impl RenderedDoc {
        fn n_pages(&self) -> i32 {
            self.sizes.len() as i32
        }

        fn page(&self, index: i32) -> Option<RenderedPage> {
            self.sizes.get(index as usize).copied().map(RenderedPage)
        }
    }

    fn open_rendered(path: &Path) -> (RenderedDoc, ()) {
        let sizes = crate::poppler_service::PopplerService::global()
            .page_sizes_blocking(path)
            .expect("open rendered PDF");
        (RenderedDoc { sizes }, ())
    }

    #[test]
    fn fallback_preserves_all_pages_in_a_bounded_page_by_page_pass() {
        let source = PdfFixture::create();
        let destination = TemporaryPdf::create().expect("reserve destination PDF directory");

        render_for_printing(
            &source.0 .0,
            &destination.0,
            &PrintOptions::default(),
            &AtomicBool::new(false),
            render_deadline(),
        )
        .expect("render print fallback");

        let (document, _guard) = open_rendered(&destination.0);
        assert_eq!(document.n_pages(), 3);
        // Com as opções padrão (papel A4, orientação automática), todas
        // as folhas saem em A4 retrato: o papel escolhido manda no
        // tamanho da folha, e o conteúdo da página é ajustado a ele.
        for index in 0..3 {
            assert_eq!(
                document.page(index).expect("rendered page").size(),
                (595.0, 842.0)
            );
        }
    }

    #[test]
    fn fallback_applies_requested_scale_once_and_respects_page_range() {
        let source = PdfFixture::create();
        let destination = TemporaryPdf::create().expect("reserve destination PDF directory");
        let options = PrintOptions {
            page_range: Some((2, 3)),
            scale: PrintScale::Percent(200),
            ..PrintOptions::default()
        };

        render_for_printing(
            &source.0 .0,
            &destination.0,
            &options,
            &AtomicBool::new(false),
            render_deadline(),
        )
        .expect("render scaled print fallback");

        let (document, _guard) = open_rendered(&destination.0);
        assert_eq!(document.n_pages(), 2);
        // A escala age sobre o conteúdo, não sobre a folha: as duas
        // folhas continuam em A4 (a escala aplicada à folha seria o
        // erro de aplicar a escala duas vezes).
        for index in 0..2 {
            assert_eq!(
                document.page(index).expect("selected page").size(),
                (595.0, 842.0)
            );
        }
    }

    #[test]
    fn fallback_respects_rotation_by_swapping_page_dimensions() {
        let source = PdfFixture::create();
        let destination = TemporaryPdf::create().expect("reserve destination PDF directory");
        let options = PrintOptions {
            page_range: Some((1, 1)),
            rotation: 90,
            orientation: PrintOrientation::Auto,
            ..PrintOptions::default()
        };

        render_for_printing(
            &source.0 .0,
            &destination.0,
            &options,
            &AtomicBool::new(false),
            render_deadline(),
        )
        .expect("render rotated print fallback");

        let (document, _guard) = open_rendered(&destination.0);
        assert_eq!(document.n_pages(), 1);
        // Página rodada 90° vira paisagem, e a orientação automática
        // segue a página rodada: a folha sai em A4 paisagem.
        assert_eq!(
            document.page(0).expect("rotated page").size(),
            (842.0, 595.0)
        );
    }

    #[test]
    fn fallback_applies_even_page_set() {
        let source = PdfFixture::create();
        let destination = TemporaryPdf::create().expect("reserve destination PDF directory");
        let options = PrintOptions {
            page_set: PageSet::Even,
            ..PrintOptions::default()
        };

        render_for_printing(
            &source.0 .0,
            &destination.0,
            &options,
            &AtomicBool::new(false),
            render_deadline(),
        )
        .expect("render even pages fallback");

        let (document, _guard) = open_rendered(&destination.0);
        assert_eq!(document.n_pages(), 1);
    }

    #[test]
    fn fallback_renders_two_pages_per_sheet_on_one_sheet() {
        let source = PdfFixture::create();
        let destination = TemporaryPdf::create().expect("reserve destination PDF directory");
        let options = PrintOptions {
            pages_per_sheet: 2,
            ..PrintOptions::default()
        };

        render_for_printing(
            &source.0 .0,
            &destination.0,
            &options,
            &AtomicBool::new(false),
            render_deadline(),
        )
        .expect("render two-up fallback");

        let (document, _guard) = open_rendered(&destination.0);
        assert_eq!(document.n_pages(), 2);
    }

    #[test]
    fn fallback_grayscale_produces_a_readable_pdf() {
        let source = PdfFixture::create();
        let destination = TemporaryPdf::create().expect("reserve destination PDF directory");
        let options = PrintOptions {
            color: PrintColor::Grayscale,
            ..PrintOptions::default()
        };

        render_for_printing(
            &source.0 .0,
            &destination.0,
            &options,
            &AtomicBool::new(false),
            render_deadline(),
        )
        .expect("render grayscale fallback");

        let (document, _guard) = open_rendered(&destination.0);
        assert_eq!(document.n_pages(), 3);
    }

    #[test]
    fn fallback_cancelled_before_start_returns_a_clear_error() {
        let source = PdfFixture::create();
        let destination = TemporaryPdf::create().expect("reserve destination PDF directory");
        let cancel = AtomicBool::new(true);

        let error = render_for_printing(
            &source.0 .0,
            &destination.0,
            &PrintOptions::default(),
            &cancel,
            render_deadline(),
        )
        .expect_err("cancelled render must fail");

        assert!(error.contains("cancelled"), "unexpected error: {error}");
    }

    #[test]
    fn printing_a_missing_file_returns_a_clear_error() {
        let missing = TemporaryPdf::create().expect("reserve missing input directory");
        let error = super::print_pdf(
            &PrintBackend::detect(),
            &missing.0,
            &PrintOptions::default(),
            &AtomicBool::new(false),
            render_deadline(),
            DEFAULT_LP_TIMEOUT,
            &std::sync::Arc::new(std::sync::Mutex::new(None)),
        )
        .expect_err("missing input must fail");

        assert!(
            error.message.contains("is not a readable local PDF file"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn lp_arguments_map_modes_to_cups_options() {
        let options = PrintOptions {
            printer: Some("Escritorio".to_string()),
            page_range: Some((2, 5)),
            page_set: PageSet::Even,
            copies: 3,
            collate: true,
            duplex: Duplex::LongEdge,
            orientation: PrintOrientation::Landscape,
            rotation: 0,
            scale: PrintScale::Percent(80),
            paper: PaperSize {
                name: std::borrow::Cow::Borrowed("A4"),
                media: std::borrow::Cow::Borrowed("A4"),
                width_points: 595.0,
                height_points: 842.0,
            },
            ..PrintOptions::default()
        };
        let args = lp_arguments(&options, Path::new("/tmp/doc.pdf"), "doc.pdf");
        let joined = args.join(" ");
        assert!(joined.contains("-d Escritorio"), "{joined}");
        assert!(joined.contains("-P 2-5"), "{joined}");
        assert!(joined.contains("page-set=even"), "{joined}");
        assert!(joined.contains("-n 3"), "{joined}");
        assert!(joined.contains("Collate=True"), "{joined}");
        assert!(joined.contains("sides=two-sided-long-edge"), "{joined}");
        assert!(joined.contains("orientation-requested=4"), "{joined}");
        assert!(joined.contains("media=A4"), "{joined}");
        // Percentual != 100 é composto localmente; o argv fixa
        // 100 sem reescala, nunca um scaling=80 órfão.
        assert!(joined.contains("scaling=100"), "{joined}");
        assert!(joined.contains("print-scaling=none"), "{joined}");
        assert!(!joined.contains("scaling=80"), "{joined}");
        assert!(joined.ends_with("/tmp/doc.pdf"), "{joined}");
    }

    #[test]
    fn lp_arguments_use_fit_to_page_and_odd_pages() {
        let options = PrintOptions {
            page_set: PageSet::Odd,
            scale: PrintScale::FitToPage,
            duplex: Duplex::ShortEdge,
            ..PrintOptions::default()
        };
        let args = lp_arguments(&options, Path::new("/tmp/doc.pdf"), "doc.pdf");
        let joined = args.join(" ");
        assert!(joined.contains("page-set=odd"), "{joined}");
        assert!(joined.contains("fit-to-page"), "{joined}");
        assert!(joined.contains("sides=two-sided-short-edge"), "{joined}");
        assert!(!joined.contains(" scaling="), "{joined}");
    }

    #[test]
    fn orientation_requested_combines_rotation_with_orientation() {
        // Regressão: a tabela antiga trocava 5 e 6 (180° imprimia
        // 270°) e este teste esperava o valor errado. No IPP, 6 é
        // retrato invertido (180°) e 5 é paisagem invertida (270°).
        // A tabela inteira está em print_args::tests.
        assert_eq!(
            orientation_requested_value(PrintOrientation::Portrait, 0),
            Some(3)
        );
        assert_eq!(
            orientation_requested_value(PrintOrientation::Portrait, 90),
            Some(4)
        );
        assert_eq!(
            orientation_requested_value(PrintOrientation::Portrait, 180),
            Some(6)
        );
        assert_eq!(
            orientation_requested_value(PrintOrientation::Portrait, 270),
            Some(5)
        );
        assert_eq!(
            orientation_requested_value(PrintOrientation::Landscape, 0),
            Some(4)
        );
        assert_eq!(
            orientation_requested_value(PrintOrientation::Landscape, 90),
            Some(6)
        );
        assert_eq!(orientation_requested_value(PrintOrientation::Auto, 0), None);
        assert_eq!(
            orientation_requested_value(PrintOrientation::Auto, 90),
            Some(4)
        );
    }

    #[test]
    fn raster_is_needed_only_when_the_fast_path_cannot_honour_it() {
        assert!(!needs_raster(&PrintOptions::default()));
        assert!(needs_raster(&PrintOptions {
            pages_per_sheet: 2,
            ..PrintOptions::default()
        }));
        assert!(needs_raster(&PrintOptions {
            color: PrintColor::Grayscale,
            ..PrintOptions::default()
        }));
        assert!(needs_raster(&PrintOptions {
            margin_mm: 10.0,
            ..PrintOptions::default()
        }));
        // Percentual != 100 e documento cifrado compõem local: o
        // filtro do CUPS não aplica um nem abre o outro.
        assert!(needs_raster(&PrintOptions {
            scale: PrintScale::Percent(80),
            ..PrintOptions::default()
        }));
        assert!(needs_raster(&PrintOptions {
            document_encrypted: true,
            ..PrintOptions::default()
        }));
        // Intervalo, cópias, frente e verso, orientação, rotação e
        // percentual 100 vão direto.
        assert!(!needs_raster(&PrintOptions {
            page_range: Some((2, 5)),
            page_set: PageSet::Odd,
            copies: 2,
            duplex: Duplex::LongEdge,
            orientation: PrintOrientation::Landscape,
            rotation: 90,
            scale: PrintScale::Percent(100),
            ..PrintOptions::default()
        }));
    }

    #[test]
    fn plain_copy_only_when_nothing_changes_the_content() {
        // Documento A4 em pé: padrão intocado é cópia pura.
        let a4_portrait = [(595.28, 841.89)];
        assert!(print_to_file_is_plain_copy(
            &PrintOptions::default(),
            Some(&a4_portrait)
        ));
        for changed in [
            PrintOptions {
                page_range: Some((1, 2)),
                ..PrintOptions::default()
            },
            PrintOptions {
                rotation: 90,
                ..PrintOptions::default()
            },
            PrintOptions {
                pages_per_sheet: 4,
                ..PrintOptions::default()
            },
            PrintOptions {
                color: PrintColor::Grayscale,
                ..PrintOptions::default()
            },
            // Papel diferente do documento: gera arquivo novo, nunca
            // copia o A4 fingindo que é A3.
            PrintOptions {
                paper: super::PAPER_A3.clone(),
                ..PrintOptions::default()
            },
            // Orientação diferente da página: idem.
            PrintOptions {
                orientation: PrintOrientation::Landscape,
                ..PrintOptions::default()
            },
            PrintOptions {
                scale: PrintScale::Percent(50),
                ..PrintOptions::default()
            },
            PrintOptions {
                margin_mm: 10.0,
                ..PrintOptions::default()
            },
        ] {
            assert!(
                !print_to_file_is_plain_copy(&changed, Some(&a4_portrait)),
                "should not be a plain copy: {changed:?}"
            );
        }
        // Documento A4 deitado com paisagem escolhida: cópia fiel.
        let a4_landscape = [(841.89, 595.28)];
        assert!(print_to_file_is_plain_copy(
            &PrintOptions {
                orientation: PrintOrientation::Landscape,
                ..PrintOptions::default()
            },
            Some(&a4_landscape)
        ));
        // Páginas mistas (A4 + A3) com papel A4: não é cópia.
        let mixed = [(595.0, 842.0), (842.0, 1191.0)];
        assert!(!print_to_file_is_plain_copy(
            &PrintOptions::default(),
            Some(&mixed)
        ));
    }

    #[test]
    fn expand_print_pages_filters_even_and_odd_pages() {
        assert_eq!(
            expand_print_pages(6, None, PageSet::All).expect("all pages"),
            vec![0, 1, 2, 3, 4, 5]
        );
        assert_eq!(
            expand_print_pages(6, None, PageSet::Even).expect("even pages"),
            vec![1, 3, 5]
        );
        assert_eq!(
            expand_print_pages(6, None, PageSet::Odd).expect("odd pages"),
            vec![0, 2, 4]
        );
        assert_eq!(
            expand_print_pages(10, Some((3, 6)), PageSet::Odd).expect("odd in range"),
            vec![2, 4]
        );
        assert!(expand_print_pages(6, Some((5, 9)), PageSet::All).is_err());
        assert!(expand_print_pages(6, Some((4, 2)), PageSet::All).is_err());
        assert!(expand_print_pages(6, Some((3, 3)), PageSet::Even).is_err());
    }

    #[test]
    fn sheet_grid_matches_pages_per_sheet() {
        // A grade depende da folha estar deitada ou em pé (2 e 6
        // giram a folha); a tabela inteira está em print_plan.
        assert_eq!(sheet_grid(1, false), (1, 1));
        assert_eq!(sheet_grid(2, false), (1, 2));
        assert_eq!(sheet_grid(2, true), (2, 1));
        assert_eq!(sheet_grid(4, false), (2, 2));
        assert_eq!(sheet_grid(6, false), (2, 3));
        assert_eq!(sheet_grid(6, true), (3, 2));
        assert_eq!(sheet_grid(9, false), (3, 3));
        assert_eq!(sheet_grid(16, false), (4, 4));
    }

    #[test]
    fn lpstat_output_is_parsed_into_printers_and_default() {
        let output = "printer Escritorio is idle.  enabled since Mon 01 Jan 2026 10:00:00 AM -03\n\
                      printer PDF is idle.  enabled since Mon 01 Jan 2026 10:00:00 AM -03\n\
                      system default destination: Escritorio\n";
        let (printers, default) = parse_lpstat_printers(output);
        assert_eq!(printers, vec!["Escritorio", "PDF"]);
        assert_eq!(default, Some("Escritorio".to_string()));
        assert_eq!(parse_lpstat_printers(""), (Vec::<String>::new(), None));
    }

    #[test]
    fn lpstat_output_in_portuguese_is_parsed() {
        // Saída localizada (pt_BR): mesmo sem o LC_ALL=C, a lista e a
        // padrão precisam aparecer.
        let output =
            "impressora Escritorio está ociosa.  ativada desde seg 01 jan 2026 10:00:00 -03\n\
                      impressora PDF está desativada desde seg 01 jan 2026 10:00:00 -03 -\n\
                      destino padrão do sistema: Escritorio\n";
        let (printers, default) = parse_lpstat_printers(output);
        assert_eq!(printers, vec!["Escritorio", "PDF"]);
        assert_eq!(default, Some("Escritorio".to_string()));
    }

    #[test]
    fn lpstat_without_default_and_malformed_lines() {
        // Sem padrão definida, nos dois idiomas.
        let (printers, default) = parse_lpstat_printers(
            "printer Escritorio is idle.  enabled since Mon 01 Jan 2026\n\
             no system default destination\n",
        );
        assert_eq!(printers, vec!["Escritorio"]);
        assert_eq!(default, None);
        let (printers, default) = parse_lpstat_printers(
            "impressora Escritorio está ociosa.\n\
             nenhum destino padrão do sistema\n",
        );
        assert_eq!(printers, vec!["Escritorio"]);
        assert_eq!(default, None);
        // Linha malformada não vira impressora fantasma, e duplicada
        // não entra duas vezes.
        let (printers, default) = parse_lpstat_printers(
            "printer\n\
             printer : is idle\n\
             system default destination:\n\
             lixo qualquer\n\
             printer Escritorio is idle.\n\
             printer Escritorio is idle.\n",
        );
        assert_eq!(printers, vec!["Escritorio"]);
        assert_eq!(default, None);
    }

    #[test]
    fn lpstat_names_and_merge_add_driverless_and_default() {
        // `lpstat -e`: um nome por linha; linha com espaço é lixo.
        assert_eq!(
            parse_lpstat_names("Escritorio\nHP-Sala\n\nlinha com espaco\nHP-Sala\n"),
            vec!["Escritorio", "HP-Sala"]
        );
        // A de rede sem fila (só no -e) entra sem duplicar a fila, e a
        // padrão fica marcada.
        let merged = merge_printer_names(
            vec!["Escritorio".to_string()],
            vec!["Escritorio".to_string(), "HP-Sala".to_string()],
            Some("HP-Sala".to_string()),
        );
        assert_eq!(
            merged,
            vec![
                PrinterInfo {
                    name: "Escritorio".to_string(),
                    is_default: false,
                },
                PrinterInfo {
                    name: "HP-Sala".to_string(),
                    is_default: true,
                },
            ]
        );
        // Padrão que não estava em lista nenhuma entra no começo.
        let merged = merge_printer_names(
            vec!["Escritorio".to_string()],
            Vec::new(),
            Some("HP-Sala".to_string()),
        );
        assert_eq!(merged[0].name, "HP-Sala");
        assert!(merged[0].is_default);
        assert_eq!(merged.len(), 2);
    }

    #[test]
    fn list_printers_uses_fake_lpstat_and_reports_failure_in_portuguese() {
        let directory = temp_work_dir("lpstat");
        // lpstat falso: -p -d em português, -e com uma de rede a mais.
        let lpstat = write_mock_lp(
            &directory,
            "lpstat",
            "case \"$*\" in\n\
             *-e*) printf 'Escritorio\\nHP-Sala\\n' ;;\n\
             *) printf 'impressora Escritorio está ociosa.\\ndestino padrão do sistema: HP-Sala\\n' ;;\n\
             esac",
        );
        let backend = PrintBackend {
            lp: None,
            lpstat: Some(lpstat),
            lpoptions: None,
            cancel: None,
        };
        let printers = list_printers(&backend).expect("list printers with fake lpstat");
        assert_eq!(
            printers,
            vec![
                PrinterInfo {
                    name: "Escritorio".to_string(),
                    is_default: false,
                },
                PrinterInfo {
                    name: "HP-Sala".to_string(),
                    is_default: true,
                },
            ]
        );

        // CUPS parado: erro claro em português, não lista vazia muda.
        let failing = write_mock_lp(
            &directory,
            "lpstat-failing",
            "echo 'lpstat: Connection refused' >&2\nexit 1",
        );
        let backend = PrintBackend {
            lp: None,
            lpstat: Some(failing),
            lpoptions: None,
            cancel: None,
        };
        let error = list_printers(&backend).expect_err("failing lpstat must be an error");
        assert!(error.message.contains("Could not search for printers"));
        // Falha de verdade, mas sem nomear o serviço para a pessoa.
        assert!(!error.message.contains("CUPS"));
        assert_eq!(error.detail.as_deref(), Some("lpstat: Connection refused"));
        assert!(!error.message.contains("Connection refused"));

        // Serviço saudável sem nenhuma impressora: o lpstat sai
        // com erro dizendo isso, mas é lista vazia — não é falha
        // e não culpa o serviço.
        let empty = write_mock_lp(
            &directory,
            "lpstat-empty",
            "echo 'lpstat: No destinations added.' >&2\nexit 1",
        );
        let backend = PrintBackend {
            lp: None,
            lpstat: Some(empty),
            lpoptions: None,
            cancel: None,
        };
        let printers = list_printers(&backend).expect("no printers is an empty list");
        assert!(printers.is_empty());
    }

    #[test]
    fn discovery_cache_reuses_success_retries_failure_and_forces_refresh() {
        let cache = Arc::new(PrinterDiscoveryCache::new());
        let fetches = Arc::new(AtomicUsize::new(0));
        let fetch = {
            let fetches = Arc::clone(&fetches);
            move || {
                fetches.fetch_add(1, Ordering::SeqCst);
                Ok(vec![PrinterInfo {
                    name: "Escritorio".to_string(),
                    is_default: true,
                }])
            }
        };
        let first = cache
            .request(false, None, fetch.clone())
            .recv_timeout(Duration::from_secs(5))
            .expect("first discovery");
        assert_eq!(first.expect("first result")[0].name, "Escritorio");
        // Dentro da validade: responde do cache, sem buscar de novo.
        assert_eq!(cache.fresh_printers().expect("fresh cache").len(), 1);
        let second = cache
            .request(false, None, fetch.clone())
            .recv_timeout(Duration::from_secs(5))
            .expect("cached discovery");
        assert!(second.is_ok());
        assert_eq!(fetches.load(Ordering::SeqCst), 1);
        // "Procurar de novo" ignora o cache.
        let third = cache
            .request(true, None, fetch)
            .recv_timeout(Duration::from_secs(5))
            .expect("forced discovery");
        assert!(third.is_ok());
        assert_eq!(fetches.load(Ordering::SeqCst), 2);

        // Cache vencido não é servido como fresco.
        {
            let mut state = cache.lock_state();
            state.cached = Some((
                Instant::now() - PRINTER_CACHE_TTL - Duration::from_secs(1),
                Vec::new(),
            ));
        }
        assert_eq!(cache.fresh_printers(), None);

        // Falha não entra no cache: o pedido seguinte tenta de novo.
        let failing_cache = Arc::new(PrinterDiscoveryCache::new());
        let attempts = Arc::new(AtomicUsize::new(0));
        for _ in 0..2 {
            let attempts = Arc::clone(&attempts);
            let result = failing_cache
                .request(false, None, move || {
                    attempts.fetch_add(1, Ordering::SeqCst);
                    Err(DiscoveryError {
                        message: "CUPS parado".to_string(),
                        detail: None,
                    })
                })
                .recv_timeout(Duration::from_secs(5))
                .expect("failing discovery");
            assert!(result.is_err());
        }
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        assert_eq!(failing_cache.fresh_printers(), None);
    }

    #[test]
    fn preview_reuses_the_cached_screen_raster() {
        // Raster guardado vermelho: a prévia sai vermelha sem
        // re-renderizar a página no Poppler (o decode da imagem
        // embutida é o custo que o reuso evita).
        let source = PdfFixture::create();
        let document = crate::engine::open_document(&source.0 .0, None).expect("open fixture");
        let raster = crate::engine::CachedRaster {
            page_index: 0,
            rotation: 0,
            scale: 1.0,
            width: 64,
            height: 64,
            stride: 64 * 4,
            pixels: [0, 0, 255, 255].repeat(64 * 64),
        };
        let image = super::preview_sheet(
            &document,
            1,
            &PrintOptions::default(),
            0,
            300,
            std::slice::from_ref(&raster),
        )
        .expect("preview from cached raster");
        let red = image
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|pixel| pixel[2] > 200 && pixel[0] < 80)
            .count();
        assert!(red > 1_000, "prévia reusou o raster vermelho: {red} pixels");
    }

    #[test]
    fn preview_renders_the_first_sheet_as_pixels() {
        let source = PdfFixture::create();
        let image = render_print_preview(&source.0 .0, &PrintOptions::default(), 400)
            .expect("render print preview");
        assert!(image.width > 0 && image.height > 0);
        assert_eq!(image.pixels.len(), image.stride * image.height as usize);
        // Retrato (folha mais alta que larga) e com conteúdo: algum pixel
        // diferente de branco.
        assert!(image.height > image.width);
        assert!(image
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .any(|pixel| *pixel != [255, 255, 255, 255]));
    }

    #[test]
    fn print_marks_compose_over_the_page_only_when_turned_on() {
        // Marca amarela grande sobre área branca da página 1:
        // desligada, nenhum pixel amarelado; ligada, a folha
        // composta (a mesma da prévia e do envio) traz a marca
        // translúcida — também girada e em 2 por folha, porque
        // a pintura usa a transformação da página.
        let source = PdfFixture::create();
        let mark = PrintMark {
            page_index: 0,
            rect: (100.0, 200.0, 300.0, 120.0),
            rgba: (1.0, 0.85, 0.10, 0.45),
        };
        let yellowish = |image: &PreviewImage| {
            image
                .pixels
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|pixel| pixel[2] > 230 && pixel[1] > 200 && pixel[0] < 190)
                .count()
        };
        let off = render_print_preview(
            &source.0 .0,
            &PrintOptions {
                marks: vec![mark],
                ..PrintOptions::default()
            },
            400,
        )
        .expect("preview without marks");
        assert_eq!(yellowish(&off), 0, "desligado não compõe marca");

        for options in [
            PrintOptions {
                print_marks: true,
                marks: vec![mark],
                ..PrintOptions::default()
            },
            PrintOptions {
                print_marks: true,
                marks: vec![mark],
                rotation: 90,
                pages_per_sheet: 2,
                ..PrintOptions::default()
            },
        ] {
            // Ligado força composição local (nunca o original
            // direto) e salvar como PDF nunca é cópia pura.
            assert!(crate::print_plan::needs_raster(&options));
            assert!(!print_to_file_is_plain_copy(&options, None));
            let on = render_print_preview(&source.0 .0, &options, 400).expect("preview with marks");
            assert!(
                yellowish(&on) > 500,
                "marca presente na folha composta: {} pixels",
                yellowish(&on)
            );
        }

        // Desligado limpa as marcas na normalização: elas não
        // viajam para o próximo trabalho nem forçam raster.
        let normalized = PrintOptions {
            marks: vec![mark],
            ..PrintOptions::default()
        }
        .normalized();
        assert!(!normalized.print_marks && normalized.marks.is_empty());
        assert!(!crate::print_plan::needs_raster(&normalized));
    }

    #[test]
    fn print_notes_compose_only_when_turned_on() {
        let source = PdfFixture::create();
        let note = PrintNote {
            page_index: 0,
            x: 100.0,
            y: 200.0,
            text: "lembrar de conferir este trecho com calma".to_string(),
        };
        let yellowish = |image: &PreviewImage| {
            image
                .pixels
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|pixel| {
                    pixel[2] > 240 && pixel[1] > 220 && pixel[0] > 150 && pixel[0] < 220
                })
                .count()
        };
        let off = render_print_preview(
            &source.0 .0,
            &PrintOptions {
                notes: vec![note.clone()],
                ..PrintOptions::default()
            },
            400,
        )
        .expect("preview without notes");
        assert_eq!(yellowish(&off), 0, "desligado não compõe anotação");
        let on_options = PrintOptions {
            print_notes: true,
            notes: vec![note],
            ..PrintOptions::default()
        };
        assert!(crate::print_plan::needs_raster(&on_options));
        assert!(!print_to_file_is_plain_copy(&on_options, None));
        let on = render_print_preview(&source.0 .0, &on_options, 400).expect("preview with notes");
        assert!(
            yellowish(&on) > 200,
            "anotação na folha: {}",
            yellowish(&on)
        );
        let normalized = PrintOptions {
            notes: vec![PrintNote {
                page_index: 0,
                x: 1.0,
                y: 1.0,
                text: "x".to_string(),
            }],
            ..PrintOptions::default()
        }
        .normalized();
        assert!(!normalized.print_notes && normalized.notes.is_empty());
    }

    #[test]
    fn preview_sheet_turns_with_orientation_and_booklet() {
        // A folha da prévia acompanha a orientação: retrato em
        // pé, paisagem e livreto deitados, automática segue a
        // página (a fixture é retrato).
        let source = PdfFixture::create();
        let portrait = render_print_preview(
            &source.0 .0,
            &PrintOptions {
                orientation: PrintOrientation::Portrait,
                ..PrintOptions::default()
            },
            400,
        )
        .expect("portrait preview");
        assert!(portrait.height > portrait.width);
        let landscape = render_print_preview(
            &source.0 .0,
            &PrintOptions {
                orientation: PrintOrientation::Landscape,
                ..PrintOptions::default()
            },
            400,
        )
        .expect("landscape preview");
        assert!(landscape.width > landscape.height);
        let booklet = render_print_preview(
            &source.0 .0,
            &PrintOptions {
                booklet: true,
                scale: PrintScale::FitToPage,
                ..PrintOptions::default()
            },
            400,
        )
        .expect("booklet preview");
        assert!(booklet.width > booklet.height);
        let auto = render_print_preview(
            &source.0 .0,
            &PrintOptions {
                orientation: PrintOrientation::Auto,
                ..PrintOptions::default()
            },
            400,
        )
        .expect("auto preview");
        assert!(auto.height > auto.width);
    }

    #[test]
    fn preview_honours_two_pages_per_sheet() {
        let source = PdfFixture::create();
        let options = PrintOptions {
            pages_per_sheet: 2,
            // Com várias páginas por folha, a escala natural é ajustar
            // cada página à sua célula; com "tamanho real" o conteúdo
            // maior que a célula seria cortado e a pré-visualização
            // sairia em branco.
            scale: PrintScale::FitToPage,
            ..PrintOptions::default()
        };
        let image =
            render_print_preview(&source.0 .0, &options, 400).expect("render two-up preview");
        assert!(image.width > 0 && image.height > 0);
        assert_eq!(image.pixels.len(), image.stride * image.height as usize);
        assert!(image
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .any(|pixel| *pixel != [255, 255, 255, 255]));
    }

    /// Escreve um `lp` falso num diretório temporário. O script registra
    /// os argumentos recebidos e se comporta conforme o corpo passado.
    fn write_mock_lp(directory: &Path, name: &str, body: &str) -> PathBuf {
        let path = directory.join(name);
        let log = directory.join(format!("{name}.log"));
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" >> '{}'\n{body}\n",
            log.display()
        );
        std::fs::write(&path, script).expect("write mock lp");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
                .expect("make mock lp executable");
        }
        path
    }

    fn mock_backend(directory: &Path, lp_name: &str, body: &str) -> (PrintBackend, PathBuf) {
        let lp = write_mock_lp(directory, lp_name, body);
        (
            PrintBackend {
                lp: Some(lp.clone()),
                lpstat: None,
                lpoptions: None,
                cancel: Some(write_mock_lp(directory, "cancel", "")),
            },
            lp,
        )
    }

    fn wait_for_outcome(
        service: &PrintService,
        timeout: Duration,
    ) -> Result<super::PrintOutcome, super::PrintFailure> {
        let deadline = Instant::now() + timeout;
        loop {
            match service.try_recv(1) {
                Ok(result) => return result,
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    if Instant::now() >= deadline {
                        return Err(super::PrintFailure::from(
                            "timed out waiting for the print outcome",
                        ));
                    }
                    thread::sleep(Duration::from_millis(10));
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    return Err(super::PrintFailure::from(
                        "the printing service was interrupted",
                    ))
                }
            }
        }
    }

    fn temp_work_dir(tag: &str) -> PathBuf {
        let directory = std::env::temp_dir().join(format!(
            "bigpdfview-print-test-{}-{}-{}",
            std::process::id(),
            tag,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&directory).expect("create test work directory");
        directory
    }

    #[test]
    fn fast_path_sends_the_original_pdf_to_lp_without_rendering() {
        let directory = temp_work_dir("fast");
        let (backend, _lp) =
            mock_backend(&directory, "lp", "echo 'request id is Mock-1 (1 file(s))'");
        let service = PrintService::with_backend_and_timeouts(
            backend,
            Duration::from_secs(10),
            DEFAULT_JOB_TIMEOUT,
        )
        .expect("start print service");
        service.register_owner(1, None);
        let fixture = PathBuf::from("tests/fixtures/small.pdf");
        let options = PrintOptions {
            page_range: Some((2, 4)),
            copies: 2,
            ..PrintOptions::default()
        };
        service
            .submit_for_owner(1, fixture.clone(), options)
            .expect("submit fast print job");
        let outcome =
            wait_for_outcome(&service, Duration::from_secs(15)).expect("fast print outcome");
        assert!(
            outcome.message.contains("sent to the printer as it is"),
            "unexpected outcome: {}",
            outcome.message
        );
        let log = std::fs::read_to_string(directory.join("lp.log")).expect("read lp log");
        assert!(
            log.contains("small.pdf"),
            "lp did not receive the file: {log}"
        );
        assert!(
            log.contains("-P"),
            "lp did not receive the page range: {log}"
        );
        assert!(
            log.contains("2-4"),
            "lp did not receive the page range: {log}"
        );
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn print_service_queues_multiple_jobs_in_order() {
        let directory = temp_work_dir("queue");
        let (backend, _lp) =
            mock_backend(&directory, "lp", "echo 'request id is Mock-1 (1 file(s))'");
        let service = PrintService::with_backend_and_timeouts(
            backend,
            Duration::from_secs(10),
            DEFAULT_JOB_TIMEOUT,
        )
        .expect("start print service");
        service.register_owner(1, None);
        let fixture = PathBuf::from("tests/fixtures/small.pdf");
        for _ in 0..3 {
            service
                .submit_for_owner(1, fixture.clone(), PrintOptions::default())
                .expect("submit queued print job");
        }
        for _ in 0..3 {
            let outcome =
                wait_for_outcome(&service, Duration::from_secs(15)).expect("queued print outcome");
            assert!(outcome.message.contains("sent to the printer as it is"));
        }
        let log = std::fs::read_to_string(directory.join("lp.log")).expect("read lp log");
        assert_eq!(
            log.lines()
                .filter(|line| *line == "tests/fixtures/small.pdf")
                .count(),
            3,
            "expected three lp calls: {log}"
        );
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn print_queue_refuses_jobs_past_the_cap() {
        let directory = temp_work_dir("queue-cap");
        let (backend, _lp) = mock_backend(&directory, "lp", "sleep 30");
        let service = PrintService::with_backend_and_timeouts(
            backend,
            Duration::from_secs(10),
            DEFAULT_JOB_TIMEOUT,
        )
        .expect("start print service");
        service.register_owner(1, None);
        let fixture = PathBuf::from("tests/fixtures/small.pdf");
        // The first job is picked up by the worker right away; give
        // it a moment so the queue below counts waiting jobs only.
        service
            .submit_for_owner(1, fixture.clone(), PrintOptions::default())
            .expect("submit first print job");
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(service.queued_jobs(), 0);
        let mut refused = 0;
        for _ in 0..MAX_QUEUED_PRINT_JOBS + 2 {
            match service.submit_for_owner(1, fixture.clone(), PrintOptions::default()) {
                Ok(()) => {}
                Err(error) => {
                    refused += 1;
                    assert!(
                        error.contains("Too much printing is already waiting"),
                        "unexpected error: {error}"
                    );
                }
            }
        }
        // B28: 8 waiting jobs fit; the 9th and 10th are refused.
        assert_eq!(refused, 2);
        assert_eq!(service.queued_jobs(), MAX_QUEUED_PRINT_JOBS);
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn lp_timeout_is_reported_clearly() {
        let directory = temp_work_dir("timeout");
        let (backend, _lp) = mock_backend(&directory, "lp", "sleep 30");
        let service = PrintService::with_backend_and_timeouts(
            backend,
            Duration::from_millis(300),
            DEFAULT_JOB_TIMEOUT,
        )
        .expect("start print service");
        service.register_owner(1, None);
        service
            .submit_for_owner(
                1,
                PathBuf::from("tests/fixtures/small.pdf"),
                PrintOptions::default(),
            )
            .expect("submit slow print job");
        let error = wait_for_outcome(&service, Duration::from_secs(15))
            .expect_err("slow lp must fail with a timeout");
        assert!(
            error.message.contains("took too long to answer"),
            "unexpected error: {error}"
        );
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn cancel_current_stops_a_running_print_job() {
        let directory = temp_work_dir("cancel");
        let (backend, _lp) = mock_backend(&directory, "lp", "sleep 30");
        let service = PrintService::with_backend_and_timeouts(
            backend,
            Duration::from_secs(60),
            DEFAULT_JOB_TIMEOUT,
        )
        .expect("start print service");
        service.register_owner(1, None);
        service
            .submit_for_owner(
                1,
                PathBuf::from("tests/fixtures/small.pdf"),
                PrintOptions::default(),
            )
            .expect("submit print job to cancel");
        // Aguarda o trabalho começar de verdade (o `lp` falso dorme 30 s).
        // Esperar só por `has_active_job` não basta: ele já fica
        // verdadeiro com o trabalho ainda na fila.
        let deadline = Instant::now() + Duration::from_secs(10);
        while !service.has_running_job() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        // O trabalho é da aba 1: outra aba não vê "cancelar".
        assert!(service.has_active_job_for(1));
        assert!(!service.has_active_job_for(2));
        assert!(service.cancel_current(), "no active job to cancel");
        let error = wait_for_outcome(&service, Duration::from_secs(15))
            .expect_err("cancelled print must fail");
        assert!(
            error.message.contains("cancelled"),
            "unexpected error: {error}"
        );
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn shutdown_is_delivered_after_a_running_job() {
        let directory = temp_work_dir("shutdown");
        let (backend, _lp) = mock_backend(&directory, "lp", "sleep 2");
        let service = PrintService::with_backend_and_timeouts(
            backend,
            Duration::from_secs(10),
            DEFAULT_JOB_TIMEOUT,
        )
        .expect("start print service");
        service.register_owner(1, None);
        service
            .submit_for_owner(
                1,
                PathBuf::from("tests/fixtures/small.pdf"),
                PrintOptions::default(),
            )
            .expect("submit print job");
        service.shutdown();
        let outcome = wait_for_outcome(&service, Duration::from_secs(15))
            .expect("print outcome must still arrive after shutdown");
        assert!(outcome.message.contains("sent to the printer as it is"));
        assert!(
            service
                .submit_for_owner(
                    1,
                    PathBuf::from("tests/fixtures/small.pdf"),
                    PrintOptions::default()
                )
                .is_err(),
            "submit after shutdown must fail"
        );
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn print_to_file_without_cups_copies_the_original_pdf() {
        let directory = temp_work_dir("file-copy");
        let backend = PrintBackend {
            lp: None,
            lpstat: None,
            lpoptions: None,
            cancel: None,
        };
        let service = PrintService::with_backend_and_timeouts(
            backend,
            Duration::from_secs(10),
            DEFAULT_JOB_TIMEOUT,
        )
        .expect("start print service");
        service.register_owner(1, None);
        let destination = directory.join("copia.pdf");
        // O fixture é Carta (612x792): com papel Carta e orientação
        // retrato, nada muda e a cópia é byte a byte. Com o padrão
        // A4, o arquivo seria gerado em A4 (teste de fidelidade).
        let options = PrintOptions {
            print_to_file: Some(destination.clone()),
            paper: super::PAPER_LETTER.clone(),
            ..PrintOptions::default()
        };
        service
            .submit_for_owner(1, PathBuf::from("tests/fixtures/small.pdf"), options)
            .expect("submit print-to-file job");
        let outcome =
            wait_for_outcome(&service, Duration::from_secs(15)).expect("print-to-file outcome");
        assert!(
            outcome.message.contains("PDF file saved"),
            "unexpected: {}",
            outcome.message
        );
        let source_bytes = std::fs::read("tests/fixtures/small.pdf").expect("read source fixture");
        let copied_bytes = std::fs::read(&destination).expect("read copied PDF");
        assert_eq!(source_bytes, copied_bytes);
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[cfg(unix)]
    #[test]
    fn print_to_file_refuses_symlink_and_hardlink_to_the_document() {
        // A2: salvar como PDF sobre um atalho para o próprio
        // documento truncava o original. Os dois caminhos (cópia
        // direta e raster) devem recusar sem tocar no arquivo.
        let directory = temp_work_dir("same-file");
        let source = directory.join("documento.pdf");
        std::fs::copy("tests/fixtures/small.pdf", &source).expect("copy source fixture");
        let original = std::fs::read(&source).expect("read source");
        let symlink = directory.join("atalho.pdf");
        std::os::unix::fs::symlink(&source, &symlink).expect("create symlink");
        let hardlink = directory.join("duplicado.pdf");
        std::fs::hard_link(&source, &hardlink).expect("create hardlink");

        assert!(is_same_file(&source, &symlink));
        assert!(is_same_file(&source, &hardlink));
        assert!(!is_same_file(&source, &directory.join("outro.pdf")));

        for destination in [&symlink, &hardlink] {
            for options in [
                PrintOptions::default(),
                PrintOptions {
                    pages_per_sheet: 2,
                    ..PrintOptions::default()
                },
            ] {
                let error = print_to_file(
                    &source,
                    destination,
                    &options,
                    &AtomicBool::new(false),
                    render_deadline(),
                )
                .expect_err("destination is the document itself");
                assert!(
                    error.message.contains("the document itself"),
                    "unexpected: {error}"
                );
            }
        }
        assert_eq!(
            std::fs::read(&source).expect("read source after refusal"),
            original,
            "the original document must be untouched"
        );
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn command_output_larger_than_the_pipe_does_not_deadlock() {
        // A7: saída maior que o buffer do pipe (~64 KiB) nos dois
        // canais travava até o timeout.
        let mut command = std::process::Command::new("sh");
        command.args([
            "-c",
            "head -c 200000 /dev/zero | tr '\\0' 'a'; head -c 200000 /dev/zero | tr '\\0' 'b' >&2",
        ]);
        let output = run_command_with_timeout(
            &mut command,
            Duration::from_secs(20),
            &AtomicBool::new(false),
        )
        .expect("large output must complete");
        assert!(output.status.success());
        assert_eq!(output.stdout.len(), 200_000);
        assert_eq!(output.stderr.len(), 200_000);
    }

    #[test]
    fn print_to_file_with_two_up_renders_a_new_pdf() {
        let directory = temp_work_dir("file-2up");
        let backend = PrintBackend {
            lp: None,
            lpstat: None,
            lpoptions: None,
            cancel: None,
        };
        let service = PrintService::with_backend_and_timeouts(
            backend,
            Duration::from_secs(10),
            DEFAULT_JOB_TIMEOUT,
        )
        .expect("start print service");
        service.register_owner(1, None);
        let destination = directory.join("duas-por-folha.pdf");
        let options = PrintOptions {
            print_to_file: Some(destination.clone()),
            pages_per_sheet: 2,
            ..PrintOptions::default()
        };
        service
            .submit_for_owner(1, PathBuf::from("tests/fixtures/small.pdf"), options)
            .expect("submit print-to-file job");
        let outcome =
            wait_for_outcome(&service, Duration::from_secs(15)).expect("print-to-file outcome");
        assert!(
            outcome.message.contains("PDF file generated"),
            "unexpected: {}",
            outcome.message
        );
        let (document, _guard) = open_rendered(&destination);
        assert_eq!(document.n_pages(), 3);
        let _ = std::fs::remove_dir_all(&directory);
    }

    fn mock_service(directory: &Path, body: &str) -> PrintService {
        let (backend, _lp) = mock_backend(directory, "lp", body);
        let service = PrintService::with_backend_and_timeouts(
            backend,
            Duration::from_secs(10),
            DEFAULT_JOB_TIMEOUT,
        )
        .expect("start print service");
        service.register_owner(1, None);
        service
    }

    #[test]
    fn manual_passes_send_page_set_one_sided_and_reverse_back() {
        // Documento inteiro (small.pdf, 6 páginas): frente =
        // page-set=odd um lado só, verso = page-set=even com ordem
        // reversa — mesmo com duplex automático escolhido, a
        // passada manual é sempre um lado só.
        let directory = temp_work_dir("manual");
        let service = mock_service(&directory, "echo 'request id is Mock-7 (1 file(s))'");
        let fixture = PathBuf::from("tests/fixtures/small.pdf");
        for (pass, expected) in [
            (super::ManualPassKind::Front, "page-set=odd"),
            (super::ManualPassKind::Back, "page-set=even"),
        ] {
            let options = PrintOptions {
                printer: Some("Escritorio".to_string()),
                duplex: Duplex::LongEdge,
                manual_duplex_pass: Some(pass),
                ..PrintOptions::default()
            };
            service
                .submit_for_owner(1, fixture.clone(), options)
                .expect("submit manual pass");
            let outcome =
                wait_for_outcome(&service, Duration::from_secs(15)).expect("manual pass outcome");
            assert_eq!(outcome.manual_pass, Some(pass));
            assert_eq!(outcome.cups_job_id.as_deref(), Some("Mock-7"));
            assert!(
                outcome
                    .message
                    .contains("waiting to print on printer Escritorio"),
                "{}",
                outcome.message
            );
            assert!(
                outcome.message.contains("Sent does not mean printed"),
                "{}",
                outcome.message
            );
            let log = std::fs::read_to_string(directory.join("lp.log")).expect("read lp log");
            assert!(log.contains(expected), "{log}");
            assert!(log.contains("sides=one-sided"), "{log}");
            assert!(!log.contains("two-sided"), "{log}");
        }
        let log = std::fs::read_to_string(directory.join("lp.log")).expect("read lp log");
        assert!(log.contains("outputorder=normal"), "{log}");
        assert!(log.contains("outputorder=reverse"), "{log}");
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn manual_partial_range_uses_explicit_page_list() {
        // Intervalo 2–5 começando em página par: frente 2,4 e verso
        // 3,5 com ordem reversa, por lista explícita — sem inverter
        // frente/verso pela paridade absoluta.
        let directory = temp_work_dir("manual-range");
        let service = mock_service(&directory, "echo 'request id is Mock-8 (1 file(s))'");
        let fixture = PathBuf::from("tests/fixtures/small.pdf");
        for pass in [super::ManualPassKind::Front, super::ManualPassKind::Back] {
            let options = PrintOptions {
                page_range: Some((2, 5)),
                manual_duplex_pass: Some(pass),
                ..PrintOptions::default()
            };
            service
                .submit_for_owner(1, fixture.clone(), options)
                .expect("submit manual range pass");
            wait_for_outcome(&service, Duration::from_secs(15)).expect("manual range outcome");
        }
        let log = std::fs::read_to_string(directory.join("lp.log")).expect("read lp log");
        assert!(log.contains("2,4"), "{log}");
        assert!(log.contains("3,5"), "{log}");
        assert!(!log.contains("page-set="), "{log}");
        assert!(log.contains("outputorder=reverse"), "{log}");
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn manual_pass_failure_says_which_pass_failed() {
        let directory = temp_work_dir("manual-fail");
        let service = mock_service(
            &directory,
            "echo 'lp: Error - The printer or class does not exist.' >&2\nexit 1",
        );
        let options = PrintOptions {
            printer: Some("Escritorio".to_string()),
            manual_duplex_pass: Some(super::ManualPassKind::Back),
            ..PrintOptions::default()
        };
        service
            .submit_for_owner(1, PathBuf::from("tests/fixtures/small.pdf"), options)
            .expect("submit failing manual pass");
        let error = wait_for_outcome(&service, Duration::from_secs(15))
            .expect_err("failing pass must not pretend success");
        assert_eq!(error.manual_pass, Some(super::ManualPassKind::Back));
        assert_eq!(error.kind, super::PrintErrorKind::Cups);
        assert!(
            error.message.contains("The back did not print"),
            "{}",
            error.message
        );
        assert!(
            error.message.contains("does not exist"),
            "{}",
            error.message
        );
        assert!(!error.message.contains("lp: Error"), "{}", error.message);
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn sent_job_can_be_cancelled_in_cups_by_id() {
        let directory = temp_work_dir("cancel-cups");
        let service = mock_service(&directory, "echo 'request id is Mock-42 (1 file(s))'");
        service
            .submit_for_owner(
                1,
                PathBuf::from("tests/fixtures/small.pdf"),
                PrintOptions::default(),
            )
            .expect("submit job");
        let outcome = wait_for_outcome(&service, Duration::from_secs(15)).expect("outcome");
        assert_eq!(outcome.cups_job_id.as_deref(), Some("Mock-42"));
        assert_eq!(service.last_cups_job().as_deref(), Some("Mock-42"));

        let message = service
            .cancel_last_cups_job()
            .expect("cancel sent job in CUPS");
        assert!(!message.contains("Mock-42"), "{message}");
        assert!(message.contains("cancelled"), "{message}");
        let log = std::fs::read_to_string(directory.join("cancel.log")).expect("read cancel log");
        assert!(log.contains("Mock-42"), "{log}");
        assert_eq!(service.last_cups_job(), None);
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn raster_submission_repeats_orientation_color_and_scale_explicitly() {
        // Folha composta 2 por folha é paisagem: o envio diz
        // orientation-requested=4, cor explícita, escala 100% sem
        // ajuste — o filtro não decide em silêncio.
        let directory = temp_work_dir("raster-submit");
        let service = mock_service(&directory, "echo 'request id is Mock-9 (1 file(s))'");
        let options = PrintOptions {
            printer: Some("Escritorio".to_string()),
            pages_per_sheet: 2,
            ..PrintOptions::default()
        };
        service
            .submit_for_owner(1, PathBuf::from("tests/fixtures/small.pdf"), options)
            .expect("submit raster job");
        let outcome = wait_for_outcome(&service, Duration::from_secs(15)).expect("outcome");
        assert_eq!(outcome.path, super::PrintPathKind::RenderedThenCups);
        let log = std::fs::read_to_string(directory.join("lp.log")).expect("read lp log");
        for expected in [
            "orientation-requested=4",
            "sides=one-sided",
            "print-color-mode=color",
            "media=A4",
            "fit-to-page=false",
            "scaling=100",
            "page-set=all",
        ] {
            assert!(log.contains(expected), "missing {expected}: {log}");
        }
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn duplex_options_are_read_from_sides_and_ppd() {
        // Saídas fiéis do `lpoptions -p <fila> -l` real.
        // Fila IPP (driverless): opção `sides`.
        let ipp = "PageSize/Media Size: *A4 Letter\n\
                   sides/Two-Sided Printing: *one-sided two-sided-long-edge two-sided-short-edge\n";
        assert_eq!(
            super::parse_duplex_options(ipp),
            Some(vec![Duplex::OneSided, Duplex::LongEdge, Duplex::ShortEdge])
        );
        // Fila PPD clássica: Duplex None/DuplexNoTumble/DuplexTumble.
        let ppd = "PageSize/Media Size: *A4 Letter\n\
                   Duplex/2-Sided Printing: *None DuplexNoTumble DuplexTumble\n";
        assert_eq!(
            super::parse_duplex_options(ppd),
            Some(vec![Duplex::OneSided, Duplex::LongEdge, Duplex::ShortEdge])
        );
        // Brother: o mesmo anúncio com nome do fabricante
        // (BRDuplex) — ler só o nome exato dizia "não anuncia"
        // para impressora que tem frente e verso.
        let brother = "PageSize/Media Size: *A4 Letter Legal\n\
                       BRDuplex/Two-Sided: DuplexTumble *DuplexNoTumble None\n\
                       BRInputSlot/Paper Source: AutoSelect *Tray1 Manual\n";
        assert_eq!(
            super::parse_duplex_options(brother),
            Some(vec![Duplex::OneSided, Duplex::ShortEdge, Duplex::LongEdge])
        );
        // `sides` só com um lado, mas PPD anunciando duplex:
        // junta os dois anúncios, não descarta o segundo.
        let mixed = "sides/Two-Sided Printing: *one-sided\n\
                     Duplex/Double-Sided Printing: *None DuplexNoTumble\n";
        assert_eq!(
            super::parse_duplex_options(mixed),
            Some(vec![Duplex::OneSided, Duplex::LongEdge])
        );
        // Sem frente e verso: IPP só um lado, e PPD sem opção
        // nenhuma de duplex — resposta é só um lado (manual
        // continua oferecido), não dúvida.
        let ipp_one = "sides/Two-Sided Printing: *one-sided\n";
        assert_eq!(
            super::parse_duplex_options(ipp_one),
            Some(vec![Duplex::OneSided])
        );
        let ppd_none = "PageSize/Media Size: *A4 Letter\n\
                        InputSlot/Media Source: *Tray1 Manual\n\
                        ColorModel/Color Mode: Gray *RGB\n";
        assert_eq!(
            super::parse_duplex_options(ppd_none),
            Some(vec![Duplex::OneSided])
        );
        // Saída vazia: não deu para descobrir.
        assert_eq!(super::parse_duplex_options(""), None);
    }

    #[test]
    fn duplex_detection_runs_lpoptions_for_the_printer() {
        // Dublê fiel do comando: recebe `-p <fila> -l` e
        // responde como o CUPS de uma fila com duplex e de
        // outra sem.
        let directory = temp_work_dir("lpoptions-duplex");
        let lpoptions = write_mock_lp(
            &directory,
            "lpoptions",
            "case \"$*\" in\n\
             *ComDuplex*) printf 'PageSize/Media Size: *A4\\nBRDuplex/Two-Sided: *None DuplexNoTumble DuplexTumble\\nBRInputSlot/Paper Source: AutoSelect *Tray1 Manual\\nBRMediaType/Media Type: *Plain Glossy\\n' ;;\n\
             *SemDuplex*) printf 'PageSize/Media Size: *A4\\nsides/Two-Sided Printing: *one-sided\\n' ;;\n\
             *) exit 1 ;;\n\
             esac",
        );
        let backend = PrintBackend {
            lp: None,
            lpstat: None,
            lpoptions: Some(lpoptions),
            cancel: None,
        };
        assert_eq!(
            super::printer_duplex_options(&backend, "ComDuplex"),
            Some(vec![Duplex::OneSided, Duplex::LongEdge, Duplex::ShortEdge])
        );
        assert_eq!(
            super::printer_duplex_options(&backend, "SemDuplex"),
            Some(vec![Duplex::OneSided])
        );
        // A mesma consulta traz todas as opções anunciadas;
        // papel e duplex vêm marcados como espelho da Página.
        let announcement =
            super::printer_announcement(&backend, "ComDuplex").expect("announcement from mock");
        let names: Vec<&str> = announcement
            .options
            .iter()
            .map(|option| option.name.as_str())
            .collect();
        assert_eq!(
            names,
            ["PageSize", "BRDuplex", "BRInputSlot", "BRMediaType"]
        );
        assert!(announcement.options[0].controlled_in_dialog);
        assert!(announcement.options[1].controlled_in_dialog);
        assert!(!announcement.options[2].controlled_in_dialog);
        assert_eq!(announcement.options[2].default, "Tray1");
        // Fila que o CUPS não conhece: comando falha, dúvida.
        assert_eq!(super::printer_duplex_options(&backend, "Sumiu"), None);
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn announcement_shows_model_switching_between_two_queues() {
        // Duas filas dublê: a padrão anuncia modelo no
        // `lpstat -l`; a segunda, não — o modelo dela vem dos
        // atributos. Trocar de fila mostra o modelo de cada uma.
        let directory = temp_work_dir("duas-filas");
        let lpoptions = write_mock_lp(
            &directory,
            "lpoptions",
            "case \"$*\" in\n\
             *Padrao*-l*) printf 'PageSize/Media Size: *A4\\nOutputBin/Output Tray: *FaceDown FaceUp\\n' ;;\n\
             *Segunda*-l*) printf 'PageSize/Media Size: *A4\\nOutputBin/Output Tray: *FaceUp FaceDown\\n' ;;\n\
             *Padrao*) printf \"printer-make-and-model='Brother DCP-L2540DW' printer-state=3\\n\" ;;\n\
             *Segunda*) printf \"printer-make-and-model='HP LaserJet Pro M404dn' printer-state=3 ppd-name=everywhere\\n\" ;;\n\
             *) exit 1 ;;\n\
             esac",
        );
        let lpstat = write_mock_lp(
            &directory,
            "lpstat",
            "case \"$*\" in\n\
             *'-v'*Segunda*) printf 'device for Segunda: ipp://192.168.0.20:631/ipp/print\\n' ;;\n\
             *'-v'*Padrao*) printf 'device for Padrao: usb://Brother/DCP-L2540DW?serial=XYZ\\n' ;;\n\
             *Padrao*) printf 'printer Padrao is idle.  enabled since today\\n\\tDescription: Brother DCP-L2540DW\\n\\tDevice URI: usb://Brother/DCP-L2540DW?serial=XYZ\\n' ;;\n\
             *Segunda*) printf 'printer Segunda is idle.  enabled since today\\n\\tDescription: HP LaserJet Pro M404dn\\n\\tDevice URI: ipp://192.168.0.20:631/ipp/print\\n' ;;\n\
             *) exit 1 ;;\n\
             esac",
        );
        let backend = PrintBackend {
            lp: None,
            lpstat: Some(lpstat),
            lpoptions: Some(lpoptions),
            cancel: None,
        };
        let padrao = super::printer_announcement(&backend, "Padrao").expect("padrão");
        assert_eq!(padrao.info.model.as_deref(), Some("Brother DCP-L2540DW"));
        assert_eq!(padrao.info.state.as_deref(), Some("Ready"));
        let segunda = super::printer_announcement(&backend, "Segunda").expect("segunda");
        assert_eq!(
            segunda.info.model.as_deref(),
            Some("HP LaserJet Pro M404dn")
        );
        assert_eq!(segunda.info.state.as_deref(), Some("Ready"));
        // Endereço e driver da segunda fila aparecem: endereço
        // pelo "Device URI"/`lpstat -v`, driver pelo anúncio.
        assert_eq!(segunda.info.address.as_deref(), Some("192.168.0.20"));
        assert_eq!(
            segunda.info.driver.as_deref(),
            Some("Built-in (no driver needed)")
        );
        assert_eq!(padrao.info.address.as_deref(), Some("Brother DCP-L2540DW"));
        // Bandeja de saída anunciada nas duas, valor traduzido.
        assert_eq!(segunda.options[1].default, "FaceUp");
        assert_eq!(
            crate::printer_options::value_label(&segunda.options[1].default),
            "Face up"
        );
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn printer_announcement_is_remembered_for_the_next_opening() {
        // Reabrir o diálogo dentro da validade nasce com o
        // anúncio pronto, sem esperar a sonda — mas só o
        // completo se guarda. Parcial (só modelo e estado, a
        // Epson temporária da captura) e "não descobriu nada"
        // não entram: guardar o parcial fazia a aba de opções
        // nascer vazia de novo sem sondar outra vez.
        let complete = super::PrinterAnnouncement {
            duplex: Some(vec![Duplex::OneSided, Duplex::LongEdge]),
            options: crate::printer_options::parse_printer_options(
                "InputSlot/Paper Source: *Tray1 Manual\n",
            ),
            info: crate::printer_options::PrinterSystemInfo {
                model: Some("EPSON L3250 Series".to_string()),
                state: Some("Ready".to_string()),
                location: None,
                connection: Some("Network".to_string()),
                address: Some("192.168.0.30".to_string()),
                driver: Some("Built-in (no driver needed)".to_string()),
            },
            printable_areas: Vec::new(),
        };
        super::remember_printer_announcement("CacheTeste", Some(complete.clone()));
        assert_eq!(
            super::cached_printer_announcement("CacheTeste"),
            Some(Some(complete))
        );
        let partial = super::PrinterAnnouncement {
            duplex: None,
            options: Vec::new(),
            info: crate::printer_options::PrinterSystemInfo {
                model: Some("EPSON_L3250_Series".to_string()),
                state: Some("Ready".to_string()),
                ..Default::default()
            },
            printable_areas: Vec::new(),
        };
        super::remember_printer_announcement("CacheTesteParcial", Some(partial.clone()));
        assert_eq!(
            super::cached_printer_announcement("CacheTesteParcial"),
            None
        );
        // Parcial é último conhecido: nasce com ele e confere
        // depois, sem mexida no combo de papel.
        assert_eq!(
            super::last_known_printer_announcement("CacheTesteParcial"),
            Some(partial)
        );
        super::remember_printer_announcement("CacheTesteVazia", None);
        assert_eq!(super::cached_printer_announcement("CacheTesteVazia"), None);
        assert_eq!(super::cached_printer_announcement("CacheTesteNunca"), None);
    }

    #[test]
    fn epson_temporary_queue_is_completed_by_the_fallback() {
        // A captura: Epson temporária de rede — `lpstat` local
        // só modelo (= nome da fila) e estado, endereço
        // `implicitclass`, e o `lpoptions` falhando ao criar a
        // fila. A reserva completa endereço, driver e opções.
        let directory = temp_work_dir("epson-temporaria");
        let lpoptions = write_mock_lp(
            &directory,
            "lpoptions",
            "echo 'lpoptions: Unable to get PPD file for EPSON_L3250_Series' >&2\nexit 1",
        );
        let lpstat = write_mock_lp(
            &directory,
            "lpstat",
            "case \"$*\" in\n\
             *'-v'*) printf 'device for EPSON_L3250_Series: implicitclass://EPSON_L3250_Series/\\n' ;;\n\
             *) printf 'printer EPSON_L3250_Series is idle.  enabled since today\\n\\tDescription: EPSON_L3250_Series\\n\\tLocation: \\n\\tDevice URI: implicitclass://EPSON_L3250_Series/\\n\\tAlerts: none\\n' ;;\n\
             esac",
        );
        let backend = PrintBackend {
            lp: None,
            lpstat: Some(lpstat),
            lpoptions: Some(lpoptions),
            cancel: None,
        };
        let fallback = |_: &str| {
            Some(crate::printer_fallback::PrinterFallback {
                info: crate::printer_options::PrinterSystemInfo {
                    model: Some("EPSON L3250 Series".to_string()),
                    state: Some("Ready".to_string()),
                    location: None,
                    connection: Some("Network".to_string()),
                    address: Some("EPSON L3250 Series._ipp._tcp.local".to_string()),
                    driver: None,
                },
                options: crate::printer_options::parse_printer_options(
                    "media-source/Media Source: *main manual\n\
                     media-type/Media Type: *stationery photographic-glossy envelope\n",
                ),
                duplex: Some(vec![Duplex::OneSided, Duplex::LongEdge]),
            })
        };
        let announcement = super::printer_announcement_inner(
            &backend,
            "EPSON_L3250_Series",
            Duration::from_secs(5),
            &fallback,
        )
        .expect("anúncio da Epson");
        // Modelo do caminho comum fica; endereço e opções vêm
        // da reserva; driver é o da fila sem driver.
        assert_eq!(
            announcement.info.model.as_deref(),
            Some("EPSON_L3250_Series")
        );
        assert_eq!(announcement.info.state.as_deref(), Some("Ready"));
        assert_eq!(
            announcement.info.address.as_deref(),
            Some("EPSON L3250 Series._ipp._tcp.local")
        );
        assert_eq!(
            announcement.info.driver.as_deref(),
            Some("Built-in (no driver needed)")
        );
        let names: Vec<&str> = announcement
            .options
            .iter()
            .map(|option| option.name.as_str())
            .collect();
        assert_eq!(names, ["media-source", "media-type"]);
        assert_eq!(
            announcement.duplex,
            Some(vec![Duplex::OneSided, Duplex::LongEdge])
        );
        assert!(super::announcement_is_complete(&Some(announcement)));
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn announcement_probes_run_together_not_one_after_another() {
        // Cada sonda dorme 1s: juntas, o anúncio volta em
        // pouco mais de 1s; uma depois da outra passaria de 4s.
        let directory = temp_work_dir("sondas-juntas");
        let lpoptions = write_mock_lp(
            &directory,
            "lpoptions",
            "sleep 1\n\
             case \"$*\" in\n\
             *'-l'*) printf 'InputSlot/Paper Source: *Tray1 Manual\\n' ;;\n\
             *) printf \"printer-make-and-model='Canon G4010 series' printer-state=3 ppd-name=everywhere\\n\" ;;\n\
             esac",
        );
        let lpstat = write_mock_lp(
            &directory,
            "lpstat",
            "sleep 1\n\
             case \"$*\" in\n\
             *'-v'*) printf 'device for Canon: dnssd://Canon%%20G4010%%20series._ipp._tcp.local/\\n' ;;\n\
             *) printf 'printer Canon is idle.  enabled since today\\n\\tDescription: Canon G4010 series\\n\\tDevice URI: dnssd://Canon%%20G4010%%20series._ipp._tcp.local/\\n' ;;\n\
             esac",
        );
        let backend = PrintBackend {
            lp: None,
            lpstat: Some(lpstat),
            lpoptions: Some(lpoptions),
            cancel: None,
        };
        let started = Instant::now();
        let announcement =
            super::printer_announcement_inner(&backend, "Canon", Duration::from_secs(5), &|_| None)
                .expect("anúncio");
        assert!(
            started.elapsed() < Duration::from_millis(2500),
            "sondas demoraram {:?}",
            started.elapsed()
        );
        assert_eq!(announcement.options.len(), 1);
        assert!(super::announcement_is_complete(&Some(announcement)));
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn print_to_file_respects_paper_orientation_and_selection() {
        // small.pdf é Carta em pé, 6 páginas. Salvar em A3 paisagem
        // gera arquivo A3 paisagem de verdade (antes copiava o
        // original em silêncio).
        let directory = temp_work_dir("file-fidelity");
        let destination = directory.join("a3-paisagem.pdf");
        let options = PrintOptions {
            paper: super::PAPER_A3.clone(),
            orientation: PrintOrientation::Landscape,
            ..PrintOptions::default()
        };
        let outcome = print_to_file(
            Path::new("tests/fixtures/small.pdf"),
            &destination,
            &options,
            &AtomicBool::new(false),
            render_deadline(),
        )
        .expect("save A3 landscape");
        assert_eq!(outcome.path, super::PrintPathKind::RenderedToFile);
        let (document, _guard) = open_rendered(&destination);
        assert_eq!(document.n_pages(), 6);
        assert_eq!(
            document.page(0).expect("page").size(),
            (1191.0, 842.0),
            "A3 landscape sheet"
        );
        drop(document);

        // Intervalo + ímpares + cinza + margem: só as páginas pedidas.
        let destination = directory.join("trecho.pdf");
        let options = PrintOptions {
            page_range: Some((2, 6)),
            page_set: PageSet::Odd,
            color: PrintColor::Grayscale,
            margin_mm: 10.0,
            ..PrintOptions::default()
        };
        print_to_file(
            Path::new("tests/fixtures/small.pdf"),
            &destination,
            &options,
            &AtomicBool::new(false),
            render_deadline(),
        )
        .expect("save selection");
        let (document, _guard) = open_rendered(&destination);
        assert_eq!(
            document.n_pages(),
            2,
            "odd pages of range 2-6: pages 3 and 5"
        );
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn print_to_file_never_overwrites_without_confirmation() {
        let directory = temp_work_dir("file-overwrite");
        let destination = directory.join("saida.pdf");
        std::fs::write(&destination, b"conteudo antigo").expect("write existing");
        let error = print_to_file(
            Path::new("tests/fixtures/small.pdf"),
            &destination,
            &PrintOptions::default(),
            &AtomicBool::new(false),
            render_deadline(),
        )
        .expect_err("existing destination must be refused");
        assert_eq!(error.kind, super::PrintErrorKind::DestinationExists);
        assert_eq!(
            std::fs::read(&destination).expect("read existing"),
            b"conteudo antigo",
            "previous file intact"
        );

        // Com confirmação explícita, substitui — e não sobra
        // temporário na pasta.
        let options = PrintOptions {
            overwrite_existing: true,
            ..PrintOptions::default()
        };
        print_to_file(
            Path::new("tests/fixtures/small.pdf"),
            &destination,
            &options,
            &AtomicBool::new(false),
            render_deadline(),
        )
        .expect("overwrite confirmed");
        assert_ne!(
            std::fs::read(&destination).expect("read new"),
            b"conteudo antigo"
        );
        let leftovers: Vec<_> = std::fs::read_dir(&directory)
            .expect("list dir")
            .filter_map(|entry| entry.ok())
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .contains("bigpdfview-tmp")
            })
            .collect();
        assert!(
            leftovers.is_empty(),
            "temporary file left over: {leftovers:?}"
        );
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn print_to_file_cancelled_keeps_previous_file() {
        // Escrita atômica: cancelar no meio não destrói o arquivo
        // anterior nem deixa PDF parcial com nome bom.
        let directory = temp_work_dir("file-atomic");
        let destination = directory.join("saida.pdf");
        std::fs::write(&destination, b"conteudo antigo").expect("write existing");
        let options = PrintOptions {
            overwrite_existing: true,
            pages_per_sheet: 2,
            ..PrintOptions::default()
        };
        let error = print_to_file(
            Path::new("tests/fixtures/small.pdf"),
            &destination,
            &options,
            &AtomicBool::new(true),
            render_deadline(),
        )
        .expect_err("cancelled save must fail");
        assert_eq!(error.kind, super::PrintErrorKind::Cancelled);
        assert_eq!(
            std::fs::read(&destination).expect("read existing"),
            b"conteudo antigo"
        );
        let leftovers: Vec<_> = std::fs::read_dir(&directory)
            .expect("list dir")
            .filter_map(|entry| entry.ok())
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .contains("bigpdfview-tmp")
            })
            .collect();
        assert!(
            leftovers.is_empty(),
            "temporary file left over: {leftovers:?}"
        );
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[cfg(unix)]
    #[test]
    fn print_to_file_symlink_destination_replaces_link_not_target() {
        let directory = temp_work_dir("file-symlink");
        let target = directory.join("alvo.pdf");
        std::fs::write(&target, b"alvo intacto").expect("write target");
        let link = directory.join("atalho.pdf");
        std::os::unix::fs::symlink(&target, &link).expect("create symlink");
        let options = PrintOptions {
            overwrite_existing: true,
            ..PrintOptions::default()
        };
        print_to_file(
            Path::new("tests/fixtures/small.pdf"),
            &link,
            &options,
            &AtomicBool::new(false),
            render_deadline(),
        )
        .expect("save over symlink");
        assert_eq!(
            std::fs::read(&target).expect("read target"),
            b"alvo intacto"
        );
        assert!(
            !std::fs::symlink_metadata(&link)
                .expect("link metadata")
                .file_type()
                .is_symlink(),
            "the symlink became a real file"
        );
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn two_up_sheets_are_landscape_and_last_sheet_keeps_the_grid() {
        // 3 páginas a 2 por folha: 2 folhas paisagem; a última, com
        // uma página só, continua na grade (prévia da folha 2 também
        // é paisagem, não folha cheia em pé).
        let source = PdfFixture::create();
        let destination = TemporaryPdf::create().expect("reserve destination");
        let options = PrintOptions {
            pages_per_sheet: 2,
            ..PrintOptions::default()
        };
        render_for_printing(
            &source.0 .0,
            &destination.0,
            &options,
            &AtomicBool::new(false),
            render_deadline(),
        )
        .expect("render two-up");
        let (document, _guard) = open_rendered(&destination.0);
        assert_eq!(document.n_pages(), 2);
        for index in 0..2 {
            assert_eq!(
                document.page(index).expect("sheet").size(),
                (842.0, 595.0),
                "sheet {index} landscape"
            );
        }
        drop(document);

        let last = super::render_print_preview_sheet(&source.0 .0, &options, 1, 400)
            .expect("preview last sheet");
        assert!(
            last.width > last.height,
            "last sheet landscape in the preview"
        );
        let error = super::render_print_preview_sheet(&source.0 .0, &options, 2, 400)
            .expect_err("sheet out of range must be a clear error");
        assert!(error.contains("does not exist"), "{error}");
    }

    #[test]
    fn benchmark_fast_path_vs_raster_on_477_pages() {
        let directory = temp_work_dir("bench");
        let (backend, _lp) =
            mock_backend(&directory, "lp", "echo 'request id is Mock-1 (1 file(s))'");
        let service = PrintService::with_backend_and_timeouts(
            backend,
            Duration::from_secs(30),
            DEFAULT_JOB_TIMEOUT,
        )
        .expect("start print service");
        service.register_owner(1, None);
        let fixture = PathBuf::from("tests/fixtures/large-long.pdf");
        assert!(fixture.is_file(), "477-page fixture missing");

        let started = Instant::now();
        service
            .submit_for_owner(1, fixture.clone(), PrintOptions::default())
            .expect("submit fast print job");
        let outcome =
            wait_for_outcome(&service, Duration::from_secs(60)).expect("fast print outcome");
        let fast_elapsed = started.elapsed();
        assert!(
            outcome.message.contains("sent to the printer as it is"),
            "unexpected outcome: {}",
            outcome.message
        );

        let raster_options = PrintOptions {
            pages_per_sheet: 2,
            ..PrintOptions::default()
        };
        let destination = TemporaryPdf::create().expect("reserve raster output");
        let started = Instant::now();
        render_for_printing(
            &fixture,
            &destination.0,
            &raster_options,
            &AtomicBool::new(false),
            Instant::now() + Duration::from_secs(600),
        )
        .expect("render raster fallback for benchmark");
        let raster_elapsed = started.elapsed();
        let (document, _guard) = open_rendered(&destination.0);
        assert_eq!(document.n_pages(), 239);

        eprintln!(
            "BENCHMARK 477 pages: fast path = {:?} | raster 2 per sheet = {:?} | ratio = {:.1}x",
            fast_elapsed,
            raster_elapsed,
            raster_elapsed.as_secs_f64() / fast_elapsed.as_secs_f64().max(0.001)
        );
        assert!(
            fast_elapsed < raster_elapsed,
            "fast path ({fast_elapsed:?}) should beat raster ({raster_elapsed:?})"
        );
        let _ = std::fs::remove_dir_all(&directory);
        assert!(
            fast_elapsed < Duration::from_secs(10),
            "fast path took too long: {fast_elapsed:?}"
        );
    }
    // ---- Lote 1: silenciosos da impressão (regressões) ----

    /// Corpo de `lp` falso que guarda os bytes de cada arquivo
    /// recebido (`captured-N.pdf`), para provar o que foi enviado.
    fn capturing_lp_body(directory: &Path) -> String {
        format!(
            "for last; do :; done\n\
             n=$(cat '{0}/count' 2>/dev/null || echo 0); n=$((n+1)); \
             echo $n > '{0}/count'; cp \"$last\" \"{0}/captured-$n.pdf\"\n\
             echo 'request id is Mock-1 (1 file(s))'",
            directory.display()
        )
    }

    fn capturing_service(directory: &Path) -> PrintService {
        let (backend, _lp) = mock_backend(directory, "lp", &capturing_lp_body(directory));
        let service = PrintService::with_backend_and_timeouts(
            backend,
            Duration::from_secs(10),
            DEFAULT_JOB_TIMEOUT,
        )
        .expect("start capturing print service");
        service.register_owner(1, None);
        service
    }

    fn submit_and_wait(
        service: &PrintService,
        path: PathBuf,
        options: PrintOptions,
    ) -> Result<super::PrintOutcome, super::PrintFailure> {
        service
            .submit_for_owner(1, path, options)
            .expect("submit print job");
        wait_for_outcome(service, Duration::from_secs(30))
    }

    fn captured_text(path: &Path, page_index: i32) -> String {
        let receiver = crate::poppler_service::PopplerService::global().selected_text(
            1,
            path.to_path_buf(),
            page_index,
            (0.0, 0.0),
            (2000.0, 2000.0),
            false,
            Arc::new(|| {}),
        );
        match receiver
            .recv_timeout(Duration::from_secs(15))
            .expect("selected text reply")
            .expect("selected text")
        {
            crate::page_ops::SelectedText::Text { text, .. } => text,
            other => panic!("expected text on page {page_index}, got {other:?}"),
        }
    }

    fn decode_base64_fixture(name: &str) -> Vec<u8> {
        fn value(byte: u8) -> Option<u8> {
            match byte {
                b'A'..=b'Z' => Some(byte - b'A'),
                b'a'..=b'z' => Some(byte - b'a' + 26),
                b'0'..=b'9' => Some(byte - b'0' + 52),
                b'+' => Some(62),
                b'/' => Some(63),
                _ => None,
            }
        }
        let encoded =
            std::fs::read_to_string(format!("tests/fixtures/{name}")).expect("read b64 fixture");
        let mut out = Vec::new();
        let (mut acc, mut nbits) = (0u32, 0u32);
        for &byte in encoded.as_bytes() {
            if byte == b'=' {
                break;
            }
            let Some(v) = value(byte) else { continue };
            acc = (acc << 6) | u32::from(v);
            nbits += 6;
            if nbits >= 8 {
                nbits -= 8;
                out.push((acc >> nbits) as u8);
            }
        }
        out
    }

    /// PDF numerado gerado no teste: `pages` folhas A4 com
    /// "Pagina N" bem visível.
    fn write_numbered_pdf(path: &Path, pages: u32) {
        let surface = PdfSurface::new(595.0, 842.0, path).expect("create numbered PDF");
        for page in 1..=pages {
            if page > 1 {
                surface.set_size(595.0, 842.0).expect("page size");
            }
            let context = Context::new(&surface).expect("numbered context");
            context.set_font_size(48.0);
            context.move_to(72.0, 144.0);
            context
                .show_text(&format!("Pagina {page}"))
                .expect("draw page number");
            context.show_page().expect("finish page");
        }
        surface.finish();
    }

    fn ink_width(image: &super::PreviewImage) -> i32 {
        let (mut min_x, mut max_x) = (image.width, -1);
        for y in 0..image.height {
            for x in 0..image.width {
                let offset = y as usize * image.stride + x as usize * 4;
                if image.pixels[offset..offset + 3] != [255, 255, 255] {
                    min_x = min_x.min(x);
                    max_x = max_x.max(x);
                }
            }
        }
        (max_x - min_x + 1).max(0)
    }

    #[test]
    fn percent_80_is_composed_locally_and_sent_at_fixed_100() {
        let directory = temp_work_dir("percent80");
        let source = directory.join("doc.pdf");
        write_numbered_pdf(&source, 2);
        let original = std::fs::read(&source).unwrap();
        let service = capturing_service(&directory);
        let outcome = submit_and_wait(
            &service,
            source.clone(),
            PrintOptions {
                scale: PrintScale::Percent(80),
                printer: Some("Escritorio".to_string()),
                copies: 2,
                collate: false,
                duplex: Duplex::LongEdge,
                ..PrintOptions::default()
            },
        )
        .expect("percent print outcome");
        assert_eq!(outcome.path, PrintPathKind::RenderedThenCups);
        let log = std::fs::read_to_string(directory.join("lp.log")).unwrap();
        assert!(log.contains("scaling=100"), "{log}");
        assert!(log.contains("print-scaling=none"), "{log}");
        assert!(!log.contains("scaling=80"), "{log}");
        // Papel/orientação/cópias/duplex escolhidos sobrevivem à
        // composição: quem muda é só a escala, aplicada aqui.
        assert!(log.contains("-n"), "{log}");
        assert!(log.contains("Collate=False"), "{log}");
        assert!(log.contains("sides=two-sided-long-edge"), "{log}");
        assert!(log.contains("media=A4"), "{log}");
        // O arquivo enviado não é o original: já vem composto a 80%.
        let captured = directory.join("captured-1.pdf");
        assert_ne!(std::fs::read(&captured).unwrap(), original);
        assert!(captured_text(&captured, 0).contains("Pagina 1"));
        // A prévia a 80% mostra o conteúdo menor que a 100%: é a
        // mesma geometria da composição enviada.
        let at_80 = render_print_preview(
            &source,
            &PrintOptions {
                scale: PrintScale::Percent(80),
                ..PrintOptions::default()
            },
            800,
        )
        .expect("preview 80");
        let at_100 = render_print_preview(
            &source,
            &PrintOptions {
                scale: PrintScale::Percent(100),
                ..PrintOptions::default()
            },
            800,
        )
        .expect("preview 100");
        assert!(
            ink_width(&at_80) < ink_width(&at_100) * 9 / 10,
            "80% should shrink: {} vs {}",
            ink_width(&at_80),
            ink_width(&at_100)
        );
        service.shutdown();
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn percent_100_and_manual_fast_path_send_original_bytes() {
        let directory = temp_work_dir("fast-bytes");
        let fixture = PathBuf::from("tests/fixtures/small.pdf");
        let original = std::fs::read(&fixture).unwrap();
        let service = capturing_service(&directory);
        // Percentual 100: caminho rápido, bytes do original.
        let outcome = submit_and_wait(
            &service,
            fixture.clone(),
            PrintOptions {
                scale: PrintScale::Percent(100),
                ..PrintOptions::default()
            },
        )
        .expect("percent 100 outcome");
        assert_eq!(outcome.path, PrintPathKind::DirectToCups);
        assert_eq!(
            std::fs::read(directory.join("captured-1.pdf")).unwrap(),
            original
        );
        // Manual ímpares/pares rápido, sem regressão: page-set
        // odd/even, verso reverso, bytes do original nas duas.
        for pass in [ManualPassKind::Front, ManualPassKind::Back] {
            let outcome = submit_and_wait(
                &service,
                fixture.clone(),
                PrintOptions {
                    manual_duplex_pass: Some(pass),
                    ..PrintOptions::default()
                },
            )
            .expect("manual fast outcome");
            assert_eq!(outcome.path, PrintPathKind::DirectToCups);
        }
        assert_eq!(
            std::fs::read(directory.join("captured-2.pdf")).unwrap(),
            original
        );
        assert_eq!(
            std::fs::read(directory.join("captured-3.pdf")).unwrap(),
            original
        );
        let log = std::fs::read_to_string(directory.join("lp.log")).unwrap();
        assert!(log.contains("page-set=odd"), "{log}");
        assert!(log.contains("page-set=even"), "{log}");
        assert!(log.contains("outputorder=reverse"), "{log}");
        assert!(log.contains("sides=one-sided"), "{log}");
        service.shutdown();
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn manual_percent_composes_front_and_back_in_order() {
        let directory = temp_work_dir("manual-percent");
        let source = directory.join("doc.pdf");
        write_numbered_pdf(&source, 5);
        let original = std::fs::read(&source).unwrap();
        let service = capturing_service(&directory);
        for pass in [ManualPassKind::Front, ManualPassKind::Back] {
            let outcome = submit_and_wait(
                &service,
                source.clone(),
                PrintOptions {
                    scale: PrintScale::Percent(80),
                    manual_duplex_pass: Some(pass),
                    ..PrintOptions::default()
                },
            )
            .expect("manual percent outcome");
            assert_eq!(outcome.path, PrintPathKind::RenderedThenCups);
        }
        // Frente composta: páginas 1, 3, 5. Verso composto já na
        // ordem da pilha virada: 4, 2. Nada é o original.
        let front = directory.join("captured-1.pdf");
        let back = directory.join("captured-2.pdf");
        assert_ne!(std::fs::read(&front).unwrap(), original);
        assert_ne!(std::fs::read(&back).unwrap(), original);
        for (page, expected) in [(0, "Pagina 1"), (1, "Pagina 3"), (2, "Pagina 5")] {
            assert!(captured_text(&front, page).contains(expected));
        }
        for (page, expected) in [(0, "Pagina 4"), (1, "Pagina 2")] {
            assert!(captured_text(&back, page).contains(expected));
        }
        let log = std::fs::read_to_string(directory.join("lp.log")).unwrap();
        assert!(!log.contains("scaling=80"), "{log}");
        assert!(log.contains("scaling=100"), "{log}");
        service.shutdown();
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn encrypted_opened_with_password_is_composed_never_sent_ciphered() {
        let directory = temp_work_dir("encrypted-print");
        let source = directory.join("protegido.pdf");
        std::fs::write(&source, decode_base64_fixture("encrypted.pdf.b64")).unwrap();
        let original = std::fs::read(&source).unwrap();
        // Abre com a senha (fica só na memória do serviço).
        crate::poppler_service::PopplerService::global()
            .open_and_validate(&source, Some("senha123"))
            .expect("open with password");
        let info = super::inspect_pdf(&source).expect("inspect encrypted");
        assert!(
            info.encrypted,
            "opened with a password must count as encrypted"
        );

        let service = capturing_service(&directory);
        // Mesmo sem a interface avisar (document_encrypted=false),
        // a execução inspeciona e compõe: nunca o cifrado ao CUPS.
        let outcome = submit_and_wait(&service, source.clone(), PrintOptions::default())
            .expect("encrypted print outcome");
        assert_eq!(outcome.path, PrintPathKind::RenderedThenCups);
        let captured = directory.join("captured-1.pdf");
        assert_ne!(std::fs::read(&captured).unwrap(), original);
        // O composto abre sem senha e tem o conteúdo de verdade.
        assert!(!super::inspect_pdf(&captured).unwrap().encrypted);
        assert!(captured_text(&captured, 0).contains("segredo"));
        // Senha nunca no argv.
        let log = std::fs::read_to_string(directory.join("lp.log")).unwrap();
        assert!(!log.contains("senha123"), "{log}");

        // Manual também compõe (uma página: passada da frente).
        let outcome = submit_and_wait(
            &service,
            source.clone(),
            PrintOptions {
                manual_duplex_pass: Some(ManualPassKind::Front),
                ..PrintOptions::default()
            },
        )
        .expect("encrypted manual outcome");
        assert_eq!(outcome.path, PrintPathKind::RenderedThenCups);
        assert_ne!(
            std::fs::read(directory.join("captured-2.pdf")).unwrap(),
            original
        );
        service.shutdown();
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn encrypted_without_opening_fails_clearly_before_any_lp() {
        let directory = temp_work_dir("encrypted-closed");
        let source = directory.join("fechado.pdf");
        std::fs::write(&source, decode_base64_fixture("encrypted.pdf.b64")).unwrap();
        let service = capturing_service(&directory);
        let failure = submit_and_wait(&service, source, PrintOptions::default())
            .expect_err("encrypted not opened must fail");
        assert!(
            failure.message.contains("enter the password"),
            "{}",
            failure.message
        );
        assert!(
            !directory.join("captured-1.pdf").exists(),
            "nothing may go to lp"
        );
        service.shutdown();
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn encrypted_that_opens_without_password_is_detected_by_restrictions() {
        // Abre sem senha, mas é cifrado com restrições (copiar não):
        // a inspeção detecta e a impressão compõe, sem falso
        // positivo para documento comum.
        let directory = temp_work_dir("encrypted-restricted");
        let source = directory.join("restrito.pdf");
        std::fs::write(&source, decode_base64_fixture("copia-proibida.pdf.b64")).unwrap();
        let original = std::fs::read(&source).unwrap();
        assert!(super::inspect_pdf(&source).unwrap().encrypted);
        assert!(
            !super::inspect_pdf(Path::new("tests/fixtures/small.pdf"))
                .unwrap()
                .encrypted
        );
        let service = capturing_service(&directory);
        let outcome = submit_and_wait(&service, source, PrintOptions::default())
            .expect("restricted print outcome");
        assert_eq!(outcome.path, PrintPathKind::RenderedThenCups);
        assert_ne!(
            std::fs::read(directory.join("captured-1.pdf")).unwrap(),
            original
        );
        service.shutdown();
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn saving_encrypted_plain_copy_keeps_password_rendered_warns_it_drops() {
        let directory = temp_work_dir("encrypted-save");
        let source = directory.join("protegido.pdf");
        std::fs::write(&source, decode_base64_fixture("encrypted.pdf.b64")).unwrap();
        let original = std::fs::read(&source).unwrap();
        crate::poppler_service::PopplerService::global()
            .open_and_validate(&source, Some("senha123"))
            .expect("open with password");
        let cancel = AtomicBool::new(false);

        // Cópia pura (papel Carta = tamanho do documento): mantém
        // a proteção, byte a byte, e diz que manteve.
        let copy_destination = directory.join("copia.pdf");
        let outcome = print_to_file(
            &source,
            &copy_destination,
            &PrintOptions {
                paper: super::PAPER_LETTER.clone(),
                ..PrintOptions::default()
            },
            &cancel,
            render_deadline(),
        )
        .expect("plain copy save");
        assert_eq!(outcome.path, PrintPathKind::PlainCopyToFile);
        assert!(outcome.message.contains("was kept"), "{}", outcome.message);
        assert_eq!(std::fs::read(&copy_destination).unwrap(), original);

        // Gerando arquivo novo (extrair): desprotege e avisa.
        let rendered_destination = directory.join("extraido.pdf");
        let outcome = print_to_file(
            &source,
            &rendered_destination,
            &PrintOptions {
                page_range: Some((1, 1)),
                orientation: PrintOrientation::Auto,
                preserve_page_sizes: true,
                ..PrintOptions::default()
            },
            &cancel,
            render_deadline(),
        )
        .expect("rendered save");
        assert_eq!(outcome.path, PrintPathKind::RenderedToFile);
        assert!(
            outcome
                .message
                .contains("does not have the original password"),
            "{}",
            outcome.message
        );
        assert!(!super::inspect_pdf(&rendered_destination).unwrap().encrypted);
        assert!(captured_text(&rendered_destination, 0).contains("segredo"));
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn extract_mixed_sizes_keeps_each_sheet_and_content() {
        let directory = temp_work_dir("extract-mixed");
        let source = directory.join("misto.pdf");
        // A5 + A3 + A4 deitado, texto no começo e no fim de cada
        // página: na folha errada, o fim some (era o defeito).
        let pages = [
            (420.0, 595.0, "Inicio A5", "Fim A5"),
            (842.0, 1191.0, "Inicio A3", "Fim A3"),
            (842.0, 595.0, "Inicio deitado", "Fim deitado"),
        ];
        let surface = PdfSurface::new(pages[0].0, pages[0].1, &source).expect("mixed PDF");
        for (index, (width, height, start, end)) in pages.into_iter().enumerate() {
            if index > 0 {
                surface.set_size(width, height).expect("mixed page size");
            }
            let context = Context::new(&surface).expect("mixed context");
            context.set_font_size(24.0);
            context.move_to(36.0, 48.0);
            context.show_text(start).expect("draw start");
            context.move_to(width - 220.0, height - 36.0);
            context.show_text(end).expect("draw end");
            context.show_page().expect("finish mixed page");
        }
        surface.finish();
        let original = std::fs::read(&source).unwrap();
        let destination = directory.join("extraidas.pdf");
        let options = PrintOptions {
            page_range: Some((1, 3)),
            orientation: PrintOrientation::Auto,
            scale: PrintScale::ActualSize,
            preserve_page_sizes: true,
            ..PrintOptions::default()
        };
        let cancel = AtomicBool::new(false);
        // Sobrescrever sem confirmar: recusado, destino intacto.
        std::fs::write(&destination, b"ocupado").unwrap();
        let failure = print_to_file(&source, &destination, &options, &cancel, render_deadline())
            .expect_err("overwrite without confirmation");
        assert_eq!(failure.kind, super::PrintErrorKind::DestinationExists);
        assert_eq!(std::fs::read(&destination).unwrap(), b"ocupado");

        let mut confirmed = options.clone();
        confirmed.overwrite_existing = true;
        print_to_file(
            &source,
            &destination,
            &confirmed,
            &cancel,
            render_deadline(),
        )
        .expect("extract mixed");
        // Original intacto, folhas fiéis na ordem, conteúdo inteiro.
        assert_eq!(std::fs::read(&source).unwrap(), original);
        let (document, _guard) = open_rendered(&destination);
        assert_eq!(document.n_pages(), 3);
        for (index, (width, height, start, end)) in pages.into_iter().enumerate() {
            assert_eq!(
                document.page(index as i32).unwrap().size(),
                (width, height),
                "sheet {} at its own size",
                index + 1
            );
            let text = captured_text(&destination, index as i32);
            assert!(text.contains(start), "page {}: {text}", index + 1);
            assert!(text.contains(end), "page {} cut off: {text}", index + 1);
        }
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn extract_rotated_page_keeps_landscape_sheet_and_content() {
        // Página com /Rotate 90: a folha extraída sai deitada, com
        // o conteúdo, sem corte.
        let directory = temp_work_dir("extract-rotated");
        let source = directory.join("girada.pdf");
        std::fs::write(&source, rotated_page_pdf()).unwrap();
        let destination = directory.join("extraida.pdf");
        print_to_file(
            &source,
            &destination,
            &PrintOptions {
                page_range: Some((1, 1)),
                orientation: PrintOrientation::Auto,
                scale: PrintScale::ActualSize,
                preserve_page_sizes: true,
                ..PrintOptions::default()
            },
            &AtomicBool::new(false),
            render_deadline(),
        )
        .expect("extract rotated");
        let (document, _guard) = open_rendered(&destination);
        assert_eq!(document.n_pages(), 1);
        assert_eq!(document.page(0).unwrap().size(), (842.0, 595.0));
        assert!(captured_text(&destination, 0).contains("Pagina girada"));
        let _ = std::fs::remove_dir_all(&directory);
    }

    /// PDF mínimo de uma página A4 em pé com `/Rotate 90`.
    fn rotated_page_pdf() -> Vec<u8> {
        let content = "BT /F1 24 Tf 72 720 Td (Pagina girada) Tj ET";
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Rotate 90 \
             /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>"
                .to_string(),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
            format!(
                "<< /Length {} >>\nstream\n{content}\nendstream",
                content.len()
            ),
        ];
        let mut pdf = String::from("%PDF-1.4\n");
        let mut offsets = Vec::new();
        for (index, object) in objects.iter().enumerate() {
            offsets.push(pdf.len());
            pdf.push_str(&format!("{} 0 obj\n{object}\nendobj\n", index + 1));
        }
        let xref = pdf.len();
        pdf.push_str(&format!(
            "xref\n0 {}\n0000000000 65535 f \n",
            objects.len() + 1
        ));
        for offset in offsets {
            pdf.push_str(&format!("{offset:010} 00000 n \n"));
        }
        pdf.push_str(&format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        ));
        pdf.into_bytes()
    }

    #[test]
    fn saving_percent_matches_preview_geometry() {
        // Salvar percentual já compunha: prévia e arquivo têm a
        // mesma folha e o mesmo conteúdo encolhido.
        let directory = temp_work_dir("save-percent");
        let source = directory.join("doc.pdf");
        write_numbered_pdf(&source, 1);
        let destination = directory.join("salvo.pdf");
        let options = PrintOptions {
            scale: PrintScale::Percent(80),
            ..PrintOptions::default()
        };
        print_to_file(
            &source,
            &destination,
            &options,
            &AtomicBool::new(false),
            render_deadline(),
        )
        .expect("save percent");
        let (document, _guard) = open_rendered(&destination);
        assert_eq!(document.page(0).unwrap().size(), (595.0, 842.0));
        assert!(captured_text(&destination, 0).contains("Pagina 1"));
        let preview = render_print_preview(&source, &options, 800).expect("preview percent");
        let saved = render_print_preview(&destination, &PrintOptions::default(), 800)
            .expect("preview saved");
        assert!(
            (ink_width(&preview) - ink_width(&saved)).abs() <= 3,
            "preview {} vs file {}",
            ink_width(&preview),
            ink_width(&saved)
        );
        let _ = std::fs::remove_dir_all(&directory);
    }
}
