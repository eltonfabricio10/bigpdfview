use std::collections::HashMap;
use std::env;
use std::fs;
use std::io::Write;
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
        format!(
            "Não foi possível salvar o arquivo de sessão {}: {error}",
            path.display()
        )
    })
}

fn persist_session_file(path: &Path, contents: &[u8]) {
    if let Err(error) = try_persist_session_file(path, contents) {
        eprintln!("{error}");
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct AppSettings {
    pub default_layout: String,
    pub split_sync: bool,
    pub zoom_step: f64,
    /// "system" (follow the desktop), "light" or "dark" (B40). The old
    /// code forced dark with no way to change it.
    pub theme: String,
    pub shortcuts: HashMap<String, String>,
}

pub fn normalize_zoom_step(value: f64) -> f64 {
    if value.is_finite() {
        value.clamp(0.05, 1.0)
    } else {
        0.1
    }
}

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

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            default_layout: "single".to_string(),
            split_sync: true,
            zoom_step: 0.1,
            theme: "system".to_string(),
            shortcuts: default_shortcuts(),
        }
    }
}

pub fn default_shortcuts() -> HashMap<String, String> {
    HashMap::from([
        ("open_file".to_string(), "Ctrl+O".to_string()),
        ("focus_search".to_string(), "Ctrl+F".to_string()),
        ("print".to_string(), "Ctrl+P".to_string()),
        ("toggle_fullscreen".to_string(), "F11".to_string()),
        ("toggle_presentation".to_string(), "F5".to_string()),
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
    ])
}

pub fn settings_file_for_home(home: &Path) -> PathBuf {
    session_storage_dir_for(home).join("app_settings.txt")
}

pub fn try_save_app_settings_for_home(home: &Path, settings: &AppSettings) -> Result<(), String> {
    let mut lines = vec![
        format!("default_layout={}", settings.default_layout),
        format!("split_sync={}", settings.split_sync),
        format!("zoom_step={}", normalize_zoom_step(settings.zoom_step)),
        format!("theme={}", normalize_theme(&settings.theme)),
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
            // B39: a garbage value used to become `false` silently
            // ("maybe" is not "true"). Only true/false are accepted.
            "split_sync" => {
                if value.eq_ignore_ascii_case("true") {
                    settings.split_sync = true;
                } else if value.eq_ignore_ascii_case("false") {
                    settings.split_sync = false;
                }
            }
            "theme" => settings.theme = normalize_theme(value),
            "zoom_step" => {
                if let Ok(parsed) = value.parse::<f64>() {
                    settings.zoom_step = normalize_zoom_step(parsed);
                }
            }
            _ if key.starts_with("shortcut:") => {
                let action = key.trim_start_matches("shortcut:");
                // B39: a malformed shortcut in the file used to replace
                // the working default with garbage. Keep the default.
                if !action.is_empty() && crate::dialogs::normalized_shortcut(value).is_some() {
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
            *slot.borrow_mut() = Some(load_app_settings());
        }
        read(slot.borrow().as_ref().expect("settings just loaded"))
    })
}

/// Cópia das configurações atuais (para o diálogo de Preferências).
pub fn current_app_settings() -> AppSettings {
    with_current_app_settings(|settings| settings.clone())
}

/// Incremento de zoom atual, sem reler o disco (caminho quente da
/// roda do mouse e das teclas +/-).
pub fn current_zoom_step() -> f64 {
    with_current_app_settings(|settings| normalize_zoom_step(settings.zoom_step))
}

