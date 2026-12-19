//! Estado vazio da janela: o que o usuário vê sem nenhum documento
//! aberto. Antes era um vazio branco — o controlador inicial nem
//! entrava na janela sem documento para retomar, e erro de abertura
//! caía numa barra de status invisível. Agora: convite claro, botão
//! Abrir, recentes clicáveis e a dica de arrastar-e-soltar.

use std::path::PathBuf;
use std::rc::Rc;

use gtk4 as gtk;
use gtk4::prelude::*;
use libadwaita as adw;

use crate::session::load_recent_documents;

pub(crate) struct EmptyState {
    pub root: gtk::ScrolledWindow,
    recents_box: gtk::Box,
    on_recent: Rc<dyn Fn(PathBuf)>,
}

impl EmptyState {
    pub fn new(on_open: Rc<dyn Fn()>, on_recent: Rc<dyn Fn(PathBuf)>) -> Self {
        let open_button = gtk::Button::with_label("Abrir PDF…");
        open_button.add_css_class("suggested-action");
        open_button.add_css_class("pill");
        open_button.set_halign(gtk::Align::Center);
        open_button.connect_clicked(move |_| on_open());

        let recents_label = gtk::Label::new(Some("Documentos recentes"));
        recents_label.set_xalign(0.0);
        recents_label.add_css_class("heading");

        let recents_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
        recents_box.set_hexpand(true);

        let content = gtk::Box::new(gtk::Orientation::Vertical, 16);
        content.set_size_request(420, -1);
        content.append(&open_button);
        content.append(&recents_label);
        content.append(&recents_box);

        let status_page = adw::StatusPage::builder()
            .icon_name("x-office-document-symbolic")
            .title("Nenhum documento aberto")
            .description(
                "Abra um PDF para começar a leitura ou escolha um documento recente. \
                 Você também pode arrastar um PDF para esta janela.",
            )
            .child(&content)
            .build();

        let root = gtk::ScrolledWindow::builder()
            .hexpand(true)
            .vexpand(true)
            .child(&status_page)
            .build();

        let empty_state = Self {
            root,
            recents_box,
            on_recent,
        };
        empty_state.refresh();
        empty_state
    }

    /// Reconstrói a lista de recentes (só arquivos que ainda
    /// existem). Chamado toda vez que o estado vazio aparece, para
    /// nunca mostrar uma lista velha.
    pub fn refresh(&self) {
        while let Some(child) = self.recents_box.first_child() {
            self.recents_box.remove(&child);
        }
        let recents: Vec<PathBuf> = load_recent_documents()
            .into_iter()
            .filter(|path| path.is_file())
            .take(8)
            .collect();
        if recents.is_empty() {
            let label = gtk::Label::new(Some("Nenhum documento recente ainda."));
            label.set_xalign(0.0);
            label.add_css_class("dim-label");
            self.recents_box.append(&label);
            return;
        }
        for path in recents {
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_else(|| "Documento".to_string());
            let name_label = gtk::Label::new(Some(&name));
            name_label.set_xalign(0.0);
            name_label.set_ellipsize(gtk::pango::EllipsizeMode::End);
            let path_label = gtk::Label::new(Some(&path.display().to_string()));
            path_label.set_xalign(0.0);
            path_label.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
            path_label.add_css_class("dim-label");
            path_label.add_css_class("caption");
            let row = gtk::Box::new(gtk::Orientation::Vertical, 0);
            row.set_margin_top(4);
            row.set_margin_bottom(4);
            row.set_margin_start(8);
            row.set_margin_end(8);
            row.append(&name_label);
            row.append(&path_label);

            let button = gtk::Button::new();
            button.set_child(Some(&row));
            button.set_tooltip_text(Some(&format!("Abrir {}", path.display())));
            let on_recent = self.on_recent.clone();
            button.connect_clicked(move |_| on_recent(path.clone()));
            self.recents_box.append(&button);
        }
    }
}
