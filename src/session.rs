use std::collections::HashMap;
use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_SESSION_TEMP_ID: AtomicU64 = AtomicU64::new(0);

fn try_persist_session_file(path: &Path, contents: &[u8]) -> Result<(), String> {
    let parent = path.parent().unwrap_or(Path::new("."));
    let result = (|| {
        fs::create_dir_all(parent)?;
        let id = NEXT_SESSION_TEMP_ID.fetch_add(1, Ordering::Relaxed);
        let filename = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("session");
        let temporary = parent.join(format!(".{filename}.{}.{}.tmp", std::process::id(), id));
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        let write_result = file.write_all(contents).and_then(|()| file.sync_all());
        drop(file);
        if let Err(error) = write_result {
            let _ = fs::remove_file(&temporary);
            return Err(error);
        }
        if let Err(error) = fs::rename(&temporary, path) {
            let _ = fs::remove_file(&temporary);
            return Err(error);
        }
        Ok(())
    })();

    result.map_err(|error| {
        crate::i18n::trf(
            "Could not save the session file {path}: {error}",
            &[
                ("path", path.display().to_string()),
                ("error", error.to_string()),
            ],
        )
    })
}

pub(crate) fn persist_session_file(path: &Path, contents: &[u8]) {
    if let Err(error) = try_persist_session_file(path, contents) {
        eprintln!("{error}");
    }
}

/// Últimas opções de impressão lembradas para uma impressora.
///
/// Só o que faz sentido repetir na próxima vez: papel, orientação,
/// escala, cor, modo frente e verso, páginas por folha, margem e
/// ordem das páginas na folha. Intervalo de páginas, página atual,
/// cópias e caminho de arquivo nunca são lembrados — repetir isso
/// sem a pessoa pedir imprimiria páginas/cópias erradas em silêncio.
/// Os valores são os identificadores estáveis do diálogo
/// (`"auto"`, `"fit"`, `"manual"`…); valor desconhecido no arquivo
/// volta ao padrão daquele campo, nunca a um chute.
#[derive(Clone, Debug, PartialEq)]
pub struct RememberedPrintOptions {
    /// Nome do papel como o CUPS entende (`media`, ex.: `"A4"`).
    pub paper: String,
    /// `"auto"`, `"portrait"` ou `"landscape"`.
    pub orientation: String,
    /// `"fit"` (padrão, ajustar à página), `"actual"` ou
    /// `"percent"`. `"fit-printable"` e `"fit-page"`, de uma
    /// versão que separava os dois ajustes, migram para
    /// `"fit"`: a opção de ajustar à área saiu e o padrão
    /// voltou a ser ajustar à página.
    pub scale: String,
    pub scale_percent: u32,
    /// `"color"` ou `"gray"`.
    pub color: String,
    /// `"one-sided"`, `"long-edge"`, `"short-edge"` ou `"manual"`.
    pub duplex: String,
    pub pages_per_sheet: u32,
    pub booklet: bool,
    pub margin_mm: f64,
    /// `"rows"` ou `"columns"`.
    pub sheet_order: String,
    /// Opções avançadas anunciadas pela impressora, só as
    /// diferentes do padrão da fila (`nome=valor` do CUPS).
    pub printer_options: Vec<(String, String)>,
}

impl Default for RememberedPrintOptions {
    fn default() -> Self {
        // Padrões de leigo: orientação automática e escala que não
        // corta, um lado só, uma página por folha.
        Self {
            paper: "A4".to_string(),
            orientation: "auto".to_string(),
            scale: "fit".to_string(),
            scale_percent: 100,
            color: "color".to_string(),
            duplex: "one-sided".to_string(),
            pages_per_sheet: 1,
            booklet: false,
            margin_mm: 0.0,
            sheet_order: "rows".to_string(),
            printer_options: Vec::new(),
        }
    }
}

impl RememberedPrintOptions {
    /// Troca qualquer valor fora do conjunto conhecido pelo padrão
    /// do campo (arquivo editado à mão ou de versão futura).
    pub fn normalized(mut self) -> Self {
        let defaults = Self::default();
        if self.paper.trim().is_empty() {
            self.paper = defaults.paper;
        }
        if !matches!(self.orientation.as_str(), "auto" | "portrait" | "landscape") {
            self.orientation = defaults.orientation;
        }
        if matches!(self.scale.as_str(), "fit-printable" | "fit-page") {
            self.scale = defaults.scale.clone();
        }
        if !matches!(self.scale.as_str(), "fit" | "actual" | "percent") {
            self.scale = defaults.scale;
        }
        self.scale_percent = self.scale_percent.clamp(10, 400);
        if !matches!(self.color.as_str(), "color" | "gray") {
            self.color = defaults.color;
        }
        if !matches!(
            self.duplex.as_str(),
            "one-sided" | "long-edge" | "short-edge" | "manual"
        ) {
            self.duplex = defaults.duplex;
        }
        if !matches!(self.pages_per_sheet, 1 | 2 | 4 | 6 | 9 | 16) {
            self.pages_per_sheet = defaults.pages_per_sheet;
        }
        self.margin_mm = if self.margin_mm.is_finite() {
            self.margin_mm.clamp(0.0, 25.0)
        } else {
            defaults.margin_mm
        };
        if !matches!(self.sheet_order.as_str(), "rows" | "columns") {
            self.sheet_order = defaults.sheet_order;
        }
        self.printer_options = crate::printer_options::clean_choices(&self.printer_options);
        self
    }

    fn encode(&self) -> String {
        let options = self.clone().normalized();
        format!(
            "paper={};orientation={};scale={};percent={};color={};duplex={};\
             per_sheet={};booklet={};margin_mm={};order={};extra={}",
            options.paper,
            options.orientation,
            options.scale,
            options.scale_percent,
            options.color,
            options.duplex,
            options.pages_per_sheet,
            u8::from(options.booklet),
            options.margin_mm,
            options.sheet_order,
            options
                .printer_options
                .iter()
                .map(|(name, value)| format!("{name}:{value}"))
                .collect::<Vec<_>>()
                .join("|")
        )
    }

    fn decode(value: &str) -> Self {
        let mut options = Self::default();
        for field in value.split(';') {
            let Some((key, field_value)) = field.split_once('=') else {
                continue;
            };
            match key.trim() {
                "paper" => options.paper = field_value.trim().to_string(),
                "orientation" => options.orientation = field_value.trim().to_string(),
                "scale" => options.scale = field_value.trim().to_string(),
                "percent" => {
                    if let Ok(parsed) = field_value.trim().parse() {
                        options.scale_percent = parsed;
                    }
                }
                "color" => options.color = field_value.trim().to_string(),
                "duplex" => options.duplex = field_value.trim().to_string(),
                "per_sheet" => {
                    if let Ok(parsed) = field_value.trim().parse() {
                        options.pages_per_sheet = parsed;
                    }
                }
                "booklet" => options.booklet = field_value.trim() == "1",
                "margin_mm" => {
                    if let Ok(parsed) = field_value.trim().replace(',', ".").parse() {
                        options.margin_mm = parsed;
                    }
                }
                "order" => options.sheet_order = field_value.trim().to_string(),
                "extra" => {
                    options.printer_options = field_value
                        .split('|')
                        .filter_map(|pair| pair.split_once(':'))
                        .map(|(name, value)| (name.trim().to_string(), value.trim().to_string()))
                        .collect();
                }
                _ => {}
            }
        }
        options.normalized()
    }
}

/// Nome de impressora que cabe no arquivo de configurações
/// (`print_options:<nome>=…`). Nome do CUPS não tem `=` nem quebra
/// de linha; se tiver, simplesmente não lembramos as opções dela.
fn remembered_printer_name_is_storable(name: &str) -> bool {
    !name.trim().is_empty() && !name.contains(['=', '\n', '\r'])
}

#[derive(Clone, Debug, PartialEq)]
pub struct AppSettings {
    pub default_layout: String,
    /// Ajuste padrão ao abrir: "fit-page", "fit-width" ou "manual".
    /// A preferência manda sobre a memória por documento (página,
    /// escala e rotação continuam lembradas por documento).
    pub default_zoom_mode: String,
    /// Tamanho padrão das miniaturas para documento novo:
    /// "small", "medium" ou "large" (convertido para a largura
    /// inicial da barra). Documento conhecido volta na largura
    /// guardada dele, arrastada no divisor.
    pub thumbnail_size: String,
    /// "system" (follow the desktop), "light" or "dark" (B40). The old
    /// code forced dark with no way to change it.
    pub theme: String,
    /// Apresentação do menu: "hamburger" (botão ☰, padrão) ou
    /// "menubar" (barra clássica Arquivo/Seleção/Página/Favoritos/Exibir/Ajuda).
    /// As ações são as mesmas nos dois modos.
    pub menu_style: String,
    pub shortcuts: HashMap<String, String>,
    /// Últimas opções de impressão por impressora (nome → opções).
    pub print_options_by_printer: HashMap<String, RememberedPrintOptions>,
    /// Última impressora usada, para pré-selecionar no diálogo.
    pub last_printer: Option<String>,
    /// Quantos documentos recentes a tela inicial mostra
    /// (padrão 50, configurável nas Preferências).
    pub recent_limit: usize,
    /// Idioma do OCR: "auto" (segue a interface) ou código do
    /// Tesseract, podendo combinar com inglês ("por+eng").
    pub ocr_language: String,
    /// Guardar o texto reconhecido em cache no disco para
    /// reabrir sem OCR de novo (padrão ligado; desligar não
    /// apaga o que já está guardado — limpar é botão próprio
    /// nas Configurações).
    pub ocr_cache_enabled: bool,
    /// Guardar a última página mostrada em disco para reabrir
    /// mostrando na hora (padrão ligado; desligar não apaga o
    /// que já está guardado — limpar é botão próprio).
    pub page_cache_enabled: bool,
    /// Voz da leitura em voz alta: "auto" (segue a interface)
    /// ou locale do catálogo de vozes naturais ("pt_BR", …).
    pub speech_voice: String,
    /// Cor atual do marca-texto (pincel da barra): "yellow",
    /// "green", "pink" ou "blue".
    pub highlight_color: String,
    /// "Incluir subpastas" ao abrir uma pasta: a última
    /// escolha do checkbox fica lembrada (padrão desligado:
    /// só os PDF da pasta escolhida).
    pub open_folder_recursive: bool,
}