/// Salva as configurações: persiste no arquivo e, só se a escrita
/// der certo, troca a cópia em memória — memória e disco nunca
/// divergem em silêncio.
pub fn save_current_app_settings(settings: &AppSettings) -> Result<(), String> {
    // Sem HOME não há onde salvar: recusar em vez de gravar em
    // "./.local/share/gpdfview" (B55).
    let home = env::var("HOME").map_err(|_| {
        "Não foi possível determinar a pasta de início (HOME) para salvar as configurações."
            .to_string()
    })?;
    try_save_app_settings_for_home(Path::new(&home), settings)?;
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
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppBookmark {
    pub path: PathBuf,
    pub page_index: i32,
    pub label: String,
}

pub fn session_storage_dir_for(home: &Path) -> PathBuf {
    let storage = home.join(".local/share/gpdfview");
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
    let home = env::var("HOME").unwrap_or_else(|_| ".".to_string());
    remember_last_document_for_home(Path::new(&home), path);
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

pub fn remember_resume_last_document_for_home(home: &Path, should_resume: bool) {
    let value = if should_resume { "1" } else { "0" };
    persist_session_file(&resume_last_document_file_for_home(home), value.as_bytes());
}

pub fn remember_resume_last_document(should_resume: bool) {
    let home = env::var("HOME").unwrap_or_else(|_| ".".to_string());
    remember_resume_last_document_for_home(Path::new(&home), should_resume);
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

pub fn remember_window_state_for_home(home: &Path, is_maximized: bool, is_fullscreen: bool) {
    let file = window_state_file_for_home(home);
    let maximized = if is_maximized { "1" } else { "0" };
    let fullscreen = if is_fullscreen { "1" } else { "0" };
    persist_session_file(
        &file,
        format!("maximized={maximized}\nfullscreen={fullscreen}\n").as_bytes(),
    );
}

pub fn remember_window_state(is_maximized: bool, is_fullscreen: bool) {
    let home = env::var("HOME").unwrap_or_else(|_| ".".to_string());
    remember_window_state_for_home(Path::new(&home), is_maximized, is_fullscreen);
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

pub fn last_window_state_for_home(home: &Path) -> Option<(bool, bool)> {
    let file = window_state_file_for_home(home);
    let content = fs::read_to_string(file).ok()?;
    let mut is_maximized = None;
    let mut is_fullscreen = None;
    for line in content.lines() {
        // B17: one malformed line used to discard the whole file (`?`
        // inside the loop returned None). Skip bad lines instead.
        let mut parts = line.splitn(2, '=');
        let Some(key) = parts.next() else {
            continue;
        };
        let Some(value) = parts.next() else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();
        match key {
            "maximized" => is_maximized = Some(value == "1" || value.eq_ignore_ascii_case("true")),
            "fullscreen" => {
                is_fullscreen = Some(value == "1" || value.eq_ignore_ascii_case("true"))
            }
            _ => {}
        }
    }
    Some((
        is_maximized.unwrap_or(false),
        is_fullscreen.unwrap_or(false),
    ))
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

pub fn last_window_state_for_home_path() -> Option<(bool, bool)> {
    let home = env::var("HOME").unwrap_or_else(|_| ".".to_string());
    last_window_state_for_home(Path::new(&home))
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

pub fn remember_recent_document(path: &Path) {
    let file = session_storage_dir().join("recent.txt");
    let mut docs = read_session_entries(&file);
    docs.insert(0, path.to_path_buf());
    let normalized = normalize_recent_paths(docs);
    write_session_entries(&file, &normalized[..normalized.len().min(8)]);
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

pub fn load_recent_documents() -> Vec<PathBuf> {
    let file = session_storage_dir().join("recent.txt");
    let docs = read_session_entries(&file);
    normalize_recent_paths(docs)
}

pub fn toggle_favorite_document(path: &Path) -> bool {
    let file = session_storage_dir().join("favorites.txt");
    let mut favorites = read_session_entries(&file);
    if let Some(index) = favorites.iter().position(|entry| entry == path) {
        favorites.remove(index);
        write_session_entries(&file, &favorites);
        return false;
    }
    favorites.insert(0, path.to_path_buf());
    let deduped = normalize_recent_paths(favorites);
    write_session_entries(&file, &deduped[..deduped.len().min(12)]);
    true
}

pub fn load_favorite_documents() -> Vec<PathBuf> {
    let file = session_storage_dir().join("favorites.txt");
    normalize_recent_paths(read_session_entries(&file))
}

pub fn is_favorite_document(path: &Path) -> bool {
    load_favorite_documents()
        .iter()
        .any(|favorite| favorite == path)
}

fn bookmarks_file_for_home(home: &Path) -> PathBuf {
    session_storage_dir_for(home).join("app_bookmarks.txt")
}

fn normalize_bookmark_path(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

fn write_app_bookmarks(home: &Path, entries: &[AppBookmark]) {
    // B37: bookmarks of deleted files accumulated forever. Prune them
    // on every write; the file only grows with documents that exist.
    let file = bookmarks_file_for_home(home);
    let content = entries
        .iter()
        .filter(|entry| entry.path.is_file())
        .map(|entry| {
            format!(
                "{}\t{}\t{}",
                entry.path.to_string_lossy(),
                entry.page_index,
                entry.label
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    persist_session_file(&file, format!("{content}\n").as_bytes());
}

fn load_all_app_bookmarks_for_home(home: &Path) -> Vec<AppBookmark> {
    let file = bookmarks_file_for_home(home);
    let Ok(content) = fs::read_to_string(file) else {
        return Vec::new();
    };

    let mut entries = Vec::new();
    for line in content.lines() {
        let mut parts = line.splitn(3, '\t');
        let Some(path) = parts.next() else {
            continue;
        };
        let Some(page_index) = parts.next().and_then(|value| value.parse::<i32>().ok()) else {
            continue;
        };
        let label = parts.next().unwrap_or_default().to_string();
        entries.push(AppBookmark {
            path: PathBuf::from(path),
            page_index,
            label,
        });
    }
    entries
}

pub fn load_bookmarks_for_home(home: &Path, path: &Path) -> Vec<AppBookmark> {
    let document_path = normalize_bookmark_path(path);
    let mut bookmarks = load_all_app_bookmarks_for_home(home)
        .into_iter()
        .filter(|bookmark| normalize_bookmark_path(&bookmark.path) == document_path)
        .collect::<Vec<_>>();
    bookmarks.sort_by_key(|bookmark| bookmark.page_index);
    bookmarks
}

pub fn load_document_bookmarks(path: &Path) -> Vec<AppBookmark> {
    let home = env::var("HOME").unwrap_or_else(|_| ".".to_string());
    load_bookmarks_for_home(Path::new(&home), path)
}

pub fn toggle_bookmark_page(path: &Path, page_index: i32, label: Option<&str>) -> bool {
    let home = env::var("HOME").unwrap_or_else(|_| ".".to_string());
    toggle_bookmark_for_home(Path::new(&home), path, page_index, label)
}

pub fn toggle_bookmark_for_home(
    home: &Path,
    document_path: &Path,
    page_index: i32,
    label: Option<&str>,
) -> bool {
    let canonical_path = normalize_bookmark_path(document_path);
    let bookmarks = load_all_app_bookmarks_for_home(home);
    let existing = bookmarks.iter().any(|bookmark| {
        normalize_bookmark_path(&bookmark.path) == canonical_path
            && bookmark.page_index == page_index
    });

    if existing {
        let next = bookmarks
            .into_iter()
            .filter(|bookmark| {
                normalize_bookmark_path(&bookmark.path) != canonical_path
                    || bookmark.page_index != page_index
            })
            .collect::<Vec<_>>();
        write_app_bookmarks(home, &next);
        return false;
    }

    let bookmark_label = match label.map(str::trim).filter(|value| !value.is_empty()) {
        Some(value) => value.to_string(),
        None => format!("Página {}", page_index + 1),
    };

    let mut next = bookmarks;
    next.push(AppBookmark {
        path: canonical_path,
        page_index,
        label: bookmark_label,
    });
    write_app_bookmarks(home, &next);
    true
}

pub fn remove_bookmark_page(path: &Path, page_index: i32) -> bool {
    let home = env::var("HOME").unwrap_or_else(|_| ".".to_string());
    let canonical_path = normalize_bookmark_path(path);
    let mut bookmarks = load_all_app_bookmarks_for_home(Path::new(&home));
    let original_len = bookmarks.len();
    bookmarks.retain(|bookmark| {
        normalize_bookmark_path(&bookmark.path) != canonical_path
            || bookmark.page_index != page_index
    });
    write_app_bookmarks(Path::new(&home), &bookmarks);
    original_len != bookmarks.len()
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
        states.insert(
            path_key.to_string(),
            PersistedDocumentView {
                page_index,
                scale,
                rotation,
                layout_mode: layout_mode.to_string(),
                zoom_mode: zoom_mode.to_string(),
            },
        );
    }

    states
}

fn write_document_states(home: &Path, states: &HashMap<String, PersistedDocumentView>) {
    // B37: views of deleted files accumulated forever. Prune them on
    // every write; the file only grows with documents that exist.
    let file = document_state_file(home);
    let mut lines = Vec::new();
    for (path, state) in states {
        if !Path::new(path).is_file() {
            continue;
        }
        lines.push(format!(
            "{}\t{}\t{}\t{}\t{}\t{}",
            path, state.page_index, state.scale, state.rotation, state.layout_mode, state.zoom_mode
        ));
    }
    lines.sort_unstable();
    persist_session_file(&file, lines.join("\n").as_bytes());
}

pub fn remember_document_view_for_home(
    home: &Path,
    path: &Path,
    page_index: i32,
    scale: f64,
    rotation: i32,
    layout_mode: &str,
    zoom_mode: &str,
) {
    if layout_mode.trim().is_empty() {
        return;
    }
    let mut states = read_document_states(home);
    states.insert(
        document_state_key(path),
        PersistedDocumentView {
            page_index,
            scale,
            rotation,
            layout_mode: layout_mode.to_string(),
            zoom_mode: zoom_mode.to_string(),
        },
    );
    write_document_states(home, &states);
}

pub fn remember_document_view(
    path: &Path,
    page_index: i32,
    scale: f64,
    rotation: i32,
    layout_mode: &str,
    zoom_mode: &str,
) {
    let home = env::var("HOME").unwrap_or_else(|_| ".".to_string());
    remember_document_view_for_home(
        Path::new(&home),
        path,
        page_index,
        scale,
        rotation,
        layout_mode,
        zoom_mode,
    );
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
            "gpdfview-docstate-{}-{}",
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

        remember_document_view_for_home(&home, &doc, 7, 1.25, 90, "continuous", "fit-width");
        let restored = load_document_view_for_home(&home, &doc).expect("state should exist");

        assert_eq!(restored.page_index, 7);
        assert_eq!(restored.rotation, 90);
        assert_eq!(restored.layout_mode, "continuous");
        assert_eq!(restored.zoom_mode, "fit-width");
        assert!((restored.scale - 1.25).abs() < 0.0001);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn legacy_document_view_without_zoom_mode_reads_as_manual() {
        // Sessões gravadas antes do modo fit persistente têm cinco
        // colunas; a vista salva era uma escala manual e deve ser
        // respeitada, não virar fit de surpresa.
        let base = std::env::temp_dir().join(format!(
            "gpdfview-docstate-legacy-{}-{}",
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

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn app_bookmarks_persist_per_document_and_page() {
        let base = std::env::temp_dir().join(format!(
            "gpdfview-bookmarks-{}-{}",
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

        let added = toggle_bookmark_for_home(&home, &doc, 3, Some("Resumo"));
        assert!(added);
        let stored = load_bookmarks_for_home(&home, &doc);
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].page_index, 3);
        assert_eq!(stored[0].label, "Resumo");

        let removed = toggle_bookmark_for_home(&home, &doc, 3, None);
        assert!(!removed);
        assert!(load_bookmarks_for_home(&home, &doc).is_empty());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn app_settings_roundtrip_and_shortcut_overrides() {
        let base = std::env::temp_dir().join(format!(
            "gpdfview-settings-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("unix epoch available")
                .as_nanos()
        ));
        let home = base.join("home");
        let settings = AppSettings {
            default_layout: "continuous".to_string(),
            split_sync: true,
            zoom_step: 0.12,
            theme: "dark".to_string(),
            shortcuts: HashMap::from([("open_file".to_string(), "Ctrl+O".to_string())]),
        };

        try_save_app_settings_for_home(&home, &settings).expect("save application settings");
        let restored = load_app_settings_for_home(&home);
        assert_eq!(restored.default_layout, "continuous");
        assert!(restored.split_sync);
        assert_eq!(restored.theme, "dark");
        assert_eq!(
            restored.shortcuts.get("open_file").map(String::as_str),
            Some("Ctrl+O")
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn last_document_roundtrip_rejects_missing_files() {
        let base = std::env::temp_dir().join(format!(
            "gpdfview-last-document-{}-{}",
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
            "gpdfview-resume-flag-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("unix epoch available")
                .as_nanos()
        ));
        let home = base.join("home");

        assert!(should_resume_last_document_for_home(&home));

        remember_resume_last_document_for_home(&home, false);
        assert!(!should_resume_last_document_for_home(&home));

        remember_resume_last_document_for_home(&home, true);
        assert!(should_resume_last_document_for_home(&home));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn window_state_roundtrip() {
        let base = std::env::temp_dir().join(format!(
            "gpdfview-window-state-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("unix epoch available")
                .as_nanos()
        ));
        let home = base.join("home");

        remember_window_state_for_home(&home, true, false);
        assert_eq!(last_window_state_for_home(&home), Some((true, false)));

        remember_window_state_for_home(&home, false, true);
        assert_eq!(last_window_state_for_home(&home), Some((false, true)));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn window_state_survives_a_malformed_line() {
        // B17: one bad line used to discard the whole file.
        let base = std::env::temp_dir().join(format!(
            "gpdfview-window-state-bad-{}-{}",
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

        assert_eq!(last_window_state_for_home(&home), Some((true, true)));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn garbage_settings_values_fall_back_to_defaults() {
        // B39: "maybe" is not a boolean, "sideways" is not a layout,
        // "Ctrl+Banana" is not a shortcut.
        let base = std::env::temp_dir().join(format!(
            "gpdfview-settings-garbage-{}-{}",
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
            "default_layout=sideways\nsplit_sync=maybe\ntheme=neon\nzoom_step=0.12\nshortcut:open_file=Ctrl+Banana\nshortcut:next_page=PageDown\n",
        )
        .expect("write garbage settings");

        let restored = load_app_settings_for_home(&home);
        assert_eq!(restored.default_layout, "single");
        assert!(restored.split_sync, "garbage must keep the default (true)");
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
            "gpdfview-newest-valid-{}-{}",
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
            "gpdfview-docstate-prune-{}-{}",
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

        remember_document_view_for_home(&home, &gone, 3, 1.0, 0, "single", "manual");
        remember_document_view_for_home(&home, &kept, 5, 1.0, 0, "single", "manual");
        fs::remove_file(&gone).expect("delete one document");
        // Saving another view rewrites the file and prunes the deleted one.
        remember_document_view_for_home(&home, &kept, 6, 1.0, 0, "single", "fit-page");

        assert_eq!(load_document_view_for_home(&home, &gone), None);
        assert_eq!(
            load_document_view_for_home(&home, &kept).map(|view| view.page_index),
            Some(6)
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn recent_paths_collapse_spellings_of_the_same_file() {
        // B45: "./doc.pdf" and "doc.pdf" used to be two recents.
        let base = std::env::temp_dir().join(format!(
            "gpdfview-recents-canon-{}-{}",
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
}
