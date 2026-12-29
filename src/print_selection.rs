//! Imprimir só o trecho selecionado: o texto da seleção vira um
//! PDF temporário privado, paginado em A4 com fonte legível, e
//! o diálogo de impressão normal abre sobre ele — mesma escolha
//! de impressora, cópias e frente e verso de sempre, sem caminho
//! de impressão paralelo para manter. O trecho é texto
//! refluído, não recorte da página: imprime o que foi
//! selecionado, com as quebras de linha do documento.
//!
//! Permissão: quem busca o texto é o mesmo caminho da cópia
//! (`page_interaction`), que respeita PDF que proíbe copiar —
//! aqui nada contorna.

use crate::app::ViewerController;
use crate::i18n::{tr, trf};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

thread_local! {
    /// Temporários de seleções recentes: o diálogo de impressão
    /// pode ficar aberto e imprimir depois, então o arquivo não
    /// pode sumir ao fechar esta função. Guardamos os últimos;
    /// os antigos saem quando uma seleção nova é impressa.
    static KEPT: RefCell<Vec<crate::temp_file::PrivateTempDir>> =
        const { RefCell::new(Vec::new()) };
}

/// Menu Seleção → Imprimir seleção.
pub(crate) fn print_selection(controller: &Rc<ViewerController>) {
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
    if controller.runtime.daily.borrow().copy_denied(&path) == Some(true) {
        crate::page_interaction::show_copy_denied(controller);
        return;
    }
    if let Some(text) = &selection.text {
        if !text.trim().is_empty() {
            print_text(controller, &path, text);
            return;
        }
    }
    crate::page_interaction::fetch_selection_text(
        controller,
        crate::page_interaction::SelectionPurpose::Print,
    );
}

/// Texto pronto: compõe o PDF temporário fora da thread da tela
/// (seleção pode ser o documento inteiro) e abre o diálogo.
pub(crate) fn print_text(controller: &Rc<ViewerController>, source: &Path, text: &str) {
    if text.trim().is_empty() {
        controller.show_toast(&tr("No text in that selection to print."));
        return;
    }
    let stem = source
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| tr("document"));
    let default_dir = source.parent().map(Path::to_path_buf);
    let text = text.to_string();
    controller.show_status(&tr("Preparing the selected text to print…"));
    let (sender, receiver) = std::sync::mpsc::channel::<
        Result<(crate::temp_file::PrivateTempDir, PathBuf, u32), String>,
    >();
    let receiver_slot = Rc::new(RefCell::new(Some(receiver)));
    let slot = receiver_slot.clone();
    let weak = Rc::downgrade(controller);
    let token = crate::ui_dispatch::register(Rc::new(move || {
        let result = slot.borrow().as_ref().map(|rx| rx.try_recv());
        match result {
            Some(Ok(Ok((dir, file, pages)))) => {
                if let Some(controller) = weak.upgrade() {
                    KEPT.with(|kept| {
                        let mut kept = kept.borrow_mut();
                        kept.push(dir);
                        while kept.len() > 4 {
                            kept.remove(0);
                        }
                    });
                    crate::print_dialog::show_print_options_dialog_for(
                        &controller,
                        file,
                        pages,
                        default_dir.clone(),
                    );
                }
                false
            }
            Some(Ok(Err(error))) => {
                if let Some(controller) = weak.upgrade() {
                    controller.show_error_dialog(
                        &tr("Could not print the selection"),
                        &trf(
                            "Could not prepare the selected text to print: {error}",
                            &[("error", error)],
                        ),
                    );
                }
                false
            }
            Some(Err(std::sync::mpsc::TryRecvError::Disconnected)) => {
                if let Some(controller) = weak.upgrade() {
                    controller.show_toast(&tr(
                        "Could not prepare the selected text to print. Try again in a moment.",
                    ));
                }
                false
            }
            _ => true,
        }
    }));
    let wake = crate::ui_dispatch::wake_fn(token);
    let spawned = std::thread::Builder::new()
        .name("bigpdfview-print-selection".into())
        .spawn(move || {
            let result = (|| {
                let dir = crate::temp_file::PrivateTempDir::create("bigpdfview-selection-")
                    .map_err(|error| error.to_string())?;
                let file = dir.path().join(format!("{stem}-selection.pdf"));
                let pages = compose_text_pdf(&file, &text)?;
                Ok((dir, file, pages))
            })();
            let _ = sender.send(result);
            wake();
        });
    if spawned.is_err() {
        crate::ui_dispatch::unregister(token);
        controller.show_toast(&tr(
            "Could not prepare the selected text to print. Try again in a moment.",
        ));
    }
}

const PAGE_WIDTH: f64 = 595.28; // A4 em pontos
const PAGE_HEIGHT: f64 = 841.89;
const MARGIN: f64 = 48.0;
const FONT_SIZE: f64 = 11.0;
const LINE_HEIGHT: f64 = 15.5;

