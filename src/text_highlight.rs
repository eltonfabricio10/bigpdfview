//! Marcador de texto só na tela: selecionar um trecho e marcar
//! pinta o trecho sobre a página, como marca-texto, sem tocar
//! no PDF. As marcas ficam guardadas por documento na pasta do
//! programa (`~/.local/share/bigpdfview/highlights/`, um
//! arquivo por documento), presas à identidade do arquivo
//! (caminho + tamanho + data de modificação, como o cache de
//! OCR): arquivo que mudou não mostra marca velha em lugar
//! errado. Cópia sai original, sem marca; impressão também,
//! salvo "Imprimir marcas" ligado no diálogo (desligado por
//! padrão, só naquele trabalho, PDF intocado).
//!
//! Segurança igual à do cache de OCR: documento com senha ou
//! cópia proibida não grava marca em disco (cópia proibida nem
//! marca — respeitar sempre a permissão do PDF). Pasta 0700,
//! arquivo 0600, gravação atômica.

use crate::app::ViewerController;
use crate::i18n::{tr, trf};
use crate::page_ops::PageRect;
use gtk4::prelude::*;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

const HEADER: &str = "bigpdfview-highlights 1";
const MAX_MARKS: usize = 20_000;
const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(1);

/// Cor do marca-texto: círculos padrão da barra sobreposta do
/// pincel mais a cor personalizada do seletor do GTK, guardada
/// como `custom-rrggbb` nas configurações e nas marcas.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HighlightColor {
    Yellow,
    Green,
    Pink,
    Blue,
    Orange,
    Purple,
    Custom(u8, u8, u8),
}

impl HighlightColor {
    /// Círculos padrão da barra do pincel, na ordem mostrada.
    pub(crate) fn presets() -> [Self; 6] {
        [
            HighlightColor::Yellow,
            HighlightColor::Green,
            HighlightColor::Pink,
            HighlightColor::Blue,
            HighlightColor::Orange,
            HighlightColor::Purple,
        ]
    }

    pub(crate) fn id(self) -> String {
        match self {
            HighlightColor::Yellow => "yellow".to_string(),
            HighlightColor::Green => "green".to_string(),
            HighlightColor::Pink => "pink".to_string(),
            HighlightColor::Blue => "blue".to_string(),
            HighlightColor::Orange => "orange".to_string(),
            HighlightColor::Purple => "purple".to_string(),
            HighlightColor::Custom(r, g, b) => format!("custom-{r:02x}{g:02x}{b:02x}"),
        }
    }

    pub(crate) fn from_id(id: &str) -> Option<Self> {
        match id {
            "yellow" => Some(HighlightColor::Yellow),
            "green" => Some(HighlightColor::Green),
            "pink" => Some(HighlightColor::Pink),
            "blue" => Some(HighlightColor::Blue),
            "orange" => Some(HighlightColor::Orange),
            "purple" => Some(HighlightColor::Purple),
            _ => {
                let hex = id.strip_prefix("custom-")?;
                if hex.len() != 6 {
                    return None;
                }
                let channel =
                    |range: std::ops::Range<usize>| u8::from_str_radix(hex.get(range)?, 16).ok();
                Some(HighlightColor::Custom(
                    channel(0..2)?,
                    channel(2..4)?,
                    channel(4..6)?,
                ))
            }
        }
    }

    /// RGBA translúcido para pintar sobre a página.
    pub(crate) fn rgba(self) -> (f32, f32, f32, f32) {
        match self {
            HighlightColor::Yellow => (1.0, 0.85, 0.10, 0.45),
            HighlightColor::Green => (0.35, 0.90, 0.35, 0.40),
            HighlightColor::Pink => (1.0, 0.45, 0.75, 0.40),
            HighlightColor::Blue => (0.35, 0.65, 1.0, 0.40),
            HighlightColor::Orange => (1.0, 0.55, 0.15, 0.40),
            HighlightColor::Purple => (0.65, 0.40, 1.0, 0.40),
            HighlightColor::Custom(r, g, b) => {
                (r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, 0.40)
            }
        }
    }
}

/// Cor atual guardada nas configurações, normalizada.
pub(crate) fn normalize_color_id(id: &str) -> String {
    HighlightColor::from_id(id.trim())
        .unwrap_or(HighlightColor::Yellow)
        .id()
}

/// Guarda a cor escolhida como a atual do pincel.
pub(crate) fn set_current_color(color: HighlightColor) {
    let mut settings = crate::session::current_app_settings();
    settings.highlight_color = color.id();
    let _ = crate::session::save_current_app_settings(&settings);
}

/// Cor atual do pincel, das configurações.
pub(crate) fn current_color() -> HighlightColor {
    crate::session::with_current_app_settings(|settings| {
        HighlightColor::from_id(&settings.highlight_color).unwrap_or(HighlightColor::Yellow)
    })
}

/// Nome traduzido da cor, para tooltip e seletor.
pub(crate) fn color_name(color: HighlightColor) -> String {
    match color {
        HighlightColor::Yellow => tr("yellow"),
        HighlightColor::Green => tr("green"),
        HighlightColor::Pink => tr("pink"),
        HighlightColor::Blue => tr("blue"),
        HighlightColor::Orange => tr("orange"),
        HighlightColor::Purple => tr("purple"),
        HighlightColor::Custom(..) => tr("custom"),
    }
}

