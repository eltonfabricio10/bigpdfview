//! Janela do histórico de impressão: lista em linhas do que já
//! foi impresso nesta impressora (documento, horário, páginas, tamanho e
//! resultado), lida em segundo plano para não travar o diálogo.

use crate::dialogs::close_on_escape;
use crate::i18n::{ntr, tr, trf};
use crate::print_history::{query_print_history, HistoryEntry, HistoryResult, HISTORY_LIMIT};
use crate::printing::PrintBackend;
use adw::prelude::*;
use gtk4 as gtk;
use libadwaita as adw;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

fn header_label(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.add_css_class("heading");
    label.set_xalign(0.0);
    label
}

fn cell_label(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_xalign(0.0);
    label.set_margin_top(6);
    label.set_margin_bottom(6);
    label
}

/// Grade de uma linha: documento ocupando o espaço e as
/// demais colunas (texto, largura, alinhar à direita).
fn row_grid(document: gtk::Label, cells: &[(&str, i32, bool)]) -> gtk::Grid {
    let grid = gtk::Grid::new();
    grid.set_column_spacing(10);
    grid.set_margin_start(12);
    grid.set_margin_end(12);
    document.set_hexpand(true);
    document.set_size_request(140, -1);
    document.set_ellipsize(gtk::pango::EllipsizeMode::End);
    grid.attach(&document, 0, 0, 1, 1);
    for (index, (text, width, right)) in cells.iter().enumerate() {
        let label = cell_label(text);
        label.set_size_request(*width, -1);
        label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        if *right {
            label.set_xalign(1.0);
        }
        grid.attach(&label, index as i32 + 1, 0, 1, 1);
    }
    grid
}

/// Larguras das colunas depois do documento, na ordem da tela:
/// quando, impressora, páginas, cópias, tamanho, cor, frente e
/// verso, tempo e resultado.
const COLUMN_WIDTHS: [i32; 9] = [160, 90, 75, 105, 75, 100, 175, 105, 90];
const COLUMN_RIGHT: [bool; 9] = [false, false, true, true, true, false, false, true, false];

fn cells(texts: &[String; 9]) -> Vec<(&str, i32, bool)> {
    texts
        .iter()
        .zip(COLUMN_WIDTHS)
        .zip(COLUMN_RIGHT)
        .map(|((text, width), right)| (text.as_str(), width, right))
        .collect()
}

fn duration_text(secs: Option<i64>) -> String {
    match secs {
        None => tr("Not informed"),
        Some(secs) if secs < 60 => trf("{seconds} s", &[("seconds", secs.to_string())]),
        Some(secs) if secs < 3600 => trf(
            "{minutes} min {seconds} s",
            &[
                ("minutes", (secs / 60).to_string()),
                ("seconds", (secs % 60).to_string()),
            ],
        ),
        Some(secs) => trf(
            "{hours} h {minutes} min",
            &[
                ("hours", (secs / 3600).to_string()),
                ("minutes", ((secs % 3600) / 60).to_string()),
            ],
        ),
    }
}

fn message_row(list: &gtk::ListBox, text: &str) {
    let label = cell_label(text);
    label.set_wrap(true);
    label.set_margin_start(12);
    label.set_margin_end(12);
    let row = gtk::ListBoxRow::new();
    row.set_activatable(false);
    row.set_selectable(false);
    row.set_child(Some(&label));
    list.append(&row);
}

fn result_text(result: HistoryResult) -> String {
    match result {
        HistoryResult::Completed => tr("Printed"),
        HistoryResult::Cancelled => tr("Cancelled"),
        HistoryResult::Aborted => tr("Stopped with an error"),
        HistoryResult::Unknown => tr("Not informed"),
    }
}

fn when_text(entry: &HistoryEntry) -> String {
    if let Some(epoch) = entry.when_epoch {
        if let Ok(date) = gtk::glib::DateTime::from_unix_local(epoch) {
            if let Ok(text) = date.format("%d/%m/%Y %H:%M") {
                return text.to_string();
            }
        }
    }
    entry
        .when_text
        .clone()
        .unwrap_or_else(|| tr("Not informed"))
}

