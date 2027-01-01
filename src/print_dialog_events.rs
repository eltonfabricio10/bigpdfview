//! Tratador de eventos do diálogo de impressão: descoberta de
//! impressoras, frente e verso, tamanhos de página e prévia.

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
                // Empilha só quando controles + prévia não cabem
                // lado a lado; o diálogo justo nasce abaixo dos
                // 780 antigos e continua horizontal.
                let orientation = if dialog.width() > 0 && dialog.width() < 700 {
                    gtk::Orientation::Vertical
                } else {
                    gtk::Orientation::Horizontal
                };
                if content.orientation() != orientation {
                    content.set_orientation(orientation);
                    dialog.queue_draw();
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
                        message: crate::i18n::tr(
                            "Could not search for printers. Try again in a moment.",
                        ),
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

    fn drain_duplex(self: &Rc<Self>) {
        if let Ok(rx) = self.state.duplex.rx.try_borrow_mut() {
            while let Ok((printer, announcement)) = rx.try_recv() {
                self.state.duplex.pending.borrow_mut().remove(&printer);
                crate::printing::remember_printer_announcement(&printer, announcement.clone());
                // Só anúncio completo fica guardado no diálogo:
                // parcial (só modelo e estado) mostra nesta
                // abertura, mas trocar de fila e voltar sonda de
                // novo em vez de reusar a aba vazia.
                if crate::printing::announcement_is_complete(&announcement) {
                    self.state
                        .duplex
                        .cache
                        .borrow_mut()
                        .insert(printer.clone(), announcement.clone());
                }
                let selected = self
                    .controls
                    .destination
                    .destination_combo
                    .active_id()
                    .and_then(|id| id.strip_prefix("printer:").map(str::to_string));
                if selected.as_deref() == Some(printer.as_str()) {
                    *self.state.duplex.supported.borrow_mut() =
                        announcement.as_ref().and_then(|a| a.duplex.clone());
                    self.rebuild_duplex_items(
                        announcement.as_ref().and_then(|a| a.duplex.as_ref()),
                    );
                    self.rebuild_paper_items(Some(&printer), announcement.as_ref());
                    self.rebuild_printer_options(Some(&printer), announcement.as_ref());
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
                                // A superfície vai para a área de
                                // desenho fixa: trocar a imagem
                                // nunca muda geometria nenhuma.
                                let surface = gtk::cairo::ImageSurface::create_for_data(
                                    image.pixels,
                                    gtk::cairo::Format::ARgb32,
                                    image.width,
                                    image.height,
                                    image.stride as i32,
                                )
                                .ok();
                                *self.shell.preview.surface.borrow_mut() = surface;
                                self.shell.preview.picture.queue_draw();
                                self.repaint_dialog();
                                if let Some(error_label) =
                                    Some(self.shell.preview.error_label.clone())
                                {
                                    error_label.set_visible(false);
                                }
                            }
                            Err(error) if crate::printing::is_cancellation_message(&error) => {}
                            Err(error) => {
                                *self.state.preview.last_key.borrow_mut() = None;
                                *self.shell.preview.surface.borrow_mut() = None;
                                self.shell.preview.picture.queue_draw();
                                self.repaint_dialog();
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
                *self.state.preview.last_key.borrow_mut() = None;
                *self.shell.preview.surface.borrow_mut() = None;
                self.shell.preview.picture.queue_draw();
                self.repaint_dialog();
                if let Some(error_label) = Some(self.shell.preview.error_label.clone()) {
                    error_label.set_text(&trf(
                        "Preview unavailable: {blocked}",
                        &[("blocked", blocked)],
                    ));
                    error_label.set_visible(true);
                }
            } else {
                // A área de impressão é camada por cima da
                // prévia pronta (tracejado + branco fora), não
                // entra no render nem na chave: ligar o
                // checkbox nunca re-renderiza a folha.
                let mut options = self.collect_choice().options;
                options.printable_area = None;
                let sheet = self.state.preview.sheet_index.get();
                // Só o que muda o desenho da folha entra na chave:
                // destino, cópias, agrupar e frente e verso não
                // re-renderizam a mesma prévia (a descoberta de
                // impressoras e o duplex chegando também não).
                let key = format!(
                    "{:?}|{:?}|{:?}|{:?}|{:?}|{}|{:.1}x{:.1}|{}|{:?}|{}|{:?}|{}|{}",
                    self.document_path,
                    options.page_range,
                    options.page_set,
                    options.orientation,
                    options.scale,
                    options.paper.media,
                    options.paper.width_points,
                    options.paper.height_points,
                    options.margin_mm,
                    options.sheet_order,
                    options.pages_per_sheet,
                    options.color,
                    options.rotation,
                    sheet,
                ) + if options.booklet { "|livreto" } else { "" }
                    + if options.print_marks { "|marcas" } else { "" }
                    + if options.print_notes {
                        "|anotacoes"
                    } else {
                        ""
                    };
                let already = self.state.preview.last_key.borrow().as_deref() == Some(&key)
                    && (self.shell.preview.surface.borrow().is_some()
                        || self.state.preview.rx.borrow().is_some());
                if !already {
                    *self.state.preview.last_key.borrow_mut() = Some(key);
                    // Tamanho exibido (folha de 242×280, com a
                    // escala da tela): renderizar a 480px fixos
                    // custava ~2,5× os pixels sem ganho visível.
                    let dimension =
                        (300 * self.shell.preview.picture.scale_factor().max(1)).min(600) as u32;
                    let rx = request_print_preview(
                        self.state.preview.owner,
                        generation,
                        &self.document_path,
                        &options,
                        sheet,
                        dimension,
                        self.state.wake.wake.clone(),
                    );
                    *self.state.preview.rx.borrow_mut() = Some((generation, rx));
                }
            }
        }
    }
}