/// Quebra o texto em linhas que cabem em `max_width`, medindo
/// com `measure`. Parágrafos e linhas em branco são preservados;
/// palavra maior que a linha é partida por caracteres, nunca
/// cortada em silêncio.
fn wrap_lines(text: &str, max_width: f64, measure: impl Fn(&str) -> f64) -> Vec<String> {
    let mut lines = Vec::new();
    for paragraph in text.split('\n') {
        let paragraph = paragraph.trim_end();
        if paragraph.trim().is_empty() {
            lines.push(String::new());
            continue;
        }
        let mut current = String::new();
        for word in paragraph.split_whitespace() {
            let candidate = if current.is_empty() {
                word.to_string()
            } else {
                format!("{current} {word}")
            };
            if measure(&candidate) <= max_width {
                current = candidate;
                continue;
            }
            if !current.is_empty() {
                lines.push(std::mem::take(&mut current));
            }
            // Palavra sozinha maior que a linha: parte por
            // caracteres até caber.
            let mut parts = split_word(word, max_width, &measure);
            current = parts.pop().unwrap_or_default();
            lines.extend(parts);
        }
        if !current.is_empty() {
            lines.push(current);
        }
    }
    while lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    lines
}

/// Procura um prefixo que caiba sem medir e copiar repetidamente uma
/// palavra inteira muito longa. Os cortes sempre respeitam limites UTF-8.
fn split_word(word: &str, max_width: f64, measure: &impl Fn(&str) -> f64) -> Vec<String> {
    let mut boundaries: Vec<usize> = word.char_indices().map(|(index, _)| index).collect();
    boundaries.push(word.len());
    let count = boundaries.len() - 1;
    let mut parts = Vec::new();
    let mut start = 0;
    while start < count {
        let remaining = count - start;
        let mut low = 1;
        let mut high = 1;
        // Cresce até encontrar um prefixo que não cabe.
        while high < remaining
            && measure(&word[boundaries[start]..boundaries[start + high]]) <= max_width
        {
            low = high;
            high = high.saturating_mul(2).min(remaining);
        }
        if measure(&word[boundaries[start]..boundaries[start + high]]) <= max_width {
            low = high;
        } else {
            while low + 1 < high {
                let middle = low + (high - low) / 2;
                if measure(&word[boundaries[start]..boundaries[start + middle]]) <= max_width {
                    low = middle;
                } else {
                    high = middle;
                }
            }
        }
        // Mesmo um caractere maior que a linha precisa avançar.
        parts.push(word[boundaries[start]..boundaries[start + low]].to_string());
        start += low;
    }
    parts
}

/// PDF A4 só com o texto, uma página atrás da outra. Devolve o
/// número de páginas.
fn compose_text_pdf(path: &Path, text: &str) -> Result<u32, String> {
    let surface = gtk4::cairo::PdfSurface::new(PAGE_WIDTH, PAGE_HEIGHT, path)
        .map_err(|error| error.to_string())?;
    let context = gtk4::cairo::Context::new(&surface).map_err(|error| error.to_string())?;
    context.select_font_face(
        "Sans",
        gtk4::cairo::FontSlant::Normal,
        gtk4::cairo::FontWeight::Normal,
    );
    context.set_font_size(FONT_SIZE);
    let max_width = PAGE_WIDTH - 2.0 * MARGIN;
    let lines = wrap_lines(text, max_width, |candidate| {
        context
            .text_extents(candidate)
            .map(|extents| extents.width())
            .unwrap_or(f64::MAX)
    });
    let lines_per_page = ((PAGE_HEIGHT - 2.0 * MARGIN) / LINE_HEIGHT)
        .floor()
        .max(1.0) as usize;
    let mut pages = 0u32;
    for chunk in lines.chunks(lines_per_page) {
        context.set_source_rgb(0.0, 0.0, 0.0);
        let mut y = MARGIN + FONT_SIZE;
        for line in chunk {
            if !line.is_empty() {
                context.move_to(MARGIN, y);
                context.show_text(line).map_err(|error| error.to_string())?;
            }
            y += LINE_HEIGHT;
        }
        context.show_page().map_err(|error| error.to_string())?;
        pages += 1;
    }
    surface.finish();
    Ok(pages.max(1))
}

#[cfg(test)]
mod tests {
    use super::{compose_text_pdf, wrap_lines};

    fn measure(text: &str) -> f64 {
        text.chars().count() as f64 * 10.0
    }

    #[test]
    fn wrap_keeps_paragraphs_and_blank_lines() {
        let lines = wrap_lines("um dois três quatro\n\ncinco", 90.0, measure);
        assert_eq!(lines, ["um dois", "três", "quatro", "", "cinco"]);
    }

    #[test]
    fn wrap_splits_word_longer_than_the_line() {
        let lines = wrap_lines("abcdefghij kl", 40.0, measure);
        assert_eq!(lines, ["abcd", "efgh", "ij", "kl"]);
        assert!(lines.iter().all(|line| measure(line) <= 40.0));
    }

    #[test]
    fn long_unicode_word_is_split_without_losing_characters() {
        let word = "á界".repeat(5000);
        let lines = wrap_lines(&word, 40.0, measure);
        assert_eq!(lines.concat(), word);
        assert!(lines.iter().all(|line| measure(line) <= 40.0));
        assert_eq!(wrap_lines("界界", 0.0, measure), ["界", "界"]);
    }

    #[test]
    fn compose_writes_a_readable_pdf_with_expected_pages() {
        let dir =
            std::env::temp_dir().join(format!("bigpdfview-print-selection-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let file = dir.join("trecho.pdf");
        let text = "Linha de texto selecionado para imprimir.\n".repeat(120);
        let pages = compose_text_pdf(&file, &text).expect("compose");
        assert!(pages >= 2, "120 linhas não cabem numa página: {pages}");
        let info = crate::printing::inspect_pdf(&file).expect("inspect composed");
        assert_eq!(info.page_count, pages as i32);
        assert!(!info.encrypted);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