/// Uma marca: retângulo de uma linha do trecho, em pontos da
/// página sem rotação (a mesma geometria da seleção — zoom,
/// rotação, espelho e modo de exibição acompanham na pintura).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TextHighlight {
    pub(crate) page_index: i32,
    pub(crate) rect: PageRect,
    pub(crate) color: HighlightColor,
}

fn highlights_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(|home| Path::new(&home).join(".local/share/bigpdfview/highlights"))
}

fn highlights_file(dir: &Path, document_path: &Path) -> PathBuf {
    dir.join(format!(
        "{}.marks",
        crate::ocr_cache::path_digest(document_path)
    ))
}

fn serialize(document_path: &Path, fingerprint: (u128, u64), marks: &[TextHighlight]) -> String {
    let mut out = String::new();
    out.push_str(HEADER);
    out.push('\n');
    out.push_str(&format!("path={}\n", document_path.display()));
    out.push_str(&format!("mtime_ns={}\n", fingerprint.0));
    out.push_str(&format!("size={}\n", fingerprint.1));
    for mark in marks {
        let (x, y, width, height) = mark.rect;
        out.push_str(&format!(
            "mark={} {:.2} {:.2} {:.2} {:.2} {}\n",
            mark.page_index,
            x,
            y,
            width,
            height,
            mark.color.id()
        ));
    }
    out
}

fn parse(
    contents: &str,
    document_path: &Path,
    fingerprint: (u128, u64),
) -> Option<Vec<TextHighlight>> {
    let mut lines = contents.lines();
    if lines.next()? != HEADER {
        return None;
    }
    let (mut path_ok, mut mtime_ok, mut size_ok) = (false, false, false);
    let mut marks = Vec::new();
    for line in lines {
        if let Some(value) = line.strip_prefix("path=") {
            path_ok = value == document_path.display().to_string();
        } else if let Some(value) = line.strip_prefix("mtime_ns=") {
            mtime_ok = value.parse::<u128>().ok()? == fingerprint.0;
        } else if let Some(value) = line.strip_prefix("size=") {
            size_ok = value.parse::<u64>().ok()? == fingerprint.1;
        } else if let Some(value) = line.strip_prefix("mark=") {
            let parts: Vec<&str> = value.split_whitespace().collect();
            if parts.len() != 6 {
                return None;
            }
            let page_index = parts[0].parse::<i32>().ok()?;
            let rect = (
                parts[1].parse::<f64>().ok()?,
                parts[2].parse::<f64>().ok()?,
                parts[3].parse::<f64>().ok()?,
                parts[4].parse::<f64>().ok()?,
            );
            let color = HighlightColor::from_id(parts[5])?;
            if page_index < 0 || rect.2 <= 0.0 || rect.3 <= 0.0 || marks.len() >= MAX_MARKS {
                return None;
            }
            marks.push(TextHighlight {
                page_index,
                rect,
                color,
            });
        } else if !line.is_empty() {
            return None;
        }
    }
    (path_ok && mtime_ok && size_ok).then_some(marks)
}

/// Marcas guardadas deste documento, se a identidade confere.
pub(crate) fn load(dir: &Path, document_path: &Path) -> Option<Vec<TextHighlight>> {
    let fingerprint = crate::cache::file_fingerprint(document_path)?;
    let file = highlights_file(dir, document_path);
    if file.metadata().ok()?.len() > MAX_FILE_BYTES {
        return None;
    }
    let contents = std::fs::read_to_string(file).ok()?;
    parse(&contents, document_path, fingerprint)
}

/// Grava as marcas (ou apaga o arquivo, se não restar nenhuma).
/// `false` é só "não gravou" — a marca continua na tela.
pub(crate) fn save(dir: &Path, document_path: &Path, marks: &[TextHighlight]) -> bool {
    let file = highlights_file(dir, document_path);
    if marks.is_empty() {
        let _ = std::fs::remove_file(&file);
        return true;
    }
    let Some(fingerprint) = crate::cache::file_fingerprint(document_path) else {
        return false;
    };
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    let contents = serialize(document_path, fingerprint, marks);
    let temporary = dir.join(format!(
        ".marks.{}.{}.tmp",
        std::process::id(),
        NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed)
    ));
    let written = (|| -> std::io::Result<()> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut handle = options.open(&temporary)?;
        handle.write_all(contents.as_bytes())?;
        handle.sync_all()?;
        drop(handle);
        std::fs::rename(&temporary, &file)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
        return false;
    }
    true
}

/// Sobreposição que conta como "o mesmo trecho": a interseção
/// cobre mais da metade do menor retângulo.
fn overlaps(a: PageRect, b: PageRect) -> bool {
    let x = (a.0 + a.2).min(b.0 + b.2) - a.0.max(b.0);
    let y = (a.1 + a.3).min(b.1 + b.3) - a.1.max(b.1);
    if x <= 0.0 || y <= 0.0 {
        return false;
    }
    x * y > 0.5 * (a.2 * a.3).min(b.2 * b.3)
}

/// Alterna as marcas do trecho selecionado: se o trecho já
/// está marcado, desmarca (tira as marcas sobrepostas); senão,
/// marca na cor pedida. Devolve `true` quando marcou.
pub(crate) fn toggle_marks(
    marks: &mut Vec<TextHighlight>,
    rects: &[(i32, PageRect)],
    color: HighlightColor,
) -> bool {
    let marked = marks.iter().any(|mark| {
        rects
            .iter()
            .any(|(page, rect)| *page == mark.page_index && overlaps(*rect, mark.rect))
    });
    if marked {
        marks.retain(|mark| {
            !rects
                .iter()
                .any(|(page, rect)| *page == mark.page_index && overlaps(*rect, mark.rect))
        });
        false
    } else {
        for (page_index, rect) in rects {
            if marks.len() < MAX_MARKS && rect.2 > 0.0 && rect.3 > 0.0 {
                marks.push(TextHighlight {
                    page_index: *page_index,
                    rect: *rect,
                    color,
                });
            }
        }
        true
    }
}

