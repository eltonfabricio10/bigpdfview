use gtk4 as gtk;
use gtk4::prelude::*;
use libadwaita::prelude::{AdwDialogExt, AlertDialogExt};

use std::cell::RefCell;
use std::rc::Rc;

use crate::app::ViewerController;
use crate::i18n::{tr, trf};
use crate::session::AppSettings;

pub(crate) type MenuStyleApplier = Rc<dyn Fn(&str)>;

/// Toast sobre a janela de Configurações: erro de validação
/// imediata (atalho em conflito, tecla inválida) aparece onde a
/// pessoa está olhando, não num rótulo lá embaixo da janela —
/// apontamento de produto. O toast da janela principal não alcança
/// o diálogo modal, então o diálogo tem o overlay dele.
type SettingsToast = Rc<dyn Fn(&str)>;

thread_local! {
    /// Quem troca hambúrguer × barra de menu na janela principal,
    /// registrado ao construir a janela. Salvar as Configurações
    /// chama na hora, sem reiniciar o programa.
    static MENU_STYLE_APPLIER: RefCell<Option<MenuStyleApplier>> =
        const { RefCell::new(None) };
}

/// Cancelar um diálogo de arquivo não é erro: o GtkFileDialog
/// devolve DialogError::Dismissed (não o Cancelled do GIO, que o
/// código tratava antes — por isso o erro aparecia ao cancelar).
/// Quem chama usa isto para fechar em silêncio.
pub(crate) fn is_dialog_cancelled(error: &gtk::glib::Error) -> bool {
    error.matches(gtk::DialogError::Dismissed)
        || error.matches(gtk::DialogError::Cancelled)
        || error.matches(gtk::gio::IOErrorEnum::Cancelled)
}

pub(crate) fn register_menu_style_applier(applier: MenuStyleApplier) {
    MENU_STYLE_APPLIER.with(|slot| *slot.borrow_mut() = Some(applier));
}

fn apply_menu_style(style: &str) {
    MENU_STYLE_APPLIER.with(|slot| {
        if let Some(applier) = slot.borrow().as_ref() {
            applier(style);
        }
    });
}

/// Fecha uma janela de diálogo com Esc, como o antigo `gtk::Dialog`
/// fazia. Sem isso, Esc numa `gtk::Window` comum não faz nada.
pub(crate) fn close_on_escape(dialog: &gtk::Window) {
    let key_controller = gtk::EventControllerKey::new();
    let dialog_for_escape = dialog.clone();
    key_controller.connect_key_pressed(move |_, keyval, _, _| {
        if keyval == gtk::gdk::Key::Escape {
            dialog_for_escape.close();
            gtk::glib::Propagation::Stop
        } else {
            gtk::glib::Propagation::Proceed
        }
    });
    dialog.add_controller(key_controller);
}

/// Enter num campo confirma o diálogo (clica o botão principal),
/// como já acontecia na busca e na senha.
pub(crate) fn activate_on_enter(widget: &impl IsA<gtk::Widget>, button: &gtk::Button) {
    let key_controller = gtk::EventControllerKey::new();
    let button = button.clone();
    key_controller.connect_key_pressed(move |_, keyval, _, _| {
        if keyval == gtk::gdk::Key::Return || keyval == gtk::gdk::Key::KP_Enter {
            button.emit_clicked();
            gtk::glib::Propagation::Stop
        } else {
            gtk::glib::Propagation::Proceed
        }
    });
    widget.add_controller(key_controller);
}

/// Erro que bloqueia o usuário (não abriu, não imprimiu) em diálogo
/// modal, em português claro. Antes, esses erros iam só para a barra
/// de status — que nem existe sem documento — e o usuário via um
/// programa vazio sem explicação.
pub(crate) fn show_error_dialog(parent: &impl IsA<gtk::Widget>, heading: &str, body: &str) {
    // Só a frase simples: detalhe de bastidor não vai para a
    // tela de quem só quer ler e imprimir.
    let dialog = libadwaita::AlertDialog::builder()
        .heading(heading)
        .body(body)
        .build();
    dialog.add_response("ok", &tr("Got it"));
    dialog.set_default_response(Some("ok"));
    dialog.set_close_response("ok");
    dialog.present(Some(parent));
}

/// The About window (B51/F17): the old "Sobre" only wrote a line in
/// the status bar. This is a real dialog and needs no document open,
/// so the Help menu can show it even with no tab.
/// Página de problemas do repositório: destino do "Relatar
/// problema" do Sobre (a URL contém o dono, como a do PKGBUILD).
const ISSUES_URL: &str = "https://github.com/eltonfabricio10/bigpdfview/issues";

/// Infraestrutura que o programa realmente usa, para a página
/// Details do Sobre (como no qpdfview): versão real detectada
/// em tempo de execução onde a biblioteca expõe; CUPS é comando
/// externo sem versão barata de detectar, então vai nomeado sem
/// número inventado. Nada de PS/DjVu: fora de escopo.
fn infrastructure_lines() -> String {
    let poppler_version = poppler::version()
        .map(|version| version.to_string())
        .unwrap_or_default();
    let pdf_line = if poppler_version.is_empty() {
        tr("PDF: Poppler")
    } else {
        trf("PDF: Poppler {version}", &[("version", poppler_version)])
    };
    format!(
        "{pdf_line}\n{}\n{}",
        tr("Printing: CUPS"),
        trf(
            "Interface: GTK {gtk}, libadwaita {adwaita}",
            &[
                (
                    "gtk",
                    format!(
                        "{}.{}.{}",
                        gtk::major_version(),
                        gtk::minor_version(),
                        gtk::micro_version()
                    ),
                ),
                (
                    "adwaita",
                    format!(
                        "{}.{}.{}",
                        libadwaita::major_version(),
                        libadwaita::minor_version(),
                        libadwaita::micro_version()
                    ),
                ),
            ],
        )
    )
}

pub(crate) fn show_about_dialog(parent: &libadwaita::ApplicationWindow) {
    let dialog = libadwaita::AboutDialog::builder()
        .application_name("BigPDFView")
        .application_icon("io.bigpdfview.BigPDFView")
        .version(env!("CARGO_PKG_VERSION"))
        .developer_name("Elton Fabrício")
        .license_type(gtk::License::Gpl20)
        .comments(format!(
            "{} {}",
            tr("Lightweight PDF viewer with excellent printing support, fast rendering and text copying. License: GPL-2.0-or-later."),
            infrastructure_lines().replace('\n', " · ")
        ))
        .debug_info(infrastructure_lines())
        .build();
    dialog.add_link(&tr("Report a problem"), ISSUES_URL);
    // Link externo segue a regra do programa: mostra o endereço
    // e só abre o navegador com o sim da pessoa.
    let weak_dialog = dialog.downgrade();
    let weak_parent = parent.downgrade();
    dialog.connect_activate_link(move |_, uri| {
        if let (Some(dialog), Some(parent)) = (weak_dialog.upgrade(), weak_parent.upgrade()) {
            confirm_report_problem(&dialog, &parent, uri.to_string());
        }
        true
    });
    dialog.present(Some(parent.upcast_ref::<gtk::Widget>()));
}

