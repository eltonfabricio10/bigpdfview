//! Impressão: envio rápido do PDF original ao CUPS (`lp`) e rasterização
//! de fallback (páginas por folha, cinza, margens) com o Poppler.
//!
//! Caminho rápido: quando as opções permitem, o PDF original é enviado
//! direto ao CUPS sem renderizar nenhuma página — é assim que um documento
//! grande vai rápido para a impressora. Só renderizamos quando o modo exige
//! (páginas por folha, escala de cinza ou margens) ou para imprimir em
//! arquivo com alterações.

use cairo::{Context, Format, ImageSurface, PdfSurface};
use gtk4::gio;
use gtk4::gio::prelude::*;
use poppler::Document;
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
/// Espaço entre páginas dentro de uma folha com várias páginas (em pontos).
const SHEET_GUTTER_POINTS: f64 = 6.0;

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
    /// Ajusta a página à área imprimível da folha.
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
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PaperSize {
    pub name: &'static str,
    pub media: &'static str,
    pub width_points: f64,
    pub height_points: f64,
}

pub const PAPER_A4: PaperSize = PaperSize {
    name: "A4",
    media: "A4",
    width_points: 595.0,
    height_points: 842.0,
};
pub const PAPER_LETTER: PaperSize = PaperSize {
    name: "Carta",
    media: "Letter",
    width_points: 612.0,
    height_points: 792.0,
};
pub const PAPER_LEGAL: PaperSize = PaperSize {
    name: "Ofício",
    media: "Legal",
    width_points: 612.0,
    height_points: 1008.0,
};
pub const PAPER_A5: PaperSize = PaperSize {
    name: "A5",
    media: "A5",
    width_points: 420.0,
    height_points: 595.0,
};
pub const PAPER_A3: PaperSize = PaperSize {
    name: "A3",
    media: "A3",
    width_points: 842.0,
    height_points: 1191.0,
};

pub const PAPER_SIZES: [PaperSize; 5] = [PAPER_A4, PAPER_LETTER, PAPER_LEGAL, PAPER_A5, PAPER_A3];

pub fn paper_size_by_name(name: &str) -> PaperSize {
    PAPER_SIZES
        .iter()
        .find(|paper| paper.name == name || paper.media.eq_ignore_ascii_case(name))
        .copied()
        .unwrap_or(PAPER_A4)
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
    /// Margem uniforme em milímetros (0 = sem margem extra).
    pub margin_mm: f64,
    /// Páginas por folha: 1, 2, 4, 6, 9 ou 16.
    pub pages_per_sheet: u32,
    pub sheet_order: SheetOrder,
    pub color: PrintColor,
    pub duplex: Duplex,
    /// Rotação pedida pelo usuário (0, 90, 180 ou 270 graus).
    pub rotation: i32,
}

impl PrintOptions {
    pub fn normalized(&self) -> Self {
        let mut normalized = self.clone();
        normalized.page_range = normalized.page_range.map(|(start, end)| {
            let start = start.max(1);
            (start, end.max(start))
        });
        normalized.copies = normalized.copies.max(1);
        normalized.margin_mm = normalized.margin_mm.clamp(0.0, 50.0);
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
            paper: PAPER_A4,
            margin_mm: 0.0,
            pages_per_sheet: 1,
            sheet_order: SheetOrder::RowsFirst,
            color: PrintColor::Color,
            duplex: Duplex::OneSided,
            rotation: 0,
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
}

impl PrintBackend {
    /// Procura `lp`, `lpstat` e `lpoptions` no PATH.
    pub fn detect() -> Self {
        Self {
            lp: find_in_path("lp"),
            lpstat: find_in_path("lpstat"),
            lpoptions: find_in_path("lpoptions"),
        }
    }

    /// Verdadeiro quando dá para enviar trabalhos para impressora.
    pub fn cups_available(&self) -> bool {
        self.lp.is_some()
    }

