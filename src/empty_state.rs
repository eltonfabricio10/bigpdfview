//! Estado vazio da janela: o que o usuário vê sem nenhum documento
//! aberto. Convite claro, botão Abrir e os documentos recentes num
//! espaço centralizado (card de largura sensata) com rolagem
//! própria: até 50 por padrão, quantidade configurável nas
//! Preferências. Nome + caminho em cada linha, para homônimos de
//! pastas diferentes não se confundirem.
//!
//! Layout enxuto, a pedido do Elton: ícone e textos um tanto
//! menores que o padrão grande da StatusPage, e o espaço que sobra
//! vai para a área de recentes, que cresce com a janela. O título
//! dos recentes fica colado no quadro da lista.

use std::path::PathBuf;
use std::rc::Rc;

use gtk4 as gtk;
use gtk4::prelude::*;
use libadwaita as adw;

use crate::i18n::{tr, trf};
use crate::session::{current_app_settings, load_recent_documents, normalize_recent_limit};

pub(crate) struct EmptyState {
    pub root: gtk::Box,
    recents_box: gtk::Box,
    recents_label: gtk::Label,
    on_recent: Rc<dyn Fn(PathBuf)>,
}

impl EmptyState {
    pub fn new(on_open: Rc<dyn Fn()>, on_recent: Rc<dyn Fn(PathBuf)>) -> Self {
        // Ícone oficial do programa (embutido no GResource em
        // icons/scalable/apps/), não um documento genérico: a tela
        // vazia é a cara do programa, igual instalado ou não. Menor
        // que os ~128px da StatusPage: presença sem comer a tela.
        let icon = gtk::Image::from_icon_name("io.bigpdfview.BigPDFView");
        icon.set_pixel_size(72);
        icon.set_halign(gtk::Align::Center);

        let title = gtk::Label::new(Some(&tr("No document open")));
        title.add_css_class("title-2");
        title.set_halign(gtk::Align::Center);
        title.set_wrap(true);
        title.set_justify(gtk::Justification::Center);

        let description = gtk::Label::new(Some(&tr(
            "Open a PDF to start reading or choose a recent document. You can also drag a PDF into this window.",
        )));
        description.add_css_class("dim-label");
        description.set_halign(gtk::Align::Center);
        description.set_wrap(true);
        description.set_justify(gtk::Justification::Center);
        description.set_max_width_chars(52);

        let open_button = gtk::Button::with_label(&tr("Open PDF…"));
        open_button.add_css_class("suggested-action");
        open_button.add_css_class("pill");
        open_button.set_halign(gtk::Align::Center);
        open_button.connect_clicked(move |_| on_open());

        let recents_label = gtk::Label::new(Some(&tr("Recent documents")));
        recents_label.set_xalign(0.0);
        recents_label.add_css_class("heading");

        let recents_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
        recents_box.set_hexpand(true);
        recents_box.set_margin_top(6);
        recents_box.set_margin_bottom(6);
        recents_box.set_margin_start(6);
        recents_box.set_margin_end(6);

        // Card com rolagem própria que cresce com a janela: a lista
        // mostra o máximo de recentes que couber e rola aqui dentro
        // quando passa da altura, sem empurrar o resto da tela.
        let recents_scroll = gtk::ScrolledWindow::new();
        recents_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        recents_scroll.set_min_content_height(140);
        recents_scroll.set_vexpand(true);
        recents_scroll.set_child(Some(&recents_box));
        let recents_card = gtk::Frame::new(None);
        recents_card.add_css_class("card");
        recents_card.set_vexpand(true);
        recents_card.set_child(Some(&recents_scroll));

        // Título colado no quadro: respiro pequeno entre os dois,
        // maior só antes do bloco dos recentes.
        let recents = gtk::Box::new(gtk::Orientation::Vertical, 6);
        recents.set_vexpand(true);
        recents.append(&recents_label);
        recents.append(&recents_card);

        let content = gtk::Box::new(gtk::Orientation::Vertical, 10);
        content.set_hexpand(true);
        content.set_vexpand(true);
        content.append(&icon);
        content.append(&title);
        content.append(&description);
        content.append(&open_button);
        content.append(&recents);

        // Largura sensata e centralizada: em janela larga o card não
        // espalha; em janela estreita ele encolhe sem cortar. Na
        // vertical ocupa a janela toda para os recentes crescerem.
        let clamp = adw::Clamp::new();
        clamp.set_maximum_size(620);
        clamp.set_tightening_threshold(480);
        clamp.set_vexpand(true);
        clamp.set_child(Some(&content));

        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.set_hexpand(true);
        root.set_vexpand(true);
        root.set_margin_top(24);
        root.set_margin_bottom(24);
        root.set_margin_start(18);
        root.set_margin_end(18);
        root.append(&clamp);

        let empty_state = Self {
            root,
            recents_box,
            recents_label,
            on_recent,
        };
        empty_state.refresh();
        empty_state
    }

    /// Reconstrói a lista de recentes (só arquivos que ainda
    /// existem), até a quantidade configurada. Chamado toda vez que
    /// o estado vazio aparece e ao salvar as Preferências, para
    /// nunca mostrar uma lista velha nem exigir reiniciar.
    pub fn refresh(&self) {
        while let Some(child) = self.recents_box.first_child() {
            self.recents_box.remove(&child);
        }
        let limit = normalize_recent_limit(current_app_settings().recent_limit);
        let recents: Vec<PathBuf> = load_recent_documents()
            .into_iter()
            .filter(|path| path.is_file())
            .take(limit)
            .collect();
        if recents.is_empty() {
            self.recents_label.set_text(&tr("Recent documents"));
            let label = gtk::Label::new(Some(&tr(
                "No recent documents yet. Open a PDF and it will appear here.",
            )));
            label.set_xalign(0.0);
            label.set_wrap(true);
            label.add_css_class("dim-label");
            self.recents_box.append(&label);
            return;
        }
        self.recents_label.set_text(&trf(
            "Recent documents ({count})",
            &[("count", recents.len().to_string())],
        ));
        for path in recents {
            self.recents_box.append(&self.recent_button(path));
        }
    }

    /// Linha clicável de um recente: nome legível + pasta/caminho
    /// com ellipsize e tooltip com o caminho inteiro.
    fn recent_button(&self, path: PathBuf) -> gtk::Button {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| tr("Document"));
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
        button.add_css_class("flat");
        button.set_child(Some(&row));
        button.set_tooltip_text(Some(&trf(
            "Open {path}",
            &[("path", path.display().to_string())],
        )));
        let on_recent = self.on_recent.clone();
        button.connect_clicked(move |_| on_recent(path.clone()));
        button
    }
}