/// Recentes mostrados na tela inicial por padrão.
pub const DEFAULT_RECENT_LIMIT: usize = 50;
/// Limites sensatos da configuração de recentes.
pub const MIN_RECENT_LIMIT: usize = 1;
pub const MAX_RECENT_LIMIT: usize = 200;

/// Quantidade de recentes válida: fora do intervalo, prende no
/// limite mais próximo (nunca zero, nunca absurdo).
pub fn normalize_recent_limit(value: usize) -> usize {
    value.clamp(MIN_RECENT_LIMIT, MAX_RECENT_LIMIT)
}

/// Incremento de zoom fixo: 10% por passo (tecla, botão e roda).
/// Decisão de produto: sem configuração, um passo só para todos.
pub const ZOOM_STEP: f64 = 0.05;

/// Only these theme values are accepted from the settings file (B39):
/// anything else falls back to following the system.
pub fn normalize_theme(value: &str) -> String {
    match value.trim().to_ascii_lowercase().as_str() {
        "light" => "light".to_string(),
        "dark" => "dark".to_string(),
        _ => "system".to_string(),
    }
}

/// Only these layout ids are accepted from the settings file (B39).
pub fn normalize_layout(value: &str) -> String {
    match value.trim() {
        "continuous" => "continuous".to_string(),
        "two-page" => "two-page".to_string(),
        _ => "single".to_string(),
    }
}

/// Tamanho das miniaturas: só os três valores conhecidos; qualquer
/// outra coisa volta para o médio.
/// Estilo de menu: só os dois conhecidos; qualquer outra coisa
/// volta para o hambúrguer, que é o padrão de hoje.
pub fn normalize_menu_style(value: &str) -> String {
    match value.trim().to_ascii_lowercase().as_str() {
        "menubar" | "menu-bar" | "barra" => "menubar".to_string(),
        _ => "hamburger".to_string(),
    }
}

pub fn normalize_zoom_mode(value: &str) -> String {
    match value.trim() {
        "fit-width" => "fit-width".to_string(),
        "manual" => "manual".to_string(),
        _ => "fit-page".to_string(),
    }
}

/// Limites da barra de miniaturas: abaixo de 124 o título do
/// painel e a moldura (barra − 32 = 92, perto da antiga pequena
/// de 84) ficam ilegíveis; acima de 256 a moldura (224) passa da
/// antiga grande (196) e a barra começa a comer o documento.
pub const SIDEBAR_WIDTH_MIN: i32 = 124;
pub const SIDEBAR_WIDTH_MAX: i32 = 256;
/// Largura do padrão médio: moldura de 140, perto da antiga
/// média (132).
pub const SIDEBAR_WIDTH_DEFAULT: i32 = 172;

/// Tamanho padrão das miniaturas: só os três valores conhecidos;
/// qualquer outra coisa volta para o médio.
pub fn normalize_thumbnail_size(value: &str) -> String {
    match value.trim().to_ascii_lowercase().as_str() {
        "small" => "small".to_string(),
        "large" => "large".to_string(),
        _ => "medium".to_string(),
    }
}

/// Largura inicial da barra para documento novo, a partir do
/// tamanho padrão das Configurações (que continua valendo).
pub fn default_sidebar_width(thumbnail_size: &str) -> i32 {
    legacy_thumbnail_size_width(&normalize_thumbnail_size(thumbnail_size))
        .unwrap_or(SIDEBAR_WIDTH_DEFAULT)
}

pub fn normalize_sidebar_width(value: i32) -> i32 {
    value.clamp(SIDEBAR_WIDTH_MIN, SIDEBAR_WIDTH_MAX)
}

/// Migração dos tamanhos antigos P/M/G para largura de barra
/// preservando o tamanho visual da moldura (84/132/196 com o
/// respiro de 32): pequena 124, média 172, grande 236.
pub fn legacy_thumbnail_size_width(value: &str) -> Option<i32> {
    match value.trim().to_ascii_lowercase().as_str() {
        "small" => Some(124),
        "medium" => Some(172),
        "large" => Some(236),
        _ => None,
    }
}

/// Largura guardada lida do disco: número (formato atual) ou
/// P/M/G (formato anterior, migrado). Inválido devolve 0 =
/// sem escolha guardada, nunca um chute.
pub fn parse_sidebar_width(value: &str) -> i32 {
    let value = value.trim();
    if let Ok(parsed) = value.parse::<i32>() {
        if parsed > 0 {
            return normalize_sidebar_width(parsed);
        }
        return 0;
    }
    legacy_thumbnail_size_width(value).unwrap_or(0)
}

/// Largura efetiva do documento: a guardada dele, ou a do
/// tamanho padrão das Configurações para documento novo.
pub fn document_sidebar_width(saved: i32, default: i32) -> i32 {
    if saved > 0 {
        normalize_sidebar_width(saved)
    } else {
        normalize_sidebar_width(default)
    }
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            default_layout: "single".to_string(),
            default_zoom_mode: "fit-page".to_string(),
            thumbnail_size: "medium".to_string(),
            theme: "system".to_string(),
            menu_style: "hamburger".to_string(),
            shortcuts: default_shortcuts(),
            print_options_by_printer: HashMap::new(),
            last_printer: None,
            recent_limit: DEFAULT_RECENT_LIMIT,
            ocr_language: "auto".to_string(),
            ocr_cache_enabled: true,
            page_cache_enabled: true,
            speech_voice: "auto".to_string(),
            highlight_color: "yellow".to_string(),
            open_folder_recursive: false,
        }
    }
}

pub fn default_shortcuts() -> HashMap<String, String> {
    HashMap::from([
        ("open_file".to_string(), "Ctrl+O".to_string()),
        ("open_folder".to_string(), "Ctrl+Shift+O".to_string()),
        ("focus_search".to_string(), "Ctrl+F".to_string()),
        ("print".to_string(), "Ctrl+P".to_string()),
        ("next_page".to_string(), "PageDown".to_string()),
        ("previous_page".to_string(), "PageUp".to_string()),
        // B54: first/last page are now remappable (defaults Home/End).
        ("first_page".to_string(), "Home".to_string()),
        ("last_page".to_string(), "End".to_string()),
        ("zoom_in".to_string(), "Plus".to_string()),
        ("zoom_out".to_string(), "Minus".to_string()),
        ("fit_width".to_string(), "F".to_string()),
        ("fit_page".to_string(), "G".to_string()),
        ("rotate_left".to_string(), "L".to_string()),
        ("rotate_right".to_string(), "R".to_string()),
        ("mirror_page".to_string(), "M".to_string()),
        ("tab_list".to_string(), "Ctrl+Shift+L".to_string()),
        ("copy_page_image".to_string(), "Ctrl+Shift+C".to_string()),
        ("set_bookmark".to_string(), "B".to_string()),
        ("go_to_bookmark".to_string(), "Shift+B".to_string()),
        ("mark_text".to_string(), "Ctrl+H".to_string()),
    ])
}

pub fn settings_file_for_home(home: &Path) -> PathBuf {
    session_storage_dir_for(home).join("app_settings.txt")
}