fn fill_list(list: &gtk::ListBox, result: Result<Vec<HistoryEntry>, ()>) {
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }
    match result {
        Err(()) => message_row(
            list,
            &tr("The print history could not be read on this computer."),
        ),
        Ok(entries) if entries.is_empty() => {
            message_row(list, &tr("Nothing has been printed on this printer yet."))
        }
        Ok(entries) => {
            let truncated = entries.len() >= HISTORY_LIMIT;
            for entry in &entries {
                let document =
                    cell_label(entry.document.as_deref().unwrap_or(&tr("Unnamed document")));
                if let Some(name) = &entry.document {
                    document.set_tooltip_text(Some(name));
                }
                let pages = match entry.pages {
                    Some(count) => ntr(
                        "{count} page",
                        "{count} pages",
                        u64::from(count),
                        &[("count", count.to_string())],
                    ),
                    None => tr("Not informed"),
                };
                let size = match entry.size_bytes {
                    Some(bytes) => crate::engine::human_file_size(bytes),
                    None => tr("Not informed"),
                };
                let texts: [String; 9] = [
                    when_text(entry),
                    entry.printer.clone().unwrap_or_else(|| tr("Not informed")),
                    pages,
                    entry
                        .copies
                        .map(|count| count.to_string())
                        .unwrap_or_else(|| tr("Not informed")),
                    size,
                    entry
                        .color
                        .as_deref()
                        .map(crate::printer_options::value_label)
                        .unwrap_or_else(|| tr("Not informed")),
                    entry
                        .sides
                        .as_deref()
                        .map(crate::printer_options::value_label)
                        .unwrap_or_else(|| tr("Not informed")),
                    duration_text(entry.duration_secs),
                    result_text(entry.result),
                ];
                let row = gtk::ListBoxRow::new();
                row.set_activatable(false);
                row.set_selectable(false);
                row.set_child(Some(&row_grid(document, &cells(&texts))));
                list.append(&row);
            }
            if truncated {
                message_row(
                    list,
                    &trf(
                        "Showing the {count} most recent print jobs.",
                        &[("count", HISTORY_LIMIT.to_string())],
                    ),
                );
            }
        }
    }
}

/// Abre o histórico da impressora escolhida, sobre o diálogo de
/// impressão (que continua aberto atrás).
pub(crate) fn show_print_history(parent: &gtk::Window, backend: PrintBackend, printer: String) {
    let window = gtk::Window::new();
    window.set_transient_for(Some(parent));
    window.set_modal(true);
    window.set_title(Some(&tr("Print history")));
    window.set_default_size(1255, 520);
    close_on_escape(&window);

    let heading = gtk::Label::new(Some(&tr("Print history")));
    heading.add_css_class("title-2");
    heading.set_xalign(0.0);
    let subtitle = gtk::Label::new(Some(&printer));
    subtitle.add_css_class("dim-label");
    subtitle.set_xalign(0.0);
    subtitle.set_ellipsize(gtk::pango::EllipsizeMode::End);

    let headers: [String; 9] = [
        tr("When"),
        tr("Printer"),
        tr("Pages"),
        tr("Copies"),
        tr("Size"),
        tr("Color"),
        tr("Two-sided"),
        tr("Time taken"),
        tr("Result"),
    ];
    let columns = row_grid(header_label(&tr("Document")), &cells(&headers));
    let list = gtk::ListBox::new();
    list.add_css_class("boxed-list");
    list.set_selection_mode(gtk::SelectionMode::None);
    // Linha de espera enquanto a consulta roda atrás.
    let spinner = gtk::Spinner::new();
    spinner.start();
    let waiting = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    waiting.set_margin_start(12);
    waiting.set_margin_top(6);
    waiting.set_margin_bottom(6);
    waiting.append(&spinner);
    waiting.append(&cell_label(&tr("Reading the print history…")));
    let waiting_row = gtk::ListBoxRow::new();
    waiting_row.set_activatable(false);
    waiting_row.set_selectable(false);
    waiting_row.set_child(Some(&waiting));
    list.append(&waiting_row);

    let scroll = gtk::ScrolledWindow::new();
    scroll.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Automatic);
    scroll.set_vexpand(true);
    scroll.set_child(Some(&list));

    let close_button = gtk::Button::with_label(&tr("Close"));
    close_button.add_css_class("suggested-action");
    {
        let window = window.clone();
        close_button.connect_clicked(move |_| window.close());
    }
    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    actions.set_halign(gtk::Align::End);
    actions.append(&close_button);

    let root = gtk::Box::new(gtk::Orientation::Vertical, 10);
    root.set_margin_top(16);
    root.set_margin_bottom(16);
    root.set_margin_start(16);
    root.set_margin_end(16);
    root.append(&heading);
    root.append(&subtitle);
    root.append(&columns);
    root.append(&scroll);
    root.append(&actions);
    window.set_child(Some(&root));

    let (tx, rx) = mpsc::channel::<Result<Vec<HistoryEntry>, ()>>();
    let rx = Rc::new(RefCell::new(rx));
    let spawned = std::thread::Builder::new()
        .name("bigpdfview-print-history".into())
        .spawn(move || {
            let _ = tx.send(query_print_history(&backend, &printer));
        });
    if spawned.is_err() {
        fill_list(&list, Err(()));
    } else {
        let window_weak = window.downgrade();
        gtk::glib::timeout_add_local(Duration::from_millis(100), move || {
            let Some(window) = window_weak.upgrade() else {
                return gtk::glib::ControlFlow::Break;
            };
            if !window.is_visible() {
                return gtk::glib::ControlFlow::Break;
            }
            match rx.borrow().try_recv() {
                Ok(result) => {
                    fill_list(&list, result);
                    gtk::glib::ControlFlow::Break
                }
                Err(mpsc::TryRecvError::Empty) => gtk::glib::ControlFlow::Continue,
                Err(mpsc::TryRecvError::Disconnected) => {
                    fill_list(&list, Err(()));
                    gtk::glib::ControlFlow::Break
                }
            }
        });
    }
    window.present();
    close_button.grab_focus();
}
