//! Marcador de texto só na tela: selecionar um trecho e marcar
//! pinta o trecho sobre a página, como marca-texto, sem tocar
//! no PDF. As marcas ficam guardadas por documento na pasta do
//! programa (`~/.local/share/bigpdfview/highlights/`, um
//! arquivo por documento), presas à identidade do arquivo
//! (caminho + tamanho + data de modificação, como o cache de
//! OCR): arquivo que mudou não mostra marca velha em lugar
//! errado. Impressão e cópia saem originais, sem marca.
//!
//! Segurança igual à do cache de OCR: documento com senha ou
//! cópia proibida não grava marca em disco (cópia proibida nem
//! marca — respeitar sempre a permissão do PDF). Pasta 0700,
//! arquivo 0600, gravação atômica.

use crate::app::ViewerController;
use crate::i18n::tr;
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

/// Cor do marca-texto. Amarelo é o padrão (atalho e primeiro
/// item do menu); as outras três ficam no menu Editar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HighlightColor {
    Yellow,
    Green,
    Pink,
    Blue,
}

impl HighlightColor {
    pub(crate) fn id(self) -> &'static str {
        match self {
            HighlightColor::Yellow => "yellow",
            HighlightColor::Green => "green",
            HighlightColor::Pink => "pink",
            HighlightColor::Blue => "blue",
        }
    }

    pub(crate) fn from_id(id: &str) -> Option<Self> {
        match id {
            "yellow" => Some(HighlightColor::Yellow),
            "green" => Some(HighlightColor::Green),
            "pink" => Some(HighlightColor::Pink),
            "blue" => Some(HighlightColor::Blue),
            _ => None,
        }
    }

    /// RGBA translúcido para pintar sobre a página.
    pub(crate) fn rgba(self) -> (f32, f32, f32, f32) {
        match self {
            HighlightColor::Yellow => (1.0, 0.85, 0.10, 0.45),
            HighlightColor::Green => (0.35, 0.90, 0.35, 0.40),
            HighlightColor::Pink => (1.0, 0.45, 0.75, 0.40),
            HighlightColor::Blue => (0.35, 0.65, 1.0, 0.40),
        }
    }
}

/// Cor atual guardada nas configurações, normalizada.
pub(crate) fn normalize_color_id(id: &str) -> &'static str {
    HighlightColor::from_id(id.trim())
        .unwrap_or(HighlightColor::Yellow)
        .id()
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
        toggle_marks(&mut daily.highlights, rects, color)
    };
    persist(controller, path);
    controller.widgets.area.queue_draw();
    controller.show_status(&if marked {
        tr("Text marked. The mark stays in the program, never in the PDF.")
    } else {
        tr("Mark removed.")
    });
}

/// Ação "Marcar texto" (menu/atalho): com a seleção já lida,
/// alterna na hora; senão busca o trecho pelo serviço (o
/// mesmo caminho de copiar, com permissão conferida) e marca
/// quando os retângulos chegarem.
pub(crate) fn toggle_selection(controller: &Rc<ViewerController>, color: HighlightColor) {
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

/// Limpar todas as marcas do documento aberto (menu Editar).
pub(crate) fn clear_all(controller: &ViewerController) {
    let Some(path) = controller.runtime.state.borrow().path.clone() else {
        return;
    };
    ensure_loaded(controller);
    let had_marks = {
        let mut daily = controller.runtime.daily.borrow_mut();
        let had = daily.highlights_path.as_deref() == Some(path.as_path())
            && !daily.highlights.is_empty();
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
    use super::{load, save, toggle_marks, HighlightColor, TextHighlight};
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
}