pub fn try_save_app_settings_for_home(home: &Path, settings: &AppSettings) -> Result<(), String> {
    let mut lines = vec![
        format!("default_layout={}", settings.default_layout),
        format!(
            "default_zoom_mode={}",
            normalize_zoom_mode(&settings.default_zoom_mode)
        ),
        format!(
            "thumbnail_size={}",
            normalize_thumbnail_size(&settings.thumbnail_size)
        ),
        format!("theme={}", normalize_theme(&settings.theme)),
        format!("menu_style={}", normalize_menu_style(&settings.menu_style)),
        format!(
            "recent_limit={}",
            normalize_recent_limit(settings.recent_limit)
        ),
        format!(
            "ocr_language={}",
            crate::ocr_language::normalize(&settings.ocr_language)
        ),
        format!(
            "ocr_cache={}",
            if settings.ocr_cache_enabled { "1" } else { "0" }
        ),
        format!(
            "page_cache={}",
            if settings.page_cache_enabled {
                "1"
            } else {
                "0"
            }
        ),
        format!(
            "speech_voice={}",
            crate::voice::normalize_choice(&settings.speech_voice)
        ),
        format!(
            "highlight_color={}",
            crate::text_highlight::normalize_color_id(&settings.highlight_color)
        ),
        format!(
            "open_folder_recursive={}",
            if settings.open_folder_recursive {
                "1"
            } else {
                "0"
            }
        ),
    ];
    let mut shortcuts = settings.shortcuts.clone();
    for (action, value) in shortcuts.iter_mut() {
        let normalized = value.trim();
        if normalized.is_empty() {
            *value = default_shortcuts().get(action).cloned().unwrap_or_default();
        }
    }
    for (action, value) in shortcuts.iter() {
        lines.push(format!("shortcut:{action}={value}"));
    }
    if let Some(printer) = &settings.last_printer {
        if remembered_printer_name_is_storable(printer) {
            lines.push(format!("print_last_printer={printer}"));
        }
    }
    // Ordem estável no arquivo, para ele não mudar à toa a cada
    // salvamento (HashMap não garante ordem).
    let mut printers: Vec<&String> = settings.print_options_by_printer.keys().collect();
    printers.sort();
    for printer in printers {
        if remembered_printer_name_is_storable(printer) {
            lines.push(format!(
                "print_options:{printer}={}",
                settings.print_options_by_printer[printer].encode()
            ));
        }
    }
    try_persist_session_file(&settings_file_for_home(home), lines.join("\n").as_bytes())
}

pub fn load_app_settings_for_home(home: &Path) -> AppSettings {
    let file = settings_file_for_home(home);
    let defaults = AppSettings::default();
    let Ok(content) = fs::read_to_string(file) else {
        return defaults;
    };

    let mut settings = defaults.clone();
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.splitn(2, '=');
        let Some(key) = parts.next() else {
            continue;
        };
        let Some(value) = parts.next() else {
            continue;
        };
        match key {
            "default_layout" => settings.default_layout = normalize_layout(value),
            "default_zoom_mode" => settings.default_zoom_mode = normalize_zoom_mode(value),
            "thumbnail_size" => settings.thumbnail_size = normalize_thumbnail_size(value),
            "theme" => settings.theme = normalize_theme(value),
            "menu_style" => settings.menu_style = normalize_menu_style(value),
            "ocr_language" => {
                settings.ocr_language = crate::ocr_language::normalize(value);
            }
            "ocr_cache" => {
                settings.ocr_cache_enabled = value.trim() != "0";
            }
            "page_cache" => {
                settings.page_cache_enabled = value.trim() != "0";
            }
            "speech_voice" => {
                settings.speech_voice = crate::voice::normalize_choice(value);
            }
            "highlight_color" => {
                settings.highlight_color = crate::text_highlight::normalize_color_id(value);
            }
            "open_folder_recursive" => {
                settings.open_folder_recursive = value.trim() == "1";
            }
            "recent_limit" => {
                if let Ok(parsed) = value.trim().parse::<usize>() {
                    settings.recent_limit = normalize_recent_limit(parsed);
                }
            }
            // "zoom_step" de configuração antiga: ignorado, o
            // passo é fixo em 10% e não ressuscita ajuste.
            "zoom_step" => {}
            // Arquivo antigo, sem estes campos, abre com os padrões:
            // nenhuma opção lembrada e nenhuma última impressora.
            "print_last_printer" => {
                if remembered_printer_name_is_storable(value) {
                    settings.last_printer = Some(value.trim().to_string());
                }
            }
            _ if key.starts_with("print_options:") => {
                let printer = key.trim_start_matches("print_options:");
                if remembered_printer_name_is_storable(printer) {
                    settings.print_options_by_printer.insert(
                        printer.trim().to_string(),
                        RememberedPrintOptions::decode(value),
                    );
                }
            }
            _ if key.starts_with("shortcut:") => {
                let action = key.trim_start_matches("shortcut:");
                // B39: a malformed shortcut in the file used to replace
                // the working default with garbage. Keep the default.
                if defaults.shortcuts.contains_key(action)
                    && crate::dialogs::normalized_shortcut(value).is_some()
                {
                    settings
                        .shortcuts
                        .insert(action.to_string(), value.to_string());
                }
            }
            _ => {}
        }
    }
    settings
}

pub fn load_app_settings() -> AppSettings {
    let home = env::var("HOME").unwrap_or_else(|_| ".".to_string());
    load_app_settings_for_home(Path::new(&home))
}

// ---------------------------------------------------------------------
// Configurações em memória, com dono único.
//
// Antes, cada tecla, clique de zoom e evento de roda relia e
// reparseava o arquivo de configurações na thread da interface
// (A12). Agora o arquivo é lido uma única vez, na primeira consulta;
// depois disso a fonte da verdade é esta cópia em memória, e salvar
// pelas Preferências atualiza a cópia e o arquivo juntos. Editar o
// arquivo à mão com o programa aberto não tem mais efeito imediato —
// vale na próxima abertura, como nos outros programas.
thread_local! {
    static CURRENT_SETTINGS: std::cell::RefCell<Option<AppSettings>> =
        const { std::cell::RefCell::new(None) };
}

/// Consulta as configurações atuais sem reler o disco. O fechamento
/// recebe a referência emprestada: não deve chamar
/// `save_current_app_settings` (empréstimo duplo).
pub fn with_current_app_settings<R>(read: impl FnOnce(&AppSettings) -> R) -> R {
    CURRENT_SETTINGS.with(|slot| {
        if slot.borrow().is_none() {
            let loaded = load_app_settings();
            crate::page_cache::set_enabled(loaded.page_cache_enabled);
            *slot.borrow_mut() = Some(loaded);
        }
        read(slot.borrow().as_ref().expect("settings just loaded"))
    })
}

/// Cópia das configurações atuais (para o diálogo de Preferências).
pub fn current_app_settings() -> AppSettings {
    with_current_app_settings(|settings| settings.clone())
}

/// Salva as configurações: persiste no arquivo e, só se a escrita
/// der certo, troca a cópia em memória — memória e disco nunca
/// divergem em silêncio.
pub fn save_current_app_settings(settings: &AppSettings) -> Result<(), String> {
    // Sem HOME não há onde salvar: recusar em vez de gravar em
    // "./.local/share/bigpdfview" (B55).
    let home = env::var("HOME")
        .map_err(|_| crate::i18n::tr("Could not find your user folder to save the settings."))?;
    try_save_app_settings_for_home(Path::new(&home), settings)?;
    crate::page_cache::set_enabled(settings.page_cache_enabled);
    CURRENT_SETTINGS.with(|slot| *slot.borrow_mut() = Some(settings.clone()));
    Ok(())
}

#[derive(Clone, Debug, PartialEq)]
pub struct PersistedDocumentView {
    pub page_index: i32,
    pub scale: f64,
    pub rotation: i32,
    pub layout_mode: String,
    /// Modo de zoom lembrado por documento: "fit-page", "fit-width"
    /// ou "manual". Arquivos de sessão antigos não têm a coluna; a
    /// leitura deles devolve "manual" com a escala salva, que era a
    /// vista que o usuário tinha.
    pub zoom_mode: String,
    /// Largura da barra de miniaturas deste documento (px).
    /// 0 = nunca arrastada neste documento (arquivo de sessão
    /// antigo ou documento novo): vale o padrão (última usada).
    pub sidebar_width: i32,
    /// Páginas favoritadas deste documento, em ordem crescente
    /// e sem repetição. Arquivo antigo guardava uma página só
    /// na coluna (ou -1 = nenhuma): a leitura migra para a
    /// lista sem perder o favorito guardado.
    pub favorite_pages: Vec<i32>,
    /// Vista espelhada na horizontal neste documento. Arquivo
    /// antigo sem a coluna = não espelhado.
    pub mirrored: bool,
}

pub fn session_storage_dir_for(home: &Path) -> PathBuf {
    let storage = home.join(".local/share/bigpdfview");
    let _ = fs::create_dir_all(&storage);
    storage
}

pub fn session_storage_dir() -> PathBuf {
    let home = env::var("HOME").unwrap_or_else(|_| ".".to_string());
    session_storage_dir_for(Path::new(&home))
}

fn resume_last_document_file_for_home(home: &Path) -> PathBuf {
    session_storage_dir_for(home).join("resume_last_document.txt")
}

fn last_document_file_for_home(home: &Path) -> PathBuf {
    session_storage_dir_for(home).join("last_document.txt")
}

pub fn remember_last_document_for_home(home: &Path, path: &Path) {
    let trimmed = path.to_string_lossy().trim().to_string();
    if trimmed.is_empty() {
        return;
    }
    persist_session_file(&last_document_file_for_home(home), trimmed.as_bytes());
}

pub fn remember_last_document(path: &Path) {
    // Retomada desligada não grava: religar meses depois não pode
    // ressuscitar um documento velho que a pessoa não pediu.
    if !should_resume_last_document() {
        return;
    }
    let home = env::var("HOME").unwrap_or_else(|_| ".".to_string());
    remember_last_document_for_home(Path::new(&home), path);
}

/// Apaga o último documento lembrado (ao desligar a retomada).
pub fn clear_last_document_for_home(home: &Path) {
    let _ = fs::remove_file(last_document_file_for_home(home));
}