/// Confirmação antes de abrir a página de problemas, igual à
/// dos links externos do documento; falha ao abrir vira erro
/// claro sobre o próprio Sobre.
fn confirm_report_problem(
    about: &libadwaita::AboutDialog,
    parent: &libadwaita::ApplicationWindow,
    uri: String,
) {
    let dialog = libadwaita::AlertDialog::builder()
        .heading(tr("Open address?"))
        .body(trf("This link leads outside the document:\n\n{uri}\n\nOpen it in the browser (or e-mail program)?", &[("uri", uri.clone())]))
        .build();
    dialog.add_response("cancel", &tr("Cancel"));
    dialog.add_response("open", &tr("Open address"));
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    let weak_about = about.downgrade();
    let weak_parent = parent.downgrade();
    dialog.connect_response(None, move |_, response| {
        if response != "open" {
            return;
        }
        // Mesmo diagnóstico opt-in dos links do documento:
        // registra o pedido sem abrir navegador de verdade.
        if let Ok(log_path) = std::env::var("BIGPDFVIEW_DEBUG_URI_LOG") {
            use std::io::Write;
            if let Ok(mut file) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&log_path)
            {
                let _ = writeln!(file, "{uri}");
            }
            return;
        }
        let launcher = gtk::UriLauncher::new(&uri);
        let parent = weak_parent.upgrade();
        let weak_about = weak_about.clone();
        launcher.launch(
            parent.as_ref(),
            None::<&gtk::gio::Cancellable>,
            move |result| {
                if let Err(error) = result {
                    if let Some(about) = weak_about.upgrade() {
                        show_error_dialog(
                            about.upcast_ref::<gtk::Widget>(),
                            &tr("Could not open the address"),
                            &trf(
                                "The system could not open the address: {error}",
                                &[("error", error.to_string())],
                            ),
                        );
                    }
                }
            },
        );
    });
    dialog.present(Some(about.upcast_ref::<gtk::Widget>()));
}

pub(crate) fn normalized_shortcut(value: &str) -> Option<String> {
    let fragments = value
        .split('+')
        .map(str::trim)
        .filter(|fragment| !fragment.is_empty())
        .map(|fragment| fragment.to_ascii_lowercase().replace(['_', '-', ' '], ""))
        .collect::<Vec<_>>();
    let key_owned = match fragments.last()?.as_str() {
        // "Enter" é o nome que a pessoa digita; o keysym é Return.
        "enter" => "return".to_string(),
        other => other.to_string(),
    };
    let key = &key_owned;
    // Esc fecha busca/diálogos e Tab navega entre controles:
    // como atalho de ação brigariam com o sistema da janela.
    if matches!(key.as_str(), "escape" | "tab") {
        return None;
    }
    let valid_key = key.len() == 1 && key.as_bytes()[0].is_ascii_alphanumeric()
        || matches!(
            key.as_str(),
            "space"
                | "pagedown"
                | "pageup"
                | "home"
                | "end"
                | "plus"
                | "minus"
                | "kpadd"
                | "kpsubtract"
                | "left"
                | "right"
                | "up"
                | "down"
                | "return"
                | "backspace"
                | "delete"
                | "insert"
        )
        || key
            .strip_prefix('f')
            .and_then(|number| number.parse::<u8>().ok())
            .is_some_and(|number| (1..=35).contains(&number));
    if !valid_key {
        return None;
    }

    let mut modifiers = Vec::new();
    for modifier in fragments.iter().take(fragments.len().saturating_sub(1)) {
        let canonical = match modifier.as_str() {
            "ctrl" | "control" => "ctrl",
            "alt" => "alt",
            "shift" => "shift",
            "meta" | "cmd" => "meta",
            "super" => "super",
            "hyper" => "hyper",
            _ => return None,
        };
        if modifiers.contains(&canonical) {
            return None;
        }
        modifiers.push(canonical);
    }
    // O Shift do "+" já faz parte da tecla: "Shift+Plus" e "Plus"
    // são a mesma combinação (antes a primeira nunca disparava).
    if key == "plus" {
        modifiers.retain(|modifier| *modifier != "shift");
    }
    modifiers.sort_unstable();
    modifiers.push(key);
    Some(modifiers.join("+"))
}

/// Tamanho do diálogo de propriedades: largura sensata e altura
/// estimada pelas linhas (valor longo quebra e pede mais), com
/// teto proporcional à janela mãe. Pura, para testar sem GUI.
pub(crate) fn properties_dialog_size(
    parent_width: i32,
    parent_height: i32,
    properties: &[(String, String)],
) -> (i32, i32) {
    let width = if parent_width > 0 {
        (parent_width - 40).clamp(360, 560)
    } else {
        560
    };
    // Cada linha: base + linhas extras do valor quebrado (~45
    // caracteres por linha na largura do diálogo), com teto por
    // linha para um valor enorme não esticar o diálogo inteiro —
    // o resto rola.
    let rows_height: i32 = properties
        .iter()
        .map(|(_, value)| {
            let extra_lines = (value.chars().count() / 45).min(3) as i32;
            30 + extra_lines * 18
        })
        .sum();
    // Margens, espaçamentos e botão Fechar.
    let wanted = rows_height + 96;
    let height_cap = if parent_height > 0 {
        (parent_height - 64).clamp(280, 640)
    } else {
        640
    };
    (width, wanted.clamp(280, height_cap))
}

