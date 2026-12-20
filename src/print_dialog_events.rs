//! Tratador de eventos do diálogo de impressão: descoberta de
//! impressoras, frente e verso, tamanhos de página e prévia.

// ComboBoxText é o controle aprovado do diálogo (depreciado no GTK).
#![allow(deprecated)]

use crate::i18n::trf;
use crate::print_dialog::PrintDialog;
use crate::printing::request_print_preview;
use adw::prelude::*;
use gtk4 as gtk;
use libadwaita as adw;
use std::rc::Rc;
use std::sync::mpsc;

impl PrintDialog {
    /// Tratador único do diálogo, acordado por evento: entrega
    /// descoberta, frente e verso e tamanhos na thread da interface
    /// e gera a prévia quando ela está suja. Sem timer de espera;
    /// em janela estreita a prévia empilha (orientação pela largura).
    /// O tratador segura só um Weak: quando o diálogo morre, ele se
    /// desregistra devolvendo falso.
    pub(crate) fn wire_event_handler(self: &Rc<Self>) {
        let content = self.shell.content.clone();
        self.shell
            .dialog
            .connect_notify_local(Some("width"), move |dialog, _| {
                let orientation = if dialog.width() > 0 && dialog.width() < 780 {
                    gtk::Orientation::Vertical
                } else {
                    gtk::Orientation::Horizontal
                };
                if content.orientation() != orientation {
                    content.set_orientation(orientation);
                }
            });
        let weak = Rc::downgrade(self);
        let token = crate::ui_dispatch::register(Rc::new(move || {
            let Some(this) = weak.upgrade() else {
                return false;
            };
            this.drain_discovery();
            this.drain_page_sizes();
            this.drain_duplex();
            this.drain_preview_result();
            this.request_preview_if_dirty();
            true
        }));
        self.state
            .wake
            .token
            .store(token, std::sync::atomic::Ordering::Relaxed);
    }

    fn drain_discovery(&self) {
        let discovery_result = {
            let mut pending = self.state.discovery_rx.borrow_mut();
            match pending.as_ref().map(|rx| rx.try_recv()) {
                Some(Ok(result)) => {
                    *pending = None;
                    Some(result)
                }
                Some(Err(mpsc::TryRecvError::Disconnected)) => {
                    *pending = None;
                    Some(Err(crate::printing::DiscoveryError {
                        message: crate::i18n::tr("Could not search for printers. Check that the printing service (CUPS) is running and try again; you can still save as PDF."),
                        detail: None,
                    }))
                }
                _ => None,
            }
        };
        if let Some(result) = discovery_result {
            self.apply_discovery(result);
        }
    }

    fn drain_page_sizes(&self) {
        if let Ok(rx) = self.state.document.page_sizes_rx.try_borrow_mut() {
            if let Ok((sizes, encrypted)) = rx.try_recv() {
                *self.state.document.page_sizes.borrow_mut() = Some(sizes);
                self.state.document.encrypted.set(encrypted);
                self.refresh_summary();
            }
        }
    }

    fn drain_duplex(&self) {
        if let Ok(rx) = self.state.duplex.rx.try_borrow_mut() {
            while let Ok((printer, supported)) = rx.try_recv() {
                self.state.duplex.pending.borrow_mut().remove(&printer);
                self.state
                    .duplex
                    .cache
                    .borrow_mut()
                    .insert(printer.clone(), supported.clone());
                let selected = self
                    .controls
                    .destination
                    .destination_combo
                    .active_id()
                    .and_then(|id| id.strip_prefix("printer:").map(str::to_string));
                if selected.as_deref() == Some(printer.as_str()) {
                    *self.state.duplex.supported.borrow_mut() = supported.clone();
                    self.rebuild_duplex_items(supported.as_ref(), false);
                    self.state.preview.dirty.set(true);
                    self.refresh_summary();
                }
            }
        }
    }

    /// Prévia da folha pedida, pelo serviço com dono e geração
    /// (coalescida na fila). Erro de prévia aparece e a imagem some:
    /// nunca fica prévia velha fingindo ser a atual. Prévia
    /// cancelada (controle mexeu, diálogo fechou, clicou Imprimir)
    /// não é erro: a nova já vem ou ninguém mais quer ver.
    fn drain_preview_result(&self) {
        let pending = self.state.preview.rx.borrow_mut().take();
        if let Some((generation, rx)) = pending {
            match rx.try_recv() {
                Ok(result) => {
                    if generation == self.state.preview.generation.get() {
                        match result {
                            Ok(image) => {
                                if let Some(picture) = Some(self.shell.preview.picture.clone()) {
                                    let bytes = gtk::glib::Bytes::from_owned(image.pixels);
                                    let texture = gtk::gdk::MemoryTexture::new(
                                        image.width,
                                        image.height,
                                        gtk::gdk::MemoryFormat::B8g8r8a8Premultiplied,
                                        &bytes,
                                        image.stride,
                                    );
                                    picture.set_paintable(Some(&texture));
                                }
                                if let Some(error_label) =
                                    Some(self.shell.preview.error_label.clone())
                                {
                                    error_label.set_visible(false);
                                }
                            }
                            Err(error) if crate::printing::is_cancellation_message(&error) => {}
                            Err(error) => {
                                if let Some(picture) = Some(self.shell.preview.picture.clone()) {
                                    picture.set_paintable(gtk::gdk::Paintable::NONE);
                                }
                                if let Some(error_label) =
                                    Some(self.shell.preview.error_label.clone())
                                {
                                    error_label.set_text(&trf(
                                        "Could not generate the preview: {error}",
                                        &[("error", error)],
                                    ));
                                    error_label.set_visible(true);
                                }
                            }
                        }
                    }
                }
                Err(mpsc::TryRecvError::Empty) => {
                    *self.state.preview.rx.borrow_mut() = Some((generation, rx));
                }
                Err(mpsc::TryRecvError::Disconnected) => {}
            }
        }
    }

    fn request_preview_if_dirty(&self) {
        if self.state.preview.dirty.get() {
            self.state.preview.dirty.set(false);
            let generation = self.state.preview.generation.get() + 1;
            self.state.preview.generation.set(generation);
            if let Some(blocked) = self.state.preview.blocked.borrow().clone() {
                if let Some(picture) = Some(self.shell.preview.picture.clone()) {
                    picture.set_paintable(gtk::gdk::Paintable::NONE);
                }
                if let Some(error_label) = Some(self.shell.preview.error_label.clone()) {
                    error_label.set_text(&trf(
                        "Preview unavailable: {blocked}",
                        &[("blocked", blocked)],
                    ));
                    error_label.set_visible(true);
                }
            } else {
                let options = self.collect_choice().options;
                let sheet = self.state.preview.sheet_index.get();
                let rx = request_print_preview(
                    self.state.preview.owner,
                    generation,
                    &self.document_path,
                    &options,
                    sheet,
                    480,
                    self.state.wake.wake.clone(),
                );
                *self.state.preview.rx.borrow_mut() = Some((generation, rx));
            }
        }
    }
}