/// Pincelada em andamento no modo pincel: pintar (botão
/// esquerdo) ou apagar (botão direito / Alt), se já mexeu em
/// alguma marca e onde foi a última busca de texto, para não
/// pedir o serviço a cada pixel do arrasto.
#[derive(Clone, Copy, Debug)]
pub(crate) struct BrushStroke {
    pub(crate) erase: bool,
    pub(crate) changed: bool,
    pub(crate) last_fetch: Option<(i32, (f64, f64))>,
}

/// O que a última ação fez, para o status do Ctrl+Z nomear
/// o que desfez.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UndoKind {
    Marked,
    Erased,
    ClearedAll,
}

/// Foto das marcas antes da última ação, por documento na
/// sessão da aba. Ctrl+Z restaura só ela — sem pilha profunda
/// nem refazer, como pediu o usuário ("só a última").
#[derive(Clone, Debug)]
pub(crate) struct HighlightUndo {
    pub(crate) path: PathBuf,
    pub(crate) marks_before: Vec<TextHighlight>,
    pub(crate) kind: UndoKind,
}

/// Guarda a foto para o Ctrl+Z (chamar antes de mexer).
fn remember_undo(daily: &mut crate::daily_state::DailyState, path: &Path, kind: UndoKind) {
    daily.highlight_undo = Some(HighlightUndo {
        path: path.to_path_buf(),
        marks_before: daily.highlights.clone(),
        kind,
    });
}

/// Ctrl+Z: desfaz só a última ação de marca deste documento
/// (pincelada, clique, borracha ou limpar todas) e some com a
/// foto — desfazer de novo não volta mais nada.
pub(crate) fn undo_last(controller: &ViewerController) {
    let Some(path) = controller.runtime.state.borrow().path.clone() else {
        controller.show_status(&tr("Nothing to undo."));
        return;
    };
    ensure_loaded(controller);
    let undo = {
        let mut daily = controller.runtime.daily.borrow_mut();
        match daily.highlight_undo.take() {
            Some(undo) if undo.path == path => Some(undo),
            _ => None,
        }
    };
    let Some(undo) = undo else {
        controller.show_status(&tr("Nothing to undo."));
        return;
    };
    {
        let mut daily = controller.runtime.daily.borrow_mut();
        daily.highlights = undo.marks_before;
        daily.highlights_path = Some(path.clone());
    }
    persist(controller, &path);
    controller.widgets.area.queue_draw();
    controller.show_status(&match undo.kind {
        UndoKind::Marked => tr("Marking undone."),
        UndoKind::Erased => tr("Erasure undone."),
        UndoKind::ClearedAll => tr("Marks restored."),
    });
}

/// Pinta os retângulos na cor pedida, sem duplicar: trecho já
/// marcado na mesma cor fica como está; marca de outra cor no
/// mesmo trecho é substituída. Devolve se algo mudou.
pub(crate) fn add_marks(
    marks: &mut Vec<TextHighlight>,
    rects: &[(i32, PageRect)],
    color: HighlightColor,
) -> bool {
    let mut changed = false;
    for (page_index, rect) in rects {
        if rect.2 <= 0.0 || rect.3 <= 0.0 {
            continue;
        }
        // Já marcado na mesma cor cobrindo este retângulo:
        // passar de novo não duplica. Retângulo maior que o
        // existente (pincelada que continua crescendo) substitui
        // o menor, senão a marca parava onde a primeira busca
        // chegou.
        let covered = marks.iter().any(|mark| {
            mark.page_index == *page_index
                && mark.color == color
                && mark.rect.0 <= rect.0 + 1.0
                && mark.rect.1 <= rect.1 + 1.0
                && mark.rect.0 + mark.rect.2 >= rect.0 + rect.2 - 1.0
                && mark.rect.1 + mark.rect.3 >= rect.1 + rect.3 - 1.0
        });
        if covered {
            continue;
        }
        let before = marks.len();
        marks.retain(|mark| !(mark.page_index == *page_index && overlaps(*rect, mark.rect)));
        if marks.len() < MAX_MARKS {
            marks.push(TextHighlight {
                page_index: *page_index,
                rect: *rect,
                color,
            });
        }
        changed |= marks.len() != before || marks.last().is_some_and(|mark| mark.rect == *rect);
    }
    changed
}

/// Apaga as marcas sobrepostas aos retângulos (borracha do
/// pincel). Devolve se algo saiu.
pub(crate) fn erase_marks(marks: &mut Vec<TextHighlight>, rects: &[(i32, PageRect)]) -> bool {
    let before = marks.len();
    marks.retain(|mark| {
        !rects
            .iter()
            .any(|(page, rect)| *page == mark.page_index && overlaps(*rect, mark.rect))
    });
    marks.len() != before
}