    /// Mensagem clara, em português, quando não há como imprimir.
    pub fn unavailable_message() -> String {
        "Impressão indisponível: o comando lp (CUPS) não foi encontrado. \
         Instale o pacote cups-client para imprimir em impressora. \
         Ainda é possível salvar o documento como arquivo PDF."
            .to_string()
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
pub fn list_printers(backend: &PrintBackend) -> Result<Vec<PrinterInfo>, String> {
    // Procura o lpstat de novo se ele não existia quando o backend foi
    // detectado: instalar o cups-client com o programa aberto passa a
    // funcionar sem reiniciar.
    let lpstat = backend
        .lpstat
        .clone()
        .or_else(|| find_in_path("lpstat"))
        .ok_or_else(|| {
            "Não foi possível procurar as impressoras: o comando lpstat (CUPS) \
             não foi encontrado. Instale o pacote cups-client para imprimir \
             em impressora; você ainda pode salvar como PDF."
                .to_string()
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
fn run_lpstat(lpstat: &Path, args: &[&str]) -> Result<String, String> {
    let mut command = Command::new(lpstat);
    command.args(args).env("LC_ALL", "C").env("LANG", "C");
    let cancel = AtomicBool::new(false);
    let output = run_command_with_timeout(&mut command, DISCOVERY_TIMEOUT, &cancel)
        .map_err(|error| discovery_error_message(&error))?;
    if !output.status.success() {
        return Err(discovery_failure_message(&String::from_utf8_lossy(
            &output.stderr,
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Erro de execução do `lpstat` (não iniciou, estourou o tempo) em
/// português claro, dizendo o que a pessoa ainda pode fazer.
fn discovery_error_message(error: &str) -> String {
    if error.contains("Tempo limite") {
        format!(
            "A procura de impressoras demorou demais (mais de {} segundos) e \
             foi interrompida. Verifique se o serviço de impressão (CUPS) \
             está funcionando e tente de novo; você ainda pode salvar como PDF.",
            DISCOVERY_TIMEOUT.as_secs()
        )
    } else {
        format!(
            "Não foi possível procurar as impressoras. Verifique se o serviço \
             de impressão (CUPS) está ativo e tente de novo; você ainda pode \
             salvar como PDF. Detalhe do sistema: {error}"
        )
    }
}

/// Erro quando o `lpstat` rodou mas falhou (CUPS parado, servidor
/// inacessível...). A explicação é em português; o detalhe cru do
/// sistema vai no fim, curto, só para ajudar a diagnosticar.
fn discovery_failure_message(stderr: &str) -> String {
    let base = "Não foi possível procurar as impressoras. Verifique se o \
                serviço de impressão (CUPS) está ativo e tente de novo; \
                você ainda pode salvar como PDF.";
    let detail = stderr.lines().map(str::trim).find(|line| !line.is_empty());
    match detail {
        Some(detail) => {
            let detail: String = detail.chars().take(160).collect();
            format!("{base} Detalhe do sistema: {detail}")
        }
        None => base.to_string(),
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
pub type PrinterDiscoveryResult = Result<Vec<PrinterInfo>, String>;

#[derive(Default)]
struct PrinterDiscoveryState {
    /// Última descoberta com sucesso e quando ela aconteceu.
    cached: Option<(Instant, Vec<PrinterInfo>)>,
    /// Quem está esperando a descoberta em andamento.
    waiters: Vec<Sender<PrinterDiscoveryResult>>,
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

    /// Pede a lista de impressoras sem bloquear: devolve um canal que
    /// recebe o resultado (na hora, se o cache estiver válido; senão
    /// quando a descoberta em segundo plano terminar).
    ///
    /// `force_refresh` ignora o cache (botão "Procurar de novo"), mas
    /// ainda aproveita uma descoberta que já esteja em andamento.
    pub fn request<F>(
        self: &Arc<Self>,
        force_refresh: bool,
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
                        return receiver;
                    }
                }
            }
            state.waiters.push(sender);
            if state.in_flight {
                return receiver;
            }
            state.in_flight = true;
        }
        let cache = Arc::clone(self);
        let spawned = thread::Builder::new()
            .name("gpdfview-printer-discovery".into())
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
                for waiter in waiters {
                    let _ = waiter.send(result.clone());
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
            for waiter in waiters {
                let _ = waiter.send(Err(discovery_failure_message("")));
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

/// Descobre as impressoras em segundo plano e entrega o resultado
/// pelo canal devolvido. Nunca bloqueia quem chama.
pub fn discover_printers_async(
    backend: PrintBackend,
    force_refresh: bool,
) -> Receiver<PrinterDiscoveryResult> {
    printer_discovery_cache().request(force_refresh, move || list_printers(&backend))
}

/// Valores de frente e verso que a impressora anuncia (`lpoptions -l`).
/// `None` = não foi possível descobrir (o CUPS decide na hora do envio).
pub fn printer_duplex_options(backend: &PrintBackend, printer: &str) -> Option<Vec<Duplex>> {
    // Como no lpstat: procura de novo se não existia na detecção, e
    // força o inglês para a saída não depender do idioma do sistema.
    // Bloqueia até DISCOVERY_TIMEOUT — chamar fora da thread da
    // interface.
    let lpoptions = backend
        .lpoptions
        .clone()
        .or_else(|| find_in_path("lpoptions"))?;
    let mut command = Command::new(lpoptions);
    command
        .arg("-p")
        .arg(printer)
        .arg("-l")
        .env("LC_ALL", "C")
        .env("LANG", "C");
    let cancel = AtomicBool::new(false);
    let output = run_command_with_timeout(&mut command, DISCOVERY_TIMEOUT, &cancel).ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let values = parse_lpoptions_values(&text, "sides")?;
    let mut duplex = vec![Duplex::OneSided];
    for value in values {
        match value.as_str() {
            "two-sided-long-edge" => duplex.push(Duplex::LongEdge),
            "two-sided-short-edge" => duplex.push(Duplex::ShortEdge),
            _ => {}
        }
    }
    Some(duplex)
}

/// Valores de uma opção na saída de `lpoptions -l`.
///
/// Cada linha tem o formato `nome/descrição: valor1 *valor2 valor3`
/// (o `*` marca o valor padrão).
pub fn parse_lpoptions_values(output: &str, option: &str) -> Option<Vec<String>> {
    for line in output.lines() {
        let Some((name, rest)) = line.split_once('/') else {
            continue;
        };
        if name.trim() != option {
            continue;
        }
        let Some((_, values)) = rest.split_once(':') else {
            continue;
        };
        return Some(
            values
                .split_whitespace()
                .map(|value| value.trim_start_matches('*').to_string())
                .filter(|value| !value.is_empty())
                .collect(),
        );
    }
    None
}

/// Valor de `orientation-requested` do CUPS para a orientação e a rotação
/// pedidas. `None` = deixar o CUPS decidir (orientação automática sem
/// rotação).
///
/// A rotação é somada à orientação da folha: retrato = 0°, paisagem = 90°.
/// 0 = retrato (3), 90 = paisagem (4), 180 = retrato invertido (5),
/// 270 = paisagem invertida (6).
pub fn orientation_requested_value(orientation: PrintOrientation, rotation: i32) -> Option<u32> {
    let rotation = rotation.rem_euclid(360);
    let base = match orientation {
        PrintOrientation::Portrait => Some(0),
        PrintOrientation::Landscape => Some(90),
        PrintOrientation::Auto => None,
    };
    let angle = match base {
        Some(base) => (base + rotation).rem_euclid(360),
        None => {
            if rotation == 0 {
                return None;
            }
            rotation
        }
    };
    Some(match angle {
        0 => 3,
        90 => 4,
        180 => 5,
        270 => 6,
        _ => 3,
    })
}

/// Argumentos do comando `lp` para enviar o PDF com as opções pedidas.
/// Função pura (sem executar nada) para ser testável.
pub fn lp_arguments(options: &PrintOptions, path: &Path, job_title: &str) -> Vec<String> {
    let options = options.normalized();
    let mut args: Vec<String> = Vec::new();
    if let Some(printer) = &options.printer {
        args.push("-d".to_string());
        args.push(printer.clone());
    }
    if !job_title.is_empty() {
        args.push("-t".to_string());
        args.push(job_title.to_string());
    }
    args.push("-o".to_string());
    args.push("document-format=application/pdf".to_string());
    if let Some((start, end)) = options.page_range {
        let from = start.max(1);
        let to = end.max(from);
        args.push("-P".to_string());
        args.push(format!("{from}-{to}"));
    }
    match options.page_set {
        PageSet::All => {}
        PageSet::Even => {
            args.push("-o".to_string());
            args.push("page-set=even".to_string());
        }
        PageSet::Odd => {
            args.push("-o".to_string());
            args.push("page-set=odd".to_string());
        }
    }
    args.push("-n".to_string());
    args.push(options.copies.max(1).to_string());
    if options.collate {
        args.push("-o".to_string());
        args.push("Collate=True".to_string());
    }
    match options.duplex {
        Duplex::OneSided => {}
        Duplex::LongEdge => {
            args.push("-o".to_string());
            args.push("sides=two-sided-long-edge".to_string());
        }
        Duplex::ShortEdge => {
            args.push("-o".to_string());
            args.push("sides=two-sided-short-edge".to_string());
        }
    }
    if let Some(orientation_requested) =
        orientation_requested_value(options.orientation, options.rotation)
    {
        args.push("-o".to_string());
        args.push(format!("orientation-requested={orientation_requested}"));
    }
    args.push("-o".to_string());
    args.push(format!("media={}", options.paper.media));
    match options.scale {
        PrintScale::FitToPage => {
            args.push("-o".to_string());
            args.push("fit-to-page".to_string());
        }
        PrintScale::ActualSize => {}
        PrintScale::Percent(percent) => {
            args.push("-o".to_string());
            args.push(format!("scaling={}", percent.clamp(10, 400)));
        }
    }
    args.push(path.to_string_lossy().into_owned());
    args
}

/// Verdadeiro quando as opções exigem rasterizar as páginas em vez de
/// enviar o PDF original ao CUPS.
///
/// O CUPS aceita PDF nativamente e cobre intervalo, pares/ímpares, cópias,
/// intercalação, frente e verso, orientação, papel e escala. Só precisam
/// de renderização: várias páginas por folha, escala de cinza e margens
/// (o CUPS não tem opção de margem para PDF direto).
pub fn needs_raster(options: &PrintOptions) -> bool {
    options.pages_per_sheet > 1 || options.color == PrintColor::Grayscale || options.margin_mm > 0.0
}

/// Verdadeiro quando imprimir em arquivo é só copiar o PDF original.
///
/// Vale quando nenhuma opção altera o conteúdo do arquivo: todas as
/// páginas, sem páginas por folha, sem cinza, sem rotação, sem margem e
/// em tamanho real.
pub fn print_to_file_is_plain_copy(options: &PrintOptions) -> bool {
    options.page_range.is_none()
        && options.page_set == PageSet::All
        && options.pages_per_sheet == 1
        && options.color == PrintColor::Color
        && options.rotation == 0
        && options.margin_mm == 0.0
        && matches!(options.scale, PrintScale::ActualSize)
}

/// Páginas a imprimir, 0-based, na ordem do documento.
///
/// O intervalo é 1-based e inclusivo; `page_set` filtra pares/ímpares
/// pelo número da página que o usuário vê (1-based).
pub fn expand_print_pages(
    page_count: i32,
    range: Option<(u32, u32)>,
    page_set: PageSet,
) -> Result<Vec<i32>, String> {
    let total = page_count.max(0);
    let (start, end) = match range {
        Some((start, end)) => (start.max(1) as i32, end as i32),
        None => (1, total),
    };
    if start > end || start > total || end > total || end < 1 {
        return Err(format!(
            "Intervalo de páginas inválido: {start}–{end} para um documento de {total} páginas."
        ));
    }
    let mut pages = Vec::new();
    for page in start..=end {
        let include = match page_set {
            PageSet::All => true,
            PageSet::Even => page % 2 == 0,
            PageSet::Odd => page % 2 == 1,
        };
        if include {
            pages.push(page - 1);
        }
    }
    if pages.is_empty() {
        return Err("O intervalo selecionado não contém páginas para imprimir.".to_string());
    }
    Ok(pages)
}

/// Colunas e linhas da grade de uma folha com `pages_per_sheet` páginas.
pub fn sheet_grid(pages_per_sheet: u32) -> (u32, u32) {
    match pages_per_sheet {
        1 => (1, 1),
        2 => (1, 2),
        4 => (2, 2),
        6 => (2, 3),
        9 => (3, 3),
        16 => (4, 4),
        _ => (1, 1),
    }
}

/// Valida as opções contra o número de páginas do documento.
/// Faixa inválida é recusada com erro claro, não ajustada em silêncio.
pub fn validate_print_options(options: &PrintOptions, page_count: i32) -> Result<(), String> {
    let total = page_count.max(1) as u32;
    if let Some((start, end)) = options.page_range {
        if start < 1 || end < start || start > total || end > total {
            return Err(format!(
                "Intervalo de páginas inválido: {start}–{end} para um documento de {total} páginas."
            ));
        }
    }
    if !matches!(options.pages_per_sheet, 1 | 2 | 4 | 6 | 9 | 16) {
        return Err(format!(
            "Páginas por folha inválido: {}. Use 1, 2, 4, 6, 9 ou 16.",
            options.pages_per_sheet
        ));
    }
    if let PrintScale::Percent(percent) = options.scale {
        if !(10..=400).contains(&percent) {
            return Err(format!("Escala inválida: {percent}%. Use de 10% a 400%."));
        }
    }
    if options.margin_mm < 0.0 || options.margin_mm > 50.0 {
        return Err("Margem inválida: use de 0 a 50 mm.".to_string());
    }
    Ok(())
}

/// Informações mínimas do PDF para imprimir, lidas sem renderizar nada.
pub struct PdfPrintInfo {
    pub page_count: i32,
}

/// Abre o PDF só para validar e contar as páginas (sem renderizar).
///
/// Distingue PDF com senha de PDF corrompido: senha dá erro claro dizendo
/// que a impressão de PDFs com senha ainda não é suportada.
pub fn inspect_pdf(path: &Path) -> Result<PdfPrintInfo, String> {
    crate::engine::validate_pdf_path(path)?;
    let document = open_pdf_document(path)?;
    let page_count = {
        let _guard = crate::poppler_lock::lock_low_priority();
        document.n_pages()
    };
    drop(document);
    if page_count <= 0 {
        return Err("O PDF não contém páginas imprimíveis.".to_string());
    }
    Ok(PdfPrintInfo { page_count })
}

fn open_pdf_document(path: &Path) -> Result<crate::poppler_lock::LockedDocument, String> {
    // Low priority: print raster/preview slices yield the Poppler
    // lock to the page the user is looking at. The fast path does not
    // render at all, so this never delays sending the original PDF
    // to CUPS beyond one parse.
    let _guard = crate::poppler_lock::lock_low_priority();
    let file = gio::File::for_path(path);
    Document::from_file(&file.uri(), None)
        .map(crate::poppler_lock::LockedDocument::new)
        .map_err(|error| {
            let message = error.to_string();
            if is_password_error(&message) {
                "O PDF está protegido por senha. A impressão de PDFs com senha \
             ainda não é suportada."
                    .to_string()
            } else {
                format!("Não foi possível abrir o PDF para impressão: {message}")
            }
        })
}

fn is_password_error(message: &str) -> bool {
    let lower = message.to_lowercase();
    lower.contains("encrypt")
        || lower.contains("password")
        || lower.contains("senha")
        || lower.contains("incorrect password")
}

/// Roda um comando com tempo limite e cancelamento.
///
/// O processo é encerrado se o tempo limite estourar ou se `cancel` for
/// marcado; nesses casos o erro diz o motivo, em português.
pub fn run_command_with_timeout(
    command: &mut Command,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Result<std::process::Output, String> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("Não foi possível iniciar o comando: {error}"))?;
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
                    return Err("Operação cancelada pelo usuário.".to_string());
                }
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!(
                        "Tempo limite de {} segundos excedido.",
                        timeout.as_secs()
                    ));
                }
                thread::sleep(Duration::from_millis(10));
            }
            Err(error) => return Err(format!("Falha ao aguardar o comando: {error}")),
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

#[derive(Clone, Debug)]
pub struct PrintOutcome {
    pub message: String,
}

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
    senders: HashMap<u64, Sender<Result<PrintOutcome, String>>>,
    undelivered: HashMap<u64, usize>,
}

type SharedPrintRoutes = Arc<Mutex<PrintRoutes>>;

fn lock_print_routes(routes: &SharedPrintRoutes) -> std::sync::MutexGuard<'_, PrintRoutes> {
    routes
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn route_print_outcome(
    routes: &SharedPrintRoutes,
    owner: u64,
    outcome: Result<PrintOutcome, String>,
) -> bool {
    let sender = {
        let mut routes = lock_print_routes(routes);
        match routes.senders.get(&owner).cloned() {
            Some(sender) => {
                *routes.undelivered.entry(owner).or_insert(0) += 1;
                sender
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
        return false;
    }
    true
}

enum PrintCommand {
    Print(PrintJob),
    Stop,
}

/// Maximum print jobs waiting in the queue (B28): the queue was
/// unbounded, so rapid "Imprimir" clicks could pile up jobs
/// indefinitely. The 9th concurrent submit is refused with a clear
/// message; the cap counts waiting jobs only, not the running one.
pub const MAX_QUEUED_PRINT_JOBS: usize = 8;

/// (owner, cancel flag) of the job currently printing, if any.
type CurrentCancel = Arc<Mutex<Option<(u64, Arc<AtomicBool>)>>>;

pub struct PrintService {
    requests: Sender<PrintCommand>,
    routes: SharedPrintRoutes,
    receivers: Mutex<HashMap<u64, Receiver<Result<PrintOutcome, String>>>>,
    stopped: Arc<AtomicBool>,
    backend: PrintBackend,
    queued: Arc<AtomicUsize>,
    queued_by_owner: Arc<Mutex<HashMap<u64, usize>>>,
    current_cancel: CurrentCancel,
    /// Cancelamento pedido enquanto nenhum trabalho rodava: o próximo
    /// trabalho da fila é descartado como cancelado em vez de rodar.
    cancel_pending: Arc<AtomicBool>,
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
        let current_cancel = Arc::new(Mutex::new(None::<(u64, Arc<AtomicBool>)>));
        let worker_cancel = current_cancel.clone();
        let cancel_pending = Arc::new(AtomicBool::new(false));
        let worker_cancel_pending = cancel_pending.clone();
        let worker_backend = backend.clone();
        thread::Builder::new()
            .name("gpdfview-printer".into())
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
                                let cancelled: Result<PrintOutcome, String> =
                                    Err("Impressão cancelada pelo usuário.".to_string());
                                if !route_print_outcome(&worker_routes, job.owner, cancelled)
                                    || worker_stopped.load(Ordering::Relaxed)
                                {
                                    return;
                                }
                                continue;
                            }
                            {
                                let mut slot = worker_cancel
                                    .lock()
                                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                                *slot = Some((job.owner, job.cancel.clone()));
                            }
                            let deadline = Instant::now() + job_timeout;
                            let result = print_pdf(
                                &worker_backend,
                                &job.path,
                                &job.options,
                                &job.cancel,
                                deadline,
                                lp_timeout,
                            );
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
        })
    }

    /// Registra uma aba como dona de resultados de impressão.
    pub fn register_owner(&self, owner: u64) {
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

    /// Verdadeiro enquanto esta aba tem trabalho na fila, rodando ou
    /// resultado esperando a coleta do poll dela.
    pub fn has_active_job_for(&self, owner: u64) -> bool {
        let queued = self
            .queued_by_owner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&owner)
            .is_some_and(|count| *count > 0);
        let running = self
            .current_cancel
            .lock()
            .map(|slot| {
                slot.as_ref()
                    .is_some_and(|(job_owner, _)| *job_owner == owner)
            })
            .unwrap_or(false);
        let undelivered = lock_print_routes(&self.routes)
            .undelivered
            .get(&owner)
            .is_some_and(|count| *count > 0);
        queued || running || undelivered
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

    /// Cancela o trabalho em andamento, se houver. Trabalhos na fila
    /// não são cancelados.
    /// Cancela o trabalho em andamento; se nenhum estiver rodando mas
    /// houver trabalho na fila, o próximo é descartado como cancelado.
    /// Devolve `false` quando não havia nada para cancelar.
    pub fn cancel_current(&self) -> bool {
        let slot = match self.current_cancel.lock() {
            Ok(slot) => slot,
            Err(poisoned) => poisoned.into_inner(),
        };
        if let Some((_, cancel)) = slot.as_ref() {
            cancel.store(true, Ordering::Relaxed);
            true
        } else if self.queued.load(Ordering::Relaxed) > 0 {
            self.cancel_pending.store(true, Ordering::Relaxed);
            true
        } else {
            false
        }
    }

    pub fn submit_for_owner(
        &self,
        owner: u64,
        path: PathBuf,
        options: PrintOptions,
    ) -> Result<(), String> {
        if self.stopped.load(Ordering::Relaxed) {
            return Err("O serviço de impressão está sendo encerrado.".to_string());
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
            return Err(
                "Há muitos trabalhos de impressão na fila. Aguarde um terminar antes de enviar outro."
                    .to_string(),
            );
        }
        {
            let mut counts = self
                .queued_by_owner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *counts.entry(owner).or_insert(0) += 1;
        }
        match self.requests.send(PrintCommand::Print(job)) {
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
                Err("O serviço de impressão está indisponível.".to_string())
            }
        }
    }

    pub fn try_recv(&self, owner: u64) -> Result<Result<PrintOutcome, String>, TryRecvError> {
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
            let directory = parent.join(format!("gpdfview-print-{}-{id}", std::process::id()));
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
            "Não foi possível reservar um diretório temporário exclusivo para impressão.",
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
        .unwrap_or_else(|| "gpdfview".to_string())
}

fn print_pdf(
    backend: &PrintBackend,
    path: &Path,
    options: &PrintOptions,
    cancel: &AtomicBool,
    deadline: Instant,
    lp_timeout: Duration,
) -> Result<PrintOutcome, String> {
    let options = options.normalized();
    if cancel.load(Ordering::Relaxed) {
        return Err("Impressão cancelada pelo usuário.".to_string());
    }
    // Validação antes de qualquer renderização: arquivo, senha e faixa.
    let info = inspect_pdf(path)?;
    validate_print_options(&options, info.page_count)?;

    if let Some(destination) = &options.print_to_file {
        return print_to_file(path, destination, &options, cancel, deadline);
    }

    if !backend.cups_available() {
        return Err(PrintBackend::unavailable_message());
    }
    let title = job_title_for(path);

    if needs_raster(&options) {
        let rendered = TemporaryPdf::create()
            .map_err(|error| format!("Falha na criação do temporário para impressão: {error}"))?;
        render_for_printing(path, &rendered.0, &options, cancel, deadline).map_err(
            |render_error| format!("Falha na geração da versão para impressão: {render_error}"),
        )?;
        // A versão processada já incorpora faixa, páginas por folha, cinza,
        // margens, rotação e escala: o envio repete só o que é da
        // impressora (cópias, intercalação, frente e verso, papel).
        let mut fallback_options = options.clone();
        fallback_options.page_range = None;
        fallback_options.page_set = PageSet::All;
        fallback_options.scale = PrintScale::ActualSize;
        fallback_options.pages_per_sheet = 1;
        fallback_options.color = PrintColor::Color;
        fallback_options.margin_mm = 0.0;
        fallback_options.rotation = 0;
        fallback_options.orientation = PrintOrientation::Auto;
        let output = submit_to_cups(
            backend,
            &rendered.0,
            &fallback_options,
            &title,
            cancel,
            lp_timeout,
        )
        .map_err(|fallback_error| {
            format!("Falha no envio da versão processada: {fallback_error}")
        })?;
        Ok(PrintOutcome {
            message: format!("Páginas processadas e enviadas à impressora. {output}"),
        })
    } else {
        let output = submit_to_cups(backend, path, &options, &title, cancel, lp_timeout)?;
        Ok(PrintOutcome {
            message: format!("PDF enviado direto à impressora, sem renderizar. {output}"),
        })
    }
}

/// Verdadeiro quando os dois caminhos são o mesmo arquivo — pelo
/// caminho canonicalizado (symlink, "..", grafia diferente) ou, no
/// Unix, pelo par dispositivo+inode (hardlink). Comparar só o texto
/// do caminho deixava um symlink para o próprio documento truncar o
/// original ao salvar como PDF (A2).
pub(crate) fn is_same_file(first: &Path, second: &Path) -> bool {
    if first == second {
        return true;
    }
    if let (Ok(first_canonical), Ok(second_canonical)) =
        (first.canonicalize(), second.canonicalize())
    {
        if first_canonical == second_canonical {
            return true;
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let (Ok(first_meta), Ok(second_meta)) =
            (std::fs::metadata(first), std::fs::metadata(second))
        {
            return first_meta.dev() == second_meta.dev() && first_meta.ino() == second_meta.ino();
        }
    }
    false
}

fn print_to_file(
    source: &Path,
    destination: &Path,
    options: &PrintOptions,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Result<PrintOutcome, String> {
    if is_same_file(source, destination) {
        return Err(
            "O arquivo de destino é o próprio documento (ou um atalho para ele). Escolha outro nome para não perder o original."
                .to_string(),
        );
    }
    if let Some(parent) = destination.parent() {
        if !parent.as_os_str().is_empty() && !parent.is_dir() {
            return Err(format!(
                "A pasta de destino não existe: {}.",
                parent.display()
            ));
        }
    }
    if print_to_file_is_plain_copy(options) {
        // Caminho rápido também para arquivo: nada muda no conteúdo.
        let bytes = std::fs::copy(source, destination)
            .map_err(|error| format!("Não foi possível salvar o arquivo PDF: {error}"))?;
        return Ok(PrintOutcome {
            message: format!(
                "Arquivo PDF salvo ({} bytes): {}.",
                bytes,
                destination.display()
            ),
        });
    }
    render_for_printing(source, destination, options, cancel, deadline)?;
    Ok(PrintOutcome {
        message: format!("Arquivo PDF gerado: {}.", destination.display()),
    })
}

fn submit_to_cups(
    backend: &PrintBackend,
    path: &Path,
    options: &PrintOptions,
    job_title: &str,
    cancel: &AtomicBool,
    lp_timeout: Duration,
) -> Result<String, String> {
    let lp = backend
        .lp
        .clone()
        .ok_or_else(PrintBackend::unavailable_message)?;
    let args = lp_arguments(options, path, job_title);
    let mut command = Command::new(lp);
    command.args(&args);
    let output = run_command_with_timeout(&mut command, lp_timeout, cancel)
        .map_err(|error| format!("Não foi possível enviar para a impressora: {error}"))?;

    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    } else {
        let detail = String::from_utf8_lossy(&output.stderr).trim().to_string();
        Err(if detail.is_empty() {
            format!("O comando lp terminou com o estado {}.", output.status)
        } else {
            detail
        })
    }
}

/// Tamanho da folha em pontos, com a orientação aplicada.
///
/// Retrato usa o papel como está; paisagem troca largura e altura;
/// automática escolhe pela primeira página da folha (página mais larga
/// que alta vira paisagem).
/// Dimensões efetivas da página depois da rotação pedida: 90° e 270°
/// trocam largura e altura; 0° e 180° mantêm.
fn rotated_size(width: f64, height: f64, rotation: i32) -> (f64, f64) {
    match rotation.rem_euclid(180) {
        90 => (height, width),
        _ => (width, height),
    }
}

fn sheet_size_for(
    options: &PrintOptions,
    first_page_width: f64,
    first_page_height: f64,
) -> (f64, f64) {
    let (width, height) = (options.paper.width_points, options.paper.height_points);
    match options.orientation {
        PrintOrientation::Portrait => (width, height),
        PrintOrientation::Landscape => (height, width),
        PrintOrientation::Auto => {
            if first_page_width > first_page_height {
                (height, width)
            } else {
                (width, height)
            }
        }
    }
}

fn mm_to_points(mm: f64) -> f64 {
    mm * 72.0 / 25.4
}

/// Renderiza as páginas pedidas num PDF novo (fallback raster).
///
/// O lock global do Poppler é adquirido e liberado por página: outras
/// leituras (render, busca, miniaturas) não ficam bloqueadas pela
/// impressão inteira. O cancelamento e o tempo limite são verificados
/// entre as páginas.
fn render_for_printing(
    source: &Path,
    destination: &Path,
    options: &PrintOptions,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Result<(), String> {
    let options = options.normalized();
    let info = inspect_pdf(source)?;
    let pages = expand_print_pages(info.page_count, options.page_range, options.page_set)?;
    let document = open_pdf_document(source)?;
    let per_sheet = options.pages_per_sheet.max(1) as usize;

    let mut surface: Option<PdfSurface> = None;
    for chunk in pages.chunks(per_sheet) {
        if cancel.load(Ordering::Relaxed) {
            return Err("Impressão cancelada pelo usuário.".to_string());
        }
        if Instant::now() >= deadline {
            return Err("Tempo limite da impressão excedido.".to_string());
        }
        let (first_width, first_height) = {
            let _guard = crate::poppler_lock::lock_low_priority();
            let page = document
                .page(chunk[0])
                .ok_or_else(|| format!("Não foi possível carregar a página {}.", chunk[0] + 1))?;
            page.size()
        };
        // A orientação automática segue a página como ela será impressa
        // (já rodada), não o tamanho cru do PDF.
        let (first_width, first_height) = rotated_size(first_width, first_height, options.rotation);
        let (sheet_width, sheet_height) = sheet_size_for(&options, first_width, first_height);
        if let Some(surface) = surface.as_mut() {
            surface
                .set_size(sheet_width, sheet_height)
                .map_err(|error| error.to_string())?;
        } else {
            surface = Some(
                PdfSurface::new(sheet_width, sheet_height, destination)
                    .map_err(|error| error.to_string())?,
            );
        }
        let surface = surface
            .as_ref()
            .ok_or_else(|| "Não foi possível inicializar a superfície de impressão.".to_string())?;
        let context = Context::new(surface).map_err(|error| error.to_string())?;
        draw_sheet(
            &context,
            &document,
            chunk,
            sheet_width,
            sheet_height,
            &options,
            cancel,
        )?;
        context.show_page().map_err(|error| error.to_string())?;
        // Entre folhas, cede o lock do Poppler para a página visível.
        crate::poppler_lock::yield_to_priority();
    }

    let surface = surface.ok_or_else(|| "O PDF não contém páginas imprimíveis.".to_string())?;
    surface.finish();
    surface.status().map_err(|error| error.to_string())
}

/// Desenha uma folha (uma ou várias páginas) no contexto dado.
///
/// Usado tanto pelo fallback raster (superfície PDF) quanto pela
/// pré-visualização (superfície de imagem).
fn draw_sheet(
    context: &Context,
    document: &Document,
    pages: &[i32],
    sheet_width: f64,
    sheet_height: f64,
    options: &PrintOptions,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let margin = mm_to_points(options.margin_mm);
    let printable = (
        margin,
        margin,
        (sheet_width - 2.0 * margin).max(1.0),
        (sheet_height - 2.0 * margin).max(1.0),
    );
    if pages.len() == 1 {
        draw_page_cell(context, document, pages[0], printable, options, cancel)?;
        return Ok(());
    }
    let (cols, rows) = sheet_grid(options.pages_per_sheet);
    let cell_width = printable.2 / cols as f64;
    let cell_height = printable.3 / rows as f64;
    for (index, &page_index) in pages.iter().enumerate() {
        let (col, row) = match options.sheet_order {
            SheetOrder::RowsFirst => ((index as u32 % cols) as f64, (index as u32 / cols) as f64),
            SheetOrder::ColumnsFirst => {
                ((index as u32 / rows) as f64, (index as u32 % rows) as f64)
            }
        };
        let cell = (
            printable.0 + col * cell_width + SHEET_GUTTER_POINTS / 2.0,
            printable.1 + row * cell_height + SHEET_GUTTER_POINTS / 2.0,
            (cell_width - SHEET_GUTTER_POINTS).max(1.0),
            (cell_height - SHEET_GUTTER_POINTS).max(1.0),
        );
        draw_page_cell(context, document, page_index, cell, options, cancel)?;
    }
    Ok(())
}

fn draw_page_cell(
    context: &Context,
    document: &Document,
    page_index: i32,
    rect: (f64, f64, f64, f64),
    options: &PrintOptions,
    cancel: &AtomicBool,
) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("Impressão cancelada pelo usuário.".to_string());
    }
    // O lock é adquirido por página e liberado em seguida.
    let _guard = crate::poppler_lock::lock_low_priority();
    let page = document
        .page(page_index)
        .ok_or_else(|| format!("Não foi possível carregar a página {}.", page_index + 1))?;
    let (page_width, page_height) = page.size();
    if !page_width.is_finite()
        || !page_height.is_finite()
        || page_width <= 0.0
        || page_height <= 0.0
    {
        return Err(format!(
            "A página {} tem dimensões inválidas.",
            page_index + 1
        ));
    }
    draw_page_into_rect(context, &page, page_width, page_height, rect, options)
}

/// Desenha uma página dentro de um retângulo, com rotação, escala e cor.
///
/// A rotação gira o conteúdo ao redor do centro do retângulo; a escala
/// `FitToPage` cabe a página (já girada) dentro do retângulo.
fn draw_page_into_rect(
    context: &Context,
    page: &poppler::Page,
    page_width: f64,
    page_height: f64,
    rect: (f64, f64, f64, f64),
    options: &PrintOptions,
) -> Result<(), String> {
    let (rect_x, rect_y, rect_width, rect_height) = rect;
    let rotation = options.rotation.rem_euclid(360);
    let (effective_width, effective_height) = if rotation == 90 || rotation == 270 {
        (page_height, page_width)
    } else {
        (page_width, page_height)
    };
    let fit_scale = (rect_width / effective_width).min(rect_height / effective_height);
    let scale = match options.scale {
        PrintScale::FitToPage => fit_scale,
        PrintScale::ActualSize => 1.0,
        PrintScale::Percent(percent) => f64::from(percent.clamp(10, 400)) / 100.0,
    };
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
    match options.color {
        PrintColor::Color => page.render_for_printing(context),
        PrintColor::Grayscale => paint_page_grayscale(context, page, page_width, page_height)?,
    }
    let _ = context.restore();
    Ok(())
}

/// Renderiza a página em cinza: rasteriza num `ImageSurface`, converte
/// os pixels para luminância e pinta o resultado no contexto atual.
///
/// O `ImageSurface` cobre exatamente a página em unidades de usuário
/// (a transformação de rotação/escala já foi aplicada pelo chamador).
fn paint_page_grayscale(
    context: &Context,
    page: &poppler::Page,
    page_width: f64,
    page_height: f64,
) -> Result<(), String> {
    let pixels_per_point = GRAYSCALE_DPI / 72.0;
    let mut width_px = (page_width * pixels_per_point).ceil() as i32;
    let mut height_px = (page_height * pixels_per_point).ceil() as i32;
    if width_px > GRAYSCALE_MAX_SIDE_PX || height_px > GRAYSCALE_MAX_SIDE_PX {
        let shrink = GRAYSCALE_MAX_SIDE_PX as f64 / width_px.max(height_px) as f64;
        width_px = (width_px as f64 * shrink).max(1.0) as i32;
        height_px = (height_px as f64 * shrink).max(1.0) as i32;
    }
    let mut image = ImageSurface::create(Format::ARgb32, width_px.max(1), height_px.max(1))
        .map_err(|error| error.to_string())?;
    {
        let image_context = Context::new(&image).map_err(|error| error.to_string())?;
        image_context.scale(width_px as f64 / page_width, height_px as f64 / page_height);
        page.render(&image_context);
    }
    convert_image_to_grayscale(&mut image)?;
    let _ = context.save();
    context.scale(page_width / width_px as f64, page_height / height_px as f64);
    context
        .set_source_surface(&image, 0.0, 0.0)
        .map_err(|error| error.to_string())?;
    context.paint().map_err(|error| error.to_string())?;
    let _ = context.restore();
    Ok(())
}

/// Converte os pixels de um `ImageSurface` ARGB32 para escala de cinza.
///
/// Os dados são BGRA pré-multiplicados em little-endian (x86_64/aarch64):
/// a luminância BT.601 é aplicada aos três canais, mantendo o alfa.
fn convert_image_to_grayscale(image: &mut ImageSurface) -> Result<(), String> {
    let stride = image.stride() as usize;
    let height = image.height() as usize;
    let mut data = image.data().map_err(|error| error.to_string())?;
    for row in data.chunks_mut(stride).take(height) {
        for pixel in row.as_chunks_mut::<4>().0 {
            let blue = pixel[0] as f64;
            let green = pixel[1] as f64;
            let red = pixel[2] as f64;
            let luma = (0.299 * red + 0.587 * green + 0.114 * blue).round() as u8;
            pixel[0] = luma;
            pixel[1] = luma;
            pixel[2] = luma;
        }
    }
    Ok(())
}

/// Uma folha renderizada para pré-visualização, em pixels BGRA
/// pré-multiplicados (o formato ARGB32 do Cairo em little-endian).
pub struct PreviewImage {
    pub width: i32,
    pub height: i32,
    pub stride: usize,
    pub pixels: Vec<u8>,
}

/// Renderiza a primeira folha da impressão numa imagem em memória.
///
/// A imagem volta pronta para virar textura do GTK (`MemoryTexture` com
/// o formato `B8g8r8a8Premultiplied`).
pub fn render_print_preview(
    source: &Path,
    options: &PrintOptions,
    max_dimension_px: u32,
) -> Result<PreviewImage, String> {
    let options = options.normalized();
    let info = inspect_pdf(source)?;
    let pages = expand_print_pages(info.page_count, options.page_range, options.page_set)?;
    let per_sheet = options.pages_per_sheet.max(1) as usize;
    let first_sheet: Vec<i32> = pages.iter().take(per_sheet).copied().collect();
    let document = open_pdf_document(source)?;
    let (first_width, first_height) = {
        let _guard = crate::poppler_lock::lock_low_priority();
        let page = document
            .page(first_sheet[0])
            .ok_or_else(|| "Não foi possível carregar a primeira página.".to_string())?;
        page.size()
    };
    let (first_width, first_height) = rotated_size(first_width, first_height, options.rotation);
    let (sheet_width, sheet_height) = sheet_size_for(&options, first_width, first_height);
    let scale = (f64::from(max_dimension_px) / sheet_width.max(sheet_height)).min(2.0);
    let width_px = (sheet_width * scale).ceil().max(1.0) as i32;
    let height_px = (sheet_height * scale).ceil().max(1.0) as i32;
    let mut surface = ImageSurface::create(Format::ARgb32, width_px, height_px)
        .map_err(|error| error.to_string())?;
    {
        let context = Context::new(&surface).map_err(|error| error.to_string())?;
        context.set_source_rgb(1.0, 1.0, 1.0);
        context.paint().map_err(|error| error.to_string())?;
        context.scale(scale, scale);
        draw_sheet(
            &context,
            &document,
            &first_sheet,
            sheet_width,
            sheet_height,
            &options,
            &AtomicBool::new(false),
        )?;
    }
    let width = surface.width();
    let height = surface.height();
    let stride = surface.stride() as usize;
    let pixels = surface.data().map_err(|error| error.to_string())?.to_vec();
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
        needs_raster, orientation_requested_value, parse_lpoptions_values, parse_lpstat_names,
        parse_lpstat_printers, print_to_file, print_to_file_is_plain_copy, render_for_printing,
        render_print_preview, run_command_with_timeout, sheet_grid, Duplex, PageSet, PaperSize,
        PrintBackend, PrintColor, PrintOptions, PrintOrientation, PrintScale, PrintService,
        PrinterDiscoveryCache, PrinterInfo, TemporaryPdf, DEFAULT_JOB_TIMEOUT, DEFAULT_LP_TIMEOUT,
        MAX_QUEUED_PRINT_JOBS, PRINTER_CACHE_TTL,
    };
    use crate::poppler_lock;
    use cairo::{Context, PdfSurface};
    use gtk4::gio;
    use gtk4::gio::prelude::*;
    use poppler::Document;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::thread;
    use std::time::{Duration, Instant};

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

    fn open_rendered(path: &Path) -> (Document, std::sync::MutexGuard<'static, ()>) {
        let file = gio::File::for_path(path);
        let guard = poppler_lock::lock();
        let document = Document::from_file(&file.uri(), None).expect("open rendered PDF");
        (document, guard)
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

        assert!(error.contains("cancelada"), "unexpected error: {error}");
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
        )
        .expect_err("missing input must fail");

        assert!(
            error.contains("não é um arquivo PDF"),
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
                name: "A4",
                media: "A4",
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
        assert!(joined.contains("scaling=80"), "{joined}");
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
        assert!(!joined.contains("scaling="), "{joined}");
    }

    #[test]
    fn orientation_requested_combines_rotation_with_orientation() {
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
            Some(5)
        );
        assert_eq!(
            orientation_requested_value(PrintOrientation::Landscape, 0),
            Some(4)
        );
        assert_eq!(
            orientation_requested_value(PrintOrientation::Landscape, 90),
            Some(5)
        );
        assert_eq!(orientation_requested_value(PrintOrientation::Auto, 0), None);
        assert_eq!(
            orientation_requested_value(PrintOrientation::Auto, 90),
            Some(4)
        );
    }

    #[test]
    fn raster_is_needed_only_for_n_up_grayscale_or_margins() {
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
        // Intervalo, cópias, frente e verso, orientação e escala vão direto.
        assert!(!needs_raster(&PrintOptions {
            page_range: Some((2, 5)),
            page_set: PageSet::Odd,
            copies: 2,
            duplex: Duplex::LongEdge,
            orientation: PrintOrientation::Landscape,
            rotation: 90,
            scale: PrintScale::Percent(80),
            ..PrintOptions::default()
        }));
    }

    #[test]
    fn plain_copy_only_when_nothing_changes_the_content() {
        assert!(print_to_file_is_plain_copy(&PrintOptions::default()));
        assert!(!print_to_file_is_plain_copy(&PrintOptions {
            page_range: Some((1, 2)),
            ..PrintOptions::default()
        }));
        assert!(!print_to_file_is_plain_copy(&PrintOptions {
            rotation: 90,
            ..PrintOptions::default()
        }));
        assert!(!print_to_file_is_plain_copy(&PrintOptions {
            pages_per_sheet: 4,
            ..PrintOptions::default()
        }));
        assert!(!print_to_file_is_plain_copy(&PrintOptions {
            color: PrintColor::Grayscale,
            ..PrintOptions::default()
        }));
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
        assert_eq!(sheet_grid(1), (1, 1));
        assert_eq!(sheet_grid(2), (1, 2));
        assert_eq!(sheet_grid(4), (2, 2));
        assert_eq!(sheet_grid(6), (2, 3));
        assert_eq!(sheet_grid(9), (3, 3));
        assert_eq!(sheet_grid(16), (4, 4));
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
        };
        let error = list_printers(&backend).expect_err("failing lpstat must be an error");
        assert!(error.contains("Não foi possível procurar as impressoras"));
        assert!(error.contains("salvar como PDF"));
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
            .request(false, fetch.clone())
            .recv_timeout(Duration::from_secs(5))
            .expect("first discovery");
        assert_eq!(first.expect("first result")[0].name, "Escritorio");
        // Dentro da validade: responde do cache, sem buscar de novo.
        assert_eq!(cache.fresh_printers().expect("fresh cache").len(), 1);
        let second = cache
            .request(false, fetch.clone())
            .recv_timeout(Duration::from_secs(5))
            .expect("cached discovery");
        assert!(second.is_ok());
        assert_eq!(fetches.load(Ordering::SeqCst), 1);
        // "Procurar de novo" ignora o cache.
        let third = cache
            .request(true, fetch)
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
                .request(false, move || {
                    attempts.fetch_add(1, Ordering::SeqCst);
                    Err("CUPS parado".to_string())
                })
                .recv_timeout(Duration::from_secs(5))
                .expect("failing discovery");
            assert!(result.is_err());
        }
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        assert_eq!(failing_cache.fresh_printers(), None);
    }

    #[test]
    fn lpoptions_sides_values_are_parsed() {
        let output = "PageSize/Media Size: A4 *Letter Legal\n\
                      sides/Two-Sided: one-sided *two-sided-long-edge two-sided-short-edge\n\
                      ColorModel/Color Model: *RGB Gray\n";
        assert_eq!(
            parse_lpoptions_values(output, "sides"),
            Some(vec![
                "one-sided".to_string(),
                "two-sided-long-edge".to_string(),
                "two-sided-short-edge".to_string(),
            ])
        );
        assert_eq!(parse_lpoptions_values(output, "missing"), None);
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
            },
            lp,
        )
    }