pub(crate) fn build_document_properties_dialog(
    parent: &impl IsA<gtk::Window>,
    properties: &[(String, String)],
) -> gtk::Window {
    let dialog = gtk::Window::new();
    dialog.set_title(Some(&tr("Properties")));
    dialog.set_transient_for(Some(parent));
    dialog.set_modal(true);
    // Altura compacta, proporcional às linhas: todas as 10 linhas
    // cabem sem o diálogo ficar gigante para poucos campos; teto
    // pela janela mãe, e o que passar disso rola na área de linhas
    // com o botão Fechar sempre visível.
    let (dialog_width, dialog_height) = properties_dialog_size(
        parent.as_ref().width(),
        parent.as_ref().height(),
        properties,
    );
    dialog.set_default_size(dialog_width, dialog_height);
    close_on_escape(&dialog);

    let content = gtk::Box::new(gtk::Orientation::Vertical, 8);
    content.set_margin_top(12);
    content.set_margin_start(12);
    content.set_margin_end(12);
    content.set_margin_bottom(12);

    let rows = gtk::Grid::new();
    rows.set_row_spacing(8);
    rows.set_column_spacing(16);
    rows.set_column_homogeneous(false);
    for (index, (name, value)) in properties.iter().enumerate() {
        let name_label = gtk::Label::new(Some(name));
        name_label.set_xalign(0.0);
        name_label.set_yalign(0.0);
        name_label.set_wrap(true);
        name_label.add_css_class("dim-label");
        let value_label = gtk::Label::new(Some(value));
        value_label.set_xalign(0.0);
        value_label.set_yalign(0.0);
        value_label.set_selectable(true);
        value_label.set_wrap(true);
        // Valor sem espaços (caminho, URL, hash) quebra no meio em
        // vez de estourar a largura e ficar cortado.
        value_label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        value_label.set_hexpand(true);
        rows.attach(&name_label, 0, index as i32, 1, 1);
        rows.attach(&value_label, 1, index as i32, 1, 1);
    }
    // B41: long metadata (title, author, producer, path, …) overflowed
    // the fixed-size window with no way to scroll to it. Only the rows
    // scroll; the close button stays visible.
    let scrolled = gtk::ScrolledWindow::new();
    scrolled.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scrolled.set_vexpand(true);
    scrolled.set_hexpand(true);
    scrolled.set_child(Some(&rows));
    content.append(&scrolled);

    let close_button = gtk::Button::with_label(&tr("Close"));
    let dialog_for_close = dialog.clone();
    close_button.connect_clicked(move |_| {
        dialog_for_close.close();
    });
    content.append(&close_button);
    dialog.set_default_widget(Some(&close_button));
    dialog.set_child(Some(&content));
    // O primeiro valor copiável receberia o foco ao abrir e o
    // GtkLabel selecionaria o texto inteiro sozinho (relato do
    // usuário). O foco inicial fica no Fechar — posto no `map`,
    // porque antes de o diálogo aparecer o GTK devolve o foco
    // ao primeiro selecionável. Selecionar/copiar um valor
    // continua sendo gesto manual da pessoa.
    let close_for_focus = close_button.clone();
    let scrolled_for_top = scrolled.clone();
    dialog.connect_map(move |_| {
        close_for_focus.grab_focus();
        // O foco no Fechar fazia a área de linhas rolar até o
        // fim, escondendo os primeiros campos ao abrir.
        scrolled_for_top.vadjustment().set_value(0.0);
    });
    dialog
}
pub(crate) fn build_settings_dialog(
    parent: &impl IsA<gtk::Window>,
    settings: AppSettings,
    // B4: `None` when no tab is open — saving to the file is still
    // useful, and the next document opened reads the new settings.
    controller: Option<std::rc::Rc<ViewerController>>,
    // Chamado depois de salvar (ex.: reconstruir os recentes da
    // tela inicial com a nova quantidade, sem reiniciar).
    on_saved: std::rc::Rc<dyn Fn()>,
) -> gtk::Window {
    let dialog = gtk::Window::new();
    dialog.set_title(Some(&tr("Preferences")));
    dialog.set_transient_for(Some(parent));
    dialog.set_modal(true);
    let (max_width, max_height) = parent
        .as_ref()
        .surface()
        .and_then(|surface| {
            surface
                .display()
                .monitor_at_surface(&surface)
                .map(|monitor| monitor.geometry())
        })
        .map(|geometry| {
            (
                (geometry.width() - 48).max(360),
                (geometry.height() - 48).max(320),
            )
        })
        .unwrap_or((960, 760));
    dialog.set_default_size(560.min(max_width), 580.min(max_height));
    close_on_escape(&dialog);

    let content = gtk::Box::new(gtk::Orientation::Vertical, 16);
    content.set_margin_top(18);
    content.set_margin_start(18);
    content.set_margin_end(18);
    content.set_margin_bottom(18);

    let title = gtk::Label::new(Some(&tr("Settings")));
    title.set_xalign(0.0);
    title.set_markup(&format!("<b>{}</b>", tr("Settings")));
    content.append(&title);

    let toast_overlay = libadwaita::ToastOverlay::new();
    let show_toast: SettingsToast = Rc::new({
        let toast_overlay = toast_overlay.clone();
        move |message: &str| {
            // Mais tempo que o padrão: a mensagem nomeia o
            // conflito e a pessoa precisa ler antes de sumir.
            toast_overlay.add_toast(
                libadwaita::Toast::builder()
                    .title(message)
                    .timeout(6)
                    .build(),
            );
        }
    });

    let settings_sections = gtk::Box::new(gtk::Orientation::Vertical, 18);

    let view = build_view_section(&settings, &show_toast);
    settings_sections.append(&view.section);
    let ocr = crate::ocr_prefs::build_ocr_section(&settings, &show_toast);
    settings_sections.append(&ocr.section);
    let voice = crate::voice_prefs::build_voice_section(&settings, &show_toast);
    settings_sections.append(&voice.section);
    let shortcuts = build_shortcuts_section(&settings, &show_toast);
    settings_sections.append(&shortcuts.section);
    let layout_combo = view.layout_combo.clone();
    let layout_ids = view.layout_ids;
    let zoom_mode_combo = view.zoom_mode_combo.clone();
    let zoom_mode_ids = view.zoom_mode_ids;
    let theme_combo = view.theme_combo.clone();
    let theme_ids = view.theme_ids;
    let menu_combo = view.menu_combo.clone();
    let menu_ids = view.menu_ids;
    let thumbnail_combo = view.thumbnail_combo.clone();
    let thumbnail_ids = view.thumbnail_ids;
    let resume_switch = view.resume_switch.clone();
    let recents_spin = view.recents_spin.clone();
    let page_cache_switch = view.page_cache_switch.clone();
    let shortcut_buttons = shortcuts.buttons.clone();
    let shortcut_values = shortcuts.values.clone();
    let shortcut_actions = shortcuts.actions;
    content.append(&settings_sections);

    let actions_row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    actions_row.set_halign(gtk::Align::End);
    actions_row.set_margin_top(6);
    actions_row.set_margin_bottom(16);
    actions_row.set_margin_start(18);
    actions_row.set_margin_end(18);
    let cancel_button = gtk::Button::with_label(&tr("Cancel"));
    let save_button = gtk::Button::with_label(&tr("Save"));
    save_button.add_css_class("suggested-action");
    actions_row.append(&cancel_button);
    actions_row.append(&save_button);
    let dialog_for_cancel = dialog.clone();
    let save_ctx = SettingsSave {
        dialog: dialog.clone(),
        controller: controller.clone(),
        settings: settings.clone(),
        shortcut_buttons: shortcut_buttons.clone(),
        shortcut_values: shortcut_values.clone(),
        shortcut_actions,
        layout_combo: layout_combo.clone(),
        layout_ids,
        zoom_mode_combo: zoom_mode_combo.clone(),
        zoom_mode_ids,
        theme_combo: theme_combo.clone(),
        theme_ids,
        menu_combo: menu_combo.clone(),
        menu_ids,
        thumbnail_combo: thumbnail_combo.clone(),
        thumbnail_ids,
        ocr_combo: ocr.combo.clone(),
        ocr_ids: ocr.ids.clone(),
        ocr_cache_switch: ocr.cache_switch.clone(),
        voice_combo: voice.combo.clone(),
        voice_ids: voice.ids.clone(),
        resume_switch: resume_switch.clone(),
        recents_spin: recents_spin.clone(),
        page_cache_switch: page_cache_switch.clone(),
        on_saved: on_saved.clone(),
        show_toast: show_toast.clone(),
    };
    save_button.connect_clicked(move |_| save_settings(&save_ctx));

    cancel_button.connect_clicked(move |_| {
        dialog_for_cancel.close();
    });

    let scrolled = gtk::ScrolledWindow::new();
    scrolled.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scrolled.set_vexpand(true);
    scrolled.set_hexpand(true);
    scrolled.set_child(Some(&content));

    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    root.append(&scrolled);
    root.append(&actions_row);

    toast_overlay.set_child(Some(&root));
    dialog.set_child(Some(&toast_overlay));
    dialog
}