/// Carrega as marcas do documento aberto para a aba, quando a
/// permissão já foi conferida (cópia permitida, sem senha —
/// mesma porta do cache de OCR). Chamado ao apresentar página;
/// documento já carregado não relê o disco.
pub(crate) fn ensure_loaded(controller: &ViewerController) {
    let Some(path) = controller.runtime.state.borrow().path.clone() else {
        return;
    };
    {
        let daily = controller.runtime.daily.borrow();
        if daily.highlights_path.as_deref() == Some(path.as_path()) {
            return;
        }
        if daily.ocr_cache_allowed(&path) != Some(true) {
            return;
        }
    }
    let marks = highlights_dir()
        .and_then(|dir| load(&dir, &path))
        .unwrap_or_default();
    let mut daily = controller.runtime.daily.borrow_mut();
    daily.highlights = marks;
    daily.highlights_path = Some(path);
    drop(daily);
    controller.widgets.area.queue_draw();
}

fn persist(controller: &ViewerController, path: &Path) {
    let allowed = controller.runtime.daily.borrow().ocr_cache_allowed(path) == Some(true);
    if !allowed {
        return;
    }
    if let Some(dir) = highlights_dir() {
        let marks = controller.runtime.daily.borrow().highlights.clone();
        if !save(&dir, path, &marks) {
            controller.show_toast(&tr(
                "The mark is on screen, but could not be saved for this document.",
            ));
        }
    }
}

/// Aplica a alternância com os retângulos já conhecidos do
/// trecho (texto próprio ou palavras do OCR) e grava.
pub(crate) fn apply_toggle(
    controller: &ViewerController,
    path: &Path,
    rects: &[(i32, PageRect)],
    color: HighlightColor,
) {
    ensure_loaded(controller);
    let marked = {
        let mut daily = controller.runtime.daily.borrow_mut();
        if daily.highlights_path.as_deref() != Some(path) {
            daily.highlights.clear();
            daily.highlights_path = Some(path.to_path_buf());
        }
        // Foto antes de alternar; o tipo se sabe pelo resultado.
        let before = daily.highlights.clone();
        let marked = toggle_marks(&mut daily.highlights, rects, color);
        daily.highlight_undo = Some(HighlightUndo {
            path: path.to_path_buf(),
            marks_before: before,
            kind: if marked {
                UndoKind::Marked
            } else {
                UndoKind::Erased
            },
        });
        marked
    };
    persist(controller, path);
    controller.widgets.area.queue_draw();
    controller.show_status(&if marked {
        tr("Text marked. The mark stays in the program, never in the PDF.")
    } else {
        tr("Mark removed.")
    });
}

/// Aplica um pedaço da pincelada (retângulos que o serviço
/// devolveu para o trecho arrastado até aqui): pinta ou apaga
/// na hora, sem duplicar. Só grava e avisa no fim da
/// pincelada (`final_stroke`), para o disco não acompanhar
/// cada movimento do mouse.
pub(crate) fn apply_brush(
    controller: &ViewerController,
    path: &Path,
    rects: &[(i32, PageRect)],
    color: HighlightColor,
    erase: bool,
    final_stroke: bool,
) {
    ensure_loaded(controller);
    let changed_now = {
        let mut daily = controller.runtime.daily.borrow_mut();
        if daily.highlights_path.as_deref() != Some(path) {
            daily.highlights.clear();
            daily.highlights_path = Some(path.to_path_buf());
        }
        // Foto antes da primeira mudança da pincelada: o
        // Ctrl+Z desfaz a pincelada inteira, não cada pedaço.
        let stroke_already_changed = daily
            .brush_stroke
            .as_ref()
            .is_some_and(|stroke| stroke.changed);
        let before = daily.highlights.clone();
        let changed = if erase {
            erase_marks(&mut daily.highlights, rects)
        } else {
            add_marks(&mut daily.highlights, rects, color)
        };
        if changed && !stroke_already_changed {
            daily.highlight_undo = Some(HighlightUndo {
                path: path.to_path_buf(),
                marks_before: before,
                kind: if erase {
                    UndoKind::Erased
                } else {
                    UndoKind::Marked
                },
            });
        }
        if let Some(stroke) = &mut daily.brush_stroke {
            stroke.changed |= changed;
        }
        changed
    };
    if changed_now {
        controller.widgets.area.queue_draw();
    }
    if final_stroke {
        finish_brush_stroke(controller, path, erase);
    } else if changed_now && controller.runtime.daily.borrow().brush_stroke.is_none() {
        // Resposta atrasada, depois do fim da pincelada: grava
        // para a marca não ficar só na tela.
        persist(controller, path);
    }
}

/// Fim da pincelada: grava, limpa a seleção interna do arrasto
/// e diz o que aconteceu. Sem texto sob o pincel, avisa claro
/// em vez de fingir que marcou.
pub(crate) fn finish_brush_stroke(controller: &ViewerController, path: &Path, erase: bool) {
    let changed = {
        let mut daily = controller.runtime.daily.borrow_mut();
        let changed = daily
            .brush_stroke
            .take()
            .is_some_and(|stroke| stroke.changed);
        daily.selection = None;
        daily.selection_path = None;
        changed
    };
    if changed {
        persist(controller, path);
        controller.show_status(&if erase {
            tr("Mark removed.")
        } else {
            tr("Text marked. The mark stays in the program, never in the PDF.")
        });
    } else if erase {
        controller.show_status(&tr("No mark under the eraser."));
    } else {
        controller.show_status(&tr(
            "No text under the brush. Drag over the words you want to mark.",
        ));
    }
    controller.widgets.area.queue_draw();
}

