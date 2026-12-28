//! Anotações só no programa: balão na página com texto da
//! pessoa, guardado por documento na pasta do programa
//! (`~/.local/share/bigpdfview/notes/`), preso à identidade do
//! arquivo (caminho + tamanho + data, como marcas e cache de
//! OCR). O PDF nunca é tocado; impressão sai sem anotação,
//! salvo "Imprimir anotações" ligado no diálogo (desligado por
//! padrão, só naquele trabalho).
//!
//! Documento com senha não grava anotação em disco (fica só na
//! sessão da aba) nem carrega do disco: texto da pessoa sobre
//! documento protegido não vai para o disco em claro. Pasta
//! 0700, arquivo 0600, gravação atômica.

use crate::app::ViewerController;
use crate::i18n::tr;
use gtk4::prelude::*;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

const HEADER: &str = "bigpdfview-notes 1";
const MAX_NOTES: usize = 5_000;
const MAX_TEXT_CHARS: usize = 10_000;
const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(1);

/// Uma anotação: ponto da página sem rotação (zoom, rotação,
/// espelho e modo acompanham na pintura e no clique) e o texto.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Note {
    pub(crate) id: u64,
    pub(crate) page_index: i32,
    pub(crate) x: f64,
    pub(crate) y: f64,
    pub(crate) text: String,
}

fn notes_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(|home| Path::new(&home).join(".local/share/bigpdfview/notes"))
}

fn notes_file(dir: &Path, document_path: &Path) -> PathBuf {
    dir.join(format!(
        "{}.notes",
        crate::ocr_cache::path_digest(document_path)
    ))
}

fn escape(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
}

fn unescape(raw: &str) -> Option<String> {
    let mut out = String::new();
    let mut chars = raw.chars();
    while let Some(char) = chars.next() {
        if char == '\\' {
            match chars.next()? {
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                '\\' => out.push('\\'),
                _ => return None,
            }
        } else {
            out.push(char);
        }
    }
    Some(out)
}

fn serialize(document_path: &Path, fingerprint: (u128, u64), notes: &[Note]) -> String {
    let mut out = String::new();
    out.push_str(HEADER);
    out.push('\n');
    out.push_str(&format!("path={}\n", document_path.display()));
    out.push_str(&format!("mtime_ns={}\n", fingerprint.0));
    out.push_str(&format!("size={}\n", fingerprint.1));
    for note in notes {
        out.push_str(&format!(
            "note={} {} {:.2} {:.2} {}\n",
            note.id,
            note.page_index,
            note.x,
            note.y,
            escape(&note.text)
        ));
    }
    out
}

fn parse(contents: &str, document_path: &Path, fingerprint: (u128, u64)) -> Option<Vec<Note>> {
    let mut lines = contents.lines();
    if lines.next()? != HEADER {
        return None;
    }
    let (mut path_ok, mut mtime_ok, mut size_ok) = (false, false, false);
    let mut notes = Vec::new();
    for line in lines {
        if let Some(value) = line.strip_prefix("path=") {
            path_ok = value == document_path.display().to_string();
        } else if let Some(value) = line.strip_prefix("mtime_ns=") {
            mtime_ok = value.parse::<u128>().ok()? == fingerprint.0;
        } else if let Some(value) = line.strip_prefix("size=") {
            size_ok = value.parse::<u64>().ok()? == fingerprint.1;
        } else if let Some(value) = line.strip_prefix("note=") {
            let mut parts = value.splitn(5, ' ');
            let id = parts.next()?.parse::<u64>().ok()?;
            let page_index = parts.next()?.parse::<i32>().ok()?;
            let x = parts.next()?.parse::<f64>().ok()?;
            let y = parts.next()?.parse::<f64>().ok()?;
            let text = unescape(parts.next()?)?;
            if page_index < 0
                || !x.is_finite()
                || !y.is_finite()
                || text.trim().is_empty()
                || text.chars().count() > MAX_TEXT_CHARS
                || notes.len() >= MAX_NOTES
                || notes.iter().any(|note: &Note| note.id == id)
            {
                return None;
            }
            notes.push(Note {
                id,
                page_index,
                x,
                y,
                text,
            });
        } else if !line.is_empty() {
            return None;
        }
    }
    (path_ok && mtime_ok && size_ok).then_some(notes)
}

pub(crate) fn load(dir: &Path, document_path: &Path) -> Option<Vec<Note>> {
    let fingerprint = crate::cache::file_fingerprint(document_path)?;
    let file = notes_file(dir, document_path);
    if file.metadata().ok()?.len() > MAX_FILE_BYTES {
        return None;
    }
    parse(
        &std::fs::read_to_string(file).ok()?,
        document_path,
        fingerprint,
    )
}