    fn wait_for_outcome(
        service: &PrintService,
        timeout: Duration,
    ) -> Result<super::PrintOutcome, String> {
        let deadline = Instant::now() + timeout;
        loop {
            match service.try_recv(1) {
                Ok(result) => return result,
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    if Instant::now() >= deadline {
                        return Err("tempo limite aguardando o resultado da impressão".to_string());
                    }
                    thread::sleep(Duration::from_millis(10));
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    return Err("o serviço de impressão foi interrompido".to_string())
                }
            }
        }
    }

    fn temp_work_dir(tag: &str) -> PathBuf {
        let directory = std::env::temp_dir().join(format!(
            "gpdfview-print-test-{}-{}-{}",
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
        service.register_owner(1);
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
            outcome.message.contains("direto à impressora"),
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
        service.register_owner(1);
        let fixture = PathBuf::from("tests/fixtures/small.pdf");
        for _ in 0..3 {
            service
                .submit_for_owner(1, fixture.clone(), PrintOptions::default())
                .expect("submit queued print job");
        }
        for _ in 0..3 {
            let outcome =
                wait_for_outcome(&service, Duration::from_secs(15)).expect("queued print outcome");
            assert!(outcome.message.contains("direto à impressora"));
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
        service.register_owner(1);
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
                        error.contains("muitos trabalhos"),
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
        service.register_owner(1);
        service
            .submit_for_owner(
                1,
                PathBuf::from("tests/fixtures/small.pdf"),
                PrintOptions::default(),
            )
            .expect("submit slow print job");
        let error = wait_for_outcome(&service, Duration::from_secs(15))
            .expect_err("slow lp must fail with a timeout");
        assert!(error.contains("Tempo limite"), "unexpected error: {error}");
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
        service.register_owner(1);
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
        assert!(service.cancel_current(), "no active job to cancel");
        let error = wait_for_outcome(&service, Duration::from_secs(15))
            .expect_err("cancelled print must fail");
        assert!(error.contains("cancelada"), "unexpected error: {error}");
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
        service.register_owner(1);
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
        assert!(outcome.message.contains("direto à impressora"));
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
        };
        let service = PrintService::with_backend_and_timeouts(
            backend,
            Duration::from_secs(10),
            DEFAULT_JOB_TIMEOUT,
        )
        .expect("start print service");
        service.register_owner(1);
        let destination = directory.join("copia.pdf");
        let options = PrintOptions {
            print_to_file: Some(destination.clone()),
            ..PrintOptions::default()
        };
        service
            .submit_for_owner(1, PathBuf::from("tests/fixtures/small.pdf"), options)
            .expect("submit print-to-file job");
        let outcome =
            wait_for_outcome(&service, Duration::from_secs(15)).expect("print-to-file outcome");
        assert!(
            outcome.message.contains("salvo"),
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
                assert!(error.contains("próprio documento"), "unexpected: {error}");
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
        };
        let service = PrintService::with_backend_and_timeouts(
            backend,
            Duration::from_secs(10),
            DEFAULT_JOB_TIMEOUT,
        )
        .expect("start print service");
        service.register_owner(1);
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
            outcome.message.contains("gerado"),
            "unexpected: {}",
            outcome.message
        );
        let (document, _guard) = open_rendered(&destination);
        assert_eq!(document.n_pages(), 3);
        let _ = std::fs::remove_dir_all(&directory);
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
        service.register_owner(1);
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
            outcome.message.contains("direto à impressora"),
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
            "BENCHMARK 477 páginas: caminho rápido = {:?} | raster 2 por folha = {:?} | razão = {:.1}x",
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
}