pub fn last_opened_document_for_home(home: &Path) -> Option<PathBuf> {
    let content = fs::read_to_string(last_document_file_for_home(home)).ok()?;
    let path = PathBuf::from(content.trim());
    (path.is_file()
        && path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("pdf")))
    .then_some(path)
}

pub fn last_opened_document() -> Option<PathBuf> {
    let home = env::var("HOME").unwrap_or_else(|_| ".".to_string());
    last_opened_document_for_home(Path::new(&home))
}

pub fn remember_resume_last_document_for_home(
    home: &Path,
    should_resume: bool,
) -> Result<(), String> {
    let value = if should_resume { "1" } else { "0" };
    try_persist_session_file(&resume_last_document_file_for_home(home), value.as_bytes())?;
    if !should_resume {
        clear_last_document_for_home(home);
        // Desligar a retomada apaga também a sessão de abas:
        // religar depois não ressuscita o que estava aberto.
        let _ =
            fs::remove_file(session_storage_dir_for(home).join(crate::tab_session::OPEN_TABS_FILE));
    }
    Ok(())
}

pub fn remember_resume_last_document(should_resume: bool) -> Result<(), String> {
    let home = env::var("HOME")
        .ok()
        .filter(|home| !home.trim().is_empty())
        .ok_or_else(|| crate::i18n::tr("your user folder was not found"))?;
    remember_resume_last_document_for_home(Path::new(&home), should_resume)
}

pub fn should_resume_last_document_for_home(home: &Path) -> bool {
    let file = resume_last_document_file_for_home(home);
    let Ok(content) = fs::read_to_string(file) else {
        return true;
    };
    content.trim() == "1"
}

pub fn should_resume_last_document() -> bool {
    let home = env::var("HOME").unwrap_or_else(|_| ".".to_string());
    should_resume_last_document_for_home(Path::new(&home))
}

pub fn remember_window_geometry_for_home(home: &Path, width: i32, height: i32) {
    let (width, height) = normalize_window_geometry(width, height);
    let storage = session_storage_dir_for(home);
    let file = storage.join("window_size.txt");
    persist_session_file(&file, format!("{width} {height}").as_bytes());
}

pub(crate) fn normalize_window_geometry(width: i32, height: i32) -> (i32, i32) {
    const MIN_WIDTH: i32 = 800;
    const MIN_HEIGHT: i32 = 480;
    const MAX_WIDTH: i32 = 16_384;
    const MAX_HEIGHT: i32 = 16_384;
    (
        width.clamp(MIN_WIDTH, MAX_WIDTH),
        height.clamp(MIN_HEIGHT, MAX_HEIGHT),
    )
}

fn window_state_file_for_home(home: &Path) -> PathBuf {
    session_storage_dir_for(home).join("window_state.txt")
}

pub fn remember_window_state_for_home(home: &Path, is_maximized: bool) {
    let file = window_state_file_for_home(home);
    let maximized = if is_maximized { "1" } else { "0" };
    persist_session_file(&file, format!("maximized={maximized}\n").as_bytes());
}

pub fn remember_window_state(is_maximized: bool) {
    let home = env::var("HOME").unwrap_or_else(|_| ".".to_string());
    remember_window_state_for_home(Path::new(&home), is_maximized);
}

pub fn remember_window_geometry(width: i32, height: i32) {
    let home = env::var("HOME").unwrap_or_else(|_| ".".to_string());
    remember_window_geometry_for_home(Path::new(&home), width, height);
}

pub fn last_window_geometry_for_home(home: &Path) -> Option<(i32, i32)> {
    let file = session_storage_dir_for(home).join("window_size.txt");
    let content = fs::read_to_string(file).ok()?;
    let mut parts = content.split_whitespace();
    let width = parts.next()?.parse::<i32>().ok()?;
    let height = parts.next()?.parse::<i32>().ok()?;
    Some(normalize_window_geometry(width, height))
}

pub fn last_window_state_for_home(home: &Path) -> Option<bool> {
    let content = fs::read_to_string(window_state_file_for_home(home)).ok()?;
    for line in content.lines() {
        // B17: one malformed line used to discard the whole file.
        // Skip bad lines instead. Arquivo antigo pode ter a linha
        // fullscreen= de quando o recurso existia: é ignorada.
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if key.trim() == "maximized" {
            let value = value.trim();
            return Some(value == "1" || value.eq_ignore_ascii_case("true"));
        }
    }
    Some(false)
}

pub fn remember_last_directory_for_home(home: &Path, dir: &Path) {
    let storage = session_storage_dir_for(home);
    let _ = fs::create_dir_all(&storage);
    let file = storage.join("last_dir.txt");
    let trimmed = dir.to_string_lossy().trim().to_string();
    if trimmed.is_empty() {
        let _ = fs::remove_file(file);
        return;
    }
    persist_session_file(&file, trimmed.as_bytes());
}

pub fn remember_last_directory(dir: &Path) {
    let home = env::var("HOME").unwrap_or_else(|_| ".".to_string());
    remember_last_directory_for_home(Path::new(&home), dir);
}

pub fn last_directory_for_home(home: &Path) -> Option<PathBuf> {
    let file = session_storage_dir_for(home).join("last_dir.txt");
    let content = fs::read_to_string(file).ok()?;
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(PathBuf::from(trimmed))
}

pub fn last_directory_for_home_path() -> Option<PathBuf> {
    let home = env::var("HOME").unwrap_or_else(|_| ".".to_string());
    last_directory_for_home(Path::new(&home))
}

pub fn last_window_geometry_for_home_path() -> Option<(i32, i32)> {
    let home = env::var("HOME").unwrap_or_else(|_| ".".to_string());
    last_window_geometry_for_home(Path::new(&home))
}

pub fn last_window_state_for_home_path() -> Option<bool> {
    let home = env::var("HOME").unwrap_or_else(|_| ".".to_string());
    last_window_state_for_home(Path::new(&home))
}

/// Visibilidade dos painéis laterais: a escolha da pessoa manda.
/// Ocultou a barra de miniaturas (ou o painel auxiliar), ela fica
/// oculta ao trocar de aba, abrir documento e reabrir o programa;
/// deixou visível, fica visível. Quem nunca mexeu fica com o
/// padrão de sempre: miniaturas visíveis, auxiliar oculto.
fn panel_visibility_file_for_home(home: &Path) -> PathBuf {
    session_storage_dir_for(home).join("panel_visibility.txt")
}

fn panel_visible_for_home(home: &Path, key: &str, default_visible: bool) -> bool {
    let Ok(content) = fs::read_to_string(panel_visibility_file_for_home(home)) else {
        return default_visible;
    };
    for line in content.lines() {
        let Some((name, value)) = line.split_once('=') else {
            continue;
        };
        if name.trim() == key {
            let value = value.trim();
            if value == "1" || value.eq_ignore_ascii_case("true") {
                return true;
            }
            if value == "0" || value.eq_ignore_ascii_case("false") {
                return false;
            }
            return default_visible;
        }
    }
    default_visible
}