pub(crate) fn save(dir: &Path, document_path: &Path, notes: &[Note]) -> bool {
    let file = notes_file(dir, document_path);
    if notes.is_empty() {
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
    let temporary = dir.join(format!(
        ".notes.{}.{}.tmp",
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
        handle.write_all(serialize(document_path, fingerprint, notes).as_bytes())?;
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

/// Disco só sem senha conferido: `Some(false)` de cifrado.
/// Ainda não se sabe, não carrega nem grava (tenta de novo
/// quando a informação da página chegar).
fn disk_allowed(controller: &ViewerController, path: &Path) -> bool {
    controller.runtime.daily.borrow().document_encrypted(path) == Some(false)
}

pub(crate) fn ensure_loaded(controller: &ViewerController) {
    let Some(path) = controller.runtime.state.borrow().path.clone() else {
        return;
    };
    {
        let daily = controller.runtime.daily.borrow();
        if daily.notes_path.as_deref() == Some(path.as_path()) {
            return;
        }
    }
    if !disk_allowed(controller, &path) {
        // Com senha (ou sem saber ainda): anotações da sessão
        // ficam, mas nada vem do disco. Só marca como carregado
        // quando já se sabe que é protegido, para não reler.
        if controller.runtime.daily.borrow().document_encrypted(&path) == Some(true) {
            let mut daily = controller.runtime.daily.borrow_mut();
            if daily.notes_path.as_deref() != Some(path.as_path()) {
                daily.notes.clear();
                daily.notes_path = Some(path);
            }
        }
        return;
    }
    let notes = notes_dir()
        .and_then(|dir| load(&dir, &path))
        .unwrap_or_default();
    let mut daily = controller.runtime.daily.borrow_mut();
    // Anotação criada na sessão antes da informação chegar não
    // some: o disco entra junto, sem duplicar id.
    for note in notes {
        if !daily.notes.iter().any(|existing| existing.id == note.id) {
            daily.notes.push(note);
        }
    }
    daily.notes_path = Some(path);
    drop(daily);
    controller.widgets.area.queue_draw();
}

fn persist(controller: &ViewerController, path: &Path) {
    if !disk_allowed(controller, path) {
        return;
    }
    if let Some(dir) = notes_dir() {
        let notes = controller.runtime.daily.borrow().notes.clone();
        if !save(&dir, path, &notes) {
            controller.show_toast(&tr(
                "The note is on screen, but could not be saved for this document.",
            ));
        }
    }
}

fn next_id(notes: &[Note]) -> u64 {
    notes.iter().map(|note| note.id).max().unwrap_or(0) + 1
}

/// Retângulo do balão no canvas (pixels), a partir do ponto
/// exibido da âncora: tamanho fixo de tela, rabo no ponto.
pub(crate) fn balloon_rect(anchor: (f64, f64)) -> (f64, f64, f64, f64) {
    (anchor.0 + 2.0, anchor.1 - 22.0, 24.0, 20.0)
}

/// Anotação sob um ponto do canvas, se houver: mesma conta da
/// pintura (destino da página + transformação), nos três modos.
pub(crate) fn note_at_canvas(controller: &ViewerController, canvas: (f64, f64)) -> Option<Note> {
    ensure_loaded(controller);
    let path = controller.runtime.state.borrow().path.clone()?;
    // Sem clonar a lista inteira a cada movimento do mouse:
    // só a anotação atingida é clonada, no fim.
    let notes: Vec<(i32, f64, f64)> = {
        let daily = controller.runtime.daily.borrow();
        if daily.notes_path.as_deref() != Some(path.as_path()) {
            return None;
        }
        daily
            .notes
            .iter()
            .map(|note| (note.page_index, note.x, note.y))
            .collect()
    };
    for (index, (page_index, note_x, note_y)) in notes.into_iter().enumerate() {
        let note = Note {
            id: 0,
            page_index,
            x: note_x,
            y: note_y,
            text: String::new(),
        };
        let Some(dest) = crate::page_paint::page_dest_rect(
            controller,
            note.page_index,
            controller.widgets.area.width(),
            controller.widgets.area.height(),
        ) else {
            continue;
        };
        let Some(page_size) = crate::page_paint::unrotated_page_size(controller, note.page_index)
        else {
            continue;
        };
        let (rotation, mirrored) = {
            let state = controller.runtime.state.borrow();
            (state.rotation, state.mirrored)
        };
        let (rotated_width, _) = crate::layout::rotated_size(page_size.0, page_size.1, rotation);
        let scale = dest.2 / rotated_width.max(1.0);
        let displayed = crate::selection::page_rect_to_displayed(
            (note.x, note.y, 0.0, 0.0),
            page_size.0,
            page_size.1,
            rotation,
            mirrored,
        );
        let anchor = (dest.0 + displayed.0 * scale, dest.1 + displayed.1 * scale);
        let rect = balloon_rect(anchor);
        if canvas.0 >= rect.0
            && canvas.0 <= rect.0 + rect.2
            && canvas.1 >= rect.1
            && canvas.1 <= rect.1 + rect.3
        {
            return controller.runtime.daily.borrow().notes.get(index).cloned();
        }
    }
    None
}

thread_local! {
    /// Um editor por vez: dois popovers de anotação abertos
    /// juntos disputam o foco e o programa parece travado.
    static EDITOR_OPEN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Editor da anotação: balão sobre a página com texto, salvar,
/// cancelar e apagar (quando já existe). Texto vazio não cria
/// anotação; salvar vazio numa existente apaga, dito no status.
pub(crate) fn show_editor(
    controller: &Rc<ViewerController>,
    canvas: (f64, f64),
    page_index: i32,
    point: (f64, f64),
    existing: Option<Note>,
) {
    let Some(path) = controller.runtime.state.borrow().path.clone() else {
        controller.show_toast(&tr("Open a PDF before adding a note."));
        return;
    };
    ensure_loaded(controller);
    if EDITOR_OPEN.with(|open| open.replace(true)) {
        return;
    }
    // Tooltip do balão fora antes do editor: tooltip e popover
    // juntos também disputam a entrada.
    controller.widgets.area.set_tooltip_text(None);
    let view = gtk4::TextView::new();
    view.set_wrap_mode(gtk4::WrapMode::WordChar);
    view.set_top_margin(6);
    view.set_bottom_margin(6);
    view.set_left_margin(8);
    view.set_right_margin(8);
    if let Some(note) = &existing {
        view.buffer().set_text(&note.text);
    }
    let scrolled = gtk4::ScrolledWindow::new();
    scrolled.set_child(Some(&view));
    scrolled.set_size_request(300, 130);
    scrolled.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);

    let heading = gtk4::Label::new(Some(&tr("Note")));
    heading.set_halign(gtk4::Align::Start);
    heading.add_css_class("heading");
    let hint = gtk4::Label::new(Some(&tr(
        "The note stays in the program, never in the PDF.",
    )));
    hint.set_halign(gtk4::Align::Start);
    hint.add_css_class("dim-label");
    hint.set_wrap(true);

    let buttons = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    let delete = gtk4::Button::with_label(&tr("Delete note"));
    delete.add_css_class("destructive-action");
    delete.set_visible(existing.is_some());
    let spacer = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
    spacer.set_hexpand(true);
    let cancel = gtk4::Button::with_label(&tr("Cancel"));
    let save_button = gtk4::Button::with_label(&tr("Save note"));
    save_button.add_css_class("suggested-action");
    buttons.append(&delete);
    buttons.append(&spacer);
    buttons.append(&cancel);
    buttons.append(&save_button);

    let content = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
    content.set_margin_start(10);
    content.set_margin_end(10);
    content.set_margin_top(10);
    content.set_margin_bottom(10);
    content.append(&heading);
    content.append(&scrolled);
    content.append(&hint);
    content.append(&buttons);

    let popover = gtk4::Popover::new();
    popover.set_child(Some(&content));
    popover.set_parent(&controller.widgets.area);
    popover.set_pointing_to(Some(&gtk4::gdk::Rectangle::new(
        canvas.0 as i32,
        canvas.1 as i32,
        1,
        1,
    )));
    popover.connect_closed(|popover| {
        EDITOR_OPEN.with(|open| open.set(false));
        popover.unparent();
    });

    let close = {
        let popover = popover.downgrade();
        move || {
            if let Some(popover) = popover.upgrade() {
                popover.popdown();
            }
        }
    };
    {
        let close = close.clone();
        cancel.connect_clicked(move |_| close());
    }
    {
        let weak = Rc::downgrade(controller);
        let close = close.clone();
        let existing_id = existing.as_ref().map(|note| note.id);
        let path = path.clone();
        delete.connect_clicked(move |_| {
            close();
            if let (Some(controller), Some(id)) = (weak.upgrade(), existing_id) {
                remove(&controller, &path, id);
            }
        });
    }
    {
        let weak = Rc::downgrade(controller);
        let view = view.downgrade();
        save_button.connect_clicked(move |_| {
            let Some(view) = view.upgrade() else { return };
            let buffer = view.buffer();
            let text = buffer
                .text(&buffer.start_iter(), &buffer.end_iter(), false)
                .to_string();
            close();
            if let Some(controller) = weak.upgrade() {
                save_note(
                    &controller,
                    &path,
                    page_index,
                    point,
                    existing.as_ref().map(|note| note.id),
                    &text,
                );
            }
        });
    }
    // Abre no próximo giro da interface: quem chamou pode ser o
    // menu de contexto ainda fechando ou o fim do arrasto do
    // clique no balão. Popup imediato nesses momentos segurava
    // a entrada e o programa parecia travado.
    gtk4::glib::idle_add_local_once(move || {
        if popover.parent().is_none() {
            EDITOR_OPEN.with(|open| open.set(false));
            return;
        }
        popover.popup();
        view.grab_focus();
    });
}

fn save_note(
    controller: &ViewerController,
    path: &Path,
    page_index: i32,
    point: (f64, f64),
    existing_id: Option<u64>,
    raw_text: &str,
) {
    let text: String = raw_text.trim().chars().take(MAX_TEXT_CHARS).collect();
    if text.is_empty() {
        match existing_id {
            Some(id) => remove(controller, path, id),
            None => controller.show_status(&tr("Empty note not saved.")),
        }
        return;
    }
    ensure_loaded(controller);
    let created = {
        let mut daily = controller.runtime.daily.borrow_mut();
        if daily.notes_path.as_deref() != Some(path) {
            daily.notes.clear();
            daily.notes_path = Some(path.to_path_buf());
        }
        match existing_id.and_then(|id| daily.notes.iter_mut().find(|note| note.id == id)) {
            Some(note) => {
                note.text = text;
                false
            }
            None => {
                if daily.notes.len() >= MAX_NOTES {
                    drop(daily);
                    controller.show_toast(&tr("Too many notes in this document."));
                    return;
                }
                let id = next_id(&daily.notes);
                daily.notes.push(Note {
                    id,
                    page_index,
                    x: point.0,
                    y: point.1,
                    text,
                });
                true
            }
        }
    };
    persist(controller, path);
    controller.widgets.area.queue_draw();
    controller.show_status(&if created {
        tr("Note saved. It stays in the program, never in the PDF.")
    } else {
        tr("Note updated.")
    });
}

fn remove(controller: &ViewerController, path: &Path, id: u64) {
    {
        let mut daily = controller.runtime.daily.borrow_mut();
        daily.notes.retain(|note| note.id != id);
    }
    persist(controller, path);
    controller.widgets.area.queue_draw();
    controller.show_status(&tr("Note deleted."));
}

/// Foto das anotações para o diálogo de impressão ("Imprimir
/// anotações", desligado por padrão): só as deste documento.
pub(crate) fn print_notes_for(
    controller: &ViewerController,
    document_path: &Path,
) -> Vec<crate::printing::PrintNote> {
    if controller.runtime.state.borrow().path.as_deref() != Some(document_path) {
        return Vec::new();
    }
    ensure_loaded(controller);
    let daily = controller.runtime.daily.borrow();
    if daily.notes_path.as_deref() != Some(document_path) {
        return Vec::new();
    }
    daily
        .notes
        .iter()
        .map(|note| crate::printing::PrintNote {
            page_index: note.page_index,
            x: note.x,
            y: note.y,
            text: note.text.clone(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{load, save, Note};
    use std::path::PathBuf;

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("bigpdfview-notes-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    #[test]
    fn notes_save_load_with_multiline_text_and_invalidate_on_change() {
        let dir = temp_dir("roundtrip");
        let document = dir.join("documento.pdf");
        std::fs::write(&document, b"%PDF-1.7 conteudo").expect("document");
        let notes = vec![
            Note {
                id: 1,
                page_index: 0,
                x: 72.5,
                y: 100.25,
                text: "primeira linha\nsegunda \\ linha".to_string(),
            },
            Note {
                id: 7,
                page_index: 3,
                x: 10.0,
                y: 20.0,
                text: "outra".to_string(),
            },
        ];
        assert!(save(&dir, &document, &notes));
        assert_eq!(load(&dir, &document), Some(notes));
        std::fs::write(&document, b"%PDF-1.7 outro conteudo maior").expect("rewrite");
        assert_eq!(load(&dir, &document), None);
        assert!(save(&dir, &document, &[]));
        assert_eq!(load(&dir, &document), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
