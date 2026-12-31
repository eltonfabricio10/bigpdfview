//! Leque próprio dos dropdowns do diálogo de impressão.
//!
//! Nasceu no Papel: fila pode anunciar dezenas de formatos e
//! o leque do `ComboBoxText` abria com a lista inteira,
//! passando do diálogo e da tela. Ficou show (usuário), então
//! todos os dropdowns do diálogo usam o mesmo: botão + lista
//! própria na largura do item mais largo, rolando por dentro com teto
//! de 320px.

use crate::printing::PaperSize;
use adw::prelude::*;
use gtk4 as gtk;
use libadwaita as adw;
use std::cell::RefCell;
use std::rc::Rc;

/// Teto do leque aberto: lista maior rola por dentro.
const POPUP_MAX_HEIGHT: i32 = 320;
/// Altura de cada linha da lista (rótulo + respiro).
const ROW_HEIGHT: i32 = 34;

type ChangedCallback = Rc<RefCell<Option<Rc<dyn Fn(&PrintCombo)>>>>;

#[derive(Clone)]
pub(crate) struct PrintCombo {
    button: gtk::MenuButton,
    label: gtk::Label,
    popover: gtk::Popover,
    list: gtk::ListBox,
    scroll: gtk::ScrolledWindow,
    items: Rc<RefCell<Vec<(String, String)>>>,
    active: Rc<RefCell<Option<String>>>,
    on_changed: ChangedCallback,
}

impl PrintCombo {
    pub(crate) fn new() -> Self {
        let label = gtk::Label::new(None);
        label.set_xalign(0.0);
        label.set_hexpand(true);
        label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        row.append(&label);
        row.append(&gtk::Image::from_icon_name("pan-down-symbolic"));
        let button = gtk::MenuButton::new();
        button.set_child(Some(&row));
        button.set_hexpand(true);

        let list = gtk::ListBox::new();
        list.set_selection_mode(gtk::SelectionMode::Single);
        let scroll = gtk::ScrolledWindow::new();
        scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scroll.set_propagate_natural_height(false);
        scroll.set_propagate_natural_width(true);
        scroll.set_max_content_height(POPUP_MAX_HEIGHT);
        scroll.set_child(Some(&list));
        let popover = gtk::Popover::new();
        popover.set_child(Some(&scroll));
        button.set_popover(Some(&popover));

        let combo = Self {
            button,
            label,
            popover,
            list,
            scroll,
            items: Rc::new(RefCell::new(Vec::new())),
            active: Rc::new(RefCell::new(None)),
            on_changed: Rc::new(RefCell::new(None)),
        };
        {
            let combo = combo.clone();
            combo.popover.clone().connect_show(move |_| combo.on_open());
        }
        {
            let combo = combo.clone();
            combo.list.clone().connect_row_activated(move |_, row| {
                let index = row.index();
                if index < 0 {
                    return;
                }
                let id = combo
                    .items
                    .borrow()
                    .get(index as usize)
                    .map(|(id, _)| id.clone());
                if let Some(id) = id {
                    combo.popover.popdown();
                    combo.set_active_id(Some(&id));
                }
            });
        }
        combo
    }

    /// Leque do Papel: nasce com o catálogo já escolhido.
    pub(crate) fn with_papers(papers: &[PaperSize], chosen: Option<&str>) -> Self {
        let combo = Self::new();
        combo.set_papers(papers, chosen);
        combo
    }

    pub(crate) fn widget(&self) -> &gtk::MenuButton {
        &self.button
    }

    pub(crate) fn active_id(&self) -> Option<String> {
        self.active.borrow().clone()
    }

    pub(crate) fn append(&self, id: Option<&str>, text: &str) {
        let id = id.unwrap_or(text).to_string();
        let row_label = gtk::Label::new(Some(text));
        row_label.set_xalign(0.0);
        row_label.set_margin_top(4);
        row_label.set_margin_bottom(4);
        row_label.set_margin_start(8);
        row_label.set_margin_end(8);
        self.list.append(&row_label);
        self.items.borrow_mut().push((id, text.to_string()));
        self.sync_scroll_height();
    }

