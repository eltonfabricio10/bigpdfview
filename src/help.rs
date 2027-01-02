//! Menu Ajuda: atalhos do teclado e como usar. Os atalhos
//! configuráveis são lidos das configurações na hora de abrir a
//! janela — a lista mostra a tecla que a pessoa realmente usa,
//! não a padrão. O "como usar" é curto e prático, com o passo a
//! passo da impressão frente e verso manual, que é o objetivo do
//! programa.

use gtk4 as gtk;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::AdwDialogExt;

use crate::i18n::tr;
use crate::session::{current_app_settings, default_shortcuts};

fn help_dialog(
    parent: &adw::ApplicationWindow,
    title: &str,
    content: &gtk::Box,
    width: i32,
    height: i32,
) {
    let header = adw::HeaderBar::new();
    header.set_title_widget(Some(&gtk::Label::new(Some(title))));

    let clamp = adw::Clamp::new();
    clamp.set_maximum_size(560);
    clamp.set_tightening_threshold(420);
    clamp.set_child(Some(content));

    let scroll = gtk::ScrolledWindow::new();
    scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroll.set_child(Some(&clamp));

    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&scroll));

    let dialog = adw::Dialog::builder()
        .content_width(width)
        .content_height(height)
        .child(&toolbar)
        .build();
    dialog.present(Some(parent.upcast_ref::<gtk::Widget>()));
}

fn section_box(title: &str) -> gtk::Box {
    let label = gtk::Label::new(Some(title));
    label.set_xalign(0.0);
    label.add_css_class("heading");
    let section = gtk::Box::new(gtk::Orientation::Vertical, 6);
    section.append(&label);
    section
}

fn body_label(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_xalign(0.0);
    label.set_wrap(true);
    label
}

/// Nome legível da tecla gravada nas configurações ("PageDown"
/// vira "Page Down", "Plus" vira "+"). Pura, para testar.
pub(crate) fn pretty_shortcut(value: &str) -> String {
    value
        .split('+')
        .map(|fragment| match fragment.trim() {
            "PageDown" => "Page Down".to_string(),
            "PageUp" => "Page Up".to_string(),
            "Plus" => "+".to_string(),
            "Minus" => "−".to_string(),
            "Home" => "Home".to_string(),
            "End" => "End".to_string(),
            other => other.to_string(),
        })
        .collect::<Vec<_>>()
        .join(" + ")
}

fn shortcut_row(action: &str, keys: &str) -> gtk::Box {
    let action_label = gtk::Label::new(Some(action));
    action_label.set_xalign(0.0);
    action_label.set_hexpand(true);
    action_label.set_wrap(true);
    let keys_label = gtk::Label::new(Some(keys));
    keys_label.add_css_class("monospace");
    keys_label.add_css_class("dim-label");
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 16);
    row.append(&action_label);
    row.append(&keys_label);
    row
}