/// Cursor de pincel (caneta marca-texto diagonal, ponta na cor
/// atual) desenhado limpo em 32×32, com contorno escuro e halo
/// claro para enxergar sobre qualquer página. A ponta é o
/// ponto quente: é onde a marca nasce.
fn brush_cursor(color: HighlightColor) -> Option<gtk4::gdk::Cursor> {
    use gtk4::cairo::{Context, Format, ImageSurface, LineCap, LineJoin};
    let surface = ImageSurface::create(Format::ARgb32, 32, 32).ok()?;
    let context = Context::new(&surface).ok()?;
    context.set_line_cap(LineCap::Round);
    context.set_line_join(LineJoin::Round);
    // Corpo da caneta: da ponta (5,27) até o topo (24,8).
    let body = |context: &Context, width: f64| {
        context.set_line_width(width);
        context.move_to(9.0, 23.0);
        context.line_to(23.0, 9.0);
        let _ = context.stroke();
    };
    // Halo claro, contorno escuro, miolo claro.
    context.set_source_rgba(1.0, 1.0, 1.0, 0.9);
    body(&context, 11.0);
    context.set_source_rgba(0.12, 0.12, 0.14, 1.0);
    body(&context, 9.0);
    context.set_source_rgba(0.96, 0.96, 0.97, 1.0);
    body(&context, 6.5);
    // Faixa da cor atual perto da ponta e a ponta pintada.
    let (r, g, b, _) = color.rgba();
    context.set_source_rgba(r as f64, g as f64, b as f64, 1.0);
    context.set_line_width(6.5);
    context.move_to(9.0, 23.0);
    context.line_to(13.5, 18.5);
    let _ = context.stroke();
    context.set_source_rgba(0.12, 0.12, 0.14, 1.0);
    context.move_to(5.0, 27.0);
    context.line_to(7.2, 20.8);
    context.line_to(11.2, 24.8);
    context.close_path();
    let _ = context.fill();
    context.set_source_rgba(r as f64, g as f64, b as f64, 1.0);
    context.move_to(5.6, 26.4);
    context.line_to(7.4, 22.2);
    context.line_to(10.2, 25.0);
    context.close_path();
    let _ = context.fill();
    drop(context);
    let stride = surface.stride();
    let pixels = surface.take_data().ok()?.to_vec();
    let bytes = gtk4::glib::Bytes::from_owned(pixels);
    let texture = gtk4::gdk::MemoryTexture::new(
        32,
        32,
        gtk4::gdk::MemoryFormat::B8g8r8a8Premultiplied,
        &bytes,
        stride as usize,
    );
    Some(gtk4::gdk::Cursor::from_texture(&texture, 5, 27, None))
}

/// Põe o cursor de pincel na área da página (cor atual).
pub(crate) fn set_brush_cursor(controller: &ViewerController) {
    if let Some(cursor) = brush_cursor(current_color()) {
        controller.widgets.area.set_cursor(Some(&cursor));
    } else {
        controller
            .widgets
            .area
            .set_cursor_from_name(Some("crosshair"));
    }
}

/// Sai do modo pincel (clicar de novo, Esc, trocar de
/// ferramenta). Devolve `true` se estava ligado.
pub(crate) fn deactivate_brush(controller: &ViewerController) -> bool {
    let was_active = {
        let mut daily = controller.runtime.daily.borrow_mut();
        let was_active = daily.brush_active;
        daily.brush_active = false;
        daily.brush_stroke = None;
        was_active
    };
    if was_active {
        controller.widgets.area.set_cursor_from_name(None);
        controller.sync_highlight_button();
        controller.show_status(&tr("Brush off."));
    }
    was_active
}

/// Liga o modo pincel na cor escolhida na barra sobreposta
/// (ou troca a cor, se já estava ligado). Ligar confere a
/// permissão de cópia antes (respeitar sempre): documento que
/// proíbe cópia não entra no modo. Sem documento, aviso claro.
pub(crate) fn activate_brush(controller: &Rc<ViewerController>, color: HighlightColor) {
    set_current_color(color);
    if controller.runtime.daily.borrow().brush_active {
        set_brush_cursor(controller);
        controller.sync_highlight_button();
        controller.show_status(&trf(
            "Brush on ({color}): drag over the text to mark it. Right-drag erases; Esc leaves the brush.",
            &[("color", color_name(color))],
        ));
        return;
    }
    let (path, page_index) = {
        let state = controller.runtime.state.borrow();
        (state.path.clone(), state.page_index)
    };
    let Some(path) = path else {
        controller.sync_highlight_button();
        controller.show_toast(&tr("Open a PDF before marking text."));
        return;
    };
    crate::page_interaction::with_copy_permission(controller, path, page_index, |controller| {
        {
            let mut daily = controller.runtime.daily.borrow_mut();
            daily.brush_active = true;
            daily.brush_stroke = None;
            daily.selection = None;
            daily.selection_path = None;
            daily.hover_link = None;
        }
        ensure_loaded(controller);
        set_brush_cursor(controller);
        controller.sync_highlight_button();
        controller.widgets.area.queue_draw();
        controller.show_status(&trf(
            "Brush on ({color}): drag over the text to mark it. Right-drag erases; Esc leaves the brush.",
            &[("color", color_name(current_color()))],
        ));
    });
}