fn remember_panel_visible_for_home(home: &Path, key: &str, visible: bool) {
    let file = panel_visibility_file_for_home(home);
    // Preserva a linha do outro painel (e qualquer linha futura):
    // gravar um painel não pode apagar a escolha do outro.
    let mut lines: Vec<String> = fs::read_to_string(&file)
        .map(|content| {
            content
                .lines()
                .filter(|line| {
                    line.split_once('=')
                        .is_none_or(|(name, _)| name.trim() != key)
                })
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    lines.push(format!("{key}={}", if visible { "1" } else { "0" }));
    persist_session_file(&file, format!("{}\n", lines.join("\n")).as_bytes());
}

pub fn thumbnail_sidebar_visible_for_home(home: &Path) -> bool {
    panel_visible_for_home(home, "thumbnails", true)
}

pub fn thumbnail_sidebar_visible() -> bool {
    let home = env::var("HOME").unwrap_or_else(|_| ".".to_string());
    thumbnail_sidebar_visible_for_home(Path::new(&home))
}

pub fn remember_thumbnail_sidebar_visible(visible: bool) {
    let home = env::var("HOME").unwrap_or_else(|_| ".".to_string());
    remember_panel_visible_for_home(Path::new(&home), "thumbnails", visible);
}

pub fn auxiliary_sidebar_visible_for_home(home: &Path) -> bool {
    panel_visible_for_home(home, "auxiliary", false)
}

pub fn auxiliary_sidebar_visible() -> bool {
    let home = env::var("HOME").unwrap_or_else(|_| ".".to_string());
    auxiliary_sidebar_visible_for_home(Path::new(&home))
}

pub fn remember_auxiliary_sidebar_visible(visible: bool) {
    let home = env::var("HOME").unwrap_or_else(|_| ".".to_string());
    remember_panel_visible_for_home(Path::new(&home), "auxiliary", visible);
}

pub fn write_session_entries(path: &Path, entries: &[PathBuf]) {
    let joined = entries
        .iter()
        .filter_map(|entry| {
            let text = entry.to_string_lossy().to_string();
            if text.trim().is_empty() {
                None
            } else {
                Some(text)
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    persist_session_file(path, format!("{joined}\n").as_bytes());
}

pub fn read_session_entries(path: &Path) -> Vec<PathBuf> {
    let Ok(content) = fs::read_to_string(path) else {
        return Vec::new();
    };
    content
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(PathBuf::from)
        .collect()
}

pub fn normalize_recent_paths(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    // B45: spellings of the same file ("./doc.pdf", "doc.pdf",
    // "/home/x/../x/doc.pdf") used to live side by side in Recentes.
    // Canonicalizing collapses them to one entry.
    let mut seen = std::collections::HashSet::new();
    let mut unique = Vec::new();
    for path in paths {
        let canonical = path.canonicalize().unwrap_or_else(|_| path.clone());
        if seen.insert(canonical.clone()) {
            unique.push(canonical);
        }
    }
    unique
}

fn recent_documents_file_for_home(home: &Path) -> PathBuf {
    session_storage_dir_for(home).join("recent.txt")
}

fn recent_documents_file() -> PathBuf {
    session_storage_dir().join("recent.txt")
}

pub fn remember_recent_document(path: &Path) {
    let file = recent_documents_file();
    let mut docs = read_session_entries(&file);
    docs.insert(0, path.to_path_buf());
    let normalized = normalize_recent_paths(docs);
    // Retém até o máximo configurável (não só o exibido): subir o
    // limite nas Preferências mostra recentes mais antigos sem
    // precisar reabrir os documentos. Formato antigo (8 linhas)
    // continua válido — só passa a caber mais.
    write_session_entries(&file, &normalized[..normalized.len().min(MAX_RECENT_LIMIT)]);
}

pub fn newest_valid_recent_document(paths: &[PathBuf]) -> Option<PathBuf> {
    // B38: a directory (or a non-PDF file) used to be accepted as the
    // document to resume, and the open then failed. Same predicate as
    // `last_opened_document_for_home`.
    paths
        .iter()
        .find(|path| {
            path.is_file()
                && path
                    .extension()
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("pdf"))
        })
        .cloned()
}

pub fn load_recent_documents_for_home(home: &Path) -> Vec<PathBuf> {
    let docs = read_session_entries(&recent_documents_file_for_home(home));
    normalize_recent_paths(docs)
}

pub fn load_recent_documents() -> Vec<PathBuf> {
    let home = env::var("HOME").unwrap_or_else(|_| ".".to_string());
    load_recent_documents_for_home(Path::new(&home))
}

/// Limpa só a lista de recentes (`recent.txt`). Documentos,
/// sessão de abas, estado por documento e cache de OCR moram em
/// outros arquivos e não são tocados. Lista já vazia também é
/// sucesso: limpar de novo não pode virar erro para a pessoa.
pub fn clear_recent_documents_for_home(home: &Path) -> io::Result<()> {
    match fs::remove_file(recent_documents_file_for_home(home)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

pub fn clear_recent_documents() -> io::Result<()> {
    let home = env::var("HOME").unwrap_or_else(|_| ".".to_string());
    clear_recent_documents_for_home(Path::new(&home))
}

fn document_state_file(home: &Path) -> PathBuf {
    session_storage_dir_for(home).join("document_state.txt")
}

fn document_state_key(path: &Path) -> String {
    path.canonicalize()
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .to_string()
}

fn read_document_states(home: &Path) -> HashMap<String, PersistedDocumentView> {
    let file = document_state_file(home);
    let Ok(content) = fs::read_to_string(file) else {
        return HashMap::new();
    };

    let mut states = HashMap::new();
    for line in content.lines() {
        let mut parts = line.split('\t');
        let Some(path_key) = parts.next() else {
            continue;
        };
        let Some(page_index) = parts.next().and_then(|value| value.parse::<i32>().ok()) else {
            continue;
        };
        let Some(scale) = parts.next().and_then(|value| value.parse::<f64>().ok()) else {
            continue;
        };
        let Some(rotation) = parts.next().and_then(|value| value.parse::<i32>().ok()) else {
            continue;
        };
        let Some(layout_mode) = parts.next() else {
            continue;
        };
        let zoom_mode = parts.next().unwrap_or("manual");
        // Coluna da barra por documento: número (atual) ou
        // P/M/G (formato anterior, migrado na leitura); arquivo
        // antigo sem a coluna e valor inválido caem no padrão.
        let sidebar_width = parse_sidebar_width(parts.next().unwrap_or(""));
        let favorite_pages = parse_favorite_pages(parts.next().unwrap_or(""));
        let mirrored = parts.next() == Some("1");
        states.insert(
            path_key.to_string(),
            PersistedDocumentView {
                // Página salva absurda (arquivo de sessão editado/
                // corrompido) não pode estourar o spin nem pedir
                // render impossível: teto generoso na leitura.
                page_index: page_index.clamp(0, 1_000_000),
                scale,
                rotation,
                layout_mode: layout_mode.to_string(),
                zoom_mode: zoom_mode.to_string(),
                sidebar_width,
                favorite_pages,
                mirrored,
            },
        );
    }

    states
}

fn write_document_states(
    home: &Path,
    states: &HashMap<String, PersistedDocumentView>,
) -> Result<(), String> {
    // B37: views of deleted files accumulated forever. Prune them on
    // every write; the file only grows with documents that exist.
    let file = document_state_file(home);
    let mut lines = Vec::new();
    for (path, state) in states {
        if !Path::new(path).is_file() {
            continue;
        }
        lines.push(format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            path,
            state.page_index,
            state.scale,
            state.rotation,
            state.layout_mode,
            state.zoom_mode,
            if state.sidebar_width > 0 {
                normalize_sidebar_width(state.sidebar_width).to_string()
            } else {
                String::new()
            },
            format_favorite_pages(&state.favorite_pages),
            if state.mirrored { 1 } else { 0 }
        ));
    }
    lines.sort_unstable();
    try_persist_session_file(&file, lines.join("\n").as_bytes())
}

#[allow(clippy::too_many_arguments)]
pub fn try_remember_document_view_for_home(
    home: &Path,
    path: &Path,
    page_index: i32,
    scale: f64,
    rotation: i32,
    layout_mode: &str,
    zoom_mode: &str,
    sidebar_width: i32,
    mirrored: bool,
) -> Result<(), String> {
    if layout_mode.trim().is_empty() {
        return Ok(());
    }
    let mut states = read_document_states(home);
    // Largura 0 não apaga a escolha guardada do documento:
    // quem salva a vista sem arrastar a barra preserva.
    let sidebar_width = if sidebar_width > 0 {
        normalize_sidebar_width(sidebar_width)
    } else {
        states
            .get(&document_state_key(path))
            .map(|state| state.sidebar_width)
            .unwrap_or(0)
    };
    // Salvar a vista não apaga as páginas favoritadas.
    let favorite_pages = states
        .get(&document_state_key(path))
        .map(|state| state.favorite_pages.clone())
        .unwrap_or_default();
    states.insert(
        document_state_key(path),
        PersistedDocumentView {
            page_index,
            scale,
            rotation,
            layout_mode: layout_mode.to_string(),
            zoom_mode: zoom_mode.to_string(),
            sidebar_width,
            favorite_pages,
            mirrored,
        },
    );
    write_document_states(home, &states)
}

/// Lê a coluna de favoritos: lista separada por vírgula
/// ("4,9,12"), página única do formato antigo ("9") ou
/// "-1"/vazio = nenhuma. Inválidos e repetidos caem fora;
/// ordem crescente sempre.
fn parse_favorite_pages(value: &str) -> Vec<i32> {
    let mut pages: Vec<i32> = value
        .split(',')
        .filter_map(|part| part.trim().parse::<i32>().ok())
        .filter(|page| (0..=1_000_000).contains(page))
        .collect();
    pages.sort_unstable();
    pages.dedup();
    pages
}

fn format_favorite_pages(pages: &[i32]) -> String {
    if pages.is_empty() {
        "-1".to_string()
    } else {
        pages
            .iter()
            .map(i32::to_string)
            .collect::<Vec<_>>()
            .join(",")
    }
}

/// Grava as páginas favoritadas do documento sem tocar na
/// vista guardada. Documento ainda sem vista salva ganha uma
/// linha mínima só para guardar os favoritos.
pub fn try_set_favorites_for_home(
    home: &Path,
    path: &Path,
    favorite_pages: &[i32],
) -> Result<(), String> {
    let mut favorite_pages = favorite_pages.to_vec();
    favorite_pages.sort_unstable();
    favorite_pages.dedup();
    let mut states = read_document_states(home);
    let key = document_state_key(path);
    match states.get_mut(&key) {
        Some(state) => state.favorite_pages = favorite_pages,
        None => {
            states.insert(
                key,
                PersistedDocumentView {
                    page_index: favorite_pages.first().copied().unwrap_or(0),
                    scale: 1.0,
                    rotation: 0,
                    layout_mode: "single".to_string(),
                    zoom_mode: "fit-page".to_string(),
                    sidebar_width: 0,
                    favorite_pages,
                    mirrored: false,
                },
            );
        }
    }
    write_document_states(home, &states)
}

pub fn try_set_favorites(path: &Path, favorite_pages: &[i32]) -> Result<(), String> {
    let home = env::var("HOME").unwrap_or_else(|_| ".".to_string());
    try_set_favorites_for_home(Path::new(&home), path, favorite_pages)
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub fn remember_document_view_for_home(
    home: &Path,
    path: &Path,
    page_index: i32,
    scale: f64,
    rotation: i32,
    layout_mode: &str,
    zoom_mode: &str,
    sidebar_width: i32,
    mirrored: bool,
) {
    if let Err(error) = try_remember_document_view_for_home(
        home,
        path,
        page_index,
        scale,
        rotation,
        layout_mode,
        zoom_mode,
        sidebar_width,
        mirrored,
    ) {
        eprintln!("{error}");
    }
}

#[allow(clippy::too_many_arguments)]
pub fn try_remember_document_view(
    path: &Path,
    page_index: i32,
    scale: f64,
    rotation: i32,
    layout_mode: &str,
    zoom_mode: &str,
    sidebar_width: i32,
    mirrored: bool,
) -> Result<(), String> {
    let home = env::var("HOME")
        .map_err(|_| crate::i18n::tr("Could not find your user folder to save the settings."))?;
    try_remember_document_view_for_home(
        Path::new(&home),
        path,
        page_index,
        scale,
        rotation,
        layout_mode,
        zoom_mode,
        sidebar_width,
        mirrored,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn remember_document_view(
    path: &Path,
    page_index: i32,
    scale: f64,
    rotation: i32,
    layout_mode: &str,
    zoom_mode: &str,
    sidebar_width: i32,
    mirrored: bool,
) {
    if let Err(error) = try_remember_document_view(
        path,
        page_index,
        scale,
        rotation,
        layout_mode,
        zoom_mode,
        sidebar_width,
        mirrored,
    ) {
        eprintln!("{error}");
    }
}

pub fn load_document_view_for_home(home: &Path, path: &Path) -> Option<PersistedDocumentView> {
    let states = read_document_states(home);
    states.get(&document_state_key(path)).cloned()
}

pub fn load_document_view(path: &Path) -> Option<PersistedDocumentView> {
    let home = env::var("HOME").unwrap_or_else(|_| ".".to_string());
    load_document_view_for_home(Path::new(&home), path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_geometry_is_sanitized_before_persistence() {
        assert_eq!(normalize_window_geometry(320, 319), (800, 480));
        assert_eq!(normalize_window_geometry(20_000, 20_000), (16_384, 16_384));
        assert_eq!(normalize_window_geometry(1080, 760), (1080, 760));
    }

    #[test]
    fn remembers_and_loads_per_document_view() {
        let base = std::env::temp_dir().join(format!(
            "bigpdfview-docstate-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("unix epoch available")
                .as_nanos()
        ));
        let home = base.join("home");
        let docs = home.join("docs");
        let _ = fs::create_dir_all(&docs);
        let doc = docs.join("sample.pdf");
        let _ = fs::write(&doc, b"pdf");

        remember_document_view_for_home(
            &home,
            &doc,
            7,
            1.25,
            90,
            "continuous",
            "fit-width",
            236,
            true,
        );
        let restored = load_document_view_for_home(&home, &doc).expect("state should exist");

        assert_eq!(restored.page_index, 7);
        assert_eq!(restored.rotation, 90);
        assert_eq!(restored.layout_mode, "continuous");
        assert_eq!(restored.zoom_mode, "fit-width");
        assert_eq!(restored.sidebar_width, 236);
        assert!(restored.mirrored);
        assert!((restored.scale - 1.25).abs() < 0.0001);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn legacy_document_view_without_zoom_mode_reads_as_manual() {
        // Sessões gravadas antes do modo fit persistente têm cinco
        // colunas; a vista salva era uma escala manual e deve ser
        // respeitada, não virar fit de surpresa.
        let base = std::env::temp_dir().join(format!(
            "bigpdfview-docstate-legacy-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("unix epoch available")
                .as_nanos()
        ));
        let home = base.join("home");
        let docs = home.join("docs");
        let _ = fs::create_dir_all(&docs);
        let doc = docs.join("sample.pdf");
        let _ = fs::write(&doc, b"pdf");
        let storage = session_storage_dir_for(&home);
        let key = doc.canonicalize().expect("canonical doc path");
        fs::write(
            storage.join("document_state.txt"),
            format!("{}\t2\t1.5\t0\tsingle", key.display()),
        )
        .expect("write legacy document state");

        let restored = load_document_view_for_home(&home, &doc).expect("legacy state");
        assert_eq!(restored.page_index, 2);
        assert_eq!(restored.zoom_mode, "manual");
        assert!((restored.scale - 1.5).abs() < 0.0001);
        // Sem a coluna nova: largura 0, vale o padrão.
        assert_eq!(restored.sidebar_width, 0);
        assert!(!restored.mirrored);
        assert_eq!(document_sidebar_width(restored.sidebar_width, 236), 236);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn sidebar_width_is_remembered_per_document() {
        let base = std::env::temp_dir().join(format!(
            "bigpdfview-docstate-thumb-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("unix epoch available")
                .as_nanos()
        ));
        let home = base.join("home");
        let docs = home.join("docs");
        let _ = fs::create_dir_all(&docs);
        let big = docs.join("big.pdf");
        let small = docs.join("small.pdf");
        let fresh = docs.join("fresh.pdf");
        for doc in [&big, &small, &fresh] {
            let _ = fs::write(doc, b"pdf");
        }

        remember_document_view_for_home(&home, &big, 3, 1.0, 0, "single", "manual", 240, false);
        remember_document_view_for_home(&home, &small, 1, 1.0, 0, "single", "manual", 130, false);
        // Salvar a vista sem arrastar a barra não apaga a largura.
        remember_document_view_for_home(&home, &big, 4, 1.0, 0, "single", "manual", 0, false);

        let restored_big = load_document_view_for_home(&home, &big).expect("big state");
        assert_eq!(restored_big.sidebar_width, 240);
        assert_eq!(restored_big.page_index, 4);
        let restored_small = load_document_view_for_home(&home, &small).expect("small state");
        assert_eq!(restored_small.sidebar_width, 130);
        // Documento novo: sem estado, largura é o padrão.
        assert!(load_document_view_for_home(&home, &fresh).is_none());
        assert_eq!(document_sidebar_width(0, 124), 124);
        // Migração P/M/G preserva o tamanho visual da moldura.
        assert_eq!(parse_sidebar_width("small"), 124);
        assert_eq!(parse_sidebar_width("medium"), 172);
        assert_eq!(parse_sidebar_width("large"), 236);
        // Número fora dos limites prende no limite; inválido cai
        // no padrão, nunca num chute.
        assert_eq!(parse_sidebar_width("999"), SIDEBAR_WIDTH_MAX);
        assert_eq!(parse_sidebar_width("huge"), 0);
        assert_eq!(
            document_sidebar_width(parse_sidebar_width("huge"), 236),
            236
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn app_settings_roundtrip_and_shortcut_overrides() {
        let base = std::env::temp_dir().join(format!(
            "bigpdfview-settings-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("unix epoch available")
                .as_nanos()
        ));
        let home = base.join("home");
        let settings = AppSettings {
            default_layout: "continuous".to_string(),
            default_zoom_mode: "fit-width".to_string(),
            thumbnail_size: "large".to_string(),
            theme: "dark".to_string(),
            shortcuts: HashMap::from([("open_file".to_string(), "Ctrl+O".to_string())]),
            ..AppSettings::default()
        };

        try_save_app_settings_for_home(&home, &settings).expect("save application settings");
        let restored = load_app_settings_for_home(&home);
        assert_eq!(restored.default_layout, "continuous");
        assert_eq!(restored.default_zoom_mode, "fit-width");
        assert_eq!(restored.thumbnail_size, "large");
        assert_eq!(restored.theme, "dark");
        assert_eq!(
            restored.shortcuts.get("open_file").map(String::as_str),
            Some("Ctrl+O")
        );

        let _ = fs::remove_dir_all(&base);
    }

    fn settings_test_home(label: &str) -> (PathBuf, PathBuf) {
        let base = std::env::temp_dir().join(format!(
            "bigpdfview-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("unix epoch available")
                .as_nanos()
        ));
        let home = base.join("home");
        (base, home)
    }

    #[test]
    fn old_settings_file_without_print_fields_opens_with_defaults() {
        // Arquivo gravado antes da memória de impressão: sem nenhum
        // campo novo, abre com padrões e sem última impressora.
        let (base, home) = settings_test_home("settings-old-print");
        let file = settings_file_for_home(&home);
        fs::create_dir_all(file.parent().expect("settings parent")).expect("create settings dir");
        fs::write(
            &file,
            "default_layout=continuous\nsplit_sync=false\nthumbnail_size=huge\nzoom_step=0.2\ntheme=light\n\
             shortcut:open_file=Ctrl+O\n",
        )
        .expect("write old settings");

        let restored = load_app_settings_for_home(&home);
        assert_eq!(restored.default_layout, "continuous");
        assert_eq!(restored.default_zoom_mode, "fit-page");
        assert_eq!(restored.thumbnail_size, "medium");
        assert!(restored.print_options_by_printer.is_empty());
        assert_eq!(restored.last_printer, None);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn recent_limit_defaults_clamps_and_roundtrips() {
        assert_eq!(normalize_recent_limit(0), MIN_RECENT_LIMIT);
        assert_eq!(normalize_recent_limit(50), 50);
        assert_eq!(normalize_recent_limit(9999), MAX_RECENT_LIMIT);
        let (base, home) = settings_test_home("settings-recent-limit");
        // Arquivo antigo, sem o campo: padrão 50.
        assert_eq!(
            load_app_settings_for_home(&home).recent_limit,
            DEFAULT_RECENT_LIMIT
        );
        let settings = AppSettings {
            recent_limit: 10,
            ..AppSettings::default()
        };
        try_save_app_settings_for_home(&home, &settings).expect("save settings");
        assert_eq!(load_app_settings_for_home(&home).recent_limit, 10);
        // Valor absurdo no arquivo prende no máximo, não quebra.
        let file = settings_file_for_home(&home);
        fs::write(&file, "recent_limit=99999\n").expect("write settings");
        assert_eq!(
            load_app_settings_for_home(&home).recent_limit,
            MAX_RECENT_LIMIT
        );
        fs::write(&file, "recent_limit=abc\n").expect("write settings");
        assert_eq!(
            load_app_settings_for_home(&home).recent_limit,
            DEFAULT_RECENT_LIMIT
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn ocr_language_defaults_and_roundtrips() {
        let (base, home) = settings_test_home("settings-ocr-language");
        // Arquivo antigo, sem o campo: automático.
        assert_eq!(load_app_settings_for_home(&home).ocr_language, "auto");
        let settings = AppSettings {
            ocr_language: "por+eng".to_string(),
            ..AppSettings::default()
        };
        try_save_app_settings_for_home(&home, &settings).expect("save settings");
        assert_eq!(load_app_settings_for_home(&home).ocr_language, "por+eng");
        // Valor inválido no arquivo volta para o automático.
        let file = settings_file_for_home(&home);
        fs::write(&file, "ocr_language=por; rm\n").expect("write settings");
        assert_eq!(load_app_settings_for_home(&home).ocr_language, "auto");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn speech_voice_defaults_and_roundtrips() {
        let (base, home) = settings_test_home("settings-speech-voice");
        // Arquivo antigo, sem o campo: automático.
        assert_eq!(load_app_settings_for_home(&home).speech_voice, "auto");
        let settings = AppSettings {
            speech_voice: "pt_PT".to_string(),
            ..AppSettings::default()
        };
        try_save_app_settings_for_home(&home, &settings).expect("save settings");
        assert_eq!(load_app_settings_for_home(&home).speech_voice, "pt_PT");
        // Valor fora do catálogo volta para o automático.
        let file = settings_file_for_home(&home);
        fs::write(&file, "speech_voice=ja_JP\n").expect("write settings");
        assert_eq!(load_app_settings_for_home(&home).speech_voice, "auto");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn remembered_print_options_roundtrip_per_printer() {
        let (base, home) = settings_test_home("settings-print-memory");
        let remembered = RememberedPrintOptions {
            paper: "Letter".to_string(),
            orientation: "landscape".to_string(),
            scale: "percent".to_string(),
            scale_percent: 90,
            color: "gray".to_string(),
            duplex: "manual".to_string(),
            pages_per_sheet: 2,
            booklet: true,
            margin_mm: 5.0,
            sheet_order: "columns".to_string(),
            printer_options: vec![
                ("BRInputSlot".to_string(), "Tray2".to_string()),
                ("BRMediaType".to_string(), "Glossy".to_string()),
            ],
        };
        let settings = AppSettings {
            print_options_by_printer: HashMap::from([
                ("Escritorio".to_string(), remembered.clone()),
                ("Casa".to_string(), RememberedPrintOptions::default()),
            ]),
            last_printer: Some("Escritorio".to_string()),
            ..AppSettings::default()
        };

        try_save_app_settings_for_home(&home, &settings).expect("save settings");
        let restored = load_app_settings_for_home(&home);
        assert_eq!(
            restored.print_options_by_printer.get("Escritorio"),
            Some(&remembered)
        );
        assert_eq!(
            restored.print_options_by_printer.get("Casa"),
            Some(&RememberedPrintOptions::default())
        );
        assert_eq!(restored.last_printer.as_deref(), Some("Escritorio"));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn remembered_print_options_with_garbage_values_fall_back_per_field() {
        let decoded = RememberedPrintOptions::decode(
            "paper=;orientation=deitada;scale=enorme;percent=abc;color=azul;\
             duplex=triplo;per_sheet=3;margin_mm=abc;order=diagonal",
        );
        assert_eq!(decoded, RememberedPrintOptions::default());
        // Percentual fora do intervalo é ajustado, não descartado.
        // Ajustes da versão que separava página/área migram
        // para o padrão atual, ajustar à página.
        assert_eq!(RememberedPrintOptions::decode("scale=fit").scale, "fit");
        assert_eq!(
            RememberedPrintOptions::decode("scale=fit-printable").scale,
            "fit"
        );
        assert_eq!(
            RememberedPrintOptions::decode("scale=fit-page").scale,
            "fit"
        );
        assert_eq!(RememberedPrintOptions::default().scale, "fit");
        let clamped = RememberedPrintOptions::decode("scale=percent;percent=9999");
        assert_eq!(clamped.scale, "percent");
        assert_eq!(clamped.scale_percent, 400);
    }

    #[test]
    fn last_document_roundtrip_rejects_missing_files() {
        let base = std::env::temp_dir().join(format!(
            "bigpdfview-last-document-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("unix epoch available")
                .as_nanos()
        ));
        let home = base.join("home");
        let document = home.join("last.pdf");
        let _ = fs::create_dir_all(document.parent().expect("document parent"));
        fs::write(&document, b"pdf").expect("create last document");

        remember_last_document_for_home(&home, &document);
        assert_eq!(last_opened_document_for_home(&home), Some(document.clone()));

        fs::remove_file(&document).expect("remove last document");
        assert_eq!(last_opened_document_for_home(&home), None);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn session_resume_flag_roundtrip() {
        let base = std::env::temp_dir().join(format!(
            "bigpdfview-resume-flag-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("unix epoch available")
                .as_nanos()
        ));
        let home = base.join("home");

        assert!(should_resume_last_document_for_home(&home));

        let _ = remember_resume_last_document_for_home(&home, false);
        assert!(!should_resume_last_document_for_home(&home));

        let _ = remember_resume_last_document_for_home(&home, true);
        assert!(should_resume_last_document_for_home(&home));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn turning_resume_off_forgets_the_last_document() {
        let base = std::env::temp_dir().join(format!(
            "bigpdfview-resume-off-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("unix epoch available")
                .as_nanos()
        ));
        let home = base.join("home");
        let document = home.join("last.pdf");
        let _ = fs::create_dir_all(document.parent().expect("document parent"));
        fs::write(&document, b"pdf").expect("create last document");
        remember_last_document_for_home(&home, &document);
        assert_eq!(last_opened_document_for_home(&home), Some(document));

        let _ = remember_resume_last_document_for_home(&home, false);
        assert_eq!(last_opened_document_for_home(&home), None);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn menu_style_roundtrips_and_garbage_falls_back_to_hamburger() {
        let (base, home) = settings_test_home("menu-style");
        // Padrão: hambúrguer.
        assert_eq!(AppSettings::default().menu_style, "hamburger");
        let settings = AppSettings {
            menu_style: "menubar".to_string(),
            ..AppSettings::default()
        };
        try_save_app_settings_for_home(&home, &settings).expect("save settings");
        assert_eq!(load_app_settings_for_home(&home).menu_style, "menubar");
        // Valor lixo no arquivo não quebra nem inventa apresentação.
        let file = settings_file_for_home(&home);
        let text = fs::read_to_string(&file).expect("read settings");
        fs::write(
            &file,
            text.replace("menu_style=menubar", "menu_style=banana"),
        )
        .expect("write garbage");
        assert_eq!(load_app_settings_for_home(&home).menu_style, "hamburger");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn absurd_saved_page_index_is_clamped_on_read() {
        let base = std::env::temp_dir().join(format!(
            "bigpdfview-absurd-page-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("unix epoch available")
                .as_nanos()
        ));
        let home = base.join("home");
        let document = home.join("doc.pdf");
        let _ = fs::create_dir_all(document.parent().expect("document parent"));
        fs::write(&document, b"pdf").expect("create document");
        let storage = session_storage_dir_for(&home);
        fs::write(
            storage.join("document_state.txt"),
            format!(
                "{}\t2147483647\t1.0\t0\tsingle\tmanual\n",
                document.display()
            ),
        )
        .expect("write absurd state");
        let view = load_document_view_for_home(&home, &document).expect("view");
        assert_eq!(view.page_index, 1_000_000);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn window_state_roundtrip() {
        let base = std::env::temp_dir().join(format!(
            "bigpdfview-window-state-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("unix epoch available")
                .as_nanos()
        ));
        let home = base.join("home");

        remember_window_state_for_home(&home, true);
        assert_eq!(last_window_state_for_home(&home), Some(true));

        remember_window_state_for_home(&home, false);
        assert_eq!(last_window_state_for_home(&home), Some(false));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn panel_visibility_roundtrip_keeps_the_other_panel() {
        let base = std::env::temp_dir().join(format!(
            "bigpdfview-panel-visibility-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("unix epoch available")
                .as_nanos()
        ));
        let home = base.join("home");

        // Quem nunca mexeu: miniaturas visíveis, auxiliar oculto.
        assert!(thumbnail_sidebar_visible_for_home(&home));
        assert!(!auxiliary_sidebar_visible_for_home(&home));

        // Ocultar as miniaturas fica gravado e não mexe no auxiliar.
        remember_panel_visible_for_home(&home, "thumbnails", false);
        assert!(!thumbnail_sidebar_visible_for_home(&home));
        assert!(!auxiliary_sidebar_visible_for_home(&home));

        // Mostrar o auxiliar não ressuscita as miniaturas.
        remember_panel_visible_for_home(&home, "auxiliary", true);
        assert!(!thumbnail_sidebar_visible_for_home(&home));
        assert!(auxiliary_sidebar_visible_for_home(&home));

        // E voltar a mostrar as miniaturas mantém o auxiliar.
        remember_panel_visible_for_home(&home, "thumbnails", true);
        assert!(thumbnail_sidebar_visible_for_home(&home));
        assert!(auxiliary_sidebar_visible_for_home(&home));

        // Linha estragada cai no padrão daquele painel, sem
        // apagar a escolha do outro.
        let storage = session_storage_dir_for(&home);
        fs::write(
            storage.join("panel_visibility.txt"),
            "thumbnails=banana\nauxiliary=1\n",
        )
        .expect("write malformed panel visibility");
        assert!(thumbnail_sidebar_visible_for_home(&home));
        assert!(auxiliary_sidebar_visible_for_home(&home));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn window_state_survives_a_malformed_line() {
        // B17: one bad line used to discard the whole file.
        let base = std::env::temp_dir().join(format!(
            "bigpdfview-window-state-bad-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("unix epoch available")
                .as_nanos()
        ));
        let home = base.join("home");
        let storage = session_storage_dir_for(&home);
        let _ = fs::create_dir_all(&storage);
        fs::write(
            storage.join("window_state.txt"),
            "maximized=1\nthis line has no equals sign\nfullscreen=1\n",
        )
        .expect("write malformed window state");

        assert_eq!(last_window_state_for_home(&home), Some(true));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn garbage_settings_values_fall_back_to_defaults() {
        // B39: "maybe" is not a boolean, "sideways" is not a layout,
        // "Ctrl+Banana" is not a shortcut.
        let base = std::env::temp_dir().join(format!(
            "bigpdfview-settings-garbage-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("unix epoch available")
                .as_nanos()
        ));
        let home = base.join("home");
        let storage = session_storage_dir_for(&home);
        let _ = fs::create_dir_all(&storage);
        fs::write(
            storage.join("app_settings.txt"),
            "default_layout=sideways\nthumbnail_size=huge\ntheme=neon\nzoom_step=0.12\nshortcut:open_file=Ctrl+Banana\nshortcut:toggle_fullscreen=F11\nshortcut:next_page=PageDown\n",
        )
        .expect("write garbage settings");

        let restored = load_app_settings_for_home(&home);
        assert_eq!(restored.default_layout, "single");
        assert_eq!(restored.thumbnail_size, "medium");
        assert!(!restored.shortcuts.contains_key("toggle_fullscreen"));
        assert_eq!(restored.theme, "system");
        assert_eq!(
            restored.shortcuts.get("open_file").map(String::as_str),
            Some("Ctrl+O"),
            "an invalid shortcut must keep its default"
        );
        assert_eq!(
            restored.shortcuts.get("next_page").map(String::as_str),
            Some("PageDown")
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn newest_valid_recent_document_rejects_directories_and_non_pdfs() {
        // B38: a directory named x.pdf used to be "restored".
        let base = std::env::temp_dir().join(format!(
            "bigpdfview-newest-valid-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("unix epoch available")
                .as_nanos()
        ));
        let _ = fs::create_dir_all(&base);
        let directory = base.join("folder.pdf");
        let _ = fs::create_dir_all(&directory);
        let text = base.join("notes.txt");
        fs::write(&text, b"text").expect("create text file");
        let real = base.join("real.pdf");
        fs::write(&real, b"pdf").expect("create pdf file");

        assert_eq!(
            newest_valid_recent_document(&[directory.clone(), text.clone(), real.clone()]),
            Some(real)
        );
        assert_eq!(newest_valid_recent_document(&[directory, text]), None);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn document_views_of_deleted_files_are_pruned() {
        // B37: views of deleted files used to accumulate forever.
        let base = std::env::temp_dir().join(format!(
            "bigpdfview-docstate-prune-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("unix epoch available")
                .as_nanos()
        ));
        let home = base.join("home");
        let docs = home.join("docs");
        let _ = fs::create_dir_all(&docs);
        let gone = docs.join("gone.pdf");
        let kept = docs.join("kept.pdf");
        let _ = fs::write(&gone, b"pdf");
        let _ = fs::write(&kept, b"pdf");

        remember_document_view_for_home(&home, &gone, 3, 1.0, 0, "single", "manual", 0, false);
        remember_document_view_for_home(&home, &kept, 5, 1.0, 0, "single", "manual", 124, false);
        fs::remove_file(&gone).expect("delete one document");
        // Saving another view rewrites the file and prunes the deleted one.
        remember_document_view_for_home(&home, &kept, 6, 1.0, 0, "single", "fit-page", 0, false);

        assert_eq!(load_document_view_for_home(&home, &gone), None);
        assert_eq!(
            load_document_view_for_home(&home, &kept).map(|view| view.page_index),
            Some(6)
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn favorites_survive_view_saves_and_old_single_migrates() {
        let base = std::env::temp_dir().join(format!(
            "bigpdfview-favorites-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("unix epoch available")
                .as_nanos()
        ));
        let home = base.join("home");
        let docs = home.join("docs");
        let _ = fs::create_dir_all(&docs);
        let doc = docs.join("book.pdf");
        let _ = fs::write(&doc, b"pdf");

        // Favoritar antes de qualquer vista salva, depois salvar
        // a vista navegando: os favoritos continuam.
        try_set_favorites_for_home(&home, &doc, &[42, 9, 9]).unwrap();
        assert_eq!(
            load_document_view_for_home(&home, &doc).map(|view| view.favorite_pages),
            Some(vec![9, 42])
        );
        remember_document_view_for_home(&home, &doc, 7, 1.0, 0, "single", "fit-page", 0, false);
        let view = load_document_view_for_home(&home, &doc).unwrap();
        assert_eq!(view.page_index, 7);
        assert_eq!(view.favorite_pages, vec![9, 42]);
        // Lista vazia limpa e sobrevive a salvar a vista.
        try_set_favorites_for_home(&home, &doc, &[]).unwrap();
        remember_document_view_for_home(&home, &doc, 3, 1.0, 0, "single", "fit-page", 0, false);
        assert_eq!(
            load_document_view_for_home(&home, &doc).map(|view| view.favorite_pages),
            Some(Vec::new())
        );

        // Formato antigo (página única ou -1) migra sem perder.
        assert_eq!(parse_favorite_pages("9"), vec![9]);
        assert_eq!(parse_favorite_pages("-1"), Vec::<i32>::new());
        assert_eq!(parse_favorite_pages(""), Vec::<i32>::new());
        assert_eq!(parse_favorite_pages("12,4,4,lixo,-3"), vec![4, 12]);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn recent_paths_collapse_spellings_of_the_same_file() {
        // B45: "./doc.pdf" and "doc.pdf" used to be two recents.
        let base = std::env::temp_dir().join(format!(
            "bigpdfview-recents-canon-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("unix epoch available")
                .as_nanos()
        ));
        let _ = fs::create_dir_all(&base);
        let doc = base.join("doc.pdf");
        fs::write(&doc, b"pdf").expect("create doc");
        let spelled = base.join(".").join("doc.pdf");

        let result = normalize_recent_paths(vec![doc.clone(), spelled]);
        assert_eq!(result, vec![doc]);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn clearing_recents_removes_only_the_recent_list() {
        let (base, home) = settings_test_home("clear-recents");
        let storage = session_storage_dir_for(&home);
        let document = base.join("document.pdf");
        fs::create_dir_all(&base).expect("create base dir");
        fs::write(&document, b"pdf").expect("create document");
        write_session_entries(
            &recent_documents_file_for_home(&home),
            std::slice::from_ref(&document),
        );
        let open_tabs = storage.join(crate::tab_session::OPEN_TABS_FILE);
        let document_state = storage.join("document_state.txt");
        let ocr_cache = storage.join("ocr-cache").join("document.ocr");
        fs::create_dir_all(ocr_cache.parent().expect("ocr cache parent"))
            .expect("create ocr cache dir");
        fs::write(&open_tabs, "active=0\n").expect("write open tabs");
        fs::write(&document_state, "document state\n").expect("write document state");
        fs::write(&ocr_cache, "ocr cache\n").expect("write ocr cache");

        clear_recent_documents_for_home(&home).expect("clear recents");
        // Limpar de novo, já sem lista, continua sendo sucesso.
        clear_recent_documents_for_home(&home).expect("clear empty recents");

        assert!(load_recent_documents_for_home(&home).is_empty());
        assert!(!recent_documents_file_for_home(&home).exists());
        assert_eq!(fs::read(&document).expect("read document"), b"pdf");
        assert_eq!(
            fs::read_to_string(&open_tabs).expect("read open tabs"),
            "active=0\n"
        );
        assert_eq!(
            fs::read_to_string(&document_state).expect("read document state"),
            "document state\n"
        );
        assert_eq!(
            fs::read_to_string(&ocr_cache).expect("read ocr cache"),
            "ocr cache\n"
        );
        let _ = fs::remove_dir_all(&base);
    }
}