    pub(crate) fn remove_all(&self) {
        while let Some(child) = self.list.first_child() {
            self.list.remove(&child);
        }
        self.items.borrow_mut().clear();
        self.sync_scroll_height();
        self.apply_active(None);
    }

    /// Escolha programática avisa igual à da pessoa, como o
    /// `ComboBoxText` fazia: descoberta, memória e espelhos
    /// dependem do aviso (com a guarda `applying` de quem
    /// chama). Id fora da lista limpa a escolha.
    pub(crate) fn set_active_id(&self, id: Option<&str>) {
        let known = id.filter(|id| self.items.borrow().iter().any(|(known, _)| known == id));
        self.apply_active(known);
    }

    /// Troca a lista de formatos inteira (anúncio da fila) já
    /// escolhendo o formato certo, sem disparar a mudança:
    /// quem reconstrói já sincroniza o resto.
    pub(crate) fn set_papers(&self, papers: &[PaperSize], chosen: Option<&str>) {
        while let Some(child) = self.list.first_child() {
            self.list.remove(&child);
        }
        self.items.borrow_mut().clear();
        for paper in papers {
            self.append(Some(&paper.media), &crate::paper_sizes::paper_label(paper));
        }
        let known = chosen.filter(|id| self.items.borrow().iter().any(|(known, _)| known == id));
        self.set_active_silent(known);
    }

    pub(crate) fn connect_changed<F: Fn(&Self) + 'static>(&self, callback: F) {
        *self.on_changed.borrow_mut() = Some(Rc::new(callback));
    }

    pub(crate) fn set_hexpand(&self, expand: bool) {
        self.button.set_hexpand(expand);
    }

    pub(crate) fn set_sensitive(&self, sensitive: bool) {
        self.button.set_sensitive(sensitive);
    }

    pub(crate) fn set_tooltip_text(&self, text: Option<&str>) {
        self.button.set_tooltip_text(text);
    }

    pub(crate) fn set_size_request(&self, width: i32, height: i32) {
        self.button.set_size_request(width, height);
    }

    pub(crate) fn set_halign(&self, align: gtk::Align) {
        self.button.set_halign(align);
    }

    fn apply_active(&self, id: Option<&str>) {
        if self.active.borrow().as_deref() == id {
            self.refresh_label();
            return;
        }
        self.set_active_silent(id);
        let callback = self.on_changed.borrow().clone();
        if let Some(callback) = callback {
            callback(self);
        }
    }

    fn set_active_silent(&self, id: Option<&str>) {
        *self.active.borrow_mut() = id.map(str::to_string);
        self.refresh_label();
    }

    fn refresh_label(&self) {
        let active = self.active.borrow().clone();
        let text = active
            .as_deref()
            .and_then(|id| {
                self.items
                    .borrow()
                    .iter()
                    .find(|(known, _)| known == id)
                    .map(|(_, text)| text.clone())
            })
            .unwrap_or_default();
        self.label.set_text(&text);
    }

    /// Sem altura mínima a rolagem nasce com zero e o leque
    /// abre invisível; teto continua 320.
    fn sync_scroll_height(&self) {
        let count = self.items.borrow().len() as i32;
        self.scroll
            .set_min_content_height((count * ROW_HEIGHT).clamp(ROW_HEIGHT, POPUP_MAX_HEIGHT));
    }

    /// Abrindo: linha escolhida marcada e focada, para
    /// seta/Enter funcionarem de cara. A largura do leque é
    /// a do item mais largo da lista (pedido do usuário):
    /// sem largura pedida, a rolagem propaga a natural.
    fn on_open(&self) {
        let active = self.active.borrow().clone();
        let index = active.as_deref().and_then(|id| {
            self.items
                .borrow()
                .iter()
                .position(|(known, _)| known == id)
        });
        match index.and_then(|index| self.list.row_at_index(index as i32)) {
            Some(row) => {
                self.list.select_row(Some(&row));
                row.grab_focus();
            }
            None => self.list.unselect_all(),
        }
    }
}