/// Círculo de cor da barra sobreposta: disco cheio na cor,
/// anel quando é a cor atual. O de personalizar é arco-íris
/// com sinal de mais.
fn color_circle(color: Option<HighlightColor>, current: HighlightColor) -> gtk4::DrawingArea {
    let area = gtk4::DrawingArea::new();
    area.set_content_width(30);
    area.set_content_height(30);
    area.set_draw_func(move |_, context, width, height| {
        let (cx, cy) = (width as f64 / 2.0, height as f64 / 2.0);
        match color {
            Some(color) => {
                let (r, g, b, _) = color.rgba();
                context.set_source_rgba(r as f64, g as f64, b as f64, 1.0);
                context.arc(cx, cy, 11.0, 0.0, std::f64::consts::TAU);
                let _ = context.fill();
                if color == current {
                    context.set_source_rgba(0.45, 0.45, 0.48, 1.0);
                    context.set_line_width(2.0);
                    context.arc(cx, cy, 13.5, 0.0, std::f64::consts::TAU);
                    let _ = context.stroke();
                }
            }
            None => {
                let slices = [
                    (1.0, 0.35, 0.35),
                    (1.0, 0.65, 0.20),
                    (1.0, 0.90, 0.20),
                    (0.40, 0.85, 0.40),
                    (0.35, 0.65, 1.0),
                    (0.65, 0.40, 1.0),
                ];
                for (index, (r, g, b)) in slices.iter().enumerate() {
                    let start = index as f64 * std::f64::consts::TAU / 6.0;
                    context.set_source_rgba(*r, *g, *b, 1.0);
                    context.move_to(cx, cy);
                    context.arc(cx, cy, 11.0, start, start + std::f64::consts::TAU / 6.0);
                    context.close_path();
                    let _ = context.fill();
                }
                context.set_source_rgba(1.0, 1.0, 1.0, 1.0);
                context.set_line_width(2.4);
                context.move_to(cx - 4.0, cy);
                context.line_to(cx + 4.0, cy);
                context.move_to(cx, cy - 4.0);
                context.line_to(cx, cy + 4.0);
                let _ = context.stroke();
            }
        }
    });
    area
}

/// Barra sobreposta do pincel: clicar no pincel abre os
/// círculos de cor padrão e o de personalizar (seletor do
/// GTK); escolher uma cor liga o modo pincel nela. Com o
/// pincel ligado, a barra traz também o botão de desligar —
/// clicar no pincel sempre abre a barra, nunca desliga sem
/// mostrar as cores.
pub(crate) fn show_brush_bar(controller: &Rc<ViewerController>, anchor: &gtk4::Button) {
    let current = current_color();
    let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 2);
    row.set_margin_start(6);
    row.set_margin_end(6);
    row.set_margin_top(6);
    row.set_margin_bottom(6);
    let popover = gtk4::Popover::new();
    popover.set_child(Some(&row));
    popover.set_parent(anchor);
    for color in HighlightColor::presets() {
        let button = gtk4::Button::new();
        button.set_child(Some(&color_circle(Some(color), current)));
        button.set_has_frame(false);
        button.set_tooltip_text(Some(&color_name(color)));
        let weak = Rc::downgrade(controller);
        let popover_weak = popover.downgrade();
        button.connect_clicked(move |_| {
            if let Some(popover) = popover_weak.upgrade() {
                popover.popdown();
            }
            if let Some(controller) = weak.upgrade() {
                activate_brush(&controller, color);
            }
        });
        row.append(&button);
    }
    // Personalizar: seletor de cor do GTK; a cor escolhida
    // fica guardada como atual e liga o pincel nela.
    let custom = gtk4::Button::new();
    custom.set_child(Some(&color_circle(None, current)));
    custom.set_has_frame(false);
    custom.set_tooltip_text(Some(&tr("Custom color")));
    let weak = Rc::downgrade(controller);
    let popover_weak = popover.downgrade();
    custom.connect_clicked(move |button| {
        if let Some(popover) = popover_weak.upgrade() {
            popover.popdown();
        }
        let Some(controller) = weak.upgrade() else {
            return;
        };
        let (r, g, b, _) = current_color().rgba();
        let dialog = gtk4::ColorDialog::new();
        dialog.set_title(&tr("Custom color"));
        dialog.set_with_alpha(false);
        let window = button
            .root()
            .and_then(|root| root.downcast::<gtk4::Window>().ok());
        let weak = Rc::downgrade(&controller);
        dialog.choose_rgba(
            window.as_ref(),
            Some(&gtk4::gdk::RGBA::new(r, g, b, 1.0)),
            None::<&gtk4::gio::Cancellable>,
            move |result| {
                if let (Ok(rgba), Some(controller)) = (result, weak.upgrade()) {
                    let channel = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
                    activate_brush(
                        &controller,
                        HighlightColor::Custom(
                            channel(rgba.red()),
                            channel(rgba.green()),
                            channel(rgba.blue()),
                        ),
                    );
                }
            },
        );
    });
    row.append(&custom);
    if controller.runtime.daily.borrow().brush_active {
        row.append(&gtk4::Separator::new(gtk4::Orientation::Vertical));
        let off = gtk4::Button::from_icon_name("bigpdfview-x-symbolic");
        crate::ui_helpers::set_button_icon_size(&off, crate::ui_helpers::ICON_PIXEL_SIZE);
        off.set_has_frame(false);
        off.set_tooltip_text(Some(&tr("Turn brush off")));
        let weak = Rc::downgrade(controller);
        let popover_weak = popover.downgrade();
        off.connect_clicked(move |_| {
            if let Some(popover) = popover_weak.upgrade() {
                popover.popdown();
            }
            if let Some(controller) = weak.upgrade() {
                deactivate_brush(&controller);
            }
        });
        row.append(&off);
    }
    popover.popup();
}