pub(crate) fn show_shortcuts_dialog(parent: &adw::ApplicationWindow) {
    let settings = current_app_settings();
    let defaults = default_shortcuts();
    let configured = |action: &str| -> String {
        let value = settings
            .shortcuts
            .get(action)
            .or_else(|| defaults.get(action))
            .cloned()
            .unwrap_or_default();
        pretty_shortcut(&value)
    };

    let content = gtk::Box::new(gtk::Orientation::Vertical, 18);
    content.set_margin_top(18);
    content.set_margin_bottom(18);
    content.set_margin_start(18);
    content.set_margin_end(18);

    let document = section_box(&tr("Document"));
    document.append(&shortcut_row(&tr("Open file"), &configured("open_file")));
    document.append(&shortcut_row(
        &tr("Open folder"),
        &configured("open_folder"),
    ));
    document.append(&shortcut_row(&tr("Print"), &configured("print")));
    document.append(&shortcut_row(&tr("Close tab"), "Ctrl + W"));
    content.append(&document);

    let navigation = section_box(&tr("Navigation"));
    navigation.append(&shortcut_row(&tr("Next page"), &configured("next_page")));
    navigation.append(&shortcut_row(
        &tr("Previous page"),
        &configured("previous_page"),
    ));
    navigation.append(&shortcut_row(&tr("First page"), &configured("first_page")));
    navigation.append(&shortcut_row(&tr("Last page"), &configured("last_page")));
    navigation.append(&shortcut_row(&tr("Scroll down"), "↓"));
    navigation.append(&shortcut_row(&tr("Scroll up"), "↑"));
    navigation.append(&shortcut_row(&tr("Scroll right"), "→"));
    navigation.append(&shortcut_row(&tr("Scroll left"), "←"));
    navigation.append(&shortcut_row(
        &tr("Favorite page"),
        &configured("set_bookmark"),
    ));
    navigation.append(&shortcut_row(
        &tr("Go to favorite"),
        &configured("go_to_bookmark"),
    ));
    content.append(&navigation);

    let view = section_box(&tr("Zoom and view"));
    view.append(&shortcut_row(&tr("Zoom +"), &configured("zoom_in")));
    view.append(&shortcut_row(&tr("Zoom -"), &configured("zoom_out")));
    view.append(&shortcut_row(&tr("Actual size"), "Ctrl + 0"));
    view.append(&shortcut_row(&tr("Fit to width"), &configured("fit_width")));
    view.append(&shortcut_row(&tr("Fit to page"), &configured("fit_page")));
    view.append(&shortcut_row(
        &tr("Rotate left"),
        &configured("rotate_left"),
    ));
    view.append(&shortcut_row(
        &tr("Rotate right"),
        &configured("rotate_right"),
    ));
    view.append(&shortcut_row(
        &tr("Mirror page"),
        &configured("mirror_page"),
    ));
    view.append(&shortcut_row(&tr("Zoom into region"), "Ctrl + drag"));
    view.append(&shortcut_row(
        &tr("Back from region zoom"),
        "Esc / Ctrl + click",
    ));
    content.append(&view);

    let tabs = section_box(&tr("Tabs"));
    tabs.append(&shortcut_row(&tr("Tabs"), &configured("tab_list")));
    tabs.append(&shortcut_row(&tr("Next tab"), "Ctrl + Tab"));
    tabs.append(&shortcut_row(&tr("Previous tab"), "Ctrl + Shift + Tab"));
    content.append(&tabs);

    let search = section_box(&tr("Search and text"));
    search.append(&shortcut_row(&tr("Search"), &configured("focus_search")));
    search.append(&shortcut_row(&tr("Next match"), "Enter / F3"));
    search.append(&shortcut_row(
        &tr("Previous match"),
        "Shift + Enter / Shift + F3",
    ));
    search.append(&shortcut_row(&tr("Copy text"), "Ctrl + C"));
    search.append(&shortcut_row(&tr("Mark text"), &configured("mark_text")));
    search.append(&shortcut_row(&tr("Undo mark"), "Ctrl + Z"));
    search.append(&shortcut_row(
        &tr("Copy page as image"),
        &configured("copy_page_image"),
    ));
    search.append(&shortcut_row(&tr("Select all"), "Ctrl + A"));
    search.append(&shortcut_row(&tr("Close search or menu"), "Esc"));
    content.append(&search);

    let note = body_label(&tr(
        "The shortcuts above follow your settings. You can change them in Settings, in the Keyboard shortcuts section.",
    ));
    note.add_css_class("dim-label");
    note.add_css_class("caption");
    content.append(&note);

    help_dialog(parent, &tr("Keyboard shortcuts"), &content, 520, 640);
}

