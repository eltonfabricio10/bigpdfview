//! Leque de formatos de papel com teto de altura.
//!
//! Fila pode anunciar dezenas de formatos; o leque do
//! `ComboBoxText` abria com a lista inteira, passando do
//! diálogo e da tela. Aqui o leque é botão + lista própria
//! rolando por dentro de 320px: cabe no diálogo qualquer que
//! seja o tamanho da lista anunciada.

use crate::printing::PaperSize;
use adw::prelude::*;
use gtk4 as gtk;
use libadwaita as adw;
use std::cell::RefCell;
use std::rc::Rc;

/// Teto do leque aberto: lista maior rola por dentro.
const POPUP_MAX_HEIGHT: i32 = 320;

type ChangedCallback = Rc<RefCell<Option<Rc<dyn Fn()>>>>;

#[derive(Clone)]
pub(crate) struct PaperCombo {
    button: gtk::MenuButton,
    label: gtk::Label,
    popover: gtk::Popover,
    list: gtk::ListBox,
    scroll: gtk::ScrolledWindow,
    ids: Rc<RefCell<Vec<String>>>,
    active: Rc<RefCell<Option<String>>>,
    on_changed: ChangedCallback,
}

impl PaperCombo {
    pub(crate) fn new(papers: &[PaperSize], chosen: Option<&str>) -> Self {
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
        scroll.set_max_content_height(POPUP_MAX_HEIGHT);
        scroll.set_child(Some(&list));
        let popover = gtk::Popover::new();
        popover.set_child(Some(&scroll));
        button.set_popover(Some(&popover));
        scroll.set_size_request(280, POPUP_MAX_HEIGHT);

        let combo = Self {
            button: button.clone(),
            label,
            popover: popover.clone(),
            list: list.clone(),
            scroll,
            ids: Rc::new(RefCell::new(Vec::new())),
            active: Rc::new(RefCell::new(None)),
            on_changed: Rc::new(RefCell::new(None)),
        };
        {
            let combo = combo.clone();
            popover.connect_show(move |_| combo.mark_active_row());
        }
        {
            let combo = combo.clone();
            list.connect_row_activated(move |_, row| {
                let index = row.index();
                if index < 0 {
                    return;
                }
                let id = combo.ids.borrow().get(index as usize).cloned();
                if let Some(id) = id {
                    combo.set_active_id(Some(&id));
                    combo.popover.popdown();
                    if let Some(callback) = combo.on_changed.borrow().as_ref() {
                        callback();
                    }
                }
            });
        }
        combo.set_papers(papers, chosen);
        combo
    }

    pub(crate) fn widget(&self) -> &gtk::MenuButton {
        &self.button
    }

    pub(crate) fn active_id(&self) -> Option<String> {
        self.active.borrow().clone()
    }

    /// Troca a lista inteira (anúncio da fila) já escolhendo
    /// o formato certo, sem disparar a mudança.
    pub(crate) fn set_papers(&self, papers: &[PaperSize], chosen: Option<&str>) {
        while let Some(child) = self.list.first_child() {
            self.list.remove(&child);
        }
        let mut ids = Vec::with_capacity(papers.len());
        for paper in papers {
            let row_label = gtk::Label::new(Some(&crate::paper_sizes::paper_label(paper)));
            row_label.set_xalign(0.0);
            row_label.set_margin_top(4);
            row_label.set_margin_bottom(4);
            row_label.set_margin_start(8);
            row_label.set_margin_end(8);
            row_label.set_ellipsize(gtk::pango::EllipsizeMode::End);
            self.list.append(&row_label);
            ids.push(paper.media.to_string());
        }
        // Sem altura mínima a rolagem nasce com zero e o
        // leque abre invisível; teto continua 320.
        self.scroll
            .set_min_content_height((papers.len() as i32 * 34).clamp(34, POPUP_MAX_HEIGHT));
        *self.ids.borrow_mut() = ids;
        self.set_active_id(chosen);
    }

    fn set_active_id(&self, id: Option<&str>) {
        *self.active.borrow_mut() = id.map(str::to_string);
        let text = id
            .and_then(|id| {
                let index = self.ids.borrow().iter().position(|known| known == id)?;
                let row = self.list.row_at_index(index as i32)?;
                let label = row.child()?.downcast::<gtk::Label>().ok()?;
                Some(label.text().to_string())
            })
            .unwrap_or_default();
        self.label.set_text(&text);
    }

    fn mark_active_row(&self) {
        let active = self.active.borrow().clone();
        let index = active
            .as_deref()
            .and_then(|id| self.ids.borrow().iter().position(|known| known == id));
        match index.and_then(|index| self.list.row_at_index(index as i32)) {
            Some(row) => self.list.select_row(Some(&row)),
            None => self.list.unselect_all(),
        }
    }

    pub(crate) fn connect_changed<F: Fn() + 'static>(&self, callback: F) {
        *self.on_changed.borrow_mut() = Some(Rc::new(callback));
    }
}