/// Ação "Marcar texto" (menu/atalho): com a seleção já lida,
/// alterna na hora; senão busca o trecho pelo serviço (o
/// mesmo caminho de copiar, com permissão conferida) e marca
/// quando os retângulos chegarem.
pub(crate) fn toggle_selection(controller: &Rc<ViewerController>, color: HighlightColor) {
    // Marcar pela seleção é outra ferramenta: sai do pincel.
    deactivate_brush(controller);
    let (path, selection) = {
        let daily = controller.runtime.daily.borrow();
        (daily.selection_path.clone(), daily.selection.clone())
    };
    let (Some(path), Some(selection)) = (path, selection) else {
        controller.show_toast(&tr(
            "Select a piece of text first: drag the mouse over the page.",
        ));
        return;
    };
    if selection.is_click() {
        controller.show_toast(&tr(
            "Select a piece of text first: drag the mouse over the page.",
        ));
        return;
    }
    // Documento inteiro marcado viraria milhares de marcas
    // guardadas: limite simples, dito na hora.
    if selection.whole_document {
        controller.show_toast(&tr("Selection too large to mark. Select a smaller piece."));
        return;
    }
    let page_index = selection.page_index;
    let controller = controller.clone();
    crate::page_interaction::with_copy_permission(
        &controller.clone(),
        path.clone(),
        page_index,
        move |controller| {
            let rects = {
                let daily = controller.runtime.daily.borrow();
                daily
                    .selection
                    .as_ref()
                    .map(|selection| selection.page_rects.clone())
                    .unwrap_or_default()
            };
            if rects.is_empty() {
                crate::page_interaction::fetch_selection_text(
                    controller,
                    crate::page_interaction::SelectionPurpose::Mark(color),
                );
            } else {
                apply_toggle(controller, &path, &rects, color);
            }
        },
    );
}

/// Foto das marcas para o diálogo de impressão ("Imprimir
/// marcas", desligado por padrão): só as deste documento —
/// diálogo sobre outro arquivo (trecho selecionado) volta
/// vazio e o interruptor nasce desabilitado.
pub(crate) fn print_marks_for(
    controller: &ViewerController,
    document_path: &Path,
) -> Vec<crate::printing::PrintMark> {
    if controller.runtime.state.borrow().path.as_deref() != Some(document_path) {
        return Vec::new();
    }
    ensure_loaded(controller);
    let daily = controller.runtime.daily.borrow();
    if daily.highlights_path.as_deref() != Some(document_path) {
        return Vec::new();
    }
    daily
        .highlights
        .iter()
        .map(|mark| crate::printing::PrintMark {
            page_index: mark.page_index,
            rect: mark.rect,
            rgba: mark.color.rgba(),
        })
        .collect()
}