/// Tudo que o botão Salvar precisa ler/aplicar.
struct SettingsSave {
    dialog: gtk::Window,
    controller: Option<Rc<ViewerController>>,
    settings: AppSettings,
    shortcut_buttons: Vec<gtk::Button>,
    shortcut_values: Rc<RefCell<Vec<String>>>,
    shortcut_actions: [(&'static str, String); 20],
    layout_combo: gtk::DropDown,
    layout_ids: [&'static str; 3],
    zoom_mode_combo: gtk::DropDown,
    zoom_mode_ids: [&'static str; 3],
    theme_combo: gtk::DropDown,
    theme_ids: [&'static str; 3],
    menu_combo: gtk::DropDown,
    menu_ids: [&'static str; 2],
    thumbnail_combo: gtk::DropDown,
    thumbnail_ids: [&'static str; 3],
    ocr_combo: gtk::DropDown,
    ocr_ids: Vec<String>,
    ocr_cache_switch: gtk::Switch,
    voice_combo: gtk::DropDown,
    voice_ids: Vec<String>,
    resume_switch: gtk::Switch,
    recents_spin: gtk::SpinButton,
    page_cache_switch: gtk::Switch,
    on_saved: Rc<dyn Fn()>,
    show_toast: SettingsToast,
}

/// Valida atalhos/zoom, grava e aplica as configurações.
fn save_settings(ctx: &SettingsSave) {
    let dialog = ctx.dialog.clone();
    let controller_for_save = ctx.controller.clone();
    let settings_for_save = ctx.settings.clone();
    let shortcut_buttons_for_save = ctx.shortcut_buttons.clone();
    let shortcut_values_for_save = ctx.shortcut_values.clone();
    let layout_combo_for_save = ctx.layout_combo.clone();
    let zoom_mode_combo_for_save = ctx.zoom_mode_combo.clone();
    let zoom_mode_ids_for_save = ctx.zoom_mode_ids;
    let theme_combo_for_save = ctx.theme_combo.clone();
    let menu_combo_for_save = ctx.menu_combo.clone();
    let thumbnail_combo_for_save = ctx.thumbnail_combo.clone();
    let ocr_combo_for_save = ctx.ocr_combo.clone();
    let ocr_ids_for_save = ctx.ocr_ids.clone();
    let ocr_cache_switch_for_save = ctx.ocr_cache_switch.clone();
    let voice_combo_for_save = ctx.voice_combo.clone();
    let voice_ids_for_save = ctx.voice_ids.clone();
    let resume_switch_for_save = ctx.resume_switch.clone();
    let recents_spin_for_save = ctx.recents_spin.clone();
    let page_cache_switch_for_save = ctx.page_cache_switch.clone();
    let on_saved_for_save = ctx.on_saved.clone();
    let show_toast_for_save = ctx.show_toast.clone();
    let layout_ids_for_save = ctx.layout_ids;
    let theme_ids_for_save = ctx.theme_ids;
    let menu_ids_for_save = ctx.menu_ids;
    let thumbnail_ids_for_save = ctx.thumbnail_ids;
    let shortcut_actions = ctx.shortcut_actions.clone();
    let mut normalized_shortcuts = std::collections::HashSet::new();
    let mut shortcut_values = Vec::with_capacity(shortcut_actions.len());
    for (index, value) in shortcut_values_for_save.borrow().iter().enumerate() {
        let entry = &shortcut_buttons_for_save[index];
        let value = value.trim().to_string();
        let Some(normalized) = normalized_shortcut(&value) else {
            show_toast_for_save(&tr(
                "Use a valid key, such as Ctrl+O, PageDown or Home. Esc and Tab are reserved (close and move between controls).",
            ));
            entry.grab_focus();
            return;
        };
        if normalized == "ctrl+c" || normalized == "ctrl+a" {
            show_toast_for_save(&tr(
                "Ctrl+C and Ctrl+A are fixed (copy and select all) and cannot be used by another action.",
            ));
            entry.grab_focus();
            return;
        }
        if !normalized_shortcuts.insert(normalized) {
            show_toast_for_save(&tr("Each action must have a different key combination."));
            entry.grab_focus();
            return;
        }
        shortcut_values.push(value);
    }

    let mut next_settings = settings_for_save.clone();
    let selected_layout_index = layout_combo_for_save.selected() as usize;
    next_settings.default_layout = layout_ids_for_save
        .get(selected_layout_index)
        .copied()
        .unwrap_or("single")
        .to_string();
    let selected_zoom_mode_index = zoom_mode_combo_for_save.selected() as usize;
    next_settings.default_zoom_mode = zoom_mode_ids_for_save
        .get(selected_zoom_mode_index)
        .copied()
        .unwrap_or("fit-page")
        .to_string();
    let selected_thumbnail_index = thumbnail_combo_for_save.selected() as usize;
    next_settings.thumbnail_size = thumbnail_ids_for_save
        .get(selected_thumbnail_index)
        .copied()
        .unwrap_or("medium")
        .to_string();
    let selected_theme_index = theme_combo_for_save.selected() as usize;
    next_settings.theme = theme_ids_for_save
        .get(selected_theme_index)
        .copied()
        .unwrap_or("system")
        .to_string();
    let selected_menu_index = menu_combo_for_save.selected() as usize;
    next_settings.menu_style = menu_ids_for_save
        .get(selected_menu_index)
        .copied()
        .unwrap_or("hamburger")
        .to_string();
    next_settings.ocr_language = ocr_ids_for_save
        .get(ocr_combo_for_save.selected() as usize)
        .map(|value| crate::ocr_language::normalize(value))
        .unwrap_or_else(|| "auto".to_string());
    next_settings.ocr_cache_enabled = ocr_cache_switch_for_save.is_active();
    next_settings.page_cache_enabled = page_cache_switch_for_save.is_active();
    next_settings.speech_voice = voice_ids_for_save
        .get(voice_combo_for_save.selected() as usize)
        .map(|value| crate::voice::normalize_choice(value))
        .unwrap_or_else(|| "auto".to_string());
    next_settings.recent_limit = crate::session::normalize_recent_limit(
        recents_spin_for_save.value_as_int().max(0) as usize,
    );
    for ((action, _), value) in shortcut_actions.iter().zip(shortcut_values) {
        next_settings.shortcuts.insert((*action).to_string(), value);
    }
    // Persiste e troca a cópia em memória (dono único) juntas;
    // sem HOME, recusa em vez de gravar em "./.local/..." (B55).
    if let Err(error) = crate::session::save_current_app_settings(&next_settings) {
        show_toast_for_save(&trf(
            "Could not save the settings: {error}",
            &[("error", error.to_string())],
        ));
        return;
    }
    if let Err(error) =
        crate::session::remember_resume_last_document(resume_switch_for_save.is_active())
    {
        show_toast_for_save(&trf(
            "The settings were saved, but the option to reopen the last session was not: {error}",
            &[("error", error.to_string())],
        ));
        return;
    }
    // Troca hambúrguer × barra de menu na hora, sem reiniciar.
    apply_menu_style(&next_settings.menu_style);
    if let Some(controller) = controller_for_save.clone() {
        // Aplica em todas as abas, não só na ativa.
        controller.apply_app_settings(&next_settings);
        // Layout padrão mudou: aplica já nas abas abertas. A
        // memória por documento continua valendo para página,
        // zoom e rotação; o modo de exibição segue a preferência
        // quando ela é alterada.
        if settings_for_save.default_layout != next_settings.default_layout {
            controller.apply_layout_to_all_tabs(crate::viewer_state::LayoutMode::from_str(
                &next_settings.default_layout,
            ));
        }
        if settings_for_save.default_zoom_mode != next_settings.default_zoom_mode {
            controller.apply_zoom_mode_to_all_tabs(crate::viewer_state::ZoomMode::from_str(
                &next_settings.default_zoom_mode,
            ));
        }
        controller.show_status(&tr("Settings saved and applied."));
    } else {
        crate::app::apply_theme(&next_settings.theme);
    }
    on_saved_for_save();
    dialog.close();
}

/// Controles da seção de visualização.
struct ViewSection {
    section: gtk::Frame,
    layout_combo: gtk::DropDown,
    layout_ids: [&'static str; 3],
    zoom_mode_combo: gtk::DropDown,
    zoom_mode_ids: [&'static str; 3],
    theme_combo: gtk::DropDown,
    theme_ids: [&'static str; 3],
    menu_combo: gtk::DropDown,
    menu_ids: [&'static str; 2],
    thumbnail_combo: gtk::DropDown,
    thumbnail_ids: [&'static str; 3],
    resume_switch: gtk::Switch,
    recents_spin: gtk::SpinButton,
    page_cache_switch: gtk::Switch,
}

/// Seção "Visualização do documento": layout, tema, menu,
/// miniaturas, reabrir último, recentes e incremento do zoom.
fn build_view_section(settings: &AppSettings, show_toast: &SettingsToast) -> ViewSection {
    let view_section = crate::ui_helpers::section_frame(&tr("Document view"));
    let view_options = gtk::Box::new(gtk::Orientation::Vertical, 14);
    view_options.set_margin_top(16);
    view_options.set_margin_bottom(16);
    view_options.set_margin_start(16);
    view_options.set_margin_end(16);

    let layout_row = gtk::Box::new(gtk::Orientation::Horizontal, 16);
    let layout_label = gtk::Label::new(Some(&tr("Default layout:")));
    layout_label.set_width_chars(30);
    layout_label.set_xalign(0.0);
    let layout_ids = ["single", "continuous", "two-page"];
    let layout_labels = [tr("Single page"), tr("Continuous"), tr("Two pages")];
    let layout_model =
        gtk::StringList::new(&layout_labels.iter().map(String::as_str).collect::<Vec<_>>());
    let layout_combo = gtk::DropDown::new(Some(layout_model.clone()), None::<gtk::Expression>);
    layout_combo.set_selected(
        layout_ids
            .iter()
            .position(|layout| *layout == settings.default_layout)
            .unwrap_or(0) as u32,
    );
    layout_row.append(&layout_label);
    layout_row.append(&layout_combo);
    view_options.append(&layout_row);

    let zoom_mode_row = gtk::Box::new(gtk::Orientation::Horizontal, 16);
    let zoom_mode_label = gtk::Label::new(Some(&tr("Default fit:")));
    zoom_mode_label.set_width_chars(30);
    zoom_mode_label.set_xalign(0.0);
    let zoom_mode_ids = ["fit-page", "fit-width", "manual"];
    let zoom_mode_labels = [tr("Whole page"), tr("Page width"), tr("Actual size (100%)")];
    let zoom_mode_model = gtk::StringList::new(
        &zoom_mode_labels
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
    );
    let zoom_mode_combo =
        gtk::DropDown::new(Some(zoom_mode_model.clone()), None::<gtk::Expression>);
    zoom_mode_combo.set_selected(
        zoom_mode_ids
            .iter()
            .position(|mode| {
                *mode == crate::session::normalize_zoom_mode(&settings.default_zoom_mode)
            })
            .unwrap_or(0) as u32,
    );
    zoom_mode_row.append(&zoom_mode_label);
    zoom_mode_row.append(&zoom_mode_combo);
    view_options.append(&zoom_mode_row);

    // B40: theme choice (the old code forced dark with no option).
    let theme_row = gtk::Box::new(gtk::Orientation::Horizontal, 16);
    let theme_label = gtk::Label::new(Some(&tr("Theme:")));
    theme_label.set_width_chars(30);
    theme_label.set_xalign(0.0);
    let theme_ids = ["system", "light", "dark"];
    let theme_labels = [tr("Follow the system"), tr("Light"), tr("Dark")];
    let theme_model =
        gtk::StringList::new(&theme_labels.iter().map(String::as_str).collect::<Vec<_>>());
    let theme_combo = gtk::DropDown::new(Some(theme_model.clone()), None::<gtk::Expression>);
    theme_combo.set_selected(
        theme_ids
            .iter()
            .position(|theme| *theme == crate::session::normalize_theme(&settings.theme))
            .unwrap_or(0) as u32,
    );
    theme_row.append(&theme_label);
    theme_row.append(&theme_combo);
    view_options.append(&theme_row);

    let menu_row = gtk::Box::new(gtk::Orientation::Horizontal, 16);
    let menu_label = gtk::Label::new(Some(&tr("Program menu:")));
    menu_label.set_width_chars(30);
    menu_label.set_xalign(0.0);
    let menu_ids = ["hamburger", "menubar"];
    let menu_labels = [tr("Hamburger menu"), tr("Classic menu bar")];
    let menu_model =
        gtk::StringList::new(&menu_labels.iter().map(String::as_str).collect::<Vec<_>>());
    let menu_combo = gtk::DropDown::new(Some(menu_model.clone()), None::<gtk::Expression>);
    menu_combo.set_selected(
        menu_ids
            .iter()
            .position(|style| *style == crate::session::normalize_menu_style(&settings.menu_style))
            .unwrap_or(0) as u32,
    );
    menu_row.append(&menu_label);
    menu_row.append(&menu_combo);
    view_options.append(&menu_row);

    let thumbnail_row = gtk::Box::new(gtk::Orientation::Horizontal, 16);
    let thumbnail_label = gtk::Label::new(Some(&tr("Thumbnail size:")));
    thumbnail_label.set_width_chars(30);
    thumbnail_label.set_xalign(0.0);
    let thumbnail_ids = ["small", "medium", "large"];
    let thumbnail_labels = [tr("Small"), tr("Medium"), tr("Large")];
    let thumbnail_model = gtk::StringList::new(
        &thumbnail_labels
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
    );
    let thumbnail_combo =
        gtk::DropDown::new(Some(thumbnail_model.clone()), None::<gtk::Expression>);
    thumbnail_combo.set_selected(
        thumbnail_ids
            .iter()
            .position(|size| {
                *size == crate::session::normalize_thumbnail_size(&settings.thumbnail_size)
            })
            .unwrap_or(1) as u32,
    );
    thumbnail_row.append(&thumbnail_label);
    thumbnail_row.append(&thumbnail_combo);
    view_options.append(&thumbnail_row);

    let resume_row = gtk::Box::new(gtk::Orientation::Horizontal, 16);
    let resume_label = gtk::Label::new(Some(&tr("Reopen last session")));
    resume_label.set_xalign(0.0);
    resume_label.set_hexpand(true);
    let resume_switch = gtk::Switch::new();
    resume_switch.set_active(crate::session::should_resume_last_document());
    resume_row.append(&resume_label);
    resume_row.append(&resume_switch);
    view_options.append(&resume_row);

    let recents_row = gtk::Box::new(gtk::Orientation::Horizontal, 16);
    let recents_label = gtk::Label::new(Some(&tr("Recent on home screen:")));
    recents_label.set_xalign(0.0);
    recents_label.set_hexpand(true);
    let recents_spin = gtk::SpinButton::with_range(
        crate::session::MIN_RECENT_LIMIT as f64,
        crate::session::MAX_RECENT_LIMIT as f64,
        1.0,
    );
    recents_spin.set_value(crate::session::normalize_recent_limit(settings.recent_limit) as f64);
    recents_spin.set_tooltip_text(Some(&tr(
        "How many recent documents appear on the home screen (default: 50).",
    )));
    recents_row.append(&recents_label);
    recents_row.append(&recents_spin);
    view_options.append(&recents_row);

    // Página lembrada em disco: reabrir mostra na hora, sem
    // decodificar a imagem da capa de novo. Desligar não apaga
    // o que já está guardado — limpar é botão próprio.
    let page_cache_row = gtk::Box::new(gtk::Orientation::Horizontal, 16);
    let page_cache_label = gtk::Label::new(Some(&tr("Remember last page shown")));
    page_cache_label.set_xalign(0.0);
    page_cache_label.set_hexpand(true);
    let page_cache_switch = gtk::Switch::new();
    page_cache_switch.set_active(settings.page_cache_enabled);
    page_cache_switch.set_valign(gtk::Align::Center);
    page_cache_row.append(&page_cache_label);
    page_cache_row.append(&page_cache_switch);
    view_options.append(&page_cache_row);

    let page_cache_hint = gtk::Label::new(Some(&tr(
        "The last page shown is remembered in the program folder, so reopening a document shows it right away. Password-protected documents and documents that forbid copying are never remembered.",
    )));
    page_cache_hint.set_xalign(0.0);
    page_cache_hint.set_wrap(true);
    page_cache_hint.add_css_class("dim-label");
    view_options.append(&page_cache_hint);

    let page_cache_size_row = gtk::Box::new(gtk::Orientation::Horizontal, 16);
    let page_cache_size_label = gtk::Label::new(None);
    page_cache_size_label.set_xalign(0.0);
    page_cache_size_label.set_hexpand(true);
    let refresh_page_cache_size = {
        let label = page_cache_size_label.clone();
        move || {
            let bytes = crate::page_cache::cache_dir()
                .map(|dir| crate::page_cache::total_size(&dir))
                .unwrap_or(0);
            label.set_text(&trf(
                "Remembered pages: {size}",
                &[("size", crate::engine::human_file_size(bytes))],
            ));
        }
    };
    refresh_page_cache_size();
    let clear_page_cache_button = gtk::Button::with_label(&tr("Clear remembered pages"));
    {
        let show_toast = show_toast.clone();
        clear_page_cache_button.connect_clicked(move |button| {
            let Some(dir) = crate::page_cache::cache_dir() else {
                return;
            };
            button.set_sensitive(false);
            let button_done = button.clone();
            let refresh = refresh_page_cache_size.clone();
            let show_toast = show_toast.clone();
            let (sender, receiver) = std::sync::mpsc::channel::<()>();
            let receiver_slot = Rc::new(RefCell::new(Some(receiver)));
            let slot = receiver_slot.clone();
            let token = crate::ui_dispatch::register(Rc::new(move || {
                let done = slot.borrow().as_ref().is_some_and(|rx| {
                    !matches!(rx.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty))
                });
                if done {
                    button_done.set_sensitive(true);
                    refresh();
                    show_toast(&tr("Remembered pages cleared."));
                }
                !done
            }));
            let wake = crate::ui_dispatch::wake_fn(token);
            let spawned = std::thread::Builder::new()
                .name("bigpdfview-page-cache".into())
                .spawn(move || {
                    crate::page_cache::clear(&dir);
                    let _ = sender.send(());
                    wake();
                });
            if spawned.is_err() {
                crate::ui_dispatch::unregister(token);
                button.set_sensitive(true);
            }
        });
    }
    page_cache_size_row.append(&page_cache_size_label);
    page_cache_size_row.append(&clear_page_cache_button);
    view_options.append(&page_cache_size_row);

    view_section.set_child(Some(&view_options));

    ViewSection {
        section: view_section,
        layout_combo,
        layout_ids,
        zoom_mode_combo,
        zoom_mode_ids,
        theme_combo,
        theme_ids,
        menu_combo,
        menu_ids,
        thumbnail_combo,
        thumbnail_ids,
        resume_switch,
        recents_spin,
        page_cache_switch,
    }
}

/// Controles da seção de atalhos: um botão por ação, que captura
/// a combinação apertada (pedido registrado: escolher com a própria
/// tecla, não digitando o nome dela). Os valores vivem em
/// `values`, na mesma ordem das ações, e o Salvar lê daí.
struct ShortcutsSection {
    section: gtk::Frame,
    buttons: Vec<gtk::Button>,
    values: Rc<RefCell<Vec<String>>>,
    actions: [(&'static str, String); 20],
}

/// Combinação apertada virando o texto gravado ("Ctrl+Shift+L").
/// Só modificador, Esc/Tab e tecla fora da validação existente
/// devolvem None — a captura continua esperando. Pura, testável.
fn format_captured_shortcut(
    key_name: &str,
    ctrl: bool,
    alt: bool,
    shift: bool,
    super_key: bool,
) -> Option<String> {
    let key = match key_name {
        "Page_Down" => "PageDown".to_string(),
        "Page_Up" => "PageUp".to_string(),
        "plus" | "equal" | "KP_Add" => "Plus".to_string(),
        "minus" | "KP_Subtract" => "Minus".to_string(),
        "space" => "Space".to_string(),
        "BackSpace" => "Backspace".to_string(),
        other if other.len() == 1 => other.to_ascii_uppercase(),
        other => other.to_string(),
    };
    let mut parts: Vec<&str> = Vec::new();
    if ctrl {
        parts.push("Ctrl");
    }
    if alt {
        parts.push("Alt");
    }
    // O Shift do "+" já faz parte da tecla.
    if shift && key != "Plus" {
        parts.push("Shift");
    }
    if super_key {
        parts.push("Super");
    }
    parts.push(&key);
    let value = parts.join("+");
    normalized_shortcut(&value).map(|_| value)
}

/// Tecla que é só modificador: apertar Ctrl sozinho não fecha a
/// captura, espera a tecla de verdade.
fn is_modifier_key(key_name: &str) -> bool {
    matches!(
        key_name,
        "Control_L"
            | "Control_R"
            | "Alt_L"
            | "Alt_R"
            | "Shift_L"
            | "Shift_R"
            | "Super_L"
            | "Super_R"
            | "Meta_L"
            | "Meta_R"
            | "Hyper_L"
            | "Hyper_R"
            | "ISO_Level3_Shift"
            | "Caps_Lock"
            | "Num_Lock"
    )
}

/// Seção "Atalhos de teclado": uma entrada por ação.
fn build_shortcuts_section(settings: &AppSettings, show_toast: &SettingsToast) -> ShortcutsSection {
    let shortcuts_section = crate::ui_helpers::section_frame(&tr("Keyboard shortcuts"));
    let shortcut_grid = gtk::Grid::new();
    shortcut_grid.set_row_spacing(12);
    shortcut_grid.set_column_spacing(16);
    shortcut_grid.set_hexpand(true);
    shortcut_grid.set_margin_top(16);
    shortcut_grid.set_margin_bottom(16);
    shortcut_grid.set_margin_start(16);
    shortcut_grid.set_margin_end(16);
    let shortcut_actions = [
        ("open_file", tr("Open file")),
        ("open_folder", tr("Open folder")),
        ("focus_search", tr("Search")),
        ("print", tr("Print")),
        ("next_page", tr("Next page")),
        ("previous_page", tr("Previous page")),
        // B54: first/last page were hard-coded (Home/End) with no
        // setting key, so they could not be remapped.
        ("first_page", tr("First page")),
        ("last_page", tr("Last page")),
        ("zoom_in", tr("Zoom +")),
        ("zoom_out", tr("Zoom -")),
        ("fit_width", tr("Fit to width")),
        ("fit_page", tr("Fit to page")),
        ("rotate_left", tr("Rotate left")),
        ("rotate_right", tr("Rotate right")),
        ("mirror_page", tr("Mirror page")),
        ("tab_list", tr("Tabs")),
        ("copy_page_image", tr("Copy page as image")),
        ("set_bookmark", tr("Favorite page")),
        ("go_to_bookmark", tr("Go to favorite")),
        ("mark_text", tr("Mark text")),
    ];
    let hint = gtk::Label::new(Some(&tr(
        "Click a shortcut and press the new key combination. Esc cancels.",
    )));
    hint.set_xalign(0.0);
    hint.set_wrap(true);
    hint.add_css_class("dim-label");
    hint.add_css_class("caption");
    shortcut_grid.attach(&hint, 0, 0, 2, 1);

    let values = Rc::new(RefCell::new(
        shortcut_actions
            .iter()
            .map(|(action, _)| settings.shortcuts.get(*action).cloned().unwrap_or_default())
            .collect::<Vec<_>>(),
    ));
    // Qual botão está capturando (índice), para um clique novo
    // cancelar a captura anterior sem perder o valor dela.
    let capturing: Rc<RefCell<Option<usize>>> = Rc::new(RefCell::new(None));
    let buttons: Rc<RefCell<Vec<gtk::Button>>> = Rc::new(RefCell::new(Vec::new()));

    for (index, (_, label)) in shortcut_actions.iter().enumerate() {
        let action_label = gtk::Label::new(Some(label.as_str()));
        action_label.set_xalign(0.0);
        let button =
            gtk::Button::with_label(&crate::help::pretty_shortcut(&values.borrow()[index]));
        button.set_hexpand(true);
        button.set_tooltip_text(Some(&tr("Click and press the new key combination")));
        shortcut_grid.attach(&action_label, 0, index as i32 + 1, 1, 1);
        shortcut_grid.attach(&button, 1, index as i32 + 1, 1, 1);
        buttons.borrow_mut().push(button);
    }

    for (index, button) in buttons.borrow().iter().enumerate() {
        let values_click = values.clone();
        let capturing_click = capturing.clone();
        let buttons_click = buttons.clone();
        button.connect_clicked(move |button| {
            // Cancela a captura anterior, se houver, devolvendo o
            // rótulo do valor guardado dela.
            if let Some(previous) = capturing_click.borrow_mut().take() {
                if let Some(previous_button) = buttons_click.borrow().get(previous) {
                    previous_button.set_label(&crate::help::pretty_shortcut(
                        &values_click.borrow()[previous],
                    ));
                }
            }
            *capturing_click.borrow_mut() = Some(index);
            button.set_label(&tr("Press the key…"));
            button.grab_focus();
        });

        let values_key = values.clone();
        let capturing_key = capturing.clone();
        let toast_key = show_toast.clone();
        let actions_key = shortcut_actions.clone();
        let key_controller = gtk::EventControllerKey::new();
        key_controller.connect_key_pressed(move |controller, keyval, _, state| {
            let button = controller
                .widget()
                .and_then(|widget| widget.downcast::<gtk::Button>().ok());
            if *capturing_key.borrow() != Some(index) {
                return gtk::glib::Propagation::Proceed;
            }
            let key_name = keyval.name().map(|name| name.to_string()).unwrap_or_default();
            if key_name == "Escape" {
                *capturing_key.borrow_mut() = None;
                if let Some(button) = &button {
                    button.set_label(&crate::help::pretty_shortcut(
                        &values_key.borrow()[index],
                    ));
                }
                return gtk::glib::Propagation::Stop;
            }
            if is_modifier_key(&key_name) {
                return gtk::glib::Propagation::Stop;
            }
            let captured = format_captured_shortcut(
                &key_name,
                state.contains(gtk::gdk::ModifierType::CONTROL_MASK),
                state.contains(gtk::gdk::ModifierType::ALT_MASK),
                state.contains(gtk::gdk::ModifierType::SHIFT_MASK),
                state.contains(gtk::gdk::ModifierType::SUPER_MASK),
            );
            let Some(captured) = captured else {
                toast_key(&tr(
                    "Use a valid key, such as Ctrl+O, PageDown or Home. Esc and Tab are reserved (close and move between controls).",
                ));
                return gtk::glib::Propagation::Stop;
            };
            let normalized = normalized_shortcut(&captured).unwrap_or_default();
            if normalized == "ctrl+c" || normalized == "ctrl+a" {
                toast_key(&tr(
                    "Ctrl+C and Ctrl+A are fixed (copy and select all) and cannot be used by another action.",
                ));
                return gtk::glib::Propagation::Stop;
            }
            let conflict = values_key
                .borrow()
                .iter()
                .enumerate()
                .find(|(other, value)| {
                    *other != index && normalized_shortcut(value).as_deref() == Some(&normalized)
                })
                .map(|(other, _)| actions_key[other].1.clone());
            if let Some(conflict) = conflict {
                toast_key(&trf(
                    "This combination is already used by \"{action}\". Choose another one.",
                    &[("action", conflict)],
                ));
                return gtk::glib::Propagation::Stop;
            }
            if let Some(button) = &button {
                button.set_label(&crate::help::pretty_shortcut(&captured));
            }
            values_key.borrow_mut()[index] = captured;
            *capturing_key.borrow_mut() = None;
            gtk::glib::Propagation::Stop
        });
        button.add_controller(key_controller);
    }

    // Rótulo sempre reflete o valor guardado fora da captura:
    // depois de capturar/cancelar, o foco muda e o texto acerta.
    for (index, button) in buttons.borrow().iter().enumerate() {
        let values_focus = values.clone();
        let capturing_focus = capturing.clone();
        let focus_controller = gtk::EventControllerFocus::new();
        let button_focus = button.clone();
        focus_controller.connect_leave(move |_| {
            if *capturing_focus.borrow() == Some(index) {
                *capturing_focus.borrow_mut() = None;
            }
            button_focus.set_label(&crate::help::pretty_shortcut(&values_focus.borrow()[index]));
        });
        button.add_controller(focus_controller);
    }

    shortcuts_section.set_child(Some(&shortcut_grid));
    let buttons = buttons.borrow().clone();
    ShortcutsSection {
        section: shortcuts_section,
        buttons,
        values,
        actions: shortcut_actions,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        format_captured_shortcut, gtk, is_dialog_cancelled, is_modifier_key, properties_dialog_size,
    };

    fn rows(count: usize, value_len: usize) -> Vec<(String, String)> {
        (0..count)
            .map(|i| (format!("Field {i}"), "x".repeat(value_len)))
            .collect()
    }

    #[test]
    fn properties_dialog_is_compact_and_capped_by_parent() {
        // 10 linhas curtas em janela alta: compacto, sem gigante.
        let (width, height) = properties_dialog_size(1080, 900, &rows(10, 20));
        assert_eq!(width, 560);
        assert!(height <= 400, "height {height}");
        // Janela baixa: teto proporcional, rolagem alcança o resto.
        let (_, height) = properties_dialog_size(800, 420, &rows(10, 200));
        assert_eq!(height, 356);
        // Poucos campos: não estica à toa.
        let (_, height) = properties_dialog_size(1080, 900, &rows(2, 10));
        assert_eq!(height, 280);
        // Janela estreita: largura acompanha sem cortar.
        let (width, _) = properties_dialog_size(420, 700, &rows(10, 20));
        assert_eq!(width, 380);
    }

    #[test]
    fn cancelling_a_file_dialog_is_not_an_error() {
        for error in [
            gtk::glib::Error::new(gtk::DialogError::Dismissed, "Dismissed by user"),
            gtk::glib::Error::new(gtk::DialogError::Cancelled, "Cancelled"),
            gtk::glib::Error::new(gtk::gio::IOErrorEnum::Cancelled, "Cancelled"),
        ] {
            assert!(is_dialog_cancelled(&error), "{error}");
        }
        let real = gtk::glib::Error::new(gtk::gio::IOErrorEnum::NotFound, "missing");
        assert!(!is_dialog_cancelled(&real));
    }

    #[test]
    fn captured_keys_become_stored_shortcuts() {
        assert_eq!(
            format_captured_shortcut("l", true, false, true, false).as_deref(),
            Some("Ctrl+Shift+L")
        );
        assert_eq!(
            format_captured_shortcut("Page_Down", false, false, false, false).as_deref(),
            Some("PageDown")
        );
        // "=" é o "+" sem Shift: grava Plus, sem Shift duplicado.
        assert_eq!(
            format_captured_shortcut("equal", false, false, false, false).as_deref(),
            Some("Plus")
        );
        assert_eq!(
            format_captured_shortcut("plus", false, false, true, false).as_deref(),
            Some("Plus")
        );
        assert_eq!(
            format_captured_shortcut("F9", false, false, false, false).as_deref(),
            Some("F9")
        );
        // Esc/Tab reservados e tecla desconhecida não viram atalho.
        assert_eq!(
            format_captured_shortcut("Escape", false, false, false, false),
            None
        );
        assert_eq!(
            format_captured_shortcut("Tab", true, false, false, false),
            None
        );
        assert_eq!(
            format_captured_shortcut("Dead_Grave", false, false, false, false),
            None
        );
        assert!(is_modifier_key("Control_L"));
        assert!(is_modifier_key("Shift_R"));
        assert!(!is_modifier_key("l"));
    }
}