pub(crate) fn show_how_to_use_dialog(parent: &adw::ApplicationWindow) {
    let content = gtk::Box::new(gtk::Orientation::Vertical, 18);
    content.set_margin_top(18);
    content.set_margin_bottom(18);
    content.set_margin_start(18);
    content.set_margin_end(18);

    let sections: [(String, String); 11] = [
        (
            tr("Opening documents"),
            tr("Open a PDF with the Open button, by dragging the file into the window, or from the recent documents on the empty screen. Each document opens in its own tab, and the program remembers the page, zoom and thumbnail bar width of each one."),
        ),
        (
            tr("Tabs and session"),
            tr("Switch tabs by clicking them, with Ctrl+Tab, or from the list of tabs at the end of the tab bar. The + after the last tab opens a new tab with the recent documents and the Open button; opening a PDF there fills that same tab, and an empty new tab is not saved. When you close the program, the open document tabs are saved and reopened next time, in the same order — you can turn this off in Settings."),
        ),
        (
            tr("Thumbnails"),
            tr("The thumbnail bar follows the document and clicking a thumbnail jumps to that page. Drag the divider to make the thumbnails bigger or smaller, and hide or show the bar whenever you want: the program respects your choice. You can also drag a thumbnail out of the window to drop a PDF with only that page."),
        ),
        (
            tr("Search, copy and text recognition"),
            tr("Press Ctrl+F to search the text. To copy, select the text with the mouse and press Ctrl+C; to print only the selected piece, use Print selection in the Selection menu; to hear it, use Read selection aloud in the same menu (Esc stops). If the PDF is a scanned image with no text, the program offers to recognize the text so you can search and copy it. Recognized text is remembered (Settings, Text recognition section), so reopening the document does not need to recognize it again."),
        ),
        (
            tr("Read aloud"),
            tr("Select text and choose Read selection aloud in the Selection menu. The first time, the program asks to download a natural voice (about 140 MB); nothing is downloaded without your yes, and there is no robotic voice. The voice language follows the interface and can be changed or removed in Settings, in the Read aloud section. Press Esc or use the menu again to stop."),
        ),
        (
            tr("Marking text"),
            tr("Click the brush in the toolbar and pick a color from the circles that open (or the rainbow circle for a custom color), then drag over the text to paint it like a highlighter. Right-drag with the brush erases; Esc leaves brush mode. Selecting a passage and pressing Ctrl+H (or Mark text in the right-click menu) also marks it, and marking a marked passage removes it. Marks live only in the program, never in the PDF: reopening the document shows them again, and printing comes out without them unless you turn on Print marks in the print dialog (off by default, only for that printing); copying comes out without them. The eraser button beside the brush removes every mark from the document, after asking. Ctrl+Z undoes the last marking action."),
        ),
        (
            tr("Notes"),
            tr("Right-click the page and choose Add note here: a balloon stays at that point with your text. Click the balloon to read, edit or delete the note. Notes live only in the program, never in the PDF: reopening the document shows them again, and printing comes out without them unless you turn on Print notes in the print dialog (off by default, only for that printing)."),
        ),
        (
            tr("Favorite pages"),
            tr("Press B (or use the Favorites menu) to favorite the current page; press it again on the same page to unfavorite. Each document keeps its own list of favorite pages. The Favorites menu shows the list: click a page to jump to it, or the x beside it to remove it. Shift+B jumps to the next favorite after the current page."),
        ),
        (
            tr("Printing"),
            tr("Press Ctrl+P and choose the printer and options. The preview shows exactly how the pages will come out. If you pick options the printer cannot do by itself, the program prepares the pages here and warns you before printing."),
        ),
        (
            tr("Booklet printing"),
            tr("To make a booklet you fold in half, turn on Booklet mode in the print dialog. It puts two pages on each side of a landscape sheet, already in fold order, and adds blank pages at the end when needed.\n1. Choose two-sided printing: automatic if your printer flips the sheet, or manual and flip the whole stack when the program asks.\n2. When it finishes, take the stack without shuffling it and fold it in half.\n3. The pages read in order, like a small book. Do a small test first (4 or 8 pages) to learn the flip direction of your printer."),
        ),
        (
            tr("Manual double-sided printing"),
            tr("If your printer does not print on both sides by itself, choose manual double-sided in the print dialog:\n1. The program prints the odd pages first.\n2. When it asks, take the printed stack and put it back in the printer tray, without shuffling the order.\n3. Confirm, and it prints the even pages on the back of each sheet.\nDo a small test first to learn which way your printer wants the stack."),
        ),
    ];
    for (title, body) in sections {
        let section = section_box(&title);
        section.append(&body_label(&body));
        content.append(&section);
    }

    help_dialog(parent, &tr("How to use"), &content, 560, 680);
}

#[cfg(test)]
mod tests {
    use super::pretty_shortcut;

    #[test]
    fn shortcut_names_read_like_keys() {
        assert_eq!(pretty_shortcut("Ctrl+Shift+L"), "Ctrl + Shift + L");
        assert_eq!(pretty_shortcut("PageDown"), "Page Down");
        assert_eq!(pretty_shortcut("Plus"), "+");
        assert_eq!(pretty_shortcut("Minus"), "−");
        assert_eq!(pretty_shortcut("Ctrl+O"), "Ctrl + O");
    }
}