/// Botão de limpar marcas ao lado do pincel: confirma antes
/// de apagar tudo do documento (cancelar é o padrão).
pub(crate) fn confirm_clear_all(controller: &Rc<ViewerController>) {
    use libadwaita::prelude::{AdwDialogExt, AlertDialogExt};
    let Some(path) = controller.runtime.state.borrow().path.clone() else {
        controller.show_toast(&tr("Open a PDF before marking text."));
        return;
    };
    ensure_loaded(controller);
    let has_marks = {
        let daily = controller.runtime.daily.borrow();
        daily.highlights_path.as_deref() == Some(path.as_path()) && !daily.highlights.is_empty()
    };
    if !has_marks {
        controller.show_status(&tr("No marks in this document."));
        return;
    }
    let dialog = libadwaita::AlertDialog::builder()
        .heading(tr("Clear all marks?"))
        .body(tr(
            "Every mark made in this document will be removed. The PDF itself is never changed.",
        ))
        .build();
    dialog.add_response("cancel", &tr("Cancel"));
    dialog.add_response("clear", &tr("Clear all marks"));
    dialog.set_response_appearance("clear", libadwaita::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    let weak = Rc::downgrade(controller);
    dialog.connect_response(None, move |_, response| {
        if response == "clear" {
            if let Some(controller) = weak.upgrade() {
                clear_all(&controller);
            }
        }
    });
    dialog.present(Some(&controller.chrome.window));
}

/// Limpar todas as marcas do documento aberto.
pub(crate) fn clear_all(controller: &ViewerController) {
    let Some(path) = controller.runtime.state.borrow().path.clone() else {
        return;
    };
    ensure_loaded(controller);
    let had_marks = {
        let mut daily = controller.runtime.daily.borrow_mut();
        let had = daily.highlights_path.as_deref() == Some(path.as_path())
            && !daily.highlights.is_empty();
        if had {
            remember_undo(&mut daily, &path, UndoKind::ClearedAll);
        }
        daily.highlights.clear();
        daily.highlights_path = Some(path.clone());
        had
    };
    persist(controller, &path);
    controller.widgets.area.queue_draw();
    controller.show_status(&if had_marks {
        tr("All marks removed from this document.")
    } else {
        tr("No marks in this document.")
    });
}

#[cfg(test)]
mod tests {
    use super::{add_marks, erase_marks, load, save, toggle_marks, HighlightColor, TextHighlight};
    use std::path::PathBuf;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "bigpdfview-highlights-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    #[test]
    fn marks_save_load_and_invalidate_when_the_file_changes() {
        let dir = temp_dir("roundtrip");
        let document = dir.join("documento.pdf");
        std::fs::write(&document, b"%PDF-1.7 conteudo").expect("document");
        let marks = vec![
            TextHighlight {
                page_index: 0,
                rect: (72.0, 100.0, 200.0, 12.0),
                color: HighlightColor::Yellow,
            },
            TextHighlight {
                page_index: 2,
                rect: (72.0, 200.5, 150.25, 12.0),
                color: HighlightColor::Pink,
            },
        ];
        assert!(save(&dir, &document, &marks));
        assert_eq!(load(&dir, &document), Some(marks));
        // Arquivo mudou (tamanho/data): marca velha não volta.
        std::fs::write(&document, b"%PDF-1.7 outro conteudo maior").expect("rewrite");
        assert_eq!(load(&dir, &document), None);
        // Sem marcas, o arquivo some.
        assert!(save(&dir, &document, &[]));
        assert_eq!(load(&dir, &document), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn toggling_a_marked_passage_unmarks_it() {
        let mut marks = Vec::new();
        let rects = vec![(0, (72.0, 100.0, 200.0, 12.0))];
        assert!(toggle_marks(&mut marks, &rects, HighlightColor::Yellow));
        assert_eq!(marks.len(), 1);
        // Selecionar o mesmo trecho de novo desmarca, em
        // qualquer cor pedida.
        assert!(!toggle_marks(&mut marks, &rects, HighlightColor::Green));
        assert!(marks.is_empty());
        // Trecho vizinho sem sobreposição marca sem apagar o outro.
        assert!(toggle_marks(&mut marks, &rects, HighlightColor::Yellow));
        let other = vec![(0, (72.0, 130.0, 200.0, 12.0))];
        assert!(toggle_marks(&mut marks, &other, HighlightColor::Blue));
        assert_eq!(marks.len(), 2);
        // Outra página com o mesmo retângulo não desmarca.
        let other_page = vec![(1, (72.0, 100.0, 200.0, 12.0))];
        assert!(toggle_marks(
            &mut marks,
            &other_page,
            HighlightColor::Yellow
        ));
        assert_eq!(marks.len(), 3);
    }

    #[test]
    fn undo_keeps_only_the_last_action() {
        // Foto antes de cada ação substitui a anterior: o
        // Ctrl+Z volta só a última, sem pilha profunda.
        let mut daily = crate::daily_state::DailyState::default();
        let path = PathBuf::from("/documento.pdf");
        let line = vec![(0, (72.0, 100.0, 200.0, 12.0))];
        super::remember_undo(&mut daily, &path, super::UndoKind::Marked);
        assert!(add_marks(
            &mut daily.highlights,
            &line,
            HighlightColor::Yellow
        ));
        super::remember_undo(&mut daily, &path, super::UndoKind::ClearedAll);
        daily.highlights.clear();
        let undo = daily.highlight_undo.take().expect("foto da última ação");
        assert_eq!(undo.kind, super::UndoKind::ClearedAll);
        assert_eq!(undo.marks_before.len(), 1);
        // Desfez: a foto some, desfazer de novo não volta nada.
        assert!(daily.highlight_undo.is_none());
    }

    #[test]
    fn custom_color_roundtrips_through_its_id() {
        let color = HighlightColor::Custom(0x12, 0xab, 0xff);
        assert_eq!(color.id(), "custom-12abff");
        assert_eq!(HighlightColor::from_id("custom-12abff"), Some(color));
        assert_eq!(
            HighlightColor::from_id("orange"),
            Some(HighlightColor::Orange)
        );
        assert_eq!(HighlightColor::from_id("custom-xyz"), None);
        assert_eq!(super::normalize_color_id("custom-12abff"), "custom-12abff");
        assert_eq!(super::normalize_color_id("nada"), "yellow");
    }

    #[test]
    fn brush_paints_without_duplicating_and_eraser_removes() {
        let mut marks = Vec::new();
        let line = vec![(0, (72.0, 100.0, 200.0, 12.0))];
        assert!(add_marks(&mut marks, &line, HighlightColor::Yellow));
        // Passar o pincel de novo na mesma cor não duplica nem
        // escurece a marca.
        assert!(!add_marks(&mut marks, &line, HighlightColor::Yellow));
        assert_eq!(marks.len(), 1);
        // Pincelada crescendo: retângulo maior na mesma cor
        // expande a marca em vez de parar no primeiro pedaço.
        let grown = vec![(0, (72.0, 100.0, 320.0, 12.0))];
        assert!(add_marks(&mut marks, &grown, HighlightColor::Yellow));
        assert_eq!(marks.len(), 1);
        assert_eq!(marks[0].rect.2, 320.0);
        assert!(!add_marks(&mut marks, &line, HighlightColor::Yellow));
        assert_eq!(marks[0].rect.2, 320.0);
        // Outra cor no mesmo trecho substitui, não empilha.
        assert!(add_marks(&mut marks, &line, HighlightColor::Green));
        assert_eq!(marks.len(), 1);
        assert_eq!(marks[0].color, HighlightColor::Green);
        // Linha vizinha pinta junto; borracha tira só a dela.
        let other = vec![(0, (72.0, 130.0, 200.0, 12.0))];
        assert!(add_marks(&mut marks, &other, HighlightColor::Yellow));
        assert_eq!(marks.len(), 2);
        assert!(erase_marks(&mut marks, &line));
        assert_eq!(marks.len(), 1);
        assert!(!erase_marks(&mut marks, &line));
        // Outra página com o mesmo retângulo não é apagada.
        let other_page = vec![(1, (72.0, 130.0, 200.0, 12.0))];
        assert!(!erase_marks(&mut marks, &other_page));
        assert_eq!(marks.len(), 1);
    }
}
